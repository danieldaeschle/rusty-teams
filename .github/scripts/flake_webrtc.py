"""Keeps the libwebrtc inputs of flake.nix on the tag vendor/webrtc-sys expects (.github/workflows/flake.yml).

The tag is WEBRTC_TAG in vendor/webrtc-sys-build, the build crate the workspace patches in. On a mismatch it rewrites the
input URLs in flake.nix and writes `tag=<new tag>` to GITHUB_OUTPUT; the workflow then relocks the flake
and opens a pull request.
"""

import os
import re
import sys

BUILD_CRATE = "webrtc-sys-build"
BUILD_CRATE_LIB = "vendor/webrtc-sys-build/src/lib.rs"
CRATE_TAG = re.compile(r'pub const WEBRTC_TAG: &str = "([^"]+)";')
FLAKE_TAG = re.compile(r"(livekit/rust-sdks/releases/download/)([^/]+)/")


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


def main() -> int:
    with open(BUILD_CRATE_LIB, encoding="utf-8") as file:
        expected = crate_tag(file.read())
    with open("flake.nix", encoding="utf-8") as file:
        flake = file.read()
    current = flake_tag(flake)
    print(f"{BUILD_CRATE_LIB} expects {expected}, flake.nix has {current}")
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
