use ring::hmac;
use serde_json::{Value, json};

pub(super) const KEY_LIMIT: usize = 1024;

struct Key {
    base32: String,
    algorithm: &'static str,
    digits: u32,
    period: u64,
}

fn base32(text: &str) -> Option<String> {
    let stripped: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    let normalized = stripped.trim_end_matches('=').to_ascii_uppercase();
    (normalized.len() >= 16
        && normalized
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || (b'2'..=b'7').contains(&byte)))
    .then_some(normalized)
}

fn integer(value: Option<&str>, default: u32, min: u32, max: u32) -> Option<u32> {
    let Some(value) = value else {
        return Some(default);
    };
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|n| (min..=max).contains(n))
}

fn parse(text: &str) -> Option<Key> {
    let text = text.trim();
    if crate::js::len(text) > KEY_LIMIT {
        return None;
    }
    if !text
        .get(..10)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("otpauth://"))
    {
        return Some(Key {
            base32: base32(text)?,
            algorithm: "SHA1",
            digits: 6,
            period: 30,
        });
    }
    let url = url::Url::parse(text).ok()?;
    if !url.host_str()?.eq_ignore_ascii_case("totp") || url.port().is_some() {
        return None;
    }
    let query: Vec<_> = url.query_pairs().collect();
    let get = |name: &str| {
        query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_ref())
    };
    let algorithm = match get("algorithm")
        .unwrap_or("SHA1")
        .to_ascii_uppercase()
        .as_str()
    {
        "SHA1" => "SHA1",
        "SHA256" => "SHA256",
        "SHA512" => "SHA512",
        _ => return None,
    };
    Some(Key {
        base32: base32(get("secret")?)?,
        algorithm,
        digits: integer(get("digits"), 6, 6, 8)?,
        period: integer(get("period"), 30, 10, 300)?.into(),
    })
}

pub(super) fn normalize(text: &str) -> Option<String> {
    let key = parse(text)?;
    if key.algorithm == "SHA1" && key.digits == 6 && key.period == 30 {
        return Some(key.base32);
    }
    Some(format!(
        "otpauth://totp/OpenBot?secret={}&algorithm={}&digits={}&period={}",
        key.base32, key.algorithm, key.digits, key.period
    ))
}

fn key_bytes(base32: &str) -> Vec<u8> {
    let mut result = Vec::with_capacity(base32.len() * 5 / 8);
    let mut value = 0u16;
    let mut bits = 0;
    for byte in base32.bytes() {
        let digit = if byte >= b'A' {
            byte - b'A'
        } else {
            byte - b'2' + 26
        };
        value = (value << 5) | u16::from(digit);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            result.push((value >> bits) as u8);
        }
    }
    result
}

pub(super) fn code(id: &str, text: &str, now_ms: u64) -> Option<Value> {
    let key = parse(text)?;
    let algorithm = match key.algorithm {
        "SHA256" => hmac::HMAC_SHA256,
        "SHA512" => hmac::HMAC_SHA512,
        _ => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
    };
    let period_ms = key.period * 1000;
    let counter = (now_ms / period_ms).to_be_bytes();
    let mac = hmac::sign(
        &hmac::Key::new(algorithm, &key_bytes(&key.base32)),
        &counter,
    );
    let bytes = mac.as_ref();
    let offset = usize::from(bytes.last()? & 0xf);
    let truncated =
        u32::from_be_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?) & 0x7fff_ffff;
    let value = truncated % 10u32.pow(key.digits);
    Some(json!({
        "id": id,
        "code": format!("{:0width$}", value, width = key.digits as usize),
        "period": key.period,
        "remainingMs": period_ms - now_ms % period_ms,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_totp_vectors() {
        let vectors = [
            ("SHA1", "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", "94287082"),
            (
                "SHA256",
                "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZA",
                "46119246",
            ),
            (
                "SHA512",
                "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQGEZDGNA",
                "90693936",
            ),
        ];
        for (algorithm, secret, expected) in vectors {
            let key = format!("otpauth://totp/Test?secret={secret}&algorithm={algorithm}&digits=8");
            let value = code("test-id", &key, 59_000).unwrap();
            assert_eq!(value["code"], expected);
            assert_eq!(value["remainingMs"], 1000);
        }
    }
}
