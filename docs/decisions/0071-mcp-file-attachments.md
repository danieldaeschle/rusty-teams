---
status: proposed
date: 2026-12-17
---

# ADR 0071: MCP drafts keep a snapshot of each attached file

## Context

An agent has to write base64 data token by token. A PDF of a few hundred kilobytes is already too long for that, so an agent on the same computer needs to name the file by its path. But a path can point to different contents by the time the user sends the draft, the app may read files the agent may not, and an agent on another machine has no path to give.

## Decision

Each entry in `write_message.files` is either `{path}`, a file on the app's computer, or `{name, data_base64}`. The app reads a path when the message is written and saves the bytes with the draft either way, using the existing attachment rows with format `application/octet-stream`. The review card shows names and sizes, and the folder of a file the app read itself.

A message with a path always waits for the user, also when review is off or a write window is open. Otherwise an agent misled by a message could send a private file nobody looked at. The agent cannot rename such a file, and the app follows links before it reads: the card shows the name and folder of the file that is really sent. Only absolute paths are accepted, and on Windows only ones that lead to a local drive, so no mapped network drives either: opening a network path there would sign in to a server the agent picked.

Sending uses the same upload destination and sharing operations as the composer. Editing hands the bytes to the composer, which starts its usual uploads.

## Consequences

An agent in WSL sees other paths than the Windows app, and one on another machine has none in common. Both get an error that points to `data_base64`.

A hard link looks like any other file, so the card shows the name the agent gave. The app opens the file and names it by the path the open file has, links followed, so a program that swaps the file or a folder afterwards cannot make the card name another file than the one sent. Names with characters that are not drawn, direction marks or line breaks are refused, so that hidden characters cannot make one name pass for another. The answer to `write_message` tells the agent whether a file can be read, is empty or is too large, before the user sees the card. With other attachments of a chosen size it can work out how large the file is. It never gets the contents. A mapped network drive or a symbolic link to a network share is opened to find out where it leads, before the app refuses it. On Linux and macOS a path into a mounted share is read like any other, and `write_message` waits as long as the share does.

Up to four files and four inline images share a 16 MiB decoded budget within the 24 MiB request limit. A restart restores the draft for review. Once uploads succeed, one transaction replaces the pending draft with an outbox message containing the file references. Delivery retries reuse those references.

While files upload, the draft holds its conversation: the agent's next message there is refused until the message with the files is queued, so it cannot replace them. From then on both are sent like any two messages: nothing waits for the first one to arrive. When an upload fails or a message that goes out without review cannot be sent, the draft waits for the user and the agent gets a `proposal_held` event. From then on a new message replaces it like any other draft. Write access is checked around every upload only for messages that go out without review. A draft the user sends or edits is the user's own action.

When the user discards the draft during an upload, the app deletes what it already uploaded. As in the composer, it does not try again when that fails, and files uploaded just before the app closes stay in OneDrive or in the channel's folder.

The composer keeps attached files with their chat until the app closes, but does not save them with the draft, whoever attached them. A draft moved there with Edit loses its files when the user closes the app before sending, and the agent has to write it again. In a channel, the files move along when the user opens the reply box of another post.
