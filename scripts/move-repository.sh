#!/usr/bin/env bash
# Writes the new address of the GitHub repository into the code, the workflows and the docs.
#
#   scripts/move-repository.sh <new owner>/<name>
#
# Run it right after the transfer, see docs/decisions/0125-the-repository-can-move.md. Decision
# records and the changelog keep the old address: GitHub forwards it. The app id
# io.github.danieldaeschle.RustyTeams stays, or Flatpak users would lose their data.
set -euo pipefail

new="${1:-}"
[[ "$new" =~ ^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$ ]] || {
  echo "usage: scripts/move-repository.sh <new owner>/<name>" >&2
  exit 1
}
cd "$(dirname "$0")/.."
old="$(sed -n -E 's/^pub const REPOSITORY: &str = "(.*)";$/\1/p' crates/ui/base/src/repository.rs)"
[[ -n "$old" ]] || { echo "No address in crates/ui/base/src/repository.rs." >&2; exit 1; }

git grep -lzI -e "$old" -e "${old/\//%2F}" -- . ':!docs/decisions' ':!docs/research' ':!CHANGELOG.md' ':!vendor' |
  xargs -0 sed -i -e "s|${old//./\\.}|$new|g" -e "s|${old/\//%2F}|${new/\//%2F}|g"
sed -i -E "s|^owner = \".*\"$|owner = \"${new%/*}\"|; s|^repo = \".*\"$|repo = \"${new#*/}\"|" cliff.toml
git --no-pager diff --stat
