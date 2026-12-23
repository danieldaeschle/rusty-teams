"""Reads whether a text names an operating system together with its version, and which systems a PR affects.

The PR gate and the issue triage share it, so both accept the same systems. "Linux", "Windows x64" or
"macOS (Apple Silicon)" say too little; "Linux (Fedora 43)", "Windows 11" and "macOS 26" are enough.
"""

import re

# Spelled "arch linux": on its own that word also means the CPU architecture, see ARCH_SHORT.
ROLLING = r"(?:arch\s*linux|cachyos|manjaro|omarchy|endeavour\s*os|gentoo|void(?:\s+linux)?|garuda|artix|solus)"
VERSIONED = (
    r"(?:[kx]?ubuntu|fedora|debian|(?:linux\s+)?mint|zorin|open\s*suse|nixos|pop!?[_\s]?os|rocky|alma\s*linux|alma|rhel"
    r"|centos|elementary|nobara|bazzite|kali|alpine|steam\s*os|kde\s+neon)"
)
CPU = r"(?:x86[_-]64|x86|x64|amd64|arm64|aarch64|intel|apple\s+silicon)"
ARCH_SHORT = rf"arch(?!\W{{0,3}}(?:{CPU}|arm))"
# A number that counts something else ("16 GB", "12 tests", "64-bit") or sits inside a word is no version.
NUMBER = r"v?\d{1,6}(?:\.\d{1,6}){0,4}(?![\w.]*\w)(?!\s*-?\s*(?:bit|[gmt]b|inch|cores?|tests?|runs?|times|screens?|displays?|monitors?)\b)"
RELEASE_NAME = r"(?:unstable|sid|testing|tumbleweed|rawhide|bookworm|trixie|forky|noble|plucky|questing|resolute)"
EDITION = r"(?:os|linux|gnu/linux|lts|leap|stream|workstation|silverblue|kinoite|server|desktop|kde|plasma|edition|asahi|remix)"
VERSIONED_NAME = rf"{VERSIONED}(?:\s+{EDITION}){{0,4}}[\s(-]+(?:{NUMBER}|{RELEASE_NAME}\b)"
DISTRIBUTION = rf"\b(?:{ROLLING}\b|{VERSIONED_NAME})"
# Words that may stand between the system and its version.
BETWEEN = rf"(?:[\s,;(/–—-]*(?:{CPU}|wayland|x11)\b)*[\s,;:(/–—-]*"
# A distribution this file does not know: "Linux (Name 1.2)".
NOT_A_NAME = (
    r"(?:kernel|main|commit|build|built|at|on|with|and|not|plus|ran|only|gnome|kde|plasma|niri|sway|hyprland|cosmic"
    r"|wsl|xvfb|rust|rustc|cargo|mesa|chrome|google|nightly|release|version|branch|pr|scale|tests?|passed|after|since"
    r"|wayland|x11|xorg|nvidia|amdgpu|mutter|kwin|glibc|pipewire|rusty|teams|client|app|in|broke)"
)
UNKNOWN_NAME = rf"(?!{CPU})(?!{NOT_A_NAME}\b)[a-z][a-z!_]*(?:\s+(?!{NOT_A_NAME}\b)[a-z]+){{0,3}}\s+{NUMBER}"
WINDOWS_NAME = r"(?:microsoft\s+)?windows\s+(?:(?:7|8|8\.1|10|11)(?![\w.])(?!\s*-?\s*(?:bit|tests?|runs?)\b)|server\s+\d{4}\b)"
MACOS_NAME = rf"mac\s*os\s+(?:version\s+)?(?:(?:big\s+)?(?!{CPU})[a-z]+\s+)?{NUMBER}"

DISTRIBUTION_PATTERN = re.compile(DISTRIBUTION, re.IGNORECASE)
# A line that starts with the system: the form's two fields together, or "- OS: Linux (Name 1.2)" from the app.
STATED_LINUX_PATTERN = re.compile(rf"[\s*-]*(?:os:\s*)?linux[\s(]+{UNKNOWN_NAME}", re.IGNORECASE)
PLATFORMS = ("linux", "windows", "macos")
AFFECTS_PATTERN = re.compile(r"^[ \t]*(?:[-+][ \t]+)?affects:[ \t]*(?P<value>[^\n]{1,80})$", re.IGNORECASE | re.MULTILINE)
SYSTEM_PATTERN = re.compile(
    rf"{DISTRIBUTION}"
    rf"|linux{BETWEEN}(?:{DISTRIBUTION}|{ARCH_SHORT}\b|(?<=\(){UNKNOWN_NAME})"
    rf"|linux[^()]*\((?:(?!\bnot\b)[^()])*?{DISTRIBUTION}"
    rf"|{WINDOWS_NAME}"
    rf"|windows{BETWEEN}(?:{WINDOWS_NAME}|(?:10|11)\b(?!\s*(?:tests?|runs?)\b)|build\s+\d{{5}})"
    rf"|windows[^()]*\((?:(?!\bnot\b)[^()])*?\b{WINDOWS_NAME}"
    rf"|{MACOS_NAME}"
    rf"|mac\s*os{BETWEEN}(?:{MACOS_NAME}|(?=v?\d\d){NUMBER})"
    rf"|mac\s*os[^()]*\((?:(?!\bnot\b)[^()])*?\b{MACOS_NAME}",
    re.IGNORECASE,
)
SYSTEM_NAME_PATTERN = re.compile(rf"(?:linux|windows|mac\s*os|{ROLLING}|{VERSIONED})\b", re.IGNORECASE)


def starts_with_system(line: str) -> bool:
    """`line` begins with the name of a system, with or without a version."""
    return bool(SYSTEM_NAME_PATTERN.match(line))


def starts_with_versioned_system(line: str) -> bool:
    """`line` begins with a system and says which version. Only this line counts, never the next one."""
    return bool(SYSTEM_PATTERN.match(line.split("\n", 1)[0]))


def names_distribution_version(text: str) -> bool:
    return any(DISTRIBUTION_PATTERN.search(line) or STATED_LINUX_PATTERN.match(line) for line in text.splitlines())


def affected_platforms(text: str) -> list[str] | None:
    """The systems the `Affects:` line of a PR names, all three for "all" and none for "none".

    None when there is no such line or it says anything else, such as "not Linux"."""
    for line in AFFECTS_PATTERN.finditer(re.sub(r"<!--.*?-->|[*`]", "", text or "", flags=re.DOTALL)):
        value = re.sub(r"\s+", " ", line["value"].strip().rstrip(".").lower())
        value = value.removesuffix(" only")
        if value in ("all", "all platforms"):
            return list(PLATFORMS)
        if value == "none":
            return []
        names = [name.strip().replace("mac os", "macos") for name in re.split(r",? and |[,/&+]", value)]
        if all(name in PLATFORMS for name in names):
            return [platform for platform in PLATFORMS if platform in names]
    return None
