//! Background detection of installed agent CLIs and local model servers.

use crate::providers::{Kind, PROVIDERS};
use crate::store::Store;
use std::process::Stdio;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct Detected {
    pub id: &'static str,
    pub path: Option<String>,
    pub version: Option<String>,
    pub managed: bool,
    pub other_cli_version: Option<String>,
    /// Models offered by a local OpenAI-compatible server.
    pub models: Vec<String>,
    pub available: bool,
    pub error: Option<String>,
}

pub struct Detector {
    store: Arc<Store>,
    snapshot: Mutex<Option<Vec<Detected>>>,
    in_progress: Mutex<bool>,
    completed: Condvar,
}

pub type Shared = Arc<Detector>;

impl Detector {
    pub(crate) fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            snapshot: Mutex::new(None),
            in_progress: Mutex::new(false),
            completed: Condvar::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_snapshot(store: Arc<Store>, found: Vec<Detected>) -> Shared {
        Arc::new(Self {
            snapshot: Mutex::new(Some(found)),
            ..Self::new(store)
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

    /// Overlay the current settings on the automatic scan. Picker changes never start a CLI.
    pub fn effective_snapshot(&self) -> (bool, Vec<Detected>) {
        let scan = self.snapshot();
        let completed = scan.is_some();
        let mut found = scan.unwrap_or_default();
        let root = crate::paths::root();
        let managed_codex = crate::provider_runtimes::managed_codex_version(&root);
        for &id in crate::installed_cli::SUPPORTED {
            let provider = crate::providers::def(id);
            let prior = found.iter_mut().find(|item| item.id == id);
            let Some(choice) = crate::installed_cli::discover_choice(&self.store, provider, &root)
            else {
                if id == "codex"
                    && let Some(prior) = prior
                {
                    prior.other_cli_version = managed_codex.map(str::to_owned);
                }
                continue;
            };
            let mut selected = Detected {
                id,
                ..Default::default()
            };
            match choice {
                Ok(choice) => {
                    let path = choice.path.to_string_lossy().into_owned();
                    selected.managed = choice.managed_version.is_some();
                    let system_version = prior
                        .as_ref()
                        .filter(|auto| {
                            selected.managed || auto.path.as_deref() == Some(path.as_str())
                        })
                        .and_then(|auto| auto.version.clone());
                    if selected.managed {
                        selected.version = choice.managed_version;
                        selected.other_cli_version = system_version;
                    } else {
                        selected.version = system_version;
                        if id == "codex" {
                            selected.other_cli_version = managed_codex.map(str::to_owned);
                        }
                    }
                    selected.path = Some(path);
                    selected.available = true;
                }
                Err(error) => selected.error = Some(error),
            }
            if let Some(prior) = prior {
                *prior = selected;
            } else {
                found.push(selected);
            }
        }
        (completed, found)
    }

    /// Reapply PATH discovery for one CLI without running its version command.
    pub fn refresh_automatic_cli(&self, provider: &'static crate::providers::ProviderDef) {
        let mut detected = probe_cli(provider, true);
        let mut snapshot = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(found) = snapshot.as_mut() {
            if let Some(previous) = found.iter_mut().find(|item| item.id == provider.id) {
                if previous.path == detected.path {
                    detected.version = previous.version.take();
                }
                *previous = detected;
            } else {
                found.push(detected);
            }
        }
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
                let skip_version = crate::installed_cli::has_choice(&self.store, definition.id);
                std::thread::Builder::new()
                    .spawn(move || probe(definition, skip_version))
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
pub fn spawn(store: Arc<Store>, on_done: impl Fn(&Shared) + Send + 'static) -> Shared {
    let shared: Shared = Arc::new(Detector::new(store));
    let out = shared.clone();
    std::thread::spawn(move || {
        out.refresh();
        on_done(&out);
    });
    shared
}

fn probe(d: &'static crate::providers::ProviderDef, skip_version: bool) -> Detected {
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
        _ => return probe_cli(d, skip_version),
    }
    r
}

fn probe_cli(d: &'static crate::providers::ProviderDef, skip_version: bool) -> Detected {
    let mut found = Detected {
        id: d.id,
        ..Default::default()
    };
    if let Ok(path) = crate::providers::resolve_exe(d) {
        found.available = true;
        if !skip_version {
            found.version = version(&path);
        }
        found.path = Some(path.to_string_lossy().into_owned());
    }
    found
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
