use std::time::Duration;

use reqwest::{Client, redirect::Policy};
use serde::Deserialize;
#[cfg(any(windows, target_os = "linux"))]
use {
    serde::Serialize,
    sha2::{Digest, Sha256},
    std::path::Path,
    tokio::io::AsyncWriteExt,
};

#[cfg(target_os = "linux")]
#[path = "app_update_appimage.rs"]
pub mod appimage;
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
    #[serde(default)]
    assets: Vec<Asset>,
}

async fn fetch_latest() -> Result<Release> {
    fetch_release(LATEST).await
}

#[cfg(any(windows, target_os = "linux"))]
async fn fetch_tagged(version: &str) -> Result<Release> {
    if version_tuple(version).is_none() {
        return Err(RuntimeError::Input(
            "Invalid lnwjud release version".to_owned(),
        ));
    }
    fetch_release(&format!(
        "https://api.github.com/repos/engasnm111/lnwjud/releases/tags/v{version}"
    ))
    .await
}

async fn fetch_release(url: &str) -> Result<Release> {
    let client = Client::builder()
        .https_only(true)
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("lnwjud/", env!("CARGO_PKG_VERSION")))
        .build()?;
    let mut response = client
        .get(url)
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

#[derive(Deserialize)]
struct Asset {
    name: String,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    browser_download_url: String,
    size: u64,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    digest: Option<String>,
}

#[cfg(any(windows, target_os = "linux"))]
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    name: String,
    version: String,
    size: u64,
    digest: String,
}

#[cfg(any(windows, target_os = "linux"))]
fn published_asset(
    release: &Release,
    version: &str,
    name: &str,
    max_bytes: u64,
) -> Result<Package> {
    if release.draft
        || release.prerelease
        || version_tuple(version).is_none()
        || release.tag_name.strip_prefix('v') != Some(version)
    {
        return Err(invalid_asset(
            "The update package is not bound to a published stable release",
        ));
    }
    let url = format!("{REPOSITORY}/releases/download/v{version}/{name}");
    let mut assets = release.assets.iter().filter(|asset| asset.name == name);
    let asset = assets.next().ok_or_else(|| {
        RuntimeError::NotFound(format!("No {name} asset is published for this release"))
    })?;
    if assets.next().is_some()
        || asset.browser_download_url != url
        || asset.size == 0
        || asset.size > max_bytes
    {
        return Err(invalid_asset("Invalid Windows update asset"));
    }
    let digest = asset
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid_asset("The release has no verified GitHub asset SHA-256"))?;
    Ok(Package {
        name: name.to_owned(),
        version: version.to_owned(),
        size: asset.size,
        digest: digest.to_ascii_lowercase(),
    })
}

#[cfg(any(windows, target_os = "linux"))]
fn same_package(a: &Package, b: &Package) -> bool {
    a.name == b.name && a.version == b.version && a.size == b.size && a.digest == b.digest
}

#[cfg(any(windows, target_os = "linux"))]
fn redirect_allowed(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
            )
        )
}

#[cfg(any(windows, target_os = "linux"))]
async fn download(package: &Package, path: &Path, on_progress: impl Fn(u8)) -> Result<()> {
    let client = Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(900))
        .user_agent(concat!("lnwjud/", env!("CARGO_PKG_VERSION")))
        .redirect(Policy::custom(|attempt| {
            if attempt.previous().len() < 5 && redirect_allowed(attempt.url()) {
                attempt.follow()
            } else {
                attempt.error("Untrusted update download redirect")
            }
        }))
        .build()?;
    let url = format!(
        "{REPOSITORY}/releases/download/v{}/{}",
        package.version, package.name
    );
    let mut response = client.get(url).send().await?.error_for_status()?;
    if response
        .content_length()
        .is_some_and(|size| size != package.size)
    {
        return Err(invalid_asset(
            "Update download length differs from release metadata",
        ));
    }
    let mut output = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .await?;
    let mut size = 0u64;
    let mut hash = Sha256::new();
    let mut last_percent = 0;
    on_progress(last_percent);
    while let Some(chunk) = response.chunk().await? {
        size = size.saturating_add(chunk.len() as u64);
        if size > package.size {
            return Err(invalid_asset("Update download exceeds verified length"));
        }
        hash.update(&chunk);
        output.write_all(&chunk).await?;
        let percent = (100 * size / package.size).min(99) as u8;
        if percent > last_percent {
            last_percent = percent;
            on_progress(percent);
        }
    }
    output.sync_all().await?;
    if size != package.size || hex::encode(hash.finalize()) != package.digest {
        return Err(invalid_asset(
            "Update SHA-256 or length verification failed",
        ));
    }
    on_progress(100);
    Ok(())
}

#[cfg(any(windows, target_os = "linux"))]
fn invalid_asset(message: &str) -> RuntimeError {
    RuntimeError::Denied(message.to_owned())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseFlavor {
    WindowsSetup,
    WindowsPortable,
    MacOsArm64,
    MacOsX64,
    LinuxAppImageX64,
    LinuxAppImageArm64,
    LinuxDebX64,
    LinuxDebArm64,
}

impl ReleaseFlavor {
    pub fn expected_asset_name(&self, version: &str) -> String {
        match self {
            Self::WindowsSetup => format!("lnwjud-Setup-{version}.exe"),
            Self::WindowsPortable => format!("lnwjud-Portable-{version}.exe"),
            Self::MacOsArm64 => format!("lnwjud-{version}-arm64.dmg"),
            Self::MacOsX64 => format!("lnwjud-{version}-x64.dmg"),
            Self::LinuxAppImageX64 => format!("lnwjud-{version}-x64.AppImage"),
            Self::LinuxAppImageArm64 => format!("lnwjud-{version}-arm64.AppImage"),
            Self::LinuxDebX64 => format!("lnwjud-{version}-x64.deb"),
            Self::LinuxDebArm64 => format!("lnwjud-{version}-arm64.deb"),
        }
    }
}

pub async fn latest() -> Result<Option<String>> {
    let release = fetch_latest().await?;
    Ok(newer_release(&release, env!("CARGO_PKG_VERSION")).map(str::to_owned))
}

pub async fn latest_for(flavor: ReleaseFlavor) -> Result<Option<String>> {
    let release = fetch_latest().await?;
    Ok(newer_release_for(&release, env!("CARGO_PKG_VERSION"), flavor).map(str::to_owned))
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

fn newer_release_for<'a>(
    release: &'a Release,
    current: &str,
    flavor: ReleaseFlavor,
) -> Option<&'a str> {
    let candidate = newer_release(release, current)?;
    let expected = flavor.expected_asset_name(candidate);
    release
        .assets
        .iter()
        .any(|asset| asset.name == expected && asset.size > 0)
        .then_some(candidate)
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

    #[test]
    fn newer_release_for_requires_matching_platform_asset() {
        let windows_only = Release {
            tag_name: "v6.0.1".to_owned(),
            draft: false,
            prerelease: false,
            assets: vec![
                Asset {
                    name: "lnwjud-Setup-6.0.1.exe".to_owned(),
                    browser_download_url: format!(
                        "{REPOSITORY}/releases/download/v6.0.1/lnwjud-Setup-6.0.1.exe"
                    ),
                    size: 1024,
                    digest: None,
                },
                Asset {
                    name: "lnwjud-Portable-6.0.1.exe".to_owned(),
                    browser_download_url: format!(
                        "{REPOSITORY}/releases/download/v6.0.1/lnwjud-Portable-6.0.1.exe"
                    ),
                    size: 1024,
                    digest: None,
                },
            ],
        };
        assert_eq!(
            newer_release_for(&windows_only, "6.0.0", ReleaseFlavor::WindowsSetup),
            Some("6.0.1")
        );
        assert_eq!(
            newer_release_for(&windows_only, "6.0.0", ReleaseFlavor::WindowsPortable),
            Some("6.0.1")
        );
        assert_eq!(
            newer_release_for(&windows_only, "6.0.0", ReleaseFlavor::MacOsArm64),
            None
        );
        assert_eq!(
            newer_release_for(&windows_only, "6.0.0", ReleaseFlavor::MacOsX64),
            None
        );
        assert_eq!(
            newer_release_for(&windows_only, "6.0.0", ReleaseFlavor::LinuxAppImageX64),
            None
        );
        assert_eq!(
            newer_release_for(&windows_only, "6.0.0", ReleaseFlavor::LinuxDebArm64),
            None
        );
    }
}
