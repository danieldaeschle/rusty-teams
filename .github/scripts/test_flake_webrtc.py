import unittest

from flake_webrtc import crate_tag, flake_tag, locked_version, retag

CARGO_LOCK = """[[package]]
name = "webrtc-sys"
version = "0.3.48"

[[package]]
name = "webrtc-sys-build"
version = "0.3.19"
source = "registry+https://github.com/rust-lang/crates.io-index"
"""

FLAKE = """    libwebrtc-x86_64-linux = {
      url = "https://github.com/livekit/rust-sdks/releases/download/webrtc-89d790b/webrtc-linux-x64-release.zip";
    };
    libwebrtc-aarch64-linux = {
      url = "https://github.com/livekit/rust-sdks/releases/download/webrtc-89d790b/webrtc-linux-arm64-release.zip";
    };
"""


class TagTests(unittest.TestCase):
    def test_reads_the_build_crate_version_not_webrtc_sys(self):
        self.assertEqual(locked_version(CARGO_LOCK), "0.3.19")

    def test_a_patched_build_crate_is_an_error_not_the_upstream_tag(self):
        patched = CARGO_LOCK.replace(
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n', ""
        )
        with self.assertRaises(ValueError):
            locked_version(patched)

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
