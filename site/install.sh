#!/bin/sh
# Installs Rusty Teams from its GitHub releases on Linux (x86_64 and ARM64) and macOS (Apple silicon).
#
#   curl -fsSL https://rusty-teams.app/install.sh | sh
#   curl -fsSL https://rusty-teams.app/install.sh | sh -s -- --nightly
#
# Linux gets the package for its distro (.deb, .rpm or Arch), or the plain binary in
# ~/.local/share/rusty-teams when there is no such package or no sudo. macOS gets the app in
# /Applications. Every download is checked against the release's SHA256SUMS first, and that list
# against the signature of the release key.
set -eu

REPO="danieldaeschle/rusty-teams"
# By number, which stays the same when the repository moves to another owner.
API="https://api.github.com/repositories/1409045630/releases"
# The public halves of the release signing key, the same as RELEASE_PUBLIC_KEY of the builds.
PUBLIC_KEYS="DVs5kaAXBQW5hJghxqqTl5YEEWTYtaPJGwYcnBkt5cU= aQO8Hgv6sosAY2U2GwgPBkOR81bvssSCIyoeRZkP6zE="

channel="stable"
version=""
prefix=""
check_signature="yes"
work=""
staged_file=""

usage() {
  cat <<'EOF'
Usage: install [--nightly | --version X.Y.Z] [--prefix DIR] [--no-signature]

  --nightly        newest build, pre-releases included
  --version X.Y.Z  that release, e.g. 0.10.1 or 0.11.0-nightly.202612170836
  --prefix DIR     install the plain binary (Linux) or the app (macOS) into DIR
  --no-signature   install although this computer cannot check the signature
  --help           show this help
EOF
}

say() { printf '%s\n' "$*"; }
fail() {
  printf 'error: %s\n' "$*" >&2
  exit 1
}
has() { command -v "$1" >/dev/null 2>&1; }
fetch() { curl --proto '=https' --tlsv1.2 -fsSL --retry 3 "$@"; }

parse_args() {
  while [ $# -gt 0 ]; do
    case "$1" in
    --nightly) channel="nightly" ;;
    --version)
      [ $# -ge 2 ] || fail "--version needs a version, e.g. --version 0.10.1"
      version="${2#v}"
      shift
      ;;
    --prefix)
      [ $# -ge 2 ] || fail "--prefix needs a folder"
      case "$2" in
      /*) prefix="$2" ;;
      *) prefix="$PWD/$2" ;;
      esac
      shift
      ;;
    --no-signature) check_signature="no" ;;
    -h | --help)
      usage
      exit 0
      ;;
    *) fail "unknown option $1 (see --help)" ;;
    esac
    shift
  done
}

# The release JSON to pick the download from: one release, or the newest few for --nightly.
releases_url() {
  if [ -n "$version" ]; then
    say "$API/tags/v$version"
  elif [ "$channel" = "nightly" ]; then
    say "$API?per_page=10"
  else
    say "$API/latest"
  fi
}

# Every asset URL in the JSON on stdin, newest release first.
asset_urls() {
  grep -o '"browser_download_url": *"[^"]*"' | sed 's/.*"\(https:[^"]*\)"$/\1/'
}

# The first asset ending in $1 whose release also has SHA256SUMS.
pick_asset() {
  suffix="$1"
  urls="$2"
  for url in $urls; do
    case "$url" in
    *"$suffix")
      sums="${url%/*}/SHA256SUMS"
      if printf '%s\n' "$urls" | grep -qxF "$sums"; then
        say "$url"
        return 0
      fi
      ;;
    esac
  done
  return 1
}

sha256_of() {
  if has sha256sum; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

# The hash SHA256SUMS ($2) lists for file $1, or nothing.
expected_hash() {
  while read -r hash name; do
    if [ "$name" = "$1" ] || [ "$name" = "*$1" ]; then
      say "$hash"
      return 0
    fi
  done <"$2"
  return 0
}

# The releases from before the list was signed, each with the SHA-256 of its SHA256SUMS.
UNSIGNED_RELEASES="
v0.11.0 94231973f3165d27e2234b260dce43e0cdca27300807608920d763fd794cc206
v0.12.0-nightly.202612230854 64322cc1d5e883412437251738a3c9dc51f5e682bfb419a50ec0bd9a77f5297b
v0.12.0 fcb016b9ba73b56b3c627661de5c6e032890647ef83e96282e98ff2b6c0a4051
v0.13.0-nightly.202612240859 ebbab0ef0647c05e185780cba09c99fbb3cd234f381cd828f448e7789221e5a3
v0.13.0-nightly.202612250913 61d566e1de6d05a75d6e6a559753211e9ccd86339f40c85b0e2925d8077f7daa
v0.13.0-nightly.202612260848 abd5e800517b8de3304bbb9015e7901d1504d0410a1b9ace8b2f1865bf83503d
v0.13.0-nightly.202612270900 56b9f5b0121806cbf221ad4d3893b4fffeef0460797970a31928391b64fab05d
v0.13.0-nightly.202612280958 5ff20f20361ea3bd0cbf121605c46b9c02dc3f99f266e3077f779c28109dff48
"

# True when the SHA256SUMS in $work is the one that release $1 had.
is_known_unsigned_release() {
  printf '%s\n' "$UNSIGNED_RELEASES" | grep -qxF "$1 $(sha256_of "$work/SHA256SUMS")"
}

# True when openssl knows Ed25519 signatures. The LibreSSL of macOS and openssl 1 do not.
can_verify() {
  has openssl && has base64 && openssl pkeyutl -help 2>&1 | grep -q -e -rawin
}

# Stops unless a release key signed the SHA256SUMS in $work. $1 is the folder of the release.
verify_checksum_list() {
  if is_known_unsigned_release "${1##*/}"; then
    say "This release is from before the checksums were signed; its list is the known one"
    return 0
  fi
  if ! can_verify; then
    # A Mac has no openssl 3 of its own. The app goes to /Applications without administrator rights.
    if [ "$check_signature" = "yes" ] && [ "$(uname -s)" != "Darwin" ]; then
      fail "the signature of the release needs openssl 3 to be checked, nothing installed; --no-signature installs without the check"
    fi
    say "The signature of the checksums was not checked: that needs openssl 3"
    return 0
  fi
  fetch -o "$work/SHA256SUMS.sig" "$1/SHA256SUMS.sig" || fail "the release has no signature for its checksums, nothing installed"
  base64 -d <"$work/SHA256SUMS.sig" >"$work/signature" 2>/dev/null || fail "the signature of the checksums is broken, nothing installed"
  for key in $PUBLIC_KEYS; do
    {
      printf '\060\052\060\005\006\003\053\145\160\003\041\000'
      printf '%s' "$key" | base64 -d
    } >"$work/key.der"
    if openssl pkeyutl -verify -pubin -keyform DER -inkey "$work/key.der" -rawin \
      -in "$work/SHA256SUMS" -sigfile "$work/signature" >/dev/null 2>&1; then
      say "Signature OK"
      return 0
    fi
  done
  fail "the checksums are not signed by the release key, nothing installed"
}

# Downloads $1 and its release's SHA256SUMS into $work, stops unless the hash matches.
download_verified() {
  url="$1"
  file="$work/${url##*/}"
  tag="${url%/*}"
  tag="${tag##*/}"
  case "${url##*/}" in
  rusty-teams-"${tag#v}"-*) ;;
  *) fail "${url##*/} is not from the release $tag, nothing installed" ;;
  esac
  say "Downloading ${url##*/}"
  fetch -o "$file" "$url"
  fetch -o "$work/SHA256SUMS" "${url%/*}/SHA256SUMS"
  verify_checksum_list "${url%/*}"
  expected="$(expected_hash "${url##*/}" "$work/SHA256SUMS")"
  [ -n "$expected" ] || fail "${url##*/} is not listed in the release's SHA256SUMS"
  [ "$(sha256_of "$file")" = "$expected" ] || fail "checksum mismatch for ${url##*/}, nothing installed"
  say "Checksum OK"
}

is_root() { [ "$(id -u)" -eq 0 ]; }

as_root() {
  if is_root; then
    "$@"
  else
    sudo "$@"
  fi
}

# True when packages can be installed: as root, or through sudo after saying why.
can_install_packages() {
  is_root && return 0
  has sudo || return 1
  say "Installing the $1 package needs administrator rights, so sudo may ask for your password."
  sudo -v
}

# deb, rpm or arch for this distro, or nothing when it has none of them.
linux_package_kind() {
  [ -r /etc/os-release ] || return 0
  # shellcheck disable=SC1091
  ids="$(. /etc/os-release && printf '%s %s' "${ID:-}" "${ID_LIKE:-}")"
  case " $ids " in
  *" debian "* | *" ubuntu "*) has apt-get && say deb ;;
  *" fedora "* | *" rhel "* | *" centos "* | *" suse "* | *" opensuse "*)
    { has dnf || has zypper || has yum; } && say rpm
    ;;
  *" arch "*) has pacman && say arch ;;
  esac
  return 0
}

install_linux_package() {
  kind="$1"
  file="$2"
  case "$kind" in
  deb) as_root apt-get install -y "$file" ;;
  rpm)
    if has dnf; then
      as_root dnf install -y "$file"
    elif has zypper; then
      as_root zypper --non-interactive install --allow-unsigned-rpm "$file"
    else
      as_root yum install -y "$file"
    fi
    ;;
  arch) as_root pacman -U --noconfirm "$file" ;;
  esac
  say "Installed. Start Rusty Teams from your app menu or run: teams"
  if [ -f "$(applications_dir)/rusty-teams.desktop" ]; then
    say "Note: $(applications_dir)/rusty-teams.desktop from an earlier install still starts that copy; remove it to use the package."
  fi
}

applications_dir() { say "${XDG_DATA_HOME:-$HOME/.local/share}/applications"; }

# The desktop entry reader decodes backslashes before it parses Exec as
# arguments. TryExec is just a string; it needs only this outer escaping.
desktop_string() { sed 's/\\/\\\\/g'; }

exec_quoted() {
  printf '"%s"' "$(printf '%s' "$1" | sed -e 's/[\\"`$]/\\&/g' -e 's/%/%%/g' | desktop_string)"
}

# Same entry the app writes for itself, so the menu shows it before the first start.
# StartupNotify=false mirrors crates/ui/base/src/linux_desktop.rs: the app never
# completes a startup-notification sequence, and GNOME would show a busy cursor.
write_desktop_entry() {
  binary="$1"
  mkdir -p "$(applications_dir)"
  cat >"$(applications_dir)/rusty-teams.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Rusty Teams
GenericName=Microsoft Teams client
Comment=A fast, native Microsoft Teams chat client
Exec=$(exec_quoted "$binary")
TryExec=$(printf '%s' "$binary" | desktop_string)
Icon=rusty-teams
StartupWMClass=rusty-teams
StartupNotify=false
Terminal=false
Categories=Network;InstantMessaging;Chat;
Keywords=Teams;Chat;Microsoft;
EOF
}

# Copies $1 to $folder/$2 through a hidden staging file inside $folder, setting the
# mode to $3 when given. $work can be on another filesystem than $folder (a tmpfs
# /tmp, or --prefix on another disk), where mv cannot rename and falls back to
# unlink+copy: the destination disappears during the copy and an interrupted install
# leaves it truncated. Staging inside $folder makes the publish a same-filesystem
# rename, like install_macos does. The staging file gets a unique mktemp name so
# concurrent installers never share one, and the EXIT trap removes it when the run
# stops before the rename (errors and INT/TERM/HUP); a kill -9 or a power loss can
# still leave it behind — hidden, with whatever mode the copy had reached, and not
# removed by later runs, which never touch other runs' staging files.
install_file() {
  staged_file=$(mktemp "$folder/.$2.XXXXXX")
  cp -p "$1" "$staged_file"
  if [ $# -ge 3 ]; then
    chmod "$3" "$staged_file"
  fi
  mv -f "$staged_file" "$folder/$2"
  staged_file=""
}

# The plain binary, where the app's own installer and self-update keep it.
install_linux_binary() {
  tarball="$1"
  folder="${prefix:-${XDG_DATA_HOME:-$HOME/.local/share}/rusty-teams}"
  mkdir -p "$folder"
  tar --no-same-owner -xzf "$tarball" -C "$work"
  install_file "$work/teams" teams 755
  # Named after the app, because --prefix can be a shared folder. Releases up to 0.11.0 have none.
  for notice in LICENSE THIRD_PARTY_LICENSES; do
    [ ! -f "$work/$notice" ] || install_file "$work/$notice" "teams-$notice"
  done
  write_desktop_entry "$folder/teams"
  say "Installed to $folder/teams. Start Rusty Teams from your app menu or run that file."
}

# Sets $machine and $arch, the two names of the processor in the file names.
detect_linux_processor() {
  case "$(uname -m)" in
  x86_64) machine="x86_64" arch="amd64" ;;
  aarch64 | arm64) machine="aarch64" arch="arm64" ;;
  *) fail "Rusty Teams has Linux builds for x86_64 and ARM64 only, not $(uname -m)" ;;
  esac
  # A 32-bit system can run on a 64-bit kernel, e.g. on a Raspberry Pi.
  [ "$(getconf LONG_BIT 2>/dev/null)" != "32" ] || fail "Rusty Teams needs a 64-bit system"
}

# The download of package kind $1 (deb, rpm or arch), if the release has it.
linux_package_url() {
  case "$1" in
  arch) pick_asset "-linux-$machine.pkg.tar.zst" "$urls" ;;
  *) pick_asset "-linux-$machine.$1" "$urls" ;;
  esac
}

install_linux() {
  detect_linux_processor
  kind=""
  [ -n "$prefix" ] || kind="$(linux_package_kind)"
  if [ -n "$kind" ] && url="$(linux_package_url "$kind")" && can_install_packages "$kind"; then
    download_verified "$url"
    install_linux_package "$kind" "$work/${url##*/}"
    return
  fi
  url="$(pick_asset "-linux-$arch.tar.gz" "$urls")" || fail "found no Linux download for $machine with a SHA256SUMS; older releases have none"
  [ -z "$kind" ] || say "No $kind package in the release or no administrator rights, so installing the plain binary instead."
  download_verified "$url"
  install_linux_binary "$work/${url##*/}"
}

# Also true in a terminal running under Rosetta, where uname says x86_64.
is_apple_silicon() {
  [ "$(uname -m)" = "arm64" ] || [ "$(sysctl -n hw.optional.arm64 2>/dev/null)" = "1" ]
}

install_macos() {
  is_apple_silicon || fail "Rusty Teams has macOS builds for Apple silicon only"
  url="$(pick_asset "-macos-arm64.zip" "$urls")" || fail "found no macOS download with a SHA256SUMS; releases before 0.11.0 have none"
  download_verified "$url"
  ditto -x -k "$work/${url##*/}" "$work/app"
  app="$(find "$work/app" -maxdepth 1 -name '*.app' | head -n 1)"
  [ -n "$app" ] || fail "the download has no .app inside"
  folder="${prefix:-/Applications}"
  mkdir -p "$folder"
  [ -w "$folder" ] || fail "$folder is not writable; choose another folder with --prefix"
  target="$folder/${app##*/}"
  staged="$folder/.${app##*/}.new"
  rm -rf "$staged"
  ditto "$app" "$staged"
  if [ -e "$target" ]; then
    say "Replacing $target (quit Rusty Teams first if it is running)"
    rm -rf "$target"
  fi
  mv "$staged" "$target"
  # curl sets no quarantine flag; clear one only if something added it.
  if xattr -p com.apple.quarantine "$target" >/dev/null 2>&1; then
    xattr -dr com.apple.quarantine "$target"
  fi
  say "Installed to $target"
}

main() {
  parse_args "$@"
  has curl || fail "curl is needed"
  work="$(mktemp -d)"
  # apt reads the package as its own user, so the folder must be readable.
  chmod 755 "$work"
  trap 'rm -rf "$work"; [ -z "$staged_file" ] || rm -f "$staged_file"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM HUP
  json="$(fetch "$(releases_url)")" || fail "could not read the release from GitHub"
  urls="$(printf '%s\n' "$json" | asset_urls)"
  case "$(uname -s)" in
  Linux) install_linux ;;
  Darwin) install_macos ;;
  *) fail "this script is for Linux and macOS; on Windows run the installer from https://github.com/$REPO/releases" ;;
  esac
}

main "$@"
