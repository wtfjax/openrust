//! Preview and import a local Hermes installation.

mod apply;
#[cfg(test)]
mod apply_tests;
mod reader;
mod skills;

use crate::ipc::Backend;
use crate::ob::LOCAL_SERVER;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const NO_PROFILES: &str = "No Hermes profiles were found in this folder.";

#[derive(Default)]
pub(super) struct Session {
    active: Mutex<Option<Staged>>,
}

struct Staged {
    token: String,
    preview: reader::Preview,
}

impl Session {
    pub(super) fn dispatch(
        &self,
        backend: &Backend,
        channel: &str,
        arg: &Value,
    ) -> Option<Result<Value, String>> {
        self.handle(
            channel,
            arg,
            default_root,
            |initial| choose_folder(backend, initial),
            |root| reader::preview(root, &reader::Context::local(&backend.store)?),
            |staged, input| {
                let (receipt, fresh) =
                    apply::run(&backend.store, &crate::paths::root(), staged, input)?;
                Ok(apply::respond(backend, &receipt, fresh))
            },
        )
    }

    fn handle(
        &self,
        channel: &str,
        arg: &Value,
        root: impl FnOnce() -> Option<PathBuf>,
        pick: impl FnOnce(Option<&Path>) -> Option<PathBuf>,
        preview: impl FnOnce(&Path) -> Result<Option<reader::Preview>, String>,
        apply: impl FnOnce(Option<&Staged>, &apply::Input<'_>) -> Result<Value, String>,
    ) -> Option<Result<Value, String>> {
        Some(match channel {
            // coverage-partial: agent-import:read-hermes — prévia local, sem leitura por servidor remoto.
            "agent-import:read-hermes" => {
                local_scope(arg).and_then(|()| self.stage(root().as_deref(), preview))
            }
            "agent-import:choose-hermes" => (|| {
                if arg.get("serverId").is_some() {
                    return Err("Choosing a Hermes folder is a local request.".into());
                }
                let initial = root();
                let Some(folder) = pick(initial.as_deref()) else {
                    return Ok(Value::Null);
                };
                let result = self.stage(Some(&folder), preview)?;
                if result.is_null() {
                    return Err(NO_PROFILES.into());
                }
                Ok(result)
            })(),
            // coverage-partial: agent-import:discard-hermes — encerra o token da prévia local.
            "agent-import:discard-hermes" => local_scope(arg).and_then(|()| {
                let token =
                    super::required(&arg["payload"], 128).ok_or("Invalid Hermes import token.")?;
                let mut active = self.active.lock().unwrap_or_else(|err| err.into_inner());
                if active.as_ref().is_some_and(|staged| staged.token == token) {
                    *active = None;
                }
                Ok(Value::Null)
            }),
            // coverage-partial: agent-import:apply-hermes — aplicação local com rotinas pausadas e arquivos de habilidades para agentes novos. MCP e modo remoto pendentes.
            "agent-import:apply-hermes" => local_scope(arg).and_then(|()| {
                let input = apply::Input::parse(&arg["payload"])?;
                let mut active = self.active.lock().unwrap_or_else(|err| err.into_inner());
                let result = apply(active.as_ref(), &input)?;
                if active
                    .as_ref()
                    .is_some_and(|staged| staged.token == input.token)
                {
                    *active = None;
                }
                Ok(result)
            }),
            _ => return None,
        })
    }

    fn stage(
        &self,
        root: Option<&Path>,
        preview: impl FnOnce(&Path) -> Result<Option<reader::Preview>, String>,
    ) -> Result<Value, String> {
        let mut active = self.active.lock().unwrap_or_else(|err| err.into_inner());
        *active = None;
        let Some(root) = root else {
            return Ok(Value::Null);
        };
        let Some(preview) = preview(root)? else {
            return Ok(Value::Null);
        };
        let token = uuid::Uuid::new_v4().to_string();
        let result = preview.response(&token);
        *active = Some(Staged { token, preview });
        Ok(result)
    }
}

fn local_scope(arg: &Value) -> Result<(), String> {
    match arg.get("serverId").and_then(Value::as_str) {
        Some(LOCAL_SERVER) => Ok(()),
        Some(_) => Err("Hermes import is only available on the local server.".into()),
        None => Err("serverId is required.".into()),
    }
}

fn default_root() -> Option<PathBuf> {
    let home = dirs::home_dir();
    let configured = std::env::var("HERMES_HOME").ok();
    let app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    configured_root(
        configured.as_deref(),
        home.as_deref(),
        app_data.as_deref(),
        cfg!(windows),
    )
}

fn configured_root(
    configured: Option<&str>,
    home: Option<&Path>,
    app_data: Option<&Path>,
    windows: bool,
) -> Option<PathBuf> {
    if let Some(configured) = configured
        .map(crate::js::trim)
        .filter(|value| !value.is_empty())
    {
        let path = if configured == "~" {
            home?.to_path_buf()
        } else if let Some(relative) = configured
            .strip_prefix("~/")
            .or_else(|| configured.strip_prefix("~\\"))
        {
            home?.join(relative)
        } else {
            PathBuf::from(configured)
        };
        return Some(path);
    }
    if let Some(app_data) = app_data.filter(|path| windows && !path.as_os_str().is_empty()) {
        return Some(app_data.join("hermes"));
    }
    home.map(|home| home.join(".hermes"))
}

fn choose_folder(backend: &Backend, initial: Option<&Path>) -> Option<PathBuf> {
    let title = if crate::tray::portuguese_in(&backend.store) {
        "Escolher pasta do Hermes"
    } else {
        "Choose Hermes folder"
    };
    let mut dialog = rfd::FileDialog::new().set_title(title);
    if let Some(path) = initial.filter(|path| reader::local_path(path)) {
        dialog = dialog.set_directory(path);
    }
    if let Some(window) = backend
        .app
        .get()
        .and_then(|app| tauri::Manager::get_webview_window(app, "main"))
    {
        dialog = dialog.set_parent(&window);
    }
    dialog.pick_folder()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn put(root: &Path, relative: &str, text: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn scope(server: &str, payload: Value) -> Value {
        json!({ "serverId": server, "payload": payload })
    }

    fn read(root: &Path, context: &reader::Context) -> Value {
        let session = Session::default();
        session
            .handle(
                "agent-import:read-hermes",
                &scope(LOCAL_SERVER, Value::Null),
                || Some(root.to_owned()),
                |_| panic!("automatic discovery opened the picker"),
                |root| reader::preview(root, context),
                |_, _| panic!("read attempted an import"),
            )
            .unwrap()
            .unwrap()
    }

    fn skill(root: &Path, path: &str, name: &str) {
        put(
            root,
            &format!("skills/{path}/SKILL.md"),
            &format!("---\r\nname: {name}\r\ndescription: Fixture skill\r\n---\r\nFixture body"),
        );
    }

    #[test]
    fn hermes_preview_matches_the_wire_fixture_without_private_content() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("hermes");
        put(&root, "SOUL.md", "<!-- hidden marker -->Example");
        put(
            &root,
            "memories/MEMORY.md",
            "\u{feff}private fixture note\r\n§\r\nsecond note",
        );
        put(&root, "memories/USER.md", "second note\n§\nthird note");
        put(
            &root,
            "profiles/review_bot/SOUL.md",
            "# Empty persona\n<!-- template -->",
        );
        put(
            &root,
            "profiles/default/SOUL.md",
            "default alias is ignored",
        );
        put(&root, "profiles/INVALID/SOUL.md", "uppercase is ignored");
        put(
            &root,
            "config.yaml",
            r#"
model: { provider: fixture-provider, default: fixture-model }
mcp_servers:
  tracker: { command: pretend, env: { KEY: fixture-mcp-secret } }
  remote: { url: "https://fixture.invalid/?secret=fixture-query" }
  invalid: { env: { KEY: ignored } }
terminal: { backend: docker }
"#,
        );
        put(
            &root,
            ".env",
            "EXAMPLE_KEY=\"fixture-env-secret\nEMBEDDED_FIXTURE_FRAGMENT=fixture-value\"\nexport SECOND_KEY='fixture-second-secret'\nEXAMPLE_KEY=ignored\n",
        );
        put(&root, "auth.json", r#"{"secret":"fixture-auth-secret"}"#);
        put(&root, "state.db", "fixture history body");
        put(
            &root,
            "skills/.bundled_manifest",
            "bundled: ignored metadata\n",
        );
        put(&root, "skills/broken/SKILL.md", "# No frontmatter");
        skill(&root, "bundled", "bundled");
        skill(&root, "category/notes", "notes");
        skill(&root, "leaky", "leaky");
        put(&root, "skills/leaky/.env", "KEY=fixture-skill-secret");
        skill(&root, "scripting", "sync tool");
        put(
            &root,
            "skills/scripting/scripts/example.py",
            "fixture script body",
        );
        skill(&root, "x-export", "openbot-export");
        skill(&root, "z-copy", "notes");
        put(&root, "cron/jobs.json", &json!({"jobs": [
            { "name": "Interval", "prompt": "private prompt", "schedule": { "kind": "interval", "minutes": 60 }, "deliver": "discord:fixture-private-target" },
            { "name": "Cron", "prompt": "private prompt", "schedule": { "kind": "cron", "expr": "0 9 * * *" } },
            { "name": "Once", "prompt": "private prompt", "schedule": { "kind": "once", "run_at": "2099-12-01T10:00:00Z" } },
            { "name": "Exec", "script": "fixture-private-script", "no_agent": true },
            { "name": "Too soon", "prompt": "private prompt", "schedule": { "kind": "interval", "minutes": 2 } },
            { "name": "Too often", "prompt": "private prompt", "schedule": { "kind": "cron", "expr": "* * * * *" } }
        ]}).to_string());
        let canonical = fs::canonicalize(home.path()).unwrap();
        let path = fs::canonicalize(&root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let context = reader::Context {
            home: Some(canonical),
            timezone: "UTC".into(),
            mcp_names: ["tracker".into()].into(),
            links: json!({ (path): "fixture-agent" }),
            agent_names: [("fixture-agent".into(), "Previously linked".into())].into(),
            ..Default::default()
        };
        let mut result = read(&root.join("profiles/review_bot"), &context);
        assert_eq!(
            uuid::Uuid::parse_str(result["token"].as_str().unwrap())
                .unwrap()
                .get_version_num(),
            4
        );
        result["token"] = json!("fixture-preview");
        result["home"] = json!(result["home"].as_str().unwrap().replace('\\', "/"));
        for profile in result["profiles"].as_array_mut().unwrap() {
            profile["path"] = json!(profile["path"].as_str().unwrap().replace('\\', "/"));
        }
        let expected: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/hermes-import-preview.json"
        ))
        .unwrap();
        assert_eq!(result, expected);
        let wire = result.to_string();
        for text in [
            "fixture-env-secret",
            "EMBEDDED_FIXTURE_FRAGMENT",
            "fixture-second-secret",
            "fixture-auth-secret",
            "fixture-mcp-secret",
            "fixture-query",
            "private fixture note",
            "hidden marker",
            "fixture-private-target",
            "fixture-private-script",
            "private prompt",
            "fixture history body",
            "fixture script body",
            "fixture-skill-secret",
        ] {
            assert!(!wire.contains(text), "{text} leaked into the preview");
        }
    }

    #[test]
    fn hermes_default_root_precedence_matches_the_platform() {
        let home = Path::new("fixture-home");
        let local = Path::new("fixture-appdata");
        assert_eq!(
            configured_root(Some("~/custom"), Some(home), Some(local), true),
            Some(home.join("custom"))
        );
        assert_eq!(
            configured_root(Some(" ~ "), Some(home), Some(local), true),
            Some(home.to_owned())
        );
        assert_eq!(
            configured_root(None, Some(home), Some(local), true),
            Some(local.join("hermes"))
        );
        assert_eq!(
            configured_root(None, Some(home), Some(local), false),
            Some(home.join(".hermes"))
        );
    }

    #[test]
    fn hermes_dispatch_keeps_one_local_token_and_simulates_the_picker() {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), "hermes/SOUL.md", "Preview this");
        let base = dir.path().join("hermes");
        let missing = dir.path().join("missing");
        let context = reader::Context::default();
        let session = Session::default();
        let invoke = |channel, arg: Value, root: &Path, selected: Option<&Path>| {
            session.handle(
                channel,
                &arg,
                || Some(root.to_owned()),
                |initial| {
                    assert_eq!(initial, Some(root));
                    selected.map(Path::to_owned)
                },
                |path| reader::preview(path, &context),
                |_, _| panic!("preview or discard attempted an import"),
            )
        };
        let scoped = scope(LOCAL_SERVER, Value::Null);
        assert!(
            invoke("agent-import:read-hermes", scoped.clone(), &missing, None)
                .unwrap()
                .unwrap()
                .is_null()
        );
        let first = invoke("agent-import:read-hermes", scoped.clone(), &base, None)
            .unwrap()
            .unwrap();
        assert!(
            invoke("agent-import:choose-hermes", Value::Null, &base, None)
                .unwrap()
                .unwrap()
                .is_null()
        );
        assert_eq!(
            session
                .active
                .lock()
                .unwrap()
                .as_ref()
                .map(|staged| staged.token.as_str()),
            first["token"].as_str()
        );
        let second = invoke(
            "agent-import:choose-hermes",
            Value::Null,
            &missing,
            Some(&base),
        )
        .unwrap()
        .unwrap();
        assert_ne!(first["token"], second["token"]);
        assert!(
            invoke(
                "agent-import:discard-hermes",
                scope(LOCAL_SERVER, first["token"].clone()),
                &base,
                None
            )
            .unwrap()
            .unwrap()
            .is_null()
        );
        for channel in [
            "agent-import:read-hermes",
            "agent-import:choose-hermes",
            "agent-import:discard-hermes",
        ] {
            assert!(
                invoke(
                    channel,
                    scope("remote", second["token"].clone()),
                    &base,
                    None
                )
                .unwrap()
                .is_err()
            );
        }
        assert!(
            invoke("agent-import:read-hermes", Value::Null, &base, None)
                .unwrap()
                .is_err()
        );
        assert!(
            invoke(
                "agent-import:discard-hermes",
                scope(LOCAL_SERVER, json!(" ".repeat(129))),
                &base,
                None
            )
            .unwrap()
            .is_err()
        );
        assert_eq!(
            session
                .active
                .lock()
                .unwrap()
                .as_ref()
                .map(|staged| staged.token.as_str()),
            second["token"].as_str()
        );
        assert!(
            invoke(
                "agent-import:discard-hermes",
                scope(LOCAL_SERVER, second["token"].clone()),
                &base,
                None
            )
            .unwrap()
            .unwrap()
            .is_null()
        );
        assert!(session.active.lock().unwrap().is_none());
        invoke("agent-import:read-hermes", scoped.clone(), &base, None)
            .unwrap()
            .unwrap();
        assert_eq!(
            invoke(
                "agent-import:choose-hermes",
                Value::Null,
                &base,
                Some(&missing)
            )
            .unwrap()
            .unwrap_err(),
            NO_PROFILES
        );
        assert!(session.active.lock().unwrap().is_none());
    }

    #[test]
    fn hermes_reader_limits_profiles_items_names_and_text() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        put(root, "config.yaml", &format!("model: {}", "m".repeat(210)));
        put(root, "SOUL.md", &"a".repeat(300 * 1024));
        for index in 0..66 {
            put(
                root,
                &format!("profiles/profile-{index:02}/profile.yaml"),
                "fixture",
            );
        }
        let mut jobs = Vec::new();
        for index in 0..100 {
            jobs.push(json!({"name": format!("Valid {index}"), "prompt": "fixture", "schedule": {"kind": "interval", "minutes": 3}}));
            jobs.push(json!({"name": format!("Script {index}"), "no_agent": true}));
        }
        jobs.push(json!({"name": "ignored", "no_agent": true}));
        put(root, "cron/jobs.json", &json!(jobs).to_string());
        let result = read(
            root,
            &reader::Context {
                timezone: "UTC".into(),
                ..Default::default()
            },
        );
        assert_eq!(result["profiles"].as_array().unwrap().len(), 64);
        let profile = &result["profiles"][0];
        assert_eq!(profile["model"].as_str().unwrap().len(), 200);
        let items = profile["items"].as_array().unwrap();
        assert_eq!(items.len(), 96);
        assert_eq!(items[0]["count"], 256 * 1024);
        assert_eq!(items[1]["count"], 100);
        assert_eq!(items[1]["names"].as_array().unwrap().len(), 64);
        assert!(!profile.to_string().contains("ignored"));
    }

    #[test]
    fn hermes_reader_rejects_nonlocal_paths_and_nonregular_profile_markers() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("hermes");
        fs::create_dir_all(root.join("profiles/empty/config.yaml")).unwrap();
        fs::create_dir_all(root.join("auth.json")).unwrap();
        put(&root, "profiles/not-a-directory", "fixture");
        assert!(read(&root, &reader::Context::default()).is_null());
        assert!(
            read(
                &root.join("profiles/not-a-directory"),
                &reader::Context::default()
            )
            .is_null()
        );

        #[cfg(windows)]
        {
            let remote = Path::new(r"\\fixture.invalid\share\hermes");
            assert!(!reader::local_path(remote));
            assert!(reader::preview(remote, &reader::Context::default()).is_err());
        }

        #[cfg(unix)]
        {
            let other = temp.path().join("other");
            put(&other, "SOUL.md", "External fixture profile");
            std::os::unix::fs::symlink(&other, root.join("profiles/linked")).unwrap();
            assert!(read(&root, &reader::Context::default()).is_null());
            assert!(read(&root.join("profiles/linked"), &reader::Context::default()).is_null());
        }
    }
}
