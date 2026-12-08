//! Background detection of installed agent CLIs and local model servers.

use crate::providers::{Kind, PROVIDERS};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct Detected {
    pub id: &'static str,
    pub path: Option<String>,
    pub version: Option<String>,
    /// Models offered by a local OpenAI-compatible server.
    pub models: Vec<String>,
    pub available: bool,
}

pub type Shared = Arc<Mutex<Option<Vec<Detected>>>>;

/// Starts detection on worker threads; the UI never waits for it.
pub fn spawn(on_done: impl Fn(&Shared) + Send + 'static) -> Shared {
    let shared: Shared = Arc::new(Mutex::new(None));
    let out = shared.clone();
    std::thread::spawn(move || {
        let handles: Vec<_> = PROVIDERS
            .iter()
            .map(|d| std::thread::spawn(move || probe(d)))
            .collect();
        let found = handles.into_iter().filter_map(|h| h.join().ok()).collect();
        *out.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
        on_done(&out);
    });
    shared
}

fn probe(d: &'static crate::providers::ProviderDef) -> Detected {
    let mut r = Detected {
        id: d.id,
        ..Default::default()
    };
    match d.kind {
        Kind::OpenAi => {
            if d.id == "openai" {
                r.available = true;
            } else if let Some(models) =
                crate::providers::openai::list_models(d.default_endpoint, 600)
            {
                r.available = true;
                r.models = models;
            }
        }
        _ if d.id == "acp" => r.available = true,
        _ => {
            if let Ok(path) = crate::providers::resolve_exe(d) {
                r.available = true;
                r.version = version(&path);
                r.path = Some(path.to_string_lossy().into_owned());
            }
        }
    }
    r
}

fn version(path: &std::path::Path) -> Option<String> {
    let mut cmd = crate::proc::command(path);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let child = cmd.spawn().ok()?;
    let (tx, rx) = std::sync::mpsc::channel();
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    match rx.recv_timeout(Duration::from_secs(8)) {
        Ok(Ok(out)) => {
            let s = String::from_utf8_lossy(&out.stdout);
            s.lines()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim().chars().take(60).collect())
        }
        _ => {
            crate::proc::kill_tree(pid);
            None
        }
    }
}
