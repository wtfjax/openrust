//! The local Dashboard snapshot shared by desktop IPC and the agent MCP bridge.

use crate::dashboard_chart::chart_type;
use crate::dashboard_refresh::{Refresh, RefreshPlan};
use crate::ob::{LOCAL_SERVER, Ob};
use crate::store::Store;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

const KEY: &str = "dashboard-v1";
pub const CARD_LIMIT: usize = 60;
pub const TITLE_LIMIT: usize = 80;
pub const REQUEST_LIMIT: usize = 240;
pub const CHART_LIMIT: usize = 20_000;
pub const TEXT_LIMIT: usize = 2_000;
pub const NUMBER_LIMIT: usize = 40;
pub const CAPTION_LIMIT: usize = 120;
pub const GRID_LIMIT: u8 = 4;
const GONE: &str = "This Dashboard card no longer exists.";
const SIZE: &str = "The chart does not fit this Dashboard card size.";

#[derive(Default, Deserialize, Serialize)]
pub struct Snapshot {
    pub revision: u64,
    pub cards: Vec<Card>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    pub id: String,
    pub agent_id: String,
    pub title: String,
    pub body: Body,
    pub cols: u8,
    pub rows: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<Refresh>,
    pub updated_at: String,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Body {
    Chart {
        source: String,
    },
    Stat {
        value: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
    },
    Text {
        text: String,
    },
}

fn clean_text(value: String, limit: usize) -> Result<String, String> {
    let trimmed = crate::js::trim(&value);
    if trimmed.is_empty() || crate::js::len(trimmed) > limit {
        return Err("Invalid Dashboard card content.".into());
    }
    Ok(trimmed.into())
}

fn clean_optional(value: String) -> Option<String> {
    let trimmed = crate::js::trim(&value);
    (!trimmed.is_empty()).then(|| trimmed.into())
}

impl Body {
    pub fn clean(self) -> Result<Self, String> {
        Ok(match self {
            Self::Chart { source } => {
                let source = crate::js::trim(&source);
                if crate::js::len(source) > CHART_LIMIT || chart_type(source).is_none() {
                    return Err(
                        "Invalid Dashboard chart. Give a chart type and valid data rows.".into(),
                    );
                }
                Self::Chart {
                    source: source.into(),
                }
            }
            Self::Stat { value, caption } => Self::Stat {
                value: clean_text(value, NUMBER_LIMIT)?,
                caption: caption.and_then(clean_optional),
            },
            Self::Text { text } => Self::Text {
                text: clean_text(text, TEXT_LIMIT)?,
            },
        })
    }

    pub fn chart_type(&self) -> Option<&'static str> {
        match self {
            Self::Chart { source } => chart_type(source),
            _ => None,
        }
    }

    fn grid_fits(kind: Option<&str>, cols: u8, rows: u8) -> bool {
        (1..=GRID_LIMIT).contains(&cols)
            && (1..=GRID_LIMIT).contains(&rows)
            && match kind {
                Some("pie" | "funnel") => cols >= 2 && rows >= 2,
                Some("radar") => cols >= 2 && rows >= 3,
                Some("heatmap") => rows >= 3 || (cols == 1 && rows >= 2),
                Some("gantt") => cols >= 2 && rows >= 4,
                Some(_) => rows >= 2,
                None => true,
            }
    }

    pub fn nearest(kind: Option<&str>, cols: u8, rows: u8) -> Result<(u8, u8), String> {
        for width in cols..=GRID_LIMIT {
            for height in rows..=GRID_LIMIT {
                if Self::grid_fits(kind, width, height) {
                    return Ok((width, height));
                }
            }
        }
        Err(SIZE.into())
    }

    fn default_size(&self, kind: Option<&str>) -> Result<(u8, u8), String> {
        match self {
            Self::Stat { .. } => Ok((1, 1)),
            Self::Text { .. } => Ok((2, 1)),
            Self::Chart { .. } => Self::nearest(kind, 2, 2),
        }
    }
}

pub enum Action {
    Move { id: String, before: Option<String> },
    Resize { id: String, cols: u8, rows: u8 },
    Remove { id: String },
}

pub struct Draft {
    pub title: String,
    pub body: Body,
    pub cols: Option<u8>,
    pub rows: Option<u8>,
    pub request: Option<String>,
    pub before: Option<String>,
    pub refresh: Option<RefreshPlan>,
}

pub struct Patch {
    pub title: Option<String>,
    pub body: Option<Body>,
    pub request: Option<String>,
    pub refresh: Option<Option<RefreshPlan>>,
}

pub fn exact<'a>(
    value: &'a Value,
    keys: &[&str],
    label: &str,
) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .filter(|object| object.keys().all(|key| keys.contains(&key.as_str())))
        .ok_or_else(|| format!("Invalid {label}."))
}

pub fn identifier(value: &Value, label: &str) -> Result<String, String> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && crate::js::len(s) <= 128)
        .map(str::to_owned)
        .ok_or_else(|| format!("Invalid {label}."))
}

pub fn grid(value: &Value, label: &str) -> Result<u8, String> {
    value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && (1.0..=f64::from(GRID_LIMIT)).contains(n))
        .map(|n| n as u8)
        .ok_or_else(|| format!("Invalid {label}."))
}

fn parse(value: &Value) -> Result<Action, String> {
    const LABEL: &str = "dashboard action";
    let keys: &[&str] = match value["type"].as_str() {
        Some("move") => &["type", "cardId", "beforeCardId"],
        Some("resize") => &["type", "cardId", "cols", "rows"],
        Some("remove") => &["type", "cardId"],
        _ => return Err(format!("Invalid {LABEL}.")),
    };
    let input = exact(value, keys, LABEL)?;
    let id = identifier(&value["cardId"], "dashboard card")?;
    Ok(match value["type"].as_str() {
        Some("move") => {
            let before = match input.get("beforeCardId") {
                Some(Value::Null) => None,
                Some(before) => Some(identifier(before, "dashboard card")?),
                None => return Err("Invalid dashboard card.".into()),
            };
            Action::Move { id, before }
        }
        Some("resize") => Action::Resize {
            id,
            cols: grid(&value["cols"], "dashboard card width")?,
            rows: grid(&value["rows"], "dashboard card height")?,
        },
        _ => Action::Remove { id },
    })
}

impl Snapshot {
    pub fn index(&self, id: &str) -> Result<usize, String> {
        self.cards
            .iter()
            .position(|card| card.id == id)
            .ok_or_else(|| GONE.into())
    }

    pub fn apply(&mut self, action: Action) -> Result<bool, String> {
        match action {
            Action::Move { id, before } => {
                let from = self.index(&id)?;
                let to = match before.as_deref().filter(|before| *before != id) {
                    Some(before) => self.index(before)?,
                    None => self.cards.len(),
                };
                let to = to - usize::from(from < to);
                if from == to {
                    return Ok(false);
                }
                let card = self.cards.remove(from);
                self.cards.insert(to, card);
            }
            Action::Resize { id, cols, rows } => {
                let index = self.index(&id)?;
                let card = &mut self.cards[index];
                if (card.cols, card.rows) == (cols, rows) {
                    return Ok(false);
                }
                if !Body::grid_fits(card.body.chart_type(), cols, rows) {
                    return Err(SIZE.into());
                }
                (card.cols, card.rows) = (cols, rows);
            }
            Action::Remove { id } => {
                let index = self.index(&id)?;
                self.cards.remove(index);
            }
        }
        Ok(true)
    }

    pub fn add(&mut self, id: String, agent_id: &str, draft: Draft) -> Result<(), String> {
        if self.cards.len() >= CARD_LIMIT {
            return Err(format!("The Dashboard holds up to {CARD_LIMIT} cards."));
        }
        if self.cards.iter().any(|card| card.id == id) {
            return Err("A Dashboard card already has that ID.".into());
        }
        let at = match draft.before {
            Some(before) => self.index(&before)?,
            None => self.cards.len(),
        };
        let body = draft.body.clean()?;
        let kind = body.chart_type();
        let (width, height) = body.default_size(kind)?;
        let cols = draft.cols.unwrap_or(width);
        let rows = draft.rows.unwrap_or(height);
        if !Body::grid_fits(kind, cols, rows) {
            return Err(SIZE.into());
        }
        self.cards.insert(
            at,
            Card {
                id,
                agent_id: agent_id.into(),
                title: clean_text(draft.title, TITLE_LIMIT)?,
                body,
                cols,
                rows,
                request: draft.request.and_then(clean_optional),
                refresh: draft.refresh.map(Refresh::new),
                updated_at: crate::ob::iso(crate::store::now_ms()),
            },
        );
        Ok(())
    }

    pub fn update(&mut self, id: &str, patch: Patch) -> Result<(), String> {
        let index = self.index(id)?;
        let card = &mut self.cards[index];
        if let Some(body) = patch.body {
            let body = body.clean()?;
            (card.cols, card.rows) = Body::nearest(body.chart_type(), card.cols, card.rows)?;
            card.body = body;
        }
        if let Some(title) = patch.title {
            card.title = clean_text(title, TITLE_LIMIT)?;
        }
        if let Some(request) = patch.request {
            card.request = clean_optional(request);
        }
        if let Some(refresh) = patch.refresh {
            card.refresh = refresh.map(Refresh::new);
        }
        card.updated_at = crate::ob::iso(crate::store::now_ms());
        Ok(())
    }

    fn prune(&mut self, db: &Connection) -> Result<bool, String> {
        let mut exists = db
            .prepare_cached("SELECT 1 FROM agents WHERE id=?1")
            .map_err(|error| error.to_string())?;
        let mut cards = Vec::with_capacity(self.cards.len());
        let previous = self.cards.len();
        for card in self.cards.drain(..) {
            if exists
                .exists([&card.agent_id])
                .map_err(|error| error.to_string())?
            {
                cards.push(card);
            }
        }
        self.cards = cards;
        Ok(previous != self.cards.len())
    }

    fn view(&self) -> Value {
        let mut snapshot = json!(self);
        if let Some(cards) = snapshot["cards"].as_array_mut() {
            for (view, card) in cards.iter_mut().zip(&self.cards) {
                if let Some(refresh) = &card.refresh {
                    view["refresh"] = refresh.view(false);
                }
            }
        }
        snapshot
    }
}

pub fn load(db: &Connection) -> Result<Snapshot, String> {
    let value: Option<String> = db
        .query_row("SELECT value FROM settings WHERE key=?1", [KEY], |r| {
            r.get(0)
        })
        .optional()
        .map_err(|error| error.to_string())?;
    value.map_or_else(
        || Ok(Snapshot::default()),
        |value| {
            serde_json::from_str(&value)
                .map_err(|error| format!("Invalid saved Dashboard: {error}"))
        },
    )
}

pub fn snapshot(store: &Store) -> Result<Snapshot, String> {
    let db = store.db();
    let mut snapshot = load(&db)?;
    if !snapshot.cards.is_empty() {
        snapshot.prune(&db)?;
    }
    Ok(snapshot)
}

pub fn mutate(
    store: &Store,
    change: impl FnOnce(&Connection, &mut Snapshot) -> Result<bool, String>,
) -> Result<Snapshot, String> {
    mutate_state(store, |db, snapshot| {
        Ok(if change(db, snapshot)? {
            Change::Visible
        } else {
            Change::None
        })
    })
}

pub enum Change {
    None,
    Internal,
    Visible,
}

pub fn mutate_state(
    store: &Store,
    change: impl FnOnce(&Connection, &mut Snapshot) -> Result<Change, String>,
) -> Result<Snapshot, String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    let mut snapshot = load(&tx)?;
    let pruned = snapshot.prune(&tx)?;
    let changed = change(&tx, &mut snapshot)?;
    if pruned || matches!(changed, Change::Visible) {
        save_changed(&tx, &mut snapshot)?;
    } else if matches!(changed, Change::Internal) {
        save(&tx, &snapshot)?;
    }
    tx.commit().map_err(|error| error.to_string())?;
    Ok(snapshot)
}

fn save_changed(db: &Connection, snapshot: &mut Snapshot) -> Result<(), String> {
    snapshot.revision += 1;
    save(db, snapshot)
}

fn save(db: &Connection, snapshot: &Snapshot) -> Result<(), String> {
    let value = serde_json::to_string(snapshot).map_err(|error| error.to_string())?;
    Store::set_setting_in(db, KEY, &value).map_err(|error| error.to_string())
}

pub fn remove_agent(db: &Connection, agent_id: &str) -> Result<(), String> {
    let mut snapshot = load(db)?;
    let previous = snapshot.cards.len();
    snapshot.cards.retain(|card| card.agent_id != agent_id);
    if snapshot.cards.len() != previous {
        save_changed(db, &mut snapshot)?;
    }
    Ok(())
}

fn handle_scoped(
    store: &Store,
    change: bool,
    payload: &Value,
    server: Option<&Value>,
) -> Result<Value, String> {
    let server = identifier(server.unwrap_or(&Value::Null), "server id")?;
    if !change {
        return if server == LOCAL_SERVER {
            snapshot(store).map(|snapshot| snapshot.view())
        } else {
            Ok(Value::Null)
        };
    }
    let action = parse(payload)?;
    if server != LOCAL_SERVER {
        return Err("The Dashboard is not supported by this connection.".into());
    }
    let snapshot = mutate(store, |_, snapshot| snapshot.apply(action))?;
    Ok(snapshot.view())
}

pub fn handle(
    ob: &Ob,
    channel: &str,
    payload: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    let change = match channel {
        "storage:get-dashboard" => false,
        "storage:change-dashboard" => true,
        _ => return None,
    };
    let result = handle_scoped(&ob.store, change, payload, server);
    if change && result.is_ok() {
        refresh_event(ob);
    }
    Some(result)
}

pub fn refresh_event(ob: &Ob) {
    let mut revision = ob
        .dashboard_revision
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Ok(snapshot) = snapshot(&ob.store) {
        if snapshot.revision > *revision {
            *revision = snapshot.revision;
            ob.event(json!({"type": "dashboard-changed", "cards": snapshot.cards.len()}));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(store: &Store) {
        store
            .insert_agent(&crate::store::Agent {
                id: "dashboard-test-agent".into(),
                name: "Dashboard test".into(),
                ..Default::default()
            })
            .unwrap();
    }

    #[test]
    fn dashboard_refresh_wire_view_keeps_the_command_private() {
        let store = Store::memory();
        agent(&store);
        let plan = RefreshPlan::parse(&json!({"command":"simulated","everySeconds":10})).unwrap();
        mutate(&store, |_, state| {
            state.add(
                "test-card".into(),
                "dashboard-test-agent",
                Draft {
                    title: "Test card".into(),
                    body: Body::Text {
                        text: "Old value".into(),
                    },
                    cols: None,
                    rows: None,
                    request: None,
                    before: None,
                    refresh: Some(plan),
                },
            )?;
            Ok(true)
        })
        .unwrap();
        let snapshot =
            handle_scoped(&store, false, &Value::Null, Some(&json!(LOCAL_SERVER))).unwrap();
        assert_eq!(snapshot["cards"][0]["refresh"], json!({"everySeconds":10}));
    }

    fn tool(store: &Store, args: Value) -> Value {
        let reply = crate::mcp::handle(
            store,
            "dashboard-test-agent",
            "tools/call",
            &json!({"name":"dashboard", "arguments":args}),
        )
        .unwrap();
        assert_eq!(reply["isError"], false, "{reply}");
        serde_json::from_str(reply["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    #[test]
    fn dashboard_mcp_and_ipc_share_cards_and_revisions() {
        let store = Store::memory();
        agent(&store);
        let server = json!(LOCAL_SERVER);
        let read = || handle_scoped(&store, false, &Value::Null, Some(&server)).unwrap();
        let change = |action| handle_scoped(&store, true, &action, Some(&server));
        assert_eq!(read(), json!({"revision":0,"cards":[]}));
        let first = tool(
            &store,
            json!({"action":"add","title":" Tasks ","number":"7","caption":" Pending "}),
        );
        let first = first["cardId"].as_str().unwrap();
        let second = tool(
            &store,
            json!({"action":"add","title":"Note","text":"Details","before":first}),
        );
        let second = second["cardId"].as_str().unwrap();
        assert_eq!(read()["cards"][0]["id"], second);
        assert_eq!(read()["cards"][1]["title"], "Tasks");
        assert_eq!(
            read()["cards"][1]["body"],
            json!({"kind":"stat","value":"7","caption":"Pending"})
        );
        assert_eq!(read()["revision"], 2);
        assert_eq!(
            tool(&store, json!({"action":"list","cardId":first}))["card"]["madeByYou"],
            true
        );
        let moved = change(json!({"type":"move","cardId":first,"beforeCardId":second})).unwrap();
        assert_eq!(moved["revision"], 3);
        assert_eq!(moved["cards"][0]["id"], first);
        assert_eq!(
            change(json!({"type":"move","cardId":first,"beforeCardId":second})).unwrap(),
            moved
        );
        assert!(change(json!({"type":"move","cardId":first})).is_err());
        assert!(
            change(json!({"type":"resize","cardId":first,"cols":2,"rows":2,"extra":true})).is_err()
        );
        assert!(change(json!({"type":"remove","cardId":"missing"})).is_err());
        let resized = change(json!({"type":"resize","cardId":first,"cols":2,"rows":1})).unwrap();
        assert_eq!(resized["revision"], 4);
        assert_eq!(
            resized["cards"][0]["updatedAt"],
            moved["cards"][0]["updatedAt"]
        );
        assert_eq!(
            change(json!({"type":"remove","cardId":second})).unwrap()["revision"],
            5
        );
        store.delete_agent("dashboard-test-agent");
        assert_eq!(read(), json!({"revision":6,"cards":[]}));
        assert_eq!(
            handle_scoped(&store, false, &Value::Null, Some(&json!("remote"))),
            Ok(Value::Null)
        );
        assert!(
            handle_scoped(
                &store,
                true,
                &json!({"type":"remove","cardId":first}),
                Some(&json!("remote"))
            )
            .is_err()
        );
        assert!(handle_scoped(&store, false, &Value::Null, None).is_err());
    }

    #[test]
    fn dashboard_charts_validate_and_expand_the_grid() {
        let store = Store::memory();
        agent(&store);
        let result = tool(&store, json!({"action":"add","title":"Work","number":"4"}));
        let id = result["cardId"].as_str().unwrap();
        let radix = [
            "type: radar",
            "label,work",
            "Monday,1",
            "Tuesday,2",
            "Wednesday,3",
        ]
        .join("\n");
        let result = tool(&store, json!({"action":"update","cardId":id,"chart":radix}));
        assert_eq!(result, json!({"cardId":id,"cols":2,"rows":3}));
        let listing = tool(&store, json!({"action":"list"}));
        assert_eq!(listing["cards"][0]["chartType"], "radar");
        assert!(listing["cards"][0].get("chart").is_none());
        assert_eq!(
            tool(&store, json!({"action":"list","cardId":id}))["card"]["chart"],
            radix
        );
        for invalid in [
            json!({"action":"resize","cardId":id,"cols":2,"rows":2}),
            json!({"action":"update","cardId":id,"chart":"type: bar\nitem,value\nA,invalid"}),
            json!({"action":"update","cardId":id,"chart":"type: radar\nitem,value\nA,1"}),
            json!({"action":"update","cardId":id,"number":"1","text":"duplicate"}),
            json!({"action":"update","cardId":id,"refresh":{"command":"exit","everySeconds":10}}),
        ] {
            assert!(crate::dashboard_tool::call(&store, "dashboard-test-agent", &invalid).1);
        }
        assert_eq!(snapshot(&store).unwrap().revision, 2);
        assert_eq!(
            tool(&store, json!({"action":"move","cardId":id}))["position"],
            1
        );
        assert_eq!(
            tool(
                &store,
                json!({"action":"resize","cardId":id,"cols":4,"rows":3})
            )["cols"],
            4
        );
        assert_eq!(
            tool(&store, json!({"action":"remove","cardId":id}))["removed"],
            true
        );
    }

    #[test]
    fn dashboard_persists_across_connections() {
        let path =
            std::env::temp_dir().join(format!("openrust-dashboard-{}.db", crate::store::new_id()));
        {
            let writer = Store::open(&path).unwrap();
            agent(&writer);
            let reader = Store::open(&path).unwrap();
            assert!(snapshot(&reader).unwrap().cards.is_empty());
            let prior = reader.data_version();
            tool(
                &writer,
                json!({"action":"add","title":"Saved","text":"Test"}),
            );
            assert_ne!(reader.data_version(), prior);
            assert_eq!(snapshot(&reader).unwrap().revision, 1);
        }
        let reopened = Store::open(&path).unwrap();
        let state = snapshot(&reopened).unwrap();
        assert_eq!(state.revision, 1);
        assert_eq!(state.cards[0].title, "Saved");
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }
}
