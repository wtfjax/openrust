//! The local MCP Dashboard tool. Cards are shared by the desktop and agents.

use crate::dashboard::{
    self, Action, Body, CAPTION_LIMIT, CARD_LIMIT, CHART_LIMIT, Card, Draft, GRID_LIMIT,
    NUMBER_LIMIT, Patch, REQUEST_LIMIT, Snapshot, TEXT_LIMIT, TITLE_LIMIT,
};
use crate::dashboard_refresh::{self, RefreshPlan};
use crate::store::Store;
use serde_json::{Value, json};

const ACTIONS: &[&str] = &["list", "add", "update", "move", "resize", "remove"];
const TEXT_ARGS: &[(&str, usize)] = &[
    ("title", TITLE_LIMIT),
    ("chart", CHART_LIMIT),
    ("number", NUMBER_LIMIT),
    ("caption", CAPTION_LIMIT),
    ("text", TEXT_LIMIT),
    ("request", REQUEST_LIMIT),
];

pub fn definition() -> Value {
    let mut schema = json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["action"],
        "properties": {
            "action": {"type": "string", "enum": ACTIONS},
            "cardId": {"type": "string", "minLength": 1, "maxLength": 128},
            "before": {"type": ["string", "null"], "minLength": 1, "maxLength": 128},
            "cols": {"type": "integer", "minimum": 1, "maximum": GRID_LIMIT},
            "rows": {"type": "integer", "minimum": 1, "maximum": GRID_LIMIT},
            "refresh": {
                "anyOf": [
                    {"type": "null"},
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["command", "everySeconds"],
                        "properties": {
                            "command": {"type": "string", "minLength": 1, "maxLength": dashboard_refresh::COMMAND_LIMIT},
                            "everySeconds": {"type": "integer", "minimum": dashboard_refresh::MIN_SECONDS, "maximum": dashboard_refresh::MAX_SECONDS}
                        }
                    }
                ]
            }
        }
    });
    for &(key, limit) in TEXT_ARGS {
        schema["properties"][key] = json!({"type": "string", "maxLength": limit});
    }
    json!({
        "name": "dashboard",
        "description": "List cards on the local Dashboard, or add, update, move, resize or remove a card. Use cardId to read one card in full. For a new card give a title and one of chart (chart block lines), number (optional caption) or text. Refresh runs the command periodically in the card maker's workspace, with full access and automatic approvals. Pass refresh: null to stop your card's command.",
        "inputSchema": schema
    })
}

struct Args {
    id: Option<String>,
    before: Option<String>,
    cols: Option<u8>,
    rows: Option<u8>,
    refresh: Option<Option<RefreshPlan>>,
}

impl Args {
    fn parse(value: &Value) -> Result<Self, String> {
        const KEYS: &[&str] = &[
            "action", "cardId", "before", "cols", "rows", "title", "chart", "number", "caption",
            "text", "request", "refresh",
        ];
        let input = dashboard::exact(value, KEYS, "Dashboard tool arguments")?;
        for &(key, limit) in TEXT_ARGS {
            if input.get(key).is_some_and(|field| {
                field
                    .as_str()
                    .is_none_or(|text| crate::js::len(text) > limit)
            }) {
                return Err(format!("Invalid Dashboard {key}."));
            }
        }
        let id = input
            .get("cardId")
            .map(|value| dashboard::identifier(value, "dashboard card"))
            .transpose()?;
        let before = input
            .get("before")
            .filter(|value| !value.is_null())
            .map(|value| dashboard::identifier(value, "dashboard card"))
            .transpose()?;
        let dimension = |key, label| {
            input
                .get(key)
                .map(|value| dashboard::grid(value, label))
                .transpose()
        };
        Ok(Self {
            id,
            before,
            cols: dimension("cols", "dashboard card width")?,
            rows: dimension("rows", "dashboard card height")?,
            refresh: input
                .get("refresh")
                .map(|value| {
                    if value.is_null() {
                        Ok(None)
                    } else {
                        RefreshPlan::parse(value).map(Some)
                    }
                })
                .transpose()?,
        })
    }
}

fn body(args: &Value) -> Result<Option<Body>, String> {
    let Some(object) = args.as_object() else {
        return Ok(None);
    };
    if object.contains_key("caption") && !object.contains_key("number") {
        return Err("Give caption only with number.".into());
    }
    let fields = ["chart", "number", "text"];
    let mut supplied = fields
        .into_iter()
        .filter_map(|key| args[key].as_str().map(|text| (key, text)));
    let first = supplied.next();
    if supplied.next().is_some() {
        return Err("Give exactly one of chart, number or text.".into());
    }
    Ok(first.map(|(key, value)| match key {
        "chart" => Body::Chart {
            source: crate::dashboard_chart::source(value).into(),
        },
        "number" => Body::Stat {
            value: value.into(),
            caption: args["caption"].as_str().map(str::to_owned),
        },
        _ => Body::Text { text: value.into() },
    }))
}

fn listed(card: &Card, agent: &str, full: bool) -> Value {
    let mut value = json!({
        "cardId": card.id,
        "title": card.title,
        "cols": card.cols,
        "rows": card.rows,
        "madeByYou": card.agent_id == agent,
        "updatedAt": card.updated_at,
    });
    if let Some(request) = &card.request {
        value["request"] = json!(request);
    }
    if let Some(refresh) = &card.refresh {
        value["refresh"] = refresh.tool_view(card.agent_id == agent);
    }
    match &card.body {
        Body::Chart { source } => {
            value["kind"] = json!("chart");
            value["chartType"] = json!(card.body.chart_type());
            if full {
                value["chart"] = json!(source);
            }
        }
        Body::Stat {
            value: number,
            caption,
        } => {
            value["kind"] = json!("stat");
            value["number"] = json!(number);
            if let Some(caption) = caption {
                value["caption"] = json!(caption);
            }
        }
        Body::Text { text } => {
            value["kind"] = json!("text");
            value["text"] = json!(text);
        }
    }
    value
}

fn position(snapshot: &Snapshot, id: &str) -> Result<Value, String> {
    Ok(json!({"cardId": id, "position": snapshot.index(id)? + 1}))
}

fn size(snapshot: &Snapshot, id: &str) -> Result<Value, String> {
    let card = &snapshot.cards[snapshot.index(id)?];
    Ok(json!({"cardId": id, "cols": card.cols, "rows": card.rows}))
}

fn run(store: &Store, agent: &str, input: &Value) -> Result<Value, String> {
    let args = Args::parse(input)?;
    let action = input["action"]
        .as_str()
        .filter(|action| ACTIONS.contains(action))
        .ok_or("Invalid Dashboard action.")?;
    let optional = |key: &str| input[key].as_str().map(str::to_owned);
    if action == "list" {
        let snapshot = dashboard::snapshot(store)?;
        return if let Some(id) = args.id {
            let card = &snapshot.cards[snapshot.index(&id)?];
            Ok(json!({"card": listed(card, agent, true)}))
        } else {
            let cards: Vec<_> = snapshot
                .cards
                .iter()
                .map(|card| listed(card, agent, false))
                .collect();
            Ok(json!({"cards": cards, "cardLimit": CARD_LIMIT}))
        };
    }
    let id = if action == "add" {
        crate::store::new_id()
    } else {
        args.id.ok_or_else(|| format!("{action} needs cardId."))?
    };
    if action == "add" && matches!(&args.refresh, Some(None)) {
        return Err("add takes refresh only as an object.".into());
    }
    let first_run = matches!(action, "add" | "update") && matches!(&args.refresh, Some(Some(_)));
    let snapshot = dashboard::mutate(store, |db, snapshot| {
        let exists = db
            .prepare_cached("SELECT 1 FROM agents WHERE id=?1")
            .and_then(|mut query| query.exists([agent]))
            .map_err(|error| error.to_string())?;
        if !exists {
            return Err("The agent does not exist.".into());
        }
        if first_run && dashboard_refresh::authorized_workspace_in(db, agent).is_none() {
            return Err("Dashboard commands need Full access and automatic approvals for the agent that owns the card.".into());
        }
        let changed = match action {
            "add" => {
                snapshot.add(
                    id.clone(),
                    agent,
                    Draft {
                        title: optional("title").ok_or("add needs title.")?,
                        body: body(input)?.ok_or("add needs one of chart, number or text.")?,
                        cols: args.cols,
                        rows: args.rows,
                        request: optional("request"),
                        before: args.before,
                        refresh: args.refresh.flatten(),
                    },
                )?;
                true
            }
            "update" => {
                if args.refresh.is_some() && snapshot.cards[snapshot.index(&id)?].agent_id != agent
                {
                    return Err("Only the agent that made this card can change its refresh.".into());
                }
                let patch = Patch {
                    title: optional("title"),
                    body: body(input)?,
                    request: optional("request"),
                    refresh: args.refresh,
                };
                if patch.title.is_none()
                    && patch.body.is_none()
                    && patch.request.is_none()
                    && patch.refresh.is_none()
                {
                    return Err(
                        "update needs title, request, refresh, or one of chart, number or text."
                            .into(),
                    );
                }
                snapshot.update(&id, patch)?;
                true
            }
            "move" => snapshot.apply(Action::Move {
                id: id.clone(),
                before: args.before,
            })?,
            "resize" => {
                let (Some(cols), Some(rows)) = (args.cols, args.rows) else {
                    return Err("resize needs cols and rows.".into());
                };
                snapshot.apply(Action::Resize {
                    id: id.clone(),
                    cols,
                    rows,
                })?
            }
            _ => snapshot.apply(Action::Remove { id: id.clone() })?,
        };
        Ok(changed)
    })?;
    match action {
        "move" => position(&snapshot, &id),
        "remove" => Ok(json!({"cardId": id, "removed": true})),
        _ => {
            let mut response = size(&snapshot, &id)?;
            if first_run && let Some(refresh) = &snapshot.cards[snapshot.index(&id)?].refresh {
                dashboard_refresh::first_result(store, &id, &refresh.generation, &mut response);
            }
            Ok(response)
        }
    }
}

pub fn call(store: &Store, agent: &str, input: &Value) -> (String, bool) {
    match run(store, agent, input) {
        Ok(output) => (output.to_string(), false),
        Err(error) => (error, true),
    }
}
