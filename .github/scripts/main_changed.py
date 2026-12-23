"""Prints `code=` and `macos=` for a push to main, as code_changed.py does for a pull request.

A push to main can replace the waiting jobs of an older push (.github/workflows/test.yml), so
looking at the last push alone would leave the older code untested (#1141). This compares with
the newest main commit whose jobs really ran and passed instead: a skipped, cancelled or failed
job never counts. macOS has its own such commit, because its runners often come late or never.

Anything unclear (no such commit, a rewritten history, a file list that may be cut short) runs
the tests. A push that main has already moved past runs nothing: the newer push covers it.
"""

import json
import os
import subprocess
import sys
import time

from code_changed import needs_tests

DESKTOP_JOBS = ("Linux", "Windows")
MACOS_JOBS = ("macOS check",)
# The compare API lists at most this many files.
MAX_FILES = 300


API_TRIES = 4


def gh_api(path: str, run=subprocess.run, sleep=time.sleep):
    """The API answers a request with an error now and then; that alone must not turn main red."""
    for attempt in range(1, API_TRIES + 1):
        try:
            return json.loads(run(["gh", "api", path], check=True, capture_output=True, text=True).stdout)
        except subprocess.CalledProcessError as error:
            print(f"gh api {path}: {error.stderr}", file=sys.stderr)
            if attempt == API_TRIES:
                raise
            sleep(5 * attempt)


def tested_commits(runs: list[dict], run_id: int, jobs_of) -> tuple[str | None, str | None]:
    """The newest commits before `run_id` that passed on Linux and Windows, and on macOS.

    `jobs_of(run_id)` returns the jobs of a run. A run still going counts for the jobs it finished.
    """
    desktop = macos = None
    for run in sorted(runs, key=lambda run: run["id"], reverse=True):
        if run["id"] >= run_id:
            continue
        passed = {job["name"] for job in jobs_of(run["id"]) if job.get("conclusion") == "success"}
        if desktop is None and passed.issuperset(DESKTOP_JOBS):
            desktop = run["head_sha"]
        if macos is None and passed.issuperset(MACOS_JOBS):
            macos = run["head_sha"]
        if desktop and macos:
            break
    return desktop, macos


def changed_files(comparison: dict) -> list[str]:
    """Both paths of a rename. Empty, which runs the tests, when the list cannot be trusted."""
    files = comparison.get("files") or []
    if comparison.get("status") != "ahead" or len(files) >= MAX_FILES:
        return []
    return [path for file in files for path in (file["filename"], file.get("previous_filename")) if path]


def main() -> int:
    repository = os.environ["REPO"]
    after = os.environ["AFTER"]
    run_id = int(os.environ["RUN_ID"])

    # A rerun was asked for by a person, so it tests even an older commit.
    if os.environ["ATTEMPT"] == "1":
        head = gh_api(f"repos/{repository}/git/ref/heads/main")["object"]["sha"]
        if head != after:
            print(f"main moved on to {head}, its run tests this commit too", file=sys.stderr)
            print("code=false\nmacos=false")
            return 0

    runs = gh_api(f"repos/{repository}/actions/workflows/test.yml/runs?branch=main&event=push&per_page=100")
    desktop, macos = tested_commits(
        runs["workflow_runs"],
        run_id,
        lambda run: gh_api(f"repos/{repository}/actions/runs/{run}/jobs?per_page=100")["jobs"],
    )

    def needed(base: str | None) -> bool:
        if base is None:
            return True
        return needs_tests(changed_files(gh_api(f"repos/{repository}/compare/{base}...{after}")))

    print(f"last tested: Linux and Windows {desktop}, macOS {macos}", file=sys.stderr)
    code, mac = needed(desktop), needed(macos)
    print(f"code={'true' if code else 'false'}")
    print(f"macos={'true' if mac else 'false'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
