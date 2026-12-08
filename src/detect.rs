//! Background detection of installed agent CLIs and local model servers.

use crate::providers::{Kind, PROVIDERS};
use std::process::Stdio;
use std::sync::{Arc, Condvar, Mutex};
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

#[derive(Default)]
pub struct Detector {
    snapshot: Mutex<Option<Vec<Detected>>>,
    in_progress: Mutex<bool>,
    completed: Condvar,
}

pub type Shared = Arc<Detector>;

impl Detector {
    #[cfg(test)]
    pub(crate) fn with_snapshot(found: Vec<Detected>) -> Shared {
        Arc::new(Self {
            snapshot: Mutex::new(Some(found)),
            ..Self::default()
        })
    }

    pub fn snapshot(&self) -> Option<Vec<Detected>> {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_checking(&self) -> bool {
        let scanning = *self.in_progress.lock().unwrap_or_else(|e| e.into_inner());
        scanning
            || self
                .snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
    }

    /// Shares a concurrent scan instead of starting a second set of CLI processes.
    pub fn refresh(&self) {
        let mut scanning = self.in_progress.lock().unwrap_or_else(|e| e.into_inner());
        if *scanning {
            drop(
                self.completed
                    .wait_while(scanning, |running| *running)
                    .unwrap_or_else(|e| e.into_inner()),
            );
            return;
        }
        *scanning = true;
        drop(scanning);

        let handles: Vec<_> = PROVIDERS
            .iter()
            .filter_map(|definition| {
                std::thread::Builder::new()
                    .spawn(move || probe(definition))
                    .ok()
            })
            .collect();
        let found = handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .collect();
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);

        *self.in_progress.lock().unwrap_or_else(|e| e.into_inner()) = false;
        self.completed.notify_all();
    }
}

/// Starts detection on worker threads; the UI never waits for it.
pub fn spawn(on_done: impl Fn(&Shared) + Send + 'static) -> Shared {
    let shared: Shared = Arc::new(Detector::default());
    let out = shared.clone();
    std::thread::spawn(move || {
        out.refresh();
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
