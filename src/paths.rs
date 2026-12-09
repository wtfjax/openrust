//! Local data layout, mirroring OpenBot's `~/OpenBot/...` folders under `~/OpenRust`.

use std::path::PathBuf;

/// `~/OpenRust` — user-visible root (agent workspaces and shared files).
pub fn root() -> PathBuf {
    if let Ok(dir) = std::env::var("OPENRUST_HOME") {
        return PathBuf::from(dir);
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("OpenRust")
}

/// `~/OpenRust/Agents/<agent-id>` — one working directory per agent.
pub fn agent_workspace(agent_id: &str) -> PathBuf {
    root().join("Agents").join(agent_id)
}

/// `~/OpenRust/Shared` — files intentionally shared between agents.
pub fn shared() -> PathBuf {
    root().join("Shared")
}

/// Application database (SQLite, WAL).
pub fn database() -> PathBuf {
    let dir = root().join(".openrust");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("openrust.db")
}

pub fn ensure_layout() {
    let _ = std::fs::create_dir_all(root().join("Agents"));
    let _ = std::fs::create_dir_all(shared());
}

/// A relative, slash-separated path that can be extracted on Windows or Unix.
pub(crate) fn portable_relative(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && !path
            .chars()
            .any(|ch| ch.is_control() || "\\:<>*?\"|".contains(ch))
        && path.split('/').all(|part| {
            !part.is_empty()
                && crate::js::len(part) <= 255
                && !part.ends_with(['.', ' '])
                && !reserved_device(part)
        })
}

fn reserved_device(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}
