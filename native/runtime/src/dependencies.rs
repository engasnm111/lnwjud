//! Vendor release discovery and immutable staging of managed runtime executables.

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use flate2::read::GzDecoder;
use reqwest::{Client, Response, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sigstore_trust_root::{TrustedRoot, TufConfig};
use sigstore_types::{Bundle, Sha256Hash, bundle::SignatureContent};
use sigstore_verify::{VerificationPolicy, Verifier};
use tokio::io::AsyncWriteExt;

use crate::{Result, RuntimeError, store::Store};

const CLOUDFLARE_REPO: &str = "cloudflare/cloudflared";
const CLOUDFLARE_PATH: &str = "cloudflared_path";
const OPENAI_REPO: &str = "openai/tunnel-client";
const TUNNEL_CLIENT_PATH: &str = "tunnel_client_path";
const GITHUB_ACTIONS_ISSUER: &str = "https://token.actions.githubusercontent.com";
const SLSA_PROVENANCE: &str = "https://slsa.dev/provenance/v1";
const MAX_RELEASE_BYTES: usize = 2 * 1024 * 1024;
const MAX_ASSET_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub enum DependencyBinding {
    Manual { path: PathBuf, present: bool },
    Auto { staged: StagedExecutable },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StagedExecutable {
    pub version: String,
    pub path: PathBuf,
    pub sha256: String,
    pub release_sha256: String,
}

/// Stage the newest compatible Cloudflare release. The caller controls activation
/// so a refresh cannot stop or replace an already running tunnel.
pub async fn provision_cloudflared(data_dir: &Path) -> Result<DependencyBinding> {
    provision(data_dir, Provider::Cloudflare).await
}

/// Preserve the 5.x manual override or stage an official OpenAI release.
pub async fn provision_tunnel_client(data_dir: &Path) -> Result<DependencyBinding> {
    provision(data_dir, Provider::TunnelClient).await
}

pub fn cached_tunnel_client(data_dir: &Path, release: Option<&str>) -> Result<DependencyBinding> {
    cached(data_dir, Provider::TunnelClient, release)
}

pub fn cached_cloudflared(data_dir: &Path, release: Option<&str>) -> Result<DependencyBinding> {
    cached(data_dir, Provider::Cloudflare, release)
}

pub(crate) fn cached(
    data_dir: &Path,
    provider: Provider,
    release: Option<&str>,
) -> Result<DependencyBinding> {
    if let Some(release) = release {
        let (version, digest) = release
            .split_once('-')
            .ok_or_else(|| integrity("The selected dependency release is invalid"))?;
        return Ok(DependencyBinding::Auto {
            staged: read_staged(data_dir, provider, version, digest)?,
        });
    }
    let location = data_dir
        .join("runtime")
        .join(provider.folder())
        .join("latest-verified.json");
    let input = File::open(location)?;
    if !input.metadata()?.is_file() || input.metadata()?.len() > 16 * 1024 {
        return Err(integrity("The cached dependency selection is invalid"));
    }
    let staged: StagedExecutable = serde_json::from_reader(input.take(16 * 1024 + 1))
        .map_err(|_| integrity("The cached dependency selection is invalid"))?;
    Ok(DependencyBinding::Auto {
        staged: read_staged(data_dir, provider, &staged.version, &staged.release_sha256)?,
    })
}

fn record_latest_verified(cache: &Path, staged: &StagedExecutable) -> Result<()> {
    let mut record = tempfile::NamedTempFile::new_in(cache)?;
    serde_json::to_writer(record.as_file_mut(), staged).map_err(|_| RuntimeError::Unavailable)?;
    record.as_file_mut().sync_all()?;
    record
        .persist(cache.join("latest-verified.json"))
        .map_err(|error| error.error)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Cloudflare,
    TunnelClient,
}

impl Provider {
    pub(crate) fn folder(self) -> &'static str {
        match self {
            Self::Cloudflare => "cloudflared",
            Self::TunnelClient => "tunnel-client",
        }
    }

    pub(crate) fn setting(self) -> &'static str {
        match self {
            Self::Cloudflare => CLOUDFLARE_PATH,
            Self::TunnelClient => TUNNEL_CLIENT_PATH,
        }
    }
}

pub(crate) fn manual_binding(
    store: &Store,
    provider: Provider,
) -> Result<Option<DependencyBinding>> {
    Ok(store
        .setting(provider.setting())?
        .filter(|path| !path.trim().is_empty())
        .map(|path| {
            let path = PathBuf::from(path);
            let present = path.is_absolute() && path.is_file();
            DependencyBinding::Manual { path, present }
        }))
}

pub(crate) async fn provision(data_dir: &Path, provider: Provider) -> Result<DependencyBinding> {
    let store = Store::open(data_dir)?;
    if let Some(binding) = manual_binding(&store, provider)? {
        return Ok(binding);
    }

    let cache = data_dir.join("runtime").join(provider.folder());
    fs::create_dir_all(&cache)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(cache.join("provision.lock"))?;
    lock.try_lock().map_err(|_| {
        RuntimeError::Conflict("Another process is provisioning this dependency".to_owned())
    })?;

    let client = release_client()?;
    let source = target(provider)?;
    let release = match provider {
        Provider::Cloudflare => latest_cloudflare_release(&client, source.asset_name).await?,
        Provider::TunnelClient => latest_openai_release(&client, &source).await?,
    };
    let directory = cache.join(format!("{}-{}", release.version, &release.digest[..12]));
    let executable = directory.join(source.executable_name);
    if let Ok(staged) = read_staged(data_dir, provider, &release.version, &release.digest) {
        record_latest_verified(&cache, &staged)?;
        return Ok(DependencyBinding::Auto { staged });
    }

    let stage = tempfile::tempdir_in(&cache)?;
    if matches!(provider, Provider::TunnelClient) {
        verify_openai_provenance(&client, &release, stage.path(), &cache).await?;
    }
    let payload = stage.path().join("download");
    download(&client, &release, &payload).await?;
    let staged_executable = stage.path().join(source.executable_name);
    match (provider, source.archive) {
        (Provider::TunnelClient, _) => {
            unpack_tunnel(&payload, stage.path(), &source, &release)?;
            fs::remove_file(&payload)?;
        }
        (Provider::Cloudflare, true) => {
            unpack_cloudflare(&payload, &staged_executable)?;
            fs::remove_file(&payload)?;
        }
        (Provider::Cloudflare, false) => fs::rename(&payload, &staged_executable)?,
    }
    set_executable(&staged_executable)?;
    check_runtime_version(provider, &staged_executable, &release.version).await?;
    let companions = hash_companions(stage.path(), source.companions)?;
    let sha256 = hash_file(&staged_executable)?;
    let mut marker = File::create(stage.path().join("receipt.json"))?;
    serde_json::to_writer(
        &mut marker,
        &Receipt {
            release_sha256: release.digest.clone(),
            executable_sha256: sha256.clone(),
            companions,
        },
    )
    .map_err(|_| RuntimeError::Unavailable)?;
    marker.flush()?;
    marker.sync_all()?;
    drop(marker);
    publish_verified_stage(stage.path(), &directory)?;
    let staged = StagedExecutable {
        version: release.version,
        path: executable,
        sha256,
        release_sha256: release.digest,
    };
    record_latest_verified(&cache, &staged)?;
    Ok(DependencyBinding::Auto { staged })
}

pub(crate) fn read_staged(
    data_dir: &Path,
    provider: Provider,
    version: &str,
    release_digest: &str,
) -> Result<StagedExecutable> {
    if !stable_cloudflare_tag(version.strip_prefix('v').unwrap_or(version))
        || !is_sha256(release_digest)
    {
        return Err(integrity(
            "The managed dependency version record is invalid",
        ));
    }
    let target = target(provider)?;
    let directory = data_dir
        .join("runtime")
        .join(provider.folder())
        .join(format!("{}-{}", version, &release_digest[..12]));
    let executable = directory.join(target.executable_name);
    let receipt: Receipt =
        serde_json::from_reader(File::open(directory.join("receipt.json"))?.take(16 * 1024))
            .map_err(|_| integrity("The local dependency receipt is invalid"))?;
    let actual = hash_file(&executable)?;
    let companions = hash_companions(&directory, target.companions)?;
    if receipt.release_sha256 != release_digest
        || receipt.executable_sha256 != actual
        || receipt.companions != companions
        || (!target.archive && actual != release_digest)
    {
        return Err(integrity("The local dependency copy is damaged"));
    }
    // A profile copy or restored backup can carry the right bytes without the
    // mode `provision` applied, and the hash check above cannot see that. The
    // execute bit is re-asserted here so a verified managed binary is never left
    // unlaunchable with `EACCES`.
    set_executable(&executable)?;
    Ok(StagedExecutable {
        version: version.to_owned(),
        path: executable,
        sha256: actual,
        release_sha256: release_digest.to_owned(),
    })
}

fn publish_verified_stage(stage: &Path, destination: &Path) -> Result<()> {
    // Preserve a damaged managed copy while a verified replacement is published.
    // Windows can reject the rename when an executable is in use.
    if fs::symlink_metadata(destination).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    {
        fs::rename(stage, destination)?;
        return Ok(());
    }
    let parent = destination.parent().ok_or(RuntimeError::Unavailable)?;
    let recovery = tempfile::Builder::new()
        .prefix("damaged-")
        .tempdir_in(parent)?;
    let previous = recovery.path().join("payload");
    fs::rename(destination, &previous)?;
    if let Err(error) = fs::rename(stage, destination) {
        if fs::rename(&previous, destination).is_err() {
            let _ = recovery.keep();
        }
        return Err(error.into());
    }
    let _ = recovery.keep();
    Ok(())
}

async fn check_runtime_version(provider: Provider, path: &Path, expected: &str) -> Result<()> {
    let executable = dunce::canonicalize(path)?;
    let mut process = tokio::process::Command::new(executable);
    process.arg("--version").env_clear().kill_on_drop(true);
    #[cfg(windows)]
    {
        if let Some(root) = std::env::var_os("SystemRoot") {
            process.env("SystemRoot", root);
        }
        process.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let output = tokio::time::timeout(Duration::from_secs(12), process.output())
        .await
        .map_err(|_| {
            integrity("The managed tunnel executable did not report a version in time")
        })??;
    let reported = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || !runtime_version_matches(provider, &reported, expected) {
        return Err(integrity(
            "The managed tunnel executable reported an unexpected version",
        ));
    }
    Ok(())
}

fn runtime_version_matches(provider: Provider, reported: &str, expected: &str) -> bool {
    let mut words = reported.split_ascii_whitespace();
    let version = match provider {
        Provider::Cloudflare => {
            if words.next() != Some("cloudflared") || words.next() != Some("version") {
                return false;
            }
            words.next()
        }
        Provider::TunnelClient => words
            .next()
            .map(|word| word.split('+').next().unwrap_or(word)),
    };
    version == Some(expected.strip_prefix('v').unwrap_or(expected))
}

struct Target {
    asset_name: &'static str,
    executable_name: &'static str,
    archive: bool,
    companions: &'static [&'static str],
}

fn target(provider: Provider) -> Result<Target> {
    if matches!(provider, Provider::TunnelClient) {
        let (asset_name, executable_name, companions) =
            match (std::env::consts::OS, std::env::consts::ARCH) {
                ("windows", "x86_64") => (
                    "windows-amd64.zip",
                    "tunnel-client.exe",
                    &["cloudflared.exe", "cloudflared-manifest.json"][..],
                ),
                ("linux", "x86_64") => (
                    "linux-amd64.zip",
                    "tunnel-client",
                    &["cloudflared", "cloudflared-manifest.json"][..],
                ),
                ("linux", "aarch64") => (
                    "linux-arm64.zip",
                    "tunnel-client",
                    &["cloudflared", "cloudflared-manifest.json"][..],
                ),
                ("macos", "x86_64") => (
                    "darwin-amd64.zip",
                    "tunnel-client",
                    &["cloudflared", "cloudflared-manifest.json"][..],
                ),
                ("macos", "aarch64") => (
                    "darwin-arm64.zip",
                    "tunnel-client",
                    &["cloudflared", "cloudflared-manifest.json"][..],
                ),
                _ => {
                    return Err(RuntimeError::NotFound(
                        "OpenAI Tunnel is unavailable for this platform".to_owned(),
                    ));
                }
            };
        return Ok(Target {
            asset_name,
            executable_name,
            archive: true,
            companions,
        });
    }
    let (asset_name, executable_name, archive) =
        match (std::env::consts::OS, std::env::consts::ARCH) {
            ("windows", "x86_64") => ("cloudflared-windows-amd64.exe", "cloudflared.exe", false),
            ("linux", "x86_64") => ("cloudflared-linux-amd64", "cloudflared", false),
            ("linux", "aarch64") => ("cloudflared-linux-arm64", "cloudflared", false),
            ("macos", "x86_64") => ("cloudflared-darwin-amd64.tgz", "cloudflared", true),
            ("macos", "aarch64") => ("cloudflared-darwin-arm64.tgz", "cloudflared", true),
            _ => {
                return Err(RuntimeError::NotFound(
                    "Cloudflare is unavailable for this platform".to_owned(),
                ));
            }
        };
    Ok(Target {
        asset_name,
        executable_name,
        archive,
        companions: &[],
    })
}

#[derive(Deserialize)]
struct UpstreamRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    body: Option<String>,
    assets: Vec<UpstreamAsset>,
}

#[derive(Deserialize)]
struct UpstreamAsset {
    name: String,
    size: u64,
    digest: Option<String>,
}

struct VerifiedRelease {
    version: String,
    asset_name: String,
    digest: String,
    url: Url,
    size: u64,
}

#[derive(Deserialize, Serialize)]
struct Receipt {
    release_sha256: String,
    executable_sha256: String,
    #[serde(default)]
    companions: BTreeMap<String, String>,
}

fn release_client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent(concat!("lnwjud-runtime/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::custom(|redirect| {
            let url = redirect.url();
            if redirect.previous().len() >= 5
                || url.scheme() != "https"
                || url.port().is_some_and(|port| port != 443)
                || !matches!(
                    url.host_str(),
                    Some(
                        "github.com"
                            | "api.github.com"
                            | "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                    )
                )
            {
                redirect.error("untrusted release download redirect")
            } else {
                redirect.follow()
            }
        }))
        .build()?)
}

async fn latest_cloudflare_release(client: &Client, name: &str) -> Result<VerifiedRelease> {
    let url = format!("https://api.github.com/repos/{CLOUDFLARE_REPO}/releases/latest");
    let response = client.get(url).send().await?.error_for_status()?;
    let bytes = read_limited(response, MAX_RELEASE_BYTES).await?;
    let release: UpstreamRelease = serde_json::from_slice(&bytes)
        .map_err(|_| integrity("Cloudflare returned invalid release metadata"))?;
    let primary = match verify_cloudflare_release(release, name) {
        Ok(release) => return Ok(release),
        Err(error) => error,
    };

    let response = client
        .get(format!(
            "https://api.github.com/repos/{CLOUDFLARE_REPO}/releases?per_page=5"
        ))
        .send()
        .await?
        .error_for_status()?;
    let bytes = read_limited(response, MAX_RELEASE_BYTES).await?;
    let releases: Vec<UpstreamRelease> = serde_json::from_slice(&bytes)
        .map_err(|_| integrity("Cloudflare returned invalid release history"))?;
    verified_cloudflare_fallback(releases, name).ok_or(primary)
}

fn verified_cloudflare_fallback(
    releases: Vec<UpstreamRelease>,
    name: &str,
) -> Option<VerifiedRelease> {
    releases
        .into_iter()
        .filter_map(|release| {
            let mut parts = release.tag_name.split('.');
            let rank: (u64, u64, u64) = (
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?,
            );
            verify_cloudflare_release(release, name)
                .ok()
                .map(|release| (rank, release))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, release)| release)
}

fn verify_cloudflare_release(release: UpstreamRelease, name: &str) -> Result<VerifiedRelease> {
    if release.draft || release.prerelease || !stable_cloudflare_tag(&release.tag_name) {
        return Err(integrity("Cloudflare did not advertise a stable release"));
    }
    let asset = verified_asset(&release, CLOUDFLARE_REPO, name)?;
    let checksums = release.body.as_deref().unwrap_or_default();
    let published = checksums
        .lines()
        .filter_map(|line| {
            let (file, hash) = line.trim().trim_matches('`').split_once(':')?;
            (file == name).then(|| hash.trim())
        })
        .collect::<Vec<_>>();
    if published.len() != 1 || !asset.digest.eq_ignore_ascii_case(published[0]) {
        return Err(integrity(
            "Cloudflare's release metadata and published checksum disagree",
        ));
    }

    Ok(asset)
}

async fn latest_openai_release(client: &Client, target: &Target) -> Result<VerifiedRelease> {
    let response = client
        .get(format!(
            "https://api.github.com/repos/{OPENAI_REPO}/releases/latest"
        ))
        .send()
        .await?
        .error_for_status()?;
    let bytes = read_limited(response, MAX_RELEASE_BYTES).await?;
    let release: UpstreamRelease = serde_json::from_slice(&bytes)
        .map_err(|_| integrity("OpenAI returned invalid release metadata"))?;
    if release.draft
        || release.prerelease
        || !release
            .tag_name
            .strip_prefix('v')
            .is_some_and(stable_cloudflare_tag)
    {
        return Err(integrity(
            "OpenAI did not advertise a stable tunnel-client release",
        ));
    }
    let name = format!("tunnel-client-{}-{}", release.tag_name, target.asset_name);
    verified_asset(&release, OPENAI_REPO, &name)
}

fn verified_asset(
    release: &UpstreamRelease,
    repository: &str,
    name: &str,
) -> Result<VerifiedRelease> {
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name == name)
        .filter(|asset| (1..=MAX_ASSET_BYTES).contains(&asset.size))
        .ok_or_else(|| integrity("The publisher did not provide an asset for this platform"))?;
    let digest = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|digest| is_sha256(digest))
        .ok_or_else(|| integrity("The publisher did not provide a SHA-256 digest"))?;
    let url = Url::parse(&format!(
        "https://github.com/{repository}/releases/download/{}/{name}",
        release.tag_name
    ))
    .map_err(|_| integrity("Invalid vendor release asset address"))?;
    Ok(VerifiedRelease {
        version: release.tag_name.clone(),
        asset_name: name.to_owned(),
        digest: digest.to_ascii_lowercase(),
        url,
        size: asset.size,
    })
}

async fn verify_openai_provenance(
    client: &Client,
    release: &VerifiedRelease,
    staging: &Path,
    cache: &Path,
) -> Result<()> {
    let base = format!(
        "https://github.com/{OPENAI_REPO}/releases/download/{}",
        release.version
    );
    let proof_name = format!("tunnel-client-{}-provenance.sigstore.json", release.version);
    let proof = client
        .get(format!("{base}/{proof_name}"))
        .send()
        .await?
        .error_for_status()?;
    let checksum = client
        .get(format!("{base}/SHA256SUMS.txt"))
        .send()
        .await?
        .error_for_status()?;
    let proof_bytes = read_limited(proof, MAX_RELEASE_BYTES).await?;
    let checksum_bytes = read_limited(checksum, MAX_RELEASE_BYTES).await?;
    let checksum_text = std::str::from_utf8(&checksum_bytes)
        .map_err(|_| integrity("Invalid OpenAI release checksum file"))?;
    let published = checksum_text
        .lines()
        .filter_map(|line| {
            let (digest, name) = line.split_once(char::is_whitespace)?;
            (name.trim().trim_start_matches('*') == release.asset_name).then_some(digest)
        })
        .collect::<Vec<_>>();
    if published.len() != 1 || !release.digest.eq_ignore_ascii_case(published[0]) {
        return Err(integrity(
            "The OpenAI release metadata and checksum file disagree",
        ));
    }
    let bundle: Bundle = serde_json::from_slice(&proof_bytes)
        .map_err(|_| integrity("Invalid OpenAI Sigstore bundle"))?;
    let SignatureContent::DsseEnvelope(envelope) = &bundle.content else {
        return Err(integrity(
            "The OpenAI release requires a signed provenance statement",
        ));
    };
    let statement: serde_json::Value = serde_json::from_slice(envelope.payload.as_bytes())
        .map_err(|_| integrity("Malformed signed OpenAI provenance"))?;
    let matching_subject = statement["subject"].as_array().is_some_and(|subjects| {
        subjects.iter().any(|subject| {
            subject["name"] == release.asset_name && subject["digest"]["sha256"] == release.digest
        })
    });
    if statement["predicateType"] != SLSA_PROVENANCE || !matching_subject {
        return Err(integrity(
            "The OpenAI provenance does not cover the selected archive",
        ));
    }

    let root =
        TrustedRoot::from_tuf(TufConfig::production().with_cache_dir(cache.join("sigstore")))
            .await
            .map_err(|error| integrity(&format!("Sigstore trust root is unavailable: {error}")))?;
    let verifier = Verifier::new(&root)
        .map_err(|error| integrity(&format!("Sigstore trust root is invalid: {error}")))?;
    let policy = VerificationPolicy::new(
        format!(
            "https://github.com/{OPENAI_REPO}/.github/workflows/release.yml@refs/tags/{}",
            release.version
        ),
        GITHUB_ACTIONS_ISSUER,
    );
    let digest =
        Sha256Hash::from_hex(&release.digest).map_err(|_| integrity("Invalid OpenAI digest"))?;
    verifier
        .verify(digest, &bundle, &policy)
        .map_err(|error| integrity(&format!("OpenAI provenance verification failed: {error}")))?;
    fs::write(staging.join(proof_name), proof_bytes)?;
    fs::write(staging.join("SHA256SUMS.txt"), checksum_bytes)?;
    Ok(())
}

fn stable_cloudflare_tag(tag: &str) -> bool {
    tag.len() <= 32
        && tag.split('.').count() == 3
        && tag
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn read_limited(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    while let Some(bytes) = response.chunk().await? {
        if bytes.len() > limit - data.len() {
            return Err(integrity("Release metadata exceeds the size limit"));
        }
        data.extend_from_slice(&bytes);
    }
    Ok(data)
}

async fn download(client: &Client, asset: &VerifiedRelease, target: &Path) -> Result<()> {
    let mut response = client
        .get(asset.url.clone())
        .send()
        .await?
        .error_for_status()?;
    let mut file = tokio::fs::File::create(target).await?;
    let mut hash = Sha256::new();
    let mut total = 0;
    while let Some(bytes) = response.chunk().await? {
        total += bytes.len() as u64;
        if total > asset.size {
            return Err(integrity(
                "Downloaded executable exceeds the verified asset size",
            ));
        }
        hash.update(&bytes);
        file.write_all(&bytes).await?;
    }
    if total != asset.size || hex::encode(hash.finalize()) != asset.digest {
        return Err(integrity(
            "Downloaded executable failed the size or SHA-256 check",
        ));
    }
    file.sync_all().await?;
    Ok(())
}

fn unpack_cloudflare(archive: &Path, output: &Path) -> Result<()> {
    let mut archive = tar::Archive::new(GzDecoder::new(File::open(archive)?));
    let mut found = false;
    for entry in archive.entries()? {
        let entry = entry?;
        let path = entry.path()?;
        if path != Path::new("cloudflared") && path != Path::new("./cloudflared") {
            return Err(integrity(
                "Cloudflare published an archive with unexpected files",
            ));
        }
        if found || !entry.header().entry_type().is_file() || entry.size() > MAX_ASSET_BYTES {
            return Err(integrity("Cloudflare published an invalid runtime archive"));
        }
        let length = entry.size();
        let mut file = File::create(output)?;
        if io::copy(&mut entry.take(MAX_ASSET_BYTES + 1), &mut file)? != length {
            return Err(integrity(
                "The Cloudflare archive has a truncated executable",
            ));
        }
        file.sync_all()?;
        found = true;
    }
    if !found {
        return Err(integrity("The Cloudflare archive contains no executable"));
    }
    Ok(())
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn unpack_tunnel(
    archive: &Path,
    output: &Path,
    target: &Target,
    release: &VerifiedRelease,
) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?)
        .map_err(|_| integrity("Invalid OpenAI runtime archive"))?;
    let stem = release
        .asset_name
        .strip_suffix(".zip")
        .ok_or_else(|| integrity("Unexpected OpenAI archive format"))?;
    let licenses = format!("{stem}-licenses.txt");
    let sbom = format!("{stem}.spdx.json");
    let expected = [
        target.executable_name,
        "LICENSE",
        "NOTICE",
        licenses.as_str(),
        sbom.as_str(),
    ]
    .into_iter()
    .chain(target.companions.iter().copied())
    .collect::<Vec<_>>();
    let mut found = std::collections::HashSet::new();
    if zip.len() > 128 {
        return Err(integrity("The OpenAI runtime archive has too many entries"));
    }
    for index in 0..zip.len() {
        let entry = zip
            .by_index(index)
            .map_err(|_| integrity("Invalid OpenAI runtime archive entry"))?;
        let name = entry
            .name()
            .map_err(|_| integrity("Invalid file name in OpenAI runtime archive"))?
            .into_owned();
        if !expected.contains(&name.as_str()) {
            continue;
        }
        if !found.insert(name.clone())
            || !entry.is_file()
            || entry.is_symlink()
            || entry.size() > MAX_ASSET_BYTES
        {
            return Err(integrity(
                "The OpenAI runtime archive contains an invalid or duplicate file",
            ));
        }
        let path = output.join(&name);
        let mut file = File::create(&path)?;
        let size = entry.size();
        if io::copy(&mut entry.take(MAX_ASSET_BYTES + 1), &mut file)? != size {
            return Err(integrity("The OpenAI runtime archive has a truncated file"));
        }
        file.sync_all()?;
        if name.starts_with("cloudflared") && !name.ends_with(".json") {
            set_executable(&path)?;
        }
    }
    if expected.iter().any(|name| !found.contains(*name)) {
        return Err(integrity(
            "The OpenAI runtime archive is missing required files",
        ));
    }
    Ok(())
}

fn hash_companions(directory: &Path, files: &[&str]) -> Result<BTreeMap<String, String>> {
    files
        .iter()
        .map(|file| Ok(((*file).to_owned(), hash_file(&directory.join(file))?)))
        .collect()
}

#[cfg(not(unix))]
fn set_executable(_path: &Path) -> Result<()> {
    Ok(())
}

fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut total = 0;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        if total > MAX_ASSET_BYTES {
            return Err(integrity(
                "Stored runtime dependency exceeds the size limit",
            ));
        }
        hash.update(&buffer[..read]);
    }
    Ok(hex::encode(hash.finalize()))
}

fn integrity(message: &str) -> RuntimeError {
    RuntimeError::Conflict(message.to_owned())
}

#[cfg(test)]
pub(crate) fn stage_fixture(
    data: &Path,
    provider: Provider,
    version: &str,
) -> Result<DependencyBinding> {
    let target = target(provider)?;
    let release_sha256 = hex::encode(Sha256::digest(version.as_bytes()));
    let directory = data
        .join("runtime")
        .join(provider.folder())
        .join(format!("{version}-{}", &release_sha256[..12]));
    fs::create_dir_all(&directory)?;
    let executable = directory.join(target.executable_name);
    fs::write(&executable, version)?;
    for companion in target.companions {
        fs::write(directory.join(companion), version)?;
    }
    serde_json::to_writer(
        File::create(directory.join("receipt.json"))?,
        &Receipt {
            release_sha256: release_sha256.clone(),
            executable_sha256: hash_file(&executable)?,
            companions: hash_companions(&directory, target.companions)?,
        },
    )
    .map_err(|_| RuntimeError::Unavailable)?;
    Ok(DependencyBinding::Auto {
        staged: read_staged(data, provider, version, &release_sha256)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_missing_manual_path_is_preserved_without_starting_provisioning() -> Result<()> {
        let data = tempfile::tempdir()?;
        let absent = data.path().join("manual-cloudflared");
        let store = Store::open(data.path())?;
        store.connection()?.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)",
            (CLOUDFLARE_PATH, absent.to_string_lossy().as_ref()),
        )?;
        match provision_cloudflared(data.path()).await? {
            DependencyBinding::Manual { path, present } => {
                assert_eq!(path, absent);
                assert!(!present);
            }
            DependencyBinding::Auto { .. } => panic!("The user selected a manual path"),
        }
        assert!(!data.path().join("runtime").exists());
        Ok(())
    }

    #[test]
    fn release_checksums_must_agree_before_download() {
        let name = "cloudflared-linux-amd64";
        let hash = "a".repeat(64);
        let make = |notes: String| UpstreamRelease {
            tag_name: "2026.11.2".to_owned(),
            draft: false,
            prerelease: false,
            body: Some(notes),
            assets: vec![UpstreamAsset {
                name: name.to_owned(),
                size: 100,
                digest: Some(format!("sha256:{hash}")),
            }],
        };
        assert!(verify_cloudflare_release(make(format!("{name}: {hash}")), name).is_ok());
        assert!(
            verify_cloudflare_release(make(format!("{name}: {}", "b".repeat(64))), name).is_err()
        );
    }

    #[test]
    fn fallback_uses_the_highest_stable_version_with_matching_checksums() {
        let name = "cloudflared-darwin-arm64.tgz";
        let expected = "a".repeat(64);
        let conflicting = "b".repeat(64);
        let make = |tag: &str, notes: &str, prerelease| UpstreamRelease {
            tag_name: tag.to_owned(),
            draft: false,
            prerelease,
            body: Some(format!("{name}: {notes}")),
            assets: vec![UpstreamAsset {
                name: name.to_owned(),
                size: 100,
                digest: Some(format!("sha256:{expected}")),
            }],
        };
        let alternatives = vec![
            make("2026.9.9", &expected, false),
            make("2026.11.2", &conflicting, false),
            make("2026.10.3", &expected, false),
            make("2026.11.3", &expected, true),
        ];
        let chosen =
            verified_cloudflare_fallback(alternatives, name).expect("verified alternative");
        assert_eq!(chosen.version, "2026.10.3");
    }

    #[test]
    fn native_version_must_match_the_verified_publisher_tag() {
        assert!(runtime_version_matches(
            Provider::TunnelClient,
            "0.0.21+714f2d6 (git sha: 714f2d6)",
            "v0.0.21"
        ));
        assert!(runtime_version_matches(
            Provider::Cloudflare,
            "cloudflared version 2026.11.2",
            "2026.11.2"
        ));
        assert!(!runtime_version_matches(
            Provider::Cloudflare,
            "cloudflared version 2026.11.3",
            "2026.11.2"
        ));
        assert!(!runtime_version_matches(
            Provider::TunnelClient,
            "0.0.21-dev",
            "v0.0.21"
        ));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn an_altered_raw_binary_fails_even_if_its_local_receipt_is_altered() -> Result<()> {
        let root = tempfile::tempdir()?;
        let provider = Provider::Cloudflare;
        let DependencyBinding::Auto { staged } = stage_fixture(root.path(), provider, "2026.11.2")?
        else {
            panic!("expected an auto-managed fixture");
        };
        fs::write(&staged.path, b"damaged fixture")?;
        let receipt_path = staged.path.with_file_name("receipt.json");
        let mut receipt: Receipt =
            serde_json::from_reader(File::open(&receipt_path)?).expect("fixture receipt");
        receipt.executable_sha256 = hash_file(&staged.path)?;
        serde_json::to_writer(File::create(receipt_path)?, &receipt).expect("fixture receipt");
        assert!(
            read_staged(
                root.path(),
                provider,
                &staged.version,
                &staged.release_sha256
            )
            .is_err()
        );
        Ok(())
    }

    /// A profile copy or a restored backup can keep the bytes and lose the mode
    /// `provision` applied. The receipt hashes cannot see that, so `read_staged`
    /// re-asserts the execute bit instead of handing back a verified binary that
    /// fails to launch with `EACCES`.
    #[cfg(unix)]
    #[test]
    fn a_verified_managed_binary_regains_its_execute_bit() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir()?;
        let provider = Provider::Cloudflare;
        let DependencyBinding::Auto { staged } = stage_fixture(root.path(), provider, "2026.11.2")?
        else {
            panic!("expected an auto-managed fixture");
        };
        fs::set_permissions(&staged.path, fs::Permissions::from_mode(0o644))?;
        let verified = read_staged(
            root.path(),
            provider,
            &staged.version,
            &staged.release_sha256,
        )?;
        let mode = fs::metadata(&verified.path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        Ok(())
    }

    #[test]
    fn publishing_a_verified_replacement_keeps_the_damaged_managed_copy() -> Result<()> {
        let cache = tempfile::tempdir()?;
        let current = cache.path().join("current");
        let next = cache.path().join("next");
        fs::create_dir(&current)?;
        fs::create_dir(&next)?;
        fs::write(current.join("fixture"), b"damaged")?;
        fs::write(next.join("fixture"), b"verified")?;
        publish_verified_stage(&next, &current)?;
        assert_eq!(fs::read(current.join("fixture"))?, b"verified");
        let recovery = fs::read_dir(cache.path())?
            .filter_map(std::result::Result::ok)
            .find(|entry| entry.file_name().to_string_lossy().starts_with("damaged-"))
            .expect("damage recovery folder");
        assert_eq!(
            fs::read(recovery.path().join("payload/fixture"))?,
            b"damaged"
        );
        Ok(())
    }
}
