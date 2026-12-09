//! Local identity for the server sidebar and settings. Store the logo and its
//! metadata in the same SQLite transaction as the name and appearance.

use crate::local_avatar::{AvatarResponse, LocalAvatar};
use crate::ob::{LOCAL_SERVER, Ob, iso};
use crate::store::{Store, now_ms};
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Mutex;

const KEY: &str = "host-identity";
const LOGO_PATH: &str = "/server/logo";
const NAME_MIN: usize = 6;
const NAME_MAX: usize = 32;
// Local branding does not configure a team host.
const TEAM_SERVER_ID: Option<&str> = None;

// Publish changes in commit order when both IPC entry points update this host.
static WRITES: Mutex<()> = Mutex::new(());

#[derive(Default, Deserialize, PartialEq, Serialize)]
pub(crate) struct Identity {
    pub(crate) name: Option<String>,
    logo: Option<LocalAvatar>,
    pub(crate) appearance: Option<Appearance>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub(crate) struct Appearance {
    shape: String,
    color: Option<String>,
}

struct Change {
    name: Option<String>,
    logo: Option<Option<LocalAvatar>>,
    appearance: Option<Option<Appearance>>,
}

impl Identity {
    pub(crate) fn logo_url(&self) -> Option<String> {
        self.logo.as_ref().map(|logo| logo.url(LOGO_PATH))
    }

    pub(crate) fn status(&self) -> Value {
        json!({
            "phase": "unconfigured", "configured": false, "enabledOnLaunch": false,
            "serverId": TEAM_SERVER_ID, "serverName": self.name, "logoUrl": self.logo_url(),
            "appearance": self.appearance, "apiUrl": Value::Null, "apiOnline": false,
            "remoteDesktopReady": false, "remoteDesktopScreenRecordingDenied": false,
            "remoteDesktopNeedsX11Session": false, "remoteDesktopUnattended": false,
            "remoteDesktopActiveSessions": 0, "remoteDesktopMaxSessions": 0,
            "message": Value::Null,
        })
    }

    pub(crate) fn from_config(input: &Value) -> Result<Self, String> {
        let input = input.as_object().ok_or("Host configuration is required.")?;
        let name = parse_name(input.get("serverName").unwrap_or(&Value::Null))?;
        let logo = input
            .get("logo")
            .filter(|logo| !logo.is_null())
            .map(LocalAvatar::from_ipc)
            .transpose()?;
        Ok(Self {
            name: Some(name),
            logo,
            appearance: None,
        })
    }

    pub(crate) fn updated(&self, input: &Value) -> Result<Self, String> {
        Ok(Change::parse(input)?.apply(self))
    }
}

fn parse_name(value: &Value) -> Result<String, String> {
    let raw = value
        .as_str()
        .filter(|s| !crate::js::trim(s).is_empty())
        .ok_or("serverName is required.")?;
    if crate::js::len(raw) > NAME_MAX {
        return Err("serverName is too long.".into());
    }
    let name = crate::js::trim(raw);
    if crate::js::len(name) < NAME_MIN {
        return Err(format!(
            "Server name must contain at least {NAME_MIN} characters."
        ));
    }
    Ok(name.to_owned())
}

fn parse_appearance(value: &Value) -> Result<Appearance, String> {
    const INVALID: &str = "Invalid server appearance.";
    let shape = value["shape"].as_str().ok_or(INVALID)?;
    if !matches!(
        shape,
        "squircle"
            | "cercle"
            | "galet"
            | "capsule"
            | "carre"
            | "losange"
            | "triangle"
            | "pentagone"
            | "hexagone"
            | "nuage"
    ) {
        return Err(INVALID.into());
    }
    let color = match value.get("color") {
        Some(Value::Null) => None,
        Some(Value::String(color))
            if color.len() == 7
                && color.starts_with('#')
                && color.as_bytes()[1..]
                    .iter()
                    .all(|&byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            Some(color.clone())
        }
        _ => return Err(INVALID.into()),
    };
    Ok(Appearance {
        shape: shape.to_owned(),
        color,
    })
}

impl Change {
    fn parse(value: &Value) -> Result<Self, String> {
        let input = value.as_object().ok_or("Host identity is required.")?;
        let name = input.get("serverName").map(parse_name).transpose()?;
        let logo = input
            .get("logo")
            .map(|value| {
                if value.is_null() {
                    Ok(None)
                } else {
                    LocalAvatar::from_ipc(value).map(Some)
                }
            })
            .transpose()?;
        let appearance = input
            .get("appearance")
            .map(|value| {
                if value.is_null() {
                    Ok(None)
                } else {
                    parse_appearance(value).map(Some)
                }
            })
            .transpose()?;
        if name.is_none() && logo.is_none() && appearance.is_none() {
            return Err("A host identity change is required.".into());
        }
        Ok(Self {
            name,
            logo,
            appearance,
        })
    }

    fn apply(self, current: &Identity) -> Identity {
        Identity {
            name: self.name.or_else(|| current.name.clone()),
            logo: self.logo.unwrap_or_else(|| current.logo.clone()),
            appearance: self
                .appearance
                .unwrap_or_else(|| current.appearance.clone()),
        }
    }
}

fn load(db: &Connection) -> Result<Identity, String> {
    let saved = Store::setting_in(db, KEY).map_err(|error| error.to_string())?;
    saved
        .map(|value| serde_json::from_str(&value))
        .transpose()
        .map(|identity| identity.unwrap_or_default())
        .map_err(|error| error.to_string())
}

pub(crate) fn local(store: &Store) -> Identity {
    load(&store.db()).unwrap_or_default()
}

fn persist(store: &Store, change: Change) -> Result<(Identity, bool), String> {
    let mut connection = store.db();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    let current = load(&transaction)?;
    let next = change.apply(&current);
    let changed = current != next;
    if changed {
        let json = serde_json::to_string(&next).map_err(|error| error.to_string())?;
        Store::set_setting_in(&transaction, KEY, &json).map_err(|error| error.to_string())?;
    }
    transaction.commit().map_err(|error| error.to_string())?;
    Ok((next, changed))
}

pub(crate) fn serve_logo(store: &Store, uri: &str) -> Option<AvatarResponse> {
    LocalAvatar::serve(uri, LOGO_PATH, || {
        crate::team_host::active(store)
            .map(crate::team_host::Host::identity)
            .unwrap_or_else(|| local(store))
            .logo
    })
}

pub(crate) fn status(store: &Store) -> Value {
    crate::team_host::active(store)
        .map(|host| host.status(None))
        .unwrap_or_else(|| local(store).status())
}

pub(crate) fn presence(store: &Store) -> Value {
    crate::team_host::active(store)
        .map(|host| host.presence())
        .unwrap_or_else(
            || json!({ "serverId": TEAM_SERVER_ID, "members": [], "updatedAt": iso(now_ms()) }),
        )
}

fn update(ob: &Ob, input: &Value, admin: bool) -> Result<Value, String> {
    let change = Change::parse(input)?;
    let _write = WRITES.lock().unwrap_or_else(|error| error.into_inner());
    let (identity, changed) = persist(&ob.store, change)?;
    let status = identity.status();
    let servers = crate::sidebar::servers_with_status(ob, &status);
    if changed {
        ob.emit_channel("host:event", status.clone());
        ob.emit_channel("servers:event", servers.clone());
    }
    Ok(if admin { servers[0].clone() } else { status })
}

pub(crate) fn handle(ob: &Ob, channel: &str, arg: &Value) -> Option<Result<Value, String>> {
    Some(match channel {
        "host:get-status" => Ok(status(&ob.store)),
        // coverage-partial: host:get-presence — proprietário registrado e desconectado; sessões e digitação dependem do transporte de equipe.
        "host:get-presence" => Ok(presence(&ob.store)),
        "host:update-identity" => update(ob, arg, false),
        // coverage-partial: host-admin:update-identity — servidor local; atualização de servidores remotos depende da hospedagem.
        "host-admin:update-identity" => match arg.get("serverId").and_then(Value::as_str) {
            Some(LOCAL_SERVER) => update(ob, &arg["payload"], true),
            Some(id) if !crate::js::trim(id).is_empty() => {
                Err("Server identity updates are only available for the local server.".into())
            }
            _ => Err("serverId is required.".into()),
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_duplicate::AVATAR_BYTES;
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::sync::Arc;

    // A one-pixel PNG, encoded as the webview's Uint8Array adapter sends it.
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAADUlEQVR4AQECAP3/AH8AgQCAfEtsowAAAABJRU5ErkJggg==";

    fn logo() -> Value {
        json!({ "mimeType": "image/png", "bytes": { "__openrustBytes": PNG } })
    }

    #[test]
    fn updates_both_ipcs_and_emits_exact_snapshots() {
        let store = Arc::new(Store::memory());
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let runtime = crate::runtime::Runtime::start(store.clone(), Arc::new(|_| {}));
        let ob = Ob::new(
            store,
            runtime,
            Arc::new(move |channel, value| {
                captured.lock().unwrap().push((channel.to_owned(), value));
            }),
        );
        let request = |channel, data| handle(&ob, channel, &data).unwrap();
        let assert_unconfigured_presence = || {
            let before = iso(now_ms());
            let snapshot = request("host:get-presence", Value::Null).unwrap();
            let after = iso(now_ms());
            let updated_at = snapshot["updatedAt"].as_str().unwrap();
            assert!(before.as_str() <= updated_at && updated_at <= after.as_str());
            assert_eq!(
                snapshot,
                json!({ "serverId": null, "members": [], "updatedAt": updated_at }),
            );
        };
        assert_unconfigured_presence();
        assert!(events.lock().unwrap().is_empty());
        assert_eq!(crate::sidebar::servers(&ob)[0]["name"], "Local");
        assert_eq!(
            request("host:get-status", Value::Null).unwrap()["serverName"],
            Value::Null
        );

        let appearance = json!({ "shape": "hexagone", "color": "#a0b9ff" });
        let status = request(
            "host:update-identity",
            json!({
                "serverName": "  Meu servidor  ", "logo": logo(), "appearance": appearance
            }),
        )
        .unwrap();
        let list = crate::sidebar::servers(&ob);
        assert_eq!(status, request("host:get-status", Value::Null).unwrap());
        assert_eq!(status["configured"], false);
        assert_eq!(list[0]["name"], "Meu servidor");
        assert_eq!(list[0]["appearance"], appearance);
        assert_eq!(list[0]["logoUrl"], status["logoUrl"]);
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                ("host:event".to_owned(), status),
                ("servers:event".to_owned(), list.clone())
            ]
        );
        events.lock().unwrap().clear();
        assert_unconfigured_presence();
        assert!(events.lock().unwrap().is_empty());

        for data in [
            json!({ "serverId": "remote", "payload": { "logo": null } }),
            json!({ "logo": null }),
        ] {
            assert!(request("host-admin:update-identity", data).is_err());
        }
        assert!(request("host:update-identity", json!({
            "serverName": "Outro servidor", "appearance": { "shape": "unknown", "color": null }
        })).is_err());
        assert_eq!(crate::sidebar::servers(&ob), list);
        let repeated = request(
            "host-admin:update-identity",
            json!({
                "serverId": "local", "payload": { "logo": logo() }
            }),
        )
        .unwrap();
        assert_eq!(repeated, list[0]);
        assert!(events.lock().unwrap().is_empty());

        let cleared = request(
            "host-admin:update-identity",
            json!({
                "serverId": "local", "payload": { "logo": null, "appearance": null }
            }),
        )
        .unwrap();
        assert_eq!(cleared["name"], "Meu servidor");
        assert!(cleared["logoUrl"].is_null());
        assert!(cleared["appearance"].is_null());
        assert_eq!(crate::sidebar::servers(&ob), json!([cleared]));
        assert_eq!(events.lock().unwrap().len(), 2);
    }

    #[test]
    fn validates_names_appearance_and_image_bytes() {
        for input in [
            json!(null),
            json!({}),
            json!({ "serverName": null }),
            json!({ "serverName": " abc " }),
            json!({ "serverName": "😀".repeat(17) }),
            json!({ "appearance": { "shape": "cercle" } }),
            json!({ "appearance": { "shape": "cercle", "color": "#A0B9FF" } }),
            json!({ "logo": { "mimeType": "image/jpeg", "bytes": { "__openrustBytes": PNG } } }),
            json!({ "logo": { "mimeType": "image/png", "bytes": { "__openrustBytes": "not base64" } } }),
        ] {
            assert!(Change::parse(&input).is_err(), "{input}");
        }
        assert!(Change::parse(&json!({ "serverName": "😀".repeat(16) })).is_ok());
        assert!(
            Change::parse(&json!({ "appearance": { "shape": "cercle", "color": null } })).is_ok()
        );
        let mut bytes = STANDARD.decode(PNG).unwrap();
        bytes.resize(AVATAR_BYTES + 1, 0);
        assert!(Change::parse(&json!({
            "logo": { "mimeType": "image/png", "bytes": { "__openrustBytes": STANDARD.encode(bytes) } },
        })).is_err());
    }

    #[test]
    fn rolls_back_identity_if_the_database_rejects_the_update() {
        let store = Store::memory();
        let initial =
            Change::parse(&json!({ "serverName": "Server one", "logo": logo() })).unwrap();
        let (original, _) = persist(&store, initial).unwrap();
        store
            .db()
            .execute_batch(
                "CREATE TEMP TRIGGER reject_identity BEFORE UPDATE ON settings
             BEGIN SELECT RAISE(ABORT, 'test write failure'); END;",
            )
            .unwrap();
        let change = Change::parse(&json!({ "serverName": "Server two", "logo": null })).unwrap();
        assert!(persist(&store, change).is_err());
        assert_eq!(local(&store).status(), original.status());
    }

    #[test]
    fn reopens_the_database_and_serves_only_the_current_logo() {
        let path =
            std::env::temp_dir().join(format!("openrust-identity-{}.db", uuid::Uuid::new_v4()));
        {
            let store = Store::open(&path).unwrap();
            let initial = Change::parse(&json!({
                "serverName": "Server one", "logo": logo(),
                "appearance": { "shape": "galet", "color": null }
            }))
            .unwrap();
            persist(&store, initial).unwrap();
        }
        {
            let store = Store::open(&path).unwrap();
            let identity = local(&store);
            assert_eq!(identity.status()["serverName"], "Server one");
            assert_eq!(
                identity.status()["appearance"],
                json!({ "shape": "galet", "color": null })
            );
            let url = identity.logo_url().unwrap();
            assert_eq!(
                serve_logo(&store, &url),
                Some((200, Some("image/png".into()), STANDARD.decode(PNG).unwrap()))
            );
            assert_eq!(
                serve_logo(&store, &url.replace("?v=", "?v=old")),
                Some((404, None, b"Not found".to_vec()))
            );
            let remove_logo = Change::parse(&json!({ "logo": null })).unwrap();
            persist(&store, remove_logo).unwrap();
            assert_eq!(
                serve_logo(&store, &url),
                Some((404, None, b"Not found".to_vec()))
            );
        }
        std::fs::remove_file(path).unwrap();
    }
}
