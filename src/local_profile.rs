//! Preferences for the local desktop account, stored separately from server branding.

use crate::local_avatar::{AvatarResponse, LocalAvatar};
use crate::store::Store;
use icu_normalizer::ComposingNormalizer;
use regex::Regex;
use rusqlite::{Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{LazyLock, Mutex};
use unicode_segmentation::UnicodeSegmentation;

const KEY: &str = "local-profile";
const AVATAR_PATH: &str = "/account/local";
const NAME_UNITS_MAX: usize = 120;
const NAME_MIN: usize = 3;
const NAME_MAX: usize = 20;

static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\p{Zs}+").unwrap());
static UNSAFE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]").unwrap());
static JOINER_NEIGHBOR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\p{L}\p{M}\p{N}\p{S}]").unwrap());

// Keep account event delivery in the same order as successful writes.
static WRITES: Mutex<()> = Mutex::new(());

#[derive(Default, Deserialize, Serialize)]
struct Profile {
    name: Option<String>,
    avatar: Option<LocalAvatar>,
    chat_color: Option<String>,
}

enum Change {
    Name(String),
    Avatar(Option<LocalAvatar>),
    ChatColor(Option<String>),
}

impl Change {
    fn apply(self, profile: &mut Profile) {
        match self {
            Self::Name(name) => profile.name = Some(name),
            Self::Avatar(avatar) => profile.avatar = avatar,
            Self::ChatColor(color) => profile.chat_color = color,
        }
    }
}

fn joiner_neighbor(character: char) -> bool {
    JOINER_NEIGHBOR.is_match(character.encode_utf8(&mut [0; 4]))
}

fn parse_name(input: &Value) -> Result<String, String> {
    let raw = input
        .as_str()
        .filter(|value| !crate::js::trim(value).is_empty())
        .ok_or("name is required.")?;
    if crate::js::len(raw) > NAME_UNITS_MAX {
        return Err("name is too long.".into());
    }
    let unsafe_character = UNSAFE.find_iter(raw).any(|found| {
        let joiner = matches!(found.as_str(), "\u{200c}" | "\u{200d}");
        !(joiner
            && raw[..found.start()]
                .chars()
                .next_back()
                .is_some_and(joiner_neighbor)
            && raw[found.end()..]
                .chars()
                .next()
                .is_some_and(joiner_neighbor))
    });
    let normalized = ComposingNormalizer::new_nfc().normalize(raw);
    let spaced = SPACES.replace_all(&normalized, " ");
    let name = crate::js::trim(&spaced);
    if unsafe_character
        || !(NAME_MIN..=NAME_MAX).contains(&name.graphemes(true).count())
        || crate::js::len(name) > NAME_UNITS_MAX
    {
        return Err(format!(
            "name must contain {NAME_MIN} to {NAME_MAX} safe characters."
        ));
    }
    Ok(name.to_owned())
}

fn parse_chat_color(input: &Value) -> Result<Option<String>, String> {
    match input {
        Value::Null => Ok(None),
        Value::String(color)
            if color.len() == 7
                && color.starts_with('#')
                && color.as_bytes()[1..]
                    .iter()
                    .all(|&byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            Ok(Some(color.clone()))
        }
        _ => Err("chatColor must be null or a lower-case #rrggbb color.".into()),
    }
}

impl Profile {
    fn state(&self) -> Value {
        let name = self.name.clone().unwrap_or_else(|| {
            std::env::var("USERNAME")
                .or_else(|_| std::env::var("USER"))
                .unwrap_or_else(|_| "Você".into())
        });
        let avatar_url = self.avatar.as_ref().map(|avatar| avatar.url(AVATAR_PATH));
        json!({
            "status": "signed_in",
            "user": {
                "id": "local", "email": "", "name": name, "avatarUrl": avatar_url,
                "analyticsEnabled": false, "chatColor": self.chat_color,
            },
        })
    }
}

fn load(db: &Connection) -> Result<Profile, String> {
    let stored = Store::setting_in(db, KEY).map_err(|error| error.to_string())?;
    stored
        .map(|value| serde_json::from_str(&value))
        .transpose()
        .map(|profile| profile.unwrap_or_default())
        .map_err(|error| error.to_string())
}

fn persist(store: &Store, change: Change) -> Result<Value, String> {
    let mut connection = store.db();
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| error.to_string())?;
    let mut profile = load(&transaction)?;
    change.apply(&mut profile);
    let stored = serde_json::to_string(&profile).map_err(|error| error.to_string())?;
    Store::set_setting_in(&transaction, KEY, &stored).map_err(|error| error.to_string())?;
    transaction.commit().map_err(|error| error.to_string())?;
    Ok(profile.state())
}

pub(crate) fn serve_avatar(store: &Store, uri: &str) -> Option<AvatarResponse> {
    LocalAvatar::serve(uri, AVATAR_PATH, || load(&store.db()).ok()?.avatar)
}

pub(crate) fn handle(
    store: &Store,
    channel: &str,
    payload: &Value,
    emit: impl FnOnce(&str, Value),
) -> Option<Result<Value, String>> {
    let change = match channel {
        "auth:get-state" | "auth:retry" | "auth:logout" => {
            return Some(Ok(load(&store.db()).unwrap_or_default().state()));
        }
        "auth:update-name" => parse_name(payload).map(Change::Name),
        "auth:update-avatar" if payload.is_null() => Ok(Change::Avatar(None)),
        "auth:update-avatar" => {
            LocalAvatar::from_ipc(payload).map(|avatar| Change::Avatar(Some(avatar)))
        }
        "auth:update-chat-color" => parse_chat_color(payload).map(Change::ChatColor),
        _ => return None,
    };
    Some(change.and_then(|change| {
        let _write = WRITES.lock().unwrap_or_else(|error| error.into_inner());
        let state = persist(store, change)?;
        emit("auth:event", state.clone());
        Ok(state)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine, engine::general_purpose::STANDARD};

    fn fixtures() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/local-profile.json")).unwrap()
    }

    fn avatar(fixture: &Value) -> Value {
        json!({ "mimeType": "image/png", "bytes": { "__openrustBytes": fixture["png"] } })
    }

    fn request(store: &Store, channel: &str, input: &Value) -> Result<Value, String> {
        handle(store, channel, input, |_, _| {}).unwrap()
    }

    #[test]
    fn matches_the_upstream_name_color_and_image_fixtures() {
        let fixture = fixtures();
        for pair in fixture["names"].as_array().unwrap() {
            assert_eq!(
                parse_name(&pair[0]).ok().as_deref(),
                pair[1].as_str(),
                "{}",
                pair[0]
            );
        }
        for pair in fixture["colors"].as_array().unwrap() {
            assert_eq!(
                parse_chat_color(&pair[0]).is_ok(),
                pair[1] == true,
                "{}",
                pair[0]
            );
        }
        assert!(parse_name(&json!(" ".repeat(120) + "Ana")).is_err());
        assert!(parse_name(&Value::Null).is_err());
        assert!(LocalAvatar::from_ipc(&avatar(&fixture)).is_ok());
        assert!(
            LocalAvatar::from_ipc(&json!({
                "mimeType": "image/jpeg", "bytes": { "__openrustBytes": fixture["png"] },
            }))
            .is_err()
        );
    }

    #[test]
    fn broadcasts_the_full_state_after_a_successful_update() {
        let store = Store::memory();
        let fixture = fixtures();
        let expected = &fixture["account"];
        let initial = &fixture["names"][0][0];
        request(&store, "auth:update-name", initial).unwrap();
        let mut delivered = None;
        let result = handle(
            &store,
            "auth:update-chat-color",
            &expected["user"]["chatColor"],
            |event, state| delivered = Some((event.to_owned(), state)),
        )
        .unwrap()
        .unwrap();
        assert_eq!(&result, expected);
        assert_eq!(delivered, Some(("auth:event".to_owned(), expected.clone())));
        for channel in ["auth:get-state", "auth:retry", "auth:logout"] {
            assert_eq!(&request(&store, channel, &Value::Null).unwrap(), expected);
        }
    }

    #[test]
    fn invalid_or_rejected_writes_keep_the_profile_without_an_event() {
        let store = Store::memory();
        let initial = request(&store, "auth:update-name", &json!("Ana Silva")).unwrap();
        assert!(
            handle(
                &store,
                "auth:update-chat-color",
                &json!("#ABCDEF"),
                |_, _| {
                    panic!("invalid color emitted an event");
                }
            )
            .unwrap()
            .is_err()
        );
        store
            .db()
            .execute_batch(
                "CREATE TEMP TRIGGER reject_profile BEFORE UPDATE ON settings
             BEGIN SELECT RAISE(ABORT, 'test write failure'); END;",
            )
            .unwrap();
        assert!(
            handle(&store, "auth:update-name", &json!("Outro Nome"), |_, _| {
                panic!("failed write emitted an event");
            })
            .unwrap()
            .is_err()
        );
        assert_eq!(
            request(&store, "auth:get-state", &Value::Null).unwrap(),
            initial
        );
    }

    #[test]
    fn profile_and_avatar_survive_reopening_independently_of_the_server() {
        let fixture = fixtures();
        let path =
            std::env::temp_dir().join(format!("openrust-profile-{}.db", uuid::Uuid::new_v4()));
        let host_record = json!({ "name": "Servidor local", "logo": null, "appearance": null });
        let updated;
        {
            let store = Store::open(&path).unwrap();
            store.set_setting("host-identity", &host_record.to_string());
            request(&store, "auth:update-name", &json!("João Silva")).unwrap();
            request(&store, "auth:update-chat-color", &json!("#a0b9ff")).unwrap();
            updated = request(&store, "auth:update-avatar", &avatar(&fixture)).unwrap();
        }
        {
            let store = Store::open(&path).unwrap();
            assert_eq!(
                request(&store, "auth:get-state", &Value::Null).unwrap(),
                updated
            );
            let url = updated["user"]["avatarUrl"].as_str().unwrap();
            let png = STANDARD.decode(fixture["png"].as_str().unwrap()).unwrap();
            assert_eq!(
                serve_avatar(&store, url),
                Some((200, Some("image/png".into()), png))
            );
            assert!(crate::host_identity::serve_logo(&store, url).is_none());
            assert_eq!(
                crate::host_identity::local(&store).name.as_deref(),
                Some("Servidor local")
            );
            let cleared = request(&store, "auth:update-avatar", &Value::Null).unwrap();
            assert_eq!(&cleared, &fixture["account"]);
            assert_eq!(serve_avatar(&store, url).unwrap().0, 404);
            let cleared = request(&store, "auth:update-chat-color", &Value::Null).unwrap();
            assert_eq!(cleared["user"]["name"], "João Silva");
            assert_eq!(cleared["user"]["chatColor"], Value::Null);
            assert_eq!(
                store.setting("host-identity"),
                Some(host_record.to_string())
            );
        }
        std::fs::remove_file(path).unwrap();
    }
}
