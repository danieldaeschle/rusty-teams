#!/usr/bin/env python3
"""Warns and then closes pull requests that wait on their author who has gone quiet.

A PR waits on its author when it has a merge conflict, a failing check, or a maintainer's
latest review asks for changes. Only the author's own activity counts: a commit, a comment,
a review reply or reopening. Labels, bot comments and maintainer comments do not.

- 14 days without author activity: label `stale` and a comment that says what is missing.
- 14 more days with the label: close with a comment and the label `closed: stale`, so a
  maintainer can find the code later and finish it.
- Author activity after the warning removes `stale`.

PRs by maintainers and bots, and PRs labelled `keep open`, are never touched. `--dry-run` prints what would happen and changes nothing.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from typing import Any

DEFAULT_REPOSITORY = "danieldaeschle/rusty-teams"
WARN_AFTER = timedelta(days=14)
CLOSE_AFTER = timedelta(days=14)
LABEL_STALE = "stale"
LABEL_CLOSED = "closed: stale"
LABEL_KEEP = "keep open"
MARKER = "<!-- stale-pr -->"
MAINTAINER_ASSOCIATIONS = {"OWNER", "MEMBER", "COLLABORATOR"}
FAILED = {"failure", "timed_out", "action_required"}


def parse_time(value: str) -> datetime:
    return datetime.fromisoformat(value.replace("Z", "+00:00"))


@dataclass
class Facts:
    number: int
    author: str
    author_association: str
    is_bot: bool
    labels: list[str]
    conflict: bool
    failing_checks: list[str]
    changes_requested: bool
    last_author_activity: datetime
    stale_since: datetime | None


@dataclass
class Action:
    kind: str  # "none", "warn", "close", "unmark"
    reasons: list[str]


def waiting_reasons(facts: Facts) -> list[str]:
    reasons = []
    if facts.conflict:
        reasons.append("it has a merge conflict with `main`")
    if facts.failing_checks:
        reasons.append("these checks fail: " + ", ".join(sorted(facts.failing_checks)))
    if facts.changes_requested:
        reasons.append("a maintainer asked for changes")
    return reasons


def decide(facts: Facts, now: datetime) -> Action:
    if facts.is_bot or facts.author_association in MAINTAINER_ASSOCIATIONS or LABEL_KEEP in facts.labels:
        return Action("none", [])
    reasons = waiting_reasons(facts)
    marked = LABEL_STALE in facts.labels
    if marked and (not reasons or (facts.stale_since and facts.last_author_activity > facts.stale_since)):
        return Action("unmark", reasons)
    if not reasons:
        return Action("none", [])
    if not marked:
        if now - facts.last_author_activity >= WARN_AFTER:
            return Action("warn", reasons)
        return Action("none", reasons)
    if facts.stale_since and now - facts.stale_since >= CLOSE_AFTER:
        return Action("close", reasons)
    return Action("none", reasons)


def warn_text(author: str, reasons: list[str]) -> str:
    lines = "\n".join(f"- {reason}" for reason in reasons)
    return (
        f"{MARKER}\n@{author} this pull request has been waiting on you for two weeks:\n\n{lines}\n\n"
        f"If nothing changes in the next two weeks, it will be closed. A push or a comment from you "
        f"keeps it open. If you can't continue, just say so: a maintainer may finish it."
    )


def close_text(author: str) -> str:
    return (
        f"{MARKER}\n@{author} closing this because it has been waiting on you for four weeks. "
        f"Thanks for the work! The code stays here: reopen it or open a new PR when you pick it up "
        f"again. It is labelled `{LABEL_CLOSED}` so maintainers can find it and finish it if it is "
        f"still useful."
    )


class GitHub:
    def __init__(self, repository: str, token: str):
        self.base_url = f"https://api.github.com/repos/{repository}"
        self.token = token

    def request(self, method: str, url: str, payload=None) -> Any:
        full_url = url if url.startswith("https://") else self.base_url + url
        data = json.dumps(payload).encode() if payload is not None else None
        request = urllib.request.Request(full_url, data=data, method=method)
        if self.token:
            request.add_header("Authorization", f"Bearer {self.token}")
        request.add_header("Accept", "application/vnd.github+json")
        request.add_header("X-GitHub-Api-Version", "2022-11-28")
        for attempt in range(3):
            try:
                with urllib.request.urlopen(request) as response:
                    content = response.read()
                    return json.loads(content) if content else None
            except urllib.error.HTTPError as error:
                if error.code < 500 or attempt == 2:
                    raise
            time.sleep(2 * (attempt + 1))

    def paged(self, url: str) -> list:
        results, page = [], 1
        while True:
            separator = "&" if "?" in url else "?"
            batch = self.request("GET", f"{url}{separator}per_page=100&page={page}")
            results.extend(batch)
            if len(batch) < 100:
                return results
            page += 1


def mergeable_state(github: GitHub, number: int) -> str:
    # GitHub computes mergeability on demand: the first read can say "unknown".
    for _ in range(3):
        state = github.request("GET", f"/pulls/{number}").get("mergeable_state") or "unknown"
        if state != "unknown":
            return state
        time.sleep(3)
    return state


def gather(github: GitHub, pull: dict) -> Facts:
    number = pull["number"]
    author = pull["user"]["login"]
    labels = [label["name"] for label in pull["labels"]]
    activity = [parse_time(pull["created_at"])]

    commits = github.paged(f"/pulls/{number}/commits")
    if commits:
        activity.append(parse_time(commits[-1]["commit"]["committer"]["date"]))
    for comment in github.paged(f"/issues/{number}/comments"):
        if comment["user"]["login"] == author:
            activity.append(parse_time(comment["created_at"]))
    for comment in github.paged(f"/pulls/{number}/comments"):
        if comment["user"]["login"] == author:
            activity.append(parse_time(comment["created_at"]))

    latest: dict[str, str] = {}
    for review in github.paged(f"/pulls/{number}/reviews"):
        login = review["user"]["login"] if review.get("user") else ""
        if login == author and review.get("submitted_at"):
            activity.append(parse_time(review["submitted_at"]))
        if review.get("author_association") in MAINTAINER_ASSOCIATIONS and review["state"] in (
            "APPROVED", "CHANGES_REQUESTED", "DISMISSED"
        ):
            latest[login] = review["state"]
    changes_requested = "CHANGES_REQUESTED" in latest.values()

    stale_since = None
    for event in github.paged(f"/issues/{number}/events"):
        if event["event"] == "labeled" and event.get("label", {}).get("name") == LABEL_STALE:
            stale_since = parse_time(event["created_at"])
        if event["event"] == "reopened" and event.get("actor", {}).get("login") == author:
            activity.append(parse_time(event["created_at"]))

    sha = pull["head"]["sha"]
    runs = github.request("GET", f"/commits/{sha}/check-runs?per_page=100").get("check_runs", [])
    failing = sorted({run["name"] for run in runs if run.get("conclusion") in FAILED})

    return Facts(
        number=number,
        author=author,
        author_association=pull.get("author_association", ""),
        is_bot=pull["user"].get("type") == "Bot",
        labels=labels,
        conflict=mergeable_state(github, number) == "dirty",
        failing_checks=failing,
        changes_requested=changes_requested,
        last_author_activity=max(activity),
        stale_since=stale_since if LABEL_STALE in labels else None,
    )


def apply(github: GitHub, facts: Facts, action: Action) -> None:
    number = facts.number
    if action.kind == "warn":
        github.request("POST", f"/issues/{number}/comments", {"body": warn_text(facts.author, action.reasons)})
        github.request("POST", f"/issues/{number}/labels", {"labels": [LABEL_STALE]})
    elif action.kind == "close":
        github.request("POST", f"/issues/{number}/comments", {"body": close_text(facts.author)})
        github.request("POST", f"/issues/{number}/labels", {"labels": [LABEL_CLOSED]})
        remove_label(github, number, LABEL_STALE)
        github.request("PATCH", f"/pulls/{number}", {"state": "closed"})
    elif action.kind == "unmark":
        remove_label(github, number, LABEL_STALE)


def remove_label(github: GitHub, number: int, label: str) -> None:
    try:
        github.request("DELETE", f"/issues/{number}/labels/{urllib.parse.quote(label)}")
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--dry-run", action="store_true", help="print what would happen, change nothing")
    args = parser.parse_args()
    github = GitHub(os.environ.get("GITHUB_REPOSITORY") or DEFAULT_REPOSITORY, os.environ.get("GITHUB_TOKEN", ""))
    now = datetime.now(timezone.utc)
    for pull in github.paged("/pulls?state=open"):
        facts = gather(github, pull)
        action = decide(facts, now)
        idle = (now - facts.last_author_activity).days
        if action.kind != "none" or args.dry_run:
            print(f"#{facts.number} {action.kind} (author idle {idle} d) {'; '.join(action.reasons)}")
        if action.kind != "none" and not args.dry_run:
            apply(github, facts, action)
    return 0


if __name__ == "__main__":
    sys.exit(main())
