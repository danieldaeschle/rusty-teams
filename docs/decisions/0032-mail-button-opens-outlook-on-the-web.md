---
status: proposed
date: 2026-12-08
superseded-by:
---

# ADR 0032: The Mail button opens Outlook on the web; the native inbox is a debug view

## Context

Users want their unread mail count next to Teams and the full mailbox one click away, without a mail web app running all the time. Teams has no such button by default, so this is an own extra (GUARDRAILS "Own features", additive).

Options for the count: Graph `GET /me/mailFolders/inbox?$select=unreadItemCount` with the Teams client's `Mail.ReadWrite`, or the Outlook web app's own service through a second Outlook tab. Options for the mailbox: a native mail view, Outlook on the web embedded, or the browser.

A first version listed and previewed the inbox natively. Review (PR #266) pointed out that this grows a second mail client inside the app, with its own bugs and upkeep, while Outlook on the web already does all of it.

## Decision

The count comes from Graph, polled every 60 s and refreshed when the Mail tab is opened or left. No Outlook tab is kept for it (the retired Outlook tabs stay retired, see `crates/browser/src/targets.rs`).

A click on Mail opens Outlook on the web (`https://outlook.office.com/mail/`). On Windows it opens embedded in the Mail tab through the same WebView2 profile as the sign-in, so it is already signed in; it takes the whole content area, is hidden, not closed, when another tab opens, and is hidden while an app dialog or overlay covers it. Linux and macOS have no embedded web view, so the click opens the browser and the tab does not change.

The button is a local setting (Settings > General), on by default, never written to the Teams account. On Windows a second local setting, "Open Mail in the app" (on by default), sends the click to the browser instead: the page is then never loaded, and turning it off closes a loaded page.

The native inbox list and preview stay as a debug view, off by default: Settings > Help > "Debug Mail view". With it the Mail tab lists the inbox natively (Graph `GET /me/mailFolders/inbox/messages`, newest 50) and previews the clicked message (Graph `GET /me/messages/{id}`, `body` as HTML, rendered by the Teams message renderer, remote images not fetched), then marks it read. "Open in Outlook" switches to full Outlook as above; a second click on Mail goes back to the list. Without the debug view the list is never requested.

## Consequences

- By default no mail UI is kept here besides the button and its count: reading, replying, writing, attachments, images and search are Outlook's.
- If a tenant does not grant `Mail.ReadWrite` to the Teams client, the button shows no badge and the failure is written once to the diagnostics log.
- The debug view is not supported: it may be removed or changed without notice.
- With the debug view, opening an unread message in the preview marks it read at once, whatever the user's Outlook reading-pane setting. Mail bodies over 256 KiB are cut in the preview, with a pointer to Outlook. Parse errors never carry the mail content into the diagnostics log.
- Popups of the app that overlap the embedded page (tooltips of the app bar) sit behind it on Windows, as with inline videos.
- No mail toasts.
