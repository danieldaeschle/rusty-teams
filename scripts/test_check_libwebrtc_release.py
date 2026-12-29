"""Offline unit tests for scripts/check_libwebrtc_release.py."""

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_libwebrtc_release import check_for_update, latest_webrtc_release, read_pinned_tag


class CheckLibwebrtcReleaseTests(unittest.TestCase):
    def test_reads_pinned_tag_from_repo_file(self):
        tag = read_pinned_tag()
        self.assertRegex(tag, r"^webrtc-[0-9a-f]+$")

    def test_selects_latest_non_draft_webrtc_release(self):
        releases = [
            {"tag_name": "v0.1.0", "published_at": "2026-12-10T00:00:00Z"},
            {"tag_name": "webrtc-draft1", "draft": True, "published_at": "2026-12-09T00:00:00Z"},
            {"tag_name": "webrtc-83af826", "published_at": "2026-11-10T00:00:00Z"},
            {"tag_name": "webrtc-a6e4448", "published_at": "2026-12-02T00:00:00Z"},
        ]
        latest = latest_webrtc_release(releases)
        self.assertEqual(latest["tag_name"], "webrtc-a6e4448")

    def test_detects_outdated_and_up_to_date_pins(self):
        with tempfile.TemporaryDirectory() as tmp:
            pin_file = Path(tmp) / "lib.rs"
            pin_file.write_text('pub const WEBRTC_TAG: &str = "webrtc-89d790b";\n', encoding="utf-8")
            releases = [
                {
                    "tag_name": "webrtc-a6e4448",
                    "published_at": "2026-12-02T00:00:00Z",
                    "html_url": "https://github.com/livekit/rust-sdks/releases/tag/webrtc-a6e4448",
                }
            ]
            outdated = check_for_update(pin_file, releases)
            self.assertTrue(outdated["outdated"])
            self.assertEqual(outdated["latest"], "webrtc-a6e4448")

            pin_file.write_text('pub const WEBRTC_TAG: &str = "webrtc-a6e4448";\n', encoding="utf-8")
            current = check_for_update(pin_file, releases)
            self.assertFalse(current["outdated"])


if __name__ == "__main__":
    unittest.main()
