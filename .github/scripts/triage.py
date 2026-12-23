"""Labels an issue or pull request from its title and text.

Run by .github/workflows/triage.yml. It reads the item through the API and never
checks out or runs code from a pull request.

Type and priority are set once, when the item is opened. An edit updates its
version label (`version: <major>.<minor>`, one per minor release), the "needs info" request
this script made itself, and the area, platform, distro, desktop and wm labels. Of those it
changes only what the edited text says differently from the text before, so an edit never
undoes a maintainer's correction. A pull request gets its platform labels from the `Affects:`
line of its description, and only without one from its title and paths. When the author changes
that line, the labels follow it, also over a correction by hand. Only labels that already exist in the repository are added.

Locally: `python3 .github/scripts/triage.py --dry-run <number>`.
That prints the decision and changes nothing on GitHub. It decides as if the item
was just opened. Set EVENT_ACTION=edited to see what an edit would do, without the labels
that depend on the text before the edit.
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

# The workflow runs `python3 -I`, which leaves this directory off the import path.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ai_triage  # noqa: E402
import os_version  # noqa: E402

COMMENT_MARKER = "<!-- triage -->"
LABEL_NEEDS_INFO = "status: needs info"
# Authors whose issues never get a needs-info request.
MAINTAINER_ASSOCIATIONS = {"OWNER", "MEMBER", "COLLABORATOR"}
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
    (re.compile(r"crates/(calling|(app-|ui/)call(-model)?)/"), "area: calls"),
    (re.compile(r"calendar"), "area: calendar"),
    (re.compile(r"crates/(app-|ui/)(conversation|composer|sidebar)/"), "area: chat"),
    (re.compile(r"crates/(session/|browser/)|sign_in"), "area: sign-in"),
    (re.compile(r"crates/(app-|ui/)agents(-state)?/src/agents/|/mcp"), "area: agents"),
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
    (r"(?i)\bmanjaro\b", "manjaro"),
    (r"(?i)\bomarchy\b", "omarchy"),
    # "arch x86_64" names the CPU, not the distribution.
    (r"(?i)\barch\b(?!\W{0,3}(?:x86|amd|arm|aarch))", "arch"),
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
# Rolling releases have no version to ask for.
ROLLING_DISTROS = {"arch", "cachyos", "manjaro", "omarchy"}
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
    (r"\bPantheon\b", "pantheon"),
)
WM_NAME = (
    (r"(?i)\bWayland\b", "wayland"),
    (r"(?i)\bX11\b|\bXorg\b", "x11"),
    (r"(?i)\bHyprland\b", "hyprland"),
    (r"\bSway\b", "sway"),
    (r"\bNiri\b", "niri"),
    (r"\bUmbriel\b", "umbriel"),
    (r"(?<!Core )\bi3\b(?!-\d)", "i3"),
)
WAYLAND_COMPOSITORS = {"hyprland", "sway", "niri", "umbriel"}
# These replace the desktop, so there is no desktop to ask for.
WINDOW_MANAGERS = WAYLAND_COMPOSITORS | {"i3"}

WINDOWS_VERSION = re.compile(r"(?i)\bwin(?:dows)?\W{0,3}(?:(?:pro|home|enterprise)\W{1,3})?1[01]\b|\bwindows server \d{4}\b")
MACOS_VERSION = re.compile(r"(?i)\bmac\s?os\W{0,3}(?:[a-z]+\W{1,3})?\d+")
ENVIRONMENT_LINE = re.compile(r"(?i)(os|operating system|distro|distribution|desktop|session|setup|environment)\W{0,3}:")
LINUX_LINE = re.compile(
    r"(?i)\b(ubuntu|kubuntu|xubuntu|fedora|debian|opensuse|cachyos|nixos|mint|zorin|manjaro|omarchy|arch linux"
    r"|gnome|kde|plasma|xfce|cosmic|wayland|x11|xorg|hyprland|sway|niri|umbriel|i3)\b"
)
LINUX_DETAIL_GROUPS = {"distro", "desktop", "wm"}
# A path in prose, such as `crates/core/src/people.rs:10-20`, or a link to the file on GitHub.
# A backtrace or log is pasted without the backticks.
SOURCE_REFERENCE = re.compile(
    r"`(?:crates|vendor)/[^`\s]+\.rs(?:[:#][\dL:-]+)?`|https://github\.com/[\w.-]+/[\w.-]+/blob/[^\s)]+\.rs\b"
)
APP_VERSION = r"(?<![\d.])(\d\.\d{1,3}\.\d{1,3})(?![\d.]*\d)(-nightly)?"

BULLETS = {
    "app": "App version from Settings → Help.",
    "os": "Operating system and its version: Windows 11, macOS 15, or a Linux distribution such as Ubuntu 26.04. On Linux, also the desktop (GNOME, KDE, XFCE, COSMIC) and the session (Wayland or X11).",
    "distro": "Distribution and its version, for example Ubuntu 26.04 or Fedora 43.",
    "desktop": "Desktop or window manager, for example GNOME, KDE, XFCE, COSMIC, or Hyprland.",
    "wm": "Session: Wayland or X11.",
    **ai_triage.MISSING,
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
        return f"{COMMENT_MARKER}\nThis report is missing details, so it is marked needs info.\n\nPlease add:\n\n{lines}\n"


def strip_asides(text: str) -> str:
    text = re.sub(r"(?i)same on windows and macos", "", text)
    text = re.sub(r"(?i)\bnot on (windows|macos|linux)\b", "", text)
    text = re.sub(r"(?i)\blike\b[^\n]{0,80}\b(hyprland|sway|gnome|kde)\b", "", text)
    return text


def field_value(body: str, *names: str) -> str:
    """The first line of text under a heading such as "### App version"."""
    # Line by line, not one regex: a long run of blank lines must stay cheap.
    in_field = False
    for line in body.splitlines():
        line = line.strip()
        if in_field and line:
            return line
        if line.strip("#*: \t").lower() in names:
            in_field = True
    return ""


@dataclass
class Environment:
    text: str  # every line that describes the reporter's system
    stated: str = ""  # only the OS field and lines such as "Session: x11", where case does not matter
    versions: str = ""  # every line that names a Windows or macOS version


def environment_of(title: str, body: str, title_only: bool) -> Environment:
    if title_only:
        return Environment(strip_asides(title))
    # The form asks for the system and its version in two fields; "Windows" and "11" belong together.
    system = field_value(body, "operating system", "os", "environment")
    stated = [f"{system} {field_value(body, 'operating system version')}".strip()]
    prose, versions = [title], []
    for line in body.splitlines():
        if re.search(r"wayland/|\.rs\b|crates/", line):
            continue
        if re.search(r"(?i)\b(gnome web|epiphany)\b", line):
            continue
        if ENVIRONMENT_LINE.match(line.strip().lstrip("-* ")):
            stated.append(line)
        elif LINUX_LINE.search(line):
            prose.append(line)
        if WINDOWS_VERSION.search(line) or MACOS_VERSION.search(line):
            versions.append(line)
    stated_text = strip_asides("\n".join(stated))
    version_text = strip_asides("\n".join(versions))
    text = strip_asides("\n".join(prose)) + "\n" + stated_text
    # A line like "I use Windows 11" may be an aside, so it only names the platform when nothing else does.
    if not platforms_from(text):
        text += "\n" + version_text
    return Environment(text, stated_text, version_text)


def app_version(text: str) -> str | None:
    stated = field_value(text, "app version", "version")
    match = re.search(APP_VERSION, stated)
    patterns = (
        r"(?im)^[-* ]{0,4}Version\b\W{0,5}v?" + APP_VERSION,
        r"(?i)\bVersion:\W{0,5}v?" + APP_VERSION,
        r"(?i)\brusty[- ]teams\b(?: version)?\W{0,5}v?" + APP_VERSION,
        r"(?i)\bv?" + APP_VERSION + r"\s?\((?:deb|rpm|linux|windows|macos|appimage)",
        r"(?i)\b(?:tested|build)\b\W{0,5}v?" + APP_VERSION,
    )
    for pattern in patterns:
        match = match or re.search(pattern, text)
    return match.group(1) + (match.group(2) or "").lower() if match else None


def minor_version_label(version: str) -> str:
    major, minor = version.split(".")[:2]
    return f"version: {major}.{minor}"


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


def named(environment: Environment, table) -> list[str]:
    found = []
    for pattern, name in table:
        if re.search(pattern, environment.text) or re.search(pattern, environment.stated, re.IGNORECASE):
            if name not in found:
                found.append(name)
    return found


def linux_facts(environment: Environment) -> tuple[list[str], list[str], list[str]]:
    distros = named(environment, DISTRO_NAME)
    desktops = named(environment, DESKTOP_NAME)
    sessions = named(environment, WM_NAME)
    if WAYLAND_COMPOSITORS.intersection(sessions) and "wayland" not in sessions:
        sessions.append("wayland")
    return distros, desktops, sessions


def text_labels(
    title: str, environment: Environment, is_pull_request: bool, files: list[str], affected: list[str] | None = None
) -> list[str]:
    """The area, platform, distro, desktop and wm labels the text names."""
    labels: list[str] = []
    scope = title_scope(title)
    if scope in ("linux", "windows", "macos"):
        labels.append(f"platform: {scope}")
    labels.extend(areas_for(title, files if is_pull_request else []))
    labels.extend(platforms_from(environment.text))
    if is_pull_request:
        labels.extend(platforms_from_paths(files))
    distros, desktops, sessions = linux_facts(environment)
    if distros or desktops or sessions:
        labels.append("platform: linux")
    if affected is not None:
        # The author said it. "not only Linux" in a title is no reason for a label.
        labels = [label for label in labels if label_group(label) != "platform"]
        labels.extend(f"platform: {name}" for name in affected)
    if "platform: linux" in labels:
        labels.extend(f"distro: {name}" for name in distros)
        labels.extend(f"desktop: {name}" for name in desktops)
        labels.extend(f"wm: {name}" for name in sessions)
    return list(dict.fromkeys(labels))


def label_group(label: str) -> str:
    return label.split(":", 1)[0]


def edited_labels(before: list[str], after: list[str]) -> tuple[list[str], list[str]]:
    """What to add and remove when an edit changes the labels the text names.

    A group the new text no longer names keeps its labels: a shorter text is not a correction."""
    named_groups = {label_group(label) for label in after}
    if "platform" in named_groups and "platform: linux" not in after:
        named_groups |= LINUX_DETAIL_GROUPS
    add = [label for label in after if label not in before]
    remove = [label for label in before if label not in after and label_group(label) in named_groups]
    return add, remove


def found_in_code(body: str) -> bool:
    """True when the issue points at the source: the reporter's desktop or session does not matter then."""
    return bool(SOURCE_REFERENCE.search(re.sub(r"(?ms)^```.*?(?:^```|\Z)", "", body)))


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
    maintainer: bool = False,
    previous: tuple[str, str] | None = None,
) -> Decision:
    """`known` is every label in the repository. `previous` is the title and body before
    an edit. `asked` is true when this script's needs-info comment is already on the issue. `maintainer` is true when the author owns
    the repository or works on it: their issues describe a found problem, not a report
    that needs the reporter's setup, so they get no needs-info request."""
    files = files or []
    environment = environment_of(title, body or "", title_only=is_pull_request)
    decision = Decision()

    # A pull request gets no kind label: its title type (fix, feat, docs) already says it.
    if not is_pull_request and opened and not current_type:
        decision.issue_type = issue_kind(title)
        if decision.issue_type:
            decision.remove.extend(label for label in ("bug", "enhancement") if label in labels)

    def affected(text: str) -> list[str] | None:
        return os_version.affected_platforms(text) if is_pull_request else None

    add = text_labels(title, environment, is_pull_request, files, affected(body))
    distros, desktops, sessions = linux_facts(environment)

    version = None if is_pull_request else app_version(title + "\n" + (body or ""))

    # When neither the type nor the title says, the "bug" label from the bug report form does.
    issue_type = current_type or issue_kind(title)
    is_bug = not is_pull_request and (issue_type == "Bug" or (not issue_type and "bug" in labels))
    # An edit never starts a new request: the issue may have been triaged without one.
    if is_bug and not maintainer and not found_in_code(body or "") and (opened or asked):
        missing = []
        if not version:
            missing.append("app")
        if "platform: linux" in add:
            if not ROLLING_DISTROS.intersection(distros) and not DISTRO_VERSION.search(environment.text) and not os_version.names_distribution_version(environment.text):
                missing.append("distro")
            if not desktops and not WINDOW_MANAGERS.intersection(sessions):
                missing.append("desktop")
            if not sessions:
                missing.append("wm")
        elif "platform: windows" in add:
            if not WINDOWS_VERSION.search(environment.text + "\n" + environment.versions):
                missing.append("os")
        elif "platform: macos" in add:
            if not MACOS_VERSION.search(environment.text + "\n" + environment.versions):
                missing.append("os")
        else:
            missing.append("os")
        decision.missing = missing

    if not opened:
        before = add
        if previous:
            old_title, old_body = previous
            old_environment = environment_of(old_title, old_body, is_pull_request)
            before = text_labels(old_title, old_environment, is_pull_request, files, affected(old_body))
        add, outdated = edited_labels(before, add)
        if previous and affected(body) not in (None, affected(previous[1])):
            # The author changed the line, so the platform labels are exactly what it says now.
            named = {f"platform: {name}" for name in affected(body) or []}
            add = [label for label in add if label_group(label) != "platform"] + sorted(named)
            outdated += [label for label in labels if label_group(label) == "platform" and label not in named]
            if "platform: linux" not in named:
                outdated += [label for label in labels if label_group(label) in LINUX_DETAIL_GROUPS]
        decision.remove.extend(label for label in dict.fromkeys(outdated) if label in labels)
    elif decision.missing:
        add.append(LABEL_NEEDS_INFO)
    if asked and not decision.missing and LABEL_NEEDS_INFO in labels:
        decision.remove.append(LABEL_NEEDS_INFO)

    if version:
        version_label = minor_version_label(version)
        add.append(version_label)
        # The old label is wrong even when the new version has no label yet.
        decision.remove.extend(label for label in labels if label.startswith("version:") and label != version_label)

    decision.add = [label for label in dict.fromkeys(add) if label in known and label not in labels]
    return decision


def merge_suggestion(
    decision: Decision,
    suggestion: "ai_triage.Suggestion | None",
    labels: list[str],
    current_type: str | None,
    known: set[str],
    needs_no_info: bool = False,
) -> Decision:
    """Adds what the model suggested where the rules above and the maintainers left a gap.

    The model never overrides a label or type that is already there, and never adds
    `status: accepted` or `priority: P0`: its values come from fixed lists in ai_triage.
    """
    if not suggestion:
        return decision
    if not decision.issue_type and not current_type and suggestion.issue_type:
        decision.issue_type = suggestion.issue_type
    current = labels + decision.add
    add: list[str] = []
    if not any(label.startswith("area: ") for label in current):
        add.extend(suggestion.areas)
    # A possible P0 gets P1 and a maintainer's look (p0_comment), never P0 itself.
    priority = "P1" if suggestion.possible_p0 else suggestion.priority
    if priority and not any(label.startswith("priority: ") for label in current):
        add.append(f"priority: {priority}")
    # A needs-info label set by a maintainer stays theirs: a bot comment would let a later edit remove it.
    # A possible security issue must not get a public request for logs or screenshots.
    own_request_possible = not needs_no_info and LABEL_NEEDS_INFO not in labels and not suggestion.possible_p0
    if (decision.issue_type or current_type) == "Bug" and suggestion.missing and own_request_possible:
        decision.missing += [key for key in suggestion.missing if key not in decision.missing]
        add.append(LABEL_NEEDS_INFO)
    decision.add += [label for label in dict.fromkeys(add) if label in known and label not in current]
    return decision


def with_suggestion(github: "GitHub", raw: dict, comments: list[dict], decision: Decision):
    """The model's suggestion, the decision to apply, and the issue's labels it was made from."""
    known = {label["name"] for label in github.paged("/labels")}
    suggestion = ai_triage.suggest(
        raw["title"],
        raw.get("body") or "",
        {label for label in known if label.startswith("area: ")},
        os.environ.get("COPILOT_GITHUB_TOKEN", ""),
    )
    if not suggestion:
        return None, decision, [label["name"] for label in raw.get("labels", [])]
    # The model takes up to minutes: decide again on what a maintainer may have set meanwhile.
    fresh = github.request("GET", f"/issues/{raw['number']}")
    labels = [label["name"] for label in fresh.get("labels", [])]
    if fresh.get("state") != "open":
        return None, decision, labels
    current_type = (fresh.get("type") or {}).get("name")
    maintainer = raw.get("author_association") in MAINTAINER_ASSOCIATIONS
    asked = any(is_request(comment) for comment in comments)

    def rules(type_for_rules: str | None) -> Decision:
        return decide(
            fresh["title"],
            fresh.get("body") or "",
            labels,
            False,
            known=known,
            current_type=type_for_rules,
            asked=asked,
            maintainer=maintainer,
        )

    decision = rules(current_type)
    if suggestion.issue_type and not current_type and not decision.issue_type and LABEL_NEEDS_INFO not in labels:
        # The rules could not tell the type, so they skipped the environment check of a bug: run them again with it.
        decision = rules(suggestion.issue_type)
    needs_no_info = maintainer or found_in_code(fresh.get("body") or "")
    return suggestion, merge_suggestion(decision, suggestion, labels, current_type, known, needs_no_info), labels


def p0_comment(repository: str, set_p1: bool) -> str:
    owner = repository.split("/", 1)[0]
    action = "It set `priority: P1`" if set_p1 else "It kept the priority already set"
    return f"@{owner} The triage model thinks this may need `priority: P0`. {action}; please check."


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

    def set_issue_type(self, node_id: str, name: str) -> bool:
        type_id = self.issue_type_id(name)
        if not type_id:
            print(f"::warning::issue type {name} is not in the repository")
            return False
        query = """
        mutation($id: ID!, $type: ID) {
          updateIssue(input: {id: $id, issueTypeId: $type}) { clientMutationId }
        }
        """
        variables = {"id": node_id, "type": type_id}
        payload = self.request("POST", "https://api.github.com/graphql", {"query": query, "variables": variables})
        # GraphQL answers 200 even when it refuses the change.
        errors = (payload or {}).get("errors")
        if errors:
            print(f"::warning::issue type {name} was not set: {errors[0].get('type', 'error')}")
        return not errors


def is_request(comment: dict) -> bool:
    return COMMENT_MARKER in (comment.get("body") or "") and comment["user"]["type"] == "Bot"


def apply(github: GitHub, number: int, node_id: str | None, comments: list[dict], decision: Decision) -> None:
    remove = decision.remove
    if decision.issue_type and not (node_id and github.set_issue_type(node_id, decision.issue_type)):
        # Without the type, these labels are all that says what the issue is.
        remove = [label for label in remove if label not in ("bug", "enhancement")]
    requests = [comment for comment in comments if is_request(comment)]
    # The comment is how a later edit knows the label is ours: write it before the label, delete it after.
    if decision.missing:
        text = decision.comment or ""
        if not requests:
            github.request("POST", f"/issues/{number}/comments", {"body": text})
        elif requests[0]["body"] != text:
            github.request("PATCH", f"/issues/comments/{requests[0]['id']}", {"body": text})
    if decision.add:
        github.request("POST", f"/issues/{number}/labels", {"labels": decision.add})
    for label in remove:
        try:
            github.request("DELETE", f"/issues/{number}/labels/{urllib.parse.quote(label)}")
        except urllib.error.HTTPError as error:
            if error.code != 404:
                raise
    if not decision.missing:
        for comment in requests:
            github.request("DELETE", f"/issues/comments/{comment['id']}")


def text_before_edit(event: dict) -> tuple[str, str] | None:
    """The title and body before the edit in an `issues` or pull request event, None when neither changed."""
    changes = event.get("changes") or {}
    if "title" not in changes and "body" not in changes:
        return None
    issue = event.get("issue") or event.get("pull_request") or {}
    return tuple(((changes[key].get("from") if key in changes else issue.get(key)) or "") for key in ("title", "body"))


def load(
    github: GitHub, number: int, is_pull_request: bool, opened: bool, previous: tuple[str, str] | None = None
) -> tuple[dict, list[dict], Decision]:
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
        maintainer=raw.get("author_association") in MAINTAINER_ASSOCIATIONS,
        previous=previous,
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
    previous = None
    if not opened and (event_path := os.environ.get("GITHUB_EVENT_PATH")):
        with open(event_path, encoding="utf-8") as handle:
            previous = text_before_edit(json.load(handle))
    raw, comments, decision = load(github, int(number), is_pull_request, opened, previous)
    if raw.get("state") != "open":
        print(f"#{number}: closed")
        return 0
    if raw["user"]["type"] == "Bot":
        print(f"#{number}: bot")
        return 0
    suggestion, labels = None, []
    if opened and not is_pull_request:
        try:
            suggestion, decision, labels = with_suggestion(github, raw, comments, decision)
        except Exception as error:  # noqa: BLE001 - the rule-based labels must still be applied
            print(f"::warning::model suggestion skipped: {type(error).__name__}")
            suggestion = None
    p0_note_failed = False
    if suggestion and suggestion.possible_p0 and "priority: P0" not in labels:
        try:
            github.request(
                "POST", f"/issues/{number}/comments", {"body": p0_comment(repository, "priority: P1" in decision.add)}
            )
        except Exception as error:  # noqa: BLE001 - the labels still go on; the failed run shows the missing note
            print(f"::error::possible-P0 note not posted: {type(error).__name__}")
            p0_note_failed = True
    apply(github, int(number), raw.get("node_id"), comments, decision)
    print_decision(int(number), decision)
    if suggestion:
        print(f"  model {suggestion.model}: {suggestion.reason}")
    return 1 if p0_note_failed else 0


if __name__ == "__main__":
    sys.exit(main())
