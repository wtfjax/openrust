//! OpenBot protocol adapter: answers OpenBot's agent/conversation/queue IPC
//! channels from OpenRust's store, queue and provider runtime, in the exact
//! shapes OpenBot's renderer validates (packages/contracts/src/ipc-*.ts).

use crate::runtime::{Live, RtEvent, Runtime};
use crate::store::{Agent, Message, Store, new_id, now_ms};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const LOCAL_SERVER: &str = "local";
const PAGE: usize = 200;
pub const CONTEXT_RESET: &str = "context-reset";

pub struct Ob {
    #[cfg(windows)]
    pub terminals: crate::terminal::Terminals,
    pub store: Arc<Store>,
    pub rt: Arc<Runtime>,
    emit: crate::ipc::Emit,
    revision: AtomicU64,
    pub(crate) dashboard_revision: Mutex<u64>,
    pub(crate) wait_snapshots: Mutex<HashMap<String, Value>>,
    pub(crate) desktop_notifications:
        std::sync::OnceLock<crate::desktop_notifications::LocalNotifications>,
    last_progress: Mutex<HashMap<String, Instant>>,
}

/// RFC 3339 UTC timestamp from Unix milliseconds (no chrono dependency).
pub fn iso(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        sod / 3600,
        (sod % 3600) / 60,
        sod % 60
    )
}

pub(crate) fn meta(a: &Agent) -> Map<String, Value> {
    serde_json::from_str::<Value>(&a.meta)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn str_of<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    m.get(key).and_then(Value::as_str)
}

fn model_id(a: &Agent) -> String {
    let m = a.model.trim();
    let valid = !m.is_empty()
        && m.len() <= 160
        && m.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && m.chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/[],=-".contains(c));
    if valid {
        m.to_string()
    } else {
        "default".to_string()
    }
}

fn ident(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty() && t.len() <= 128).then(|| t.to_string())
}

pub(crate) fn message_id(m: &Message) -> String {
    m.ext_id.clone().unwrap_or_else(|| format!("m{}", m.id))
}

impl Ob {
    pub fn new(store: Arc<Store>, rt: Arc<Runtime>, emit: crate::ipc::Emit) -> Arc<Ob> {
        let dashboard_revision =
            crate::dashboard::snapshot(&store).map_or(0, |snapshot| snapshot.revision);
        Arc::new(Ob {
            #[cfg(windows)]
            terminals: crate::terminal::Terminals::new(emit.clone()),
            store,
            rt,
            emit,
            revision: AtomicU64::new(now_ms() as u64),
            dashboard_revision: Mutex::new(dashboard_revision),
            wait_snapshots: Mutex::new(HashMap::new()),
            desktop_notifications: std::sync::OnceLock::new(),
            last_progress: Mutex::new(HashMap::new()),
        })
    }

    fn next_revision(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Emits any renderer event channel (e.g. a preference change).
    pub fn emit_channel(&self, channel: &str, value: Value) {
        (self.emit)(channel, value);
    }

    pub fn event(&self, event: Value) {
        (self.emit)(
            "agent:event",
            json!({ "serverId": LOCAL_SERVER, "event": event }),
        );
    }

    // ---- shapes ---------------------------------------------------------------

    pub fn summary(&self, a: &Agent) -> Value {
        let m = meta(a);
        // Routine and run lines, tool traces and notices do not replace the preview.
        let last = self.store.messages(&a.id, 20).into_iter().rev().find(|m| {
            !matches!(
                m.role.as_str(),
                "event" | "system" | "tool" | crate::routines::ROUTINE_ROLE
            )
        });
        let preview = last
            .as_ref()
            .map(|l| crate::providers::short(&crate::attention::plain(l), 160))
            .unwrap_or_default();
        let mut v = json!({
            "id": a.id,
            "name": crate::providers::short(&a.name, 80),
            "title": str_of(&m, "title").unwrap_or(""),
            "description": str_of(&m, "description").unwrap_or(""),
            "notifications": m.get("notifications").and_then(Value::as_bool).unwrap_or(true),
            "provider": a.provider,
            "model": model_id(a),
            "reasoningEffort": str_of(&m, "reasoningEffort").unwrap_or("medium"),
            "access": m.get("access").and_then(Value::as_str).filter(|a| *a == "workspace").unwrap_or("full"),
            "threadId": public_thread(a),
            "workspacePath": a.workspace,
            "preview": preview,
            "updatedAt": last.as_ref().map(|l| l.created_at)
                .max(m.get("profileUpdatedAt").and_then(Value::as_i64)).map(iso),
            "avatarSeed": str_of(&m, "avatarSeed").filter(|s| valid_seed(s)).map(String::from).unwrap_or_else(|| a.id.clone()),
            "avatarHue": m.get("avatarHue").cloned().unwrap_or(Value::Null),
            "avatarUrl": crate::agent_duplicate::avatar_url(&a.id, &m),
        });
        let obj = v.as_object_mut().unwrap();
        if let Some(account) = m
            .get("providerAccountId")
            .filter(|account| account.is_string())
        {
            obj.insert("providerAccountId".into(), account.clone());
        }
        for key in [
            "avatarColor",
            "chatColor",
            "fastMode",
            "ultrafast",
            "busyMessageMode",
            "memory",
            "computerUse",
            "allowAutomation",
            "allowNewChat",
            "quickAcknowledgement",
            "backupModels",
            "usageLimitReturn",
            "taskLimit",
            "browserProfileId",
            "ownBrowserSession",
            "liveVoice",
            "spokenVoice",
            "marketplaceSource",
            "hiddenAt",
            "additionalFolders",
            "excludedFolders",
            "sessionSettingOverrides",
        ] {
            if let Some(x) = m.get(key) {
                if !x.is_null() {
                    obj.insert(key.into(), x.clone());
                }
            }
        }
        v
    }

    pub fn agents(&self) -> Value {
        Value::Array(
            self.store
                .agents()
                .iter()
                .filter(|a| !crate::agent_duplicate::is_pending(&a.id))
                .map(|a| self.summary(a))
                .collect(),
        )
    }

    pub(crate) fn convert(&self, agent: &Agent, m: &Message, turn: &str) -> Option<Value> {
        let created = iso(m.created_at);
        let id = message_id(m);
        let v = match m.role.as_str() {
            "user" => {
                let mut v = json!({"id": id, "author": "user", "source": "user", "text": m.content, "createdAt": created, "status": "completed"});
                let attached =
                    crate::attachments::summaries_for_message(&self.store, m.ext_id.as_deref());
                if !attached.is_empty() {
                    v["attachments"] = Value::Array(attached);
                }
                if let Some(reply) = &m.reply_to {
                    v["replyToMessageId"] = json!(reply);
                }
                v
            }
            "agent" => {
                let sender = self.store.agent_by_name(&m.author).map(|a| a.id);
                let mut v = json!({"id": id, "author": "agent", "source": "agent", "text": m.content, "createdAt": created, "status": "completed"});
                if let Some(s) = sender {
                    v["senderAgentId"] = json!(s);
                }
                v
            }
            // A task report: the agent's own task answers in its chat (senderTaskId opens the tab).
            crate::tasks::REPORT_KIND => {
                json!({"id": id, "author": "agent", "source": "agent", "text": m.content, "createdAt": created, "status": "completed",
                    "senderAgentId": agent.id,
                    "exchange": {"direction": "incoming", "messageId": id, "senderAgentId": agent.id, "recipientAgentIds": [agent.id],
                        "replyToMessageId": null, "deliveries": [], "expectsReply": false, "senderTaskId": m.author}})
            }
            "assistant" => {
                json!({"id": id, "turnId": turn, "author": "assistant", "source": "assistant", "text": m.content, "createdAt": created, "status": "completed"})
            }
            "error" => {
                json!({"id": id, "turnId": turn, "author": "assistant", "source": "assistant", "text": m.content, "createdAt": created, "status": "failed"})
            }
            "system" if m.content == CONTEXT_RESET => {
                json!({"id": id, "author": "system", "source": "system", "text": "Contexto limpo.", "createdAt": created, "status": "completed", "itemType": CONTEXT_RESET})
            }
            "system" => {
                json!({"id": id, "author": "system", "source": "system", "text": m.content, "createdAt": created, "status": "completed"})
            }
            // Routine and run lines (`routine-event:` / `routine-run-event:` item types).
            "event" => {
                if let Some(suggestion) = crate::skills::suggestion::message_json(m, &id, &created)
                {
                    return Some(suggestion);
                }
                json!({"id": id, "author": "system", "source": "system", "text": m.content, "createdAt": created, "status": "completed", "itemType": m.author})
            }
            crate::routines::ROUTINE_ROLE => {
                let mut v = json!({"id": id, "author": "user", "source": "routine", "itemType": "routine", "text": m.content, "createdAt": created, "status": "completed"});
                if let Some(run) = crate::routines::run_by_id(&self.store, &m.author) {
                    v["routine"] = json!({"routineId": run.routine_id, "runId": run.id, "name": run.routine_name, "scheduledFor": run.scheduled_for});
                }
                v
            }
            crate::attention::PROMPT_ROLE => {
                return crate::attention::message_json(&id, &m.content, &created);
            }
            _ => return None, // tool lines are summarised into the turn trace
        };
        let _ = agent;
        Some(v)
    }

    fn messages(&self, agent: &Agent, lane: &str, live: Option<&Live>) -> Vec<Value> {
        let rows = self.store.messages(lane, PAGE);
        let mut out = Vec::with_capacity(rows.len() + 1);
        let mut turn = String::new();
        for m in &rows {
            if matches!(
                m.role.as_str(),
                "user" | "agent" | crate::tasks::REPORT_KIND | crate::routines::ROUTINE_ROLE
            ) {
                turn = format!("turn-m{}", m.id);
            }
            if let Some(v) = self.convert(agent, m, &turn) {
                out.push(v);
            }
        }
        if let Some(l) = live {
            if !l.text.is_empty() {
                out.push(json!({
                    "id": format!("live-{}", l.turn_id),
                    "turnId": l.turn_id,
                    "author": "assistant",
                    "source": "assistant",
                    "text": l.text,
                    "createdAt": iso(now_ms() - l.started.elapsed().as_millis() as i64),
                    "status": "streaming",
                }));
            }
        }
        crate::message_marks::decorate(&self.store, lane, &mut out);
        out
    }

    /// The conversation of a chat (by agent id) or a task (by its thread id).
    pub fn snapshot(&self, agent_id: &str) -> Value {
        let Some((agent, task)) = crate::tasks::lane_agent(&self.store, agent_id) else {
            return json!({"agentId": agent_id, "threadId": Value::Null, "activeTurnId": Value::Null, "revision": self.next_revision(), "messages": []});
        };
        let live = self.rt.live(agent_id);
        let lane = agent_id;
        let (agent_id, thread) = match &task {
            Some(t) => (t.agent_id.as_str(), t.id.clone()),
            None => (lane, format!("thread-{lane}")),
        };
        json!({
            "agentId": agent_id,
            "threadId": thread,
            "activeTurnId": live.as_ref().map(|l| l.turn_id.clone()),
            "revision": self.next_revision(),
            "messages": self.messages(&agent, lane, live.as_ref()),
        })
    }

    pub fn queue(&self, lane: &str) -> Value {
        let live = self.rt.live(lane);
        let owner = crate::tasks::owner(&self.store, lane);
        let agent_id = owner.as_str();
        let mut deliveries = Vec::new();
        if let Some(l) = &live {
            deliveries.push(json!({
                "id": format!("q{}", l.item_id), "messageId": format!("q{}", l.item_id),
                "recipientAgentId": agent_id, "sender": {"kind": "user"},
                "text": "", "attachments": crate::attachments::of_queue_item(&self.store, l.item_id).iter().map(crate::attachments::Stored::summary).collect::<Vec<_>>(), "replyToMessageId": crate::message_marks::queue_reply(&self.store, l.item_id),
                "status": "running", "position": Value::Null, "turnId": l.turn_id,
                "error": Value::Null, "createdAt": iso(now_ms() - l.started.elapsed().as_millis() as i64),
            }));
        }
        for (i, q) in self.store.queue(lane).iter().enumerate() {
            let routine_run = (q.kind == crate::routines::ROUTINE_ROLE)
                .then(|| crate::routines::run_by_id(&self.store, &q.author))
                .flatten();
            let sender = if let Some(run) = routine_run {
                json!({"kind": "routine", "routineId": run.routine_id, "runId": run.id, "routineName": run.routine_name, "scheduledFor": run.scheduled_for})
            } else if matches!(
                q.kind.as_str(),
                crate::tasks::BRIEF_KIND | crate::tasks::REPORT_KIND
            ) {
                // The agent's own chat and its task write to each other.
                json!({"kind": "agent", "agentId": agent_id})
            } else if q.kind == "agent" {
                match self.store.agent_by_name(&q.author) {
                    Some(a) => json!({"kind": "agent", "agentId": a.id}),
                    None => json!({"kind": "user"}),
                }
            } else {
                json!({"kind": "user"})
            };
            let mut delivery = json!({
                "id": format!("q{}", q.id), "messageId": format!("q{}", q.id),
                "recipientAgentId": agent_id, "sender": sender,
                "text": q.content, "attachments": crate::attachments::of_queue_item(&self.store, q.id).iter().map(crate::attachments::Stored::summary).collect::<Vec<_>>(), "replyToMessageId": crate::message_marks::queue_reply(&self.store, q.id),
                "status": "queued", "position": i + 1, "turnId": Value::Null,
                "error": Value::Null, "createdAt": iso(q.created_at),
            });
            let (editing, steer_fallback) = crate::queue_controls::extra(self, q.id);
            if editing {
                delivery["editing"] = json!(true);
            }
            if let Some(reason) = steer_fallback {
                delivery["steerFallback"] = json!(reason);
            }
            deliveries.push(delivery);
        }
        json!({"agentId": agent_id, "deliveries": deliveries})
    }

    // ---- runtime events -> renderer events ------------------------------------

    pub fn on_runtime(&self, ev: RtEvent) {
        match ev {
            RtEvent::ExternalWrite => {
                crate::agent_waits::refresh_events(self, None);
                crate::dashboard::refresh_event(self);
            }
            RtEvent::ContextChanged => crate::turn_state::emit(self),
            RtEvent::ChannelChanged {
                channel_id,
                revision,
            } => {
                self.event(json!({ "type": "channels-changed", "channelId": channel_id, "revision": revision }));
            }
            RtEvent::ChannelRoutinesChanged { channel_id } => {
                self.event(json!({ "type": "channel-routines-changed", "channelId": channel_id }));
            }
            RtEvent::Changed => {
                self.event(json!({"type": "agents-changed", "agents": self.agents()}));
                for a in self.store.agents() {
                    self.event(json!({"type": "queue-changed", "snapshot": self.queue(&a.id)}));
                }
                let mut with_tasks: Vec<String> = crate::tasks::all_open(&self.store)
                    .into_iter()
                    .map(|t| t.agent_id)
                    .collect();
                with_tasks.dedup();
                for agent in with_tasks {
                    crate::tasks::changed(self, &agent);
                }
            }
            RtEvent::TurnStarted { agent_id }
                if crate::tasks::task(&self.store, &agent_id).is_some() =>
            {
                if let (Some(t), Some(l)) = (
                    crate::tasks::task(&self.store, &agent_id),
                    self.rt.live(&agent_id),
                ) {
                    crate::tasks::turn_started(self, &t, &l.turn_id);
                }
            }
            RtEvent::Progress { agent_id }
                if crate::tasks::task(&self.store, &agent_id).is_some() =>
            {
                {
                    let mut last = self.last_progress.lock().unwrap_or_else(|e| e.into_inner());
                    let now = Instant::now();
                    if last
                        .get(&agent_id)
                        .is_some_and(|t| now.duration_since(*t) < Duration::from_millis(120))
                    {
                        return;
                    }
                    last.insert(agent_id.clone(), now);
                }
                if let Some(t) = crate::tasks::task(&self.store, &agent_id) {
                    crate::tasks::turn_progress(self, &t);
                }
            }
            RtEvent::TurnStarted { agent_id } => {
                if let Some(l) = self.rt.live(&agent_id) {
                    let origin = match l.kind.as_str() {
                        "agent" | crate::tasks::BRIEF_KIND | crate::tasks::REPORT_KIND => "agent",
                        crate::routines::ROUTINE_ROLE
                        | crate::workflow_runs::ROLE
                        | crate::agent_waits::KIND => "routine",
                        _ => "user",
                    };
                    self.event(json!({"type": "turn-started", "agentId": agent_id, "threadId": format!("thread-{agent_id}"), "turnId": l.turn_id, "origin": origin}));
                    crate::turn_state::emit(self);
                }
                self.event(json!({"type": "queue-changed", "snapshot": self.queue(&agent_id)}));
                self.event(json!({"type": "conversation", "snapshot": self.snapshot(&agent_id)}));
            }
            RtEvent::Progress { agent_id } => {
                // Throttle streaming snapshots to ~8 per second.
                {
                    let mut last = self.last_progress.lock().unwrap_or_else(|e| e.into_inner());
                    let now = Instant::now();
                    if last
                        .get(&agent_id)
                        .is_some_and(|t| now.duration_since(*t) < Duration::from_millis(120))
                    {
                        return;
                    }
                    last.insert(agent_id.clone(), now);
                }
                if let Some(l) = self.rt.live(&agent_id) {
                    if let Some(tool) = l.tools.last() {
                        self.event(json!({
                            "type": "turn-progress", "agentId": agent_id, "threadId": format!("thread-{agent_id}"),
                            "turnId": l.turn_id, "detail": crate::providers::short(tool, 200), "running": true, "activity": "working",
                        }));
                    }
                }
                self.event(json!({"type": "conversation", "snapshot": self.snapshot(&agent_id)}));
            }
            RtEvent::Claimed { agent_id, item_id } => {
                crate::routines::turn_started(self, item_id);
                crate::workflow_runs::turn_started(self, item_id);
                let owner = crate::tasks::owner(&self.store, &agent_id);
                crate::memories::discard_pending(&self.store.db(), &owner);
            }
            RtEvent::TurnEnded {
                agent_id,
                turn_id,
                item_id,
                status,
                error,
                answer,
                kind,
            } => {
                if kind == crate::messaging::DISCORD_KIND {
                    crate::messaging::turn_ended(&self.store, item_id, status, answer.as_deref());
                } else if kind == crate::messaging::TELEGRAM_KIND {
                    crate::messaging::telegram_turn_ended(
                        &self.store,
                        item_id,
                        status,
                        answer.as_deref(),
                    );
                }
                let lane = agent_id;
                let task = crate::tasks::task(&self.store, &lane);
                let agent_id = task
                    .as_ref()
                    .map(|t| t.agent_id.clone())
                    .unwrap_or_else(|| lane.clone());
                crate::attention::clear_for_turn(self, &agent_id, &turn_id, status == "completed");
                self.last_progress
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&lane);
                let finished = crate::memories::finish_turn(
                    &self.store.db(),
                    &agent_id,
                    &turn_id,
                    status == "completed",
                );
                match finished {
                    Ok((true, _)) => crate::memories::changed(self, &agent_id),
                    Ok(_) => {}
                    Err(e) => eprintln!("[memory] memory_commit_failed {}", e.message()),
                }
                crate::workflow_runs::turn_ended(
                    self,
                    item_id,
                    status,
                    answer.as_deref(),
                    error.clone(),
                );
                if let Some(t) = &task {
                    crate::routines::turn_ended(
                        self,
                        item_id,
                        status,
                        error.clone(),
                        answer.as_deref(),
                    );
                    crate::tasks::turn_ended(
                        self,
                        t,
                        &turn_id,
                        status,
                        error.as_deref(),
                        &kind,
                        answer.as_deref(),
                    );
                    crate::turn_state::emit(self);
                    return;
                }
                crate::routines::turn_ended(self, item_id, status, error, answer.as_deref());
                if status != "interrupted" {
                    self.turn_completed(&agent_id, &turn_id, status);
                }
                self.event(json!({"type": "conversation", "snapshot": self.snapshot(&agent_id)}));
                self.event(json!({"type": "queue-changed", "snapshot": self.queue(&agent_id)}));
                self.event(json!({"type": "agents-changed", "agents": self.agents()}));
                crate::turn_state::emit(self);
            }
        }
    }

    pub fn turn_completed(&self, agent_id: &str, turn_id: &str, status: &str) {
        let thread_id = format!("thread-{agent_id}");
        self.event(json!({"type": "turn-completed", "agentId": agent_id, "threadId": thread_id, "turnId": turn_id, "status": status, "origin": "user"}));
        crate::desktop_notifications::agent_finished(self, agent_id, &thread_id, turn_id, status);
    }

    // ---- channels -------------------------------------------------------------

    /// Returns `None` when the channel is not one of OpenRust's agent channels.
    pub fn handle(&self, channel: &str, p: &Value) -> Option<Result<Value, String>> {
        Some(match channel {
            "agent:list" => Ok(self.agents()),
            "agent:create" => self.create(p),
            "agent:update" => self.update(p),
            "agent:delete" => self.delete(p.as_str().unwrap_or("")),
            "agent:read-conversation" => {
                let id = p.as_str().unwrap_or("");
                let mut s = self.snapshot(id);
                s["readState"] = crate::conversation_reads::read_state(self, id);
                Ok(s)
            }
            "agent:read-conversation-page" => {
                let id = p["agentId"].as_str().unwrap_or("");
                let mut s = self.snapshot(id);
                let msgs = s["messages"].as_array().cloned().unwrap_or_default();
                let end = match p["anchor"]["type"].as_str() {
                    Some("before") => {
                        let cursor = p["anchor"]["cursor"].as_str().unwrap_or("");
                        msgs.iter()
                            .position(|m| m["id"] == cursor)
                            .unwrap_or(msgs.len())
                    }
                    _ => msgs.len(),
                };
                let limit = p["limit"].as_u64().unwrap_or(50).min(100) as usize;
                let start = end.saturating_sub(limit);
                let page: Vec<Value> = msgs[start..end].to_vec();
                s["pageInfo"] = json!({"hasOlder": start > 0, "olderCursor": if start > 0 { page.first().map(|m| m["id"].clone()).unwrap_or(Value::Null) } else { Value::Null }});
                s["messages"] = Value::Array(page);
                s["references"] = json!({});
                s["readState"] = crate::conversation_reads::read_state(self, id);
                Ok(s)
            }
            "agent:send-message" => self.send(p),
            "agent:list-queue" => Ok(self.queue(p.as_str().unwrap_or(""))),
            "agent:list-active-queues" => {
                let ids: Vec<&str> = p
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                let queues: Vec<Value> = ids
                    .iter()
                    .filter(|id| self.store.agent(id).is_some())
                    .map(|id| self.queue(id))
                    .collect();
                Ok(json!({"queues": queues, "omitted": []}))
            }
            "agent:cancel-queued-message" => {
                let owner = p["agentId"].as_str().unwrap_or("");
                // A task's delivery runs in the task's lane.
                let lane = p["deliveryId"]
                    .as_str()
                    .and_then(|d| crate::tasks::lane_of_delivery(&self.store, d))
                    .filter(|l| crate::tasks::owner(&self.store, l) == owner)
                    .unwrap_or_else(|| owner.to_string());
                let agent = lane.as_str();
                if let Some(id) = p["deliveryId"]
                    .as_str()
                    .and_then(|d| d.strip_prefix('q'))
                    .and_then(|d| d.parse::<i64>().ok())
                {
                    let running = self.rt.live(agent).is_some_and(|l| l.item_id == id);
                    if !running {
                        if let Err(e) = crate::queue_controls::assert_not_editing(
                            self,
                            agent,
                            p["deliveryId"].as_str().unwrap_or(""),
                        ) {
                            return Some(Err(e));
                        }
                    }
                    if running {
                        self.rt.cancel(agent)
                    } else {
                        self.store.cancel_item(id);
                        crate::routines::delivery_cancelled(self, id);
                        crate::workflow_runs::delivery_cancelled(self, id);
                        crate::messaging::delivery_cancelled(&self.store, id);
                    }
                }
                self.queue_changed(agent);
                Ok(Value::Null)
            }
            "agent:interrupt" => {
                let agent = p["agentId"].as_str().unwrap_or("");
                // The turn may be one of the agent's tasks.
                match self.rt.lane_of_turn(p["turnId"].as_str().unwrap_or("")) {
                    Some(lane)
                        if crate::tasks::owner(&self.store, &lane) == agent && lane != agent =>
                    {
                        self.rt.cancel(&lane);
                        return Some(Ok(Value::Null));
                    }
                    _ => {}
                }
                self.rt.cancel(agent);
                self.turn_completed(agent, p["turnId"].as_str().unwrap_or(""), "interrupted");
                Ok(Value::Null)
            }
            "agent:clear-context" => {
                let id = p.as_str().unwrap_or("");
                self.store.set_session(id, None);
                self.store.add_message(id, "system", "", CONTEXT_RESET);
                self.event(json!({"type": "conversation", "snapshot": self.snapshot(id)}));
                Ok(Value::Null)
            }
            "agent:delete-history" => {
                let id = p.as_str().unwrap_or("");
                self.store.clear_messages(id);
                self.store.set_session(id, None);
                self.event(json!({"type": "conversation", "snapshot": self.snapshot(id)}));
                Ok(Value::Null)
            }
            _ => return None,
        })
    }

    pub fn create(&self, p: &Value) -> Result<Value, String> {
        let agent = Self::new_agent(p, crate::paths::agent_workspace)?;
        crate::agent_duplicate::require_room(&self.store)?;
        let admission = crate::provider_use::acquire(&self.store, &agent.provider)?;
        std::fs::create_dir_all(&agent.workspace).map_err(|e| e.to_string())?;
        self.store.insert_agent(&agent).map_err(|e| e.to_string())?;
        drop(admission);
        crate::providers::write_instruction_files(&agent);
        let summary = self.summary(&agent);
        self.event(json!({"type": "agents-changed", "agents": self.agents()}));
        if let Some(first) = p["initialMessage"]
            .as_str()
            .filter(|t| !t.trim().is_empty())
        {
            self.rt.send(&agent.id, first.trim());
        }
        Ok(summary)
    }

    pub(crate) fn new_agent(
        p: &Value,
        workspace: impl FnOnce(&str) -> std::path::PathBuf,
    ) -> Result<Agent, String> {
        let name = p["name"].as_str().unwrap_or("").trim();
        if name.is_empty() {
            return Err("Informe o nome do agente.".into());
        }
        let id = new_id();
        let provider = p["provider"].as_str().unwrap_or("claude").to_string();
        let mut m = Map::new();
        for key in [
            "title",
            "description",
            "avatarSeed",
            "avatarHue",
            "avatarColor",
            "reasoningEffort",
        ] {
            if let Some(v) = p.get(key) {
                if !v.is_null() {
                    m.insert(key.into(), v.clone());
                }
            }
        }
        m.entry("title").or_insert(json!(""));
        let description = p["description"].as_str().unwrap_or("").trim().to_string();
        Ok(Agent {
            name: name.to_string(),
            provider,
            model: p["model"].as_str().unwrap_or("").to_string(),
            instructions: description,
            workspace: workspace(&id).to_string_lossy().into_owned(),
            id,
            created_at: now_ms(),
            meta: Value::Object(m).to_string(),
            ..Default::default()
        })
    }

    fn update(&self, p: &Value) -> Result<Value, String> {
        self.update_agent(p, false)
    }

    /// `#applyAgentUpdate`; `returning` when the agent goes back to its model after a usage limit.
    pub(crate) fn update_agent(&self, p: &Value, returning: bool) -> Result<Value, String> {
        let id = p["agentId"].as_str().unwrap_or("");
        let mut a = self.store.agent(id).ok_or("Agente não encontrado.")?;
        let previous_provider = a.provider.clone();
        let previous_account = crate::provider_admin::explicit_account(&a);
        if p.get("providerAccountId")
            .is_some_and(|value| !value.is_null() && !value.is_string())
        {
            return Err("Invalid provider account.".into());
        }
        let mut p = p.clone();
        let switch_note = crate::usage_limits::update_fields(&a, &mut p, returning);
        let p = &p;
        let mut m = meta(&a);
        if let Some(n) = p["name"].as_str() {
            a.name = n.trim().to_string();
        }
        if let Some(pr) = p["provider"].as_str() {
            if pr != a.provider {
                a.session_id = None;
            }
            a.provider = pr.to_string();
        }
        if let Some(md) = p["model"].as_str() {
            a.model = md.to_string();
        }
        if let Some(d) = p["description"].as_str() {
            a.instructions = d.to_string();
        }
        if let Some(obj) = p.as_object() {
            for (k, v) in obj {
                if matches!(k.as_str(), "agentId" | "name" | "provider" | "model") {
                    continue;
                }
                if v.is_null() {
                    m.remove(k);
                } else {
                    m.insert(k.clone(), v.clone());
                }
            }
        }
        let provider_changed = a.provider != previous_provider;
        if provider_changed && p.get("providerAccountId").is_none() {
            m.remove("providerAccountId");
        }
        a.meta = Value::Object(m).to_string();
        let next_account = crate::provider_admin::explicit_account(&a);
        let account_changed =
            previous_account != next_account || (provider_changed && next_account.is_some());
        if account_changed {
            let activity = self.store.provider_activity();
            if activity.contains_key(&previous_provider) || activity.contains_key(&a.provider) {
                return Err("Wait for active work before changing the provider account.".into());
            }
            let mut db = self.store.db();
            let tx = db
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(|error| error.to_string())?;
            let in_flight = tx
                .query_row(
                    "SELECT EXISTS (
                    SELECT 1 FROM queue
                    WHERE state = 'running' AND (
                        agent_id = ?1
                        OR agent_id IN (SELECT id FROM agent_tasks WHERE agent_id = ?1)
                        OR agent_id IN (SELECT id FROM channel_threads WHERE agent_id = ?1)
                    )
                 )",
                    [&a.id],
                    |row| row.get::<_, bool>(0),
                )
                .map_err(|error| error.to_string())?;
            if in_flight {
                return Err("Wait for active work before changing the provider account.".into());
            }
            if let Some(id) = &next_account {
                crate::provider_admin::validate_account_assignment(&tx, &a.provider, id)?;
            }
            a.session_id = None;
            crate::store::Store::update_agent_in(&tx, &a).map_err(|error| error.to_string())?;
            tx.execute(
                "UPDATE agent_tasks SET session_id = NULL WHERE agent_id = ?1",
                [&a.id],
            )
            .map_err(|error| error.to_string())?;
            tx.execute(
                "UPDATE channel_threads SET session_id = NULL, provider = NULL WHERE agent_id = ?1",
                [&a.id],
            )
            .map_err(|error| error.to_string())?;
            tx.commit().map_err(|error| error.to_string())?;
        } else {
            self.store
                .update_agent(&a)
                .map_err(|error| error.to_string())?;
        }
        if let Some((item, text)) = switch_note {
            self.store.add_message(&a.id, "event", item, &text);
            self.rt.changed();
        }
        crate::providers::write_instruction_files(&a);
        self.event(json!({"type": "agents-changed", "agents": self.agents()}));
        Ok(self.summary(&a))
    }

    fn delete(&self, id: &str) -> Result<Value, String> {
        self.rt.cancel(id);
        crate::tasks::delete_for_agent(self, id);
        self.store.delete_agent(id);
        crate::dashboard::refresh_event(self);
        #[cfg(windows)]
        self.terminals.forget(id);
        self.wait_snapshots
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(id);
        crate::sidebar_layout::remove_agent(self, id);
        crate::library_folders::remove_agent(self, id);
        crate::agent_duplicate::forget(id);
        crate::attention::forget_agent(self, id);
        self.event(json!({"type": "agents-changed", "agents": self.agents()}));
        Ok(Value::Null)
    }

    /// parseSendMessage.
    pub(crate) fn parse_send(&self, p: &Value) -> Result<SendInput, String> {
        if !p.is_object() {
            return Err("Invalid send message request.".into());
        }
        let draft_ids: Vec<String> = match p.get("attachmentDraftIds") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(list))
                if list.len() <= 10
                    && list
                        .iter()
                        .all(|i| i.as_str().is_some_and(|s| crate::js::len(s) <= 128)) =>
            {
                list.iter()
                    .filter_map(|i| i.as_str().map(String::from))
                    .collect()
            }
            Some(_) => return Err("Invalid attachment drafts.".into()),
        };
        let text = p["text"].as_str().ok_or("text is required.")?;
        if crate::js::len(text) > 100_000 {
            return Err("Message is too long.".into());
        }
        if crate::js::trim(text).is_empty() && draft_ids.is_empty() {
            return Err("A message or attachment is required.".into());
        }
        let optional_id = |key: &str, error: &str| -> Result<Option<String>, String> {
            match p.get(key) {
                None => Ok(None),
                Some(v) => v
                    .as_str()
                    .filter(|s| !s.is_empty() && crate::js::len(s) <= 128)
                    .map(|s| Some(s.to_string()))
                    .ok_or_else(|| error.to_string()),
            }
        };
        let client_message_id = optional_id("clientMessageId", "Invalid client message id.")?;
        let task_id = optional_id("taskId", "Invalid task id.")?;
        let agent_id = p["agentId"]
            .as_str()
            .filter(|s| !crate::js::trim(s).is_empty())
            .ok_or("agentId is required.")?;
        if crate::js::len(agent_id) > 128 {
            return Err("agentId is too long.".into());
        }
        Ok(SendInput {
            agent_id: agent_id.to_string(),
            text: text.to_string(),
            draft_ids,
            client_message_id,
            task_id,
        })
    }

    pub(crate) fn send(&self, p: &Value) -> Result<Value, String> {
        let input = self.parse_send(p)?;
        let id = input.agent_id.as_str();
        let text = input.text.trim();
        if self.store.agent(id).is_none() {
            return Err("Agente não encontrado.".into());
        }
        // A message to a task goes to the task's own lane (requireOpen).
        let lane = match &input.task_id {
            Some(task) => crate::tasks::require_open(&self.store, id, task)?.id,
            None => id.to_string(),
        };
        let reply = crate::message_marks::reply_target(p)?;
        let drafts = crate::attachments::take_drafts(&input.draft_ids)?;
        crate::attention::user_message(self, id);
        crate::usage_limits::retry(id);
        let qid = self.store.enqueue(&lane, "Você", "user", text);
        match crate::attachments::commit(&self.store, &lane, qid, &drafts) {
            Ok(committed) => {
                crate::attachments::rewrite_queue_text(&self.store, qid, &drafts, &committed)
            }
            Err(e) => {
                self.store.cancel_item(qid);
                return Err(e);
            }
        }
        if let Some(reply) = &reply {
            crate::message_marks::set_queue_reply(&self.store, qid, reply);
        }
        let position = self
            .store
            .queue(&lane)
            .iter()
            .position(|q| q.id == qid)
            .map(|i| i + 1);
        self.queue_changed(&lane);
        self.rt.notify();
        Ok(json!({
            "messageId": format!("q{qid}"),
            "deliveries": [{"id": format!("q{qid}"), "recipientAgentId": id, "status": "queued", "position": position}],
        }))
    }

    /// queue-changed for a chat; the task list for a task (whose queue is part of the task).
    pub(crate) fn queue_changed(&self, lane: &str) {
        match crate::tasks::task(&self.store, lane) {
            Some(t) => crate::tasks::changed(self, &t.agent_id),
            None => self.event(json!({"type": "queue-changed", "snapshot": self.queue(lane)})),
        }
    }
}

/// SendMessageInput.
pub(crate) struct SendInput {
    pub agent_id: String,
    pub text: String,
    pub draft_ids: Vec<String>,
    pub client_message_id: Option<String>,
    pub task_id: Option<String>,
}

/// The chat's thread id, as the agent summary gives it (the provider session when there is one).
pub(crate) fn public_thread(a: &Agent) -> String {
    a.session_id
        .as_deref()
        .and_then(ident)
        .unwrap_or_else(|| format!("thread-{}", a.id))
}

pub(crate) fn valid_seed(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == ':' || c == '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_formats_utc() {
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso(1_765_065_600_123), "2025-12-07T00:00:00.123Z");
        assert_eq!(iso(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn model_ids_are_valid_for_the_renderer() {
        let mut a = Agent::default();
        assert_eq!(model_id(&a), "default");
        a.model = "claude-haiku-5-5".into();
        assert_eq!(model_id(&a), "claude-haiku-5-5");
        a.model = "bad model".into();
        assert_eq!(model_id(&a), "default");
    }
}
