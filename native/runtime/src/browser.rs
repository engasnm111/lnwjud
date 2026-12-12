//! Managed Chrome/Edge CDP startup used by the optional browser tools.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tokio::process::Command;

use crate::{Result, RuntimeError, store::Store};

pub(crate) fn managed_port() -> u16 {
    std::env::var("LNWJUD_BROWSER_CDP_PORT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|port| *port > 0)
        .unwrap_or(9333)
}

pub(crate) async fn launch(store: &Store) -> Result<Value> {
    let port = managed_port();
    if cdp_ready(port).await {
        return Ok(json!({ "ready": true, "port": port, "launched": false }));
    }
    let executable = find_browser()
        .ok_or_else(|| RuntimeError::NotFound("Google Chrome was not found".to_owned()))?;
    let profile = store.profile_dir().join("browser-profile");
    std::fs::create_dir_all(&profile)?;
    let mut command = Command::new(executable);
    command
        .arg(format!("--remote-debugging-port={port}"))
        .arg(format!("--user-data-dir={}", profile.to_string_lossy()))
        .args(["--no-first-run", "--no-default-browser-check"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        command.creation_flags(0x08000000);
    }
    command.spawn().map_err(|error| {
        RuntimeError::Input(format!("Managed Chrome could not be started: {error}"))
    })?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    while tokio::time::Instant::now() < deadline {
        if cdp_ready(port).await {
            return Ok(json!({ "ready": true, "port": port, "launched": true }));
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err(RuntimeError::Conflict(
        "Chrome CDP did not become ready".to_owned(),
    ))
}

async fn cdp_ready(port: u16) -> bool {
    require_client()
        .get(format!("http://127.0.0.1:{port}/json/version"))
        .send()
        .await
        .map(|response| response.status().is_success())
        .unwrap_or(false)
}

fn require_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_millis(500))
        .build()
        .expect("browser probe client")
}

fn find_browser() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if cfg!(windows) {
        for root in [
            std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            std::env::var_os("PROGRAMFILES").map(PathBuf::from),
            std::env::var_os("PROGRAMFILES(X86)").map(PathBuf::from),
        ]
        .into_iter()
        .flatten()
        {
            candidates.push(root.join("Google/Chrome/Application/chrome.exe"));
            candidates.push(root.join("Microsoft/Edge/Application/msedge.exe"));
        }
    } else if cfg!(target_os = "macos") {
        candidates.push(PathBuf::from(
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        ));
        candidates.push(PathBuf::from(
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        ));
    } else {
        for name in [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "microsoft-edge",
        ] {
            if let Some(path) = which(name) {
                candidates.push(path);
            }
        }
    }
    candidates.into_iter().find(|path| executable(path))
}

fn executable(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
        .unwrap_or(false)
}

#[cfg(windows)]
fn which(name: &str) -> Option<PathBuf> {
    let output = std::process::Command::new("where.exe")
        .arg(name)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(|line| PathBuf::from(line.trim()))
}

#[cfg(not(windows))]
fn which(name: &str) -> Option<PathBuf> {
    let output = std::process::Command::new("which")
        .arg(name)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(|line| PathBuf::from(line.trim()))
}
