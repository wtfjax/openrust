//! Manual compaction of the provider sessions bound to a local channel.

use super::{ARCHIVED, db_error, require, turns};
use crate::context::{self, Compaction, Trigger};
use crate::providers::{self, Ev};
use crate::runtime::Runtime;
use crate::store::{Agent, Store};
use rusqlite::{Connection, params};
use serde_json::{Map, Value};

const WAIT: &str = "Wait until the work in this channel stops, then compact it.";
const NO_SESSION: &str = "The members of this channel have no conversation to compact yet. Compact it after a member answers in the channel.";
const UNSUPPORTED: &str = "No member of this channel can compact on request. Members that support it compact their context automatically when it is almost full.";
const UNAVAILABLE: &str = "The provider of the channel members does not work now. Refresh the providers, then compact the channel again.";
const SESSION_CHANGED: &str = "The channel session changed during compaction.";

pub(super) fn available(store: &Store, channel_id: &str) -> Result<bool, String> {
    let db = store.db();
    let channel = require(&db, channel_id)?;
    for member in turns::members(&channel).as_array().into_iter().flatten() {
        let Some(id) = member["agentId"].as_str() else {
            continue;
        };
        if Store::agent_in(&db, id)
            .map_err(db_error)?
            .is_some_and(|agent| context::compacts_on_request(&agent.provider))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn has_reserved_session(db: &Connection, channel_id: &str) -> Result<bool, String> {
    let mut select = db
        .prepare("SELECT id FROM channel_threads WHERE channel_id = ?1")
        .map_err(db_error)?;
    let lanes = select
        .query_map([channel_id], |row| row.get::<_, String>(0))
        .map_err(db_error)?;
    for lane in lanes {
        if context::is_compacting(&lane.map_err(db_error)?) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn compact(runtime: &Runtime, channel_id: &str) -> Result<(), String> {
    let work = {
        let _dispatch = runtime.dispatch();
        reserve(&runtime.store, channel_id)?
    };
    let result = execute(&runtime.store, channel_id, work, providers::compact);
    runtime.notify();
    result
}

fn reserve(store: &Store, channel_id: &str) -> Result<Vec<Compaction>, String> {
    let sessions = {
        let db = store.db();
        let channel = require(&db, channel_id)?;
        require_compactable(&channel)?;
        if turns::busy(&db, channel_id, None, true)? {
            return Err(WAIT.into());
        }
        sessions(&db, channel_id, &channel)?
    };
    if sessions.is_empty() {
        return Err(NO_SESSION.into());
    }
    let mut work = Vec::new();
    for (lane, agent) in sessions {
        if context::compacts_on_request(&agent.provider) {
            work.push(Compaction::reserve(
                store,
                &lane,
                agent,
                Some(lane.clone()),
                Trigger::Manual,
            )?);
        }
    }
    if work.is_empty() {
        return Err(UNSUPPORTED.into());
    }
    Ok(work)
}

fn require_compactable(channel: &Map<String, Value>) -> Result<(), String> {
    if channel.get("archived").and_then(Value::as_bool) == Some(true) {
        return Err(ARCHIVED.into());
    }
    Ok(())
}

fn sessions(
    db: &Connection,
    channel_id: &str,
    channel: &Map<String, Value>,
) -> Result<Vec<(String, Agent)>, String> {
    let mut select = db
        .prepare(
            "SELECT id, agent_id, provider, session_id FROM channel_threads
         WHERE channel_id = ?1 AND provider IS NOT NULL AND session_id != '' ORDER BY agent_id",
        )
        .map_err(db_error)?;
    let rows = select
        .query_map([channel_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(db_error)?;
    let mut sessions = Vec::new();
    for row in rows {
        let (lane, id, provider, session) = row.map_err(db_error)?;
        if !turns::contains_member(channel, &id) {
            continue;
        }
        if let Some(mut agent) = Store::agent_in(db, &id)
            .map_err(db_error)?
            .filter(|agent| agent.provider == provider)
        {
            agent.session_id = Some(session);
            sessions.push((lane, agent));
        }
    }
    Ok(sessions)
}

fn current(store: &Store, channel_id: &str, lane: &str, agent: &Agent) -> Result<(), String> {
    let db = store.db();
    let channel = require(&db, channel_id)?;
    require_compactable(&channel)?;
    if !turns::contains_member(&channel, &agent.id) {
        return Err(SESSION_CHANGED.into());
    }
    let belongs: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM channel_threads WHERE id = ?1 AND channel_id = ?2)",
            params![lane, channel_id],
            |row| row.get(0),
        )
        .map_err(db_error)?;
    if !belongs
        || !turns::compaction_agent(&db, lane)?
            .is_some_and(|current| context::same_session(&current, agent))
    {
        return Err(SESSION_CHANGED.into());
    }
    Ok(())
}

fn execute(
    store: &Store,
    channel_id: &str,
    work: Vec<Compaction>,
    mut compact: impl FnMut(&Store, &Agent, Option<String>, &mut dyn FnMut(Ev)) -> Result<(), String>,
) -> Result<(), String> {
    let mut failure = None;
    for session in work {
        let result = session.run_using(store, |store, lane, agent, provider_lane, sink| {
            current(store, channel_id, lane, agent)?;
            let result = compact(store, agent, provider_lane, sink);
            current(store, channel_id, lane, agent)?;
            result.map_err(|_| UNAVAILABLE.into())
        });
        if let Err(error) = result {
            failure.get_or_insert(error);
        }
    }
    failure.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::{command, history, page};
    use crate::proc::Cancel;
    use serde_json::json;

    fn store() -> Store {
        let store = Store::memory();
        seed(&store);
        store
    }

    fn seed(store: &Store) {
        for (id, provider) in [("worker", "codex"), ("native", "claude")] {
            store
                .insert_agent(&Agent {
                    id: id.into(),
                    name: id.into(),
                    provider: provider.into(),
                    session_id: Some(format!("private-{id}")),
                    ..Agent::default()
                })
                .unwrap();
        }
    }

    fn save(store: &Store, channel: &str, operation: &str, members: &[&str], isolated: bool) {
        let members = members
            .iter()
            .map(|id| json!({ "agentId": id }))
            .collect::<Vec<_>>();
        command(store, &json!({
            "type": "save", "channelId": channel, "operationId": operation,
            "draft": { "name": channel, "title": "", "instructions": "", "leadAgentId": null, "members": members, "isolated": isolated }
        })).unwrap();
    }

    fn mention(store: &Store, channel: &str, agent: &str, operation: &str) {
        command(
            store,
            &json!({
                "type": "send", "channelId": channel, "operationId": operation, "text": operation,
                "recipientAgentId": agent, "attachmentDraftIds": [], "replyToMessageId": null,
            }),
        )
        .unwrap();
    }

    fn record_session(store: &Store, channel: &str, agent: &str, session: &str) -> String {
        mention(store, channel, agent, session);
        let lane: String = store
            .db()
            .query_row(
                "SELECT id FROM channel_threads WHERE channel_id = ?1 AND agent_id = ?2",
                params![channel, agent],
                |row| row.get(0),
            )
            .unwrap();
        let item = turns::claim(store, &lane).unwrap().unwrap();
        turns::run(
            store,
            &item,
            &Cancel::default(),
            |_| {},
            |input, emit, _| {
                assert!(input.agent.session_id.is_none());
                emit(Ev::Session(session.into()));
                Ok("Channel answer".into())
            },
        )
        .unwrap()
        .unwrap();
        lane
    }

    #[test]
    fn availability_reports_manual_capability_and_compact_checks_session_and_channel() {
        let store = store();
        save(&store, "alpha", "add-alpha", &["worker"], false);
        save(&store, "beta", "add-beta", &["native"], false);
        save(&store, "isolated", "add-isolated", &["worker"], true);
        assert!(available(&store, "alpha").unwrap());
        assert!(!available(&store, "beta").unwrap());
        assert!(available(&store, "isolated").unwrap());
        assert!(available(&store, "missing").is_err());
        assert_eq!(reserve(&store, "alpha").err().as_deref(), Some(NO_SESSION));
        let _ = record_session(&store, "beta", "native", "beta-session");
        assert_eq!(reserve(&store, "beta").err().as_deref(), Some(UNSUPPORTED));
        assert_eq!(
            reserve(&store, "isolated").err().as_deref(),
            Some(NO_SESSION)
        );
        command(
            &store,
            &json!({"type":"archive", "channelId":"alpha", "operationId":"archive"}),
        )
        .unwrap();
        assert_eq!(reserve(&store, "alpha").err().as_deref(), Some(ARCHIVED));
    }

    #[test]
    fn compacts_only_the_channel_session_without_rewriting_history_or_queue() {
        let store = store();
        save(&store, "alpha", "add-alpha", &["worker"], false);
        save(&store, "beta", "add-beta", &["worker"], false);
        let alpha = record_session(&store, "alpha", "worker", "alpha-session");
        let beta = record_session(&store, "beta", "worker", "beta-session");
        mention(&store, "alpha", "worker", "first");
        mention(&store, "alpha", "worker", "second");
        mention(&store, "beta", "worker", "independent");
        let alpha_page = json!({"channelId":"alpha"});
        let beta_page = json!({"channelId":"beta"});
        let history = page(&store, &alpha_page).unwrap();
        let other_history = page(&store, &beta_page).unwrap();
        let queue = store.queue(&alpha);

        let work = reserve(&store, "alpha").unwrap();
        assert_eq!(reserve(&store, "alpha").err().as_deref(), Some(WAIT));
        assert!(context::is_compacting(&alpha));
        assert!(!context::is_compacting(&beta));
        execute(&store, "alpha", work, |store, agent, lane, emit| {
            assert_eq!(lane.as_deref(), Some(alpha.as_str()));
            assert_eq!(agent.session_id.as_deref(), Some("alpha-session"));
            assert_eq!(
                store.agent("worker").unwrap().session_id.as_deref(),
                Some("private-worker")
            );
            assert_eq!(store.queue(&alpha), queue);
            assert!(turns::claim(store, &alpha).unwrap().is_none());
            assert!(history::clear_context(store, "alpha").is_err());
            emit(Ev::Context {
                used: 10.0,
                window: 100.0,
                estimated: false,
            });
            Ok(())
        })
        .unwrap();
        assert!(!context::is_compacting(&alpha));
        assert_eq!(page(&store, &alpha_page).unwrap(), history);
        assert_eq!(page(&store, &beta_page).unwrap(), other_history);
        assert_eq!(store.queue(&alpha), queue);
        let first = turns::claim(&store, &alpha).unwrap().unwrap();
        assert_eq!(first.id, queue[0].id);
        assert_eq!(reserve(&store, "alpha").err().as_deref(), Some(WAIT));
        assert!(turns::claim(&store, &beta).unwrap().is_some());
    }

    #[test]
    fn releases_the_hold_on_provider_failure_and_revalidates_membership_before_work() {
        let store = store();
        save(&store, "alpha", "add-alpha", &["worker"], false);
        let lane = record_session(&store, "alpha", "worker", "alpha-session");
        let failure = execute(
            &store,
            "alpha",
            reserve(&store, "alpha").unwrap(),
            |_, _, _, _| Err("fake provider rejected the compact request".into()),
        );
        assert_eq!(failure.unwrap_err(), UNAVAILABLE);
        assert!(!context::is_compacting(&lane));

        let work = reserve(&store, "alpha").unwrap();
        save(&store, "alpha", "remove-worker", &[], false);
        save(&store, "alpha", "readd-worker", &["worker"], false);
        let result = execute(&store, "alpha", work, |_, _, _, _| {
            panic!("a removed member's former session reached the provider")
        });
        assert_eq!(result.unwrap_err(), SESSION_CHANGED);
        assert!(!context::is_compacting(&lane));
        assert_eq!(reserve(&store, "alpha").err().as_deref(), Some(NO_SESSION));
    }

    #[test]
    fn isolated_channel_compacts_before_a_queued_mention_and_preserves_both_histories() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("channel-compaction.sqlite");
        let store = Store::open(&path).unwrap();
        seed(&store);
        save(&store, "alpha", "add-alpha", &["worker"], true);
        save(&store, "beta", "add-beta", &["worker"], false);
        let beta = record_session(&store, "beta", "worker", "beta-session");
        mention(&store, "alpha", "worker", "alpha-first");
        let alpha = turns::ready_lanes(&store, "worker").unwrap().remove(0);
        assert_ne!(alpha, beta);
        let first = turns::claim(&store, &alpha).unwrap().unwrap();
        turns::run(
            &store,
            &first,
            &Cancel::default(),
            |_| {},
            |input, emit, _| {
                assert!(input.prompt.starts_with("This channel is isolated."));
                assert!(input.mcp_exe.is_none());
                assert!(input.history.is_empty());
                assert!(input.agent.session_id.is_none());
                emit(Ev::Session("isolated-alpha-session".into()));
                emit(Ev::Context {
                    used: 99_960.0,
                    window: 400_000.0,
                    estimated: false,
                });
                Ok("The first answer".into())
            },
        )
        .unwrap()
        .unwrap();
        store.set_setting(
            "context-compaction-sizes",
            r#"{"version":1,"sizes":{"codex":100000}}"#,
        );
        assert!(turns::reserve_compaction(&store, &alpha).is_none());
        let text = "😀".repeat(80);
        command(
            &store,
            &json!({
                "type":"send", "channelId":"alpha", "operationId":"needs-compaction", "text":text,
                "recipientAgentId":"worker", "attachmentDraftIds":[], "replyToMessageId":null,
            }),
        )
        .unwrap();
        mention(&store, "alpha", "worker", "alpha-second");
        let queue = store.queue(&alpha);
        let alpha_input = json!({"channelId":"alpha"});
        let beta_input = json!({"channelId":"beta"});
        let alpha_before = page(&store, &alpha_input).unwrap();
        let beta_before = page(&store, &beta_input).unwrap();
        *store.restart_gate() = true;
        assert!(turns::reserve_compaction(&store, &alpha).is_none());
        assert!(turns::claim(&store, &alpha).unwrap().is_none());
        *store.restart_gate() = false;

        let work = turns::reserve_compaction(&store, &alpha).unwrap();
        assert!(turns::reserve_compaction(&store, &beta).is_none());
        assert_eq!(reserve(&store, "alpha").err().as_deref(), Some(WAIT));
        work.run(&store, |store, agent, lane, emit| {
            assert_eq!(lane.as_deref(), Some(alpha.as_str()));
            assert_eq!(agent.session_id.as_deref(), Some("isolated-alpha-session"));
            assert_eq!(
                store.agent("worker").unwrap().session_id.as_deref(),
                Some("private-worker")
            );
            assert!(turns::claim(store, &alpha).unwrap().is_none());
            assert!(history::clear_context(store, "alpha").is_err());
            emit(Ev::Context {
                used: 25_000.0,
                window: 400_000.0,
                estimated: false,
            });
            Ok(())
        })
        .unwrap();
        assert!(turns::reserve_compaction(&store, &alpha).is_none());
        assert_eq!(store.queue(&alpha), queue);
        drop(store);

        let store = Store::open(&path).unwrap();
        store.recover_queue();
        execute(
            &store,
            "alpha",
            reserve(&store, "alpha").unwrap(),
            |_, agent, lane, _| {
                assert_eq!(lane.as_deref(), Some(alpha.as_str()));
                assert_eq!(agent.session_id.as_deref(), Some("isolated-alpha-session"));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(page(&store, &alpha_input).unwrap(), alpha_before);
        assert_eq!(page(&store, &beta_input).unwrap(), beta_before);
        assert_eq!(
            turns::claim(&store, &alpha).unwrap().unwrap().id,
            queue[0].id
        );
    }
}
