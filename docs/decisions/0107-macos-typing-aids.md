---
status: accepted
date: 2026-12-27
---

# ADR 0107: The compose box follows the typing aids of macOS

## Context

On a Mac, text fields correct typos, start sentences with a capital letter, turn two spaces into a full stop and expand the user's own text replacements. The app draws its text fields itself, so macOS does none of that there ([#1775](https://github.com/danieldaeschle/rusty-teams/issues/1775)).

## Decision

- **The system settings decide.** The app reads what is on in System Settings > Keyboard and has no switch of its own. "Spell check" in the app turns the correction off, but not the rest.
- **`NSSpellChecker` corrects,** after a space or a punctuation mark. Hunspell still draws the underlines, on every system alike.
- **The languages chosen under Spell check count,** not only the language of the Mac: a word that is right in one of them stays, and only one of them corrects ([#2328](https://github.com/danieldaeschle/rusty-teams/issues/2328)). With no language chosen, macOS decides alone.
- **Text replacements come from the database of macOS,** `~/Library/KeyboardServices/TextReplacements.db`. It is opened for reading only, and nothing of it is stored, logged or sent. When it cannot be read, nothing is replaced.
- **Left alone:** code, links, mentions, hashtags, words with digits or capitals inside, and the words the user added. Cmd+Z takes a change back, and it does not come again.
- Only where messages are written: the compose box, the title of a post and the headline of an announcement. Not in search fields.

## Consequences

- The database has no documented format. When Apple changes it, the replacements stop and the rest goes on.
- Tables in a message are not covered yet.
