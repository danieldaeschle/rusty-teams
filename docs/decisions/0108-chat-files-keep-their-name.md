---
status: accepted
date: 2026-12-27
superseded-by:
---

# ADR 0108: A chat file keeps its name when the name is taken

## Context

Files sent in a chat go to "Microsoft Teams Chat Files" in the sender's OneDrive. A folder cannot hold two files of one name. Teams asks whether to replace the old file, which changes it in the old message too, or to upload a copy with a number in its name. We added the number without asking. The message showed the right name, but in OneDrive, and for people who download it with Teams, the file was called "Report 1.docx".

## Decision

- **Chats:** the first "Report.docx" goes to "Microsoft Teams Chat Files" as before. When the name is taken, the file goes to the folder "1" below it, then "2" and so on. There is no question, the name stays, and the file in the old message does not change.
- **Channels:** files of messages keep the number in the name. Their folder is the Files tab, where everybody would see the extra folders.
- **Files tab of a channel:** two files of one name in one folder are not possible in SharePoint. Teams' question (replace or upload a copy) stays right there, see [#1127](https://github.com/danieldaeschle/rusty-teams/issues/1127).

## Consequences

- The OneDrive of the user gets a few numbered folders. They are used again for other names.
- Removing an unsent file leaves its numbered folder, which may be empty.
