"""Reruns a Test run's macOS check that never got a runner (.github/workflows/macos-retry.yml).

GitHub's hosted macOS runners are often out of capacity: the job waits about 15 minutes, then
GitHub cancels it with "The job was not acquired by Runner". Only that job is rerun, once: the
rerun is started with the workflow token, and GitHub does not start workflows for what that
token does, so a second miss stays for a person to rerun. Only the newest Test run of its branch
is rerun: rerunning an older one would cancel the newer one through the workflow's concurrency.
A check cancelled for any other reason (a newer push, a timeout) stays as it is.
"""

import json
import os
import subprocess
import sys
import urllib.parse

JOB = "macOS check"
NOT_ACQUIRED = "was not acquired by Runner"
MAX_ATTEMPTS = 2


def gh_api(*args: str) -> str:
    return subprocess.run(["gh", "api", *args], check=True, capture_output=True, text=True).stdout


def job_to_retry(jobs: list[dict], annotations, attempt: int, newest_run: bool) -> tuple[int | None, str]:
    """`annotations(job_id)` returns the job's annotation messages."""
    job = next((job for job in jobs if job.get("name") == JOB), None)
    if job is None or job.get("conclusion") != "cancelled":
        return None, f"{JOB} was not cancelled"
    if not any(NOT_ACQUIRED in message for message in annotations(job["id"])):
        return None, f"{JOB} was cancelled for another reason than runner capacity"
    if attempt >= MAX_ATTEMPTS:
        return None, f"{JOB} got no runner in {attempt} attempts, giving up"
    if not newest_run:
        return None, "a newer Test run exists for this branch"
    return job["id"], f"{JOB} got no runner, rerunning it"


def is_newest(runs: list[dict], run_id: int, head_repository: str) -> bool:
    """Forks often share branch names such as `main`: only runs from the same repository count."""
    same = [run for run in runs if (run.get("head_repository") or {}).get("full_name") == head_repository]
    return bool(same) and max(same, key=lambda run: run["id"])["id"] == run_id


def main() -> int:
    repository = os.environ["REPO"]
    run_id = int(os.environ["RUN_ID"])
    attempt = int(os.environ["ATTEMPT"])
    query = urllib.parse.urlencode(
        {"branch": os.environ["BRANCH"], "event": os.environ["EVENT"], "per_page": 100}
    )
    runs = json.loads(gh_api(f"repos/{repository}/actions/workflows/test.yml/runs?{query}"))
    newest_run = is_newest(runs["workflow_runs"], run_id, os.environ["HEAD_REPOSITORY"])
    jobs = json.loads(gh_api(f"repos/{repository}/actions/runs/{run_id}/attempts/{attempt}/jobs?per_page=100"))["jobs"]

    def annotations(job_id: int) -> list[str]:
        found = json.loads(gh_api(f"repos/{repository}/check-runs/{job_id}/annotations?per_page=100"))
        return [annotation.get("message", "") for annotation in found]

    job_id, reason = job_to_retry(jobs, annotations, attempt, newest_run)
    print(reason)
    if job_id is not None:
        gh_api("-X", "POST", f"repos/{repository}/actions/jobs/{job_id}/rerun")
    return 0


if __name__ == "__main__":
    sys.exit(main())
