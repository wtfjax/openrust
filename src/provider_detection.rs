//! Local ACP installation suggestions and the provider detection preference.

mod model_servers;

use crate::store::Store;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const KEY: &str = "value:provider-detection:get-settings";
const ENTRY_LENGTH: usize = 2048;
const ENTRIES: usize = 16;
const HIDDEN: usize = 64;
const COMMAND_LENGTH: usize = 1024;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Settings {
    enabled: bool,
    addresses: Vec<String>,
    folders: Vec<String>,
    hidden_ids: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            addresses: Vec::new(),
            folders: Vec::new(),
            hidden_ids: Vec::new(),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct SavedSettings {
    version: u32,
    settings: Settings,
}

impl SavedSettings {
    fn decode(raw: &str) -> Option<Settings> {
        let saved: Self = serde_json::from_str(raw).ok()?;
        let settings = saved.settings;
        let lists = [
            (&settings.addresses, ENTRIES),
            (&settings.folders, ENTRIES),
            (&settings.hidden_ids, HIDDEN),
        ];
        let valid = saved.version == 1
            && lists.iter().all(|(list, limit)| {
                list.len() <= *limit
                    && list
                        .iter()
                        .all(|entry| crate::js::len(entry) <= ENTRY_LENGTH)
            });
        valid.then_some(settings)
    }
}

fn load(db: &Connection) -> rusqlite::Result<Option<String>> {
    db.query_row("SELECT value FROM settings WHERE key=?1", [KEY], |row| {
        row.get(0)
    })
    .optional()
}

fn get_settings(store: &Store) -> Result<Settings, String> {
    let raw = load(&store.db()).map_err(|error| error.to_string())?;
    Ok(raw
        .as_deref()
        .and_then(SavedSettings::decode)
        .unwrap_or_default())
}

fn set_settings(store: &Store, input: &Value) -> Result<Value, String> {
    let settings = parse_settings(input)?;
    let db = store.db();
    if load(&db)
        .map_err(|error| error.to_string())?
        .is_some_and(|raw| SavedSettings::decode(&raw).is_none())
    {
        return Err(
            "The saved detection settings use an unsupported format and cannot be changed.".into(),
        );
    }
    let saved = SavedSettings {
        version: 1,
        settings,
    };
    let encoded = serde_json::to_string(&saved).map_err(|error| error.to_string())?;
    Store::set_setting_in(&db, KEY, &encoded).map_err(|error| error.to_string())?;
    Ok(json!(saved.settings))
}

fn parse_settings(input: &Value) -> Result<Settings, String> {
    Ok(Settings {
        enabled: input["enabled"]
            .as_bool()
            .ok_or("Invalid detection settings.")?,
        addresses: parse_list(&input["addresses"], ENTRIES, |entry| {
            crate::providers::openai::model_base_url(entry).is_some()
        })?,
        folders: parse_list(&input["folders"], ENTRIES, is_detection_folder)?,
        hidden_ids: parse_list(&input["hiddenIds"], HIDDEN, |entry| {
            entry.starts_with("models:") || entry.starts_with("agent:")
        })?,
    })
}

fn parse_list(
    input: &Value,
    limit: usize,
    valid: impl Fn(&str) -> bool,
) -> Result<Vec<String>, String> {
    let list = input.as_array().ok_or("The list is not a list.")?;
    let mut entries = Vec::new();
    for item in list {
        let item = item
            .as_str()
            .filter(|text| crate::js::len(text) <= ENTRY_LENGTH)
            .ok_or("A list entry is not valid text.")?;
        let item = crate::js::trim(item);
        if item.is_empty() {
            continue;
        }
        if !valid(item) {
            return Err("Detection entries must be HTTP or HTTPS addresses without credentials, absolute folders, or valid hidden item IDs.".into());
        }
        if !entries.iter().any(|entry| entry == item) {
            if entries.len() == limit {
                return Err("There are too many detection entries.".into());
            }
            entries.push(item.to_owned());
        }
    }
    Ok(entries)
}

fn is_detection_folder(value: &str) -> bool {
    !value.contains('\0')
        && (value == "~"
            || value.starts_with('/')
            || value.starts_with("~/")
            || matches!(value.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic()))
}

// ACP_AGENT_PRESETS (contracts/src/acp-agent-presets.ts). These are suggestions, so scan
// only fixed command names and never run the programs to identify them.
const ACP_PRESETS: &[(&str, &str, &[&str])] = &[
    ("goose", "Goose", &["acp"]),
    ("qwen", "Qwen Code", &["--acp"]),
    ("omp", "Oh My Pi", &["acp"]),
];

#[cfg(windows)]
const FOLDER_SUFFIXES: &[&str] = &[".exe", ".cmd"];
#[cfg(not(windows))]
const FOLDER_SUFFIXES: &[&str] = &[""];

fn scan(settings: &Settings) -> Vec<Value> {
    if !settings.enabled {
        return Vec::new();
    }

    let home = dirs::home_dir();
    let folders = settings
        .folders
        .iter()
        .filter_map(|folder| {
            let path = if folder == "~" {
                home.clone()?
            } else if let Some(relative) = folder.strip_prefix("~/") {
                let relative = Path::new(relative.trim_start_matches(['/', '\\']));
                if relative.has_root()
                    || matches!(
                        relative.components().next(),
                        Some(std::path::Component::Prefix(_))
                    )
                {
                    return None;
                }
                home.as_ref()?.join(relative)
            } else {
                PathBuf::from(folder)
            };
            search_folder(&path)
        })
        .collect::<Vec<_>>();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::split_paths(&path)
        .filter_map(|folder| search_folder(&folder))
        .collect::<Vec<_>>();
    suggest_installations(&folders, &path, &path_suffixes())
}

fn suggest_installations(
    folders: &[PathBuf],
    path: &[PathBuf],
    path_suffixes: &[&str],
) -> Vec<Value> {
    ACP_PRESETS
        .iter()
        .filter_map(|&(id, name, args)| {
            let command = FOLDER_SUFFIXES
                .iter()
                .find_map(|suffix| {
                    folders
                        .iter()
                        .find_map(|folder| installed_command(folder, id, suffix))
                })
                .or_else(|| {
                    path.iter().find_map(|folder| {
                        path_suffixes
                            .iter()
                            .find_map(|suffix| installed_command(folder, id, suffix))
                    })
                })?;
            Some(json!({"id": id, "name": name, "command": command, "args": args}))
        })
        .collect()
}

#[cfg(windows)]
fn path_suffixes() -> Vec<&'static str> {
    const RUNNABLE: &[&str] = &[".com", ".exe", ".bat", ".cmd"];
    let pathext = std::env::var("PATHEXT").unwrap_or_default();
    let suffixes: Vec<_> = pathext
        .split(';')
        .filter_map(|suffix| {
            RUNNABLE
                .iter()
                .copied()
                .find(|known| known.eq_ignore_ascii_case(suffix.trim()))
        })
        .collect();
    if suffixes.is_empty() {
        RUNNABLE.to_vec()
    } else {
        suffixes
    }
}

#[cfg(not(windows))]
fn path_suffixes() -> Vec<&'static str> {
    FOLDER_SUFFIXES.to_vec()
}

fn installed_command(folder: &Path, command: &str, suffix: &str) -> Option<String> {
    let candidate = folder.join(format!("{command}{suffix}"));
    let text = candidate.to_str()?;
    if crate::js::len(text) > COMMAND_LENGTH || text.contains(['\0', '\r', '\n']) {
        return None;
    }
    let metadata = command_metadata(&candidate).ok()?;
    executable(&metadata).then(|| text.to_owned())
}

#[cfg(windows)]
fn search_folder(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows_sys::Win32::System::WindowsProgramming::{
        DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE,
    };

    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return None;
    };
    let Prefix::Disk(drive) = prefix.kind() else {
        return None;
    };
    if components.next() != Some(Component::RootDir) {
        return None;
    }
    let root = PathBuf::from(format!("{}:\\", char::from(drive)));
    let wide: Vec<_> = root.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: the buffer is a terminated drive root and lives through the call.
    let kind = unsafe { GetDriveTypeW(wide.as_ptr()) };
    if !matches!(
        kind,
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_CDROM | DRIVE_RAMDISK
    ) {
        return None;
    }

    let mut folder = root.clone();
    for component in components {
        match component {
            Component::Normal(name) => {
                folder.push(name);
                let meta = fs::symlink_metadata(&folder).ok()?;
                // Walking one component at a time avoids following junctions or links to shares.
                if !meta.is_dir() || is_reparse_point(&meta) {
                    return None;
                }
            }
            Component::ParentDir if folder != root => {
                folder.pop();
            }
            Component::ParentDir | Component::CurDir => {}
            _ => return None,
        }
    }
    Some(folder)
}

#[cfg(not(windows))]
fn search_folder(path: &Path) -> Option<PathBuf> {
    path.is_absolute().then(|| path.to_path_buf())
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(windows)]
fn command_metadata(path: &Path) -> std::io::Result<fs::Metadata> {
    fs::symlink_metadata(path)
}

#[cfg(not(windows))]
fn command_metadata(path: &Path) -> std::io::Result<fs::Metadata> {
    fs::metadata(path)
}

#[cfg(windows)]
fn executable(metadata: &fs::Metadata) -> bool {
    metadata.is_file() && !is_reparse_point(metadata)
}

#[cfg(unix)]
fn executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
}

fn require_local(request: &Value) -> Result<(), String> {
    let server = request["serverId"]
        .as_str()
        .filter(|id| !crate::js::trim(id).is_empty())
        .ok_or("serverId is required.")?;
    if crate::js::len(server) > 128 {
        return Err("serverId is too long.".into());
    }
    if server != crate::ob::LOCAL_SERVER {
        return Err("This connection cannot find model servers and agents on the server.".into());
    }
    Ok(())
}

pub fn handle(store: &Store, channel: &str, request: &Value) -> Option<Result<Value, String>> {
    if !matches!(
        channel,
        "provider-detection:get-settings"
            | "provider-detection:set-settings"
            | "provider-detection:scan-agents"
            | "provider-detection:scan-model-servers"
            | "provider-detection:discover-models"
    ) {
        return None;
    }
    Some(require_local(request).and_then(|()| {
        match channel {
            "provider-detection:set-settings" => set_settings(store, &request["payload"]),
            "provider-detection:get-settings" => {
                get_settings(store).map(|settings| json!(settings))
            }
            "provider-detection:scan-model-servers" => get_settings(store)
                .map(|settings| json!(model_servers::scan(settings.enabled, &settings.addresses))),
            "provider-detection:discover-models" => model_servers::discover(
                &request["payload"],
                |id, base| crate::custom_providers::discovery_credentials(store, id, base),
                crate::model_visibility::discovery_limits,
            ),
            _ => get_settings(store).map(|settings| json!(scan(&settings))),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_preferences_round_trip_and_disable_discovery() {
        let store = Store::memory();
        let scope = json!({"serverId": "local", "payload": null});
        let initial = handle(&store, "provider-detection:get-settings", &scope)
            .unwrap()
            .unwrap();
        assert_eq!(
            initial,
            json!({"enabled": true, "addresses": [], "folders": [], "hiddenIds": []})
        );

        let payload = json!({
            "enabled": false, "addresses": [" https://example.invalid/v1 ", "", "https://example.invalid/v1"],
            "folders": [" ~/example ", "C:\\example"], "hiddenIds": ["agent:goose"]
        });
        let saved = handle(
            &store,
            "provider-detection:set-settings",
            &json!({"serverId": "local", "payload": payload}),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            saved,
            json!({
                "enabled": false, "addresses": ["https://example.invalid/v1"],
                "folders": ["~/example", "C:\\example"], "hiddenIds": ["agent:goose"]
            })
        );
        assert_eq!(
            handle(&store, "provider-detection:get-settings", &scope)
                .unwrap()
                .unwrap(),
            saved
        );
        assert_eq!(
            handle(&store, "provider-detection:scan-agents", &scope)
                .unwrap()
                .unwrap(),
            json!([])
        );
        assert_eq!(
            handle(&store, "provider-detection:scan-model-servers", &scope)
                .unwrap()
                .unwrap(),
            json!([])
        );
        assert!(
            handle(
                &store,
                "provider-detection:scan-agents",
                &json!({"serverId":"remote"})
            )
            .unwrap()
            .is_err()
        );
        assert!(
            handle(&store, "provider-detection:get-settings", &Value::Null)
                .unwrap()
                .is_err()
        );
    }

    #[test]
    fn invalid_input_and_newer_settings_are_never_written() {
        let store = Store::memory();
        let mut input = json!({"enabled": false, "addresses": [], "folders": [], "hiddenIds": []});
        input["addresses"] = json!(["https://example-user@example.invalid"]);
        assert!(set_settings(&store, &input).is_err());
        input["addresses"] = json!([]);
        input["folders"] = json!(["./relative"]);
        assert!(set_settings(&store, &input).is_err());
        assert!(load(&store.db()).unwrap().is_none());

        let newer = r#"{"version":2,"settings":{}}"#;
        Store::set_setting_in(&store.db(), KEY, newer).unwrap();
        input["folders"] = json!([]);
        assert!(get_settings(&store).unwrap().enabled);
        assert!(set_settings(&store, &input).is_err());
        assert_eq!(load(&store.db()).unwrap().as_deref(), Some(newer));
    }

    #[cfg(windows)]
    #[test]
    fn path_lookup_rejects_remote_and_relative_paths_before_searching() {
        assert!(search_folder(Path::new(r"\\example.invalid\share")).is_none());
        assert!(search_folder(Path::new(r"C:relative")).is_none());
        assert!(search_folder(Path::new("relative")).is_none());
    }

    #[test]
    fn configured_folder_takes_priority_over_path() {
        let root =
            std::env::temp_dir().join(format!("openrust-detection-{}", uuid::Uuid::new_v4()));
        let configured = root.join("configured");
        let on_path = root.join("path");
        fs::create_dir_all(&configured).unwrap();
        fs::create_dir(&on_path).unwrap();
        let name = format!("goose{}", FOLDER_SUFFIXES[0]);
        for folder in [&configured, &on_path] {
            let file = folder.join(&name);
            fs::write(&file, b"fixture, never executed").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
            }
        }
        let results = suggest_installations(
            &[search_folder(&configured).unwrap()],
            &[search_folder(&on_path).unwrap()],
            FOLDER_SUFFIXES,
        );
        assert_eq!(
            results,
            vec![json!({
                "id": "goose", "name": "Goose", "command": search_folder(&configured).unwrap().join(&name), "args": ["acp"]
            })]
        );
        for folder in [&configured, &on_path] {
            fs::remove_file(folder.join(&name)).unwrap();
            fs::remove_dir(folder).unwrap();
        }
        fs::remove_dir(root).unwrap();
    }
}
