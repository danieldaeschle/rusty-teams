import unittest
from pathlib import Path

from flake_webrtc import BUILD_CRATE_LIB, crate_tag, flake_tag, retag

FLAKE = """    libwebrtc-x86_64-linux = {
      url = "https://github.com/livekit/rust-sdks/releases/download/webrtc-89d790b/webrtc-linux-x64-release.zip";
    };
    libwebrtc-aarch64-linux = {
      url = "https://github.com/livekit/rust-sdks/releases/download/webrtc-89d790b/webrtc-linux-arm64-release.zip";
    };
"""


class TagTests(unittest.TestCase):
    def test_the_vendored_build_crate_names_a_tag(self):
        root = Path(__file__).resolve().parents[2]
        lib_rs = (root / BUILD_CRATE_LIB).read_text(encoding="utf-8")
        self.assertRegex(crate_tag(lib_rs), r"^webrtc-[0-9a-f]+$")

    def test_reads_the_tag_the_crate_downloads(self):
        self.assertEqual(crate_tag('pub const WEBRTC_TAG: &str = "webrtc-89d790b";\n'), "webrtc-89d790b")

    def test_both_inputs_move_to_the_new_tag(self):
        self.assertEqual(flake_tag(FLAKE), "webrtc-89d790b")
        updated = retag(FLAKE, "webrtc-1234abc")
        self.assertEqual(flake_tag(updated), "webrtc-1234abc")
        self.assertEqual(updated, FLAKE.replace("webrtc-89d790b", "webrtc-1234abc"))

    def test_inputs_on_different_tags_are_an_error(self):
        with self.assertRaises(ValueError):
            flake_tag(FLAKE.replace("webrtc-89d790b/webrtc-linux-arm64", "webrtc-0000000/webrtc-linux-arm64"))


if __name__ == "__main__":
    unittest.main()
