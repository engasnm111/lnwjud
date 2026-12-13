//! Measure only this runtime and child objects still held by the provider.
//! CPU is the lifetime average, normalized over logical processors.
use std::process::Child;

pub(crate) struct Sample {
    pub bytes: u64,
    pub cpu: Option<f64>,
}

impl Sample {
    fn new(bytes: u64, cpu_seconds: f64, elapsed: f64) -> Self {
        let cpu = std::thread::available_parallelism().ok().and_then(|count| {
            let value = 100.0 * cpu_seconds / elapsed / count.get() as f64;
            (elapsed > 0.0 && value.is_finite() && value >= 0.0).then_some(value)
        });
        Self { bytes, cpu }
    }
}

#[cfg(windows)]
pub(crate) fn sample(child: Option<&Child>) -> Option<Sample> {
    use std::{
        os::windows::io::AsRawHandle,
        time::{SystemTime, UNIX_EPOCH},
    };
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
    };
    let seconds =
        |t: FILETIME| (((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64) as f64 / 1e7;
    // SAFETY: the child retains its live handle for the call. The pseudo-handle
    // belongs to this process. All out parameters are allocated here.
    unsafe {
        let handle = child
            .map(|c| c.as_raw_handle())
            .unwrap_or_else(|| GetCurrentProcess());
        let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        let size = std::mem::size_of_val(&counters) as u32;
        counters.cb = size;
        if K32GetProcessMemoryInfo(handle, &mut counters, size) == 0 {
            return None;
        }
        let mut times = [std::mem::zeroed::<FILETIME>(); 4];
        let [start, end, kernel, user] = &mut times;
        if GetProcessTimes(handle, start, end, kernel, user) == 0 {
            return Some(Sample {
                bytes: counters.WorkingSetSize as u64,
                cpu: None,
            });
        }
        if seconds(*end) != 0.0 {
            return None;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs_f64()
            + 11644473600.0;
        Some(Sample::new(
            counters.WorkingSetSize as u64,
            seconds(*kernel) + seconds(*user),
            now - seconds(*start),
        ))
    }
}

#[cfg(target_os = "linux")]
fn statm_resident_pages(statm: &str) -> Option<u64> {
    statm.split_ascii_whitespace().nth(1)?.parse().ok()
}

#[cfg(target_os = "linux")]
pub(crate) fn sample(child: Option<&Child>) -> Option<Sample> {
    let pid = child.map(Child::id).unwrap_or_else(std::process::id);
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<_> = stat.rsplit_once(')')?.1.split_ascii_whitespace().collect();
    let number = |index: usize| fields.get(index - 3)?.parse::<u64>().ok();
    let uptime = std::fs::read_to_string("/proc/uptime")
        .ok()?
        .split_ascii_whitespace()
        .next()?
        .parse::<f64>()
        .ok()?;
    // SAFETY: sysconf has no pointer parameters.
    let (ticks, page) = unsafe {
        (
            libc::sysconf(libc::_SC_CLK_TCK),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    if ticks <= 0 || page <= 0 {
        return None;
    }
    let mut resident = number(24)?;
    if child.is_none() && resident == 0 {
        // User-mode emulation can leave the runtime's own stat RSS field empty.
        // Read only self here so we never resample a potentially recycled child PID.
        resident = statm_resident_pages(&std::fs::read_to_string("/proc/self/statm").ok()?)?;
    }
    Some(Sample::new(
        resident.checked_mul(page as u64)?,
        (number(14)? + number(15)?) as f64 / ticks as f64,
        uptime - number(22)? as f64 / ticks as f64,
    ))
}

#[cfg(target_os = "macos")]
pub(crate) fn sample(child: Option<&Child>) -> Option<Sample> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let pid = child.map(Child::id).unwrap_or_else(std::process::id) as i32;
    let mut info = std::mem::MaybeUninit::<libc::proc_taskallinfo>::uninit();
    let size = std::mem::size_of_val(&info) as i32;
    // SAFETY: PROC_PIDTASKALLINFO writes exactly this structure on success.
    let info = unsafe {
        if libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKALLINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        ) != size
        {
            return None;
        }
        info.assume_init()
    };
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs_f64()
        - info.pbsd.pbi_start_tvsec as f64
        - info.pbsd.pbi_start_tvusec as f64 / 1e6;
    Some(Sample::new(
        info.ptinfo.pti_resident_size,
        (info.ptinfo.pti_total_user + info.ptinfo.pti_total_system) as f64 / 1e9,
        elapsed,
    ))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub(crate) fn sample(_: Option<&Child>) -> Option<Sample> {
    None
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    #[test]
    fn statm_reports_resident_pages_not_virtual_or_shared_pages() {
        use super::statm_resident_pages;
        assert_eq!(
            statm_resident_pages("37907 2117 1128 1173 0 35655 0\n"),
            Some(2117)
        );
        assert_eq!(statm_resident_pages("10\t0 0"), Some(0));
        assert_eq!(statm_resident_pages("100"), None);
        assert_eq!(statm_resident_pages("100 -1"), None);
    }

    #[test]
    fn runtime_has_observed_memory() {
        let sample = super::sample(None).expect("native runtime RSS");
        assert!(sample.bytes > 0);
        assert!(sample.cpu.is_none_or(|cpu| cpu.is_finite() && cpu >= 0.0));
    }
}
