import unittest

from macos_retry import JOBS, MAX_ATTEMPTS, is_newest, job_to_retry

NO_RUNNER = [
    "The job was not acquired by Runner of type hosted even after multiple attempts",
    "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times.",
]
NEWER_PUSH = ["Canceling since a higher priority waiting request for Test-refs/heads/main exists"]


CHECK = JOBS["test.yml"]


def jobs(conclusion, name=CHECK):
    return [
        {"id": 1, "name": "Linux", "conclusion": "success"},
        {"id": 2, "name": name, "conclusion": conclusion},
    ]


class RetryTests(unittest.TestCase):
    def test_a_check_without_a_runner_is_rerun(self):
        self.assertEqual(job_to_retry(jobs("cancelled"), CHECK, lambda _: NO_RUNNER, 1, True)[0], 2)

    def test_other_cancellations_and_results_stay(self):
        self.assertIsNone(job_to_retry(jobs("cancelled"), CHECK, lambda _: NEWER_PUSH, 1, True)[0])
        self.assertIsNone(job_to_retry(jobs("cancelled"), CHECK, lambda _: [], 1, True)[0])
        for conclusion in ("success", "failure", "skipped"):
            self.assertIsNone(job_to_retry(jobs(conclusion), CHECK, lambda _: NO_RUNNER, 1, True)[0])
        self.assertIsNone(job_to_retry(jobs("cancelled")[:1], CHECK, lambda _: NO_RUNNER, 1, True)[0])

    def test_gives_up_after_the_last_attempt(self):
        self.assertIsNotNone(job_to_retry(jobs("cancelled"), CHECK, lambda _: NO_RUNNER, MAX_ATTEMPTS - 1, True)[0])
        self.assertIsNone(job_to_retry(jobs("cancelled"), CHECK, lambda _: NO_RUNNER, MAX_ATTEMPTS, True)[0])

    def test_an_older_run_is_not_rerun(self):
        # Its rerun would cancel the newer run of the same branch.
        self.assertIsNone(job_to_retry(jobs("cancelled"), CHECK, lambda _: NO_RUNNER, 1, False)[0])

    def test_a_build_without_a_runner_reruns_its_macos_job(self):
        # GitHub reruns the Release job with it, which adds the macOS zip to the release.
        build = jobs("cancelled", "macOS") + [{"id": 3, "name": "Release", "conclusion": "failure"}]
        self.assertEqual(job_to_retry(build, JOBS["build.yml"], lambda _: NO_RUNNER, 1, True)[0], 2)
        self.assertIsNone(job_to_retry(build, CHECK, lambda _: NO_RUNNER, 1, True)[0])

    def test_only_one_automatic_rerun(self):
        self.assertEqual(MAX_ATTEMPTS, 2)


def run(run_id, repository):
    return {"id": run_id, "head_repository": {"full_name": repository}}


class NewestTests(unittest.TestCase):
    def test_a_newer_run_of_the_same_repository_wins(self):
        runs = [run(5, "a/rusty-teams"), run(3, "a/rusty-teams")]
        self.assertTrue(is_newest(runs, 5, "a/rusty-teams"))
        self.assertFalse(is_newest(runs, 3, "a/rusty-teams"))

    def test_other_forks_with_the_same_branch_name_do_not_count(self):
        runs = [run(9, "b/rusty-teams"), run(5, "a/rusty-teams")]
        self.assertTrue(is_newest(runs, 5, "a/rusty-teams"))
        self.assertFalse(is_newest([], 5, "a/rusty-teams"))


if __name__ == "__main__":
    unittest.main()
