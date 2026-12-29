# Security

## Report a vulnerability

Report it privately: [Security > Report a vulnerability](https://github.com/danieldaeschle/rusty-teams/security/advisories/new).

Do not open a public issue or pull request for it before a fix is released.

| Include | Example |
|---|---|
| Version and OS | `0.9.0 on Linux (Fedora 43)` |
| What an attacker can do | Read the session token, run a command |
| Who can trigger it | Anyone who can message the victim |
| Steps or proof | `file:line`, a crafted message, a log excerpt without real tokens |

No real account data in the report: no tokens, chats, names or ids.

## Supported versions

Only the latest release gets security fixes.

## Verify a download

Every release asset is built by `.github/workflows/build.yml` from the tagged commit. The release job signs a build provenance attestation for each asset and lists all assets in `SHA256SUMS`. From the first release after 0.12.0 on, `SHA256SUMS.sig` signs that list with the release key, and the install script installs nothing without it (it needs openssl 3 to check, and says so when that is missing).

Check that a file came from this repository's workflow, unchanged:

```bash
gh attestation verify rusty-teams-<version>-windows-amd64.exe --repo danieldaeschle/rusty-teams
```

The output names the workflow, the tag and the commit. The same works on an installed `teams.exe`, which is the release file as downloaded or as the self-update installed it. For the release packages (AppImage, deb, rpm, `.flatpak`, `.pkg.tar.zst`), verify the downloaded package file; files unpacked from it are not release assets. Builds from source, such as the Nix flake or a distribution repository, are not release assets and cannot be verified this way.

Check against the checksum list, from the folder with the downloaded files:

```bash
sha256sum -c SHA256SUMS --ignore-missing
```

Releases up to 0.10.1 have neither.

## Third-party native libraries

Audio and video calls use LiveKit's prebuilt `libwebrtc`, pinned via `WEBRTC_TAG` in `vendor/webrtc-sys-build/src/lib.rs` (with local patches documented in `vendor/webrtc-sys/PATCH.md`). Because Dependabot and `cargo deny` do not track `libwebrtc` C++ builds, check for newer `webrtc-*` releases from `livekit/rust-sdks` with:

```bash
python3 scripts/check_libwebrtc_release.py --fail-on-update
```
