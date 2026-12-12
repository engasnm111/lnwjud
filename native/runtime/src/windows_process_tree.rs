//! Process lifetime containment for bounded, non-durable Windows commands.
//! The child is created suspended, assigned to a kill-on-close job, then
//! resumed. No command code can run before assignment succeeds.
use std::{
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
    ptr,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
            QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
        },
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
        },
    },
};

pub(crate) const CREATION_FLAGS: u32 = CREATE_NO_WINDOW | CREATE_SUSPENDED;

pub(crate) struct ProcessTree {
    job: OwnedHandle,
}

impl ProcessTree {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: unnamed, non-inheritable job; the returned handle is owned.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { job })
    }

    // Caller owns the suspended process and must terminate it on any error.
    pub(crate) fn attach_and_resume(&self, process: RawHandle, pid: u32) -> io::Result<()> {
        if unsafe { AssignProcessToJobObject(self.job.as_raw_handle(), process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let thread = suspended_thread(pid)?;
        // Only the single initial suspended thread is expected before user code runs.
        let previous = unsafe { ResumeThread(thread.as_raw_handle()) };
        if previous == u32::MAX {
            return Err(io::Error::last_os_error());
        }
        if previous != 1 {
            return Err(io::Error::other(
                "Unexpected initial thread suspension state",
            ));
        }
        Ok(())
    }

    pub(crate) fn active(&self) -> io::Result<bool> {
        let mut counts = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        let ok = unsafe {
            QueryInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&mut counts as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                std::mem::size_of_val(&counts) as u32,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(counts.ActiveProcesses != 0)
    }

    pub(crate) fn wait(
        &self,
        child: &mut std::process::Child,
        started: Instant,
        timeout: Duration,
    ) -> io::Result<(Option<std::process::ExitStatus>, bool)> {
        self.wait_cancellable(child, started, timeout, || false)
    }

    pub(crate) fn wait_cancellable(
        &self,
        child: &mut std::process::Child,
        started: Instant,
        timeout: Duration,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<(Option<std::process::ExitStatus>, bool)> {
        loop {
            let status = child.try_wait()?;
            // A successful parent exit is not proof that its descendants exited.
            if let Some(status) = status
                && !self.active()?
            {
                return Ok((Some(status), false));
            }
            let expired = started.elapsed() >= timeout;
            if expired || cancelled() {
                self.terminate()?;
                child.wait()?;
                return Ok((None, expired));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub(crate) fn terminate(&self) -> io::Result<()> {
        if !self.active()? {
            return Ok(());
        }
        if unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.active()? {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Windows process tree termination unverified",
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}

fn suspended_thread(pid: u32) -> io::Result<OwnedHandle> {
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut available = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    let mut found = None;
    while available != 0 {
        if entry.th32OwnerProcessID == pid {
            if found.is_some() {
                return Err(io::Error::other("Suspended process has multiple threads"));
            }
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                return Err(io::Error::last_os_error());
            }
            found = Some(unsafe { OwnedHandle::from_raw_handle(thread) });
        }
        entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
        available = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(error);
    }
    found.ok_or_else(|| io::Error::other("Initial process thread was not found"))
}

pub(crate) fn spawn(
    command: &mut std::process::Command,
) -> io::Result<(std::process::Child, ProcessTree)> {
    use std::os::windows::process::CommandExt;
    let tree = ProcessTree::new()?;
    command.creation_flags(CREATION_FLAGS);
    let mut child = command.spawn()?;
    if let Err(error) = tree.attach_and_resume(child.as_raw_handle(), child.id()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok((child, tree))
}

pub(crate) async fn spawn_async(
    command: &mut tokio::process::Command,
) -> io::Result<(tokio::process::Child, ProcessTree)> {
    let tree = ProcessTree::new()?;
    command.creation_flags(CREATION_FLAGS);
    let mut child = command.spawn()?;
    let result = child
        .raw_handle()
        .zip(child.id())
        .ok_or_else(|| io::Error::other("Suspended process handle unavailable"))
        .and_then(|(handle, pid)| tree.attach_and_resume(handle, pid));
    if let Err(error) = result {
        let _ = child.start_kill();
        let _ = child.wait().await;
        return Err(error);
    }
    Ok((child, tree))
}
