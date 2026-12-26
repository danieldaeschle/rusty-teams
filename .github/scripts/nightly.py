"""Tags main as a nightly pre-release and starts build.yml for it (.github/workflows/nightly.yml).

Tag: v<next minor>.0-nightly.<UTC yyyymmddhhmm>. It sorts above the last release and below the next
one (release_feed.rs), so a nightly install moves on to the next release on its own. Only a build
that runs a pre-release is offered pre-releases, so stable installs never see nightlies.
"""

import datetime
import json
import re
import subprocess
import sys
import urllib.parse

STABLE_TAG = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
NIGHTLY_TAG = re.compile(r"^v\d+\.\d+\.\d+-nightly\.\d{12}$")
KEEP_NIGHTLIES = 7
BUILD_WORKFLOW = "build.yml"


def next_version(tags: list[str]) -> str:
    stable = [tuple(map(int, match.groups())) for match in map(STABLE_TAG.match, tags) if match]
    major, minor, _ = max(stable, default=(0, 0, 0))
    return f"{major}.{minor + 1}.0"


def nightly_tag(tags: list[str], now: datetime.datetime) -> str:
    return f"v{next_version(tags)}-nightly.{now.strftime('%Y%m%d%H%M')}"


def stale_nightlies(tags: list[str], keep: int = KEEP_NIGHTLIES) -> list[str]:
    nightlies = sorted((tag for tag in tags if NIGHTLY_TAG.match(tag)), key=lambda tag: tag.rsplit(".", 1)[1])
    return nightlies[:-keep] if keep else nightlies


def run(*command: str) -> str:
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout.strip()


def gh_api(method: str, path: str, *fields: str) -> str:
    return run("gh", "api", "-X", method, path, *fields)


def has_build_run(repository: str, tag: str, sha: str) -> bool:
    # GitHub exposes the short tag name as head_branch for tag runs.
    query = urllib.parse.urlencode({"branch": tag, "head_sha": sha, "per_page": 100})
    runs = gh_api(
        "GET",
        f"repos/{repository}/actions/runs?{query}",
        "--paginate",
        "--jq",
        ".workflow_runs[] | [.path, .head_branch, .head_sha] | @tsv",
    )
    return f".github/workflows/{BUILD_WORKFLOW}\t{tag}\t{sha}" in runs.splitlines()


def delete_nightly(repository: str, tag: str) -> None:
    try:
        release = json.loads(gh_api("GET", f"repos/{repository}/releases/tags/{urllib.parse.quote(tag)}"))
        gh_api("DELETE", f"repos/{repository}/releases/{release['id']}")
    except subprocess.CalledProcessError as error:
        # Only a missing release (HTTP 404) may be skipped. Any other failure stops the
        # run before the tag is deleted: previously a transient error silently deleted
        # the tag while its release stayed orphaned, and no later run ever retried it.
        # Now the run fails loudly and the tag stays for a person to clean up.
        if "HTTP 404" not in (error.stderr or ""):
            raise
    run("git", "push", "--delete", "origin", tag)


def prune_stale(repository: str, tags: list[str], protect: frozenset[str] = frozenset()) -> None:
    """Delete the nightlies beyond the newest KEEP_NIGHTLIES, oldest first.

    Called on every main() invocation that gets this far, including the
    unchanged-HEAD one, so a cleanup that failed in a previous run is retried
    instead of being forgotten. Tags in `protect` are never deleted: on the
    unchanged-HEAD path they are the tags whose build run was just confirmed,
    and deleting one would make the next run dispatch a duplicate build for
    the same HEAD. A failure raises and fails the workflow run loudly; the
    next scheduled run tries again.
    """
    for stale in stale_nightlies(tags):
        if stale not in protect:
            delete_nightly(repository, stale)
            print(f"deleted {stale}")


def main() -> int:
    repository = run("gh", "repo", "view", "--json", "nameWithOwner", "--jq", ".nameWithOwner")
    existing = [tag for tag in run("git", "tag", "--points-at", "HEAD").split() if NIGHTLY_TAG.match(tag)]
    if existing:
        sha = run("git", "rev-parse", "HEAD")
        for tag in existing:
            if has_build_run(repository, tag, sha):
                print(f"main has not moved; found a {BUILD_WORKFLOW} run for {tag}")
                prune_stale(repository, run("git", "tag", "--list", "v*").split(), protect=frozenset(existing))
                return 0
        # No build run for any tag at HEAD: manual recovery. Deliberately no
        # pruning here; leave every tag and release untouched for the operator.
        tag = max(existing, key=lambda tag: tag.rsplit(".", 1)[1])
        print(f"No {BUILD_WORKFLOW} run found for nightly tag {tag}.", file=sys.stderr)
        print(
            "Check Actions and Releases for this tag. If neither lists it, dispatch manually:\n"
            f"gh workflow run {BUILD_WORKFLOW} --repo {repository} --ref {tag}",
            file=sys.stderr,
        )
        return 1
    tags = run("git", "tag", "--list", "v*").split()
    tag = nightly_tag(tags, datetime.datetime.now(datetime.timezone.utc))
    run("git", "tag", tag)
    run("git", "push", "origin", tag)
    # A tag pushed with the workflow token starts no workflow; a dispatch does.
    run("gh", "workflow", "run", BUILD_WORKFLOW, "--ref", tag)
    print(f"started {BUILD_WORKFLOW} for {tag}")
    prune_stale(repository, tags + [tag])
    return 0


if __name__ == "__main__":
    sys.exit(main())
