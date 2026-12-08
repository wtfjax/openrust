use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use windows_sys::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess,
    UpdateProcThreadAttribute, WaitForSingleObject,
};

#[derive(Clone)]
pub(super) struct Running {
    input: SyncSender<String>,
    job: Arc<OwnedHandle>,
    console: Arc<Mutex<Option<Console>>>,
}

impl Running {
    pub(super) fn write(&self, data: &str) -> Result<(), String> {
        self.input
            .try_send(data.to_owned())
            .map_err(|error| match error {
                std::sync::mpsc::TrySendError::Full(_) => {
                    "The terminal input queue is full.".into()
                }
                std::sync::mpsc::TrySendError::Disconnected(_) => "The terminal is closing.".into(),
            })
    }

    pub(super) fn resize(&self, cols: i16, rows: i16) -> io::Result<()> {
        if let Some(console) = self.console.lock().unwrap().as_ref() {
            // SAFETY: the console handle stays live under this lock until the call returns.
            check_hresult(unsafe { ResizePseudoConsole(console.0, COORD { X: cols, Y: rows }) })?;
        }
        Ok(())
    }

    pub(super) fn stop(&self) {
        terminate_job(&self.job);
    }
}

struct Console(HPCON);

impl Drop for Console {
    fn drop(&mut self) {
        // SAFETY: this owns the live pseudoconsole and closes it exactly once.
        unsafe { ClosePseudoConsole(self.0) };
    }
}

struct Child {
    process: OwnedHandle,
    job: Arc<OwnedHandle>,
    console: Arc<Mutex<Option<Console>>>,
}

impl Child {
    fn wait(&self) -> u32 {
        let mut code = 1;
        // SAFETY: the process handle is live and `code` is writable.
        unsafe {
            if WaitForSingleObject(self.process.as_raw_handle(), INFINITE) == WAIT_OBJECT_0 {
                GetExitCodeProcess(self.process.as_raw_handle(), &mut code);
            }
        }
        code
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        terminate_job(&self.job);
        let console = self.console.lock().unwrap().take();
        // Keep the reader alive while ConPTY flushes its last frame on close.
        drop(console);
    }
}

fn terminate_job(job: &OwnedHandle) {
    // SAFETY: this job contains only processes assigned to this terminal.
    unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
}

struct Attributes {
    storage: Vec<usize>,
}

impl Attributes {
    fn new(console: HPCON) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: the first call asks Windows for the required storage size.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes) };
        let mut storage = vec![0; bytes.div_ceil(size_of::<usize>())];
        let ptr = storage.as_mut_ptr().cast();
        // SAFETY: the aligned allocation is at least `bytes` long and stays alive with the list.
        if unsafe { InitializeProcThreadAttributeList(ptr, 1, 0, &mut bytes) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut attributes = Self { storage };
        // SAFETY: this attribute expects the pseudoconsole handle itself as lpValue.
        if unsafe {
            UpdateProcThreadAttribute(
                attributes.ptr(),
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                console as *const c_void,
                size_of::<HPCON>(),
                null_mut(),
                null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(attributes)
    }

    fn ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.storage.as_mut_ptr().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: the allocation still holds the initialized attribute list.
        unsafe { DeleteProcThreadAttributeList(self.ptr()) };
    }
}

fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut read = null_mut();
    let mut write = null_mut();
    // SAFETY: both outputs are writable. Null security attributes keep the handles private.
    if unsafe { CreatePipe(&mut read, &mut write, null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreatePipe transferred ownership of both handles on success.
    Ok(unsafe {
        (
            OwnedHandle::from_raw_handle(read),
            OwnedHandle::from_raw_handle(write),
        )
    })
}

fn create_job() -> io::Result<OwnedHandle> {
    // SAFETY: null attributes and name create a private anonymous job.
    let handle = unsafe { CreateJobObjectW(null(), null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateJobObjectW returned a valid owned handle.
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: `limits` is the buffer type and size required by this information class.
    if unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

fn check_hresult(code: i32) -> io::Result<()> {
    if code >= 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code))
    }
}

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

fn system_directory() -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32")
}

pub(super) struct Shell {
    program: PathBuf,
    args: &'static str,
}

impl Shell {
    pub(super) fn default() -> Self {
        let program = system_directory().join(r"WindowsPowerShell\v1.0\powershell.exe");
        if program.is_file() {
            Self {
                program,
                args: "-NoLogo -NoProfile",
            }
        } else {
            Self::cmd()
        }
    }

    pub(super) fn cmd() -> Self {
        Self {
            program: system_directory().join("cmd.exe"),
            args: "/D",
        }
    }

    pub(super) fn start(
        &self,
        cwd: &Path,
        cols: i16,
        rows: i16,
        output: impl FnMut(&str) + Send + 'static,
        exit: impl FnOnce(u32) + Send + 'static,
    ) -> io::Result<Running> {
        start_shell(cwd, cols, rows, &self.program, self.args, output, exit)
    }
}

fn shell_environment() -> Vec<u16> {
    let mut entries = std::collections::BTreeMap::new();
    for (name, value) in std::env::vars_os() {
        let key = name.to_string_lossy().to_uppercase();
        if key.starts_with("ELECTRON_")
            || key.starts_with("OPENBOT_DEV_")
            || matches!(
                key.as_str(),
                "PORT"
                    | "TMUX"
                    | "TMUX_PANE"
                    | "STY"
                    | "WINDOW"
                    | "ZELLIJ"
                    | "ZELLIJ_SESSION_NAME"
                    | "ZELLIJ_PANE_ID"
                    | "TERM_PROGRAM_VERSION"
                    | "TERM_SESSION_ID"
                    | "COLUMNS"
                    | "LINES"
            )
        {
            continue;
        }
        entries.insert(key, (name, value));
    }
    for (key, value) in [
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("TERM_PROGRAM", "OpenRust"),
    ] {
        entries.insert(key.into(), (key.into(), value.into()));
    }
    let mut block = Vec::new();
    for (key, value) in entries.values() {
        block.extend(key.encode_wide());
        block.push(b'=' as u16);
        block.extend(wide(value));
    }
    block.push(0);
    block
}

fn spawn_suspended(
    cwd: &Path,
    executable: &Path,
    args: &str,
    console: HPCON,
    job: HANDLE,
) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut attributes = Attributes::new(console)?;
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    // Null standard handles let ConPTY supply its own, even when the parent uses redirected I/O.
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.lpAttributeList = attributes.ptr();
    let mut process = PROCESS_INFORMATION::default();
    let app = wide(executable.as_os_str());
    let mut command = vec![b'"' as u16];
    command.extend(executable.as_os_str().encode_wide());
    command.extend(format!("\" {args}\0").encode_utf16());
    let env = shell_environment();
    let cwd = wide(cwd.as_os_str());
    // SAFETY: all buffers and the attribute list outlive this call. Only the job owns the child tree.
    unsafe {
        if CreateProcessW(
            app.as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_SUSPENDED | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr().cast(),
            cwd.as_ptr(),
            &startup.StartupInfo,
            &mut process,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let child = OwnedHandle::from_raw_handle(process.hProcess);
        let thread = OwnedHandle::from_raw_handle(process.hThread);
        if AssignProcessToJobObject(job, child.as_raw_handle()) == 0 {
            let error = io::Error::last_os_error();
            TerminateProcess(child.as_raw_handle(), 1);
            return Err(error);
        }
        Ok((child, thread))
    }
}

fn start_shell(
    cwd: &Path,
    cols: i16,
    rows: i16,
    program: &Path,
    args: &str,
    mut output: impl FnMut(&str) + Send + 'static,
    exit: impl FnOnce(u32) + Send + 'static,
) -> io::Result<Running> {
    let job = Arc::new(create_job()?);
    let (pty_in, host_in) = pipe()?;
    let (host_out, pty_out) = pipe()?;
    let reader = thread::Builder::new()
        .name("terminal-output".into())
        .spawn(move || read_output(File::from(host_out), &mut output))?;

    let mut handle = 0;
    // SAFETY: the two handles are live pipe ends and the result is written to `handle`.
    check_hresult(unsafe {
        CreatePseudoConsole(
            COORD { X: cols, Y: rows },
            pty_in.as_raw_handle(),
            pty_out.as_raw_handle(),
            0,
            &mut handle,
        )
    })?;
    let console = Console(handle);
    drop(pty_in);
    drop(pty_out);
    let (process, primary_thread) =
        spawn_suspended(cwd, program, args, handle, job.as_raw_handle())?;
    let console = Arc::new(Mutex::new(Some(console)));
    let child = Child {
        process,
        job: job.clone(),
        console: console.clone(),
    };
    let (input, writes) = sync_channel::<String>(8);
    thread::Builder::new()
        .name("terminal-input".into())
        .spawn(move || {
            let mut pipe = File::from(host_in);
            for text in writes {
                if pipe.write_all(text.as_bytes()).is_err() {
                    break;
                }
            }
        })?;
    thread::Builder::new()
        .name("terminal-exit".into())
        .spawn(move || {
            let code = child.wait();
            drop(child);
            let _ = reader.join();
            exit(code);
        })?;
    // SAFETY: the newly created primary thread is suspended and already bound to the job.
    if unsafe { ResumeThread(primary_thread.as_raw_handle()) } == u32::MAX {
        let error = io::Error::last_os_error();
        terminate_job(&job);
        return Err(error);
    }
    Ok(Running {
        input,
        job,
        console,
    })
}

fn read_output(mut pipe: impl Read, output: &mut impl FnMut(&str)) {
    // Keep an incomplete UTF-8 sequence between reads. ConPTY can split a character across them.
    let mut buffer = [0; 8192];
    let mut pending = 0;
    loop {
        let read = match pipe.read(&mut buffer[pending..]) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let bytes = &buffer[..pending + read];
        pending = match std::str::from_utf8(bytes) {
            Ok(text) => {
                output(text);
                0
            }
            Err(_) => {
                // The last sequence may be incomplete even after an earlier invalid byte.
                let tail = bytes.utf8_chunks().last().unwrap().invalid();
                let partial = !tail.is_empty()
                    && std::str::from_utf8(tail).is_err_and(|e| e.error_len().is_none());
                let pending = if partial { tail.len() } else { 0 };
                let complete = &bytes[..bytes.len() - pending];
                if !complete.is_empty() {
                    output(&String::from_utf8_lossy(complete));
                }
                let end = bytes.len();
                buffer.copy_within(end - pending..end, 0);
                pending
            }
        };
    }
    if pending != 0 {
        output("\u{fffd}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn split_utf8_survives_conpty_reads() {
        struct Chunks(std::vec::IntoIter<&'static [u8]>);

        impl Read for Chunks {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let chunk = self.0.next().unwrap_or_default();
                out[..chunk.len()].copy_from_slice(chunk);
                Ok(chunk.len())
            }
        }

        let chunks: Vec<&[u8]> = vec![b"a\xff\xf0\x9f", b"\x98", b"\x80\xe2"];
        let mut decoded = String::new();
        read_output(Chunks(chunks.into_iter()), &mut |text| {
            decoded.push_str(text)
        });
        assert_eq!(decoded, "a\u{fffd}😀\u{fffd}");
    }

    #[test]
    fn terminating_job_ends_the_pseudoconsole() {
        let cwd = std::env::temp_dir();
        let (done, exit) = std::sync::mpsc::channel();
        let running = Shell::cmd()
            .start(
                &cwd,
                80,
                24,
                |_| {},
                move |code| {
                    done.send(code).unwrap();
                },
            )
            .unwrap();
        running.stop();
        assert_eq!(exit.recv_timeout(Duration::from_secs(10)).unwrap(), 1);
    }
}
