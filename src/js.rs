//! The JS value markers used by ports that rust-anything verified (`src/ported`):
//! JSON has no `undefined`, so it crosses as `{"$undefined": true}`.

#![allow(dead_code)]

pub fn undefined() -> serde_json::Value {
    serde_json::json!({ "$undefined": true })
}

pub fn is_undefined(value: &serde_json::Value) -> bool {
    value.as_object().is_some_and(|o| {
        o.len() == 1 && o.get("$undefined") == Some(&serde_json::Value::Bool(true))
    })
}

/// A character that JavaScript's `\s` and `String.prototype.trim` treat as white space.
pub fn is_space(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}')
}

/// `String.prototype.trim`.
pub fn trim(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `String.prototype.length`: UTF-16 code units.
pub fn len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `String.prototype.slice(0, n)`: the first `n` UTF-16 code units. A surrogate pair cut in half
/// is dropped, since a Rust string cannot hold a lone surrogate.
pub fn slice(s: &str, n: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in s.chars() {
        units += c.len_utf16();
        if units > n {
            break;
        }
        out.push(c);
    }
    out
}

/// A line terminator, which a JavaScript `.` does not match.
pub fn is_line_end(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// A `Uint8Array` the renderer sent: the IPC shim carries it as `{"__openrustBytes": base64}`.
pub fn bytes(value: &serde_json::Value) -> Option<Vec<u8>> {
    use base64::Engine;
    let o = value.as_object()?;
    if o.len() != 1 {
        return None;
    }
    base64::engine::general_purpose::STANDARD
        .decode(o.get("__openrustBytes")?.as_str()?)
        .ok()
}
