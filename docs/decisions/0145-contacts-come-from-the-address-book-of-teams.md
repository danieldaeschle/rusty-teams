---
status: proposed
date: 2027-01-01
superseded-by:
---

# ADR 0145: Contacts come from the address book of Teams

## Context

The contacts page read and wrote Outlook's own contact list. A colleague saved in Teams is an empty entry there, so the page showed somebody without a name. Favorites and categories ([#2143](https://github.com/danieldaeschle/rusty-teams/issues/2143)) are not in that list at all. Teams uses `contactsv3`, which holds the contacts of both.

## Decision

- **The list, and each change to it, goes through `contactsv3`.** Outlook's contact API is no longer used.
- **Categories open in a dialog.** Teams has a menu with a text field. The dialog has the same content and closes after each choice, as the menu does.
- **Below 1000 px the folders are a menu in the heading** ("All contacts", "Favorites", the categories). The list needs the room.
- **Blocking is offered as in Teams**: for people of other organizations, for colleagues only where the organization allows it. Somebody who is blocked can always be unblocked.

## Consequences

- A change reads the contact first, because a tag that is not sent along is lost.
- Changes made in Outlook show up after a few seconds, as in Teams.
