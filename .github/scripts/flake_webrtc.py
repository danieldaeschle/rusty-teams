"""Keeps the libwebrtc inputs of flake.nix on the tag vendor/webrtc-sys expects (.github/workflows/flake.yml).

The tag is WEBRTC_TAG in the webrtc-sys-build crate that Cargo.lock pins. On a mismatch it rewrites the
input URLs in flake.nix and writes `tag=<new tag>` to GITHUB_OUTPUT; the workflow then relocks the flake
and opens a pull request.
"""

import io
import os
import re
import sys
import tarfile
import urllib.request

BUILD_CRATE = "webrtc-sys-build"
LOCK_ENTRY = re.compile(
    r'\[\[package\]\]\nname = "webrtc-sys-build"\nversion = "([^"]+)"\nsource = "registry\+https://github.com/rust-lang/crates.io-index"'
)
CRATE_TAG = re.compile(r'pub const WEBRTC_TAG: &str = "([^"]+)";')
FLAKE_TAG = re.compile(r"(livekit/rust-sdks/releases/download/)([^/]+)/")


def locked_version(cargo_lock: str) -> str:
    versions = set(LOCK_ENTRY.findall(cargo_lock))
    if len(versions) != 1:
        raise ValueError(f"expected one {BUILD_CRATE} from crates.io in Cargo.lock, found {sorted(versions)}")
    return versions.pop()


def crate_tag(lib_rs: str) -> str:
    match = CRATE_TAG.search(lib_rs)
    if not match:
        raise ValueError(f"no WEBRTC_TAG in {BUILD_CRATE}")
    return match.group(1)


def flake_tag(flake_nix: str) -> str:
    tags = {match.group(2) for match in FLAKE_TAG.finditer(flake_nix)}
    if len(tags) != 1:
        raise ValueError(f"expected one libwebrtc tag in flake.nix, found {sorted(tags)}")
    return tags.pop()


def retag(flake_nix: str, tag: str) -> str:
    return FLAKE_TAG.sub(lambda match: f"{match.group(1)}{tag}/", flake_nix)


def fetch_crate_lib(version: str) -> str:
    url = f"https://static.crates.io/crates/{BUILD_CRATE}/{BUILD_CRATE}-{version}.crate"
    with urllib.request.urlopen(url, timeout=60) as response:
        archive = tarfile.open(fileobj=io.BytesIO(response.read()), mode="r:gz")
    member = archive.extractfile(f"{BUILD_CRATE}-{version}/src/lib.rs")
    if member is None:
        raise ValueError(f"no src/lib.rs in {url}")
    return member.read().decode()


def main() -> int:
    with open("Cargo.lock", encoding="utf-8") as file:
        version = locked_version(file.read())
    expected = crate_tag(fetch_crate_lib(version))
    with open("flake.nix", encoding="utf-8") as file:
        flake = file.read()
    current = flake_tag(flake)
    print(f"{BUILD_CRATE} {version} expects {expected}, flake.nix has {current}")
    if current == expected:
        return 0
    with open("flake.nix", "w", encoding="utf-8") as file:
        file.write(retag(flake, expected))
    if output := os.environ.get("GITHUB_OUTPUT"):
        with open(output, "a", encoding="utf-8") as file:
            file.write(f"tag={expected}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
