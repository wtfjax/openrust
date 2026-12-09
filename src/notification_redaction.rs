//! Redact notification previews before clipping them for the desktop.

use regex::{Captures, Regex};
use std::sync::LazyLock;

const REDACTED: &str = "[redacted]";
const MAX_SCAN_BYTES: usize = 64 * 1024;
const SECRET_LABEL: &str = r"[a-z0-9_.-]{0,64}(?:password|passwd|passphrase|secret|token|credential|authorization|cookie|api[_-]?key|private[_-]?key|signing[_-]?key)[a-z0-9_.-]{0,64}";

static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)-----BEGIN [A-Z0-9 ]{0,40}PRIVATE KEY-----.*?(?:-----END [A-Z0-9 ]{0,40}PRIVATE KEY-----|\z)").unwrap()
});
static STRUCTURED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)"(?:headers|keys?|{SECRET_LABEL})"\s*:\s*[\[{{]"#
    ))
    .unwrap()
});
static COOKIE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)(\b(?:set-)?cookie["']?\s*:[ \t]*)[^\r\n]+"#).unwrap());
static AUTHORIZATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(\bauthorization["']?[ \t]*[=:]+[ \t]*)[a-z][a-z0-9_-]{0,31}[ \t]+[a-z0-9._~+/=-]{8,}"#).unwrap()
});
static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?i)(["']?(?:{SECRET_LABEL}|"keys?")["']?\s*[=:]+\s*)(\[redacted\]|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^\s,;)}}\]]+)"#
    )).unwrap()
});
static INCOMPLETE_CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r#"(?is)(?:{SECRET_LABEL}|"keys?")["']?\s*[=:]+\s*(?:"(?:\\.|[^"\\])*\\?|'(?:\\.|[^'\\])*\\?)\z"#
    )).unwrap()
});
static SECRET_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i)^(?:{SECRET_LABEL})$")).unwrap());
static BEARER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\bbearer\s+[a-z0-9._~+/=-]{8,}").unwrap());
static WEBHOOK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)(https://(?:hooks\.slack\.com/(?:services|workflows|triggers)/|(?:(?:canary|ptb)\.)?discord(?:app)?\.com/api/(?:v\d+/)?webhooks/))[^\s"'<>?#)\[\]]+"#).unwrap()
});
static URL_PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(\b[a-z][a-z0-9+.-]{0,31}://[^\s:/?#@\[\]"'<>]{0,256}:)[^\s/?#@"'<>]{1,256}(@)"#,
    )
    .unwrap()
});
static QUERY_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)([?&](?:key|code|ticket|sig|token|api[_-]?key)=)[^&#\s"'<>\[\])]+"#).unwrap()
});
static KNOWN_TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:(?:sk-ant|sk-|sk_|xai-|ghp_|gho_|ghu_|ghr_|ghs_|github_pat_|AKIA|xox[abeoprs]-|xapp-|glpat-|rk_live_|rk_test_)[A-Za-z0-9._-]{8,}",
        r"|whsec_[A-Za-z0-9+/=._-]{8,}|AIza[A-Za-z0-9_-]{30,}|(?:npm|hf|gsk)_[A-Za-z0-9]{30,}",
        r"|ASIA[A-Z0-9]{16}|ya29\.[A-Za-z0-9_-]{20,}|oba1\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
        r"|1//0[A-Za-z0-9_-]{20,}|GOCSPX-[A-Za-z0-9_-]{20,}|(?:bot)?[0-9]{6,12}:[A-Za-z0-9_-]{35}",
        r"|eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]*)"
    )).unwrap()
});
static EMAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[a-z0-9._%+-]{1,64}@[a-z0-9.-]{1,255}\.[a-z]{2,24}").unwrap()
});

fn percent_encoded(value: &str) -> String {
    use std::fmt::Write;
    let mut output = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            output.push(char::from(byte));
        } else {
            let _ = write!(output, "%{byte:02X}");
        }
    }
    output
}

fn registered_forms(secrets: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut forms = Vec::new();
    for secret in secrets {
        if crate::js::len(&secret) < 8 {
            continue;
        }
        let json = serde_json::Value::String(secret.clone()).to_string();
        forms.push(json[1..json.len() - 1].into());
        forms.push(percent_encoded(&secret));
        forms.push(secret);
    }
    forms
        .sort_unstable_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
    forms.dedup();
    forms
}

pub(crate) fn redact(text: &str, secrets: impl IntoIterator<Item = String>) -> String {
    if text.len() > MAX_SCAN_BYTES
        || STRUCTURED.is_match(text)
        || INCOMPLETE_CREDENTIAL.is_match(text)
    {
        // Use the generic notification body when safely isolating the fields is ambiguous.
        return String::new();
    }
    let mut text = text.to_owned();
    for secret in registered_forms(secrets) {
        text = text.replace(&secret, REDACTED);
    }
    let text = PRIVATE_KEY.replace_all(&text, REDACTED);
    let text = COOKIE.replace_all(&text, "${1}[redacted]");
    let text = AUTHORIZATION.replace_all(&text, "${1}[redacted]");
    let text = URL_PASSWORD.replace_all(&text, "${1}[redacted]${2}");
    let text = WEBHOOK.replace_all(&text, "${1}[redacted]");
    let text = QUERY_VALUE.replace_all(&text, "${1}[redacted]");
    let text = CREDENTIAL.replace_all(&text, |capture: &Captures<'_>| {
        let value = &capture[2];
        match value.as_bytes().first().copied() {
            Some(quote @ (b'\'' | b'"'))
                if value.ends_with(char::from(quote)) && value.len() > 1 =>
            {
                format!(
                    "{}{quote_char}{REDACTED}{quote_char}",
                    &capture[1],
                    quote_char = char::from(quote)
                )
            }
            Some(b'\'' | b'"') => String::new(),
            _ => format!("{}{REDACTED}", &capture[1]),
        }
    });
    let text = BEARER.replace_all(&text, REDACTED);
    let text = KNOWN_TOKEN.replace_all(&text, |capture: &Captures<'_>| {
        let token = capture.get(0).unwrap();
        if text
            .as_bytes()
            .get(token.start().wrapping_sub(1))
            .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'-'))
        {
            token.as_str().to_owned()
        } else {
            REDACTED.into()
        }
    });
    EMAIL.replace_all(&text, "[redacted-email]").into_owned()
}

pub(crate) fn is_secret_name(name: &str) -> bool {
    SECRET_NAME.is_match(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_previews_remove_plain_and_structured_credentials() {
        for (input, absent) in [
            ("Bearer fixture123456 continued", "fixture123456"),
            ("Authorization: Basic fixture123456", "fixture123456"),
            (
                r#"body={"apiKey":"fixture123456","ok":true}"#,
                "fixture123456",
            ),
            (
                r#"password: "fixture with spaces" retained"#,
                "fixture with spaces",
            ),
            ("Cookie: a=fixture-1; x=fixture-2", "fixture-2"),
            (
                "https://user:fixture123@sample.test/x?code=fixture123456",
                "fixture123",
            ),
            (
                "https://hooks.slack.com/services/fixture/path",
                "fixture/path",
            ),
            ("token ghp_fixture123456 expired", "ghp_fixture123456"),
            ("email fixture@sample.test", "fixture@sample.test"),
            (
                "-----BEGIN PRIVATE KEY-----\nsynthetic fixture\n-----END PRIVATE KEY-----",
                "synthetic fixture",
            ),
        ] {
            assert!(!redact(input, []).contains(absent), "{input}");
        }
        assert_eq!(redact("Reviewed 22 cards", []), "Reviewed 22 cards");
        assert_eq!(
            redact("risk-register completed", []),
            "risk-register completed"
        );
    }

    #[test]
    fn notification_previews_mask_registered_forms_and_withhold_ambiguous_payloads() {
        for preview in ["fixture + secret", "fixture%20%2B%20secret"] {
            assert_eq!(redact(preview, ["fixture + secret".into()]), REDACTED);
        }
        assert_eq!(
            redact(r#"received {"headers":{"X-Tenant":"fixture"}}"#, []),
            ""
        );
        assert_eq!(
            redact(r#"password: "unfinished fixture with spaces"#, []),
            ""
        );
        assert_eq!(redact(&"a".repeat(MAX_SCAN_BYTES + 1), []), "");
        assert!(is_secret_name("OPENAI_API_KEY"));
        assert!(!is_secret_name("OPENAI_BASE_URL"));
    }
}
