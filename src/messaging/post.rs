use crate::messaging::{USER_AGENT, http_agent, snowflake};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;

const MESSAGE_LIMIT: usize = 2_000;

pub(super) fn chunks(text: &str) -> impl Iterator<Item = &str> {
    chunks_with_limit(text, MESSAGE_LIMIT)
}

pub(super) fn chunks_with_limit(mut text: &str, limit: usize) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut units = 0;
        let mut word = None;
        let mut line = None;
        for (index, ch) in text.char_indices() {
            units += ch.len_utf16();
            if units > limit {
                let (chunk, rest) = text.split_at(line.or(word).unwrap_or(index));
                text = rest;
                return Some(chunk);
            }
            if units >= limit / 2 {
                if ch == '\n' {
                    line = Some(index + 1);
                } else if ch.is_whitespace() {
                    word = Some(index + ch.len_utf8());
                }
            }
        }
        Some(std::mem::take(&mut text))
    })
    .filter(|chunk| !chunk.trim().is_empty())
}

fn nonce(message: &str, index: usize) -> String {
    let digest = Sha256::digest(format!("{message}:{index}").as_bytes());
    URL_SAFE_NO_PAD.encode(&digest[..16])
}

pub(super) struct Target<'a> {
    pub workspace: &'a str,
    pub channel: &'a str,
    pub parent: Option<&'a str>,
}

#[derive(Clone, Copy)]
pub(super) enum Failure {
    Connection,
    Refused,
    Uncertain,
}

pub(super) fn message(
    api: &str,
    target: Target<'_>,
    key: &str,
    index: usize,
    chunk: &str,
    credential: impl Fn() -> Option<String>,
) -> Result<String, Failure> {
    if !snowflake(target.channel)
        || !snowflake(target.workspace)
        || target.parent.is_some_and(|parent| !snowflake(parent))
    {
        return Err(Failure::Refused);
    }
    let mut body = json!({
        "content": chunk,
        "allowed_mentions": {"parse": [], "replied_user": false},
        "nonce": nonce(key, index),
        "enforce_nonce": true,
    });
    if let Some(parent) = target.parent {
        body["message_reference"] = json!({
            "guild_id": target.workspace, "channel_id": target.channel,
            "message_id": parent, "fail_if_not_exists": true,
        });
    }
    let body = body.to_string();
    let agent = http_agent();
    for attempt in 0..=2 {
        let token = credential().ok_or(Failure::Connection)?;
        let mut response = agent
            .post(format!("{api}/channels/{}/messages", target.channel))
            .header("Authorization", format!("Bot {token}"))
            .header("User-Agent", USER_AGENT)
            .header("Content-Type", "application/json")
            .send(body.as_str())
            .map_err(|_| Failure::Uncertain)?;
        let status = response.status();
        if status.as_u16() != 429 && !status.is_success() {
            return Err(if status.is_client_error() && status.as_u16() != 408 {
                Failure::Refused
            } else {
                Failure::Uncertain
            });
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(2 * 1024 * 1024)
            .read_to_vec()
            .map_err(|_| {
                if status.is_success() {
                    Failure::Uncertain
                } else {
                    Failure::Refused
                }
            })?;
        let payload: Value = serde_json::from_slice(&bytes).map_err(|_| {
            if status.is_success() {
                Failure::Uncertain
            } else {
                Failure::Refused
            }
        })?;
        if status.is_success() {
            return payload["id"]
                .as_str()
                .filter(|id| snowflake(id))
                .map(str::to_owned)
                .ok_or(Failure::Uncertain);
        }
        let wait = payload["retry_after"]
            .as_f64()
            .filter(|wait| (0.0..=8.0).contains(wait))
            .ok_or(Failure::Refused)?;
        if attempt < 2 {
            std::thread::sleep(Duration::from_secs_f64(wait));
        }
    }
    Err(Failure::Refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_without_cutting_unicode_and_prefers_line_boundaries() {
        let line = "a".repeat(1_500);
        let text = format!("{line}\n{}tail", "\u{1f9ea}".repeat(1_050));
        let chunks: Vec<_> = chunks(&text).collect();
        assert_eq!(chunks[0], format!("{line}\n"));
        assert_eq!(chunks[1].encode_utf16().count(), MESSAGE_LIMIT);
        assert_eq!(chunks.concat(), text);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.encode_utf16().count() <= MESSAGE_LIMIT)
        );
        assert_eq!(nonce("17", 0), nonce("17", 0));
        assert_ne!(nonce("17", 0), nonce("17", 1));
        assert!(nonce("17", 0).len() <= 25);
    }
}
