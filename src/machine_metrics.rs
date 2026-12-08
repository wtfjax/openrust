//! Local disk, physical memory, and CPU measurements for Settings > Storage.

use serde_json::{Value, json};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
static CPU_SAMPLE: Mutex<Option<CpuReading>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct CpuTimes {
    idle: u64,
    total: u64,
}

struct CpuReading {
    at: Instant,
    times: CpuTimes,
    percent: Option<u64>,
}

pub fn read(path: &Path) -> Value {
    let disk = fs4::statvfs(path).ok();
    let memory = memory_bytes();
    let cpu = cpu_percent();
    let bytes = |value: Option<u64>| value.map(crate::storage::safe_bytes);
    json!({
        "diskUsedBytes": bytes(disk.as_ref().map(|d| d.total_space().saturating_sub(d.free_space()))),
        "diskFreeBytes": bytes(disk.as_ref().map(|d| d.available_space())),
        "diskTotalBytes": bytes(disk.as_ref().map(|d| d.total_space())),
        "memoryAvailableBytes": bytes(memory.map(|(available, _)| available)),
        "memoryTotalBytes": bytes(memory.map(|(_, total)| total)),
        "cpuPercent": cpu,
        "cpuMillicores": logical_cpus() * 1_000,
        "checkedAt": crate::ob::iso(crate::store::now_ms()),
    })
}

fn cpu_percent() -> Option<u64> {
    let mut reading = CPU_SAMPLE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(previous) = reading.as_ref()
        && previous.at.elapsed() < SAMPLE_INTERVAL
    {
        return previous.percent;
    }
    let before = match reading.as_ref() {
        Some(previous) => previous.times,
        None => {
            let times = cpu_times()?;
            std::thread::sleep(SAMPLE_INTERVAL);
            times
        }
    };
    let times = cpu_times()?;
    let percent = percent_busy(before, times);
    *reading = Some(CpuReading {
        at: Instant::now(),
        times,
        percent,
    });
    percent
}

fn percent_busy(before: CpuTimes, after: CpuTimes) -> Option<u64> {
    let total = after.total.checked_sub(before.total)?;
    let idle = after.idle.checked_sub(before.idle)?;
    let busy = total.saturating_sub(idle);
    (total > 0).then(|| (100.0 * busy as f64 / total as f64).round() as u64)
}

#[cfg(windows)]
fn logical_cpus() -> usize {
    use windows_sys::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount};
    unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS).max(1) as usize }
}

#[cfg(not(windows))]
fn logical_cpus() -> usize {
    std::thread::available_parallelism().map_or(1, |count| count.get())
}

#[cfg(windows)]
fn memory_bytes() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0)
        .then_some((status.ullAvailPhys, status.ullTotalPhys))
}

#[cfg(windows)]
fn cpu_times() -> Option<CpuTimes> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::GetSystemTimes;
    let ticks = |filetime: FILETIME| {
        (u64::from(filetime.dwHighDateTime) << 32) | u64::from(filetime.dwLowDateTime)
    };
    let mut idle = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    // Windows includes idle time in the kernel counter.
    (unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } != 0).then(|| CpuTimes {
        idle: ticks(idle),
        total: ticks(kernel) + ticks(user),
    })
}

#[cfg(target_os = "linux")]
fn memory_bytes() -> Option<(u64, u64)> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let bytes = |key: &str| -> Option<u64> {
        info.lines()
            .find_map(|line| line.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1_024)
    };
    Some((bytes("MemAvailable:")?, bytes("MemTotal:")?))
}

#[cfg(target_os = "linux")]
fn cpu_times() -> Option<CpuTimes> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let mut values = stat.lines().next()?.split_whitespace();
    if values.next()? != "cpu" {
        return None;
    }
    // Guest time is already included in user and nice time.
    let times: Vec<u64> = values
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    Some(CpuTimes {
        idle: *times.get(3)? + times.get(4).copied().unwrap_or_default(),
        total: times.iter().sum(),
    })
}

#[cfg(not(any(windows, target_os = "linux")))]
fn memory_bytes() -> Option<(u64, u64)> {
    None
}

#[cfg(not(any(windows, target_os = "linux")))]
fn cpu_times() -> Option<CpuTimes> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_reports_rounded_usage_and_ignores_reset_counters() {
        let old = CpuTimes {
            idle: 15,
            total: 20,
        };
        let new = CpuTimes {
            idle: 21,
            total: 29,
        };
        assert_eq!(percent_busy(old, new), Some(33));
        assert_eq!(percent_busy(new, new), None);
        assert_eq!(percent_busy(new, old), None);
    }
}
