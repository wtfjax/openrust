//! Ownership, identity and encrypted machine credentials for this computer's team host.

use crate::central_account::{self, Account};
use crate::host_identity::Identity;
use crate::messaging::telegram::relay::Credentials;
use crate::ob::{LOCAL_SERVER, Ob, iso};
use crate::store::{Store, now_ms};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Mutex;
use uuid::Uuid;

const STORE_ERROR: &str = "OpenRust could not save the team server.";
const CREDENTIAL_ERROR: &str = "OpenRust could not access the team server credential.";
const REGISTRATION_ERROR: &str =
    "The account service returned an invalid team server registration.";
static HOST_WRITES: Mutex<()> = Mutex::new(());

#[derive(Deserialize, Serialize)]
pub(crate) struct Host {
    id: Uuid,
    owner_membership: Uuid,
    identity: Identity,
    public_key: String,
    sealed_signing_seed: String,
    registration: Option<Registration>,
    owner: Value,
}

#[derive(Deserialize, Serialize)]
struct Registration {
    epoch: u64,
    sealed_token: String,
}

impl Host {
    fn new(identity: Identity, user: &Value) -> Result<Self, String> {
        let mut seed = [0u8; 32];
        SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| CREDENTIAL_ERROR)?;
        let key = Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| CREDENTIAL_ERROR)?;
        // RFC 8410 SubjectPublicKeyInfo for an Ed25519 key without parameters.
        let mut spki = vec![
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        spki.extend_from_slice(key.public_key().as_ref());
        let public_key = format!(
            "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
            STANDARD.encode(spki)
        );
        let sealed_signing_seed =
            crate::secret::protect(&STANDARD.encode(seed)).ok_or(CREDENTIAL_ERROR)?;
        let owner_membership = Uuid::new_v4();
        let email = user["email"]
            .as_str()
            .map(|email| crate::js::trim(email).to_lowercase())
            .filter(|email| !email.is_empty() && crate::js::len(email) <= 254)
            .ok_or("The account email is invalid for a team server.")?;
        let mut owner = json!({
            "id": owner_membership, "username": email, "email": email,
            "name": user["name"].as_str().filter(|name| crate::js::len(name) <= 120),
            "role": "owner", "createdAt": iso(now_ms()), "disabled": false,
            "online": false, "typingAgentId": null,
        });
        if user["chatColor"].is_string() {
            owner["chatColor"] = user["chatColor"].clone();
        }
        Ok(Self {
            id: Uuid::new_v4(),
            owner_membership,
            identity,
            public_key,
            sealed_signing_seed,
            registration: None,
            owner,
        })
    }

    pub(crate) fn identity(self) -> Identity {
        self.identity
    }

    pub(crate) fn status(&self, issue: Option<&str>) -> Value {
        let mut status = self.identity.status();
        status["serverId"] = json!(self.id);
        status["configured"] = json!(true);
        let issue = issue.or_else(|| {
            self.registration
                .is_none()
                .then_some("Team server registration is pending.")
        });
        status["phase"] = json!(if issue.is_some() { "error" } else { "idle" });
        status["message"] = json!(issue);
        status
    }

    pub(crate) fn presence(&self) -> Value {
        json!({ "serverId": self.id, "members": [&self.owner], "updatedAt": iso(now_ms()) })
    }

    fn register(
        &mut self,
        request: impl FnOnce(&Value) -> Result<Value, String>,
    ) -> Result<(), String> {
        let mut input = json!({
            "hostId": self.id, "ownerMembershipId": self.owner_membership,
            "name": self.identity.name, "devicePublicKey": self.public_key,
            "rotateCredential": self.registration.is_none(),
        });
        if let Some(registration) = &self.registration {
            let token = crate::secret::unprotect(&registration.sealed_token)
                .filter(|token| central_account::valid_token(token))
                .ok_or(CREDENTIAL_ERROR)?;
            input["machineToken"] = json!(token);
        }
        let response = request(&input)?;
        let epoch = response["authEpoch"]
            .as_u64()
            .filter(|epoch| (1..=9_007_199_254_740_991).contains(epoch))
            .filter(|epoch| self.registration.as_ref().is_none_or(|r| *epoch >= r.epoch))
            .ok_or(REGISTRATION_ERROR)?;
        if response["hostId"]
            .as_str()
            .and_then(|id| id.parse::<Uuid>().ok())
            != Some(self.id)
            || response["membershipId"]
                .as_str()
                .and_then(|id| id.parse::<Uuid>().ok())
                != Some(self.owner_membership)
            || response["name"].as_str() != self.identity.name.as_deref()
        {
            return Err(REGISTRATION_ERROR.into());
        }
        let sealed_token = match response.get("machineToken") {
            Some(Value::String(token)) if central_account::valid_token(token) => {
                crate::secret::protect(token).ok_or(CREDENTIAL_ERROR)?
            }
            Some(Value::Null) => self
                .registration
                .as_ref()
                .filter(|registration| registration.epoch == epoch)
                .map(|registration| registration.sealed_token.clone())
                .ok_or(REGISTRATION_ERROR)?,
            _ => return Err(REGISTRATION_ERROR.into()),
        };
        self.registration = Some(Registration {
            epoch,
            sealed_token,
        });
        Ok(())
    }
}

fn key(account: &str) -> String {
    format!("team-host:{account}")
}

fn load(db: &Connection, account: &str) -> Result<Option<Host>, String> {
    Store::setting_in(db, &key(account))
        .map_err(|_| STORE_ERROR)?
        .map(|raw| serde_json::from_str(&raw).map_err(|_| STORE_ERROR.into()))
        .transpose()
}

pub(crate) fn active(store: &Store) -> Option<Host> {
    active_binding(store).map(|(_, host)| host)
}

fn active_binding(store: &Store) -> Option<(String, Host)> {
    if !Account::enabled() {
        return None;
    }
    active_binding_in(&store.db()).ok().flatten()
}

fn active_binding_in(db: &Connection) -> Result<Option<(String, Host)>, String> {
    let Some(account) = central_account::active_id(db).map_err(|_| STORE_ERROR)? else {
        return Ok(None);
    };
    Ok(load(db, &account)?.map(|host| (account, host)))
}

pub(crate) fn account_host_id(db: &Connection) -> Result<Option<Uuid>, String> {
    Ok(active_binding_in(db)?.map(|(_, host)| host.id))
}

pub(crate) struct DirectoryHost {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) public_key: String,
}

pub(crate) fn registered_directory_host(
    db: &Connection,
    account: &str,
) -> Result<Option<DirectoryHost>, String> {
    let Some((_, host)) = active_binding_in(db)?
        .filter(|(active, host)| active == account && host.registration.is_some())
    else {
        return Ok(None);
    };
    Ok(Some(DirectoryHost {
        id: host.id,
        name: host.identity.name.ok_or(STORE_ERROR)?,
        public_key: host.public_key,
    }))
}

pub(crate) fn relay_credentials(db: &Connection) -> Option<Credentials> {
    let (_, host) = active_binding_in(db).ok()??;
    let registration = host.registration?;
    let machine_token = crate::secret::unprotect(&registration.sealed_token)
        .filter(|token| central_account::valid_token(token))?;
    Some(Credentials {
        auth_origin: central_account::service_origin(),
        host_id: host.id.to_string(),
        machine_token,
        auth_epoch: registration.epoch,
    })
}

fn save(db: &Connection, account: &str, host: &Host) -> Result<(), String> {
    let raw = serde_json::to_string(host).map_err(|_| STORE_ERROR)?;
    Store::set_setting_in(db, &key(account), &raw).map_err(|_| STORE_ERROR.into())
}

pub(crate) fn take_credential(
    db: &Connection,
    account: &str,
) -> Result<Option<(Uuid, String)>, String> {
    let Some(mut host) = load(db, account)? else {
        return Ok(None);
    };
    let Some(registration) = host.registration.take() else {
        return Ok(None);
    };
    save(db, account, &host)?;
    Ok(crate::secret::unprotect(&registration.sealed_token)
        .filter(|token| central_account::valid_token(token))
        .map(|token| (host.id, token)))
}

// Save a pending identity before the service call so a lost reply can be retried
// against the same host and device key. Never overwrite a different account's host.
fn prepare(
    store: &Store,
    account: &str,
    user: &Value,
    input: &Value,
    create: bool,
) -> Result<(Host, bool), String> {
    let mut db = store.db();
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| STORE_ERROR)?;
    let (host, register) = match load(&tx, account)? {
        None if create => (Host::new(Identity::from_config(input)?, user)?, true),
        None => return Err("Team server configuration is required.".into()),
        Some(mut host) => {
            let next = if create {
                Identity::from_config(input)?
            } else {
                host.identity.updated(input)?
            };
            if create && host.registration.is_some() && next != host.identity {
                return Err("A team server is already configured for this account.".into());
            }
            let register = host.registration.is_none() || host.identity.name != next.name;
            host.identity = next;
            (host, register)
        }
    };
    if !register || host.registration.is_none() {
        save(&tx, account, &host)?;
    }
    tx.commit().map_err(|_| STORE_ERROR)?;
    Ok((host, register))
}

pub(super) fn apply(
    store: &Store,
    user: &Value,
    input: &Value,
    create: bool,
    request: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Value, String> {
    let account = user["id"]
        .as_str()
        .ok_or("Sign in to your OpenBot account first.")?;
    let (mut host, register) = prepare(store, account, user, input, create)?;
    if register {
        if let Err(error) = host.register(request) {
            let saved = load(&store.db(), account)?.ok_or(STORE_ERROR)?;
            return Ok(saved.status(Some(&error)));
        }
        save(&store.db(), account, &host)?;
    }
    Ok(host.status(None))
}

pub(crate) fn needs_main_window(channel: &str) -> bool {
    matches!(
        channel,
        "host:configure"
            | "host:update-identity"
            | "host-admin:update-identity"
            | "host:get-presence"
            | "servers:get-presence"
            | "servers:get-presence-for"
    )
}

pub(crate) fn handle(
    ob: &Ob,
    account: Option<&Account>,
    channel: &str,
    arg: &Value,
) -> Option<Result<Value, String>> {
    let (input, create) = match channel {
        "host:configure" => (arg, true),
        "host:update-identity" => (arg, false),
        "host-admin:update-identity" if arg["serverId"].as_str() == Some(LOCAL_SERVER) => {
            (&arg["payload"], false)
        }
        _ => return None,
    };
    let _write = HOST_WRITES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let expected_account = if create {
        None
    } else {
        let Some((account, _)) = active_binding(&ob.store) else {
            return crate::host_identity::handle(ob, channel, arg);
        };
        Some(account)
    };
    // coverage-partial: host:configure — registra a identidade e a credencial com login opcional no Windows; transporte e publicação da imagem pendentes.
    // coverage-partial: host:update-identity — atualiza nome e identidade locais; publicação de logotipo e aparência na conta pendentes.
    Some((|| {
        let account =
            account.ok_or("Team server registration requires optional account sign-in.")?;
        account.with_session(&ob.store, |token, user| {
            if expected_account
                .as_deref()
                .is_some_and(|id| user["id"] != id)
            {
                return Err("The signed-in account changed while editing the team server.".into());
            }
            let status = apply(&ob.store, user, input, create, |payload| {
                account.register_team_host(token, payload)
            })?;
            let servers = crate::sidebar::servers_with_status(ob, &status);
            ob.emit_channel("host:event", status.clone());
            ob.emit_channel("servers:event", servers.clone());
            Ok(if channel == "host-admin:update-identity" {
                servers[0].clone()
            } else {
                status
            })
        })
    })())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn user(id: &str) -> Value {
        json!({ "id": id, "email": "owner@example.test", "name": "Fixture Owner", "chatColor": "#123abc" })
    }

    fn accepted(input: &Value, epoch: u64, token: Option<&str>) -> Value {
        json!({
            "hostId": input["hostId"], "membershipId": input["ownerMembershipId"],
            "name": input["name"], "authEpoch": epoch, "machineToken": token,
        })
    }

    #[test]
    fn retry_after_restart_keeps_identity_and_seals_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("team-server.db");
        let profile = user("fixture-owner");
        let input = json!({ "serverName": "Test host" });
        let store = Store::open(&path).unwrap();
        let offline = apply(&store, &profile, &input, true, |request| {
            assert_eq!(request["rotateCredential"], true);
            assert!(request.get("machineToken").is_none());
            Err("Simulated connection loss.".into())
        })
        .unwrap();
        let first = load(&store.db(), "fixture-owner").unwrap().unwrap();
        assert_eq!(offline["phase"], "error");
        assert!(first.registration.is_none());
        drop(store);

        let store = Store::open(&path).unwrap();
        let registered = apply(&store, &profile, &input, true, |request| {
            assert_eq!(request["hostId"], json!(first.id));
            assert_eq!(request["ownerMembershipId"], json!(first.owner_membership));
            assert_eq!(request["devicePublicKey"], first.public_key);
            Ok(accepted(request, 2, Some("fixture-machine-token")))
        })
        .unwrap();
        assert_eq!(registered["configured"], true);
        assert_eq!(registered["phase"], "idle");
        assert_eq!(registered["apiOnline"], false);
        assert_eq!(registered["serverId"], offline["serverId"]);
        let raw = store.setting(&key("fixture-owner")).unwrap();
        assert!(!raw.contains("fixture-machine-token"));
        assert!(!registered.to_string().contains("fixture-machine-token"));
        let saved = load(&store.db(), "fixture-owner").unwrap().unwrap();
        let seed = crate::secret::unprotect(&saved.sealed_signing_seed).unwrap();
        assert!(!raw.contains(&seed));
        let key = Ed25519KeyPair::from_seed_unchecked(&STANDARD.decode(seed).unwrap()).unwrap();
        let public_der = STANDARD
            .decode(saved.public_key.lines().nth(1).unwrap())
            .unwrap();
        assert_eq!(&public_der[12..], key.public_key().as_ref());
        let presence = saved.presence();
        assert_eq!(presence["members"][0]["online"], false);
        assert_eq!(presence["members"][0]["typingAgentId"], Value::Null);

        let renamed = apply(
            &store,
            &profile,
            &json!({"serverName": "New test host"}),
            false,
            |request| {
                assert_eq!(request["rotateCredential"], false);
                assert_eq!(request["machineToken"], "fixture-machine-token");
                Ok(accepted(request, 2, None))
            },
        )
        .unwrap();
        assert_eq!(renamed["serverName"], "New test host");
        let replayed = apply(
            &store,
            &profile,
            &json!({"serverName": "New test host"}),
            true,
            |_| panic!("An already recorded registration must not be sent again"),
        )
        .unwrap();
        assert_eq!(replayed, renamed);
    }

    #[test]
    fn rejected_identity_update_preserves_original_and_accounts_stay_separate() {
        let store = Store::memory();
        let alice = user("fixture-alice");
        let bob = user("fixture-bob");
        let input = json!({ "serverName": "Test host" });
        let register = |request: &Value| Ok(accepted(request, 1, Some("fixture-machine-token")));
        let first = apply(&store, &alice, &input, true, register).unwrap();
        let second = apply(&store, &bob, &input, true, register).unwrap();
        assert_ne!(first["serverId"], second["serverId"]);
        let raw = store.setting(&key("fixture-alice")).unwrap();
        let renamed = json!({ "serverName": "Test rename" });
        let failed = apply(&store, &alice, &renamed, false, |request| {
            let mut reply = accepted(request, 2, Some("fixture-incorrect-token"));
            reply["hostId"] = second["serverId"].clone();
            Ok(reply)
        })
        .unwrap();
        assert_eq!(failed["phase"], "error");
        assert_eq!(failed["serverName"], first["serverName"]);
        assert_eq!(store.setting(&key("fixture-alice")).unwrap(), raw);
        let db = store.db();
        let retired = take_credential(&db, "fixture-alice").unwrap().unwrap();
        assert_eq!(json!(retired.0), first["serverId"]);
        assert!(take_credential(&db, "fixture-alice").unwrap().is_none());
        assert!(
            load(&db, "fixture-bob")
                .unwrap()
                .unwrap()
                .registration
                .is_some()
        );
    }

    #[test]
    fn initial_registration_requires_a_token_and_an_unmodified_membership() {
        let store = Store::memory();
        let profile = user("fixture-owner");
        let input = json!({ "serverName": "Test host" });
        let bad = apply(&store, &profile, &input, true, |request| {
            Ok(accepted(request, 1, None))
        })
        .unwrap();
        assert_eq!(bad["phase"], "error");
        assert!(
            load(&store.db(), "fixture-owner")
                .unwrap()
                .unwrap()
                .registration
                .is_none()
        );
        let bad_member = apply(&store, &profile, &input, true, |request| {
            let mut response = accepted(request, 1, Some("fixture-machine-token"));
            response["membershipId"] = json!(Uuid::new_v4());
            Ok(response)
        })
        .unwrap();
        assert_eq!(bad_member["phase"], "error");
        assert_eq!(bad_member["serverId"], bad["serverId"]);
    }
}
