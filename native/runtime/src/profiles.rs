//! Locate legacy profiles and prepare restorable copies before install activation.

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use directories::BaseDirs;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    Result, RuntimeError,
    migration::{StagedProfile, open_legacy, snapshot, stage_legacy_database, verify_backup},
    store::DATABASE_NAME,
};

pub(crate) const CHECKPOINT_KEY: &str = "checkpoint-master.key";
const MAX_CHECKPOINT_KEY_BYTES: u64 = 1024 * 1024;

pub(crate) fn default_legacy_tunnel_dir() -> Option<PathBuf> {
    let home = BaseDirs::new()?;
    #[cfg(windows)]
    let path = home.data_dir().join("tunnel-client");
    #[cfg(not(windows))]
    let path = home.data_dir().join("lnwjud").join("tunnel-client");
    Some(path)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyCandidate {
    pub data_path: PathBuf,
    pub recognized: bool,
    pub latest_migration: Option<String>,
}

pub fn discover_legacy_profiles(custom_paths: &[PathBuf]) -> Result<Vec<LegacyCandidate>> {
    let mut paths = custom_paths.to_vec();
    if paths.is_empty() {
        if let Some(path) = std::env::var_os("LNWJUD_DATA_PATH")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            paths.push(path);
        }

        if let Some(dirs) = BaseDirs::new() {
            paths.extend(
                [dirs.data_dir(), dirs.data_local_dir(), dirs.config_dir()]
                    .into_iter()
                    .map(|base| base.join("lnwjud")),
            );
        }
    }

    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for data_path in paths {
        if !data_path.is_absolute() {
            return Err(RuntimeError::Input(
                "Legacy profile locations must be absolute paths".to_owned(),
            ));
        }

        let database = data_path.join(DATABASE_NAME);
        match fs::symlink_metadata(&database) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
            Ok(metadata) if !is_regular(&metadata) => {
                candidates.push(LegacyCandidate {
                    data_path,
                    recognized: false,
                    latest_migration: None,
                });
                continue;
            }
            Ok(_) => (),
        }
        let path = dunce::canonicalize(&data_path)?;
        if !seen.insert(path.clone()) {
            continue;
        }
        let latest_migration = open_legacy(&path.join(DATABASE_NAME))
            .and_then(|db| {
                Ok(
                    db.query_row("SELECT max(id) FROM schema_migrations", [], |row| {
                        row.get(0)
                    })?,
                )
            })
            .ok();
        candidates.push(LegacyCandidate {
            data_path: path,
            recognized: latest_migration.is_some(),
            latest_migration,
        });
    }
    Ok(candidates)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedUpgrade {
    pub source_data_path: PathBuf,
    pub prepared_data_path: PathBuf,
    pub backup_database: PathBuf,
    pub backup_sha256: String,
    pub checkpoint_key_copied: bool,
    pub migrated_secrets: Vec<&'static str>,
    pub tunnel_backup: Option<LegacyTunnelBackup>,
    pub summary: StagedProfile,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyTunnelBackup {
    pub source: PathBuf,
    pub profile_saved: bool,
    pub secret_saved: bool,
    pub secret_migrated: bool,
}

pub(crate) fn prepared_source(data: &Path) -> Result<Option<PathBuf>> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Receipt {
        prepared_data_path: PathBuf,
        source_data_path: PathBuf,
    }

    let Some(generation) = data.parent() else {
        return Ok(None);
    };
    let filename = generation.join("prepared.json");
    let metadata = match fs::symlink_metadata(&filename) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    const LIMIT: u64 = 64 * 1024;
    if !is_regular(&metadata) || metadata.len() > LIMIT {
        return Err(RuntimeError::Unavailable);
    }
    let mut bytes = Vec::new();
    File::open(filename)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(RuntimeError::Unavailable);
    }
    let receipt: Receipt = serde_json::from_slice(&bytes).map_err(|_| RuntimeError::Unavailable)?;
    if receipt.prepared_data_path != data
        || !receipt.source_data_path.is_absolute()
        || receipt.source_data_path.starts_with(generation)
    {
        return Err(RuntimeError::Unavailable);
    }
    Ok(Some(receipt.source_data_path))
}

pub fn stage_legacy_profile(
    source: &Path,
    staging_parent: &Path,
    legacy_tunnel: Option<&Path>,
) -> Result<PreparedUpgrade> {
    if !source.is_absolute() || !staging_parent.is_absolute() {
        return Err(RuntimeError::Input(
            "Source and upgrade staging locations must be absolute paths".to_owned(),
        ));
    }
    let source = dunce::canonicalize(source)?;
    let source_database = source.join(DATABASE_NAME);
    if !is_regular(&fs::symlink_metadata(&source_database)?) {
        return Err(RuntimeError::Conflict(
            "The legacy profile database must be an ordinary file".to_owned(),
        ));
    }
    let legacy = open_legacy(&source_database)?;

    fs::create_dir_all(staging_parent)?;
    let parent = dunce::canonicalize(staging_parent)?;
    let staging = tempfile::Builder::new()
        .prefix("profile-")
        .tempdir_in(&parent)?;
    let backup = staging.path().join("legacy-backup");
    let prepared = staging.path().join("data");
    fs::create_dir(&backup)?;
    let backup_path = backup.join(DATABASE_NAME);
    {
        let mut backup_database = Connection::open(&backup_path)?;
        snapshot(&legacy, &mut backup_database)?;
        verify_backup(&backup_database)?;
    }
    OpenOptions::new()
        .write(true)
        .open(&backup_path)?
        .sync_all()?;
    let backup_sha256 = hash_backup(&backup_path)?;

    let summary = stage_legacy_database(&backup_path, &prepared)?;
    let checkpoint_key_copied = copy_checkpoint_key(&source, &backup, &prepared)?;
    copy_legacy_recovery_trash(&source, &backup, &prepared)?;
    #[cfg(windows)]
    let mut migrated_secrets = crate::windows_secrets::migrate_staged_profile(&source, &prepared)?;
    #[cfg(not(windows))]
    let migrated_secrets = Vec::new();
    let tunnel_backup = legacy_tunnel
        .map(|tunnel| backup_tunnel(&source, tunnel, &prepared, &backup))
        .transpose()?;
    if let Some(tunnel) = &tunnel_backup {
        let origin = tunnel
            .source
            .to_str()
            .ok_or_else(|| RuntimeError::Input("Legacy tunnel path must be UTF-8".to_owned()))?;
        crate::store::Store::open(&prepared)?
            .connection()?
            .execute(
                "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)",
                (crate::host::LEGACY_TUNNEL_DIR, origin),
            )?;
    }
    #[cfg(windows)]
    {
        if tunnel_backup
            .as_ref()
            .is_some_and(|tunnel| tunnel.secret_migrated)
            && !migrated_secrets.contains(&"tunnel_api_key")
        {
            migrated_secrets.push("tunnel_api_key");
        }
        if !migrated_secrets.is_empty() {
            crate::windows_secrets::backup_chromium_state(&source, &backup)?;
        }
    }
    let output = PreparedUpgrade {
        source_data_path: source,
        prepared_data_path: prepared,
        backup_database: backup_path,
        backup_sha256,
        checkpoint_key_copied,
        migrated_secrets,
        tunnel_backup,
        summary,
    };
    let mut ready = tempfile::NamedTempFile::new_in(staging.path())?;
    serde_json::to_writer_pretty(ready.as_file_mut(), &output)
        .map_err(|_| RuntimeError::Unavailable)?;
    ready.as_file_mut().write_all(b"\n")?;
    ready.as_file().sync_all()?;
    ready
        .persist_noclobber(staging.path().join("prepared.json"))
        .map_err(|error| error.error)?;
    let _ = staging.keep();
    Ok(output)
}

pub(crate) fn is_regular(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    metadata.is_file()
}

fn backup_tunnel(
    profile: &Path,
    tunnel: &Path,
    prepared: &Path,
    backup: &Path,
) -> Result<LegacyTunnelBackup> {
    if !tunnel.is_absolute() {
        return Err(RuntimeError::Input(
            "Legacy tunnel profile must be an absolute directory".to_owned(),
        ));
    }
    let source = dunce::canonicalize(tunnel)?;
    let saved = backup.join("tunnel-client");
    fs::create_dir(&saved)?;
    let configuration = "lnwjud.yaml";
    let secret = "lnwjud.runtime.secret";
    let profile_saved = copy_profile_file(
        &source.join(configuration),
        &saved.join(configuration),
        128 * 1024,
    )?;
    let secret_saved = copy_profile_file(&source.join(secret), &saved.join(secret), 64 * 1024)?;
    #[cfg(windows)]
    let secret_migrated = {
        use crate::windows_secrets::{Purpose, import_legacy};
        if secret_saved {
            let envelope = fs::read_to_string(saved.join(secret))?;
            if let Some(value) = import_legacy(profile, Purpose::TunnelApiKey, &envelope)? {
                let data = prepared.join("tunnel-client");
                fs::create_dir(&data)?;
                let mut target = create_private_file(&data.join(secret))?;
                target.write_all(value.as_bytes())?;
                target.sync_all()?;
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    #[cfg(not(windows))]
    let secret_migrated = {
        let _ = (profile, prepared);
        false
    };
    Ok(LegacyTunnelBackup {
        source,
        profile_saved,
        secret_saved,
        secret_migrated,
    })
}

pub(crate) fn copy_profile_file(source: &Path, destination: &Path, limit: u64) -> Result<bool> {
    let metadata = match fs::symlink_metadata(source) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !is_regular(&metadata) || metadata.len() > limit {
        return Err(RuntimeError::Conflict(
            "A legacy profile file is invalid".to_owned(),
        ));
    }
    let mut input = File::open(source)?.take(limit + 1);
    let mut output = create_private_file(destination)?;
    if io::copy(&mut input, &mut output)? != metadata.len() {
        return Err(RuntimeError::Conflict(
            "A legacy profile file changed during backup".to_owned(),
        ));
    }
    output.sync_all()?;
    Ok(true)
}

/// Copy an ordinary directory tree into a newly created destination without
/// following links or overwriting entries. The source always remains intact.
pub(crate) fn copy_recovery_tree(
    source: &cap_std::fs::Dir,
    destination: &cap_std::fs::Dir,
) -> Result<()> {
    fn visit(
        source: &cap_std::fs::Dir,
        destination: &cap_std::fs::Dir,
        depth: usize,
    ) -> Result<()> {
        if depth > 128 {
            return Err(RuntimeError::Limit(
                "Recovery directory nesting exceeds its limit".to_owned(),
            ));
        }
        for entry in source.entries()? {
            let entry = entry?;
            let name = entry.file_name();
            let path = Path::new(&name);
            let metadata = source.symlink_metadata(path)?;
            if source.canonicalize(path)? != path || metadata.file_type().is_symlink() {
                return Err(RuntimeError::Denied(
                    "Recovery directory contains linked content".to_owned(),
                ));
            }
            if metadata.is_dir() {
                destination.create_dir(path)?;
                visit(
                    &source.open_dir(path)?,
                    &destination.open_dir(path)?,
                    depth + 1,
                )?;
            } else if metadata.is_file() {
                let mut read_options = cap_std::fs::OpenOptions::new();
                read_options.read(true);
                #[cfg(unix)]
                {
                    use cap_std::fs::OpenOptionsExt;
                    read_options.custom_flags(libc::O_NONBLOCK);
                }
                let mut input = source.open_with(path, &read_options)?;
                if !input.metadata()?.is_file() {
                    return Err(RuntimeError::Denied(
                        "Recovery payload must be an ordinary file".to_owned(),
                    ));
                }
                let mut write_options = cap_std::fs::OpenOptions::new();
                write_options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use cap_std::fs::OpenOptionsExt;
                    write_options.mode(0o600);
                }
                let mut output = destination.open_with(path, &write_options)?;
                if io::copy(&mut input, &mut output)? != metadata.len()
                    || input.metadata()?.len() != metadata.len()
                {
                    return Err(RuntimeError::Conflict(
                        "Recovery payload changed during copy".to_owned(),
                    ));
                }
                output.sync_all()?;
            } else {
                return Err(RuntimeError::Denied(
                    "Recovery directory contains a special file".to_owned(),
                ));
            }
        }
        Ok(())
    }
    visit(source, destination, 0)
}

fn copy_legacy_recovery_trash(source: &Path, backup: &Path, prepared: &Path) -> Result<()> {
    use cap_std::{ambient_authority, fs::Dir};
    let profile = Dir::open_ambient_dir(source, ambient_authority())?;
    let root = Path::new("recovery-trash");
    let metadata = match profile.symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if !metadata.is_dir() || profile.canonicalize(root)? != root {
        return Err(RuntimeError::Denied(
            "Legacy recovery directory is linked or invalid".to_owned(),
        ));
    }
    let original = profile.open_dir(root)?;
    let backup = Dir::open_ambient_dir(backup, ambient_authority())?;
    let prepared = Dir::open_ambient_dir(prepared, ambient_authority())?;
    backup.create_dir(root)?;
    let saved = backup.open_dir(root)?;
    copy_recovery_tree(&original, &saved)?;
    prepared.create_dir(root)?;
    copy_recovery_tree(&saved, &prepared.open_dir(root)?)?;
    Ok(())
}

fn copy_checkpoint_key(source: &Path, backup: &Path, prepared: &Path) -> Result<bool> {
    let backup_path = backup.join(CHECKPOINT_KEY);
    if !copy_profile_file(
        &source.join(CHECKPOINT_KEY),
        &backup_path,
        MAX_CHECKPOINT_KEY_BYTES,
    )? {
        return Ok(false);
    }
    copy_profile_file(
        &backup_path,
        &prepared.join(CHECKPOINT_KEY),
        MAX_CHECKPOINT_KEY_BYTES,
    )
}

pub(crate) fn create_private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn hash_backup(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hex::encode(hash.finalize()))
}
