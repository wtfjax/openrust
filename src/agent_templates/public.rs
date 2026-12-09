//! Read-only access to published agent templates.

use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Value, json};
use url::Url;

use super::{
    AGENT_DESCRIPTION_LIMIT, AGENT_NAME_LIMIT, AGENT_TITLE_LIMIT, bounded, released_routine,
    required, valid_hue, valid_id,
};

const ORIGIN: &str = "https://api.openbot.run";
const SNAPSHOT_LIMIT: usize = 1_000_000;
const INVALID: &str = "The catalog returned an invalid agent template.";
const UNAVAILABLE: &str = "The public agent template catalog is unavailable.";
const NOT_FOUND: &str = "This public agent template is unavailable.";

pub(super) struct Catalog<'a> {
    pub(super) http: &'a ureq::Agent,
    pub(super) origin: &'a str,
}

pub(super) struct Avatar {
    pub(super) mime: &'static str,
    pub(super) bytes: Vec<u8>,
}

pub(super) fn client() -> ureq::Agent {
    ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .build(),
        )
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .into()
}

pub(super) fn get(id: &str) -> Result<Value, String> {
    catalog().detail(id)
}

pub(super) fn catalog() -> Catalog<'static> {
    static HTTP: OnceLock<ureq::Agent> = OnceLock::new();
    Catalog {
        http: HTTP.get_or_init(client),
        origin: ORIGIN,
    }
}

fn fetch(client: &ureq::Agent, origin: &str, id: &str) -> Result<Value, String> {
    if !valid_id(id) {
        return Err("The agent template link is invalid.".into());
    }
    let endpoint = Url::parse(&format!("{origin}/v1/agent-templates/{id}")).map_err(|_| INVALID)?;
    let bytes = download(
        client,
        &endpoint,
        "application/json",
        SNAPSHOT_LIMIT + 65_536,
    )?;
    let detail = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
    decode(&detail, &endpoint, id).ok_or_else(|| INVALID.into())
}

fn download(
    client: &ureq::Agent,
    endpoint: &Url,
    mime: &str,
    limit: usize,
) -> Result<Vec<u8>, String> {
    let mut response = client
        .get(endpoint.as_str())
        .header("Accept", mime)
        .call()
        .map_err(|_| UNAVAILABLE)?;
    match response.status().as_u16() {
        200 => {}
        404 => return Err(NOT_FOUND.into()),
        _ => return Err(UNAVAILABLE.into()),
    }
    response
        .body_mut()
        .with_config()
        .limit(limit as u64)
        .read_to_vec()
        .map_err(|_| INVALID.into())
}

impl Catalog<'_> {
    pub(super) fn detail(&self, id: &str) -> Result<Value, String> {
        fetch(self.http, self.origin, id)
    }

    pub(super) fn avatar(&self, detail: &Value) -> Result<Option<Avatar>, String> {
        if detail["avatarUrl"].is_null() {
            return Ok(None);
        }
        let id = detail["id"]
            .as_str()
            .filter(|id| valid_id(id))
            .ok_or(INVALID)?;
        let endpoint =
            Url::parse(&format!("{}/v1/agent-templates/{id}", self.origin)).map_err(|_| INVALID)?;
        let url = avatar_url(&detail["avatarUrl"], &endpoint)
            .flatten()
            .and_then(|url| Url::parse(&url).ok())
            .ok_or(INVALID)?;
        let bytes = download(
            self.http,
            &url,
            "image/*",
            crate::agent_duplicate::AVATAR_BYTES,
        )?;
        let mime = ["image/png", "image/jpeg", "image/webp"]
            .into_iter()
            .find(|mime| crate::agent_duplicate::valid_image(mime, &bytes))
            .ok_or("The template avatar is invalid.")?;
        Ok(Some(Avatar { mime, bytes }))
    }

    pub(super) fn skill_version(&self, reference: &Value) -> Result<(Value, Vec<u8>), String> {
        let id = catalog_key(&reference["skillId"]).ok_or(INVALID)?;
        let version_id = catalog_key(&reference["versionId"]).ok_or(INVALID)?;
        let endpoint = Url::parse(&format!(
            "{}/v1/skills/{id}/versions/{version_id}",
            self.origin
        ))
        .map_err(|_| INVALID)?;
        let metadata = download(self.http, &endpoint, "application/json", 1_200_000)?;
        let detail: Value = serde_json::from_slice(&metadata).map_err(|_| INVALID)?;
        if detail["id"] != id
            || detail["versionId"] != version_id
            || detail["version"] != reference["version"]
            || !detail["version"]
                .as_u64()
                .is_some_and(|version| version > 0)
            || detail["slug"] != reference["slug"]
            || !valid_slug(&detail["slug"])
            || required(&detail["name"], 80).is_none()
            || required(&detail["description"], 1024).is_none()
            || !detail["bundleSha256"].as_str().is_some_and(|hash| {
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            })
        {
            return Err("The skill catalog returned a different or invalid version.".into());
        }
        let url = Url::parse(&format!("{endpoint}/content")).map_err(|_| INVALID)?;
        let bytes = download(self.http, &url, "application/zip", 10 * 1024 * 1024)?;
        Ok((detail, bytes))
    }
}

fn catalog_key(value: &Value) -> Option<&str> {
    required(value, 128).filter(|id| {
        !id.starts_with("local-skill-")
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    })
}

fn valid_slug(value: &Value) -> bool {
    value.as_str().is_some_and(|slug| {
        slug.len() <= 64
            && slug
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && slug
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    })
}

fn decode(detail: &Value, endpoint: &Url, id: &str) -> Option<Value> {
    if detail.to_string().len() > SNAPSHOT_LIMIT
        || detail["id"].as_str()? != id
        || !valid_hue(detail.get("avatarHue")?)
        || detail
            .get("cardUrl")
            .is_some_and(|value| !value.is_null() && !value.is_string())
    {
        return None;
    }
    let name = required(&detail["name"], AGENT_NAME_LIMIT)?;
    let title = bounded(&detail["title"], AGENT_TITLE_LIMIT)?;
    let description = required(&detail["description"], AGENT_DESCRIPTION_LIMIT)?;
    let seed = detail["avatarSeed"]
        .as_str()
        .filter(|seed| crate::ob::valid_seed(seed))?;
    let creator = detail["creatorName"].as_str()?;
    let updated_at = detail["updatedAt"].as_str()?;
    let avatar = avatar_url(detail.get("avatarUrl")?, endpoint)?;
    let source_skills = detail["skills"]
        .as_array()
        .filter(|skills| skills.len() <= 32)?;
    let skills = source_skills
        .iter()
        .map(skill)
        .collect::<Option<Vec<_>>>()?;
    if skills
        .iter()
        .filter(|skill| skill["kind"] == "embedded")
        .count()
        > 10
    {
        return None;
    }
    let source_routines = detail["routines"]
        .as_array()
        .filter(|routines| routines.len() <= 64)?;
    let routines: Vec<_> = source_routines
        .iter()
        .map(|routine| {
            released_routine(routine).then(|| {
                json!({
                    "name": routine["name"],
                    "instruction": routine["instruction"],
                    "active": routine["active"],
                    "schedule": routine["schedule"],
                })
            })
        })
        .collect::<Option<_>>()?;
    let mut snapshot = json!({
        "name": crate::js::trim(name), "title": crate::js::trim(title),
        "description": crate::js::trim(description), "avatarSeed": seed,
        "avatarHue": detail["avatarHue"], "skills": skills, "routines": routines,
    });
    snapshot["skills"].as_array_mut()?.retain(|skill| {
        skill["kind"] != "embedded"
            || !skill["slug"]
                .as_str()
                .is_some_and(crate::skills::managed_skill_slug)
    });
    snapshot["id"] = json!(id);
    snapshot["avatarUrl"] = json!(avatar);
    snapshot["creatorName"] = json!(creator);
    snapshot["updatedAt"] = json!(updated_at);
    (snapshot.to_string().len() <= SNAPSHOT_LIMIT).then_some(snapshot)
}

fn skill(value: &Value) -> Option<Value> {
    let kind = value["kind"].as_str()?;
    let slug = value["slug"].as_str()?;
    match kind {
        "marketplace" => Some(json!({
            "kind": kind, "slug": slug, "name": value["name"].as_str()?,
            "skillId": value["skillId"].as_str()?, "versionId": value["versionId"].as_str()?,
            "version": value["version"].as_number()?,
        })),
        "embedded" if valid_slug(&value["slug"]) => Some(json!({
            "kind": kind, "slug": slug, "name": required(&value["name"], 80)?,
            "markdown": required(&value["markdown"], 65_536)?,
        })),
        _ => None,
    }
}

fn avatar_url(value: &Value, endpoint: &Url) -> Option<Option<String>> {
    if value.is_null() {
        return Some(None);
    }
    let avatar = endpoint.join(value.as_str()?).ok()?;
    (avatar.origin() == endpoint.origin()
        && avatar.path() == format!("{}/avatar", endpoint.path())
        && avatar.username().is_empty()
        && avatar.password().is_none()
        && avatar.fragment().is_none())
    .then(|| Some(avatar.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    const ID: &str = "Abcdefghijklmnopq-1234";
    const PATH: &str = "/v1/agent-templates/Abcdefghijklmnopq-1234";

    fn example() -> Value {
        json!({
            "id": ID, "name": "  Example Agent  ", "title": "  Tester  ",
            "description": "  Synthetic template  ", "avatarSeed": "test:agent",
            "avatarHue": 215, "avatarUrl": format!("{PATH}/avatar?v=3"),
            "creatorName": "Example author", "updatedAt": "2026-01-01T00:00:00.000Z",
            "cardUrl": format!("{PATH}/card?v=3"),
            "skills": [
                {"kind": "embedded", "slug": "notes", "name": "Notes", "markdown": "Synthetic notes", "extra": "omit"},
                {"kind": "embedded", "slug": "openbot-data", "name": "Data", "markdown": "Managed fixture"},
                {"kind": "marketplace", "slug": "catalog-skill", "name": "Example skill", "skillId": "skill", "versionId": "rev", "version": 2},
            ],
            "routines": [{
                "name": "Example routine", "instruction": "Read a fixture", "active": false,
                "schedule": {"kind": "daily", "time": "09:00"}, "extra": "omit",
            }],
        })
    }

    #[test]
    fn reads_the_public_contract_without_authorization() {
        let fixture = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let origin = format!("http://{}", fixture.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut socket, _) = fixture.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = String::new();
            let mut reader = BufReader::new(&socket);
            assert!(reader.read_line(&mut request).unwrap() > 0);
            assert_eq!(request.trim_end(), format!("GET {PATH} HTTP/1.1"));
            loop {
                request.clear();
                assert!(reader.read_line(&mut request).unwrap() > 0);
                if request == "\r\n" {
                    break;
                }
                assert!(!request.to_ascii_lowercase().starts_with("authorization:"));
            }
            let body = example().to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let detail = fetch(&client(), &origin, ID).unwrap();
        server.join().unwrap();
        assert_eq!(detail["name"], "Example Agent");
        assert_eq!(detail["description"], "Synthetic template");
        assert_eq!(detail["avatarUrl"], format!("{origin}{PATH}/avatar?v=3"));
        assert!(detail.get("cardUrl").is_none());
        assert_eq!(detail["skills"].as_array().unwrap().len(), 2);
        assert_eq!(detail["skills"][1]["versionId"], "rev");
        assert!(detail["skills"][0].get("extra").is_none());
        assert!(detail["routines"][0].get("extra").is_none());
    }

    #[test]
    fn rejects_mismatched_ids_invalid_routines_and_external_avatar_addresses() {
        let endpoint = Url::parse(&format!("{ORIGIN}{PATH}")).unwrap();
        let mut detail = example();
        detail["id"] = json!("not the requested id");
        assert!(decode(&detail, &endpoint, ID).is_none());
        let mut detail = example();
        detail["routines"][0]["schedule"] =
            json!({"kind":"once","date":"2026-01-01","time":"09:00"});
        assert!(decode(&detail, &endpoint, ID).is_none());
        let mut detail = example();
        detail["avatarUrl"] = json!("https://unrelated.invalid/avatar");
        assert!(decode(&detail, &endpoint, ID).is_none());
        assert!(fetch(&client(), ORIGIN, "invalid/id").is_err());
    }
}
