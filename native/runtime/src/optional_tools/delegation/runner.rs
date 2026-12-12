use super::*;
use ledger::{Job, Phase};
use std::{fs::File, io::Read, path::Path, process::Stdio};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{sleep, timeout},
};

const TIMEOUT: Duration = Duration::from_secs(40);
const POLL: Duration = Duration::from_millis(80);
const MAX_EXECUTABLE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone)]
pub(super) struct Executable {
    pub(super) path: PathBuf,
    pub(super) digest: String,
}

fn fingerprint(path: &Path) -> Result<(File, String)> {
    if !path.is_absolute() || dunce::canonicalize(path)? != path {
        return Err(RuntimeError::Denied("Codex executable path changed".into()));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Keep the executable pinned against replacement through process start.
        options.share_mode(1);
    }
    let mut file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_EXECUTABLE_BYTES {
        return Err(invalid(
            "Choose a regular Codex CLI executable within 512 MiB",
        ));
    }
    let mut hash = Sha256::new();
    let mut bytes = 0_u64;
    let mut chunk = [0_u8; 32768];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        bytes += n as u64;
        if bytes > metadata.len() {
            return Err(RuntimeError::Conflict(
                "Codex executable grew during verification".into(),
            ));
        }
        hash.update(&chunk[..n]);
    }
    if bytes != metadata.len() || file.metadata()?.modified()? != metadata.modified()? {
        return Err(RuntimeError::Conflict(
            "Codex executable changed during verification".into(),
        ));
    }
    Ok((file, hex::encode(hash.finalize())))
}

impl Executable {
    pub(super) fn inspect(path: PathBuf) -> Result<Self> {
        let (_, digest) = fingerprint(&path)?;
        Ok(Self { path, digest })
    }

    fn verify(&self) -> Result<File> {
        let (file, digest) = fingerprint(&self.path)?;
        if digest != self.digest {
            return Err(RuntimeError::Denied(
                "Codex changed after approval. Request a fresh approval".into(),
            ));
        }
        Ok(file)
    }
}

struct Completion(Arc<Job>);
impl Drop for Completion {
    fn drop(&mut self) {
        // Runtime shutdown, future cancellation or panic cannot leave an active
        // slot behind. finish() never overwrites an existing terminal outcome.
        self.0.finish(Phase::Cancelled, None);
    }
}

pub(super) fn start(group: &Arc<Group>, request: Launch) {
    for (work, task) in request.tasks.into_iter().zip(&group.tasks) {
        let guard = Completion(task.clone());
        let group = group.clone();
        let kind = request.kind;
        let executable = request.executable.clone();
        tokio::spawn(async move {
            let task = &guard.0;
            let (state, output) = tokio::select! {
                biased;
                ()=cancelled(group.owner(),task)=>(Phase::Cancelled,None),
                result=run(&group,task,kind,work,executable)=>result.unwrap_or((Phase::Failed,None)),
            };
            task.finish(state, output);
            drop(guard);
            ledger::cleanup();
        });
    }
    tokio::spawn(async {
        sleep(Duration::from_secs(15 * 60)).await;
        ledger::cleanup();
    });
}

async fn cancelled(owner: &Owner, task: &Job) {
    while owner.alive() && !task.cancelled() {
        sleep(POLL).await;
    }
}

pub(super) fn dependencies(group: &Group, work: &Work) -> Result<Phase> {
    let mut waiting = false;
    for key in &work.depends_on {
        let dependency = group
            .tasks
            .iter()
            .find(|task| &task.key == key)
            .ok_or(RuntimeError::Unavailable)?;
        match dependency.phase()? {
            Phase::Completed => (),
            phase if phase.terminal() => return Ok(Phase::Skipped),
            _ => waiting = true,
        }
    }
    Ok(if waiting {
        Phase::Queued
    } else {
        Phase::Running
    })
}

async fn run(
    group: &Group,
    task: &Job,
    kind: &str,
    work: Work,
    executable: Executable,
) -> Result<(Phase, Option<String>)> {
    loop {
        match dependencies(group, &work)? {
            Phase::Queued => sleep(POLL).await,
            Phase::Skipped => return Ok((Phase::Skipped, None)),
            _ => break,
        }
    }
    let owner = group.owner();
    let request = async {
        let pinned = executable.clone();
        let file = tokio::task::spawn_blocking(move || pinned.verify())
            .await
            .map_err(|_| RuntimeError::Unavailable)??;
        owner.check(kind)?;
        task.begin()?;
        run_process(owner, task, &executable, &file, &work.instruction).await
    };
    match timeout(TIMEOUT, request).await {
        Ok(Ok(output)) => Ok((Phase::Completed, Some(output))),
        Ok(Err(error)) => Err(error),
        Err(_) => Ok((Phase::TimedOut, None)),
    }
}

#[cfg(unix)]
struct ProcessGroup(Option<i32>);
#[cfg(unix)]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            // SAFETY: the group was created by this invocation. Its leader has
            // not been reaped, so the PID cannot refer to an unrelated process.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
}

async fn run_process(
    owner: &Owner,
    task: &Job,
    executable: &Executable,
    file: &File,
    instruction: &str,
) -> Result<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let pin = file.metadata()?;
        let current = std::fs::metadata(&executable.path)?;
        if pin.dev() != current.dev() || pin.ino() != current.ino() {
            return Err(RuntimeError::Denied(
                "The approved executable was replaced".into(),
            ));
        }
    }
    #[cfg(windows)]
    let _ = file;
    let mut command = tokio::process::Command::new(&executable.path);
    command
        .args(CODEX_EXEC_ARGS)
        .current_dir(&owner.root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if !owner.alive() || task.cancelled() {
        return Err(RuntimeError::Unavailable);
    }
    #[cfg(windows)]
    let (mut child, _tree) = crate::windows_process_tree::spawn_async(&mut command).await?;
    #[cfg(unix)]
    let mut child = command.process_group(0).spawn()?;
    #[cfg(unix)]
    let mut group = ProcessGroup(Some(
        child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .filter(|id| *id > 1)
            .ok_or(RuntimeError::Unavailable)?,
    ));
    let mut stdin = child.stdin.take().ok_or(RuntimeError::Unavailable)?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or(RuntimeError::Unavailable)?
        .take(super::super::OUTPUT_LIMIT + 1);
    stdin.write_all(instruction.as_bytes()).await?;
    stdin.shutdown().await?;
    drop(stdin);
    let mut body = Vec::new();
    stdout.read_to_end(&mut body).await?;
    if body.len() as u64 > super::super::OUTPUT_LIMIT {
        return Err(RuntimeError::Limit("Codex output exceeds 64 KiB".into()));
    }
    let status = child.wait().await?;
    #[cfg(unix)]
    {
        group.0 = None;
    }
    if !status.success() {
        return Err(RuntimeError::Conflict(
            "Codex did not complete successfully".into(),
        ));
    }
    if crate::files::contains_credentials(&body) {
        return Err(crate::files::secret_access_denied());
    }
    let text = String::from_utf8(body).map_err(|_| invalid("Expected UTF-8 Codex output"))?;
    Ok(text.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_invalidates_executable_fingerprint_without_running_it() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("fixture");
        std::fs::write(&path, b"non-executable placeholder")?;
        let approved = Executable::inspect(dunce::canonicalize(&path)?)?;
        std::fs::write(&path, b"different contents")?;
        assert!(matches!(approved.verify(), Err(RuntimeError::Denied(_))));
        Ok(())
    }
}
