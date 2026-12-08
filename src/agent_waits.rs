//! Persistent waits that a later local routine run can continue.

use crate::ob::{LOCAL_SERVER, Ob, iso};
use crate::store::{Store, now_ms};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::HashMap;

pub const KIND: &str = "routine-wait";
const LIMIT: usize = 20;
const NOTE: usize = 500;
const REQUEST_TEXT: usize = 2_000;
const GONE: &str = "This wait is not open. The agent closed it, or someone cancelled it.";
const NO_REQUEST: &str = "A wait needs a message to continue. This turn has no message.";
const NOTE_REQUIRED: &str = "Give a short note that says what the wait is for.";
const CHAT_ONLY: &str = "Open a wait in your own chat or in a side thread. A channel or messaging conversation cannot wait.";

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS agent_waits (
    wait_id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
    request_lane TEXT NOT NULL,
    request_delivery_id INTEGER NOT NULL,
    request_text TEXT NOT NULL,
    note TEXT NOT NULL,
    routine_id TEXT,
    created_at TEXT NOT NULL,
    woken_at TEXT,
    wake_delivery_id INTEGER
);
CREATE INDEX IF NOT EXISTS agent_waits_agent ON agent_waits (agent_id, created_at, wait_id);
"#;

const COLUMNS: &str = "wait_id, agent_id, request_lane, request_delivery_id, request_text,
                      note, routine_id, created_at, woken_at, wake_delivery_id";

struct Wait {
    id: String,
    agent: String,
    lane: String,
    request_delivery: i64,
    request: String,
    note: String,
    routine: Option<String>,
    created_at: String,
    woken_at: Option<String>,
    wake_delivery: Option<i64>,
}

impl Wait {
    fn wire(&self) -> Value {
        json!({
            "id": self.id,
            "agentId": self.agent,
            "note": self.note,
            "requestMessageId": format!("q{}", self.request_delivery),
            "requestText": self.request,
            "routineId": self.routine,
            "createdAt": self.created_at,
            "wokenAt": self.woken_at,
            "wakeDeliveryId": self.wake_delivery.map(|id| format!("q{id}")),
        })
    }
}

fn for_agent(db: &Connection, agent: &str) -> rusqlite::Result<Vec<Wait>> {
    db.prepare(&format!(
        "SELECT {COLUMNS} FROM agent_waits WHERE agent_id=?1 ORDER BY created_at, wait_id"
    ))?
    .query_map([agent], |row| {
        Ok(Wait {
            id: row.get(0)?,
            agent: row.get(1)?,
            lane: row.get(2)?,
            request_delivery: row.get(3)?,
            request: row.get(4)?,
            note: row.get(5)?,
            routine: row.get(6)?,
            created_at: row.get(7)?,
            woken_at: row.get(8)?,
            wake_delivery: row.get(9)?,
        })
    })?
    .collect()
}

fn snapshot(store: &Store, agent: &str) -> Result<Value, String> {
    let waits = for_agent(&store.db(), agent).map_err(|error| error.to_string())?;
    Ok(json!({"agentId": agent, "waits": waits.iter().map(Wait::wire).collect::<Vec<_>>() }))
}

fn cancel(store: &Store, agent: &str, id: &str) -> Result<(), String> {
    let deleted = store
        .db()
        .execute(
            "DELETE FROM agent_waits WHERE agent_id=?1 AND wait_id=?2",
            [agent, id],
        )
        .map_err(|error| error.to_string())?;
    if deleted == 0 {
        Err(GONE.into())
    } else {
        Ok(())
    }
}

/// Refresh only the agents whose wait state changed. MCP tools use a separate connection.
pub fn refresh_events(ob: &Ob, agent: Option<&str>) {
    let known = agent.map_or_else(
        || ob.store.agents().into_iter().map(|a| a.id).collect(),
        |id| vec![id.to_owned()],
    );
    for id in known {
        let Ok(state) = snapshot(&ob.store, &id) else {
            continue;
        };
        let mut seen = ob
            .wait_snapshots
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if seen.get(&id) == Some(&state)
            || (agent.is_none()
                && !seen.contains_key(&id)
                && state["waits"].as_array().is_some_and(Vec::is_empty))
        {
            continue;
        }
        seen.insert(id, state.clone());
        drop(seen);
        ob.event(json!({"type": "waits-changed", "snapshot": state}));
    }
}

fn id(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(crate::js::trim)
        .filter(|s| !s.is_empty() && crate::js::len(s) <= 128)
}

pub fn handle(
    ob: &Ob,
    name: &str,
    payload: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    let close = match name {
        "agent:list-waits" => false,
        "agent:cancel-wait" => true,
        _ => return None,
    };
    Some((|| {
        let remote = server.is_some_and(|value| value.as_str() != Some(LOCAL_SERVER));
        if close {
            if !payload.is_object() {
                return Err("Invalid wait cancellation request.".into());
            }
            let agent = id(&payload["agentId"]).ok_or("agentId is required.")?;
            let wait = id(&payload["waitId"]).ok_or("waitId is required.")?;
            if remote {
                return Err("Open waits are not supported by this connection.".into());
            }
            cancel(&ob.store, agent, wait)?;
            refresh_events(ob, Some(agent));
            Ok(Value::Null)
        } else {
            let agent = id(payload).ok_or("agentId is required.")?;
            if remote {
                return Ok(json!({"agentId": agent, "waits": []}));
            }
            snapshot(&ob.store, agent)
        }
    })())
}

pub fn tool_definitions() -> Vec<Value> {
    vec![
        json!({"name":"await_event", "description":"Open a wait in the current chat. A later run of this agent's routine can continue the request.",
            "inputSchema":{"type":"object", "properties":{"note":{"type":"string","minLength":1,"maxLength":NOTE},"routineId":{"type":"string","minLength":1,"maxLength":128}},"required":["note"],"additionalProperties":false}}),
        json!({"name":"close_wait", "description":"Close one open wait once its request is done or cannot continue.",
            "inputSchema":{"type":"object", "properties":{"waitId":{"type":"string","minLength":1,"maxLength":128},"agentId":{"type":"string","minLength":1,"maxLength":128}},"required":["waitId"],"additionalProperties":false}}),
        json!({"name":"list_waits", "description":"List the open waits of one local agent. Omit agentId for your own waits.",
            "inputSchema":{"type":"object", "properties":{"agentId":{"type":"string","minLength":1,"maxLength":128}},"additionalProperties":false}}),
    ]
}

fn tool_owner<'a>(store: &Store, caller: &'a str, args: &'a Value) -> Result<&'a str, String> {
    match args.get("agentId") {
        None => Ok(caller),
        Some(value) => {
            let agent = id(value).ok_or("Invalid agentId.")?;
            store
                .agent(agent)
                .map(|_| agent)
                .ok_or_else(|| "Agent not found.".into())
        }
    }
}

pub fn tool(
    store: &Store,
    caller: &str,
    lane: Option<&str>,
    turn: &str,
    name: &str,
    args: &Value,
) -> Option<Result<Value, String>> {
    Some(match name {
        "await_event" => open(store, caller, lane, turn, args),
        "close_wait" => (|| {
            let agent = tool_owner(store, caller, args)?;
            let wait = id(&args["waitId"]).ok_or("Invalid waitId.")?;
            cancel(store, agent, wait)?;
            Ok(json!({"closed": wait}))
        })(),
        "list_waits" => (|| {
            let agent = tool_owner(store, caller, args)?;
            let waits = for_agent(&store.db(), agent).map_err(|error| error.to_string())?;
            Ok(
                json!({"agentId":agent, "limit":LIMIT, "waits":waits.iter().map(|wait| json!({
                "waitId":wait.id, "note":wait.note, "openedAt":wait.created_at,
                "routineId":wait.routine, "wokenAt":wait.woken_at,
            })).collect::<Vec<_>>() }),
            )
        })(),
        _ => return None,
    })
}

fn open(
    store: &Store,
    agent: &str,
    lane: Option<&str>,
    turn: &str,
    args: &Value,
) -> Result<Value, String> {
    let input = args.as_object().ok_or(NOTE_REQUIRED)?;
    if input
        .keys()
        .any(|key| !matches!(key.as_str(), "note" | "routineId"))
    {
        return Err(NOTE_REQUIRED.into());
    }
    let note = args["note"]
        .as_str()
        .map(crate::js::trim)
        .filter(|text| !text.is_empty() && crate::js::len(text) <= NOTE)
        .ok_or(NOTE_REQUIRED)?;
    let routine = input
        .get("routineId")
        .map(|value| id(value).ok_or(NOTE_REQUIRED))
        .transpose()?;
    let lane = lane.unwrap_or(agent);
    let queue_id: i64 = turn
        .strip_prefix("turn-")
        .and_then(|id| id.parse().ok())
        .ok_or(NO_REQUEST)?;
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    if lane != agent && !tx.query_row("SELECT EXISTS(SELECT 1 FROM agent_tasks WHERE id=?1 AND agent_id=?2 AND routine_id IS NULL AND closed_at IS NULL)", [lane, agent], |row| row.get::<_, bool>(0)).map_err(|error| error.to_string())? {
        return Err(CHAT_ONLY.into());
    }
    let request: String = tx
        .query_row(
            "SELECT content FROM queue WHERE id=?1 AND agent_id=?2 AND state='running'",
            params![queue_id, lane],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| error.to_string())?
        .ok_or(NO_REQUEST)?;
    let waits = for_agent(&tx, agent).map_err(|error| error.to_string())?;
    let continuing: Vec<_> = waits
        .iter()
        .filter(|wait| wait.wake_delivery == Some(queue_id))
        .map(|wait| &wait.id)
        .collect();
    if !continuing.is_empty() {
        return Ok(
            json!({"waitIds": continuing, "note": "This run continues these open waits. To wait again, leave them open and end your turn. Open a new wait only for a different request."}),
        );
    }
    if !tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM routines WHERE agent_id=?1 AND (?2 IS NULL OR id=?2))",
            params![agent, routine],
            |row| row.get::<_, bool>(0),
        )
        .map_err(|error| error.to_string())?
    {
        return Err(if routine.is_some() { "This agent has no routine with this id." } else { "Only a run of one of your routines wakes a wait, and you have no routine. Create one, then open the wait." }.into());
    }
    if waits.len() >= LIMIT {
        return Err(format!(
            "This agent already has {LIMIT} open waits. Close a wait with close_wait before you open another one."
        ));
    }
    let wait = uuid::Uuid::new_v4().to_string();
    tx.execute("INSERT INTO agent_waits (wait_id,agent_id,request_lane,request_delivery_id,request_text,note,routine_id,created_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
        params![wait, agent, lane, queue_id, crate::js::slice(&request, REQUEST_TEXT), note, routine, iso(now_ms())])
        .map_err(|error| error.to_string())?;
    tx.commit().map_err(|error| error.to_string())?;
    let wakes = routine.map_or_else(
        || "The next run of any of your local routines wakes this wait.".to_owned(),
        |routine| format!("The next run of routine {routine} wakes this wait."),
    );
    Ok(
        json!({"waitId":wait, "openWaits":waits.len() + 1, "limit":LIMIT, "wakes":wakes,
        "next":"Say what you wait for and end your turn. Close the wait when the request is done."}),
    )
}

/// Bind waits and any side-chat deliveries in the same transaction as the routine's delivery.
pub fn wake_for_run(
    db: &Connection,
    run: &crate::routines::Run,
    delivery: i64,
) -> rusqlite::Result<Vec<String>> {
    let mut lanes = HashMap::new();
    let at = iso(now_ms());
    for wait in for_agent(db, &run.agent_id)? {
        if wait
            .routine
            .as_ref()
            .is_some_and(|id| id != &run.routine_id)
        {
            continue;
        }
        if let Some(id) = wait.wake_delivery
            && db.query_row(
                "SELECT EXISTS(SELECT 1 FROM queue WHERE id=?1)",
                [id],
                |row| row.get::<_, bool>(0),
            )?
        {
            continue;
        }
        let target = if wait.lane == run.agent_id || !db.query_row("SELECT EXISTS(SELECT 1 FROM agent_tasks WHERE id=?1 AND agent_id=?2 AND closed_at IS NULL)", [&wait.lane, &run.agent_id], |row| row.get::<_, bool>(0))? {
            delivery
        } else if let Some(target) = lanes.get(&wait.lane) {
            *target
        } else {
            let instruction = format!("Routine '{}' was triggered. Continue the open requests that this routine wakes.", run.routine_name);
            let target = Store::enqueue_in(db, &wait.lane, &run.id, KIND, &instruction)?;
            lanes.insert(wait.lane.clone(), target);
            target
        };
        db.execute(
            "UPDATE agent_waits SET woken_at=?1,wake_delivery_id=?2 WHERE wait_id=?3",
            params![at, target, wait.id],
        )?;
    }
    Ok(lanes.into_keys().collect())
}

pub fn prompt(store: &Store, agent: &str, queue_id: i64, original: String) -> String {
    let waits = for_agent(&store.db(), agent).unwrap_or_default();
    let mut out = original;
    for wait in waits
        .into_iter()
        .filter(|wait| wait.wake_delivery == Some(queue_id))
    {
        out.push_str(&format!("\n\n--- open wait ---\nContinue the request below. Call close_wait when the request is complete.\nWait ID: {}\nOpened: {}\nYour note: {}\nThe request it continues:\n{}\n--- end of open wait ---", wait.id, wait.created_at, wait.note, wait.request));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wait_resumes_in_its_request_thread_and_is_not_woken_twice() {
        let store = Store::memory();
        store
            .insert_agent(&crate::store::Agent {
                id: "owner".into(),
                name: "Owner".into(),
                ..Default::default()
            })
            .unwrap();
        store.db().execute_batch(
            "INSERT INTO routines (id,agent_id,name,instruction,active,timezone,limit_policy,missed_policy,created_at,updated_at,trigger_id,schedule_json,next_run_at,trigger_created_at,trigger_updated_at)
             VALUES ('routine','owner','Timer','Check a job',1,'UTC','skip','skip','','','trigger','{}','','','');"
        ).unwrap();
        let task = crate::tasks::create(&store, "owner", "Work", "user").unwrap();
        let source = store.enqueue(&task.id, "You", "user", "Continue this request.");
        store
            .db()
            .execute("UPDATE queue SET state='running' WHERE id=?1", [source])
            .unwrap();
        let turn = format!("turn-{source}");
        let opened = open(
            &store,
            "owner",
            Some(&task.id),
            &turn,
            &json!({"note":"job", "routineId":"routine"}),
        )
        .unwrap();
        let wait_id = opened["waitId"].as_str().unwrap();
        assert_eq!(
            snapshot(&store, "owner").unwrap()["waits"][0]["requestMessageId"],
            format!("q{source}")
        );

        let mut run = crate::routines::Run {
            id: "run".into(),
            routine_id: "different".into(),
            agent_id: "owner".into(),
            trigger_id: None,
            kind: "scheduled".into(),
            source: None,
            scheduled_for: String::new(),
            routine_name: "Timer".into(),
            instruction: "Check a job".into(),
            status: "queued".into(),
            error: None,
            missed_count: None,
            missed_until: None,
            delivery_id: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let delivery = store.enqueue("owner", "run", crate::routines::ROUTINE_ROLE, "Check a job");
        assert!(
            wake_for_run(&store.db(), &run, delivery)
                .unwrap()
                .is_empty()
        );
        assert!(store.queue(&task.id).is_empty());
        run.routine_id = "routine".into();
        assert_eq!(
            wake_for_run(&store.db(), &run, delivery).unwrap(),
            vec![task.id.clone()]
        );
        let second = store.enqueue(
            "owner",
            "run",
            crate::routines::ROUTINE_ROLE,
            "Check a job again",
        );
        assert!(wake_for_run(&store.db(), &run, second).unwrap().is_empty());
        let continuation = store.queue(&task.id);
        assert_eq!(continuation.len(), 1);
        assert_eq!(
            snapshot(&store, "owner").unwrap()["waits"][0]["wakeDeliveryId"],
            format!("q{}", continuation[0].id)
        );
        assert_eq!(prompt(&store, "owner", delivery, "Timer".into()), "Timer");
        let continued = prompt(&store, "owner", continuation[0].id, "Timer".into());
        assert!(continued.contains("Continue this request."));
        assert!(continued.contains(wait_id));
        cancel(&store, "owner", wait_id).unwrap();
        assert_eq!(cancel(&store, "owner", wait_id), Err(GONE.into()));
        assert_eq!(snapshot(&store, "owner").unwrap()["waits"], json!([]));
    }
}
