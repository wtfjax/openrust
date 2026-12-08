//! Run one Dashboard command with bounded output and a cancellable process tree.

use crate::dashboard_refresh::{Failure, TIMEOUT};
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const OUTPUT_LIMIT: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(25);
const CHECK_CONTEXT: Duration = Duration::from_millis(250);

pub fn run(command: &str, workspace: &Path, current: &dyn Fn() -> bool) -> Result<String, Failure> {
    let mut tree = ProcessTree::new().map_err(|_| Failure::Start)?;
    let mut launcher = shell(command);
    launcher
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("ELECTRON_RUN_AS_NODE");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("OPENBOT_DEV_") {
            launcher.env_remove(key);
        }
    }
    crate::proc::no_window(&mut launcher);
    if !current() {
        return Err(Failure::Start);
    }
    let mut child = launcher.spawn().map_err(|_| Failure::Start)?;
    if tree.attach(&child).is_err() {
        crate::proc::kill_tree(child.id());
        let _ = child.kill();
        let _ = child.wait();
        return Err(Failure::Start);
    }
    let result = collect(&mut child, current);
    drop(tree);
    if result.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    result
}

#[cfg(windows)]
fn shell(command: &str) -> Command {
    let path = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .map(|root| {
            root.join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        })
        .unwrap_or_else(|| "powershell.exe".into());
    let mut launcher = Command::new(path);
    launcher.args(["-NoProfile", "-NonInteractive", "-Command", command]);
    launcher
}

#[cfg(not(windows))]
fn shell(command: &str) -> Command {
    use std::os::unix::process::CommandExt;
    let mut launcher = Command::new("/bin/sh");
    launcher.args(["-c", command]).process_group(0);
    launcher
}

fn read_pipe(pipe: impl Read) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    pipe.take((OUTPUT_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::Output)?;
    if bytes.len() > OUTPUT_LIMIT {
        return Err(Failure::Output);
    }
    Ok(bytes)
}

fn collect(child: &mut Child, current: &dyn Fn() -> bool) -> Result<String, Failure> {
    let stdout = child.stdout.take().ok_or(Failure::Start)?;
    let stderr = child.stderr.take().ok_or(Failure::Start)?;
    let (tx, rx) = mpsc::channel();
    let out_tx = tx.clone();
    thread::Builder::new()
        .spawn(move || {
            let _ = out_tx.send(read_pipe(stdout).map(Some));
        })
        .map_err(|_| Failure::Start)?;
    thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(read_pipe(stderr).map(|_| None));
        })
        .map_err(|_| Failure::Start)?;

    let deadline = Instant::now() + TIMEOUT;
    let mut next_context_check = Instant::now();
    let mut done = 0;
    let mut output = Vec::new();
    loop {
        for event in rx.try_iter() {
            if let Some(stdout) = event? {
                output = stdout;
            }
            done += 1;
        }
        if let Some(status) = child.try_wait().map_err(|_| Failure::Start)?
            && done == 2
        {
            if status.success() {
                return Ok(String::from_utf8_lossy(&output).into_owned());
            }
            return Err(Failure::Exit);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(Failure::Timeout);
        }
        if now >= next_context_check {
            if !current() {
                return Err(Failure::Start);
            }
            next_context_check = now + CHECK_CONTEXT;
        }
        thread::sleep(POLL);
    }
}

#[cfg(windows)]
struct ProcessTree(std::os::windows::io::OwnedHandle);

#[cfg(windows)]
impl ProcessTree {
    fn new() -> std::io::Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::JobObjects::*;
        // SAFETY: a null name and attributes create a private job with a new handle.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: the non-null handle is newly owned by this process.
        let job = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the job handle and limit data are valid for the duration of this call.
        let ok = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(job))
    }

    fn attach(&mut self, child: &Child) -> std::io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        // SAFETY: the child and job keep their process handles open.
        let ok = unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) };
        if ok == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(not(windows))]
struct ProcessTree(Option<u32>);

#[cfg(not(windows))]
impl ProcessTree {
    fn new() -> std::io::Result<Self> {
        Ok(Self(None))
    }

    fn attach(&mut self, child: &Child) -> std::io::Result<()> {
        self.0 = Some(child.id());
        Ok(())
    }
}

#[cfg(not(windows))]
impl Drop for ProcessTree {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{group}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_command_captures_only_bounded_output() {
        assert_eq!(
            read_pipe(&b"simulated output"[..]).ok().unwrap().as_slice(),
            &b"simulated output"[..]
        );
        let output = vec![b'a'; OUTPUT_LIMIT];
        assert_eq!(
            read_pipe(output.as_slice()).ok().unwrap().len(),
            OUTPUT_LIMIT
        );
        let too_large = vec![b'a'; OUTPUT_LIMIT + 1];
        assert!(matches!(
            read_pipe(too_large.as_slice()),
            Err(Failure::Output)
        ));
    }
}
