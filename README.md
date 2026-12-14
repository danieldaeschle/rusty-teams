<div align="center">

<img src="crates/app/assets/icon/teams-fast-256.png" alt="Rusty Teams logo" width="112">

# Rusty Teams

**A fast, native Microsoft Teams chat client. Written in Rust, rendered on the GPU. No admin approval needed.**

[![Rust](https://img.shields.io/badge/Rust-2024-dea584?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![GPUI](https://img.shields.io/badge/UI-GPUI-c4642d)](https://www.gpui.rs/)
[![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-3b3b3b)](#status)
[![License: MIT](https://img.shields.io/badge/license-MIT-2ea043)](LICENSE)

[Features](#features) · [Fork features](#features-in-this-fork) · [Bug fixes](#bug-fixes-in-this-fork) · [Quick start](#quick-start) · [How it works](#how-it-works) · [Upstream roadmap](ROADMAP.md)

<img src=".github/app-demo.png" alt="Rusty Teams" width="900">

</div>

> [!NOTE]
> Unofficial. Not affiliated with or endorsed by Microsoft. It uses the same web APIs as the Teams web app, which can change at any time.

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

## Why

| | Rusty Teams |
|---|---|
| 🏢 Works in company tenants | No app registration, no admin consent: it runs on the Teams web app your account is already allowed to use |
| ⚡ Starts instantly | Renders from a local SQLite cache before the network answers |
| 🔒 No tokens stored | Signs in through a real Teams web page; tokens are never written to disk |
| 📡 Live, no polling | Realtime socket pushes every change |
| 🔎 Offline search | Full-text index over your chats, `Ctrl+K` switcher |

## Features

**Chats and channels**
- Teams pin order, chat folders, hidden teams, Muted and Meeting chats sections
- Channel posts like Teams: one card per post, newest activity on top, last 3 replies, inline reply, new post with a subject, full conversation view
- Channel tabs and the Shared tab (library and files from posts), per-channel notifications
- Chat menu: pin, move to folder, mark as unread, mute, hide, leave
- Read receipts, typing indicator with faces, presence, unread jump
- Own status, status message and work location from the avatar menu; profile cards with org chart
- Activity bell: new messages, @mentions and reactions, kept for 14 days

**Messages**
- Send, edit, delete, react, quote-reply, @mentions
- Forward, copy link, save (Saved panel), pin to the chat banner, mark unread from here
- Inline images, file cards, link previews
- Adaptive Cards like Teams: tables, code blocks, badges, charts, date and time pickers, live refresh, task dialogs
- GIFs and stickers in messages
- Select and copy message text

**Composer**
- Rich text: format bar on selection, `Ctrl+B` / `Ctrl+I` / `Ctrl+U`, lists, quotes, code
- Markdown converts as you type or paste
- Picker with Emoji, GIF and Sticker tabs
- `:thumbsup:` and `:)` convert as you type, German aliases included
- Schedule send: right-click send or `Ctrl+Shift+Enter`
- Drafts and unsent messages survive a restart
- Keyboard like Teams: `Ctrl+1`..`4` panels and tabs, `Alt+Up` / `Alt+Down` next chat, call keys on `Ctrl+Shift+A/D/H/O/E/M/J`, `Ctrl+.` lists them all

**Calls**
- Test call to the Teams Echo bot from the avatar menu: native WebRTC audio, mute (`Ctrl+Shift+M`), device switching, mini window while you read other chats
- Phone button in 1:1 and group chat headers: callee tiles show Calling and Ringing, Cancel while ringing, notices like "Bea declined" or "No answer"
- Video and screen sharing: H264 tiles, shared screen on a stage (double click for full window, Esc back), camera and screen share buttons with a "You are sharing" banner. Linux needs glib at run time. On Wayland, sharing opens the desktop ScreenCast portal dialog, including on KDE, GNOME and Hyprland
- Incoming calls: topmost ring toast with Decline and Accept, ring tone, missed calls in Activity
- Join a running meeting from its chat (audio): roster tiles, speaking ring, lobby state, Leave or End meeting for the organizer
- After every call a pseudonymized test report (JSON and Markdown, newest 30) is saved to the app data folder `call-reports` without a notice; Settings > Devices switch
- Organizer controls: lobby banner with Admit and Deny, tile menu (pin, spotlight, mute, remove), Mute all, live captions overlay, camera background blur

**Agents (MCP)**
- Local MCP server at `http://127.0.0.1:40615/mcp`, off by default: Settings > MCP
- Agents read allowed chats, channels, meetings and transcripts (images, reactions, files and cards included, newest messages across chats), and propose replies with @mentions and images, or an emoji reaction
- A reply shows as a card above the composer: Send, Edit or Discard. A reaction shows as a note under the message: Accept or Discard. Agents never send
- One-click install for Claude Code, Codex CLI, Copilot CLI, VS Code and Cursor, Windows and WSL. WSL needs `networkingMode=mirrored`
- Delegate a message to a coding-agent CLI (Claude Code, Copilot, any CLI) from the hover toolbar: progress chip, Agents page, toast when it finishes, Open session

**Calendar (fork)**
- Outlook calendar as today, plus optional Google Calendar accounts (Settings > Calendar)
- Merge by iCal UID / Teams join URL; New meeting writes to the home calendar and optional extra targets
- Google OAuth Desktop (PKCE): set `TEAMS_GOOGLE_CLIENT_ID` and optionally `TEAMS_GOOGLE_CLIENT_SECRET` before Connect

**App**
- Dark theme, opens instantly from the cache
- Windows downloads a newer release quietly and restarts when idle. Linux under `~/.local` asks first. Other installs open the release page. Flatpak does not check.
- Single instance: a second start brings the window to the front
- Guest orgs: the avatar menu lists every org of your account (home and guest tenants) with unread counts; picking one restarts on it with its own cache. Messages from the other orgs show as toasts

## Status

| | Windows | Linux | macOS |
|---|---|---|---|
| Support | Main target | Supported | Supported |
| Sign-in | Embedded WebView2 | Your browser, headless | Your browser, headless |
| Download | `.exe` | `.tar.gz`, self-installs to the app menu | `.app` (Apple Silicon, macOS 14+) |
| Tray icon | Yes | StatusNotifierItem | Menu bar |
| Updates | Quiet download, idle restart | Asks when installed under `~/.local`; otherwise opens the release page | Opens the release page |

<details>
<summary><b>Sign-in on Linux and macOS</b></summary>

- Uses your default browser when it is Chromium- or Firefox-based, else the first one installed.
  - Chrome, Chromium, Edge, Brave, Helium, Vivaldi, Firefox, Zen, LibreWolf, Floorp
- Settings > General > Teams session browser picks another one.
- The browser runs headless with its own profile. It only shows a window when Teams asks you to sign in.
- `--endpoint` connects to a Chrome you started yourself.
- A built-in login without a browser is planned.

</details>

<details>
<summary><b>Linux details</b></summary>

- **Install:** on first start the app offers to install itself to `~/.local/share/rusty-teams/teams` and adds it to the application menu. Settings > General can install, replace or remove it.
- **Updates:** a release build installed under `~/.local` asks, then downloads and restarts. Other copies open the release page. Flatpak does not check.
- **Tray:** KDE Plasma natively, GNOME with the AppIndicator extension. "Show icon in the tray" plus "On close, keep the application running" keeps the app in the tray.
- **Window id:** `rusty-teams`, for window manager rules.
- **Emoji:** a bundled Noto Color Emoji font, so they look the same on every distro.

</details>

<details>
<summary><b>macOS details</b></summary>

- Screen share uses the ScreenCaptureKit system dialog.

</details>

Remaining gaps against the Teams desktop client are tracked on the [upstream roadmap](ROADMAP.md). That file is the original project's plan, not a list of work for this fork.

## Quick start

Download a build for your platform from this fork's [Releases](https://github.com/notjames/rusty-teams/releases) and sign in with your work account. Upstream releases stay on [danieldaeschle/rusty-teams](https://github.com/danieldaeschle/rusty-teams/releases).

Or build it yourself:

```bash
cargo run --release -p app
```

### Google Calendar (optional)

1. Settings > Calendar accounts > Connect Google.
2. Finish sign-in in the browser (if Google says the app is not verified, choose Advanced, then continue).
3. Choose the home calendar and optional dual-write targets.

Release builds bake in the project OAuth Desktop client, so those steps are enough when the client fields are empty. To use your own Desktop client, paste the client ID and client secret on that same page (the page has the short Google Cloud Console guide) and save. A saved pair is used instead of the built-in client and instead of `TEAMS_GOOGLE_CLIENT_ID` / `TEAMS_GOOGLE_CLIENT_SECRET`. Local builds without a built-in client stay Outlook-only until you save a pair or export those variables before `cargo run`:

```bash
export TEAMS_GOOGLE_CLIENT_ID="….apps.googleusercontent.com"
export TEAMS_GOOGLE_CLIENT_SECRET="…"
```

| Task | Command |
|---|---|
| Linux build needs clang 21+ (libwebrtc's hermetic libc++), mold (set in `.cargo/config.toml`) and the system libraries CI installs (`.github/actions/setup-linux`); sccache shares compiled deps across worktrees | `sudo apt install clang mold sccache pkg-config libclang-dev libglib2.0-dev libfontconfig-dev libasound2-dev libpulse-dev libva-dev libxkbcommon-dev libxkbcommon-x11-dev libx11-dev libxcb1-dev libxext-dev libxfixes-dev libxdamage-dev libxrandr-dev libxcomposite-dev libwayland-dev libpipewire-0.3-dev`, clang from [apt.llvm.org](https://apt.llvm.org) if the distro one is older than 21 |
| Against Chrome on a debug port | `cargo run -p app -- --endpoint http://127.0.0.1:9222` |
| Windows exe from WSL/Linux | `scripts/build-windows.sh crates/app teams` |
| macOS .app (Apple Silicon, macOS 14+), Xcode CLT only | `scripts/build-macos.sh crates/app teams` |
| Linux AppImage, deb, rpm and tar.gz in `dist/release` (needs [nfpm](https://nfpm.goreleaser.com) for deb/rpm) | `packaging/linux/package.sh` |
| Tests | `cargo test` |
| Headless screenshot (Xvfb, xdotool, xclip, mesa-vulkan-drivers) | `cargo build -p app && scripts/headless-shot.sh shot.png -- "mousemove 450 740" "click 1" "type hello"` |
| Layout sweep before every UI deploy: 8 screens at 640x480 and 1920x1080, PNGs in `target/layout-sweep` (look at each) | `cargo build -p app && scripts/layout-sweep.sh` |
| Layout guard: no overlapping or clipped elements, no negative offsets outside `widgets::corner_badge` | `cargo test -p app layout_guard` |

## How it works

Rusty Teams never sees your password and never stores a token.
It signs you in through a real Teams web page and lets that page make the API calls.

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

1. A hidden browser page loads Teams web with its own profile. On Windows this is WebView2, so single sign-on with the Windows account usually just works. On Linux with a Chromium browser, including the Flatpak, a sign-in of an account that an identity broker on the session bus holds (Microsoft's Intune broker or Himmelblau) carries the broker's SSO cookie, so device-based conditional access passes.
2. If Teams asks for a login, the login window shows itself. After that the page stays parked in the background.
3. Every API call is sent to that page over CDP. A small script (`crates/session/assets/fetch.js`) picks the matching token from the page's MSAL cache, refreshes it when needed, and runs the `fetch`.
4. The page only hands out access tokens. Rust sends the requests itself and keeps each token in memory until shortly before it expires, never stored or logged. Websocket exchanges and calls that need the app's cookies still run inside the page. `TEAMS_PAGE_FETCH=1` sends everything through the page again.
5. The Trouter socket is opened from Rust too, so the page can park even during a call.

</details>

<details>
<summary><b>Data flow</b></summary>

| Step | What happens |
|---|---|
| Start | The UI renders from the SQLite cache right away. A chat still syncing shows a progress line in its header. Skeleton bubbles only when the cache has no messages yet |
| Window | `app` draws. `app-state` holds the session on screen. `app-call-model` holds the call window |
| Sync | `core` fetches chats and channels from Graph with delta queries, pins and folders from the chat service |
| Live | `chatsvc` keeps the Trouter WebSocket open. An event only says "something changed", the content is then fetched fresh |
| Write | Sends, edits and reactions go out through Graph or the chat service, then the cache updates |
| Search | Local FTS5 index over cached messages, no server round trip |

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
| `mcp` | Local MCP server: read chats, propose a reply or a reaction |
| `graph` | Typed Microsoft Graph client with batching and paging |
| `chatsvc` | Teams chat service: Trouter realtime, pins, folders, receipts |
| `session` | `Transport` trait, CDP session, in-page fetch |
| `webview` | Hidden WebView2 host (Windows only) |
| `browser` | Chrome lifecycle and watchdog for the CDP transport |
| `cli` | `teams-probe`, a read-only end-to-end check |

</details>

<details>
<summary><b>Where a change lives</b></summary>

The same table is in `AGENTS.md`.

| Change | Files |
|---|---|
| Chat list, folders, pins | `crates/app/src/views/sidebar.rs`, state in `crates/app-state/src/sidebar_model.rs` |
| Messages, reactions, save and pin | `crates/app/src/views/conversation.rs`, rows in `crates/app-state/src/rows.rs`, reaction toolbar in `crates/app/src/views/message_actions.rs`, save/pin/forward in `crates/app-state/src/message_actions.rs`. Reaction requests are `set_reaction` in `crates/core/src/actions.rs` |
| Composer, formatting, drafts | `crates/app/src/views/composer.rs`, model `crates/core/src/draft.rs`, saved text `crates/store/src/drafts.rs`. The send request is `send_message` in `crates/core/src/actions.rs` |
| Sync, paging, hide, unread | `crates/core/src/engine.rs`, tests `crates/core/tests/engine.rs`, transport `crates/core/src/remote.rs` and `crates/chatsvc/` |
| Call window and media | `crates/app/src/views/call_view.rs` and the other `call_*.rs` files, state in `crates/app-call-model/`, actions in `crates/app-state/src/call/actions.rs`, media loop `drive` in `crates/calling/src/call/mod.rs` |
| Demo data | Chats in `crates/app-state/src/demo.rs`. Call scenes in `crates/app-call-model/src/demo.rs` and `demo_scene.rs`. Run `cargo run -p app -- --demo` |
| Layout overlap rules | `crates/app/src/layout_guard.rs`. Check with `cargo test -p app layout_guard` |

</details>

## Roadmap

[ROADMAP.md](ROADMAP.md) is the **upstream** roadmap: feature parity with the Microsoft Teams desktop client, maintained by [danieldaeschle/rusty-teams](https://github.com/danieldaeschle/rusty-teams). This fork does not keep a separate roadmap. Fixes land here first and are sent upstream as pull requests.

## License

[MIT](LICENSE)
