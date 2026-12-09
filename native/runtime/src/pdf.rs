//! On-demand installation of the pinned PDF provider.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    Result, RuntimeError,
    store::{Store, write_setting},
};

const MANIFEST: &str = include_str!("../../../apps/desktop/src/main/runtime-dependencies.json");

pub(crate) async fn install(store: &Store) -> Result<Value> {
    let manifest: Value = serde_json::from_str(MANIFEST).map_err(|_| RuntimeError::Unavailable)?;
    let provider = &manifest["pdfProvider"];
    let platform = provider["platform"].as_str().unwrap_or_default();
    let arch = provider["arch"].as_str().unwrap_or_default();
    if platform != node_platform() || arch != node_arch() {
        return Err(RuntimeError::Input(format!(
            "The bundled PDF provider installer supports only {platform}/{arch}; configure a native pdftotext provider on this host."
        )));
    }
    let version = provider["version"].as_str().unwrap_or_default();
    let poppler = provider["popplerVersion"].as_str().unwrap_or_default();
    let source = provider["sourceUrl"].as_str().unwrap_or_default();
    let expected = provider["archiveSha256"].as_str().unwrap_or_default();
    if version.is_empty() || poppler.is_empty() || source.is_empty() || expected.len() != 64 {
        return Err(RuntimeError::Unavailable);
    }
    let root = store
        .profile_dir()
        .join("runtime-tools")
        .join("pdf-provider");
    let target = root
        .join(version)
        .join("Library")
        .join("bin")
        .join("pdftotext.exe");
    if target.is_file() {
        let connection = store.connection()?;
        write_setting(&connection, "pdf_provider_path", &target.to_string_lossy())?;
        return Ok(json!({
            "providerPath": target.to_string_lossy(),
            "version": version,
            "sourceUrl": source,
            "archiveSha256": expected,
            "reused": true,
            "restartRequired": true,
        }));
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|_| RuntimeError::Unavailable)?;
    let response = client.get(source).send().await?;
    if !response.status().is_success() {
        return Err(RuntimeError::Input(format!(
            "PDF provider download failed: HTTP {}",
            response.status()
        )));
    }
    if response
        .content_length()
        .is_some_and(|length| length > 64 * 1024 * 1024)
    {
        return Err(RuntimeError::Limit(
            "PDF provider archive is larger than the allowed download limit".to_owned(),
        ));
    }
    let bytes = response.bytes().await?;
    if bytes.is_empty() || bytes.len() > 64 * 1024 * 1024 {
        return Err(RuntimeError::Input(
            "PDF provider archive size is invalid".to_owned(),
        ));
    }
    let actual = hex::encode(Sha256::digest(&bytes));
    if actual != expected {
        return Err(RuntimeError::Conflict(format!(
            "PDF provider integrity check failed: expected {expected}, got {actual}"
        )));
    }
    let staging = tempfile::tempdir_in(store.profile_dir())?;
    extract(&bytes, staging.path())?;
    let source_exe = find_pdftotext(staging.path()).ok_or_else(|| {
        RuntimeError::Input(
            "Downloaded Poppler archive does not contain Library\\bin\\pdftotext.exe".to_owned(),
        )
    })?;
    std::fs::create_dir_all(target.parent().ok_or(RuntimeError::Unavailable)?)?;
    std::fs::copy(&source_exe, &target)?;
    let connection = store.connection()?;
    write_setting(&connection, "pdf_provider_path", &target.to_string_lossy())?;
    drop(connection);
    Ok(json!({
        "providerPath": target.to_string_lossy(),
        "version": version,
        "sourceUrl": source,
        "archiveSha256": expected,
        "reused": false,
        "restartRequired": true,
    }))
}

/// The manifest is shared with the Electron build, which spells the host the
/// way Node does (`process.platform`), while `std::env::consts` uses Rust's
/// names. Comparing the two spellings directly rejected every supported host:
/// Rust reports `windows`/`x86_64` where the manifest declares `win32`/`x64`.
fn node_platform() -> &'static str {
    node_platform_of(std::env::consts::OS)
}

fn node_platform_of(os: &'static str) -> &'static str {
    match os {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

fn node_arch() -> &'static str {
    node_arch_of(std::env::consts::ARCH)
}

fn node_arch_of(arch: &'static str) -> &'static str {
    match arch {
        "x86_64" => "x64",
        "x86" => "ia32",
        "aarch64" => "arm64",
        "loongarch64" => "loong64",
        "powerpc" => "ppc",
        "powerpc64" => "ppc64",
        other => other,
    }
}

fn extract(bytes: &[u8], destination: &Path) -> Result<()> {
    let reader = std::io::Cursor::new(bytes);
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|_| RuntimeError::Input("PDF provider archive is invalid".to_owned()))?;
    if archive.len() > 4096 {
        return Err(RuntimeError::Limit(
            "PDF provider archive has too many entries".to_owned(),
        ));
    }
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|_| RuntimeError::Input("PDF provider archive is invalid".to_owned()))?;
        let Some(relative) = entry.enclosed_name() else {
            continue;
        };
        let path = destination.join(relative);
        if entry.is_dir() {
            std::fs::create_dir_all(&path)?;
            continue;
        }
        if entry.size() > 128 * 1024 * 1024 {
            return Err(RuntimeError::Limit(
                "PDF provider archive entry is too large".to_owned(),
            ));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = std::fs::File::create(&path)?;
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let read = entry.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            file.write_all(&buffer[..read])?;
        }
        file.sync_all()?;
    }
    Ok(())
}

fn find_pdftotext(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        for entry in std::fs::read_dir(directory).ok()? {
            let entry = entry.ok()?;
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path).ok()?;
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                stack.push(path);
            } else if metadata.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.eq_ignore_ascii_case("pdftotext.exe"))
            {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `installPdfProvider` failed on every Windows x64 host because the bundled
    /// manifest speaks Node's platform names and the installer compared them
    /// with Rust's.
    #[test]
    fn the_bundled_manifest_platform_matches_the_node_spelling_of_this_host() {
        assert_eq!(node_platform_of("windows"), "win32");
        assert_eq!(node_platform_of("macos"), "darwin");
        assert_eq!(node_platform_of("linux"), "linux");
        assert_eq!(node_arch_of("x86_64"), "x64");
        assert_eq!(node_arch_of("x86"), "ia32");
        assert_eq!(node_arch_of("aarch64"), "arm64");
        assert_eq!(node_platform(), node_platform_of(std::env::consts::OS));
        assert_eq!(node_arch(), node_arch_of(std::env::consts::ARCH));

        let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
        let provider = &manifest["pdfProvider"];
        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            assert_eq!(provider["platform"].as_str(), Some(node_platform()));
            assert_eq!(provider["arch"].as_str(), Some(node_arch()));
        }
        #[cfg(not(all(windows, target_arch = "x86_64")))]
        assert_ne!(provider["platform"].as_str(), Some(node_platform()));
    }
}
