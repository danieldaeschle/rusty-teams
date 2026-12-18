#!/usr/bin/env bash
# Install a local, checksum-verified fixture through site/install.sh. GIO
# resolves TryExec and parses Exec just as it would for the menu entry.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/home" XDG_DATA_HOME="$tmp/data" RELEASE="$tmp/release" RESULT="$tmp/result"
mkdir -p "$tmp/bin" "$RELEASE"
asset=rusty-teams-test-linux-amd64.tar.gz
cat >"$RELEASE/teams" <<'STUB'
#!/bin/sh
printf '%s\n' "$0" >"$RESULT"
STUB
tar czf "$RELEASE/$asset" -C "$RELEASE" teams
(cd "$RELEASE" && sha256sum "$asset" >SHA256SUMS)
cat >"$tmp/bin/curl" <<'CURL'
#!/bin/sh
set -eu
while [ "$#" -gt 1 ]; do
  if [ "$1" = -o ]; then output=$2; shift; fi
  shift
done
case "$1" in
  */releases/latest)
    printf '{"assets":[{"browser_download_url":"https://fixture.invalid/v1/%s"},{"browser_download_url":"https://fixture.invalid/v1/SHA256SUMS"}]}\n' rusty-teams-test-linux-amd64.tar.gz ;;
  https://fixture.invalid/v1/*) cp "$RELEASE/${1##*/}" "$output" ;;
  *) exit 1 ;;
esac
CURL
chmod +x "$tmp/bin/curl"
export PATH="$tmp/bin:$PATH"
# The punctuation is literal filename data.
# shellcheck disable=SC2016
for dirname in 'ordinary folder' 'A "quote" $price `tick` \test'; do
  prefix="$tmp/$dirname"
  sh "$here/../../site/install.sh" --prefix "$prefix" | grep -Fx 'Checksum OK'
  rm -f "$RESULT"
  gio launch "$XDG_DATA_HOME/applications/rusty-teams.desktop"
  for ((i=0; i<100; i++)); do
    [[ -s "$RESULT" ]] && break
    sleep 0.05
  done
  [[ -f "$RESULT" && $(cat "$RESULT") = "$prefix/teams" ]] || { echo "wrong launch: $prefix" >&2; exit 1; }
done
echo "installed desktop launcher ok"
