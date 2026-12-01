//! Keep app-managed tunnel releases current while the profile host is running.

use std::{path::PathBuf, sync::Arc, time::Duration};

use serde::Serialize;
use tokio::{
    sync::{Notify, watch},
    task::JoinHandle,
};

use crate::dependencies::{DependencyBinding, Provider, cached, provision};

const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum DependencyStatus {
    Checking,
    Available {
        binding: DependencyBinding,
    },
    RetryPending {
        cached: Option<DependencyBinding>,
        code: &'static str,
    },
}

pub struct DependencyWorker {
    state: watch::Receiver<DependencyStatus>,
    recheck: Arc<Notify>,
    task: JoinHandle<()>,
}

impl DependencyWorker {
    pub fn start(data: PathBuf, provider: Provider) -> Self {
        let (publish, state) = watch::channel(DependencyStatus::Checking);
        let recheck = Arc::new(Notify::new());
        let wake = recheck.clone();
        let task = tokio::spawn(async move {
            let mut cached = cached(&data, provider, None).ok();
            loop {
                let pause = match provision(&data, provider).await {
                    Ok(binding) => {
                        cached = Some(binding.clone());
                        publish.send_replace(DependencyStatus::Available { binding });
                        CHECK_INTERVAL
                    }
                    Err(error) => {
                        publish.send_replace(DependencyStatus::RetryPending {
                            cached: cached.clone(),
                            code: error.code(),
                        });
                        RETRY_INTERVAL
                    }
                };
                tokio::select! {
                    () = wake.notified() => (),
                    () = tokio::time::sleep(pause) => (),
                }
            }
        });
        Self {
            state,
            recheck,
            task,
        }
    }

    pub fn status(&self) -> DependencyStatus {
        self.state.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<DependencyStatus> {
        self.state.clone()
    }

    pub fn recheck(&self) {
        self.recheck.notify_one();
    }
}

impl Drop for DependencyWorker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Result, store::Store};

    #[tokio::test]
    async fn manual_selection_is_reported_by_the_worker_without_a_download() -> Result<()> {
        let data = tempfile::tempdir()?;
        let store = Store::open(data.path())?;
        let provider = Provider::TunnelClient;
        let custom = data.path().join("My manual tunnel");
        store.connection()?.execute(
            "INSERT INTO settings VALUES (?1, ?2)",
            (provider.setting(), custom.to_string_lossy().as_ref()),
        )?;
        let mut worker = DependencyWorker::start(data.path().to_owned(), provider);
        tokio::time::timeout(Duration::from_secs(3), worker.state.changed())
            .await
            .expect("the manual mode should settle promptly")
            .expect("the worker still runs");
        assert!(matches!(worker.status(), DependencyStatus::Available {
            binding: DependencyBinding::Manual { path, present: false }
        } if path == custom));
        assert!(!data.path().join("runtime").exists());
        Ok(())
    }
}
