//! The sidebar's folders and agent order (`agent:get-sidebar-layout`, `agent:mutate-sidebar-layout`):
//! a port of OpenBot's sidebar-layout-store.ts, the folder helpers of ipc-sidebar-layout.ts and the
//! action parsers of agent-inputs.ts (`parseSidebarFolderAction`, `parseSidebarLayoutAction`).
//!
//! The layout lives in the settings table as OpenBot's version-2 file body. OpenRust has no team
//! channels yet, so the chats the sidebar orders are the agents.

use crate::ob::Ob;
use crate::store::{Store, now_ms};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

pub const PEOPLE: &str = "people";
pub const UNASSIGNED: &str = "unassigned";
/// SIDEBAR_FOLDER_LEVELS, INPUT_LIMITS.sidebarSections, sidebarSectionName, identifier.
const FOLDER_LEVELS: usize = 3;
const SECTION_LIMIT: usize = 100;
const NAME_LIMIT: usize = 40;
const IDENTIFIER_LIMIT: usize = 128;
const KEY: &str = "sidebar-layout";

const SECTION_LIMIT_TEXT: &str = "A server can have up to 100 sidebar sections.";
const NAME_REQUIRED: &str = "Section name is required.";
const NAME_TOO_LONG: &str = "Section name is too long.";
const NAME_DUPLICATE: &str = "Section names must be unique.";
const TOO_DEEP: &str = "Folders can go only three levels deep.";
const MOVE_INVALID: &str = "This folder cannot move there.";
const UNKNOWN_SECTION: &str = "Unknown sidebar section.";
const UNKNOWN_AGENT: &str = "Unknown agent.";

/// The layout store's operation queue.
static OPERATIONS: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub id: String,
    pub name: String,
    pub parent: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub revision: i64,
    pub sections: Vec<Section>,
    pub order: Vec<String>,
    /// Agent → section, in the object's insertion order.
    pub assignments: Vec<(String, String)>,
    pub agent_order: Vec<String>,
}

impl Default for Layout {
    fn default() -> Self {
        Layout {
            revision: 0,
            sections: Vec::new(),
            order: vec![PEOPLE.into(), UNASSIGNED.into()],
            assignments: Vec::new(),
            agent_order: Vec::new(),
        }
    }
}

impl Layout {
    pub fn assigned(&self, agent: &str) -> Option<&str> {
        self.assignments
            .iter()
            .find(|(a, _)| a == agent)
            .map(|(_, s)| s.as_str())
    }

    fn assign(&mut self, agent: &str, section: Option<&str>) {
        match section {
            None => self.assignments.retain(|(a, _)| a != agent),
            Some(s) => match self.assignments.iter_mut().find(|(a, _)| a == agent) {
                Some(entry) => entry.1 = s.to_string(),
                None => self.assignments.push((agent.to_string(), s.to_string())),
            },
        }
    }

    pub fn to_json(&self) -> Value {
        let sections: Vec<Value> = self
            .sections
            .iter()
            .map(|s| match &s.parent {
                Some(p) => json!({ "id": s.id, "name": s.name, "parentId": p }),
                None => json!({ "id": s.id, "name": s.name }),
            })
            .collect();
        let assignments: Map<String, Value> = self
            .assignments
            .iter()
            .map(|(a, s)| (a.clone(), Value::String(s.clone())))
            .collect();
        json!({
            "revision": self.revision,
            "sections": sections,
            "order": self.order,
            "agentAssignments": assignments,
            "agentOrder": self.agent_order,
        })
    }
}

// ---- folder tree (ipc-sidebar-layout.ts) -------------------------------------------

fn parents_of(sections: &[Section], order: &[String]) -> HashMap<String, String> {
    let known: HashSet<&str> = sections.iter().map(|s| s.id.as_str()).collect();
    let rank: HashMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let mut ordered: Vec<&Section> = sections.iter().collect();
    ordered.sort_by_key(|s| rank.get(s.id.as_str()).copied().unwrap_or(usize::MAX));
    let mut parents: HashMap<String, String> = HashMap::new();
    for section in ordered {
        let Some(parent) = &section.parent else {
            continue;
        };
        if *parent == section.id || !known.contains(parent.as_str()) {
            continue;
        }
        let mut ancestor = Some(parent.clone());
        while let Some(a) = ancestor.as_ref().filter(|a| **a != section.id) {
            ancestor = parents.get(a).cloned();
        }
        if ancestor.is_none() {
            parents.insert(section.id.clone(), parent.clone());
        }
    }
    for id in tree_order(order, &parents) {
        let chain = ancestors(&parents, &id);
        if chain.len() >= FOLDER_LEVELS {
            let parent = chain[FOLDER_LEVELS - 2].clone();
            parents.insert(id, parent);
        }
    }
    parents
}

/// sidebarFolderParents.
fn folder_parents(layout: &Layout) -> HashMap<String, String> {
    parents_of(&layout.sections, &layout.order)
}

/// sidebarFolderAncestors.
fn ancestors(parents: &HashMap<String, String>, id: &str) -> Vec<String> {
    let mut chain: Vec<String> = Vec::new();
    let mut next = parents.get(id);
    while let Some(p) = next {
        if chain.contains(p) {
            break;
        }
        chain.insert(0, p.clone());
        next = parents.get(p);
    }
    chain
}

/// sidebarFolderHeight.
fn height(parents: &HashMap<String, String>, id: &str) -> usize {
    parents
        .iter()
        .filter(|(_, p)| *p == id)
        .map(|(child, _)| 1 + height(parents, child))
        .max()
        .unwrap_or(0)
}

/// sidebarFolderTreeOrder.
fn tree_order(order: &[String], parents: &HashMap<String, String>) -> Vec<String> {
    let present: HashSet<&str> = order.iter().map(String::as_str).collect();
    let mut children: HashMap<Option<&str>, Vec<&str>> = HashMap::new();
    for id in order {
        let key = parents
            .get(id)
            .map(String::as_str)
            .filter(|p| present.contains(p));
        children.entry(key).or_default().push(id);
    }
    fn visit<'a>(
        id: &'a str,
        children: &HashMap<Option<&'a str>, Vec<&'a str>>,
        out: &mut Vec<String>,
    ) {
        if out.iter().any(|x| x == id) {
            return;
        }
        out.push(id.to_string());
        for child in children.get(&Some(id)).cloned().unwrap_or_default() {
            visit(child, children, out);
        }
    }
    let mut out = Vec::new();
    for id in children.get(&None).cloned().unwrap_or_default() {
        visit(id, &children, &mut out);
    }
    for id in order {
        visit(id, &children, &mut out);
    }
    out
}

/// withFolderTree.
fn with_folder_tree(mut layout: Layout) -> Layout {
    let parents = folder_parents(&layout);
    for s in &mut layout.sections {
        s.parent = parents.get(&s.id).cloned();
    }
    layout.order = tree_order(&layout.order, &parents);
    layout
}

fn depth(layout: &Layout, id: &str) -> usize {
    ancestors(&folder_parents(layout), id).len()
}

// ---- actions -------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Create {
        name: String,
        agent: Option<String>,
        parent: Option<String>,
    },
    Rename {
        section: String,
        name: String,
    },
    Delete {
        section: String,
    },
    Move {
        section: String,
        up: bool,
        steps: Option<usize>,
    },
    Assign {
        agent: String,
        section: Option<String>,
    },
    MoveAgent {
        agent: String,
        section: Option<String>,
        before: Option<String>,
    },
    Nest {
        section: String,
        parent: Option<String>,
        before: Option<String>,
    },
}

/// requireString.
fn required(v: &Value, field: &str, max: usize) -> Result<String, String> {
    let s = v
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or_else(|| format!("{field} is required."))?;
    if crate::js::len(s) > max {
        return Err(format!("{field} is too long."));
    }
    Ok(s.to_string())
}

fn nullable(v: &Value, field: &str, invalid: &str) -> Result<Option<String>, String> {
    match v {
        Value::Null => Ok(None),
        Value::String(_) => required(v, field, IDENTIFIER_LIMIT).map(Some),
        _ => Err(invalid.to_string()),
    }
}

/// `value === null || isString(value)`, where a missing field is `undefined`.
fn null_or_string(v: &Value, field: &str) -> bool {
    v.get(field).is_some_and(|x| x.is_null() || x.is_string())
}

/// parseSidebarFolderAction (which takes parseSidebarLayoutAction's actions plus folders).
pub fn parse(v: &Value) -> Result<Action, String> {
    let kind = v
        .get("type")
        .and_then(Value::as_str)
        .filter(|_| v.is_object())
        .ok_or("Invalid sidebar layout action.")?;
    let id = |field: &str| required(&v[field], field, IDENTIFIER_LIMIT);
    Ok(match kind {
        "nest" => {
            let parent = &v["parentId"];
            let before = &v["beforeSectionId"];
            if !null_or_string(v, "parentId") {
                return Err("Invalid sidebar folder parent.".into());
            }
            if !null_or_string(v, "beforeSectionId") {
                return Err("Invalid sidebar folder order target.".into());
            }
            Action::Nest {
                section: id("sectionId")?,
                parent: nullable(parent, "parentId", "")?,
                before: nullable(before, "beforeSectionId", "")?,
            }
        }
        "create" => {
            let name = required(&v["name"], "name", NAME_LIMIT)?;
            let agent = if v.get("agentId").is_none() {
                None
            } else {
                Some(id("agentId")?)
            };
            let parent = if v.get("parentId").is_none() {
                None
            } else {
                Some(id("parentId")?)
            };
            Action::Create {
                name,
                agent,
                parent,
            }
        }
        "rename" => Action::Rename {
            section: id("sectionId")?,
            name: required(&v["name"], "name", NAME_LIMIT)?,
        },
        "delete" => Action::Delete {
            section: id("sectionId")?,
        },
        "move" => {
            let up = match v["direction"].as_str() {
                Some("up") => true,
                Some("down") => false,
                _ => return Err("Invalid section move direction.".into()),
            };
            let steps = match v.get("steps") {
                None => None,
                Some(s) => {
                    let n = s.as_f64().filter(|n| {
                        n.fract() == 0.0 && *n >= 1.0 && *n <= (SECTION_LIMIT + 2) as f64
                    });
                    Some(n.ok_or("Invalid section move distance.")? as usize)
                }
            };
            Action::Move {
                section: id("sectionId")?,
                up,
                steps,
            }
        }
        "assign" => {
            let section = &v["sectionId"];
            if !null_or_string(v, "sectionId") {
                return Err("Invalid section assignment.".into());
            }
            Action::Assign {
                agent: id("agentId")?,
                section: section.as_str().map(String::from),
            }
        }
        "move-agent" => {
            let section = &v["sectionId"];
            let before = &v["beforeAgentId"];
            if !null_or_string(v, "sectionId") {
                return Err("Invalid section assignment.".into());
            }
            if !null_or_string(v, "beforeAgentId") {
                return Err("Invalid agent order target.".into());
            }
            Action::MoveAgent {
                agent: id("agentId")?,
                section: section.as_str().map(String::from),
                before: nullable(before, "beforeAgentId", "")?,
            }
        }
        _ => return Err("Unknown sidebar layout action.".into()),
    })
}

fn section<'a>(layout: &'a Layout, id: &str) -> Result<&'a Section, String> {
    layout
        .sections
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| UNKNOWN_SECTION.to_string())
}

/// validSectionName.
fn valid_name(name: &str, existing: &[&Section]) -> Result<String, String> {
    let trimmed = crate::js::trim(name);
    if trimmed.is_empty() {
        return Err(NAME_REQUIRED.into());
    }
    if crate::js::len(trimmed) > NAME_LIMIT {
        return Err(NAME_TOO_LONG.into());
    }
    let lower = trimmed.to_lowercase();
    if existing.iter().any(|s| s.name.to_lowercase() == lower) {
        return Err(NAME_DUPLICATE.into());
    }
    Ok(trimmed.to_string())
}

/// normalizedAgentOrder.
fn normalized_order(order: &[String], agents: &[String]) -> Vec<String> {
    let known: HashSet<&str> = agents.iter().map(String::as_str).collect();
    let mut seen = HashSet::new();
    order
        .iter()
        .chain(agents)
        .filter(|a| known.contains(a.as_str()) && seen.insert(a.as_str()))
        .cloned()
        .collect()
}

/// applyFlatSidebarLayoutAction: `None` when nothing changes.
fn apply_flat(
    current: &Layout,
    action: &Action,
    agents: &[String],
) -> Result<Option<Layout>, String> {
    let has_agent = |a: &str| agents.iter().any(|x| x == a);
    let mut next = current.clone();
    next.revision = current.revision + 1;
    match action {
        Action::Create {
            name,
            agent,
            parent,
        } => {
            if current.sections.len() >= SECTION_LIMIT {
                return Err(SECTION_LIMIT_TEXT.into());
            }
            let name = valid_name(name, &current.sections.iter().collect::<Vec<_>>())?;
            if agent.as_deref().is_some_and(|a| !has_agent(a)) {
                return Err(UNKNOWN_AGENT.into());
            }
            if let Some(p) = parent {
                section(current, p)?;
                if depth(current, p) + 1 >= FOLDER_LEVELS {
                    return Err(TOO_DEEP.into());
                }
            }
            let id = uuid::Uuid::new_v4().to_string();
            next.sections.push(Section {
                id: id.clone(),
                name,
                parent: parent.clone(),
            });
            next.order.push(id.clone());
            if let Some(a) = agent {
                next.assign(a, Some(&id));
            }
        }
        Action::Rename { section: id, name } => {
            let found = section(current, id)?;
            let others: Vec<&Section> = current
                .sections
                .iter()
                .filter(|s| s.id != found.id)
                .collect();
            let name = valid_name(name, &others)?;
            if name == found.name {
                return Ok(None);
            }
            for s in &mut next.sections {
                if s.id == *id {
                    s.name = name.clone();
                }
            }
        }
        Action::Delete { section: id } => {
            section(current, id)?;
            let parent = folder_parents(current).get(id).cloned();
            next.sections.retain(|s| s.id != *id);
            for s in &mut next.sections {
                if s.parent.as_deref() == Some(id) {
                    s.parent = parent.clone();
                }
            }
            next.order.retain(|s| s != id);
            next.assignments = current
                .assignments
                .iter()
                .filter_map(|(a, s)| {
                    if s != id {
                        Some((a.clone(), s.clone()))
                    } else {
                        parent.clone().map(|p| (a.clone(), p))
                    }
                })
                .collect();
        }
        Action::Nest {
            section: id,
            parent,
            before,
        } => {
            if id == PEOPLE || id == UNASSIGNED {
                if parent.is_some() {
                    return Err(MOVE_INVALID.into());
                }
            } else {
                section(current, id)?;
            }
            let parents = folder_parents(current);
            if let Some(p) = parent {
                section(current, p)?;
                if p == id || ancestors(&parents, p).contains(id) {
                    return Err(MOVE_INVALID.into());
                }
            }
            let level = parent.as_ref().map_or(0, |p| depth(current, p) + 1);
            if level + height(&parents, id) >= FOLDER_LEVELS {
                return Err(TOO_DEEP.into());
            }
            if let Some(b) = before {
                if b == id || !current.order.contains(b) {
                    return Err("Unknown sidebar section order target.".into());
                }
                if parents.get(b) != parent.as_ref() {
                    return Err(MOVE_INVALID.into());
                }
            }
            let mut order: Vec<String> =
                current.order.iter().filter(|s| *s != id).cloned().collect();
            let at = match before {
                None => order.len(),
                Some(b) => order.iter().position(|s| s == b).unwrap_or(order.len()),
            };
            order.insert(at, id.clone());
            let mut nested = current.clone();
            for s in &mut nested.sections {
                if s.id == *id {
                    s.parent = parent.clone();
                }
            }
            nested.order = order;
            let nested = with_folder_tree(nested);
            if nested.order == current.order && parents.get(id) == parent.as_ref() {
                return Ok(None);
            }
            next = Layout {
                revision: current.revision + 1,
                ..nested
            };
        }
        Action::Move {
            section: id,
            up,
            steps,
        } => {
            let index = current
                .order
                .iter()
                .position(|s| s == id)
                .ok_or(UNKNOWN_SECTION)? as i64;
            let delta = steps.unwrap_or(1) as i64;
            let target = if *up { index - delta } else { index + delta };
            if target < 0 || target >= current.order.len() as i64 {
                return Ok(None);
            }
            let moved = next.order.remove(index as usize);
            next.order.insert(target as usize, moved);
        }
        Action::Assign {
            agent,
            section: target,
        } => {
            if !has_agent(agent) {
                return Err(UNKNOWN_AGENT.into());
            }
            if let Some(s) = target {
                section(current, s)?;
            }
            next.assign(agent, target.as_deref());
            if next.assigned(agent) == current.assigned(agent) {
                return Ok(None);
            }
        }
        Action::MoveAgent {
            agent,
            section: target,
            before,
        } => {
            if !has_agent(agent) {
                return Err(UNKNOWN_AGENT.into());
            }
            if let Some(s) = target {
                section(current, s)?;
            }
            if let Some(b) = before {
                if !has_agent(b) || b == agent {
                    return Err("Unknown agent order target.".into());
                }
                if current.assigned(b) != target.as_deref() {
                    return Err("Agent order target belongs to another section.".into());
                }
            }
            let mut order: Vec<String> = normalized_order(&current.agent_order, agents)
                .into_iter()
                .filter(|a| a != agent)
                .collect();
            let at = match before {
                Some(b) => order.iter().position(|a| a == b).unwrap_or(order.len()),
                None => order
                    .iter()
                    .enumerate()
                    .filter(|(_, a)| current.assigned(a) == target.as_deref())
                    .map(|(i, _)| i + 1)
                    .last()
                    .unwrap_or(order.len()),
            };
            order.insert(at, agent.clone());
            next.assign(agent, target.as_deref());
            if order == current.agent_order && next.assigned(agent) == current.assigned(agent) {
                return Ok(None);
            }
            next.agent_order = order;
        }
    }
    Ok(Some(next))
}

/// applySidebarLayoutAction.
pub fn apply(
    current: &Layout,
    action: &Action,
    agents: &[String],
) -> Result<Option<Layout>, String> {
    let Some(next) = apply_flat(current, action, agents)? else {
        return Ok(None);
    };
    let normalized = with_folder_tree(next);
    if matches!(action, Action::Move { .. }) && normalized.order == current.order {
        return Ok(None);
    }
    Ok(Some(normalized))
}

// ---- stored layout -------------------------------------------------------------------

fn is_uuid_v4(s: &str) -> bool {
    uuid::Uuid::parse_str(s).is_ok_and(|u| u.get_version_num() == 4 && s.len() == 36)
}

/// isStoredSidebarLayout / isLegacyStoredSidebarLayout, then snapshotFromStored.
fn from_stored(v: &Value) -> Option<Layout> {
    let o = v.as_object()?;
    let version = o.get("version")?.as_i64()?;
    let revision = o
        .get("revision")?
        .as_f64()
        .filter(|r| r.fract() == 0.0 && *r >= 0.0)? as i64;
    let raw_sections = o
        .get("sections")?
        .as_array()
        .filter(|s| s.len() <= SECTION_LIMIT)?;
    let mut sections = Vec::new();
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    for s in raw_sections {
        let id = s.get("id")?.as_str()?;
        let name = s.get("name")?.as_str()?;
        if !is_uuid_v4(id)
            || name != crate::js::trim(name)
            || name.is_empty()
            || crate::js::len(name) > NAME_LIMIT
        {
            return None;
        }
        if !ids.insert(id.to_string()) || !names.insert(name.to_lowercase()) {
            return None;
        }
        let parent = s.get("parentId").and_then(Value::as_str).map(String::from);
        sections.push(Section {
            id: id.into(),
            name: name.into(),
            parent,
        });
    }
    let order: Vec<String> = o
        .get("order")?
        .as_array()?
        .iter()
        .map(|x| x.as_str().map(String::from))
        .collect::<Option<_>>()?;
    let expected: HashSet<&str> = [PEOPLE, UNASSIGNED]
        .into_iter()
        .chain(ids.iter().map(String::as_str))
        .collect();
    let unique: HashSet<&str> = order.iter().map(String::as_str).collect();
    if order.len() != expected.len()
        || unique.len() != order.len()
        || !unique.iter().all(|x| expected.contains(x))
    {
        return None;
    }
    let mut assignments = Vec::new();
    for (agent, s) in o.get("agentAssignments")?.as_object()? {
        let s = s.as_str()?;
        if agent.is_empty() || crate::js::len(agent) > IDENTIFIER_LIMIT || !ids.contains(s) {
            return None;
        }
        assignments.push((agent.clone(), s.to_string()));
    }
    let agent_order = match version {
        1 => Vec::new(),
        2 => {
            let list: Vec<String> = o
                .get("agentOrder")?
                .as_array()?
                .iter()
                .map(|x| {
                    x.as_str()
                        .filter(|s| !s.is_empty() && crate::js::len(s) <= IDENTIFIER_LIMIT)
                        .map(String::from)
                })
                .collect::<Option<_>>()?;
            if list.iter().collect::<HashSet<_>>().len() != list.len() {
                return None;
            }
            list
        }
        _ => return None,
    };
    Some(with_folder_tree(Layout {
        revision,
        sections,
        order,
        assignments,
        agent_order,
    }))
}

/// The version-2 file body.
fn setting_body(layout: &Layout) -> String {
    let body: Map<String, Value> = std::iter::once(("version".to_string(), json!(2)))
        .chain(layout.to_json().as_object().cloned().unwrap_or_default())
        .collect();
    Value::Object(body).to_string()
}

fn save(ob: &Ob, layout: &Layout) {
    ob.store.set_setting(KEY, &setting_body(layout));
}

pub(crate) fn save_in(db: &rusqlite::Connection, layout: &Layout) -> rusqlite::Result<()> {
    Store::set_setting_in(db, KEY, &setting_body(layout))
}

pub(crate) fn transfer_layout(db: &rusqlite::Connection) -> Result<Layout, String> {
    match Store::setting_in(db, KEY).map_err(|error| error.to_string())? {
        None => Ok(Layout::default()),
        Some(stored) => serde_json::from_str::<Value>(&stored)
            .ok()
            .as_ref()
            .and_then(from_stored)
            .ok_or_else(|| "The existing sidebar layout could not be read.".into()),
    }
}

pub(crate) fn lock_operations() -> std::sync::MutexGuard<'static, ()> {
    OPERATIONS.lock().unwrap_or_else(|error| error.into_inner())
}

fn commit(ob: &Ob, next: &Layout) {
    save(ob, next);
    ob.event(json!({ "type": "sidebar-layout-changed", "layout": next.to_json() }));
}

/// The stored layout; a missing or damaged one starts over with the time as its revision.
pub fn load(ob: &Ob) -> Layout {
    let stored = ob
        .store
        .setting(KEY)
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    if let Some(layout) = stored.as_ref().and_then(from_stored) {
        return layout;
    }
    let layout = Layout {
        revision: now_ms(),
        ..Layout::default()
    };
    save(ob, &layout);
    layout
}

/// AgentService.sidebarChatIds: the agents (OpenRust has no team channels yet).
pub fn chat_ids(ob: &Ob) -> Vec<String> {
    ob.store.agents().into_iter().map(|a| a.id).collect()
}

/// SidebarLayoutStore.mutate.
pub fn mutate(ob: &Ob, action: &Action) -> Result<Value, String> {
    let _queue = OPERATIONS.lock().unwrap_or_else(|e| e.into_inner());
    let current = load(ob);
    match apply(&current, action, &chat_ids(ob))? {
        Some(next) => {
            commit(ob, &next);
            Ok(next.to_json())
        }
        None => Ok(current.to_json()),
    }
}

/// Holds the layout steady while the reviewed profile, assignment and receipt commit together.
pub(crate) fn with_profile_assignment<T>(
    ob: &Ob,
    agent: &str,
    section: Option<&str>,
    operation: impl FnOnce(Option<&Layout>) -> Result<T, String>,
) -> Result<(T, Value), String> {
    let _queue = OPERATIONS.lock().unwrap_or_else(|e| e.into_inner());
    let current = load(ob);
    let next = apply(
        &current,
        &Action::Assign {
            agent: agent.into(),
            section: section.map(String::from),
        },
        &[agent.into()],
    )?;
    let result = operation(next.as_ref())?;
    let layout = next.as_ref().unwrap_or(&current).to_json();
    if next.is_some() {
        ob.event(json!({ "type": "sidebar-layout-changed", "layout": layout }));
    }
    Ok((result, layout))
}

/// SidebarLayoutStore.removeAgent, when an agent is deleted.
pub fn remove_agent(ob: &Ob, agent: &str) {
    let _queue = OPERATIONS.lock().unwrap_or_else(|e| e.into_inner());
    let mut layout = load(ob);
    if layout.assigned(agent).is_none() && !layout.agent_order.iter().any(|a| a == agent) {
        return;
    }
    layout.revision += 1;
    layout.assign(agent, None);
    layout.agent_order.retain(|a| a != agent);
    commit(ob, &layout);
}

/// SidebarLayoutStore.placeDuplicateAfter: the copy goes right after its source, in its folder.
pub fn place_duplicate_after(ob: &Ob, source: &str, copy: &str) -> Result<Value, String> {
    let _queue = OPERATIONS.lock().unwrap_or_else(|e| e.into_inner());
    let current = load(ob);
    let mut agents = chat_ids(ob);
    if !agents.iter().any(|a| a == copy) {
        agents.push(copy.to_string());
    }
    if !agents.iter().any(|a| a == source) {
        return Err(UNKNOWN_AGENT.into());
    }
    let target = current.assigned(source).map(String::from);
    let order: Vec<String> = normalized_order(&current.agent_order, &agents)
        .into_iter()
        .filter(|a| a != copy)
        .collect();
    let index = order
        .iter()
        .position(|a| a == source)
        .ok_or("Unknown source agent order.")?;
    let before = order[index + 1..]
        .iter()
        .find(|a| current.assigned(a) == target.as_deref())
        .cloned();
    let action = Action::MoveAgent {
        agent: copy.to_string(),
        section: target,
        before,
    };
    match apply(&current, &action, &agents)? {
        Some(next) => {
            commit(ob, &next);
            Ok(next.to_json())
        }
        None => Ok(current.to_json()),
    }
}

/// SidebarLayoutStore.reconcileAgents, at start: drops agents that no longer exist.
pub fn reconcile(ob: &Ob) {
    let _queue = OPERATIONS.lock().unwrap_or_else(|e| e.into_inner());
    let current = load(ob);
    let agents: HashSet<String> = chat_ids(ob).into_iter().collect();
    let mut next = current.clone();
    next.assignments.retain(|(a, _)| agents.contains(a));
    next.agent_order.retain(|a| agents.contains(a));
    if next.assignments.len() == current.assignments.len()
        && next.agent_order == current.agent_order
    {
        return;
    }
    next.revision += 1;
    commit(ob, &next);
}

pub fn handle(ob: &Ob, channel: &str, p: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "agent:get-sidebar-layout" => Ok(load(ob).to_json()),
        "agent:mutate-sidebar-layout" => parse(p).and_then(|action| mutate(ob, &action)),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agents() -> Vec<String> {
        vec!["a".into(), "b".into(), "c".into()]
    }

    fn created(layout: &Layout, name: &str, parent: Option<&str>) -> (Layout, String) {
        let action = Action::Create {
            name: name.into(),
            agent: None,
            parent: parent.map(String::from),
        };
        let next = apply(layout, &action, &agents()).unwrap().unwrap();
        let id = next.sections.last().unwrap().id.clone();
        (next, id)
    }

    #[test]
    fn folders_nest_three_levels() {
        let (l, top) = created(&Layout::default(), "Top", None);
        let (l, mid) = created(&l, "Mid", Some(&top));
        let (l, low) = created(&l, "Low", Some(&mid));
        let deeper = Action::Create {
            name: "Deeper".into(),
            agent: None,
            parent: Some(low.clone()),
        };
        assert_eq!(apply(&l, &deeper, &agents()).unwrap_err(), TOO_DEEP);
        assert_eq!(
            l.order,
            vec![
                PEOPLE.to_string(),
                UNASSIGNED.into(),
                top.clone(),
                mid.clone(),
                low.clone()
            ]
        );
        let dup = Action::Create {
            name: "top".into(),
            agent: None,
            parent: None,
        };
        assert_eq!(apply(&l, &dup, &agents()).unwrap_err(), NAME_DUPLICATE);
        // Deleting the middle folder moves its child up to the top folder.
        let l2 = apply(
            &l,
            &Action::Delete {
                section: mid.clone(),
            },
            &agents(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            l2.sections
                .iter()
                .find(|s| s.id == low)
                .unwrap()
                .parent
                .as_deref(),
            Some(top.as_str())
        );
        let nest = Action::Nest {
            section: top.clone(),
            parent: Some(low.clone()),
            before: None,
        };
        assert_eq!(apply(&l, &nest, &agents()).unwrap_err(), MOVE_INVALID);
    }

    #[test]
    fn agents_move_and_parse() {
        let (l, f) = created(&Layout::default(), "F", None);
        let move_b = Action::MoveAgent {
            agent: "b".into(),
            section: Some(f.clone()),
            before: None,
        };
        let l = apply(&l, &move_b, &agents()).unwrap().unwrap();
        assert_eq!(l.agent_order, vec!["a", "c", "b"]);
        assert_eq!(l.assigned("b"), Some(f.as_str()));
        let move_c = Action::MoveAgent {
            agent: "c".into(),
            section: Some(f.clone()),
            before: Some("b".into()),
        };
        let l = apply(&l, &move_c, &agents()).unwrap().unwrap();
        assert_eq!(l.agent_order, vec!["a", "c", "b"]);
        assert_eq!(apply(&l, &move_c, &agents()).unwrap(), None);
        let bad = Action::MoveAgent {
            agent: "a".into(),
            section: None,
            before: Some("b".into()),
        };
        assert_eq!(
            apply(&l, &bad, &agents()).unwrap_err(),
            "Agent order target belongs to another section."
        );
        assert_eq!(
            parse(&json!({ "type": "move", "sectionId": "x", "direction": "left" })).unwrap_err(),
            "Invalid section move direction."
        );
        assert_eq!(
            parse(&json!({ "type": "rename", "sectionId": " ", "name": "n" })).unwrap_err(),
            "sectionId is required."
        );
        assert_eq!(
            parse(&json!({ "type": "zzz" })).unwrap_err(),
            "Unknown sidebar layout action."
        );
        let stored = l.to_json();
        let mut body = stored.as_object().cloned().unwrap();
        body.insert("version".into(), json!(2));
        assert_eq!(from_stored(&Value::Object(body)), Some(l));
    }
}
