//! Bundled instructions for authors of local agent export ZIPs.

use crate::ipc::Backend;
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};

const GROK: &str = include_str!("../../resources/agent-import/grok-bot/SKILL.md");
const HERMES: &str = include_str!("../../resources/agent-import/hermes-agent/SKILL.md");

fn document(source: &Value) -> Result<&'static str, String> {
    match source.as_str() {
        Some("grok-bot") => Ok(GROK),
        Some("hermes-agent") => Ok(HERMES),
        _ => Err("Invalid export skill.".into()),
    }
}

pub(super) fn dispatch(
    backend: &Backend,
    channel: &str,
    arg: &Value,
) -> Option<Result<Value, String>> {
    handle(channel, arg, crate::skills::library::root, || {
        choose_path(backend).map(|path| Destination {
            path,
            // The native Save dialog prompts when an existing file is chosen. Cancellation
            // returns no path. A file that appears during our write still uses no-clobber.
            replace_existing: true,
        })
    })
}

struct Destination {
    path: PathBuf,
    replace_existing: bool,
}

fn handle(
    channel: &str,
    arg: &Value,
    library: impl FnOnce() -> PathBuf,
    choose: impl FnOnce() -> Option<Destination>,
) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent-import:read-skill" => document(arg).map(|text| json!(text)),
        "agent-import:save-skill" => document(arg).and_then(|text| {
            let Some(target) = choose() else {
                return Ok(json!({ "saved": false }));
            };
            save(&target.path, &library(), text, target.replace_existing)?;
            Ok(json!({ "saved": true }))
        }),
        _ => return None,
    })
}

fn choose_path(backend: &Backend) -> Option<PathBuf> {
    let title = if crate::tray::portuguese_in(&backend.store) {
        "Salvar habilidade de exportação"
    } else {
        "Save export skill"
    };
    let mut dialog = rfd::FileDialog::new()
        .set_title(title)
        .set_directory(crate::workspace_files::downloads())
        .set_file_name("SKILL.md")
        .add_filter("Markdown", &["md"]);
    if let Some(window) = backend
        .app
        .get()
        .and_then(|app| tauri::Manager::get_webview_window(app, "main"))
    {
        dialog = dialog.set_parent(&window);
    }
    dialog.save_file()
}

fn save(target: &Path, library: &Path, text: &str, replace_existing: bool) -> Result<(), String> {
    if !target.is_absolute() || target.components().any(|part| part == Component::ParentDir) {
        return Err("Choose a full path for the Markdown file.".into());
    }
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| crate::paths::portable_relative(name))
        .ok_or("Choose a valid file name for the Markdown file.")?;
    let parent = target
        .parent()
        .ok_or("Choose a folder for the Markdown file.")?;
    let parent = fs::canonicalize(parent).map_err(save_error)?;
    if !parent.is_dir() {
        return Err("Choose a folder for the Markdown file.".into());
    }
    match fs::canonicalize(library) {
        Ok(library) if parent.starts_with(&library) => {
            return Err("Choose a destination outside the managed skill library.".into());
        }
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(save_error(error)),
    }
    let target = parent.join(file_name);
    let bytes = text.as_bytes();
    let replaced = match existing_export(&target, bytes)? {
        Existing::Same => return Ok(()),
        Existing::Missing => None,
        Existing::Different(metadata) if replace_existing && !metadata.permissions().readonly() => {
            Some(metadata)
        }
        Existing::Different(_) => {
            return Err(
                "The destination already contains different content. Choose another file name."
                    .into(),
            );
        }
    };
    let mut candidate = tempfile::NamedTempFile::new_in(&parent).map_err(save_error)?;
    candidate.write_all(bytes).map_err(save_error)?;
    if let Some(metadata) = &replaced {
        candidate
            .as_file()
            .set_permissions(metadata.permissions())
            .map_err(save_error)?;
    }
    candidate.as_file().sync_all().map_err(save_error)?;
    if let Some(original) = replaced {
        return match existing_export(&target, bytes)? {
            Existing::Same => Ok(()),
            Existing::Different(current) if same_file_state(&original, &current) => candidate
                .persist(&target)
                .map(|_| ())
                .map_err(|error| save_error(error.error)),
            _ => Err("The destination changed after it was selected. Choose it again.".into()),
        };
    }
    match candidate.persist_noclobber(&target) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
            if matches!(existing_export(&target, bytes)?, Existing::Same) {
                return Ok(());
            }
            Err(
                "The destination already contains different content. Choose another file name."
                    .into(),
            )
        }
        Err(error) => Err(save_error(error.error)),
    }
}

enum Existing {
    Missing,
    Same,
    Different(fs::Metadata),
}

fn same_file_state(original: &fs::Metadata, current: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (original.dev(), original.ino()) != (current.dev(), current.ino()) {
            return false;
        }
    }
    original.len() == current.len()
        && original
            .modified()
            .ok()
            .is_some_and(|time| current.modified().ok() == Some(time))
        && original.created().ok() == current.created().ok()
        && !current.permissions().readonly()
}

fn existing_export(target: &Path, bytes: &[u8]) -> Result<Existing, String> {
    let metadata = match fs::symlink_metadata(target) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Existing::Missing),
        Err(error) => return Err(save_error(error)),
    };
    if !metadata.is_file() || crate::skills::is_package_symlink(&metadata) {
        return Err("Choose a regular file for the Markdown export.".into());
    }

    if metadata.len() != bytes.len() as u64 {
        return Ok(Existing::Different(metadata));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(target).map_err(save_error)?;
    let metadata = file.metadata().map_err(save_error)?;
    if !metadata.is_file() || crate::skills::is_package_symlink(&metadata) {
        return Err("Choose a regular file for the Markdown export.".into());
    }
    let mut existing = Vec::with_capacity(bytes.len());
    file.take(bytes.len() as u64 + 1)
        .read_to_end(&mut existing)
        .map_err(save_error)?;
    if existing == bytes {
        Ok(Existing::Same)
    } else {
        Ok(Existing::Different(metadata))
    }
}

fn save_error(error: std::io::Error) -> String {
    format!("OpenRust could not save the export skill: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn picked(path: PathBuf, replace_existing: bool) -> Option<Destination> {
        Some(Destination {
            path,
            replace_existing,
        })
    }

    #[test]
    fn export_skill_accepts_only_the_two_unscoped_source_ids() {
        let no_library = || panic!("Reading the guide accessed the skill library");
        for (id, bytes) in [("grok-bot", GROK), ("hermes-agent", HERMES)] {
            let result = handle("agent-import:read-skill", &json!(id), no_library, || {
                panic!("Reading opened a save dialog")
            })
            .unwrap()
            .unwrap();
            assert_eq!(result, bytes);
            assert!(bytes.contains("openbot-import.json"));
        }
        assert_ne!(GROK, HERMES);
        for invalid in [
            json!("../hermes-agent"),
            json!("grok-bot/SKILL.md"),
            json!("GROK-BOT"),
            json!(" grok-bot"),
            json!({ "serverId": "local", "payload": "grok-bot", "token": "fixture" }),
            json!(null),
        ] {
            for channel in ["agent-import:read-skill", "agent-import:save-skill"] {
                assert!(
                    handle(channel, &invalid, no_library, || panic!(
                        "Invalid input opened a picker"
                    ))
                    .unwrap()
                    .is_err()
                );
            }
        }
    }

    #[test]
    fn export_skill_saves_exact_bytes_and_never_consumes_the_zip_receipt_or_library_revision() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(&root.path().join("fixture.db")).unwrap();
        let library = root.path().join("local-skills");
        let revision = library.join("local-skill-fixture").join("2");
        fs::create_dir_all(&revision).unwrap();
        let bundle = revision.join("bundle.zip");
        fs::write(&bundle, b"fixture revision").unwrap();
        let token = "fixture-zip-token";
        store
            .db()
            .execute(
                "INSERT INTO agent_imports(token, selection, pending) VALUES (?1, '[]', '[]')",
                [token],
            )
            .unwrap();
        let downloads = root.path().join("downloads");
        fs::create_dir(&downloads).unwrap();
        let picked = downloads.join("SKILL.md");
        let arg = json!("hermes-agent");
        let cancelled = handle(
            "agent-import:save-skill",
            &arg,
            || panic!("Cancellation accessed the skill library"),
            || None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(cancelled, json!({"saved": false}));
        assert!(!picked.exists());
        let save_again = || {
            handle(
                "agent-import:save-skill",
                &arg,
                || library.clone(),
                || self::picked(picked.clone(), false),
            )
            .unwrap()
            .unwrap()
        };
        assert_eq!(save_again(), json!({"saved": true}));
        let timestamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        OpenOptions::new()
            .write(true)
            .open(&picked)
            .unwrap()
            .set_modified(timestamp)
            .unwrap();
        assert_eq!(save_again(), json!({"saved": true}));
        assert_eq!(
            fs::metadata(&picked).unwrap().modified().unwrap(),
            timestamp
        );
        assert_eq!(fs::read(&picked).unwrap(), HERMES.as_bytes());
        let mut edited = HERMES.as_bytes().to_vec();
        edited[0] = b'#';
        fs::write(&picked, &edited).unwrap();

        for source in [&arg, &json!("grok-bot")] {
            let conflict = handle(
                "agent-import:save-skill",
                source,
                || library.clone(),
                || self::picked(picked.clone(), false),
            )
            .unwrap()
            .unwrap_err();
            assert!(conflict.contains("already contains different content"));
            assert_eq!(fs::read(&picked).unwrap(), edited);
        }
        assert_eq!(fs::read_dir(&downloads).unwrap().count(), 1);
        for protected in [bundle.clone(), revision.join("SKILL.md")] {
            let conflict = handle(
                "agent-import:save-skill",
                &arg,
                || library.clone(),
                || self::picked(protected, true),
            )
            .unwrap()
            .unwrap_err();
            assert!(conflict.contains("outside the managed skill library"));
        }
        assert_eq!(fs::read(&bundle).unwrap(), b"fixture revision");
        assert_eq!(fs::read_dir(&revision).unwrap().count(), 1);
        let row = store
            .db()
            .query_row(
                "SELECT selection, pending, receipt FROM agent_imports WHERE token=?1",
                [token],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(row, ("[]".to_owned(), "[]".to_owned(), None));
    }

    #[test]
    fn export_skill_concurrent_saves_share_one_destination() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("SKILL.md");
        let library = root.path().join("local-skills");
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            let threads: Vec<_> = [HERMES, GROK, HERMES, GROK]
                .into_iter()
                .map(|text| {
                    let (start, target, library) = (&start, &target, &library);
                    scope.spawn(move || {
                        start.wait();
                        (text, save(target, library, text, false))
                    })
                })
                .collect();
            let results: Vec<_> = threads
                .into_iter()
                .map(|task| task.join().unwrap())
                .collect();
            let saved = fs::read(&target).unwrap();
            for (text, result) in results {
                assert_eq!(result.is_ok(), saved == text.as_bytes(), "{result:?}");
            }
        });
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn export_skill_rejects_unsafe_destinations_without_creating_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let library = root.join("unused-library");
        let directory = root.join("folder.md");
        fs::create_dir(&directory).unwrap();
        for issue in [
            PathBuf::from("relative.md"),
            root.join("../outside.md"),
            directory,
            root.join("missing/folder/file.md"),
            root.join("SKILL.md:stream"),
            root.join("NUL.md"),
        ] {
            assert!(save(&issue, &library, GROK, true).is_err(), "{issue:?}");
        }
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn export_skill_rejects_links_to_files_and_managed_directories() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let library = root.join("local-skills");
        fs::create_dir(&library).unwrap();
        let keep = root.join("keep.md");
        fs::write(&keep, "fixture").unwrap();
        let file_alias = root.join("alias.md");
        std::os::unix::fs::symlink(&keep, &file_alias).unwrap();
        assert!(save(&file_alias, &library, GROK, true).is_err());
        assert_eq!(fs::read_to_string(&keep).unwrap(), "fixture");
        let folder_alias = root.join("alias");
        std::os::unix::fs::symlink(&library, &folder_alias).unwrap();
        assert!(save(&folder_alias.join("SKILL.md"), &library, GROK, true).is_err());
        assert_eq!(fs::read_dir(library).unwrap().count(), 0);
    }

    #[test]
    fn confirmed_save_replaces_a_regular_file_and_cancel_keeps_it() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("SKILL.md");
        let library = || temp.path().join("unused");
        fs::write(&target, b"original").unwrap();
        let arg = json!("grok-bot");
        let call =
            |selection| handle("agent-import:save-skill", &arg, library, || selection).unwrap();
        assert_eq!(call(None).unwrap(), json!({"saved": false}));
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert!(call(picked(target.clone(), false)).is_err());
        assert_eq!(
            call(picked(target.clone(), true)).unwrap(),
            json!({"saved": true})
        );
        assert_eq!(fs::read(&target).unwrap(), GROK.as_bytes());
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn sharing_violation_preserves_original_and_allows_retry() {
        use std::os::windows::fs::OpenOptionsExt;
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("SKILL.md");
        let library = temp.path().join("unused");
        fs::write(&target, b"original").unwrap();
        let lock = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&target)
            .unwrap();
        assert!(save(&target, &library, GROK, true).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
        drop(lock);
        save(&target, &library, GROK, true).unwrap();
        assert_eq!(fs::read(&target).unwrap(), GROK.as_bytes());
    }
}
