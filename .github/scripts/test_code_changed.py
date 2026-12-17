import unittest

from code_changed import needs_tests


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
        ]
        self.assertFalse(needs_tests(paths))

    def test_any_code_path_runs_the_tests(self):
        for path in (
            "crates/app/src/views/sidebar.rs",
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


if __name__ == "__main__":
    unittest.main()
