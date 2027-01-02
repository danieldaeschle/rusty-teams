# Internal endpoints

Every endpoint Rusty Teams calls that is not `graph.microsoft.com`, grouped by service. Guardrail: each lives behind a clearly named module; `crates/chatsvc/tests/internal_endpoints.rs` fails when a non-Graph host string shows up outside the allowed module paths.

How requests leave the app: most requests go out from Rust itself (`crates/session/src/native.rs`), with the access token that the signed-in Teams or Outlook page handed over. That includes Graph, chat, file downloads and the live connection. A session policy that a proxy such as Defender for Cloud Apps applies to the page does not cover them. The others go through the page: `session::Session` (`crates/session/src/session.rs`) runs `crates/session/assets/fetch.js` inside the signed-in Teams or Outlook page (CDP or WebView2); the page attaches the bearer token from the MSAL cache. CDN images and sounds go through the gpui HTTP client.

Columns: R = read, W = write. "Graph?" = could Graph replace it.

## Sign-in and page hosts

| Host + path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `login.microsoftonline.com/{tenant}/oauth2/v2.0/token` | POST | `crates/session/assets/fetch.js` | refresh access token per resource from the MSAL refresh token | W | no - the auth flow itself |
| `login.microsoftonline.com/GetUserRealm.srf?login={email}&json=1` | GET | `crates/session/src/user_realm.rs` | cold-start email prompt (ADR 0031, Linux/macOS): classify an email as work/school vs. consumer *before* any browser profile opens, so the right product path (Work vs. Personal) starts first try. Called directly over `reqwest` (rustls) — the only Microsoft request Rust makes itself instead of through a signed-in page; there is no session yet to run a page-fetch in. `DomainName: "live.com"` → Personal: this endpoint names that domain for outlook.com, hotmail.com, gmail.com, yahoo.com, gmx.de and other emails with a sign-in at `login.live.com`, and never sends the `ConsumerDomain` field of `common/userrealm` (checked 2026-12-23). Otherwise `NameSpaceType: "Managed"`/`"Federated"` → Work, also for icloud.com and proton.me, which are tenants of their own; anything else, such as web.de → `Unknown`. The cold-start flow (`AppState::submit_cold_start_email`) maps `Unknown` and a failed request to Work, matching the web client's own fallback | R | no |
| `teams.cloud.microsoft/` | page load | `crates/browser/src/targets.rs`, `crates/browser/src/launch.rs`, `crates/session/src/app.rs`, `crates/webview/src/host.rs` | Teams web session that holds the MSAL cache | R | no |
| `teams.cloud.microsoft/robots.txt` | page load | `crates/session/src/app.rs` | parked tab | R | no |
| `teams.live.com/robots.txt` | page load | `crates/session/src/app.rs` | parked tab of a personal account (ADR 0067) | R | no |
| `outlook.office.com/mail/`, `outlook.cloud.microsoft/mail/`, `outlook.cloud.microsoft/owa/favicon.ico` | page load | `crates/browser/src/targets.rs`, `crates/session/src/app.rs`, `crates/webview/src/host.rs` | second token source (Graph `Chat.*` tokens), parked tab | R | no |
| `teams.cloud.microsoft/__rusty/dialog` | page load (served locally) | `crates/ui/base/src/task_dialog/sdk.rs`, `crates/webview/src/host_dialog.rs` | task dialog host origin | R | no |
| `engage.cloud.microsoft/teams-branded-exp/officeusers/{userId}/storyline` | page load | `crates/ui/state/src/storyline.rs` | Storyline tab of a one-on-one chat (Windows), token for the resource `https://engage.cloud.microsoft/teams-branded-exp` of the Engage app. Source: Teams web | R | no |
| `immersivereader.edu.svc.cloud.microsoft/relay/v1.0/reader` | page load (frame) | `crates/chatsvc/src/immersive_reader.rs`, `crates/ui/state/src/immersive_reader.html` | Immersive Reader for a message (Windows), token for the resource `https://immersivereader.cloud.microsoft`, `anonymous` without one. Source: web chunk `6095.js` (launch), `604487.js` (reader SDK) | R | no |
| bot task dialog URL (server data) | page load | `crates/webview/src/host_dialog.rs` | bot task dialogs | R | no - third-party hosts |

Token audiences (not requests): `crates/session/src/scope.rs` - `ic3.teams.office.com`, `presence.teams.microsoft.com`, `outlook.office.com`, `api.spaces.skype.com`; `crates/chatsvc/src/channel_notifications.rs` - `uis.teams.microsoft.com`; chatsvcagg for CSA.

## Live Share (`teams.microsoft.com/api/platform/livesync/v1`)

Keeps the page of an app the same for everybody in a meeting, such as a video that plays for all at once. Only for an app with the permission `LiveShareSession.ReadWrite.Chat` in the chat of the meeting. Token for `https://tabs.teams.microsoft.com`; the page of the app never gets it. Source: Teams web.

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/fluid/tenantInfo/get` | POST | `crates/chatsvc/src/live_share.rs` | servers that keep what the pages share | R | no |
| `/fluid/container/get` | POST | `crates/chatsvc/src/live_share.rs` | id of the shared container | R | no |
| `/fluid/container/set` | POST | `crates/chatsvc/src/live_share.rs` | keep the id of a new container | W | no |
| `/fluid/token/get` | POST | `crates/chatsvc/src/live_share.rs` | token of the page for the container | R | no |
| `/getNTPTime` | GET | `crates/chatsvc/src/live_share.rs` | common time | R | no |
| `/client/register` | POST | `crates/chatsvc/src/live_share.rs` | which client belongs to the user | W | no |
| `/user/get` | POST | `crates/chatsvc/src/live_share.rs` | user of a client | R | no |

## chatsvc (`teams.cloud.microsoft/api/chatsvc/{region}/v1`)

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/users/ME/conversations?view=msnp24Equivalent&pageSize=200` (+ backwardLink) | GET | `crates/chatsvc/src/conversations.rs` | conversation states: mute, hidden, read horizon, notes hide time (`unpinnedTime`/`historyHiddenTime`) | R | partly - `/me/chats` + `viewpoint` (isMuted, lastMessageReadDateTime); no hidden flag, no msg-id horizon |
| `/threads` | POST | `crates/chatsvc/src/members.rs` (`create_group`, `create_one_to_one`) | create a group chat, provision a missing 1:1 on send, scheduling or outbox retry (not on open), or set up the Echo bot call | W | partly - `POST /chats` creates chats but does not guarantee a sendable chatsvc thread |
| `/users/ME/conversations/{id}?view=msnp24Equivalent` | GET | `crates/chatsvc/src/conversations.rs` (`thread_url`), called from `crates/calling/src/meeting.rs`, `crates/calling/src/signaling.rs`, `crates/chatsvc/src/members.rs` | live meeting state of a thread, Echo bot 1:1 check, 1:1 thread lookup; the suggested replies of a chat (`properties.quickReplyAugmentation`, `crates/core/src/suggested_replies.rs`) | R | partly - `/chats/{id}` metadata; no live meeting state |
| `/users/ME/conversations/{id}/properties?name=alerts` | PUT | `crates/chatsvc/src/conversations.rs` | chat alerts on/off | W | partly - `viewpoint.isMuted` (mute only) |
| `/users/ME/conversations/{id}/properties?name=consumptionhorizon` | PUT | `crates/chatsvc/src/conversations.rs` (format in `read_horizon.rs`) | mark read | W | partly - `markChatReadForUser`; no message-id horizon |
| `/users/ME/conversations/{id}/properties?name=consumptionHorizonBookmark` | PUT | `crates/chatsvc/src/conversations.rs` (format in `read_horizon.rs`) | Mark as unread of a chat, cleared on read; read back from the conversation list | R/W | no - `markChatUnreadForUser` leaves an own last message read |
| `/users/ME/conversations/{id}/properties?name=chatScheduleSuggestionSuppressUntil` | PUT | `crates/chatsvc/src/conversations.rs` (`quiet_send_suggestion`) | no suggested send time in this chat until then; read from the conversation's `properties` | W | no |
| `/users/ME/conversations/{id}/properties?name=unpinnedTime`, `?name=historyHiddenTime` | PUT | `crates/chatsvc/src/conversations.rs` (`set_hidden_at`) | notes chat Hide / Undo | W | no - `hideForUser` answers 400 for `48:notes` |
| `/users/ME/conversations/{id}/properties?name=channelNotificationSettings` | PUT | `crates/chatsvc/src/conversations.rs` | channel notification write | W | no |
| `/users/ME/conversations/{channel}/messages` | POST | `crates/chatsvc/src/messages.rs` (`post_message`) | a channel post that only its author and the moderators answer: `properties.replyPermission` = `AuthorAndOwners` | W | no - Graph has no such property |
| `/users/ME/conversations/{channel};messageid={root}/messages` | POST | `crates/chatsvc/src/messages.rs` (`post_message`) | channel quote reply in the Teams blockquote shape + `qtdMsgs` (Graph cannot carry it) | W | no - Graph replies lose the Teams quote |
| `/users/ME/conversations/{chat}/messages` | POST | `crates/chatsvc/src/messages.rs` (`post_message`) | chat quote reply (also `48:notes`) in the Teams blockquote shape + `qtdMsgs`, see `write-path-parity.md` | W | no - Graph beta `replyWithQuote` writes a `messageReference` attachment instead of the Teams quote |
| `/users/ME/conversations/{id}/messages/{message}`, `/users/ME/conversations/48:generic/messages/{genericStreamItemId}` | GET, PUT (the first) | `crates/chatsvc/src/policy_case.rs` | a message of the user's own that a DLP rule blocked or flagged: read `policyViolation` and the words of the rule, then override the rule or report it (an edit with `policyViolation`). Source: chunk 6095 and the worker bundle of Teams web | R/W | partly - Graph `policyViolation.userAction` |
| `/users/ME/conversations/{id}/messages?view=msnp24Equivalent&pageSize=N&startTime=1` (+ backwardLink) | GET | `crates/chatsvc/src/chat_listing.rs` (`messages`, `messages_at`) | chat history pages like Teams web: newest page, then the older-page link (kept in `sync_state.older_cursor`); also the meeting recap and transcript walks | R | partly - `/chats/{id}/messages` pages history; no meeting system events, no `48:notes` |
| `/users/ME/conversations/{id}/messages?view=msnp24Equivalent&pageSize=N` | GET | `crates/chatsvc/src/links.rs` | message `properties.links` for link previews | R | no - links property not in Graph |
| `/users/ME/conversations/{id}/messages?view&pageSize` | GET | `crates/chatsvc/src/translate.rs` | message language stamps | R | no |
| `/users/ME/conversations/{thread}/messages?view&pageSize=200` | GET | `crates/chatsvc/src/recap.rs` | audio-only recording detection (videoContent) | R | no |
| `/users/ME/conversations/{id}/messages/epochTimeStamp/{anchor}?direction&...` | GET | `crates/chatsvc/src/window.rs` | message window around an anchor (jump, paging) | R | partly - `/chats/{id}/messages` paging; no anchor or bidirectional window |
| `/users/ME/conversations/{id}/messages?view=msnp24Equivalent&pageSize=200` | GET | `crates/chatsvc/src/thread_activity.rs` | meeting chat system events (`ThreadActivity/MemberJoined`, `ThreadActivity/TopicUpdate`; in every chat also `PinnedItemsUpdate` (JSON `userId`, `operation`), `PictureUpdate`, `DeleteCustomApp`, `RetentionDeleted`, `PartialHistoryShared`; in a meeting `MemberRenamed` (JSON `members[]` with `id`, `priorDisplayNameOverride`, `displayNameOverride`) and `OriginalDisplayNamesRestored`) | R | no - Graph `/chats/{id}/messages` leaves them out for meeting chats |
| `wss://augloop.office.com/` (AugLoop session: init, seed doc, activate `TeamsCopilotComposeRewriteStreamingAnnotation`, token provision, `TeamsCopilotComposeRewriteSignal`) | WebSocket | `crates/chatsvc/src/compose_copilot.rs`, `crates/session/assets/fetch.js` | composer "Write with Copilot": Rewrite, Proofread (`PROOFREAD_SCENARIO`), Adjust (tone/length), Customised (`customPrompt`) | R | no - Graph has no compose rewrite |
| `/users/ME/conversations/{id}/messages` (Control/Typing) | POST | `crates/chatsvc/src/messages.rs` | typing indicator | W | no |
| `/users/ME/conversations/{id}/messages/{messageId}` | PUT | `crates/chatsvc/src/messages.rs` | edit own message, preserving reply blockquotes and `properties.qtdMsgs`; an edited forward sends its `Forward` blockquotes below the comment and `originalMessageContext` with the six fields Teams web sends (worker inner~1 `MessageEditWorkflow`) | W | partial - PATCH `/chats/{id}/messages/{id}` uses `messageReference` instead of the Teams quote (edittime not mapped) |
| `/users/ME/conversations/{id}/messages/{messageId}?behavior=softDelete` | DELETE | `crates/chatsvc/src/messages.rs` | delete own message | W | yes - `softDelete` action |
| `/users/ME/conversations/{id}/messages/{messageId}/properties?name=emotions` | PUT, DELETE | `crates/chatsvc/src/messages.rs` | add / remove reaction | W | partly - `setReaction` / `unsetReaction`; no skin tone key, no custom emotion keys |
| `/users/ME/conversations/{source}/messages/forward` | POST | `crates/chatsvc/src/forward.rs` | forward up to 5 messages | W | no - Graph has no forward |
| `/users/ME/conversations/48:notifications` | GET | `crates/chatsvc/src/activity_feed.rs` | Activity bell and Mark all as read horizons (`consumptionhorizon`, `consumptionHorizonBookmark`) | R | no - no activity feed in Graph |
| `/users/ME/conversations/48:notifications/messages?view&pageSize=200&startTime=1` (+ backwardLink) | GET | `crates/chatsvc/src/activity_feed.rs` | Activity feed items (also the channel mention badges, `activity_mentions.rs`), see `activity-feed.md` | R | no - Graph only sends activity notifications, it cannot read the feed |
| `/users/ME/conversations/{id}/messages/{messageId}/properties?name=userReportedData` | PUT | `crates/chatsvc/src/message_report.rs` | report a message (`reportMessage` inappropriate, `securityRisk` security risk, with `category: ["mu-fp"]` a wrong warning about a link). Goes to the administrators: never send one to try it | W | no |
| `/users/ME/conversations/48:notifications/messages/{id}/properties?name=isread` | PUT | `crates/chatsvc/src/activity_feed.rs` | mark one Activity item read or unread (Teams `markReadStatus`, `isread` `"true"` / `"false"`) | W | no |
| `/users/ME/conversations/48:notifications/messages/{id}?behavior=softDelete` | DELETE | `crates/chatsvc/src/activity_feed.rs` | remove one Activity item (Teams `deleteMessage`) | W | no |
| `/users/ME/conversations/48:notifications/properties?name=consumptionHorizonBookmark` | PUT | `crates/chatsvc/src/activity_feed.rs` | Activity Mark all as read (`0;{now};0`) | W | no |
| `/users/ME/conversations/48:saved/messages?...` | GET | `crates/chatsvc/src/saved.rs` | saved messages list | R | no |
| `/users/ME/conversations/{id}/rcmetadata/{rootId}` | PUT | `crates/chatsvc/src/saved.rs` | save / unsave message | W | no |
| `/users/ME/conversations/48:reminders/messages?...` | GET | `crates/chatsvc/src/message_reminders.rs` | message reminders list (`duedate`, `completeddate`) | R | no - Graph has no message reminders |
| `/users/ME/conversations/{id}/rcmetadata/{rootId}` | PUT | `crates/chatsvc/src/message_reminders.rs` | Remind me: set `{r, mid}`, complete `{r: 0}`, remove `{dr: true}` | W | no |
| `/users/8:orgid:{me}/conversations/{id}/rcmetadata/{rootId}` | PUT | `crates/chatsvc/src/post_follow.rs` | follow or unfollow a thread or post: `{f: 1}` or `{f: 3}` | W | no |
| `/users/ME/conversations/{id}/messages/{rootId}/properties?name=emotions` | PUT | `crates/chatsvc/src/post_follow.rs` | the `follow` annotation (`value` 1 or 0) after the follow write succeeded | W | no |
| `/users/ME/conversations/{id}/rcmetadata/{rootId}` | PUT | `crates/chatsvc/src/thread_read.rs` | read marker of a thread of a channel: `{ch: <time of the newest reply>}` after a reply is sent and when newer replies are shown, `{chb: 0}` when a thread marked unread is opened, both in one body when both apply (nothing when nothing is unread). The answer keeps `f` | W | no |
| `/users/ME/conversations/{id}/properties?name=rclch` | PUT | `crates/chatsvc/src/conversations.rs` (format in `read_horizon.rs`) | the channel's horizon for the replies of its threads after a reply is sent: `"{reply arrival ms};{now ms};{clientmessageid of the reply}"` | W | no |
| `/users/ME/conversations/{id}/rcmetadata?startTime=&pageSize=` | GET | `crates/chatsvc/src/rc_list.rs` | follow (`f`) and read state of the threads or posts of a channel changed since `startTime` (their `lu`), read from a stored cursor | R | no |
| `/users/ME/conversations/48:calllogs/messages?...` | GET | `crates/chatsvc/src/calllog.rs` | call history | R | no - `callRecords` is app-only |
| `/users/ME/conversations/48:calllogs/messages/{id}/properties?name=call-log` | PUT | `crates/chatsvc/src/calllog.rs` | delete a call from the history, after a GET of the same message | W | no - `callRecords` is app-only |
| `/users/ME/properties` | GET | `crates/chatsvc/src/settings.rs` | user settings bag (sections, team order, skin tone, personal sound) | R | no |
| `/users/ME/properties?name={key}` | PUT | `crates/chatsvc/src/settings.rs`, `crates/chatsvc/src/chat_settings.rs`, `crates/chatsvc/src/sound_settings.rs` | write user settings, also the missed activity emails | W | no |
| `/users/ME/drafts?view&pageSize&startTime` | GET | `crates/chatsvc/src/drafts.rs` | scheduled messages | R | no |
| `/users/ME/drafts`, `/users/ME/drafts/{id}` | POST, PUT, DELETE | `crates/chatsvc/src/drafts.rs` | create, reschedule, cancel scheduled message | W | no |
| `/threads/{id}/consumptionhorizons` | GET | `crates/chatsvc/src/receipts.rs` | member read receipts | R | no - no per-member read horizons in Graph |
| `/threads/{id}/members?view=msnp24Equivalent&selectMemberRoles=User%7CAdmin%7CGuest&pageSize=100` | GET | `crates/chatsvc/src/chat_listing.rs` | paged channel mention roster | R | yes, channel members when permitted |
| `/threads/{id}/properties?name=picture` | PUT | `crates/chatsvc/src/members.rs` (`set_picture`) | group chat picture (`URL@` + AMS `avatar_fullsize` view) | W | no - Graph has no chat picture |
| `/agents/{botMri}/invoke` (fallback region `de`) | POST | `crates/chatsvc/src/cards.rs` | adaptive card action invoke; feedback on an AI answer: `message/submitAction` with `{actionName: "feedback", actionValue: {reaction, feedback: "<form as JSON text>"}}`, `message/fetchTask` for the bot's own form (Teams web chunk 6095); apps in the message box and on a message (`crates/chatsvc/src/message_extensions.rs`, Teams web chunks 732464 and 273485): `composeExtension/query`, `selectItem`, `fetchTask`, `submitAction`, without a message id. The card goes out in the message's `cards` property with an `inline-compose-card` span in the text | W | no - Bot Framework invoke |

## Middle tier MT (`teams.cloud.microsoft/api/mt/{region}`, `teams.microsoft.com/api/mt/...`)

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/v2.1/me/calendars/calendarView?startDate&endDate` | GET | `crates/chatsvc/src/calendar.rs` | Teams calendar with join links; on-premises check when the people's calendars list fails | R | yes - `/me/calendarView` (Teams skypeTeamsData not mapped) |
| `/beta/me/calendarEvents?StartDate={start}&EndDate={end}` | GET | `crates/chatsvc/src/calendar.rs` | Classic Teams calendar range. The official Windows Teams client cache contains the range request; a read-only request to the Teams service returned an object with `type` and `value`. The [synthetic fixture](../../crates/chatsvc/tests/fixtures/classic_calendar_events.json) preserves the observed event keys. | R | partly - Graph calendar access depends on mailbox permissions |
| `/beta/me/calendarEvents/privateMeeting/schedulingService/create` | POST | `crates/chatsvc/src/calendar.rs` | Meet now | W | partly - `/me/onlineMeetings`; no ad-hoc chat unhide |
| `/beta/chats/{id}/apps/chatentitlements` | GET | `crates/chatsvc/src/cards.rs`, `cards/meeting.rs`, `cards/tab_apps.rs` | apps entitled in a chat, also which of them have a page for the side panel of a meeting or can be a tab | R | partly - `/chats/{id}/installedApps` |
| `/beta/users/apps/definitionsv2` | GET | `crates/chatsvc/src/cards/app_catalog.rs` | every app of the organization, in pages of 600: `value.appDefinitions`, and `value.continuationToken` for the header `x-ms-continuation`; only apps with a tab for `MeetingSidePanel` are kept | R | partly - `/appCatalogs/teamsApps` needs `AppCatalog.Read.All` |
| `/beta/chats/{id}/apps/entitlements` | POST | `crates/chatsvc/src/cards/meeting.rs` | add an app to the chat, when it is opened in a meeting or made a tab | W | partly - `POST /chats/{id}/installedApps` needs `TeamsAppInstallation.ReadWriteForChat` |
| `/beta/chats/{id}/apps/entitlements/{app}` | DELETE | `crates/chatsvc/src/cards.rs` | remove an agent's app from a chat, as the members list of Teams web does, or an app under "Manage apps" | W | partly - `DELETE /chats/{id}/installedApps/{id}` needs `TeamsAppInstallation.ReadWriteForChat` |
| `/beta/contactsv3/?pageSize=1000` | GET | `crates/chatsvc/src/contact_book.rs` | the contacts with their favorite and category tags; those tagged `Tagged` are followed for "Notify when available" | R | no - Graph contacts have no such tags, and our token has no `Contacts.ReadWrite` (403) |
| `/beta/contactsv3/{id}?isConcatenatedId=false`, `/beta/contactsv3/`, `/beta/contactsv3/{id}` | PATCH, POST, DELETE | `crates/chatsvc/src/contact_book.rs`, `followed_people.rs` | change, add and delete a contact, its favorite and categories; follow or stop following a person | W | no - as above |
| `/beta/users/apps/aggregatedEntitlements` (body `[]`) | POST | `crates/chatsvc/src/cards.rs`, `cards/tab_apps.rs` | apps installed for the user (personal scope, admin pre-installed), to find the app of a card's sender bot when the chat's list lacks it, and the apps offered as a tab | R | partly - `/users/{id}/teamwork/installedApps` |
| `/beta/users/apps/aggregatedEntitlements?appbarview=userpinned` (body `[]`) | POST | `crates/chatsvc/src/app_bar.rs` | pinned apps and their `appBarOrder` for the left app bar, and the other installed apps for "More apps" | R | no - Graph lacks `appBarOrder` |
| `/beta/users/apps/pinned` (`appBarPinnedApps`) | POST | `crates/chatsvc/src/app_bar.rs` | save the pinned apps and their order for the left app bar | W | no - Graph lacks `appBarOrder` |
| `/beta/users/apps/usage` | GET, POST | `crates/chatsvc/src/app_usage.rs` | the apps in the order of their last use, for "More apps" and the apps of a meeting; an opened app is noted by writing all lists of the answer again | W | no |
| `/beta/me/settings/appPolicy` | GET | `crates/chatsvc/src/app_bar.rs` | `isUserPinningAllowed`: whether the admin lets people pin apps | R | no |
| `/beta/commands/com.microsoft.teamspace.inputextension.giphy/execute?version=1.0` | POST | `crates/chatsvc/src/gifs.rs` | GIF search and trending | R | no |
| `/beta/users/sensitivityLabels?includeUnscopedLabels=true&applicableTo=teamwork&includeAllLabels=true` | GET | `crates/chatsvc/src/sensitivity_labels.rs` | names of the sensitivity labels, `[{id, name, displayName, subLabels}]`, for the `sensitivityLabelId` of an event and of `meetingCapability`. Source: worker bundle of Teams web (`allSensitivityLabelMiddleTierEndpoint`). Not tried on a real account. | R | partly - `/me/informationProtection/sensitivityLabels` |
| `/beta/users/sensitivityPolicySettings` | GET | `crates/chatsvc/src/sensitivity_labels.rs` | what the organization asks for: `isMandatory`, `downgradeSensitivityRequiresJustification`. Source: worker bundle of Teams web (`getSensitivityPolicySettings`) | R | yes - `/me/security/informationProtection/labelPolicySettings` (beta) |
| `/beta/usersettings/SetBusyOnBusySetting` | PUT | `crates/chatsvc/src/busy_on_busy.rs` | what happens with a call during another call: `{busyOnBusySetting: "PlayBusySignal" \| "RingUser" \| "RedirectAsUnansweredCall"}`; read as `voiceAdminSettings` with `useraggregatesettings`, only shown when `callingPolicy.busyOnBusyEnabledType` is `UserOverride`. Source: Teams web | W | no |
| `/beta/userSettings/breakthroughlist` | GET | `crates/chatsvc/src/priority_contacts.rs` | priority contacts, `{value: [<mri>]}`; they come through Do not disturb in the chat with them. Source: worker bundle of Teams web, read every 36 h there. | R | no |
| `/beta/userSettings/breakthroughlist/manage` | POST | `crates/chatsvc/src/chat_requests.rs` | add or remove a priority contact ("Manage VIPs"): `{add: [mri]}` or `{remove: [mri]}` | W | no |
| `/beta/userSettings/acceptlist/manage` | POST | `crates/chatsvc/src/chat_requests.rs` | accept the chat of somebody new, `{add: [mri]}`. The listing marks such a chat with `memberProperties.relationshipState.inQuarantine`. A group or meeting chat is accepted with PUT `v1/threads/{id}/members/{own mri}` and `{relationshipState: "Accepted"}`. Source: worker bundle of Teams web | W | no |
| `/beta/userSettings/blocklist`, `/manage` | GET, POST | `crates/chatsvc/src/chat_requests.rs` | blocked people `{value: [<mri>]}`; block with `{add: [mri]}`, unblock with `{remove: [mri]}`. Source: worker bundle of Teams web | R, W | no |
| `/beta/users/tenants` | GET | `crates/chatsvc/src/tenants.rs` | the account's tenants for the org switcher (`userType` member or guest; an account can be a member of several, the home one is the entry whose `userId` is the account's id in a session without a tenant); the home tenant id for search, links and Copilot (`crates/core/src/remote.rs`) | R | no - Graph lists only the tenant of the token |
| `/beta/users/fetchShortProfile?isMailAddress=true&...` | POST | `crates/chatsvc/src/user_profiles.rs` | names and ids of the people invited to a meeting, by address, for its breakout rooms | R | no |
| `/beta/users/fetchShortProfile?...&includeBots=true` | POST | `crates/chatsvc/src/bot_profiles.rs` | bot names and images | R | no |
| `/beta/users/useraggregatesettings` | POST | `crates/chatsvc/src/language_settings.rs`, `crates/chatsvc/src/busy_on_busy.rs`, `crates/chatsvc/src/sound_settings.rs`, `crates/chatsvc/src/messaging_policy.rs` | translation, voice and recording policy settings, messaging policy (`allowPriorityMessages`, `allowPasteInternetImage`, `allowStorylinePost`), and Storyline flags (`userResourcesSettings`, `teamsMessagingConfiguration`) | R | no |
| `/beta/users/languageAccountSettings` | PATCH | `crates/chatsvc/src/language_settings.rs` | translation preferences | W | no |
| `/beta/atpsafelinks/getpolicy/` | GET | `crates/chatsvc/src/safe_links.rs` | whether links go through Defender Safe Links at the click (`isATPSafelinksEnabled`, `cookie`, `webAffinitizedUrl`) | R | no |
| `/beta/users/getUserTranscriptMeetingSettings/tenant/{tenantId}/user/{userId}` | GET | `crates/chatsvc/src/transcript_settings.rs` | speaker attribution preference in live captions and transcripts (`attributionSettings.enableSpeakerAttribution`) | R | no |
| `/beta/users/updateUserTranscriptMeetingSettings/tenant/{tenantId}/user/{userId}` | PUT | `crates/chatsvc/src/transcript_settings.rs` | update speaker attribution preference in live captions and transcripts | W | no |
| `/beta/usersettings/{mri}/ringtonesettings` | POST | `crates/chatsvc/src/sound_settings.rs` | ringtone | W | no |
| `/beta/users/groupsSettings` (body: the own user id in a list) | POST | `crates/chatsvc/src/team_admin.rs` | whether the user may create teams, and whether names are checked | R | no - Graph has the organization's group settings, not what applies to the user |
| `/beta/teams/findJoinRequests` | POST | `crates/chatsvc/src/join_requests.rs` | who asks to join a private team | R | no - Graph has no join requests |
| `/beta/analytics/me/teams/summary-timeseries` | GET | `crates/chatsvc/src/team_activity.rs` | active users, guests, posts and replies of the teams of the user | R | partly - `/reports/getTeamsTeamActivityDetail` needs `Reports.Read.All` and covers the whole organization |
| `/beta/teams/joinRequestAdminAction?silentAction=false`, `/beta/teams/bulkJoinRequestAdminAction?silentAction=false` | POST | `crates/chatsvc/src/join_requests.rs` | accept or deny one or all of them | W | no - Graph can only add the person as a member, the request stays open |
| `/beta/teams/create` | POST | `crates/chatsvc/src/team_admin.rs` | create a team | W | yes - `POST /teams`, but the Teams web token has no `Team.Create` |
| `/beta/teams/{teamThreadId}`, `/beta/teams/{teamThreadId}/delete` | PATCH, DELETE | `crates/chatsvc/src/team_admin.rs` | rename a team, change its description or its privacy (`accessType` 1 private, 3 public), delete it | W | yes - `PATCH /teams/{id}`, `DELETE /groups/{id}`, but the Teams web token has no `TeamSettings.ReadWrite.All` / `Group.ReadWrite.All` |
| `/beta/teams/{teamThreadId}/teamSettings` | PATCH | `crates/chatsvc/src/team_settings.rs` | what members and guests may do, one setting for each request (`spaceAdminSettings` as a text with `userSettings` or `guestSettings`). Read from `spaceAdminSettings` of the team's thread | W | yes - `PATCH /teams/{id}`, but the Teams web token has no `TeamSettings.ReadWrite.All` |
| `/beta/teams/{teamThreadId}/joinCode` | GET, PUT, DELETE | `crates/chatsvc/src/team_settings.rs` | the code for joining a team: read, make a new one, remove it | R, W | no |
| `/beta/channels/{channelId}/email` | GET, POST, PUT, DELETE | `crates/chatsvc/src/channel_email.rs` | the email address of a channel: read, make one, say who can write to it, remove it | R, W | no |
| `/beta/teams/{groupId}/profilepicture?threadId={teamThreadId}` | POST | `crates/chatsvc/src/team_admin.rs` | change the picture of a team; the body is the picture | W | yes - `PUT /teams/{id}/photo/$value`, but the Teams web token has no `TeamSettings.ReadWrite.All` |
| `/beta/teams/{teamThreadId}/allchannels` | PUT | `crates/chatsvc/src/deleted_channels.rs` | the deleted channels of a team (`Channels` with `Type` and `State`) | R | no |
| `/beta/teams/{teamThreadId}/channels/{channelId}/restore` | PATCH | `crates/chatsvc/src/deleted_channels.rs` | bring back a deleted standard channel | W | no |
| `/beta/teams/{teamThreadId}/channels` | POST | `crates/chatsvc/src/team_admin.rs` | create standard channel | W | yes - `POST /teams/{id}/channels`, but the Teams web token has no `Channel.Create` |
| `/beta/teams/{teamThreadId}/channels/{channelId}` | PATCH, DELETE | `crates/chatsvc/src/team_admin.rs` | rename / delete standard channel | W | yes - `PATCH`/`DELETE /teams/{id}/channels/{id}`, no `Channel.ReadWrite.All` / `Channel.Delete.All` in the Teams web token |
| `/beta/teams/{teamThreadId}/channels/{channelId}` | PATCH | `crates/chatsvc/src/team_admin.rs` | switch a standard channel between Posts and Threads with `chatModalityType` | W | no documented Graph equivalent for writing this modality |
| `/beta/teams/{teamThreadId}/channels/{channelId}/members/{userMri}` | DELETE | `crates/chatsvc/src/team_admin.rs` | leave a private or shared channel | W | yes - `DELETE /teams/{id}/channels/{id}/members/{id}`, but the Teams web token has no `ChannelMember.ReadWrite.All` |
| `teams.microsoft.com/api/mt/emea//beta/meetings/v1/options/{tenant}/{organizer}/{thread}/0?monarch=true` | GET | `crates/calling/src/meeting_options.rs` | meeting options read | R | partly - onlineMeeting GET (organizer only) |
| `/beta/breakoutRoom/assignees/{tenant}/{organizer}/{thread}/{message}?iCalUid={id}&userThreshold=300` (`calendarEventId` instead of `iCalUid` for an event without one) | GET | `crates/calling/src/breakout_rooms.rs` | who can get a breakout room before the meeting, `[{email, mri, membership}]`. Source: scripts of Teams web (`fetchAssignees` in 669515, `components-breakout-rooms-app`), not tried on a real account | R | no |
| `/beta/meetings/v1/options/{...}/0/0?monarch=true` | POST | `crates/calling/src/meeting_options.rs` | meeting options write, one option per request (names from the options read; a locked or missing one is never written; the sensitivity label is `SelectedSensitivityLabel`, type `SensitivityLabelList`, `currentValue: {name, id}`; co-organizers are `CoOrganizers`, type `PeopleSelection`, `selectedPeople: [{upn, mri, objectId}]` instead of `currentValue`, chosen from `invitees` of the read answer; interpreters are `Interpretation`, type `Interpretation`, `currentValue: true` / `false` and `interpreters: [{upn, mri, objectId, source, target}]`, the languages from `languages` of the read answer; source of all three: Teams web, not tried on a real account; Facilitator is `IsGroupCopilotEnabled`, type `Boolean`, `currentValue: true` / `false`, source: live Teams web capture; the green room is `StagingRoomEnabled`, type `Boolean`, and Teams answers `UnsupportedStagingRoomPresenterCombo` when `PresenterOption` is not `SpecifiedPeople` or `OrganizerOnly`, source: Teams web, not tried on a real account) | W | partly - onlineMeeting PATCH (organizer only, not live) |
| `/beta/meetings/v1/facilitator/options/{user}/{thread}/0?monarch=true` | POST | `crates/calling/src/meeting_options.rs` | in-call Facilitator toggle (`{"options":[{"name":"IsGroupCopilotEnabled","type":"Boolean","currentValue":true\|false}]}`, source: live Teams web capture, 2026-12-29) | W | no |
| `/beta/meetings/fluidboard?threadId&organizerId&tenantId&meetingTitle` | GET | `crates/calling/src/whiteboard.rs` | meeting whiteboard URL | R | no |
| `/beta/meetings/v2/whiteboard?threadId&messageId&organizerId&tenantId` | POST | `crates/calling/src/whiteboard.rs` (`store_board_request`) | keep the address of the meeting's whiteboard, sent when its file is made, in a call or in the Whiteboard tab of the chat | W | no |

## Chat service aggregator CSA (`teams.cloud.microsoft/api/csa/{region}/api/v1`)

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/customemoji/metadata`, `/customemoji/metadata/{id}` | GET, POST, DELETE | `crates/chatsvc/src/custom_emojis.rs` | organization emoji for reactions and composer shortcodes, adding and deleting one | R/W | partly - beta `/teamwork/messaging/customEmojis` lacks the chat service reaction key |
| `/teams/{teamThreadId}/tagCards?tagType=team` | GET | `crates/chatsvc/src/pins/tags.rs` | Channel mention suggestions when the Teams session lacks `TeamworkTag.Read`; the tags of a team under "Manage tags" and who may change them (`teamTagSettings`) | R | yes, `/teams/{groupId}/tags` when permitted |
| `/teams/users/me/tenantTagSettings` | GET | `crates/chatsvc/src/pins/tags.rs` | whether the organization allows tags and who may change them | R | no |
| `/teams/{teamThreadId}/tagSettings` | PUT | `crates/chatsvc/src/pins/tags.rs` | whether members change the tags of a team, and tags from other apps (with `if-match`) | W | no |
| `/teams/{teamThreadId}/tags` | POST | `crates/chatsvc/src/pins/tags.rs` | create a tag with its people | W | yes - `POST /teams/{groupId}/tags`, needs `TeamworkTag.ReadWrite` |
| `/teams/{teamThreadId}/tags/{tagId}` | PATCH, DELETE | `crates/chatsvc/src/pins/tags.rs` | rename (with `if-match`) and delete a tag | W | yes - `PATCH`/`DELETE /teams/{groupId}/tags/{id}`, needs `TeamworkTag.ReadWrite` |
| `/teams/{teamThreadId}/tags/{tagId}/members?pageSize=200` | GET | `crates/chatsvc/src/pins/tags.rs` | who is in a tag | R | yes, `/teams/{groupId}/tags/{id}/members` when permitted |
| `/teams/{teamThreadId}/memberTags?tagType=team&action={add,delete}` | POST | `crates/chatsvc/src/pins/tags.rs` | add people to a tag and take them out | W | yes - `POST`/`DELETE /teams/{groupId}/tags/{id}/members`, needs `TeamworkTag.ReadWrite` |
| `/containers/{channelId}/posts?modality=conversational&teamId={teamThreadId}&...` | GET | `crates/chatsvc/src/pins/channel_feed.rs` | Threads channel feed: replies also sent to the channel, follow and unread state of each thread | R | no - Graph has no flag for the shared replies |
| `/teams/users/me/conversationFolders?...` | GET | `crates/chatsvc/src/pins/chats.rs`, `crates/chatsvc/src/pins/folders.rs` | pinned chats and folder tree | R | no |
| `/teams/users/me/conversationFolders?...` | POST | `crates/chatsvc/src/pins/chats.rs`, `crates/chatsvc/src/pins/folders.rs` | pin, unpin, reorder, create and move folder | W | no |
| `/teams/users/me/conversationFolders/{folderId}?...` | PUT, DELETE | `crates/chatsvc/src/pins/folders.rs` | rename, expand, sort, delete folder | W | no |
| `/teams/users/me/pinnedChannels` | GET, POST, DELETE | `crates/chatsvc/src/pins/channels.rs` | pinned channels | R/W | no |
| `/teams/users/me?isPrefetch=false&enableMembershipSummary=true` | GET | `crates/chatsvc/src/pins/teams.rs` | team and tab layout, sidebar order | R | partly - `/me/joinedTeams` + channels + tabs; no sidebar order |
| `/teams/users/me/crossposts` | POST | `crates/chatsvc/src/cross_posts.rs` | a new post in several channels | W | no |
| `/teams/users/me/crossposts/{id}` | GET, PUT, POST, DELETE | `crates/chatsvc/src/cross_posts.rs` | the channels of such a post, changing it, sending it again where it failed, deleting it everywhere | R/W | no |
| `/teams/users/me/crossposts/{id}/channels/{channel}?senderObjectId={user}` | DELETE | `crates/chatsvc/src/cross_posts.rs` | deleting it in one channel | W | no |
| `/chats/{id}/pinbar` | GET, POST, PATCH, DELETE | `crates/chatsvc/src/pins/pinbar.rs`, `pins/app_tabs.rs` | pinned messages with folders, tabs (add, rename, remove) | R/W | partly - `/chats/{id}/pinnedMessages` (flat, no folders) |
| `/chats/{id}/messages/languages/{language}` | POST | `crates/chatsvc/src/translate.rs` | chat message translation | R | no |
| `/teams/{team}/channels/{channel}/{root}/messages/languages/{language}` | POST | `crates/chatsvc/src/translate.rs` | channel message translation | R | no |
| `/translator/languages?locale={ui}` | GET | `crates/chatsvc/src/translate.rs` | supported languages | R | no |

## Notification settings NSS (`teams.cloud.microsoft/api/nss/{region}/v1`)

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/me/notificationSettings/channels/batch` | POST | `crates/chatsvc/src/channel_notifications.rs` | channel notification read (up to 100 ids) | R | no |

## Teams and channels provisioning (`teams.cloud.microsoft/fabric/{region}/templates/api`, token `https://templates.teams.microsoft.com/.default`, header `X-AnchorMailbox: OID:{me}@{tenant}`)

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/groups/{groupId}/archive?setSpoSiteReadOnlyForMembers=true`, `/groups/{groupId}/unarchive` | POST | `crates/chatsvc/src/team_admin.rs` | archive or restore a team | W | yes - `POST /teams/{id}/archive`, but the Teams web token has no `TeamSettings.ReadWrite.All` |
| `/teams/{groupId}/channels/{channelId}/archive?setSpoSiteReadOnlyForMembers=true`, `/teams/{groupId}/channels/{channelId}/unarchive` | POST | `crates/chatsvc/src/team_admin.rs` | archive or restore a channel | W | yes - `POST /teams/{id}/channels/{id}/archive`, but the Teams web token has no `ChannelSettings.ReadWrite.All` |
| `/teams/{groupId}/channels/{OID:group@tenant}/users?forceSync=false`, `/channels/{OID:group@tenant}/invitations`, `/channels/{OID:group@tenant}/linkedTeams?forceSync=false&allowAllTeams=true` | POST | `crates/chatsvc/src/channel_sharing.rs` | share a shared channel with people, with a team owner, with an own team | W | partly - `POST /teams/{id}/channels/{id}/members`, but the Teams web token has no `ChannelMember.ReadWrite.All` |
| `/channels/internal/{channelId}/sharedWithTeams` | GET | `crates/chatsvc/src/channel_sharing.rs` | the teams a channel is shared with | R | yes - `GET /teams/{id}/channels/{id}/sharedWithTeams`, but the Teams web token has no `Channel.ReadBasic.All` |
| `/users/me/invitations` | GET | `crates/chatsvc/src/channel_invitations.rs` | invites for a team of the user to shared channels | R | no |
| `/users/me/invitations/{id}/accept`, `/users/me/invitations/{id}/decline`, `/users/me/invitations/{id}` | POST, POST, DELETE | `crates/chatsvc/src/channel_invitations.rs` | accept or decline an invite, clear a denied one | W | no |
| `/teams/{groupId}/channels?forceSync=false` | POST | `crates/chatsvc/src/team_admin.rs` | create private or shared channel (`channelType` `Private` or `Shared`, `sharedWithParentTeam`) | W | yes - `POST /teams/{id}/channels` with `membershipType: private` or `shared`, no `Channel.Create` in the Teams web token |
| `/teams/{groupId}/channels/{OID:substrateGroupId@tenant}?forceSync=false` | PATCH, DELETE | `crates/chatsvc/src/team_admin.rs` | rename / delete private channel | W | yes - as for standard channels, same missing scopes |
| `/teams/{groupId}/channels/{OID:substrateGroupId@tenant}/restore` | PATCH | `crates/chatsvc/src/deleted_channels.rs` | bring back a deleted private or shared channel | W | no |

## Presence (`presence.teams.microsoft.com/v1`)

Base and token resource come from `POST {origin}/api/authsvc/v1.0/authz` (`crates/chatsvc/src/endpoints.rs`, `crates/chatsvc/assets/region_gtms.js`, parsed by `crates/chatsvc/src/presence/base.rs`), as in Teams with `enableAfdPresenceEndpoint`: requests go to `regionGtms.presenceUPS` (e.g. `teams.cloud.microsoft/ups/noam/`, `teams.microsoft.com/ups/gcc/`) with a token for `regionGtms.unifiedPresence` (e.g. `noam.presence.teams.microsoft.com`, `presence.gcc.teams.microsoft.com`, `presence.teams.microsoft.us`). Without `presenceUPS` they go to `unifiedPresence` itself; without an answer to `presence.teams.microsoft.com`. The same `authz` response supplies `middleTier`, `chatServiceAggregator`, `chatServiceAfd`/`chatService`, `amsV2`/`ams`, `calling_trouterUrl`, `calling_registrarUrl` and `calling_conversationServiceUrl` for commercial and Microsoft 365 Government (GCC / GCC High / DoD) tenants.

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/presence/getpresence/` | POST | `crates/chatsvc/src/presence/lookup.rs` | presence of many users (650 per call) | R | partly - `/communications/getPresencesByUserId` needs `Presence.Read.All`, which the web app tokens lack |
| `/presence/getpresence/` | POST | `crates/chatsvc/src/presence.rs` | own status (note, out of office, work location) | R | partly - `/me/presence`; no work location, no pinned note |
| `/pubsub/subscriptions/{endpointId}` | POST | `crates/chatsvc/src/presence/lookup.rs` | live presence push via Trouter | W | no - Graph change notifications need a public webhook |
| `/me/forceavailability/` | PUT | `crates/chatsvc/src/presence.rs` | set or clear availability | W | partly - `setUserPreferredPresence` |
| `/me/endpoints/`, `/me/endpoints/{endpointId}` | PUT, DELETE | `crates/chatsvc/src/presence.rs` | register this device as presence endpoint | W | no |
| `/me/reportmyactivity/` | POST | `crates/chatsvc/src/presence.rs` | active / inactive | W | no |
| `/me/publishnote` | PUT | `crates/chatsvc/src/presence.rs` | status note | W | partly - `setStatusMessage`; no "show when messaged" flag |
| `/me/workLocation/` | PUT | `crates/chatsvc/src/presence.rs` | work location | W | no |
| `teams.cloud.microsoft/loc/<region>/v1/me/ssid-allowlist` | GET | `crates/chatsvc/src/workplace.rs` | names of the organization's Wi-Fi networks, `{SSIDList: [..]}`. Base from `regionGtms.iC3LocationService`, token for `ic3.teams.office.com`, header `x-ms-endpoint-id` | R | no |
| `teams.cloud.microsoft/loc/<region>/v1/me/endpoints/{endpointId}/location/network`, `/location/wifiNetwork` | PUT, DELETE | `crates/chatsvc/src/workplace.rs` | sets the work location from the Wi-Fi network this device is on, or takes it back after leaving. 200 names the building, 207 is the office without a building, 404 an unknown place. Only when `teamsWorkLocationDetectionPolicy` allows it and the user turned it on (`placesSettings.autoUpdateLocationPreference`). Not tried live | W | no |

## Trouter (push)

| Host + path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `{origin}/api/authsvc/v1.0/authz` | POST | `crates/chatsvc/assets/region_gtms.js`, `crates/chatsvc/src/endpoints.rs`, `crates/chatsvc/src/realtime/host.rs` | Per-tenant `regionGtms` service and Trouter host discovery; `licenseDetails.isCopilot` says whether the chat header and the message box offer Copilot | R | no |
| `{calling_registrarUrl}` (fallback `{origin}/registrar/prod/V2/registrations`), `/{endpointId}` | POST, DELETE | `crates/chatsvc/src/endpoints.rs`, `crates/chatsvc/assets/trouter.js` (page worker uses the discovered URL only when it is same-origin, otherwise `location.origin`; personal stays the live-captured registrar; run by `crates/chatsvc/src/realtime/runner.rs`), `crates/chatsvc/src/realtime/native.rs` (native resolves paired `(host, registrar)` via `endpoints.rs`, defaults to `teams.cloud.microsoft` when discovery is disabled/pinned, and reuses the accepted registrar on `DELETE`) | register / unregister push endpoint | W | no |
| `wss://{host}/v4/c?...` (default `go-eu.trouter.teams.microsoft.com`) | WebSocket | `crates/chatsvc/assets/trouter.js`, `crates/chatsvc/src/realtime/host.rs` | messages, presence, call events | R | no - Graph notifications need a public webhook |
| `{trouterUri}callAgent/{callId}/...` | inbound | `crates/calling/src/trouter_events.rs`, `crates/calling/src/engine.rs` | callback URLs handed to the call controller | R | no |

## Substrate search (`substrate.office.com`)

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/search/api/v2/init?cvid&scenario=powerbar` | GET | `crates/chatsvc/src/substrate_search/mod.rs` | search session | R | no |
| `/search/api/v1/suggestions?...` | GET, POST | `crates/chatsvc/src/substrate_search/mod.rs` | zero-query and typeahead suggestions | R | partly - `/search/query`; no people or chat ranking |
| `/searchservice/api/v2/query` | POST | `crates/chatsvc/src/substrate_search/mod.rs` | message, people and file search (KQL). A file search needs the header `x-client-flights: EnableFileFiltersViaKQL` (Teams web sends it for everything but messages): without it the server ignores the `queryAnnotations` with the chat or channel, measured 2026-12-30 | R | partly - `/search/query` chatMessage, KQL subset |

## Outlook cloud settings (`outlook.office.com/ows/v1/OutlookCloudSettings`, token `https://outlook.office.com/.default`)

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/settings/?settingname=Should_Event_End_Early,shorten_event_scope,End_Short_meetings_by,End_long_meetings_by` | GET | `crates/chatsvc/src/outlook_cloud_settings.rs` | "Shorten duration for all events" (end early / start late, minutes for short and long events), applied to meetings made from the calendar grid. The Outlook calendar inside Teams web reads it here | R | no - not in `mailboxSettings` |

## Outlook calendar list (`outlook.office.com/owa/service.svc`, token `https://outlook.office.com/.default`)

The action is in the query, the JSON payload URL-encoded in the header `x-owa-urlpostdata`, the body empty. Without a browser `User-Agent` the service answers 500.

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `?action=GetCalendarFoldersV2&app=Calendar` | POST | `crates/chatsvc/src/outlook_people_calendars.rs` | People's calendars, own groups and people in "Other calendars": names, addresses, colours, order | R | no - `/me/calendarGroups` lists the groups without their people |
| `?action=GetUserConfiguration&app=Calendar` | POST | `crates/chatsvc/src/outlook_people_calendars.rs` | which calendars are ticked (`OWA.ViewStateConfiguration`, `SelectedCalendarsDesktop`) | R | no |
| `?action=UpdateUserConfiguration&app=Calendar` | POST | `crates/chatsvc/src/outlook_people_calendars.rs` | tick or untick; replaces the whole list | W | no |
| `?action=CreateCalendar&app=Calendar` | POST | `crates/chatsvc/src/outlook_people_calendars.rs` | Add from directory (`newCalendarName`, `parentGroupGuid`, `emailAddress`) | W | no |
| `?action=DeleteCalendar&app=Calendar` | POST | `crates/chatsvc/src/outlook_people_calendars.rs` | take a person off the list (only ids inside People's calendars) | W | no |
| `?action=SetCalendarHexColor&app=Calendar`, `SetCalendarColor` | POST | `crates/chatsvc/src/outlook_people_calendars.rs` | a person's colour; `SetCalendarColor` with `-1` is "Automatic" | W | no |
| `?action=CreateCalendarGroup&app=Calendar`, `RenameCalendarGroup`, `DeleteCalendarGroup` | POST | `crates/chatsvc/src/outlook_people_calendars.rs` | the user's own calendar groups; only an empty one is deleted | W | yes - `/me/calendarGroups`, but it lists the people's entries as missing, so an empty group cannot be told apart |
| `/api/v2.0/me/calendars/{id}/reorder`, `/api/v2.0/me/calendarGroups/{id}/reorder` | POST | `crates/chatsvc/src/outlook_people_calendars.rs` | Move up, Move down, Arrange by name (`PreviousDisplayOrder`, `NextDisplayOrder`) and Move to (`CalendarGroupId`); header `Prefer: exchange.behavior="ReorderCalendars"`; host `outlook.office.com` | W | no |

## Outlook contacts (`outlook.office.com/api/v2.0`, token `https://outlook.office.com/.default`)

| Path | Method | Code | Use | R/W | Graph instead |
|---|---|---|---|---|---|

## Profile card service "Loki" (`loki.delve.office.com`, then the host in `LokiUrl`, token `https://loki.delve.office.com/.default`)

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/api/v1/livepersonacard/configuration?cultureName=en-us` | GET | `crates/chatsvc/src/name_details.rs` | the account's host (`LokiUrl`) and what the organization allows (`Flights`: `editpronounsviewenabled`, `enablenamepronunciation`), once per session | R | no |
| `/api/v2/extendeduserinfo/pronouns?aadObjectId={id}&personaType=User` | GET | `crates/chatsvc/src/name_details.rs` | pronouns on the profile card: the `displayName` shown to `organization` | R | no - Graph has only the admin switch `/admin/people/pronouns` |
| `/api/v1/namepronunciation?AadObjectId={id}` | GET | `crates/chatsvc/src/name_details.rs` | the recorded name on the profile card, a WAV file in `AudioBlob` | R | no - Graph beta has only the admin switch `/admin/people/namePronunciation` |
| `/api/v2/extendeduserinfo/pronouns` | POST | `crates/chatsvc/src/name_details.rs` | the own pronouns: `entitiesToAdd` with `displayName`, `allowedAudiences` and the `id` of the ones before, or `entitiesToDelete`. Answers `succeeded` for each | W | no |
| `/api/v1/namepronunciation` | POST, DELETE | `crates/chatsvc/src/name_details.rs` | the own recorded name: `AudioBlob` (WAV, 16 kHz mono), `Id: AadSource`, `AllowedAudiences` | W | no |

## AMS (`de-prod.asyncgw.teams.microsoft.com/v1/objects`, Skype token)

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/v1/objects` (type `avatar/group`), `/v1/objects/{id}/content/avatar` (AMS makes the `avatar_fullsize` and `avatar_fullsize_transparent` views; those take no upload) | POST, PUT | `crates/chatsvc/src/ams.rs` (`upload_group_picture`), `crates/chatsvc/assets/ams_group_picture.js` | upload a group chat picture, readable by the chat's members | W | no |
| `/v1/objects` (type `sharing/videototranscode`, `sharingMode: Unknown`), `/v1/objects/{id}/content/{transcript_info,thumbnail,original}` (`original` in 4 MiB parts with `Content-Range`) | POST, PUT | `crates/chatsvc/src/ams.rs` (`upload_clip`), `crates/chatsvc/assets/ams_upload.js`; personal accounts `crates/chatsvc/src/personal/media.rs` | upload a recorded video clip | W | no - Graph has no upload for clips |

## Link previews (`*.asyncgw.teams.microsoft.com/urlp/v1/url`)

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/info?url={encoded}` | GET | `crates/chatsvc/src/links.rs` | OpenGraph preview | R | no |
| `/image/Thumbnail?url=...` | GET (binary) | `crates/chatsvc/src/links.rs` (host check `LINK_PROXY_HOST_SUFFIX`, reused by `crates/core/src/external_image.rs`) | preview thumbnail | R | no |
| `/image/original?url={encoded}` | GET (binary) | `crates/chatsvc/src/links.rs` (`image_proxy_url`), `crates/core/src/images.rs` (`pasted_image`) | image pasted from another site, fetched before upload like Teams web | R | no |

## Calling

| Host + path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `{calling_conversationServiceUrl}` (fallback `api.flightproxy.teams.microsoft.com/api/v2/epconv`) | POST | `crates/calling/src/signaling.rs`, discovery in `crates/chatsvc/src/endpoints.rs` | create conversation, subscribe meeting (including the pre-join roster), resolve meeting id | W | no - `/communications/calls` is app-only (bot registration), not a user client |
| Live chat or channel `conversationUrl` (server-provided) | POST | `crates/calling/src/signaling.rs` (`subscribe_meeting_at`) | subscribe to the running meeting's pre-join roster without a media invitation | W | no - Graph has no delegated live meeting roster |
| `https://api.flightproxy.skype.com/api/v2/cpconv` | POST | `crates/calling/src/signaling.rs` (`PERSONAL_CPCONV_URL`) | create personal Teams Free (`teams.live.com`) 1:1 call conversation using `X-Skypetoken` | W | no - personal Teams Free has no Graph calling API |
| `https://api.flightproxy.skype.com/api/v2/cp/{host}/{path}` | as link | `crates/calling/src/signaling.rs` (`FLIGHTPROXY_CP`, `routed_url_with_base`) | transport for personal `*.cc.skype.com` / `*.conv.skype.com` links via `X-Skypetoken` | R/W | no |
| `https://edge.skype.com/trap/tokens` | GET | `crates/calling/src/relay.rs` (`fetch_personal_relay_grant`) | TURN/relay token grant for personal WebRTC media via `X-Skypetoken` | R | no |
| `https://edge.skype.com/registrar/prod/v2/registrations` | POST, DELETE | `crates/chatsvc/assets/trouter.js` (`productContext: 'TFL'`) | register personal Trouter endpoint for incoming calls via `X-Skypetoken` | W | no |
| `api.flightproxy.teams.microsoft.com/api/v2/ep/{cc or conv host}/{path}` | as link | `crates/calling/src/signaling.rs` (`routed_url`) | transport for every `*.cc.skype.com` / `*.conv.skype.com` link | R/W | no |
| conversation controller links (server-provided): join, end for all, broker poll, updateEndpointState, publishState, removeState, sendMessage, addParticipant(AndModality), updateEndpointMetadata, admit, removeParticipant, mute, updateMeetingSettings, updateMeetingStates, updateMeetingLiveState (start the meeting from the green room), joinMeetingGroup and leaveMeetingGroup (language interpretation), updateParticipantRole, updateParticipantProperties (own name in the meeting), notificationLinks, leave, transfer | POST, PUT, GET, DELETE | `crates/calling/src/signaling.rs` | meeting join, roster, hand raise, spotlight, reactions, invite, lobby, mute, lock, roles, meeting timer, keep-alive, leave, transfer | R/W | no - no user-token call control in Graph; `updateMeetingSettings` partly via onlineMeeting PATCH |
| call leg links (server-provided, `*.cc.skype.com`): attach, progress, acceptance, callLeg, rejection, mediaAcknowledgement, applyChannelParameters, controlVideoStreaming, mediaAnswer, updateMediaDescriptions | POST, DELETE | `crates/calling/src/signaling.rs`, `crates/calling/src/call/`, `crates/calling/src/push.rs`, `crates/calling/src/engine.rs` | incoming call, SDP offer / answer, ringing, decline, hangup, keep-alive, renegotiation, video layout | W | no |
| content sharing controller (from the roster, `contentSharing.sessionInformation`) and its `notificationLinks` | POST | `crates/calling/src/signaling.rs` (`join_content_share_body`, `content_share_links_body`) | join a PowerPoint Live deck, whiteboard or app somebody presents, to be told about its changes and its end | W | no |
| `addModality` of the conversation, then `updateSessionState` and `contentSharingController` of the started session | POST, DELETE | `crates/calling/src/signaling.rs` (`share_content_body`, `board_state_body`, `end_content_share_body`) | share the whiteboard with the meeting, tell its address, stop sharing | W | no |
| recording / caption bot command URL (from roster) | POST | `crates/calling/src/signaling.rs`, `crates/calling/assets/caption_command.js` | recording start / stop, captions on / off, caption language | W | no - Graph only has post-meeting recordings and transcripts |
| `teams.cloud.microsoft/api/authsvc/v1.0/authz` | POST | `crates/calling/assets/caption_command.js` | Skype token for the bot command | R | no |
| `teams.microsoft.com/trap/tokens` | GET | `crates/calling/src/relay.rs` | TURN credentials | R | no |
| `gateway-world.az.relay.teams.cloud.microsoft` (GeoDNS default, auto-probed against `worldaz.tr.teams.microsoft.com` and `gateway-{in,eu,us}.az.relay.teams.cloud.microsoft`; TURN 3478 udp, 443 tcp, turns 443) | TURN | `crates/calling/src/relay.rs` | media relay | - | no |

Link parsing only (not requests): `crates/calling/src/breakout.rs` (breakout join links), `crates/calling/src/whiteboard.rs` (link and kind of shared content).

Teams on the web links (opened in a window, not requested by us): `crates/ui/state/src/call/web_call.rs` (meetup-join and chat links for the "Use Teams on the web for calls" setting).

## Teams CDN (`statics.teams.cdn.office.net`, no auth)

| Path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/evergreen-assets/audio/{file}.mp3` | GET | `crates/chatsvc/src/teams_cdn.rs` (URL), `crates/ui/desktop/src/notify/sound_cache.rs` (download) | notification sounds | R | no - static asset |
| `/evergreen-assets/stickerassets/{name}-250x250/{file}?v=5` | GET | `crates/chatsvc/src/teams_cdn.rs`, `crates/ui/state/src/stickers.rs` | stickers | R | no |
| `/evergreen-assets/funstuff/stickers/en-us/assets/{category}/Preview/{file}?v=5`, `/evergreen-assets/funstuff/meme/assets/Preview/{file}?v=5` | GET | `crates/chatsvc/src/teams_cdn.rs`, `crates/ui/state/src/stickers.rs` | sticker previews in the picker | R | no |
| `/evergreen-assets/personal-expressions/v2/assets/emoticons/{id}/default/{size}_anim_f{tone}.png` | GET | `crates/chatsvc/src/teams_cdn.rs`, `crates/ui/ui-kit/src/emoticons/mod.rs` | emoticon images | R | no |
| `/evergreen-assets/backgroundimages/config.json?v=7` + images from it | GET | `crates/chatsvc/src/teams_cdn.rs`, `crates/calling/src/background.rs` | call background catalog | R | no |
| `teams.public.onecdn.static.microsoft/evergreen-assets/illustrations/tfw/groupchatavatar/120/{name}.png` | GET | `crates/chatsvc/src/teams_cdn.rs`, `crates/ui/conversation/src/views/group_picture/presets.rs` | pictures that Teams offers for a group chat | R | no - static asset |
| `/evergreen-assets/togethermodescenes/{file}.png`, `/evergreen-assets/apps/scenes/{scene}/{id}_file.json?v=1.0` | GET | `crates/chatsvc/src/teams_cdn.rs`, `crates/ui/call-model/src/together.rs` | pictures of the scenes of together mode. The second address is only sent to the bot that draws the scene. | R | no |

## Workflows (`api.flow.microsoft.com`, token `https://service.flow.microsoft.com//.default`)

| Host + path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `/providers/Microsoft.ProcessSimple/galleries/public/teamsworkflowtemplates?$filter=...` | GET | `crates/chatsvc/src/workflows.rs` | templates of the "Workflows" dialog of a chat or channel, `{value: [{id, name, icons, configUrl}]}`. The filter names the category `microsoftteams_chat` or `microsoftteams_channel`. Source: scripts of Teams web (`services-store`, `workflowsManager`). | R | no |

## Third-party and SharePoint

| Host + path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `media*.giphy.com/...` (URL from message or GIF search) | GET | `crates/ui/state/src/remote_image.rs`, `crates/graph/src/content.rs` | GIF display | R | no |
| `{site}/_api/v2.1/shares/{shareId}/driveItem`, `/drives/{d}/items/{i}/listItem`, `/media/transcripts`, `/media/transcripts/{t}/streamContent`, `DELETE /items/{i}` | GET, DELETE | `crates/chatsvc/src/recap.rs`, `crates/chatsvc/src/transcripts.rs` | recording item, expiry, transcripts, delete recording | R/W | partly - Graph `/shares`, listItem, `/onlineMeetings/{id}/transcripts` (vtt only, meeting-scoped), `DELETE /drives/{d}/items/{i}` |
| `{site}/_api/v2.1/drives/{d}/items/{i}/requestAccess`, `/viewpoint/accessRequest` | POST, GET | `crates/chatsvc/src/recap.rs` | ask the owner of a recording for access, and whether they still have to answer | R/W | no |
| `{site}/_api/v2.0/shares/{shareId}/permission/checkAccess` | POST | `crates/graph/src/files.rs` | who of a chat can open a pasted link: `{recipients: [{objectId}]}`, answer `value[].hasAccess`, `canBeInvited`. Source: web worker inner~4 `_checkAccess` (`sharepoint-share-service`) | R | no, Graph has no such check |
| `{site}/_api/web/currentuser` | GET | `crates/session/src/strict_permissions/sharepoint_provenance.rs` | Manage access: who asks, as a user of the site | R | no, Graph's permissions have no site user |
| `{site}/_api/web/lists(guid'{list}')/items({id})` | GET | `crates/session/src/strict_permissions/sharepoint_provenance.rs` | Manage access: own rights on the item and whether it has its own permissions | R | no |
| `{site}/_api/web/lists(guid'{list}')/items({id})/RoleAssignments/GetByPrincipalId({p})` | GET | `crates/session/src/strict_permissions/sharepoint_provenance.rs` | Manage access: the direct grant before it is changed | R | no |
| pre-authenticated `downloadUrl` / `uploadUrl` (`*.sharepoint.com`, issued by Graph) | GET, PUT, DELETE | `crates/graph/src/files.rs` | file download, chunked upload | R/W | already Graph-issued; chunk PUT is the documented protocol |

## Local (not Microsoft)

| Host + path | Method | Module | Used for |
|---|---|---|---|
| `127.0.0.1:9222/json/*`, `ws://127.0.0.1:9222/devtools/page/{id}` | GET, PUT, WS | `crates/browser/src/http.rs`, `crates/browser/src/browser.rs`, `crates/session/src/session.rs` | drive headless Chrome |
| `127.0.0.1:{port}/mcp`, `/healthz` | HTTP | `crates/mcp/src/server.rs`, `crates/mcp/src/install/wsl.rs`, `crates/ui/agents-state/src/agent_api/mod.rs` | MCP server for agents |

## Graph calls made from service crates (for completeness)

`crates/chatsvc/src/calendar/reminders.rs` (`/me/reminderView`, snooze, dismiss), `crates/chatsvc/src/calendar/schedule.rs` (`/me/events`, RSVP, iCalUId lookup), `crates/chatsvc/src/recap.rs` and `crates/chatsvc/src/transcripts.rs` (`/chats/{id}/messages`, `/chats/{id}`, `/me/onlineMeetings`, attendance reports), `crates/calling/src/signaling.rs` (`/me`). These are Graph already.

## Meeting reminder push (unproven)

Teams may send a «push event 128» for meeting start reminders. No host/path is listed here because the event is **not proven** in captures or in the fork realtime parser (`EventKind` has no calendar-reminder kind). Reminder SoT remains Graph `reminderView` (see Graph section above). Research note: `docs/research/meeting-reminder-push.md`.

## Personal Teams Free

Sanitised capture of `https://teams.live.com/v2/` (2026-11-30). Query strings, account ids, thread ids, tokens and response bodies are not stored. Feature [#169](https://github.com/danieldaeschle/rusty-teams/issues/169) and ADR 0031. The work path still refuses this account until live personal start is wired (`AADSTS9002332` → `UnsupportedAccount`). Page-fetch only; `NativeHttp` stays work-only.

| Host + path | Method | Module | Used for | R/W | Graph? |
|---|---|---|---|---|---|
| `teams.live.com/v2/` | GET | `crates/session/src/app.rs` (`App::Personal`) | personal web app | R | no |
| `login.microsoftonline.com/consumers/oauth2/v2.0/authorize` | GET | (browser) | consumer sign-in | R | no |
| `login.microsoftonline.com/consumers/oauth2/v2.0/token` | POST | (browser) | consumer token | R | no |
| `login.microsoftonline.com/9188040d-6c67-4c5b-b112-36a304b66dad/oauth2/v2.0/token` | POST | (browser), `crates/chatsvc/assets/personal_cookie_fetch.js` | same token, consumer tenant. The app redeems the page's refresh token for `auth.fl` and `mtsvc.fl` when Teams web left the stored one expired | R | no |
| `teams.live.com/api/auth/v2.0/authz/consumer` | POST | `crates/chatsvc/assets/personal_cookie_fetch.js` | consumer authz → SkypeToken. Headers: Bearer (auth.fl.teams MSAL access token from page cache), `x-ms-client-type: desktop`, `x-ms-client-version: 27/24010100000`. Answer shape `{ skypeToken: { skypetoken, expiresIn, … }, regionGtms: { ams, … } }`; `ams` is the account's image host. Token stays in the page | R | no |
| `teams.live.com/api/csa/api/v3/teams/users/me/updates?syncToken={token}` | GET | `crates/chatsvc/src/personal/` | personal conversation list. Headers `X-Skypetoken`, `ms-ic3-product: tfl`, `ms-ic3-additional-product: Sfl` (required to include Skype-migrated chats). Empty syncToken is rejected; `0` is the initial sync; reuse `metadata.syncToken` from the answer on the next pass and fall back to `0` if rejected | R | no |
| `teams.live.com/api/csa/api/v1/teams/users/me/conversationFolders?supportsAdditionalSystemGeneratedFolders=true&supportsSliceItems=true` | GET | `crates/chatsvc/src/personal/chat.rs` | personal Favorites and custom chat sections with their order | R | no |
| `teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations?view=msnp24Equivalent&pageSize=200` (+ backwardLink) | GET | `crates/chatsvc/src/personal/` | full personal conversation list (including `19:uni01_…@thread.v2` and legacy `@thread.skype` chats). Headers `X-Skypetoken`, `ms-ic3-product: tfl`, `ms-ic3-additional-product: Sfl` | R | no |
| `teams.live.com/api/chatsvc/consumer/v1/threads/{thread}?view=msnp24Equivalent` | GET | `crates/chatsvc/src/personal/` | personal thread roster and properties (`members`, `topic`, `picture`). Headers `X-Skypetoken`, `ms-ic3-product: tfl`, `ms-ic3-additional-product: Sfl` | R | no |
| `teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/48%3Anotifications` | GET, PUT | `crates/ui/state/src/personal_sync.rs`, `crates/ui/state/src/activity/actions.rs` | consumer Activity feed horizons and messages (`ActivityFeed::with_conversation_url`), plus `mark_read` / `mark_all_read` using the same `ActivityFeed` writes. Headers `X-Skypetoken`, `ms-ic3-product: tfl`, `ms-ic3-additional-product: Sfl` | R/W | no |
| `teams.live.com/api/mt/beta/imageauth/cookie` | POST | `crates/chatsvc/assets/personal_cookie_fetch.js` | primes the middle-tier image auth cookie required by `profilepicturev2` (`Authorization: Bearer` from `mtsvc.fl.teams.microsoft.com`, `X-Skypetoken`, `x-ms-client-type: web`) | W | no |
| `teams.live.com/api/mt/v2.0/me/calendars/default/calendarView?StartDate&EndDate&shouldDecryptData=false` | GET | `crates/chatsvc/src/personal/calendar.rs` | the meetings of a personal account; from the web client's code, not captured |
| `teams.live.com/api/mt/beta/users/{mri}/` | GET | `crates/chatsvc/src/personal/media.rs` | a person's profile; `value.imageUri` is the address `profilepicturev2` needs, without it most people answer 404. Verified on 2026-12-15 | R | no |
| `teams.live.com/api/mt/beta/users/{mri}/profilepicturev2?size=HR64x64&imageUri={imageUri}`, or `&fetchSkypeAvatar=true` without a profile address | GET | `crates/chatsvc/src/personal/media.rs` | personal user avatar (`credentials: include`, cookie-authenticated; sending bearer or `X-Skypetoken` returns 401) | R | no |
| `*.asm.skype.com/v1/objects/{id}/{views,content}/*`, `*.asyncgw.teams.microsoft.com/v1/objects/{id}/{views,content}/*` | GET | `crates/chatsvc/src/personal/media.rs` | personal inline images, group chat pictures and file attachments via page-fetch with `Authorization: skype_token …` | R | no |
| `my.microsoftpersonalcontent.com/personal/{driveId}/_layouts/15/download.aspx?UniqueId={itemId}&Translate=false&ApiVersion=2.0` | POST | `crates/chatsvc/src/personal/media.rs` | personal OneDrive file attachment download (`application/x-www-form-urlencoded`, body `access_token=<my.microsoftpersonalcontent.com bearer>`). Verified live on `teams.live.com/v2/` (2026-12-29) | R | no |
| `graph.microsoft.com/v1.0/me/drive/root:/Microsoft%20Teams%20Chat%20Files/{filename}:/content?@microsoft.graph.conflictBehavior=rename&select=*,sharepointIds` | PUT | `crates/chatsvc/src/personal/files.rs` | personal Teams Free upload of a file up to 4 MiB (`Authorization: Bearer <graph.microsoft.com/files.readwrite>`, `scenario: UploadFile_TeamsMSAFile`, `scenariotype: AUO`, `fileextension`, `prefer: pacToken=N`). Verified live on `teams.live.com/v2/` (2026-12-29) | W | yes |
| `graph.microsoft.com/v1.0/drive/items/{itemId}/createLink` | POST | `crates/chatsvc/src/personal/files.rs` | personal Teams Free share link on send (`{"type":"edit"}`, `scenario: Share_TeamsMSA`, `scenariotype: AUO`). Returns `shareId` and `link.webUrl` (`https://1drv.ms/...`). Verified live on `teams.live.com/v2/` (2026-12-29) | W | yes |
| `graph.microsoft.com/v1.0/me/drive/root:/Microsoft%20Teams%20Chat%20Files/{filename}:/createUploadSession`, then `{uploadUrl}&select=*,sharepointIds` | POST, PUT | `crates/chatsvc/src/personal/files.rs` | personal upload of a larger file in parts of 10 MiB with `Content-Range`. The parts carry no token. Source: `ItemUploadService` in Teams web (`services-item-crud`) | W | yes |
| `graph.microsoft.com/v1.0/me/drive/items/{itemId}` | DELETE | `crates/chatsvc/src/personal/files.rs` | take back an uploaded file that was not sent (`scenariotype: AUO`). Source: the same service | W | yes |
| `{regionGtms.ams}/v1/objects/`, `…/{id}/content/imgpsh` (`us-api.asm.skype.com` in the test account) | POST, PUT | `crates/chatsvc/src/personal/media.rs` | upload an inline chat image (`pish/image`, readable by the conversation), `Authorization: skype_token …` in the page. The message links `/views/imgo` as an `AMSImage`, the view received personal messages carry. Verified in `48:notes` on 2026-12-15 | W | no |
| `us-api.asm.skype.com/v1/skypetokenauth` | POST | (browser) | Skype token | R | no |
| `experimental-api.asm.skype.com/v1/skypetokenauth` | POST | (browser) | Skype token, second host | R | no |
| `teams.live.com/api/mt/beta/users/me/` | GET | (browser) | own profile (MT bearer; not used as the ready probe) | R | no |
| `teams.live.com/api/mt/beta/users/searchUsers` | POST | `crates/chatsvc/src/personal/` | New-chat people lookup. Body `{ "emails": ["a@b.c"] }` and/or `{ "searchKeyword": "…" }`. Headers: `Authorization: Bearer` from page MSAL audience `https://mtsvc.fl.teams.microsoft.com/teams.mt.readwrite`, plus `X-Skypetoken`. Answer: map email → `{ userProfiles: [{ mri, displayName, email, type, … }], status }` | R | no |
| `teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/{thread}/messages` | GET, POST | `crates/chatsvc/src/personal/` | read and send messages. Header `X-Skypetoken`. `{thread}` not stored. Quote reply uses the same POST with `properties.qtdMsgs`. Verified in `48:notes` on 2026-12-03 | R/W | no |
| `teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/{thread}/messages/{messageId}` | PUT, DELETE | `crates/chatsvc/src/personal/chat.rs` | edit own message (`id`, `content`, `messagetype`, `contenttype`, `properties.edittime`) and soft delete (`?behavior=softDelete`). Verified in `48:notes`. Reply edits also carry the POST blockquote and `properties.qtdMsgs` | W | no |
| `teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/{thread}/messages/{messageId}/properties?name=emotions` | PUT, DELETE | `crates/chatsvc/src/personal/chat.rs` | add / remove reaction with `{"emotions":{"key":...,"value":...}}`; removal omits `value`. The key is the emoticon id (`fire`, `ok`), which is what the Teams client sends from its reaction picker: it draws a reaction by looking that id up, so a glyph sent as the key is stored but has no picture there. Verified in `48:notes` | W | no |
| `teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/48:notes/messages` | GET, POST | `crates/chatsvc/src/personal/` | notes chat messages | R/W | no |
| `teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/{thread}/properties` | PUT | `crates/chatsvc/src/personal/hosts.rs` | conversation properties | W | no |
| `teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/{thread}/properties?name=consumptionhorizon` | PUT, GET | `crates/chatsvc/src/personal/read_horizon.rs` | mark read. Body `{"consumptionhorizon":"{arrival};{now};{messageId}"}` (format shared with the work path, `crates/chatsvc/src/read_horizon.rs`); `GET` on the conversation returns `properties.consumptionhorizon`. Proven by a page probe on `48:notes` on 2026-12-04: `200`, value read back byte for byte, both the message-id and the `;0` form accepted, previous value restored. The capture saw no write because every opened chat was already read | W | no |
| `teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/{thread}/properties?name=consumptionHorizonBookmark` | PUT | `crates/chatsvc/src/personal/read_horizon.rs` | mark unread and clear the mark on read. Headers: `content-type: application/json`, `ms-ic3-product: tfl`, `ms-ic3-additional-product: Sfl` (and `behavioroverride: redirectAs404`, not injected by `personal_cookie_fetch.js` or `set_read_bookmark_request`). Body `{"consumptionHorizonBookmark":"{arrival};{now};{messageId}"}` to mark unread and `{"consumptionHorizonBookmark":"0;{now};0"}` to clear it when reading (formats shared with the work path, `crates/chatsvc/src/read_horizon.rs`). Verified live on `https://teams.live.com/v2/` in `48:notes` on 2027-01-02: both returned `200` | W | no |
| `teams.live.com/api/chatsvc/consumer/v1/users/ME/properties` | GET, PUT (`?name={key}`) | `crates/chatsvc/src/settings.rs`, `crates/chatsvc/src/chat_settings.rs`, `crates/chatsvc/src/sound_settings.rs` | personal user settings bag (`readReceiptsEnabled`, `userPersonalSettings`, `preferredSkinToneIndex`, `recentReactions`, `selfChatSettings`, `simpleCollabUserSettings`). Verified live on `https://teams.live.com/v2/` (2026-12-30): `GET` returned `200` with headers `ms-ic3-product: tfl`, `ms-ic3-additional-product: Sfl` (and `behavioroverride: redirectAs404`, not injected by `personal_cookie_fetch.js`); toggling Read receipts sent `PUT ?name=readReceiptsEnabled` with `{"readReceiptsEnabled":"false"}` (`200`, restored to `"true"`). Toggling Message density (`Comfy`/`Compact`) did not send a `PUT` on Teams Free web | R/W | no |
| `teams.live.com/api/mt/v2.0/me/calendars/default/calendarView` | GET | (not wired) | personal calendar view | R | no |
| `presence.teams.live.com/v1/presence/getpresence/` | POST | `crates/chatsvc/src/personal/presence.rs` | consumer presence of many users (`regionGtms.unifiedPresence`). Headers `X-Skypetoken` and `x-ms-client-consumer-type: teams4life`, body `[{ "mri": "8:live:…" }]`. Verified live: returns 200 (whereas `teams.live.com/ups/global/v1/presence/getpresence/` answers 401 `40102` for legacy Skype accounts) | R | no |
| `{noam,emea,apac}.presence.teams.live.com/v1/presence/getpresence/` | POST | `crates/chatsvc/src/personal/presence.rs` | the same request at the account's region, when the global host answers 301, which the page may not follow. An account that began as a Skype name is asked as `8:name` instead of `8:live:name`; each entry's `status` is 20000 for an existing account and 40401 for none. `noam` and both forms verified on 2026-12-15, `emea` and `apac` not | R | no |
| `teams.live.com/ups/global/v1/me/forceavailability/` | PUT | `crates/chatsvc/src/personal/own_status.rs` | set (`{"availability":"Busy"}`) or clear (no body) the own status of a personal account. Recorded on 2026-12-28 ([#984](https://github.com/danieldaeschle/rusty-teams/issues/984)). Headers: `Authorization: Bearer` from `mtsvc.fl.teams.microsoft.com` and `X-Skypetoken` together, `x-ms-client-consumer-type: teams4life`, `x-ms-client-type: cdlworker`, `x-ms-endpoint-id`, `behavioroverride: redirectAs404`. Without the bearer the service answers `401`. The place of the account is `regionGtms.presenceUPS` in the answer of `/api/auth/v2.0/authz/consumer` (seen on 2026-12-29: `https://teams.live.com/ups/global`), and a 404 can name another one in its `Location`, which Teams web follows | W | no |
| `teams.live.com/ups/global/v1/me/endpoints/`, `/me/endpoints/{endpointId}` | PUT, DELETE | `crates/chatsvc/src/personal/own_status.rs` | registers this device, so the account does not stay on Away. Same headers. The DELETE is taken from work accounts | W | no |
| `teams.live.com/ups/global/v1/pubsub/subscriptions/{epid}` | POST | `crates/chatsvc/src/personal/own_status.rs` | changes of the own status arrive on the live connection. Same headers. Others' presence is still read on request | W | no |
| `go.trouter.teams.microsoft.com/` | GET | (browser), `crates/chatsvc/src/realtime/host.rs` | Trouter bootstrap; captured default host for the personal client | R | no |
| `wss://go.trouter.teams.microsoft.com/v4/c` | WS | `crates/chatsvc/assets/trouter.js` (run by `crates/chatsvc/src/realtime/runner.rs` with `App::Personal`) | personal realtime control channel; `user.authenticate` carries `X-Skypetoken` in-page | R | no |
| `teams.microsoft.com/registrar/prod/v2/registrations` | POST, DELETE | `crates/chatsvc/assets/trouter.js` (personal variant) | Trouter registration with `X-Skypetoken`; `clientDescription.appId=SkypeSpacesWeb`, `templateKey=TFLSkypeSpacesWeb_2.0`, `platform=edgeChromium` | W | no |

Message list JSON matches the work chatsvc shape (`messagetype`, `content`, `from`, `originalarrivaltime`, …). CSA updates expose `chats[].id`. Personal page-fetch attaches `X-Skypetoken` from consumer authz inside the tab; Rust never holds that token. Sign-in ready looks for a fresh `auth.fl.teams.microsoft.com` MSAL access token in page storage. Middle-tier (`/api/mt/…`) calls need the separate page MSAL token for `mtsvc.fl.teams.microsoft.com` (also never held in Rust). `msgapi.teams.live.com` was not called.


## Open follow-ups

- Graph calls above live in `chatsvc` and `calling`, not in the `graph` crate.
- Prove or retire «event 128» with a Teams web capture before adding a Trouter subscription.
- `chatsvc` builds its service base URLs per module (`https://teams.cloud.microsoft/api/{chatsvc,mt,csa,nss}/{region}`); CSA base exists twice (`pins/mod.rs`, `translate.rs`). One `chatsvc` base-URL module would remove the repeats.
- `recap.rs` and `transcripts.rs` duplicate the Graph chat scan and SharePoint item lookup.
- Calling: `CHATSVC_REGION` is owned by `signaling.rs` and reused by MT modules; meeting options read and write use two hosts (`teams.microsoft.com` read with `emea//beta`, `teams.cloud.microsoft` write).
- Token exchange `authsvc/v1.0/authz` appears in `chatsvc/assets/region_gtms.js`, `chatsvc/assets/skype_token.js`, and `calling/assets/caption_command.js`.
- Region is hard-coded `emea` in several places (`recap.rs` `DEFAULT_REGION`, calling `CHATSVC_REGION`). Calling `epconv` follows `calling_conversationServiceUrl`, otherwise `api.flightproxy.teams.microsoft.com`.
