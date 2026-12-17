"""Prints `code=true` when the changed files need the Rust test jobs, `code=false` when not.

Reads changed paths, one per line, on stdin. Only paths that cannot change a build or a test
run skip the tests; anything else, and an empty or unknown list, runs them.
"""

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
    r"|^(LICENSE|cliff\.toml|flake\.nix|flake\.lock|\.gitignore)$"
)


def needs_tests(paths: list[str]) -> bool:
    paths = [path.strip() for path in paths if path.strip()]
    return not paths or any(not NOT_CODE.search(path) for path in paths)


def main() -> int:
    code = needs_tests(sys.stdin.read().splitlines())
    print(f"code={'true' if code else 'false'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
