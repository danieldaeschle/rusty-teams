#!/usr/bin/env python3
"""Moves literal text sizes in the views to the type tokens in `app_ui_kit::theme`.

Sizes without a token stay literal.

Safe to run again. After rebasing the theming branch, drop the generated commit, run this
script, then run `cargo fmt` and commit the result:

    python3 scripts/apply-type-tokens.py
"""

import re
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
# Every crate with views names the theme in its `lib.rs`.
THEME = "crate::theme"

# Sizes tied to a fixed shape stay literal.
SKIPPED_FILES = {
    "crates/app/src/layout_guard.rs",
    "crates/ui/call/src/views/call_layouts.rs",
    "crates/ui/sidebar/src/views/rail.rs",
    "crates/ui/ui-kit/src/widgets.rs",
    "crates/ui/widgets/src/views/avatar.rs",
}

TOKENS = {
    10.5: "text_caption",
    11.0: "text_caption",
    11.5: "text_caption",
    12.0: "text_small",
    12.5: "text_small",
    13.0: "text_label",
    13.5: "text_label",
    14.0: "text_body",
    16.0: "text_heading",
    20.0: "text_title",
}

# An inline test module; `mod tests;` declarations are not one.
TEST_MODULE = re.compile(r"^#\[cfg\(test\)\]\n(?:pub(?:\([^)]*\))? )?mod \w+ \{", re.M)
# A top-level import that puts `theme` itself in scope.
THEME_IMPORT = re.compile(
    r"^use [^;]*\btheme(?:(?: as \w+)?(?:\s*[,}][^;]*)?|::\{[^}]*\bself\b[^}]*\}[^;]*);",
    re.M,
)
CALL = re.compile(r"\.text_size\(px\((\d+(?:\.\d*)?)\)\)")


def replacement(match):
    token = TOKENS.get(float(match[1]))
    return f".text_size(theme::{token}())" if token else match[0]


def convert(text):
    return CALL.sub(replacement, text)


def split_tests(text):
    """Test modules assert exact sizes, so only the code before them is converted."""
    marker = TEST_MODULE.search(text)
    return (text, "") if not marker else (text[: marker.start()], text[marker.start() :])


def with_import(text, path):
    if THEME_IMPORT.search(text):
        return text
    first_use = re.search(r"^use ", text, re.M)
    line = f"use {path};\n"
    if not first_use:
        return line + "\n" + text
    return text[: first_use.start()] + line + text[first_use.start() :]


def sources():
    roots = [ROOT / "crates" / "app" / "src", *(ROOT / "crates" / "ui").glob("*/src")]
    for root in sorted(roots):
        yield from sorted(root.rglob("*.rs"))


def main():
    changed = 0
    for file in sources():
        relative = file.relative_to(ROOT).as_posix()
        if relative in SKIPPED_FILES or file.stem.endswith("tests"):
            continue
        with open(file, encoding="utf-8", newline="") as source:
            original = source.read()
        code, tests = split_tests(original)
        converted = convert(code)
        if converted == code:
            continue
        with open(file, "w", encoding="utf-8", newline="") as target:
            target.write(with_import(converted, THEME) + tests)
        changed += 1
    print(f"converted {changed} files")


if __name__ == "__main__":
    main()
