//! Agent template previews, public details and bundled Store installs.

pub(crate) mod links;
mod public;

use crate::ob::{LOCAL_SERVER, Ob};
use crate::store::{Agent, Store, now_ms};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use rusqlite::TransactionBehavior;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};

const CATALOG_INVALID: &str = "This bundled agent template is invalid.";
const NOT_FOUND: &str = "This agent template is unavailable in the local catalog.";
const CHANGED: &str = "This agent template changed since you opened it.";
const LOCAL_ONLY: &str = "Agent templates are only available for the local server.";
pub(crate) const AGENT_NAME_LIMIT: usize = 80;
pub(crate) const AGENT_TITLE_LIMIT: usize = 120;
pub(crate) const AGENT_DESCRIPTION_LIMIT: usize = 2_000;
pub(crate) const ROUTINE_NAME_LIMIT: usize = 80;
pub(crate) const ROUTINE_INSTRUCTION_LIMIT: usize = 100_000;

struct Install<'a> {
    id: &'a str,
    timezone: &'a str,
    expected_updated_at: &'a str,
}

pub(crate) fn bounded(value: &Value, max: usize) -> Option<&str> {
    value.as_str().filter(|value| crate::js::len(value) <= max)
}

pub(crate) fn required(value: &Value, max: usize) -> Option<&str> {
    bounded(value, max).filter(|value| !crate::js::trim(value).is_empty())
}

fn valid_id(id: &str) -> bool {
    id.len() == 22
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Store listing identifiers have a different wire format from share identifiers.
/// Derive a stable identifier for the bundled version of each listing.
fn template_id(listing_id: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"openrust:catalog-template:v1\0");
    hash.update(listing_id.as_bytes());
    URL_SAFE_NO_PAD.encode(&hash.finalize()[..16])
}

fn valid_hue(hue: &Value) -> bool {
    hue.is_null()
        || hue.as_f64().is_some_and(|value| {
            [0, 30, 55, 100, 150, 185, 215, 245, 280, 320]
                .into_iter()
                .any(|hue| f64::from(hue) == value)
        })
}

fn released_routine(routine: &Value) -> bool {
    required(&routine["name"], ROUTINE_NAME_LIMIT).is_some()
        && required(&routine["instruction"], ROUTINE_INSTRUCTION_LIMIT).is_some()
        && routine["active"].is_boolean()
        && crate::schedule::Schedule::parse(&routine["schedule"]).is_some_and(|s| !s.is_once())
}

fn catalog_snapshot(listing: &Value, id: &str) -> Result<Value, String> {
    let name = required(&listing["name"], AGENT_NAME_LIMIT).ok_or(CATALOG_INVALID)?;
    let title = bounded(&listing["title"], AGENT_TITLE_LIMIT).ok_or(CATALOG_INVALID)?;
    let description =
        required(&listing["description"], AGENT_DESCRIPTION_LIMIT).ok_or(CATALOG_INVALID)?;
    let updated_at = required(&listing["updatedAt"], 64)
        .filter(|value| crate::schedule::parse_instant(value).is_some())
        .ok_or(CATALOG_INVALID)?;
    let creator = listing["creatorName"].as_str().ok_or(CATALOG_INVALID)?;
    let seed = listing["avatarSeed"]
        .as_str()
        .filter(|seed| crate::ob::valid_seed(seed))
        .ok_or(CATALOG_INVALID)?;
    if listing.get("avatarHue").is_none() || !valid_hue(&listing["avatarHue"]) {
        return Err(CATALOG_INVALID.into());
    }
    let skills = listing["skills"]
        .as_array()
        .filter(|skills| skills.len() <= 32)
        .ok_or(CATALOG_INVALID)?;
    let mut slugs = std::collections::HashSet::new();
    let skills = skills
        .iter()
        .map(|reference| {
            let skill_id = required(&reference["skillId"], 128).ok_or(CATALOG_INVALID)?;
            let catalog = crate::marketplace::skill(skill_id).ok_or(CATALOG_INVALID)?;
            let slug = required(&reference["slug"], 64).ok_or(CATALOG_INVALID)?;
            if !slugs.insert(slug)
                || reference["slug"] != catalog["slug"]
                || required(&reference["name"], 80).is_none()
                || required(&reference["versionId"], 128).is_none()
                || reference["versionId"] != catalog["versionId"]
                || !reference["version"]
                    .as_u64()
                    .is_some_and(|version| version > 0)
                || reference["version"] != catalog["version"]
            {
                return Err(CATALOG_INVALID);
            }
            Ok(json!({
                "kind": "marketplace", "skillId": skill_id, "versionId": reference["versionId"],
                "slug": slug, "name": reference["name"], "version": reference["version"],
            }))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let routines = listing["routines"]
        .as_array()
        .filter(|routines| routines.len() <= 64 && routines.iter().all(released_routine))
        .ok_or(CATALOG_INVALID)?;
    let detail = json!({
        "id": id, "name": crate::js::trim(name), "title": crate::js::trim(title),
        "description": crate::js::trim(description), "avatarSeed": seed,
        "avatarHue": listing["avatarHue"], "avatarUrl": null, "creatorName": creator,
        "updatedAt": updated_at, "skills": skills, "routines": routines,
    });
    if detail.to_string().len() > 1_000_000 {
        return Err(CATALOG_INVALID.into());
    }
    Ok(detail)
}

fn bundled(id: &str) -> Option<Result<Value, String>> {
    crate::marketplace::catalog()
        .agents
        .iter()
        .find(|entry| {
            entry["id"]
                .as_str()
                .is_some_and(|listing| template_id(listing) == id)
        })
        .map(|listing| catalog_snapshot(listing, id))
}

fn get(id: &str) -> Result<Value, String> {
    if !valid_id(id) {
        return Err("The agent template link is invalid.".into());
    }
    bundled(id).unwrap_or_else(|| Err(NOT_FOUND.into()))
}

fn read(id: &str) -> Result<Value, String> {
    if !valid_id(id) {
        return Err("The agent template link is invalid.".into());
    }
    bundled(id).unwrap_or_else(|| public::get(id))
}

fn parse_install(input: &Value) -> Result<Install<'_>, String> {
    if !input.is_object() {
        return Err("Invalid agent installation.".into());
    }
    let id = required(&input["templateId"], 128).ok_or("templateId is required.")?;
    let timezone = required(&input["timezone"], 255).ok_or("timezone is required.")?;
    let expected_updated_at =
        required(&input["expectedUpdatedAt"], 64).ok_or("expectedUpdatedAt is required.")?;
    crate::schedule::timezone(timezone).map_err(|_| "The local timezone is invalid.")?;
    Ok(Install {
        id,
        timezone,
        expected_updated_at,
    })
}

fn install(
    store: &Store,
    input: &Value,
    workspace: impl FnOnce(&str) -> PathBuf,
) -> Result<Agent, String> {
    let input = parse_install(input)?;
    let detail = get(input.id)?;
    if detail["updatedAt"] != input.expected_updated_at {
        return Err(CHANGED.into());
    }
    crate::agent_duplicate::require_room(store)?;
    stage_agent(store, &detail, input.timezone, workspace)
}

fn stage_agent(
    store: &Store,
    detail: &Value,
    timezone: &str,
    workspace: impl FnOnce(&str) -> PathBuf,
) -> Result<Agent, String> {
    let setup = crate::prefs::setup_state(store);
    let mut profile = detail.clone();
    profile["provider"] = setup["preferredProvider"].clone();
    profile["model"] = setup["preferredModel"].clone();
    let agent = Ob::new_agent(&profile, workspace)?;
    let path = Path::new(&agent.workspace);
    // An existing directory is never used or cleaned up by this install.
    std::fs::create_dir(path).map_err(|error| error.to_string())?;
    let result = (|| {
        for skill in detail["skills"].as_array().ok_or(CATALOG_INVALID)? {
            let id = skill["skillId"].as_str().ok_or(CATALOG_INVALID)?;
            crate::skills::install(&agent, id, false)?;
        }
        crate::providers::write_instruction_files(&agent);

        let mut db = store.db();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| error.to_string())?;
        let limit = crate::host_settings::agent_limit_in(&tx).map_err(|error| error.to_string())?;
        let count: i64 = tx
            .query_row("SELECT COUNT(*) FROM agents", [], |row| row.get(0))
            .map_err(|error| error.to_string())?;
        if count >= limit {
            return Err(format!("A host can have up to {limit} agents."));
        }
        Store::insert_agent_in(&tx, &agent).map_err(|error| error.to_string())?;
        let now = now_ms();
        for routine in detail["routines"].as_array().ok_or(CATALOG_INVALID)? {
            let mut schedule = routine["schedule"].clone();
            if schedule["kind"] == "interval" {
                schedule["anchorAt"] = json!(crate::schedule::iso(now));
            }
            crate::routines::insert_in(
                &tx,
                &json!({
                    "agentId": agent.id, "name": routine["name"], "instruction": routine["instruction"],
                    "active": routine["active"], "timezone": timezone, "schedule": schedule,
                }),
                now,
            )?;
        }
        tx.commit().map_err(|error| error.to_string())
    })();
    if let Err(error) = result {
        if let Err(cleanup) = std::fs::remove_dir_all(path) {
            return Err(format!(
                "{error} The incomplete workspace could not be removed: {cleanup}"
            ));
        }
        return Err(error);
    }
    Ok(agent)
}

fn avatar_image(agent: &Agent) -> Option<Value> {
    let (path, mime, _) = crate::agent_duplicate::resolve(agent)?;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(crate::agent_duplicate::AVATAR_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    crate::agent_duplicate::valid_image(&mime, &bytes).then(
        || json!({ "mimeType": mime, "bytes": { "__openrustBytes": STANDARD.encode(bytes) } }),
    )
}

fn preview(ob: &Ob, id: &Value) -> Result<Value, String> {
    let id = required(id, 128).ok_or("agentId is required.")?;
    let agent = ob
        .store
        .agent(id)
        .filter(|agent| !crate::agent_duplicate::is_pending(&agent.id))
        .ok_or("Choose a local agent.")?;
    let summary = ob.summary(&agent);
    let meta = crate::ob::meta(&agent);
    let description = meta
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or(&agent.instructions);
    let (skills, skills_error) = match crate::skills::template_skills(&agent) {
        Ok(skills) => (skills, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    let routines = crate::routines::list(&ob.store, id)
        .into_iter()
        .map(|routine| {
            json!({
                "name": routine.name, "instruction": routine.instruction,
                "active": routine.active, "schedule": routine.schedule,
            })
        })
        .filter(released_routine)
        .collect::<Vec<_>>();
    let hue = &summary["avatarHue"];
    Ok(json!({
        "agentId": id, "name": crate::js::trim(&agent.name),
        "title": crate::js::trim(summary["title"].as_str().unwrap_or("")),
        "description": crate::js::trim(description),
        "avatarSeed": summary["avatarSeed"], "avatarHue": if valid_hue(hue) { hue.clone() } else { Value::Null },
        "avatarUrl": summary["avatarUrl"], "avatarImage": avatar_image(&agent),
        "updatedAt": summary["updatedAt"], "publication": null,
        "skills": skills, "skillsError": skills_error, "routines": routines,
    }))
}

fn local_payload(arg: &Value) -> Result<&Value, String> {
    match arg.get("serverId").and_then(Value::as_str) {
        Some(LOCAL_SERVER) => arg
            .get("payload")
            .ok_or_else(|| "A request payload is required.".into()),
        Some(_) => Err(LOCAL_ONLY.into()),
        None => Err("serverId is required.".into()),
    }
}

fn install_and_notify(ob: &Ob, payload: &Value, scoped: bool) -> Result<Value, String> {
    let agent = install(&ob.store, payload, crate::paths::agent_workspace)?;
    crate::routines::arm();
    ob.event(json!({ "type": "agents-changed", "agents": ob.agents() }));
    ob.event(json!({ "type": "routines-changed", "agentId": agent.id }));
    if scoped {
        Ok(json!({ "id": agent.id, "name": agent.name }))
    } else {
        Ok(json!({ "agent": ob.summary(&agent) }))
    }
}

pub(crate) fn handle(ob: &Ob, channel: &str, arg: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        // coverage-partial: agent:admin:preview-template — prévia local, sem publicação ou leitura remota.
        "agent:admin:preview-template" => {
            local_payload(arg).and_then(|payload| preview(ob, payload))
        }
        // coverage-partial: agent:admin:add-template-agent — instalação no servidor local pelo catálogo empacotado.
        "agent:admin:add-template-agent" => {
            local_payload(arg).and_then(|payload| install_and_notify(ob, payload, true))
        }
        "agent-templates:preview" => preview(ob, arg),
        "agent-templates:get" => required(arg, 128)
            .ok_or_else(|| "templateId is required.".to_owned())
            .and_then(read),
        // coverage-partial: agent-templates:install — instalação pelo catálogo empacotado, sem modelos públicos externos.
        "agent-templates:install" => install_and_notify(ob, arg, false),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct Workspace(PathBuf);

    impl Workspace {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("openrust-templates-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Workspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn first_template() -> Value {
        let listing = &crate::marketplace::catalog().agents[0];
        get(&template_id(listing["id"].as_str().unwrap())).unwrap()
    }

    #[test]
    fn each_bundled_entry_projects_to_an_installable_template() {
        let agents = &crate::marketplace::catalog().agents;
        assert!(!agents.is_empty());
        let mut ids = std::collections::HashSet::new();
        for agent in agents {
            let id = template_id(agent["id"].as_str().unwrap());
            assert!(valid_id(&id) && ids.insert(id.clone()));
            let detail = get(&id).unwrap_or_else(|error| panic!("{id}: {error}"));
            assert_eq!(detail["name"], agent["name"]);
            assert_eq!(detail["updatedAt"], agent["updatedAt"]);
        }
        let mut invalid = agents
            .iter()
            .find(|agent| {
                agent["skills"]
                    .as_array()
                    .is_some_and(|skills| !skills.is_empty())
            })
            .unwrap()
            .clone();
        invalid["skills"][0]["versionId"] = json!("wrong revision");
        assert!(catalog_snapshot(&invalid, "test").is_err());
    }

    #[test]
    fn rejects_wrong_scope_unknown_templates_and_stale_reviews_before_touching_files() {
        assert!(local_payload(&json!({ "serverId": "remote", "payload": "agent" })).is_err());
        assert!(local_payload(&json!({ "payload": "agent" })).is_err());
        assert_eq!(
            local_payload(&json!({ "serverId": "local", "payload": "agent" })).unwrap(),
            "agent"
        );
        assert!(get("https://example.invalid/path").is_err());
        assert_eq!(get(&template_id("absent")).unwrap_err(), NOT_FOUND);
        let store = Store::memory();
        let detail = first_template();
        let request = json!({
            "templateId": detail["id"], "timezone": "UTC",
            "expectedUpdatedAt": "2020-01-01T00:00:00.000Z",
        });
        let actual = install(&store, &request, |_| panic!("allocated a workspace"));
        assert!(matches!(actual, Err(error) if error == CHANGED));
        assert!(store.agents().is_empty());
    }

    #[test]
    fn installation_creates_new_agenda_without_overwriting_existing_agent_or_exceeding_limit() {
        let root = Workspace::new();
        let store = Store::memory();
        let existing =
            Ob::new_agent(&json!({ "name": "Existing agent" }), |id| root.0.join(id)).unwrap();
        store.insert_agent(&existing).unwrap();
        std::fs::create_dir(&existing.workspace).unwrap();
        let previous_file = Path::new(&existing.workspace).join("notes.txt");
        std::fs::write(&previous_file, "keep these notes").unwrap();
        store.set_setting("host-agent-limit", r#"{"version":1,"limit":2}"#);

        let detail = first_template();
        let input = json!({
            "templateId": detail["id"], "timezone": "UTC", "expectedUpdatedAt": detail["updatedAt"],
        });
        let installed = install(&store, &input, |id| root.0.join(id)).unwrap();
        assert_ne!(installed.id, existing.id);
        assert_eq!(installed.name, detail["name"].as_str().unwrap());
        assert_eq!(
            crate::skills::list_installed(&installed)
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            detail["skills"].as_array().unwrap().len()
        );
        assert_eq!(
            crate::routines::list(&store, &installed.id).len(),
            detail["routines"].as_array().unwrap().len()
        );
        assert_eq!(
            std::fs::read_to_string(previous_file).unwrap(),
            "keep these notes"
        );
        assert!(
            install(&store, &input, |_| panic!(
                "allocated a workspace at the limit"
            ))
            .is_err()
        );
        assert_eq!(store.agents().len(), 2);
    }

    #[test]
    fn routine_failure_rolls_back_the_new_agent_and_its_workspace() {
        let root = Workspace::new();
        let store = Store::memory();
        store
            .db()
            .execute_batch(
                "CREATE TEMP TRIGGER reject_install BEFORE INSERT ON routines
             BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;",
            )
            .unwrap();
        let detail = json!({
            "name": "Test agent", "title": "", "description": "Test instructions",
            "skills": [], "routines": [{
                "name": "Daily example", "instruction": "Example", "active": false,
                "schedule": { "kind": "daily", "time": "10:00" },
            }],
        });
        assert!(stage_agent(&store, &detail, "UTC", |id| root.0.join(id)).is_err());
        assert!(store.agents().is_empty());
        assert_eq!(std::fs::read_dir(&root.0).unwrap().count(), 0);
    }

    #[test]
    fn preview_uses_legacy_instructions_and_omits_one_time_routines() {
        let root = Workspace::new();
        let store = Arc::new(Store::memory());
        let mut agent =
            Ob::new_agent(&json!({ "name": "Legacy Agent" }), |id| root.0.join(id)).unwrap();
        agent.instructions = "Locally saved instructions".into();
        store.insert_agent(&agent).unwrap();
        let folder = Path::new(&agent.workspace).join(".claude/skills/fixture");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(
            folder.join("SKILL.md"),
            "---\nname: fixture\ndescription: Fixture skill\n---\nExamples.\n",
        )
        .unwrap();
        for (name, schedule) in [
            ("Every day", json!({ "kind": "daily", "time": "10:00" })),
            (
                "Once",
                json!({ "kind": "once", "date": "2099-01-01", "time": "10:00" }),
            ),
        ] {
            crate::routines::insert_in(
                &store.db(),
                &json!({
                    "agentId": agent.id, "name": name, "instruction": "Example",
                    "active": false, "timezone": "UTC", "schedule": schedule,
                }),
                now_ms(),
            )
            .unwrap();
        }
        let runtime = crate::runtime::Runtime::start(store.clone(), Arc::new(|_| {}));
        let ob = Ob::new(store, runtime, Arc::new(|_, _| {}));
        let result = preview(&ob, &json!(agent.id)).unwrap();
        assert_eq!(result["description"], "Locally saved instructions");
        assert_eq!(result["skills"][0]["slug"], "fixture");
        assert_eq!(result["skills"][0]["kind"], "embedded");
        assert!(result["skillsError"].is_null());
        assert_eq!(result["routines"].as_array().unwrap().len(), 1);
        assert_eq!(result["routines"][0]["name"], "Every day");
        assert!(result["publication"].is_null());
    }
}
