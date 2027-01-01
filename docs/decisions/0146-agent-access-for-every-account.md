---
status: proposed
date: 2026-12-31
---

# ADR 0146: Agent access for every account

## Context

ADR 0133 loads several accounts in one window, but agents and the `teams` command reach the first one only. Whoever wants an agent in a second account has to run a second process with `--account`, which ADR 0133 made unnecessary for everything else.

The risk is an agent that acts in the wrong account: the notes chat has the same id in every account, and two accounts can be members of the same chat.

## Decision

- Every loaded account has an agent service of its own: server, port, key, permissions, drafts and write windows. Access is off until the user turns it on for that account. A key opens the account it was made for and no other one.
- Permissions and key stay in the account's own cache. The other settings of the app are still shared (ADR 0133).
- Every call to the service names the account by the cache of its home org. There is no "current account" to fall back to: work that ends after the user switched accounts still ends in the account it began in. A message goes out only through a connection that writes to the same cache.
- Guest orgs stay as they were: agents work with the home org of an account.
- Drafts, the badge of the activity feed and the page Settings > MCP and CLI are the ones of the account in the window. The notification of a draft comes from any account and opens that account. The badge of the app counts the drafts of all of them.
- The first account keeps its port and the server name `teams`, so existing configs stay right. Another account takes the next port no loaded account has, and is `teams-<account>` in the config of an agent, such as `teams-account-2`. An account keeps its name when it becomes the first one after a sign-out. One that ran as a process of its own was `teams` there; its entries get the new name.
- A new key or port is written only into config entries that hold a key this account had before. An entry of the same name with another key belongs to somebody else, such as an account that signed out.
- A notice of an agent stands in the window whatever account or org it shows, with the account it is about, and its button brings that account to the window. Joining a meeting for an agent brings the account there at once, as showing a message for one already did.
- Agents that may use the app's settings can still quit and update the app and change settings that all accounts share, from every account: the permission says so.
- `teams --account <name>` asks that account, without the flag the first one.
- Agents that the app starts itself (agent runs, wake-ups, follow-ups) work with the first account only. The server of another account refuses the commands about them, and a run of Claude Code, Codex or Copilot has the installed entries of other accounts turned off. Other agents, such as Cursor and OpenCode, have no reliable option for that, and a program started through another one, such as `npx`, is not recognized: their runs can use every entry the user installed there.

One server with a prefix or a parameter for the account was the other way. One key would then open every account, and an agent that forgets the parameter would act in the wrong one.

## Consequences

- An agent that works in two accounts has two servers in its config.
- An account that ran as a process of its own before and had agent access there keeps it once it is on the list of ADR 0133: it is the account's own setting. If its port is the one of an account loaded before it, it gets another one. The app writes the new address into the configs that hold its key; agents that were set up by hand need it from the settings.
- An entry whose key is out of date is no longer replaced when the key or port changes, unless an earlier write did not reach it: the app remembers the replaced keys until every config is written, also after a restart. The settings show other outdated entries, and one click installs them again.
