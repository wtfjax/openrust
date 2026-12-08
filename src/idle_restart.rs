//! Relaunch the current OpenRust process when its local work has finished.

use crate::ipc::Backend;
use rusqlite::Connection;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

pub const ALREADY_RESTARTING: &str = "OpenRust is already restarting.";

pub fn start(backend: Arc<Backend>) {
    std::thread::Builder::new()
        .name("idle-restart".into())
        .spawn(move || {
            loop {
                backend.updates.wait_for_relaunch();
                let _ = attempt(&backend, false);
                std::thread::sleep(Duration::from_secs(1));
            }
        })
        .expect("idle restart thread");
}

pub fn attempt(backend: &Backend, immediately: bool) -> Result<Value, String> {
    let app = backend
        .app
        .get()
        .ok_or("The OpenRust window is not ready.")?;
    let mut gate = backend.store.restart_gate();
    let (status, restart) = backend.updates.advance_relaunch(
        immediately,
        || waiting_for(backend),
        |status| backend.ob.emit_channel("update:event", status),
    )?;
    if restart {
        // Work start paths take this lock before reserving a turn, workflow or compaction.
        *gate = true;
        drop(gate);
        app.request_restart();
    }
    Ok(status)
}

fn waiting_for(backend: &Backend) -> Vec<&'static str> {
    let Ok(mut reasons) = database_work(&backend.store.db()) else {
        // A failed read cannot prove the app is idle.
        return vec!["initialization"];
    };
    if !reasons.contains(&"agent-turn") && !backend.ob.rt.running().is_empty() {
        reasons.push("agent-turn");
    }
    if backend.ob.rt.has_queued_work() {
        reasons.push("queued-delivery");
    }
    if crate::context::any_compacting() {
        reasons.push("provider-process");
    }
    if crate::attention::has_detached_questions() {
        reasons.push("open-question");
    }
    if !backend.workspace_ready.load(Ordering::Acquire) {
        reasons.push("initialization");
    }
    reasons
}

fn database_work(db: &Connection) -> rusqlite::Result<Vec<&'static str>> {
    let (turn, routine, workflow): (bool, bool, bool) = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM queue WHERE state = 'running'),
                EXISTS(SELECT 1 FROM routine_runs WHERE status = 'running'),
                EXISTS(SELECT 1 FROM workflow_runs WHERE status IN ('running', 'approval', 'stopping'))
                OR EXISTS(SELECT 1 FROM workflow_steps WHERE status IN ('running', 'approval'))",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let mut reasons = Vec::new();
    if turn {
        reasons.push("agent-turn");
    }
    if routine {
        reasons.push("routine-run");
    }
    if workflow {
        reasons.push("workflow-run");
    }
    Ok(reasons)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn a_reserved_delivery_blocks_restart_before_a_turn_is_reported_live() {
        let store = Store::memory();
        store.enqueue("lane", "User", "user", "Queued work");
        assert!(database_work(&store.db()).unwrap().is_empty());
        let item = store.claim_next("lane").unwrap();
        assert_eq!(database_work(&store.db()).unwrap(), ["agent-turn"]);
        store.finish_item(item.id);
        assert!(database_work(&store.db()).unwrap().is_empty());
    }

    #[test]
    fn the_relaunch_handoff_does_not_claim_new_queued_deliveries() {
        let store = Store::memory();
        store.enqueue("lane", "User", "user", "Queued work");
        *store.restart_gate() = true;
        assert!(store.claim_next("lane").is_none());
        assert!(store.peek_next("lane").is_some());
    }

    #[test]
    fn active_routines_and_standalone_workflow_steps_block_a_relaunch() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE queue (state TEXT);
             CREATE TABLE routine_runs (status TEXT);
             CREATE TABLE workflow_runs (status TEXT);
             CREATE TABLE workflow_steps (status TEXT);
             INSERT INTO routine_runs VALUES ('running'), ('done');
             INSERT INTO workflow_steps VALUES ('approval'), ('done');",
        )
        .unwrap();
        assert_eq!(database_work(&db).unwrap(), ["routine-run", "workflow-run"]);
        db.execute_batch(
            "UPDATE routine_runs SET status = 'done';
             UPDATE workflow_steps SET status = 'done';",
        )
        .unwrap();
        assert!(database_work(&db).unwrap().is_empty());
    }
}
