<div align="center">

<img src="crates/app/assets/icon/teams-fast-256.png" alt="Rusty Teams logo" width="112">

# Rusty Teams

**A native Microsoft Teams client, written in Rust. Runs on Windows, Linux and macOS without admin approval.**

[![Rust](https://img.shields.io/badge/Rust-2024-dea584?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![GPUI](https://img.shields.io/badge/UI-GPUI-c4642d)](https://www.gpui.rs/)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-3b3b3b)](#platforms)
[![License: MIT](https://img.shields.io/badge/license-MIT-2ea043)](LICENSE)

[Features](#features) · [Fork features](#features-in-this-fork) · [Bug fixes](#bug-fixes-in-this-fork) · [Install](#install) · [How it works](#how-it-works) · [Upstream roadmap](ROADMAP.md)

<img src=".github/app-demo.png" alt="Rusty Teams" width="900">

</div>

> [!NOTE]
> Unofficial, not affiliated with Microsoft. It uses the same web APIs as the Teams web app, which can change at any time.

## This fork

This repository is a personal-use fork of [danieldaeschle/rusty-teams](https://github.com/danieldaeschle/rusty-teams). Day-to-day use happens here so fixes are available before upstream review finishes. Each change is offered upstream as its own pull request. Upstream does accept contributions; review and merge there have been slow, so this fork keeps shipping in the meantime.

Releases for this fork are built on GitHub when a `v*` tag is pushed. A tag that contains `-` is published as a pre-release. Download them from [Releases](https://github.com/notjames/rusty-teams/releases).

## Features in this fork

Features that exist only in this fork for now. Settings paths are shown for each item.

- **Shorter @mentions.** Settings → General → "Truncate last name in @mentions" shows only the first name.
- **Cache refresh.** Settings → General → "Cache refresh interval" (15 minutes to 24 hours; default 6 hours) and "Update cache on start" (default off).
- **Quit with `Ctrl+Q`.** Quits the whole app, including from inside text fields.
- **Read channel posts fold.** Settings → Appearance → "Auto-fold read channel posts" collapses read posts in Posts-style channels. Each post can still be folded or unfolded by hand.
- **One highlight color.** Settings → Appearance → "Input & unread highlight" sets the color used for the reply and channel input outline, the composer focus border, and unread post markers. Default is cobalt blue.
- **Theme file.** An optional `~/.config/rustyteams/theme.toml` overrides palette colors per shade. Run `--gen-theme-config` to write a commented sample, then use **Reload** under Settings → Appearance → "Custom theme file".

## Bug fixes in this fork

These are the call and navigation fixes that prompted the fork. They are in this tree and proposed upstream.

- **Screen share after the other side stops.** Teams re-offers the share line as rejected, sometimes with no `a=mid`. That used to make libwebrtc reject the whole renegotiation, so the next share failed. The rejected line now keeps a real mid, port 0, and `inactive`.
- **Incoming share that goes soft and stays soft.** A decoded share that drops to about half its size (for example 1152×744 to 576×372) is logged, and the client asks Teams for the higher layer again.
- **Channel links.** A `teams.microsoft.com` channel link opens that channel in the app.
- **Join on a running group-chat meeting.** The header Join button shows while a meeting is already going.
- **Late joiners and invites.** A participant whose roster version is behind the join answer still appears. An invite into a call that is already running stops ringing.

Fork-only features are listed under [Features in this fork](#features-in-this-fork).

## Install

Download the build for your platform from this fork's [Releases](https://github.com/notjames/rusty-teams/releases) and sign in with your work account. Upstream releases stay on [danieldaeschle/rusty-teams](https://github.com/danieldaeschle/rusty-teams/releases).

- Works in company tenants: no app registration, no admin consent. It uses the Teams web app your account may already use.
- Starts from a local cache, then syncs live over the Teams realtime socket.
- Never sees your password. The Microsoft session stays in the sign-in browser profile; Google Calendar refresh tokens go to the OS keyring.

Nightly builds of `main` are pre-releases tagged `v<next version>-nightly.<date>`. A nightly updates to newer nightlies and then to the next release.

## Features

**Chats and channels**

- Pin order, chat folders, hidden teams, Muted and Meeting chats sections
- Channel posts as in Teams: one card per post, latest replies, inline reply, posts with a subject
- Channel tabs, Shared tab, per-channel notifications
- Read receipts, typing indicator, presence, own status and status message
- Activity feed for messages, @mentions and reactions
- Offline full-text search, `Ctrl+K` switcher

**Messages and composer**

- Send, edit, delete, react, quote-reply, forward, save, pin, @mentions
- Images, files, link previews, GIFs, stickers, Adaptive Cards
- Rich text with Markdown shortcuts, emoji picker, `:thumbsup:`-style shortcodes
- Scheduled send (`Ctrl+Shift+Enter`), drafts survive a restart
- Teams keyboard shortcuts, `Ctrl+.` lists them all

**Calls and meetings**

- 1:1 and group calls, incoming call toast, missed calls in Activity
- Join meetings from their chat: lobby, roster, speaking indicator
- Video, screen sharing, background blur, live captions
- Organizer controls: admit, mute, pin, spotlight, remove
- Mini window while you read other chats

**Calendar**

- Outlook calendar, optionally merged with Google Calendar accounts

**Agents (MCP)**

- Local MCP server, off by default (Settings > MCP)
- Agents read the chats you allow and propose replies or reactions. You send them, agents never do.
- One-click setup for Claude Code, Codex CLI, Copilot CLI, VS Code and Cursor
- Hand a message to a coding-agent CLI from the message toolbar

**App**

- Automatic updates on Windows, opt-in on Linux
- Guest orgs: switch between your home and guest tenants, with unread counts
- Single instance, tray icon

After each call, a pseudonymized call report is saved to the app data folder `call-reports` (newest 30). Settings > Devices turns it off.

## Platforms

| | Windows | Linux | macOS |
|---|---|---|---|
| Download | `.exe` (x64, ARM64) | `.tar.gz`, AppImage, deb, rpm, Arch package, Flatpak | `.app` (Apple Silicon, macOS 14+) |
| Sign-in | Embedded WebView2 | Your browser, headless | Your browser, headless |
| Tray | Yes | StatusNotifierItem | Menu bar |
| Updates | Download in the background, restart when idle | Asks, when installed under `~/.local`. Flatpak does not check | Opens the release page |

<details>
<summary><b>Sign-in on Linux and macOS</b></summary>

- Uses your default browser if it is Chromium- or Firefox-based, else the first one installed: Chrome, Chromium, Edge, Brave, Helium, Vivaldi, Firefox, Zen, LibreWolf, Floorp.
- Settings > General > Teams session browser picks another one.
- The browser runs headless with its own profile and only shows a window when Teams asks you to sign in.
- `--endpoint` connects to a Chrome you started yourself.

</details>

<details>
<summary><b>Linux details</b></summary>

- **Install:** on first start the app offers to install itself to `~/.local/share/rusty-teams/teams` and add a menu entry. Settings > General can install, replace or remove it. A deb, rpm, Flatpak, Nix or AppImage install brings its own menu entry, so the app neither offers nor shows the install there; a copy installed before can still be removed.
- **Tray:** any StatusNotifierItem host, also from the Flatpak: KDE Plasma natively, GNOME with the AppIndicator extension, a Quickshell bar on Hyprland.
- **Window id:** `rusty-teams`, for window manager rules.
- **Screen sharing on Wayland:** uses the desktop ScreenCast portal (KDE, GNOME, Hyprland).
- **Runtime:** calls need glib.

</details>

<details>
<summary><b>Google Calendar</b></summary>

1. Settings > Calendar accounts > Connect Google.
2. Finish sign-in in the browser. If Google says the app is not verified, choose Advanced, then continue.
3. Pick the home calendar and optional extra calendars to write new meetings to.

Release builds include an OAuth client. To use your own, paste its client ID and secret on the same page. Local builds without a built-in client read `TEAMS_GOOGLE_CLIENT_ID` and `TEAMS_GOOGLE_CLIENT_SECRET`.

</details>

## How it works

Rusty Teams signs you in through a hidden Teams web page and borrows that page's tokens for its API calls.

```
+--------------------------- Rusty Teams (Rust) ---------------------------+
|  app        window: sidebar, conversation, composer, calls               |
|  app-state  session that window reads and writes                         |
|  core       sync engine and the draft model                              |
|  store      SQLite cache and search                                      |
|  calling    signaling and libwebrtc                                      |
|  graph      Microsoft Graph                                              |
|  chatsvc    realtime, pins, folders, receipts                            |
|  session    requests inside the Teams page                               |
|  mcp        local MCP server                                             |
+------------------------------------|-------------------------------------+
                                     | DevTools protocol (CDP)
+------------------------------------v-------------------------------------+
|  Hidden browser page on teams.cloud.microsoft, own profile               |
|  webview: WebView2 (Windows)   or   browser: Chrome with a debug port    |
+------------------------------------|-------------------------------------+
                                     | HTTPS with the page's own MSAL tokens
               Graph  |  chat service (ic3)  |  presence  |  Trouter socket
```

<details>
<summary><b>Sign-in and tokens</b></summary>

1. A hidden browser page loads Teams web with its own profile. On Windows this is WebView2, so single sign-on with the Windows account usually just works. On Linux, an identity broker on the session bus (Intune broker or Himmelblau) provides SSO, so device-based conditional access passes.
2. If Teams asks for a login, the login window shows itself. Afterwards the page stays parked in the background.
3. A small script (`crates/session/assets/fetch.js`) picks the matching token from the page's MSAL cache and refreshes it when needed.
4. Rust sends the requests itself and keeps access tokens in memory only, never logged. The Microsoft session persists in the sign-in browser profile: its MSAL cache is on disk and its cache-key cookie is kept for 90 days (`crates/session/src/msal_key.rs`). `TEAMS_PAGE_FETCH=1` sends everything through the page instead.
5. The Trouter socket is opened from Rust too, so the page can stay parked during a call.

Google Calendar refresh tokens use the OS keyring, keyed by account id; access tokens stay in memory. Existing plaintext Google tokens are removed from calendar metadata only after their keyring write succeeds. If the keyring is unavailable, the existing tokens remain in the private database and migration retries after restart. Inactive organizations keep their legacy plaintext tokens until that organization's calendar accounts are loaded. Connecting a Google account requires an available keyring.

</details>

<details>
<summary><b>Data flow</b></summary>

| Step | What happens |
|---|---|
| Start | The UI renders from the SQLite cache right away |
| Sync | `core` fetches chats and channels from Graph with delta queries, pins and folders from the chat service |
| Live | `chatsvc` keeps the Trouter socket open. An event only says "something changed", the content is then fetched fresh |
| Write | Sends, edits and reactions go out through Graph or the chat service, then the cache updates |
| Search | Local FTS5 index over cached messages |

</details>

<details>
<summary><b>Crates</b></summary>

| Crate | Job |
|---|---|
| `app` | GPUI desktop app, binary `teams` |
| `app-state` | Session the window reads and writes: chats, rows, call actions |
| `app-call-model` | Call window state: tiles, roster, stage, captions |
| `app-ui-kit` | Shared widgets: message text, layout, settings controls |
| `app-base` | Theme, formatting, diagnostics, images, updater |
| `agents` | Local coding-agent CLIs: profiles, actions, running a prompt |
| `core` | Sync engine, draft model, people ranking, cards |
| `store` | SQLite cache, migrations, search, image file cache |
| `calling` | Native calls: Teams signaling, SDP translation, libwebrtc audio and video |
| `mcp` | Local MCP server |
| `graph` | Typed Microsoft Graph client with batching and paging |
| `chatsvc` | Teams chat service: Trouter realtime, pins, folders, receipts |
| `session` | `Transport` trait, CDP session, in-page fetch |
| `webview` | Hidden WebView2 host (Windows only) |
| `browser` | Chrome lifecycle and watchdog for the CDP transport |
| `cli` | `teams-probe`, a read-only end-to-end check |

</details>

## Build from source

```bash
cargo run --release -p app
```

`cargo run -p app -- --demo` starts with demo data and no account.

<details>
<summary><b>Build dependencies and scripts</b></summary>

Linux needs clang 21+ (from [apt.llvm.org](https://apt.llvm.org) if your distro ships an older one), mold and these libraries:

```bash
sudo apt install clang mold sccache pkg-config libclang-dev libglib2.0-dev libfontconfig-dev \
  libasound2-dev libpulse-dev libva-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-dev \
  libxcb1-dev libxext-dev libxfixes-dev libxdamage-dev libxrandr-dev libxcomposite-dev \
  libwayland-dev libpipewire-0.3-dev
```

| Task | Command |
|---|---|
| Tests | `cargo test` |
| Windows `.exe` from WSL or Linux | `scripts/build-windows.sh crates/app teams` |
| macOS `.app` (Xcode CLT only) | `scripts/build-macos.sh crates/app teams` |
| Linux packages in `dist/release` (deb and rpm need [nfpm](https://nfpm.goreleaser.com)) | `packaging/linux/package.sh` |
| Against Chrome on a debug port | `cargo run -p app -- --endpoint http://127.0.0.1:9222` |

</details>

Contributing: see [CONTRIBUTING.md](CONTRIBUTING.md). [AGENTS.md](AGENTS.md) maps each area to its files.

## Roadmap

[ROADMAP.md](ROADMAP.md) is the **upstream** roadmap: feature parity with the Microsoft Teams desktop client, maintained by [danieldaeschle/rusty-teams](https://github.com/danieldaeschle/rusty-teams). This fork does not keep a separate roadmap. Fixes land here first and are sent upstream as pull requests.

## License

[MIT](LICENSE)

## Star History

<a href="https://www.star-history.com/?repos=danieldaeschle%2Frusty-teams&type=date&legend=bottom-right">
 <picture>
   <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=danieldaeschle/rusty-teams&type=date&theme=dark&legend=bottom-right" />
   <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/chart?repos=danieldaeschle/rusty-teams&type=date&legend=bottom-right" />
   <img alt="Star History Chart" src="https://api.star-history.com/chart?repos=danieldaeschle/rusty-teams&type=date&legend=bottom-right" />
 </picture>
</a>
