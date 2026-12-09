//! Instance-transfer preview and apply use the agent import ZIP reader and recovery journal.

use super::{
    Archive, Kind, MAX_AGENTS, MAX_MEMORY_TEXT, MAX_ROUTINES, MAX_SKILLS, PREVIEW_AVATAR_BYTES,
    Staged, Target, apply, avatar_url, key, name, relative, snapshot_for, warning,
};
use crate::agent_templates::{
    AGENT_DESCRIPTION_LIMIT, AGENT_NAME_LIMIT, AGENT_TITLE_LIMIT, bounded,
};
use crate::instance_transfer::{
    MANIFEST, VERSION, provider, reasoning_effort, transfer_path, workspace_path,
};
use crate::ipc::Backend;
use crate::store::Store;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

// The upstream uses a 64 MiB manifest limit independent of the ZIP limit.
const MAX_MANIFEST: u64 = super::MANIFEST_BYTES;

pub(crate) fn archive_key(value: &Value) -> Option<&str> {
    key(value)
}

#[derive(Default)]
pub(crate) struct Session(Mutex<Option<Staged>>);

pub(super) fn preview_target(store: &Store) -> Result<Target, String> {
    let db = store.db();
    let mut statement = db
        .prepare("SELECT name FROM agents")
        .map_err(apply::error)?;
    let names = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(apply::error)?
        .map(|name| name.map(|value| value.to_lowercase()))
        .collect::<Result<_, _>>()
        .map_err(apply::error)?;
    Ok(Target {
        names,
        memory_limit: crate::memories::limit(&db).max(0) as usize,
    })
}

fn parse_agent(agent: &mut Value, archive: &Archive<impl Read + Seek>) -> Option<String> {
    let id = key(&agent["key"])?.to_owned();
    name(&agent["name"], AGENT_NAME_LIMIT)?;
    bounded(&agent["title"], AGENT_TITLE_LIMIT)?;
    bounded(&agent["description"], AGENT_DESCRIPTION_LIMIT)?;
    bounded(&agent["avatarSeed"], 128)?;
    if !(agent["avatarHue"].is_null()
        || crate::instance_transfer::avatar_hue(&agent["avatarHue"]).is_some())
    {
        return None;
    }
    agent["provider"].as_str().filter(|value| provider(value))?;
    name(&agent["model"], 256)?;
    agent["reasoningEffort"]
        .as_str()
        .filter(|value| reasoning_effort(value))?;
    agent["notifications"].as_bool()?;
    for field in ["avatar", "files", "history"] {
        if let Some(path) = relative(&agent[field], &id).ok()?
            && (crate::js::len(path) > 512 || !transfer_path(path))
        {
            return None;
        }
    }
    let skills = agent["skills"]
        .as_array()
        .filter(|skills| skills.len() <= MAX_SKILLS)?;
    let mut paths = HashSet::new();
    for path in skills {
        let path = relative(path, &id).ok()??;
        if crate::js::len(path) > 512
            || !transfer_path(path)
            || !paths.insert(path)
            || !archive.contains(&format!("{path}/SKILL.md"))
        {
            return None;
        }
    }
    let memories = agent["memories"]
        .as_array()
        .filter(|list| list.len() <= 512)?;
    for memory in memories {
        name(&memory["text"], MAX_MEMORY_TEXT)?;
        if let Some(inclusion) = memory.get("inclusion")
            && !matches!(inclusion.as_str(), Some("essential" | "searchable"))
        {
            return None;
        }
    }
    let mut routines = agent["routines"]
        .as_array()
        .filter(|list| list.len() <= MAX_ROUTINES)?
        .clone();
    if let Some(once) = agent.get("oneTimeRoutines") {
        routines.extend(
            once.as_array()
                .filter(|list| list.len() <= MAX_ROUTINES)?
                .iter()
                .cloned(),
        );
    }
    agent["routines"] = Value::Array(routines);
    Some(id)
}

pub(super) fn read_preview(
    archive: &mut Archive<impl Read + Seek>,
    target: &Target,
    token: &str,
) -> Result<(Value, Value), String> {
    let bytes = archive
        .read(MANIFEST, MAX_MANIFEST)?
        .ok_or("The transfer ZIP manifest exceeds 64 MiB.")?;
    let mut manifest: Value =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
            .map_err(|_| "The transfer ZIP manifest is invalid.")?;
    if manifest["format"] != "openbot-instance-transfer"
        || manifest["version"].as_f64() != Some(f64::from(VERSION))
    {
        return Err("Choose an OpenBot instance transfer version 1 ZIP.".into());
    }
    let source = &manifest["source"];
    let version = bounded(&source["appVersion"], 64).ok_or("Invalid source app version.")?;
    let version = if version.is_empty() {
        "unknown"
    } else {
        version
    }
    .to_owned();
    let exported_at = bounded(&source["exportedAt"], 64)
        .filter(|date| crate::schedule::parse_instant(date).is_some())
        .map(str::to_owned);
    if manifest.get("settings").is_none()
        || !(manifest["settings"].is_null() || manifest["settings"].is_object())
        || !(manifest["shared"].is_null() || manifest["shared"] == "shared")
        || !manifest["signedIn"].as_array().is_some_and(|providers| {
            providers.len() <= 32
                && providers
                    .iter()
                    .all(|value| value.as_str().is_some_and(provider))
        })
    {
        return Err("The transfer ZIP manifest is invalid.".into());
    }
    let has_settings = manifest["settings"].is_object();
    let has_server_preferences = ["serverPreferences", "serverIdentity"]
        .into_iter()
        .any(|field| manifest[field].is_object())
        || has_items(&manifest["memberPreferences"]);
    let agents = manifest["agents"]
        .as_array_mut()
        .filter(|agents| agents.len() <= MAX_AGENTS)
        .ok_or("The transfer ZIP contains an invalid agent list.")?;
    let mut warnings = Vec::new();
    if archive.skipped != 0 {
        warning(
            &mut warnings,
            format!("{} excluded archive entries were skipped.", archive.skipped),
        );
    }
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    let mut shown = Vec::new();
    let mut avatar_bytes = PREVIEW_AVATAR_BYTES;
    for (index, mut agent) in std::mem::take(agents).into_iter().enumerate() {
        let Some(id) = parse_agent(&mut agent, archive).filter(|id| seen.insert(id.clone())) else {
            warning(
                &mut warnings,
                format!(
                    "Agent {} is invalid or is missing a skill file and was skipped.",
                    index + 1
                ),
            );
            continue;
        };
        let avatar = match relative(&agent["avatar"], &id)? {
            Some(path) => {
                let avatar = avatar_url(archive, path, &mut avatar_bytes)?;
                if avatar.is_none() {
                    warning(
                        &mut warnings,
                        format!(
                            "{}: the avatar could not be read.",
                            agent["name"].as_str().unwrap_or_default()
                        ),
                    );
                }
                avatar
            }
            None => None,
        };
        let (count, bytes) = relative(&agent["files"], &id)?.map_or((0, 0), |path| {
            archive.files_below_filtered(path, workspace_path)
        });
        let count_of = |field: &str| agent[field].as_array().map_or(0, Vec::len);
        let name = agent["name"].as_str().unwrap_or_default();
        shown.push(json!({
            "key": id, "name": name, "title": agent["title"], "description": agent["description"],
            "avatarUrl": avatar, "skillCount": count_of("skills"), "routineCount": count_of("routines"),
            "memoryCount": count_of("memories"), "fileCount": count, "fileBytes": bytes,
            "nameExists": target.names.contains(&name.to_lowercase()),
        }));
        selected.push(agent);
    }
    if shown.is_empty() && !has_settings && !has_server_preferences {
        return Err("The transfer ZIP contains no importable agents or settings.".into());
    }
    manifest["agents"] = Value::Array(selected);
    if !manifest["shared"].is_null()
        || has_items(&manifest["channels"])
        || has_items(&manifest["sharedSkills"])
        || manifest["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|agent| has_items(&agent["webhookRoutines"]))
    {
        warning(
            &mut warnings,
            "OpenRust skips shared files, channels, shared skills and webhooks when applying this ZIP.",
        );
    }
    if has_settings {
        warning(
            &mut warnings,
            "Settings restore sidebar folders for the selected agents.",
        );
    }
    if has_server_preferences {
        warning(
            &mut warnings,
            "OpenRust skips server preferences when applying this ZIP.",
        );
    }
    Ok((
        manifest,
        json!({
            "token": token, "appVersion": version, "exportedAt": exported_at,
            "agents": shown, "hasSettings": has_settings, "hasServerPreferences": has_server_preferences,
            "warnings": warnings,
        }),
    ))
}

fn has_items(value: &Value) -> bool {
    value.as_array().is_some_and(|items| !items.is_empty())
}

impl Session {
    pub(crate) fn choose(
        &self,
        store: &Store,
        pick: impl FnOnce() -> Option<PathBuf>,
    ) -> Result<Value, String> {
        let Some(path) = pick() else {
            return Ok(Value::Null);
        };
        let mut active = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let token = uuid::Uuid::new_v4().to_string();
        let (mut archive, fingerprint) = snapshot_for(&path, Kind::InstanceTransfer)?;
        let (_, result) = read_preview(&mut archive, &preview_target(store)?, &token)?;
        *active = Some(Staged {
            path,
            token,
            fingerprint,
        });
        Ok(result)
    }

    pub(crate) fn discard(&self, payload: &Value) -> Result<Value, String> {
        let token = crate::agent_profile::identifier(payload).ok_or("Invalid transfer token.")?;
        let mut active = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if active.as_ref().is_some_and(|slot| slot.token == token) {
            *active = None;
        }
        Ok(Value::Null)
    }

    fn apply_local(
        &self,
        store: &Store,
        root: &Path,
        payload: &Value,
    ) -> Result<(apply::Receipt, bool), String> {
        let input = apply::Input::parse_transfer(payload)?;
        let mut active = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let result = apply::run_transfer(store, root, active.as_ref(), &input);
        if result.is_ok()
            && active
                .as_ref()
                .is_some_and(|slot| slot.token == input.token)
        {
            *active = None;
        }
        result
    }

    pub(crate) fn apply(&self, backend: &Backend, payload: &Value) -> Result<Value, String> {
        let (receipt, fresh) = self.apply_local(&backend.store, &crate::paths::root(), payload)?;
        let mut result = receipt.response(backend, fresh);
        let fields = result.as_object_mut().expect("agent import result object");
        fields.remove("channels");
        fields.remove("skippedChannels");
        fields.insert("signIn".into(), json!([]));
        Ok(result)
    }

    #[cfg(test)]
    pub(crate) fn apply_fixture(
        &self,
        store: &Store,
        root: &Path,
        payload: &Value,
    ) -> Result<(Vec<String>, bool), String> {
        self.apply_local(store, root, payload)
            .map(|(receipt, fresh)| (receipt.agents, fresh))
    }
}
