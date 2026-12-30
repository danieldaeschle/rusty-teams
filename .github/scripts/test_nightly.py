import datetime
import io
import subprocess
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest.mock import call, patch

from nightly import delete_nightly, main, newest_tested, nightly_tag, next_version, stale_nightlies

NOW = datetime.datetime(2026, 11, 27, 3, 5, tzinfo=datetime.timezone.utc)
TAG = "v0.7.0-nightly.202611270305"
SHA = "1" * 40


class VersionTests(unittest.TestCase):
    def test_next_minor_of_the_newest_release(self):
        tags = ["v0.5.0", "v0.6.1", "v0.6.0", "v0.3.0-joe.9", "v0.7.0-nightly.202611260300"]
        self.assertEqual(next_version(tags), "0.7.0")
        self.assertEqual(nightly_tag(tags, NOW), "v0.7.0-nightly.202611270305")

    def test_minor_sorts_as_a_number(self):
        self.assertEqual(next_version(["v0.9.0", "v0.10.0"]), "0.11.0")

    def test_a_release_candidate_is_not_a_release(self):
        self.assertEqual(next_version(["v0.6.1", "v0.7.0-rc.1"]), "0.7.0")


class PruneTests(unittest.TestCase):
    def test_keeps_the_newest_nightlies_and_nothing_else_is_touched(self):
        nightlies = [f"v0.7.0-nightly.2026112{day}0300" for day in range(10)]
        tags = ["v0.6.1", "v0.7.0-rc.1", "v0.8.0-nightly.202611300300", *nightlies]
        stale = stale_nightlies(tags, keep=3)
        self.assertEqual(stale, nightlies[:8])


def jobs(linux, windows, macos):
    names = {"Linux": linux, "Windows": windows, "macOS check": macos}
    return [{"name": name, "conclusion": conclusion} for name, conclusion in names.items()]


class TestedCommitTests(unittest.TestCase):
    def newest(self, *results):
        runs = [{"id": index, "head_sha": f"c{index}"} for index in range(len(results))]
        return newest_tested(runs, lambda run: results[run])

    def test_only_a_commit_that_passed_counts(self):
        good = jobs("success", "success", "success")
        for later in [
            jobs("failure", "success", "success"),
            jobs("success", None, None),
            jobs("success", "success", "failure"),
            jobs("skipped", "skipped", "skipped"),
            jobs("cancelled", "success", "success"),
            [],
        ]:
            self.assertEqual(self.newest(good, later), "c0", later)
        self.assertIsNone(self.newest(jobs("failure", "success", "success")))

    def test_a_mac_check_without_a_runner_stops_no_nightly(self):
        good = jobs("success", "success", "success")
        for macos in ["cancelled", None, "skipped"]:
            self.assertEqual(self.newest(good, jobs("success", "success", macos)), "c1")


@patch("nightly.tested_commit", return_value=SHA)
class NewTagTests(unittest.TestCase):
    def invoke(self, *answers):
        with patch("nightly.run", side_effect=["owner/repo", *answers]) as run:
            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                result = main()
        return result, [entry.args for entry in run.call_args_list]

    def test_the_tested_commit_is_tagged_and_built(self, _tested):
        result, commands = self.invoke("v0.6.1", "v0.6.1", "v0.6.1", "", "", "")
        self.assertEqual(result, 0)
        tag = commands[4][2]
        self.assertEqual(commands[4], ("git", "tag", tag, SHA))
        self.assertEqual(commands[5], ("git", "push", "origin", tag))
        self.assertEqual(commands[6][:4], ("gh", "workflow", "run", "build.yml"))

    def test_a_commit_older_than_a_release_or_nightly_is_not_built(self, _tested):
        for newer in ["v0.7.0", TAG]:
            result, commands = self.invoke("", newer, newer)
            self.assertEqual(result, 0)
            self.assertEqual(len(commands), 4, commands)

    def test_without_a_tested_commit_the_run_fails(self, tested):
        tested.return_value = None
        self.assertEqual(self.invoke(), (1, [("gh", "repo", "view", "--json", "nameWithOwner", "--jq", ".nameWithOwner")]))


@patch("nightly.tested_commit", new=lambda _repository: SHA)
class ExistingTagTests(unittest.TestCase):
    def invoke(self, runs, tags=None):
        stdout = io.StringIO()
        stderr = io.StringIO()
        side_effect = ["owner/repo", TAG, runs]
        if tags is not None:
            # The unchanged-HEAD path lists the tags again to retry the cleanup.
            side_effect.append(tags)
        with patch("nightly.run", side_effect=side_effect) as run:
            with redirect_stdout(stdout), redirect_stderr(stderr):
                result = main()
        self.assertEqual(run.call_count, len(side_effect))
        self.assertEqual(
            run.call_args_list[2].args[:5],
            ("gh", "api", "-X", "GET", f"repos/owner/repo/actions/runs?branch={TAG}&head_sha={SHA}&per_page=100"),
        )
        return result, stdout.getvalue(), stderr.getvalue()

    def test_existing_build_keeps_the_skip(self):
        result, stdout, stderr = self.invoke(f".github/workflows/build.yml\t{TAG}\t{SHA}", tags=f"{TAG}\nv0.7.0")
        self.assertEqual(result, 0)
        self.assertIn(f"found a build.yml run for {TAG}", stdout)
        self.assertEqual(stderr, "")

    def test_a_failed_cleanup_is_retried_on_the_next_unchanged_head_run(self):
        nightlies = [f"v0.7.0-nightly.2026112{day}0300" for day in range(8)]
        tags = "\n".join([TAG, *nightlies, "v0.7.0"])
        builds = f".github/workflows/build.yml\t{TAG}\t{SHA}"
        stale = nightlies[:2]  # 9 nightlies, the newest 7 are kept, oldest first

        # First run on this HEAD: the cleanup fails and the run fails loudly.
        with patch("nightly.run", side_effect=["owner/repo", TAG, builds, tags]):
            with patch("nightly.delete_nightly", side_effect=subprocess.CalledProcessError(1, "gh api")) as delete:
                with redirect_stdout(io.StringIO()):
                    with self.assertRaises(subprocess.CalledProcessError):
                        main()
        delete.assert_called_once_with("owner/repo", stale[0])

        # Second run on the same HEAD: the cleanup is attempted again and succeeds.
        with patch("nightly.run", side_effect=["owner/repo", TAG, builds, tags]):
            with patch("nightly.delete_nightly") as delete:
                with redirect_stdout(io.StringIO()):
                    result = main()
        self.assertEqual(result, 0)
        self.assertEqual(delete.call_args_list, [call("owner/repo", tag) for tag in stale])

    def test_the_confirmed_head_tag_is_never_pruned(self):
        newer = [f"v0.7.0-nightly.2026121{day}0300" for day in range(8)]
        tags = "\n".join([TAG, *newer, "v0.7.0"])
        builds = f".github/workflows/build.yml\t{TAG}\t{SHA}"
        # HEAD's tag sorts older than the newest 7 nightlies (e.g. main was
        # reset), so it is stale; the cleanup must still never delete it.
        self.assertEqual(stale_nightlies(tags.split()), [TAG, newer[0]])

        # A deletion fails: the run fails loudly, the protected tag is skipped,
        # and the next run on the same HEAD retries the cleanup for the rest.
        with patch("nightly.run", side_effect=["owner/repo", TAG, builds, tags]):
            with patch("nightly.delete_nightly", side_effect=subprocess.CalledProcessError(1, "gh api")) as delete:
                with redirect_stdout(io.StringIO()):
                    with self.assertRaises(subprocess.CalledProcessError):
                        main()
        delete.assert_called_once_with("owner/repo", newer[0])

        with patch("nightly.run", side_effect=["owner/repo", TAG, builds, tags]):
            with patch("nightly.delete_nightly") as delete:
                with redirect_stdout(io.StringIO()):
                    result = main()
        self.assertEqual(result, 0)
        delete.assert_called_once_with("owner/repo", newer[0])

    def test_manual_recovery_path_does_not_prune(self):
        with patch("nightly.prune_stale") as prune:
            result, _, _ = self.invoke("")
        self.assertEqual(result, 1)
        prune.assert_not_called()

    def test_missing_build_reports_manual_recovery_without_dispatching(self):
        result, stdout, stderr = self.invoke("")
        self.assertEqual(result, 1)
        self.assertEqual(stdout, "")
        self.assertIn(f"No build.yml run found for nightly tag {TAG}", stderr)
        self.assertIn(f"gh workflow run build.yml --repo owner/repo --ref {TAG}", stderr)

    def test_other_workflows_tags_or_commits_do_not_count(self):
        runs = (
            f".github/workflows/nightly.yml\t{TAG}\t{SHA}\n"
            f".github/workflows/build.yml\t{TAG}1\t{SHA}\n"
            f".github/workflows/build.yml\t{TAG}\t{'2' * 40}"
        )
        self.assertEqual(self.invoke(runs)[0], 1)

    def test_lookup_failure_is_not_treated_as_a_missing_run(self):
        with self.assertRaises(subprocess.CalledProcessError):
            self.invoke(subprocess.CalledProcessError(1, "gh api"))


class DeleteNightlyTests(unittest.TestCase):
    def test_a_missing_release_still_deletes_the_tag(self):
        missing = subprocess.CalledProcessError(1, "gh api", stderr="gh: Not Found (HTTP 404)")
        with patch("nightly.gh_api", side_effect=missing):
            with patch("nightly.run") as run:
                delete_nightly("owner/repo", TAG)
        run.assert_called_once_with("git", "push", "--delete", "origin", TAG)

    def test_a_failed_lookup_keeps_the_tag_and_raises(self):
        failure = subprocess.CalledProcessError(1, "gh api", stderr="gh: API rate limit exceeded")
        with patch("nightly.gh_api", side_effect=failure):
            with patch("nightly.run") as run:
                with self.assertRaises(subprocess.CalledProcessError):
                    delete_nightly("owner/repo", TAG)
        run.assert_not_called()

    def test_a_failed_release_delete_keeps_the_tag_and_raises(self):
        failure = subprocess.CalledProcessError(1, "gh api", stderr="gh: Server Error (HTTP 500)")
        with patch("nightly.gh_api", side_effect=['{"id": 7}', failure]):
            with patch("nightly.run") as run:
                with self.assertRaises(subprocess.CalledProcessError):
                    delete_nightly("owner/repo", TAG)
        run.assert_not_called()

    def test_a_release_already_gone_still_deletes_the_tag(self):
        missing = subprocess.CalledProcessError(1, "gh api", stderr="gh: Not Found (HTTP 404)")
        with patch("nightly.gh_api", side_effect=['{"id": 7}', missing]):
            with patch("nightly.run") as run:
                delete_nightly("owner/repo", TAG)
        run.assert_called_once_with("git", "push", "--delete", "origin", TAG)

    def test_an_error_without_stderr_keeps_the_tag_and_raises(self):
        failure = subprocess.CalledProcessError(1, "gh api")
        with patch("nightly.gh_api", side_effect=failure):
            with patch("nightly.run") as run:
                with self.assertRaises(subprocess.CalledProcessError):
                    delete_nightly("owner/repo", TAG)
        run.assert_not_called()

    def test_a_non_404_message_mentioning_not_found_still_raises(self):
        failure = subprocess.CalledProcessError(1, "gh api", stderr="gh: repository Not Found")
        with patch("nightly.gh_api", side_effect=failure):
            with patch("nightly.run") as run:
                with self.assertRaises(subprocess.CalledProcessError):
                    delete_nightly("owner/repo", TAG)
        run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
