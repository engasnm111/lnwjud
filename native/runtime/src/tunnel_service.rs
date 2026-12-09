//! Join the download worker and process owner without holding up desktop IPC.

use std::{future::Future, path::Path, time::Duration};

use serde::Serialize;
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};
use uuid::Uuid;

use crate::{
    Result, RuntimeError,
    dependencies::{DependencyBinding, Provider},
    dependency_worker::DependencyStatus,
    tunnel_updates::{TunnelLifecycle, TunnelStart, TunnelState, TunnelUpdates, UpdateState},
};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TunnelStatus {
    provider: Provider,
    pub phase: TunnelPhase,
    selected_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    update: Option<UpdateState>,
}

impl TunnelStatus {
    pub(crate) fn failure(provider: Provider, code: &'static str) -> Self {
        Self {
            provider,
            phase: TunnelPhase::Failed { code },
            selected_version: None,
            update: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub(crate) enum TunnelPhase {
    Preparing,
    Connecting,
    Connected,
    Restarting,
    WaitingForDownload,
    Stopped,
    Failed { code: &'static str },
}

pub(crate) struct TunnelService {
    sender: mpsc::Sender<Control>,
    /// Raised before `Control::Stop` is queued so the supervisor abandons an
    /// in-flight reconcile or restart instead of holding the stop unread.
    interrupt: watch::Sender<()>,
    state: watch::Receiver<TunnelStatus>,
    task: JoinHandle<()>,
}

enum Control {
    Change {
        approval: Uuid,
        restart: bool,
        response: oneshot::Sender<Result<()>>,
    },
    Stop(oneshot::Sender<Result<()>>),
}

impl TunnelService {
    pub fn start(
        data: &Path,
        provider: Provider,
        download: watch::Receiver<DependencyStatus>,
        process: impl TunnelLifecycle + Send + 'static,
        retry_limit: impl Fn() -> Option<u32> + Send + Sync + 'static,
    ) -> Result<Self> {
        let updates = TunnelUpdates::open(data, provider)?;
        let (sender, receiver) = mpsc::channel(2);
        let (interrupt, interrupted) = watch::channel(());
        let (publish, state) = watch::channel(TunnelStatus {
            provider,
            phase: TunnelPhase::Preparing,
            selected_version: None,
            update: None,
        });
        let task = tokio::spawn(supervise(
            updates,
            process,
            download,
            receiver,
            publish,
            interrupted,
            retry_limit,
        ));
        Ok(Self {
            sender,
            interrupt,
            state,
            task,
        })
    }

    pub fn status(&self) -> TunnelStatus {
        self.state.borrow().clone()
    }

    pub fn is_active(&self) -> bool {
        !matches!(
            self.state.borrow().phase,
            TunnelPhase::Stopped | TunnelPhase::Failed { .. }
        )
    }

    pub async fn change(&self, approval: Uuid, restart: bool) -> Result<()> {
        let (response, reply) = oneshot::channel();
        self.sender
            .send(Control::Change {
                approval,
                restart,
                response,
            })
            .await
            .map_err(|_| RuntimeError::Unavailable)?;
        reply.await.map_err(|_| RuntimeError::Unavailable)?
    }

    #[cfg(test)]
    pub(crate) fn fixture_refusing_stop() -> Self {
        let (sender, mut receiver) = mpsc::channel(2);
        let (interrupt, _interrupted) = watch::channel(());
        let (publish, state) = watch::channel(TunnelStatus {
            provider: Provider::TunnelClient,
            phase: TunnelPhase::Connected,
            selected_version: None,
            update: None,
        });
        let task = tokio::spawn(async move {
            let _publish = publish;
            while let Some(control) = receiver.recv().await {
                if let Control::Stop(response) = control {
                    let _ = response.send(Err(RuntimeError::Conflict(
                        "Fixture refused tunnel shutdown".to_owned(),
                    )));
                }
            }
        });
        Self {
            sender,
            interrupt,
            state,
            task,
        }
    }

    pub async fn stop(&self) -> Result<()> {
        self.stop_inner(false).await
    }

    pub(crate) async fn stop_confirmed(&self) -> Result<()> {
        self.stop_inner(true).await
    }

    async fn stop_inner(&self, require_confirmation: bool) -> Result<()> {
        // Raised before the command is queued: a supervisor waiting for tunnel
        // readiness reads the interrupt immediately instead of holding the
        // stop for the whole startup deadline.
        self.interrupt.send_replace(());
        let (response, reply) = oneshot::channel();
        if self.sender.send(Control::Stop(response)).await.is_ok()
            && let Ok(result) = reply.await
        {
            return result;
        }
        if !require_confirmation || self.state.borrow().phase == TunnelPhase::Stopped {
            return Ok(());
        }
        Err(RuntimeError::Conflict(
            "The tunnel supervisor did not confirm shutdown".to_owned(),
        ))
    }
}

impl Drop for TunnelService {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn supervise(
    mut updates: TunnelUpdates,
    mut process: impl TunnelLifecycle,
    mut download: watch::Receiver<DependencyStatus>,
    mut receiver: mpsc::Receiver<Control>,
    publish: watch::Sender<TunnelStatus>,
    mut interrupted: watch::Receiver<()>,
    retry_limit: impl Fn() -> Option<u32> + Sync,
) {
    let mut managed = None;
    let mut deferred = None;
    let mut dirty = true;
    let mut retry = None;
    let mut approved_restart = None;
    let mut backoff = Duration::from_secs(1);
    let mut consecutive_failures = 0u32;
    let mut connected_since = None;
    // `consecutive_failures` is incremented before this is consulted, so a
    // limit of N must accept N: `<` gave a limit of 1 zero restarts.
    let can_retry = |failures| retry_limit().is_some_and(|limit| limit == 0 || failures <= limit);
    let mut health_tick = tokio::time::interval(Duration::from_secs(1));
    health_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if let Some(approval) = approved_restart.take() {
            let Some(result) = unless_stopped(
                &mut interrupted,
                updates.restart(approval, &mut process),
            )
            .await
            else {
                continue;
            };
            match result {
                Ok(event) => publish.send_modify(|state| {
                    state.phase = TunnelPhase::Connected;
                    if let UpdateState::Restarted { version }
                    | UpdateState::RolledBack { version, .. } = &event
                    {
                        state.selected_version = Some(version.clone());
                    }
                    state.update = Some(event);
                }),
                Err(error) => {
                    let running = matches!(process.state(), Ok(TunnelState::Owned { .. }));
                    publish.send_modify(|state| {
                        state.phase = if running {
                            TunnelPhase::Connected
                        } else {
                            TunnelPhase::Failed { code: error.code() }
                        };
                        state.update = Some(UpdateState::CheckFailed { code: error.code() });
                    });
                    if !running {
                        return;
                    }
                }
            }
        } else if dirty && !interrupted.has_changed().unwrap_or(true) {
            dirty = false;
            let dependency = download.borrow_and_update().clone();
            let Some(result) = unless_stopped(
                &mut interrupted,
                reconcile(
                    &mut updates,
                    &mut process,
                    dependency,
                    &publish,
                    managed,
                    deferred.as_deref(),
                ),
            )
            .await
            else {
                continue;
            };
            match result {
                Ok(started) => {
                    managed = started;
                    if managed.is_some() && connected_since.is_none() {
                        connected_since = Some(tokio::time::Instant::now());
                    }
                }
                Err(error) if matches!(process.state(), Ok(TunnelState::Owned { .. })) => {
                    publish.send_modify(|state| {
                        state.update = Some(UpdateState::CheckFailed { code: error.code() })
                    });
                }
                Err(error) => {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    connected_since = None;
                    if can_retry(consecutive_failures)
                        && matches!(process.state(), Ok(TunnelState::Stopped))
                    {
                        retry = Some((tokio::time::Instant::now() + backoff, error.code()));
                        backoff = (backoff * 2).min(Duration::from_secs(60));
                        publish.send_modify(|state| {
                            state.phase = TunnelPhase::Restarting;
                            state.update = Some(UpdateState::CheckFailed { code: error.code() });
                        });
                    } else {
                        publish.send_modify(|state| {
                            state.phase = TunnelPhase::Failed { code: error.code() };
                            state.update = None;
                        });
                        return;
                    }
                }
            }
        }
        tokio::select! {
            command = receiver.recv() => match command {
                None => return,
                Some(Control::Stop(response)) => {
                    // The interrupt is one-shot feedback for the operation
                    // above; consuming it here keeps a failed stop from
                    // suppressing every later reconcile.
                    interrupted.borrow_and_update();
                    let result = stop(&mut process).await;
                    if let Err(error) = result {
                        // The user asked for this tunnel to stop. Leaving
                        // `managed` set made the next health tick restart it
                        // one second later.
                        managed = None;
                        retry = None;
                        let _ = response.send(Err(error));
                        continue;
                    }
                    publish.send_modify(|state| { state.phase = TunnelPhase::Stopped; state.update = None; });
                    let _ = response.send(Ok(()));
                    return;
                }
                Some(Control::Change { approval, restart: false, response }) => {
                    let result = if updates.defer(approval) {
                        publish.send_modify(|state| {
                            if let Some(UpdateState::RestartRequired { to, .. }) = state.update.take() {
                                deferred = Some(to.clone());
                                state.update = Some(UpdateState::Deferred { version: to });
                            }
                        });
                        Ok(())
                    } else {
                        Err(RuntimeError::Conflict("The restart confirmation has expired".to_owned()))
                    };
                    let _ = response.send(result);
                }
                Some(Control::Change { approval, restart: true, response }) => {
                    if !matches!(publish.borrow().update.as_ref(), Some(UpdateState::RestartRequired { approval: current, .. }) if *current == approval) {
                        let _ = response.send(Err(RuntimeError::Conflict("The restart confirmation has expired".to_owned())));
                        continue;
                    }
                    publish.send_modify(|state| { state.phase = TunnelPhase::Restarting; state.update = None; });
                    let _ = response.send(Ok(()));
                    // Handed to the loop above so the restart can be
                    // abandoned for a stop that arrives while it connects.
                    approved_restart = Some(approval);
                }
            },
            next = download.changed() => {
                if next.is_err() { return; }
                if retry.is_none() { dirty = true; }
            }
            _ = health_tick.tick() => {
                if let Some((deadline, code)) = retry {
                    if !can_retry(consecutive_failures) {
                        publish.send_modify(|state| {
                            state.phase = TunnelPhase::Failed { code };
                            state.update = None;
                        });
                        return;
                    }
                    if tokio::time::Instant::now() >= deadline {
                        retry = None;
                        dirty = true;
                    }
                } else if managed.is_some() && !matches!(process.state(), Ok(TunnelState::Owned { .. })) {
                    consecutive_failures = consecutive_failures.saturating_add(1);
                    connected_since = None;
                    if can_retry(consecutive_failures) && matches!(process.state(), Ok(TunnelState::Stopped)) {
                        managed = None;
                        retry = Some((tokio::time::Instant::now() + backoff, "TUNNEL_EXITED"));
                        backoff = (backoff * 2).min(Duration::from_secs(60));
                        publish.send_modify(|state| {
                            state.phase = TunnelPhase::Restarting;
                            state.update = Some(UpdateState::CheckFailed { code: "TUNNEL_EXITED" });
                        });
                    } else {
                        publish.send_modify(|state| {
                            state.phase = TunnelPhase::Failed { code: "TUNNEL_EXITED" };
                            state.update = None;
                        });
                        return;
                    }
                } else if connected_since.is_some_and(|since: tokio::time::Instant| since.elapsed() >= Duration::from_secs(30)) {
                    consecutive_failures = 0;
                    backoff = Duration::from_secs(1);
                }
            }
        }
    }
}

/// Abandon an in-flight tunnel operation when `stop()` asks for shutdown.
///
/// `Control::Stop` shares its queue with every other command, so a reconcile
/// waiting for readiness (45s, or 90s with the rollback start) or a restart
/// kept the stop unread and `close_desktop_inner()` aborted the app update
/// after 18s. Dropping the operation cancels it: a child still waiting for
/// readiness is killed by the `kill_on_drop` set on its command, and an owned
/// child is left for the queued `Control::Stop` to drain and reap.
async fn unless_stopped<T>(
    interrupted: &mut watch::Receiver<()>,
    operation: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        result = operation => Some(result),
        _ = interrupted.changed() => None,
    }
}

async fn reconcile(
    updates: &mut TunnelUpdates,
    process: &mut impl TunnelLifecycle,
    dependency: DependencyStatus,
    publish: &watch::Sender<TunnelStatus>,
    managed: Option<bool>,
    deferred: Option<&str>,
) -> Result<Option<bool>> {
    let verified = match dependency {
        DependencyStatus::Available { binding } => Some(binding),
        DependencyStatus::RetryPending { cached, .. } => cached,
        DependencyStatus::Checking => None,
    };
    if let Some(binding) = verified {
        let event = match (&binding, managed) {
            (DependencyBinding::Auto { staged }, Some(false)) => {
                UpdateState::WaitingForExternalTunnel {
                    version: staged.version.clone(),
                }
            }
            _ => updates.offer(binding, process)?,
        };
        let event = match event {
            UpdateState::RestartRequired {
                ref to, approval, ..
            } if Some(to.as_str()) == deferred => {
                updates.defer(approval);
                UpdateState::Deferred {
                    version: to.clone(),
                }
            }
            event => event,
        };
        publish.send_modify(|state| state.update = Some(event));
    }
    if managed.is_some() {
        return Ok(managed);
    }
    let Some(binding) = updates.selected()? else {
        publish.send_modify(|state| state.phase = TunnelPhase::WaitingForDownload);
        return Ok(None);
    };
    publish.send_modify(|state| state.phase = TunnelPhase::Connecting);
    let TunnelStart { managed, version } = updates.start_selected(binding, process).await?;
    publish.send_modify(|state| {
        state.phase = TunnelPhase::Connected;
        // The release that actually passed readiness: `start_selected` falls
        // back to the previous one when the selected release cannot start,
        // and reporting the failed release here made the UI name a version
        // that was not running.
        state.selected_version = version;
        state.update = None;
    });
    Ok(Some(managed))
}

async fn stop(process: &mut impl TunnelLifecycle) -> Result<()> {
    if let TunnelState::Owned { generation } = process.state()? {
        process.drain_and_stop(generation).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        pin::Pin,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        task::{Context, Poll},
    };

    use super::*;
    use crate::dependencies::stage_fixture;

    struct Process {
        state: TunnelState,
        transitions: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl TunnelLifecycle for Process {
        fn state(&mut self) -> Result<TunnelState> {
            Ok(self.state)
        }

        async fn drain_and_stop(&mut self, generation: u64) -> Result<()> {
            assert_eq!(self.state, TunnelState::Owned { generation });
            self.transitions.lock().unwrap().push("stop".to_owned());
            self.state = TunnelState::Stopped;
            Ok(())
        }

        async fn start_and_wait(&mut self, executable: &Path) -> Result<()> {
            assert_eq!(self.state, TunnelState::Stopped);
            let version = std::fs::read_to_string(executable)?;
            let mut transitions = self.transitions.lock().unwrap();
            transitions.push(version);
            self.state = TunnelState::Owned {
                generation: transitions.len() as u64,
            };
            Ok(())
        }
    }

    async fn observe(
        signal: &mut watch::Receiver<TunnelStatus>,
        ready: impl Fn(&TunnelStatus) -> bool,
    ) -> TunnelStatus {
        tokio::time::timeout(Duration::from_secs(4), signal.wait_for(ready))
            .await
            .expect("expected tunnel service event")
            .expect("service should still be active")
            .clone()
    }

    #[tokio::test]
    async fn update_stop_requires_a_receipt_or_observed_stopped_phase() -> Result<()> {
        let (sender, mut receiver) = mpsc::channel(2);
        let (publish, state) = watch::channel(TunnelStatus {
            provider: Provider::TunnelClient,
            phase: TunnelPhase::Connected,
            selected_version: None,
            update: None,
        });
        let task = tokio::spawn(async move {
            // Simulate the supervisor disappearing without responding to Stop.
            let _ = receiver.recv().await;
        });
        let service = TunnelService {
            sender,
            interrupt: watch::channel(()).0,
            state,
            task,
        };
        assert!(matches!(
            service.stop_confirmed().await,
            Err(RuntimeError::Conflict(_))
        ));
        assert!(matches!(
            service.stop_confirmed().await,
            Err(RuntimeError::Conflict(_))
        ));
        publish.send_modify(|state| state.phase = TunnelPhase::Stopped);
        service.stop_confirmed().await?;
        Ok(())
    }

    #[tokio::test]
    async fn reconnect_retries_failed_start_and_respects_explicit_stop() -> Result<()> {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        struct RetryProcess {
            starts: Arc<AtomicUsize>,
            exited: Arc<AtomicBool>,
            running: bool,
            /// Every attempt fails, so the retry budget itself decides when the
            /// service gives up.
            fail_all: bool,
        }
        impl TunnelLifecycle for RetryProcess {
            fn state(&mut self) -> Result<TunnelState> {
                if self.exited.swap(false, Ordering::SeqCst) {
                    self.running = false;
                }
                Ok(if self.running {
                    TunnelState::Owned { generation: 1 }
                } else {
                    TunnelState::Stopped
                })
            }
            async fn drain_and_stop(&mut self, _: u64) -> Result<()> {
                self.running = false;
                Ok(())
            }
            async fn start_and_wait(&mut self, _: &Path) -> Result<()> {
                let attempt = self.starts.fetch_add(1, Ordering::SeqCst);
                if self.fail_all || attempt == 0 {
                    return Err(RuntimeError::Unavailable);
                }
                self.running = true;
                Ok(())
            }
        }
        let profile = tempfile::tempdir()?;
        let provider = Provider::TunnelClient;
        let binding = stage_fixture(profile.path(), provider, "v0.0.20")?;
        let (_downloads, state) = watch::channel(DependencyStatus::Available { binding });
        let starts = Arc::new(AtomicUsize::new(0));
        let exited = Arc::new(AtomicBool::new(false));
        let service = TunnelService::start(
            profile.path(),
            provider,
            state,
            RetryProcess {
                starts: starts.clone(),
                exited: exited.clone(),
                running: false,
                fail_all: false,
            },
            || Some(0),
        )?;
        let mut status = service.state.clone();
        observe(&mut status, |state| state.phase == TunnelPhase::Restarting).await;
        observe(&mut status, |state| state.phase == TunnelPhase::Connected).await;
        assert_eq!(starts.load(Ordering::SeqCst), 2);
        exited.store(true, Ordering::SeqCst);
        observe(&mut status, |state| state.phase == TunnelPhase::Restarting).await;
        observe(&mut status, |state| state.phase == TunnelPhase::Connected).await;
        assert_eq!(starts.load(Ordering::SeqCst), 3);
        exited.store(true, Ordering::SeqCst);
        observe(&mut status, |state| state.phase == TunnelPhase::Restarting).await;
        service.stop().await?;
        assert_eq!(service.status().phase, TunnelPhase::Stopped);
        assert_eq!(starts.load(Ordering::SeqCst), 3);

        let capped_profile = tempfile::tempdir()?;
        let binding = stage_fixture(capped_profile.path(), provider, "v0.0.20")?;
        let (_downloads, state) = watch::channel(DependencyStatus::Available { binding });
        let capped_starts = Arc::new(AtomicUsize::new(0));
        let capped = TunnelService::start(
            capped_profile.path(),
            provider,
            state,
            RetryProcess {
                starts: capped_starts.clone(),
                exited: Arc::new(AtomicBool::new(false)),
                running: false,
                fail_all: true,
            },
            || Some(1),
        )?;
        let mut status = capped.state.clone();
        observe(&mut status, |state| {
            matches!(state.phase, TunnelPhase::Failed { .. })
        })
        .await;
        // `consecutive_failures` is incremented before `can_retry` looks at it,
        // so a limit of 1 must allow one restart: two start attempts, not one.
        assert_eq!(capped_starts.load(Ordering::SeqCst), 2);
        Ok(())
    }

    #[tokio::test]
    async fn background_checks_defer_or_restart_only_the_approved_owned_generation() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let provider = Provider::TunnelClient;
        let (downloads, state) = watch::channel(DependencyStatus::Checking);
        let transitions = Arc::new(std::sync::Mutex::new(Vec::new()));
        let process = Process {
            state: TunnelState::Stopped,
            transitions: transitions.clone(),
        };
        let service = TunnelService::start(profile.path(), provider, state, process, || None)?;
        let mut status = service.state.clone();
        observe(&mut status, |state| {
            state.phase == TunnelPhase::WaitingForDownload
        })
        .await;
        let candidate = |version| {
            stage_fixture(profile.path(), provider, version)
                .map(|binding| DependencyStatus::Available { binding })
        };
        downloads.send_replace(candidate("v0.0.20")?);
        observe(&mut status, |state| state.phase == TunnelPhase::Connected).await;

        let pending = |status: &TunnelStatus| {
            matches!(status.update, Some(UpdateState::RestartRequired { .. }))
        };
        downloads.send_replace(candidate("v0.0.21")?);
        let Some(UpdateState::RestartRequired { approval, .. }) =
            observe(&mut status, pending).await.update
        else {
            unreachable!()
        };
        service.change(approval, false).await?;
        assert!(service.change(approval, true).await.is_err());
        assert_eq!(*transitions.lock().unwrap(), ["v0.0.20"]);
        downloads.send_replace(candidate("v0.0.21")?);
        observe(&mut status, |state| matches!(&state.update, Some(UpdateState::Deferred { version }) if version == "v0.0.21")).await;

        downloads.send_replace(candidate("v0.0.22")?);
        let Some(UpdateState::RestartRequired { approval, .. }) =
            observe(&mut status, pending).await.update
        else {
            unreachable!()
        };
        assert_eq!(*transitions.lock().unwrap(), ["v0.0.20"]);
        service.change(approval, true).await?;
        observe(&mut status, |state| matches!(&state.update, Some(UpdateState::Restarted { version }) if version == "v0.0.22")).await;
        assert_eq!(*transitions.lock().unwrap(), ["v0.0.20", "stop", "v0.0.22"]);
        service.stop().await?;
        assert_eq!(
            *transitions.lock().unwrap(),
            ["v0.0.20", "stop", "v0.0.22", "stop"]
        );
        Ok(())
    }

    /// A start that never finishes, so the only way out of the supervisor's
    /// reconcile/restart is dropping the future.
    struct PendingStart {
        abandoned: Arc<AtomicUsize>,
    }

    impl Drop for PendingStart {
        fn drop(&mut self) {
            self.abandoned.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl Future for PendingStart {
        type Output = Result<()>;

        fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<()>> {
            Poll::Pending
        }
    }

    enum StartOutcome {
        Ready,
        Pending(PendingStart),
    }

    impl Future for StartOutcome {
        type Output = Result<()>;

        fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Result<()>> {
            match self.get_mut() {
                Self::Ready => Poll::Ready(Ok(())),
                Self::Pending(pending) => Pin::new(pending).poll(context),
            }
        }
    }

    struct HangingProcess {
        state: TunnelState,
        hang: Arc<AtomicBool>,
        entered: Arc<AtomicUsize>,
        abandoned: Arc<AtomicUsize>,
    }

    impl TunnelLifecycle for HangingProcess {
        fn state(&mut self) -> Result<TunnelState> {
            Ok(self.state)
        }

        async fn drain_and_stop(&mut self, generation: u64) -> Result<()> {
            assert_eq!(self.state, TunnelState::Owned { generation });
            self.state = TunnelState::Stopped;
            Ok(())
        }

        fn start_and_wait(&mut self, _: &Path) -> impl Future<Output = Result<()>> + Send {
            self.entered.fetch_add(1, Ordering::SeqCst);
            if self.hang.load(Ordering::SeqCst) {
                return StartOutcome::Pending(PendingStart {
                    abandoned: self.abandoned.clone(),
                });
            }
            assert_eq!(self.state, TunnelState::Stopped);
            self.state = TunnelState::Owned { generation: 1 };
            StartOutcome::Ready
        }
    }

    async fn wait_for_start(entered: &AtomicUsize, target: usize) {
        tokio::time::timeout(Duration::from_secs(4), async {
            while entered.load(Ordering::SeqCst) < target {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the tunnel start should begin");
    }

    #[tokio::test]
    async fn an_explicit_stop_abandons_a_start_that_never_finishes_connecting() -> Result<()> {
        let profile = tempfile::tempdir()?;
        let provider = Provider::TunnelClient;
        let binding = stage_fixture(profile.path(), provider, "v0.0.20")?;
        let (_downloads, download) = watch::channel(DependencyStatus::Available { binding });
        let entered = Arc::new(AtomicUsize::new(0));
        let abandoned = Arc::new(AtomicUsize::new(0));
        let service = TunnelService::start(
            profile.path(),
            provider,
            download,
            HangingProcess {
                state: TunnelState::Stopped,
                hang: Arc::new(AtomicBool::new(true)),
                entered: entered.clone(),
                abandoned: abandoned.clone(),
            },
            || Some(0),
        )?;
        let mut status = service.state.clone();
        observe(&mut status, |state| state.phase == TunnelPhase::Connecting).await;
        wait_for_start(&entered, 1).await;

        // Before the interrupt the stop sat behind a 45s readiness wait, so
        // `close_desktop_inner()`'s 18s deadline aborted every app update.
        tokio::time::timeout(Duration::from_secs(2), service.stop())
            .await
            .expect("a stop must not wait for the startup deadline")?;
        assert_eq!(service.status().phase, TunnelPhase::Stopped);
        assert_eq!(abandoned.load(Ordering::SeqCst), 1);
        Ok(())
    }

    #[tokio::test]
    async fn an_explicit_stop_abandons_a_confirmed_restart_that_never_finishes_connecting()
    -> Result<()> {
        let profile = tempfile::tempdir()?;
        let provider = Provider::TunnelClient;
        let (downloads, download) = watch::channel(DependencyStatus::Checking);
        let hang = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicUsize::new(0));
        let abandoned = Arc::new(AtomicUsize::new(0));
        let service = TunnelService::start(
            profile.path(),
            provider,
            download,
            HangingProcess {
                state: TunnelState::Stopped,
                hang: hang.clone(),
                entered: entered.clone(),
                abandoned: abandoned.clone(),
            },
            || Some(0),
        )?;
        let mut status = service.state.clone();
        observe(&mut status, |state| {
            state.phase == TunnelPhase::WaitingForDownload
        })
        .await;
        downloads.send_replace(DependencyStatus::Available {
            binding: stage_fixture(profile.path(), provider, "v0.0.20")?,
        });
        observe(&mut status, |state| state.phase == TunnelPhase::Connected).await;

        // The next release is only installed after confirmation, and its start
        // never becomes ready.
        hang.store(true, Ordering::SeqCst);
        downloads.send_replace(DependencyStatus::Available {
            binding: stage_fixture(profile.path(), provider, "v0.0.21")?,
        });
        let Some(UpdateState::RestartRequired { approval, .. }) = observe(&mut status, |state| {
            matches!(state.update, Some(UpdateState::RestartRequired { .. }))
        })
        .await
        .update
        else {
            unreachable!()
        };
        service.change(approval, true).await?;
        wait_for_start(&entered, 2).await;

        tokio::time::timeout(Duration::from_secs(2), service.stop())
            .await
            .expect("a stop must not wait for the rollback start")?;
        assert_eq!(service.status().phase, TunnelPhase::Stopped);
        assert_eq!(abandoned.load(Ordering::SeqCst), 1);
        Ok(())
    }
}
