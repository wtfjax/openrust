//! Preview and apply a local OpenBot agent export.

mod apply;
mod archive;
mod export_skill;
mod hermes;
mod journal;
pub(crate) mod transfer;
pub(crate) use journal::SCHEMA;

#[cfg(test)]
use self::archive::MAX_ARCHIVE_BYTES;
use self::archive::{Archive, Kind, MANIFEST};
use crate::agent_templates::{
    AGENT_DESCRIPTION_LIMIT, AGENT_NAME_LIMIT, AGENT_TITLE_LIMIT, ROUTINE_INSTRUCTION_LIMIT,
    ROUTINE_NAME_LIMIT, bounded, required,
};
use crate::ipc::Backend;
use crate::ob::LOCAL_SERVER;
use crate::paths::portable_relative;
use crate::store::{Store, now_ms};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
const PREVIEW_AVATAR_BYTES: u64 = 8 * 1024 * 1024;
const MAX_AGENTS: usize = 500;
const MAX_CHANNELS: usize = 100;
const MAX_SKILLS: usize = 32;
const MAX_ROUTINES: usize = 64;
const MAX_MEMORY_TEXT: usize = 500;
const MAX_CHANNEL_MEMORIES: usize = 32;
const MAX_WARNINGS: usize = 200;
const WARNING_LENGTH: usize = 500;
#[derive(Default)]
pub(crate) struct PreviewSession {
    active: Mutex<Option<Staged>>,
    hermes: hermes::Session,
}

struct Staged {
    path: PathBuf,
    token: String,
    fingerprint: [u8; 32],
}

struct Target {
    names: HashSet<String>,
    memory_limit: usize,
}

fn warning(warnings: &mut Vec<String>, text: impl AsRef<str>) {
    if warnings.len() < MAX_WARNINGS {
        warnings.push(crate::js::slice(text.as_ref(), WARNING_LENGTH));
    }
}

fn key(value: &Value) -> Option<&str> {
    let key = bounded(value, 64)?;
    let alphanumeric = |ch: u8| ch.is_ascii_lowercase() || ch.is_ascii_digit();
    (key.bytes().next().is_some_and(alphanumeric)
        && key.bytes().next_back().is_some_and(alphanumeric)
        && key.bytes().all(|ch| alphanumeric(ch) || ch == b'-'))
    .then_some(key)
}

fn name(value: &Value, max: usize) -> Option<&str> {
    value
        .as_str()
        .map(crate::js::trim)
        .filter(|value| !value.is_empty() && crate::js::len(value) <= max)
}

fn array(value: Option<&Value>) -> Option<&[Value]> {
    match value {
        None => Some(&[]),
        Some(Value::Array(items)) => Some(items),
        _ => None,
    }
}

fn optional_text(value: &Value, limit: usize) -> Option<&str> {
    if value.is_null() {
        Some("")
    } else {
        bounded(value, limit)
    }
}

fn relative<'a>(value: &'a Value, agent_key: &str) -> Result<Option<&'a str>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let path = value
        .as_str()
        .map(|path| path.trim_end_matches('/'))
        .filter(|path| portable_relative(path) && path.starts_with(&format!("agents/{agent_key}/")))
        .ok_or_else(|| format!("Agent \"{agent_key}\" has an invalid archive path."))?;
    Ok(Some(path))
}

fn routine_count(values: &[Value], owner: &str, warnings: &mut Vec<String>) -> usize {
    let mut valid = 0;
    let anchor = crate::schedule::iso(now_ms());
    for (index, routine) in values.iter().enumerate() {
        if valid == MAX_ROUTINES {
            warning(
                warnings,
                format!("{owner}: only {MAX_ROUTINES} routines fit."),
            );
            break;
        }
        if routine_fields(routine, &anchor).is_some() {
            valid += 1;
        } else {
            warning(
                warnings,
                format!("{owner}: routine {} is invalid and was skipped.", index + 1),
            );
        }
    }
    valid
}

fn routine_fields<'a>(routine: &'a Value, anchor: &str) -> Option<(&'a str, &'a str, Value)> {
    let mut schedule = routine["schedule"].clone();
    if schedule["kind"] == "interval" && schedule.get("anchorAt").is_none() {
        schedule["anchorAt"] = json!(anchor);
    }
    crate::schedule::Schedule::parse(&schedule)?;
    Some((
        name(&routine["name"], ROUTINE_NAME_LIMIT)?,
        required(&routine["instruction"], ROUTINE_INSTRUCTION_LIMIT)?,
        schedule,
    ))
}

fn memory_count(values: &[Value], owner: &str, limit: usize, warnings: &mut Vec<String>) -> usize {
    let kept = values
        .iter()
        .filter(|value| name(value, MAX_MEMORY_TEXT).is_some())
        .count();
    if kept < values.len() {
        warning(
            warnings,
            format!(
                "{owner}: {} invalid or oversized memories were skipped.",
                values.len() - kept
            ),
        );
    }
    if kept > limit {
        warning(warnings, format!("{owner}: only {limit} memories fit."));
    }
    kept.min(limit)
}

fn avatar_url(
    archive: &mut Archive<impl Read + Seek>,
    path: &str,
    remaining_bytes: &mut u64,
) -> Result<Option<String>, String> {
    let limit = (*remaining_bytes).min(crate::agent_duplicate::AVATAR_BYTES as u64);
    let Some(bytes) = archive.read(path, limit)? else {
        return Ok(None);
    };
    let mime = avatar_mime(&bytes);
    Ok(mime.map(|mime| {
        *remaining_bytes -= bytes.len() as u64;
        format!("data:{mime};base64,{}", STANDARD.encode(bytes))
    }))
}

fn avatar_mime(bytes: &[u8]) -> Option<&'static str> {
    ["image/png", "image/jpeg", "image/webp"]
        .into_iter()
        .find(|mime| crate::agent_duplicate::valid_image(mime, bytes))
}

fn preview_agent(
    archive: &mut Archive<impl Read + Seek>,
    agent: &Value,
    agent_key: &str,
    target: &Target,
    avatar_bytes: &mut u64,
    warnings: &mut Vec<String>,
) -> Result<Value, String> {
    let invalid = |field| format!("Agent \"{agent_key}\" has an invalid {field}.");
    let name = name(&agent["name"], AGENT_NAME_LIMIT).ok_or_else(|| invalid("name"))?;
    let title =
        optional_text(&agent["title"], AGENT_TITLE_LIMIT).ok_or_else(|| invalid("title"))?;
    let description = bounded(&agent["description"], AGENT_DESCRIPTION_LIMIT)
        .ok_or_else(|| invalid("description"))?;
    let skills = array(agent.get("skills"))
        .filter(|skills| skills.len() <= MAX_SKILLS)
        .ok_or_else(|| invalid("skill list"))?;
    for skill in skills {
        let path = relative(skill, agent_key)?.ok_or_else(|| invalid("skill path"))?;
        if !archive.contains(&format!("{path}/SKILL.md")) {
            return Err(format!(
                "{name}: the archive is missing the referenced SKILL.md."
            ));
        }
    }
    let files = relative(&agent["files"], agent_key)?;
    let (file_count, file_bytes) = files.map_or((0, 0), |path| archive.files_below(path));
    let avatar = match relative(&agent["avatar"], agent_key)? {
        Some(path) => {
            let image = avatar_url(archive, path, avatar_bytes)?;
            if image.is_none() {
                warning(
                    warnings,
                    format!("{name}: the avatar is unavailable, invalid or too large."),
                );
            }
            image
        }
        None => None,
    };
    let routines = array(agent.get("routines")).ok_or_else(|| invalid("routine list"))?;
    let memories = array(agent.get("memories")).ok_or_else(|| invalid("memory list"))?;
    Ok(json!({
        "key": agent_key, "name": name, "title": title, "description": description,
        "avatarUrl": avatar, "skillCount": skills.len(),
        "routineCount": routine_count(routines, name, warnings),
        "memoryCount": memory_count(memories, name, target.memory_limit, warnings),
        "fileCount": file_count, "fileBytes": file_bytes,
        "nameExists": target.names.contains(&name.to_lowercase()),
    }))
}

fn preview_channel(
    channel: &Value,
    channel_key: &str,
    agents: &HashSet<&str>,
    warnings: &mut Vec<String>,
) -> Result<Option<Value>, String> {
    let invalid = |field| format!("Channel \"{channel_key}\" has an invalid {field}.");
    let name = name(&channel["name"], AGENT_NAME_LIMIT).ok_or_else(|| invalid("name"))?;
    let title =
        optional_text(&channel["title"], AGENT_TITLE_LIMIT).ok_or_else(|| invalid("title"))?;
    optional_text(&channel["instructions"], AGENT_DESCRIPTION_LIMIT)
        .ok_or_else(|| invalid("instructions"))?;
    let members = channel["members"]
        .as_array()
        .filter(|items| items.len() <= MAX_AGENTS)
        .ok_or_else(|| invalid("member list"))?;
    let mut seen = HashSet::new();
    let known: Vec<&str> = members
        .iter()
        .filter_map(Value::as_str)
        .filter(|member| agents.contains(member) && seen.insert(*member))
        .collect();
    if known.len() != members.len() {
        warning(
            warnings,
            format!("{name}: unknown or duplicate members were skipped."),
        );
    }
    let lead = channel["lead"]
        .as_str()
        .filter(|member| known.contains(member));
    if lead.is_none() && !channel["lead"].is_null() {
        warning(
            warnings,
            format!("{name}: the leader is not in the member list."),
        );
    }
    let routines = array(channel.get("routines")).ok_or_else(|| invalid("routine list"))?;
    let memories = array(channel.get("memories")).ok_or_else(|| invalid("memory list"))?;
    let routine_count = routine_count(routines, name, warnings);
    let memory_count = memory_count(memories, name, MAX_CHANNEL_MEMORIES, warnings);
    if known.is_empty() {
        warning(
            warnings,
            format!("{name}: the channel was skipped because it has no known members."),
        );
        return Ok(None);
    }
    Ok(Some(json!({
        "key": channel_key, "name": name, "title": title, "memberKeys": known, "leadKey": lead,
        "routineCount": routine_count, "memoryCount": memory_count,
    })))
}

fn read_manifest(archive: &mut Archive<impl Read + Seek>) -> Result<Value, String> {
    let bytes = archive
        .read(MANIFEST, MANIFEST_BYTES)?
        .ok_or("openbot-import.json exceeds 64 MiB.")?;
    // TextDecoder accepts a UTF-8 BOM at the start of a JSON manifest.
    let json = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let manifest: Value =
        serde_json::from_slice(json).map_err(|_| "openbot-import.json is invalid JSON.")?;
    if manifest["format"] != "openbot-agent-import" || manifest["version"].as_f64() != Some(1.0) {
        return Err("The ZIP must contain an openbot-agent-import version 1 manifest.".into());
    }
    Ok(manifest)
}

fn preview(
    archive: &mut Archive<impl Read + Seek>,
    manifest: &Value,
    target: &Target,
    token: &str,
) -> Result<Value, String> {
    let agents = manifest["agents"]
        .as_array()
        .filter(|agents| (1..=MAX_AGENTS).contains(&agents.len()))
        .ok_or("The ZIP must contain between 1 and 500 agents.")?;
    let channels = array(manifest.get("channels"))
        .filter(|channels| channels.len() <= MAX_CHANNELS)
        .ok_or("The ZIP can contain at most 100 channels.")?;
    let mut warnings = Vec::new();
    if archive.skipped != 0 {
        warning(
            &mut warnings,
            format!("{} excluded file entries were skipped.", archive.skipped),
        );
    }
    let mut agent_keys = HashSet::new();
    let mut shown_agents = Vec::with_capacity(agents.len());
    let mut avatar_bytes = PREVIEW_AVATAR_BYTES;
    for agent in agents {
        let id = key(&agent["key"]).ok_or("The ZIP contains an invalid agent key.")?;
        if !agent_keys.insert(id) {
            return Err(format!("Two agents use the key \"{id}\"."));
        }
        shown_agents.push(preview_agent(
            archive,
            agent,
            id,
            target,
            &mut avatar_bytes,
            &mut warnings,
        )?);
    }
    let mut channel_keys = HashSet::new();
    let mut shown_channels = Vec::with_capacity(channels.len());
    for channel in channels {
        let id = key(&channel["key"]).ok_or("The ZIP contains an invalid channel key.")?;
        if !channel_keys.insert(id) {
            return Err(format!("Two channels use the key \"{id}\"."));
        }
        if let Some(channel) = preview_channel(channel, id, &agent_keys, &mut warnings)? {
            shown_channels.push(channel);
        }
    }
    let source = &manifest["source"];
    let app = bounded(&source["app"], 64)
        .filter(|app| !app.is_empty())
        .unwrap_or("unknown");
    let exported_at = bounded(&source["exportedAt"], 64)
        .filter(|date| crate::schedule::parse_instant(date).is_some());
    Ok(json!({
        "token": token, "sourceApp": app, "exportedAt": exported_at,
        "agents": shown_agents, "channels": shown_channels, "warnings": warnings,
    }))
}

fn snapshot(path: &Path) -> Result<(Archive<File>, [u8; 32]), String> {
    snapshot_for(path, Kind::AgentImport)
}

fn snapshot_for(path: &Path, kind: Kind) -> Result<(Archive<File>, [u8; 32]), String> {
    let is_file = match kind {
        Kind::AgentImport => std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file()),
        Kind::InstanceTransfer => std::fs::symlink_metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && !crate::skills::symlink(&metadata)),
    };
    if !is_file {
        return Err("Choose an agent export ZIP file.".into());
    }
    let file = std::fs::File::open(path).map_err(|_| "The agent export could not be opened.")?;
    let metadata = file
        .metadata()
        .map_err(|_| "The agent export could not be opened.")?;
    let limit = kind.bytes();
    let too_large = match kind {
        Kind::AgentImport => "Choose an agent export ZIP file of up to 500 MiB.",
        Kind::InstanceTransfer => "The selected transfer ZIP exceeds the archive size limit.",
    };
    if !metadata.is_file() || metadata.len() > limit {
        return Err(too_large.into());
    }
    // Parse and extract from the same private bytes even if the source file changes mid-read.
    let mut copy = tempfile::tempfile().map_err(|error| error.to_string())?;
    let mut source = file.take(limit + 1);
    let mut hash = Sha256::new();
    let mut length = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = source
            .read(&mut buffer)
            .map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        length += read as u64;
        if length > limit {
            return Err(too_large.into());
        }
        let bytes = &buffer[..read];
        hash.update(bytes);
        copy.write_all(bytes).map_err(|error| error.to_string())?;
    }
    let archive = match kind {
        Kind::AgentImport => Archive::new(copy, length)?,
        Kind::InstanceTransfer => Archive::with_kind(copy, length, kind)?,
    };
    Ok((archive, hash.finalize().into()))
}

fn target(store: &Store) -> Target {
    Target {
        names: store
            .agents()
            .into_iter()
            .map(|agent| agent.name.to_lowercase())
            .collect(),
        memory_limit: crate::memories::limit(&store.db()).max(0) as usize,
    }
}

fn choose_file(backend: &Backend) -> Option<PathBuf> {
    let pt = crate::tray::portuguese_in(&backend.store);
    let mut dialog = rfd::FileDialog::new()
        .set_title(if pt {
            "Escolher pacote de agentes"
        } else {
            "Choose agent export"
        })
        .add_filter(
            if pt {
                "Pacotes de agentes"
            } else {
                "Agent exports"
            },
            &["zip"],
        );
    if let Some(window) = backend
        .app
        .get()
        .and_then(|app| tauri::Manager::get_webview_window(app, "main"))
    {
        dialog = dialog.set_parent(&window);
    }
    dialog.pick_file()
}

fn local_scope(arg: &Value) -> Result<(), String> {
    match arg.get("serverId").and_then(Value::as_str) {
        Some(LOCAL_SERVER) => Ok(()),
        Some(_) => Err("ZIP agent import is only available on the local server.".into()),
        None => Err("serverId is required.".into()),
    }
}

impl PreviewSession {
    fn handle(
        &self,
        store: &Store,
        root: &Path,
        channel: &str,
        arg: &Value,
        pick: impl FnOnce() -> Option<PathBuf>,
        applied: impl FnOnce(apply::Receipt, bool) -> Value,
    ) -> Option<Result<Value, String>> {
        Some(match channel {
            // coverage-partial: agent-import:choose — prévia e validação de ZIP local, sem upload remoto.
            "agent-import:choose" => local_scope(arg).and_then(|()| {
                let mut active = self
                    .active
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let Some(path) = pick() else {
                    return Ok(Value::Null);
                };
                *active = None;
                let token = uuid::Uuid::new_v4().to_string();
                let (mut archive, fingerprint) = snapshot(&path)?;
                let manifest = read_manifest(&mut archive)?;
                let result = preview(&mut archive, &manifest, &target(store), &token)?;
                *active = Some(Staged {
                    path,
                    token,
                    fingerprint,
                });
                Ok(result)
            }),
            // coverage-partial: agent-import:discard — encerra a prévia local, sem sessão de upload remoto.
            "agent-import:discard" => local_scope(arg).and_then(|()| {
                let token = required(&arg["payload"], 128).ok_or("token is required.")?;
                let mut active = self
                    .active
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if active.as_ref().is_some_and(|slot| slot.token == token) {
                    *active = None;
                }
                Ok(Value::Null)
            }),
            // coverage-partial: agent-import:apply — ZIP local; habilidades ficam em arquivo, rotinas ficam pausadas e servidores remotos seguem pendentes.
            "agent-import:apply" => local_scope(arg).and_then(|()| {
                let input = apply::Input::parse(&arg["payload"])?;
                let mut active = self
                    .active
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let (receipt, fresh) = apply::run(store, root, active.as_ref(), &input)?;
                if active
                    .as_ref()
                    .is_some_and(|slot| slot.token == input.token)
                {
                    *active = None;
                }
                Ok(applied(receipt, fresh))
            }),
            _ => return None,
        })
    }

    pub(crate) fn dispatch(
        &self,
        backend: &Backend,
        channel: &str,
        arg: &Value,
    ) -> Option<Result<Value, String>> {
        if let Some(result) = export_skill::dispatch(backend, channel, arg) {
            return Some(result);
        }
        if let Some(result) = self.hermes.dispatch(backend, channel, arg) {
            return Some(result);
        }
        self.handle(
            &backend.store,
            &crate::paths::root(),
            channel,
            arg,
            || choose_file(backend),
            |receipt, fresh| receipt.response(backend, fresh),
        )
    }
}

pub(crate) fn recover(store: &Store) {
    if let Err(error) = apply::recover(store, &crate::paths::root()) {
        eprintln!("[agent-import] {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/agent-import-preview.json")).unwrap()
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            writer
                .start_file(
                    *name,
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn fixture_zip(fixture: &Value, manifest: &Value) -> Vec<u8> {
        let manifest = manifest.to_string();
        let avatar = STANDARD
            .decode(fixture["avatar"].as_str().unwrap())
            .unwrap();
        zip_bytes(&[
            ("bundle/openbot-import.json", manifest.as_bytes()),
            ("bundle/agents/demo/skill/SKILL.md", b"An example skill"),
            ("bundle/agents/demo/avatar.png", &avatar),
            ("bundle/agents/demo/files/note.txt", b"note"),
            (
                "bundle/agents/demo/files/node_modules/ignored.txt",
                b"ignored",
            ),
        ])
    }

    fn open_zip(bytes: Vec<u8>) -> Result<Archive<Cursor<Vec<u8>>>, String> {
        let size = bytes.len() as u64;
        Archive::new(Cursor::new(bytes), size)
    }

    fn target() -> Target {
        Target {
            names: HashSet::from(["existing name".to_owned()]),
            memory_limit: 2,
        }
    }

    fn preview_fixture(
        mut archive: Archive<Cursor<Vec<u8>>>,
        token: &str,
    ) -> Result<Value, String> {
        let manifest = read_manifest(&mut archive)?;
        preview(&mut archive, &manifest, &target(), token)
    }

    #[test]
    fn previews_wrapped_zip_using_the_upstream_response_fixture() {
        let expected = fixture();
        let archive = open_zip(fixture_zip(&expected, &expected["manifest"])).unwrap();
        assert_eq!(
            preview_fixture(archive, "fixture-preview").unwrap(),
            expected["preview"]
        );
    }

    #[test]
    fn rejects_device_traversal_collisions_and_symlinks() {
        for invalid in [
            "../evil",
            "agents/demo/../../evil",
            "C:/outside",
            "agents/demo/aux.txt",
            "agents/demo/file.txt:alternate",
            "agents/demo/folder. /file.txt",
            "agents/demo/backup.zip",
        ] {
            assert!(
                open_zip(zip_bytes(&[(MANIFEST, b"{}"), (invalid, b"x")])).is_err(),
                "{invalid}"
            );
        }
        assert!(
            open_zip(zip_bytes(&[
                (MANIFEST, b"{}"),
                ("agents/demo/docs", b"file"),
                ("agents/demo/DOCS/note", b"x"),
            ]))
            .is_err()
        );
        assert!(
            open_zip(zip_bytes(&[
                (MANIFEST, b"{}"),
                ("agents/demo/Note.txt", b"x"),
                ("agents/demo/note.txt", b"y"),
            ]))
            .is_err()
        );
        let mut duplicate = zip_bytes(&[(MANIFEST, b"{}"), ("one.txt", b"x"), ("two.txt", b"y")]);
        let copies: Vec<usize> = duplicate
            .windows(7)
            .enumerate()
            .filter_map(|(at, bytes)| (bytes == b"two.txt").then_some(at))
            .collect();
        for at in copies {
            duplicate[at..at + 7].copy_from_slice(b"one.txt");
        }
        assert!(open_zip(duplicate).is_err());
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(MANIFEST, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"{}").unwrap();
        writer
            .add_symlink(
                "agents/demo/link",
                "../outside",
                SimpleFileOptions::default(),
            )
            .unwrap();
        assert!(open_zip(writer.finish().unwrap().into_inner()).is_err());
    }

    #[test]
    fn rejects_file_size_overflow_and_bad_manifest_crc() {
        assert!(Archive::new(Cursor::new(Vec::<u8>::new()), MAX_ARCHIVE_BYTES + 1).is_err());
        let mut oversized = zip_bytes(&[(MANIFEST, b"{}")]);
        let central = oversized
            .windows(4)
            .position(|window| window == b"PK\x01\x02")
            .unwrap();
        oversized[central + 24..central + 28]
            .copy_from_slice(&((MAX_ARCHIVE_BYTES + 1) as u32).to_le_bytes());
        assert!(open_zip(oversized).is_err());

        let mut corrupt = zip_bytes(&[(MANIFEST, b"{}")]);
        let body = corrupt
            .windows(2)
            .position(|window| window == b"{}")
            .unwrap();
        corrupt[body] = b'[';
        let mut archive = open_zip(corrupt).unwrap();
        assert!(archive.read(MANIFEST, MANIFEST_BYTES).is_err());
        assert!(open_zip(b"not a ZIP".to_vec()).is_err());
    }

    #[test]
    fn accepts_a_bounded_zip64_directory() {
        let mut bytes = zip_bytes(&[(MANIFEST, b"{}")]);
        let mut end = bytes.split_off(bytes.len() - 22);
        let wide_offset = bytes.len() as u64;
        let directory_size = u32::from_le_bytes(end[12..16].try_into().unwrap()) as u64;
        let directory_start = u32::from_le_bytes(end[16..20].try_into().unwrap()) as u64;
        bytes.extend_from_slice(b"PK\x06\x06");
        bytes.extend_from_slice(&44u64.to_le_bytes());
        bytes.extend_from_slice(&45u16.to_le_bytes());
        bytes.extend_from_slice(&45u16.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&1u64.to_le_bytes());
        bytes.extend_from_slice(&1u64.to_le_bytes());
        bytes.extend_from_slice(&directory_size.to_le_bytes());
        bytes.extend_from_slice(&directory_start.to_le_bytes());
        bytes.extend_from_slice(b"PK\x06\x07");
        bytes.extend_from_slice(&0u32.to_le_bytes());
        bytes.extend_from_slice(&wide_offset.to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        end[8..20].fill(0xff);
        bytes.extend_from_slice(&end);
        let mut archive = open_zip(bytes).unwrap();
        assert_eq!(archive.read(MANIFEST, 2).unwrap(), Some(b"{}".to_vec()));
    }

    #[test]
    fn rejects_cross_agent_path_missing_skill_and_duplicate_manifest_keys() {
        let data = fixture();
        for (field, replacement) in [
            ("files", json!("agents/other/files")),
            ("avatar", json!("agents/demo/../other/avatar.png")),
            ("skills", json!(["agents/demo/missing"])),
        ] {
            let mut manifest = data["manifest"].clone();
            manifest["agents"][0][field] = replacement;
            let archive = open_zip(fixture_zip(&data, &manifest)).unwrap();
            assert!(preview_fixture(archive, "fixture").is_err(), "{field}");
        }
        let mut manifest = data["manifest"].clone();
        let duplicate = manifest["agents"][0].clone();
        manifest["agents"].as_array_mut().unwrap().push(duplicate);
        let archive = open_zip(fixture_zip(&data, &manifest)).unwrap();
        assert!(preview_fixture(archive, "fixture").is_err());
    }

    struct LocalFixture {
        store: Store,
        session: PreviewSession,
        path: PathBuf,
        original: Vec<u8>,
        root: tempfile::TempDir,
    }

    impl LocalFixture {
        fn new(manifest: &Value) -> Self {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("fixture.zip");
            let original = fixture_zip(&fixture(), manifest);
            std::fs::write(&path, &original).unwrap();
            let store = Store::open(&root.path().join("fixture.db")).unwrap();
            let existing = root.path().join("Agents").join("local");
            std::fs::create_dir_all(&existing).unwrap();
            std::fs::write(existing.join("existing.txt"), "keep").unwrap();
            store
                .insert_agent(&crate::store::Agent {
                    id: "local".into(),
                    name: "Existing Name".into(),
                    workspace: existing.to_string_lossy().into_owned(),
                    ..Default::default()
                })
                .unwrap();
            Self {
                root,
                store,
                session: PreviewSession::default(),
                path,
                original,
            }
        }

        fn request(
            &self,
            channel: &str,
            server: &str,
            payload: Value,
            pick: Option<PathBuf>,
        ) -> Result<Value, String> {
            self.session
                .handle(
                    &self.store,
                    self.root.path(),
                    channel,
                    &json!({ "serverId": server, "payload": payload }),
                    || pick,
                    |receipt, _| receipt.wire(Vec::new()),
                )
                .unwrap()
        }

        fn choose(&self) -> Value {
            self.request(
                "agent-import:choose",
                "local",
                Value::Null,
                Some(self.path.clone()),
            )
            .unwrap()
        }

        fn apply(&self, payload: Value) -> Result<Value, String> {
            self.request("agent-import:apply", "local", payload, None)
        }
    }

    fn selection(token: &Value) -> Value {
        json!({ "token": token, "keys": ["demo"], "channelKeys": ["review"] })
    }

    #[test]
    fn imports_profile_files_avatar_and_channel_without_activating_package_content() {
        let mut manifest = fixture()["manifest"].clone();
        manifest["channels"][0]["memories"] = json!(["Channel note"]);
        manifest["channels"][0]["routines"] = manifest["agents"][0]["routines"].clone();
        manifest["channels"][0]["lead"] = json!("demo");
        let fixture = LocalFixture::new(&manifest);
        let chosen = fixture.choose();
        assert_eq!(chosen["agents"][0]["nameExists"], true);
        let request = selection(&chosen["token"]);
        let result = fixture.apply(request.clone()).unwrap();
        assert_eq!(fixture.apply(request.clone()).unwrap(), result);
        assert!(
            fixture
                .apply(json!({ "token": chosen["token"], "keys": ["demo"], "channelKeys": [] }))
                .is_err()
        );

        let agents = fixture.store.agents();
        assert_eq!(agents.len(), 2);
        let agent = agents.iter().find(|agent| agent.id != "local").unwrap();
        assert_eq!(agent.name, "Existing Name");
        assert_eq!(agent.instructions, "Example instructions");
        let dir = Path::new(&agent.workspace);
        assert_eq!(
            std::fs::read(dir.join("imported/note.txt")).unwrap(),
            b"note"
        );
        assert!(dir.join("imported-skills/1/skill/SKILL.md").is_file());
        assert!(!dir.join(".agents/skills").exists());
        assert!(!dir.join("imported/node_modules").exists());
        assert!(!dir.join(".openrust-import-owner").exists());
        assert_eq!(
            std::fs::read(fixture.root.path().join("Agents/local/existing.txt")).unwrap(),
            b"keep"
        );
        assert_eq!(std::fs::read(&fixture.path).unwrap(), fixture.original);
        let meta = crate::ob::meta(agent);
        let version = meta["avatar"]["version"].as_str().unwrap();
        assert!(
            fixture
                .root
                .path()
                .join("avatars")
                .join(&agent.id)
                .join(format!("{version}.png"))
                .is_file()
        );
        assert_eq!(
            crate::memories::list(&fixture.store.db(), &agent.id).unwrap()[0].text,
            "Example note"
        );
        let routine = crate::routines::list(&fixture.store, &agent.id);
        assert_eq!(routine.len(), 1);
        assert!(!routine[0].active);
        assert!(routine[0].check_script.is_none());
        let channel = result["channels"][0]["id"].as_str().unwrap();
        let db = fixture.store.db();
        let record = crate::channels::get(&db, channel).unwrap().unwrap();
        assert_eq!(record["members"][0]["agentId"], agent.id);
        assert_eq!(record["leadAgentId"], agent.id);
        let note: String = db
            .query_row(
                "SELECT text FROM channel_memories WHERE channel_id=?1",
                [channel],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(note, "Channel note");
        let active: bool = db.query_row("SELECT json_extract(document, '$.active') FROM channel_routines WHERE channel_id=?1", [channel], |row| row.get(0)).unwrap();
        assert!(!active);
        drop(db);
        assert!(result["warnings"].to_string().contains("imported paused"));

        let reopened = Store::open(&fixture.root.path().join("fixture.db")).unwrap();
        let retried = apply::run(
            &reopened,
            fixture.root.path(),
            None,
            &apply::Input::parse(&request).unwrap(),
        )
        .unwrap();
        assert!(!retried.1);
        assert_eq!(retried.0.wire(Vec::new()), result);
        assert_eq!(reopened.agents().len(), 2);
    }

    #[test]
    fn verifies_scope_selections_limit_and_archive_fingerprint_before_importing() {
        let fixture = LocalFixture::new(&fixture()["manifest"]);
        assert!(
            fixture
                .request(
                    "agent-import:choose",
                    "remote",
                    Value::Null,
                    Some(fixture.path.clone())
                )
                .is_err()
        );
        let chosen = fixture.choose();
        let token = &chosen["token"];
        let request = selection(token);
        assert!(
            fixture
                .request("agent-import:choose", "local", Value::Null, None)
                .unwrap()
                .is_null()
        );
        assert!(
            fixture
                .request("agent-import:apply", "remote", request.clone(), None)
                .is_err()
        );
        for invalid in [
            json!({ "token": token, "keys": ["demo", "demo"], "channelKeys": [] }),
            json!({ "token": token, "keys": ["unknown"], "channelKeys": [] }),
            json!({ "token": token, "keys": ["demo"], "channelKeys": ["omitted"] }),
        ] {
            assert!(fixture.apply(invalid).is_err());
        }
        fixture
            .store
            .set_setting("host-agent-limit", r#"{"version":1,"limit":1}"#);
        assert!(
            fixture
                .apply(request.clone())
                .unwrap_err()
                .contains("up to 1")
        );
        fixture.store.delete_setting("host-agent-limit");
        let changed = self::fixture();
        let mut manifest = changed["manifest"].clone();
        manifest["source"]["app"] = json!("changed");
        std::fs::write(&fixture.path, fixture_zip(&changed, &manifest)).unwrap();
        assert!(
            fixture
                .apply(request.clone())
                .unwrap_err()
                .contains("changed after preview")
        );
        std::fs::write(&fixture.path, &fixture.original).unwrap();
        assert!(
            fixture
                .request("agent-import:discard", "local", token.clone(), None)
                .unwrap()
                .is_null()
        );
        assert!(fixture.apply(request).is_err());
        assert_eq!(fixture.store.agents().len(), 1);
    }

    #[test]
    fn rolls_back_published_folders_and_can_retry_the_same_preview() {
        let fixture = LocalFixture::new(&fixture()["manifest"]);
        let request = selection(&fixture.choose()["token"]);
        fixture
            .store
            .db()
            .execute_batch(
                "CREATE TRIGGER fail_receipt BEFORE UPDATE OF receipt ON agent_imports
             BEGIN SELECT RAISE(ABORT, 'fixture commit failure'); END;",
            )
            .unwrap();
        assert!(
            fixture
                .apply(request.clone())
                .unwrap_err()
                .contains("fixture commit failure")
        );
        assert_eq!(fixture.store.agents().len(), 1);
        assert_eq!(
            std::fs::read_dir(fixture.root.path().join("Agents"))
                .unwrap()
                .count(),
            1
        );
        assert_eq!(
            std::fs::read_dir(fixture.root.path().join("avatars"))
                .unwrap()
                .count(),
            0
        );
        let db = fixture.store.db();
        for table in [
            "channels",
            "routines",
            "projection_agent_memories",
            "agent_imports",
        ] {
            let count: i64 = db
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0, "{table}");
        }
        db.execute_batch("DROP TRIGGER fail_receipt;").unwrap();
        drop(db);
        assert!(fixture.apply(request).is_ok());
        assert_eq!(fixture.store.agents().len(), 2);
    }

    #[test]
    fn skips_channels_whose_selected_members_were_not_imported() {
        let mut manifest = fixture()["manifest"].clone();
        manifest["agents"].as_array_mut().unwrap().push(json!({
            "key": "other", "name": "Other", "description": "",
        }));
        let fixture = LocalFixture::new(&manifest);
        let token = fixture.choose()["token"].clone();
        let result = fixture
            .apply(json!({
                "token": token, "keys": ["other"], "channelKeys": ["review"],
            }))
            .unwrap();
        assert!(result["channels"].as_array().unwrap().is_empty());
        assert_eq!(result["skippedChannels"][0]["key"], "review");
        assert!(fixture.store.agent_by_name("Other").is_some());
        assert_eq!(fixture.store.agents().len(), 2);
    }
}
