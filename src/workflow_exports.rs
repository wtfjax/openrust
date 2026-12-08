//! OpenBot's portable workflow file and the local attachments it uses.

use crate::{attachments, ipc::Backend, store::Store, workflow_graph, workspace_files};
use base64::{engine::general_purpose::STANDARD, write::EncoderWriter};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

const MAX_GRAPH_BYTES: usize = 1024 * 1024;
const MAX_ASSET_BYTES: u64 = 250 * 1024 * 1024;
const MAX_FILE_BYTES: u64 =
    2 * MAX_GRAPH_BYTES as u64 + (4 * MAX_ASSET_BYTES).div_ceil(3) + 64 * 1024;

struct Export {
    envelope: Value,
    assets: Vec<Asset>,
}

struct Asset {
    file: attachments::Stored,
    node: String,
    step: String,
}

impl Asset {
    fn problem(&self, kind: &str) -> Value {
        json!({"kind": kind, "node": self.node, "step": self.step})
    }
}

#[derive(Debug)]
enum SaveError {
    Asset(Value),
    Io(io::Error),
}

impl From<io::Error> for SaveError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for SaveError {
    fn from(error: serde_json::Error) -> Self {
        Self::Io(error.into())
    }
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value[field].as_str().unwrap_or_default()
}

fn field<'a>(node: &'a Value, name: &str) -> &'a str {
    text(&node["fields"], name)
}

fn step_name(node: &Value) -> &str {
    let name = crate::js::trim(field(node, "stepName"));
    if name.is_empty() {
        text(node, "kind")
    } else {
        name
    }
}

fn portable_fields(kind: &str) -> &'static [&'static str] {
    match kind {
        "agent" => &["agentId"],
        "trigger" => &["connectionId", "placeId"],
        "output" => &["connectionId", "placeId", "channelId"],
        "asset" => &["fileId"],
        "image" => &["account"],
        _ => &[],
    }
}

fn reference(store: &Store, kind: &str, id: &str) -> Option<Value> {
    if kind == "agent" {
        let agent = store.agent(id)?;
        let mut value = json!({"kind": "agent", "name": agent.name});
        if let Some(title) = crate::ob::meta(&agent)
            .get("title")
            .and_then(Value::as_str)
            .filter(|title| !title.is_empty())
        {
            value["title"] = json!(title);
        }
        Some(value)
    } else {
        let channel = crate::channels::get(&store.db(), id).ok()??;
        Some(json!({"kind": "channel", "name": channel.get("name")?.as_str()?}))
    }
}

fn too_large() -> Value {
    json!({"kind": "too-large"})
}

fn encode(
    detail: Value,
    timezone: &str,
    reference: impl Fn(&str, &str) -> Option<Value>,
    attachment: impl Fn(&str) -> Option<attachments::Stored>,
    secret: impl Fn(&str) -> bool,
) -> Result<Export, Value> {
    let title = text(&detail["summary"], "title").to_owned();
    let mut graph = detail["graph"].clone();
    let mut references = Map::new();
    let mut reference_ids = HashMap::new();
    let mut reference_counts = HashMap::new();
    let mut asset_ids = HashMap::new();
    let mut assets = Vec::new();
    let mut links = Vec::new();
    let mut total = 0u64;
    if let Some(nodes) = graph["nodes"].as_array_mut() {
        for node in nodes {
            let kind = text(node, "kind").to_owned();
            let node_id = text(node, "id").to_owned();
            if kind == "trigger"
                && !node["schedule"].is_null()
                && field(node, "timezone").is_empty()
            {
                node["fields"]["timezone"] = json!(timezone);
            }
            let mut needs_link = false;
            for &name in portable_fields(&kind) {
                let id = field(node, name);
                let linked = matches!(name, "connectionId" | "placeId");
                if id.is_empty() || (linked && id == "trigger") {
                    continue;
                }
                needs_link |= linked;
                let value = match name {
                    "agentId" | "channelId" => {
                        let kind = if name == "agentId" {
                            "agent"
                        } else {
                            "channel"
                        };
                        reference_ids
                            .entry((kind, id.to_owned()))
                            .or_insert_with(|| {
                                let Some(value) = reference(kind, id) else {
                                    return String::new();
                                };
                                let count = reference_counts.entry(kind).or_insert(0usize);
                                *count += 1;
                                let key = format!("{kind}-{count}");
                                references.insert(key.clone(), value);
                                key
                            })
                            .clone()
                    }
                    "fileId" => {
                        if let Some(key) = asset_ids.get(id) {
                            String::clone(key)
                        } else {
                            let step = if secret(step_name(node)) {
                                kind.as_str()
                            } else {
                                step_name(node)
                            };
                            let problem =
                                |kind| json!({"kind": kind, "node": node_id, "step": step});
                            let file = attachment(id).ok_or_else(|| problem("asset-missing"))?;
                            let size = fs::metadata(&file.path)
                                .map_err(|_| problem("asset-missing"))?
                                .len();
                            if size > workspace_files::FILE_BYTES
                                || file.size > workspace_files::FILE_BYTES
                            {
                                return Err(problem("asset-too-large"));
                            }
                            if size != file.size {
                                return Err(problem("asset-missing"));
                            }
                            total += size;
                            let key = format!("file-{}", assets.len() + 1);
                            assets.push(Asset {
                                file,
                                node: node_id.clone(),
                                step: step.to_owned(),
                            });
                            asset_ids.insert(id.to_owned(), key.clone());
                            key
                        }
                    }
                    _ => String::new(),
                };
                node["fields"][name] = json!(value);
            }
            if needs_link {
                let name = if kind == "trigger" {
                    "trigger"
                } else {
                    "target"
                };
                links.push(json!({"node": node_id, "app": field(node, name)}));
            }
        }
    }
    if total > MAX_ASSET_BYTES
        || serde_json::to_vec(&graph).map_or(true, |bytes| bytes.len() > MAX_GRAPH_BYTES)
    {
        return Err(too_large());
    }
    let mut fields = Vec::new();
    if secret(&title) {
        fields.push(json!({"node": "", "step": "", "field": "title"}));
    }
    for node in workflow_graph::nodes(&graph) {
        let step = step_name(node);
        let shown = if secret(step) {
            text(node, "kind")
        } else {
            step
        };
        if let Some(entries) = node["fields"].as_object() {
            for (name, value) in entries {
                if value.as_str().is_some_and(&secret) {
                    fields.push(json!({"node": node["id"], "step": shown, "field": name}));
                }
            }
        }
    }
    if !fields.is_empty() {
        return Err(json!({"kind": "secret", "fields": fields}));
    }
    let envelope = json!({
        "format": "openbot.workflow", "version": 1, "graphFormat": workflow_graph::graph_format(&graph),
        "minAppVersion": env!("CARGO_PKG_VERSION"), "title": title, "graph": graph,
        "references": references, "links": links,
    });
    Ok(Export { envelope, assets })
}

fn secret_text(value: &str) -> bool {
    static FORMATS: LazyLock<regex::RegexSet> = LazyLock::new(|| {
        regex::RegexSet::new([
        r"(?i)\b(?:bearer|basic|digest)\s+[A-Za-z0-9._~+/=-]{8,}",
        r"(?:^|[^A-Za-z0-9_-])(?:sk-ant|sk[-_]|xai-|gh[pours]_|github_pat_|AKIA|xox[abeoprs]-|xapp-|glpat-|rk_(?:live|test)_)[A-Za-z0-9._-]{8,}",
        r"(?:whsec_[A-Za-z0-9+/=._-]{8,}|AIza[A-Za-z0-9_-]{30,}|(?:npm|hf|gsk)_[A-Za-z0-9]{30,}|ASIA[A-Z0-9]{16}|ya29\.[A-Za-z0-9_-]{20,}|oba1\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}|1//0[A-Za-z0-9_-]{20,}|GOCSPX-[A-Za-z0-9_-]{20,}|(?:bot)?\d{6,12}:[A-Za-z0-9_-]{35})",
        r"\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]*",
        r"-----BEGIN [A-Z0-9 ]{0,40}PRIVATE KEY-----",
        r#"(?i)https://(?:hooks\.slack\.com/(?:services|workflows|triggers)/|(?:(?:canary|ptb)\.)?discord(?:app)?\.com/api/(?:v\d+/)?webhooks/)[^\s\[\x22'<>?#)\]]+"#,
        r#"(?i)\b[a-z][a-z0-9+.-]{0,31}://[^\s:/?#@\x22'<>]{0,256}:[^\s/?#@\x22'<>]{1,256}@"#,
        r#"(?i)[?&](?:key|code|ticket|sig)=[^&#\s\[\x22'<>)\]]{8,}"#,
    ]).expect("valid workflow credential patterns")
    });
    static ASSIGNMENT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
        r#"(?i)(?:[A-Za-z0-9_.-]*(?:password|passwd|passphrase|secret|token|credential|authorization|cookie|api[_-]?key|private[_-]?key|signing[_-]?key)[A-Za-z0-9_.-]*[\x22']?|\x22keys?\x22)\s*[=:]+\s*(\[redacted\]|\x22[^\x22]*\x22|'[^']*'|[^\s,;)}\]]+)"#,
    ).expect("valid workflow credential assignment pattern")
    });
    FORMATS.is_match(value)
        || ASSIGNMENT
            .captures_iter(value)
            .any(|found| found[1].trim_matches(['"', '\'']) != "[redacted]")
}

fn file_name(title: &str) -> String {
    let safe: String = title
        .chars()
        .map(|c| {
            if c < ' ' || "\\/:*?\"<>|".contains(c) {
                '-'
            } else {
                c
            }
        })
        .collect();
    let mut length = 0;
    let title: String = crate::js::trim(&safe)
        .chars()
        .take_while(|c| {
            length += c.len_utf16();
            length <= 80
        })
        .collect();
    let title = crate::js::trim(&title);
    let title = if title.is_empty() { "workflow" } else { title };
    format!("{title}.openbot-workflow.json")
}

fn choose_path(backend: &Backend, name: &str) -> Option<PathBuf> {
    let (title, label) = if crate::tray::portuguese_in(&backend.store) {
        ("Salvar fluxo de trabalho", "Fluxo de trabalho do OpenBot")
    } else {
        ("Save workflow", "OpenBot workflow")
    };
    let mut dialog = rfd::FileDialog::new()
        .set_title(title)
        .set_file_name(name)
        .set_directory(workspace_files::downloads())
        .add_filter(label, &["json"]);
    if let Some(window) = backend
        .app
        .get()
        .and_then(|app| tauri::Manager::get_webview_window(app, "main"))
    {
        dialog = dialog.set_parent(&window);
    }
    dialog.save_file()
}

fn write_export(mut output: impl Write, export: &Export) -> Result<(), SaveError> {
    let prefix = serde_json::to_string_pretty(&export.envelope)?;
    let prefix = prefix
        .strip_suffix("\n}")
        .ok_or_else(|| io::Error::other("Invalid workflow envelope."))?;
    let asset_header = b",\n  \"assets\": {";
    let mut entries = Vec::with_capacity(export.assets.len());
    let suffix: &[u8] = if export.assets.is_empty() {
        b"}\n}\n"
    } else {
        b"\n  }\n}\n"
    };
    let mut length = (crate::js::len(prefix) + asset_header.len() + suffix.len()) as u64;
    for (i, asset) in export.assets.iter().enumerate() {
        let key = i + 1;
        let name = serde_json::to_string(&asset.file.name)?;
        let mime = serde_json::to_string(&asset.file.mime_type)?;
        let separator = if i == 0 { "" } else { "," };
        let entry = format!(
            "{separator}\n    \"file-{key}\": {{\n      \"name\": {name},\n      \"type\": {mime},\n      \"data\": \""
        );
        length +=
            (crate::js::len(&entry) + b"\"\n    }".len()) as u64 + asset.file.size.div_ceil(3) * 4;
        entries.push(entry);
    }
    if length > MAX_FILE_BYTES {
        return Err(SaveError::Asset(too_large()));
    }
    output.write_all(prefix.as_bytes())?;
    output.write_all(asset_header)?;
    for (asset, entry) in export.assets.iter().zip(entries) {
        output.write_all(entry.as_bytes())?;
        let mut encoder = EncoderWriter::new(&mut output, &STANDARD);
        attachments::copy_verified(&asset.file, &mut encoder).map_err(|error| {
            match error.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::InvalidData => {
                    SaveError::Asset(asset.problem("asset-missing"))
                }
                _ => SaveError::Io(error),
            }
        })?;
        encoder.finish()?;
        drop(encoder);
        output.write_all(b"\"\n    }")?;
    }
    output.write_all(suffix)?;
    output.flush()?;
    Ok(())
}

fn save(path: &Path, export: &Export) -> Result<(), SaveError> {
    let candidate = path.with_file_name(format!(".openbot-workflow-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&candidate)?;
    let result = write_export(BufWriter::new(&mut file), export)
        .and_then(|()| file.sync_all().map_err(Into::into));
    drop(file);
    let result = result.and_then(|()| fs::rename(&candidate, path).map_err(Into::into));
    if result.is_err() {
        let _ = fs::remove_file(candidate);
    }
    result
}

pub(crate) fn handle(
    backend: &Backend,
    channel: &str,
    payload: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    if !matches!(channel, "workflows:export-file" | "workflows:keep-picture") {
        return None;
    }
    Some((|| {
        if server.is_some_and(|id| id.as_str() != Some(crate::ob::LOCAL_SERVER)) {
            return Err("This workflow is only available on the local server.".into());
        }
        if channel == "workflows:keep-picture" {
            let id = crate::workflows::require_string(payload, "draftId")?;
            return attachments::keep_workflow_asset(id).map(Value::String);
        }
        let id = crate::workflows::require_string(payload, "workflowId")?;
        let store = &backend.store;
        let detail = crate::workflows::require_detail(&store.db(), id)?;
        if detail["needsNewerApp"] == true {
            return Err(
                "This workflow has steps from a newer OpenBot. Update OpenBot to change it.".into(),
            );
        }
        let mut registered: Vec<_> = ["claude", "codex", "antigravity"]
            .into_iter()
            .filter_map(|provider| crate::provider_admin::launch_key(Some(store), provider))
            .collect();
        registered.extend(store.agents().into_iter().map(|agent| agent.api_key));
        registered.retain(|secret| secret.len() >= 8);
        let secret = |value: &str| {
            secret_text(value)
                || registered
                    .iter()
                    .any(|secret| value.contains(secret.as_str()))
        };
        let export = match encode(
            detail,
            &crate::timezone::effective(store),
            |kind, id| reference(store, kind, id),
            attachments::workflow_asset,
            secret,
        ) {
            Ok(export) => export,
            Err(problem) => return Ok(json!({"saved": false, "problem": problem})),
        };
        let Some(path) = choose_path(backend, &file_name(text(&export.envelope, "title"))) else {
            return Ok(json!({"saved": false, "problem": null}));
        };
        match save(&path, &export) {
            Ok(()) => Ok(json!({"saved": true, "problem": null})),
            Err(SaveError::Asset(problem)) => Ok(json!({"saved": false, "problem": problem})),
            Err(SaveError::Io(error)) => {
                Err(format!("OpenRust could not save the workflow: {error}"))
            }
        }
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn node(id: &str, kind: &str, fields: Value) -> Value {
        json!({"id": id, "kind": kind, "at": {"x": 0, "y": 0}, "fields": fields})
    }

    fn detail(title: &str, nodes: Vec<Value>) -> Value {
        json!({"summary": {"title": title}, "graph": {"nodes": nodes, "edges": [], "strokes": []}})
    }

    #[test]
    fn portable_references_and_links_do_not_keep_local_ids() {
        let mut schedule = node("scheduled", "trigger", json!({"trigger": "schedule"}));
        schedule["schedule"] = json!({"kind": "daily", "time": "08:00"});
        let export = encode(detail("Plano: diário", vec![
            schedule,
            node("first", "agent", json!({"agentId": "local-agent"})),
            node("second", "agent", json!({"agentId": "local-agent"})),
            node("publish", "output", json!({"target": "discord", "connectionId": "local-connection", "placeId": "trigger", "channelId": "local-channel"})),
            node("picture", "image", json!({"account": "local-account"})),
        ]), "America/Sao_Paulo", |kind, _| Some(json!({"kind": kind, "name": "Example"})), |_| None, secret_text).unwrap();
        let mut bytes = Vec::new();
        write_export(&mut bytes, &export).unwrap();
        let document: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            file_name(text(&document, "title")),
            "Plano- diário.openbot-workflow.json"
        );
        assert_eq!(document["format"], "openbot.workflow");
        assert_eq!(document["version"], 1);
        assert_eq!(document["references"].as_object().unwrap().len(), 2);
        assert_eq!(
            document["graph"]["nodes"][0]["fields"]["timezone"],
            "America/Sao_Paulo"
        );
        assert_eq!(
            document["graph"]["nodes"][2]["fields"]["agentId"],
            "agent-1"
        );
        assert_eq!(
            document["graph"]["nodes"][3]["fields"]["placeId"],
            "trigger"
        );
        assert_eq!(
            document["links"],
            json!([{"node": "publish", "app": "discord"}])
        );
        assert_eq!(document["assets"], json!({}));
        assert!(!document.to_string().contains("local-"));
    }

    #[test]
    fn refuses_missing_assets_and_reports_secret_fields_without_values() {
        let missing = encode(
            detail(
                "Fixture",
                vec![node(
                    "image",
                    "asset",
                    json!({"fileId": "missing", "stepName": "Example picture"}),
                )],
            ),
            "UTC",
            |_, _| None,
            |_| None,
            secret_text,
        )
        .err()
        .unwrap();
        assert_eq!(
            missing,
            json!({"kind": "asset-missing", "node": "image", "step": "Example picture"})
        );
        let problem = encode(
            detail(
                "Fixture",
                vec![node(
                    "prompt",
                    "prompt",
                    json!({"text": "API_KEY=fixture-value"}),
                )],
            ),
            "UTC",
            |_, _| None,
            |_| None,
            secret_text,
        )
        .err()
        .unwrap();
        assert_eq!(
            problem,
            json!({"kind": "secret", "fields": [{"node": "prompt", "step": "prompt", "field": "text"}]})
        );
        assert!(!secret_text("Your password is stored locally."));
        assert!(!secret_text("token = [redacted]"));
    }

    #[test]
    fn embeds_one_asset_and_keeps_the_destination_on_integrity_failure() {
        let directory =
            std::env::temp_dir().join(format!("openrust-workflow-export-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("fixture.png");
        fs::write(&path, b"fixture").unwrap();
        let stored = attachments::Stored {
            id: "kept-file".into(),
            path: path.clone(),
            size: 7,
            name: "fixture.png".into(),
            mime_type: "image/png".into(),
            sha256: format!("{:x}", Sha256::digest(b"fixture")),
        };
        let export = encode(
            detail(
                "Fixture",
                vec![
                    node("one", "asset", json!({"fileId": "kept-file"})),
                    node("two", "asset", json!({"fileId": "kept-file"})),
                ],
            ),
            "UTC",
            |_, _| None,
            |_| Some(stored.clone()),
            secret_text,
        )
        .unwrap();
        let destination = directory.join("fixture.openbot-workflow.json");
        save(&destination, &export).unwrap();
        let existing = fs::read(&destination).unwrap();
        let document: Value = serde_json::from_slice(&existing).unwrap();
        assert_eq!(
            document["assets"],
            json!({"file-1": {"name": "fixture.png", "type": "image/png", "data": "Zml4dHVyZQ=="}})
        );
        assert_eq!(document["graph"]["nodes"][1]["fields"]["fileId"], "file-1");
        fs::write(&path, b"changed").unwrap();
        assert!(matches!(
            save(&destination, &export),
            Err(SaveError::Asset(_))
        ));
        assert_eq!(fs::read(&destination).unwrap(), existing);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 2);
        fs::remove_dir_all(directory).unwrap();
    }
}
