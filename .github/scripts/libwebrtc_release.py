#!/usr/bin/env python3
"""Says whether LiveKit published a newer prebuilt libwebrtc than the pinned one.

Nothing else looks: Dependabot ignores the vendored crates, and cargo deny knows no C++ code.
With --issue it opens one issue for a newer release.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PIN_FILE = ROOT / "vendor" / "webrtc-sys-build" / "src" / "lib.rs"
RELEASES_URL = "https://api.github.com/repos/livekit/rust-sdks/releases?per_page=100&page="
MAX_PAGES = 10
PIN = re.compile(r'pub\s+const\s+WEBRTC_TAG\s*:\s*&str\s*=\s*"([^"]+)"')
TAG = re.compile(r"^webrtc-[0-9a-f]+$")


def pinned_tag(pin_file: Path = PIN_FILE) -> str:
    match = PIN.search(pin_file.read_text(encoding="utf-8"))
    if not match:
        raise ValueError(f"no WEBRTC_TAG in {pin_file}")
    return match.group(1)


def is_published_build(release: dict) -> bool:
    """LiveKit marks every build as a pre-release, also the ones its crates use."""
    return not release.get("draft") and TAG.match(str(release.get("tag_name", ""))) is not None


def newest_build(pages) -> dict:
    """Of all pages: GitHub does not list the releases by the day they were published."""
    builds = [release for releases in pages for release in releases if is_published_build(release)]
    if not builds:
        raise ValueError("no libwebrtc release found")
    return max(builds, key=lambda release: str(release.get("published_at", "")))


def fetch_pages():
    for page in range(1, MAX_PAGES + 1):
        request = urllib.request.Request(
            f"{RELEASES_URL}{page}",
            headers={
                "Accept": "application/vnd.github+json",
                "User-Agent": "libwebrtc-release-check",
            },
        )
        with urllib.request.urlopen(request, timeout=20) as answer:
            releases = json.load(answer)
        if not releases:
            return
        yield releases


def issue_title(release: dict) -> str:
    return f"Task: update libwebrtc to {release['tag_name']}"


def open_issue(release: dict, pinned: str) -> None:
    title = issue_title(release)
    search = ["gh", "issue", "list", "--state", "all", "--search", f'in:title "{title}"']
    if subprocess.run(search, check=True, capture_output=True, text=True).stdout.strip():
        print("there is an issue for it already")
        return
    body = (
        f"LiveKit published [{release['tag_name']}]({release['html_url']}) on "
        f"{str(release.get('published_at', ''))[:10]}. The app uses `{pinned}`.\n\n"
        "The tag is in `vendor/webrtc-sys-build/src/lib.rs`, the local patches are listed in "
        "`vendor/webrtc-sys/PATCH.md`."
    )
    create = ["gh", "issue", "create", "--title", title, "--body", body, "--label", "area: calls"]
    subprocess.run(create, check=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--issue", action="store_true", help="open an issue for a newer release")
    arguments = parser.parse_args()
    pinned = pinned_tag()
    newest = newest_build(fetch_pages())
    print(f"pinned {pinned}, newest {newest['tag_name']} of {newest.get('published_at')}")
    if newest["tag_name"] != pinned and arguments.issue:
        open_issue(newest, pinned)
    return 0


if __name__ == "__main__":
    sys.exit(main())
