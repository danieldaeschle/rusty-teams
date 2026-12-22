"""Prints `code=true` when the changed files need the Rust test jobs, `code=false` when not,
and `macos=true` when they also need the macOS check.

Reads changed paths, one per line, on stdin. Only paths that cannot change a build or a test
run skip the tests; anything else, and an empty or unknown list, runs them.

GitHub's hosted macOS runners are often out of capacity, so a pull request runs the macOS check
only when a changed file looks like macOS code: its path names the platform, it is a build or
dependency file, it is vendored, or its text (read below `--root`, the pull request's checkout)
mentions macOS. A file that cannot be read there, such as a deleted one, counts as macOS code.
`--all-platforms` (manual runs) checks macOS whenever the tests run. Pushes to main do so too,
through main_changed.py, which catches what this guess misses right after the merge.
"""

import argparse
import os
import re
import sys

# The root README.md stays out: a vendored gpui test includes it. scripts/ and tools/ stay
# out too: the Windows job applies scripts/gpui-windows-patches and builds tools/onnxruntime-dll.
# This script stays out as well, so a change that widens this list runs the tests once.
NOT_CODE = re.compile(
    r"^(docs|site|Casks|packaging)/"
    r"|^\.github/ISSUE_TEMPLATE/"
    r"|^\.github/scripts/(?!code_changed\.py$)"
    r"|^\.github/workflows/(?!test\.yml$)[^/]+$"
    r"|^\.github/(pull_request_template\.md|FUNDING\.yml|dependabot\.yml|app-demo\.png)$"
    r"|^(AGENTS|CLAUDE|CONTRIBUTING|GUARDRAILS|ROADMAP|SECURITY)\.md$"
    r"|^(LICENSE|THIRD_PARTY_LICENSES|cliff\.toml|flake\.nix|flake\.lock|\.gitignore)$"
)


MACOS_PATH = re.compile(
    r"(?i)(^|[/_.-])(macos|mac|darwin|apple|objc|cocoa)([/_.-]|$)"
    r"|^vendor/"
    r"|(^|/)(Cargo\.toml|Cargo\.lock|build\.rs|rust-toolchain(\.toml)?)$"
    r"|^\.cargo/"
    r"|^\.github/workflows/test\.yml$"
    r"|^\.github/scripts/code_changed\.py$"
)
# The last part catches code for "neither Windows nor Linux", which only macOS compiles.
MACOS_TEXT = re.compile(
    r'(?i)macos|darwin|target_vendor\s*=\s*"apple"'
    r'|not\(\s*any\([^)]*target_os\s*=\s*"linux"'
)


def needs_tests(paths: list[str]) -> bool:
    paths = [path.strip() for path in paths if path.strip()]
    return not paths or any(not NOT_CODE.search(path) for path in paths)


def needs_macos(paths: list[str], read) -> bool:
    """`read(path)` returns the file's text, or None when it is not there."""
    paths = [path.strip() for path in paths if path.strip()]
    if not paths:
        return True
    for path in paths:
        if NOT_CODE.search(path):
            continue
        if MACOS_PATH.search(path):
            return True
        text = read(path)
        if text is None or MACOS_TEXT.search(text):
            return True
    return False


def reader(root: str):
    def read(path: str) -> str | None:
        try:
            with open(os.path.join(root, path), encoding="utf-8", errors="replace") as file:
                return file.read()
        except OSError:
            return None

    return read


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", default=".")
    parser.add_argument("--all-platforms", action="store_true")
    args = parser.parse_args()
    paths = sys.stdin.read().splitlines()
    code = needs_tests(paths)
    macos = code and (args.all_platforms or needs_macos(paths, reader(args.root)))
    print(f"code={'true' if code else 'false'}")
    print(f"macos={'true' if macos else 'false'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
