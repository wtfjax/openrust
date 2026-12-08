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
