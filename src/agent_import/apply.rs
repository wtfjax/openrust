use super::archive::ExtractionBudget;
use super::{
    Archive, Kind, MAX_AGENTS, MAX_CHANNEL_MEMORIES, MAX_CHANNELS, MAX_MEMORY_TEXT, MAX_ROUTINES,
    Staged, array, avatar_mime, journal, key, name, preview, read_manifest, relative,
    routine_fields, snapshot, snapshot_for, target, transfer, warning,
};
use crate::ipc::Backend;
use crate::ob::Ob;
use crate::store::{Agent, Store, now_ms};
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::{self, File};
use std::path::Path;

const CLOSED: &str = "This agent export preview has expired or was closed.";

pub(super) struct Input<'a> {
    pub token: &'a str,
    agents: Vec<&'a str>,
    channels: Vec<&'a str>,
    settings: bool,
    server_preferences: bool,
}

impl<'a> Input<'a> {
    pub(super) fn parse(payload: &'a Value) -> Result<Self, String> {
        let token = super::bounded(&payload["token"], 128)
            .filter(|token| !token.is_empty())
            .ok_or("Invalid import token.")?;
        let agents =
            selection(&payload["keys"], 1, MAX_AGENTS).ok_or("Invalid agent selection.")?;
        let channels = selection(&payload["channelKeys"], 0, MAX_CHANNELS)
            .ok_or("Invalid channel selection.")?;
        Ok(Self {
            token,
            agents,
            channels,
            settings: false,
            server_preferences: false,
        })
    }

    pub(super) fn parse_transfer(payload: &'a Value) -> Result<Self, String> {
        let token =
            crate::agent_profile::identifier(&payload["token"]).ok_or("Invalid transfer token.")?;
        let settings = payload["includeSettings"]
            .as_bool()
            .ok_or("Invalid transfer settings selection.")?;
        let server_preferences = match payload.get("includeServerPreferences") {
            Some(value) => value
                .as_bool()
                .ok_or("Invalid server preferences selection.")?,
            None => false,
        };
        let agents = selection(&payload["keys"], 0, MAX_AGENTS)
            .ok_or("Invalid transfer agent selection.")?;
        if agents.is_empty() {
            return Err(
                "Select at least one agent to restore its data and sidebar folders.".into(),
            );
        }
        Ok(Self {
            token,
            agents,
            channels: Vec::new(),
            settings,
            server_preferences,
        })
    }

    fn selection(&self, kind: Kind) -> String {
        match kind {
            Kind::AgentImport => json!([self.agents, self.channels]).to_string(),
            Kind::InstanceTransfer => json!([
                "instance-transfer",
                self.agents,
                self.settings,
                self.server_preferences
            ])
            .to_string(),
        }
    }
}

fn selection(value: &Value, min: usize, max: usize) -> Option<Vec<&str>> {
    let values = value
        .as_array()
        .filter(|values| (min..=max).contains(&values.len()))?;
    let mut keys: Vec<_> = values.iter().map(key).collect::<Option<_>>()?;
    keys.sort_unstable();
    keys.dedup();
    (keys.len() == values.len()).then_some(keys)
}

#[derive(Serialize, Deserialize)]
struct Channel {
    id: String,
    name: String,
    revision: u64,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Receipt {
    pub(super) agents: Vec<String>,
    channels: Vec<Channel>,
    #[serde(default)]
    pub(super) skipped: Vec<Value>,
    skipped_channels: Vec<Value>,
    pub(super) warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sidebar: Option<Value>,
}

impl Receipt {
    pub(super) fn response(&self, backend: &Backend, fresh: bool) -> Value {
        if fresh {
            backend
                .ob
                .event(json!({ "type": "agents-changed", "agents": backend.ob.agents() }));
            if let Some(layout) = &self.sidebar {
                backend
                    .ob
                    .event(json!({ "type": "sidebar-layout-changed", "layout": layout }));
            }
            for channel in &self.channels {
                backend.ob.event(json!({
                    "type": "channels-changed", "channelId": channel.id, "revision": channel.revision,
                }));
            }
        }
        let agents: Vec<_> = self
            .agents
            .iter()
            .filter_map(|id| backend.store.agent(id))
            .map(|agent| backend.ob.summary(&agent))
            .collect();
        self.wire(agents)
    }

    pub(super) fn wire(&self, agents: Vec<Value>) -> Value {
        let channels: Vec<_> = self
            .channels
            .iter()
            .map(|channel| json!({ "id": channel.id, "name": channel.name }))
            .collect();
        json!({
            "agents": agents, "skipped": self.skipped, "channels": channels,
            "skippedChannels": self.skipped_channels, "warnings": self.warnings,
        })
    }
}

pub(super) fn run(
    store: &Store,
    root: &Path,
    staged: Option<&Staged>,
    input: &Input<'_>,
) -> Result<(Receipt, bool), String> {
    run_for(store, root, staged, input, Kind::AgentImport)
}

pub(super) fn run_transfer(
    store: &Store,
    root: &Path,
    staged: Option<&Staged>,
    input: &Input<'_>,
) -> Result<(Receipt, bool), String> {
    run_for(store, root, staged, input, Kind::InstanceTransfer)
}

fn run_for(
    store: &Store,
    root: &Path,
    staged: Option<&Staged>,
    input: &Input<'_>,
    kind: Kind,
) -> Result<(Receipt, bool), String> {
    let selection = input.selection(kind);
    if let Some(receipt) = journal::replay(store, input.token, &selection)? {
        return Ok((receipt, false));
    }

    let staged = staged
        .filter(|staged| staged.token == input.token)
        .ok_or(CLOSED)?;
    let _lock = journal::lock(root)?;
    journal::recover_locked(store, root)?;
    let (mut archive, fingerprint) = match kind {
        Kind::AgentImport => snapshot(&staged.path)?,
        Kind::InstanceTransfer => snapshot_for(&staged.path, kind)?,
    };
    if fingerprint != staged.fingerprint {
        return Err("The ZIP changed after preview. Choose the export again.".into());
    }
    let (manifest, validated) = match kind {
        Kind::AgentImport => {
            let manifest = read_manifest(&mut archive)?;
            let validated = preview(&mut archive, &manifest, &target(store), input.token)?;
            (manifest, validated)
        }
        Kind::InstanceTransfer => {
            transfer::read_preview(&mut archive, &transfer::preview_target(store)?, input.token)?
        }
    };
    let agents = selected(&manifest["agents"], &input.agents, "agent")?;
    let channels = if kind == Kind::AgentImport {
        selected(&validated["channels"], &input.channels, "channel")?
    } else {
        Vec::new()
    };
    require_capacity(&store.db(), agents.len())?;

    let setup = crate::prefs::setup_state(store);
    let mut plans = Vec::with_capacity(agents.len());
    for source in agents {
        let id = source["key"].as_str().ok_or("Invalid agent key.")?;
        let mut profile = json!({
            "name": crate::js::trim(source["name"].as_str().unwrap_or_default()),
            "title": source["title"], "description": source["description"],
            "provider": setup["preferredProvider"], "model": setup["preferredModel"],
        });
        if kind == Kind::InstanceTransfer {
            if let Some(seed) = source["avatarSeed"]
                .as_str()
                .filter(|value| crate::ob::valid_seed(value))
            {
                profile["avatarSeed"] = json!(seed);
            }
            profile["avatarHue"] = source["avatarHue"].clone();
        }
        let mut agent = Ob::new_agent(&profile, |id| root.join("Agents").join(id))?;
        if kind == Kind::InstanceTransfer {
            let mut meta = crate::ob::meta(&agent);
            meta.insert("description".into(), source["description"].clone());
            meta.insert("notifications".into(), source["notifications"].clone());
            agent.meta = Value::Object(meta).to_string();
        }
        plans.push((id, source, agent));
    }
    let ids: Vec<_> = plans.iter().map(|(_, _, agent)| agent.id.clone()).collect();
    let mut receipt = Receipt {
        agents: ids.clone(),
        ..Receipt::default()
    };
    if kind == Kind::InstanceTransfer && !plans.is_empty() {
        warning(
            &mut receipt.warnings,
            "Imported agents use this server's default provider and model.",
        );
    }
    let preview_warnings: Vec<String> =
        serde_json::from_value(validated["warnings"].clone()).map_err(error)?;
    let timezone = crate::timezone::system();
    journal::begin(store, root, input.token, &selection, &ids)?;

    let result = (|| {
        let mut budget = ExtractionBudget::for_kind(kind);
        for (key, source, agent) in &mut plans {
            prepare(
                root,
                input.token,
                &mut archive,
                &mut budget,
                key,
                source,
                agent,
                &mut receipt.warnings,
                kind,
            )?;
        }
        let _layout = (kind == Kind::InstanceTransfer && input.settings)
            .then(crate::sidebar_layout::lock_operations);
        let mut db = store.db();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        require_capacity(&tx, plans.len())?;
        let now = now_ms();
        let mut imported = HashMap::new();
        for (key, source, agent) in &plans {
            Store::insert_agent_in(&tx, agent).map_err(error)?;
            let limit = crate::memories::limit(&tx).max(0) as usize;
            import_memories(&tx, agent, source, limit, kind, &mut receipt.warnings)?;
            add_routines_for(
                source,
                &timezone,
                now,
                &mut receipt.warnings,
                kind,
                |payload| {
                    let mut payload = payload.clone();
                    payload["agentId"] = json!(agent.id);
                    crate::routines::insert_in(&tx, &payload, now).map(|_| ())
                },
            );
            if kind == Kind::InstanceTransfer
                && let Some(index) = source["history"].as_str()
                && crate::instance_transfer::history::restore(
                    &tx,
                    &agent.id,
                    key,
                    index,
                    |path, limit| archive.read(path, limit),
                )?
            {
                warning(
                    &mut receipt.warnings,
                    format!(
                        "{}: details outside the main text conversation were skipped.",
                        agent.name
                    ),
                );
            }
            imported.insert(*key, agent.id.as_str());
        }
        if kind == Kind::InstanceTransfer && input.settings {
            match crate::instance_transfer::settings::plan_restore(
                &tx,
                &manifest["settings"],
                &imported,
            ) {
                Ok(Some(layout)) => {
                    crate::sidebar_layout::save_in(&tx, &layout).map_err(error)?;
                    receipt.sidebar = Some(layout.to_json());
                }
                Ok(None) => {}
                Err(error) => warning(
                    &mut receipt.warnings,
                    format!("Sidebar folders were skipped: {error}"),
                ),
            }
        }
        for channel in channels {
            let source = array(manifest.get("channels"))
                .unwrap_or_default()
                .iter()
                .find(|source| source["key"] == channel["key"])
                .ok_or("Invalid channel key.")?;
            add_channel(
                &tx,
                source,
                channel,
                &imported,
                &timezone,
                now,
                &mut receipt,
            )?;
        }
        for id in &ids {
            journal::publish(root, input.token, id)?;
        }
        for message in preview_warnings {
            warning(&mut receipt.warnings, message);
        }
        journal::complete(&tx, input.token, &receipt)?;
        tx.commit().map_err(error)
    })();
    journal::finish(store, root, result)?;
    Ok((receipt, true))
}

pub(super) fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

pub(super) fn recover(store: &Store, root: &Path) -> Result<(), String> {
    journal::recover(store, root)
}

fn selected<'a>(sources: &'a Value, keys: &[&str], kind: &str) -> Result<Vec<&'a Value>, String> {
    let selected: Vec<_> = sources
        .as_array()
        .into_iter()
        .flatten()
        .filter(|source| {
            source["key"]
                .as_str()
                .is_some_and(|id| keys.binary_search(&id).is_ok())
        })
        .collect();
    if selected.len() != keys.len() {
        return Err(format!("A selected {kind} is not in this export."));
    }
    Ok(selected)
}

pub(super) fn require_capacity(db: &Connection, selected: usize) -> Result<(), String> {
    let limit = crate::host_settings::agent_limit_in(db).map_err(error)?;
    let count: i64 = db
        .query_row("SELECT COUNT(*) FROM agents", [], |row| row.get(0))
        .map_err(error)?;
    if selected != 0 && count + selected as i64 > limit {
        return Err(format!("A host can have up to {limit} agents."));
    }
    Ok(())
}

fn prepare(
    root: &Path,
    token: &str,
    archive: &mut Archive<File>,
    budget: &mut ExtractionBudget,
    key: &str,
    source: &Value,
    agent: &mut Agent,
    warnings: &mut Vec<String>,
    kind: Kind,
) -> Result<(), String> {
    let workspace = journal::stage(root, token, &agent.id, "Agents")?;
    if let Some(files) = relative(&source["files"], key)? {
        if kind == Kind::InstanceTransfer {
            archive.extract_tree_filtered(
                files,
                &workspace,
                budget,
                crate::instance_transfer::workspace_path,
            )?;
        } else {
            archive.extract_tree(files, &workspace.join("imported"), budget)?;
        }
    }
    let skills = array(source.get("skills")).unwrap_or_default();
    if !skills.is_empty() {
        for (index, skill) in skills.iter().enumerate() {
            let folder = relative(skill, key)?.ok_or("Invalid skill path.")?;
            let slug = folder.rsplit('/').next().ok_or("Invalid skill path.")?;
            let target = workspace
                .join("imported-skills")
                .join((index + 1).to_string())
                .join(slug);
            archive.extract_tree(folder, &target, budget)?;
        }
        warning(
            warnings,
            format!(
                "{}: skills were saved to imported-skills for review.",
                agent.name
            ),
        );
    }
    if let Some(path) = relative(&source["avatar"], key)?
        && let Some(bytes) = archive.read(path, crate::agent_duplicate::AVATAR_BYTES as u64)?
        && let Some(mime) = avatar_mime(&bytes)
        && let Some(extension) = crate::agent_duplicate::extension(mime)
    {
        budget.charge(bytes.len() as u64)?;
        let version = uuid::Uuid::new_v4().to_string();
        let folder = journal::stage(root, token, &agent.id, "avatars")?;
        fs::write(folder.join(format!("{version}.{extension}")), bytes).map_err(error)?;
        let mut meta = crate::ob::meta(agent);
        meta.insert("avatar".into(), json!({ "version": version, "type": mime }));
        agent.meta = Value::Object(meta).to_string();
    }
    Ok(())
}

fn memories(source: &Value) -> impl Iterator<Item = &str> {
    array(source.get("memories"))
        .unwrap_or_default()
        .iter()
        .filter_map(|value| name(value, MAX_MEMORY_TEXT))
}

fn import_memories(
    db: &Connection,
    agent: &Agent,
    source: &Value,
    limit: usize,
    kind: Kind,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    let mut inclusions = Vec::new();
    let mem_error = |err: crate::memories::MemErr| err.message();
    if kind == Kind::InstanceTransfer {
        let values = array(source.get("memories")).unwrap_or_default();
        if values.len() > limit {
            warning(
                warnings,
                format!("{}: only {limit} memories fit.", agent.name),
            );
        }
        for value in values.iter().take(limit) {
            if let Some(text) = name(&value["text"], MAX_MEMORY_TEXT) {
                let memory =
                    crate::memories::create_manual(db, &agent.id, text).map_err(mem_error)?;
                if let Some(inclusion) = value["inclusion"].as_str() {
                    inclusions.push((memory.id, inclusion));
                }
            }
        }
    } else {
        for text in memories(source).take(limit) {
            crate::memories::create_manual(db, &agent.id, text).map_err(mem_error)?;
        }
    }
    crate::memories::initialize_selection(db, &agent.id).map_err(mem_error)?;
    for (id, inclusion) in inclusions {
        if let Some(selection) =
            crate::memories::get_selection(db, &agent.id, &id).map_err(mem_error)?
        {
            let change = crate::memories::Change {
                memory_id: id,
                inclusion: inclusion.into(),
                expected_revision: selection.revision,
            };
            if crate::memories::set_inclusions(db, &agent.id, &[change], true).is_err() {
                warning(
                    warnings,
                    format!("{}: a memory inclusion could not be restored.", agent.name),
                );
            }
        }
    }
    Ok(())
}

fn add_routines(
    source: &Value,
    timezone: &str,
    now: i64,
    warnings: &mut Vec<String>,
    insert: impl FnMut(&Value) -> Result<(), String>,
) {
    add_routines_for(source, timezone, now, warnings, Kind::AgentImport, insert)
}

fn add_routines_for(
    source: &Value,
    timezone: &str,
    now: i64,
    warnings: &mut Vec<String>,
    kind: Kind,
    mut insert: impl FnMut(&Value) -> Result<(), String>,
) {
    let anchor = crate::schedule::iso(now);
    let owner = source["name"].as_str().unwrap_or_default();
    let mut paused = 0;
    for (routine, (name, instruction, schedule)) in array(source.get("routines"))
        .unwrap_or_default()
        .iter()
        .filter_map(|routine| routine_fields(routine, &anchor).map(|fields| (routine, fields)))
        .take(MAX_ROUTINES)
    {
        let timezone = routine["timezone"]
            .as_str()
            .filter(|tz| crate::schedule::timezone(tz).is_ok())
            .unwrap_or(timezone);
        let mut payload = json!({
            "name": name, "instruction": instruction, "active": false,
            "timezone": timezone, "schedule": schedule,
        });
        if kind == Kind::InstanceTransfer {
            for field in ["limitPolicy", "missedPolicy", "runIn", "checkScript"] {
                if let Some(value) = routine.get(field) {
                    payload[field] = value.clone();
                }
            }
        }
        match insert(&payload) {
            Ok(()) if routine["active"].as_bool().unwrap_or(true) => paused += 1,
            Ok(()) => {}
            Err(err) => warning(
                warnings,
                format!("{owner}: routine {name} was skipped: {err}"),
            ),
        }
    }
    if paused > 0 {
        warning(
            warnings,
            format!("{owner}: {paused} active routines were imported paused for review."),
        );
    }
}

fn add_channel(
    db: &Connection,
    source: &Value,
    shown: &Value,
    agents: &HashMap<&str, &str>,
    timezone: &str,
    now: i64,
    receipt: &mut Receipt,
) -> Result<(), String> {
    let members: Vec<_> = shown["memberKeys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|member| agents.get(member.as_str()?))
        .map(|id| json!({ "agentId": id }))
        .collect();
    if members.is_empty() {
        receipt.skipped_channels.push(json!({
            "key": shown["key"], "name": shown["name"],
            "reason": "None of this channel's members were imported.",
        }));
        return Ok(());
    }
    let lead = shown["leadKey"].as_str().and_then(|key| agents.get(key));
    if lead.is_none() && !shown["leadKey"].is_null() {
        warning(
            &mut receipt.warnings,
            format!("{}: the leader was not imported.", shown["name"]),
        );
    }
    let draft = json!({
        "name": shown["name"], "title": shown["title"], "members": members,
        "instructions": source["instructions"].as_str().unwrap_or_default(), "leadAgentId": lead,
    });
    let id = uuid::Uuid::new_v4().to_string();
    let revision = crate::channels::insert_import(db, &id, &draft)?;
    for text in memories(source).take(MAX_CHANNEL_MEMORIES) {
        crate::channel_memories::save_in(db, &id, None, text)?;
    }
    add_routines(source, timezone, now, &mut receipt.warnings, |payload| {
        crate::channels::insert_import_routine(db, &id, payload, now).map(|_| ())
    });
    receipt.channels.push(Channel {
        id,
        name: shown["name"].as_str().unwrap_or_default().to_owned(),
        revision,
    });
    Ok(())
}
