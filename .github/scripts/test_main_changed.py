import unittest

from code_changed import needs_tests
from main_changed import MAX_FILES, changed_files, tested_commits


def run(number, **jobs):
    names = {"linux": "Linux", "windows": "Windows", "macos": "macOS check"}
    return {
        "id": number,
        "head_sha": f"sha{number}",
        "jobs": [{"name": names[key], "conclusion": value} for key, value in jobs.items()],
    }


def tested(*runs, run_id=100):
    jobs = {item["id"]: item["jobs"] for item in runs}
    return tested_commits(list(runs), run_id, jobs.__getitem__)


GREEN = {"linux": "success", "windows": "success", "macos": "success"}


class TestedCommitsTests(unittest.TestCase):
    def test_a_replaced_or_skipped_run_does_not_count(self):
        # #1141: the code commit was cancelled, the docs commit after it was skipped.
        cancelled = run(2, linux="cancelled", windows="cancelled", macos="cancelled")
        skipped = run(3, linux="skipped", windows="skipped", macos="skipped")
        self.assertEqual(tested(run(1, **GREEN), cancelled, skipped), ("sha1", "sha1"))

    def test_linux_and_windows_must_both_pass(self):
        half = run(2, linux="success", windows="failure", macos="success")
        self.assertEqual(tested(run(1, **GREEN), half), ("sha1", "sha2"))

    def test_a_waiting_macos_job_does_not_hold_back_the_others(self):
        waiting = run(2, linux="success", windows="success", macos=None)
        self.assertEqual(tested(run(1, **GREEN), waiting), ("sha2", "sha1"))

    def test_this_run_and_newer_ones_are_left_out(self):
        self.assertEqual(tested(run(1, **GREEN), run(2, **GREEN), run(3, **GREEN), run_id=2), ("sha1", "sha1"))

    def test_nothing_tested_yet(self):
        self.assertEqual(tested(run(1, linux="failure")), (None, None))


class ChangedFilesTests(unittest.TestCase):
    def test_a_rename_lists_both_paths(self):
        files = [{"filename": "docs/a.rs", "previous_filename": "crates/a.rs"}]
        self.assertEqual(changed_files({"status": "ahead", "files": files}), ["docs/a.rs", "crates/a.rs"])

    def test_an_unclear_comparison_runs_the_tests(self):
        docs = [{"filename": "docs/a.md"}]
        self.assertFalse(needs_tests(changed_files({"status": "ahead", "files": docs})))
        for comparison in (
            {"status": "diverged", "files": docs},
            {"status": "behind", "files": []},
            {"status": "ahead", "files": docs * MAX_FILES},
        ):
            self.assertTrue(needs_tests(changed_files(comparison)))


if __name__ == "__main__":
    unittest.main()
