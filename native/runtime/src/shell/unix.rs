use std::{
    io::{self, Read},
    mem::MaybeUninit,
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, Command, ExitStatus},
    thread,
    time::{Duration, Instant},
};

use super::{CapturedOutput, ShellOutput};
use crate::{Result, RuntimeError};

pub(crate) fn isolate_process_group(command: &mut Command) {
    // SAFETY: only async-signal-safe operations run between fork and exec.
    // A private session prevents unrelated processes from joining the shell group.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

pub(super) fn run(
    command: &mut Command,
    deadline: Instant,
    limit: usize,
    job: &crate::process_activity::ShellJob<'_>,
) -> Result<ShellOutput> {
    isolate_process_group(command);
    let mut child = command.spawn().map_err(|error| {
        RuntimeError::Input(format!("The shell command could not be started: {error}"))
    })?;
    let mut stdout = CapturedOutput::default();
    let mut stderr = CapturedOutput::default();
    // Reaping a shell before its inherited pipes close would release its PID
    // for reuse while we might still need to signal its process group.
    let mut stopped = false;
    let mut cancelled = || {
        stopped = Instant::now() < deadline && job.cancelled();
        stopped
    };
    let result = drain(
        &mut child,
        [&mut stdout, &mut stderr],
        &job.activity(),
        deadline,
        limit,
        &mut cancelled,
    )
    .and_then(|complete| {
        if complete {
            wait_until(&mut child, deadline, &mut cancelled)
        } else {
            Ok(None)
        }
    });
    if !matches!(result, Ok(Some(_))) {
        stop_group(&mut child).map_err(|error| {
            RuntimeError::Input(format!("Shell process group cleanup unverified: {error}"))
        })?;
    }
    let status = result?;
    Ok(ShellOutput {
        status,
        timed_out: status.is_none() && !stopped,
        stdout,
        stderr,
    })
}

fn poll_pipe(pipe: &impl AsRawFd) -> io::Result<libc::pollfd> {
    let fd = pipe.as_raw_fd();
    // SAFETY: the pipe owns this descriptor throughout the drain loop.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    })
}

fn drain(
    child: &mut Child,
    outputs: [&mut CapturedOutput; 2],
    activity: &crate::process_activity::Activity,
    deadline: Instant,
    limit: usize,
    cancelled: &mut impl FnMut() -> bool,
) -> io::Result<bool> {
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Missing stdout"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("Missing stderr"))?;
    let mut fds = [poll_pipe(&stdout)?, poll_pipe(&stderr)?];
    let readers: [&mut dyn Read; 2] = [&mut stdout, &mut stderr];
    let mut buffer = [0; 64 * 1024];
    while fds.iter().any(|p| p.fd >= 0) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || cancelled() {
            // A descendant may have started a new session. Close our ends
            // here even if a writer outside the group keeps the pipes open.
            for (output, pipe) in outputs.into_iter().zip(fds) {
                output.truncated |= pipe.fd >= 0;
            }
            return Ok(false);
        }
        let millis = remaining.as_millis().clamp(1, 50) as i32;
        // SAFETY: poll receives exactly the two live entries in the array.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, millis) } == -1 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        // One chunk per ready stream keeps a busy writer from starving the
        // other stream or delaying the next deadline check.
        for (i, pipe) in fds.iter_mut().enumerate() {
            if pipe.revents == 0 {
                continue;
            }
            match readers[i].read(&mut buffer) {
                Ok(0) => pipe.fd = -1,
                Ok(n) => {
                    activity.output(i == 1);
                    outputs[i].append(&buffer[..n], limit)
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(true)
}

fn wait_until(
    child: &mut Child,
    deadline: Instant,
    cancelled: &mut impl FnMut() -> bool,
) -> io::Result<Option<ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || cancelled() {
            return Ok(None);
        }
        thread::sleep(remaining.min(Duration::from_millis(5)));
    }
}

// Darwin excludes zombies when signalling a process group. If only the
// unreaped leader remains, killpg can return EPERM. Accept that case only
// with independent proof that the child exited and the group is now absent.
pub(crate) fn check_signal_error(child: &mut Child, error: io::Error) -> io::Result<()> {
    match error.raw_os_error() {
        Some(libc::ESRCH) => return Ok(()),
        Some(libc::EPERM) if child.try_wait()?.is_some() => {
            // SAFETY: signal 0 checks existence only. The PID can be reused
            // after try_wait, so never send a real signal here or afterwards.
            if unsafe { libc::killpg(child.id() as libc::pid_t, 0) } == -1
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                return Ok(());
            }
        }
        _ => {}
    }
    Err(error)
}

// Call only while exclusively holding the unreaped child spawned in its own session.
pub(crate) fn signal_process_group(child_id: u32) -> io::Result<()> {
    let pid = child_id as libc::pid_t;
    if pid <= 1 {
        return Err(io::Error::other("Invalid process group"));
    }
    // SAFETY: waitid writes to siginfo without reaping. If the child is no
    // longer ours, never signal a group by its potentially recycled number.
    let mut info = MaybeUninit::<libc::siginfo_t>::uninit();
    let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    if unsafe { libc::waitid(libc::P_PID, child_id, info.as_mut_ptr(), flags) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: setsid made this unreaped child the private group leader.
    if unsafe { libc::killpg(pid, libc::SIGKILL) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn stop_group(child: &mut Child) -> io::Result<()> {
    if let Err(error) = signal_process_group(child.id()) {
        check_signal_error(child, error)?;
    }
    if wait_until(
        child,
        Instant::now() + Duration::from_millis(500),
        &mut || false,
    )?
    .is_none()
    {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Shell exit unconfirmed",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exited_group_leader_is_reaped_before_checking_for_remaining_members() -> io::Result<()> {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 7"])
            .process_group(0)
            .spawn()?;
        // SAFETY: wait for this child's exit without releasing its process ID.
        let mut info = MaybeUninit::<libc::siginfo_t>::uninit();
        if unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        } == -1
        {
            return Err(io::Error::last_os_error());
        }
        check_signal_error(&mut child, io::Error::from_raw_os_error(libc::EPERM))?;
        assert_eq!(child.wait()?.code(), Some(7));
        Ok(())
    }

    #[test]
    fn permission_errors_never_hide_an_active_group() -> io::Result<()> {
        let mut child = Command::new("/bin/cat")
            .stdin(std::process::Stdio::piped())
            .process_group(0)
            .spawn()?;
        let result = check_signal_error(&mut child, io::Error::from_raw_os_error(libc::EPERM));
        drop(child.stdin.take());
        child.wait()?;
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EPERM));
        Ok(())
    }
}
