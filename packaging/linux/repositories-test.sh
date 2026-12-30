#!/usr/bin/env bash
# Test make-repositories.sh end to end with tiny fixture packages and a throwaway key:
# build rusty-teams 1.0 and 1.1 as .deb/.rpm/.pkg.tar.zst, write the repositories, then
# install 1.0 and upgrade to 1.1 from them, and check a wrong signature is refused.
#
#   packaging/linux/repositories-test.sh              everything this machine can run
#   packaging/linux/repositories-test.sh --containers also Debian/Ubuntu/Fedora/openSUSE
#                                                     containers (needs docker or podman)
#
# Without containers: apt runs in a sandbox root (Dir:: overrides, file:// repository,
# signed-by keyring), rpm metadata and its signature are verified with rpm/gpg, and the
# Arch database signature is verified with gpg. Needs: dpkg-deb, dpkg-scanpackages, apt,
# createrepo_c, rpmbuild, repo-add, gpg. Skips a format whose tools are missing and says so.
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CONTAINERS=0
[[ "${1:-}" == "--containers" ]] && CONTAINERS=1
fail() { echo "FAIL: $*" >&2; exit 1; }
note() { echo "== $*"; }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
export GNUPGHOME="$TMP/gnupg"
mkdir -p "$GNUPGHOME"; chmod 700 "$GNUPGHOME"
gpg --batch --pinentry-mode loopback --passphrase '' \
  --quick-generate-key 'Rusty Teams Test <test@example.invalid>' ed25519 sign never >/dev/null 2>&1
KEY="$(gpg --batch --with-colons --list-secret-keys | awk -F: '/^fpr/{print $10; exit}')"
# A second key, to prove a repository signed with the wrong key is refused.
mkdir -p "$TMP/gnupg-wrong"; chmod 700 "$TMP/gnupg-wrong"
GNUPGHOME="$TMP/gnupg-wrong" gpg --batch --pinentry-mode loopback --passphrase '' \
  --quick-generate-key 'Wrong Key <wrong@example.invalid>' ed25519 sign never >/dev/null 2>&1
WRONG_KEY="$(GNUPGHOME="$TMP/gnupg-wrong" gpg --batch --with-colons --list-secret-keys \
  | awk -F: '/^fpr/{print $10; exit}')"

IN="$TMP/in"; mkdir -p "$IN"

# ---- fixture packages ----------------------------------------------------------------------
make_deb() { # version
  local root="$TMP/deb-$1"
  mkdir -p "$root/DEBIAN" "$root/usr/bin"; chmod 755 "$root" "$root/DEBIAN" "$root/usr" "$root/usr/bin"
  printf 'Package: rusty-teams\nVersion: %s\nArchitecture: amd64\nMaintainer: Test <test@example.invalid>\nDescription: fixture\n' "$1" \
    >"$root/DEBIAN/control"
  printf '#!/bin/sh\necho %s\n' "$1" >"$root/usr/bin/teams"; chmod 755 "$root/usr/bin/teams"
  dpkg-deb --build --root-owner-group "$root" "$IN/rusty-teams-$1-linux-x86_64.deb" >/dev/null
}
make_rpm() { # version
  cat >"$TMP/fixture.spec" <<EOF
Name: rusty-teams
Version: $1
Release: 1
Summary: fixture
License: MIT
BuildArch: x86_64
%description
fixture
%install
mkdir -p %{buildroot}/usr/bin
printf '#!/bin/sh\\necho $1\\n' > %{buildroot}/usr/bin/teams
chmod 755 %{buildroot}/usr/bin/teams
%files
/usr/bin/teams
EOF
  rpmbuild -bb --define "_topdir $TMP/rpmbuild" --define "_rpmdir $TMP/rpms" \
    "$TMP/fixture.spec" >/dev/null
  cp "$TMP/rpms/x86_64/rusty-teams-$1-1.x86_64.rpm" "$IN/rusty-teams-$1-linux-x86_64.rpm"
}
make_arch() { # version
  local root="$TMP/arch-$1"
  mkdir -p "$root/usr/bin"
  printf 'pkgname = rusty-teams\npkgbase = rusty-teams\npkgver = %s-1\npkgdesc = fixture\nurl = https://example.invalid\nbuilddate = 1767225600\npackager = Test <test@example.invalid>\nsize = 1024\narch = x86_64\n' "$1" >"$root/.PKGINFO"
  printf '#!/bin/sh\necho %s\n' "$1" >"$root/usr/bin/teams"; chmod 755 "$root/usr/bin/teams"
  tar --zstd -cf "$IN/rusty-teams-$1-1-x86_64.pkg.tar.zst" -C "$root" .PKGINFO usr
}

have_all() { local tool; for tool in "$@"; do command -v "$tool" >/dev/null || return 1; done; }
HAVE_DEB=0 HAVE_RPM=0 HAVE_ARCH=0
if have_all dpkg-deb dpkg-scanpackages apt-get; then
  make_deb 1.0; make_deb 1.1; HAVE_DEB=1
else note "skip deb fixtures (dpkg-deb/dpkg-scanpackages/apt-get missing)"; fi
if have_all rpmbuild createrepo_c; then
  make_rpm 1.0; make_rpm 1.1; HAVE_RPM=1
else note "skip rpm fixtures (rpmbuild/createrepo_c missing)"; fi
if have_all repo-add bsdtar zstd; then
  make_arch 1.0; make_arch 1.1; HAVE_ARCH=1
else note "skip Arch fixtures (repo-add/bsdtar/zstd missing)"; fi

# Publish 1.0 first, install it, then publish 1.1 and upgrade: the repository a user has.
# The 1.1 publish passes only the new packages, so retention of 1.0 in every index is
# the writer's doing, not the input's.
mkdir -p "$TMP/in-1.0" "$TMP/in-1.1"
cp "$IN"/*1.0* "$TMP/in-1.0/"
cp "$IN"/*1.1* "$TMP/in-1.1/"
"$HERE/make-repositories.sh" --input "$TMP/in-1.0" --output "$TMP/repo" --key "$KEY"
# An Arch database lists one version per package: its upgrade check starts from this copy.
cp -R "$TMP/repo" "$TMP/repo-1.0"

# A repository signed with the wrong key, for every refusal check below.
GNUPGHOME="$TMP/gnupg-wrong" "$HERE/make-repositories.sh" --input "$IN" \
  --output "$TMP/repo-wrong" --key "$WRONG_KEY" >/dev/null
gpg --batch --armor --export "$KEY" >"$TMP/rusty-teams.pub.asc"

# ---- apt sandbox ---------------------------------------------------------------------------
if [[ $HAVE_DEB = 1 ]]; then
  note "apt: install 1.0, upgrade to 1.1, wrong key refused (sandbox root)"
  ROOT="$TMP/apt-root"
  mkdir -p "$ROOT/etc/apt/sources.list.d" "$ROOT/var/lib/apt/lists/partial" \
    "$ROOT/var/cache/apt/archives/partial" "$ROOT/var/lib/dpkg" "$ROOT/usr/share/keyrings"
  cp "$TMP/repo/apt/rusty-teams-archive-keyring.gpg" "$ROOT/usr/share/keyrings/"
  cat >"$ROOT/etc/apt/sources.list.d/rusty-teams.sources" <<EOF
Types: deb
URIs: file://$TMP/repo/apt
Suites: stable
Components: main
Signed-By: $ROOT/usr/share/keyrings/rusty-teams-archive-keyring.gpg
EOF
  APT=(apt-get -o "Dir=$ROOT" -o "Dir::State::status=$ROOT/var/lib/dpkg/status"
    -o "Dir::Cache=$ROOT/var/cache/apt"
    -o "APT::Architecture=amd64" -o "APT::Sandbox::User=root" -o "Acquire::AllowInsecureRepositories=false")
  touch "$ROOT/var/lib/dpkg/status"
  "${APT[@]}" update -qq
  (cd "$TMP" && "${APT[@]}" download -qq rusty-teams)
  got="$(ls "$TMP"/rusty-teams_*.deb)"
  [[ "$got" == *rusty-teams_1.0_amd64.deb ]] || fail "apt fetched $got, want 1.0"
  # Publish 1.1 (only the new packages) into the same repository and upgrade.
  "$HERE/make-repositories.sh" --input "$TMP/in-1.1" --output "$TMP/repo" --key "$KEY" >/dev/null
  grep -q '^Version: 1.0$' "$TMP/repo/apt/dists/stable/main/binary-amd64/Packages" \
    || fail "apt Packages lost 1.0 when only 1.1 was published"
  "${APT[@]}" update -qq
  (cd "$TMP" && "${APT[@]}" download -qq rusty-teams)
  ls "$TMP"/rusty-teams_1.1_amd64.deb >/dev/null \
    || fail "apt did not fetch 1.1 after the upgrade publish"
  # A repository signed with another key must be refused by the pinned keyring.
  sed -i "s|$TMP/repo/apt|$TMP/repo-wrong/apt|" "$ROOT/etc/apt/sources.list.d/rusty-teams.sources"
  if "${APT[@]}" update -qq 2>"$TMP/apt-wrong.log"; then
    fail "apt accepted a repository signed with the wrong key"
  fi
  grep -qi 'not signed\|signature' "$TMP/apt-wrong.log" \
    || fail "apt refused for an unexpected reason: $(cat "$TMP/apt-wrong.log")"
  # An absolute URL in Filename is not followed: apt treats it as a path under the
  # archive root. This is the evidence behind the ADR hosting constraint.
  cp -R "$TMP/repo/apt" "$TMP/apt-absolute"
  pkgs="$TMP/apt-absolute/dists/stable/main/binary-amd64/Packages"
  sed -i 's|^Filename: .*|Filename: https://example.invalid/rusty-teams.deb|' "$pkgs"
  gzip -9 -n -c "$pkgs" >"$pkgs.gz"
  rel="$TMP/apt-absolute/dists/stable/Release"
  sed -i '/^SHA256:/,$d' "$rel"
  { echo "SHA256:"
    (cd "$TMP/apt-absolute/dists/stable" && find main -type f | sort | while read -r f; do
      printf ' %s %s %s\n' "$(sha256sum "$f" | cut -d' ' -f1)" "$(stat -c%s "$f")" "$f"
    done)
  } >>"$rel"
  gpg --batch --yes --pinentry-mode loopback --local-user "$KEY" \
    --clearsign -o "$TMP/apt-absolute/dists/stable/InRelease" "$rel"
  gpg --batch --yes --pinentry-mode loopback --local-user "$KEY" \
    --detach-sign --armor -o "$TMP/apt-absolute/dists/stable/Release.gpg" "$rel"
  sed -i "s|$TMP/repo-wrong/apt|$TMP/apt-absolute|" "$ROOT/etc/apt/sources.list.d/rusty-teams.sources"
  "${APT[@]}" update -qq
  rm -f "$TMP"/rusty-teams_*.deb
  if (cd "$TMP" && "${APT[@]}" download -qq rusty-teams 2>"$TMP/apt-absolute.log"); then
    fail "apt followed an absolute Filename URL"
  fi
  echo "apt ok"
fi

# Without deb fixtures the apt block above did not publish 1.1; do it here so the
# rpm and Arch checks see the upgraded repository either way.
if [[ $HAVE_DEB = 0 ]]; then
  "$HERE/make-repositories.sh" --input "$TMP/in-1.1" --output "$TMP/repo" --key "$KEY" >/dev/null
fi

# ---- rpm metadata --------------------------------------------------------------------------
if [[ $HAVE_RPM = 1 ]]; then
  note "rpm: repomd signature, primary.xml locations, retention, external base-url"
  gpg --batch --verify "$TMP/repo/rpm/x86_64/repodata/repomd.xml.asc" \
    "$TMP/repo/rpm/x86_64/repodata/repomd.xml" 2>/dev/null || fail "repomd.xml signature bad"
  primary="$(ls "$TMP/repo/rpm/x86_64/repodata/"*primary.xml.gz)"
  zgrep -q 'href="rusty-teams-1.1-linux-x86_64.rpm"' "$primary" \
    || fail "primary.xml does not list the 1.1 rpm beside repodata"
  # The 1.1 publish passed only the new rpm; 1.0 must stay selectable.
  zgrep -q 'href="rusty-teams-1.0-linux-x86_64.rpm"' "$primary" \
    || fail "primary.xml lost the retained 1.0 rpm when only 1.1 was published"
  # Metadata-only mode: packages stay on the release, locations point there, and
  # the index keeps exactly the versions the input lists (nothing to seed from).
  "$HERE/make-repositories.sh" --input "$TMP/in-1.1" --output "$TMP/repo-ext" --key "$KEY" \
    --rpm-base-url "https://example.invalid/releases" >/dev/null
  [[ ! -e "$TMP/repo-ext/rpm/x86_64/rusty-teams-1.1-linux-x86_64.rpm" ]] \
    || fail "metadata-only rpm output still contains the package"
  primary="$(ls "$TMP/repo-ext/rpm/x86_64/repodata/"*primary.xml.gz)"
  zgrep -q 'xml:base="https://example.invalid/releases"' "$primary" \
    || fail "primary.xml has no xml:base for the external packages"
  if zgrep -q 'href="rusty-teams-1.0-linux-x86_64.rpm"' "$primary"; then
    fail "metadata-only primary.xml lists 1.0, which its input did not"
  fi
  # The same metadata signed with the wrong key must not verify against this keyring.
  if gpg --batch --verify "$TMP/repo-wrong/rpm/x86_64/repodata/repomd.xml.asc" \
      "$TMP/repo-wrong/rpm/x86_64/repodata/repomd.xml" 2>/dev/null; then
    fail "repomd.xml signed with the wrong key verified"
  fi
  echo "rpm ok"
fi

# ---- Arch database -------------------------------------------------------------------------
if [[ $HAVE_ARCH = 1 ]]; then
  note "arch: database signature and entries"
  db="$TMP/repo/arch/x86_64/rusty-teams.db.tar.gz"
  gpg --batch --verify "$db.sig" "$db" 2>/dev/null || fail "Arch database signature bad"
  grep -q "rusty-teams-1.1-1/desc" <<<"$(tar -tzf "$db")" || fail "Arch database lacks 1.1"
  [[ -f "$TMP/repo/arch/x86_64/rusty-teams-1.0-1-x86_64.pkg.tar.zst" ]] \
    || fail "Arch directory lost the retained 1.0 package"
  # pacman fetches rusty-teams.db[.sig]: real copies, not symlinks.
  for f in rusty-teams.db rusty-teams.db.sig; do
    [[ -f "$TMP/repo/arch/x86_64/$f" && ! -L "$TMP/repo/arch/x86_64/$f" ]] \
      || fail "arch $f is not a regular file"
  done
  cmp "$db" "$TMP/repo/arch/x86_64/rusty-teams.db" || fail "arch .db differs from .db.tar.gz"
  gpg --batch --verify "$TMP/repo/arch/x86_64/rusty-teams.db.sig" \
    "$TMP/repo/arch/x86_64/rusty-teams.db" 2>/dev/null || fail "Arch .db signature bad"
  if gpg --batch --verify "$TMP/repo-wrong/arch/x86_64/rusty-teams.db.sig" \
      "$TMP/repo-wrong/arch/x86_64/rusty-teams.db" 2>/dev/null; then
    fail "Arch database signed with the wrong key verified"
  fi
  echo "arch ok"
fi

# ---- containers ----------------------------------------------------------------------------
if [[ $CONTAINERS = 1 ]]; then
  ENGINE="$(command -v docker || command -v podman || true)"
  [[ -n "$ENGINE" ]] || fail "--containers needs docker or podman"
  for image in debian:13 ubuntu:24.04 fedora:43 opensuse/tumbleweed archlinux:latest; do
    case "$image" in
      debian:* | ubuntu:*) have=$HAVE_DEB ;;
      archlinux:*) have=$HAVE_ARCH ;;
      *) have=$HAVE_RPM ;;
    esac
    [[ $have = 1 ]] || { note "skip container $image (no fixtures for its format)"; continue; }
    note "container $image"
    case "$image" in
      debian:* | ubuntu:*)
        # shellcheck disable=SC2016 # $(teams) expands in the container shell, not here
        "$ENGINE" run --rm -v "$TMP/repo:/repo:ro" "$image" sh -ec '
          install -d /usr/share/keyrings
          cp /repo/apt/rusty-teams-archive-keyring.gpg /usr/share/keyrings/
          printf "Types: deb\nURIs: file:///repo/apt\nSuites: stable\nComponents: main\nSigned-By: /usr/share/keyrings/rusty-teams-archive-keyring.gpg\n" \
            > /etc/apt/sources.list.d/rusty-teams.sources
          apt-get update -qq
          apt-get install -y -qq rusty-teams=1.0
          test "$(teams)" = 1.0
          apt-get install -y -qq rusty-teams
          test "$(teams)" = 1.1' ;;
      fedora:*)
        # Packages are unsigned; the signed metadata is the trust root.
        # shellcheck disable=SC2016 # $(teams) and $out expand in the container shell
        "$ENGINE" run --rm -v "$TMP/repo:/repo:ro" -v "$TMP/repo-wrong:/repo-wrong:ro" "$image" sh -ec '
          printf "[rusty-teams]\nname=Rusty Teams\nbaseurl=file:///repo/rpm/x86_64\nenabled=1\ngpgcheck=0\nrepo_gpgcheck=1\ngpgkey=file:///repo/rpm/rusty-teams-archive-key.asc\n" \
            > /etc/yum.repos.d/rusty-teams.repo
          dnf install -y -q rusty-teams-1.0
          test "$(teams)" = 1.0
          dnf upgrade -y -q rusty-teams
          test "$(teams)" = 1.1
          # Only the repository moves to the wrong-key copy; the trusted key stays.
          sed -i "s|baseurl=file:///repo/|baseurl=file:///repo-wrong/|" /etc/yum.repos.d/rusty-teams.repo
          # Fedora skips a repository that fails with exit code 0 unless it is told not to.
          if out="$(dnf --setopt=rusty-teams.skip_if_unavailable=0 makecache --refresh 2>&1)"; then
            echo "dnf accepted wrong-key metadata" >&2; exit 1
          fi
          printf "%s\n" "$out" | grep -qi "signature\|gpg" || {
            echo "dnf refused for an unexpected reason: $out" >&2; exit 1; }
          sed -i "s|baseurl=file:///repo-wrong/|baseurl=file:///repo/|" /etc/yum.repos.d/rusty-teams.repo
          dnf makecache -q --refresh' ;;
      opensuse/*)
        # shellcheck disable=SC2016 # $(teams) and $out expand in the container shell
        "$ENGINE" run --rm -v "$TMP/repo:/repo:ro" -v "$TMP/repo-wrong:/repo-wrong:ro" "$image" sh -ec '
          rpm --import /repo/rpm/rusty-teams-archive-key.asc
          zypper --non-interactive addrepo --gpgcheck-allow-unsigned-package \
            file:///repo/rpm/x86_64 rusty-teams
          zypper --non-interactive --gpg-auto-import-keys refresh
          zypper --non-interactive install rusty-teams=1.0
          test "$(teams)" = 1.0
          zypper --non-interactive update rusty-teams
          test "$(teams)" = 1.1
          zypper --non-interactive removerepo rusty-teams
          zypper --non-interactive addrepo --gpgcheck-allow-unsigned-package \
            file:///repo-wrong/rpm/x86_64 rusty-teams
          if out="$(zypper --non-interactive refresh 2>&1)"; then
            echo "zypper accepted wrong-key metadata" >&2; exit 1
          fi
          printf "%s\n" "$out" | grep -qi "signature\|gpg" || {
            echo "zypper refused for an unexpected reason: $out" >&2; exit 1; }
          zypper --non-interactive removerepo rusty-teams
          zypper --non-interactive addrepo --gpgcheck-allow-unsigned-package \
            file:///repo/rpm/x86_64 rusty-teams
          zypper --non-interactive refresh' ;;
      archlinux:*)
        # shellcheck disable=SC2016 # expansions run in the container shell, not here
        "$ENGINE" run --rm -v "$TMP/repo:/repo:ro" -v "$TMP/repo-wrong:/repo-wrong:ro" \
          -v "$TMP/repo-1.0:/repo-1.0:ro" -v "$TMP/rusty-teams.pub.asc:/rusty-teams.pub.asc:ro" "$image" sh -ec '
          pacman-key --init >/dev/null
          pacman-key --add /rusty-teams.pub.asc
          pacman-key --lsign-key "$(gpg --with-colons --show-keys /rusty-teams.pub.asc | awk -F: "/^fpr/{print \$10; exit}")"
          # Packages are unsigned; the signed database is the trust root.
          printf "[rusty-teams]\nSigLevel = PackageOptional DatabaseRequired\nServer = file:///repo-1.0/arch/x86_64\n" >> /etc/pacman.conf
          pacman -Sy --noconfirm >/dev/null
          pacman -S --noconfirm rusty-teams >/dev/null
          test "$(teams)" = 1.0
          sed -i "s|file:///repo-1.0/|file:///repo/|" /etc/pacman.conf
          pacman -Syu --noconfirm >/dev/null
          test "$(teams)" = 1.1
          sed -i "s|file:///repo/|file:///repo-wrong/|" /etc/pacman.conf
          if out="$(pacman -Sy --noconfirm 2>&1)"; then
            echo "pacman accepted wrong-key database" >&2; exit 1
          fi
          printf "%s\n" "$out" | grep -qi "signature\|gpg" || {
            echo "pacman refused for an unexpected reason: $out" >&2; exit 1; }
          sed -i "s|file:///repo-wrong/|file:///repo/|" /etc/pacman.conf
          pacman -Sy --noconfirm >/dev/null' ;;
    esac
    echo "$image ok"
  done
fi

# Re-running the writer keeps the same package set and metadata content (the Release
# Date and signatures may differ byte for byte).
before="$(cd "$TMP/repo" && find apt/pool rpm arch -type f -name 'rusty-teams-*' 2>/dev/null | sort
  [[ $HAVE_DEB = 0 ]] || sha256sum apt/dists/stable/main/binary-amd64/Packages)"
"$HERE/make-repositories.sh" --input "$IN" --output "$TMP/repo" --key "$KEY" >/dev/null
after="$(cd "$TMP/repo" && find apt/pool rpm arch -type f -name 'rusty-teams-*' 2>/dev/null | sort
  [[ $HAVE_DEB = 0 ]] || sha256sum apt/dists/stable/main/binary-amd64/Packages)"
[[ "$before" == "$after" ]] || fail "re-running changed the package set or Packages index"
echo "repositories-test: ok"
