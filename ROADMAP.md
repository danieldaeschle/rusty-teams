# Roadmap

Feature parity with the Microsoft Teams desktop client.

**Parity: 87 %** (104 done, 26 partial, 4 missing of 134). Partial counts half.

## By area

| Area | Parity | Done | Partial | Missing |
|---|---|---|---|---|
| [Sign-in and app](#sign-in-and-app) | 94 % | 7 | 1 | 0 |
| [Chat list](#chat-list) | 100 % | 10 | 0 | 0 |
| [Reading](#reading) | 98 % | 19 | 1 | 0 |
| [Writing](#writing) | 100 % | 15 | 0 | 0 |
| [Message actions](#message-actions) | 100 % | 5 | 0 | 0 |
| [Channels](#channels) | 100 % | 7 | 0 | 0 |
| [Notifications](#notifications) | 100 % | 9 | 0 | 0 |
| [Search and navigation](#search-and-navigation) | 94 % | 8 | 1 | 0 |
| [Presence and people](#presence-and-people) | 100 % | 4 | 0 | 0 |
| [Look and settings](#look-and-settings) | 100 % | 5 | 0 | 0 |
| [Calls and meetings](#calls-and-meetings) | 65 % | 17 | 22 | 4 |

## Next

| # | Feature | Note |
|---|---|---|
| 1 | Incoming and 1:1 calls with a second person | Built, not yet rung live |

## Sign-in and app

| Feature | State | Note |
|---|---|---|
| Sign in on Windows through embedded WebView2, single sign-on | Done |  |
| Start from the local cache, no spinner | Done |  |
| Updates | Done | Windows downloads quietly and restarts when idle and not in a call. Linux under `~/.local` asks first. Other installs open the release page. Flatpak does not check |
| Tray icon, close to tray | Done | Linux: StatusNotifierItem (KDE, GNOME with AppIndicator, other hosts such as a Quickshell bar on Hyprland), Flatpak included. macOS: menu-bar via `tray-icon`, same close-to-tray path as Linux. Windows: `tray-icon` |
| Linux install and menu entry | Done | Offers to install itself to `~/.local/share/rusty-teams` with a `.desktop` entry (Settings > General to install, replace, remove or ask again); the Teams icon is downloaded from Microsoft, not shipped. That copy updates itself after asking. Other Linux installs open the release page. Flatpak does not check |
| Sign in on Linux without starting Chrome by hand | Done | The app starts the browser picked in Settings > General (Automatic: the default browser when it is supported, else the first installed of Chrome, Chromium, Edge, Brave, Brave Origin, Helium, Vivaldi) headless with its own profile, shows the window for the login and hides it again afterwards; a watchdog restarts a dead or hung browser |
| Single sign-on through the device on Linux | Partial | With Microsoft's Intune broker or Himmelblau on the session bus, the sign-in of the account the broker holds carries its device cookie, so conditional access that requires a registered or compliant device lets it through (ADR 0028). Chromium browsers only, Flatpak included; not with Firefox |
| Single instance, second start brings the window to front | Done | `teams --open-conversation <id>` opens that chat or channel in the running app |
| Sign in on macOS without starting Chrome by hand | Done | Same managed browser as on Linux, profile in Application Support. Takes the first of Chrome, Chromium, Edge, Brave, Brave Origin, Helium, Vivaldi; checked live with Helium |
| Sign in with a Firefox browser | Partial | Firefox, Zen, LibreWolf or Floorp over WebDriver BiDi. Settings > General > Teams session browser picks the browser; Automatic takes the default browser when it is supported, else the first installed; own profile `rusty-teams-firefox` (ADR 0003). Checked live with Zen 1.24 on macOS: headless start, login window and back, page scripts and bindings, restart after a crashed app run. A full Teams sign-in and Linux not run yet |
| Guest orgs (one account, several tenants) | Partial | Account menu lists the orgs, the open one checked; picking another restarts on it with its own cache (ADR 0017). Orgs that are not open stay live: toast per new chat message from others, count of chats with new messages in the menu, click switches and opens the message. Guest org sync checked live; the background toast not run live yet. Calls stay on the home tenant; Outlook calendar is unavailable for a guest |
| Sign out | Partial | Account card, top right as in Teams. Asks, hangs up a call, restarts and removes the session and the account's caches from the device before the sign-in shows (ADR 0029). The removal is checked on Linux with a test data folder; a live sign-out and Windows and macOS not run yet |
| Several accounts side by side | Partial | `teams --account <name>` runs another Microsoft account as its own instance: own data, sign-in browser profile and port, window, tray icon and autostart entry, the account named in the title bar (ADR 0030). Started from the command line or a launcher; no account picker in the app yet. Windows not run |

## Chat list

| Feature | State | Note |
|---|---|---|
| Chats and channels in one list | Done | "Teams and channels" closes like the other sections, also with Collapse all sections. Kept on this computer; Teams web forgets it when you leave Chat |
| Pinned chats, synced with Teams | Done |  |
| Chat folders (custom sections), move by menu or drag | Done |  |
| Hidden teams | Done |  |
| Unread bold, unread count, mention marker | Done |  |
| New chat: 1:1 and group with title | Done |  |
| Mark as unread | Done | Keeps the open chat unread until you switch |
| Mute chat | Done | Synced with Teams, muted rows stay in place with a bell |
| Hide chat, leave chat | Done | Hide has Undo; leave only for group chats, with a confirmation |
| Muted and Meeting chat sections | Done | Own sections like Teams, 5 chats plus See more, switches in the avatar menu under Chat list (synced with Teams settings), collapse synced with Teams |

## Reading

| Feature | State | Note |
|---|---|---|
| Text formatting: bold, italic, strike, underline, headings, links | Done |  |
| Code: inline pill, block with language, copy and syntax colors | Done |  |
| Lists: nested, numbered with start | Done |  |
| Tables, rules, block quotes, highlight and text color | Done |  |
| Superscript, subscript, font size | Done | Real size and baseline shift; Teams sizes xx-small 9px, x-large 24px |
| Quotes and replies | Done |  |
| Reactions shown | Done |  |
| Edited and deleted markers | Done |  |
| Messages that mention you | Done | Your name in red, a red outline around the bubble and a red @ beside it; posts and replies in a channel get the name and the @ |
| Inline images | Done |  |
| File cards | Done |  |
| Load older messages on scroll | Done |  |
| Unread jump with New divider | Done |  |
| Read receipts | Done |  |
| Select and copy message text | Done |  |
| Adaptive Cards | Done | Schema 1.6 plus Teams extras: all elements incl. Table, CodeBlock, Badge, Icon, Rating, Carousel, Media and charts; all inputs with date and time pickers, live validation and Data.Query typeahead; all actions incl. overflow menu; Universal Actions auto refresh. URL task dialogs run in a hosted window on Windows, in the browser on Linux. Not yet: message-level carousel layout, chart tooltips |
| Typing indicator | Done | Shows who types as avatars above the composer (names on hover) and in the list preview; sends your own typing |
| Link previews | Done | One card per message from the chat service |
| Loop components | Partial | Card that opens the component in the browser; no inline editing |
| Copilot pane in a chat | Done | Summarize, open items, decisions and own questions with the chat as context; needs a Microsoft 365 Copilot licence |
| Translate a message | Done | Menu item on every message; offer line under foreign messages (Translate, Never translate language); See original toggle; auto-translate; settings under the avatar menu > Translation, synced with Teams |

## Writing

| Feature | State | Note |
|---|---|---|
| Send, multi-line, Enter sends | Done |  |
| Markdown while typing: bold, code, lists, links | Done | Converts as you type or paste; Backspace or Ctrl+Z brings the raw text back |
| Quote-reply (Alt+R) | Done |  |
| @mentions with people search | Done |  |
| Emoji by colon code, English and German aliases | Done |  |
| Edit own message | Done | From the menu or Up arrow in an empty composer |
| Delete own message | Done |  |
| React to a message | Done | Hover bar, emoji picker, click a chip to toggle |
| Emoji picker | Done | For reactions and in the composer |
| Formatting toolbar, Ctrl+B and Ctrl+I | Done | Bar over a selection; Ctrl+U, Ctrl+Shift+X/C, Ctrl+K link; lists, quote, code block; superscript, subscript (Ctrl+Shift+= / Ctrl+=) and Small/Large shown at real size while typing |
| Attach a file, paste or drag an image | Done | Images sit in the text at the cursor as a large preview and send at that spot; files via OneDrive or the channel's Files |
| Write with Copilot | Done | Rewrite, Proofread, Adjust in the composer like Teams; chats only, needs a Microsoft 365 Copilot licence |
| GIFs and stickers | Done | Show and send; composer picker with Emoji, GIF and Sticker tabs; GIF search needs the org to allow it |
| Schedule send | Done | Server-side, Teams delivers. Text, formatting, mentions, quotes, pictures and files |
| Unsent messages survive a restart | Done | Sends are saved before they go out and resent on start without duplicates; failed ones keep Retry and Delete. Drafts are kept per chat and show as "Draft:" in the list; attached files stay with their chat until the app closes |

## Message actions

| Feature | State | Note |
|---|---|---|
| Forward a message | Done | Dialog with chat and channel search, optional comment, "Forwarded" header on received forwards |
| Copy link to a message | Done | Teams deep link to the clipboard |
| Save a message, saved list | Done | Bookmark mark on saved messages, Saved panel next to the bell, synced with Teams |
| Pin a message in a chat | Done | Banner under the chat header, several pins cycle, unpin from the banner. Chats only |
| Mark as unread from a message | Done | Unread from the chosen message on |

## Channels

| Feature | State | Note |
|---|---|---|
| Teams and channels tree | Done |  |
| Posts feed, open a conversation, reply | Done | Newest activity on top, inline reply in the card |
| New post with subject | Done | Subject is stored with the message |
| Post cards like Teams | Done | One card per post: root and the last 3 replies |
| Follow a channel, per-channel notifications | Done | Right-click > Notifications: banner and activity, activity only, off, include thread replies; synced with Teams; bell icons in the sidebar |
| Channel tabs: tab bar, website and app tabs | Done | Posts, Shared, then the channel's tabs with overflow; website tabs embedded on Windows (WebView2), browser on Linux; app tabs open in Teams web |
| Files tab | Done | "Shared" like Teams: In library (folders, upload, drag and drop, new folder, open in SharePoint) and In messages (files and links from posts) |

## Notifications

| Feature | State | Note |
|---|---|---|
| Desktop toast, click opens the chat at the message | Done |  |
| Reply and Mark as read in the toast | Done |  |
| Sound, red taskbar badge, taskbar flash on new messages | Done |  |
| Quiet during Do not disturb, Focus Assist, calls | Done |  |
| Mentions-only mode, preview off | Done |  |
| Stack of 3, queue, Hide all, fade-out | Done |  |
| Muted chats stay quiet | Done | Toast, sound and taskbar badge only for @mentions |
| Mute notifications during calls and meetings | Done | Settings > Notifications switch, default off; message toasts and sounds stay away while a call is active, call rings still show |
| Notifications on Linux | Done | Message and ring sounds; desktop toasts via `org.freedesktop.Notifications` (same actions as the Windows card; shell history and desktop Do not disturb when the daemon supports them) |

## Search and navigation

| Feature | State | Note |
|---|---|---|
| Ctrl+K switcher over chats, channels, people | Done |  |
| Search dropdown with people, suggestions and the sections of Teams | Done | Recent searches come from Teams; meetings are missing |
| Search results page with tabs and filters | Partial | All, Messages, Files, People, Channels, Group chats. Messages by type, place, person, date (four ranges, or own dates from a From and a To field, as in Find in chat), mentions, attachments, without apps and bots. Missing: Meetings and Images tabs (#1294) |
| Full-text search over cached messages | Done |  |
| Jump to a message from search | Done |  |
| Server search over the full history like Teams | Done | Ctrl+K palette and the title bar search dropdown merge Substrate hits (typeahead, people, messages) with the local index; Find in chat and channel query the server |
| Esc closes the open conversation or editor | Done | Back to the channel keeps the feed position |
| Back and Forward through visited places | Done | Arrows in the title bar, mouse side buttons, Alt+Left / Alt+Right (Cmd+[ / Cmd+] on macOS). Per window: rail tab, open chat or channel, open channel thread; at most 50, places that are gone are skipped. Saved, drafts, mentions, a new chat and Manage team are not places: Back closes them first. Dialogs block a step |
| Keyboard shortcuts like Teams | Done | Ctrl+1 Activity, 2 Chats, 3 Channels, 4 Saved; Alt+Up/Down previous and next chat or channel in the visible list, also while typing; calls Ctrl+Shift+A accept, D decline, H hang up, O camera, E share menu, K raise hand, Y lobby, M mute, J join from a meeting reminder, Space held with Ctrl to talk while muted, F11 full screen, Alt+Shift+A / V start an audio / video call in the open chat; Ctrl+. lists all shortcuts. Ctrl+5..9 not used |

## Presence and people

| Feature | State | Note |
|---|---|---|
| Presence dots (live push) | Done |  |
| Last known presence at start | Done |  |
| Set own status and status message | Done | Avatar menu like Teams: 6 states with duration, reset, status message with clear-after and "show when people message me", work location Office or Remote for today |
| Profile card | Done | Click a name, avatar or mention: presence, status message or out of office, work location, local time, contact, manager and direct reports; Chat, Email, Copy email |

## Look and settings

| Feature | State | Note |
|---|---|---|
| Dark theme | Done |  |
| Notification settings | Done |  |
| Light theme, follow system theme | Done | Follow OS, Light, Dark, High contrast |
| UI scale | Done | Ctrl+= / Ctrl+- / Ctrl+0, 50-400 %, also in the status menu |
| UI language | Done | English, German, French, Spanish, Italian, Dutch, Polish and Brazilian Portuguese; follows the OS by default. A key missing from a language shows in English |

## Calls and meetings

| Feature | State | Note |
|---|---|---|
| Test call (Echo bot) | Done | Native libwebrtc audio, call view, mini window, mute, devices |
| Call test report | Done | After every call a pseudonymized JSON and Markdown report lands in the app data folder `call-reports` (newest 30): timeline, SDP summary, stats every 2 s as min / max / last, features used with result, notices, end reason. People, e-mails, phone numbers, ids, URL queries, IPs, ICE credentials, fingerprints and chat text never reach the file. Toast "Test report saved" with Open folder; Settings > Devices switch, default on. Demo calls write one too |
| Incoming call: ring, accept, decline | Partial | Ring toast, ring tone, also on a second device picked as "Secondary ringer" in Settings > Devices, missed call in Activity, registrar endpoint, attach + accept. Built from the Teams code, not yet rung by a second person |
| 1:1 and group calls | Partial | Phone button, Calling and Ringing tiles, end notices, direct to mixer renegotiation. Not yet tried with a second person |
| Join a meeting from a chat | Done | Join button from the live meeting state, joins muted, roster tiles, lobby, Leave and End meeting. Audio only. Live at engine level with up to 9 anonymous guests: roster, lobby, audio both ways, End meeting. The chat Join button itself not driven live |
| Screen share on Wayland and macOS | Done | System picker: desktop ScreenCast portal on Wayland, ScreenCaptureKit on macOS |
| Video and screen sharing | Done | Send and receive over libwebrtc H264, source requests through `applyChannelParameters`, stage, strip, self view, share banner. Live with guests: camera and screen received (screen 1280x720), own camera and screen decoded by a guest |
| Meeting extras | Done | Share menu switch "Include computer sound" (remembered, mixed into the one audio track with the mic, own playback excluded on Windows 10 build 20348+ and macOS 14.2+), raise hand with a badge (place in the queue up to 20 and a hand) and a yellow outline on the tile, lower hand and Lower all hands for organizers, reactions on the sender's tile for 3 s, meeting chat in a side panel below the call controls (320 px, drag the edge wider, up to 80 % of the call) with unread badge. Live with guests: hands raised and lowered (one and all), reactions both ways, meeting chat both ways. "Include computer sound" not checked live |
| Organizer controls | Done | Amber lobby banner with View (Admit, Deny per person) and Admit all, tile menu (right-click or "..." on hover): Pin for me, Spotlight for everyone, Mute, Lower hand, Remove from meeting with a confirm dialog, "..." controls menu with Mute all. Live with guests: admit, deny, Admit all (admits each waiting person; the service's admitAll leaves anonymous guests waiting), spotlight on and off, mute, Mute all (`specified` scope; `all` mutes nobody), lower hand, remove |
| People panel, roles, lock, invite | Done | People button before chat opens the side panel (closes the chat): "People (N)" with Invite and "...", lobby with Admit / Deny / Admit all, raised hands in queue order, groups Organizers / Presenters / Attendees once an attendee is there, otherwise one list "In this meeting" ("In this call" in 1:1 and group calls), role line only for the organizer, row "..." with Pin, Spotlight, Mute, Disable / Allow mic and camera, Make presenter / attendee, Remove. "..." menu: Mute all, Lock / Unlock meeting ("Locked" chip, banner for organizers), mic and camera off for attendees, Add people (1:1). Invite adds a person to the running meeting or group call; in a 1:1 call it creates a group chat and escalates. Live with guests: make attendee, lock (a new guest sees "This meeting is locked") and unlock, block and allow mic and camera per attendee, mic and camera off for all attendees with a per-person release. Invite not run live (nobody real may be invited) |
| Meeting options | Done | Organizer "..." > Meeting options: lobby bypass, who can present, attendee mic and camera, meeting chat (On / In-meeting only / Off), reactions, record automatically. Reads and writes the `meetings/v1/options` service from the captured shapes, one request per changed option, errors inline. Also from the New meeting form: options nobody touched say Default, picked ones are written right after the meeting is created (ADR 0112, live with a work account). Read, written and restored live in a Meet now meeting |
| Live captions | Done | "..." > Turn on live captions: recorder bot joins, start command with a skype token, captions arrive on the SCTP data channel (data id 3), 2-line overlay with bold speaker that fades after 4 s. "Captions settings": spoken language (`setLanguage`), size S/M/L, position bottom/top (size and position remembered). "Show transcript": side panel with the whole call (speaker, mm:ss, text), search, Jump to latest. Message framing and parsing from the Teams code; Live with speech from guests: captions with speaker names, `setLanguage` switches recognition. Overlay and panel not checked live |
| Backgrounds | Partial | Camera menu Background: None / Blur / Microsoft's default images / "Add image..." (remembered). The image list and thumbnails are fetched at runtime into the app data folder, nothing of Microsoft's ships with the app; the picture is cover-scaled behind the same segmentation mask (checked with a synthetic mask, demo with generated pictures, the CDN download only through `meet_now --background`). On-device MediaPipe selfie segmentation through tract (Apache-2.0 model, 11 ms per 640x360 frame in a release build), edge feathering, self view shows the result. Checked with a still photo and synthetic frames; not yet on a real camera |
| Camera effects | Partial | Camera menu "Effects" and Settings > Devices: Mirror my video (self view and camera test only, default on), Auto framing, Adjust brightness, Soft focus (Low / Medium / High in Settings). Framing, brightness and soft focus run on the send path, so others see them; one segmentation mask per frame is shared with the background. Crop planner, gamma and blend are unit tested; not yet checked on a real camera |
| Video calls (1:1 and incoming) | Partial | Camera button in 1:1 calls renegotiates a video line on the same peer connection (modalities Audio and Video), incoming video ring toast with Decline / Audio / Video, accept with video answers the video line sending, accept with audio receive-only. Offer and answer built from the Teams code and unit tested at SDP level; needs a second person |
| Recording | Done | Organizer "..." > Record and transcribe: Start recording, Record audio only, Start transcription only; Stop recording / Stop transcription / Stop both (confirm) through the recorder bot; header chip red "Recording" / "Recording audio" or blue "Transcribing" for everyone from the meeting state, consent notice that keeps mic and camera off until OK, then the mic is as the user last chose, unless the organizer muted it or does not allow it, the call is on hold or it reconnected meanwhile. Bodies unit tested; video, audio only, transcription only and every stop variant run live; a stop sent while the recorder still settles is retried. Consent needs a tenant with the policy on |
| Meeting recap tab | Partial | Recap in meeting chats with a recording: occurrence picker, recording card (duration, Audio only, expiry amber under 7 days), Play in the browser, Download with save dialog and percent, organizer Delete with confirm, searchable read-only transcript with .vtt and .docx download, attendance (muted note when the tenant has reports off), files shared in the chat. Parsing and expiry unit tested, demo checked; occurrences, details and delete run live against real recordings. Transcription-only sessions (item media source `Transcript`) show the transcript without a recording card. "Audio only" comes from the chat event (`videoContent="CurtainOnly"`), with the video size check as fallback. Both signals read live on real recordings, fixtures unit tested; the transcript-only path was not run live |
| Hold, resume, transfer | Partial | 1:1 "..." > Hold renegotiates every line inactive, "On hold" view with Resume, "You're on hold" when the other side holds, Transfer... person picker with Transfer now (blind) and Consult first (second call, first held, Transfer now). Needs a second person; redirect and park not built |
| Mic sensitivity, noise suppression, music mode | Partial | Mic menu and Settings > Devices, as in Teams: "Automatically adjust mic sensitivity" and "Noise suppression" are separate switches (ADR 0027). Everything but Music mode runs on the platform device track on every desktop OS with WebRTC echo cancellation; the capture hook adds gain control (WebRTC AGC2) and noise suppression (DeepFilterNet) as the switches say, and when it runs over its frame budget, WebRTC noise suppression takes over for the call. Music mode runs a cpal mic through our own chain with echo cancellation only. Only "Background noise only", no "Voice isolation". Linux noise suppression live-tested in a real call. Beyond Teams, off by default: "Noise suppression for incoming voices" in Settings > Devices filters the voices you hear (ADR 0117) |
| Push to talk | Partial | Hold Ctrl+Space while muted to talk, release to mute; main window focused, not inside text fields; hint chip on the stage. Unit tested, not tried on the Windows build |
| Breakout rooms (participant) | Partial | Move message from the participant update or the replacement invite: notice "Moving you to <room>", leave and join the room, "Return to main meeting" in the header, a closed room goes back to the main meeting. Parsing unit tested; needs an organizer who moves people |
| Call health and encryption | Partial | Header shows signal bars and a shield; click opens "Call health" with loss, round trip, jitter, bitrate, "Secured by Teams encryption", DTLS-SRTP cipher and media path (direct or via Microsoft media server). Unstable network banner with "Turn off incoming video", overloaded computer banner with "Turn off effects". Thresholds unit tested; not yet seen on a bad live network |
| View and layout | Partial | "View" button between share and "...": Gallery (up to 3x3 of 16:9 tiles, "+N" tile with a pin list; visible tiles only swap after 2 s of speech, one swap per 5 s), Speaker (stage plus filmstrip of up to 6), Focus on content (only while someone shares), Hide people without video with a count chip, Hide me / Show me, Chat bubbles, Full screen (F11, controls hide after 3 s). Choice, Hide people without video and Chat bubbles are remembered. Checked with the demo gallery scene only; not yet in a large live meeting |
| Gallery video slots | Done | Meetings offer 9 receive lines (mids 2-10, share on 11), so a 3x3 gallery shows up to 9 live videos. The mixer accepts the offer (self-only Meet now, live). Only visible tiles get a slot: "+N" people and people hidden by "Hide people without video" are not requested. Each tile asks for the size it is drawn at (max-fs 920, 3600 or 8160, the last only with the 1080p setting), filmstrip and strip tiles for 920. Live with nine guests: all nine slots decode; a stage request lifts the sender to 1280x720 |
| Sharing tools | Partial | Received share: Ctrl+wheel zoom 1x-4x around the pointer, drag to pan, Alt+Shift+Plus / Minus / 0, "250%" chip resets; draggable divider (strip 160-400 px, remembered); "Pop out" opens the content in its own window, closing it returns it. Share menu: "Optimize for motion" (30 fps cap; off = 15 fps cap; both keep full resolution) and "Show me over my content" (camera cut-out bottom right, 22 % wide, rounded; skipped without a mask). Linux: red border windows ignore the mouse on X11. Checked in the demo and unit tests; not yet live with a second person |
| Whiteboard | Partial | Stage shows "<name> is sharing a whiteboard" with Open in browser, "..." > Whiteboard opens the meeting's board. State parsing unit tested; the share callback link is registered on join but not yet seen live |
| Call history | Done | Calls tab (Ctrl+5) from the Teams call log: avatar, name, Missed call in red, Outgoing / Incoming / Meeting with duration, time like the chat list. Click calls back or opens the meeting chat; right-click Call back and Open chat. Refreshes on tab open and after a call ends. Read live (counts and shapes); no realtime update |
| Calls in chat history | Done | Card per call in the chat on the caller's side: "Call ended" with duration and end time, red "Missed call" with Call back, "Meeting started" / "Meeting ended", live start with Join. Started card hides once the call ended. From Graph call events, cached chats refetch once. Missed incoming call not seen live yet |
| Join by link or meeting ID | Done | "Join with ID" dialog, "Paste a meeting link", Join chip next to Teams meeting links in the composer and messages. IDs and /meet/ links resolve through a roster-only conversation like Teams web; verified live with a self-created scheduled meeting (same meeting chat found). On macOS the app opens `msteams:` meeting links from Outlook or the Teams web launcher at the pre-join screen, also when they start it. On Windows the switch "Open Teams links in Rusty Teams" in Settings > General offers the app to Windows, the user picks it there for `msteams:` links |
| In a call shown in presence | Done | "In a call", "In a meeting", "Presenting" from Teams activity on profile cards and chat headers; no notification sounds during a native call |
| Schedule a meeting | Partial | Calls tab "New meeting": title, people chips, optional attendees, start and end, each with a date and a time (next half hour, 30 min), or All day (one or more days), Location (three suggested rooms, "Browse all rooms", availability at the meeting time, seats, several rooms, or any typed place; rooms are invited as resources), Recurring (every N days, weeks or months or every year, picked weekdays, a date or the third Sunday of the month, end date), reminder, Outlook categories, private, details, Teams meeting on or off, Save without and Send with invitations, Print (preview, then the print dialog of the browser). Rooms come from Graph `/places/microsoft.graph.room`, or `/beta/me/findRooms` (at most 100, no seats) without `Place.Read.All`; not yet live. Missing: Scheduler grid, time suggestions, time zone, Save as draft. Outlook-only home keeps Graph `POST /me/events` with `isOnlineMeeting`. With Google home or extra write targets: Teams join link first, then inserts per target (Outlook with join in location; Google `events.insert`). Settings > Calendar chooses home + dual-write. Body builders unit tested; live Google create needs `TEAMS_GOOGLE_CLIENT_ID` |
| Answer meeting invitations | Partial | Upcoming rows of invited meetings show Accepted / Tentative / Declined / Respond as a menu with "Send a response" (default on); own meetings say Organizer. Outlook: Graph `accept` / `tentativelyAccept` / `decline` (+ iCalUId fallback). Google: Calendar API attendee `responseStatus` patch with `sendUpdates`. Source shown on calendar blocks. Forward from the full view's toolbar on Outlook invites (not your own): people chips and a note, Forward occurrence or Forward series on a recurring meeting, Graph `forward`. The full view's toolbar also has Accept and Decline (single meetings not answered yet), Propose new time (tentative or decline with Graph `proposedNewTime`, when the organizer allows it), and Show as, Reminder and Categorize on the invitee's own copy (Graph `PATCH /me/events/{id}`) |
| Meeting start reminder | Partial | Toast 5 min before the start of an Upcoming meeting: title, time, Join, Snooze (back at the start or first join). Corner X dismisses for good. Outlook: Snooze and X go to Graph snoozeReminder / dismissReminder; reminderView every 60 s near a meeting. Google: snooze/dismiss stay local only. Live state (green dot) from polled live-meeting state. One chime at the start or first join; quiet with sound off and during Do not disturb or a call. Ctrl+Shift+J joins from the latest. Driven by the polled calendar (Outlook + optional Google merge); push event 128 not wired |
| Google Calendar accounts | Partial | Settings > Calendar: Connect Google (OAuth Desktop + PKCE; release builds ship the project client, no user env). Waiting row while the browser finishes (reopen / copy link / cancel). List calendars, home calendar, extra write targets. Poll merges with Outlook by iCal UID / Teams join URL. Disconnect clears tokens. Manual smoke still needed against a real Google account |
| Calendar view | Partial | Day, Work week, Week, Month like Teams. Settings > Calendar: default view (Last used by default, the span survives a restart), first day of week (mailbox language region as in Outlook, override), work days and hours read from and saved to the Outlook mailbox, time scale 15/30/60 min, this or next week on a day off, and (beyond Teams, off by default) opening meeting details in the full view. Grid: day number over the weekday name, hour and lighter minor lines, off-hours shaded, now line across the week, title and organizer on one line, series icon, calendar colours. Drag down a day to pick a block (snaps to the time scale), press New meeting or right-click it for a meeting at that time; right-click an empty slot picks it, double-click opens New meeting there, Escape drops the block. Calendar list pane: mini month, Add calendar, collapsible groups with group check box, Show all. Loads through the sign-in session (no wait for the calling engine), refreshes on the calendar poll, shows loading and a Retry notice per failed source. People's calendars: colleagues from the account's Outlook calendar list, each ticked one in its own block of days beside the own calendar (month: one grid), X to hide it. People Outlook lists under "Other calendars" have that heading here too; the other calendars under it, such as internet calendars, are still listed under My calendars. The teams of the org chart ("Team: <manager>") stand there under the name Outlook gives them; people are ticked in them and shown alone, nothing else. Add calendar > Add from directory finds people of the organization; the "..." menu has Show this only, Remove, Color (Automatic, Teams' 15 colours, Custom), Move up, Move down and Move to; a group has Rename, Delete (own, empty groups), New calendar group, Arrange by name, Move up and Move down. All of it is saved in the account. Merge (beyond Teams, off by default, ADR 0070) shows everyone in one grid, each in their colour with their name. "Move to" lists People's calendars and own groups, not My calendars and Other calendars. Demo and unit tested; saving checked on a real account against Teams web (2026-12-22). Outlook meetings take their first category's color (mailbox master categories), the calendar color otherwise |
| Pre-join screen | Partial | Join from Upcoming, chat, Join with ID, link or reminder opens a screen in the chat pane: camera preview, camera and mic switches, background menu, camera, microphone and speaker selects, "Computer audio" or "Don't use audio" (audio off in both directions), Join now, Cancel. Camera, mic and devices remembered. 1:1 calls and Meet now skip it. Checked in the demo only |
| Narrow windows in a call | Done | The controls span the whole call window as in Teams; the side panels sit below them, beside the stage, so a panel never squeezes the controls. Controls that do not fit the window width move into "..." (View, Reactions, Raise hand, People, Chat; mic, camera, share, "..." and Leave always stay). Below 960 px, or when a side panel would leave the call under 720 px, the chat list hides; still too narrow, the panel overlays the stage. The side panel starts at 320 px and drags wider; all panels take at most 80 % of the call. Layout guard checks 640x480, 1280x800, 1920x1080, 2560x1440 |
| Give and take control | Missing | Protocol known (main-channel data channel, action codes 0-11); needs a second person and a security review |
| Breakout rooms (organizer) | Partial | Panel beside the call: create up to 50 rooms, assign by hand or at random, rename, add, delete, open, close, announce, settings with a time limit. Missing: presenters as managers, CSV import, assigning before the meeting. Not tried with other people yet |
| Merge calls | Partial | More > Merge calls while another one-to-one call is on hold (also during a consultation): the person on hold joins the open one-to-one or group call and the call on hold ends. Only one call can be on hold here, so there is no list to choose from. Missing: a group call on hold, consult and merge in a meeting. Request compared with the Teams web script, not yet tried with two real callers |
| Dial-in numbers in meeting info | Partial | "..." > Meeting info side panel (meetings only, exclusive with Chat, People, and Transcript): meeting title, time, organizer, location, Copy join info, Join with a meeting ID (ID and passcode), and Dial in by phone (toll and toll-free numbers, conference ID, Find a local number link) parsed from the calendar invite (#1722). Demo, layout-guard, and unit tested; not yet checked live with a PSTN dial-in invite |
| Hide my name in captions | Partial | Settings > Calls and in-call Captions settings: synced "Automatically identify me in live captions and transcripts" switch backed by Middle Tier `getUserTranscriptMeetingSettings` / `updateUserTranscriptMeetingSettings` (#1705, #1723). Unit tested against the captured Teams web shapes; not yet checked live on a real meeting |
| End-to-end encrypted 1:1 calls | Missing | Key exchange lives in the native desktop media stack, not in the web bundle; tenant policy is Disabled, so not testable here. The call health popover shows the transport encryption instead |

## Agents

After parity. Not counted in the parity score.

| Feature | State | Note |
|---|---|---|
| Delegate a message to an agent CLI (Claude Code, Copilot, any CLI) from the hover toolbar | Done | Robot button in the hover toolbar, actions and agents in Settings > Agents |
| Run status: chip under the message, Agents rail entry, toast, Open session | Done | Live step and time on the chip, Agents rail popover with running and done runs, toast on finish or failure, Open session resumes the agent session in a terminal |
| Local API in the app | Done | MCP only, no CLI by design. Tokens and chat access stay in the app |
| MCP server on the same API | Done | Read tools (messages with images, reactions, files, quotes, cards, links; `get_presence` for chat members; `get_image`; `get_file` for attached files; `recent_messages`; `search_messages`; `list_meetings` and `get_transcript` when allowed; `read_messages` goes back to the first message of a chat), `wait_for_event` to follow new messages and proposals, `write_message` (@mentions, up to 4 images and 4 files by path or base64, 16 MiB combined), `edit_message`, `delete_message`, `add_reaction`, `remove_reaction` and `reaction_changed` events for the user's own messages. Settings > MCP, default port 40615 |
| One-click MCP install | Done | Settings > MCP installs the server into Claude Code, Codex CLI, Copilot CLI, VS Code and Cursor, on Windows and in WSL (needs `networkingMode=mirrored`) |
| Start dialog per run | Done | Pick the action, the agent session (new or resume) and the working directory for each delegated message |
| Runs survive a restart | Done | Interrupted runs resume after the app restarts; WSL "Open session" starts the agent through a login shell |
| Agent permissions in Settings: chats/channels All/Selected/None, write, review before sending, calendar, transcripts | Done | Agents can search only chats and channels you allow, including chats you share with them temporarily |
| Message review | Done | Review drafts above the composer and other changes under the message. A draft goes stale if you answer first |
| [Write without review for a limited time](docs/agent-actions.md#message-permissions) | Done | An agent can request 5 to 480 minutes. Grant time to the writer on a draft or to all connected agents from the chat menu. Select Stop to end the window early |
| Start a new chat from an agent | Done | `draft_new_chat` prepares New chat with people by email (External too), a group name and the first message; the user opens it from a notice and presses Send |
| Find free times and organize meetings | Done | `find_availability` and `create_meeting`, off by default, reviewed on the Calendar page unless review is off |
| Agent providers and chat runs | Done | Provider catalog in Settings > Agents, runs that answer in the chat, Write with an agent identity in the composer |

## Out of scope

| Feature | Why |
|---|---|
| Personal apps in the app bar | Outside chat and channels |
| Copilot in meetings, intelligent recap, AI notes, Facilitator, Interpreter | Needs a Microsoft 365 Copilot licence; left out on purpose |
| Teams Premium features (translated captions, watermark, E2EE meetings, templates, branding) | Needs a Teams Premium licence |
| Phone system: dial pad, park, forwarding, voicemail, delegation, queues | Needs a Teams Phone licence; none on the test account |
| PowerPoint Live, annotation, polls, Q&A, Whiteboard editing, Live Share, meeting apps | Microsoft-hosted web apps; Whiteboard opens in the browser |
| Together mode, speaker coach, avatars | Retired by Microsoft or needs speech analysis |
| Webinars, town halls | Event hosting, not chat or meetings |
