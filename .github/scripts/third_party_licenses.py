#!/usr/bin/env python3
"""Writes THIRD_PARTY_LICENSES, the notices for the third-party code and assets in a release.

    python3 .github/scripts/third_party_licenses.py FILE     write the notices to FILE
    python3 .github/scripts/third_party_licenses.py --check  only check that they are complete

The packaging scripts write it for the source they package, so it is not in git. Every package
ships it next to LICENSE. It holds:

- every crate the app links on a platform we release for, with the license and notice files
  in the crate. Build and dev dependencies are not in the binary and are left out.
- the fonts, icons, emoji and models built into the binary (`ASSETS`).
- the prebuilt native libraries, whose notices are not in a crate: packaging/licenses/.

A crate published without a license file gets the standard text of its license from
packaging/licenses/ and the authors its Cargo.toml names. The script fails when that folder
lacks the text. Which licenses are allowed at all is deny.toml's job.

It needs cargo and the crates' sources, no build.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from collections.abc import Iterable
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
TEXTS = ROOT / "packaging" / "licenses"
APP = "app"

# The platforms build.yml releases, plus Intel Macs and ARM Linux, which build from source.
TARGETS = (
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
)

# Name, SPDX license, files with the notice.
ASSETS = (
    ("Google Sans Flex (font)", "OFL-1.1", ["crates/app/assets/fonts/OFL.txt"]),
    (
        "Noto Color Emoji (font)",
        "OFL-1.1",
        ["crates/app/assets/fonts/NotoColorEmoji.txt", "crates/app/assets/fonts/OFL.txt"],
    ),
    ("Material Symbols (icons)", "Apache-2.0", ["crates/app/assets/symbols/LICENSE-MATERIAL-SYMBOLS"]),
    ("Emojibase (emoji data)", "MIT", ["crates/app/assets/emoji/LICENSE-emojibase"]),
    ("Fluent Emoji (emoji pictures)", "MIT", ["crates/app/assets/fluent-emoji/LICENSE"]),
    (
        "PP-HumanSeg (model)",
        "Apache-2.0",
        ["crates/calling/assets/PP_HUMANSEG_LICENSE.md", "packaging/licenses/Apache-2.0.txt"],
    ),
    (
        "MediaPipe Selfie Segmentation (model)",
        "Apache-2.0",
        ["crates/calling/assets/SELFIE_SEGMENTATION_LICENSE.md", "packaging/licenses/Apache-2.0.txt"],
    ),
    (
        "Rust standard library",
        "Apache-2.0 OR MIT, and others",
        ["packaging/licenses/rust-std.txt", "packaging/licenses/Apache-2.0.txt"],
    ),
    ("libwebrtc and the libraries in it", "BSD-3-Clause and others", ["packaging/licenses/libwebrtc.md"]),
    (
        "ONNX Runtime and the libraries in it (Windows)",
        "MIT and others",
        ["packaging/licenses/onnxruntime.txt"],
    ),
    (
        "AppImage runtime and the libraries in it (AppImage)",
        "MIT, LGPL-2.1 and others",
        ["packaging/licenses/appimage-runtime.txt"],
    ),
)

# The notices of a prebuilt library belong to one version of it. The first line of the notice
# file names that version; the version we build with is read from the source on the right.
PINS = (
    ("libwebrtc.md", "vendor/webrtc-sys-build/src/lib.rs", r'WEBRTC_TAG: &str = "([^"]+)"', "{}"),
    (
        "onnxruntime.txt",
        "tools/onnxruntime-dll/Cargo.lock",
        r'name = "ort-sys"\nversion = "([^"]+)"',
        "ort-sys {}",
    ),
    ("appimage-runtime.txt", "packaging/linux/package.sh", r"\bRUNTIME_VERSION=(\S+)", "type2-runtime {}"),
)

# This crate's files have only the notice of the icons in it, so it gets the text of its license too.
WITHOUT_OWN_TEXT = {"gpui-kit-assets"}
# A file that is only the path of one outside the crate (a symlink packed as text).
POINTER = re.compile(r"(\.{1,2}/)+\S+")
# Every license text disclaims warranty. A file without that only names the license.
TERMS = re.compile(r"warrant|\bas[- ]is\b", re.IGNORECASE)

# PATENTS is the grant next to an AV1 license, FTL.TXT the license of FreeType.
NOTICE_FILE = re.compile(
    r"^((un)?licen[cs]es?|copying|copyright|notices?|patents|ftl|third[-_ ]?party[-_ ]?(licen[cs]es?|notices?))"
    r"([-_.].*)?$",
    re.IGNORECASE,
)
# `copying.rs` is code, `copyright.svg` an icon.
NOT_NOTICE = {
    ".rs",
    ".svg",
    ".png",
    ".html",
    ".toml",
    ".json",
    ".py",
    ".c",
    ".h",
    ".hunspell",
    ".orig",
    ".rej",
}
# Folders of a crate that are not compiled into it.
NOT_SHIPPED = {"tests", "test", "benches", "examples", "scripts", "cmake", "target"}

RULE = "=" * 80
HEADER = """\
Third-party licenses

Rusty Teams itself is under the MIT license, see LICENSE. It contains the third-party code
and assets listed here, each under its own license. The list comes first, the license texts
follow; the numbers in brackets point to them. The source of a crate is at
https://crates.io/crates/<name>/<version>, and for one we changed in vendor/ of
https://github.com/danieldaeschle/rusty-teams.

Generated by .github/scripts/third_party_licenses.py. Do not edit.
"""


class LicenseError(Exception):
    pass


def shipped_packages(metadata: dict) -> list[dict]:
    """The third-party packages the app links: reachable from it without build or dev dependencies."""
    packages = {package["id"]: package for package in metadata["packages"]}
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    members = set(metadata["workspace_members"])
    pending = [member for member in members if packages[member]["name"] == APP]
    if not pending:
        raise LicenseError(f"no workspace package named {APP}")
    reached: set[str] = set()
    while pending:
        package_id = pending.pop()
        if package_id in reached:
            continue
        reached.add(package_id)
        for dependency in nodes[package_id]["deps"]:
            if any(kind["kind"] is None for kind in dependency["dep_kinds"]):
                pending.append(dependency["pkg"])
    third_party = [packages[package_id] for package_id in reached - members]
    return sorted(third_party, key=lambda package: (package["name"], package["version"]))


def shipped_on_any(targets: Iterable[dict]) -> list[dict]:
    """The packages the app links on at least one target, from the metadata of each target."""
    shipped = {package["id"]: package for metadata in targets for package in shipped_packages(metadata)}
    return sorted(shipped.values(), key=lambda package: (package["name"], package["version"]))


def notice_files(folder: Path) -> list[Path]:
    found = []
    for path in folder.rglob("*"):
        inside = path.relative_to(folder).parts
        if any(part in NOT_SHIPPED for part in inside[:-1]) or path.suffix.lower() in NOT_NOTICE:
            continue
        # `LICENSES/MIT.txt`, `.licenses/Ann-MIT`: the folder has the telling name, not the file.
        in_license_folder = len(inside) > 1 and inside[-2].lower().lstrip(".") in ("licenses", "license")
        if (NOTICE_FILE.match(path.name) or in_license_folder) and path.is_file():
            found.append(path)
    return sorted(found, key=lambda path: path.relative_to(folder).as_posix())


def read(path: Path) -> str:
    lines = path.read_text(encoding="utf-8-sig", errors="replace").splitlines()
    return "\n".join(line.rstrip() for line in lines).strip("\n")


def standard_texts(package: dict, texts: Path) -> list[str]:
    """For a crate without a license text: the one we keep under its name, else the first license of
    its expression we have a text for."""
    own = texts / f"{package['name']}.txt"
    if own.is_file():
        return [read(own)]
    expression = package["license"] or ""
    # `MIT/Apache-2.0` is the old spelling of OR. AND needs every text. Splitting a nested
    # expression could lose a license it needs, so that one fails below.
    alternatives = [] if "(" in expression else re.split(r"\s+OR\s+|/", expression)
    for alternative in alternatives:
        paths = [texts / f"{name.strip()}.txt" for name in alternative.split(" AND ")]
        if all(path.is_file() for path in paths):
            authors = ", ".join(re.sub(r"\s*<[^>]*>", "", author) for author in package["authors"])
            holder = f"Copyright (c) {authors or 'the ' + package['name'] + ' authors'}"
            return [f"{holder}\n\n{read(path)}" for path in paths]
    raise LicenseError(
        f"{package['name']} {package['version']} has no license text, and packaging/licenses/ "
        f"has no text for its license ({expression or 'none given'})"
    )


def check_pins(root: Path) -> None:
    for name, source, pattern, wording in PINS:
        match = re.search(pattern, (root / source).read_text(encoding="utf-8"))
        if match is None:
            raise LicenseError(f"no version found in {source}")
        version = wording.format(match[1])
        notice = root / "packaging" / "licenses" / name
        with notice.open(encoding="utf-8") as file:
            first_line = file.readline()
        if f" {version}:" not in first_line:
            raise LicenseError(
                f"packaging/licenses/{name} is not for {version} ({source}): "
                "replace it with the notices of that version and name it in the first line"
            )


def render(packages: list[dict], assets: list[tuple[str, str, list[str]]], texts: Path) -> str:
    numbers: dict[str, int] = {}
    bodies: list[str] = []

    def number(text: str) -> int:
        # The same license comes with other line breaks in every second crate.
        key = " ".join(text.split())
        if key not in numbers:
            bodies.append(text)
            numbers[key] = len(bodies)
        return numbers[key]

    def references(found: list[str]) -> str:
        return " ".join(f"[{index}]" for index in dict.fromkeys(map(number, found)))

    lines = [HEADER, RULE, "Assets and native libraries", RULE, ""]
    for name, license_name, found in assets:
        lines.append(f"{name}: {license_name} {references(found)}")
    lines += ["", RULE, "Rust crates", RULE, ""]
    for package in packages:
        folder = Path(package["manifest_path"]).parent
        found = [text for path in notice_files(folder) if (text := read(path)) and not POINTER.fullmatch(text)]
        if not any(map(TERMS.search, found)) or package["name"] in WITHOUT_OWN_TEXT:
            found += standard_texts(package, texts)
        license_name = package["license"] or "see text"
        lines.append(f"{package['name']} {package['version']}: {license_name} {references(found)}")
    for index, body in enumerate(bodies, 1):
        lines += ["", RULE, f"[{index}]", RULE, "", body]
    return "\n".join(lines) + "\n"


def generate(root: Path) -> str:
    check_pins(root)
    # One target per call: on a Mac, cargo 1.100 panics when it filters for Linux and Windows together.
    command = ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform"]
    packages = shipped_on_any(
        json.loads(subprocess.run([*command, target], cwd=root, check=True, stdout=subprocess.PIPE).stdout)
        for target in TARGETS
    )
    assets = [
        (name, license_name, [read(root / file) for file in files]) for name, license_name, files in ASSETS
    ]
    return render(packages, assets, TEXTS)


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    target = parser.add_mutually_exclusive_group(required=True)
    target.add_argument("output", nargs="?", type=Path, metavar="FILE", help="where to write the notices")
    target.add_argument("--check", action="store_true", help="write nothing, exit 1 when a notice is missing")
    arguments = parser.parse_args()
    try:
        text = generate(ROOT)
    except LicenseError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    if arguments.output:
        # Not write_text: its newline needs Python 3.10, the Xcode tools bring 3.9.
        with arguments.output.open("w", encoding="utf-8", newline="\n") as file:
            file.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
