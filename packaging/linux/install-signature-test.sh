#!/usr/bin/env bash
# site/install.sh takes a release only when a release key signed its SHA256SUMS.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/home" XDG_DATA_HOME="$tmp/data" RELEASE="$tmp/release"
mkdir -p "$tmp/bin" "$RELEASE"
printf '#!/bin/sh\n' >"$RELEASE/teams"
tar czf "$RELEASE/rusty-teams-0.13.0-linux-amd64.tar.gz" -C "$RELEASE" teams
(cd "$RELEASE" && sha256sum rusty-teams-0.13.0-linux-amd64.tar.gz >SHA256SUMS)
cat >"$tmp/bin/curl" <<'CURL'
#!/bin/sh
set -eu
while [ "$#" -gt 1 ]; do
  if [ "$1" = -o ]; then output=$2; shift; fi
  shift
done
case "$1" in
  */releases/latest)
    printf '"browser_download_url": "https://fixture.invalid/%s/%s"\n' \
      "$TAG" "${FILE:-rusty-teams-0.13.0-linux-amd64.tar.gz}" "$TAG" SHA256SUMS ;;
  https://fixture.invalid/*) cp "$RELEASE/${1##*/}" "$output" 2>/dev/null ;;
  *) exit 1 ;;
esac
CURL
cat >"$tmp/bin/uname" <<'UNAME'
#!/bin/sh
if [ "${1:-}" = -m ]; then echo x86_64; else echo Linux; fi
UNAME
chmod +x "$tmp/bin/curl" "$tmp/bin/uname"
export PATH="$tmp/bin:$PATH"

new_key() { openssl genpkey -algorithm ed25519 -out "$1"; }
sign_with() {
  openssl pkeyutl -sign -inkey "$1" -rawin -in "$RELEASE/SHA256SUMS" | base64 -w0 >"$RELEASE/SHA256SUMS.sig"
}
new_key "$tmp/release.pem"
new_key "$tmp/other.pem"
public=$(openssl pkey -in "$tmp/release.pem" -pubout -outform DER | tail -c 32 | base64)
sed "s|^PUBLIC_KEYS=.*|PUBLIC_KEYS=\"$public\"|" "$here/../../site/install.sh" >"$tmp/install.sh"

refused() {
  rm -rf "$tmp/prefix"
  if TAG="${TAG:-v0.13.0}" sh "$tmp/install.sh" --prefix "$tmp/prefix" >"$tmp/out" 2>"$tmp/errors"; then
    echo "installed $1" >&2
    exit 1
  fi
  grep -q "$2" "$tmp/errors" || { cat "$tmp/errors" >&2; exit 1; }
  [[ ! -e "$tmp/prefix/teams" ]]
}
refused "without a signature" "has no signature"
sign_with "$tmp/other.pem"
refused "with the signature of another key" "not signed by the release key"
sign_with "$tmp/release.pem"
TAG=v0.13.0 sh "$tmp/install.sh" --prefix "$tmp/prefix" | grep -Fx "Signature OK"
[[ -x "$tmp/prefix/teams" ]]
echo "changed" >>"$RELEASE/SHA256SUMS"
refused "with a changed list" "not signed by the release key"
rm "$RELEASE/SHA256SUMS.sig"
(cd "$RELEASE" && sha256sum rusty-teams-0.13.0-linux-amd64.tar.gz >SHA256SUMS)
TAG=v0.13.0-nightly.202612300900 refused "a new nightly without a signature" "is not from the release"
for name in 0.12.0 0.12.9 0.13.0-nightly.202612300900; do
  rm -f "$RELEASE"/*.tar.gz
  tar czf "$RELEASE/rusty-teams-$name-linux-amd64.tar.gz" -C "$RELEASE" teams
  (cd "$RELEASE" && sha256sum ./*.tar.gz | sed 's|\./||' >SHA256SUMS)
  FILE="rusty-teams-$name-linux-amd64.tar.gz" TAG="v$name" refused "$name without a signature" "has no signature"
done
known="v0.13.0-nightly.202612300900 $(sha256sum "$RELEASE/SHA256SUMS" | cut -d' ' -f1)"
sed "s|^UNSIGNED_RELEASES=\"|&\n$known|" "$tmp/install.sh" >"$tmp/known.sh"
FILE="rusty-teams-$name-linux-amd64.tar.gz" TAG="v$name" sh "$tmp/known.sh" --prefix "$tmp/old" | grep -F "its list is the known one"

# Without openssl 3 nothing is installed, unless asked for.
printf '#!/bin/sh\nexit 1\n' >"$tmp/bin/openssl"
chmod +x "$tmp/bin/openssl"
FILE="rusty-teams-$name-linux-amd64.tar.gz" TAG="v$name" refused "without openssl 3" "needs openssl 3"
FILE="rusty-teams-$name-linux-amd64.tar.gz" TAG="v$name" sh "$tmp/install.sh" --no-signature --prefix "$tmp/unchecked" | grep -F "was not checked"
[[ -x "$tmp/unchecked/teams" ]]
echo "signed checksums ok"
