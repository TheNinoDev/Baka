//! Self-update checking and installation for BAKA.
//!
//! The update path is deliberately narrow:
//!
//! * releases are read from the fixed GitHub repository over HTTPS,
//! * only the `BAKA-vX.Y.Z-win64.zip` asset is considered,
//! * the archive is accepted only when its SHA-256 matches the published
//!   `.sha256` asset,
//! * exactly one `BAKA.exe` member is extracted next to the running image,
//! * switching renames the running image and places the verified archive at the
//!   original path, so an interrupted switch can be retried.
//!
//! A development build (`0.4.0-dev`) compares as the matching release
//! (`0.4.0`); it is never reported as newer than its own release. No update is
//! installed without a checksum, and a failed download or a malformed archive
//! leaves the current executable untouched.

use reqwest::blocking::{Client, Response};
use reqwest::header::{ACCEPT, USER_AGENT};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// GitHub repository that publishes BAKA releases.
pub const REPOSITORY: &str = "TheNinoDev/Baka";
/// Prefix every downloadable release asset must use. A metadata response that
/// points anywhere else is refused before a single byte is installed.
const RELEASE_ASSET_PREFIX: &str = "https://github.com/TheNinoDev/Baka/releases/download/";
/// Upper bound for the downloaded archive (the real archive is a few MB).
pub const MAX_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;
/// Upper bound for the published checksum file.
const MAX_CHECKSUM_BYTES: u64 = 8 * 1024;
/// Upper bound for the release metadata response.
const MAX_RELEASE_BYTES: u64 = 512 * 1024;
/// Upper bound for the executable inside the archive.
const MAX_EXE_BYTES: u64 = 256 * 1024 * 1024;
/// Default lifetime of a successful or failed background check.
pub const CACHE_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// Timeout used by interactive commands that only print a suggestion.
pub const NOTICE_TIMEOUT: Duration = Duration::from_secs(3);

/// A published release that can be installed.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    /// Tag name exactly as published, for example `v0.5.0`.
    pub tag: String,
    /// Version without the leading `v`.
    pub version: String,
    /// Human readable release title.
    pub name: String,
    /// Release notes as markdown.
    pub notes: String,
    /// Release page URL.
    pub url: String,
    /// Publication timestamp from GitHub, if present.
    pub published_at: Option<String>,
    /// Name of the portable Windows archive.
    pub asset_name: String,
    /// Download URL of the portable Windows archive.
    pub asset_url: String,
    /// Size of the archive in bytes as published by GitHub.
    pub asset_size: u64,
    /// Download URL of the matching `.sha256` file.
    pub checksum_url: Option<String>,
}

/// Result of comparing the running version with the latest release.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    /// Version of the running executable.
    pub current: String,
    /// Latest published version without the leading `v`.
    pub latest: String,
    /// True when `latest` is strictly newer than `current`.
    pub available: bool,
    /// Release details when an update is available.
    pub release: Option<Release>,
}

/// Why an update check or installation did not complete.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpdateError {
    NoRelease,
    NotAvailable,
    Network { message: String },
    Http { status: u16, url: String },
    Protocol { message: String },
    Checksum { expected: String, actual: String },
    Archive { message: String },
    Io { message: String },
    Cached { message: String },
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UpdateError::NoRelease => write!(f, "the repository has no published release"),
            UpdateError::NotAvailable => write!(f, "the running version is already the latest"),
            UpdateError::Network { message } => write!(f, "network error: {message}"),
            UpdateError::Http { status, url } => write!(f, "HTTP {status} for {url}"),
            UpdateError::Protocol { message } => {
                write!(f, "unexpected release metadata: {message}")
            }
            UpdateError::Checksum { expected, actual } => {
                write!(
                    f,
                    "checksum mismatch: expected {expected}, downloaded {actual}"
                )
            }
            UpdateError::Archive { message } => write!(f, "invalid release archive: {message}"),
            UpdateError::Io { message } => write!(f, "file error: {message}"),
            UpdateError::Cached { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for UpdateError {}

impl From<std::io::Error> for UpdateError {
    fn from(e: std::io::Error) -> Self {
        UpdateError::Io {
            message: e.to_string(),
        }
    }
}

impl From<reqwest::Error> for UpdateError {
    fn from(e: reqwest::Error) -> Self {
        UpdateError::Network {
            message: e.to_string(),
        }
    }
}

#[derive(Deserialize)]
struct ApiRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<ApiAsset>,
}

#[derive(Deserialize)]
struct ApiAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct CacheEntry {
    current: String,
    checked_at: u64,
    status: Option<UpdateStatus>,
    error: Option<String>,
}

/// Compare two dotted versions. A leading `v` and a pre-release or build
/// suffix are ignored, so `0.4.0-dev` and `v0.4.0` are the same release.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let trimmed = text.trim();
    let trimmed = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let core = trimmed
        .split(['-', '+'])
        .next()
        .filter(|core| !core.is_empty())?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// True when `latest` is a later release than `current`. Anything that cannot
/// be parsed is treated as not newer, so a malformed tag never triggers an
/// update prompt.
pub fn is_newer(current: &str, latest: &str) -> bool {
    match (parse_version(current), parse_version(latest)) {
        (Some(current), Some(latest)) => latest > current,
        _ => false,
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn client(timeout: Duration) -> Result<Client, UpdateError> {
    Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout.min(Duration::from_secs(5)))
        .user_agent(concat!("BAKA/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(UpdateError::from)
}

/// Client for release assets. Compression is disabled so the byte count and the
/// checksum are computed over exactly the archive GitHub publishes.
fn download_client(timeout: Duration) -> Result<Client, UpdateError> {
    Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout.min(Duration::from_secs(10)))
        .user_agent(concat!("BAKA/", env!("CARGO_PKG_VERSION")))
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .build()
        .map_err(UpdateError::from)
}

fn release_url() -> String {
    format!("https://api.github.com/repos/{REPOSITORY}/releases/latest")
}

fn is_release_asset(url: &str) -> bool {
    url.starts_with(RELEASE_ASSET_PREFIX) && url.len() > RELEASE_ASSET_PREFIX.len()
}

fn read_limited(response: Response, limit: u64, url: &str) -> Result<Vec<u8>, UpdateError> {
    if !response.status().is_success() {
        return Err(UpdateError::Http {
            status: response.status().as_u16(),
            url: url.to_string(),
        });
    }
    if let Some(length) = response.content_length() {
        if length > limit {
            return Err(UpdateError::Protocol {
                message: format!("response is {length} bytes, limit is {limit}"),
            });
        }
    }
    let mut body = Vec::new();
    response
        .take(limit + 1)
        .read_to_end(&mut body)
        .map_err(|e| UpdateError::Network {
            message: e.to_string(),
        })?;
    if body.len() as u64 > limit {
        return Err(UpdateError::Protocol {
            message: format!("response exceeds the {limit} byte limit"),
        });
    }
    Ok(body)
}

fn fetch_json(client: &Client, url: &str) -> Result<ApiRelease, UpdateError> {
    let response = client
        .get(url)
        .header(ACCEPT, "application/vnd.github+json")
        .header(USER_AGENT, concat!("BAKA/", env!("CARGO_PKG_VERSION")))
        .send()?;
    let body = read_limited(response, MAX_RELEASE_BYTES, url)?;
    serde_json::from_slice(&body).map_err(|e| UpdateError::Protocol {
        message: e.to_string(),
    })
}

fn select_release(api: ApiRelease) -> Result<UpdateStatus, UpdateError> {
    let version = parse_version(&api.tag_name)
        .map(|(major, minor, patch)| format!("{major}.{minor}.{patch}"))
        .ok_or_else(|| UpdateError::Protocol {
            message: format!("tag '{}' is not a dotted version", api.tag_name),
        })?;

    // Match the portable archive for this exact tag, so the developer archive
    // (`BAKA-vX.Y.Z-dev-win64.zip`) and archives of other releases can never be
    // selected by a prefix or suffix match.
    let expected_names = [
        format!("BAKA-{}-win64.zip", api.tag_name),
        format!("BAKA-{version}-win64.zip"),
    ];
    let asset = api
        .assets
        .iter()
        .find(|asset| expected_names.contains(&asset.name));

    let checksum = asset.and_then(|asset| {
        let checksum_name = format!("{}.sha256", asset.name);
        api.assets
            .iter()
            .find(|candidate| candidate.name == checksum_name)
            .map(|candidate| candidate.browser_download_url.clone())
    });

    if let Some(asset) = asset {
        if !is_release_asset(&asset.browser_download_url) {
            return Err(UpdateError::Protocol {
                message: format!(
                    "archive URL '{}' is not inside {RELEASE_ASSET_PREFIX}",
                    asset.browser_download_url
                ),
            });
        }
    }
    if let Some(url) = checksum.as_deref() {
        if !is_release_asset(url) || !url.ends_with(".sha256") {
            return Err(UpdateError::Protocol {
                message: format!("checksum URL '{url}' is not a release asset"),
            });
        }
    }

    let (asset_name, asset_url, asset_size) = asset
        .map(|asset| {
            (
                asset.name.clone(),
                asset.browser_download_url.clone(),
                asset.size,
            )
        })
        .unwrap_or_default();

    Ok(UpdateStatus {
        current: String::new(),
        latest: version.clone(),
        available: false,
        release: Some(Release {
            tag: api.tag_name,
            version,
            name: api.name.unwrap_or_default(),
            notes: api.body.unwrap_or_default(),
            url: api.html_url.unwrap_or_default(),
            published_at: api.published_at,
            asset_name,
            asset_url,
            asset_size,
            checksum_url: checksum,
        }),
    })
}

/// Ask GitHub for the latest release using the default request timeout.
pub fn check(current: &str) -> Result<UpdateStatus, UpdateError> {
    check_with(current, Duration::from_secs(20))
}

/// Ask GitHub for the latest release.
pub fn check_with(current: &str, timeout: Duration) -> Result<UpdateStatus, UpdateError> {
    let client = client(timeout)?;
    let api = fetch_json(&client, &release_url())?;
    finish_status(current, select_release(api)?)
}

fn finish_status(current: &str, mut status: UpdateStatus) -> Result<UpdateStatus, UpdateError> {
    if status.latest.is_empty() {
        return Err(UpdateError::Protocol {
            message: "release version is empty".into(),
        });
    }
    status.current = current.to_string();
    status.available = is_newer(current, &status.latest);
    if !status.available {
        // Older and current releases do not need installable asset details.
        status.release = None;
    } else if status
        .release
        .as_ref()
        .map(|release| release.asset_url.is_empty())
        .unwrap_or(true)
    {
        return Err(UpdateError::Protocol {
            message: "release has no downloadable archive".into(),
        });
    }
    Ok(status)
}

/// Check using the on-disk cache when it is younger than `max_age`.
///
/// Failures are cached too, so a machine without network access never stalls
/// every command on the same unreachable endpoint.
pub fn check_cached(current: &str, max_age: Duration) -> Result<UpdateStatus, UpdateError> {
    check_cached_with(current, max_age, Duration::from_secs(20))
}

/// Cached check with an explicit request timeout for the cold path.
pub fn check_cached_with(
    current: &str,
    max_age: Duration,
    timeout: Duration,
) -> Result<UpdateStatus, UpdateError> {
    cached_inner(current, max_age, timeout, true)
}

/// Cached check for an explicit version command: a cached success is reused,
/// but a cached failure is retried instead of hiding a network that came back.
pub fn check_cached_success(
    current: &str,
    max_age: Duration,
    timeout: Duration,
) -> Result<UpdateStatus, UpdateError> {
    cached_inner(current, max_age, timeout, false)
}

fn cached_inner(
    current: &str,
    max_age: Duration,
    timeout: Duration,
    reuse_errors: bool,
) -> Result<UpdateStatus, UpdateError> {
    let path = cache_path();
    if let Some(result) = cached_choice(
        read_cache(path.as_deref()),
        current,
        now(),
        max_age,
        reuse_errors,
    ) {
        return result.map_err(|message| UpdateError::Cached { message });
    }

    retry_check(current, path.as_deref(), timeout)
}

/// Decide what a cache entry means. `Some(Ok)` is a usable success,
/// `Some(Err)` is a cached failure that may be reused, and `None` means the
/// network should be asked again.
fn cached_choice(
    entry: Option<CacheEntry>,
    current: &str,
    now: u64,
    max_age: Duration,
    reuse_errors: bool,
) -> Option<Result<UpdateStatus, String>> {
    let entry = entry?;
    if entry.current != current || now.saturating_sub(entry.checked_at) > max_age.as_secs() {
        return None;
    }
    match (entry.status, entry.error) {
        (Some(status), _) => Some(Ok(status)),
        (None, Some(error)) if reuse_errors => Some(Err(error)),
        (None, None) if reuse_errors => Some(Err("cached update check is empty".into())),
        _ => None,
    }
}

fn retry_check(
    current: &str,
    path: Option<&Path>,
    timeout: Duration,
) -> Result<UpdateStatus, UpdateError> {
    match check_with(current, timeout) {
        Ok(status) => {
            write_cache(
                path,
                &CacheEntry {
                    current: current.to_string(),
                    checked_at: now(),
                    status: Some(status.clone()),
                    error: None,
                },
            );
            Ok(status)
        }
        Err(error) => {
            let message = error.to_string();
            write_cache(
                path,
                &CacheEntry {
                    current: current.to_string(),
                    checked_at: now(),
                    status: None,
                    error: Some(message.clone()),
                },
            );
            Err(error)
        }
    }
}

/// One-line suggestion for `--version` and the end of an interactive command.
/// Returns `None` when the cached check is stale, fails, or finds no update.
pub fn update_notice(current: &str) -> Option<String> {
    let status = check_cached_with(current, CACHE_TTL, NOTICE_TIMEOUT).ok()?;
    if !status.available {
        return None;
    }
    Some(format!(
        "BAKA {} is available (you have {}). Run `BAKA update` to install it.",
        status.latest, status.current
    ))
}

fn cache_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("BAKA_UPDATE_CACHE") {
        return Some(PathBuf::from(path));
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    Some(base.join("BAKA").join("update-check.json"))
}

fn read_cache(path: Option<&Path>) -> Option<CacheEntry> {
    let bytes = std::fs::read(path?).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_cache(path: Option<&Path>, entry: &CacheEntry) {
    let Some(path) = path else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_vec(entry) {
        let _ = std::fs::write(path, text);
    }
}

fn download(client: &Client, url: &str, limit: u64) -> Result<Vec<u8>, UpdateError> {
    let response = client.get(url).send()?;
    read_limited(response, limit, url)
}

/// Parse a `.sha256` file. The first 64 hexadecimal characters are the digest;
/// the rest is the file name, which is not needed.
pub fn parse_checksum(text: &str) -> Option<String> {
    let text = text.trim_start_matches('\u{feff}');
    let token = text.split_whitespace().next()?;
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(token.to_ascii_lowercase())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Extract the single `BAKA.exe` member from a release archive.
///
/// The archive is untrusted input: only a member whose final path component is
/// exactly `BAKA.exe` is considered, the decompressed size is bounded, and the
/// result must start with the DOS executable signature. A missing, duplicated
/// or non-executable member is refused.
pub fn extract_executable(archive_bytes: &[u8]) -> Result<Vec<u8>, UpdateError> {
    let cursor = std::io::Cursor::new(archive_bytes);
    let mut archive = zip::ZipArchive::new(cursor).map_err(|e| UpdateError::Archive {
        message: e.to_string(),
    })?;

    let mut found: Option<usize> = None;
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|e| UpdateError::Archive {
            message: e.to_string(),
        })?;
        let Some(path) = entry.enclosed_name() else {
            continue;
        };
        if path.file_name().and_then(|name| name.to_str()) != Some("BAKA.exe") {
            continue;
        }
        if entry.is_dir() {
            continue;
        }
        if found.is_some() {
            return Err(UpdateError::Archive {
                message: "archive contains more than one BAKA.exe".into(),
            });
        }
        if entry.size() > MAX_EXE_BYTES {
            return Err(UpdateError::Archive {
                message: format!(
                    "BAKA.exe is {} bytes, limit is {MAX_EXE_BYTES}",
                    entry.size()
                ),
            });
        }
        found = Some(index);
    }

    let index = found.ok_or_else(|| UpdateError::Archive {
        message: "archive does not contain BAKA.exe".into(),
    })?;
    let entry = archive.by_index(index).map_err(|e| UpdateError::Archive {
        message: e.to_string(),
    })?;
    let mut executable = Vec::with_capacity(entry.size() as usize);
    entry
        .take(MAX_EXE_BYTES + 1)
        .read_to_end(&mut executable)
        .map_err(|e| UpdateError::Archive {
            message: e.to_string(),
        })?;
    if executable.len() as u64 > MAX_EXE_BYTES {
        return Err(UpdateError::Archive {
            message: "decompressed executable exceeds the size limit".into(),
        });
    }
    if !executable.starts_with(b"MZ") {
        return Err(UpdateError::Archive {
            message: "BAKA.exe is not a Windows executable".into(),
        });
    }
    Ok(executable)
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Download, verify and install the release described by `status`.
///
/// The new image is written next to the running executable, the running image
/// is renamed to `BAKA.exe.old`, and the verified image is moved into place.
/// Any failure before the switch leaves the original executable untouched; a
/// failure during the switch restores the original name.
pub fn install(status: &UpdateStatus) -> Result<String, UpdateError> {
    if !status.available {
        return Err(UpdateError::NotAvailable);
    }
    let release = status.release.as_ref().ok_or(UpdateError::NotAvailable)?;
    let checksum_url = release
        .checksum_url
        .as_deref()
        .ok_or_else(|| UpdateError::Protocol {
            message: format!(
                "release {} has no {}.sha256 asset",
                release.tag, release.asset_name
            ),
        })?;
    if !is_release_asset(&release.asset_url) || !release.asset_url.ends_with(".zip") {
        return Err(UpdateError::Protocol {
            message: format!("archive URL '{}' is not a release asset", release.asset_url),
        });
    }
    if !is_release_asset(checksum_url) || !checksum_url.ends_with(".sha256") {
        return Err(UpdateError::Protocol {
            message: format!("checksum URL '{checksum_url}' is not a release asset"),
        });
    }

    let client = download_client(Duration::from_secs(300))?;
    // Fetch and parse the small checksum file first, so a missing or malformed
    // checksum never costs a full archive download.
    let checksum_text = download(&client, checksum_url, MAX_CHECKSUM_BYTES)?;
    let checksum_text = String::from_utf8(checksum_text).map_err(|e| UpdateError::Protocol {
        message: format!("checksum file is not UTF-8: {e}"),
    })?;
    let expected = parse_checksum(&checksum_text).ok_or_else(|| UpdateError::Protocol {
        message: "checksum file does not start with a SHA-256 digest".into(),
    })?;

    let archive = download(&client, &release.asset_url, MAX_ARCHIVE_BYTES)?;
    if release.asset_size != 0 && archive.len() as u64 != release.asset_size {
        return Err(UpdateError::Protocol {
            message: format!(
                "download is {} bytes, the release publishes {}",
                archive.len(),
                release.asset_size
            ),
        });
    }
    let actual = sha256_hex(&archive);
    if actual != expected {
        return Err(UpdateError::Checksum { expected, actual });
    }

    let executable = extract_executable(&archive)?;
    replace_running_executable(&executable)?;
    Ok(release.version.clone())
}

/// Replace the running executable with `bytes`, keeping the previous image as
/// `BAKA.exe.old` until the next start can remove it.
pub fn replace_running_executable(bytes: &[u8]) -> Result<(), UpdateError> {
    let current = std::env::current_exe()?;
    replace_executable_at(&current, bytes)
}

fn replace_executable_at(current: &Path, bytes: &[u8]) -> Result<(), UpdateError> {
    let new_path = sidecar(current, ".new");
    let old_path = sidecar(current, ".old");

    std::fs::write(&new_path, bytes)?;
    let _ = std::fs::remove_file(&old_path);
    std::fs::rename(current, &old_path).map_err(|e| UpdateError::Io {
        message: format!(
            "could not move {} aside: {e}; install BAKA into a writable directory",
            current.display()
        ),
    })?;

    // Virus scanners and the file indexer can briefly hold a freshly written
    // image, so retry the switch before giving up and restoring the old name.
    if let Err(e) = rename_retry(&new_path, current) {
        let restored = rename_retry(&old_path, current).is_ok() || copy_retry(&old_path, current);
        let _ = std::fs::remove_file(&new_path);
        if restored {
            return Err(UpdateError::Io {
                message: format!("could not place the new BAKA.exe: {e}"),
            });
        }
        return Err(UpdateError::Io {
            message: format!(
                "could not place the new BAKA.exe: {e}; the previous image is at {} - rename it back to {}",
                old_path.display(),
                current.display()
            ),
        });
    }
    Ok(())
}

fn rename_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last = None;
    for attempt in 0..8 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(100 * (attempt + 1)));
            }
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

fn copy_retry(from: &Path, to: &Path) -> bool {
    for attempt in 0..8 {
        if std::fs::copy(from, to).is_ok() {
            let _ = std::fs::remove_file(from);
            return true;
        }
        std::thread::sleep(Duration::from_millis(100 * (attempt + 1)));
    }
    false
}

/// Remove the previous image left behind by an update. Safe to call at every
/// start: the file may still be mapped by the previous process, in which case
/// the removal is simply retried on the next start.
pub fn cleanup_old_executable() {
    if let Ok(current) = std::env::current_exe() {
        let _ = std::fs::remove_file(sidecar(&current, ".old"));
    }
}

/// Arguments that reopen the same front end after an update.
pub fn restart_arguments() -> Vec<String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        // A double-clicked GUI starts without arguments; an explicit `ui`
        // keeps the restart out of the file-shortcut path.
        args.push("ui".to_string());
    }
    args
}

/// Spawn the updated executable with the given arguments.
///
/// The child waits for this process to exit before it runs. That matters for
/// the headless server, whose replacement has to bind the same port: spawning
/// it early and exiting late would otherwise make the new server fail with
/// "address already in use".
pub fn restart(args: &[String]) -> Result<(), UpdateError> {
    let current = std::env::current_exe()?;
    Command::new(&current)
        .args(args)
        .env("BAKA_RELAUNCH_WAIT_PID", std::process::id().to_string())
        .spawn()
        .map(|_| ())
        .map_err(|e| UpdateError::Io {
            message: format!("could not restart {}: {e}", current.display()),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn mz_image(len: usize) -> Vec<u8> {
        let mut image = vec![0u8; len.max(2)];
        image[0] = b'M';
        image[1] = b'Z';
        image
    }

    fn archive_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, bytes) in entries {
                writer.start_file(*name, options).expect("start entry");
                writer.write_all(bytes).expect("write entry");
            }
            writer.finish().expect("finish archive");
        }
        cursor.into_inner()
    }

    #[test]
    fn version_ordering_ignores_prefix_and_suffix() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.4"), Some((0, 4, 0)));
        assert_eq!(parse_version("0.4.0-dev"), Some((0, 4, 0)));
        assert_eq!(parse_version("garbage"), None);
        assert!(!is_newer("0.4.0-dev", "0.4.0"));
        assert!(is_newer("0.4.0-dev", "0.4.1"));
        assert!(is_newer("0.4.0", "v0.5.0"));
        assert!(!is_newer("0.5.0", "0.4.9"));
        assert!(!is_newer("unparsable", "9.9.9"));
        assert!(!is_newer("0.4.0", "garbage"));
    }

    #[test]
    fn checksum_parser_reads_the_digest_only() {
        let digest = "a".repeat(64);
        assert_eq!(
            parse_checksum(&format!("{digest}  BAKA-v1-win64.zip\n")),
            Some(digest.clone())
        );
        assert_eq!(
            parse_checksum(&format!(
                "\u{feff}{} BAKA-v1-win64.zip",
                digest.to_uppercase()
            )),
            Some(digest.clone())
        );
        assert_eq!(parse_checksum("not-a-digest  file.zip"), None);
        assert_eq!(parse_checksum(""), None);
    }

    #[test]
    fn cache_choice_reuses_success_and_refreshes_failures_on_demand() {
        let status = UpdateStatus {
            current: "0.4.0".into(),
            latest: "0.5.0".into(),
            available: true,
            release: None,
        };
        let entry = |status: Option<UpdateStatus>, error: Option<&str>, age: u64, current: &str| {
            CacheEntry {
                current: current.to_string(),
                checked_at: 10_000 - age,
                status,
                error: error.map(str::to_string),
            }
        };
        let max_age = Duration::from_secs(3_600);

        let cached = cached_choice(
            Some(entry(Some(status.clone()), None, 60, "0.4.0")),
            "0.4.0",
            10_000,
            max_age,
            true,
        )
        .expect("cached success");
        assert!(matches!(cached, Ok(ref value) if value.latest == "0.5.0"));

        // A cached failure is reused for the fast notice path but discarded
        // when an explicit version command asks again.
        let failed = entry(None, Some("offline"), 60, "0.4.0");
        assert!(matches!(
            cached_choice(Some(failed.clone()), "0.4.0", 10_000, max_age, true),
            Some(Err(_))
        ));
        assert!(cached_choice(Some(failed), "0.4.0", 10_000, max_age, false).is_none());

        // Wrong version, stale entries and empty entries all force a retry.
        assert!(cached_choice(
            Some(entry(Some(status.clone()), None, 60, "0.3.0")),
            "0.4.0",
            10_000,
            max_age,
            true
        )
        .is_none());
        assert!(cached_choice(
            Some(entry(Some(status), None, 7_200, "0.4.0")),
            "0.4.0",
            10_000,
            max_age,
            true
        )
        .is_none());
        assert!(cached_choice(None, "0.4.0", 10_000, max_age, true).is_none());
        assert!(matches!(
            cached_choice(
                Some(entry(None, None, 10, "0.4.0")),
                "0.4.0",
                10_000,
                max_age,
                true
            ),
            Some(Err(_))
        ));
    }

    #[test]
    fn release_metadata_selects_the_windows_archive_and_checksum() {
        let json = r#"{
            "tag_name": "v0.5.0",
            "name": "BAKA 0.5.0",
            "body": "notes",
            "html_url": "https://example.invalid/release",
            "published_at": "2026-01-01T00:00:00Z",
            "assets": [
                {"name": "BAKA-v0.5.0-win64.zip", "browser_download_url": "https://github.com/TheNinoDev/Baka/releases/download/v0.5.0/BAKA-v0.5.0-win64.zip", "size": 42},
                {"name": "BAKA-v0.5.0-win64.zip.sha256", "browser_download_url": "https://github.com/TheNinoDev/Baka/releases/download/v0.5.0/BAKA-v0.5.0-win64.zip.sha256", "size": 100},
                {"name": "BAKA-v0.5.0-linux.tar.gz", "browser_download_url": "https://github.com/TheNinoDev/Baka/releases/download/v0.5.0/BAKA-v0.5.0-linux.tar.gz", "size": 1}
            ]
        }"#;
        let api: ApiRelease = serde_json::from_str(json).expect("release json");
        let status = finish_status("0.4.0", select_release(api).expect("release")).expect("status");
        assert!(status.available);
        let release = status.release.expect("release details");
        assert_eq!(release.version, "0.5.0");
        assert_eq!(release.asset_name, "BAKA-v0.5.0-win64.zip");
        assert_eq!(
            release.checksum_url.as_deref(),
            Some("https://github.com/TheNinoDev/Baka/releases/download/v0.5.0/BAKA-v0.5.0-win64.zip.sha256")
        );
    }

    #[test]
    fn release_metadata_refuses_the_dev_archive_and_foreign_hosts() {
        // The developer archive must never be selected even when it is listed
        // first and shares the `-win64.zip` suffix.
        let dev_only = r#"{
            "tag_name": "v0.5.0",
            "assets": [
                {"name": "BAKA-v0.5.0-dev-win64.zip", "browser_download_url": "https://github.com/TheNinoDev/Baka/releases/download/v0.5.0/BAKA-v0.5.0-dev-win64.zip", "size": 1}
            ]
        }"#;
        let api: ApiRelease = serde_json::from_str(dev_only).expect("release json");
        let release = select_release(api).expect("release");
        assert_eq!(release.release.expect("details").asset_name, "");
        let api: ApiRelease = serde_json::from_str(dev_only).expect("release json");
        assert!(matches!(
            finish_status("0.4.0", select_release(api).expect("release")),
            Err(UpdateError::Protocol { .. })
        ));

        // A matching file name on another host is refused outright.
        let foreign = r#"{
            "tag_name": "v0.5.0",
            "assets": [
                {"name": "BAKA-v0.5.0-win64.zip", "browser_download_url": "https://example.invalid/BAKA-v0.5.0-win64.zip", "size": 1}
            ]
        }"#;
        let api: ApiRelease = serde_json::from_str(foreign).expect("release json");
        assert!(matches!(
            select_release(api),
            Err(UpdateError::Protocol { .. })
        ));
    }

    #[test]
    fn an_up_to_date_release_reports_no_update() {
        let json = r#"{"tag_name":"v0.4.0","assets":[]}"#;
        let api: ApiRelease = serde_json::from_str(json).expect("release json");
        let status =
            finish_status("0.4.0-dev", select_release(api).expect("release")).expect("status");
        assert!(!status.available);
        assert!(status.release.is_none());
    }

    #[test]
    fn extraction_accepts_the_single_executable_member() {
        let image = mz_image(4096);
        let archive = archive_with(&[
            ("README.md", b"docs"),
            ("BAKA.exe", image.as_slice()),
            ("CHANGELOG.md", b"notes"),
        ]);
        let extracted = extract_executable(&archive).expect("extract");
        assert_eq!(extracted, image);
    }

    #[test]
    fn extraction_accepts_a_nested_executable_member() {
        let image = mz_image(64);
        let archive = archive_with(&[("BAKA-v1-win64/BAKA.exe", image.as_slice())]);
        assert_eq!(extract_executable(&archive).expect("extract"), image);
    }

    #[test]
    fn extraction_refuses_missing_duplicate_and_non_executable_members() {
        let missing = archive_with(&[("README.md", b"docs")]);
        assert!(matches!(
            extract_executable(&missing),
            Err(UpdateError::Archive { .. })
        ));

        let duplicate = archive_with(&[
            ("one/BAKA.exe", mz_image(16).as_slice()),
            ("two/BAKA.exe", mz_image(16).as_slice()),
        ]);
        assert!(matches!(
            extract_executable(&duplicate),
            Err(UpdateError::Archive { .. })
        ));

        let plain = archive_with(&[("BAKA.exe", b"not an executable")]);
        assert!(matches!(
            extract_executable(&plain),
            Err(UpdateError::Archive { .. })
        ));
    }

    #[test]
    fn replacement_keeps_the_previous_image_as_old() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "baka-update-switch-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let exe = dir.join("BAKA.exe");
        std::fs::write(&exe, b"old image").expect("old image");

        let new = mz_image(64);
        replace_executable_at(&exe, &new).expect("replace");
        assert_eq!(std::fs::read(&exe).expect("new image"), new);
        assert_eq!(
            std::fs::read(sidecar(&exe, ".old")).expect("old image kept"),
            b"old image"
        );
        assert!(!sidecar(&exe, ".new").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_archive_is_refused() {
        assert!(matches!(
            extract_executable(b"not a zip"),
            Err(UpdateError::Archive { .. })
        ));
    }
}
