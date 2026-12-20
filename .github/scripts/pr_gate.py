"""Checks whether a pull request is ready for review (CONTRIBUTING.md, "When a PR is ready for review").

Run by .github/workflows/pr-gate.yml under pull_request_target: it reads the PR as data
through the API and never checks out or runs code from the PR.

Locally (Python 3.11+), after opening a PR or before marking it ready again:
`python3 .github/scripts/pr_gate.py --dry-run <number>`.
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
UI_PATH_PATTERN = re.compile(
    rf"^crates/app/src/({'|'.join(UI_DIRECTORIES)})/"
    rf"|^crates/app/src/notify/({'|'.join(UI_NOTIFY_FILES)})\.rs$"
    r"|^crates/app/src/[^/]+_view\.rs$|^crates/app-ui-kit/src/|/locales/"
)
IMAGE_PATTERN = re.compile(r"!\[[^\]]*\]\(|<img\s|<video\s|github\.com/user-attachments/|\.(png|jpe?g|gif|webp|mp4|webm)\b", re.IGNORECASE)
ISSUE_REFERENCE_PATTERN = re.compile(r"(?:https://github\.com/danieldaeschle/rusty-teams/issues/|(?<![\w/&])#)(\d+)\b")
NO_VISUAL_CHECKBOX_PATTERN = re.compile(r"^\s*[-*]\s*\[[xX]\]\s*no visible change", re.IGNORECASE | re.MULTILINE)
PLANNING_FOLDERS = ("openspec", ".specify", ".kiro")
FORBIDDEN_PATH_PATTERN = re.compile(rf"^({'|'.join(re.escape(folder) for folder in PLANNING_FOLDERS)})/")
WINDOWS_PATH_PATTERN = re.compile(r"(^|/)(win32|windows)(/|_[a-z]+\.rs$)|_win(dows)?\.rs$")
CFG_CALL_PATTERN = re.compile(r"(?<![\w.:])(cfg_attr|cfg)(?:\s*!\s*[(\[{]|\s*\()")
CFG_TOKEN_PATTERN = re.compile(
    r'(?:b|c)?r(?P<hashes>#*)"[\s\S]*?"(?P=hashes)'
    r'|"(?:\\[\s\S]|[^"\\])*"'
    r"|[A-Za-z_][A-Za-z0-9_]*"
    r"|[(),=]"
)
CFG_RAW_STRING_PATTERN = re.compile(r'(?:b|c)?r(?P<hashes>#*)"(?P<value>[\s\S]*)"(?P=hashes)')
# Mask TOML strings/comments only to locate real table headers in a diff hunk.
TOML_TEXT_PATTERN = re.compile(
    r'"""(?:\\[\s\S]|[^"\\]|"(?!""))*+(?:"{3,5}|\Z)'
    r"|'''(?:(?!''')[\s\S])*+(?:'{3,5}|\Z)"
    r'|"(?:\\[^\n]|[^"\\\n])*"'
    r"|'[^'\n]*'"
    r"|#[^\n]*"
)
CARGO_DEPENDENCY_TABLES = frozenset({"dependencies", "dev-dependencies", "build-dependencies"})
WINDOWS_TRIPLE_PATTERN = re.compile(r"[A-Za-z0-9_]+-[A-Za-z0-9_]+-windows(?:-[A-Za-z0-9_]+)?")
CFG_MAX_DEPTH = 64
CLOSING_DELIMITERS = {"(": ")", "[": "]", "{": "}"}
# "Not run: Windows" does not count: the line has to say where this build was tested.
TESTED_EXAMPLE = "Tested: 0.6.1 on Linux"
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
    rf"(?i)\btested:\s*(?:nightly|v?\d+\.\d+(?:\.\d+)?(?:[-+][\w.]+)?)\s+on\s+(?:{TESTED_NAMES})\b"
)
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
DRAFT_RETRY_MARKER = "<!-- pr-gate: retry previously gated draft -->"
GATE_BOT_LOGIN = "github-actions[bot]"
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
    if not pull_request.created_at:
        return True
    try:
        opened = datetime.fromisoformat(pull_request.created_at.replace("Z", "+00:00"))
    except ValueError:
        return True
    if opened.tzinfo is None:
        opened = opened.replace(tzinfo=timezone.utc)
    return opened >= TESTED_ON_SINCE


def patch_hunks(patch: str) -> list[tuple[str, list[bool]]]:
    """New-file lines of each hunk, with a flag per line marking added lines."""
    hunks: list[tuple[str, list[bool]]] = []
    lines: list[str] = []
    added_flags: list[bool] = []

    def flush() -> None:
        if lines:
            hunks.append(("\n".join(lines), list(added_flags)))
            lines.clear()
            added_flags.clear()

    in_hunk = False
    for line in patch.splitlines():
        if line.startswith("@@"):
            flush()
            in_hunk = True
            continue
        if not in_hunk:
            continue
        if line.startswith("\\"):
            continue
        if line.startswith("+"):
            lines.append(line[1:])
            added_flags.append(True)
        elif line.startswith("-"):
            continue
        elif line.startswith(" ") or line == "":
            lines.append(line[1:] if line.startswith(" ") else "")
            added_flags.append(False)
        else:
            flush()
            in_hunk = False
    flush()
    return hunks


def raw_string_end(code: str, start: int) -> int | None:
    if start > 0 and (code[start - 1].isalnum() or code[start - 1] == "_"):
        return None
    position = start
    if position < len(code) and code[position] in "bc":
        position += 1
    if position >= len(code) or code[position] != "r":
        return None
    position += 1
    hashes = 0
    while position < len(code) and code[position] == "#":
        hashes += 1
        position += 1
    if position >= len(code) or code[position] != '"':
        return None
    terminator = '"' + "#" * hashes
    end = code.find(terminator, position + 1)
    return len(code) if end == -1 else end + len(terminator)


def char_literal_end(code: str, start: int) -> int | None:
    position = start + 1
    if position >= len(code):
        return None
    if code[position] == "\\":
        position += 1
        if position >= len(code):
            return None
        if code[position] == "u" and position + 1 < len(code) and code[position + 1] == "{":
            close = code.find("}", position + 2)
            if close == -1:
                return None
            position = close + 1
        else:
            position += 1
    elif code[position] in ("\n", "'"):
        return None
    else:
        position += 1
    if position < len(code) and code[position] == "'":
        return position + 1
    return None


def mask_rust(code: str, mask_strings: bool = True) -> str:
    """Blanks comments, and optionally strings and char literals, keeping newlines."""
    chars = list(code)
    length = len(code)

    def blank(start: int, end: int) -> None:
        for position in range(start, min(end, length)):
            if chars[position] != "\n":
                chars[position] = " "

    index = 0
    while index < length:
        if code.startswith("//", index):
            end = code.find("\n", index)
            end = length if end == -1 else end
            blank(index, end)
            index = end
        elif code.startswith("/*", index):
            depth = 1
            end = index + 2
            while end < length and depth:
                if code.startswith("/*", end):
                    depth += 1
                    end += 2
                elif code.startswith("*/", end):
                    depth -= 1
                    end += 2
                else:
                    end += 1
            blank(index, end)
            index = end
        else:
            raw_end = raw_string_end(code, index)
            if raw_end is not None:
                if mask_strings:
                    blank(index, raw_end)
                index = raw_end
            elif code[index] == '"':
                end = index + 1
                while end < length and code[end] != '"':
                    end += 2 if code[end] == "\\" else 1
                end = min(end + 1, length)
                if mask_strings:
                    blank(index, end)
                index = end
            elif code[index] == "'":
                end = char_literal_end(code, index)
                if end is None:
                    index += 1
                else:
                    if mask_strings:
                        blank(index, end)
                    index = end
            else:
                index += 1
    return "".join(chars)


def cfg_string_value(token: str) -> str:
    if len(token) >= 2 and token.startswith('"') and token.endswith('"'):
        return token[1:-1]
    raw = CFG_RAW_STRING_PATTERN.fullmatch(token)
    return raw["value"] if raw else token


def parse_cfg_node(tokens: list[str], index: int = 0, depth: int = 0, allow_unclosed: bool = False):
    if depth > CFG_MAX_DEPTH or index >= len(tokens):
        return None, index
    name = tokens[index]
    if not (name[0].isalpha() or name[0] == "_"):
        return None, index
    index += 1
    if index < len(tokens) and tokens[index] == "=":
        value = tokens[index + 1] if index + 1 < len(tokens) else None
        index += 2
        return (name, cfg_string_value(value) if value is not None else None), index
    if index >= len(tokens) or tokens[index] != "(":
        return (name, None), index
    index += 1
    children = []
    while index < len(tokens) and tokens[index] != ")":
        if tokens[index] == ",":
            index += 1
            continue
        child, next_index = parse_cfg_node(tokens, index, depth + 1, allow_unclosed)
        if child is None or next_index == index:
            if allow_unclosed:
                break
            return None, index
        children.append(child)
        index = next_index
    if index >= len(tokens):
        return ((name, children), index) if allow_unclosed else (None, index)
    return (name, children), index + 1


def mentions_windows(node) -> bool:
    if node is None:
        return False
    kind, value = node
    if kind == "windows":
        return value is None
    if kind in ("target_os", "target_family"):
        return value == "windows"
    if not isinstance(value, list):
        return False
    return any(mentions_windows(child) for child in value)


def has_other_platform(node) -> bool:
    """True when the node names a platform other than Windows."""
    if node is None:
        return False
    kind, value = node
    if kind in ("target_os", "target_family"):
        return value != "windows"
    if kind == "not" or not isinstance(value, list):
        return False
    return any(has_other_platform(child) for child in value)


def any_alternatives(children: list) -> list:
    """Alternatives of an `any` group, with nested `any` groups flattened. `all` is not flattened."""
    flattened = []
    for child in children:
        if child[0] == "any" and isinstance(child[1], list):
            flattened.extend(any_alternatives(child[1]))
        else:
            flattened.append(child)
    return flattened


def negate_cfg_node(node):
    if node is None:
        return None
    kind, value = node
    if kind == "not" and isinstance(value, list) and len(value) == 1:
        return value[0]
    return ("not", [node])


def normalize_cfg_node(node):
    """Push double negation and De Morgan into a simple positive/negated form."""
    if node is None:
        return None
    kind, value = node
    if not isinstance(value, list):
        return node
    children = [normalize_cfg_node(child) for child in value]
    if kind == "not" and len(children) == 1:
        child_kind, child_value = children[0]
        if child_kind == "not" and isinstance(child_value, list) and len(child_value) == 1:
            return child_value[0]
        if child_kind in ("any", "all") and isinstance(child_value, list):
            inverted = "all" if child_kind == "any" else "any"
            return normalize_cfg_node((inverted, [normalize_cfg_node(("not", [child])) for child in child_value]))
    return (kind, children)


def negated_cfg_call(code: str, match: re.Match) -> bool:
    """True for `!cfg!(...)` but not for attributes or `!= cfg!(...)`."""
    if "!" not in code[match.start() : match.end()]:
        return False
    index = match.start() - 1
    negations = 0
    while index >= 0:
        if code[index].isspace():
            index -= 1
        elif code[index] == "!":
            negations += 1
            index -= 1
        else:
            break
    return negations % 2 == 1


def is_cfg_call(code: str, match: re.Match) -> bool:
    """True for a cfg macro (`cfg!`) or an attribute (`#[cfg(...)]`), not a bare identifier call."""
    if "!" in code[match.start() : match.end()]:
        return True
    index = match.start() - 1
    while index >= 0 and code[index].isspace():
        index -= 1
    if index < 0 or code[index] != "[":
        return False
    index -= 1
    while index >= 0 and code[index].isspace():
        index -= 1
    if index >= 0 and code[index] == "!":
        index -= 1
        while index >= 0 and code[index].isspace():
            index -= 1
    return index >= 0 and code[index] == "#"


def is_windows_cfg(node) -> bool:
    if node is None:
        return False
    kind, value = node
    if kind == "windows":
        return value is None
    if kind in ("target_os", "target_family"):
        return value == "windows"
    if kind == "not" or not isinstance(value, list):
        return False
    if kind == "all":
        return any(is_windows_cfg(child) for child in value)
    if kind == "any":
        # cfg(any(windows, test)) also builds in the Linux test job; a Windows arm
        # next to another platform arm is platform code the Linux job cannot test.
        alternatives = any_alternatives(value)
        if any(child[0] == "test" or (child[0] == "not" and mentions_windows(child)) for child in alternatives):
            return False
        if len(alternatives) == 1:
            return is_windows_cfg(alternatives[0])
        if not any(is_windows_cfg(child) for child in alternatives):
            return False
        if all(mentions_windows(child) for child in alternatives):
            return True
        return any(has_other_platform(child) for child in alternatives)
    return False


def matching_delimiter(code: str, open_index: int) -> int | None:
    opener = code[open_index]
    closer = CLOSING_DELIMITERS.get(opener)
    if closer is None:
        return None
    depth = 0
    for index in range(open_index, len(code)):
        if code[index] == opener:
            depth += 1
        elif code[index] == closer:
            depth -= 1
            if depth == 0:
                return index
    return None


def top_level_comma(text: str) -> int | None:
    depth = 0
    for index, char in enumerate(text):
        if char == "(":
            depth += 1
        elif char == ")":
            depth -= 1
        elif char == "," and depth == 0:
            return index
    return None


def line_ranges(code: str, added_flags: list[bool]) -> list[tuple[int, int, bool]]:
    ranges = []
    offset = 0
    for line, added in zip(code.split("\n"), added_flags):
        end = offset + len(line)
        ranges.append((offset, end, added))
        offset = end + 1
    return ranges


def line_names_windows(comments_only: str, masked: str) -> bool:
    tokens = list(CFG_TOKEN_PATTERN.finditer(comments_only))
    for key, equals, value in zip(tokens, tokens[1:], tokens[2:]):
        if key.group() not in ("target_os", "target_family") or equals.group() != "=":
            continue
        # Keep the quoted value, but the predicate key and equals must be code.
        if masked[key.start() : key.end()] == key.group() and masked[equals.start()] == "=":
            if cfg_string_value(value.group()) == "windows":
                return True
    return False


def patch_touches_windows_code(patch: str) -> bool:
    """True when an added Rust line has a Windows-only cfg condition.

    Context lines around changed lines are scanned, so a cfg spanning them is
    seen. A hunk that starts inside a block comment or multiline string whose
    opener is not in the hunk has no context to see it and is parsed as code.
    """
    for code, added_flags in patch_hunks(patch):
        masked = mask_rust(code)
        comments_only = mask_rust(code, mask_strings=False)
        ranges = line_ranges(code, added_flags)
        covered = []
        skip_until = -1
        for match in CFG_CALL_PATTERN.finditer(masked):
            if match.start() < skip_until or not is_cfg_call(masked, match):
                continue
            open_index = match.end() - 1
            close_index = matching_delimiter(masked, open_index)
            skip_until = close_index + 1 if close_index is not None else len(masked)
            # A multiline attribute can end past the hunk's context lines. The
            # opener is enough to classify the predicate prefix.
            call_start = match.start()
            call_end = close_index + 1 if close_index is not None else len(masked)
            covered.append((call_start, call_end))
            if not any(added and start < call_end and end > call_start for start, end, added in ranges):
                continue
            content_end = close_index if close_index is not None else len(comments_only)
            content = comments_only[open_index + 1 : content_end]
            if match.group(1) == "cfg_attr":
                comma = top_level_comma(masked[open_index + 1 : content_end])
                if comma is not None:
                    content = content[:comma]
            tokens = [token.group(0) for token in CFG_TOKEN_PATTERN.finditer(content)]
            node, _ = parse_cfg_node(tokens, allow_unclosed=close_index is None)
            node = normalize_cfg_node(node)
            if negated_cfg_call(masked, match):
                node = normalize_cfg_node(negate_cfg_node(node))
            if is_windows_cfg(node):
                return True
        # A multiline attribute whose opener is above the hunk still leaves
        # target_os = "windows" visible on the added line.
        for start, end, added in ranges:
            if not added or any(start < call_end and end > call_start for call_start, call_end in covered):
                continue
            if line_names_windows(comments_only[start:end], masked[start:end]):
                return True
    return False


def cargo_selector_names_windows(selector: str) -> bool:
    if WINDOWS_TRIPLE_PATTERN.fullmatch(selector):
        return True
    cfg = re.fullmatch(r"cfg\((.*)\)", selector)
    if cfg is None:
        return False
    tokens = [token.group() for token in CFG_TOKEN_PATTERN.finditer(cfg[1])]
    node, end = parse_cfg_node(tokens)
    return end == len(tokens) and is_windows_cfg(normalize_cfg_node(node))


def patch_adds_windows_cargo_dependency_table(patch: str) -> bool:
    """Recognise added target dependency headers, not strings or unchanged context."""
    for code, added_flags in patch_hunks(patch):
        masked = TOML_TEXT_PATTERN.sub(lambda match: re.sub(r"[^\n]", " ", match.group()), code)
        for start, end, added in line_ranges(code, added_flags):
            if not added:
                continue
            header = code[start:end].lstrip()
            if not header.startswith("[") or not masked[start:end].lstrip().startswith("["):
                continue
            try:
                targets = tomllib.loads(header).get("target", {})
            except tomllib.TOMLDecodeError:
                continue
            if not isinstance(targets, dict):
                continue
            for selector, sections in targets.items():
                if (
                    isinstance(sections, dict)
                    and any(isinstance(sections.get(name), dict) for name in CARGO_DEPENDENCY_TABLES)
                    and cargo_selector_names_windows(selector)
                ):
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
    if tests and needs_tested_line(pull_request) and not TESTED_ON_PATTERN.search(tests):
        missing.append(
            f"**Tests**: name the app version and where you tested, for example `{TESTED_EXAMPLE}`. "
            "A distribution name counts as well, for example `Tested: 0.6.1 on Ubuntu 24.04`."
        )
    touches_windows = any(
        (changed.path.endswith(".rs") and patch_touches_windows_code(changed.patch))
        or (changed.path.rsplit("/", 1)[-1] == "Cargo.toml" and patch_adds_windows_cargo_dependency_table(changed.patch))
        or WINDOWS_PATH_PATTERN.search(changed.path)
        for changed in pull_request.files
    )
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


def render_error_comment(retry_draft: bool = False) -> str:
    comment = (
        f"{COMMENT_MARKER}\n**PR gate: could not finish checking this pull request.** "
        "The check hit an internal error, so this is not a missing-information result. "
        "It will run again when the pull request is updated."
    )
    return f"{comment}\n{DRAFT_RETRY_MARKER}" if retry_draft else comment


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


def gate_comment(github: GitHub, number: int) -> dict | None:
    for comment in github.paged(f"/issues/{number}/comments"):
        author = comment.get("user") or {}
        if (
            author.get("type") == "Bot"
            and author.get("login") == GATE_BOT_LOGIN
            and (comment.get("body") or "").startswith(f"{COMMENT_MARKER}\n")
        ):
            return comment
    return None


def upsert_comment(github: GitHub, number: int, text: str) -> None:
    comment = gate_comment(github, number)
    if comment is None:
        github.request("POST", f"/issues/{number}/comments", {"body": text})
    elif comment["body"] != text:
        github.request("PATCH", f"/issues/comments/{comment['id']}", {"body": text})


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


def update_labels(github: GitHub, number: int, labels: list[str], ready: bool, keep_needs_info: bool = False) -> None:
    """Sets only the gate's own labels (needs info, needs review); the maintainers' status labels stay as they are."""
    if not ready:
        remove_label(github, number, labels, LABEL_NEEDS_REVIEW)
        add_label(github, number, labels, LABEL_NEEDS_INFO)
        return
    if not keep_needs_info:
        remove_label(github, number, labels, LABEL_NEEDS_INFO)
    if not any(label.startswith(STATUS_LABEL_PREFIX) and label != LABEL_NEEDS_INFO for label in labels):
        add_label(github, number, labels, LABEL_NEEDS_REVIEW)


def convert_to_draft(github: GitHub, node_id: str) -> None:
    query = "mutation($id: ID!) { convertPullRequestToDraft(input: {pullRequestId: $id}) { clientMutationId } }"
    try:
        github.request("POST", "https://api.github.com/graphql", {"query": query, "variables": {"id": node_id}})
    except urllib.error.HTTPError as error:
        print(f"::warning::could not convert to draft: {error}")


def clear_gate_output(github: GitHub, number: int, labels: list[str], retry_draft: bool = False) -> None:
    """Replace a stale verdict without losing the only retry state for a gated draft."""
    try:
        upsert_comment(github, number, render_error_comment(retry_draft))
    except Exception as cleanup_error:  # noqa: BLE001 - the check failure is already reported
        print(f"::warning::#{number}: could not update the gate comment: {cleanup_error}")
        if retry_draft:
            # Keep the old label if we couldn't store its replacement retry state.
            labels = [label for label in labels if label != LABEL_NEEDS_INFO]
    for label in (LABEL_NEEDS_INFO, LABEL_NEEDS_REVIEW):
        try:
            remove_label(github, number, labels, label)
        except Exception as cleanup_error:  # noqa: BLE001 - keep trying the other cleanup steps
            print(f"::warning::#{number}: could not remove {label}: {cleanup_error}")


def run_gate(github: GitHub, number: int, enforce: bool) -> bool | None:
    raw, pull_request = load_pull_request(github, number)
    if raw["state"] != "open":
        return True
    if is_exempt(raw, pull_request.labels):
        print(f"#{number}: exempt")
        return True
    is_draft = bool(raw.get("draft"))
    retry_draft = is_draft and LABEL_NEEDS_INFO in pull_request.labels
    if is_draft and not retry_draft:
        comment = gate_comment(github, number)
        retry_draft = comment is not None and comment["body"] == render_error_comment(retry_draft=True)
        if enforce and not retry_draft:
            print(f"#{number}: draft, gate runs when it is marked ready for review")
            return True
    try:
        missing = check(pull_request)
    except Exception as error:  # noqa: BLE001 - one bad patch must not stop the sweep
        print(f"::warning::#{number}: the PR gate could not check this pull request: {error}")
        # An unfinished check is not a missing-information verdict.
        clear_gate_output(github, number, pull_request.labels, retry_draft)
        return None
    comment = render_comment(missing, is_draft)
    if not retry_draft:
        upsert_comment(github, number, comment)
    update_labels(github, number, pull_request.labels, ready=not missing, keep_needs_info=retry_draft)
    if retry_draft:
        # Keep at least one retry signal until the replacement verdict is published.
        upsert_comment(github, number, comment)
        if not missing:
            remove_label(github, number, pull_request.labels, LABEL_NEEDS_INFO)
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
            ready = run_gate(github, raw["number"], enforce=False)
            if ready:
                rerun_failed_gate(github, raw)
        except Exception as error:  # noqa: BLE001 - one bad PR must not stop the sweep
            print(f"::warning::#{raw['number']}: {error}")
            failed.append(raw["number"])
            continue
        if ready is None:
            failed.append(raw["number"])
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
