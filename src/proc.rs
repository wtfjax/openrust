//! Child-process helpers: resolve CLIs on PATH, spawn without console windows,
//! and cancel whole process trees.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub fn resolve(program: &str) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.components().count() > 1 {
        return p.exists().then(|| p.to_path_buf());
    }
    which::which(program).ok()
}

/// Builds a command for `exe`, routing Windows `.cmd`/`.bat` shims through `cmd /C`.
pub fn command(exe: &Path) -> Command {
    let ext = exe
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut cmd = if cfg!(windows) && (ext == "cmd" || ext == "bat") {
        let mut c = Command::new("cmd");
        c.arg("/D").arg("/C").arg(exe);
        c
    } else if cfg!(windows) && ext == "ps1" {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(exe);
        c
    } else {
        Command::new(exe)
    };
    no_window(&mut cmd);
    cmd
}

/// Spawn helper with piped stdio.
pub fn piped(mut cmd: Command) -> Command {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

#[cfg(windows)]
pub fn no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn no_window(_cmd: &mut Command) {}

pub fn kill_tree(pid: u32) {
    #[cfg(windows)]
    {
        let mut c = Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        no_window(&mut c);
        let _ = c.status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Cancellation shared between the UI and a running turn.
#[derive(Clone, Default)]
pub struct Cancel {
    flag: Arc<AtomicBool>,
    process: Arc<Mutex<Option<CancelTarget>>>,
}

struct CancelTarget {
    pid: u32,
    #[cfg(windows)]
    job: Option<Arc<crate::background_processes::Job>>,
}

impl CancelTarget {
    fn stop(&self) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            let _ = job.terminate();
            return;
        }
        kill_tree(self.pid);
    }
}

impl Cancel {
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    pub fn attach(&self, pid: u32) {
        self.attach_target(CancelTarget {
            pid,
            #[cfg(windows)]
            job: None,
        });
    }

    fn attach_target(&self, target: CancelTarget) {
        let mut process = self.process.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() {
            target.stop();
        }
        *process = Some(target);
    }

    pub fn detach(&self, pid: u32) {
        let mut attached = self.process.lock().unwrap_or_else(|e| e.into_inner());
        if attached.as_ref().is_some_and(|target| target.pid == pid) {
            *attached = None;
        }
    }

    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        if let Some(target) = self
            .process
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            target.stop();
        }
    }
}

pub(crate) struct AgentProcess {
    pub(crate) child: Child,
    cancel: Cancel,
    #[cfg(windows)]
    tracking: Option<crate::background_processes::Tracking>,
}

impl AgentProcess {
    pub(crate) fn spawn(
        mut command: Command,
        owner: Option<&str>,
        cancel: &Cancel,
    ) -> std::io::Result<Self> {
        #[cfg(windows)]
        let (child, tracking) = match owner {
            Some(agent) => {
                let (child, tracking) = crate::background_processes::spawn(command, agent)?;
                (child, Some(tracking))
            }
            None => (command.spawn()?, None),
        };
        #[cfg(not(windows))]
        let child = {
            let _ = owner;
            command.spawn()?
        };
        cancel.attach_target(CancelTarget {
            pid: child.id(),
            #[cfg(windows)]
            job: tracking.as_ref().map(|tracking| tracking.job().clone()),
        });
        Ok(Self {
            child,
            cancel: cancel.clone(),
            #[cfg(windows)]
            tracking,
        })
    }

    /// A completed turn may leave programs running. Other managed jobs are closed here.
    pub(crate) fn finish(&mut self, leave_background: bool) -> bool {
        self.cancel.detach(self.child.id());
        #[cfg(windows)]
        if let Some(tracking) = self.tracking.take() {
            if leave_background && !self.cancel.is_cancelled() {
                return tracking.release();
            }
        }
        #[cfg(not(windows))]
        let _ = leave_background;
        false
    }
}

impl Drop for AgentProcess {
    fn drop(&mut self) {
        self.cancel.detach(self.child.id());
    }
}

/// Splits a command line into words, honouring double quotes.
pub fn split_words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut has = false;
    for ch in line.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                has = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::split_words;

    #[test]
    fn splits_quoted_words() {
        assert_eq!(
            split_words(r#"npx -y "my agent" --acp"#),
            ["npx", "-y", "my agent", "--acp"]
        );
        assert_eq!(split_words("  "), Vec::<String>::new());
        assert_eq!(split_words(r#"a """#), ["a", ""]);
    }
}
