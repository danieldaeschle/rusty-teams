// Copyright 2025 LiveKit, Inc.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use std::path::PathBuf;
use std::{
    collections::HashSet,
    env,
    fs::{self, File},
    io::{self, BufRead, Write},
    path,
    process::Command,
};

use anyhow::{anyhow, Context, Result};
use fs2::FileExt;
use regex::Regex;
use reqwest::StatusCode;
use sha2::{Digest, Sha256};

pub const SCRATH_PATH: &str = "livekit_webrtc";
pub const WEBRTC_TAG: &str = "webrtc-89d790b";
/// Preprocessor defines stripped from `webrtc.ninja` / `desktop_capture.ninja`.
///
/// `_HAS_EXCEPTIONS` is stripped because prebuilt Windows `webrtc.lib` is built
/// with `-D_HAS_EXCEPTIONS=0`, while `webrtc-sys` compiles with `/EHsc` and
/// throws `std::runtime_error(std::string)` across `cxx`. Under MSVC STL with
/// `_HAS_EXCEPTIONS=0`, `std::exception` aliases `stdext::exception` (16 bytes,
/// storing a non-owning pointer to the temporary string's buffer instead of
/// copying it), which causes a use-after-free in `cxx`'s `catch` handler and
/// violates ODR against `cxx.cc` (compiled with `_HAS_EXCEPTIONS=1`, 24 bytes).
pub const IGNORE_DEFINES: [&str; 3] = [
    "CR_CLANG_REVISION",
    "CR_XCODE_VERSION",
    "_HAS_EXCEPTIONS",
];

/// Name of the stamp file written inside a verified extraction. It records the
/// SHA-256 of the archive it came from, so a shared cache is only reused when it
/// still matches the hash pinned for `WEBRTC_TAG`.
const SHA256_STAMP: &str = ".livekit-webrtc-sha256";

/// Expected SHA-256 of each prebuilt libwebrtc archive for `WEBRTC_TAG`, keyed by
/// `webrtc_triple()` (the LiveKit release asset `webrtc-{triple}.zip`).
///
/// Pinning the hash turns the download in `download_webrtc` from "whatever the
/// server returned" into "exactly the bytes we vetted": a swapped release asset,
/// a man-in-the-middle, or a corrupted transfer fails the build instead of being
/// extracted and linked into the app. A triple with no entry here has nothing to
/// verify against, so the build refuses it rather than trusting an unchecked file.
///
/// Values are the `sha256:` digests GitHub reports for the assets of
/// `https://github.com/livekit/rust-sdks/releases/tag/webrtc-89d790b`,
/// cross-checked against a local SHA-256 of the downloaded archive. Regenerate the
/// whole table when `WEBRTC_TAG` changes.
fn expected_sha256() -> Option<&'static str> {
    Some(match webrtc_triple().as_str() {
        "android-arm-release" => {
            "6d6fc019b8b5335d07cedd5138ffb3cffca0930d3d2efa4a2744d2bf69e3dda3"
        }
        "android-arm64-release" => {
            "81880a4cda27474497ac5277e841ae110ede73e81d0e767606de4bdace8ac82c"
        }
        "android-x64-release" => {
            "f10f1c7615906d56c41c6206805669d28f3c905ecca57e7b5ab624601655fb1d"
        }
        "ios-device-arm64-release" => {
            "b93f1b1971e46b2f48ab9db04969ab0028ce0d6219e56cf8a5be01ab2c8b2d5b"
        }
        "ios-simulator-arm64-release" => {
            "7e27e3903d958c3c999786e88ffdaa1e3b72201909775d4d25cf66dd62188b33"
        }
        "linux-arm64-release" => {
            "f716b10eade18dd11b03b9f93b50cee2ca2eec73b975a63f2ae9ea2a35706420"
        }
        "linux-x64-release" => {
            "b167adad5291cea0e4d66a0454d9d52d2ad714e6b0ed70f4410317d3ebde70c5"
        }
        "mac-arm64-release" => {
            "9f25fea48588deac18d68e120d18b33af7ef10f921f74b7c57f66b642262c348"
        }
        "mac-x64-release" => {
            "04eea79951eaefc1054099464f949f6dcfab9bc7460c16004811abc4f9ec15d4"
        }
        "win-arm64-release" => {
            "b07a3a23fc7f98a7335e0f2334767fa4f0ed1c505e120c9b28ce114fb6fe12f4"
        }
        "win-x64-release" => {
            "5c2349c960bae4f06f71c102f58552d0d09c912a142811acfcadfb7c883cbf58"
        }
        _ => return None,
    })
}

/// Lowercase hex SHA-256 of a file, hashed in a streaming fashion so the archive
/// (100-280 MB) never has to be held in memory at once.
fn sha256_file(path: &path::Path) -> Result<String> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("Failed to open {path:?} for hashing"))?;
    let mut hasher = Sha256::new();
    io::copy(&mut file, &mut hasher).context("Failed to read file while hashing")?;
    let digest = hasher.finalize();
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Whether an already-extracted directory carries a verification stamp matching
/// `expected`. A missing or differing stamp (an old cache, a half-written one, or
/// a tampered shared directory) counts as unverified.
fn cached_extraction_matches(dir: &path::Path, expected: &str) -> bool {
    match fs::read_to_string(dir.join(SHA256_STAMP)) {
        Ok(stamp) => stamp.trim() == expected,
        Err(_) => false,
    }
}

pub fn target_os() -> String {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    let target = env::var("TARGET").unwrap();
    let is_simulator = target.ends_with("-sim");

    match target_os.as_str() {
        "windows" => "win",
        "macos" => "mac",
        "ios" => {
            if is_simulator {
                "ios-simulator"
            } else {
                "ios-device"
            }
        }
        _ => &target_os,
    }
    .to_string()
}

pub fn target_arch() -> String {
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    match target_arch.as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        _ => &target_arch,
    }
    .to_owned()
}

/// The full name of the webrtc library
/// e.g. mac-x64-release (Same name on GH releases)
pub fn webrtc_triple() -> String {
    let profile = if use_debug() { "debug" } else { "release" };
    format!("{}-{}-{}", target_os(), target_arch(), profile)
}

/// Using debug builds of webrtc is still experimental for now
/// On Windows, Rust doesn't link against libcmtd on debug, which is an issue
/// Default to false (even on cargo debug)
pub fn use_debug() -> bool {
    let var = env::var("LK_DEBUG_WEBRTC");
    var.is_ok() && var.unwrap() == "true"
}

/// The location of the custom build is defined by the user
pub fn custom_dir() -> Option<path::PathBuf> {
    if let Ok(path) = env::var("LK_CUSTOM_WEBRTC") {
        return Some(path::PathBuf::from(path));
    }
    None
}

/// Location of the downloaded webrtc binaries
/// The reason why we don't use OUT_DIR is because we sometimes need to share the same binaries
/// across multiple crates without dependencies constraints
/// This also has the benefit of not re-downloading the binaries for each crate
pub fn prebuilt_dir() -> path::PathBuf {
    let target_dir = scratch::path(SCRATH_PATH);
    path::Path::new(&target_dir).join(format!(
        "livekit/{}-{}/{}",
        webrtc_triple(),
        WEBRTC_TAG,
        webrtc_triple()
    ))
}

pub fn download_url() -> String {
    format!(
        "https://github.com/livekit/rust-sdks/releases/download/{}/{}.zip",
        WEBRTC_TAG,
        format!("webrtc-{}", webrtc_triple())
    )
}

/// Used location of libwebrtc depending on whether it's a custom build or not
pub fn webrtc_dir() -> path::PathBuf {
    if let Some(path) = custom_dir() {
        return path;
    }

    prebuilt_dir()
}

pub fn webrtc_defines() -> Vec<(String, Option<String>)> {
    // read preprocessor definitions from webrtc.ninja
    let defines_re = Regex::new(r"-D(\w+)(?:=([^\s]+))?").unwrap();
    let mut files = vec![webrtc_dir().join("webrtc.ninja")];
    // include desktop_capture.ninja to avoid ABI mismatch for DesktopCaptureOptions due to WEBRTC_USE_X11 missing
    // libwebrtc does not implement desktop capture on Android
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "android" {
        files.push(webrtc_dir().join("desktop_capture.ninja"));
    }

    let mut seen = HashSet::new();
    let mut vec = Vec::new();

    for path in files {
        let gni = fs::File::open(&path)
            .unwrap_or_else(|e| panic!("Could not open ninja file: {path:?}\n{e:?}"));

        let mut defines_line = String::default();
        io::BufReader::new(gni).read_line(&mut defines_line).unwrap();
        for cap in defines_re.captures_iter(&defines_line) {
            let define_name = &cap[1];
            let define_value = cap.get(2).map(|m| m.as_str());
            if IGNORE_DEFINES.contains(&define_name) {
                continue;
            }
            let value = define_value.map(str::to_string);
            let name = define_name.to_owned();
            if seen.insert((name.clone(), value.clone())) {
                vec.push((name, value));
            }
        }
    }

    vec
}

pub fn configure_jni_symbols() -> Result<()> {
    download_webrtc().context("Failed to download WebRTC binaries for JNI configuration")?;

    let toolchain = android_ndk_toolchain().context("Failed to locate Android NDK toolchain")?;
    let toolchain_bin = toolchain.join("bin");

    let webrtc_dir = webrtc_dir();
    let webrtc_lib = webrtc_dir.join("lib");

    let out_dir = path::PathBuf::from(env::var("OUT_DIR").unwrap());

    // Find JNI symbols
    let readelf_output = Command::new(toolchain_bin.join("llvm-readelf"))
        .arg("-Ws")
        .arg(webrtc_lib.join("libwebrtc.a"))
        .output()
        .expect("failed to run llvm-readelf");

    let jni_regex = Regex::new(r"(Java_livekit_org_webrtc.*)").unwrap();
    let content = String::from_utf8_lossy(&readelf_output.stdout);
    let jni_symbols: Vec<&str> =
        jni_regex.captures_iter(&content).map(|cap| cap.get(1).unwrap().as_str()).collect();

    if jni_symbols.is_empty() {
        return Err(anyhow!("No JNI symbols found")); // Shouldn't happen
    }

    // Keep JNI symbols
    for symbol in &jni_symbols {
        println!("cargo:rustc-link-arg=-Wl,--undefined={}", symbol);
    }

    // Version script
    let vs_path = out_dir.join("webrtc_jni.map");
    let mut vs_file = fs::File::create(&vs_path).context("Failed to create version script file")?;

    let jni_symbols = jni_symbols.join("; ");
    write!(vs_file, "JNI_WEBRTC {{\n\tglobal: {}; \n}};", jni_symbols)
        .context("Failed to write version script")?;

    println!("cargo:rustc-link-arg=-Wl,--version-script={}", vs_path.display());

    Ok(())
}

pub fn download_webrtc() -> Result<()> {
    let webrtc_dir = webrtc_dir();

    // A custom build supplied via LK_CUSTOM_WEBRTC is the user's own: we have no
    // published hash for it, so trust it as-is and never hash-check or discard it.
    // Return before touching the shared scratch dir and lock, so a custom build
    // does not require the scratch path to be writable.
    if custom_dir().is_some() && webrtc_dir.exists() {
        return Ok(());
    }

    let dir = scratch::path(SCRATH_PATH);
    // temporary fix to avoid github workflow issue
    fs::create_dir_all(&dir).context("Failed to create scratch_path")?;
    let flock = File::create(dir.join(".lock"))
        .context("Failed to create lock file for WebRTC download")?;
    flock.lock_exclusive().context("Failed to acquire exclusive lock for WebRTC download")?;

    // The hash we require this platform's archive to match. No pin means we have
    // nothing to verify against, so refuse rather than link an unchecked download.
    let expected = expected_sha256().ok_or_else(|| {
        anyhow!(
            "no pinned SHA-256 for libwebrtc {} / {}; add its release-asset hash to expected_sha256()",
            WEBRTC_TAG,
            webrtc_triple()
        )
    })?;

    if webrtc_dir.exists() {
        // Only reuse a cached extraction that was stamped by a verified download of
        // this exact archive. A missing or mismatched stamp (an older cache, or a
        // shared directory swapped out from under us) is discarded and re-fetched.
        if cached_extraction_matches(&webrtc_dir, expected) {
            return Ok(());
        }
        fs::remove_dir_all(&webrtc_dir)
            .context("Failed to remove unverified cached WebRTC directory")?;
    }

    let mut resp = reqwest::blocking::get(download_url());
    for attempt in 1..3 {
        let transient = match &resp {
            Ok(resp) => {
                resp.status().is_server_error() || resp.status() == StatusCode::TOO_MANY_REQUESTS
            }
            Err(_) => true,
        };
        if !transient {
            break;
        }
        println!("cargo:warning=webrtc download attempt {} failed, retrying in 5s...", attempt);
        std::thread::sleep(std::time::Duration::from_secs(5));
        resp = reqwest::blocking::get(download_url());
    }
    let mut resp = resp.context("Failed to send HTTP request to download WebRTC")?;
    if resp.status() != StatusCode::OK {
        return Err(anyhow!("failed to download webrtc: {}", resp.status()));
    }

    let out_dir = env::var("OUT_DIR").unwrap();
    let tmp_path = PathBuf::from(out_dir).join("webrtc.zip");
    let mut file = fs::File::options()
        .write(true)
        .read(true)
        .create(true)
        // Truncate: a leftover larger `webrtc.zip` from an interrupted run would
        // otherwise keep its trailing bytes and fail the SHA-256 check below.
        .truncate(true)
        .open(&tmp_path)
        .context("Failed to create temporary file for WebRTC download")?;
    resp.copy_to(&mut file).context("Failed to write WebRTC download to temporary file")?;

    // Verify the archive against the pinned hash before extracting anything. A
    // mismatch means the bytes are not the release asset we vetted, so stop here
    // instead of unpacking and linking them.
    let actual = sha256_file(&tmp_path).context("Failed to hash WebRTC download")?;
    if actual != expected {
        let _ = fs::remove_file(&tmp_path);
        return Err(anyhow!(
            "SHA-256 mismatch for {}: expected {}, downloaded {}",
            download_url(),
            expected,
            actual
        ));
    }

    // Extract into a sibling temp dir, then atomically rename into place so concurrent
    // observers see either no `webrtc_dir` or a fully-populated one — never the partially-
    // extracted state that made `fs::copy(webrtc_dir/LICENSE.md, …)` in callers flaky.
    let tmp_extract = webrtc_dir.parent().unwrap().join(format!(".{}.tmp", webrtc_triple()));
    let _ = fs::remove_dir_all(&tmp_extract); // clean up leftover from a crashed build
    fs::create_dir_all(&tmp_extract).context("Failed to create temp extraction dir")?;

    let mut archive = zip::ZipArchive::new(file).context("Failed to open WebRTC zip archive")?;
    archive.extract(&tmp_extract).context("Failed to extract WebRTC archive")?;
    drop(archive);

    // The zip root is `{triple}/`, so extracted content sits at `tmp_extract/{triple}/`.
    fs::rename(tmp_extract.join(webrtc_triple()), &webrtc_dir)
        .context("Failed to move extracted WebRTC into place")?;
    let _ = fs::remove_dir_all(&tmp_extract);

    // Stamp the verified extraction so later builds (and other crates sharing this
    // cache) can trust it without re-downloading.
    fs::write(webrtc_dir.join(SHA256_STAMP), expected)
        .context("Failed to write WebRTC verification stamp")?;

    #[cfg(unix)]
    ensure_owner_readable(&webrtc_dir).context("Failed to normalize libwebrtc file permissions")?;

    fs::remove_file(&tmp_path).context("Failed to remove temporary WebRTC zip file")?;
    Ok(())
}

#[cfg(unix)]
fn ensure_owner_readable(root: &path::Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fn walk(p: &path::Path) -> Result<()> {
        let meta = fs::symlink_metadata(p)?;
        // Don't try to chmod through symlinks — follow them only via the
        // entries we walk into normally. set_permissions on a symlink may
        // affect the target on some platforms; just skip.
        if meta.file_type().is_symlink() {
            return Ok(());
        }
        let mut perms = meta.permissions();
        let mut mode = perms.mode();
        mode |= 0o600; // owner read+write
        if meta.is_dir() {
            mode |= 0o100; // owner traverse
        }
        perms.set_mode(mode);
        // Best-effort: if the file is on a read-only mount or owned by another
        // user (shouldn't happen here), we just skip rather than failing the
        // build over a permission tweak.
        let _ = fs::set_permissions(p, perms);
        if meta.is_dir() {
            for entry in fs::read_dir(p)? {
                walk(&entry?.path())?;
            }
        }
        Ok(())
    }
    walk(root)
}

pub fn android_ndk_toolchain() -> Result<path::PathBuf> {
    let host_os = host_os();

    let home = env::var("HOME");
    let local = env::var("LOCALAPPDATA");

    let home = if host_os == Some("linux") {
        path::PathBuf::from(home.unwrap())
    } else if host_os == Some("darwin") {
        path::PathBuf::from(home.unwrap()).join("Library")
    } else if host_os == Some("windows") {
        path::PathBuf::from(local.unwrap())
    } else {
        return Err(anyhow!("Unsupported host OS"));
    };

    let ndk_dir = || -> Option<path::PathBuf> {
        let ndk_env = env::var("ANDROID_NDK_HOME");
        if let Ok(ndk_env) = ndk_env {
            return Some(path::PathBuf::from(ndk_env));
        }

        let ndk_dir = home.join("Android/sdk/ndk");
        if !ndk_dir.exists() {
            return None;
        }

        // Find the highest version
        let versions = fs::read_dir(ndk_dir.clone());
        if versions.is_err() {
            return None;
        }

        let version = versions
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|dir| dir.file_name().to_str().map(ToOwned::to_owned))
            .filter_map(|dir| semver::Version::parse(&dir).ok())
            .max_by(semver::Version::cmp);

        version.as_ref()?;

        let version = version.unwrap();
        Some(ndk_dir.join(version.to_string()))
    }();

    if let Some(ndk_dir) = ndk_dir {
        let llvm_dir = if host_os == Some("linux") {
            "linux-x86_64"
        } else if host_os == Some("darwin") {
            "darwin-x86_64"
        } else if host_os == Some("windows") {
            "windows-x86_64"
        } else {
            return Err(anyhow!("Unsupported host OS"));
        };

        Ok(ndk_dir.join(format!("toolchains/llvm/prebuilt/{}", llvm_dir)))
    } else {
        Err(anyhow!("Android NDK not found, please set ANDROID_NDK_HOME to your NDK path"))
    }
}

fn host_os() -> Option<&'static str> {
    let host = env::var("HOST").unwrap();
    if host.contains("darwin") {
        Some("darwin")
    } else if host.contains("linux") {
        Some("linux")
    } else if host.contains("windows") {
        Some("windows")
    } else {
        None
    }
}
