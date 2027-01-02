# The `teams` command

The Rusty Teams program is also a command line client. It asks the running app. While the app is closed, it still reads [what the app stored](#while-the-app-is-closed).

```bash
teams conversation list --kind meeting
teams tab list "19:abc@thread.tacv2"
teams message list "19:abc@thread.v2" --since 7d
teams message search "release notes" --from Mara
```

`teams file add CHANNEL PATH...` puts files into the files of a channel. It needs the right to write there and waits on a card above the chat list.

`teams org list` shows the organizations of your account. `teams app report` writes the files for a bug report on this computer and shows the folder.

`teams app quit` quits the app; during a call it asks in its window first (`asking`). `teams app update` restarts the app into an update that is ready (`installing`), otherwise the app looks for one and shows the result in its window (`checking`). Both need **App settings**.

`teams app open CONVERSATION [MESSAGE]` shows a conversation in the app, which marks it as read.

`teams --help` lists all commands, `teams message list --help` explains one.

## Before the first use

1. Turn on **Settings > MCP and CLI > Local access**.
2. Choose there which chats and channels may be read. The same choice holds for agents.

With several accounts in one window, each account has a switch, a key and permissions of its own, all off at first. The page shows the account in the window. Without a flag the command asks the first account; the page of another one shows the flag for it, for example `teams --account account-2 conversation list`.
3. Check it: `teams app status`.

| System | Command |
|---|---|
| Linux package | `teams` |
| Linux, installed from the app | `~/.local/bin/teams`, or the file you downloaded |
| macOS | `"/Applications/Rusty Teams.app/Contents/MacOS/teams"` |
| Windows, PowerShell | `& "C:\path\to\teams.com" app status` |
| Windows, cmd | `"C:\path\to\teams.com" app status` |

On Windows the app puts a small `teams.com` beside its `teams.exe` when it starts. Shells wait for it and read its output, which they do not do for the windowed `teams.exe`. With the folder in `PATH`, `teams` finds it by itself.

## Output

| `--output` | For | List | Single result |
|---|---|---|---|
| `text` (default) | people, can change at any time | one line per item | `name: value` |
| `json` | scripts | `{"items": [...], "next_cursor": ...}` | the object |
| `jsonl` | scripts, long lists | one item per line, as it arrives | the object on one line |

Lists show 50 items, newest first. `--limit N` changes that, `--all` gets everything, `--cursor C` goes on where a list ended.

Times are RFC 3339, a date (`2026-12-24`), or `24h` and `7d` for that long ago.

## Saved and pinned messages

```bash
teams message list --saved
teams message list "19:abc@thread.v2" --pinned -o json
```

`--saved` shows what you saved in Teams, of all allowed conversations or of one, the last saved first. Each has a `snippet`; `teams message get` gives the whole message. `teams message set CONVERSATION MESSAGE --saved on` saves one, `off` takes it off the list again, and `--followed on` tells you of new replies to a post in a channel; that needs **Organize my chat list** in Settings. `--pinned` needs a conversation. A pinned message that Teams no longer gives out is left out.

## Translate a message

```bash
teams message translate "19:abc@thread.v2" 1700000000000
teams message translate "19:abc@thread.v2" 1700000000000 --language fr -o json | jq -r '.text'
```

Teams translates it, as with "Translate" in the app. Only you see the result, so it needs no more than the right to read the conversation. Without `--language` it is the language from Settings. `translated` is `false` when there was nothing to translate, and `text` is then the message as it is.

## Scheduled messages

```bash
teams message list --state scheduled
```

Shows what you scheduled in Teams, of all allowed conversations or of one, the next one first. `time` is when it goes out. `message get`, `edit` and `delete` do not work on these messages yet, so change them in the app.

## Activity

```bash
teams activity list --unread
teams activity set "ACTIVITY_ID" --read on
```

Mentions, reactions, replies and calls of the conversations you allowed, the newest first, as the app last got them. `set` needs **Organize my chat list**.

## People and who is available

```bash
teams person search "ada"
teams person get "PERSON_ID"
teams presence get
teams presence get "PERSON_ID" "PERSON_ID"
teams member list "19:abc@thread.v2" --presence -o json | jq -r '.items[] | select(.availability == "Available") | .name'
```

Works for the members of a chat you allowed, not for channels. `availability` is empty for people whose status Teams does not tell.

`person get` shows what the profile card shows: mail address, phone, job, manager, time zone, status message and automatic reply. `person get me` is you. `person set ID --followed on` tells you when somebody is available, `--speed-dial on` puts them on your speed dial; both stay in the app and need **Organize my chat list**. `person search`, `person get` and `presence get` know only the people in chats you allowed, not everybody in your organization. `chat_id` is your chat with that person, when you allowed it. `presence get` without a person is your own status.

```bash
teams presence set --status dnd --message "In focus time" --for 2h
teams presence set --location office
teams presence clear
```

These need **Set my status** in Settings. Others see your status, so each change waits on a card above the chat list, also when the review of messages is off. `--status` takes `available`, `busy`, `dnd`, `brb`, `away` or `offline`. `--for` counts from the moment you confirm. A place counts for today. `clear` goes back to the automatic status and removes the message and the place.

```bash
teams absence get
teams absence set --reply "Back on Monday" --external-reply "I am away until Monday" --until 2027-01-04
teams absence clear
```

These are your automatic replies in Teams and Outlook, with the same setting and the same card. Without `--external-reply` nobody outside your organization gets one. Whether all external senders or only your contacts get it stays as you set it in the app. Without `--until` the replies go out until you turn them off.

## Without a window

`teams --no-window` starts the app for a computer that is always on, also one without a screen. Sign in once with a window before. The commands and MCP work as usual, but whatever needs your confirmation or a window is refused with exit code 3. Nothing rings there, and your status is not touched. `teams app quit` ends it.

## While the app is closed

These commands then read what the app stored last: `conversation list` and `get`, `message list`, `get` and `search`, `team list`, `member list`, `folder list`, `tab list`, `file list`, `person search` and `recording list`. The choice of chats and channels in the settings holds as always.

- Nothing newer is in it, and nothing older than the app has loaded. One line on the error output says so, and `json` has `"offline": true`.
- Everything else ends with code 3, also `--saved`, `--pinned` and `--state scheduled`.
- The command changes nothing in the data of the app. After an update of the app, start it once first.

## Exit codes

| Code | Meaning | What to do |
|---|---|---|
| 0 | Done | |
| 1 | Unexpected error | Report it |
| 2 | Wrong arguments, or the target file exists | Fix the command |
| 3 | App closed (for commands that need it), local access off, not signed in, no window there, or an older version still runs | `teams app status` |
| 4 | Not found or not allowed | Check the id and the settings |
| 5 | Teams or the network failed | Try again |
| 6 | Not done: discarded, changes requested, outdated, replaced by a newer draft or refused by Teams | Read `state` and `feedback` in the output |
| 7 | Handed over, but not decided yet | Do not repeat it, look in the app |

With `json` and `jsonl` an error is one object on the error output: `{"error": {"code": "not_found", "message": "..."}}`. If `--all` stops halfway, it also has the `next_cursor`.

## Write

```bash
teams message send "19:abc@thread.v2" "The build is **green**"
tail -n 20 build.log | teams message send "19:abc@thread.v2" - --timeout 10m
teams message send "19:abc@thread.v2" "Good morning" --at +12h
teams message send "19:abc@thread.v2" "The server is down" --importance important
teams gif search party --limit 5
teams message send "19:abc@thread.v2" --gif "https://media1.giphy.com/media/abc/giphy.gif"
teams message forward "19:abc@thread.v2" 1700000000000 --to "19:def@thread.v2" --comment "FYI"
teams reaction add "19:abc@thread.v2" 1700000000000 👍
```

Turn on **Write messages and reactions** in Settings first. With **Review before sending** on, the command shows a draft in the app and waits for your decision. `--timeout 10m` stops waiting, `--no-wait` does not wait at all. The draft stays in the app in both cases.

Exit code 0 means that you accepted it. For a message the command then waits up to 20 seconds for Teams, and `message_id` in the output is the id of the sent message. It is missing when Teams took longer or named none, and the message still goes out. If Teams refuses it, `state` is `not_sent` with exit code 6. `--at` lets Teams send the message later, at most 7 days ahead and only with text; exit code 0 then means that Teams keeps it. `message forward` needs write access to the chat it goes to, and the review shows there. Channels cannot be the target.

`message edit`, `message delete` and `reaction remove` work the same way and only on what is yours.

`message restore` brings back a message of yours that you deleted in this app in the last 24 hours. The others see it again, so it always waits on a card, also when the review of messages is off: in that chat, or above the chat list for a channel. Urgent messages and posts in several channels cannot be restored, as in Teams.

`@Full Name` mentions a member of the conversation. Names that did not match are listed in `not_mentioned`. A text that starts with a dash goes after `--`.

## Organize your chat list

```bash
teams folder list
teams folder create "Release"
teams conversation set "19:abc@thread.v2" --folder "FOLDER_ID"
teams conversation set "19:abc@thread.v2" --pinned on
teams conversation list --kind meeting --all -o jsonl | jq -r '.id' |
while IFS= read -r chat; do teams conversation set "$chat" --muted on; done
```

Turn on **Organize my chat list** in Settings first. `--pinned`, `--muted` and `--hidden` take `on` or `off` and change only your own list, so there is no review. Channels cannot be muted. `--folder` takes the id of a section you made, or `none` to take the conversation out. `folder set ID --title` renames your section, `folder set ID --position N` moves it to the place it should stand in `folder list`, counting from 1, and `folder delete ID` removes it, its conversations stay in the chat list. `team set ID --hidden on|off` hides or shows a team with a channel you allowed. Keep the id of a chat you hide: a hidden chat is not in `conversation list`, and `--hidden off` needs it.

`conversation set ID --read off` marks a chat as unread, `message set ID MESSAGE --read off` from that message on. `conversation set ID --read on` works for channels only: in a chat the others could see that you read it, so open it in the app.

`draft get ID` shows what you typed in a conversation and did not send, `draft set ID TEXT` puts a text in the compose box and `draft delete ID` empties it. Nothing is sent. `get` returns plain text, and `has_more` when the draft also has pictures, files, a quote or a subject. `set` refuses to replace such a draft.

## Change a group chat

```bash
teams conversation create --member "PERSON_ID" "PERSON_ID" --title "Release 43"
teams conversation set "19:abc@thread.v2" --title "Release 43"
teams member add "19:abc@thread.v2" "PERSON_ID" "PERSON_ID"
teams member remove "19:abc@thread.v2" "PERSON_ID"
teams message set "19:abc@thread.v2" "MESSAGE_ID" --pinned on
teams conversation leave "19:abc@thread.v2"
```

Turn on **Change group chats** in Settings first. The others in the chat notice these changes, so each one waits on a card in that chat (a new chat on one above the chat list), also when the review of messages is off. The command waits for your answer as `message send` does, with `--no-wait` and `--timeout`. A change that still waits is gone when the app closes. `conversation clear` removes the messages of a chat so far, for you only and for good. New people do not see the earlier messages, and you can add only people from chats you allowed (`person search` shows their ids).

## Calendar and events

```bash
teams meeting list --until +2d
teams availability list mara@example.com jonas@example.com --since 2026-12-28 --until 2026-12-29
teams meeting create "Release sync" --start 2026-12-28T10:00:00+01:00 --end 2026-12-28T10:30:00+01:00 --invite mara@example.com
teams recording list "19:meeting_abc@thread.v2"
teams recording get "19:meeting_abc@thread.v2" "RECORDING_ID" --to ./recordings/
teams transcript get "19:meeting_abc@thread.v2"
teams attendance get "19:meeting_abc@thread.v2"
teams event watch -o jsonl --type new_message | jq -r '.preview'
```

Each needs its switch in Settings: **Calendar** for the list, **Organize meetings** for `availability` and `create`, **Meeting transcripts** for the transcript, the video of a recording and the attendance. `recording list` works for every meeting chat you allowed; `transcript get --recording ID` takes one of them. Teams gives the attendance only to the organizer, and only of the newest meeting in that chat. `meeting create` waits for your review like a message.

`recording get` saves the video to a file, a folder (ends with `/`) or `-` for the output. It has no size limit and overwrites nothing. `recording delete` deletes a recording of a meeting you organized, for everybody, so it always waits on a card, also when the review of messages is off: in that chat, or above the chat list for a channel. It needs **Organize meetings**. `recording list` still names a deleted recording, because the message in the chat stays.

`meeting respond ID yes|no|maybe --comment TEXT` answers an invitation of the next 60 days. The organizer gets a mail, so it waits on a card above the chat list, also when the review of messages is off. It needs **Organize meetings**, as do `meeting delete ID` and `meeting forward ID --to EMAIL...`, which wait on the same card. `meeting set ID` changes the title, time, place or text of a meeting you organize or invites more people; of a series it changes only that one. `meeting set ID --option NAME=VALUE...` changes the Teams options of a meeting you organize, of a series for all of them: `lobby` (`everyone`, `trusted`, `org`, `org-no-guests`, `invited`, `me`), `present` (`everyone`, `org`, `me`), `chat` (`on`, `meeting`, `off`), and `mic`, `camera`, `reactions`, `record` (`on`, `off`). It waits on the same card, and `meeting get ID` shows what is set now. `meeting set ID --category NAME...` colors a meeting in your own calendar; nobody else sees it, so it is done at once. Deleting a meeting you organize cancels it for everybody; deleting another one removes it from your calendar only. `calendar list` shows the other calendars of your mailbox and those of your groups, and `meeting list --calendar ID` what is in one of them. `calendar set ID --shown on|off` ticks one in the app's calendar or unticks it, which only you see; it also needs **Organize my chat list**. `meeting get ID` shows the people and the text and needs **Calendar details**. The `id` is in `meeting list -o json` when **Calendar details** is on; one occurrence of a series has its own.

`event watch` runs until you stop it and shows only what happens from then on. `--type` says which events you want and is required; it can be there several times. Without it the error names all types. A personal account has no `connection_changed`. With `--once` it ends after the first event, with `--once --quiet 5` when nothing more came for 5 seconds, at the latest after a minute. So an agent can start it in the background and is woken when it ends.

Each event has a `cursor`. `--since CURSOR` shows everything after that event, so no event is lost between two watches:

```bash
teams event watch --type new_message --once --quiet 5 -o jsonl
teams event watch --type new_message --once --quiet 5 -o jsonl --since "v1:..."
```

The app keeps the last 1000 events, and only while it runs. When some after your cursor are gone, the first event is `events_missing`. Then list the messages with `message list --since TIME --all`, from some minutes before your last event because a message can arrive late, leave out those you know by their id, and go on from the cursor of the last line you got, also when that is `events_missing`. Right after its start the app first has to read from Teams what came meanwhile, so the list can take a few seconds. When a part could not be loaded, Teams wants a new sign-in, or the app did not catch up yet after a lost connection or a sleep of the computer, it says so (`"incomplete": true` with `-o json`, else a line on stderr): then list again. If it still says so after that, Teams does not give the messages of some conversation, for example of a channel you were removed from. The first time, start the watch before you list the messages: what comes in between is then in both, not in neither. When the app closes, the watch ends with exit code 3, and the error has the cursor to go on from as `next_cursor`. With `--once -o json` the list has it too.

## Calls

```bash
teams call list --missed
teams call get
teams call set --mic off --camera off
teams call set --captions on --hand on
teams call leave
teams call decline
teams call accept
teams call join "https://teams.microsoft.com/meet/123?p=abc"
teams call start "19:abc@thread.v2"
```

Turn on **Calls** in Settings first. `list`, `get`, `leave` and `decline` run at once, because they only make you less visible. `call leave --for-everyone` ends the meeting for all participants (organizers only) and waits on a card in the app. `join` opens the screen before the meeting in the app, by its link or its chat, and you join there. `start` waits on a card in the chat and then calls with your microphone off, with `--video` your camera is on. `accept` answers the call that rings and waits on a card above the chat list, because the caller notices it; with `--video` your camera is on. The card is `stale` when the call no longer rings. `call get` answers with exit code 4 when there is no call.

`call set` turns these on or off for you: `--mic`, `--camera`, `--hand` (your raised hand), `--captions`, `--hold`, `--record` (`off`, `audio`, `video` or `transcript`), `--locked`, and `--background` (`none`, `blur` or a `PATH` to an image). What others notice waits on a card above the chat list: the microphone or the camera on, your hand up, holding a call or going on with it, starting or stopping recording, locking or unlocking the meeting, and changing the background while your camera is on. The rest runs at once, and captions are shown to you only. When one command asks for both, the card has only what others notice. `--hold` works in a call of two and in a command of its own. What the call cannot do now is an error before anything changes, and a card is `stale` when the call has ended or cannot do it any more.

```bash
teams participant list
teams participant admit --everyone
teams participant set --everyone --muted on
teams participant set "8:orgid:..." --spotlight on --role presenter
teams participant add "8:orgid:..."
```

These are about the call that runs now. `list` answers at once, everything else waits on a card in the app, because others in the call notice it. A card does nothing any more when the call has ended, or when a person on it has left or was admitted meanwhile; the result is `stale` then. `done` means that the call has got the request; if Teams refuses it, the app shows that in its window. To a call of two you add one person at a time.

```bash
teams share list
teams share start "window:1234" --sound
teams share stop
```

`share list` shows the screens and windows of this computer. `share start` waits on a card that names the call, the window and the sound. The sound counts for this share only, your choice in the app stays. When the window was closed or has another title by then, or the call is on hold, nothing is shared and the result is `stale`. On Wayland the list has only `screen` and `window`, and your system asks which one after the card. `share stop` runs at once.

```bash
teams call transfer "8:orgid:..."
teams call react applause
teams device list
```

`call transfer` gives a call of two to a person you have a chat with, `call react` sends `like`, `heart`, `applause`, `laugh` or `surprised`, or the emoji of it. Both wait on a card and are `stale` when the call has ended by then. As with the participants, `done` means that the call has got the request. `device list` shows the microphones, speakers and cameras of this computer and which ones are chosen for calls.

## Agents and their runs

```bash
teams agent list
teams run list --running
teams run get 7
teams run stop 7
teams run start answer "19:abc@thread.v2" "MESSAGE_ID"
```

Turn on **Agent runs** in Settings first. `run list` shows the runs about conversations you allowed, the newest first, and `run get` also what the agent answered. `run stop` works at once. `run start` takes the `id` of an action from `agent list` and opens the dialog for this message in the app, where you start the agent yourself.

## Settings of this device

```bash
teams setting list
teams setting set all_off on
teams setting set corner top_left
teams setting set theme light
teams setting set language de
teams setting set zoom 110
teams setting set clock 24h
```

Turn on **App settings** in Settings first. The command reads and changes notifications, sounds, ringtones and the tray, and these, at once. A switch is `on` or `off`. What the command itself may do is not among them.

| Key | Values |
|---|---|
| `theme` | `system`, `light`, `dark`, `contrast` |
| `color_scheme` | `rusty-teams`, `teams` or the id of a scheme of yours |
| `zoom` | A step of the app in percent: `50`, `67`, `75`, `80`, `90`, `100`, `110`, `125`, `150`, `175`, `200`, `250`, `300`, `400` |
| `font` | `teams` or `system`, on Linux only |
| `language` | `auto` or a code such as `de` |
| `region` | `auto` or a country code such as `CH` |
| `clock` | `auto`, `24h`, `12h` |
| `first_day` | `auto`, `monday`, `sunday`, `saturday` |
| `spellcheck`, `markdown`, `actions_on_right_click`, `app_bar_auto_collapse` | `on`, `off` |

## Export a chat with its pictures and files

```bash
chat="19:abc@thread.v2"
teams message list "$chat" --all -o jsonl > newest-first.jsonl
jq -s 'reverse' newest-first.jsonl > chat.json
teams file list "$chat" --all -o jsonl | jq -r '.id' |
while IFS= read -r file; do teams file get "$chat" "$file" --to ./files/; done
```

Older messages of a chat are loaded from Teams. A channel ends with what the app has stored, so open it in the app first. Files over 50 MB are refused.
