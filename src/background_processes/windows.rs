use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;
use std::mem::{offset_of, size_of, size_of_val};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, FILETIME, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectBasicProcessIdList, QueryInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, GetProcessIdOfThread, GetProcessTimes, OpenProcess,
    OpenThread, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
    ResumeThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME, WaitForSingleObject,
};

const EPOCH_TICKS: u64 = 116_444_736_000_000_000;
const MAX_LISTED: usize = 200;
const MAX_MEMBERS: usize = 4096;
const MAX_PORTS: usize = 64;
const MAX_TABLE_BYTES: usize = 16 * 1024 * 1024;
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // The caller passes a newly created handle after checking the Win32 failure sentinels.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

pub(crate) struct Job(OwnedHandle);

impl Job {
    fn new() -> io::Result<Self> {
        // Unnamed, non-inheritable and accessible only through handles we retain.
        owned(unsafe { CreateJobObjectW(null(), null()) }).map(Self)
    }

    fn attach(&self, child: &Child) -> io::Result<()> {
        // Both handles are held open; the exact child is still suspended.
        let ok = unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn active(&self) -> io::Result<bool> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // The destination has the exact size and alignment of the requested information class.
        let ok = unsafe {
            QueryInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of_val(&info) as u32,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.ActiveProcesses != 0)
    }

    fn members(&self) -> Vec<Member> {
        #[repr(C)]
        struct ProcessIds {
            assigned: u32,
            count: u32,
            ids: [usize; MAX_MEMBERS],
        }
        let mut info = ProcessIds {
            assigned: 0,
            count: 0,
            ids: [0; MAX_MEMBERS],
        };
        // This class puts a variable-length ULONG_PTR array after the two DWORD fields.
        let ok = unsafe {
            QueryInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectBasicProcessIdList,
                (&mut info as *mut ProcessIds).cast(),
                size_of_val(&info) as u32,
                null_mut(),
            )
        };
        if ok == 0 || info.count != info.assigned {
            return Vec::new();
        }
        let Some(pids) = info.ids.get(..info.count as usize) else {
            return Vec::new();
        };
        pids.iter()
            .filter_map(|id| u32::try_from(*id).ok())
            .filter_map(|id| Member::open(self, id))
            .collect()
    }

    pub(crate) fn terminate(&self) -> io::Result<()> {
        // This handle belongs to a private job. No PID from IPC is used to terminate a process.
        if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

struct Member {
    _process: OwnedHandle,
    pid: u32,
    created: u64,
    name: String,
}

impl Member {
    fn open(job: &Job, pid: u32) -> Option<Self> {
        // Query access only; after opening, revalidate membership to exclude a reused PID.
        let process = owned(unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            )
        })
        .ok()?;
        let raw = process.as_raw_handle();
        let mut belongs = 0;
        // Handles and the result pointer are valid, and a live process is not signaled.
        if unsafe { IsProcessInJob(raw, job.0.as_raw_handle(), &mut belongs) } == 0
            || belongs == 0
            || unsafe { WaitForSingleObject(raw, 0) } != WAIT_TIMEOUT
        {
            return None;
        }
        let [mut created, mut exited, mut system, mut user] = [FILETIME::default(); 4];
        // Each FILETIME is writable and the handle was opened for querying.
        if unsafe { GetProcessTimes(raw, &mut created, &mut exited, &mut system, &mut user) } == 0 {
            return None;
        }
        let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        let name = program_name(raw)?;
        Some(Self {
            _process: process,
            pid,
            created,
            name,
        })
    }

    fn identity(&self) -> (u64, u32) {
        (self.created, self.pid)
    }

    fn id(&self) -> String {
        format!("{}:{}", self.pid, self.created)
    }
}

fn program_name(process: HANDLE) -> Option<String> {
    let mut buffer = vec![0_u16; 32_768];
    let mut length = buffer.len() as u32;
    // This reads the executable path from a proven member; no arguments or environment.
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut length) };
    if ok == 0 {
        return None;
    }
    let path = String::from_utf16_lossy(&buffer[..length as usize]);
    let file = path.rsplit(['\\', '/']).next()?;
    // Windows can place its console host in the same job, even with a hidden console.
    if file.eq_ignore_ascii_case("conhost.exe")
        && std::env::var("SystemRoot").is_ok_and(|root| {
            ["System32", "SysWOW64"].iter().any(|directory| {
                path.eq_ignore_ascii_case(&format!(
                    "{}\\{directory}\\conhost.exe",
                    root.trim_end_matches('\\')
                ))
            })
        })
    {
        return None;
    }
    Some(crate::js::slice(&file.replace(char::is_control, " "), 500))
}

fn tcp_table<Row: Copy>(family: u16, offset: usize, mut visit: impl FnMut(Row)) {
    let mut size = 0;
    // A null output buffer requests the required size without reading any rows.
    unsafe {
        GetExtendedTcpTable(
            null_mut(),
            &mut size,
            0,
            u32::from(family),
            TCP_TABLE_OWNER_PID_LISTENER,
            0,
        )
    };
    for _ in 0..3 {
        let length = size as usize;
        if !(size_of::<u32>()..=MAX_TABLE_BYTES).contains(&length) {
            return;
        }
        let mut table = vec![0_u32; length.div_ceil(size_of::<u32>())];
        // This is a writable buffer of at least the recorded size, with DWORD alignment.
        let status = unsafe {
            GetExtendedTcpTable(
                table.as_mut_ptr().cast(),
                &mut size,
                0,
                u32::from(family),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if status == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if status != ERROR_SUCCESS {
            return;
        }
        let count = table[0] as usize;
        if count > length.min(size as usize).saturating_sub(offset) / size_of::<Row>() {
            return;
        }
        let rows = table
            .as_ptr()
            .cast::<u8>()
            .wrapping_add(offset)
            .cast::<Row>();
        for index in 0..count {
            // The concrete Win32 Row types contain only integers and byte arrays. The
            // length check bounds the reads even if Windows returns fewer rows than expected.
            visit(unsafe { rows.add(index).read_unaligned() });
        }
        return;
    }
}

fn listening_ports<'a>(members: impl Iterator<Item = &'a Member>) -> HashMap<u32, BTreeSet<u16>> {
    let pids: HashSet<_> = members.map(|member| member.pid).collect();
    let mut ports = HashMap::<_, BTreeSet<_>>::new();
    if pids.is_empty() {
        return ports;
    }
    let mut add = |pid, raw| {
        let port = u16::from_be(raw as u16);
        if port != 0 && pids.contains(&pid) {
            ports.entry(pid).or_default().insert(port);
        }
    };
    tcp_table(
        AF_INET,
        offset_of!(MIB_TCPTABLE_OWNER_PID, table),
        |row: MIB_TCPROW_OWNER_PID| add(row.dwOwningPid, row.dwLocalPort),
    );
    tcp_table(
        AF_INET6,
        offset_of!(MIB_TCP6TABLE_OWNER_PID, table),
        |row: MIB_TCP6ROW_OWNER_PID| add(row.dwOwningPid, row.dwLocalPort),
    );
    ports
}

pub(crate) struct Tracking {
    job: Option<Arc<Job>>,
    agent: String,
}

impl Tracking {
    pub(crate) fn job(&self) -> &Arc<Job> {
        self.job.as_ref().expect("new tracking has a job")
    }

    pub(crate) fn release(mut self) -> bool {
        registry().add(Entry {
            job: self.job.take().expect("tracking can only be released once"),
            agent: std::mem::take(&mut self.agent),
        })
    }
}

impl Drop for Tracking {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            let _ = job.terminate();
        }
    }
}

pub(crate) fn spawn(mut command: Command, agent: &str) -> io::Result<(Child, Option<Tracking>)> {
    let Ok(job) = Job::new() else {
        return command.spawn().map(|child| (child, None));
    };
    // Provider commands already run without a console. Suspend their first thread so a shim
    // cannot start a subprocess before the runtime has assigned the root to its private job.
    let mut child = command
        .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
        .spawn()?;
    // Some parent jobs prevent adding another job. The provider still runs
    // with its existing process-tree cancellation in that environment.
    let tracking = job.attach(&child).ok().map(|()| Tracking {
        job: Some(Arc::new(job)),
        agent: agent.to_owned(),
    });
    if let Err(error) = resume(child.id()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok((child, tracking))
}

fn resume(pid: u32) -> io::Result<()> {
    // Rust's stable Child exposes the process handle but not the initial thread handle.
    // The snapshot supplies thread IDs; open and act only on the suspended child's thread.
    let snapshot = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
    let mut row = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    // Snapshot and output row remain valid while enumerating.
    let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut row) };
    while found != 0 {
        if row.th32OwnerProcessID == pid {
            let thread = owned(unsafe {
                OpenThread(
                    THREAD_QUERY_LIMITED_INFORMATION | THREAD_SUSPEND_RESUME,
                    0,
                    row.th32ThreadID,
                )
            })?;
            // Confirm the opened thread has not changed owners since the snapshot.
            if unsafe { GetProcessIdOfThread(thread.as_raw_handle()) } == pid
                && unsafe { ResumeThread(thread.as_raw_handle()) } == 1
            {
                return Ok(());
            }
            return Err(io::Error::other(
                "Could not resume the managed provider process.",
            ));
        }
        row.dwSize = size_of::<THREADENTRY32>() as u32;
        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut row) };
    }
    Err(io::Error::other(
        "Could not identify the managed provider thread.",
    ))
}

struct Entry {
    job: Arc<Job>,
    agent: String,
}

#[derive(Default)]
struct Registry(Mutex<Vec<Entry>>);

impl Registry {
    fn entries(&self) -> std::sync::MutexGuard<'_, Vec<Entry>> {
        let mut entries = self.0.lock().unwrap_or_else(|error| error.into_inner());
        entries.retain(|entry| entry.job.active().unwrap_or(true));
        entries
    }

    fn add(&self, entry: Entry) -> bool {
        if matches!(entry.job.active(), Ok(false)) {
            return false;
        }
        self.entries().push(entry);
        true
    }

    fn list(&self, agent_exists: impl Fn(&str) -> bool) -> Value {
        let mut jobs: Vec<_> = self
            .entries()
            .iter()
            .filter_map(|entry| {
                let mut members = entry.job.members();
                let (index, _) = members
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, member)| member.identity())?;
                members.swap(0, index);
                Some((members, entry.agent.clone()))
            })
            .collect();
        jobs.sort_by_key(|(members, _)| std::cmp::Reverse(members[0].identity()));
        jobs.truncate(MAX_LISTED);
        // Keep member handles alive while reading the TCP table so a reused PID cannot
        // introduce another process's ports. Only ports owned by these jobs are returned.
        let ports = listening_ports(jobs.iter().flat_map(|(members, _)| members));
        let rows = jobs
            .into_iter()
            .map(|(members, agent)| {
                let member = &members[0];
                let listening: BTreeSet<_> = members
                    .iter()
                    .filter_map(|member| ports.get(&member.pid))
                    .flatten()
                    .collect();
                let agent = (!crate::js::trim(&agent).is_empty()
                    && crate::js::len(&agent) <= 128
                    && agent_exists(&agent))
                .then_some(agent);
                json!({
                    "id": member.id(),
                    "pid": member.pid,
                    "command": member.name,
                    "startedAt": member.created.saturating_sub(EPOCH_TICKS) / 10_000,
                    "ports": listening.into_iter().take(MAX_PORTS).collect::<Vec<_>>(),
                    "agentId": agent,
                })
            })
            .collect();
        Value::Array(rows)
    }

    fn stop(&self, id: &str) -> io::Result<()> {
        let target = self.entries().iter().find_map(|entry| {
            let member = entry
                .job
                .members()
                .into_iter()
                .min_by_key(Member::identity)?;
            (member.id() == id).then(|| (entry.job.clone(), member))
        });
        let Some((job, _member)) = target else {
            return Ok(());
        };
        job.terminate()?;
        let deadline = Instant::now() + STOP_TIMEOUT;
        while job.active()? {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The managed job is still active.",
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        Ok(())
    }
}

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(Registry::default)
}

pub(super) fn list(agent_exists: impl Fn(&str) -> bool) -> Value {
    registry().list(agent_exists)
}

pub(super) fn stop(id: &str) -> Result<(), String> {
    registry()
        .stop(id)
        .map_err(|_| "Could not stop the managed background processes.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::process::Stdio;
    use windows_sys::Win32::Foundation::WAIT_OBJECT_0;

    const ROLE: &str = "OPENRUST_BACKGROUND_FIXTURE_MODE";
    const OWNER: &str = "fixture-agent";

    fn fixture(role: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "background_processes::windows::tests::worker",
                "--nocapture",
            ])
            .env(ROLE, role);
        crate::proc::no_window(&mut command);
        command
    }

    fn notice(child: &mut Child) -> String {
        let output = child.stdout.as_mut().unwrap();
        BufReader::new(output)
            .lines()
            .map(Result::unwrap)
            .find_map(|line| {
                line.split_once("fixture:")
                    .map(|(_, payload)| payload.to_owned())
            })
            .expect("the managed test worker announced its TCP listener")
    }

    #[test]
    fn worker() {
        match std::env::var(ROLE).as_deref() {
            Ok("root") => {
                let mut leaf = fixture("leaf")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                let port = notice(&mut leaf);
                println!("fixture:{}:{port}", leaf.id());
                std::io::stdout().flush().unwrap();
                std::io::stdin()
                    .lock()
                    .read_line(&mut String::new())
                    .unwrap();
            }
            Ok("leaf") => {
                let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                println!("fixture:{}", listener.local_addr().unwrap().port());
                std::io::stdout().flush().unwrap();
                std::thread::sleep(Duration::from_secs(15));
                drop(listener);
            }
            _ => {}
        }
    }

    struct FixtureJob(Arc<Job>);

    impl Drop for FixtureJob {
        fn drop(&mut self) {
            let _ = self.0.terminate();
        }
    }

    struct UntrackedFixture(Child);

    impl Drop for UntrackedFixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn lists_only_a_released_job_and_stops_it_with_its_exact_identity() {
        let mut untracked = UntrackedFixture(
            fixture("leaf")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let unrelated_port: u16 = notice(&mut untracked.0).parse().unwrap();
        let root_command = crate::proc::piped(fixture("root"));
        let (mut root, tracking) = spawn(root_command, OWNER).unwrap();
        let tracking = tracking.expect("the fixture provider must be tracked");
        let cleanup = FixtureJob(tracking.job().clone());
        let output = notice(&mut root);
        let (pid, port) = output.split_once(':').unwrap();
        let pid: u32 = pid.parse().unwrap();
        let port: u16 = port.parse().unwrap();
        let leaf = Member::open(&cleanup.0, pid).expect("the worker inherited the job");
        let id = leaf.id();
        let local = |payload| json!({ "serverId": crate::ob::LOCAL_SERVER, "payload": payload });
        let read = |has_agent| {
            super::super::handle("background-processes:list", &local(Value::Null), |_| {
                has_agent
            })
            .unwrap()
            .unwrap()
        };
        let stop =
            |scope| super::super::handle("background-processes:stop", &scope, |_| true).unwrap();
        assert!(
            !read(true)
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == id)
        );
        assert_eq!(stop(local(json!(id))), Ok(Value::Null));
        assert_eq!(
            unsafe { WaitForSingleObject(leaf._process.as_raw_handle(), 0) },
            WAIT_TIMEOUT
        );

        root.stdin.take().unwrap().write_all(b"release\n").unwrap();
        assert!(root.wait().unwrap().success());
        assert!(tracking.release());
        let listed = read(true);
        let row = listed
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap();
        assert_eq!(row["pid"], pid);
        assert_eq!(row["agentId"], OWNER);
        assert!(row["startedAt"].as_u64().unwrap() > 1_700_000_000_000);
        assert!(row["ports"].as_array().unwrap().contains(&json!(port)));
        assert!(
            !row["ports"]
                .as_array()
                .unwrap()
                .contains(&json!(unrelated_port))
        );
        assert!(
            !listed
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["pid"] == untracked.0.id())
        );
        assert!(row["command"].as_str().unwrap().ends_with(".exe"));
        assert!(
            read(false)
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == id && item["agentId"].is_null())
        );

        assert!(stop(json!({ "serverId": "other", "payload": id })).is_err());
        assert_eq!(stop(local(json!(format!("{pid}:0")))), Ok(Value::Null));
        assert_eq!(
            unsafe { WaitForSingleObject(leaf._process.as_raw_handle(), 0) },
            WAIT_TIMEOUT
        );
        assert_eq!(stop(local(json!(id))), Ok(Value::Null));
        assert_eq!(
            unsafe { WaitForSingleObject(leaf._process.as_raw_handle(), 1000) },
            WAIT_OBJECT_0
        );
        assert!(untracked.0.try_wait().unwrap().is_none());
        assert!(
            !read(true)
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == id)
        );
        assert_eq!(stop(local(json!(id))), Ok(Value::Null));
    }

    #[test]
    fn cancellation_ends_an_active_job_without_publishing_it() {
        let cancel = crate::proc::Cancel::default();
        let mut process = crate::proc::AgentProcess::spawn(
            crate::proc::piped(fixture("root")),
            Some("cancel-fixture"),
            &cancel,
        )
        .unwrap();
        let output = notice(&mut process.child);
        let (pid, _) = output.split_once(':').unwrap();
        let leaf =
            owned(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid.parse().unwrap()) }).unwrap();
        cancel.cancel();
        let _ = process.child.wait().unwrap();
        assert!(!process.finish(true));
        assert_eq!(
            unsafe { WaitForSingleObject(leaf.as_raw_handle(), 1000) },
            WAIT_OBJECT_0
        );
        assert!(
            !list(|_| true)
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["agentId"] == "cancel-fixture")
        );
    }
}
