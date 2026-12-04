//! Namespaced credentials stored by the current user's Keychain or Secret Service.

use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{Result, RuntimeError};

const PREFIX: &str = "key-v1:";

#[derive(Clone, Copy)]
pub(crate) enum Vault {
    Tunnel,
    Watcher,
    RemoteMcp,
}

impl Vault {
    fn service(self) -> &'static str {
        match self {
            Self::Tunnel => "lnwjud.native.tunnel",
            Self::Watcher => "lnwjud.native.watcher",
            Self::RemoteMcp => "lnwjud.native.remote-mcp",
        }
    }

    #[cfg(target_os = "linux")]
    fn label(self) -> &'static str {
        match self {
            Self::Tunnel => "lnwjud Tunnel",
            Self::Watcher => "lnwjud Watcher",
            Self::RemoteMcp => "lnwjud Remote MCP",
        }
    }

    pub(crate) async fn save(self, value: Zeroizing<String>) -> Result<String> {
        let account = Uuid::new_v4().to_string();
        self.system_store(&account, value).await?;
        Ok(format!("{PREFIX}{account}"))
    }

    pub(crate) async fn load(self, locator: &str) -> Result<Zeroizing<String>> {
        let bytes = self.system_load(account(locator)?).await?;
        let text = std::str::from_utf8(&bytes).map_err(|_| RuntimeError::Unavailable)?;
        Ok(Zeroizing::new(text.to_owned()))
    }

    pub(crate) fn has_locator(locator: &str) -> bool {
        locator.starts_with(PREFIX)
    }

    pub(crate) async fn forget(self, locator: &str) {
        if let Ok(account) = account(locator) {
            self.system_delete(account).await;
        }
    }
}

fn account(locator: &str) -> Result<&str> {
    locator
        .strip_prefix(PREFIX)
        .filter(|account| Uuid::parse_str(account).is_ok())
        .ok_or(RuntimeError::Unavailable)
}

#[cfg(target_os = "macos")]
impl Vault {
    async fn system_store(self, account: &str, value: Zeroizing<String>) -> Result<()> {
        let account = account.to_owned();
        tokio::task::spawn_blocking(move || {
            security_framework::passwords::set_generic_password(
                self.service(),
                &account,
                value.as_bytes(),
            )
        })
        .await
        .map_err(|_| RuntimeError::Unavailable)?
        .map_err(|_| RuntimeError::Unavailable)
    }

    async fn system_load(self, account: &str) -> Result<Zeroizing<Vec<u8>>> {
        let account = account.to_owned();
        tokio::task::spawn_blocking(move || {
            use security_framework::passwords::{PasswordOptions, generic_password};
            generic_password(PasswordOptions::new_generic_password(
                self.service(),
                &account,
            ))
            .map(Zeroizing::new)
        })
        .await
        .map_err(|_| RuntimeError::Unavailable)?
        .map_err(|_| RuntimeError::Unavailable)
    }

    async fn system_delete(self, account: &str) {
        let account = account.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            security_framework::passwords::delete_generic_password(self.service(), &account)
        })
        .await;
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use secret_service::{EncryptionType, SecretService};
    use std::collections::HashMap;

    impl Vault {
        fn attributes(self, account: &str) -> HashMap<&str, &str> {
            HashMap::from([("application", self.service()), ("account", account)])
        }

        pub(super) async fn system_store(
            self,
            account: &str,
            value: Zeroizing<String>,
        ) -> Result<()> {
            let service = connect().await?;
            let collection = service
                .get_default_collection()
                .await
                .map_err(unavailable)?;
            if collection.is_locked().await.map_err(unavailable)? {
                collection.unlock().await.map_err(unavailable)?;
            }
            collection
                .create_item(
                    self.label(),
                    self.attributes(account),
                    value.as_bytes(),
                    false,
                    "text/plain",
                )
                .await
                .map_err(unavailable)?;
            Ok(())
        }

        pub(super) async fn system_load(self, account: &str) -> Result<Zeroizing<Vec<u8>>> {
            let service = connect().await?;
            let items = service
                .search_items(self.attributes(account))
                .await
                .map_err(unavailable)?;
            let item = match (items.unlocked.as_slice(), items.locked.as_slice()) {
                ([item], []) => item,
                ([], [item]) => {
                    item.unlock().await.map_err(unavailable)?;
                    item
                }
                _ => return Err(RuntimeError::Unavailable),
            };
            item.get_secret()
                .await
                .map(Zeroizing::new)
                .map_err(unavailable)
        }

        pub(super) async fn system_delete(self, account: &str) {
            if let Ok(service) = connect().await
                && let Ok(items) = service.search_items(self.attributes(account)).await
                && let ([item], []) = (items.unlocked.as_slice(), items.locked.as_slice())
            {
                let _ = item.delete().await;
            }
        }
    }

    async fn connect() -> Result<SecretService<'static>> {
        SecretService::connect(EncryptionType::Dh)
            .await
            .map_err(unavailable)
    }

    fn unavailable(_: secret_service::Error) -> RuntimeError {
        RuntimeError::Unavailable
    }
}
