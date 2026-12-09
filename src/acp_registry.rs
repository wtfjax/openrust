//! Read-only IPC for the bundled ACP catalog and the local installation records.

use crate::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::OnceLock;

const SOURCE: &str = "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
const PINNED: &str = include_str!("../ui/acp-registry-catalog.json");
const INVALID: &str = "The ACP registry data is invalid.";
const MAX_RECORD_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    source: String,
    source_sha256: String,
    agents: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    id: String,
    name: String,
    version: String,
    description: String,
    website: Option<String>,
    license: Option<String>,
    binary_targets: Vec<String>,
    npx: bool,
    uvx: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Distribution {
    Binary,
    Npx,
    Uvx,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    registry_id: String,
    custom_agent_id: String,
    version: String,
    distribution: Distribution,
    #[serde(default)]
    removed: bool,
    generation: String,
    command: String,
}

fn registry_id(id: &str) -> bool {
    id.len() <= 128
        && id
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

fn website(value: &str) -> bool {
    crate::js::len(value) <= 2048
        && url::Url::parse(value).is_ok_and(|url| {
            url.scheme() == "https"
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
        })
}

fn catalog() -> Result<&'static [Entry], String> {
    static CATALOG: OnceLock<Result<Catalog, &'static str>> = OnceLock::new();
    CATALOG
        .get_or_init(|| {
            let catalog: Catalog = serde_json::from_str(PINNED).map_err(|_| INVALID)?;
            let mut ids = HashSet::new();
            if catalog.source != SOURCE
                || catalog.source_sha256.len() != 64
                || !catalog.source_sha256.bytes().all(|b| b.is_ascii_hexdigit())
                || catalog.agents.is_empty()
                || catalog.agents.len() > 1000
                || !catalog.agents.iter().all(|entry| {
                    registry_id(&entry.id)
                        && ids.insert(&entry.id)
                        && crate::js::len(&entry.name) <= 160
                        && crate::js::len(&entry.version) <= 128
                        && crate::js::len(&entry.description) <= 4096
                        && entry.website.as_deref().is_none_or(website)
                        && entry
                            .license
                            .as_deref()
                            .is_none_or(|license| crate::js::len(license) <= 128)
                })
            {
                return Err(INVALID);
            }
            Ok(catalog)
        })
        .as_ref()
        .map(|catalog| catalog.agents.as_slice())
        .map_err(|err| (*err).to_owned())
}

fn decode_records(bytes: &[u8]) -> Result<Vec<Record>, String> {
    let records: Vec<Record> = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if records.len() > 4096
        || records.iter().any(|record| {
            !registry_id(&record.registry_id)
                || !crate::custom_agents::valid_id(&record.custom_agent_id)
                || crate::js::len(&record.version) > 128
                || record.generation.len() != 36
                || !record
                    .generation
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-')
        })
    {
        return Err(INVALID.into());
    }
    Ok(records)
}

fn records(path: &Path) -> Result<Vec<Record>, String> {
    match path.metadata() {
        Ok(metadata) if metadata.is_file() && metadata.len() <= MAX_RECORD_BYTES => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        _ => return Err(INVALID.into()),
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| INVALID)?;
    if bytes.len() as u64 > MAX_RECORD_BYTES {
        return Err(INVALID.into());
    }
    decode_records(&bytes)
}

fn bound_records<'a>(
    records: &'a [Record],
    profiles: &BTreeMap<String, String>,
) -> Vec<&'a Record> {
    records
        .iter()
        .filter(|record| profiles.get(&record.custom_agent_id) == Some(&record.command))
        .collect()
}

fn installed(bindings: &[&Record]) -> Value {
    Value::Array(
        bindings
            .iter()
            .filter(|record| !record.removed)
            .map(|record| {
                json!({
                    "registryId": record.registry_id,
                    "customAgentId": record.custom_agent_id,
                    "version": record.version,
                    "distribution": record.distribution,
                })
            })
            .collect(),
    )
}

fn target() -> String {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        os => os,
    };
    let arch = match std::env::consts::ARCH {
        "x86" => "ia32",
        arch => arch,
    };
    format!("{os}-{arch}")
}

fn query(input: &Value) -> Result<String, String> {
    input
        .as_str()
        .filter(|query| crate::js::len(query) <= 256)
        .map(|query| crate::js::trim(query).to_lowercase())
        .ok_or_else(|| "Invalid registry search.".into())
}

fn search(entries: &[Entry], bindings: &[&Record], needle: &str, target: &str) -> Value {
    Value::Array(
        entries
            .iter()
            .filter(|entry| {
                needle.is_empty()
                    || format!("{} {} {}", entry.name, entry.id, entry.description)
                        .to_lowercase()
                        .contains(needle)
            })
            .map(|entry| {
                let matching = || {
                    bindings
                        .iter()
                        .copied()
                        .filter(|record| record.registry_id == entry.id)
                };
                let local = matching().find(|record| !record.removed);
                let bind = local.or_else(|| matching().next());
                let distributions = [
                    entry
                        .binary_targets
                        .iter()
                        .any(|key| key == target)
                        .then_some(Distribution::Binary),
                    entry.npx.then_some(Distribution::Npx),
                    entry.uvx.then_some(Distribution::Uvx),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
                json!({
                    "id": entry.id,
                    "name": entry.name,
                    "version": entry.version,
                    "description": entry.description,
                    "website": entry.website,
                    "license": entry.license,
                    "distributions": distributions,
                    "installedVersion": local.map(|record| &record.version),
                    "customAgentId": bind.map(|record| &record.custom_agent_id),
                })
            })
            .collect(),
    )
}

fn list_and_search(store: &Store, needle: Option<&str>) -> Result<Value, String> {
    let profiles = crate::custom_agents::profile_commands(store)?;
    let records = records(&crate::paths::root().join(".openrust/acp-registry/installed.json"))?;
    let bindings = bound_records(&records, &profiles);
    match needle {
        Some(needle) => Ok(search(catalog()?, &bindings, needle, &target())),
        None => Ok(installed(&bindings)),
    }
}

pub(crate) fn handle(
    store: &Store,
    channel: &str,
    input: &Value,
    server: Option<&Value>,
) -> Option<Result<Value, String>> {
    // coverage-partial: acp-registry:search — catálogo fixado local, sem atualização de rede ou servidores remotos.
    // coverage-partial: acp-registry:installed — registros de instalações locais que ainda correspondem aos perfis.
    // coverage-partial: acp-registry:status — host somente leitura, sem operações de instalação ativas.
    let result: fn(&Store, &Value) -> Result<Value, String> = match channel {
        "acp-registry:search" => |store, input| list_and_search(store, Some(&query(input)?)),
        "acp-registry:installed" => |store, _| list_and_search(store, None),
        "acp-registry:status" => |_, _| Ok(json!([])),
        _ => return None,
    };
    if server.is_some_and(|server| {
        !crate::js::is_undefined(server) && server.as_str() != Some(crate::ob::LOCAL_SERVER)
    }) {
        return Some(Err(
            "The ACP registry is available on the local server.".into()
        ));
    }
    Some(result(store, input))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE_RECORDS: &str = r#"[
      {"registryId":"example-reader","customAgentId":"local-example","version":"1.2.3",
       "distribution":"npx","generation":"00000000-0000-0000-0000-000000000001","command":"example-launcher"},
      {"registryId":"removed-reader","customAgentId":"retained-example","version":"1.0.0","removed":true,
       "distribution":"uvx","generation":"00000000-0000-0000-0000-000000000002","command":"example-fallback"},
      {"registryId":"edited-reader","customAgentId":"edited-example","version":"1.0.0",
       "distribution":"binary","generation":"00000000-0000-0000-0000-000000000003","command":"example-old-command"},
      {"registryId":"deleted-reader","customAgentId":"deleted-example","version":"1.0.0",
       "distribution":"npx","generation":"00000000-0000-0000-0000-000000000004","command":"example-launcher"}
    ]"#;

    fn example_entry(id: &str) -> Entry {
        Entry {
            id: id.into(),
            name: "Example ACP".into(),
            version: "2.0.0".into(),
            description: "Reads example documents".into(),
            website: Some("https://example.com/acp".into()),
            license: None,
            binary_targets: vec!["windows-x86_64".into()],
            npx: true,
            uvx: true,
        }
    }

    #[test]
    fn search_limits_utf16_and_filters_only_the_contract_fields() {
        let example = example_entry("example-reader");
        let rows = [example];
        for input in [
            "",
            "\u{feff} EXAMPLE ACP ",
            "reader",
            "EXAMPLE DOCUMENTS",
            "acp example-reader",
        ] {
            let needle = query(&json!(input)).unwrap();
            assert_eq!(
                search(&rows, &[], &needle, "windows-x86_64")[0]["id"],
                "example-reader"
            );
        }
        assert_eq!(
            search(&rows, &[], "example.com", "windows-x86_64"),
            json!([])
        );
        assert_eq!(search(&rows, &[], "2.0.0", "windows-x86_64"), json!([]));
        assert!(query(&json!("😀".repeat(128))).is_ok());
        assert!(query(&json!("😀".repeat(129))).is_err());
        assert!(query(&json!({"query": "example"})).is_err());
    }

    #[test]
    fn installed_matches_saved_ids_and_commands_without_changing_profiles() {
        let records = decode_records(EXAMPLE_RECORDS.as_bytes()).unwrap();
        let profiles = BTreeMap::from([
            ("local-example".into(), "example-launcher".into()),
            ("retained-example".into(), "example-fallback".into()),
            ("edited-example".into(), "example-new-command".into()),
            ("example-reader".into(), "example-launcher".into()),
        ]);
        let bindings = bound_records(&records, &profiles);
        assert_eq!(
            installed(&bindings),
            json!([{
                "registryId": "example-reader", "customAgentId": "local-example",
                "version": "1.2.3", "distribution": "npx",
            }])
        );
        let entries = [
            "example-reader",
            "removed-reader",
            "edited-reader",
            "deleted-reader",
        ]
        .map(example_entry);
        let rows = search(&entries, &bindings, "", "windows-x86_64");
        assert_eq!(rows[0]["installedVersion"], "1.2.3");
        assert_eq!(rows[0]["customAgentId"], "local-example");
        assert_eq!(rows[0]["distributions"], json!(["binary", "npx", "uvx"]));
        assert_eq!(rows[1]["installedVersion"], Value::Null);
        assert_eq!(rows[1]["customAgentId"], "retained-example");
        assert_eq!(rows[2]["customAgentId"], Value::Null);
        assert_eq!(rows[3]["customAgentId"], Value::Null);
        assert_eq!(
            search(&entries, &bindings, "", "linux-x86_64")[0]["distributions"],
            json!(["npx", "uvx"])
        );
        assert!(decode_records(b"{}").is_err());
        assert!(
            decode_records(
                EXAMPLE_RECORDS
                    .replace("000000000001", "example")
                    .as_bytes()
            )
            .is_err()
        );
    }

    #[test]
    fn pinned_catalog_is_nonempty_and_status_stays_local() {
        let entries = catalog().unwrap();
        assert!(entries.iter().any(|entry| entry.id == "amp-acp"));
        let store = Store::memory();
        let local = json!("local");
        let remote = json!("example-remote");
        assert_eq!(
            handle(&store, "acp-registry:status", &Value::Null, Some(&local)),
            Some(Ok(json!([]))),
        );
        for channel in [
            "acp-registry:search",
            "acp-registry:installed",
            "acp-registry:status",
        ] {
            assert!(
                handle(&store, channel, &json!(""), Some(&remote))
                    .unwrap()
                    .is_err()
            );
        }
        assert!(handle(&store, "acp-registry:unknown", &Value::Null, Some(&local)).is_none());
    }
}
