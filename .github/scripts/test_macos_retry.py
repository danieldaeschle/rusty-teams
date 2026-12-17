import unittest

from macos_retry import MAX_ATTEMPTS, job_to_retry

NO_RUNNER = [
    "The job was not acquired by Runner of type hosted even after multiple attempts",
    "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times.",
]
NEWER_PUSH = ["Canceling since a higher priority waiting request for Test-refs/heads/main exists"]


def jobs(conclusion):
    return [
        {"id": 1, "name": "Linux", "conclusion": "success"},
        {"id": 2, "name": "macOS check", "conclusion": conclusion},
    ]


class RetryTests(unittest.TestCase):
    def test_a_check_without_a_runner_is_rerun(self):
        self.assertEqual(job_to_retry(jobs("cancelled"), lambda _: NO_RUNNER, 1, True)[0], 2)

    def test_other_cancellations_and_results_stay(self):
        self.assertIsNone(job_to_retry(jobs("cancelled"), lambda _: NEWER_PUSH, 1, True)[0])
        self.assertIsNone(job_to_retry(jobs("cancelled"), lambda _: [], 1, True)[0])
        for conclusion in ("success", "failure", "skipped"):
            self.assertIsNone(job_to_retry(jobs(conclusion), lambda _: NO_RUNNER, 1, True)[0])
        self.assertIsNone(job_to_retry(jobs("cancelled")[:1], lambda _: NO_RUNNER, 1, True)[0])

    def test_gives_up_after_the_last_attempt(self):
        self.assertIsNotNone(job_to_retry(jobs("cancelled"), lambda _: NO_RUNNER, MAX_ATTEMPTS - 1, True)[0])
        self.assertIsNone(job_to_retry(jobs("cancelled"), lambda _: NO_RUNNER, MAX_ATTEMPTS, True)[0])

    def test_an_older_run_is_not_rerun(self):
        # Its rerun would cancel the newer run of the same branch.
        self.assertIsNone(job_to_retry(jobs("cancelled"), lambda _: NO_RUNNER, 1, False)[0])


if __name__ == "__main__":
    unittest.main()
