---
status: accepted
date: 2026-12-29
superseded-by:
---

# ADR 0125: The repository can move to another owner

## Context

The repository moves from a personal account to an organization. The apps already installed have to find the releases there. GitHub forwards the old name, but only until another repository takes it, for example when the old owner forks the project.

## Decision

- The app and `site/install.sh` ask GitHub's API for the releases by repository number (`/repositories/<number>/releases`). The number stays the same when a repository moves or is renamed.
- When the API refuses, the app reads the release feed of the website under the known name, and downloads from the repository the feed names.
- `crates/ui/base/src/repository.rs` holds the name and the number. `scripts/move-repository.sh <new owner>/<name>` writes a new name into the code, workflows, README, site, packages and the Homebrew cask.
- What is installed is still decided by the signature of the release key, never by the address.

## The move

1. Publish a release that has this change and give people time to update.
2. Transfer the repository in the GitHub settings. Do not create or fork a repository under the old name afterwards.
3. Run `scripts/move-repository.sh`, then build once from the main branch.
4. Check in the settings of the repository: Pages with the domain `rusty-teams.app`, the environment `release` with its signing key, `flake-bot`, the rules for branches and tags, and that the organization allows Actions to write.
5. Publish the next release and update to it from the one before.

## Consequences

- Versions before 0.13.0 ask by name and depend on GitHub forwarding it.
- The address by number is not in GitHub's documentation. It is where GitHub sends requests for a moved repository, and the website stays as the second way.
- AppImages carry the name of the owner that built them, for tools such as AppImageUpdate. Those also depend on the forwarding.
- `gh attestation verify` takes the owner that built the release: the old one for releases before the move, the new one after it.
- The app id `io.github.danieldaeschle.RustyTeams` stays. With another id, Flatpak would install a second app without the user's data.

## Alternatives

- **Keep asking by name:** works until the old name is used again, and then every installed app stops updating without a message.
- **A file with the current address on rusty-teams.app:** one more thing to keep running, and the number already does the same.
