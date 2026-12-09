use super::{ACCOUNT_REQUIRED, Account, Failure, OperationFailure, read_response, stored_session};
use serde_json::{Value, json};

pub(super) const LIST: &str = "auth:list-extension-sign-in-requests";
const ANSWER: &str = "auth:answer-extension-sign-in-request";
const DENY: &str = "auth:deny-extension-sign-in-request";
pub(crate) const UNSNOOZE: &str = "auth:unsnooze-extension-sign-in";
// coverage-partial: auth:extension-sign-in-requests-changed — notifica o fim de uma pausa; faltam atualizações iniciadas pelo servidor.
pub(crate) const SNOOZE_CLEARED: &str = "auth:extension-sign-in-requests-changed";
const REQUESTS: &str = "/v1/extension-sign-in/requests/";

pub(super) fn requires_account(channel: &str) -> bool {
    matches!(channel, ANSWER | DENY | UNSNOOZE)
}

impl Account {
    pub(super) fn manage_extension_requests(
        &self,
        store: &crate::store::Store,
        channel: &str,
        input: &Value,
    ) -> Result<Value, OperationFailure> {
        let invalid = || OperationFailure::Request(Failure::InvalidResponse);
        let bearer = stored_session(store)
            .map_err(OperationFailure::Input)?
            .ok_or_else(|| OperationFailure::Input(ACCOUNT_REQUIRED.into()))?;
        if channel == UNSNOOZE {
            let url = self
                .base
                .join("/v1/extension-sign-in/snooze")
                .map_err(|_| invalid())?;
            let response = self
                .http
                .delete(url.as_str())
                .header("authorization", format!("Bearer {bearer}"))
                .call()
                .map_err(|_| OperationFailure::Request(Failure::Unavailable))?;
            return read_response(response, 32 * 1024, true).map_err(OperationFailure::Request);
        }
        if channel == LIST {
            let data = self
                .send(REQUESTS, None, Some(&bearer), None)
                .map_err(OperationFailure::Request)?;
            let rows = data["requests"].as_array().ok_or_else(invalid)?;
            let requests: Vec<_> = rows.iter().filter_map(decode_request).collect();
            return Ok(
                json!({"requests":requests,"snoozedUntil":timestamp(&data["snoozedUntil"])}),
            );
        }

        let id = request_id(&input["id"])
            .ok_or_else(|| OperationFailure::Input("id must be a sign-in request ID.".into()))?;
        let (action, body) = if channel == ANSWER {
            let number = choice(&input["number"]).ok_or_else(|| {
                OperationFailure::Input("number must be a sign-in choice.".into())
            })?;
            ("answer", json!({"number":number}))
        } else {
            let snooze = &input["snooze"];
            if !snooze.is_null() && !matches!(snooze.as_str(), Some("1h" | "8h" | "24h" | "off")) {
                return Err(OperationFailure::Input(
                    "snooze must be a snooze option.".into(),
                ));
            }
            ("deny", json!({"snooze":snooze}))
        };
        let data = self
            .send(
                &format!("{REQUESTS}{id}/{action}"),
                Some(&body),
                Some(&bearer),
                None,
            )
            .map_err(OperationFailure::Request)?;
        if channel == ANSWER {
            let status = data["status"]
                .as_str()
                .filter(|status| matches!(*status, "approved" | "blocked"))
                .ok_or_else(invalid)?;
            return Ok(json!({"status":status}));
        }
        if !data.is_object() {
            return Err(invalid());
        }
        Ok(json!({"snoozedUntil":timestamp(&data["snoozedUntil"])}))
    }
}

fn request_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|id| {
        id.len() == 36
            && id
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f' | b'-'))
    })
}

fn choice(value: &Value) -> Option<u64> {
    timestamp(value).filter(|number| (10..=99).contains(number))
}

fn timestamp(value: &Value) -> Option<u64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&number))
        .then_some(number as u64)
}

fn decode_request(row: &Value) -> Option<Value> {
    let choices = row["choices"].as_array()?;
    if choices.len() != 3 || !choices.iter().all(|number| choice(number).is_some()) {
        return None;
    }
    let platform = row["platform"]
        .as_str()
        .filter(|value| matches!(*value, "macos" | "windows" | "linux" | "chromeos"))
        .unwrap_or("unknown");
    Some(json!({
        "id":request_id(&row["id"])?,
        "choices":choices,
        "platform":platform,
        "createdAt":timestamp(&row["createdAt"])?,
        "expiresAt":timestamp(&row["expiresAt"])?,
    }))
}
