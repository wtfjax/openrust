use super::{
    ARCHIVE_BYTES, ARCHIVE_FILES, MANIFEST, MAX_AGENTS, VERSION, avatar_hue, provider,
    reasoning_effort, regular_metadata, skill_folders, transfer_path, walk_files, workspace_path,
};
use crate::{ipc::Backend, store::Store};
use chrono::Utc;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const BUILD_VERSION: &str = env!("CARGO_PKG_VERSION");
const LIMIT: &str = "The transfer ZIP exceeds its size or file count limit.";
// Select only profile fields admitted by the transfer format. Provider keys, endpoints,
// commands, instructions outside the profile and runtime configuration are never loaded.
const EXPORT_PROFILE: &str = "
    WITH selected AS (
        SELECT id, name, workspace, provider, model,
               CASE WHEN json_valid(meta) THEN meta ELSE '{}' END AS profile
        FROM agents WHERE id=?1
    )
    SELECT name, workspace, provider, model, json_object(
        'title', profile -> '$.title',
        'description', profile -> '$.description',
        'avatarSeed', profile -> '$.avatarSeed',
        'avatarHue', profile -> '$.avatarHue',
        'avatar', json_object('version', profile -> '$.avatar.version', 'type', profile -> '$.avatar.type'),
        'notifications', profile -> '$.notifications',
        'reasoningEffort', profile -> '$.reasoningEffort'
    ) FROM selected
";

#[derive(Default)]
pub(super) struct Session {
    last: Mutex<Option<PathBuf>>,
}

struct Options<'a> {
    ids: Vec<&'a str>,
    files: bool,
    settings: bool,
    history: bool,
    channel_messages: bool,
    server_preferences: bool,
}

impl<'a> Options<'a> {
    fn parse(payload: &'a Value) -> Result<Self, String> {
        let ids = payload["agentIds"]
            .as_array()
            .filter(|items| (1..=MAX_AGENTS).contains(&items.len()))
            .and_then(|items| {
                items
                    .iter()
                    .map(crate::agent_profile::identifier)
                    .collect::<Option<Vec<_>>>()
            })
            .ok_or("Invalid transfer agent selection.")?;
        if ids.iter().copied().collect::<HashSet<_>>().len() != ids.len() {
            return Err("Invalid transfer agent selection.".into());
        }
        let required = |key: &str| {
            payload[key]
                .as_bool()
                .ok_or("Invalid transfer export request.")
        };
        let optional = |key: &str| {
            payload.get(key).map_or(Ok(false), |value| {
                value.as_bool().ok_or("Invalid transfer export request.")
            })
        };
        Ok(Self {
            ids,
            files: required("includeFiles")?,
            settings: required("includeSettings")?,
            history: optional("includeHistory")?,
            channel_messages: optional("includeChannelMessages")?,
            server_preferences: optional("includeServerPreferences")?,
        })
    }
}

struct ExportFile {
    name: String,
    root: PathBuf,
    path: PathBuf,
    bytes: u64,
    executable: bool,
}

#[derive(Default)]
struct Files {
    entries: Vec<ExportFile>,
    names: HashSet<String>,
    expanded: u64,
    generated: Option<tempfile::TempDir>,
}

impl Files {
    fn json_entry(&mut self, name: String, value: &Value) -> Result<(), String> {
        let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
        if bytes.len() > 64 * 1024 * 1024 {
            return Err("A conversation history entry exceeds 64 MiB.".into());
        }
        if self.generated.is_none() {
            self.generated = Some(tempfile::tempdir().map_err(|error| error.to_string())?);
        }
        let root = self
            .generated
            .as_ref()
            .expect("generated entry directory")
            .path()
            .to_owned();
        let path = root.join(self.entries.len().to_string());
        std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
        let metadata = std::fs::metadata(&path).map_err(|error| error.to_string())?;
        self.register(name, &root, &path, &metadata)
            .map_err(|error| error.to_string())
    }

    fn register(
        &mut self,
        name: String,
        root: &Path,
        path: &Path,
        metadata: &Metadata,
    ) -> io::Result<()> {
        if self.entries.len() >= ARCHIVE_FILES - 1
            || self.expanded.saturating_add(metadata.len()) > ARCHIVE_BYTES
        {
            return Err(io::Error::other(LIMIT));
        }
        if !transfer_path(&name) || !self.names.insert(name.to_lowercase()) {
            return Err(io::Error::other(
                "The transfer contains a non-portable or duplicate file path.",
            ));
        }
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            metadata.permissions().mode() & 0o111 != 0
        };
        #[cfg(not(unix))]
        let executable = false;
        self.expanded += metadata.len();
        self.entries.push(ExportFile {
            name,
            root: root.to_owned(),
            path: path.to_owned(),
            bytes: metadata.len(),
            executable,
        });
        Ok(())
    }

    fn tree(
        &mut self,
        boundary: &Path,
        root: &Path,
        prefix: &str,
        keep: impl Fn(&str) -> bool,
    ) -> Result<bool, String> {
        let before = self.entries.len();
        walk_files(root, keep, |name, source, metadata| {
            self.register(format!("{prefix}/{name}"), boundary, source, metadata)
        })
        .map_err(|error| error.to_string())?;
        Ok(self.entries.len() > before)
    }
}

struct AgentProfile {
    name: String,
    workspace: String,
    provider: String,
    model: String,
    meta: Map<String, Value>,
}

fn selected_profile(store: &Store, id: &str) -> Result<AgentProfile, String> {
    use rusqlite::OptionalExtension;
    if crate::agent_duplicate::is_pending(id) {
        return Err("A selected agent is no longer available.".into());
    }
    let found = store
        .db()
        .query_row(EXPORT_PROFILE, [id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .optional()
        .map_err(|_| "OpenRust could not read the selected agent.")?;
    let (name, workspace, provider, model, meta) =
        found.ok_or("A selected agent is no longer available.")?;
    let meta = serde_json::from_str(&meta)
        .map_err(|_| "OpenRust could not read the selected agent profile.")?;
    Ok(AgentProfile {
        name,
        workspace,
        provider,
        model,
        meta,
    })
}

fn export_memories(store: &Store, id: &str) -> Result<Vec<Value>, String> {
    let db = store.db();
    let selections: HashMap<_, _> = crate::memories::list_selections(&db, id)
        .map_err(|e| e.message())?
        .into_iter()
        .filter(|selection| selection.user_controlled)
        .map(|selection| (selection.memory_id, selection.inclusion))
        .collect();
    Ok(crate::memories::list(&db, id)
        .map_err(|e| e.message())?
        .into_iter()
        .take(512)
        .map(|memory| {
            let mut value = json!({ "text": memory.text });
            if let Some(inclusion) = selections.get(&memory.id)
                && matches!(inclusion.as_str(), "essential" | "searchable")
            {
                value["inclusion"] = json!(inclusion);
            }
            value
        })
        .collect())
}

fn routine_wire(routine: &crate::routines::Routine) -> Value {
    let mut value = json!({
        "key": routine.id, "name": routine.name, "instruction": routine.instruction,
        "active": routine.active, "timezone": routine.timezone, "schedule": routine.schedule,
        "limitPolicy": routine.limit_policy, "missedPolicy": routine.missed_policy, "runIn": routine.run_in,
    });
    if let Some(check) = &routine.check_script {
        value["checkScript"] = json!(check);
    }
    value
}

fn archive_avatar(
    files: &mut Files,
    root: &Path,
    id: &str,
    prefix: &str,
    meta: &Map<String, Value>,
) -> Result<Option<String>, String> {
    let Some((version, mime)) = crate::agent_duplicate::avatar_of(meta) else {
        return Ok(None);
    };
    let Some(ext) = crate::agent_duplicate::extension(&mime) else {
        return Ok(None);
    };
    if !crate::paths::portable_relative(id) || id.contains('/') {
        return Ok(None);
    }
    let path = root
        .join("avatars")
        .join(id)
        .join(format!("{version}.{ext}"));
    if crate::skills::check_paths(root, &path).is_err() {
        return Ok(None);
    }
    let Some(meta) = regular_metadata(&path).map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    if !meta.is_file() || meta.len() > crate::agent_duplicate::AVATAR_BYTES as u64 {
        return Ok(None);
    }
    let name = format!("{prefix}/avatar.{ext}");
    files
        .register(name.clone(), root, &path, &meta)
        .map_err(|error| error.to_string())?;
    Ok(Some(name))
}

fn warn(warnings: &mut Vec<String>, message: impl AsRef<str>) {
    if warnings.len() < 200 {
        warnings.push(crate::js::slice(message.as_ref(), 500));
    }
}

fn prepare(
    store: &Store,
    root: &Path,
    input: &Options<'_>,
) -> Result<(Value, Files, Vec<String>), String> {
    const MAX_SKILLS: usize = 32;
    let mut files = Files::default();
    let mut warnings =
        vec!["Channels and event webhooks are not included in this OpenRust export.".into()];
    if input.server_preferences || input.channel_messages {
        warn(
            &mut warnings,
            "This export skips server preferences and channel messages.",
        );
    }
    if input.history {
        warn(
            &mut warnings,
            "Conversation history covers text from the main conversation. Attachments, tasks, events and routine runs are skipped.",
        );
    }
    if input.settings {
        warn(
            &mut warnings,
            "Settings cover sidebar folders for selected agents.",
        );
    }
    let reserved: HashSet<_> = input
        .ids
        .iter()
        .filter_map(|id| crate::agent_import::transfer::archive_key(&json!(id)).map(str::to_owned))
        .collect();
    let mut agents = Vec::with_capacity(input.ids.len());
    let mut exported_keys = HashMap::new();
    for (index, id) in input.ids.iter().enumerate() {
        let agent = selected_profile(store, id)?;
        let value = json!(id);
        let mut key = crate::agent_import::transfer::archive_key(&value).map(str::to_owned);
        if key.is_none() {
            let mut suffix = 0;
            loop {
                let fallback = format!("transfer-agent-{}-{suffix}", index + 1);
                if !reserved.contains(&fallback) {
                    key = Some(fallback);
                    break;
                }
                suffix += 1;
            }
        }
        let key = key.expect("validated or generated archive key");
        exported_keys.insert(*id, key.clone());
        let prefix = format!("agents/{key}");
        let ws = Path::new(&agent.workspace);
        let folder = format!("{prefix}/workspace");
        let workspace = if input.files && files.tree(ws, ws, &folder, workspace_path)? {
            Some(folder)
        } else {
            None
        };
        let mut skills = Vec::new();
        let inventory = skill_folders(ws).map_err(|error| error.to_string())?;
        if inventory.len() > MAX_SKILLS {
            warn(
                &mut warnings,
                format!("{}: only {MAX_SKILLS} skills fit.", agent.name),
            );
        }
        for (slug, entry) in inventory.into_iter().take(MAX_SKILLS) {
            let skill = format!("{prefix}/skills/{slug}");
            if files.tree(ws, &entry.path, &skill, transfer_path)? {
                for (child, path) in entry.children {
                    files.tree(ws, &path, &format!("{skill}/skills/{child}"), transfer_path)?;
                }
                skills.push(skill);
            }
        }
        let mut recurring = Vec::new();
        let mut once = Vec::new();
        for routine in crate::routines::list(store, id) {
            if crate::schedule::validate_stored(&routine.schedule, &routine.timezone).is_err() {
                warn(
                    &mut warnings,
                    format!(
                        "{}: a routine with an invalid schedule was omitted.",
                        agent.name
                    ),
                );
                continue;
            }
            let group = if routine.schedule["kind"] == "once" {
                &mut once
            } else {
                &mut recurring
            };
            if group.len() < 64 {
                group.push(routine_wire(&routine));
            }
        }
        let known = provider(&agent.provider);
        if !known {
            warn(
                &mut warnings,
                format!(
                    "{}: the provider is unavailable in the transfer format.",
                    agent.name
                ),
            );
        }
        let profile_value = |field: &str| agent.meta.get(field).unwrap_or(&Value::Null);
        let text =
            |field, max| crate::js::slice(profile_value(field).as_str().unwrap_or_default(), max);
        let model = if known && !agent.model.trim().is_empty() {
            crate::js::slice(&agent.model, 256)
        } else {
            "default".to_owned()
        };
        let avatar = archive_avatar(&mut files, root, id, &prefix, &agent.meta)?;
        let avatar_seed = profile_value("avatarSeed")
            .as_str()
            .filter(|value| crate::ob::valid_seed(value))
            .unwrap_or(&key);
        let mut entry = json!({
            "key": key, "name": crate::js::slice(&agent.name, 80), "title": text("title", 120),
            "description": text("description", 2000), "avatarSeed": avatar_seed,
            "avatarHue": avatar_hue(profile_value("avatarHue")), "avatar": avatar,
            "provider": if known { agent.provider.as_str() } else { "codex" }, "model": model,
            "reasoningEffort": profile_value("reasoningEffort").as_str().filter(|effort| reasoning_effort(effort)).unwrap_or("medium"),
            "notifications": profile_value("notifications").as_bool().unwrap_or(true),
            "skills": skills, "files": workspace, "routines": recurring, "memories": export_memories(store, id)?,
        });
        if !once.is_empty() {
            entry["oneTimeRoutines"] = json!(once);
        }
        if input.history
            && let Some(history) =
                super::history::export(&store.db(), id, &prefix, |name, value| {
                    files.json_entry(name, value)
                })?
        {
            entry["history"] = json!(history);
        }
        agents.push(entry);
    }
    let shared = if input.files && files.tree(root, &root.join("Shared"), "shared", shared_path)? {
        Some("shared")
    } else {
        None
    };
    let settings = if input.settings {
        super::settings::export(&store.db(), &exported_keys)?
    } else {
        Value::Null
    };
    Ok((
        json!({
            "format": "openbot-instance-transfer", "version": VERSION,
            "source": { "appVersion": BUILD_VERSION, "exportedAt": crate::ob::iso(crate::store::now_ms()) },
            "agents": agents, "settings": settings, "shared": shared, "signedIn": [],
        }),
        files,
        warnings,
    ))
}

fn shared_path(path: &str) -> bool {
    let top = path.split('/').next().unwrap_or_default();
    transfer_path(path)
        && !["data", "transfers", ".openbot"]
            .iter()
            .any(|name| top.eq_ignore_ascii_case(name))
}

fn open_checked(file: &ExportFile) -> io::Result<File> {
    crate::skills::check_paths(&file.root, &file.path).map_err(io::Error::other)?;
    let Some(metadata) = regular_metadata(&file.path)? else {
        return Err(io::Error::other(
            "A transfer file was removed or replaced by a link.",
        ));
    };
    if !metadata.is_file() || metadata.len() != file.bytes {
        return Err(io::Error::other(
            "A transfer file changed before it could be saved.",
        ));
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let input = options.open(&file.path)?;
    let opened = input.metadata()?;
    if !opened.is_file() || super::symlink(&opened) || opened.len() != file.bytes {
        return Err(io::Error::other(
            "A transfer file changed before it could be saved.",
        ));
    }
    Ok(input)
}

fn write_zip(path: &Path, manifest: &Value, files: &Files) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::other(
            "Choose an absolute destination for the transfer ZIP.",
        ));
    }
    let packed = serde_json::to_vec_pretty(manifest)?;
    if packed.len() > 64 * 1024 * 1024
        || files.expanded.saturating_add(packed.len() as u64) > ARCHIVE_BYTES
    {
        return Err(io::Error::other(LIMIT));
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| io::Error::other("Choose an absolute destination for the transfer ZIP."))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    let zip_options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut zip = ZipWriter::new(temp.as_file_mut());
    zip.start_file(MANIFEST, zip_options.unix_permissions(0o600))?;
    zip.write_all(&packed)?;
    for file in &files.entries {
        let mode = if file.executable { 0o700 } else { 0o600 };
        let source = open_checked(file)?;
        zip.start_file(&file.name, zip_options.unix_permissions(mode))?;
        if io::copy(&mut source.take(file.bytes + 1), &mut zip)? != file.bytes {
            return Err(io::Error::other(
                "A transfer file changed before it could be saved.",
            ));
        }
    }
    zip.finish()?;
    temp.as_file().sync_all()?;
    if temp.as_file().metadata()?.len() > ARCHIVE_BYTES {
        return Err(io::Error::other(LIMIT));
    }
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

impl Session {
    pub(super) fn save(
        &self,
        store: &Store,
        root: &Path,
        payload: &Value,
        pick: impl FnOnce() -> Option<PathBuf>,
    ) -> Result<Value, String> {
        let input = Options::parse(payload)?;
        let (manifest, files, warnings) = prepare(store, root, &input)?;
        let Some(path) = pick() else {
            return Ok(json!({ "saved": false, "fileName": null, "warnings": [] }));
        };
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| crate::js::len(name) <= 255)
            .ok_or("Invalid transfer ZIP filename.")?;
        let result = json!({ "saved": true, "fileName": file_name, "warnings": warnings });
        write_zip(&path, &manifest, &files)
            .map_err(|error| format!("OpenRust could not save the transfer ZIP: {error}"))?;
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
        Ok(result)
    }

    pub(super) fn show(&self, reveal: impl FnOnce(&Path)) -> Value {
        let path = self.last.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(path) = path
            && regular_metadata(&path).is_ok_and(|meta| meta.is_some_and(|meta| meta.is_file()))
        {
            reveal(&path);
        }
        Value::Null
    }
}

pub(super) fn pick(backend: &Backend, save: bool) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new().add_filter("OpenBot transfers", &["zip"]);
    if let Some(window) = backend
        .app
        .get()
        .and_then(|a| tauri::Manager::get_webview_window(a, "main"))
    {
        dialog = dialog.set_parent(&window);
    }
    if save {
        let date = Utc::now().format("%Y-%m-%d");
        dialog
            .set_directory(crate::workspace_files::downloads())
            .set_title("Save instance transfer")
            .set_file_name(format!("openbot-transfer-{date}.zip"))
            .save_file()
    } else {
        dialog.set_title("Choose instance transfer").pick_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_import::transfer;
    use crate::store::Agent;
    use std::fs;

    fn file(root: &Path, name: &str, body: &str) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn fixture(root: &Path) -> (Store, Value) {
        let store = Store::open(&root.join("fixture.sqlite")).unwrap();
        let workspace = root.join("Agents/source");
        for (name, text) in [
            ("notes/a.txt", "hello"),
            (".env.test", "synthetic env"),
            (".ssh/id_ed25519", "synthetic private material"),
            (".openbot/control.json", "synthetic bookkeeping"),
            (
                ".agents/skills/read-notes/SKILL.md",
                "---\nname: Read notes\ndescription: Reads notes.\n---\n",
            ),
        ] {
            file(&workspace, name, text);
        }
        file(root, "Shared/useful.txt", "shared fixture");
        file(
            root,
            "Shared/Data/settings.sqlite",
            "synthetic shared table",
        );
        file(
            root,
            "Shared/Transfers/attachment.bin",
            "synthetic attachment",
        );
        store
            .insert_agent(&Agent {
                id: "source".into(),
                name: "Source".into(),
                workspace: workspace.to_string_lossy().into_owned(),
                provider: "codex".into(),
                model: "gpt-fixture".into(),
                api_key: "synthetic provider key".into(),
                endpoint: "https://fixture.invalid".into(),
                command: "synthetic command".into(),
                meta: json!({ "title": "Fixture agent", "avatarSeed": "seed", "avatarHue": 30,
                "notifications": false, "environment": "synthetic custom environment" })
                .to_string(),
                ..Agent::default()
            })
            .unwrap();
        let db = store.db();
        crate::memories::create_manual(&db, "source", "A synthetic memory.").unwrap();
        crate::routines::insert_in(
            &db,
            &json!({
                "agentId":"source", "name":"Synthetic routine", "instruction":"Read fixture notes.",
                "active":true, "timezone":"UTC", "schedule":{"kind":"daily", "time":"09:30"},
            }),
            1_800_000_000_000,
        )
        .unwrap();
        drop(db);
        let request =
            json!({ "agentIds":["source"], "includeFiles":true, "includeSettings":false });
        (store, request)
    }

    #[test]
    fn exports_previews_and_applies_synthetic_data_without_overwriting() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (store, request) = fixture(root);
        let export = Session::default();
        assert_eq!(
            export.save(&store, root, &request, || None).unwrap(),
            json!({ "saved": false, "fileName": null, "warnings": [] })
        );
        export.show(|_| panic!("nothing was saved"));
        let path = root.join("fixture.zip");
        assert_eq!(
            export
                .save(&store, root, &request, || Some(path.clone()))
                .unwrap()["fileName"],
            "fixture.zip"
        );
        export.show(|file| assert_eq!(file, &path));
        let saved = fs::read(&path).unwrap();
        assert!(
            export
                .save(&store, root, &request, || Some(path.clone()))
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), saved);

        let mut zip = zip::ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let names: HashSet<_> = zip.file_names().collect();
        assert_eq!(
            names,
            HashSet::from([
                MANIFEST,
                "agents/source/workspace/notes/a.txt",
                "agents/source/skills/read-notes/SKILL.md",
                "shared/useful.txt",
            ])
        );
        let mut manifest = String::new();
        zip.by_name(MANIFEST)
            .unwrap()
            .read_to_string(&mut manifest)
            .unwrap();
        assert!(!manifest.contains("synthetic provider key"));
        assert!(!manifest.contains("fixture.invalid"));
        assert!(!manifest.contains("synthetic command"));
        assert!(!manifest.contains("synthetic custom environment"));
        let manifest: Value = serde_json::from_str(&manifest).unwrap();
        assert_eq!(manifest["agents"][0]["routines"][0]["active"], true);
        assert_eq!(manifest["agents"][0]["provider"], "codex");

        let import = transfer::Session::default();
        assert!(import.choose(&store, || None).unwrap().is_null());
        let preview = import.choose(&store, || Some(path.clone())).unwrap();
        assert_eq!(preview["hasSettings"], false);
        assert_eq!(preview["agents"][0]["memoryCount"], 1);
        assert_eq!(preview["agents"][0]["routineCount"], 1);
        assert_eq!(preview["agents"][0]["skillCount"], 1);
        assert_eq!(preview["agents"][0]["fileBytes"], 5);
        assert_eq!(preview["agents"][0]["nameExists"], true);
        let apply = json!({ "token":preview["token"], "keys":["source"], "includeSettings":false });
        let (ids, fresh) = import.apply_fixture(&store, root, &apply).unwrap();
        assert!(fresh);
        let id = &ids[0];
        let imported = store.agent(id).unwrap();
        assert_ne!(id, "source");
        assert!(imported.api_key.is_empty());
        assert_eq!(
            store.agent("source").unwrap().api_key,
            "synthetic provider key"
        );
        assert_eq!(
            fs::read_to_string(root.join("Agents/source/notes/a.txt")).unwrap(),
            "hello"
        );
        let workspace = Path::new(&imported.workspace);
        assert_eq!(
            fs::read_to_string(workspace.join("notes/a.txt")).unwrap(),
            "hello"
        );
        assert!(
            workspace
                .join("imported-skills/1/read-notes/SKILL.md")
                .is_file()
        );
        assert_eq!(
            crate::memories::list(&store.db(), id).unwrap()[0].text,
            "A synthetic memory."
        );
        assert!(!crate::routines::list(&store, id)[0].active);
        assert_eq!(
            import.apply_fixture(&store, root, &apply).unwrap(),
            (ids, false)
        );
    }

    #[test]
    fn refuses_discarded_and_changed_zips_and_wrong_manifest_type() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (store, request) = fixture(root);
        let path = root.join("fixture.zip");
        Session::default()
            .save(&store, root, &request, || Some(path.clone()))
            .unwrap();
        let import = transfer::Session::default();
        let preview = import.choose(&store, || Some(path.clone())).unwrap();
        let apply = json!({ "token":preview["token"], "keys":["source"], "includeSettings":false });
        import.discard(&preview["token"]).unwrap();
        assert!(import.apply_fixture(&store, root, &apply).is_err());
        let preview = import.choose(&store, || Some(path.clone())).unwrap();
        let apply = json!({ "token":preview["token"], "keys":["source"], "includeSettings":false });

        let replacement = root.join("wrong-type.zip");
        write_zip(
            &replacement,
            &json!({ "format":"openbot-agent-import", "version":1 }),
            &Files::default(),
        )
        .unwrap();
        assert!(import.choose(&store, || Some(replacement.clone())).is_err());
        fs::copy(replacement, &path).unwrap();
        assert!(
            import
                .apply_fixture(&store, root, &apply)
                .unwrap_err()
                .contains("changed after preview")
        );
        assert_eq!(store.agents().len(), 1);
    }

    fn conversation_fixture(store: &Store) {
        let db = store.db();
        db.execute_batch(
            "INSERT INTO messages(agent_id, role, author, content, created_at, ext_id, reply_to)
             VALUES ('source','user','','First fixture message',1736010000000,'original-first',NULL),
                    ('source','assistant','','Fixture reply',1736010060000,'original-second','original-first'),
                    ('source','tool','','Tool details stay local',1736010120000,'original-tool',NULL);",
        ).unwrap();
    }

    fn add_folders(store: &Store, assignment: &str) {
        use crate::sidebar_layout::{self, Action, Layout};
        let agents = vec![assignment.to_owned()];
        let parent = sidebar_layout::apply(
            &Layout::default(),
            &Action::Create {
                name: "Transfer Group".into(),
                agent: None,
                parent: None,
            },
            &agents,
        )
        .unwrap()
        .unwrap();
        let layout = sidebar_layout::apply(
            &parent,
            &Action::Create {
                name: "Project Notes".into(),
                agent: Some(assignment.into()),
                parent: Some(parent.sections[0].id.clone()),
            },
            &agents,
        )
        .unwrap()
        .unwrap();
        sidebar_layout::save_in(&store.db(), &layout).unwrap();
    }

    #[test]
    fn history_and_sidebar_roundtrip_restores_new_agents_and_preserves_existing_rows() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("source-data");
        fs::create_dir(&root).unwrap();
        let (source, mut request) = fixture(&root);
        conversation_fixture(&source);
        add_folders(&source, "source");
        request["includeHistory"] = json!(true);
        request["includeSettings"] = json!(true);
        let path = temp.path().join("portable.zip");
        Session::default()
            .save(&source, &root, &request, || Some(path.clone()))
            .unwrap();
        let mut zip = zip::ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let mut contents = String::new();
        zip.by_name(MANIFEST)
            .unwrap()
            .read_to_string(&mut contents)
            .unwrap();
        let manifest: Value = serde_json::from_str(&contents).unwrap();
        assert_eq!(
            manifest["agents"][0]["history"],
            "agents/source/history/index.json"
        );
        assert_eq!(
            manifest["settings"]["sidebarSections"][1]["parent"],
            "Transfer Group"
        );
        assert_eq!(
            manifest["settings"]["sidebarSections"][1]["agentKeys"],
            json!(["source"])
        );
        let mut index_bytes = String::new();
        zip.by_name("agents/source/history/index.json")
            .unwrap()
            .read_to_string(&mut index_bytes)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&index_bytes).unwrap()["threads"][0]["parts"],
            json!(["agents/source/history/chat-1-1.json"])
        );
        drop(zip);

        let destination = temp.path().join("destination-data");
        fs::create_dir(&destination).unwrap();
        let (store, _) = fixture(&destination);
        conversation_fixture(&store);
        add_folders(&store, "source");
        let untouched = crate::sidebar_layout::transfer_layout(&store.db()).unwrap();
        let import = transfer::Session::default();
        let preview = import.choose(&store, || Some(path.clone())).unwrap();
        assert_eq!(preview["hasSettings"], true);
        let input = json!({ "token":preview["token"], "keys":["source"], "includeSettings":true });
        let (ids, _) = import.apply_fixture(&store, &destination, &input).unwrap();
        let messages = store.messages(&ids[0], 10);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].content, "First fixture message");
        assert_eq!(messages[0].created_at, 1_736_010_000_000);
        assert_eq!(messages[1].reply_to, messages[0].ext_id);
        assert_ne!(messages[0].ext_id.as_deref(), Some("original-first"));
        assert_eq!(store.messages("source", 10).len(), 3);
        let layout = crate::sidebar_layout::transfer_layout(&store.db()).unwrap();
        assert_eq!(layout.sections, untouched.sections);
        assert_eq!(layout.assigned("source"), untouched.assigned("source"));
        assert_eq!(layout.assigned(&ids[0]), untouched.assigned("source"));
        assert_eq!(
            import.apply_fixture(&store, &destination, &input).unwrap(),
            (ids, false)
        );
    }

    #[test]
    fn history_write_failure_rolls_back_and_can_retry_with_the_same_preview() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let (store, mut request) = fixture(root);
        conversation_fixture(&store);
        request["includeHistory"] = json!(true);
        let path = root.join("retry.zip");
        Session::default()
            .save(&store, root, &request, || Some(path.clone()))
            .unwrap();
        let import = transfer::Session::default();
        let preview = import.choose(&store, || Some(path)).unwrap();
        let apply = json!({ "token":preview["token"], "keys":["source"], "includeSettings":false });
        store.db().execute_batch(
            "CREATE TRIGGER fail_history BEFORE INSERT ON messages WHEN NEW.agent_id <> 'source'
             BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;",
        ).unwrap();
        assert!(
            import
                .apply_fixture(&store, root, &apply)
                .unwrap_err()
                .contains("synthetic write failure")
        );
        assert_eq!(store.agents().len(), 1);
        assert_eq!(store.messages("source", 10).len(), 3);
        assert_eq!(fs::read_dir(root.join("Agents")).unwrap().count(), 1);
        store
            .db()
            .execute_batch("DROP TRIGGER fail_history;")
            .unwrap();
        let (ids, fresh) = import.apply_fixture(&store, root, &apply).unwrap();
        assert!(fresh);
        assert_eq!(store.messages(&ids[0], 10).len(), 2);
    }
}
