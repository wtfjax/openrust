use super::{Staged, reader};
use crate::agent_import::apply::{Receipt, error, require_capacity};
use crate::agent_import::archive::ExtractionBudget;
use crate::agent_import::{MAX_ROUTINES, journal, warning};
use crate::ipc::Backend;
use crate::js;
use crate::ob::Ob;
use crate::store::{Agent, Store, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::Path;

const CLOSED: &str = "This Hermes import preview has expired or was closed.";
const LINKS_CHANGED: &str = "A Hermes profile link changed. Preview the folder again.";
const SOUL_POINTER: &str = "\n\nThe full persona is in imported/hermes/SOUL.md.";

pub(super) struct Input<'a> {
    pub(super) token: &'a str,
    profiles: BTreeMap<&'a str, BTreeSet<&'a str>>,
}

impl<'a> Input<'a> {
    pub(super) fn parse(payload: &'a Value) -> Result<Self, String> {
        let token = crate::agent_import::bounded(&payload["token"], 128)
            .filter(|token| !token.is_empty())
            .ok_or("Invalid Hermes import token.")?;
        let entries = payload["profiles"]
            .as_array()
            .filter(|entries| (1..=reader::MAX_PROFILES).contains(&entries.len()))
            .ok_or("Invalid Hermes profile selection.")?;
        let mut profiles = BTreeMap::new();
        for entry in entries {
            let key = entry["key"]
                .as_str()
                .filter(|key| reader::valid_key(key))
                .ok_or("Invalid Hermes profile selection.")?;
            let allow = entry["allow"]
                .as_array()
                .filter(|values| values.len() <= reader::MAX_ITEMS)
                .ok_or("Invalid Hermes profile selection.")?;
            let values: BTreeSet<_> = allow
                .iter()
                .map(|value| {
                    crate::agent_import::bounded(value, 144).filter(|item| !item.is_empty())
                })
                .collect::<Option<_>>()
                .ok_or("Invalid Hermes profile selection.")?;
            if values.len() != allow.len() || profiles.insert(key, values).is_some() {
                return Err("Invalid Hermes profile selection.".into());
            }
        }
        Ok(Self { token, profiles })
    }

    fn selection(&self) -> String {
        json!({ "hermes": self.profiles }).to_string()
    }
}

struct Plan<'a> {
    source: &'a reader::Profile,
    allow: &'a BTreeSet<&'a str>,
    new_agent: Option<Agent>,
}

pub(super) fn respond(backend: &Backend, receipt: &Receipt, fresh: bool) -> Value {
    if fresh {
        for id in &receipt.agents {
            crate::memories::changed(&backend.ob, id);
            crate::routines::changed(&backend.ob, id);
        }
    }
    receipt.response(backend, fresh)
}

pub(super) fn run(
    store: &Store,
    root: &Path,
    staged: Option<&Staged>,
    input: &Input<'_>,
) -> Result<(Receipt, bool), String> {
    let selection = input.selection();
    if let Some(receipt) = journal::replay(store, input.token, &selection)? {
        return Ok((receipt, false));
    }
    let staged = staged
        .filter(|staged| staged.token == input.token)
        .ok_or(CLOSED)?;
    let _lock = journal::lock(root)?;
    journal::recover_locked(store, root)?;

    let setup = crate::prefs::setup_state(store);
    let mut plans = Vec::new();
    let mut linked = HashSet::new();
    for (key, allow) in &input.profiles {
        let source = staged
            .preview
            .profiles
            .iter()
            .find(|profile| profile.key.as_str() == *key)
            .ok_or("A selected Hermes profile is absent from the preview.")?;
        let new_agent = if let Some(id) = &source.linked {
            if !linked.insert(id) {
                return Err("Multiple selected Hermes profiles refer to the same agent.".into());
            }
            None
        } else {
            let provider = setup["preferredProvider"]
                .as_str()
                .filter(|provider| wire_provider(provider));
            let profile = json!({
                "name": source.name, "description": description(source.persona.as_deref(), true),
                "provider": provider, "model": provider.and_then(|_| setup["preferredModel"].as_str()),
            });
            Some(Ob::new_agent(&profile, |id| root.join("Agents").join(id))?)
        };
        plans.push(Plan {
            source,
            allow,
            new_agent,
        });
    }
    let ids: Vec<_> = plans
        .iter()
        .filter_map(|plan| plan.new_agent.as_ref().map(|agent| agent.id.clone()))
        .collect();
    require_capacity(&store.db(), ids.len())?;
    journal::begin(store, root, input.token, &selection, &ids)?;
    let mut receipt = Receipt::default();

    let result = (|| {
        let mut budget = ExtractionBudget::default();
        for plan in &plans {
            if let Some(agent) = &plan.new_agent {
                let path = journal::stage(root, input.token, &agent.id, "Agents")?;
                write_assets(plan, &path, &mut budget, &mut receipt.warnings)?;
            }
        }
        let mut db = store.db();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(error)?;
        require_capacity(&tx, ids.len())?;
        for plan in &plans {
            persist(&tx, plan, &mut receipt)?;
        }
        for id in &ids {
            journal::publish(root, input.token, id)?;
        }
        journal::complete(&tx, input.token, &receipt)?;
        tx.commit().map_err(error)
    })();
    journal::finish(store, root, result)?;
    Ok((receipt, true))
}

fn description(persona: Option<&str>, has_copy: bool) -> String {
    let persona = persona.unwrap_or_default();
    let max = crate::agent_import::AGENT_DESCRIPTION_LIMIT;
    if js::len(persona) > max && has_copy {
        let excerpt = js::slice(persona, max - js::len(SOUL_POINTER));
        format!("{}{SOUL_POINTER}", excerpt.trim_end())
    } else {
        js::slice(persona, max)
    }
}

fn approved(plan: &Plan<'_>, item: &str) -> bool {
    plan.allow.contains(item)
        && plan.source.view["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|shown| shown["id"] == item && shown["status"] == "approve")
}

fn write_assets(
    plan: &Plan<'_>,
    path: &Path,
    budget: &mut ExtractionBudget,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    let imported = path.join("imported/hermes");
    if let Some(persona) = plan.source.persona.as_deref()
        && js::len(persona) > crate::agent_import::AGENT_DESCRIPTION_LIMIT
    {
        budget.charge(persona.len() as u64)?;
        fs::create_dir_all(&imported).map_err(error)?;
        fs::write(imported.join("SOUL.md"), persona).map_err(error)?;
    }
    let mut copied = 0;
    for skill in &plan.source.skills.packages {
        if !skill.scripts || approved(plan, &format!("skill:{}", skill.slug)) {
            skill.copy(&plan.source.directory, &imported.join("skills"), budget)?;
            copied += 1;
        }
    }
    if copied > 0 {
        warning(
            warnings,
            format!(
                "{}: skill files were saved in imported/hermes/skills for review.",
                plan.source.name
            ),
        );
    }
    Ok(())
}

fn persist(db: &Connection, plan: &Plan<'_>, receipt: &mut Receipt) -> Result<(), String> {
    let source = plan.source;
    let current: Option<String> = db
        .query_row(
            "SELECT agent_id FROM hermes_import_links WHERE profile_path=?1",
            [&source.path_key],
            |row| row.get(0),
        )
        .optional()
        .map_err(error)?;
    if current.is_some() && current.as_deref() != source.linked.as_deref() {
        return Err(LINKS_CHANGED.into());
    }
    let now = now_ms();
    let id = if let Some(agent) = &plan.new_agent {
        Store::insert_agent_in(db, agent).map_err(error)?;
        agent.id.clone()
    } else {
        let id = source.linked.as_ref().ok_or(LINKS_CHANGED)?;
        let mut agent = Store::agent_in(db, id)
            .map_err(error)?
            .ok_or(LINKS_CHANGED)?;
        // The fixed renderer decoder accepts the upstream built-in provider IDs.
        if !wire_provider(&agent.provider) {
            receipt.skipped.push(json!({
                "key": source.key, "name": source.name, "reason": "This linked agent uses a custom provider.",
            }));
            return Ok(());
        }
        if let Some(persona) = &source.persona {
            let description = description(Some(persona), false);
            let mut meta = crate::ob::meta(&agent);
            meta.insert("description".into(), json!(description));
            meta.insert("profileUpdatedAt".into(), json!(now));
            agent.meta = Value::Object(meta).to_string();
            agent.instructions = description;
            Store::update_agent_in(db, &agent).map_err(error)?;
            if js::len(persona) > crate::agent_import::AGENT_DESCRIPTION_LIMIT {
                warning(
                    &mut receipt.warnings,
                    format!(
                        "{}: long persona shortened for the linked agent.",
                        source.name
                    ),
                );
            }
        }
        if source
            .skills
            .packages
            .iter()
            .any(|skill| !skill.scripts || approved(plan, &format!("skill:{}", skill.slug)))
        {
            warning(
                &mut receipt.warnings,
                format!(
                    "{}: skill files for linked agents remain in the Hermes folder.",
                    source.name
                ),
            );
        }
        id.clone()
    };
    add_memories(db, source, &id, &mut receipt.warnings)?;
    add_routines(db, source, &id, now, &mut receipt.warnings)?;
    if source.view["items"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|item| {
            item["kind"] == "mcpServer" && item["id"].as_str().is_some_and(|id| approved(plan, id))
        })
    {
        warning(
            &mut receipt.warnings,
            format!(
                "{}: approved MCP servers stay in the Hermes configuration.",
                source.name
            ),
        );
    }
    db.execute(
        "INSERT INTO hermes_import_links(profile_path, agent_id) VALUES (?1, ?2)
         ON CONFLICT(profile_path) DO UPDATE SET agent_id=excluded.agent_id",
        params![source.path_key, id],
    )
    .map_err(error)?;
    receipt.agents.push(id);
    Ok(())
}

fn wire_provider(provider: &str) -> bool {
    matches!(
        provider,
        "codex"
            | "claude"
            | "grok"
            | "opencode"
            | "antigravity"
            | "cursor"
            | "cline"
            | "pi"
            | "muse"
            | "inception"
            | "deepseek"
            | "openrouter"
            | "hermes"
            | "acp"
            | "kimi"
            | "devin"
            | "copilot"
            | "mistral"
    )
}

fn add_memories(
    db: &Connection,
    source: &reader::Profile,
    id: &str,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    let existing = crate::memories::list(db, id).map_err(|err| err.message())?;
    let known: HashSet<_> = existing.iter().map(|memory| memory.text.as_str()).collect();
    let fitting: Vec<_> = source
        .memories
        .iter()
        .filter(|text| !known.contains(text.as_str()))
        .collect();
    let limit = crate::memories::limit(db).max(0) as usize;
    let room = limit.saturating_sub(existing.len());
    if source.oversized_memories > 0 || fitting.len() > room {
        warning(
            warnings,
            format!(
                "{}: some memories exceed the local length or count limit.",
                source.name
            ),
        );
    }
    for memory in fitting.into_iter().take(room) {
        crate::memories::create_manual(db, id, memory).map_err(|err| err.message())?;
    }
    if existing.is_empty() {
        crate::memories::initialize_selection(db, id).map_err(|err| err.message())?;
    }
    Ok(())
}

fn add_routines(
    db: &Connection,
    source: &reader::Profile,
    id: &str,
    now: i64,
    warnings: &mut Vec<String>,
) -> Result<(), String> {
    let mut query = db
        .prepare("SELECT name FROM routines WHERE agent_id=?1")
        .map_err(error)?;
    let mut known = query
        .query_map([id], |row| row.get::<_, String>(0))
        .map_err(error)?
        .collect::<Result<HashSet<_>, _>>()
        .map_err(error)?;
    drop(query);
    let mut count = 0;
    for routine in &source.routines {
        let name = routine["name"].as_str().unwrap_or_default();
        if known.contains(name) {
            continue;
        }
        if known.len() >= MAX_ROUTINES {
            warning(
                warnings,
                format!(
                    "{}: some routines exceed the local count limit.",
                    source.name
                ),
            );
            break;
        }
        let mut input = routine.clone();
        input["agentId"] = json!(id);
        match crate::routines::insert_in(db, &input, now) {
            Ok(_) => {
                known.insert(name.to_owned());
                count += 1;
            }
            Err(err) => warning(
                warnings,
                format!("{}: routine {name} was skipped: {err}", source.name),
            ),
        }
    }
    if count > 0 {
        warning(
            warnings,
            format!("{}: {count} routines were imported paused.", source.name),
        );
    }
    Ok(())
}
