//! Activation policy for app-managed tunnel releases.

use std::{
    fs::{File, OpenOptions},
    future::Future,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    Result, RuntimeError,
    dependencies::{
        DependencyBinding, Provider, StagedExecutable, manual_binding, provision, read_staged,
    },
    store::Store,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelState {
    Stopped,
    Owned { generation: u64 },
    ExternalOrUnverified,
}

/// Implemented by the single profile runtime that owns the process. A failed
/// start must clean up that attempt before returning to the coordinator.
pub trait TunnelLifecycle {
    fn state(&mut self) -> Result<TunnelState>;

    fn drain_and_stop(
        &mut self,
        expected_generation: u64,
    ) -> impl Future<Output = Result<()>> + Send;

    fn start_and_wait(&mut self, executable: &Path) -> impl Future<Output = Result<()>> + Send;
}

/// What a profile runtime actually started.
///
/// `version` is the release that passed readiness, which differs from the
/// selected binding when the selected release failed and the previous one was
/// restored.
pub(crate) struct TunnelStart {
    pub managed: bool,
    pub version: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(
    tag = "state",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum UpdateState {
    Manual {
        path: PathBuf,
        present: bool,
    },
    Current {
        version: String,
    },
    ReadyOnNextStart {
        version: String,
    },
    RestartRequired {
        approval: Uuid,
        from: String,
        to: String,
    },
    WaitingForExternalTunnel {
        version: String,
    },
    PreviouslyFailed {
        version: String,
    },
    Deferred {
        version: String,
    },
    CheckFailed {
        code: &'static str,
    },
    Restarted {
        version: String,
    },
    RolledBack {
        version: String,
        failed: String,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
struct InstalledVersion {
    version: String,
    release_sha256: String,
    executable_sha256: String,
}

impl InstalledVersion {
    fn from_verified(executable: &StagedExecutable) -> Self {
        Self {
            version: executable.version.clone(),
            release_sha256: executable.release_sha256.clone(),
            executable_sha256: executable.sha256.clone(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Selection {
    selected: InstalledVersion,
    ready: bool,
    previous: Option<InstalledVersion>,
    failed_release: Option<String>,
}

struct PendingRestart {
    approval: Uuid,
    generation: u64,
    before: InstalledVersion,
    after: InstalledVersion,
}

pub struct TunnelUpdates {
    data: PathBuf,
    provider: Provider,
    store: Store,
    settings_key: String,
    pending: Option<PendingRestart>,
    _owner: File,
}

impl TunnelUpdates {
    pub fn open(data: &Path, provider: Provider) -> Result<Self> {
        let store = Store::open(data)?;
        let data = dunce::canonicalize(data)?;
        let lock_name = format!("{}-activation.lock", provider.folder());
        let owner = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(data.join(lock_name))?;
        owner
            .try_lock()
            .map_err(|_| refused("Another runtime owns this tunnel's lifecycle"))?;
        Ok(Self {
            data,
            provider,
            store,
            settings_key: format!("native_dependency_selection:{}", provider.folder()),
            pending: None,
            _owner: owner,
        })
    }

    /// Returns a verified local selection for first launch or offline restart.
    pub fn selected(&self) -> Result<Option<DependencyBinding>> {
        if let Some(binding) = manual_binding(&self.store, self.provider)? {
            return Ok(Some(binding));
        }
        self.load()?
            .map(|record| {
                Ok(DependencyBinding::Auto {
                    staged: self.verify(&record.selected)?,
                })
            })
            .transpose()
    }

    pub async fn refresh(&mut self, runtime: &mut impl TunnelLifecycle) -> Result<UpdateState> {
        let candidate = provision(&self.data, self.provider).await?;
        self.offer(candidate, runtime)
    }

    pub(crate) fn offer(
        &mut self,
        candidate: DependencyBinding,
        runtime: &mut impl TunnelLifecycle,
    ) -> Result<UpdateState> {
        if let Some(DependencyBinding::Manual { path, present }) =
            manual_binding(&self.store, self.provider)?
        {
            self.pending = None;
            return Ok(UpdateState::Manual { path, present });
        }
        let DependencyBinding::Auto { staged } = candidate else {
            return Err(refused("The tunnel path changed during the update check"));
        };
        let candidate = InstalledVersion::from_verified(&staged);
        let recorded = self.load()?;
        if let Some(record) = &recorded {
            if record.selected == candidate
                || version_parts(&candidate.version)? < version_parts(&record.selected.version)?
            {
                self.pending = None;
                return Ok(UpdateState::Current {
                    version: record.selected.version.clone(),
                });
            }
            if candidate.version == record.selected.version {
                return Err(refused(
                    "The publisher changed the digest of an already selected release",
                ));
            }
            if record.failed_release.as_deref() == Some(&candidate.release_sha256) {
                self.pending = None;
                return Ok(UpdateState::PreviouslyFailed {
                    version: candidate.version,
                });
            }
        }

        match runtime.state()? {
            TunnelState::Stopped => {
                self.pending = None;
                self.save(&Selection {
                    selected: candidate.clone(),
                    ready: false,
                    previous: recorded.and_then(|record| {
                        if record.ready {
                            Some(record.selected)
                        } else {
                            record.previous
                        }
                    }),
                    failed_release: None,
                })?;
                Ok(UpdateState::ReadyOnNextStart {
                    version: candidate.version,
                })
            }
            TunnelState::ExternalOrUnverified => {
                self.pending = None;
                Ok(UpdateState::WaitingForExternalTunnel {
                    version: candidate.version,
                })
            }
            TunnelState::Owned { generation } => {
                let before = recorded.filter(|record| record.ready).ok_or_else(|| refused(
                    "A running managed tunnel must have a verified executable to roll back to"
                ))?.selected;
                if self.pending.as_ref().is_none_or(|pending| {
                    pending.generation != generation
                        || pending.before != before
                        || pending.after != candidate
                }) {
                    self.pending = Some(PendingRestart {
                        approval: Uuid::new_v4(),
                        generation,
                        before: before.clone(),
                        after: candidate.clone(),
                    });
                }
                let pending = self.pending.as_ref().ok_or(RuntimeError::Unavailable)?;
                Ok(UpdateState::RestartRequired {
                    approval: pending.approval,
                    from: before.version,
                    to: candidate.version,
                })
            }
        }
    }

    pub fn defer(&mut self, approval: Uuid) -> bool {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.approval == approval)
        {
            self.pending = None;
            return true;
        }
        false
    }

    pub(crate) async fn start_selected(
        &self,
        binding: DependencyBinding,
        runtime: &mut impl TunnelLifecycle,
    ) -> Result<TunnelStart> {
        match binding {
            DependencyBinding::Manual { path, present } => {
                if !present {
                    return Err(RuntimeError::NotFound(
                        "The Manual tunnel executable is unavailable".to_owned(),
                    ));
                }
                runtime.start_and_wait(&path).await?;
                Ok(TunnelStart {
                    managed: false,
                    version: None,
                })
            }
            DependencyBinding::Auto { staged } => {
                let version = if let Err(error) = runtime.start_and_wait(&staged.path).await {
                    let previous = self.recover_failed_start(&staged)?.ok_or(error)?;
                    runtime.start_and_wait(&previous.path).await?;
                    previous.version
                } else {
                    staged.version.clone()
                };
                if let Err(error) = self.record_start_succeeded(&staged) {
                    if let TunnelState::Owned { generation } = runtime.state()? {
                        runtime.drain_and_stop(generation).await?;
                    }
                    return Err(error);
                }
                Ok(TunnelStart {
                    managed: true,
                    version: Some(version),
                })
            }
        }
    }

    pub async fn restart(
        &mut self,
        approval: Uuid,
        runtime: &mut impl TunnelLifecycle,
    ) -> Result<UpdateState> {
        if self
            .pending
            .as_ref()
            .is_none_or(|pending| pending.approval != approval)
        {
            return Err(refused("The restart confirmation has expired"));
        }
        let pending = self.pending.take().ok_or(RuntimeError::Unavailable)?;
        let selection = self
            .load()?
            .ok_or_else(|| refused("No current tunnel release is selected"))?;
        if selection.selected != pending.before
            || manual_binding(&self.store, self.provider)?.is_some()
            || runtime.state()?
                != (TunnelState::Owned {
                    generation: pending.generation,
                })
        {
            return Err(refused("The tunnel changed before restart confirmation"));
        }
        let previous = self.verify(&pending.before)?;
        let next = self.verify(&pending.after)?;

        runtime.drain_and_stop(pending.generation).await?;
        if runtime.start_and_wait(&next.path).await.is_err() {
            let recorded = self.save(&Selection {
                failed_release: Some(pending.after.release_sha256),
                ..selection
            });
            runtime.start_and_wait(&previous.path).await?;
            recorded?;
            return Ok(UpdateState::RolledBack {
                version: previous.version,
                failed: next.version,
            });
        }

        let selected = Selection {
            selected: pending.after,
            ready: true,
            previous: Some(pending.before),
            failed_release: None,
        };
        if let Err(error) = self.save(&selected) {
            if let TunnelState::Owned { generation } = runtime.state()? {
                runtime.drain_and_stop(generation).await?;
                runtime.start_and_wait(&previous.path).await?;
            }
            return Err(error);
        }
        Ok(UpdateState::Restarted {
            version: next.version,
        })
    }

    /// Record readiness after the profile runtime has confirmed task ingress.
    pub fn record_start_succeeded(&self, running: &StagedExecutable) -> Result<()> {
        if let Some(selection) = self.load()?
            && selection.selected == InstalledVersion::from_verified(running)
            && !selection.ready
        {
            self.save(&Selection {
                ready: true,
                ..selection
            })?;
        }
        Ok(())
    }

    /// Called when the selection prepared for a stopped tunnel fails its first
    /// launch, after the lifecycle implementation has cleaned up that attempt.
    pub fn recover_failed_start(
        &self,
        failed: &StagedExecutable,
    ) -> Result<Option<StagedExecutable>> {
        let Some(selection) = self.load()? else {
            return Ok(None);
        };
        if selection.selected != InstalledVersion::from_verified(failed)
            || manual_binding(&self.store, self.provider)?.is_some()
        {
            return Ok(None);
        }
        let Some(previous) = selection.previous else {
            return Ok(None);
        };
        let executable = self.verify(&previous)?;
        self.save(&Selection {
            selected: previous,
            ready: true,
            previous: None,
            failed_release: Some(selection.selected.release_sha256),
        })?;
        Ok(Some(executable))
    }

    fn load(&self) -> Result<Option<Selection>> {
        self.store
            .setting(&self.settings_key)?
            .map(|value| {
                serde_json::from_str(&value)
                    .map_err(|_| refused("The tunnel selection record is invalid"))
            })
            .transpose()
    }

    fn verify(&self, version: &InstalledVersion) -> Result<StagedExecutable> {
        let executable = read_staged(
            &self.data,
            self.provider,
            &version.version,
            &version.release_sha256,
        )?;
        if executable.sha256 != version.executable_sha256 {
            return Err(refused(
                "The selected tunnel executable no longer matches its integrity record",
            ));
        }
        Ok(executable)
    }

    fn save(&self, selection: &Selection) -> Result<()> {
        let json = serde_json::to_string(selection).map_err(|_| RuntimeError::Unavailable)?;
        let changed = self.store.connection()?.execute(
            "INSERT INTO settings (key, value)
             SELECT ?1, ?2 WHERE NOT EXISTS
                (SELECT 1 FROM settings WHERE key = ?3 AND trim(value) != '')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            (&self.settings_key, json, self.provider.setting()),
        )?;
        if changed != 1 {
            return Err(refused("The user selected a Manual tunnel path"));
        }
        Ok(())
    }
}

fn version_parts(version: &str) -> Result<[u64; 3]> {
    let mut fields = version.trim_start_matches('v').split('.');
    let invalid = || refused("Invalid managed tunnel release version");
    let numbers = [(); 3].map(|()| {
        fields
            .next()
            .and_then(|part| part.parse().ok())
            .ok_or_else(invalid)
    });
    let [major, minor, patch] = numbers;
    if fields.next().is_some() {
        return Err(invalid());
    }
    Ok([major?, minor?, patch?])
}

fn refused(message: &str) -> RuntimeError {
    RuntimeError::Conflict(message.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dependencies::stage_fixture;

    struct FixtureRuntime {
        state: TunnelState,
        changes: Vec<String>,
        fail_version: Option<&'static str>,
        next_generation: u64,
    }

    impl FixtureRuntime {
        fn new() -> Self {
            Self {
                state: TunnelState::Stopped,
                changes: Vec::new(),
                fail_version: None,
                next_generation: 0,
            }
        }
    }

    impl TunnelLifecycle for FixtureRuntime {
        fn state(&mut self) -> Result<TunnelState> {
            Ok(self.state)
        }

        async fn drain_and_stop(&mut self, expected_generation: u64) -> Result<()> {
            assert_eq!(
                self.state,
                TunnelState::Owned {
                    generation: expected_generation
                }
            );
            self.changes.push("stop".to_owned());
            self.state = TunnelState::Stopped;
            Ok(())
        }

        async fn start_and_wait(&mut self, executable: &Path) -> Result<()> {
            assert_eq!(self.state, TunnelState::Stopped);
            let version = std::fs::read_to_string(executable)?;
            self.changes.push(format!("start:{version}"));
            if self.fail_version == Some(&version) {
                return Err(refused("readiness check failed"));
            }
            self.next_generation += 1;
            self.state = TunnelState::Owned {
                generation: self.next_generation,
            };
            Ok(())
        }
    }

    fn selection(updates: &TunnelUpdates) -> Result<StagedExecutable> {
        let Some(DependencyBinding::Auto { staged }) = updates.selected()? else {
            panic!("Expected a managed selection");
        };
        Ok(staged)
    }

    async fn start_first(updates: &mut TunnelUpdates, runtime: &mut FixtureRuntime) -> Result<()> {
        let first = stage_fixture(&updates.data, updates.provider, "v0.0.20")?;
        assert!(matches!(
            updates.offer(first, runtime)?,
            UpdateState::ReadyOnNextStart { .. }
        ));
        let current = selection(updates)?;
        runtime.start_and_wait(&current.path).await?;
        updates.record_start_succeeded(&current)
    }

    fn next_approval(updates: &mut TunnelUpdates, runtime: &mut FixtureRuntime) -> Result<Uuid> {
        let next = stage_fixture(&updates.data, updates.provider, "v0.0.21")?;
        let UpdateState::RestartRequired { approval, from, to } = updates.offer(next, runtime)?
        else {
            panic!("Expected an explicit restart confirmation");
        };
        assert_eq!(from, "v0.0.20");
        assert_eq!(to, "v0.0.21");
        Ok(approval)
    }

    #[tokio::test]
    async fn downloading_an_update_never_restarts_a_running_tunnel_without_confirmation()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut updates = TunnelUpdates::open(dir.path(), Provider::TunnelClient)?;
        assert!(TunnelUpdates::open(dir.path(), Provider::TunnelClient).is_err());
        let mut runtime = FixtureRuntime::new();
        start_first(&mut updates, &mut runtime).await?;

        let deferred = next_approval(&mut updates, &mut runtime)?;
        assert!(updates.defer(deferred));
        assert!(updates.restart(deferred, &mut runtime).await.is_err());
        assert_eq!(runtime.changes, ["start:v0.0.20"]);
        assert_eq!(selection(&updates)?.version, "v0.0.20");

        let approval = next_approval(&mut updates, &mut runtime)?;
        assert_eq!(approval, next_approval(&mut updates, &mut runtime)?);
        assert!(matches!(updates.restart(approval, &mut runtime).await?,
            UpdateState::Restarted { version } if version == "v0.0.21"));
        assert!(updates.restart(approval, &mut runtime).await.is_err());
        assert_eq!(runtime.changes, ["start:v0.0.20", "stop", "start:v0.0.21"]);
        drop(updates);
        let reopened = TunnelUpdates::open(dir.path(), Provider::TunnelClient)?;
        assert_eq!(selection(&reopened)?.version, "v0.0.21");
        Ok(())
    }

    #[tokio::test]
    async fn failed_readiness_restores_the_previous_tunnel_and_suppresses_the_failed_build()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut updates = TunnelUpdates::open(dir.path(), Provider::TunnelClient)?;
        let mut runtime = FixtureRuntime::new();
        start_first(&mut updates, &mut runtime).await?;
        runtime.fail_version = Some("v0.0.21");

        let approval = next_approval(&mut updates, &mut runtime)?;
        assert!(matches!(updates.restart(approval, &mut runtime).await?,
            UpdateState::RolledBack { version, failed } if version == "v0.0.20" && failed == "v0.0.21"));
        let next = stage_fixture(&updates.data, updates.provider, "v0.0.21")?;
        assert!(matches!(
            updates.offer(next, &mut runtime)?,
            UpdateState::PreviouslyFailed { .. }
        ));
        assert_eq!(
            runtime.changes,
            ["start:v0.0.20", "stop", "start:v0.0.21", "start:v0.0.20"]
        );
        assert_eq!(selection(&updates)?.version, "v0.0.20");
        Ok(())
    }

    #[tokio::test]
    async fn external_tunnels_and_new_manual_paths_cancel_activation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut updates = TunnelUpdates::open(dir.path(), Provider::TunnelClient)?;
        let mut runtime = FixtureRuntime::new();
        start_first(&mut updates, &mut runtime).await?;
        let confirmation = next_approval(&mut updates, &mut runtime)?;
        runtime.state = TunnelState::ExternalOrUnverified;
        assert!(updates.restart(confirmation, &mut runtime).await.is_err());
        let next = stage_fixture(&updates.data, updates.provider, "v0.0.21")?;
        assert!(matches!(
            updates.offer(next, &mut runtime)?,
            UpdateState::WaitingForExternalTunnel { .. }
        ));

        runtime.state = TunnelState::Owned { generation: 1 };
        let confirmation = next_approval(&mut updates, &mut runtime)?;
        let path = updates.data.join("My manual tool");
        updates.store.connection()?.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)",
            (updates.provider.setting(), path.to_string_lossy().as_ref()),
        )?;
        assert!(updates.restart(confirmation, &mut runtime).await.is_err());
        assert!(
            matches!(updates.refresh(&mut runtime).await?, UpdateState::Manual { path: saved, present: false } if saved == path)
        );
        assert_eq!(runtime.changes, ["start:v0.0.20"]);
        Ok(())
    }

    #[tokio::test]
    async fn inactive_updates_preserve_the_last_version_that_passed_readiness() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut updates = TunnelUpdates::open(dir.path(), Provider::TunnelClient)?;
        let mut runtime = FixtureRuntime::new();
        start_first(&mut updates, &mut runtime).await?;
        runtime.drain_and_stop(1).await?;
        for version in ["v0.0.21", "v0.0.22"] {
            let next = stage_fixture(&updates.data, updates.provider, version)?;
            assert!(matches!(
                updates.offer(next, &mut runtime)?,
                UpdateState::ReadyOnNextStart { .. }
            ));
        }
        let candidate = selection(&updates)?;
        assert_eq!(candidate.version, "v0.0.22");
        let fallback = updates
            .recover_failed_start(&candidate)?
            .ok_or(RuntimeError::Unavailable)?;
        assert_eq!(fallback.version, "v0.0.20");
        assert_eq!(selection(&updates)?.version, "v0.0.20");
        assert_eq!(runtime.changes, ["start:v0.0.20", "stop"]);
        Ok(())
    }

    #[tokio::test]
    async fn a_rolled_back_start_reports_the_release_that_actually_passed_readiness() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let mut updates = TunnelUpdates::open(dir.path(), Provider::TunnelClient)?;
        let mut runtime = FixtureRuntime::new();
        start_first(&mut updates, &mut runtime).await?;
        runtime.drain_and_stop(1).await?;
        for version in ["v0.0.21", "v0.0.22"] {
            let next = stage_fixture(&updates.data, updates.provider, version)?;
            assert!(matches!(
                updates.offer(next, &mut runtime)?,
                UpdateState::ReadyOnNextStart { .. }
            ));
        }

        // The selected release fails readiness and the previous one is
        // restored, so the version the caller reports must be the previous one.
        runtime.fail_version = Some("v0.0.22");
        let started = updates
            .start_selected(
                DependencyBinding::Auto {
                    staged: selection(&updates)?,
                },
                &mut runtime,
            )
            .await?;
        assert!(started.managed);
        assert_eq!(started.version.as_deref(), Some("v0.0.20"));
        assert_eq!(
            runtime.changes,
            ["start:v0.0.20", "stop", "start:v0.0.22", "start:v0.0.20"]
        );
        Ok(())
    }
}
