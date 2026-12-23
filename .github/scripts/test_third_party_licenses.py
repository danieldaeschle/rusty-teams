import tempfile
import unittest
from pathlib import Path

from third_party_licenses import (
    LicenseError,
    check_pins,
    notice_files,
    render,
    shipped_on_any,
    shipped_packages,
)


def package(name, folder="", license_name="MIT", authors=()):
    return {
        "id": name,
        "name": name,
        "version": "1.0.0",
        "license": license_name,
        "authors": list(authors),
        "manifest_path": str(Path(folder) / "Cargo.toml"),
    }


def edge(name, *kinds):
    return {"pkg": name, "dep_kinds": [{"kind": kind} for kind in kinds]}


class TemporaryFolder(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    def write(self, path, text="text"):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text, encoding="utf-8")
        return file


def metadata(dependencies):
    names = {"app", "core", *dependencies, *(e["pkg"] for edges in dependencies.values() for e in edges)}
    return {
        "packages": [package(name) for name in names],
        "workspace_members": ["app", "core"],
        "resolve": {"nodes": [{"id": name, "deps": dependencies.get(name, [])} for name in names]},
    }


class ShippedPackagesTests(unittest.TestCase):
    def names(self, dependencies):
        return [found["name"] for found in shipped_packages(metadata(dependencies))]

    def test_follows_dependencies_through_the_workspace(self):
        self.assertEqual(
            self.names({"app": [edge("core", None)], "core": [edge("b", None)], "b": [edge("a", None)]}),
            ["a", "b"],
        )

    def test_leaves_out_build_and_dev_dependencies_and_what_only_they_use(self):
        self.assertEqual(
            self.names({"app": [edge("cc", "build"), edge("mock", "dev")], "cc": [edge("jobserver", None)]}),
            [],
        )

    def test_keeps_a_crate_that_is_also_a_build_dependency(self):
        self.assertEqual(self.names({"app": [edge("serde", "build", None)]}), ["serde"])

    def test_joins_the_targets_and_lists_a_crate_of_several_once(self):
        linux = metadata({"app": [edge("zbus", None), edge("serde", None)]})
        windows = metadata({"app": [edge("serde", None), edge("capture", None)], "cocoa": []})
        shipped = shipped_on_any([linux, windows])
        self.assertEqual([found["name"] for found in shipped], ["capture", "serde", "zbus"])


class NoticeFilesTests(TemporaryFolder):
    def found(self):
        return [path.relative_to(self.root).as_posix() for path in notice_files(self.root)]

    def test_finds_licenses_notices_and_those_of_bundled_code(self):
        expected = [
            ".licenses/Ann-MIT",
            "COPYING",
            "LICENSE-APACHE",
            "LICENSES/MPL-2.0.txt",
            "NOTICE.md",
            "PATENTS",
            "UNLICENSE",
            "freetype2/LICENSE.TXT",
            "freetype2/docs/FTL.TXT",
        ]
        for path in expected:
            self.write(path)
        self.assertEqual(self.found(), expected)

    def test_skips_code_with_such_a_name_and_folders_that_are_not_compiled(self):
        for path in (
            "src/copying.rs",
            "icons/copyright.svg",
            "tests/fonts/LICENSE.txt",
            "target/LICENSE",
            "LICENSE.orig",
        ):
            self.write(path)
        self.assertEqual(self.found(), [])


class RenderTests(TemporaryFolder):
    def test_a_text_two_crates_share_is_printed_once(self):
        self.write("a/LICENSE", "As is,\ndo what\nyou want\n")
        self.write("b/LICENSE", "As is, do what you\r\nwant")
        text = render([package("a", self.root / "a"), package("b", self.root / "b")], [], self.root)
        self.assertIn("a 1.0.0: MIT [1]\nb 1.0.0: MIT [1]\n", text)
        self.assertNotIn("[2]", text)

    def test_a_crate_without_a_file_gets_the_standard_text_and_its_authors(self):
        self.write("MIT.txt", "Permission is hereby granted")
        (self.root / "a").mkdir()
        crate = package("a", self.root / "a", "Zlib OR MIT", ["Ann <ann@example.com>", "Bo"])
        self.assertIn("Copyright (c) Ann, Bo\n\nPermission is hereby granted", render([crate], [], self.root))

    def test_a_crate_that_needs_two_licenses_does_not_pass_with_one(self):
        self.write("MIT.txt")
        (self.root / "a").mkdir()
        with self.assertRaisesRegex(LicenseError, "a 1.0.0 has no license text"):
            render([package("a", self.root / "a", "MIT AND ISC")], [], self.root)

    def test_a_nested_expression_fails_instead_of_losing_a_license(self):
        self.write("MIT.txt")
        self.write("Apache-2.0.txt")
        (self.root / "a").mkdir()
        for choice in ("MIT OR ISC", "MIT OR Apache-2.0 OR ISC"):
            crate = package("a", self.root / "a", f"({choice}) AND Unicode-3.0")
            with self.subTest(choice), self.assertRaisesRegex(LicenseError, "Unicode-3.0"):
                render([crate], [], self.root)

    def test_a_license_file_that_only_points_elsewhere_does_not_count(self):
        self.write("MIT.txt", "Permission is hereby granted")
        self.write("a/LICENSE-MIT", "../LICENSE-MIT")
        self.write("b/COPYING", "Copyright Bo\nMIT License: https://opensource.org/licenses/MIT")
        text = render([package("a", self.root / "a"), package("b", self.root / "b")], [], self.root)
        self.assertNotIn("../LICENSE-MIT", text)
        self.assertIn("a 1.0.0: MIT [1]\nb 1.0.0: MIT [2] [3]\n", text)
        self.assertIn("Copyright Bo", text)
        self.assertIn("Copyright (c) the b authors\n\nPermission is hereby granted", text)

    def test_a_crate_without_terms_gets_the_text_we_keep_for_it(self):
        self.write("MIT.txt")
        self.write("a.txt", "Copyright Ann, as is")
        self.write("a/LICENSE", "./../LICENSE")
        text = render([package("a", self.root / "a")], [], self.root)
        self.assertIn("Copyright Ann, as is", text)
        self.assertNotIn("the a authors", text)

    def test_a_crate_with_only_the_notice_of_its_icons_gets_its_own_license_too(self):
        self.write("Apache-2.0.txt", "Apache License")
        self.write("a/LICENSE-LUCIDE", "Lucide icons")
        crate = package("gpui-kit-assets", self.root / "a", "Apache-2.0")
        text = render([crate], [], self.root)
        self.assertIn("gpui-kit-assets 1.0.0: Apache-2.0 [1] [2]\n", text)
        self.assertIn("Lucide icons", text)
        self.assertIn("Apache License", text)


class PinTests(TemporaryFolder):
    def test_notices_of_another_version_of_a_prebuilt_library_fail(self):
        self.write("vendor/webrtc-sys-build/src/lib.rs", 'pub const WEBRTC_TAG: &str = "webrtc-2";')
        self.write("tools/onnxruntime-dll/Cargo.lock", 'name = "ort-sys"\nversion = "2.0.0"\n')
        self.write("packaging/linux/package.sh", "  RUNTIME_VERSION=20251108\n")
        self.write("packaging/licenses/appimage-runtime.txt", "<!-- type2-runtime 20251108: notices -->")
        self.write("packaging/licenses/onnxruntime.txt", "<!-- ort-sys 2.0.0: notices -->")
        self.write("packaging/licenses/libwebrtc.md", "<!-- webrtc-2: notices -->")
        check_pins(self.root)
        self.write("packaging/licenses/libwebrtc.md", "<!-- webrtc-1: notices -->")
        with self.assertRaisesRegex(LicenseError, "libwebrtc.md is not for webrtc-2"):
            check_pins(self.root)


if __name__ == "__main__":
    unittest.main()
