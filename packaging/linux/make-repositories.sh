#!/usr/bin/env bash
# Write signed apt, rpm and Arch repositories from a folder of release packages:
#
#   packaging/linux/make-repositories.sh --input DIR --output DIR --key KEYID [--gnupg-home DIR]
#                                        [--suite stable] [--rpm-base-url URL]
#
# Input: rusty-teams-*.deb / *.rpm / *.pkg.tar.zst as package.sh names them (any mix, any
# versions). Versions accumulate in the output: re-running with a newer package keeps the
# older ones already there (apt pool, rpm directory, Arch directory), while a fresh output
# contains only the input. Output layout, ready to serve as-is:
#
#   $OUTPUT/apt/pool/main/r/rusty-teams/*.deb
#   $OUTPUT/apt/dists/<suite>/main/binary-<arch>/Packages[.gz]
#   $OUTPUT/apt/dists/<suite>/{Release,InRelease,Release.gpg}
#   $OUTPUT/apt/rusty-teams-archive-keyring.gpg      public key, for apt signed-by
#   $OUTPUT/rpm/<arch>/*.rpm + repodata/             repomd.xml signed (repomd.xml.asc)
#   $OUTPUT/rpm/rusty-teams-archive-key.asc          public key, for rpm/dnf/zypper gpgkey
#   $OUTPUT/arch/<arch>/*.pkg.tar.zst + rusty-teams.db.tar.gz[.sig]
#   $OUTPUT/arch/<arch>/rusty-teams.db[.sig]         real copies: pacman fetches .db, not
#                                                    .db.tar.gz, and static hosting may
#                                                    not follow symlinks
#
# The key is only read through gpg (--key names exactly one secret key in the keyring, a
# full fingerprint is accepted, --gnupg-home points GNUPGHOME elsewhere); a throwaway key
# works. Signing is non-interactive (--batch --pinentry-mode loopback), so the key must
# have no passphrase, or one already cached by gpg-agent, as in CI. Nothing here creates
# or stores a key. Packages themselves are not signed; the signed repository metadata is
# the trust root (see the ADR).
#
# --rpm-base-url URL leaves the .rpm files out of the output and points the metadata at
# URL/<filename> instead: dnf and zypper follow an absolute location. apt and pacman cannot
# do that (Packages Filename is relative to the archive root, the pacman database names
# files beside it), so .deb and Arch packages are always copied into the output. The
# file names carry the architecture, so the flat assets of one GitHub release
# (.../releases/download/TAG) fit as they are. All packages of a run share this one URL.
# Retention in metadata-only mode: the output holds no .rpm files to seed the next run
# from, so a run keeps exactly the versions its input lists; pass every version that
# should stay selectable.
#
# Needs: gpg, dpkg-scanpackages (dpkg-dev) for .deb, createrepo_c for .rpm, repo-add
# (pacman) for Arch. Re-running over the same output keeps the same package set and
# metadata content; the Release Date (from SOURCE_DATE_EPOCH when set), gzip headers
# (gzip -n) and signatures may still differ byte for byte.
# See docs/decisions/0122-linux-package-repositories.md.
set -euo pipefail
umask 022

fail() { echo "error: $*" >&2; exit 1; }
usage() { echo "usage: $0 --input DIR --output DIR --key KEYID [--gnupg-home DIR] [--suite stable] [--rpm-base-url URL]" >&2; exit 2; }
INPUT="" OUTPUT="" KEY="" SUITE="stable" RPM_BASE_URL=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --input | --output | --key | --gnupg-home | --suite | --rpm-base-url)
      [[ $# -ge 2 && -n "$2" ]] || { echo "error: $1 needs a value" >&2; usage; }
      case "$1" in
        --input) INPUT="$2" ;;
        --output) OUTPUT="$2" ;;
        --key) KEY="$2" ;;
        --gnupg-home) export GNUPGHOME="$2" ;;
        --suite) SUITE="$2" ;;
        --rpm-base-url) RPM_BASE_URL="${2%/}" ;;
      esac
      shift 2 ;;
    -h | --help) sed -n '2,44p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; usage ;;
  esac
done
[[ -n "$INPUT" && -d "$INPUT" ]] || fail "--input DIR with the release packages is required"
[[ -n "$OUTPUT" ]] || fail "--output DIR is required"
[[ -n "$KEY" ]] || fail "--key KEYID is required (a throwaway key works)"
command -v gpg >/dev/null || fail "gpg not found"
matches="$(gpg --batch --with-colons --list-secret-keys "$KEY" 2>/dev/null | grep -c '^sec:' || true)"
[[ "$matches" = 1 ]] \
  || fail "--key '$KEY' matches $matches secret keys in ${GNUPGHOME:-~/.gnupg}; name exactly one, by full fingerprint if unsure"
# Fail fast instead of hanging on a passphrase prompt later (repo-add signs through gpg).
echo rusty-teams | gpg --batch --yes --pinentry-mode loopback --local-user "$KEY" \
  --detach-sign >/dev/null 2>&1 \
  || fail "key '$KEY' cannot sign non-interactively; use a passphrase-less key or cache the passphrase in gpg-agent"
mkdir -p "$OUTPUT"

shopt -s nullglob
debs=("$INPUT"/*.deb)
rpms=("$INPUT"/*.rpm)
archpkgs=("$INPUT"/*.pkg.tar.zst)
[[ ${#debs[@]} -gt 0 || ${#rpms[@]} -gt 0 || ${#archpkgs[@]} -gt 0 ]] \
  || fail "no .deb, .rpm or .pkg.tar.zst packages in $INPUT"

# ---- apt -----------------------------------------------------------------------------------
if [[ ${#debs[@]} -gt 0 ]]; then
  command -v dpkg-scanpackages >/dev/null || fail "dpkg-scanpackages not found (dpkg-dev)"
  pool="$OUTPUT/apt/pool/main/r/rusty-teams"
  mkdir -p "$pool"
  cp -f "${debs[@]}" "$pool/"
  # One Packages index per architecture present in the pool (old versions included).
  archs="$(for f in "$pool"/*.deb; do dpkg-deb -f "$f" Architecture; done | sort -u)"
  for arch in $archs; do
    dir="$OUTPUT/apt/dists/$SUITE/main/binary-$arch"
    mkdir -p "$dir"
    # --multiversion keeps every version; Filename stays relative to the archive root.
    # dpkg-scanpackages --arch matches the file name, not the control field, so scan
    # everything and keep the stanzas of this architecture (plus arch: all).
    (cd "$OUTPUT/apt" && dpkg-scanpackages --multiversion pool /dev/null 2>/dev/null) \
      | awk -v arch="$arch" 'BEGIN { RS = "" } $0 ~ ("\nArchitecture: (" arch "|all)\n") { print $0 "\n" }' \
      >"$dir/Packages"
    gzip -9 -n -c "$dir/Packages" >"$dir/Packages.gz"
  done
  release="$OUTPUT/apt/dists/$SUITE/Release"
  {
    echo "Origin: Rusty Teams"
    echo "Label: Rusty Teams"
    echo "Suite: $SUITE"
    echo "Codename: $SUITE"
    echo "Architectures: $(echo "$archs" | tr '\n' ' ')"
    echo "Components: main"
    echo "Date: $(date -Ru ${SOURCE_DATE_EPOCH:+-d "@$SOURCE_DATE_EPOCH"})"
    echo "SHA256:"
    (cd "$OUTPUT/apt/dists/$SUITE" && find main -type f | sort | while read -r f; do
      printf ' %s %s %s\n' "$(sha256sum "$f" | cut -d' ' -f1)" "$(stat -c%s "$f")" "$f"
    done)
  } >"$release"
  gpg --batch --yes --pinentry-mode loopback --local-user "$KEY" \
    --clearsign -o "$OUTPUT/apt/dists/$SUITE/InRelease" "$release"
  gpg --batch --yes --pinentry-mode loopback --local-user "$KEY" \
    --detach-sign --armor -o "$OUTPUT/apt/dists/$SUITE/Release.gpg" "$release"
  gpg --batch --export "$KEY" >"$OUTPUT/apt/rusty-teams-archive-keyring.gpg"
  echo "apt: ${#debs[@]} package(s), suite $SUITE, architectures: $(echo "$archs" | tr '\n' ' ')"
fi

# ---- rpm -----------------------------------------------------------------------------------
if [[ ${#rpms[@]} -gt 0 ]]; then
  command -v createrepo_c >/dev/null || fail "createrepo_c not found"
  STAGE="$(mktemp -d)"
  trap 'rm -rf "$STAGE"' EXIT
  # Group by the architecture in the file name (rusty-teams-<version>-linux-<arch>.rpm);
  # fall back to rpm -qp when rpm is installed and the name does not carry it.
  declare -A seeded=()
  for f in "${rpms[@]}"; do
    base="$(basename "$f")"
    case "$base" in
      *-linux-x86_64.rpm) arch=x86_64 ;;
      *-linux-aarch64.rpm) arch=aarch64 ;;
      *)
        command -v rpm >/dev/null || fail "cannot tell the architecture of $base (install rpm)"
        arch="$(rpm -qp --qf '%{ARCH}' "$f")"
        ;;
    esac
    mkdir -p "$OUTPUT/rpm/$arch" "$STAGE/$arch"
    # Seed the stage with the packages a previous run left in the output, so
    # re-running with only a newer rpm keeps the older versions in the signed
    # index instead of replacing it with the new input alone. Input files are
    # copied after the seed, so a re-published file wins over the retained one.
    # Metadata-only output holds no packages, so there is nothing to seed and
    # the input lists every version to keep (see the header).
    if [[ -z "$RPM_BASE_URL" && -z "${seeded[$arch]:-}" ]]; then
      seeded[$arch]=1
      retained=("$OUTPUT/rpm/$arch"/*.rpm)
      [[ ${#retained[@]} -eq 0 ]] || cp -f "${retained[@]}" "$STAGE/$arch/"
    fi
    [[ -n "$RPM_BASE_URL" ]] || cp -f "$f" "$OUTPUT/rpm/$arch/"
    # Stage every rpm for metadata generation even when it is not published here.
    # The stage lives outside the output so a failed run cannot publish it.
    cp -f "$f" "$STAGE/$arch/"
  done
  for stage in "$STAGE"/*/; do
    arch="$(basename "$stage")"
    # gzip: newer createrepo_c writes zstd, which older dnf and zypper cannot read.
    args=(--quiet --checksum sha256 --general-compress-type gz --outputdir "$OUTPUT/rpm/$arch")
    # xml:base makes dnf/zypper fetch the packages from the external location.
    [[ -z "$RPM_BASE_URL" ]] || args+=(--baseurl "$RPM_BASE_URL")
    createrepo_c "${args[@]}" "$stage"
    gpg --batch --yes --pinentry-mode loopback --local-user "$KEY" \
      --detach-sign --armor -o "$OUTPUT/rpm/$arch/repodata/repomd.xml.asc" \
      "$OUTPUT/rpm/$arch/repodata/repomd.xml"
  done
  gpg --batch --armor --export "$KEY" >"$OUTPUT/rpm/rusty-teams-archive-key.asc"
  echo "rpm: ${#rpms[@]} package(s)${RPM_BASE_URL:+ (metadata only, packages at $RPM_BASE_URL)}"
fi

# ---- Arch ----------------------------------------------------------------------------------
if [[ ${#archpkgs[@]} -gt 0 ]]; then
  command -v repo-add >/dev/null || fail "repo-add not found (pacman)"
  command -v bsdtar >/dev/null || fail "bsdtar not found (libarchive-tools), repo-add needs it"
  for f in "${archpkgs[@]}"; do
    base="$(basename "$f")"
    case "$base" in
      *-x86_64.pkg.tar.zst) arch=x86_64 ;;
      *-aarch64.pkg.tar.zst) arch=aarch64 ;;
      *-any.pkg.tar.zst) arch=any ;;
      *) fail "cannot tell the architecture of $base" ;;
    esac
    mkdir -p "$OUTPUT/arch/$arch"
    cp -f "$f" "$OUTPUT/arch/$arch/"
  done
  for dir in "$OUTPUT"/arch/*/; do
    # repo-add rewrites the database from the packages beside it and signs it with --key.
    rm -f "$dir"rusty-teams.db.tar.gz "$dir"rusty-teams.db.tar.gz.sig \
      "$dir"rusty-teams.db "$dir"rusty-teams.db.sig \
      "$dir"rusty-teams.files.tar.gz "$dir"rusty-teams.files.tar.gz.sig \
      "$dir"rusty-teams.files "$dir"rusty-teams.files.sig
    # --prevent-downgrade: the glob order is lexical, so an older version can be
    # processed after a newer one; the database must keep the newest entry.
    GNUPGHOME="${GNUPGHOME:-$HOME/.gnupg}" repo-add --quiet --nocolor --prevent-downgrade \
      --sign --key "$KEY" \
      "$dir/rusty-teams.db.tar.gz" "$dir"*.pkg.tar.zst >/dev/null
    # pacman fetches rusty-teams.db[.sig]; repo-add leaves symlinks, publish real copies.
    rm -f "$dir/rusty-teams.db" "$dir/rusty-teams.db.sig"
    cp -f "$dir/rusty-teams.db.tar.gz" "$dir/rusty-teams.db"
    cp -f "$dir/rusty-teams.db.tar.gz.sig" "$dir/rusty-teams.db.sig"
  done
  echo "arch: ${#archpkgs[@]} package(s)"
fi

echo "repositories written to $OUTPUT"
