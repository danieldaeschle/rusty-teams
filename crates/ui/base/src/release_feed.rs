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
use crate::updater::UpdatePaths;

pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);
pub const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const RELEASES_URL: &str =
    "https://api.github.com/repos/danieldaeschle/rusty-teams/releases?per_page=10";
/// The release asset this platform installs, and the magic bytes it must start with.
#[cfg(test)]
fn asset_suffix_for(os: &str, arch: &str) -> &'static str {
    match (os, arch) {
        ("windows", "aarch64") => "-windows-arm64.exe",
        ("windows", _) => "-windows-amd64.exe",
        ("linux", _) => "-linux-amd64",
        _ => "-unsupported",
    }
}

#[cfg(all(windows, target_arch = "aarch64"))]
const ASSET_SUFFIX: &str = "-windows-arm64.exe";
#[cfg(all(windows, not(target_arch = "aarch64")))]
const ASSET_SUFFIX: &str = "-windows-amd64.exe";
#[cfg(windows)]
const EXECUTABLE_MAGIC: &[u8] = b"MZ";
#[cfg(target_os = "linux")]
const ASSET_SUFFIX: &str = "-linux-amd64";
#[cfg(target_os = "linux")]
const EXECUTABLE_MAGIC: &[u8] = b"\x7fELF";
/// macOS and any other target still compile. The suffix matches no release asset,
/// so the feed stays idle. macOS updates by replacing the `.app`, not a Mach-O in place.
#[cfg(not(any(windows, target_os = "linux")))]
const ASSET_SUFFIX: &str = "-unsupported";
#[cfg(not(any(windows, target_os = "linux")))]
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

const RELEASE_PAGE: &str = "https://github.com/danieldaeschle/rusty-teams/releases/tag/";

/// The GitHub page for one tag. Installs that must not replace themselves open this.
pub fn release_page_url(tag: &str) -> String {
    format!("{RELEASE_PAGE}{tag}")
}

/// A newer tag, even when this platform has no installable asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaggedRelease {
    pub tag: String,
    /// Release notes from GitHub.
    pub notes: Option<String>,
}

/// The newest release newer than `running_tag`, ignoring whether an asset exists.
pub fn newest_release<'a>(running_tag: &str, releases: &'a [Release]) -> Option<&'a Release> {
    let running = parse_version(running_tag)?;
    let follows_pre_releases = !running.pre_release.is_empty();
    releases
        .iter()
        .filter(|release| !release.draft && (follows_pre_releases || !release.prerelease))
        .filter_map(|release| {
            let version = parse_version(&release.tag_name).filter(|version| *version > running)?;
            Some((version, release))
        })
        .max_by(|left, right| left.0.cmp(&right.0))
        .map(|(_, release)| release)
}

/// Pre-releases are offered only to a build that runs a pre-release itself.
pub fn newest_update<'a>(
    running_tag: &str,
    releases: &'a [Release],
) -> Option<(&'a Release, &'a ReleaseAsset)> {
    let running = parse_version(running_tag)?;
    let follows_pre_releases = !running.pre_release.is_empty();
    releases
        .iter()
        .filter(|release| !release.draft && (follows_pre_releases || !release.prerelease))
        .filter_map(|release| {
            let version = parse_version(&release.tag_name).filter(|version| *version > running)?;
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
) -> Result<(), String> {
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
    stage(paths, &update.tag, Some(&signature))
}

fn stage(paths: &UpdatePaths, tag: &str, signature: Option<&str>) -> Result<(), String> {
    let directory = paths
        .update_exe
        .parent()
        .ok_or_else(|| "no update directory".to_owned())?;
    fs::create_dir_all(directory).map_err(|error| error.to_string())?;
    let _ = fs::remove_file(&paths.version_file);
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
    fs::write(&paths.version_file, tag).map_err(|error| error.to_string())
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

/// Looks for a newer tag, without requiring an asset and without downloading.
pub fn find_release(
    running_tag: &'static str,
    cx: &App,
) -> Task<Result<Option<TaggedRelease>, String>> {
    let client = cx.http_client();
    cx.background_executor().spawn(async move {
        let releases: Vec<Release> = serde_json::from_slice(&get(&client, RELEASES_URL).await?)
            .map_err(|error| error.to_string())?;
        Ok(
            newest_release(running_tag, &releases).map(|release| TaggedRelease {
                tag: release.tag_name.clone(),
                notes: release.notes(),
            }),
        )
    })
}

/// Looks for a release newer than `running_tag`, without downloading it.
pub fn find_update(
    running_tag: &'static str,
    cx: &App,
) -> Task<Result<Option<AvailableUpdate>, String>> {
    let client = cx.http_client();
    cx.background_executor().spawn(async move {
        let releases: Vec<Release> = serde_json::from_slice(&get(&client, RELEASES_URL).await?)
            .map_err(|error| error.to_string())?;
        Ok(
            newest_update(running_tag, &releases).map(|(release, asset)| AvailableUpdate {
                tag: release.tag_name.clone(),
                asset: asset.clone(),
                signature_url: signature_asset(release, asset, release_signature::SIGNATURE_SUFFIX),
                tag_signature_url: signature_asset(
                    release,
                    asset,
                    release_signature::TAG_SIGNATURE_SUFFIX,
                ),
                notes: release.notes(),
            }),
        )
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
        download_verified(&client, &update, &paths, &progress).await
    })
}

/// Downloads a newer GitHub release into the update folder; the regular update poll installs it.
pub fn fetch_update(
    running_tag: &'static str,
    paths: UpdatePaths,
    cx: &App,
) -> Task<Result<Option<String>, UpdateFetchError>> {
    let find = find_update(running_tag, cx);
    let client = cx.http_client();
    cx.background_executor().spawn(async move {
        let Some(update) = find.await.map_err(UpdateFetchError::Check)? else {
            return Ok(None);
        };
        if already_staged(&paths, &update.tag) {
            return Ok(None);
        }
        download_verified(&client, &update, &paths, &AtomicU64::new(0))
            .await
            .map_err(UpdateFetchError::Download)?;
        Ok(Some(update.tag))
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
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("teams.partial");
        let asset = test_asset();
        for stale in [true, false] {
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
            get(&client, RELEASES_URL).await.unwrap_err(),
            "error decoding response body: connection reset"
        );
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
    fn windows_arm_and_amd64_look_for_different_exes() {
        assert_eq!(asset_suffix_for("windows", "aarch64"), "-windows-arm64.exe");
        assert_eq!(asset_suffix_for("windows", "x86_64"), "-windows-amd64.exe");
        assert!(
            !"rusty-teams-0.5.0-windows-amd64.exe"
                .ends_with(asset_suffix_for("windows", "aarch64"))
        );
        assert!(
            "rusty-teams-0.5.0-windows-arm64.exe".ends_with(asset_suffix_for("windows", "aarch64"))
        );
    }

    #[test]
    fn the_installed_suffix_matches_this_target() {
        let os = if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "linux") {
            "linux"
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
    fn a_stable_build_takes_the_newest_stable_release_only() {
        let releases = [
            release("v0.3.0-rc.1", true),
            release("v0.2.0", false),
            release("v0.1.0", false),
        ];
        let (found, asset) = newest_update("v0.1.0", &releases).unwrap();
        assert_eq!(found.tag_name, "v0.2.0");
        assert!(asset.name.ends_with(ASSET_SUFFIX));
        assert!(newest_update("v0.2.0", &releases).is_none());
        let (found, _) = newest_update("v0.2.0-rc.1", &releases).unwrap();
        assert_eq!(found.tag_name, "v0.3.0-rc.1");
    }

    #[test]
    fn a_release_without_a_windows_exe_or_a_dev_build_gets_nothing() {
        let mut bare = release("v0.2.0", false);
        bare.assets.clear();
        assert!(newest_update("v0.1.0", &[bare.clone()]).is_none());
        assert_eq!(
            newest_release("v0.1.0", &[bare]).map(|release| release.tag_name.as_str()),
            Some("v0.2.0")
        );
        assert!(newest_update("0356d1d-20261107T101752Z", &[release("v0.2.0", false)]).is_none());
    }

    #[test]
    fn the_release_page_is_the_tag_url() {
        assert_eq!(
            release_page_url("v0.5.0"),
            "https://github.com/danieldaeschle/rusty-teams/releases/tag/v0.5.0"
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
            name: "rusty-teams-0.5.0-linux-amd64.tar.gz".to_owned(),
            ..binary.clone()
        };
        release.assets = vec![tarball.clone()];
        assert!(newest_update("v0.4.0", std::slice::from_ref(&release)).is_none());
        release.assets = vec![tarball, binary];
        let (_, asset) = newest_update("v0.4.0", std::slice::from_ref(&release)).unwrap();
        assert_eq!(asset.name, "rusty-teams-0.5.0-linux-amd64");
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
        fs::create_dir_all(paths.update_exe.parent().unwrap()).unwrap();
        fs::write(partial_path(&paths.update_exe), EXECUTABLE_MAGIC).unwrap();
        stage(&paths, "v0.2.0", Some(&signature)).unwrap();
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
        };
        let client = cx.update(|cx| cx.http_client());
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));
        let error = download_verified(&client, &update, &paths, &AtomicU64::new(0))
            .await
            .unwrap_err();
        assert!(error.contains("no release verification key"));
    }

    #[test]
    fn staging_writes_the_exe_before_the_version() {
        let directory = tempfile::tempdir().unwrap();
        let paths = UpdatePaths::beside(&directory.path().join("teams"));
        assert!(!already_staged(&paths, "v0.2.0"));
        fs::create_dir_all(paths.update_exe.parent().unwrap()).unwrap();
        fs::write(partial_path(&paths.update_exe), EXECUTABLE_MAGIC).unwrap();
        stage(&paths, "v0.2.0", None).unwrap();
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
}
