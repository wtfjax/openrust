//! Editing, reordering and steering queued messages (`agent:edit-queued-message`,
//! `update-queued-message`, `reorder-queue`, `steer-queued-message`): a port of OpenBot's
//! QueueControls (queue-controls.ts), the queue edit parts of MailboxStore (mailbox-store.ts) and
//! the input checks (agent-inputs.ts, queue-edit-v1.ts).
//!
//! An edit keeps the files it names and adds its drafts (updateQueuedMessage). A provider
//! here runs each turn as its own process and cannot take a message in the middle of a turn, so a
//! steer always falls back as OpenBot's does for a provider that cannot steer: the message stays
//! queued and the queue shows why.

use crate::ob::Ob;
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

/// QUEUE_EDIT_HOLD_MS: a message being edited waits this long before it runs anyway.
pub const EDIT_HOLD_MS: i64 = 10 * 60_000;
/// INPUT_LIMITS.messageText.
const TEXT_LIMIT: usize = 100_000;
/// INPUT_LIMITS.queueReorder.
const REORDER_LIMIT: usize = 500;

const NOT_FOUND: &str = "Queued message was not found.";
const QUEUED_ONLY: &str = "Only queued messages can be edited.";
const OTHER_DEVICE: &str = "This message is being edited on another device.";
const UNAVAILABLE: &str = "This queued message is no longer available.";
const EDIT_UNAVAILABLE: &str = "This edit is no longer available.";
const EMPTY: &str = "Message cannot be empty.";
const STALE: &str = "Queue order is stale. Refresh the queue and try again.";
const BEING_EDITED: &str = "This message is being edited. Save or cancel the edit first.";

struct Item {
    id: i64,
    state: String,
    edit_id: Option<String>,
    finished: serde_json::Map<String, Value>,
}

fn delivery_number(id: &str) -> Option<i64> {
    id.strip_prefix('q')?.parse().ok()
}

fn item(ob: &Ob, agent: &str, delivery: &str) -> Option<Item> {
    let n = delivery_number(delivery)?;
    ob.store
        .db()
        .query_row(
            "SELECT id, state, edit_id, finished_edits FROM queue WHERE id = ?1 AND agent_id = ?2",
            params![n, agent],
            |r| {
                Ok(Item {
                    id: r.get(0)?,
                    state: r.get(1)?,
                    edit_id: r.get(2)?,
                    finished: r
                        .get::<_, Option<String>>(3)?
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                        .and_then(|v| v.as_object().cloned())
                        .unwrap_or_default(),
                })
            },
        )
        .optional()
        .ok()
        .flatten()
}

/// Whether a queued message is being edited, and why its steer fell back.
pub fn extra(ob: &Ob, id: i64) -> (bool, Option<String>) {
    ob.store
        .db()
        .query_row(
            "SELECT edit_id, steer_fallback FROM queue WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?.is_some(),
                    r.get::<_, Option<String>>(1)?,
                ))
            },
        )
        .unwrap_or((false, None))
}

/// `#assertQueueNotEditing`, for cancelling a queued message.
pub fn assert_not_editing(ob: &Ob, agent: &str, delivery: &str) -> Result<(), String> {
    match item(ob, agent, delivery) {
        Some(i) if i.edit_id.is_some() => Err(BEING_EDITED.into()),
        _ => Ok(()),
    }
}

/// queueSaveHash.
fn save_hash(text: &str, keep: &[String], drafts: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(json!([text, keep, drafts]).to_string().as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn record_finished(ob: &Ob, it: &Item, edit_id: &str, outcome: Value) {
    let mut finished = it.finished.clone();
    finished.insert(edit_id.into(), outcome);
    let _ = ob.store.db().execute(
        "UPDATE queue SET edit_id = NULL, edit_started = NULL, finished_edits = ?2 WHERE id = ?1",
        params![it.id, Value::Object(finished).to_string()],
    );
}

fn changed(ob: &Ob, agent: &str) {
    ob.queue_changed(agent);
}

/// MailboxStore.updateQueuedMessage: new text for a queued message.
fn update_text(
    ob: &Ob,
    agent: &str,
    delivery: &str,
    text: &str,
    edit_id: Option<&str>,
    files: bool,
) -> Result<Item, String> {
    let it = item(ob, agent, delivery).ok_or(NOT_FOUND)?;
    if it.state != "pending" {
        return Err(QUEUED_ONLY.into());
    }
    if it.edit_id.as_deref() != edit_id {
        return Err(OTHER_DEVICE.into());
    }
    let text = crate::js::trim(text);
    if text.is_empty() && !files {
        return Err(EMPTY.into());
    }
    let _ = ob.store.db().execute(
        "UPDATE queue SET content = ?2 WHERE id = ?1",
        params![it.id, text],
    );
    Ok(it)
}

fn require(v: &Value, field: &str, max: usize) -> Result<String, String> {
    let s = v
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or_else(|| format!("{field} is required."))?;
    if crate::js::len(s) > max {
        return Err(format!("{field} is too long."));
    }
    Ok(s.to_string())
}

fn identifier(v: &Value) -> bool {
    v.as_str()
        .is_some_and(|s| !s.is_empty() && crate::js::len(s) <= 128)
}

/// parseIdentifierList.
fn id_list(v: &Value, label: &str, limit: usize) -> Result<Vec<String>, String> {
    let list = v
        .as_array()
        .filter(|l| {
            l.len() <= limit
                && l.iter()
                    .all(|i| i.as_str().is_some_and(|s| crate::js::len(s) <= 128))
        })
        .ok_or_else(|| format!("Invalid {label}."))?;
    let ids: Vec<String> = list
        .iter()
        .filter_map(|i| i.as_str().map(str::to_string))
        .collect();
    let mut unique = ids.clone();
    unique.sort();
    unique.dedup();
    if unique.len() != ids.len() {
        return Err(format!("Duplicate {label}."));
    }
    Ok(ids)
}

/// The queue item a delivery id names, for the attachment checks.
fn queue_id(delivery: &str) -> i64 {
    delivery
        .strip_prefix('q')
        .and_then(|n| n.parse().ok())
        .unwrap_or(-1)
}

fn edit(ob: &Ob, p: &Value) -> Result<Value, String> {
    if !p.is_object() {
        return Err("Invalid queue edit request.".into());
    }
    let agent = require(&p["agentId"], "agentId", 128)?;
    let invalid = || "Invalid queue edit request.".to_string();
    if !identifier(&p["deliveryId"]) || !identifier(&p["editId"]) {
        return Err(invalid());
    }
    let delivery = p["deliveryId"].as_str().unwrap_or_default();
    let edit_id = p["editId"].as_str().unwrap_or_default();
    let action = p["action"].as_str().unwrap_or_default();
    let ids = |key: &str| -> Option<Vec<String>> {
        p[key]
            .as_array()
            .filter(|l| l.iter().all(identifier))
            .map(|l| {
                l.iter()
                    .filter_map(|i| i.as_str().map(str::to_string))
                    .collect()
            })
    };
    let (text, keep, drafts) = match action {
        "begin" | "cancel" => (String::new(), vec![], vec![]),
        "retain-attachments" => (
            String::new(),
            vec![],
            ids("attachmentDraftIds")
                .filter(|d| d.len() <= 10)
                .ok_or_else(invalid)?,
        ),
        "save" => {
            let text = p["text"]
                .as_str()
                .filter(|t| crate::js::len(t) <= TEXT_LIMIT)
                .ok_or_else(invalid)?;
            let keep = ids("keepAttachmentIds").ok_or_else(invalid)?;
            let drafts = ids("attachmentDraftIds").ok_or_else(invalid)?;
            if keep.len() + drafts.len() > 10 {
                return Err(invalid());
            }
            (text.to_string(), keep, drafts)
        }
        _ => return Err(invalid()),
    };
    let rejected = |m: &str| format!("Queue edit rejected: {m}");
    let it = item(ob, &agent, delivery);
    if let Some(finished) = it.as_ref().and_then(|i| i.finished.get(edit_id)).cloned() {
        let done = finished["action"].as_str().unwrap_or_default();
        if action == "begin" || action == "retain-attachments" {
            return Err(rejected("This edit has already finished."));
        }
        if action != done {
            return Err(rejected(if done == "cancel" {
                "This edit was cancelled, so the message keeps its original text."
            } else {
                "This edit was already saved."
            }));
        }
        if action == "save"
            && finished["saveHash"].as_str() != Some(save_hash(&text, &keep, &drafts).as_str())
        {
            return Err(rejected(
                "This edit was already saved with different contents. Your changes were not saved.",
            ));
        }
        changed(ob, &agent);
        return Ok(ob.queue(&agent));
    }
    match action {
        "begin" => {
            let it = it
                .filter(|i| i.state == "pending")
                .ok_or_else(|| rejected(UNAVAILABLE))?;
            if it.edit_id.as_deref().is_some_and(|e| e != edit_id) {
                return Err(rejected(OTHER_DEVICE));
            }
            let _ = ob.store.db().execute(
                "UPDATE queue SET edit_id = ?2, edit_started = ?3 WHERE id = ?1",
                params![it.id, edit_id, crate::store::now_ms()],
            );
        }
        "retain-attachments" => {
            let it = it.filter(|i| i.state == "pending" && i.edit_id.as_deref() == Some(edit_id));
            it.ok_or_else(|| rejected(EDIT_UNAVAILABLE))?;
            crate::attachments::take_drafts(&drafts)
                .map_err(|_| "This attachment is no longer available.".to_string())?;
        }
        "save" => {
            let new_files =
                crate::attachments::check_edit(&ob.store, queue_id(delivery), &keep, &drafts)?;
            let it = update_text(
                ob,
                &agent,
                delivery,
                &text,
                Some(edit_id),
                !keep.is_empty() || !drafts.is_empty(),
            )?;
            crate::attachments::replace(&ob.store, &agent, it.id, &keep, &new_files)?;
            record_finished(
                ob,
                &it,
                edit_id,
                json!({ "action": "save", "saveHash": save_hash(&text, &keep, &drafts) }),
            );
            ob.event(json!({ "type": "conversation", "snapshot": ob.snapshot(&agent) }));
        }
        _ => {
            let it = it
                .filter(|i| i.edit_id.as_deref() == Some(edit_id))
                .ok_or_else(|| rejected(EDIT_UNAVAILABLE))?;
            record_finished(ob, &it, edit_id, json!({ "action": "cancel" }));
        }
    }
    changed(ob, &agent);
    Ok(ob.queue(&agent))
}

fn update(ob: &Ob, p: &Value) -> Result<Value, String> {
    let text = p["text"]
        .as_str()
        .filter(|_| p.is_object())
        .ok_or("Invalid queued message update request.")?;
    if crate::js::len(text) > TEXT_LIMIT {
        return Err("Message is too long.".into());
    }
    let keep = id_list(&p["keepAttachmentIds"], "attachment ids", 20)?;
    let drafts = id_list(&p["attachmentDraftIds"], "attachment drafts", 20)?;
    if crate::js::trim(text).is_empty() && keep.is_empty() && drafts.is_empty() {
        return Err("Write a message or attach a file.".into());
    }
    let agent = require(&p["agentId"], "agentId", 128)?;
    let delivery = require(&p["deliveryId"], "deliveryId", 128)?;
    let new_files = crate::attachments::check_edit(&ob.store, queue_id(&delivery), &keep, &drafts)?;
    let it = update_text(
        ob,
        &agent,
        &delivery,
        text,
        None,
        !keep.is_empty() || !drafts.is_empty(),
    )?;
    crate::attachments::replace(&ob.store, &agent, it.id, &keep, &new_files)?;
    changed(ob, &agent);
    ob.event(json!({ "type": "conversation", "snapshot": ob.snapshot(&agent) }));
    Ok(Value::Null)
}

/// MailboxStore.reorderQueue: messages being edited keep their places.
fn reorder(ob: &Ob, p: &Value) -> Result<Value, String> {
    if !p.is_object() {
        return Err("Invalid queue reorder request.".into());
    }
    let agent = require(&p["agentId"], "agentId", 128)?;
    let ids = id_list(&p["deliveryIds"], "delivery ids", REORDER_LIMIT)?;
    // A task's queue is kept under the task's lane.
    let agent = match p.get("taskId") {
        Some(t) => {
            let task = require(t, "taskId", 128)?;
            crate::tasks::require(&ob.store, &agent, &task)
                .map_err(|_| STALE.to_string())?
                .id
        }
        None => agent,
    };
    let queued: Vec<(i64, bool)> = {
        let db = ob.store.db();
        let mut st = db
            .prepare("SELECT id, edit_id IS NOT NULL FROM queue WHERE agent_id = ?1 AND state = 'pending' ORDER BY COALESCE(ord, id), id")
            .map_err(|e| e.to_string())?;
        st.query_map([&agent], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .collect()
    };
    let held: Vec<i64> = queued
        .iter()
        .filter(|(_, h)| *h)
        .map(|(id, _)| *id)
        .collect();
    let requested: Vec<i64> = ids
        .iter()
        .filter_map(|d| delivery_number(d).or(Some(-1)))
        .filter(|n| !held.contains(n))
        .collect();
    let visible: Vec<i64> = queued
        .iter()
        .filter(|(_, h)| !*h)
        .map(|(id, _)| *id)
        .collect();
    let mut sorted_req = requested.clone();
    sorted_req.sort_unstable();
    sorted_req.dedup();
    let mut sorted_vis = visible.clone();
    sorted_vis.sort_unstable();
    if requested.len() != visible.len() || sorted_req != sorted_vis {
        return Err(STALE.into());
    }
    let mut next = requested.iter();
    let order: Vec<i64> = queued
        .iter()
        .map(|(id, h)| if *h { *id } else { *next.next().unwrap_or(id) })
        .collect();
    {
        let db = ob.store.db();
        for (i, id) in order.iter().enumerate() {
            let _ = db.execute(
                "UPDATE queue SET ord = ?2 WHERE id = ?1",
                params![id, i as i64],
            );
        }
    }
    changed(ob, &agent);
    Ok(Value::Null)
}

fn steer(ob: &Ob, p: &Value) -> Result<Value, String> {
    if !p.is_object() {
        return Err("Invalid queued steer request.".into());
    }
    let agent = require(&p["agentId"], "agentId", 128)?;
    let delivery = require(&p["deliveryId"], "deliveryId", 128)?;
    let expected = require(&p["expectedTurnId"], "expectedTurnId", 128)?;
    ob.store
        .agent(&agent)
        .ok_or_else(|| format!("Unknown agent: {agent}"))?;
    let live = ob.rt.live(&agent).filter(|l| l.turn_id == expected);
    let Some(live) = live else {
        return Err("The active turn changed before this message could be steered.".into());
    };
    let it = item(ob, &agent, &delivery).filter(|i| i.state == "pending");
    let Some(it) = it else {
        return Err("Only queued messages can be steered.".into());
    };
    if it.edit_id.is_some() {
        return Err(BEING_EDITED.into());
    }
    let routine = matches!(
        live.kind.as_str(),
        crate::routines::ROUTINE_ROLE | crate::workflow_runs::ROLE
    );
    let (fallback, message) = if routine {
        (
            "steer-failed",
            "A routine run cannot take this message. It stays in the queue and runs after the routine.",
        )
    } else {
        (
            "provider-unsupported",
            "This provider cannot steer a running turn. Your message stays in the queue.",
        )
    };
    let _ = ob.store.db().execute(
        "UPDATE queue SET steer_fallback = ?2 WHERE id = ?1",
        params![it.id, fallback],
    );
    changed(ob, &agent);
    Err(message.into())
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:edit-queued-message" => edit(ob, p),
        "agent:update-queued-message" => update(ob, p),
        "agent:reorder-queue" => reorder(ob, p),
        "agent:steer-queued-message" => steer(ob, p),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_hash_matches_openbot() {
        // node: createHash("sha256").update(JSON.stringify(["hi", [], []])).digest("hex")
        assert_eq!(
            save_hash("hi", &[], &[]),
            "c689f71366a5229b739d003abc90dcec5e552569d79bd9807b008a3e9d9dc0d2"
        );
    }

    #[test]
    fn identifier_lists() {
        assert_eq!(
            id_list(&json!(["q1", "q2"]), "delivery ids", 5).unwrap(),
            vec!["q1", "q2"]
        );
        assert_eq!(
            id_list(&json!(["q1", "q1"]), "delivery ids", 5).unwrap_err(),
            "Duplicate delivery ids."
        );
        assert_eq!(
            id_list(&json!([1]), "delivery ids", 5).unwrap_err(),
            "Invalid delivery ids."
        );
        assert_eq!(delivery_number("q42"), Some(42));
        assert_eq!(delivery_number("42"), None);
    }
}
