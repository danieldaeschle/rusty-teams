#!/usr/bin/env bash
# Publish the release exe to %LOCALAPPDATA%\Programs\ms-teams-linux\update\. The running app swaps itself.
# Usage: scripts/deploy-windows.sh [exe, default crates/app/target/x86_64-pc-windows-msvc/release/teams.exe]
set -euo pipefail
repoRoot="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
targetDirectory="${CARGO_TARGET_DIR:-$repoRoot/crates/app/target}"
sourceExe="$(realpath "${1:-$targetDirectory/x86_64-pc-windows-msvc/release/teams.exe}")"
installRoot="${TEAMS_INSTALL_DIR:-}"
if [ -z "$installRoot" ]; then
  localAppData="$(PATH="$PATH:/mnt/c/Windows/System32" cmd.exe /c 'echo %LOCALAPPDATA%' 2>/dev/null | tr -d '\r')"
  installRoot="$(wslpath "$localAppData")/Programs/ms-teams-linux"
fi
updateDirectory="$installRoot/update"
mkdir -p "$updateDirectory"
cp "$sourceExe" "$updateDirectory/teams.exe.partial"
version="$(grep -aoE 'teams-build:[0-9a-f]+-[0-9]{8}T[0-9]{6}Z' "$updateDirectory/teams.exe.partial" | head -n1 | cut -d: -f2)"
[ -n "$version" ] || { rm -f "$updateDirectory/teams.exe.partial"; echo "no build version found in $sourceExe" >&2; exit 1; }
if [ $# -eq 0 ]; then
  builtCommit="$(git -C "$repoRoot" rev-parse --verify --quiet "${version%%-*}^{commit}" || true)"
  if [ "$builtCommit" != "$(git -C "$repoRoot" rev-parse HEAD)" ]; then
    rm -f "$updateDirectory/teams.exe.partial"
    echo "$sourceExe is stamped $version, not HEAD $(git -C "$repoRoot" rev-parse --short HEAD): rebuild before deploying" >&2
    exit 1
  fi
fi
mv -f "$updateDirectory/teams.exe.partial" "$updateDirectory/teams.exe"
sourcePdb="${sourceExe%.exe}.pdb"
if [ -f "$sourcePdb" ]; then
  cp "$sourcePdb" "$updateDirectory/teams.pdb.partial"
  mv -f "$updateDirectory/teams.pdb.partial" "$updateDirectory/teams.pdb"
  symbolsRoot="${TEAMS_SYMBOLS_DIR:-$HOME/.cache/teams-symbols}"
  mkdir -p "$symbolsRoot/$version"
  cp "$sourcePdb" "$symbolsRoot/$version/teams.pdb"
  find -H "$symbolsRoot" -mindepth 1 -maxdepth 1 -type d ! -name '.*' -printf '%T@\t%p\0' \
    | LC_ALL=C sort -z -rn | tail -z -n +11 | cut -z -f2- | xargs -0r rm -rf --
fi
printf '%s\n' "$version" > "$updateDirectory/version.txt.partial"
mv -f "$updateDirectory/version.txt.partial" "$updateDirectory/version.txt"
echo "deployed $version to $updateDirectory"
