---
status: proposed
date: 2026-12-08
superseded-by:
---

# ADR 0032: Spell check uses Hunspell dictionaries, from the system or downloaded

## Context

Teams underlines misspelled words in the compose box and offers corrections on right-click. The setting is in Settings > General, under Language. A native client has to bring its own checker. [#334](https://github.com/danieldaeschle/rusty-teams/issues/334) asks for the same behaviour.

Options: call each OS spell checker (Windows `ISpellChecker`, macOS `NSSpellChecker`, nothing common on Linux); bundle dictionaries in the binary; or read Hunspell dictionaries with a pure Rust checker, from the system where they exist and downloaded otherwise.

## Decision

Spell check reads Hunspell `.aff`/`.dic` files with the `spellbook` crate. A system copy (`/usr/share/hunspell`, `~/.local/share/hunspell` and the like) wins. A language the system lacks is downloaded from [wooorm/dictionaries](https://github.com/wooorm/dictionaries), pinned to one commit, into the app's data folder. Default languages come from the OS and the app language, and a default that is missing is downloaded too. The language list and the user's own words stay in the local store, like other local settings.

## Consequences

- One code path on every OS. The binary does not grow by the size of 35 dictionaries.
- Adding a language the system lacks needs network access to raw.githubusercontent.com once. A failed download is shown in Settings. Adding the language again retries it.
- A new dictionary version needs a new pinned commit.
- Words added with "Add to dictionary" do not sync to the Teams account or to other devices.
