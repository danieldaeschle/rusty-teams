---
status: proposed
date: 2026-11-26
superseded-by:
---

# ADR 0026: The Mail tab reads the inbox natively and opens Outlook on demand

## Context

Users want their unread mail count next to Teams, a quick look at the inbox, and the full mailbox one click away, without a mail web app running all the time. Teams has no such button by default, so this is an own extra (GUARDRAILS "Own features", additive).

Options for the count: Graph `GET /me/mailFolders/inbox?$select=unreadItemCount` with the Teams client's `Mail.ReadWrite`, or the Outlook web app's own service through a second Outlook tab. Options for the mailbox: a native mail view, Outlook on the web embedded, or the browser.

## Decision

The count comes from Graph, polled every 60 s and refreshed when the Mail tab is opened or left. No Outlook tab is kept for it (the retired Outlook tabs stay retired, see `crates/browser/src/targets.rs`).

The Mail tab lists the inbox natively in the side column, read and unread, newest first, from Graph `GET /me/mailFolders/inbox/messages` (newest 50, sender, subject, preview, `isRead`, `webLink`), refreshed with the poll while the tab is open. Unread rows carry an accent bar, a dot and bold text. No web view exists in the list or the preview.

A click on a message previews it natively next to the list: Graph `GET /me/messages/{id}` (`body` as HTML), rendered by the same span parser and block layout as Teams messages, with one-column layout tables unwrapped and remote images not fetched (no tracking pixels). The message is then marked read (`PATCH isRead`), as Outlook does when it opens one; its row and the badge update at once. "Open in Outlook" in the preview, or the Outlook button of the list for the inbox, switches the tab to full Outlook on the web (the message's `webLink`, or the inbox): the list hides and Outlook takes the whole content area. A second click on Mail in the app bar goes back to the list and closes the web view, so it exists only in full Outlook.

On Windows it opens embedded in the main window through the same WebView2 profile as the sign-in, so it is already signed in; the page is hidden, not closed, when another tab opens, and hidden while an app dialog or overlay covers it. Linux and macOS have no embedded web view, so a click opens the message in the browser.

The button is a local setting (Settings > General), on by default, never written to the Teams account. On Windows a second local setting, "Open Mail in the app" (on by default), sends the click to the browser instead: the page is then never loaded, and turning it off closes a loaded page.

## Consequences

- The mail UI kept here is a read-only inbox list and preview; replying, writing, attachments, images and search are Outlook's.
- If a tenant does not grant `Mail.ReadWrite` to the Teams client, the button shows no badge and the failure is written once to the diagnostics log.
- Opening an unread message in the preview marks it read at once, whatever the user's Outlook reading-pane setting (mark after a delay, or never). The row turns read only when the server accepted it.
- Mail bodies over 256 KiB are cut in the preview, with a pointer to Outlook. Parse errors never carry the mail content into the diagnostics log.
- Popups of the app that overlap the embedded page (tooltips of the app bar) sit behind it on Windows, as with inline videos.
- No mail toasts, no other folders than the inbox.
