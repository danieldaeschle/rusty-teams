#!/usr/bin/env bash
# Install a local, checksum-verified fixture through site/install.sh. GIO
# resolves TryExec and parses Exec just as it would for the menu entry.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/home" XDG_DATA_HOME="$tmp/data" RELEASE="$tmp/release" RESULT="$tmp/result"
mkdir -p "$tmp/bin" "$RELEASE"
cat >"$RELEASE/teams" <<'STUB'
#!/bin/sh
printf '%s\n' "$0" >"$RESULT"
STUB
for arch in amd64 arm64; do
  tar czf "$RELEASE/rusty-teams-0.12.0-linux-$arch.tar.gz" -C "$RELEASE" teams
done
(cd "$RELEASE" && sha256sum ./*.tar.gz | sed 's| \./| |' >SHA256SUMS)
cat >"$tmp/bin/curl" <<'CURL'
#!/bin/sh
set -eu
while [ "$#" -gt 1 ]; do
  if [ "$1" = -o ]; then output=$2; shift; fi
  shift
done
case "$1" in
  */releases/latest)
    printf '"browser_download_url": "https://fixture.invalid/v0.12.0/%s"\n' \
      rusty-teams-0.12.0-linux-amd64.tar.gz rusty-teams-0.12.0-linux-arm64.tar.gz SHA256SUMS ;;
  https://fixture.invalid/v0.12.0/*) cp "$RELEASE/${1##*/}" "$output" ;;
  *) exit 1 ;;
esac
CURL
cat >"$tmp/bin/uname" <<'UNAME'
#!/bin/sh
if [ "${1:-}" = -m ]; then echo "$MACHINE"; else echo Linux; fi
UNAME
chmod +x "$tmp/bin/curl" "$tmp/bin/uname"
export PATH="$tmp/bin:$PATH"
# The script takes the list of a release from before signing only when it knows it.
know_the_list() {
  known="v0.12.0 $(sha256sum "$RELEASE/SHA256SUMS" | cut -d' ' -f1)"
  sed "s|^UNSIGNED_RELEASES=\"|&\n$known|" "$here/../../site/install.sh" >"$tmp/install.sh"
}
know_the_list
# The punctuation is literal filename data.
# shellcheck disable=SC2016
for dirname in 'ordinary folder' 'A "quote" $price `tick` \test'; do
  prefix="$tmp/$dirname"
  MACHINE=x86_64 sh "$tmp/install.sh" --prefix "$prefix" | grep -Fx 'Checksum OK'
  rm -f "$RESULT"
  gio launch "$XDG_DATA_HOME/applications/rusty-teams.desktop"
  for ((i=0; i<100; i++)); do
    [[ -s "$RESULT" ]] && break
    sleep 0.05
  done
  [[ -f "$RESULT" && $(cat "$RESULT") = "$prefix/teams" ]] || { echo "wrong launch: $prefix" >&2; exit 1; }
done
echo "installed desktop launcher ok"

# Each processor gets its own file.
while read -r machine arch; do
  MACHINE=$machine sh "$tmp/install.sh" --prefix "$tmp/$machine" |
    grep -Fx "Downloading rusty-teams-0.12.0-linux-$arch.tar.gz"
done <<'MACHINES'
x86_64 amd64
aarch64 arm64
arm64 arm64
MACHINES
if MACHINE=riscv64 sh "$tmp/install.sh" --prefix "$tmp/riscv64" 2>/dev/null; then
  echo "installed on an unsupported processor" >&2
  exit 1
fi
echo "file for each processor ok"

printf '#!/bin/sh\necho 32\n' >"$tmp/bin/getconf"
chmod +x "$tmp/bin/getconf"
if MACHINE=aarch64 sh "$tmp/install.sh" --prefix "$tmp/32-bit" 2>/dev/null; then
  echo "installed on a 32-bit system" >&2
  exit 1
fi
rm "$tmp/bin/getconf"
echo "32-bit system refused ok"

# The fixture has no packages, so the plain binary goes to the data folder and sudo is not used.
printf '#!/bin/sh\necho "sudo was used" >&2\nexit 1\n' >"$tmp/bin/sudo"
chmod +x "$tmp/bin/sudo"
MACHINE=aarch64 sh "$tmp/install.sh" 2>"$tmp/errors" | grep -Fx "Downloading rusty-teams-0.12.0-linux-arm64.tar.gz"
[[ ! -s "$tmp/errors" && -x "$XDG_DATA_HOME/rusty-teams/teams" ]] || { cat "$tmp/errors" >&2; exit 1; }
echo "plain binary without a package ok"

# The publish of the plain binary must survive interruptions: the install stages
# inside the install folder under a unique name and publishes with a same-filesystem
# rename. The stubs below emulate the interruptions: the mv stub emulates an
# interrupted cross-filesystem copy (unlink the destination, copy only the first
# bytes, fail) and delegates same-filesystem moves to the real mv; the cp stub
# emulates an interrupted staging copy into the install folder. Both delegate
# everything else to the real tool, whose path they get through REAL_MV/REAL_CP.
cross="$tmp/cross"
mkdir -p "$cross/prefix" "$tmp/mv-stub" "$tmp/cp-stub"
cat >"$tmp/mv-stub/mv" <<'MV'
#!/bin/sh
# Real mv, except that a cross-filesystem move emulates an interrupted copy:
# the destination is unlinked first and only the first bytes are copied.
src=""
dst=""
for arg in "$@"; do
  case "$arg" in
    -*) ;;
    *) if [ -z "$src" ]; then src=$arg; else dst=$arg; fi ;;
  esac
done
if [ "$(stat -c %d "$(dirname "$src")")" = "$(stat -c %d "$(dirname "$dst")")" ]; then
  exec "$REAL_MV" "$@"
fi
rm -f "$dst"
head -c 16 "$src" >"$dst"
echo "mv: emulated interrupted cross-filesystem copy" >&2
exit 1
MV
cat >"$tmp/cp-stub/cp" <<'CP'
#!/bin/sh
# Real cp, except that a copy into the install folder emulates an interrupted
# staging copy: only the first bytes are written, then cp fails.
src=""
dst=""
for arg in "$@"; do
  case "$arg" in
    -*) ;;
    *) if [ -z "$src" ]; then src=$arg; else dst=$arg; fi ;;
  esac
done
case "$dst" in
  "$CROSS_PREFIX"/*)
    head -c 16 "$src" >"$dst"
    echo "cp: emulated interrupted staging copy" >&2
    exit 1
    ;;
  *) exec "$REAL_CP" "$@" ;;
esac
CP
chmod +x "$tmp/mv-stub/mv" "$tmp/cp-stub/cp"

# A first, same-filesystem install gives us a working binary to protect.
MACHINE=x86_64 sh "$tmp/install.sh" --prefix "$cross/prefix" | grep -Fx 'Checksum OK'
cp "$cross/prefix/teams" "$cross/teams-v1"

# A new release: a different binary plus a LICENSE notice.
cat >"$RELEASE/teams" <<'STUB'
#!/bin/sh
printf '%s\n' "v2 $0" >"$RESULT"
STUB
echo "license v2" >"$RELEASE/LICENSE"
tar czf "$RELEASE/rusty-teams-0.12.0-linux-amd64.tar.gz" -C "$RELEASE" teams LICENSE
(cd "$RELEASE" && sha256sum ./*.tar.gz | sed 's| \./| |' >SHA256SUMS)
know_the_list

# Cross-filesystem publish: a TMPDIR on another filesystem (a tmpfs /tmp, or a
# --prefix on another disk) puts $work and the install folder on different
# filesystems, where mv cannot rename and falls back to unlink+copy: the published
# binary disappears during the copy and an interrupted install leaves it truncated.
# Only this phase needs the second filesystem.
shm=""
if [ -d /dev/shm ] && [ "$(stat -c %d /dev/shm)" != "$(stat -c %d "$tmp")" ]; then
  shm=$(mktemp -d /dev/shm/rusty-teams-install-test.XXXXXX)
  trap 'rm -rf "$tmp" "$shm"' EXIT
  # Re-install with $work on the tmpfs and the interrupted-copy mv stub in PATH:
  # the publish must go through a same-filesystem rename and succeed.
  if ! REAL_MV="$(command -v mv)" TMPDIR="$shm" PATH="$tmp/mv-stub:$PATH" MACHINE=x86_64 \
    sh "$tmp/install.sh" --prefix "$cross/prefix" >"$cross/out" 2>"$cross/err"; then
    echo "cross-filesystem re-install failed:" >&2
    cat "$cross/err" >&2
    exit 1
  fi
  # The published binary must be the new one, complete and executable, the notice
  # must be installed with its mode, and no staging file may remain.
  cmp -s "$cross/prefix/teams" "$RELEASE/teams" || { echo "published binary is not the new complete one" >&2; exit 1; }
  ! cmp -s "$cross/prefix/teams" "$cross/teams-v1" || { echo "binary was not replaced" >&2; exit 1; }
  [ "$(stat -c %a "$cross/prefix/teams")" = 755 ] || { echo "published binary is not executable" >&2; exit 1; }
  [ "$(cat "$cross/prefix/teams-LICENSE")" = "license v2" ] || { echo "LICENSE notice not installed" >&2; exit 1; }
  [ "$(stat -c %a "$cross/prefix/teams-LICENSE")" = "$(stat -c %a "$RELEASE/LICENSE")" ] || { echo "LICENSE notice mode changed" >&2; exit 1; }
  for leftover in "$cross/prefix"/.teams.* "$cross/prefix"/.teams-LICENSE.*; do
    [ ! -e "$leftover" ] || { echo "staging file left behind: $leftover" >&2; exit 1; }
  done
  rm -f "$RESULT"
  "$cross/prefix/teams"
  [ "$(cat "$RESULT")" = "v2 $cross/prefix/teams" ] || { echo "published binary does not run" >&2; exit 1; }
  echo "cross-filesystem install publishes by rename ok"
else
  echo "no separate filesystem for TMPDIR; cross-filesystem publish not tested"
fi

# An interrupted staging copy must fail the install without touching the published
# binary, and the EXIT trap must remove the staging file. This phase runs on any
# filesystem: the cp stub intercepts by destination path, not by device.
cp "$cross/prefix/teams" "$cross/teams-before"
rm -f "$RESULT"
"$cross/prefix/teams"
before_run=$(cat "$RESULT")
if REAL_CP="$(command -v cp)" CROSS_PREFIX="$cross/prefix" PATH="$tmp/cp-stub:$PATH" MACHINE=x86_64 \
  sh "$tmp/install.sh" --prefix "$cross/prefix" >"$cross/out2" 2>"$cross/err2"; then
  echo "install succeeded despite the interrupted staging copy" >&2
  exit 1
fi
grep -q "emulated interrupted staging copy" "$cross/err2" || { echo "install failed for an unexpected reason:" >&2; cat "$cross/err2" >&2; exit 1; }
cmp -s "$cross/prefix/teams" "$cross/teams-before" || { echo "interrupted install touched the published binary" >&2; exit 1; }
for leftover in "$cross/prefix"/.teams.* "$cross/prefix"/.teams-LICENSE.*; do
  [ ! -e "$leftover" ] || { echo "staging file left behind after the failure: $leftover" >&2; exit 1; }
done
rm -f "$RESULT"
"$cross/prefix/teams"
[ "$(cat "$RESULT")" = "$before_run" ] || { echo "published binary does not run after the failed install" >&2; exit 1; }
echo "interrupted staging copy keeps the published binary ok"

# Staging files from other runs must never be removed or overwritten: names are
# unique per run. The sentinels use both the old fixed name and the current
# unique-name format, so reintroducing a shared or glob-cleaned name fails here.
echo "foreign staging" >"$cross/prefix/.teams.new"
echo "foreign staging" >"$cross/prefix/.teams.XyZ123"
MACHINE=x86_64 sh "$tmp/install.sh" --prefix "$cross/prefix" | grep -Fx 'Checksum OK'
[ "$(cat "$cross/prefix/.teams.new")" = "foreign staging" ] || { echo "foreign staging file was touched" >&2; exit 1; }
[ "$(cat "$cross/prefix/.teams.XyZ123")" = "foreign staging" ] || { echo "foreign unique-name staging file was touched" >&2; exit 1; }
rm -f "$cross/prefix/.teams.new" "$cross/prefix/.teams.XyZ123"
echo "foreign staging files untouched ok"
