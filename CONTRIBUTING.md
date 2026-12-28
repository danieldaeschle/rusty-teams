# Contributing to Rusty Teams

Most of this code is written with AI agents, and that is welcome here. Just say which model did the work.

## Before you start

| Step | What |
|---|---|
| 1 | Read [GUARDRAILS.md](GUARDRAILS.md): where the app must match Teams and where it may differ. It wins over any habit. |
| 2 | The goal is every Teams feature that can be built. No feature is ruled out in advance. If one needs a licence or a tenant setting, say in the issue whether you can test it. |
| 3 | Search open pull requests and issues for the same topic. For a feature, open an issue first and wait for the `status: accepted` label. |
| 4 | Read the notes under [docs/decisions/](docs/decisions/README.md) for the area you touch. |

### Linux: X11

Wayland is the supported Linux session. X11 is a best-effort fallback, not a fully supported target. Before implementing an X11-only fix, ask in the existing issue (or open one) whether the change is in scope. Maintainers may accept targeted fixes for serious problems, such as crashes, on a case-by-case basis. A `wm: x11` label records the affected session; it does not mean an X11-only fix has been accepted.

## AI use

| Rule | Detail |
|---|---|
| Name the model | Every pull request names the tool and model that wrote the change. It tells the reviewer how closely to look. "None" is a valid answer. |
| Review before the PR | At least two independent reviews of the local diff, each by a reviewer that did not write the change (a fresh agent session or subagent, or a review command). Fix or answer every valid finding and list them in the PR. Details in [AGENTS.md](AGENTS.md#before-you-open-the-pr). |
| Report only what ran | Say what you tested and what you could not run. No "works" without a run. A change under `crates/` or `vendor/` names the app version and the OS with its version (`Tested: 0.6.1 on Linux (Fedora 43)`, not only `on Linux`). A bug report names the same version and OS where it happens. |
| Keep it short | A summary of a few sentences. Long generated descriptions get sent back. |
| No real data | Nothing from a real Teams account in code, tests, logs or screenshots: no names, chats, ids or tokens. Use `--demo`. |

## Pull requests

- One topic per pull request. No unrelated refactors, no formatting of files you did not change.
- Fill in the template. The PR gate below checks it.
- CI runs the tests on Linux and Windows for every pull request that is not a draft.
- Commit and PR title format: `type(scope): message`, with `type` one of `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `chore`, `ci`, `build`, a lowercase scope and no emoji.
- The PR title becomes the squash commit and a line in the release notes (`feat` under New, `fix` under Fixes). Write it as a user would read it: `fix(chat): a sent image no longer blinks`, not `fix(chat): handle download race`.
- Rebase on `main` instead of merging it in. Answer actionable review comments or say that you will not.

## When a PR is ready for review

Open a PR ready for review once it is done, not as a draft: a draft is not reviewed, and the gate does not check it until it has been marked ready once. A bot check (`PR gate`) runs on every PR that is not a draft. Until it passes, the PR gets `status: needs info`, a comment that lists what is missing, and goes back to draft; mark it ready again once the items are added. It updates on every edit and push. A PR that stays `status: needs info` for 14 days is closed and can be reopened any time.

| Gate | Rule |
|---|---|
| Title | `type(scope): message`, from the user's view |
| Template | Summary, AI model, Tests and Review filled in, not just the hints |
| Problem | No link to an issue (`#123`, `Closes #123`, `Part of #123` or the issue URL): a Problem section says what is wrong or missing, when a user hits it (steps or when/then) and what should happen instead |
| Issue first | A `feat` PR links an issue labelled `status: accepted`. Any link counts, `Closes` is not needed |
| Screenshot | A change to UI code (`views/`, `settings/` and `agents/` in `app` and the feature crates, toasts and call cards in `notify/`, `crates/ui/ui-kit/src/`, `locales/`) shows the changed area with demo data, or ticks "No visible change" with a reason |
| Tests | What ran and what did not. A change under `crates/` or `vendor/` names the app version and the OS with its version (`Tested: 0.6.1 on Linux (Fedora 43)`, not only `on Linux`). A change to Windows-only code says whether it was built on Windows |
| Affects | A change under `crates/` or `vendor/` says on which systems the app changes: `Affects: all`, a list (`Affects: Linux, macOS`), or `Affects: none` for a refactor or test nobody notices. The triage bot sets the `platform:` labels from it |
| Review | At least two independent reviews, each finding fixed or answered |
| Scope | No planning folders (`openspec/`, `.specify/`, `.kiro/`). A change to `vendor/` says why in the description |
| Open PRs | At most 5 open PRs, drafts included |

A PR that passes gets `status: needs review` and goes into the review queue. `gate: no visual` and `gate: skip` are for maintainers only.

## Labels

Labels say only what GitHub does not show on its own. Review state (approved, changes requested), drafts, assignees, linked pull requests and the reason an issue was closed (completed, not planned, duplicate) are GitHub's own and have no label. Issues have a type (Bug, Feature, Task) instead of a `bug` or `enhancement` label: the bug report form sets Bug, and the triage bot sets the type from a `Bug:` or `Feature:` title, or from a model's reading of the issue. Pull requests get no such label, because the title type (`fix`, `feat`, `docs`) already says it.

| Label | Meaning | Set by |
|---|---|---|
| `status: needs info` | Waiting for the author: details missing from a bug report, or a PR that fails the PR gate | Triage bot, PR gate, maintainers |
| `status: accepted` | A maintainer agreed to the feature. A `feat` PR needs a linked issue with this label | Maintainers |
| `status: needs review` | The PR passed the gate and waits for a maintainer | PR gate |
| `status: needs testing` | Code reviewed, waits for a maintainer to test it with a real account. Replaces `status: needs review` | Maintainers |
| `priority: P0` | Drop everything: the app does not start, calls fail for everyone, data loss, a security issue. A hotfix release if needed | Maintainers |
| `priority: P1` | Next release: an important feature is broken, or the app clearly differs from Teams | Maintainers, triage bot |
| `priority: P2` | Normal: the default for accepted work | Maintainers, triage bot |
| `priority: P3` | Some day: nice to have, or a large feature without a plan (the backlog) | Maintainers, triage bot |
| `area: …`, `platform: …`, `distro: …`, `desktop: …`, `wm: …`, `version: …` | Where it happens. On a PR the platform labels say which systems the change affects, all three for `Affects: all`. The version label is the minor release a bug was reported on | Triage bot, maintainers |
| `deviation` | The app behaves differently from Teams where [GUARDRAILS.md](GUARDRAILS.md) says it must match | Maintainers |
| `good first issue`, `help wanted` | A good start for new contributors, or a change we would like someone to pick up | Maintainers |
| `gate: no visual`, `gate: skip` | PR gate overrides | Maintainers only |
| `stale` | A PR has waited on its author for 14 days (merge conflict, failing check or requested changes, and no push or comment from the author). It is closed 14 days later unless the author acts | Stale PR bot |
| `closed: stale` | A PR the stale PR bot closed. Its code stays: a maintainer can pick it up and finish it | Stale PR bot |
| `keep open` | The stale PR bot leaves this PR alone | Maintainers |
| `dependencies` | A dependency update | Dependabot |

Every open issue has exactly one priority. The triage bot's priority on a new issue is a first guess until a maintainer looks; an issue without one is waiting for a maintainer. Pull requests carry no priority; they follow their issue.

When an issue is opened, the triage bot asks a model through the Copilot CLI (`.github/scripts/ai_triage.py`, repository secret `COPILOT_GITHUB_TOKEN`) for the type, area, priority (P1 to P3) and missing details, and applies them only where nothing is set yet. It never sets `priority: P0` or `status: accepted` and never closes an issue; when it thinks an issue may be a P0 it sets P1 and asks a maintainer. Maintainers correct what it set, and the bot never undoes a correction. An edit of the issue counts as the author's answer to the details it asked for, and updates the area, platform, distro, desktop, wm and version labels where the new text says something else than before. A bug that names a source file under `crates/` or links to one is not asked for details. When no model answers, the issue simply waits for a maintainer.

## Build and test

Build setup is in the [README](README.md#build-from-source), the Windows cross build in [docs/build-windows.md](docs/build-windows.md). The everyday commands (demo run, format, tests, UI check) are in [AGENTS.md](AGENTS.md#commands).

A new dependency must have a license from the `allow` list in [deny.toml](deny.toml) and come from crates.io. The Dependencies workflow checks this, and known security advisories, with `cargo deny check`. It runs when `Cargo.toml` or `Cargo.lock` changes, and every Monday. The release build writes `THIRD_PARTY_LICENSES`, the notices every package ships, from the dependencies. The same workflow fails when a new crate has no license text: add it to `packaging/licenses/` (`python3 .github/scripts/third_party_licenses.py --check` names the crate).

## Translations

App strings are `crates/ui/base/locales/<code>.yml`. `en.yml` is the source. Copy it to a new code, translate the values, and leave the keys and `%{placeholders}` as they are. Keep each value on one line. A new language may start incomplete: add it to `PARTIAL_LOCALES` in `crates/ui/base/src/ui_locale.rs`, and its missing keys stay English. Every other language has every key, and a test keeps it that way: **a change that adds a key to `en.yml` adds it to each complete language too.** Once a partial language has every key, the test asks you to take it off the list. Set `meta.native_name` to the language's own name (`Français`, not `French` and not `English`). Settings lists every language file under that name. A debug build (`cargo run -p app`) reads the files when it starts, so a changed text needs a restart, not a rebuild. German in this repository uses Swiss spelling (`ss`, never `ß`).

## Code

- Every feature has its own crate. The layers and their rules are in [AGENTS.md](AGENTS.md#crate-layers).
- Small modules, full variable names (`request_id`, not `rid`).
- Comments only where the code cannot show the reason: ordering, timing, a workaround for outside behaviour.
- Every non-Graph endpoint sits behind its own named module.

## UI

- Divider lines run to both panel edges.
- Paddings are aligned: bottom equals side.
- Soft surfaces, no hard 1 px outlines.

## Testing with a real account

Use your own account or a test tenant and follow the table in [GUARDRAILS.md](GUARDRAILS.md#testing-with-a-real-account). Clean up afterwards.
