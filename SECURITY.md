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

Every release asset is built by `.github/workflows/build.yml` from the tagged commit. The release job signs a build provenance attestation for each asset and lists all assets in `SHA256SUMS`. From the first release after 0.12.0 on, `SHA256SUMS.sig` signs that list with the release key, and the install script installs nothing without it (without openssl 3 it stops on Linux, unless you pass `--no-signature`; on macOS, which has no openssl 3, it says that it did not check). It knows the older, unsigned releases by the hash of their list, and it takes only files that carry the version of the release.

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

## Rules of your organization for downloads

The app is a desktop app. Session policies of Microsoft Defender for Cloud Apps, such as "Block downloads", work in the browser only, so they do not stop a download in this app. It is the same with the Teams desktop app. Microsoft's answer for desktop apps is an access policy with the filter **Client app** set to **Mobile and desktop**, which blocks the whole app ([Microsoft Learn](https://learn.microsoft.com/en-us/defender-cloud-apps/troubleshooting-proxy)).

One thing is not tested: you sign in to this app on a page of Teams web, so Microsoft can take it for a browser, and such a policy may not stop it. If you depend on it, try it with a test account first.

## Audio and video library

Calls use LiveKit's prebuilt `libwebrtc`. The build is pinned in `vendor/webrtc-sys-build/src/lib.rs`, and the local patches are listed in `vendor/webrtc-sys/PATCH.md`. Dependabot and `cargo deny` do not see it, so a weekly job (`.github/workflows/libwebrtc-release.yml`) compares it with LiveKit's newest build and opens an issue when they differ.
