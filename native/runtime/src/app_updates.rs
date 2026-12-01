use std::time::Duration;

use reqwest::{Client, redirect::Policy};
use serde::Deserialize;

#[cfg(windows)]
#[path = "app_update_windows.rs"]
pub mod windows;

use crate::{Result, RuntimeError};

const REPOSITORY: &str = "https://github.com/engasnm111/lnwjud";
const LATEST: &str = "https://api.github.com/repos/engasnm111/lnwjud/releases/latest";
const MAX_RESPONSE: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    #[cfg(windows)]
    #[serde(default)]
    assets: Vec<windows::Asset>,
}

async fn fetch_latest() -> Result<Release> {
    let client = Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("lnwjud/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let mut response = client
        .get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await?
        .error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE {
            return Err(RuntimeError::Limit(
                "The lnwjud release response exceeded its size limit".to_owned(),
            ));
        }
        bytes.extend(chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| RuntimeError::Unavailable)
}

pub async fn latest() -> Result<Option<String>> {
    let release = fetch_latest().await?;
    Ok(newer_release(&release, env!("CARGO_PKG_VERSION")).map(str::to_owned))
}

fn version_tuple(version: &str) -> Option<(u64, u64, u64)> {
    let parts = version.split('.').collect::<Vec<_>>();
    let [major, minor, patch] = parts.as_slice() else {
        return None;
    };
    fn number(part: &str) -> Option<u64> {
        if part.starts_with('0') && part.len() > 1
            || !part.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        part.parse().ok()
    }
    Some((number(major)?, number(minor)?, number(patch)?))
}

fn newer_release<'a>(release: &'a Release, current: &str) -> Option<&'a str> {
    if release.draft || release.prerelease {
        return None;
    }
    let candidate = release.tag_name.strip_prefix('v')?;
    (version_tuple(candidate)? > version_tuple(current)?).then_some(candidate)
}

pub async fn open_release(version: &str) -> Result<()> {
    if version_tuple(version).is_none() {
        return Err(RuntimeError::Input(
            "Invalid lnwjud release version".to_owned(),
        ));
    }
    let url = format!("{REPOSITORY}/releases/tag/v{version}");
    open_url(url).await
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupLink {
    OpenaiTunnels,
    OpenaiApiKeys,
    ChatgptPlugins,
    NgrokAuthtoken,
    NgrokDownload,
    LnwjudReleases,
    GitDownload,
    RipgrepReleases,
    WindowsOptionalFeatures,
}

pub async fn open_setup(link: SetupLink) -> Result<()> {
    let url = match link {
        SetupLink::OpenaiTunnels => "https://platform.openai.com/settings/organization/tunnels",
        SetupLink::OpenaiApiKeys => "https://platform.openai.com/api-keys",
        SetupLink::ChatgptPlugins => "https://chatgpt.com/plugins",
        SetupLink::NgrokAuthtoken => "https://dashboard.ngrok.com/get-started/your-authtoken",
        SetupLink::NgrokDownload => "https://ngrok.com/download",
        SetupLink::LnwjudReleases => "https://github.com/engasnm111/lnwjud/releases",
        SetupLink::GitDownload => "https://git-scm.com/downloads",
        SetupLink::RipgrepReleases => "https://github.com/BurntSushi/ripgrep/releases",
        SetupLink::WindowsOptionalFeatures => {
            #[cfg(windows)]
            {
                let root = std::env::var_os("SystemRoot").ok_or(RuntimeError::Unavailable)?;
                let executable = std::path::PathBuf::from(root)
                    .join("System32")
                    .join("OptionalFeatures.exe");
                std::process::Command::new(executable).spawn()?;
                return Ok(());
            }
            #[cfg(not(windows))]
            return Err(RuntimeError::Input(
                "Windows Optional Features are unavailable on this platform".to_owned(),
            ));
        }
    };
    open_url(url.to_owned()).await
}

async fn open_url(url: String) -> Result<()> {
    tokio::task::spawn_blocking(move || webbrowser::open(&url))
        .await
        .map_err(|_| RuntimeError::Unavailable)??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_newer_stable_releases() {
        let mut release = Release {
            tag_name: "v6.1.0".to_owned(),
            draft: false,
            prerelease: false,
            #[cfg(windows)]
            assets: Vec::new(),
        };
        assert_eq!(newer_release(&release, "6.0.0"), Some("6.1.0"));
        assert_eq!(newer_release(&release, "6.1.0"), None);
        assert_eq!(newer_release(&release, "6.2.0"), None);
        release.draft = true;
        assert_eq!(newer_release(&release, "6.0.0"), None);
        release.draft = false;
        release.prerelease = true;
        assert_eq!(newer_release(&release, "6.0.0"), None);
        release.prerelease = false;
        release.tag_name = "v6.1.0/../download".to_owned();
        assert_eq!(newer_release(&release, "6.0.0"), None);
    }
}
