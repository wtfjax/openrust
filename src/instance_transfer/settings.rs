//! Transfer sidebar folders by name, assigning only newly imported agents.

use crate::sidebar_layout::{self, Action, Layout};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const SECTION_LIMIT: usize = 64;

pub(super) fn export(db: &Connection, keys: &HashMap<&str, String>) -> Result<Value, String> {
    let layout = sidebar_layout::transfer_layout(db)?;
    let by_id: HashMap<_, _> = layout
        .sections
        .iter()
        .map(|section| (section.id.as_str(), section))
        .collect();
    let mut included = HashSet::new();
    for (agent, section) in &layout.assignments {
        if !keys.contains_key(agent.as_str()) {
            continue;
        }
        let mut node = by_id.get(section.as_str());
        while let Some(section) = node {
            if !included.insert(section.id.as_str()) {
                break;
            }
            node = section
                .parent
                .as_deref()
                .and_then(|parent| by_id.get(parent));
        }
    }
    if included.len() > SECTION_LIMIT {
        return Err(
            "The selected agents occupy too many sidebar folders for a transfer ZIP.".into(),
        );
    }
    let sections: Vec<_> = layout
        .order
        .iter()
        .filter_map(|id| {
            let section = by_id
                .get(id.as_str())
                .filter(|_| included.contains(id.as_str()))?;
            let members: Vec<_> = layout
                .assignments
                .iter()
                .filter(|(_, folder)| folder == id)
                .filter_map(|(agent, _)| keys.get(agent.as_str()))
                .collect();
            let mut value = json!({ "name":section.name, "agentKeys":members });
            if let Some(parent) = section.parent.as_deref().and_then(|id| by_id.get(id)) {
                value["parent"] = json!(parent.name);
            }
            Some(value)
        })
        .collect();
    Ok(json!({
        "sidebarSections":sections, "mcpServers":[], "customProviders":[],
        "customAgents":[], "routineFlows":[],
    }))
}

struct Folder<'a> {
    name: &'a str,
    parent: Option<String>,
    agents: Vec<String>,
}

fn folders<'a>(
    settings: &'a Value,
    imported: &HashMap<&str, &str>,
) -> Result<Vec<Folder<'a>>, String> {
    let input = settings["sidebarSections"]
        .as_array()
        .filter(|items| items.len() <= SECTION_LIMIT)
        .ok_or("Invalid transfer sidebar folders.")?;
    let mut names = HashSet::new();
    input
        .iter()
        .map(|item| {
            let name = item["name"]
                .as_str()
                .map(crate::js::trim)
                .filter(|name| {
                    !name.is_empty()
                        && crate::js::len(name) <= 128
                        && names.insert(name.to_lowercase())
                })
                .ok_or("Invalid or duplicate transfer sidebar folder name.")?;
            let agents = item["agentKeys"]
                .as_array()
                .filter(|keys| keys.len() <= super::MAX_AGENTS)
                .ok_or("Invalid sidebar agent selection.")?
                .iter()
                .filter_map(|key| imported.get(key.as_str()?).map(|id| (*id).to_owned()))
                .collect();
            let parent = item["parent"]
                .as_str()
                .map(|parent| crate::js::trim(parent).to_lowercase());
            Ok(Folder {
                name,
                parent,
                agents,
            })
        })
        .collect()
}

fn ancestors(
    folders: &[Folder<'_>],
    by_name: &HashMap<String, usize>,
    index: usize,
) -> Result<Vec<usize>, String> {
    let mut chain = vec![index];
    let mut next = folders[index].parent.as_ref();
    while let Some(&parent) = next.and_then(|name| by_name.get(name)) {
        if chain.contains(&parent) {
            return Err("The transfer sidebar folders contain a parent cycle.".into());
        }
        chain.push(parent);
        next = folders[parent].parent.as_ref();
    }
    Ok(chain)
}

pub(crate) fn plan_restore(
    db: &Connection,
    settings: &Value,
    imported: &HashMap<&str, &str>,
) -> Result<Option<Layout>, String> {
    if settings.is_null() || imported.is_empty() {
        return Ok(None);
    }
    let folders = folders(settings, imported)?;
    let by_name: HashMap<_, _> = folders
        .iter()
        .enumerate()
        .map(|(index, folder)| (folder.name.to_lowercase(), index))
        .collect();
    let mut needed = HashMap::new();
    for (index, _) in folders
        .iter()
        .enumerate()
        .filter(|(_, folder)| !folder.agents.is_empty())
    {
        let chain = ancestors(&folders, &by_name, index)?;
        for (depth, index) in chain.into_iter().rev().enumerate() {
            needed.insert(index, depth);
        }
    }
    let mut order: Vec<_> = needed.into_iter().collect();
    order.sort_by_key(|&(index, depth)| (depth, index));
    if order.is_empty() {
        return Ok(None);
    }

    let mut layout = sidebar_layout::transfer_layout(db)?;
    let original = layout.revision;
    let new_ids: Vec<_> = imported.values().map(|id| (*id).to_owned()).collect();
    let mut assigned = HashSet::new();
    for (index, _) in order {
        let folder = &folders[index];
        let section_id = |layout: &Layout, name: &str| {
            layout
                .sections
                .iter()
                .find(|section| section.name.to_lowercase() == name)
                .map(|section| section.id.clone())
        };
        let name = folder.name.to_lowercase();
        let section = if let Some(id) = section_id(&layout, &name) {
            id
        } else {
            let parent = folder
                .parent
                .as_deref()
                .and_then(|name| section_id(&layout, name));
            layout = sidebar_layout::apply(
                &layout,
                &Action::Create {
                    name: folder.name.into(),
                    agent: None,
                    parent,
                },
                &new_ids,
            )?
            .ok_or("A transfer sidebar folder could not be created.")?;
            section_id(&layout, &name).ok_or("A transfer sidebar folder could not be located.")?
        };
        for agent in &folder.agents {
            if !assigned.insert(agent) {
                continue;
            }
            if let Some(next) = sidebar_layout::apply(
                &layout,
                &Action::Assign {
                    agent: agent.clone(),
                    section: Some(section.clone()),
                },
                &new_ids,
            )? {
                layout = next;
            }
        }
    }
    Ok((layout.revision != original).then_some(layout))
}
