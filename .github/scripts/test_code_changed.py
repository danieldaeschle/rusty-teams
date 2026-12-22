import unittest

from code_changed import needs_macos, needs_tests


class NeedsTestsTests(unittest.TestCase):
    def test_docs_and_gate_changes_skip_the_tests(self):
        paths = [
            "docs/decisions/0046-linux-tray-icon-carries-the-presence.md",
            "AGENTS.md",
            "CONTRIBUTING.md",
            ".github/scripts/pr_gate.py",
            ".github/workflows/build.yml",
            "Casks/rusty-teams.rb",
            "site/index.html",
            "THIRD_PARTY_LICENSES",
        ]
        self.assertFalse(needs_tests(paths))

    def test_any_code_path_runs_the_tests(self):
        for path in (
            "crates/ui/sidebar/src/views/sidebar.rs",
            "vendor/gpui-pre/src/gpui.rs",
            "Cargo.lock",
            ".cargo/config.toml",
            "README.md",
            "scripts/gpui-windows-patches/0001.patch",
            "tools/onnxruntime-dll/src/lib.rs",
            ".github/workflows/test.yml",
            ".github/actions/setup-linux/action.yml",
            "crates/app/README.md",
            ".github/scripts/code_changed.py",
        ):
            self.assertTrue(needs_tests(["docs/a.md", path]), path)

    def test_a_file_moved_out_of_the_code_runs_the_tests(self):
        # The workflow lists a rename's old path next to its new one.
        self.assertTrue(needs_tests(["docs/foo.rs", "crates/x/src/foo.rs"]))

    def test_an_empty_list_runs_the_tests(self):
        self.assertTrue(needs_tests([]))
        self.assertTrue(needs_tests(["", "  "]))


FILES = {
    "crates/ui/sidebar/src/views/sidebar.rs": "fn draw() {}\n",
    "crates/app/src/main.rs": '#[cfg(target_os = "macos")]\nmod app_menu;\n',
    "crates/ui/desktop/src/notify/center.rs": "// Notification Center on macOS\n",
    "crates/core/src/macros.rs": "macro_rules! m { () => {} }\n",
    "crates/calling/src/segmentation/runtime.rs": '#[cfg(not(any(windows, target_os = "linux")))]\nfn f() {}\n',
}


class NeedsMacosTests(unittest.TestCase):
    def needs(self, *paths):
        return needs_macos(list(paths), FILES.get)

    def test_code_without_macos_skips_the_macos_check(self):
        self.assertFalse(self.needs("crates/ui/sidebar/src/views/sidebar.rs", "docs/a.md"))
        # "macros" is not "mac".
        self.assertFalse(self.needs("crates/core/src/macros.rs"))

    def test_macos_text_in_a_changed_file_runs_the_check(self):
        self.assertTrue(self.needs("crates/ui/sidebar/src/views/sidebar.rs", "crates/app/src/main.rs"))
        self.assertTrue(self.needs("crates/ui/desktop/src/notify/center.rs"))
        # Neither Windows nor Linux: only macOS compiles it.
        self.assertTrue(self.needs("crates/calling/src/segmentation/runtime.rs"))

    def test_macos_paths_and_build_files_run_the_check_unread(self):
        for path in (
            "crates/ui/desktop/src/notify/platform/macos_badge.rs",
            "crates/app/src/mac_terminate.rs",
            "vendor/gpui-pre/src/gpui.rs",
            "Cargo.lock",
            "crates/calling/Cargo.toml",
            "crates/app/build.rs",
            ".cargo/config.toml",
            ".github/workflows/test.yml",
            ".github/scripts/code_changed.py",
        ):
            self.assertTrue(needs_macos([path], lambda _: self.fail("read")), path)

    def test_a_file_that_is_not_there_runs_the_check(self):
        # Deleted, or outside the checkout.
        self.assertTrue(self.needs("crates/app/src/gone.rs"))

    def test_docs_only_and_an_empty_list(self):
        self.assertFalse(self.needs("docs/a.md", "AGENTS.md"))
        self.assertTrue(self.needs())


if __name__ == "__main__":
    unittest.main()
