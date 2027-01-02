# Decisions

Short notes for choices that are easy to re-argue once more people (and agents) touch the repo. The GitHub issues say what we are building. `GUARDRAILS.md` says where we must match Teams. A decision record says why we picked one reasonable path over another.

Write one when a future contributor would otherwise have to guess. Skip one for a bugfix, a refactor, or anything `GUARDRAILS.md` already settles.

## How to add one

1. Copy `0000-template.md` to `NNNN-short-title.md`. Numbers start at `0001` and only go up.
2. Fill the frontmatter: `status`, `date` (YYYY-MM-DD). `status` starts as `proposed`. It becomes `accepted` when the pull request that introduces it is merged, unless the discussion says otherwise.
3. Write why you chose it, next to the choice. "Teams does it too" or "Firefox and VS Code do the same" is a good reason when it names the source. It lets others check the choice later instead of arguing it again.
4. One decision per file. If a later change replaces it, add a new ADR and set the old one to `status: superseded` and `superseded-by: NNNN-new-title.md`. Leave `superseded-by` empty or out otherwise. Do not rewrite history in place.

Statuses: `proposed`, `accepted`, `superseded`.

## Records

| | Decision |
|---|---|
| [0001](0001-dedicated-call-window.md) | Calls and meetings open in their own window |
| [0002](0002-optional-calendars-beside-outlook.md) | Optional calendars beside Outlook |
| [0003](0003-sign-in-through-a-browser-session.md) | Sign-in through a browser session |
| [0004](0004-match-teams-behavior-use-the-os-mechanism.md) | Match Teams behavior, use the OS mechanism |
| [0005](0005-screen-share-uses-the-system-picker.md) | Screen share uses the system picker |
| [0006](0006-mic-path-matches-browser-teams.md) | The mic path matches Teams in the browser |
| [0007](0007-local-agent-clis-beside-copilot.md) | Local agent CLIs sit beside Copilot |
| [0008](0008-product-ui-locale-en-de.md) | Product UI is English and German |
| [0009](0009-bundled-google-oauth-client.md) | Bundled Google OAuth Desktop client |
| [0010](0010-preferred-external-browser.md) | Preferred browser for links and Google OAuth |
| [0011](0011-calendar-event-peek.md) | Calendar events open as a Teams-like peek |
| [0012](0012-linux-close-to-tray-closes-the-window.md) | On Linux, close to tray closes the main window |
| [0013](0013-local-diagnostic-data-and-upstream-issues.md) | Local diagnostic data layout and upstream issues |
| [0014](0014-linux-installs-and-updates-itself.md) | The Linux binary installs and updates itself |
| [0015](0015-linux-desktop-toasts-use-freedesktop-notifications.md) | Linux desktop toasts use freedesktop Notifications |
| [0016](0016-calendar-week-start-and-time-scale-stay-local.md) | Calendar work hours go to the mailbox, week start and time scale stay local |
| [0017](0017-guest-orgs-switch-by-restart.md) | Guest orgs, one org per window, switch by restart |
| [0018](0018-regional-format-is-separate-from-the-app-language.md) | Regional format is separate from the app language |
| [0019](0019-caldav-app-password-and-keyring.md) | CalDAV with app password and OS keyring |
| [0020](0020-macos-tray-and-close-to-tray.md) | macOS tray and close-to-tray match Linux |
| [0021](0021-linux-packages.md) | Linux releases also ship an AppImage, a deb and an rpm |
| [0022](0022-linux-parks-the-idle-teams-tab.md) | Linux parks the idle Teams tab in a Chromium browser |
| [0023](0023-calendar-slot-selection-for-new-meetings.md) | Picking empty calendar slots for a new meeting |
| [0024](0024-google-oauth-client-in-settings.md) | A saved Google OAuth client in Settings overrides the built-in client |
| [0025](0025-personal-teams-path.md) | Refuse personal accounts on the work path until Teams Free (#169) |
| [0026](0026-linux-withdraws-notifications-of-read-chats.md) | Linux withdraws the notifications of a read chat from the desktop history |
| [0027](0027-mic-gain-and-noise-suppression-are-separate.md) | Mic gain and noise suppression are separate switches |
| [0028](0028-linux-sign-in-uses-the-identity-broker.md) | Linux sign-in uses the identity broker for the account it holds |
| [0029](0029-sign-out-removes-the-account-on-restart.md) | Sign out removes the account from the device on the next start |
| [0030](0030-accounts-run-side-by-side.md) | Accounts run side by side, one process per account |
| [0031](0031-teams-free-path.md) | Separate personal Teams Free path on teams.live.com (#169) |
| [0032](0032-data-folder-rustyteams.md) | The data folder is named RustyTeams; old folders move at start |
| [0033](0033-spell-check-dictionaries.md) | Spell check uses Hunspell dictionaries, from the system or downloaded |
| [0034](0034-os-sso-retry-after-consumer-refusal.md) | A refused consumer token retries OS single sign-on off once |
| [0035](0035-linux-windows-ask-for-client-decorations.md) | Linux windows ask for client decorations, call cards use the layer shell |
| [0036](0036-linux-tray-icon-is-a-symbolic-glyph.md) | The Linux tray icon is a symbolic glyph |
| [0037](0037-linux-call-follows-the-system-microphone-switch.md) | On Linux a call follows the system microphone switch |
| [0038](0038-in-app-video-clips-use-libmpv.md) | In-app video clips use libmpv, loaded at runtime |
| [0040](0040-chat-list-resync-follows-live-updates.md) | The chat list resync follows live updates |
| [0041](0041-guest-orgs-switch-in-place.md) | Guest orgs switch in place and stay loaded |
| [0042](0042-macos-parks-the-idle-teams-tab.md) | macOS parks the idle Teams tab too |
| [0043](0043-opus-sends-in-band-fec.md) | Our Opus encoder sends in-band FEC |
| [0044](0044-macos-reopens-playout-on-output-format-change.md) | macOS reopens the playout when the output format changes |
| [0045](0045-chromium-sign-in-browser-uses-a-debugging-pipe.md) | A Chromium sign-in browser talks DevTools over a pipe |
| [0046](0046-capture-hook-runs-gain-and-noise-suppression.md) | The capture hook runs gain control and noise suppression |
| [0047](0047-meeting-media-recovery.md) | Recover meeting media within the existing call |
| [0048](0048-switching-meetings.md) | Wait for local media hold before switching meetings |
| [0049](0049-prejoin-roster-lifetime.md) | Tie the meeting preview roster to the pending join |
| [0072](0072-editing-a-meeting-sends-only-the-changes.md) | Editing a meeting sends only the changes |
| [0050](0050-firefox-profile-exempts-teams-from-tracking-protection.md) | The Firefox profile exempts the Teams sites from tracking protection |
| [0051](0051-downloads-dialog-and-history.md) | Downloads dialog and saved-file history |
| [0052](0052-linux-ui-font-follows-the-desktop.md) | The Linux UI font follows the desktop |
| [0053](0053-linux-tray-icon-carries-the-presence.md) | The Linux tray icon carries the presence |
| [0054](0054-theme-files.md) | Theme files in the user config folder |
| [0055](0055-omarchy-theme-adapter.md) | Omarchy theme adapter |
| [0056](0056-agents-change-own-messages-through-review.md) | Agents change the user's own messages through the same review as reactions |
| [0057](0057-personal-handoff-carries-the-live-session.md) | The personal handoff carries the Teams Free session |
| [0058](0058-snap-profile-and-leftover-sign-out.md) | Snap Firefox keeps its profile under ~/snap; leftover holders defer only that profile |
| [0059](0059-linux-macos-sleep-the-idle-browser.md) | Linux and macOS stop the idle managed browser |
| [0060](0060-calendar-days-across-a-daylight-saving-switch.md) | Calendar days across a daylight saving switch |
| [0061](0061-room-suggestions-for-a-new-meeting.md) | Which rooms a new meeting suggests, and how all of them are listed |
| [0062](0062-partial-meeting-join-answer.md) | A meeting join answer that lists only the joiner is partial |
| [0063](0063-search-shows-local-results-first.md) | Search shows local results first, then takes Teams' order |
| [0065](0065-windows-call-follows-the-headset-mute-button.md) | On Windows a call follows the mute button of a USB headset |
| [0066](0066-away-after-is-a-local-choice.md) | The time before Away is a local choice, Never included |
| [0067](0067-the-idle-personal-page-gets-light.md) | The idle page of a personal account gets light |
| [0070](0070-merged-view-of-peoples-calendars.md) | People's calendars can share one grid |
| [0071](0071-mcp-file-attachments.md) | MCP drafts keep a snapshot of each attached file |
| [0075](0075-a-turned-off-everyone-stays-quiet.md) | An @everyone whose setting is Off stays quiet |
| [0076](0076-turn-off-all-notifications.md) | A switch to turn off all notifications |
| [0077](0077-prepare-the-meeting-join-in-the-preview.md) | Prepare the meeting join in the preview, connect media with the click |
| [0078](0078-windows-converts-call-audio-for-other-output-formats.md) | Windows converts the call audio for output formats WebRTC does not open |
| [0079](0079-gpu-compositor-recovery.md) | GPU camera compositor recovery, overlap serialization and observability |
| [0080](0080-at-most-12-candidates-in-a-direct-call.md) | A direct call sends at most 12 connection candidates |
| [0081](0081-new-meeting-options.md) | What the new meeting form sends when an option is left alone |
| [0082](0082-nightly-update-channel.md) | Nightly update channel follows the running build and never downgrades |
| [0083](0083-mcp-calendar-details-permission.md) | MCP calendar details have their own permission |
| [0084](0084-notifications-inside-the-app-window.md) | Notifications inside the app window |
| [0085](0085-one-end-for-every-screen-share.md) | Every screen share ends the same way |
| [0086](0086-call-video-is-requested-at-the-drawn-tile-size.md) | Call video is requested at the size of the drawn tile |
| [0087](0087-mcp-get-file-saves-attached-files.md) | MCP `get_file` saves attached files in a folder of the app |
| [0088](0088-a-guest-org-whose-cache-does-not-open.md) | A guest org whose cache does not open leaves the window as it is |
| [0089](0089-repeating-a-new-meeting.md) | How a new meeting repeats |
| [0090](0090-mcp-wait-quiet-seconds.md) | Quiet waiting in `wait_for_event` |
| [0091](0091-mcp-read-receipts.md) | Read receipts in `read_messages` |
| [0092](0092-dragging-a-meeting.md) | Dragging a meeting saves it like an edit |
| [0093](0093-mcp-image-path.md) | MCP `write_message.images` accepts a local file path |
| [0094](0094-printing-through-the-browser.md) | Printing goes through the browser |
| [0095](0095-mcp-presence.md) | Presence for members of an allowed chat |
| [0096](0096-the-teams-command.md) | The app's own executable is also a command line client |
| [0097](0097-mcp-scheduled-send.md) | Scheduled send through `write_message` |
| [0098](0098-mcp-follow-up.md) | Follow up after no reply through `follow_up` |
| [0099](0099-changes-of-group-chats-wait-for-the-user.md) | Changes of group chats by the command always wait for the user |
| [0100](0100-week-numbers.md) | The first day of the week picks how weeks are numbered |
| [0101](0101-second-time-zone.md) | One strip shows a second time zone for the whole week |
| [0102](0102-linux-pipewire-cameras-via-portal.md) | Linux PipeWire cameras via the XDG Camera portal |
| [0103](0103-headless-mode.md) | A start without a window for a computer that is always on |
| [0104](0104-reverse-proxy-host.md) | One extra host for the user's own proxy in front of MCP |
| [0105](0105-the-command-reads-while-the-app-is-closed.md) | The `teams` command reads what the app stored while it is closed |
| [0106](0106-appearance-settings-toml.md) | Appearance settings in one `settings.toml` for all accounts |
| [0107](0107-macos-typing-aids.md) | The compose box follows the typing aids of macOS |
| [0108](0108-chat-files-keep-their-name.md) | A chat file keeps its name when the name is taken |
| [0109](0109-voice-messages-from-the-compose-box.md) | Voice messages are recorded in the compose box |
| [0110](0110-threads-in-chats.md) | Threads in chats use the thread pane of the channels |
| [0111](0111-windows-setup-program.md) | Windows gets a setup program per user, made with Inno Setup |
| [0112](0112-meeting-options-before-the-meeting-exists.md) | Options of a new meeting are set right after it is created |
| [0113](0113-camera-background-on-the-gpu-on-windows.md) | The camera background is composed on the GPU on Windows too |
| [0114](0114-macos-stereo-recording-buffer.md) | macOS recording tells the converter the true size of its buffer |
| [0115](0115-keep-sleepy-graphics-cards-awake.md) | On Windows the app keeps a graphics card awake that wakes up slowly |
| [0117](0117-noise-suppression-on-incoming-voices.md) | A setting removes background noise from the voices you hear |
| [0118](0118-more-bits-for-the-voice-on-a-good-connection.md) | The voice gets 64 kbit/s while the connection is good, 48 otherwise |
| [0119](0119-documents-in-the-main-window.md) | Office files and PDFs open in SharePoint's page inside the main window |
| [0120](0120-the-day-stands-beside-the-time.md) | The day of a past message stands beside its time in the bubble |
| [0121](0121-mcp-attachment-folders.md) | Allow automatic sends from selected folders |
| [0122](0122-linux-package-repositories.md) | Linux packages update through signed repositories next to the site |
| [0123](0123-app-dialogs-in-the-main-window.md) | App dialogs with a web page open inside the main window |
| [0124](0124-flatpak-release-notice.md) | Single-file Flatpak bundles check releases and open the release page |
| [0125](0125-the-repository-can-move.md) | The app finds its releases by repository number, so the repository can move |
| [0126](0126-manage-access-direct-grants.md) | Manage access changes only verified direct grants |
| [0130](0130-mcp-event-types.md) | An agent names the events it waits for; edits, deletions, own and late messages are new ones |
| [0131](0131-mcp-connection-event.md) | Agents hear of a lost connection and get the messages they missed |
| [0132](0132-event-watch-goes-on-and-ends.md) | `event watch` goes on from a cursor and can end after an event |
| [0133](0133-several-accounts-in-one-window.md) | One window for several accounts |
| [0134](0134-the-storyline-tab-signs-in-to-engage.md) | The Storyline tab signs in to Viva Engage and to nothing else |
| [0135](0135-camera-background-on-the-gpu-on-macos.md) | The camera background is composed on the GPU on macOS too |
| [0136](0136-mirrored-interface.md) | The interface is turned around in GPUI, not in every view |
| [0137](0137-green-screen-falls-back-to-the-model.md) | Without the green screen in the picture, the model finds the person |
| [0138](0138-organization-view-reads-the-profile-cache.md) | The Organization view reads the profile cache and follows the Teams card layout |
| [0139](0139-content-from-camera.md) | The app finds and cleans up a whiteboard in front of the camera with plain image processing |
| [0140](0140-which-alerts-go-to-the-system.md) | Which alerts go to the system on macOS and Windows |
| [0141](0141-macos-sign-in-with-webkit.md) | On macOS the sign-in and the hidden Teams page can run inside the app with WebKit, without a browser |
| [0142](0142-video-clips-are-uploaded-when-added.md) | A recorded video clip is uploaded when it is added to the message |
| [0143](0143-messages-of-left-chats-go-from-the-computer.md) | The messages of a chat the user is no longer in are deleted here, and deleted text is overwritten |
| [0144](0144-a-new-chat-window-becomes-the-chat.md) | A chat started in a new window stays in that window, and the main window stays as it is |
| [0145](0145-contacts-come-from-the-address-book-of-teams.md) | The contacts come from the address book of Teams, with favorites and categories; categories open in a dialog |
| [0146](0146-agent-access-for-every-account.md) | Each account in the window has agent access of its own, off at first |
| [0147](0147-the-whiteboard-opens-inside-the-app-on-windows.md) | A whiteboard stands in the call window and the meeting chat on Windows and can be shared from there; Linux and macOS open it in the browser |
| [0148](0148-your-apps-stand-in-the-app-bar.md) | The app bar shows the pinned apps of the account and the others under "More apps"; their pages open in the window on Windows, in the browser elsewhere |
| [0149](0149-apps-of-a-meeting-open-beside-the-stage.md) | "Apps" in a meeting lists the apps of its chat that have a page for the side panel; it opens there on Windows, in the browser elsewhere |
| [0150](0150-tabs-of-apps.md) | "+" in a chat offers apps too: the page of the app asks what the tab shows, and an app is added only after "Add"; Windows only |
| [0151](0151-personal-tokens-in-the-app.md) | The access tokens of a personal account may be in the memory of the app, so that its browser can sleep; the refresh token stays in the page |
| [0152](0152-agent-source-without-gpui.md) | What agents read and change lives in a crate without GPUI; what it needs from the app comes through a trait |

Records `0001` to `0021` are the decisions already shipped. `0024` to `0031` and `0033` are proposed. `0027` supersedes `0006`. `0041` is proposed to supersede `0017`. `0032` replaces the "no rename" line of `0013`. `0042` extends `0022` to macOS. `0059` stops the idle managed browser after parking. `0045` changes how `0003` talks to a Chromium browser. `0046` replaces the device track processing of `0027`. `0053` is proposed to supersede `0036`. `0001` follows Daniel's call-window note in `GUARDRAILS.md`. `0025` and `0031` are proposed for [#169](https://github.com/danieldaeschle/rusty-teams/issues/169).
