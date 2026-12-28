---
status: proposed
date: 2026-12-28
superseded-by:
---

# ADR 0123: App dialogs with a web page open inside the main window

## Context

A Teams app can open a dialog (task module) that shows its own web page. Teams draws it inside its window: a dimmed backdrop, a panel with the app's icon and name over the dialog's title, and the page below them ([#910](https://github.com/danieldaeschle/rusty-teams/issues/910)). On Windows the app opened these pages in a separate window of its own, and it ignored the `small`, `medium` and `large` sizes an app may ask for. Since [ADR 0119](0119-documents-in-the-main-window.md) the main window has a WebView2 view for documents and videos.

## Decision

- **Where:** in the main window, in the same backdrop and panel as a card dialog. The page is a WebView2 view placed over the panel's body. The app draws the frame (icon, name, title, close button).
- **One web view host:** dialogs, documents and videos share one WebView2 environment per account, so they share its sign-in and need no second environment on the same user data folder.
- **Size:** pixels as asked, or `small`, `medium` and `large` as 20, 50 or 60% of the window's width and 20, 50 or 66% of its height, as Microsoft documents them. The panel keeps a margin inside the window.
- **A dialog opened from a popped out chat** shows in the main window, like a card dialog.
- **Linux and macOS:** no WebView2. The page opens in the browser, as before.

## Consequences

- When the web view cannot start, the dialog opens in the separate window as before, so it still works.
- The page is a window above the app; the dialog counts as an open dialog, so inline videos stop and a document page stays below it.
- Inside the main window a page opens a browser window only from the user's click, as documents and videos do. The separate window still passes every request, as before.
- What the app draws over the dialog, such as Settings or a notification, is cut out of the page, as for documents.
