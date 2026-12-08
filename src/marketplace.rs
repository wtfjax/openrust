//! OpenBot's Store (agents and skills). OpenBot reads it from its account
//! service; OpenRust serves the same catalog offline, built from OpenBot's own
//! marketplace/production-catalog (ui/gen-catalog.ts), with the service's
//! filters and order (apps/auth-api/src/server/{agent,skill}-marketplace.ts).

use serde_json::{Value, json};
use std::sync::OnceLock;

const DEFAULT_PAGE_SIZE: usize = 24;
const MAX_PAGE_SIZE: usize = 50;

pub struct Catalog {
    pub skills: Vec<Value>,
    pub agents: Vec<Value>,
    /// The Apps catalog (OpenBot's `/v1/plugins/catalog`).
    pub plugins: Value,
}

pub fn catalog() -> &'static Catalog {
    static C: OnceLock<Catalog> = OnceLock::new();
    C.get_or_init(|| {
        let raw: Value =
            serde_json::from_str(include_str!("../ui/catalog.json")).unwrap_or(Value::Null);
        let list = |key: &str| raw[key].as_array().cloned().unwrap_or_default();
        Catalog {
            skills: list("skills"),
            agents: list("agents"),
            plugins: raw["plugins"].clone(),
        }
    })
}

pub fn skill(id: &str) -> Option<&'static Value> {
    catalog().skills.iter().find(|s| s["id"] == id)
}

/// A skill as the Store shows it: everything but the bundle's files.
fn public_skill(skill: &Value, detail: bool) -> Value {
    let mut out = skill.clone();
    if let Some(o) = out.as_object_mut() {
        o.remove("bundle");
        if !detail {
            for key in [
                "versionId",
                "bundleSha256",
                "files",
                "instructions",
                "examplePrompt",
                "cardUrl",
            ] {
                o.remove(key);
            }
        }
    }
    out
}

fn public_agent(agent: &Value, detail: bool) -> Value {
    let mut out = agent.clone();
    if !detail {
        if let Some(o) = out.as_object_mut() {
            for key in ["versionId", "cardUrl", "skills", "routines"] {
                o.remove(key);
            }
        }
    }
    out
}

pub fn handle(channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "marketplace-agents:list" => list(&catalog().agents, p, &["name", "title", "description", "creatorName"])
            .map(|(page, next)| json!({ "agents": page.iter().map(|a| public_agent(a, false)).collect::<Vec<_>>(), "nextCursor": next })),
        "marketplace-agents:get" | "marketplace-agents:get-listing" => {
            let id = p.as_str().unwrap_or("");
            catalog()
                .agents
                .iter()
                .find(|a| a["id"] == id)
                .map(|a| public_agent(a, true))
                .ok_or_else(|| "Este agente não foi encontrado na Loja.".to_string())
        }
        "skills:list" => list(&catalog().skills, p, &["name", "description", "creatorName"])
            .map(|(page, next)| json!({ "skills": page.iter().map(|s| public_skill(s, false)).collect::<Vec<_>>(), "nextCursor": next })),
        "skills:get" => {
            let id = p.as_str().or(p["skillId"].as_str()).unwrap_or("");
            skill(id).map(|s| public_skill(s, true)).ok_or_else(|| "Esta habilidade não foi encontrada.".to_string())
        }
        "skills:get-by-slug" => {
            let slug = p.as_str().or(p["slug"].as_str()).unwrap_or("");
            catalog()
                .skills
                .iter()
                .find(|s| s["slug"] == slug)
                .map(|s| public_skill(s, true))
                .ok_or_else(|| "Esta habilidade não foi encontrada.".to_string())
        }
        "skills:plugin-catalog" => Ok(catalog().plugins.clone()),
        // Publishing to OpenBot's Store needs an OpenBot account: nothing published from here.
        "marketplace-agents:list-mine" | "skills:list-mine" => Ok(json!([])),
        _ => return None,
    })
}

/// The account service's listing: text search, category, featured and
/// verified filters, then `featured DESC, updated_at DESC, id DESC` (or by
/// installs / name / update when asked), 24 per page.
fn list<'a>(
    items: &'a [Value],
    q: &Value,
    fields: &[&str],
) -> Result<(Vec<&'a Value>, Value), String> {
    let query = q["query"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    if query.as_ref().is_some_and(|s| s.chars().count() > 100) {
        return Err("A busca na Loja aceita até 100 caracteres.".into());
    }
    let limit = match q["limit"].as_u64() {
        None => DEFAULT_PAGE_SIZE,
        Some(n) if (1..=MAX_PAGE_SIZE as u64).contains(&n) => n as usize,
        Some(_) => return Err("O limite da página deve ser de 1 a 50.".into()),
    };
    let mut found: Vec<&Value> = items
        .iter()
        .filter(|item| {
            query.as_ref().is_none_or(|text| {
                fields.iter().any(|f| {
                    item[*f]
                        .as_str()
                        .is_some_and(|v| v.to_lowercase().contains(text.as_str()))
                })
            })
        })
        .filter(|item| q["category"].as_str().is_none_or(|c| item["category"] == c))
        .filter(|item| q["featured"].as_bool() != Some(true) || item["featured"] == true)
        .filter(|item| {
            q["verified"]
                .as_bool()
                .is_none_or(|v| item["verified"].as_bool().unwrap_or(false) == v)
        })
        .collect();
    let text = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    let newest_first = |a: &&Value, b: &&Value| {
        text(b, "updatedAt")
            .cmp(&text(a, "updatedAt"))
            .then_with(|| text(b, "id").cmp(&text(a, "id")))
    };
    match q["sort"].as_str() {
        Some("installs") => found.sort_by(|a, b| {
            b["installs"]
                .as_u64()
                .cmp(&a["installs"].as_u64())
                .then_with(|| newest_first(a, b))
        }),
        Some("name") => found.sort_by(|a, b| {
            text(a, "name")
                .to_lowercase()
                .cmp(&text(b, "name").to_lowercase())
                .then_with(|| text(a, "id").cmp(&text(b, "id")))
        }),
        Some("updated") => found.sort_by(newest_first),
        _ => found.sort_by(|a, b| {
            b["featured"]
                .as_bool()
                .cmp(&a["featured"].as_bool())
                .then_with(|| newest_first(a, b))
        }),
    }
    // The cursor is the position of the next page.
    let start = q["cursor"]
        .as_str()
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(0)
        .min(found.len());
    let end = (start + limit).min(found.len());
    let next = if end < found.len() {
        json!(end.to_string())
    } else {
        Value::Null
    };
    Ok((found[start..end].to_vec(), next))
}

// ---- installing a Store agent (src/main/agent-marketplace-service.ts) --------

const TIMEZONE_INVALID: &str = "The local timezone is invalid.";
const INSTALLED_AGENT_MISSING: &str = "The installed agent no longer exists.";
const DIFFERENT_LISTING: &str =
    "This local agent was installed from a different marketplace agent.";

/// `localSchedule`: an interval routine starts counting when it is installed.
fn local_schedule(schedule: &Value) -> Value {
    let mut out = schedule.clone();
    if schedule["kind"] == "interval" {
        out["anchorAt"] = json!(crate::schedule::iso(crate::store::now_ms()));
    }
    out
}

fn agent_meta(agent: &crate::store::Agent) -> serde_json::Map<String, Value> {
    serde_json::from_str::<Value>(&agent.meta)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// `marketplace-agents:install`: creates the agent (or updates one installed
/// from an older version of the same listing), installs its skills and creates
/// its routines. OpenBot then tells its account service about the install;
/// OpenRust does not.
pub fn install(ob: &crate::ob::Ob, p: &Value) -> Result<Value, String> {
    let timezone = p["timezone"].as_str().unwrap_or("");
    if crate::schedule::timezone(timezone).is_err() {
        return Err(TIMEZONE_INVALID.into());
    }
    let listing = p["listingId"].as_str().unwrap_or("");
    let detail = catalog()
        .agents
        .iter()
        .find(|a| a["id"] == listing)
        .ok_or("Este agente não foi encontrado na Loja.")?;
    let existing = match p["agentId"].as_str() {
        Some(id) => Some(ob.store.agent(id).ok_or(INSTALLED_AGENT_MISSING)?),
        None => None,
    };
    let source = existing.as_ref().map(|a| {
        agent_meta(a)
            .get("marketplaceSource")
            .cloned()
            .unwrap_or(Value::Null)
    });
    if let Some(source) = &source {
        if source["listingId"] != detail["id"] {
            return Err(DIFFERENT_LISTING.into());
        }
        if source["versionId"] == detail["versionId"] {
            return Ok(json!({ "agent": ob.summary(existing.as_ref().unwrap()) }));
        }
    }
    let fresh = existing.is_none();
    let agent_id = match &existing {
        Some(a) => a.id.clone(),
        None => ob.create(&json!({
            "name": detail["name"], "title": detail["title"], "description": detail["description"],
            "avatarSeed": detail["avatarSeed"], "avatarHue": detail["avatarHue"],
        }))?["id"]
            .as_str()
            .unwrap_or("")
            .to_string(),
    };
    let agent = ob.store.agent(&agent_id).ok_or(INSTALLED_AGENT_MISSING)?;
    let source = source.unwrap_or(Value::Null);
    let ids = |key: &str| -> Vec<String> {
        source[key]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    // Skills the person changed in an installed agent stay as they are.
    let modified: std::collections::HashSet<String> = if fresh {
        Default::default()
    } else {
        crate::skills::list_installed(&agent)?
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|s| s["state"] == "modified")
                    .filter_map(|s| s["skillId"].as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    let owned: std::collections::HashSet<String> = ids("routineIds").into_iter().collect();
    let current = crate::routines::list(&ob.store, &agent_id);
    let mut unmatched: Vec<&crate::routines::Routine> =
        current.iter().filter(|r| owned.contains(&r.id)).collect();
    let user_names: std::collections::HashSet<&str> = current
        .iter()
        .filter(|r| !owned.contains(&r.id))
        .map(|r| r.name.as_str())
        .collect();
    let mut created: Vec<String> = Vec::new();
    let mut next_routines: Vec<String> = Vec::new();
    let outcome = (|| -> Result<(), String> {
        let skills = detail["skills"].as_array().cloned().unwrap_or_default();
        for skill in &skills {
            let id = skill["skillId"].as_str().unwrap_or("");
            if !modified.contains(id) {
                crate::skills::install(&agent, id, false)?;
            }
        }
        for routine in detail["routines"].as_array().cloned().unwrap_or_default() {
            let name = routine["name"].as_str().unwrap_or("");
            if let Some(i) = unmatched.iter().position(|r| r.name == name) {
                next_routines.push(unmatched.remove(i).id.clone());
                continue;
            }
            if user_names.contains(name) {
                continue;
            }
            let r = crate::routines::create_quiet(
                ob,
                &json!({
                    "agentId": agent_id, "name": name, "instruction": routine["instruction"],
                    "active": routine["active"], "timezone": timezone, "schedule": local_schedule(&routine["schedule"]),
                }),
            )?;
            created.push(r.id.clone());
            next_routines.push(r.id);
        }
        let mut agent = ob.store.agent(&agent_id).ok_or(INSTALLED_AGENT_MISSING)?;
        let mut meta = agent_meta(&agent);
        if !fresh {
            agent.name = detail["name"].as_str().unwrap_or(&agent.name).to_string();
            for key in ["title", "description", "avatarSeed", "avatarHue"] {
                meta.insert(key.into(), detail[key].clone());
            }
        }
        let next_skills: Vec<String> = skills
            .iter()
            .filter_map(|s| s["skillId"].as_str().map(String::from))
            .collect();
        for old in ids("skillIds") {
            if !next_skills.contains(&old) && !modified.contains(&old) {
                crate::skills::uninstall(&agent, &old, false)?;
            }
        }
        meta.insert(
            "marketplaceSource".into(),
            json!({
                "listingId": detail["id"], "versionId": detail["versionId"], "version": detail["version"],
                "skillIds": next_skills, "routineIds": next_routines,
            }),
        );
        agent.meta = Value::Object(meta).to_string();
        ob.store.update_agent(&agent).map_err(|e| e.to_string())?;
        // Routines of the old version that the new one dropped and nobody edited go away.
        let names: std::collections::HashSet<&str> = detail["routines"]
            .as_array()
            .map(|a| a.iter().filter_map(|r| r["name"].as_str()).collect())
            .unwrap_or_default();
        for r in unmatched
            .iter()
            .filter(|r| !names.contains(r.name.as_str()) && r.updated_at == r.created_at)
        {
            let _ = crate::routines::delete_quiet(ob, &agent_id, &r.id);
        }
        Ok(())
    })();
    if let Err(e) = outcome {
        if fresh {
            ob.rt.cancel(&agent_id);
            ob.store.delete_agent(&agent_id);
        } else {
            for id in created {
                let _ = crate::routines::delete_quiet(ob, &agent_id, &id);
            }
        }
        ob.event(json!({"type": "agents-changed", "agents": ob.agents()}));
        return Err(e);
    }
    let agent = ob.store.agent(&agent_id).ok_or(INSTALLED_AGENT_MISSING)?;
    ob.event(json!({"type": "agents-changed", "agents": ob.agents()}));
    ob.event(json!({ "type": "routines-changed", "agentId": agent_id }));
    Ok(json!({ "agent": ob.summary(&agent) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_openbot_entries() {
        assert!(
            catalog()
                .agents
                .iter()
                .any(|a| a["name"] == "Research Desk")
        );
        assert!(
            catalog()
                .skills
                .iter()
                .any(|s| s["slug"] == "decision-quality-check")
        );
    }

    #[test]
    fn featured_first_then_id_descending() {
        let (page, _) = list(&catalog().agents, &json!({}), &["name"]).unwrap();
        let featured = page.iter().take_while(|a| a["featured"] == true).count();
        assert_eq!(
            featured,
            catalog()
                .agents
                .iter()
                .filter(|a| a["featured"] == true)
                .count()
        );
        assert!(page[0]["id"].as_str() > page[1]["id"].as_str() || page[1]["featured"] != true);
    }

    #[test]
    fn search_and_paging() {
        let (page, next) = list(&catalog().skills, &json!({ "limit": 5 }), &["name"]).unwrap();
        assert_eq!(page.len(), 5);
        assert_eq!(next, json!("5"));
        let (found, _) = list(
            &catalog().agents,
            &json!({ "query": "research desk" }),
            &["name"],
        )
        .unwrap();
        assert_eq!(found[0]["name"], "Research Desk");
    }
}
