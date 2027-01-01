#![cfg_attr(
    not(any(windows, target_os = "linux", target_os = "macos")),
    allow(dead_code)
)]

use std::cmp::Ordering;
use std::fs;
use std::io::{Seek as _, SeekFrom, Write as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::Duration;

use futures_util::AsyncReadExt as _;
use gpui_kit::http_client::{HttpRequestExt, RedirectPolicy, Request, StatusCode, anyhow};
use gpui_kit::{App, Task};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::release_signature;
use crate::repository::{REPOSITORY, REPOSITORY_ID, repository_url};
use crate::updater::UpdatePaths;

pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// Asked for by number: the old name stops leading to the moved repository as soon as another one
/// takes it, for example a fork.
fn releases_url() -> String {
    format!("https://api.github.com/repositories/{REPOSITORY_ID}/releases?per_page=30")
}

/// The release asset this platform installs, and the magic bytes it must start with.
#[cfg(test)]
fn asset_suffix_for(os: &str, arch: &str) -> &'static str {
    match (os, arch) {
        ("windows", "aarch64") => "-windows-arm64.exe",
        ("windows", _) => "-windows-amd64.exe",
        ("linux", "aarch64") => "-linux-arm64",
        ("linux", _) => "-linux-amd64",
        ("macos", "aarch64") => "-macos-arm64.zip",
        _ => "-unsupported",
    }
}

#[cfg(all(windows, target_arch = "aarch64"))]
const ASSET_SUFFIX: &str = "-windows-arm64.exe";
#[cfg(all(windows, not(target_arch = "aarch64")))]
const ASSET_SUFFIX: &str = "-windows-amd64.exe";
#[cfg(windows)]
const EXECUTABLE_MAGIC: &[u8] = b"MZ";
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const ASSET_SUFFIX: &str = "-linux-arm64";
#[cfg(all(target_os = "linux", not(target_arch = "aarch64")))]
const ASSET_SUFFIX: &str = "-linux-amd64";
#[cfg(target_os = "linux")]
const EXECUTABLE_MAGIC: &[u8] = b"\x7fELF";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const ASSET_SUFFIX: &str = "-macos-arm64.zip";
#[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
const ASSET_SUFFIX: &str = "-unsupported";
#[cfg(target_os = "macos")]
const EXECUTABLE_MAGIC: &[u8] = b"PK\x03\x04";
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
const ASSET_SUFFIX: &str = "-unsupported";
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
const EXECUTABLE_MAGIC: &[u8] = b"\0unsupported";
const PARTIAL_SUFFIX: &str = ".partial";
const DOWNLOAD_CHUNK: usize = 64 * 1024;
const DOWNLOAD_ATTEMPTS: usize = 3;
const SHA256_PREFIX: &str = "sha256:";

#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
    /// GitHub release notes markdown, used to show a changelog before installing.
    pub body: Option<String>,
}

impl Release {
    fn notes(&self) -> Option<String> {
        self.body.clone().filter(|notes| !notes.trim().is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
    pub size: u64,
    pub digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReleaseVersion {
    core: [u64; 3],
    pre_release: Vec<String>,
}

fn parse_version(tag: &str) -> Option<ReleaseVersion> {
    let text = tag.trim().strip_prefix('v')?;
    let (core_text, pre_text) = match text.split_once('-') {
        Some((core_text, pre_text)) => (core_text, Some(pre_text)),
        None => (text, None),
    };
    let mut parts = core_text.split('.').map(|part| part.parse::<u64>().ok());
    let core = [parts.next()??, parts.next()??, parts.next()??];
    if parts.next().is_some() {
        return None;
    }
    let pre_release = pre_text
        .map(|pre_text| pre_text.split('.').map(str::to_owned).collect())
        .unwrap_or_default();
    Some(ReleaseVersion { core, pre_release })
}

fn compare_identifiers(left: &str, right: &str) -> Ordering {
    match (left.parse::<u64>(), right.parse::<u64>()) {
        (Ok(left), Ok(right)) => left.cmp(&right),
        (Ok(_), Err(_)) => Ordering::Less,
        (Err(_), Ok(_)) => Ordering::Greater,
        (Err(_), Err(_)) => left.cmp(right),
    }
}

impl Ord for ReleaseVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.core.cmp(&other.core).then_with(|| {
            match (self.pre_release.is_empty(), other.pre_release.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Greater,
                (false, true) => Ordering::Less,
                (false, false) => self
                    .pre_release
                    .iter()
                    .zip(&other.pre_release)
                    .map(|(left, right)| compare_identifiers(left, right))
                    .find(|ordering| ordering.is_ne())
                    .unwrap_or_else(|| self.pre_release.len().cmp(&other.pre_release.len())),
            }
        })
    }
}

impl PartialOrd for ReleaseVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Whether release `tag` is newer than `running_tag`.
pub fn is_newer(tag: &str, running_tag: &str) -> bool {
    matches!(
        (parse_version(tag), parse_version(running_tag)),
        (Some(tag), Some(running)) if tag > running
    )
}

/// Whether `tag` carries a SemVer pre-release suffix such as `-nightly.*` or `-rc.*`.
pub fn is_prerelease_tag(tag: &str) -> bool {
    parse_version(tag).is_some_and(|version| !version.pre_release.is_empty())
}

/// The GitHub page for one tag. Installs that must not replace themselves open this.
pub fn release_page_url(tag: &str) -> String {
    repository_url(&format!("releases/tag/{tag}"))
}

/// A newer tag, even when this platform has no installable asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaggedRelease {
    pub tag: String,
    /// GitHub marks the release a pre-release, or its tag says so.
    pub prerelease: bool,
    /// Release notes from GitHub.
    pub notes: Option<String>,
}

/// The newest release newer than `running_tag`, ignoring whether an asset exists.
/// Pre-releases are included only when `include_prereleases` is true; older versions are never
/// offered (no downgrade).
pub fn newest_release<'a>(
    running_tag: &str,
    include_prereleases: bool,
    releases: &'a [Release],
) -> Option<&'a Release> {
    let running = parse_version(running_tag)?;
    releases
        .iter()
        .filter(|release| !release.draft && (include_prereleases || !release.prerelease))
        .filter_map(|release| {
            let version = parse_version(&release.tag_name)
                .filter(|version| include_prereleases || version.pre_release.is_empty())
                .filter(|version| *version > running)?;
            Some((version, release))
        })
        .max_by(|left, right| left.0.cmp(&right.0))
        .map(|(_, release)| release)
}

/// The newest installable release newer than `running_tag`. Pre-releases are included only when
/// `include_prereleases` is true; older versions are never offered (no downgrade).
pub fn newest_update<'a>(
    running_tag: &str,
    include_prereleases: bool,
    releases: &'a [Release],
) -> Option<(&'a Release, &'a ReleaseAsset)> {
    let running = parse_version(running_tag)?;
    releases
        .iter()
        .filter(|release| !release.draft && (include_prereleases || !release.prerelease))
        .filter_map(|release| {
            let version = parse_version(&release.tag_name)
                .filter(|version| include_prereleases || version.pre_release.is_empty())
                .filter(|version| *version > running)?;
            let asset = release
                .assets
                .iter()
                .find(|asset| asset.name.ends_with(ASSET_SUFFIX))?;
            Some((version, release, asset))
        })
        .max_by(|left, right| left.0.cmp(&right.0))
        .map(|(_, release, asset)| (release, asset))
}

pub fn verify_download(asset: &ReleaseAsset, bytes: &[u8]) -> Result<(), String> {
    if bytes.len() as u64 != asset.size {
        return Err(format!("size {} instead of {}", bytes.len(), asset.size));
    }
    if !bytes.starts_with(EXECUTABLE_MAGIC) {
        return Err("not an executable for this platform".to_owned());
    }
    let Some(expected) = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix(SHA256_PREFIX))
    else {
        return Err("release asset has no sha256 digest".to_owned());
    };
    let actual: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if !actual.eq_ignore_ascii_case(expected) {
        return Err("sha256 mismatch".to_owned());
    }
    Ok(())
}

fn partial_path(path: &std::path::Path) -> std::path::PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(PARTIAL_SUFFIX);
    path.with_file_name(name)
}

fn already_staged(paths: &UpdatePaths, tag: &str) -> bool {
    already_staged_with_verifier(paths, tag, release_signature::verify_file)
}

fn already_staged_with_verifier(
    paths: &UpdatePaths,
    tag: &str,
    verify: impl FnOnce(&std::path::Path) -> Result<(), String>,
) -> bool {
    paths.update_exe.exists()
        && fs::read_to_string(&paths.version_file).is_ok_and(|staged| staged.trim() == tag)
        && verify(&paths.update_exe).is_ok()
}

fn signature_asset(release: &Release, asset: &ReleaseAsset, suffix: &str) -> Option<String> {
    let name = format!("{}{suffix}", asset.name);
    release
        .assets
        .iter()
        .find(|candidate| candidate.name == name)
        .map(|candidate| candidate.browser_download_url.clone())
}

async fn download_asset(
    client: &HttpClient,
    asset: &ReleaseAsset,
    partial: &Path,
    progress: &AtomicU64,
) -> Result<fs::File, String> {
    let mut file = fs::File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(partial)
        .map_err(|error| error.to_string())?;
    file.try_lock().map_err(|error| error.to_string())?;
    let mut offset = file
        .seek(SeekFrom::End(0))
        .map_err(|error| error.to_string())?;
    // Different releases share the same staging path. Discard the old prefix
    // before recording a new digest, even if the app exits between writes.
    let identity = partial.with_extension("partial.digest");
    let digest = asset
        .digest
        .as_deref()
        .ok_or("release asset has no sha256 digest")?;
    if fs::read_to_string(&identity).as_deref().ok() != Some(digest) {
        file.set_len(0).map_err(|error| error.to_string())?;
        offset = 0;
        fs::write(identity, digest).map_err(|error| error.to_string())?;
    }
    // A signature request may have failed after the last byte arrived.
    if offset == asset.size
        && verify_download(asset, &release_signature::map_binary(&file)?).is_ok()
    {
        progress.store(offset, AtomicOrdering::Relaxed);
        return Ok(file);
    }
    let mut chunk = vec![0; DOWNLOAD_CHUNK];
    let mut failure = String::new();
    for _ in 0..DOWNLOAD_ATTEMPTS {
        if offset >= asset.size {
            offset = 0;
        }
        progress.store(offset, AtomicOrdering::Relaxed);
        let mut request = Request::get(asset.browser_download_url.as_str())
            .follow_redirects(RedirectPolicy::FollowAll)
            .header("Accept-Encoding", "identity");
        if offset > 0 {
            request = request.header("Range", format!("bytes={offset}-"));
        }
        let request = request.body(().into()).map_err(|error| error.to_string())?;
        let mut response = match client.send(request).await {
            Ok(response) => response,
            Err(error) => {
                failure = format!("{error:#}");
                continue;
            }
        };
        match response.status() {
            StatusCode::OK => {
                // A server may ignore Range and return the whole asset.
                file.set_len(0).map_err(|error| error.to_string())?;
                file.rewind().map_err(|error| error.to_string())?;
                offset = 0;
                progress.store(0, AtomicOrdering::Relaxed);
            }
            StatusCode::PARTIAL_CONTENT if offset > 0 => {
                let expected = format!("bytes {offset}-{}/{}", asset.size - 1, asset.size);
                if !response
                    .headers()
                    .get("content-range")
                    .is_some_and(|range| range == expected.as_str())
                {
                    failure = format!("invalid Content-Range, expected {expected}");
                    offset = 0;
                    continue;
                }
            }
            StatusCode::RANGE_NOT_SATISFIABLE if offset > 0 => {
                offset = 0;
                failure = "server rejected download range".to_owned();
                continue;
            }
            status if status.is_server_error() => {
                failure = format!("status {status}");
                continue;
            }
            status => return Err(format!("status {status}")),
        }
        loop {
            match response.body_mut().read(&mut chunk).await {
                Ok(0) if offset == asset.size => return Ok(file),
                Ok(0) => {
                    failure = "unexpected EOF".to_owned();
                    break;
                }
                Ok(read) => {
                    if offset + read as u64 > asset.size {
                        return Err(format!("download exceeds {} bytes", asset.size));
                    }
                    file.write_all(&chunk[..read])
                        .map_err(|error| error.to_string())?;
                    offset += read as u64;
                    progress.store(offset, AtomicOrdering::Relaxed);
                }
                Err(error) => {
                    failure = format!("{:#}", anyhow!(error));
                    break;
                }
            }
        }
    }
    Err(format!(
        "{failure} ({offset}/{} bytes after {DOWNLOAD_ATTEMPTS} attempts)",
        asset.size
    ))
}

async fn download_verified(
    client: &HttpClient,
    update: &AvailableUpdate,
    paths: &UpdatePaths,
    progress: &AtomicU64,
) -> Result<bool, String> {
    if !release_signature::required() {
        return Err("this build has no release verification key; use the release page".to_owned());
    }
    let partial = partial_path(&paths.update_exe);
    fs::create_dir_all(partial.parent().ok_or("no update directory")?)
        .map_err(|error| error.to_string())?;
    let file = download_asset(client, &update.asset, &partial, progress).await?;
    let bytes = release_signature::map_binary(&file)?;
    verify_download(&update.asset, &bytes)?;
    let url = update
        .signature_url
        .as_deref()
        .ok_or_else(|| "release has no signature".to_owned())?;
    let signature = String::from_utf8(get(client, url).await?)
        .map_err(|_| "release signature is not text".to_owned())?;
    release_signature::verify(&bytes, &signature)?;
    let url = update
        .tag_signature_url
        .as_deref()
        .ok_or_else(|| "release has no version signature".to_owned())?;
    let tag_signature = String::from_utf8(get(client, url).await?)
        .map_err(|_| "release version signature is not text".to_owned())?;
    release_signature::verify_tag(&update.tag, &bytes, &tag_signature)?;
    drop(bytes);
    stage(paths, &update.tag, Some(&signature), update.prerelease)
}

const PRERELEASE_MARKER: &str = "prerelease";
const NIGHTLY_CHANNEL_FILE: &str = "nightly-channel";
static STAGING_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_staging() -> std::sync::MutexGuard<'static, ()> {
    STAGING_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

fn prerelease_marker(paths: &UpdatePaths) -> std::path::PathBuf {
    paths.version_file.with_file_name(PRERELEASE_MARKER)
}

fn nightly_channel_file(paths: &UpdatePaths) -> std::path::PathBuf {
    paths.version_file.with_file_name(NIGHTLY_CHANNEL_FILE)
}

fn read_nightly_preference_unlocked(paths: &UpdatePaths) -> Option<bool> {
    let contents = fs::read_to_string(nightly_channel_file(paths)).ok()?;
    match contents.trim() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

/// Shared nightly-channel preference stored beside the staging folder so all
/// accounts running the same executable agree on which updates to keep.
pub fn read_nightly_preference(paths: &UpdatePaths) -> Option<bool> {
    let _guard = lock_staging();
    read_nightly_preference_unlocked(paths)
}

/// Persists the shared nightly-channel preference beside the staging folder.
pub fn write_nightly_preference(paths: &UpdatePaths, enabled: bool) {
    let _guard = lock_staging();
    let path = nightly_channel_file(paths);
    if let Some(directory) = path.parent() {
        let _ = fs::create_dir_all(directory);
    }
    let _ = fs::write(path, if enabled { "1" } else { "0" });
}

fn staged_is_prerelease_unlocked(paths: &UpdatePaths) -> bool {
    prerelease_marker(paths).exists()
        || fs::read_to_string(&paths.version_file).is_ok_and(|tag| is_prerelease_tag(tag.trim()))
}

fn remove_staged_unlocked(paths: &UpdatePaths) {
    let _ = fs::remove_file(&paths.version_file);
    let _ = fs::remove_file(&paths.update_exe);
    let _ = fs::remove_file(release_signature::signature_path(&paths.update_exe));
    let _ = fs::remove_file(prerelease_marker(paths));
}

/// Whether the staged update is a pre-release: staging noted that GitHub marks the release a
/// pre-release, or its tag carries a pre-release suffix.
pub fn staged_is_prerelease(paths: &UpdatePaths) -> bool {
    let _guard = lock_staging();
    staged_is_prerelease_unlocked(paths)
}

/// Deletes the staged update, its signature and its pre-release note.
pub fn remove_staged(paths: &UpdatePaths) {
    let _guard = lock_staging();
    remove_staged_unlocked(paths);
}

/// Opting out of nightlies discards a staged pre-release, whatever its tag looks like.
/// Returns whether something was discarded.
pub fn discard_unallowed_staged(paths: &UpdatePaths, include_prereleases: bool) -> bool {
    let _guard = lock_staging();
    if include_prereleases || !staged_is_prerelease_unlocked(paths) {
        return false;
    }
    remove_staged_unlocked(paths);
    true
}

fn staged_version_allowed(staged_tag: &str, running_tag: &str) -> bool {
    let trimmed = staged_tag.trim();
    if parse_version(trimmed).is_some() {
        is_newer(trimmed, running_tag)
    } else {
        // Non-semver stamps (e.g. local Windows deploy script stamps) are validated by signature.
        true
    }
}

/// Installs the staged update when its channel and version are allowed, and starts it.
/// Returns `Ok(false)` when this copy may not update, `may_restart` says no, or the staged update is
/// missing, not allowed (then it is deleted) or was replaced meanwhile.
pub fn install_allowed_staged(
    paths: &UpdatePaths,
    running_tag: Option<&str>,
    include_prereleases: bool,
    open_link: Option<&str>,
    may_restart: impl FnOnce() -> bool,
) -> Result<bool, String> {
    if crate::updater::swap_forbidden() {
        return Ok(false);
    }
    install_staged(
        paths,
        running_tag,
        include_prereleases,
        open_link,
        may_restart,
    )
}

fn install_staged(
    paths: &UpdatePaths,
    running_tag: Option<&str>,
    include_prereleases: bool,
    open_link: Option<&str>,
    may_restart: impl FnOnce() -> bool,
) -> Result<bool, String> {
    let allowed_tag = || allowed_staged_tag_unlocked(paths, running_tag, include_prereleases);
    let checked = {
        let _guard = lock_staging();
        allowed_tag()
    };
    let Some(checked) = checked else {
        return Ok(false);
    };
    // The lock is free while `may_restart` waits for the UI thread, which takes it too. From the
    // second look on it is held, so no other update is staged in the middle of the swap.
    crate::updater::install_and_relaunch(paths, open_link, || {
        if !may_restart() {
            return None;
        }
        let guard = lock_staging();
        (allowed_tag().as_ref() == Some(&checked)).then_some(guard)
    })
}

/// The tag of the staged update. One this copy must not install is deleted.
fn allowed_staged_tag_unlocked(
    paths: &UpdatePaths,
    running_tag: Option<&str>,
    include_prereleases: bool,
) -> Option<String> {
    let effective_prereleases =
        read_nightly_preference_unlocked(paths).unwrap_or(include_prereleases);
    if !effective_prereleases && staged_is_prerelease_unlocked(paths) {
        remove_staged_unlocked(paths);
        return None;
    }
    if !paths.update_exe.exists() || !paths.version_file.exists() {
        return None;
    }
    let staged_tag = fs::read_to_string(&paths.version_file).unwrap_or_default();
    if running_tag.is_some_and(|running| !staged_version_allowed(&staged_tag, running)) {
        remove_staged_unlocked(paths);
        return None;
    }
    Some(staged_tag)
}

/// A newer release a previous run downloaded but did not install. A staged update that is not
/// newer, or from a channel the user left, is deleted.
pub fn staged_update(
    paths: &UpdatePaths,
    running_tag: &str,
    include_prereleases: bool,
) -> Option<String> {
    let _guard = lock_staging();
    let tag = fs::read_to_string(&paths.version_file).ok()?;
    let tag = tag.trim();
    if (include_prereleases || !staged_is_prerelease_unlocked(paths)) && is_newer(tag, running_tag)
    {
        return Some(tag.to_owned());
    }
    remove_staged_unlocked(paths);
    None
}

fn stage(
    paths: &UpdatePaths,
    tag: &str,
    signature: Option<&str>,
    prerelease: bool,
) -> Result<bool, String> {
    let _guard = lock_staging();
    if (prerelease || is_prerelease_tag(tag.trim()))
        && read_nightly_preference_unlocked(paths) == Some(false)
    {
        // Do not clobber a previously staged stable update with an opted-out pre-release.
        let partial = partial_path(&paths.update_exe);
        let _ = fs::remove_file(partial.with_extension("partial.digest"));
        let _ = fs::remove_file(partial);
        return Ok(false);
    }
    let directory = paths
        .update_exe
        .parent()
        .ok_or_else(|| "no update directory".to_owned())?;
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let _ = fs::remove_file(&paths.version_file);
    let _ = fs::remove_file(prerelease_marker(paths));
    let partial = partial_path(&paths.update_exe);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&partial, fs::Permissions::from_mode(0o755))
            .map_err(|error| error.to_string())?;
    }
    let signature_file = release_signature::signature_path(&paths.update_exe);
    let _ = fs::remove_file(&signature_file);
    fs::rename(&partial, &paths.update_exe).map_err(|error| error.to_string())?;
    let _ = fs::remove_file(partial.with_extension("partial.digest"));
    if let Some(signature) = signature {
        fs::write(&signature_file, signature).map_err(|error| error.to_string())?;
    }
    if prerelease {
        fs::write(prerelease_marker(paths), "").map_err(|error| error.to_string())?;
    }
    fs::write(&paths.version_file, tag).map_err(|error| error.to_string())?;
    Ok(true)
}

/// A newer release this platform can install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub tag: String,
    pub asset: ReleaseAsset,
    pub signature_url: Option<String>,
    /// Release notes from GitHub, shown in the update dialog before installing.
    pub notes: Option<String>,
    pub tag_signature_url: Option<String>,
    /// GitHub marks the release a pre-release, or its tag says so. Staging keeps this, so opting
    /// out of nightlies also discards a pre-release whose tag has no suffix.
    pub prerelease: bool,
}

impl AvailableUpdate {
    fn of(release: &Release, asset: &ReleaseAsset) -> Self {
        AvailableUpdate {
            tag: release.tag_name.clone(),
            asset: asset.clone(),
            signature_url: signature_asset(release, asset, release_signature::SIGNATURE_SUFFIX),
            notes: release.notes(),
            tag_signature_url: signature_asset(
                release,
                asset,
                release_signature::TAG_SIGNATURE_SUFFIX,
            ),
            prerelease: release.prerelease || is_prerelease_tag(&release.tag_name),
        }
    }
}

/// A release check or asset download failed. The caller decides which message to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateFetchError {
    Check(String),
    Download(String),
}

impl std::fmt::Display for UpdateFetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Check(error) | Self::Download(error) => f.write_str(error),
        }
    }
}

type HttpClient = std::sync::Arc<dyn gpui_kit::http_client::HttpClient>;

/// Only for the small release feed and detached signatures.
async fn get(client: &HttpClient, url: &str) -> Result<Vec<u8>, String> {
    let mut response = client
        .get(url, ().into(), true)
        .await
        .map_err(|error| format!("{error:#}"))?;
    if !response.status().is_success() {
        return Err(format!("status {}", response.status()));
    }
    let mut body = Vec::new();
    response
        .body_mut()
        .read_to_end(&mut body)
        .await
        .map_err(|error| format!("{:#}", anyhow!(error)))?;
    Ok(body)
}

/// The releases from GitHub's API, or from its website when the API refuses: it allows 60
/// requests per hour and IP address, which a company network uses up together. The website
/// gives no notes, and files only for the newest release this app may update to.
async fn releases(
    client: &HttpClient,
    running_tag: &str,
    include_prereleases: bool,
) -> Result<Vec<Release>, String> {
    let refused = match get(client, &releases_url()).await {
        Ok(body) => return serde_json::from_slice(&body).map_err(|error| error.to_string()),
        Err(error) if error.starts_with("status 4") => error,
        Err(error) => return Err(error),
    };
    let feed = get(client, &repository_url("releases.atom"))
        .await
        .map_err(|_| refused)?;
    let (repository, mut releases) = releases_in_feed(&String::from_utf8_lossy(&feed));
    let newest =
        newest_release(running_tag, include_prereleases, &releases).map(|r| r.tag_name.clone());
    if let Some(release) = releases
        .iter_mut()
        .find(|release| Some(&release.tag_name) == newest.as_ref())
    {
        release.assets = website_assets(client, &repository, &release.tag_name).await?;
    }
    Ok(releases)
}

/// The repository and its releases. The links name the current owner, also when the feed was asked
/// for under an old one.
fn releases_in_feed(feed: &str) -> (String, Vec<Release>) {
    let links: Vec<(&str, &str)> = feed
        .split("href=\"https://github.com/")
        .skip(1)
        .filter_map(|rest| rest.split('"').next()?.split_once("/releases/tag/"))
        .filter(|(_, tag)| parse_version(tag).is_some())
        .collect();
    let repository = links.first().map_or(REPOSITORY, |(name, _)| name);
    let releases = links
        .iter()
        .map(|(_, tag)| Release {
            tag_name: (*tag).to_owned(),
            draft: false,
            prerelease: is_prerelease_tag(tag),
            assets: Vec::new(),
            body: None,
        })
        .collect();
    (repository.to_owned(), releases)
}

async fn website_assets(
    client: &HttpClient,
    repository: &str,
    tag: &str,
) -> Result<Vec<ReleaseAsset>, String> {
    let address =
        |name: &str| format!("https://github.com/{repository}/releases/download/{tag}/{name}");
    let sums = get(client, &address("SHA256SUMS")).await?;
    let mut assets = Vec::new();
    for line in String::from_utf8_lossy(&sums).lines() {
        let Some((digest, name)) = line.split_once("  ") else {
            continue;
        };
        let size = if name.ends_with(ASSET_SUFFIX) {
            content_length(client, &address(name)).await?
        } else {
            0
        };
        assets.push(ReleaseAsset {
            name: name.to_owned(),
            browser_download_url: address(name),
            size,
            digest: Some(format!("{SHA256_PREFIX}{digest}")),
        });
    }
    Ok(assets)
}

async fn content_length(client: &HttpClient, url: &str) -> Result<u64, String> {
    let request = Request::head(url)
        .follow_redirects(RedirectPolicy::FollowAll)
        .header("Accept-Encoding", "identity")
        .body(().into())
        .map_err(|error| error.to_string())?;
    let response = client
        .send(request)
        .await
        .map_err(|error| format!("{error:#}"))?;
    if !response.status().is_success() {
        return Err(format!("status {}", response.status()));
    }
    response
        .headers()
        .get("content-length")
        .and_then(|length| length.to_str().ok()?.parse().ok())
        .ok_or_else(|| "release asset has no size".to_owned())
}

/// Looks for a newer tag, without requiring an asset and without downloading.
pub fn find_release(
    running_tag: &'static str,
    include_prereleases: bool,
    cx: &App,
) -> Task<Result<Option<TaggedRelease>, String>> {
    let client = cx.http_client();
    cx.background_executor().spawn(async move {
        let releases = releases(&client, running_tag, include_prereleases).await?;
        Ok(
            newest_release(running_tag, include_prereleases, &releases).map(|release| {
                TaggedRelease {
                    tag: release.tag_name.clone(),
                    notes: release.notes(),
                    prerelease: release.prerelease || is_prerelease_tag(&release.tag_name),
                }
            }),
        )
    })
}

/// Looks for a release newer than `running_tag`, without downloading it.
pub fn find_update(
    running_tag: &'static str,
    include_prereleases: bool,
    cx: &App,
) -> Task<Result<Option<AvailableUpdate>, String>> {
    let client = cx.http_client();
    cx.background_executor().spawn(async move {
        let releases = releases(&client, running_tag, include_prereleases).await?;
        Ok(newest_update(running_tag, include_prereleases, &releases)
            .map(|(release, asset)| AvailableUpdate::of(release, asset)))
    })
}

/// Downloads and verifies `update` into the update folder, counting bytes in `progress`.
pub fn download_update(
    update: AvailableUpdate,
    paths: UpdatePaths,
    progress: std::sync::Arc<AtomicU64>,
    cx: &App,
) -> Task<Result<(), String>> {
    let client = cx.http_client();
    cx.background_executor().spawn(async move {
        if already_staged(&paths, &update.tag) {
            progress.store(update.asset.size, AtomicOrdering::Relaxed);
            return Ok(());
        }
        download_verified(&client, &update, &paths, &progress)
            .await
            .map(|_| ())
    })
}

/// Downloads a newer GitHub release into the update folder; the regular update poll installs it.
pub fn fetch_update(
    running_tag: &'static str,
    include_prereleases: bool,
    paths: UpdatePaths,
    cx: &App,
) -> Task<Result<Option<String>, UpdateFetchError>> {
    let find = find_update(running_tag, include_prereleases, cx);
    let client = cx.http_client();
    cx.background_executor().spawn(async move {
        let Some(update) = find.await.map_err(UpdateFetchError::Check)? else {
            return Ok(None);
        };
        if already_staged(&paths, &update.tag) {
            return Ok(None);
        }
        let staged = download_verified(&client, &update, &paths, &AtomicU64::new(0))
            .await
            .map_err(UpdateFetchError::Download)?;
        Ok(staged.then_some(update.tag))
    })
}

#[cfg(test)]
mod tests {

    use super::*;
    use gpui_kit::http_client::{AsyncBody, FakeHttpClient, Response};

    fn interrupted_body() -> AsyncBody {
        use futures_util::TryStreamExt as _;
        let error = anyhow!("connection reset").context("error decoding response body");
        AsyncBody::from_reader(
            futures_util::stream::iter([Ok(b"abc".to_vec()), Err(std::io::Error::other(error))])
                .into_async_read(),
        )
    }

    fn test_asset() -> ReleaseAsset {
        let mut asset = release("v0.2.0", false).assets.remove(0);
        asset.size = 6;
        asset.digest = Some(format!("sha256:{:x}", Sha256::digest(b"abcdef")));
        asset
    }

    #[tokio::test]
    async fn stale_partials_and_invalid_ranges_restart_without_appending() {
        let asset = test_asset();
        for stale in [true, false] {
            // A process another test starts can hold the lock of the first file a moment longer.
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("teams.partial");
            fs::write(&path, b"xy").unwrap();
            fs::write(
                path.with_extension("partial.digest"),
                if stale {
                    "old"
                } else {
                    asset.digest.as_deref().unwrap()
                },
            )
            .unwrap();
            let client: HttpClient = FakeHttpClient::create(move |request| async move {
                if request.headers().contains_key("range") {
                    assert!(!stale);
                    return Ok(Response::builder()
                        .status(206)
                        .header("Content-Range", "bytes 1-5/6")
                        .body("bcdef".into())?);
                }
                Ok(Response::new("abcdef".into()))
            });
            download_asset(&client, &asset, &path, &AtomicU64::new(0))
                .await
                .unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"abcdef");
        }
    }

    #[tokio::test]
    async fn resumes_an_existing_partial_and_retries_short_eof() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("teams.partial");
        fs::write(&path, b"ab").unwrap();
        let asset = test_asset();
        fs::write(
            path.with_extension("partial.digest"),
            asset.digest.as_ref().unwrap(),
        )
        .unwrap();
        let client: HttpClient = FakeHttpClient::create(|request| async move {
            let (range, body) = match request.headers()["range"].to_str().unwrap() {
                "bytes=2-" => ("bytes 2-5/6", "c"),
                "bytes=3-" => ("bytes 3-5/6", "def"),
                other => panic!("unexpected range: {other}"),
            };
            Ok(Response::builder()
                .status(206)
                .header("Content-Range", range)
                .body(body.into())?)
        });
        let progress = AtomicU64::new(0);
        download_asset(&client, &asset, &path, &progress)
            .await
            .unwrap();
        assert_eq!(progress.load(AtomicOrdering::Relaxed), 6);
        assert_eq!(fs::read(path).unwrap(), b"abcdef");
    }

    #[tokio::test]
    async fn retries_a_body_error_from_disk_and_replaces_an_ignored_range() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("teams.partial");
        let partial = path.clone();
        let client: HttpClient = FakeHttpClient::create(move |request| {
            let body = if let Some(range) = request.headers().get("range") {
                assert_eq!(range, "bytes=3-");
                assert_eq!(fs::metadata(&partial).unwrap().len(), 3);
                "uvwxyz".into()
            } else {
                interrupted_body()
            };
            async move { Ok(Response::new(body)) }
        });
        download_asset(&client, &test_asset(), &path, &AtomicU64::new(0))
            .await
            .unwrap();
        assert_eq!(fs::read(path).unwrap(), b"uvwxyz");
    }

    #[test]
    fn the_feed_is_read_after_the_repository_moved() {
        let feed = r#"<link rel="self" href="https://github.com/new-owner/app/releases.atom"/>
            <link rel="alternate" href="https://github.com/new-owner/app/releases/tag/v9.1.0"/>
            <content>&lt;a href=&quot;https://github.com/new-owner/app/releases/tag/v9.9.9&quot;</content>"#;
        let (repository, releases) = releases_in_feed(feed);
        assert_eq!(repository, "new-owner/app");
        let tags: Vec<_> = releases.into_iter().map(|r| r.tag_name).collect();
        assert_eq!(tags, ["v9.1.0"]);
    }

    #[tokio::test]
    async fn a_refused_api_falls_back_to_the_website() {
        let name = format!("rusty-teams-9.1.0{ASSET_SUFFIX}");
        let served = name.clone();
        let client: HttpClient = FakeHttpClient::create(move |request| {
            let url = request.uri().to_string();
            let page = |tag: &str| {
                format!("<link href=\"https://github.com/new-owner/app/releases/tag/{tag}\"/>")
            };
            let answer = if url == releases_url() {
                Response::builder().status(403).body(AsyncBody::empty())
            } else if url == repository_url("releases.atom") {
                let feed = [page("v9.2.0-nightly.1"), page("v9.1.0"), page("v0.1.0")].concat();
                Response::builder().body(feed.into())
            } else if url.ends_with("/v9.1.0/SHA256SUMS") {
                Response::builder().body(format!("ab12  {served}\ncd34  {served}.sig\n").into())
            } else {
                assert_eq!(request.method().as_str(), "HEAD");
                assert_eq!(
                    url,
                    format!("https://github.com/new-owner/app/releases/download/v9.1.0/{served}")
                );
                Response::builder()
                    .header("Content-Length", "42")
                    .body(AsyncBody::empty())
            };
            async move { Ok(answer?) }
        });
        let releases = releases(&client, "v1.0.0", false).await.unwrap();
        let (release, asset) = newest_update("v1.0.0", false, &releases).unwrap();
        assert_eq!(release.tag_name, "v9.1.0");
        assert_eq!((asset.name.as_str(), asset.size), (name.as_str(), 42));
        assert_eq!(asset.digest.as_deref(), Some("sha256:ab12"));
        assert!(signature_asset(release, asset, ".sig").is_some());
        let nightly = newest_release("v1.0.0", true, &releases).unwrap();
        assert_eq!(nightly.tag_name, "v9.2.0-nightly.1");
    }

    #[tokio::test]
    async fn exhausted_retries_keep_the_partial_and_the_error_chain() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("teams.partial");
        let client: HttpClient =
            FakeHttpClient::create(|_| async { Ok(Response::new(interrupted_body())) });
        let error = download_asset(&client, &test_asset(), &path, &AtomicU64::new(0))
            .await
            .unwrap_err();
        assert!(
            error.contains("error decoding response body: connection reset"),
            "{error}"
        );
        assert!(error.contains("3/6 bytes after 3 attempts"));
        assert_eq!(fs::read(path).unwrap(), b"abc");
        assert_eq!(
            get(&client, &releases_url()).await.unwrap_err(),
            "error decoding response body: connection reset"
        );
    }

    #[test]
    fn a_question_before_the_swap_does_not_hold_the_staging_lock() {
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));
        write_partial(&paths);
        stage(&paths, "v0.4.0", None, false).unwrap();
        let installed = install_staged(&paths, Some("v0.3.0"), false, None, || {
            assert!(!discard_unallowed_staged(&paths, false));
            write_partial(&paths);
            stage(&paths, "v0.5.0", None, false).unwrap()
        });
        assert!(!installed.unwrap(), "another update was staged meanwhile");
        assert!(paths.update_exe.exists());
    }

    /// What a finished download leaves for `stage`.
    fn write_partial(paths: &UpdatePaths) {
        fs::create_dir_all(paths.update_exe.parent().unwrap()).unwrap();
        fs::write(partial_path(&paths.update_exe), EXECUTABLE_MAGIC).unwrap();
    }

    /// Published asset name drops the leading `v` (`rusty-teams-0.5.0-windows-amd64.exe`).
    fn asset_name(tag: &str) -> String {
        let version = tag.strip_prefix('v').unwrap_or(tag);
        format!("rusty-teams-{version}{ASSET_SUFFIX}")
    }

    fn release(tag: &str, prerelease: bool) -> Release {
        Release {
            tag_name: tag.to_owned(),
            draft: false,
            prerelease,
            body: None,
            assets: vec![ReleaseAsset {
                name: asset_name(tag),
                browser_download_url: format!("https://example.test/{tag}.exe"),
                size: EXECUTABLE_MAGIC.len() as u64,
                digest: None,
            }],
        }
    }

    #[test]
    fn arm_and_amd64_look_for_different_files() {
        for (os, arch, asset) in [
            ("windows", "aarch64", "rusty-teams-0.5.0-windows-arm64.exe"),
            ("windows", "x86_64", "rusty-teams-0.5.0-windows-amd64.exe"),
            ("linux", "aarch64", "rusty-teams-0.5.0-linux-arm64"),
            ("linux", "x86_64", "rusty-teams-0.5.0-linux-amd64"),
            ("macos", "aarch64", "rusty-teams-0.5.0-macos-arm64.zip"),
        ] {
            assert!(asset.ends_with(asset_suffix_for(os, arch)), "{asset}");
        }
    }

    #[test]
    fn the_installed_suffix_matches_this_target() {
        let os = if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "linux") {
            "linux"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else {
            "other"
        };
        let arch = if cfg!(target_arch = "aarch64") {
            "aarch64"
        } else {
            "x86_64"
        };
        assert_eq!(ASSET_SUFFIX, asset_suffix_for(os, arch));
    }

    #[test]
    fn versions_order_like_semver() {
        let version = |tag| parse_version(tag).unwrap();
        assert!(version("v0.1.0") > version("v0.1.0-rc.2"));
        assert!(version("v0.1.0-rc.10") > version("v0.1.0-rc.2"));
        assert!(version("v0.2.0") > version("v0.1.9"));
        assert!(version("v1.0.0-rc.1") > version("v0.9.0"));
        assert_eq!(parse_version("0.1.0"), None);
        assert_eq!(parse_version("v0.1"), None);
    }

    #[test]
    fn channel_controls_prereleases_without_ever_downgrading() {
        let releases = [
            release("v0.3.0-nightly.20261218", true),
            release("v0.2.1-rc.1", true),
            release("v0.2.0", false),
            release("v0.1.0", false),
        ];
        // Stable channel ignores pre-releases.
        let (found, asset) = newest_update("v0.1.0", false, &releases).unwrap();
        assert_eq!(found.tag_name, "v0.2.0");
        assert!(asset.name.ends_with(ASSET_SUFFIX));
        assert!(newest_update("v0.2.0", false, &releases).is_none());

        // Opting into nightlies from a stable build offers the newer nightly.
        let (found, _) = newest_update("v0.2.0", true, &releases).unwrap();
        assert_eq!(found.tag_name, "v0.3.0-nightly.20261218");

        // Leaving nightlies while on v0.3.0-nightly.20261217 never downgrades to v0.2.0
        // and ignores newer nightlies, waiting until v0.3.0 stable arrives.
        assert!(newest_update("v0.3.0-nightly.20261217", false, &releases).is_none());
        let with_stable = [
            release("v0.3.0-nightly.20261219", true),
            release("v0.3.0", false),
            release("v0.2.0", false),
        ];
        let (found, _) = newest_update("v0.3.0-nightly.20261217", false, &with_stable).unwrap();
        assert_eq!(found.tag_name, "v0.3.0");
        assert_eq!(
            newest_release("v0.3.0-nightly.20261217", false, &with_stable)
                .map(|r| r.tag_name.as_str()),
            Some("v0.3.0")
        );

        // Staying on nightlies keeps offering newer pre-releases.
        let (found, _) = newest_update("v0.2.0-rc.1", true, &releases).unwrap();
        assert_eq!(found.tag_name, "v0.3.0-nightly.20261218");

        // Mismatched metadata (prerelease flag vs tag suffix) stays blocked on stable channel.
        let mismatched = [
            release("v0.3.0-nightly.20261218", false),
            release("v0.3.0", true),
        ];
        assert!(newest_update("v0.2.0", false, &mismatched).is_none());
        assert!(newest_release("v0.2.0", false, &mismatched).is_none());

        assert!(is_prerelease_tag("v0.11.0-nightly.202612170836"));
        assert!(is_prerelease_tag("v0.3.0-rc.1"));
        assert!(!is_prerelease_tag("v0.10.1"));
        assert!(!is_prerelease_tag("0356d1d-20261107T101752Z"));
    }

    #[test]
    fn a_release_without_a_windows_exe_or_a_dev_build_gets_nothing() {
        let mut bare = release("v0.2.0", false);
        bare.assets.clear();
        assert!(newest_update("v0.1.0", false, &[bare.clone()]).is_none());
        assert_eq!(
            newest_release("v0.1.0", false, &[bare]).map(|release| release.tag_name.as_str()),
            Some("v0.2.0")
        );
        assert!(
            newest_update(
                "0356d1d-20261107T101752Z",
                true,
                &[release("v0.2.0", false)]
            )
            .is_none()
        );
    }

    #[test]
    fn the_release_page_is_the_tag_url() {
        assert_eq!(
            release_page_url("v0.5.0"),
            format!("https://github.com/{REPOSITORY}/releases/tag/v0.5.0")
        );
    }

    #[test]
    fn a_download_must_match_size_header_and_digest() {
        let bytes = EXECUTABLE_MAGIC;
        let digest: String = Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let mut asset = release("v0.2.0", false).assets.remove(0);
        assert!(verify_download(&asset, bytes).is_err());
        asset.digest = Some(format!("{SHA256_PREFIX}{digest}"));
        assert!(verify_download(&asset, bytes).is_ok());
        assert!(verify_download(&asset, b"XY").is_err());
        assert!(verify_download(&asset, &[EXECUTABLE_MAGIC, b"!"].concat()).is_err());
    }

    #[test]
    fn newer_compares_release_versions() {
        assert!(is_newer("v0.5.0", "v0.4.0"));
        assert!(is_newer("v0.5.0", "v0.5.0-rc.1"));
        assert!(!is_newer("v0.4.0", "v0.4.0"));
        assert!(!is_newer("v0.3.9", "v0.4.0"));
        assert!(!is_newer("garbage", "v0.4.0"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_takes_the_plain_binary_not_the_tarball() {
        let mut release = release("v0.5.0", false);
        let binary = release.assets.remove(0);
        let tarball = ReleaseAsset {
            name: format!("{}.tar.gz", binary.name),
            ..binary.clone()
        };
        release.assets = vec![tarball.clone()];
        assert!(newest_update("v0.4.0", false, std::slice::from_ref(&release)).is_none());
        release.assets = vec![tarball, binary];
        let (_, asset) = newest_update("v0.4.0", false, std::slice::from_ref(&release)).unwrap();
        assert_eq!(asset.name, asset_name("v0.5.0"));
    }

    #[test]
    fn a_signed_staged_update_is_ready_only_for_its_tag_and_unchanged_bytes() {
        use base64::Engine as _;
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let document = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let pair = Ed25519KeyPair::from_pkcs8(document.as_ref()).unwrap();
        let key: [u8; 32] = pair.public_key().as_ref().try_into().unwrap();
        let signature =
            base64::engine::general_purpose::STANDARD.encode(pair.sign(EXECUTABLE_MAGIC).as_ref());
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));
        write_partial(&paths);
        stage(&paths, "v0.2.0", Some(&signature), false).unwrap();
        let verify =
            |file: &std::path::Path| release_signature::verify_file_with_keys(file, &[key]);
        assert!(already_staged_with_verifier(&paths, "v0.2.0", verify));
        assert!(!already_staged_with_verifier(&paths, "v0.3.0", verify));
        fs::write(&paths.update_exe, b"tampered").unwrap();
        assert!(!already_staged_with_verifier(&paths, "v0.2.0", verify));
    }

    #[gpui_kit::test]
    async fn a_keyless_build_refuses_to_download(cx: &mut gpui_kit::TestAppContext) {
        assert!(!release_signature::required());
        let update = AvailableUpdate {
            tag: "v0.2.0".to_owned(),
            asset: release("v0.2.0", false).assets.remove(0),
            signature_url: None,
            notes: None,
            tag_signature_url: None,
            prerelease: false,
        };
        let client = cx.update(|cx| cx.http_client());
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));
        let error = download_verified(&client, &update, &paths, &AtomicU64::new(0))
            .await
            .unwrap_err();
        assert!(error.contains("no release verification key"));
    }

    /// A release GitHub marks `prerelease: true` whose tag has no suffix, picked while "Receive
    /// nightly builds" is on. The user turns the option off while it downloads.
    #[test]
    fn opting_out_while_a_flagged_prerelease_downloads_discards_it_for_good() {
        let releases = [release("v0.3.0", true), release("v0.2.0", false)];
        let running = "v0.1.0";
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));

        // Release selection while opted in picks the flagged release.
        let (release, asset) = newest_update(running, true, &releases).unwrap();
        let update = AvailableUpdate::of(release, asset);
        assert_eq!(update.tag, "v0.3.0");
        assert!(!is_prerelease_tag(&update.tag));
        assert!(update.prerelease);

        // The download finishes after the opt-out: staging keeps the pre-release note ...
        write_partial(&paths);
        stage(&paths, &update.tag, None, update.prerelease).unwrap();
        assert!(already_staged(&paths, "v0.3.0"));
        assert!(staged_is_prerelease(&paths));

        // ... so the opted-out handoff discards it instead of offering or installing it.
        assert!(discard_unallowed_staged(&paths, false));
        assert!(!paths.update_exe.exists());
        assert!(!paths.version_file.exists());
        assert!(!already_staged(&paths, "v0.3.0"));

        // After a restart nothing staged is offered, and the opted-out feed picks the stable one.
        assert_eq!(staged_update(&paths, running, false), None);
        let (release, asset) = newest_update(running, false, &releases).unwrap();
        assert_eq!(AvailableUpdate::of(release, asset).tag, "v0.2.0");
        assert!(!AvailableUpdate::of(release, asset).prerelease);
    }

    #[test]
    fn a_staged_flagged_prerelease_is_dropped_at_the_next_start_once_nightlies_are_off() {
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));
        write_partial(&paths);
        stage(&paths, "v0.3.0", None, true).unwrap();

        // Still opted in: it stays offered.
        assert_eq!(
            staged_update(&paths, "v0.1.0", true).as_deref(),
            Some("v0.3.0")
        );
        assert!(paths.update_exe.exists());

        // Opted out before the restart: it is deleted, and stays gone when nightlies return.
        assert_eq!(staged_update(&paths, "v0.1.0", false), None);
        assert!(!paths.update_exe.exists());
        assert!(!paths.version_file.exists());
        assert!(!staged_is_prerelease(&paths));
        assert_eq!(staged_update(&paths, "v0.1.0", true), None);

        // A stable staged release survives opting out, and one that is not newer never stays.
        write_partial(&paths);
        stage(&paths, "v0.2.0", None, false).unwrap();
        assert!(!discard_unallowed_staged(&paths, false));
        assert_eq!(
            staged_update(&paths, "v0.1.0", false).as_deref(),
            Some("v0.2.0")
        );
        assert_eq!(staged_update(&paths, "v0.2.0", false), None);
    }

    #[test]
    fn staging_writes_the_exe_before_the_version() {
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));
        assert!(!already_staged(&paths, "v0.2.0"));
        write_partial(&paths);
        stage(&paths, "v0.2.0", None, false).unwrap();
        assert_eq!(fs::read(&paths.update_exe).unwrap(), EXECUTABLE_MAGIC);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&paths.update_exe)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111);
        }
        assert!(!release_signature::required());
        assert!(already_staged(&paths, "v0.2.0"));
        assert!(!already_staged_with_verifier(&paths, "v0.2.0", |file| {
            release_signature::verify_file_with_keys(file, &[[1; 32]])
        }));
        assert!(!already_staged(&paths, "v0.3.0"));
        assert!(!partial_path(&paths.update_exe).exists());
    }

    #[test]
    fn install_allowed_staged_rejects_and_discards_prereleases_when_opted_out() {
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));

        write_partial(&paths);
        stage(&paths, "v0.3.0-nightly.1", None, false).unwrap();
        assert!(!install_staged(&paths, None, false, None, || true).unwrap());
        assert!(!paths.update_exe.exists());
        assert!(!paths.version_file.exists());

        write_partial(&paths);
        stage(&paths, "v0.3.0", None, true).unwrap();
        assert!(!install_staged(&paths, None, false, None, || true).unwrap());
        assert!(!paths.update_exe.exists());
        assert!(!paths.version_file.exists());
        assert!(!prerelease_marker(&paths).exists());
    }

    #[test]
    fn nightly_preference_round_trips_in_staging_dir() {
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));
        assert_eq!(read_nightly_preference(&paths), None);
        write_nightly_preference(&paths, true);
        assert_eq!(read_nightly_preference(&paths), Some(true));
        write_nightly_preference(&paths, false);
        assert_eq!(read_nightly_preference(&paths), Some(false));
    }

    #[test]
    fn install_allowed_staged_rejects_and_discards_older_or_same_version() {
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));

        write_partial(&paths);
        stage(&paths, "v0.2.0", None, false).unwrap();
        assert!(!install_staged(&paths, Some("v0.3.0"), true, None, || true).unwrap());
        assert!(!paths.update_exe.exists());
        assert!(!paths.version_file.exists());

        write_partial(&paths);
        stage(&paths, "v0.3.0", None, false).unwrap();
        assert!(!install_staged(&paths, Some("v0.3.0"), true, None, || true).unwrap());
        assert!(!paths.update_exe.exists());
        assert!(!paths.version_file.exists());
    }

    #[test]
    fn install_allowed_staged_respects_shared_opt_out_file_under_lock() {
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));
        write_partial(&paths);
        stage(&paths, "v0.3.0-nightly.1", None, true).unwrap();
        write_nightly_preference(&paths, false);

        // Even if the caller captured `include_prereleases = true` earlier, the lock re-read rejects it.
        assert!(!install_staged(&paths, Some("v0.2.0"), true, None, || true).unwrap());
        assert!(!paths.update_exe.exists());
        assert!(!paths.version_file.exists());
        assert!(!prerelease_marker(&paths).exists());
    }

    #[test]
    fn stage_skips_prerelease_when_shared_preference_opted_out() {
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));
        write_partial(&paths);
        assert!(stage(&paths, "v0.2.0", None, false).unwrap());
        write_nightly_preference(&paths, false);

        fs::write(partial_path(&paths.update_exe), b"nightly-bytes").unwrap();
        assert!(!stage(&paths, "v0.3.0-nightly.1", None, true).unwrap());
        assert!(!partial_path(&paths.update_exe).exists());
        assert_eq!(
            fs::read_to_string(&paths.version_file).unwrap().trim(),
            "v0.2.0",
            "opted-out pre-release must not replace a staged stable update"
        );
        assert_eq!(fs::read(&paths.update_exe).unwrap(), EXECUTABLE_MAGIC);
    }

    #[test]
    fn staged_version_allowed_blocks_semver_downgrades_and_keeps_deploy_stamps() {
        assert!(!staged_version_allowed("v0.10.0", "v0.11.0"));
        assert!(!staged_version_allowed("v0.11.0", "v0.11.0"));
        assert!(staged_version_allowed("v0.12.0", "v0.11.0"));
        assert!(staged_version_allowed("20261222-abc1234", "v0.11.0"));
    }
}
