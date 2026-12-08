use super::Delivery;
use crate::messaging::{USER_AGENT, http_agent, snowflake};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;

const MESSAGE_LIMIT: usize = 2_000;

pub(super) fn chunks(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let mut units = 0;
        let mut word = None;
        let mut line = None;
        for (index, ch) in text.char_indices() {
            units += ch.len_utf16();
            if units > MESSAGE_LIMIT {
                let (chunk, rest) = text.split_at(line.or(word).unwrap_or(index));
                text = rest;
                return Some(chunk);
            }
            if units >= MESSAGE_LIMIT / 2 {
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

pub(super) fn reply(
    api: &str,
    delivery: &Delivery,
    parent: &str,
    index: usize,
    chunk: &str,
    credential: impl Fn() -> Option<String>,
) -> Option<String> {
    if ![
        delivery.channel.as_str(),
        delivery.workspace.as_str(),
        parent,
    ]
    .into_iter()
    .all(snowflake)
    {
        return None;
    }
    let body = json!({
        "content": chunk,
        "allowed_mentions": {"parse": [], "replied_user": false},
        "message_reference": {
            "guild_id": delivery.workspace, "channel_id": delivery.channel,
            "message_id": parent, "fail_if_not_exists": true,
        },
        "nonce": nonce(&delivery.message, index),
        "enforce_nonce": true,
    })
    .to_string();
    let agent = http_agent();
    for attempt in 0..=2 {
        let token = credential()?;
        let mut response = agent
            .post(format!("{api}/channels/{}/messages", delivery.channel))
            .header("Authorization", format!("Bot {token}"))
            .header("User-Agent", USER_AGENT)
            .header("Content-Type", "application/json")
            .send(body.as_str())
            .ok()?;
        let status = response.status();
        if status.as_u16() != 429 && !status.is_success() {
            return None;
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(2 * 1024 * 1024)
            .read_to_vec()
            .ok()?;
        let payload: Value = serde_json::from_slice(&bytes).ok()?;
        if status.is_success() {
            return payload["id"]
                .as_str()
                .filter(|id| snowflake(id))
                .map(str::to_owned);
        }
        let wait = payload["retry_after"]
            .as_f64()
            .filter(|wait| (0.0..=8.0).contains(wait))?;
        if attempt < 2 {
            std::thread::sleep(Duration::from_secs_f64(wait));
        }
    }
    None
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
