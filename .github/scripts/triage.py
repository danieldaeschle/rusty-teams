"""Labels an issue or pull request from its title and text.

Run by .github/workflows/triage.yml. It reads the item through the API and never
checks out or runs code from a pull request.

Type, area, platform and kind are set once, when the item is opened, so a later
edit never undoes a maintainer's correction. An edit of an issue only updates its
version label and the "needs info" request this script made itself. Only labels
that already exist in the repository are added.

Locally: `python3 .github/scripts/triage.py --dry-run <number>`.
That prints the decision and changes nothing on GitHub. It decides as if the item
was just opened. Set EVENT_ACTION=edited to see what an edit would do.
"""

import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from typing import Any

COMMENT_MARKER = "<!-- triage -->"
LABEL_NEEDS_INFO = "status: needs info"
KEPT_STATUS = ("status: accepted", "status: backlog", "status: not planned")
DEFAULT_REPOSITORY = "danieldaeschle/rusty-teams"

SCOPE_AREA = {
    "chat": "area: chat",
    "composer": "area: chat",
    "sidebar": "area: chat",
    "emoji": "area: chat",
    "files": "area: chat",
    "notify": "area: chat",
    "calls": "area: calls",
    "calling": "area: calls",
    "calendar": "area: calendar",
    "sign-in": "area: sign-in",
    "login": "area: sign-in",
    "session": "area: sign-in",
    "search": "area: search",
    "updates": "area: updates",
    "sharing": "area: sharing",
    "share": "area: sharing",
    "agents": "area: agents",
    "mcp": "area: agents",
}

PATH_AREA = (
    (re.compile(r"crates/(calling/|app/src/views/call|app/src/call/)"), "area: calls"),
    (re.compile(r"calendar"), "area: calendar"),
    (re.compile(r"crates/app/src/views/(conversation|composer|sidebar|message)"), "area: chat"),
    (re.compile(r"crates/(session/|browser/)|sign_in"), "area: sign-in"),
    (re.compile(r"crates/app/src/agents/|/mcp"), "area: agents"),
    (re.compile(r"sharing|screen\.rs"), "area: sharing"),
    (re.compile(r"/search"), "area: search"),
)

DISTRO_VERSION = re.compile(
    r"(?i)\b(ubuntu|kubuntu|xubuntu|fedora|debian|zorin(?:\s*os)?|opensuse|open\s*suse|linux\s*mint|pop!_os|cachyos|arch(?:\s*linux)?|nixos)\b"
    r"(?:\s+[A-Za-z]+){0,2}\s+(unstable|sid|tumbleweed|rawhide|\d+(?:\.\d+)?)"
)
DISTRO_NAME = (
    (r"(?i)\bkubuntu\b", "ubuntu"),
    (r"(?i)\bxubuntu\b", "ubuntu"),
    (r"(?i)\bubuntu\b", "ubuntu"),
    (r"(?i)\bfedora\b", "fedora"),
    (r"(?i)\bdebian\b", "debian"),
    (r"(?i)\bzorin\b", "zorin"),
    (r"(?i)\bopen\s*suse\b", "opensuse"),
    (r"(?i)\blinux mint\b", "mint"),
    (r"(?i)\bcachyos\b", "cachyos"),
    (r"(?i)\bnixos\b", "nixos"),
    (r"(?i)\barch\b", "arch"),
)
TITLE_AREA = (
    (r"\b(chat|message|composer|sidebar)\b", "area: chat"),
    (r"\b(call|calls|calling|camera|microphone)\b", "area: calls"),
    (r"\bcalendar\b", "area: calendar"),
    (r"\b(sign-in|login)\b", "area: sign-in"),
    (r"\bsearch\b", "area: search"),
    (r"\bupdates\b", "area: updates"),
    (r"\bsharing\b", "area: sharing"),
    (r"\b(agent|mcp)\b", "area: agents"),
)
DESKTOP_NAME = (
    (r"(?i)\bKubuntu\b", "kde"),
    (r"(?i)\bXubuntu\b", "xfce"),
    (r"\bGNOME\b(?!\s+Web)", "gnome"),
    (r"\bKDE\b|\bPlasma\b", "kde"),
    (r"\bXFCE\b", "xfce"),
    (r"\bCOSMIC\b", "cosmic"),
    (r"\bCinnamon\b", "cinnamon"),
    (r"\bMATE\b", "mate"),
    (r"\bLXQt\b", "lxqt"),
    (r"\bBudgie\b", "budgie"),
)
WM_NAME = (
    (r"\bWayland\b", "wayland"),
    (r"\bX11\b|\bXorg\b", "x11"),
    (r"\bHyprland\b", "hyprland"),
    (r"\bSway\b", "sway"),
    (r"\bNiri\b", "niri"),
    (r"\bUmbriel\b", "umbriel"),
)
WAYLAND_COMPOSITORS = {"hyprland", "sway", "niri", "umbriel"}

BULLETS = {
    "app": "App version from Settings → Help.",
    "os": "Operating system and its version: Windows 11, macOS 15, or a Linux distribution such as Ubuntu 26.04. On Linux, also the desktop (GNOME, KDE, XFCE, COSMIC) and the session (Wayland or X11).",
    "distro": "Distribution and its version, for example Ubuntu 26.04 or Fedora 43.",
    "desktop": "Desktop: GNOME, KDE, XFCE, or COSMIC.",
    "wm": "Session: Wayland or X11.",
}


@dataclass
class Decision:
    issue_type: str | None = None
    add: list[str] = field(default_factory=list)
    remove: list[str] = field(default_factory=list)
    missing: list[str] = field(default_factory=list)

    @property
    def comment(self) -> str | None:
        if not self.missing:
            return None
        lines = "\n".join(f"- {BULLETS[key]}" for key in self.missing)
        return f"{COMMENT_MARKER}\nThis report is missing environment details, so it is marked needs info.\n\nPlease add:\n\n{lines}\n"


def strip_asides(text: str) -> str:
    text = re.sub(r"(?i)same on windows and macos", "", text)
    text = re.sub(r"(?i)\blike\b[^\n]*\b(hyprland|sway|gnome|kde)\b", "", text)
    return text


def environment_text(title: str, body: str, title_only: bool) -> str:
    if title_only:
        return strip_asides(title)
    parts = [title]
    field_match = re.search(r"(?im)^#{0,3}\s*Operating system\s*\n+\s*([^\n]+)", body)
    if field_match:
        parts.append(field_match.group(1))
    for line in body.splitlines():
        if re.search(r"wayland/|\.rs\b|crates/", line):
            continue
        if re.search(r"(?i)\b(gnome web|epiphany)\b", line):
            continue
        if re.search(
            r"(?i)(^\s*-?\s*(os|distro|desktop|session|setup)\s*:|\b(ubuntu|fedora|debian|opensuse|cachyos|nixos|mint|zorin|gnome|kde|plasma|xfce|cosmic|wayland|x11|xorg|hyprland|sway|niri|umbriel)\b)",
            line,
        ):
            parts.append(line)
    return strip_asides("\n".join(parts))


def app_version(text: str) -> str | None:
    patterns = (
        r"(?im)^#{0,3}\s*App version\s*\n+\s*`?(v?(0\.\d+\.\d+(?:[-+][A-Za-z0-9.]+)?))",
        r"(?im)^#{0,3}\s*Version\s*\n+\s*`?(v?(0\.\d+\.\d+(?:[-+][A-Za-z0-9.]+)?))",
        r"(?i)\bVersion:\s*`?(v?(0\.\d+\.\d+(?:-nightly\.[0-9]+)?))",
        r"(?i)\b(?:rusty-teams-|rusty teams version:?\s*)(v?(0\.\d+\.\d+(?:-nightly\.[0-9]+)?))",
        r"(?i)\b(v?(0\.\d+\.\d+))\s*\((?:deb|rpm|linux|windows|macos|appimage)",
        r"(?i)\b(?:tested:?|build)\s*`?(v?(0\.\d+\.\d+))\b",
    )
    for pattern in patterns:
        match = re.search(pattern, text)
        if not match:
            continue
        raw = match.group(1)
        version = raw[1:] if raw.lower().startswith("v") else raw
        base = re.match(r"(0\.\d+\.\d+)(-nightly)?", version)
        if base:
            return base.group(1) + ("-nightly" if base.group(2) else "")
    return None


def issue_kind(title: str) -> str | None:
    """Bug or Feature when the title says so, else None for a maintainer to decide."""
    head = title.strip().lower()
    if "bug/feature" in head or "[bug / feature" in head:
        if re.search(r"crash|fail|error|panic|loop", head):
            return "Bug"
        return "Feature"
    if re.match(r"\[?(feat|feature|rfc)\b", head):
        return "Feature"
    if re.match(r"\[?(bug|fix)\b", head):
        return "Bug"
    if head.endswith("?") or re.match(r"(how|what|why|where|when|which|who|can|could|is|are|does|do|question)\b", head):
        return None
    if re.search(r"\b(crash|panic|fails|does not|doesn't|never)\b", head):
        return "Bug"
    return None


def title_scope(title: str) -> str | None:
    match = re.match(r"^[a-z]+\(([^)]+)\)", title.strip().lower())
    return match.group(1) if match else None


def areas_for(title: str, files: list[str]) -> list[str]:
    scope = title_scope(title)
    if scope in ("linux", "windows", "macos"):
        scope = None
    if scope in SCOPE_AREA:
        return [SCOPE_AREA[scope]]
    found: list[str] = []
    for pattern, label in TITLE_AREA:
        if re.search(pattern, title, re.IGNORECASE) and label not in found:
            found.append(label)
    if found:
        return found
    for path in files:
        for pattern, label in PATH_AREA:
            if pattern.search(path) and label not in found:
                found.append(label)
    return found


def platforms_from(text: str) -> list[str]:
    found = []
    if re.search(r"(?i)\blinux\b|\bubuntu\b|\bfedora\b|\bdebian\b|\bwayland\b|\bx11\b|\bxorg\b", text):
        found.append("platform: linux")
    if re.search(r"\bWindows\b|\[Windows\]|\b[Ww]indows\s*(?:10|11)\b", text):
        found.append("platform: windows")
    if re.search(r"(?i)\bmacos\b|\bmac\s*os\b", text):
        found.append("platform: macos")
    return found


def platforms_from_paths(files: list[str]) -> list[str]:
    found = []
    for path in files:
        if re.search(r"(^|/)linux(/|_)", path):
            found.append("platform: linux")
        elif re.search(r"(^|/)windows(/|_)|win32", path):
            found.append("platform: windows")
        elif re.search(r"(^|/)macos(/|_)", path):
            found.append("platform: macos")
    unique = list(dict.fromkeys(found))
    return unique if len(unique) == 1 else []


def named(text: str, table) -> list[str]:
    found = []
    for pattern, name in table:
        if re.search(pattern, text) and name not in found:
            found.append(name)
    return found


def linux_facts(text: str) -> tuple[list[str], list[str], list[str]]:
    distros = named(text, DISTRO_NAME)
    desktops = named(text, DESKTOP_NAME)
    sessions = named(text, WM_NAME)
    if any(name in WAYLAND_COMPOSITORS for name in sessions) and "wayland" not in sessions:
        sessions.append("wayland")
    return distros, desktops, sessions


def has_os_version(family: str, text: str) -> bool:
    if family == "windows":
        return bool(re.search(r"(?i)\bwindows\s*(10|11)\b", text))
    if family == "macos":
        return bool(re.search(r"(?i)\bmacos\s*\d+|\bmac\s*os\s*\d+", text))
    return bool(DISTRO_VERSION.search(text))


def pr_kind_label(title: str) -> str | None:
    kind = title.split("(", 1)[0].split(":", 1)[0].strip().lower()
    return {"fix": "bug", "feat": "enhancement", "docs": "documentation"}.get(kind)


def decide(
    title: str,
    body: str,
    labels: list[str],
    is_pull_request: bool,
    files: list[str] | None = None,
    *,
    known: set[str],
    opened: bool = True,
    current_type: str | None = None,
    asked: bool = False,
) -> Decision:
    """`known` is every label in the repository. `asked` is true when this script's
    needs-info comment is already on the issue."""
    files = files or []
    environment = environment_text(title, body or "", title_only=is_pull_request)
    decision = Decision()
    add: list[str] = []

    if is_pull_request:
        kind_label = pr_kind_label(title)
        if kind_label:
            add.append(kind_label)
    elif opened and not current_type:
        decision.issue_type = issue_kind(title)
        if decision.issue_type:
            decision.remove.extend(label for label in ("bug", "enhancement") if label in labels)

    scope = title_scope(title)
    if scope in ("linux", "windows", "macos"):
        add.append(f"platform: {scope}")
    add.extend(areas_for(title, files if is_pull_request else []))
    for label in platforms_from(environment):
        if label not in add:
            add.append(label)
    if is_pull_request:
        for label in platforms_from_paths(files):
            if label not in add:
                add.append(label)

    distros, desktops, sessions = linux_facts(environment)
    linux = (
        "platform: linux" in add
        or bool(distros or desktops or sessions)
        or (not is_pull_request and bool(re.search(r"(?i)\blinux\b", environment)))
    )
    if linux:
        if "platform: linux" not in add:
            add.append("platform: linux")
        if not is_pull_request or distros or desktops or sessions or "platform: linux" in add:
            add.extend(f"distro: {name}" for name in distros)
            add.extend(f"desktop: {name}" for name in desktops)
            add.extend(f"wm: {name}" for name in sessions)

    version = None if is_pull_request else app_version(title + "\n" + (body or ""))

    # Without a type, the "bug" label from the bug report form says it is a bug.
    issue_type = current_type or decision.issue_type
    is_bug = not is_pull_request and (issue_type == "Bug" or (not issue_type and "bug" in labels))
    # An edit never starts a new request: the issue may have been triaged without one.
    if is_bug and (opened or asked):
        missing = []
        if not version:
            missing.append("app")
        if linux:
            if not has_os_version("linux", environment):
                missing.append("distro")
            if not desktops:
                missing.append("desktop")
            if not sessions:
                missing.append("wm")
        elif "platform: windows" in add:
            if not has_os_version("windows", environment):
                missing.append("os")
        elif "platform: macos" in add:
            if not has_os_version("macos", environment):
                missing.append("os")
        else:
            missing.append("os")
        decision.missing = missing

    if not opened:
        add = []
        if asked and not decision.missing and LABEL_NEEDS_INFO in labels:
            decision.remove.append(LABEL_NEEDS_INFO)
    elif decision.missing:
        add.append(LABEL_NEEDS_INFO)

    version_label = f"version: {version}"
    if version and version_label in known:
        add.append(version_label)
        decision.remove.extend(label for label in labels if label.startswith("version:") and label != version_label)

    decision.remove = [label for label in decision.remove if label not in KEPT_STATUS]
    decision.add = [label for label in dict.fromkeys(add) if label in known and label not in labels]
    return decision


class GitHub:
    def __init__(self, repository: str, token: str):
        self.repository = repository
        self.base_url = f"https://api.github.com/repos/{repository}"
        self.token = token
        self._types: dict[str, str] | None = None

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

    def issue_type_id(self, name: str) -> str | None:
        if self._types is None:
            owner, repo = self.repository.split("/", 1)
            query = """
            query($owner: String!, $name: String!) {
              repository(owner: $owner, name: $name) {
                issueTypes(first: 20) { nodes { id name } }
              }
            }
            """
            payload = self.request(
                "POST",
                "https://api.github.com/graphql",
                {"query": query, "variables": {"owner": owner, "name": repo}},
            )
            nodes = (((payload or {}).get("data") or {}).get("repository") or {}).get("issueTypes", {}).get("nodes") or []
            self._types = {node["name"]: node["id"] for node in nodes}
        return self._types.get(name)

    def set_issue_type(self, node_id: str, name: str) -> None:
        type_id = self.issue_type_id(name)
        if not type_id:
            print(f"::warning::issue type {name} is not in the repository")
            return
        query = """
        mutation($id: ID!, $type: ID) {
          updateIssue(input: {id: $id, issueTypeId: $type}) { clientMutationId }
        }
        """
        self.request("POST", "https://api.github.com/graphql", {"query": query, "variables": {"id": node_id, "type": type_id}})


def is_request(comment: dict) -> bool:
    return COMMENT_MARKER in (comment.get("body") or "") and comment["user"]["type"] == "Bot"


def apply(github: GitHub, number: int, node_id: str | None, comments: list[dict], decision: Decision) -> None:
    if decision.issue_type and node_id:
        github.set_issue_type(node_id, decision.issue_type)
    if decision.add:
        github.request("POST", f"/issues/{number}/labels", {"labels": decision.add})
    for label in decision.remove:
        try:
            github.request("DELETE", f"/issues/{number}/labels/{urllib.parse.quote(label)}")
        except urllib.error.HTTPError as error:
            if error.code != 404:
                raise
    requests = [comment for comment in comments if is_request(comment)]
    if decision.missing:
        text = decision.comment or ""
        if requests:
            if requests[0]["body"] != text:
                github.request("PATCH", f"/issues/comments/{requests[0]['id']}", {"body": text})
            return
        github.request("POST", f"/issues/{number}/comments", {"body": text})
        return
    for comment in requests:
        github.request("DELETE", f"/issues/comments/{comment['id']}")


def load(github: GitHub, number: int, is_pull_request: bool, opened: bool) -> tuple[dict, list[dict], Decision]:
    files, comments = [], []
    if is_pull_request:
        raw = github.request("GET", f"/pulls/{number}")
        files = [item["filename"] for item in github.paged(f"/pulls/{number}/files")]
    else:
        raw = github.request("GET", f"/issues/{number}")
        comments = github.paged(f"/issues/{number}/comments")
    decision = decide(
        raw["title"],
        raw.get("body") or "",
        [label["name"] for label in raw.get("labels", [])],
        is_pull_request,
        files,
        known={label["name"] for label in github.paged("/labels")},
        opened=opened,
        current_type=(raw.get("type") or {}).get("name"),
        asked=any(is_request(comment) for comment in comments),
    )
    return raw, comments, decision


def print_decision(number: int, decision: Decision) -> None:
    print(f"#{number}: type={decision.issue_type or '-'} add={decision.add or '-'} remove={decision.remove or '-'}")
    if decision.missing:
        print("  needs info: " + ", ".join(decision.missing))


def dry_run(github: GitHub, number: int, opened: bool) -> int:
    raw = github.request("GET", f"/issues/{number}")
    is_pull_request = "pull_request" in raw
    _, _, decision = load(github, number, is_pull_request, opened)
    print_decision(number, decision)
    return 0


def main() -> int:
    repository = os.environ.get("GITHUB_REPOSITORY") or DEFAULT_REPOSITORY
    opened = os.environ.get("EVENT_ACTION", "opened") == "opened"
    github = GitHub(repository, os.environ.get("GITHUB_TOKEN", ""))
    if len(sys.argv) > 1:
        if len(sys.argv) == 3 and sys.argv[1] == "--dry-run" and (match := re.search(r"(\d+)$", sys.argv[2])):
            return dry_run(github, int(match.group(1)), opened)
        print("usage: python3 .github/scripts/triage.py --dry-run <number or URL>", file=sys.stderr)
        return 2
    if os.environ.get("GITHUB_ACTIONS") != "true":
        print("Writes to GitHub only run in CI. Locally use --dry-run <number>.", file=sys.stderr)
        return 2
    is_pull_request = os.environ.get("IS_PULL_REQUEST") == "true"
    number = (os.environ.get("PR_NUMBER") if is_pull_request else os.environ.get("ISSUE_NUMBER")) or ""
    number = number.strip()
    if not number:
        print("No issue or pull request number.", file=sys.stderr)
        return 2
    raw, comments, decision = load(github, int(number), is_pull_request, opened)
    if raw.get("state") != "open":
        print(f"#{number}: closed")
        return 0
    if raw["user"]["type"] == "Bot":
        print(f"#{number}: bot")
        return 0
    apply(github, int(number), raw.get("node_id"), comments, decision)
    print_decision(int(number), decision)
    return 0


if __name__ == "__main__":
    sys.exit(main())
