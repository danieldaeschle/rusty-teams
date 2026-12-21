---
status: proposed
date: 2026-12-08
superseded-by:
---

# ADR 0033: Spell check uses Hunspell dictionaries, from the system or downloaded

## Context

Teams underlines misspelled words in the compose box and offers corrections on right-click. Teams has the switch in Settings > General; here it has its own Spell check section there. A native client has to bring its own checker. [#334](https://github.com/danieldaeschle/rusty-teams/issues/334) asks for the same behaviour.

Options: call each OS spell checker (Windows `ISpellChecker`, macOS `NSSpellChecker`, nothing common on Linux); bundle dictionaries in the binary; or read Hunspell dictionaries with a pure Rust checker, from the system where they exist and downloaded otherwise.

## Decision

Spell check reads Hunspell `.aff`/`.dic` files with the `spellbook` crate. A system copy (`/usr/share/hunspell`, `~/.local/share/hunspell` and the like) wins. A language the system lacks is downloaded from [wooorm/dictionaries](https://github.com/wooorm/dictionaries), pinned to one commit, into the app's data folder, only when the user adds it in Settings. Each file must match the SHA-256 stored in the language catalog, or it is not saved. Default languages come from the OS and the app language, limited to those with a dictionary on the device, so nothing is downloaded without a click. The language list and the user's own words stay in the local store, like other local settings.

## Consequences

- One code path on every OS. The binary does not grow by the size of 35 dictionaries.
- Windows has no system Hunspell dictionaries, so there spell check starts with no language until the user adds one. Using the Windows spell checker instead, as Teams does, is left for later.
- Adding a language the system lacks needs network access to raw.githubusercontent.com once. A failed download is shown in Settings. Adding the language again retries it.
- A new dictionary version needs a new pinned commit.
- Words added with "Add to dictionary" do not sync to the Teams account or to other devices.
