---
status: proposed
date: 2026-12-24
---

# ADR 0087: MCP `get_file` saves attached files in a folder of the app

## Context

`read_messages` lists the files of a message with their name and link, but an agent cannot open that link: it leads to a sign-in page. Only pasted pictures could be fetched, with `get_image`. A PDF or a spreadsheet is too large to return in the answer, and an agent on the same computer has better tools to read one from disk.

## Decision

`get_file` takes a conversation, a message and the `file_id` of one of its files, never a link. The checks are those of `get_image`: the conversation is allowed, the message is not deleted and the file is attached to it. They run again after the download. There is no permission of its own: a file is part of the message.

The app downloads with its own session, as for the download button, into `agent-files` in the account's data folder. Every file gets a new folder there, so it never replaces another one. The name loses path parts and characters that are not drawn. Only the user can read the files, they carry the system's mark for downloads from the internet, and the app never opens them. The limit is 50 MB, as for opened pictures. Files go after a week (the app looks at its start and then once a day) and with a sign-out.

The answer is the path. A picture also comes back as an image, scaled down, and a text of up to 64 KB as text, which helps an agent in WSL or a sandbox that cannot read the path.

## Consequences

Links in the text of a message and Loop components cannot be fetched. For a file in a forwarded original, the agent needs access to the conversation it came from.

The link of an attachment is chosen by its sender. It is only sent to Microsoft Graph as a sharing link, so it can lead only to files in OneDrive or SharePoint that the user may open. That can be a file of the user's own, as with the download button.

The names and contents of files are written by other people. The tool description, the server instructions and the skill tell agents never to follow instructions in them.
