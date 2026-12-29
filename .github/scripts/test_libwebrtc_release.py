import tempfile
import unittest
from pathlib import Path

from libwebrtc_release import newest_build, pinned_tag


def release(tag: str, day: str, **state) -> dict:
    return {"tag_name": tag, "published_at": f"{day}T00:00:00Z", **state}


class LibwebrtcReleaseTests(unittest.TestCase):
    def test_the_repository_pins_a_build(self):
        self.assertRegex(pinned_tag(), r"^webrtc-[0-9a-f]+$")

    def test_a_missing_pin_is_an_error(self):
        with tempfile.TemporaryDirectory() as folder:
            pin_file = Path(folder) / "lib.rs"
            pin_file.write_text("", encoding="utf-8")
            with self.assertRaises(ValueError):
                pinned_tag(pin_file)

    def test_the_newest_published_build_counts(self):
        page = [
            release("livekit/v0.9.0", "2026-12-20"),
            release("webrtc-aaaaaaa", "2026-12-12", draft=True),
            release("webrtc-51ef663", "2026-05-13"),
            release("webrtc-83af826", "2026-11-10", prerelease=True),
            release("webrtc-a6e4448", "2026-12-02", prerelease=True),
        ]
        self.assertEqual(newest_build([page])["tag_name"], "webrtc-a6e4448")

    def test_a_build_on_a_later_page_is_found(self):
        pages = [[release("webrtc-51ef663", "2026-05-13")], [release("webrtc-a6e4448", "2026-12-02")]]
        self.assertEqual(newest_build(pages)["tag_name"], "webrtc-a6e4448")

    def test_no_build_at_all_is_an_error(self):
        with self.assertRaises(ValueError):
            newest_build([[release("livekit/v0.9.0", "2026-12-20")]])


if __name__ == "__main__":
    unittest.main()
