use std::sync::Arc;

use serde::Serialize;
use tokio::task::JoinHandle;

use crate::{Result, RuntimeError, store::Store};

use super::{StartError, Watcher, credentials};

const ENABLED: &str = "native_watcher_enabled";

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Disabled,
    Starting,
    Ready,
    PairingRequired,
    PortUnavailable,
    Unavailable,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WatcherStatus {
    phase: Phase,
    endpoint: Option<String>,
    pairing_url: Option<String>,
}

#[derive(Default)]
pub(crate) struct WatcherControl {
    enabled: bool,
    current: Option<Watcher>,
    pending: Option<JoinHandle<std::result::Result<Watcher, StartError>>>,
    failure: Option<StartError>,
}

impl WatcherControl {
    pub(crate) fn resume(&mut self, store: &Arc<Store>) -> Result<()> {
        if match store.setting(ENABLED)?.as_deref() {
            Some("on") => true,
            Some(_) => false,
            None => credentials::recorded_token(store)?.is_some(),
        } {
            self.start(store, false);
        }
        Ok(())
    }

    pub(crate) async fn set_enabled(
        &mut self,
        store: &Arc<Store>,
        enabled: bool,
        renew_pairing: bool,
    ) -> Result<()> {
        if renew_pairing && (!enabled || !matches!(self.failure, Some(StartError::Credential))) {
            return Err(RuntimeError::Conflict(
                "Watcher can create a replacement pairing after an existing credential fails"
                    .to_owned(),
            ));
        }
        store.connection()?.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
            (ENABLED, if enabled { "on" } else { "off" }),
        )?;
        if enabled {
            if self.pending.is_none() && self.current.is_none() {
                self.start(store, renew_pairing);
            }
        } else {
            self.enabled = false;
            self.failure = None;
            self.close().await;
        }
        Ok(())
    }

    fn start(&mut self, store: &Arc<Store>, renew_pairing: bool) {
        self.enabled = true;
        self.failure = None;
        self.pending = Some(tokio::spawn(Watcher::start(store.clone(), renew_pairing)));
    }

    pub(crate) async fn settle(&mut self) {
        if self
            .current
            .as_ref()
            .is_some_and(|watcher| !watcher.ready())
        {
            self.current.take();
            self.failure = Some(StartError::Listener);
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.is_finished())
            && let Some(pending) = self.pending.take()
        {
            match pending.await {
                Ok(Ok(watcher)) if watcher.ready() => self.current = Some(watcher),
                Ok(Ok(_)) => self.failure = Some(StartError::Listener),
                Ok(Err(error)) => self.failure = Some(error),
                Err(_) => self.failure = Some(StartError::State),
            }
        }
    }

    pub(crate) fn status(&self) -> WatcherStatus {
        let phase = match &self.current {
            Some(watcher) if watcher.ready() => Phase::Ready,
            _ if self.pending.is_some() => Phase::Starting,
            _ => match self.failure {
                Some(StartError::Credential) => Phase::PairingRequired,
                Some(StartError::Listener) => Phase::PortUnavailable,
                Some(StartError::State) => Phase::Unavailable,
                None if self.enabled => Phase::Unavailable,
                None => Phase::Disabled,
            },
        };
        let ready = self.current.as_ref().filter(|watcher| watcher.ready());
        WatcherStatus {
            phase,
            endpoint: ready.map(Watcher::endpoint),
            pairing_url: ready.map(Watcher::pairing_url),
        }
    }

    pub(crate) fn pairing_url(&self) -> Result<String> {
        self.current
            .as_ref()
            .filter(|watcher| watcher.ready())
            .map(Watcher::pairing_url)
            .ok_or_else(|| {
                RuntimeError::Conflict("Start Watcher before opening its pairing page".to_owned())
            })
    }

    pub(crate) async fn close(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.abort();
            let _ = pending.await;
        }
        if let Some(watcher) = self.current.take() {
            watcher.close().await;
        }
    }
}

impl Drop for WatcherControl {
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.abort();
        }
    }
}
