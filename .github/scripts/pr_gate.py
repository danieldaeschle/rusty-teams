"""Checks whether a pull request is ready for review (CONTRIBUTING.md, "When a PR is ready for review").

Run by .github/workflows/pr-gate.yml under pull_request_target: it reads the PR as data
through the API and never checks out or runs code from the PR.

Locally, after opening a PR or before marking it ready again: `python3 .github/scripts/pr_gate.py --dry-run <number>`.
It prints what is missing and changes nothing on GitHub.
"""

import json
import os
import re
import sys
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from datetime import datetime, timezone
from typing import Any

TITLE_PATTERN = re.compile(r"^(feat|fix|perf|refactor|docs|test|chore|ci|build)(\([a-z0-9-]+\))?!?: \S")
UI_DIRECTORIES = ("views", "settings", "agents")
# notify/ holds both: these draw toasts and call cards, center.rs and the rest are logic only.
UI_NOTIFY_FILES = ("toast", "agent_toast", "ring_view", "meeting_view")
# Every app crate draws, except these; app-ui-kit counts as a whole below.
LOGIC_CRATES = ("agents-state", "base", "calendar-state", "call-model", "demo", "desktop", "state")
UI_PATH_PATTERN = re.compile(
    rf"^crates/(app|ui/(?!({'|'.join(LOGIC_CRATES)})/)[a-z-]+)/src/({'|'.join(UI_DIRECTORIES)})/"
    rf"|^crates/ui/notify/src/notify/({'|'.join(UI_NOTIFY_FILES)})\.rs$"
    r"|^crates/app/src/[^/]+_view\.rs$|^crates/ui/ui-kit/src/|/locales/"
)
IMAGE_PATTERN = re.compile(r"!\[[^\]]*\]\(|<img\s|<video\s|github\.com/user-attachments/|\.(png|jpe?g|gif|webp|mp4|webm)\b", re.IGNORECASE)
ISSUE_REFERENCE_PATTERN = re.compile(r"(?:https://github\.com/danieldaeschle/rusty-teams/issues/|(?<![\w/&])#)(\d+)\b")
NO_VISUAL_CHECKBOX_PATTERN = re.compile(r"^\s*[-*]\s*\[[xX]\]\s*no visible change", re.IGNORECASE | re.MULTILINE)
PLANNING_FOLDERS = ("openspec", ".specify", ".kiro")
FORBIDDEN_PATH_PATTERN = re.compile(rf"^({'|'.join(re.escape(folder) for folder in PLANNING_FOLDERS)})/")
CFG_TOKEN = re.compile(
    r'(?:br|cr|r)(?P<hashes>#{0,255})"|//[^\n]*|/\*|'
    r"'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|[^\n])|[^'\\\n])'|"
    r'"(?:\\.|[^"\\])*"|[a-zA-Z_]\w*|[^\s]'
)
BLOCK_COMMENT_BOUNDARY = re.compile(r'/\*|\*/')
PLATFORM_LITERAL = re.compile(r'"[a-zA-Z0-9_-]+"')
# A patch comes from a PR and can contain arbitrary nested expressions.
MAX_CFG_DEPTH = 32
WINDOWS_PATH_PATTERN = re.compile(r"(^|/)(win32|windows)(/|_[a-z]+\.rs$)|_win(dows)?\.rs$")
# "Not run: Windows" does not count: the line has to say where this build was tested.
TESTED_EXAMPLE = "Tested: 0.6.1 on Linux (Fedora 43)"
# The three families, and the distributions the `distro:` issue labels use, because a Linux report
# usually names its distribution rather than "Linux". Spelled "arch linux" rather than "arch": on
# its own that word also means the CPU architecture, and "on arch arm64 only" would then pass.
TESTED_SYSTEMS = (
    "mac os",
    "macos",
    "linux",
    "windows",
    "arch linux",
    "archlinux",
    "cachyos",
    "debian",
    "fedora",
    "manjaro",
    "mint",
    "nixos",
    "omarchy",
    "opensuse",
    "ubuntu",
    "zorin",
)
# Spaced names are matched across any run of whitespace, so "mac  os" counts.
TESTED_NAMES = "|".join(re.escape(name).replace(r"\ ", r"\s+") for name in TESTED_SYSTEMS)
TESTED_ON_PATTERN = re.compile(
    rf"(?i)\btested:\s*(?:rusty\s+teams\s+)?(?:nightly|v?\d+\.\d+(?:\.\d+)?(?:[-+][\w.]+)?)"
    rf"(?:\s*\([^()\n]*\))?(?:\s+on\s+|[ \t]+)(?P<system>(?:{TESTED_NAMES})\b)"
)
# The system needs its version: "Linux (Fedora 43)", "Windows 11", "macOS 26". "Linux" alone says too little.
# Rolling distributions have no version to name. In brackets the detail may follow other words.
VERSIONED_DISTROS = (
    r"(?:[kx]?ubuntu|fedora|debian|(?:linux\s+)?mint|zorin|open\s*suse|nixos|pop!?_?\s*os|rocky|alma(?:linux)?|rhel|centos|elementary|nobara|bazzite|kali)"
)
ROLLING_DISTROS = r"(?:arch\s*linux|cachyos|manjaro|omarchy|endeavouros|gentoo)"
DISTRO_WITH_VERSION = (
    rf"(?:\b{ROLLING_DISTROS}\b|\b{VERSIONED_DISTROS}\b(?:\s+[a-z]+){{0,2}}\s+(?:v?\d|unstable\b|sid\b|testing\b|tumbleweed\b|rawhide\b))"
)
WINDOWS_WITH_VERSION = r"\bwindows\s+(?:server\s+)?\d"
MACOS_WITH_VERSION = r"\bmac\s*os\s+(?:[a-z]+\s+){0,2}\d"
SYSTEM_WITH_VERSION_PATTERN = re.compile(
    rf"(?i)(?:linux\W{{0,3}})?{DISTRO_WITH_VERSION}|linux\s*\([^()\n]*?{DISTRO_WITH_VERSION}"
    rf"|{WINDOWS_WITH_VERSION}|windows\s*\([^()\n]*?(?:{WINDOWS_WITH_VERSION}|\b1[01]\b)"
    rf"|{MACOS_WITH_VERSION}|mac\s*os\s*\([^()\n]*?(?:{MACOS_WITH_VERSION}|(?<![\w.])\d{{2}}\b)"
)
# Open pull requests from before this instant may name the system without its version.
SYSTEM_VERSION_SINCE = datetime(2026, 12, 24, tzinfo=timezone.utc)
# The line the PR template starts with. Left as it is, it says nothing, so it does not fill the section.
TESTED_PLACEHOLDER = "Tested: APP_VERSION on OS_AND_VERSION"
# Open pull requests from before this instant keep the old Tests rule.
TESTED_ON_SINCE = datetime(2026, 11, 30, tzinfo=timezone.utc)

MIN_PROBLEM_CHARACTERS = 80
MIN_REVIEW_LINES = 2
REQUIRED_SECTIONS = ("Summary", "AI model", "Tests", "Review")
SECTION_ALIASES = {"tests": ("test plan", "testing", "test")}
KNOWN_SECTIONS = ("Summary", "Problem", "AI model", "Tests", "Review", "Screenshot", *SECTION_ALIASES["tests"])
KNOWN_SECTION_NAMES = "|".join(re.escape(name) for name in KNOWN_SECTIONS)
SECTION_HEADING_PATTERN = re.compile(
    rf"^##\s+(.+?)\s*$"
    rf"|^###\s+((?:{KNOWN_SECTION_NAMES})\b.*?)\s*$"
    rf"|^\s*(?:<details[^>]*>)?\s*<summary>\s*(?:<h[23]>)?\s*((?:{KNOWN_SECTION_NAMES})\b.*?)\s*(?:</h[23]>)?\s*</summary>\s*$",
    re.IGNORECASE,
)
SECTION_END_PATTERN = re.compile(r"^\s*(</details>|---+|[-*]\s*\[ \]\s*no visible change.*)\s*$", re.IGNORECASE)

LABEL_NEEDS_INFO = "status: needs info"
LABEL_NEEDS_REVIEW = "status: needs review"
STATUS_LABEL_PREFIX = "status: "
EXEMPT_ASSOCIATIONS = ("OWNER", "MEMBER", "COLLABORATOR")
LABEL_ACCEPTED = "status: accepted"
LABEL_NO_VISUAL = "gate: no visual"
LABEL_SKIP = "gate: skip"

COMMENT_MARKER = "<!-- pr-gate -->"
GATE_WORKFLOW = "pr-gate.yml"
DEFAULT_REPOSITORY = "danieldaeschle/rusty-teams"


@dataclass
class ChangedFile:
    path: str
    additions: int = 0
    deletions: int = 0
    patch: str = ""


@dataclass
class PullRequest:
    title: str
    body: str
    labels: list[str] = field(default_factory=list)
    files: list[ChangedFile] = field(default_factory=list)
    linked_issue_labels: dict[int, list[str]] = field(default_factory=dict)
    created_at: str | None = None


def strip_comments(text: str) -> str:
    return re.sub(r"<!--.*?-->", "", text or "", flags=re.DOTALL)


def parse_sections(body: str) -> dict[str, str]:
    sections: dict[str, str] = {}
    current_heading = None
    current_lines: list[str] = []
    for line in strip_comments(body).splitlines():
        if line.strip() == TESTED_PLACEHOLDER:
            continue
        heading = SECTION_HEADING_PATTERN.match(line)
        if heading:
            if current_heading is not None:
                sections[current_heading] = "\n".join(current_lines).strip()
            current_heading = next(group for group in heading.groups() if group).strip().lower()
            current_lines = []
        elif current_heading is not None and not SECTION_END_PATTERN.match(line):
            current_lines.append(line)
    if current_heading is not None:
        sections[current_heading] = "\n".join(current_lines).strip()
    return sections


def find_section(sections: dict[str, str], name: str) -> str | None:
    names = (name.lower(), *SECTION_ALIASES.get(name.lower(), ()))
    for heading, content in sections.items():
        if any(heading == wanted or heading.startswith(wanted + " ") or heading.startswith(wanted + ":") for wanted in names):
            return content
    return None


def linked_issue_numbers(body: str) -> list[int]:
    return sorted({int(number) for number in ISSUE_REFERENCE_PATTERN.findall(strip_comments(body))})


def title_type(title: str) -> str:
    return title.split("(", 1)[0].split(":", 1)[0].split("!", 1)[0].strip()


def non_empty_lines(text: str) -> list[str]:
    return [line for line in text.splitlines() if line.strip()]


def needs_tested_line(pull_request: PullRequest) -> bool:
    """App and vendor diffs opened on or after TESTED_ON_SINCE name the version and OS."""
    app_change = any(
        path.startswith("crates/") or path.startswith("vendor/") for path in (changed.path for changed in pull_request.files)
    )
    if not app_change:
        return False
    return opened_since(pull_request, TESTED_ON_SINCE)


def opened_since(pull_request: PullRequest, instant: datetime) -> bool:
    if not pull_request.created_at:
        return True
    try:
        opened = datetime.fromisoformat(pull_request.created_at.replace("Z", "+00:00"))
    except ValueError:
        return True
    if opened.tzinfo is None:
        opened = opened.replace(tzinfo=timezone.utc)
    return opened >= instant


def names_tested_system(tests: str, with_version: bool) -> bool:
    lines = TESTED_ON_PATTERN.finditer(tests)
    return any(not with_version or SYSTEM_WITH_VERSION_PATTERN.match(tests, line.start("system")) for line in lines)



def platform_predicate(tokens: list[str]) -> str | None:
    if tokens == ["windows"]:
        return "windows"
    if len(tokens) == 3 and tokens[:2] == ["target_os", "="] and PLATFORM_LITERAL.fullmatch(tokens[2]):
        return tokens[2][1:-1]
    return None


def predicate_terms(tokens: list[str]) -> list[list[str]]:
    """Split a predicate list at top-level commas and stop at its closing parenthesis."""
    terms: list[list[str]] = []
    start = depth = 0
    for index, token in enumerate(tokens):
        if depth == 0 and token in (",", ")"):
            if start != index:
                terms.append(tokens[start:index])
            if token == ")":
                return terms
            start = index + 1
        elif token == "(":
            depth += 1
        elif token == ")":
            depth -= 1
    if start < len(tokens):
        terms.append(tokens[start:])
    return terms


def applies_to_windows(tokens: list[str], depth: int = 0) -> bool | None:
    if depth == MAX_CFG_DEPTH:
        return None
    platform = platform_predicate(tokens)
    if platform is not None:
        return platform == "windows"
    if tokens == ["unix"]:
        return False
    if len(tokens) < 3 or tokens[1] != "(" or tokens[-1] != ")":
        return None
    operator = tokens[0]
    values = [applies_to_windows(term, depth + 1) for term in predicate_terms(tokens[2:])]
    if operator == "not" and len(values) == 1 and values[0] is not None:
        return not values[0]
    if operator == "all":
        return False if False in values else None if None in values else True
    if operator == "any":
        return True if True in values else None if None in values else False
    return None


def requires_windows_note(tokens: list[str], depth: int = 0) -> bool:
    if depth == MAX_CFG_DEPTH:
        return False
    if platform_predicate(tokens) == "windows":
        return True
    if len(tokens) < 3 or tokens[1] != "(" or tokens[-1] != ")":
        return False
    terms = predicate_terms(tokens[2:])
    if tokens[0] == "all":
        return applies_to_windows(tokens) is not False and any(requires_windows_note(term, depth + 1) for term in terms)
    if tokens[0] == "any":
        platforms = [platform_predicate(term) for term in terms]
        return (
            ("windows" in platforms and None not in platforms)
            or (bool(terms) and all(requires_windows_note(term, depth + 1) for term in terms))
        )
    return False


def cfg_tokens(source: str):
    """Yield tokens without rescanning a raw string or comment body."""
    cursor = 0
    while match := CFG_TOKEN.search(source, cursor):
        cursor = match.end()
        if (hashes := match["hashes"]) is not None:
            terminator = '"' + hashes
            end = source.find(terminator, cursor)
            cursor = end + len(terminator) if end >= 0 else len(source)
        elif match[0] == "/*":
            depth = 1
            for boundary in BLOCK_COMMENT_BOUNDARY.finditer(source, cursor):
                depth += 1 if boundary[0] == "/*" else -1
                if depth == 0:
                    cursor = boundary.end()
                    break
            else:
                cursor = len(source)
            continue
        elif match[0].startswith("//"):
            continue
        yield match


def cargo_target_touches_windows(line: str) -> bool:
    header = line.strip()
    if not header.startswith("["):
        return False
    try:
        targets = tomllib.loads(header).get("target", {})
    except tomllib.TOMLDecodeError:
        return False
    if not isinstance(targets, dict):
        return False
    for target in targets:
        tokens = [match[0] for match in cfg_tokens(target)]
        if tokens[:2] == ["cfg", "("] and tokens[-1] == ")" and requires_windows_note(tokens[2:-1]):
            return True
    return False


def patch_touches_windows(patch: str, path: str) -> bool:
    if not path.endswith((".rs", ".toml")):
        return False
    for hunk in re.split(r"^@@.*$", patch, flags=re.MULTILINE):
        lines = [line for line in hunk.splitlines() if line.startswith(("+", " "))]
        if path.endswith(".toml"):
            if any(cargo_target_touches_windows(line[1:]) for line in lines if line.startswith("+")):
                return True
            continue
        source = "\n".join(lines)
        added_starts = [match.start() for match in re.finditer(r"^\+", source, re.MULTILINE)]
        if not added_starts:
            continue
        # Keep offsets while removing the diff prefix before tokenizing multiline predicates.
        source = re.sub(r"^[+ ]", " ", source, flags=re.MULTILINE)
        tokens = list(cfg_tokens(source))
        for index, match in enumerate(tokens):
            if match[0] not in ("cfg", "cfg_attr"):
                continue
            start = index + 1
            if start < len(tokens) and tokens[start][0] == "!":
                start += 1
            if start >= len(tokens) or tokens[start][0] != "(":
                continue
            condition = []
            depth = 0
            for offset in range(start + 1, len(tokens)):
                token = tokens[offset][0]
                if depth == 0 and token in (",", ")"):
                    break
                condition.append(token)
                depth += (token == "(") - (token == ")")
            if not condition:
                continue
            ending = tokens[start + len(condition)].end()
            line_start = source.rfind("\n", 0, match.start()) + 1
            if any(line_start <= position < ending for position in added_starts) and requires_windows_note(condition):
                return True
    return False

def check(pull_request: PullRequest) -> list[str]:
    """Returns one line per missing item, empty when the PR is ready for review."""
    missing: list[str] = []
    sections = parse_sections(pull_request.body)
    issue_numbers = [number for number in linked_issue_numbers(pull_request.body) if number in pull_request.linked_issue_labels]
    paths = [changed.path for changed in pull_request.files]

    if not TITLE_PATTERN.match(pull_request.title):
        missing.append("**Title**: use `type(scope): message` from the user's view, e.g. `fix(chat): a sent image no longer blinks`.")

    for name in REQUIRED_SECTIONS:
        if not find_section(sections, name):
            missing.append(f"**{name}**: the {name} section is missing or empty.")

    if not issue_numbers:
        problem = find_section(sections, "Problem") or ""
        if len(problem) < MIN_PROBLEM_CHARACTERS:
            missing.append(
                "**Problem**: fill in the Problem section: what is wrong or missing, when a user hits it "
                "(steps or when/then) and what should happen instead. A fix needs no issue; "
                "a link to an issue (`#123` or its URL) replaces this section."
            )

    if title_type(pull_request.title) == "feat":
        accepted = any(LABEL_ACCEPTED in pull_request.linked_issue_labels.get(number, []) for number in issue_numbers)
        if not accepted:
            missing.append(
                f"**Issue first**: this PR is a feature. Link an issue that a maintainer marked `{LABEL_ACCEPTED}`."
            )

    if any(UI_PATH_PATTERN.search(path) for path in paths) and LABEL_NO_VISUAL not in pull_request.labels:
        visible_body = strip_comments(pull_request.body)
        if not IMAGE_PATTERN.search(visible_body) and not NO_VISUAL_CHECKBOX_PATTERN.search(visible_body):
            missing.append(
                "**Screenshot**: the change touches UI code. Add a shot of the changed area taken with `--demo` data, "
                "or tick `No visible change` and say why."
            )

    tests = find_section(sections, "Tests") or ""
    if tests and needs_tested_line(pull_request) and not names_tested_system(
        tests, with_version=opened_since(pull_request, SYSTEM_VERSION_SINCE)
    ):
        missing.append(
            f"**Tests**: name the app version and the OS with its version, for example `{TESTED_EXAMPLE}`, "
            "`Tested: 0.6.1 on Windows 11` or `Tested: 0.6.1 on macOS 26`. `on Linux` alone is not enough: name the distribution."
        )
    touches_windows = any(patch_touches_windows(changed.patch, changed.path) or WINDOWS_PATH_PATTERN.search(changed.path) for changed in pull_request.files)
    if tests and touches_windows and "windows" not in tests.lower():
        missing.append("**Tests**: the change touches Windows-only code. Say whether you built and ran it on Windows.")

    review = find_section(sections, "Review") or ""
    if review and len(non_empty_lines(review)) < MIN_REVIEW_LINES:
        missing.append("**Review**: list at least two independent reviews of the diff and what happened to each finding (AGENTS.md).")

    forbidden = sorted({path.split("/", 1)[0] for path in paths if FORBIDDEN_PATH_PATTERN.match(path)})
    if forbidden:
        missing.append(f"**Scope**: remove planning folders from the PR: {', '.join(f'`{name}/`' for name in forbidden)}.")

    if any(path.startswith("vendor/") for path in paths) and "vendor" not in strip_comments(pull_request.body).lower():
        missing.append("**Scope**: the PR changes `vendor/`. Say in the summary why the fix belongs in the fork.")

    return missing


def render_comment(missing: list[str], is_draft: bool = False) -> str:
    if not missing and is_draft:
        # A draft is never reviewed: say so, or the author waits for nothing.
        return f"{COMMENT_MARKER}\n**PR gate: ready for review.** Everything is there: mark the PR ready for review so a maintainer sees it."
    if not missing:
        return f"{COMMENT_MARKER}\n**PR gate: ready for review.** Thanks, a maintainer will take a look."
    items = "\n".join(f"- [ ] {item}" for item in missing)
    return (
        f"{COMMENT_MARKER}\n**PR gate: not ready for review yet.** Please add:\n\n{items}\n\n"
        "Edit the description or push, and this comment updates itself. When everything is there, mark the PR "
        "ready for review. The rules are in CONTRIBUTING.md under \"When a PR is ready for review\". "
        f"A PR that stays `{LABEL_NEEDS_INFO}` for 14 days is closed; it can be reopened any time."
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


def load_pull_request(github: GitHub, number: int) -> tuple[dict, PullRequest]:
    raw = github.request("GET", f"/pulls/{number}")
    files = [
        ChangedFile(item["filename"], item.get("additions", 0), item.get("deletions", 0), item.get("patch", ""))
        for item in github.paged(f"/pulls/{number}/files")
    ]
    body = raw.get("body") or ""
    issue_labels: dict[int, list[str]] = {}
    for issue_number in linked_issue_numbers(body):
        try:
            issue = github.request("GET", f"/issues/{issue_number}")
        except urllib.error.HTTPError as error:
            if error.code == 404:
                continue
            raise
        if "pull_request" not in issue:
            issue_labels[issue_number] = [label["name"] for label in issue.get("labels", [])]
    labels = [label["name"] for label in raw.get("labels", [])]
    return raw, PullRequest(raw["title"], body, labels, files, issue_labels, raw.get("created_at"))


def is_exempt(raw: dict, labels: list[str]) -> bool:
    # Read through a default, as in upsert_comment: an author is not always sent.
    return LABEL_SKIP in labels or (raw.get("user") or {}).get("type") == "Bot" or raw.get("author_association") in EXEMPT_ASSOCIATIONS


def upsert_comment(github: GitHub, number: int, text: str) -> None:
    for comment in github.paged(f"/issues/{number}/comments"):
        if COMMENT_MARKER in (comment.get("body") or "") and (comment.get("user") or {}).get("type") == "Bot":
            if comment["body"] != text:
                github.request("PATCH", f"/issues/comments/{comment['id']}", {"body": text})
            return
    github.request("POST", f"/issues/{number}/comments", {"body": text})


def add_label(github: GitHub, number: int, labels: list[str], name: str) -> None:
    if name not in labels:
        github.request("POST", f"/issues/{number}/labels", {"labels": [name]})


def remove_label(github: GitHub, number: int, labels: list[str], name: str) -> None:
    if name not in labels:
        return
    try:
        github.request("DELETE", f"/issues/{number}/labels/{urllib.parse.quote(name)}")
    except urllib.error.HTTPError as error:
        if error.code != 404:
            raise


def update_labels(github: GitHub, number: int, labels: list[str], ready: bool) -> None:
    """Sets only the gate's own labels (needs info, needs review); the maintainers' status labels stay as they are."""
    if not ready:
        remove_label(github, number, labels, LABEL_NEEDS_REVIEW)
        add_label(github, number, labels, LABEL_NEEDS_INFO)
        return
    remove_label(github, number, labels, LABEL_NEEDS_INFO)
    if not any(label.startswith(STATUS_LABEL_PREFIX) and label != LABEL_NEEDS_INFO for label in labels):
        add_label(github, number, labels, LABEL_NEEDS_REVIEW)


def convert_to_draft(github: GitHub, node_id: str) -> None:
    query = "mutation($id: ID!) { convertPullRequestToDraft(input: {pullRequestId: $id}) { clientMutationId } }"
    try:
        response = github.request("POST", "https://api.github.com/graphql", {"query": query, "variables": {"id": node_id}})
    except urllib.error.HTTPError as error:
        print(f"::warning::could not convert to draft: {error}")
        return
    # GraphQL reports a refused mutation with status 200 and an "errors" list.
    for error in (response or {}).get("errors") or []:
        print(f"::warning::could not convert to draft: {error.get('message')}")


def run_gate(github: GitHub, number: int, enforce: bool) -> bool:
    raw, pull_request = load_pull_request(github, number)
    if raw["state"] != "open":
        return True
    if is_exempt(raw, pull_request.labels):
        print(f"#{number}: exempt")
        return True
    is_draft = bool(raw.get("draft"))
    if is_draft and enforce and LABEL_NEEDS_INFO not in pull_request.labels:
        print(f"#{number}: draft, gate runs when it is marked ready for review")
        return True
    missing = check(pull_request)
    upsert_comment(github, number, render_comment(missing, is_draft))
    update_labels(github, number, pull_request.labels, ready=not missing)
    if missing and enforce and not is_draft:
        convert_to_draft(github, raw["node_id"])
    print(f"#{number}: {'ready' if not missing else 'missing ' + str(len(missing))}")
    for item in missing:
        print(f"  - {item}")
    return is_draft or not missing


def rerun_failed_gate(github: GitHub, raw: dict) -> None:
    """A sweep or an issue label passes the PR, but the red check sits on the head commit's own run: run that again."""
    sha = urllib.parse.quote(raw["head"]["sha"])
    runs = github.request("GET", f"/actions/workflows/{GATE_WORKFLOW}/runs?head_sha={sha}&event=pull_request_target&per_page=20")
    latest = max((runs or {}).get("workflow_runs", []), key=lambda run: run["created_at"], default=None)
    if latest and latest.get("conclusion") == "failure":
        github.request("POST", f"/actions/runs/{latest['id']}/rerun")
        print(f"#{raw['number']}: re-ran the failed gate run {latest['id']}")


def dry_run(github: GitHub, number: int) -> int:
    _, pull_request = load_pull_request(github, number)
    missing = check(pull_request)
    if not missing:
        print(f"#{number}: ready for review")
        return 0
    print(f"#{number}: not ready, missing:")
    for item in missing:
        print(f"- {item.replace('**', '')}")
    return 1


def dry_run_number(value: str, repository: str) -> int | None:
    """Read the PR number from the path, never from a review or comment fragment."""
    if re.fullmatch(r"#?[0-9]+", value):
        return int(value.removeprefix("#"))
    try:
        url = urllib.parse.urlsplit(value)
    except ValueError:
        return None
    if url.scheme != "https" or url.netloc.lower() != "github.com":
        return None
    match = re.fullmatch(rf"/{re.escape(repository)}/pull/([0-9]+)(?:/.*)?", url.path, re.IGNORECASE)
    return int(match[1]) if match else None


def main() -> int:
    repository = os.environ.get("GITHUB_REPOSITORY") or DEFAULT_REPOSITORY
    github = GitHub(repository, os.environ.get("GITHUB_TOKEN", ""))
    if len(sys.argv) > 1:
        number = dry_run_number(sys.argv[2], repository) if len(sys.argv) == 3 and sys.argv[1] == "--dry-run" else None
        if not number:
            print("usage: python3 .github/scripts/pr_gate.py --dry-run <PR number or URL>", file=sys.stderr)
            return 2
        return dry_run(github, number)
    if os.environ.get("GITHUB_ACTIONS") != "true":
        print("Writes to GitHub only run in CI. Locally use --dry-run <PR number>.", file=sys.stderr)
        return 2
    number = os.environ.get("PR_NUMBER", "").strip()
    if number:
        return 0 if run_gate(github, int(number), enforce=True) else 1
    issue = os.environ.get("ISSUE_NUMBER", "").strip()
    failed = []
    for raw in github.paged("/pulls?state=open"):
        if issue and int(issue) not in linked_issue_numbers(raw.get("body") or ""):
            continue
        try:
            if run_gate(github, raw["number"], enforce=False):
                rerun_failed_gate(github, raw)
        except urllib.error.HTTPError as error:
            print(f"::warning::#{raw['number']}: {error}")
            failed.append(raw["number"])
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
