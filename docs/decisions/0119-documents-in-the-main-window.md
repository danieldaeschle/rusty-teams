---
status: accepted
date: 2026-12-28
superseded-by:
---

# ADR 0119: Office files and PDFs open in SharePoint's page inside the main window

## Context

Teams opens Word, Excel, PowerPoint and PDF files inside its own window, and lets the user pick Teams, the desktop app or the browser under Settings > Files and links ([#181](https://github.com/danieldaeschle/rusty-teams/issues/181)). The app always sent them to the browser or the desktop app. On Windows it already has a WebView2 view inside the main window, signed in as the account, for videos stored in SharePoint.

## Decision

- **What shows the file:** SharePoint's own page (`?web=1`) in that web view. The app does not render or edit Office files itself.
- **Which files:** Word, Excel, PowerPoint and PDF files on SharePoint and OneDrive for Business. Everything else opens as before.
- **Where:** in place of the chat list and the conversation, as in Teams. The app bar, the title bar and the search stay. Close, Back or any other page ends it. A file opened in a popped out chat shows in the main window.
- **Setting:** "This app" is a third choice and the default on Windows, as in Teams. The link menu "Open in" offers it as well.
- **Menus and dialogs:** the web view is a window above the app, so what the app draws over the page is cut out of it (`Window::blocking_bounds_over` in `vendor/gpui-pre`).
- **Updates:** the app does not restart into an update while a document is open.
- **Linux and macOS:** they have no such web view. The choice is not there and files open in the browser.

## Consequences

- The page may only go to Microsoft's hosts. A link in a document opens in the browser.
- When the web view cannot start, the file opens in the browser.
- A menu that covers the whole window to catch clicks hides the page while it is open.
