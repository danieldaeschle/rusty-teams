#!/usr/bin/env python3
"""Check whether LiveKit has published a newer prebuilt libwebrtc release."""

from __future__ import annotations

import argparse
import json
import re
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_PIN_FILE = ROOT / "vendor" / "webrtc-sys-build" / "src" / "lib.rs"
RELEASES_URL = "https://api.github.com/repos/livekit/rust-sdks/releases?per_page=30"
PIN_RE = re.compile(r'pub\s+const\s+WEBRTC_TAG\s*:\s*&str\s*=\s*"([^"]+)"')
TAG_RE = re.compile(r"^webrtc-[0-9a-f]+$")


def read_pinned_tag(pin_file: Path = DEFAULT_PIN_FILE) -> str:
    text = pin_file.read_text(encoding="utf-8")
    match = PIN_RE.search(text)
    if not match:
        raise ValueError(f"Could not find WEBRTC_TAG in {pin_file}")
    return match.group(1)


def latest_webrtc_release(releases: list[dict]) -> dict | None:
    candidates = [
        rel
        for rel in releases
        if not rel.get("draft")
        and not rel.get("prerelease")
        and TAG_RE.match(str(rel.get("tag_name", "")))
    ]
    if not candidates:
        return None
    candidates.sort(key=lambda rel: str(rel.get("published_at", "")), reverse=True)
    return candidates[0]


def fetch_releases(url: str = RELEASES_URL) -> list[dict]:
    req = urllib.request.Request(
        url,
        headers={
            "Accept": "application/vnd.github+json",
            "User-Agent": "rusty-teams-libwebrtc-check",
        },
    )
    with urllib.request.urlopen(req, timeout=20) as resp:
        return json.loads(resp.read().decode("utf-8"))


def check_for_update(
    pin_file: Path = DEFAULT_PIN_FILE,
    releases: list[dict] | None = None,
) -> dict:
    pinned = read_pinned_tag(pin_file)
    if releases is None:
        releases = fetch_releases()
    latest = latest_webrtc_release(releases)
    latest_tag = latest["tag_name"] if latest else None
    outdated = bool(latest_tag and latest_tag != pinned)
    return {
        "pinned": pinned,
        "latest": latest_tag,
        "published_at": latest.get("published_at") if latest else None,
        "url": latest.get("html_url") if latest else None,
        "outdated": outdated,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pin-file", type=Path, default=DEFAULT_PIN_FILE)
    parser.add_argument("--json", action="store_true", help="Print JSON output")
    parser.add_argument(
        "--fail-on-update",
        action="store_true",
        help="Exit with code 1 when a newer webrtc-* release exists",
    )
    args = parser.parse_args(argv)
    result = check_for_update(args.pin_file)
    if args.json:
        print(json.dumps(result, indent=2))
    else:
        print(f"Pinned: {result['pinned']}")
        print(f"Latest: {result['latest']} ({result['published_at']})")
        if result["outdated"]:
            print(f"Update available: {result['url']}")
    return 1 if (args.fail_on_update and result["outdated"]) else 0


if __name__ == "__main__":
    sys.exit(main())
