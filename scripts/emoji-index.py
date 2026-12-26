#!/usr/bin/env python3
"""Build the English and German emoji indexes from emojibase-data (MIT).

Usage: scripts/emoji-index.py [emojibase-data version, default 17.0.0]
Line: emoji <TAB> English gemoji codes (space) <TAB> localized aliases (|), sorted by emojibase order.
"""
import json
import pathlib
import subprocess
import sys
import tarfile
import tempfile

version = sys.argv[1] if len(sys.argv) > 1 else "17.0.0"
repo_root = pathlib.Path(__file__).resolve().parent.parent
output_dir = repo_root / "crates/app/assets/emoji"

with tempfile.TemporaryDirectory() as work_directory:
    subprocess.run(
        ["npm", "pack", f"emojibase-data@{version}", "--silent"],
        cwd=work_directory, check=True, stdout=subprocess.DEVNULL,
    )
    archive = next(pathlib.Path(work_directory).glob("emojibase-data-*.tgz"))
    with tarfile.open(archive) as tar:
        tar.extractall(work_directory, filter="data")
    package = pathlib.Path(work_directory) / "package"
    load = lambda relative: json.loads((package / relative).read_text(encoding="utf-8"))
    english = load("en/compact.json")
    german = {entry["hexcode"]: entry for entry in load("de/compact.json")}
    english_codes = load("en/shortcodes/github.json")
    english_cldr = load("en/shortcodes/cldr.json")
    german_codes = load("de/shortcodes/cldr.json")

as_list = lambda value: value if isinstance(value, list) else [value]


def aliases_for(entry, cldr_codes):
    aliases = []
    candidates = [entry.get("label", "")]
    candidates += [code.replace("_", " ") for code in as_list(cldr_codes)]
    candidates += entry.get("tags", [])
    for alias in candidates:
        alias = alias.lower().strip()
        if alias and alias not in aliases and "|" not in alias and "\t" not in alias:
            aliases.append(alias)
    return "|".join(aliases)


lines = {"emoji.tsv": [], "emoji-en.tsv": []}
for entry in sorted(english, key=lambda entry: entry.get("order", 1 << 30)):
    hexcode = entry["hexcode"]
    codes = as_list(english_codes.get(hexcode, []))
    if not codes:
        continue
    emoji = entry["unicode"]
    if emoji.endswith("\ufe0f") and len(emoji) == 2 and ord(emoji[0]) >= 0x1F300:
        emoji = emoji[0]
    prefix = f"{emoji}\t{' '.join(codes)}\t"
    lines["emoji.tsv"].append(prefix + aliases_for(german.get(hexcode, {}), german_codes.get(hexcode, [])))
    lines["emoji-en.tsv"].append(prefix + aliases_for(entry, english_cldr.get(hexcode, [])))

output_dir.mkdir(parents=True, exist_ok=True)
for name, rows in lines.items():
    output_path = output_dir / name
    output_path.write_text("\n".join(rows) + "\n", encoding="utf-8")
    print(f"{len(rows)} emoji -> {output_path.relative_to(repo_root)}")
