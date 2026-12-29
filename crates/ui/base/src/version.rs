use std::sync::OnceLock;

use crate::repository::repository_url;

static BUILD_VERSION: OnceLock<&'static str> = OnceLock::new();

pub fn set_build_version(version: &'static str) {
    let _ = BUILD_VERSION.set(version);
}

pub fn build_version() -> &'static str {
    BUILD_VERSION.get().copied().unwrap_or("unknown")
}

static RELEASE_TAG: OnceLock<&'static str> = OnceLock::new();

pub fn set_release_tag(tag: &'static str) {
    let _ = RELEASE_TAG.set(tag);
}

/// Set only in builds of a `v*` tag, so local and deployed dev builds never pull a GitHub release.
pub fn release_tag() -> Option<&'static str> {
    RELEASE_TAG.get().copied()
}

/// The release this build counts as: its tag in CI builds (a nightly included), the
/// workspace version (kept equal to the latest release) in a local build.
pub fn running_release() -> &'static str {
    release_tag().unwrap_or(concat!("v", env!("CARGO_PKG_VERSION")))
}

/// The licenses of the third-party code in this release, which every release carries as a file.
pub fn third_party_notice_url() -> String {
    let tag = running_release();
    let version = tag.trim_start_matches('v');
    repository_url(&format!(
        "releases/download/{tag}/rusty-teams-{version}-THIRD_PARTY_LICENSES.txt"
    ))
}
