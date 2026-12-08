//! Save a reviewed agent profile, following OpenBot's `profile-save.ts`.

use crate::ipc::Backend;
use crate::ob::Ob;
use crate::sidebar_layout::{self, Layout};
use crate::store::{Agent, Store, new_id, now_ms};
use rusqlite::params;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Mutex;

const INVALID: &str = "Provide a valid reviewed profile and initial message.";
const GONE: &str = "This agent no longer exists.";
static SAVES: Mutex<()> = Mutex::new(());

struct Profile<'a> {
    operation: &'a str,
    agent: Option<&'a str>,
    name: &'a str,
    title: &'a str,
    description: &'a str,
    seed: &'a str,
    hue: Value,
    section: Option<&'a str>,
    initial: Option<&'a str>,
}

pub(crate) fn bounded(value: &Value, max: usize) -> Option<&str> {
    value.as_str().filter(|s| crate::js::len(s) <= max)
}

pub(crate) fn identifier(value: &Value) -> Option<&str> {
    bounded(value, 128).filter(|s| !s.is_empty())
}

pub(crate) struct Draft<'a> {
    pub name: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub seed: &'a str,
    pub hue: Value,
    pub section: Option<&'a str>,
}

impl Draft<'_> {
    pub fn parse(draft: &Value) -> Option<Draft<'_>> {
        let name = bounded(&draft["name"], 80)?;
        let title = bounded(&draft["title"], 120)?;
        let description = bounded(&draft["description"], 2_000)?;
        let seed = draft["avatarSeed"]
            .as_str()
            .filter(|s| crate::ob::valid_seed(s))?;
        let hue = match draft.get("avatarHue")? {
            Value::Null => Value::Null,
            v => {
                let hue = v.as_f64()?;
                [0, 30, 55, 100, 150, 185, 215, 245, 280, 320]
                    .into_iter()
                    .find(|n| f64::from(*n) == hue)
                    .map(|n| json!(n))?
            }
        };
        let section = match draft.get("sectionId")? {
            Value::Null => None,
            id => Some(identifier(id)?),
        };
        Some(Draft {
            name,
            title,
            description,
            seed,
            hue,
            section,
        })
    }

    pub fn reviewed(self) -> Option<Self> {
        let name = crate::js::trim(self.name);
        let title = crate::js::trim(self.title);
        let description = crate::js::trim(self.description);
        (!name.is_empty() && !description.is_empty()).then_some(Self {
            name,
            title,
            description,
            ..self
        })
    }

    pub fn to_json(&self) -> Value {
        json!({ "name": self.name, "title": self.title, "description": self.description,
            "avatarSeed": self.seed, "avatarHue": self.hue, "sectionId": self.section })
    }
}

fn parse(input: &Value) -> Option<Profile<'_>> {
    let optional = |key| input.get(key).filter(|v| !crate::js::is_undefined(v));
    let operation = bounded(&input["operationId"], 36)?;
    let uuid = uuid::Uuid::parse_str(operation).ok()?;
    if operation.len() != 36
        || uuid.get_version_num() != 4
        || uuid.get_variant() != uuid::Variant::RFC4122
    {
        return None;
    }
    let agent = match optional("agentId") {
        Some(id) => Some(identifier(id)?),
        None => None,
    };
    let initial = match optional("initialMessage") {
        Some(text) => Some(crate::js::trim(bounded(text, 100_000)?)),
        None => None,
    };
    if agent.is_none() && initial.is_none_or(str::is_empty) {
        return None;
    }
    let Draft {
        name,
        title,
        description,
        seed,
        hue,
        section,
    } = Draft::parse(&input["draft"])?.reviewed()?;
    Some(Profile {
        operation,
        agent,
        name,
        title,
        description,
        seed,
        hue,
        section,
        initial,
    })
}

fn choose_model<'a>(models: &'a [Value], provider: &str, model: Option<&str>) -> Option<&'a Value> {
    let for_provider = |id: &str, model_id: Option<&str>| {
        models
            .iter()
            .find(|m| m["provider"] == id && model_id.is_none_or(|mid| m["id"] == mid))
    };
    let default = |provider| match provider {
        "claude" => Some("claude-haiku-5-5"),
        "codex" => Some("gpt-6-luna"),
        _ => None,
    };
    model
        .and_then(|id| for_provider(provider, Some(id)))
        .or_else(|| for_provider(provider, default(provider)))
        .or_else(|| for_provider(provider, None))
        .or_else(|| {
            let fallback = models.first()?["provider"].as_str()?;
            for_provider(fallback, default(fallback)).or_else(|| for_provider(fallback, None))
        })
}

pub(crate) fn preferred_model(b: &Backend) -> Result<Value, String> {
    let setup = crate::prefs::setup_state(&b.store);
    let provider = setup["preferredProvider"].as_str().unwrap_or("claude");
    let hidden = crate::model_visibility::hidden(&b.store);
    let choices = crate::status::models_with_custom(&b.detected, &b.store);
    let models = choices
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| {
            let provider = model["provider"].as_str().unwrap_or_default();
            let id = model["id"].as_str().unwrap_or_default();
            !hidden.get(provider).is_some_and(|set| set.contains(id))
        })
        .cloned()
        .collect::<Vec<_>>();
    choose_model(&models, provider, setup["preferredModel"].as_str()).cloned().ok_or_else(|| {
        format!("{} has no model available, and no other signed-in provider has one. Sign in to a provider, or change the default provider in Server settings → Providers.", crate::providers::label(provider))
    })
}

fn new_agent(b: &Backend) -> Result<Agent, String> {
    crate::agent_duplicate::require_room(&b.store)?;
    let chosen = preferred_model(b)?;
    let id = new_id();
    Ok(Agent {
        workspace: crate::paths::agent_workspace(&id)
            .to_string_lossy()
            .into_owned(),
        id,
        provider: chosen["provider"].as_str().unwrap_or("claude").into(),
        model: chosen["id"].as_str().unwrap_or("default").into(),
        meta: json!({ "reasoningEffort": chosen["defaultReasoningEffort"] }).to_string(),
        created_at: now_ms(),
        ..Default::default()
    })
}

fn commit(
    store: &Store,
    id: &str,
    new: Option<Agent>,
    profile: &Profile<'_>,
    layout: Option<&Layout>,
    receipt: &str,
) -> Result<(Agent, Option<Agent>), String> {
    let mut db = store.db();
    let tx = db.transaction().map_err(|e| e.to_string())?;
    let previous = Store::agent_in(&tx, id).map_err(|e| e.to_string())?;
    let is_new = new.is_some();
    let mut agent = new.or_else(|| previous.clone()).ok_or(GONE)?;
    let mut meta = crate::ob::meta(&agent);
    if meta.get("avatarHue").unwrap_or(&Value::Null) != &profile.hue {
        meta.remove("avatarColor");
    }
    meta.remove("avatar");
    meta.insert("avatarHue".into(), profile.hue.clone());
    meta.insert("avatarSeed".into(), json!(profile.seed));
    meta.insert("title".into(), json!(profile.title));
    meta.insert("description".into(), json!(profile.description));
    meta.insert("profileUpdatedAt".into(), json!(now_ms()));
    agent.meta = Value::Object(meta).to_string();
    agent.name = profile.name.into();
    agent.instructions = profile.description.into();

    if is_new {
        Store::insert_agent_in(&tx, &agent).map_err(|e| e.to_string())?;
        Store::enqueue_in(&tx, id, "Você", "user", profile.initial.unwrap_or_default())
            .map_err(|e| e.to_string())?;
    } else {
        tx.execute(
            "UPDATE agents SET name=?2, instructions=?3, meta=?4 WHERE id=?1",
            params![id, agent.name, agent.instructions, agent.meta],
        )
        .map_err(|e| e.to_string())?;
    }
    if let Some(layout) = layout {
        sidebar_layout::save_in(&tx, layout).map_err(|e| e.to_string())?;
    }
    Store::set_setting_in(&tx, receipt, id).map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok((agent, previous))
}

fn existing_result(ob: &Ob, profile: &Profile<'_>, id: &str) -> Result<Value, String> {
    if profile.agent.is_some_and(|agent| agent != id) {
        return Err("This save belongs to another agent.".into());
    }
    let agent = ob
        .store
        .agent(id)
        .ok_or("The saved agent no longer exists.")?;
    Ok(json!({ "agent": ob.summary(&agent), "layout": sidebar_layout::load(ob).to_json() }))
}

fn save(b: &Backend, input: &Value) -> Result<Value, String> {
    let profile = parse(input).ok_or(INVALID)?;
    let _guard = SAVES.lock().unwrap_or_else(|e| e.into_inner());
    let ob = &b.ob;
    let receipt = format!("agent-profile:{}", profile.operation);
    if let Some(id) = ob.store.setting(&receipt) {
        return existing_result(ob, &profile, &id);
    }
    let new = match profile.agent {
        Some(id) => {
            if crate::agent_duplicate::is_pending(id) || ob.store.agent(id).is_none() {
                return Err(GONE.into());
            }
            None
        }
        None => Some(new_agent(b)?),
    };
    let id = profile
        .agent
        .or_else(|| new.as_ref().map(|a| a.id.as_str()))
        .ok_or(INVALID)?
        .to_owned();
    let created = new.is_some();
    let ((agent, previous), layout) =
        sidebar_layout::with_profile_assignment(ob, &id, profile.section, |layout| {
            let workspace = new.as_ref().map(|a| Path::new(&a.workspace).to_path_buf());
            if let Some(path) = &workspace {
                std::fs::create_dir(path).map_err(|e| e.to_string())?;
            }
            let result = commit(&ob.store, &id, new, &profile, layout, &receipt);
            if result.is_err() {
                if let Some(path) = workspace {
                    let _ = std::fs::remove_dir(path);
                }
            }
            result
        })?;
    if let Some((path, _, _)) = previous.as_ref().and_then(crate::agent_duplicate::resolve) {
        let _ = std::fs::remove_file(path);
    }
    crate::providers::write_instruction_files(&agent);
    ob.event(json!({ "type": "agents-changed", "agents": ob.agents() }));
    if created {
        ob.rt.changed();
        ob.rt.notify();
    }
    Ok(json!({ "agent": ob.summary(&agent), "layout": layout }))
}

pub fn handle(b: &Backend, channel: &str, input: &Value) -> Option<Result<Value, String>> {
    (channel == "agent:save-profile").then(|| save(b, input))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> Value {
        json!({
            "operationId": "01234567-0123-4123-8123-0123456789ab",
            "draft": {
                "name": " Ágata ", "title": " Research ", "description": " Review documents. ",
                "avatarSeed": "seed", "avatarHue": 30, "sectionId": null
            },
            "initialMessage": " First task "
        })
    }

    #[test]
    fn validates_the_review_and_requires_initial_message_only_for_creation() {
        let mut p = payload();
        let draft = parse(&p).unwrap();
        assert_eq!(draft.name, "Ágata");
        assert_eq!(draft.initial, Some("First task"));
        p["initialMessage"] = json!("  ");
        assert!(parse(&p).is_none());
        p["agentId"] = json!("a");
        assert!(parse(&p).is_some());
        p["draft"]["avatarHue"] = json!(31);
        assert!(parse(&p).is_none());
    }

    #[test]
    fn creation_saves_queue_and_receipt_in_the_same_transaction() {
        let store = Store::memory();
        let input = payload();
        let profile = parse(&input).unwrap();
        let new = || Agent {
            id: "a".into(),
            provider: "claude".into(),
            ..Default::default()
        };
        store
            .db()
            .execute_batch(
                "CREATE TRIGGER reject_receipt BEFORE INSERT ON settings WHEN NEW.key = 'receipt'\n\
             BEGIN SELECT RAISE(ABORT, 'test receipt write failure'); END;",
            )
            .unwrap();
        assert!(
            commit(
                &store,
                "a",
                Some(new()),
                &profile,
                Some(&Layout::default()),
                "receipt"
            )
            .is_err()
        );
        assert!(store.agent("a").is_none());
        assert!(store.queue("a").is_empty());
        assert!(store.setting("sidebar-layout").is_none());

        store
            .db()
            .execute_batch("DROP TRIGGER reject_receipt")
            .unwrap();
        commit(
            &store,
            "a",
            Some(new()),
            &profile,
            Some(&Layout::default()),
            "receipt",
        )
        .unwrap();
        assert_eq!(store.agent("a").unwrap().name, "Ágata");
        assert_eq!(store.queue("a")[0].content, "First task");
        assert_eq!(store.setting("receipt").as_deref(), Some("a"));
    }
}
