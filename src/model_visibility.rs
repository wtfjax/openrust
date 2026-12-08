//! Which models the model picker shows, ported from OpenBot's ModelVisibility and
//! ModelReleaseCatalog (src/main/model-visibility.ts).
//!
//! Without a choice, a provider shows the newest model of each family, read from OpenCode's
//! models.dev catalog (`~/.cache/opencode/models.json`); the person can hide or show any model in
//! Configurações do servidor > Provedores. A hidden model an agent still uses stays as "kept",
//! a model outside the default list is "older", and one released in the last week is "new".

use crate::store::Store;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

const KEY: &str = "model-visibility";
const SHORT_LIST: usize = 12;
const NEWEST_FAMILIES: usize = 12;
const NEWEST_FAMILIES_PER_SERVICE: usize = 4;
const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const FAMILY_AGE_LIMIT_MS: f64 = 120.0 * DAY_MS;
const NEW_MODEL_MS: f64 = 7.0 * DAY_MS;
/// MODEL_VISIBILITY_LIMIT.
const LIMIT: usize = 10_000;
/// AGENT_MODEL_INPUTS.
const MODEL_INPUTS: [&str; 2] = ["image", "pdf"];
/// RECOMMENDED_MODELS: OPENCODE_RECOMMENDED_FREE_MODELS.
const OPENCODE_RECOMMENDED: [&str; 3] = [
    "opencode/beam-free",
    "opencode/big-pickle",
    "opencode/glm-5.3-flash-free",
];

#[derive(Clone, Debug, PartialEq)]
struct Release {
    date: String,
    family: String,
    agent_ready: bool,
}

#[derive(Default)]
struct Releases {
    models: HashMap<String, Release>,
    names: HashMap<String, Release>,
    services: HashSet<String>,
    inputs: HashMap<String, Vec<String>>,
    limits: HashMap<String, ModelLimits>,
    name_limits: HashMap<String, Vec<ModelLimits>>,
}

pub(crate) type ModelLimits = (u64, Option<u64>);

/// modelName: the last part of the id, lower case, dots as dashes.
fn model_name(id: &str) -> String {
    id[id.rfind('/').map_or(0, |i| i + 1)..]
        .to_lowercase()
        .replace('.', "-")
}

fn writes_text(modalities: &Value) -> bool {
    match modalities["output"].as_array() {
        Some(output) => output.iter().any(|o| o == "text"),
        None => true,
    }
}

/// parseReleases.
fn parse_releases(value: &Value) -> Releases {
    let mut releases = Releases::default();
    let Some(services) = value.as_object() else {
        return releases;
    };
    for (service, entry) in services {
        let Some(models) = entry["models"].as_object() else {
            continue;
        };
        releases.services.insert(service.clone());
        for (model, details) in models {
            if !details.is_object() {
                continue;
            }
            if let Some(listed) = details["modalities"]["input"].as_array() {
                let inputs = MODEL_INPUTS
                    .iter()
                    .filter(|i| listed.iter().any(|l| l == **i))
                    .map(|i| i.to_string())
                    .collect();
                releases
                    .inputs
                    .insert(format!("{service}/{model}").to_lowercase(), inputs);
            }
            if let Some(context) =
                integer_limit(&details["limit"]["context"], 1024.0, 100_000_000.0)
            {
                let output = integer_limit(&details["limit"]["output"], 256.0, 1_000_000.0)
                    .filter(|&output| output < context);
                let limits = (context, output);
                releases
                    .limits
                    .insert(format!("{service}/{model}").to_lowercase(), limits);
                releases
                    .name_limits
                    .entry(model_name(model))
                    .or_default()
                    .push(limits);
            }
            let Some(date) = details["release_date"].as_str() else {
                continue;
            };
            let release = Release {
                date: date.to_string(),
                family: details["family"].as_str().unwrap_or("").to_string(),
                agent_ready: details["status"] != "deprecated"
                    && details["tool_call"] != false
                    && writes_text(&details["modalities"]),
            };
            releases
                .models
                .insert(format!("{service}/{model}"), release.clone());
            let name = model_name(model);
            let merged = match releases.names.get(&name) {
                Some(known) => Release {
                    date: if known.date < release.date {
                        known.date.clone()
                    } else {
                        release.date.clone()
                    },
                    family: if known.family.is_empty() {
                        release.family.clone()
                    } else {
                        known.family.clone()
                    },
                    agent_ready: known.agent_ready || release.agent_ready,
                },
                None => release,
            };
            releases.names.insert(name, merged);
        }
    }
    releases
}

fn integer_limit(value: &Value, min: f64, max: f64) -> Option<u64> {
    let number = value.as_f64()?;
    ((min..=max).contains(&number) && number.fract() == 0.0).then_some(number as u64)
}

fn most_common(values: impl Iterator<Item = u64>) -> Option<u64> {
    let mut counts = HashMap::new();
    for value in values {
        *counts.entry(value).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .min_by_key(|&(value, count)| (std::cmp::Reverse(count), value))
        .map(|(value, _)| value)
}

fn catalog_limits(releases: &Releases, model_id: &str) -> Option<ModelLimits> {
    let key = model_id.to_lowercase();
    let key = key
        .rmatch_indices('/')
        .nth(1)
        .map_or(key.as_str(), |(index, _)| &key[index + 1..]);
    if let Some(&limits) = releases.limits.get(key) {
        return Some(limits);
    }
    let listed = releases.name_limits.get(&model_name(model_id))?;
    let context = most_common(listed.iter().map(|&(context, _)| context))?;
    let output = most_common(
        listed
            .iter()
            .filter(|&&(size, _)| size == context)
            .filter_map(|&(_, output)| output),
    );
    Some((context, output))
}

pub(crate) fn discovery_limits() -> impl Fn(&str) -> Option<ModelLimits> {
    let releases = lookup();
    move |id| catalog_limits(&releases, id)
}

/// ModelReleaseCatalog: OpenCode's catalog, read again only when the file changes.
static CATALOG: Mutex<Option<(PathBuf, u128, std::sync::Arc<Releases>)>> = Mutex::new(None);

fn catalog_paths() -> Vec<PathBuf> {
    let cache = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|c| !c.trim().is_empty())
        .map(|c| PathBuf::from(c.trim()))
        .or_else(|| dirs_home().map(|h| h.join(".cache")));
    cache
        .map(|c| vec![c.join("opencode").join("models.json")])
        .unwrap_or_default()
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
}

fn lookup() -> std::sync::Arc<Releases> {
    let newest = catalog_paths()
        .into_iter()
        .filter_map(|p| {
            let modified = std::fs::metadata(&p)
                .ok()?
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_millis();
            Some((p, modified))
        })
        .max_by_key(|(_, m)| *m);
    let Some((path, modified)) = newest else {
        return std::sync::Arc::new(Releases::default());
    };
    let mut cached = CATALOG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((p, m, r)) = cached.as_ref() {
        if *p == path && *m == modified {
            return r.clone();
        }
    }
    let releases = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .map(|v| parse_releases(&v))
        .unwrap_or_default();
    let releases = std::sync::Arc::new(releases);
    *cached = Some((path, modified, releases.clone()));
    releases
}

/// The id before a comma, with ":" read as "/" (the key matchCatalog and catalogInputs use).
fn catalog_key(id: &str) -> String {
    let key = match id.find(',') {
        Some(comma) if comma > 0 => &id[..comma],
        _ => id,
    };
    key.replacen(':', "/", 1)
}

/// catalogInputs, with MODEL_EFFORT_VARIANT.
fn catalog_inputs(id: &str, r: &Releases) -> Option<Vec<String>> {
    let key = catalog_key(id).to_lowercase();
    if let Some(exact) = r.inputs.get(&key) {
        return Some(exact.clone());
    }
    const EFFORTS: [&str; 8] = [
        "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
    ];
    let (base, effort) = key.rsplit_once('/')?;
    EFFORTS
        .contains(&effort)
        .then(|| r.inputs.get(base).cloned())
        .flatten()
}

#[derive(Clone, Debug)]
struct Match {
    service: String,
    base: String,
    release: Option<Release>,
}

/// matchCatalog.
fn match_catalog(id: &str, r: &Releases) -> Match {
    let key = catalog_key(id);
    let slash = key.find('/').filter(|s| *s > 0);
    let service = slash.map(|s| key[..s].to_string()).unwrap_or_default();
    if !r.services.contains(&service) {
        let release = r.names.get(&model_name(&key)).cloned();
        return Match {
            service,
            base: key,
            release,
        };
    }
    if let Some(exact) = r.models.get(&key) {
        return Match {
            service,
            release: Some(exact.clone()),
            base: key,
        };
    }
    let variant = key.rfind('/');
    let base = match (variant, slash) {
        (Some(v), Some(s)) if v > s => key[..v].to_string(),
        _ => key.clone(),
    };
    let release = r.models.get(&base).cloned();
    Match {
        service,
        base,
        release,
    }
}

fn is_version_part(s: &str) -> bool {
    (1..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// versionedName: the model's name with its version cut out ("claude-#-sonnet") and the version.
fn versioned_name(m: &Match) -> Option<(String, Vec<u32>)> {
    let name = model_name(&m.base);
    let parts: Vec<&str> = name.split('-').collect();
    // Drop the -YYYYMMDD dates that follow a dash.
    let parts: Vec<&str> = parts
        .iter()
        .enumerate()
        .filter(|(i, p)| !(*i > 0 && p.len() == 8 && p.bytes().all(|b| b.is_ascii_digit())))
        .map(|(_, p)| *p)
        .collect();
    let start = parts.iter().position(|p| is_version_part(p))?;
    let end = start
        + parts[start..]
            .iter()
            .take_while(|p| is_version_part(p))
            .count();
    let mut prefix = parts[..start].join("-");
    if start > 0 {
        prefix.push('-');
    }
    let suffix = if end < parts.len() {
        format!("-{}", parts[end..].join("-"))
    } else {
        String::new()
    };
    let version = parts[start..end]
        .iter()
        .map(|p| p.parse().unwrap_or(0))
        .collect();
    Some((format!("{}/{prefix}#{suffix}", m.service), version))
}

fn compare_versions(left: &[u32], right: &[u32]) -> std::cmp::Ordering {
    for i in 0..left.len().max(right.len()) {
        let (l, r) = (
            left.get(i).copied().unwrap_or(0),
            right.get(i).copied().unwrap_or(0),
        );
        if l != r {
            return l.cmp(&r);
        }
    }
    std::cmp::Ordering::Equal
}

/// Date.parse for the catalog's YYYY, YYYY-MM and YYYY-MM-DD dates (UTC), in milliseconds.
fn parse_date(date: &str) -> Option<f64> {
    let mut parts = date.split('-');
    let year: i32 = parts.next().filter(|y| y.len() == 4)?.parse().ok()?;
    let month: u32 = match parts.next() {
        Some(m) if m.len() == 2 => m.parse().ok()?,
        Some(_) => return None,
        None => 1,
    };
    let day: u32 = match parts.next() {
        Some(d) if d.len() == 2 => d.parse().ok()?,
        Some(_) => return None,
        None => 1,
    };
    if parts.next().is_some() {
        return None;
    }
    let at = chrono::NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(0, 0, 0)?;
    Some(at.and_utc().timestamp_millis() as f64)
}

fn iso_day(ms: f64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// withNewerVersions: a model newer than every catalogued sibling gets a release a day after the
/// family's newest; one between versions takes the previous version's release.
fn with_newer_versions(matches: Vec<(String, Match)>) -> Vec<(String, Match)> {
    let named: Vec<Option<(String, Vec<u32>)>> =
        matches.iter().map(|(_, m)| versioned_name(m)).collect();
    let mut shapes: HashMap<String, Vec<(Vec<u32>, Option<Release>)>> = HashMap::new();
    let mut families: HashMap<String, Vec<Release>> = HashMap::new();
    for ((_, m), name) in matches.iter().zip(&named) {
        if let Some(r) = m.release.as_ref().filter(|r| !r.family.is_empty()) {
            families
                .entry(format!("{}/{}", m.service, r.family))
                .or_default()
                .push(r.clone());
        }
        if let Some((shape, version)) = name {
            shapes
                .entry(shape.clone())
                .or_default()
                .push((version.clone(), m.release.clone()));
        }
    }
    matches
        .into_iter()
        .zip(named)
        .map(|((id, m), name)| {
            let (Some((shape, version)), None) = (&name, &m.release) else {
                return (id, m);
            };
            let siblings = shapes.get(shape).cloned().unwrap_or_default();
            let mut previous: Option<(Vec<u32>, Release)> = None;
            for (v, r) in &siblings {
                let Some(r) = r else { continue };
                if compare_versions(version, v).is_le() {
                    return (id, m);
                }
                if previous
                    .as_ref()
                    .is_none_or(|(pv, _)| compare_versions(v, pv).is_gt())
                {
                    previous = Some((v.clone(), r.clone()));
                }
            }
            let Some((_, prev)) = previous else {
                return (id, m);
            };
            let family = if prev.family.is_empty() {
                vec![prev.clone()]
            } else {
                families
                    .get(&format!("{}/{}", m.service, prev.family))
                    .cloned()
                    .unwrap_or_else(|| vec![prev.clone()])
            };
            let newest = siblings
                .iter()
                .all(|(v, r)| r.is_some() || compare_versions(version, v).is_ge());
            let latest = family
                .iter()
                .fold(None::<&Release>, |best, r| match best {
                    Some(b) if r.date <= b.date => Some(b),
                    _ => Some(r),
                })
                .and_then(|r| parse_date(&r.date));
            let Some(latest) = latest else {
                return (id, m);
            };
            let date = if newest {
                iso_day(latest + DAY_MS)
            } else {
                prev.date.clone()
            };
            let release = Release {
                family: prev.family.clone(),
                agent_ready: family.iter().any(|r| r.agent_ready),
                date,
            };
            (
                id,
                Match {
                    release: Some(release),
                    ..m
                },
            )
        })
        .collect()
}

/// newestOfEachFamily.
fn newest_of_each_family(matches: &[(String, Match)]) -> Vec<String> {
    let mut newest: HashMap<String, String> = HashMap::new();
    for (_, m) in matches {
        let Some(r) = m.release.as_ref().filter(|r| !r.family.is_empty()) else {
            continue;
        };
        let family = format!("{}/{}", m.service, r.family);
        if newest.get(&family).is_none_or(|d| r.date > *d) {
            newest.insert(family, r.date.clone());
        }
    }
    matches
        .iter()
        .filter(
            |(_, m)| match m.release.as_ref().filter(|r| !r.family.is_empty()) {
                None => true,
                Some(r) => newest.get(&format!("{}/{}", m.service, r.family)) == Some(&r.date),
            },
        )
        .map(|(id, _)| id.clone())
        .collect()
}

/// defaultShownModelIds.
fn default_shown(ids: &[String], r: &Releases) -> Vec<String> {
    let matches = with_newer_versions(
        ids.iter()
            .map(|id| (id.clone(), match_catalog(id, r)))
            .collect(),
    );
    if ids.len() <= SHORT_LIST {
        return newest_of_each_family(&matches);
    }
    let catalogued: HashSet<&str> = matches
        .iter()
        .filter(|(_, m)| m.release.is_some())
        .map(|(_, m)| m.service.as_str())
        .collect();
    // service -> family -> (base, date), in first-seen order of services.
    let mut services: Vec<(String, HashMap<String, (String, String)>)> = Vec::new();
    for (_, m) in &matches {
        let Some(r) = m.release.as_ref().filter(|r| r.agent_ready) else {
            continue;
        };
        let at = match services.iter().position(|(s, _)| *s == m.service) {
            Some(i) => i,
            None => {
                services.push((m.service.clone(), HashMap::new()));
                services.len() - 1
            }
        };
        let family = if r.family.is_empty() {
            m.base.clone()
        } else {
            r.family.clone()
        };
        let families = &mut services[at].1;
        if families.get(&family).is_none_or(|(_, d)| r.date > *d) {
            families.insert(family, (m.base.clone(), r.date.clone()));
        }
    }
    let per_service = NEWEST_FAMILIES_PER_SERVICE.max(NEWEST_FAMILIES / services.len().max(1));
    let chosen: HashSet<String> = services
        .iter()
        .flat_map(|(_, families)| {
            let mut newest: Vec<&(String, String)> = families.values().collect();
            newest.sort_by(|a, b| b.1.cmp(&a.1));
            let cutoff = newest
                .first()
                .and_then(|n| parse_date(&n.1))
                .map(|d| d - FAMILY_AGE_LIMIT_MS);
            newest
                .into_iter()
                .take(per_service)
                .filter(
                    |(_, date)| !matches!((parse_date(date), cutoff), (Some(d), Some(c)) if d < c),
                )
                .map(|(base, _)| base.clone())
                .collect::<Vec<_>>()
        })
        .collect();
    matches
        .iter()
        .filter(|(_, m)| match &m.release {
            Some(_) => chosen.contains(&m.base),
            None => !catalogued.contains(m.service.as_str()),
        })
        .map(|(id, _)| id.clone())
        .collect()
}

// ---- saved choices --------------------------------------------------------------------------

/// decodeHidden: the models hidden for each provider.
pub(crate) fn hidden(store: &Store) -> HashMap<String, HashSet<String>> {
    let Some(v) = store
        .setting(KEY)
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .filter(|v| v["version"] == 1)
    else {
        return HashMap::new();
    };
    v["providers"]
        .as_object()
        .map(|providers| {
            providers
                .iter()
                .filter_map(|(provider, entry)| {
                    let ids: HashSet<String> = entry["hidden"]
                        .as_array()?
                        .iter()
                        .filter_map(|id| id.as_str().map(str::to_string))
                        .collect();
                    (!ids.is_empty()).then(|| (provider.clone(), ids))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// encodeHidden.
fn save_hidden(store: &Store, hidden: &HashMap<String, HashSet<String>>) {
    let mut providers = Map::new();
    for (provider, ids) in hidden {
        let mut ids: Vec<&String> = ids.iter().collect();
        ids.sort();
        providers.insert(provider.clone(), json!({ "hidden": ids }));
    }
    store.set_setting(
        KEY,
        &json!({ "version": 1, "providers": providers }).to_string(),
    );
}

/// modelsInUse: the models agents run, return to or fall back on.
fn models_in_use(store: &Store) -> HashSet<(String, String)> {
    let mut keys = HashSet::new();
    for agent in store.agents() {
        keys.insert((agent.provider.clone(), agent.model.clone()));
        let meta = Value::Object(crate::ob::meta(&agent));
        let mut choices: Vec<&Value> = vec![&meta["usageLimitReturn"], &meta["pendingRuntime"]];
        if let Some(order) = meta["backupModels"]["order"].as_array() {
            choices.extend(order.iter());
        }
        for c in choices {
            if let (Some(p), Some(m)) = (c["provider"].as_str(), c["model"].as_str()) {
                keys.insert((p.to_string(), m.to_string()));
            }
        }
    }
    keys
}

/// picker: the models the picker lists, each with its listing.
pub fn picker(store: &Store, models: Vec<Value>, now_ms: f64) -> Vec<Value> {
    let releases = lookup();
    let hidden = hidden(store);
    let mut by_provider: Vec<(String, Vec<String>)> = Vec::new();
    for m in &models {
        let provider = m["provider"].as_str().unwrap_or("").to_string();
        let id = m["id"].as_str().unwrap_or("").to_string();
        match by_provider.iter_mut().find(|(p, _)| *p == provider) {
            Some((_, ids)) => ids.push(id),
            None => by_provider.push((provider, vec![id])),
        }
    }
    let empty = HashSet::new();
    let pickers: HashMap<String, (HashSet<String>, HashMap<String, String>)> = by_provider
        .into_iter()
        .map(|(provider, ids)| {
            let mut by_default: HashSet<String> =
                default_shown(&ids, &releases).into_iter().collect();
            if provider == "opencode" {
                for id in &ids {
                    if OPENCODE_RECOMMENDED.contains(&id.to_lowercase().as_str()) {
                        by_default.insert(id.clone());
                    }
                }
            }
            let released = ids
                .iter()
                .filter_map(|id| {
                    let date = match_catalog(id, &releases).release?.date;
                    Some((id.clone(), date))
                })
                .collect();
            (provider, (by_default, released))
        })
        .collect();
    let in_use = models_in_use(store);
    models
        .into_iter()
        .filter_map(|mut model| {
            let provider = model["provider"].as_str().unwrap_or("").to_string();
            let id = model["id"].as_str().unwrap_or("").to_string();
            // withCatalogInputs
            if provider == "opencode" && model.get("inputs").is_none() {
                if let Some(inputs) = catalog_inputs(&id, &releases) {
                    model["inputs"] = json!(inputs);
                }
            }
            let Some((by_default, released)) = pickers.get(&provider) else {
                return Some(model);
            };
            let used = in_use.contains(&(provider.clone(), id.clone()));
            let listing = if hidden.get(&provider).unwrap_or(&empty).contains(&id) {
                if !used {
                    return None;
                }
                Some("kept")
            } else if model["listing"] == "older" || !by_default.contains(&id) {
                (!used).then_some("older")
            } else {
                let fresh = released
                    .get(&id)
                    .and_then(|d| parse_date(d))
                    .is_some_and(|d| now_ms - d < NEW_MODEL_MS);
                if fresh {
                    Some("new")
                } else {
                    model.get("listing").and_then(Value::as_str).map(|_| "")
                }
            };
            let o = model.as_object_mut()?;
            match listing {
                Some("") => {}
                Some(l) => {
                    o.insert("listing".into(), json!(l));
                }
                None => {
                    o.remove("listing");
                }
            }
            Some(model)
        })
        .collect()
}

/// settings: a provider's models and which of them show.
fn settings(store: &Store, models: &[Value], provider: &str) -> Value {
    let listed: Vec<&Value> = models
        .iter()
        .filter(|m| m["provider"] == provider)
        .collect();
    let hidden = hidden(store);
    let hidden = hidden.get(provider);
    json!({
        "provider": provider,
        "models": listed.iter().map(|m| json!({ "id": m["id"], "name": m["name"] })).collect::<Vec<_>>(),
        "shown": listed
            .iter()
            .filter(|m| !hidden.is_some_and(|h| h.contains(m["id"].as_str().unwrap_or(""))))
            .map(|m| m["id"].clone())
            .collect::<Vec<_>>(),
        "changed": hidden.is_some_and(|h| !h.is_empty()),
    })
}

/// isAgentProviderRef: a known provider or another provider id.
fn is_provider_ref(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        let mut chars = s.chars();
        s.len() <= 64
            && chars.next().is_some_and(|c| c.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    })
}

/// isAgentModel.
pub(crate) fn is_model_id(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        let mut chars = s.chars();
        !s.is_empty()
            && s.len() <= 160
            && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
            && chars.all(|c| c.is_ascii_alphanumeric() || "._:/[],=-".contains(c))
    })
}

/// parseProviderModelVisibilityChange, then set.
fn set(store: &Store, models: &[Value], p: &Value) -> Result<Value, String> {
    const INVALID: &str = "Invalid model list.";
    if !p.is_object() || !is_provider_ref(&p["provider"]) {
        return Err(INVALID.into());
    }
    let provider = p["provider"].as_str().unwrap_or("");
    let mut all = hidden(store);
    match &p["shown"] {
        Value::Null if p.get("shown").is_some() => {
            all.remove(provider);
        }
        Value::Array(list) if list.len() <= LIMIT && list.iter().all(is_model_id) => {
            let on: HashSet<&str> = list.iter().filter_map(Value::as_str).collect();
            let listed: Vec<&str> = models
                .iter()
                .filter(|m| m["provider"] == provider)
                .filter_map(|m| m["id"].as_str())
                .collect();
            let mut next: HashSet<String> = all
                .get(provider)
                .map(|h| {
                    h.iter()
                        .filter(|id| !listed.contains(&id.as_str()))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            for id in &listed {
                if !on.contains(id) {
                    next.insert(id.to_string());
                }
            }
            if next.is_empty() {
                all.remove(provider);
            } else {
                all.insert(provider.to_string(), next);
            }
        }
        _ => return Err(INVALID.into()),
    }
    save_hidden(store, &all);
    Ok(settings(store, models, provider))
}

/// `host-admin:get-model-visibility` and `set-model-visibility`. `models` is the full list the
/// providers offer; the caller announces the change with a status event.
pub fn handle(
    store: &Store,
    models: &[Value],
    channel: &str,
    p: &Value,
) -> Option<Result<Value, String>> {
    Some(match channel {
        "host-admin:get-model-visibility" => {
            if is_provider_ref(p) {
                Ok(settings(store, models, p.as_str().unwrap_or("")))
            } else {
                Err("Provider is required.".into())
            }
        }
        "host-admin:set-model-visibility" => set(store, models, p),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_catalog_matches_exact_ids_then_the_most_common_limits() {
        let releases = parse_releases(&json!({
            "first": {"models": {"fixture-1.2": {"limit": {"context": 32768, "output": 4096}}}},
            "second": {"models": {"fixture-1.2": {"limit": {"context": 65536, "output": 2048}}}},
            "third": {"models": {"fixture-1.2": {"limit": {"context": 32768, "output": 8192}}}},
            "fourth": {"models": {"invalid-output": {"limit": {"context": 1024, "output": 1024}}}}
        }));
        assert_eq!(
            catalog_limits(&releases, "proxy/SECOND/fixture-1.2"),
            Some((65536, Some(2048)))
        );
        assert_eq!(
            catalog_limits(&releases, "fixture-1-2"),
            Some((32768, Some(4096)))
        );
        assert_eq!(
            catalog_limits(&releases, "invalid-output"),
            Some((1024, None))
        );
        assert_eq!(catalog_limits(&releases, "unlisted"), None);
    }

    fn catalog() -> Releases {
        parse_releases(&json!({
            "anthropic": { "models": {
                "claude-sonnet-4-5": { "release_date": "2025-09-29", "family": "claude-sonnet" },
                "claude-sonnet-4": { "release_date": "2025-05-22", "family": "claude-sonnet" },
                "claude-opus-4-1": { "release_date": "2025-08-05", "family": "claude-opus",
                    "modalities": { "input": ["text", "image", "pdf"], "output": ["text"] } },
                "old-embed": { "release_date": "2024-01-01", "family": "embed", "modalities": { "output": ["embedding"] } },
            } }
        }))
    }

    #[test]
    fn catalog_and_versions() {
        let r = catalog();
        assert!(r.services.contains("anthropic"));
        assert_eq!(
            catalog_inputs("anthropic/claude-opus-4-1/high", &r),
            Some(vec!["image".to_string(), "pdf".to_string()])
        );
        assert!(!r.models["anthropic/old-embed"].agent_ready);
        let m = match_catalog("anthropic/claude-sonnet-4-5", &r);
        assert_eq!(m.release.map(|r| r.date), Some("2025-09-29".into()));
        // Unknown service: matched by name.
        let m = match_catalog("claude-sonnet-4.5", &r);
        assert_eq!(m.release.map(|r| r.family), Some("claude-sonnet".into()));
        let named = versioned_name(&match_catalog("anthropic/claude-sonnet-4-5-20250929", &r));
        assert_eq!(
            named,
            Some(("anthropic/claude-sonnet-#".to_string(), vec![4, 5]))
        );
        assert_eq!(parse_date("2025-09-29"), Some(1_759_104_000_000.0));
        assert_eq!(parse_date("2025-09"), parse_date("2025-09-01"));
        assert_eq!(parse_date("soon"), None);
    }

    #[test]
    fn defaults_newest_of_each_family() {
        let r = catalog();
        let ids: Vec<String> = [
            "anthropic/claude-sonnet-4-5",
            "anthropic/claude-sonnet-4",
            "anthropic/claude-opus-4-1",
            "anthropic/claude-sonnet-4-6",
            "default",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        // 4-6 is not catalogued but newer than 4-5: it takes the day after the family's newest.
        let shown = default_shown(&ids, &r);
        assert_eq!(
            shown,
            vec![
                "anthropic/claude-opus-4-1",
                "anthropic/claude-sonnet-4-6",
                "default"
            ]
        );
        // No catalog: everything shows.
        assert_eq!(default_shown(&ids, &Releases::default()), ids);
    }

    #[test]
    fn hide_and_show() {
        let s = Store::memory();
        let models: Vec<Value> = ["default", "gpt-a", "gpt-b"]
            .iter()
            .map(|id| json!({ "provider": "codex", "id": id, "name": id }))
            .collect();
        let after = set(
            &s,
            &models,
            &json!({ "provider": "codex", "shown": ["default", "gpt-a"] }),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(after["shown"], json!(["default", "gpt-a"]));
        assert_eq!(after["changed"], true);
        let picked = picker(&s, models.clone(), 0.0);
        assert_eq!(picked.len(), 2);
        assert!(picked.iter().all(|m| m.get("listing").is_none()));
        assert_eq!(
            set(
                &s,
                &models,
                &json!({ "provider": "codex", "shown": ["bad id"] })
            ),
            Err("Invalid model list.".into())
        );
        let reset = set(&s, &models, &json!({ "provider": "codex", "shown": null }))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(reset["changed"], false);
        assert_eq!(picker(&s, models, 0.0).len(), 3);
    }
}
