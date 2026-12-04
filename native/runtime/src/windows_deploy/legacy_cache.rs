use std::{
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{self, Read},
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
    ptr,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use windows_sys::Win32::{
    Foundation::GENERIC_READ,
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FileDispositionInfo, GetFileInformationByHandle,
        SetFileInformationByHandle,
    },
    System::Com::CoTaskMemFree,
    UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath},
};

use crate::{Result, RuntimeError};

const CATALOG: &str = include_str!("../../../../config/windows-legacy-update-cache.json");

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    schema_version: u32,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Asset {
    name: String,
    size_bytes: u64,
    sha256: String,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    removed_files: usize,
    freed_bytes: u64,
}

pub fn clean_legacy_update_cache() -> Result<Report> {
    let catalog: Catalog = serde_json::from_str(CATALOG).map_err(|_| RuntimeError::Unavailable)?;
    if catalog.schema_version != 1 || catalog.assets.iter().any(|asset| !valid_asset(asset)) {
        return Err(RuntimeError::Unavailable);
    }
    let root = local_app_data()?;
    let cache = root.join("lnwjud-updater");
    Ok(clean(&cache, &catalog.assets))
}

fn valid_asset(asset: &Asset) -> bool {
    let name = asset.name.to_ascii_lowercase();
    let version = name
        .strip_prefix("lnwjud-setup-")
        .and_then(|suffix| {
            suffix
                .strip_suffix(".exe")
                .or_else(|| suffix.strip_suffix(".exe.blockmap"))
        })
        .or_else(|| {
            name.strip_prefix("lnwjud-update-")
                .and_then(|suffix| suffix.strip_suffix("-win32-x64.zip"))
        });
    version.is_some_and(|version| {
        let components: Vec<_> = version.split('.').collect();
        components.len() == 3
            && components[0] == "5"
            && components
                .iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    }) && asset.size_bytes > 0
        && asset.sha256.len() == 64
        && asset.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn local_app_data() -> io::Result<PathBuf> {
    let mut path = ptr::null_mut();
    let result =
        unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, ptr::null_mut(), &mut path) };
    if result < 0 || path.is_null() {
        return Err(io::Error::other("Windows LocalAppData is unavailable"));
    }
    let mut length = 0;
    let value = unsafe {
        while *path.add(length) != 0 {
            length += 1;
        }
        let value = OsString::from_wide(std::slice::from_raw_parts(path, length));
        CoTaskMemFree(path.cast());
        PathBuf::from(value)
    };
    if value.is_absolute() {
        Ok(value)
    } else {
        Err(io::Error::other("Windows LocalAppData path is invalid"))
    }
}

fn clean(cache: &Path, assets: &[Asset]) -> Report {
    let mut report = Report::default();
    for directory in [cache.to_owned(), cache.join("pending")] {
        let Ok(_directories) = pin_directories(&directory) else {
            continue;
        };
        for asset in assets {
            if valid_asset(asset)
                && remove_verified(
                    &directory.join(&asset.name),
                    asset.size_bytes,
                    &asset.sha256,
                )
                .unwrap_or(false)
            {
                report.removed_files += 1;
                report.freed_bytes += asset.size_bytes;
            }
        }
    }
    report
}

fn pin_directories(path: &Path) -> io::Result<Vec<File>> {
    let ancestors: Vec<_> = path
        .ancestors()
        .filter(|parent| parent.parent().is_some())
        .collect();
    ancestors
        .into_iter()
        .rev()
        .map(|directory| {
            let handle = OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(directory)?;
            let metadata = handle.metadata()?;
            if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Updater cache directory was reparse-linked",
                ));
            }
            Ok(handle)
        })
        .collect()
}

pub(super) fn remove_verified(
    path: &Path,
    expected_size: u64,
    expected_sha256: &str,
) -> io::Result<bool> {
    let mut file = OpenOptions::new()
        .access_mode(GENERIC_READ | DELETE)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || metadata.len() != expected_size
    {
        return Ok(false);
    }
    let mut identity: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut identity) } == 0
        || identity.nNumberOfLinks != 1
    {
        return Ok(false);
    }
    let mut digest = Sha256::new();
    let mut input = (&mut file).take(expected_size.saturating_add(1));
    let mut copied = 0;
    let mut bytes = [0; 64 * 1024];
    loop {
        let count = input.read(&mut bytes)?;
        if count == 0 {
            break;
        }
        copied += count as u64;
        digest.update(&bytes[..count]);
    }
    if copied != expected_size
        || !hex::encode(digest.finalize()).eq_ignore_ascii_case(expected_sha256)
    {
        return Ok(false);
    }

    // The verified file and each directory in its path remain open without
    // delete sharing, so neither can be replaced between hashing and removal.
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    let removed = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            ptr::from_ref(&disposition).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if removed == 0 {
        return Err(io::Error::last_os_error());
    }
    drop(file);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_release_matched_unlinked_downloads_are_removed() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let cache = fixture.path().join("lnwjud-updater");
        let pending = cache.join("pending");
        fs::create_dir_all(&pending)?;
        let payload = b"known download";
        let name = "lnwjud-Setup-5.9.7.exe.blockmap";
        let asset = Asset {
            name: name.to_owned(),
            size_bytes: payload.len() as u64,
            sha256: hex::encode(Sha256::digest(payload)),
        };
        let other = fixture.path().join("other file.exe");
        fs::write(&other, payload)?;
        fs::hard_link(&other, cache.join(name))?;
        fs::write(pending.join(name), payload)?;
        fs::write(pending.join("notes.txt"), b"Keep")?;
        let result = clean(&cache, std::slice::from_ref(&asset));
        assert_eq!(result.removed_files, 1);
        assert_eq!(result.freed_bytes, payload.len() as u64);
        assert!(!pending.join(name).exists());
        fs::write(pending.join(name), b"other payload!")?;
        assert_eq!(clean(&cache, &[asset]).removed_files, 0);
        assert_eq!(fs::read(cache.join(name))?, payload);
        assert_eq!(fs::read(other)?, payload);
        assert_eq!(fs::read(pending.join(name))?, b"other payload!");
        assert_eq!(fs::read(pending.join("notes.txt"))?, b"Keep");
        Ok(())
    }
}
