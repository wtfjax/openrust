//! Local chat links. Team-server sign-in relays are outside the local route.

use serde_json::Value;
use tauri::Url;

// coverage-partial: agent:paste-message-link — o encaminhamento de login do servidor de equipe fica desligado.
// coverage-partial: agent:cancel-message-link — o encaminhamento de login do servidor de equipe fica desligado.

const OPEN: &str = "agent:open-message-link";
const PASTE: &str = "agent:paste-message-link";
const CANCEL: &str = "agent:cancel-message-link";

pub fn contains_secret(channel: &str) -> bool {
    matches!(channel, OPEN | PASTE | CANCEL)
}

pub fn handle(
    b: &crate::ipc::Backend,
    channel: &str,
    request: &Value,
) -> Option<Result<Value, String>> {
    if !contains_secret(channel) {
        return None;
    }
    Some(route(channel, request, |url| {
        crate::external_links::open(b, url.as_str())
    }))
}

fn route(
    channel: &str,
    request: &Value,
    open: impl FnOnce(&Url) -> Result<Value, String>,
) -> Result<Value, String> {
    if !request.is_object() {
        return Err("Invalid agent request.".into());
    }
    let server = require_string(&request["serverId"], "serverId", 128)?;
    let payload = &request["payload"];
    if !payload.is_object() {
        return Err("Invalid message link request.".into());
    }
    if channel == OPEN {
        require_string(&payload["agentId"], "agentId", 128)?;
    }
    let url = require_string(&payload["url"], "URL", 8_192)?;
    if channel == PASTE {
        require_string(&payload["address"], "Address", 8_192)?;
    }
    if server != crate::ob::LOCAL_SERVER {
        return Err("Remote server not found.".into());
    }
    match channel {
        OPEN => {
            let parsed = Url::parse(url).map_err(|_| "Invalid URL")?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err("Only HTTP(S) links can open in the external browser.".into());
            }
            open(&parsed)
        }
        PASTE => Err("This sign-in ended. Start it again.".into()),
        CANCEL => Ok(Value::Null),
        _ => unreachable!("the dispatcher checked the message-link channel"),
    }
}

fn require_string<'a>(value: &'a Value, field: &str, max: usize) -> Result<&'a str, String> {
    let text = value
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| format!("{field} is required."))?;
    if text.encode_utf16().count() > max {
        return Err(format!("{field} is too long."));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn opens_http_links_without_adding_source_tracking() {
        let request = json!({"serverId":"local", "payload":{
            "agentId":"a", "url":"HTTPS://EXAMPLE.TEST/a?example=value"
        }});
        assert_eq!(
            route(OPEN, &request, |url| Ok(json!(url.as_str()))).unwrap(),
            "https://example.test/a?example=value"
        );
    }

    #[test]
    fn refuses_disallowed_urls_and_server_scopes() {
        let mut request = json!({"serverId":"local", "payload":{
            "agentId":"a", "url":"file:///example.txt"
        }});
        let open = |_: &Url| panic!("the URL should never open");
        assert_eq!(
            route(OPEN, &request, open).unwrap_err(),
            "Only HTTP(S) links can open in the external browser."
        );
        request["serverId"] = json!("unknown");
        assert_eq!(
            route(OPEN, &request, open).unwrap_err(),
            "Remote server not found."
        );
    }
}
