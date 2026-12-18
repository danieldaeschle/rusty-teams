---
status: proposed
date: 2026-12-16
superseded-by:
---

# ADR 0046: Protocol-native persistent sessions for the chat Agents panel

## Context

PR #947 introduced the chat header Agents panel using stateless one-shot CLI runs (`claude -p`, `copilot -p`, etc.) that pasted prior turns back into the prompt, dropped progress events, and relied solely on CLI flags for read-only tool limits.

Options were:
1. Keep stateless one-shot runs with bounded prompt history.
2. Drive each supported vendor CLI through its official programmatic interface (Claude Code bidirectional `stream-json` control protocol, Codex `app-server` JSON-RPC, and ACP for GitHub Copilot CLI `copilot --acp --stdio`, Antigravity `agy acp`, and custom ACP agents), backed by a read-only MCP route with a separate token.

## Decision

The chat Agents panel uses protocol-native persistent sessions:

- **Read-only MCP endpoint:** `/mcp-readonly` exposes only the 9 read-only Teams tools and is authenticated by a read-only bearer token of each agent's own, rejected with `401` on any other path and revoked when the agent is deleted.
- **Per-run MCP tokens for ACP message actions:** `/mcp-run` exposes the same tools as `/mcp`, with a token issued for one run and revoked when the run ends. The server binds the token to the app session of that run and ignores the session ID the agent sends. An ACP agent gets it only when Teams tools are switched on for it in Settings.
- **Vendor interfaces:** Claude Code runs over bidirectional `stream-json` with app-answered `can_use_tool` permission checks, `--strict-mcp-config`, `--tools=`, and an allowlist of safe user flags. Codex runs via `codex app-server --stdio` with `sandbox: "read-only"`, `approvalPolicy: "untrusted"`, disabled shell/web/browser/app features, and all approval requests declined. Codex merges `mcp_servers` with the user's own, and runs a tool marked read-only there without asking, so the panel reads the user's configuration first (`config/read`, and does not start without it) and switches off every server in it by name, as well as plugins, sub-agents and goals, in the thread's settings. A command that picks a Codex profile or a model provider (`--oss`, `-c model_provider=…`) is refused in the panel: app-server cannot apply it, and the chat could go to another provider. GitHub Copilot CLI (`copilot --acp --stdio` with `--disable-builtin-mcps` and `--deny-tool=*` hardening), Antigravity (`agy acp`), and custom ACP agents run over ACP JSON-RPC with `session/request_permission` enforcement and automatic read-only/plan mode selection when advertised; options of the command that approve everything in advance (`--dangerously-skip-permissions`, `--yolo`, `--approval-mode` and the like) are left out in the panel. Generic CLIs without a native session protocol fall back to `oneshot` (with `--resume` when supported). Cursor's CLI has write and shell access in print mode, so the panel always runs it with `--mode ask` and drops flags that approve tools, servers or plans. A turn may send at most 64 MiB.
- **Live model discovery:** The panel header splits into an Agent selector and a Model selector populated directly from each agent's live protocol (`initialize` control request for Claude, `model/list` for Codex, `models.availableModels` / `configOptions[category="model"]` for ACP, and `/models` for OpenAI/Anthropic APIs). Listing runs the agent's command or sends its key, so it happens when the panel opens, another agent is picked or Refresh is clicked, never because an agent was edited. (The agent's own page in Settings lists the models of an API agent when its address or key field is left, as it did before.)
- **Session persistence:** Per-`(conversation_id, agent_id)` session IDs and transcripts stay in the local SQLite database (`agents.panel_sessions`), capped at 50 sessions and 50 turns per session. Switching chats shuts down the idle process while keeping the saved session ID so returning resumes it cleanly.

## Consequences

- Follow-up questions reuse the agent's own session memory and compaction instead of replaying Q&A transcripts; only newly arrived Teams messages (tracked by message ID) are appended.
- Users see live steps, streamed answers, and can stop a turn without destroying the session.
- Switching chats shuts down the previous chat's live CLI process to avoid accumulating idle background processes; returning to that chat resumes via the saved vendor session ID.
- ACP agents' built-in tools that do not request permission cannot be intercepted by the client; the panel activates read-only/plan mode when advertised and restricts MCP access via the read-only token.
- ACP message actions (Answer this, Build this) never see the user's own MCP token. With Teams tools on, a run whose adapter supports `session/load` is an app session like a CLI run: it can schedule wakeups, its drafts are attributed to it, and feedback on them resumes it. The prompt travels only over `session/prompt`; a `{prompt}` placeholder in the command or extra arguments is dropped, and no MCP flag or file is added to the adapter's arguments.
- The app keeps its own session ID for an ACP run and stores the adapter's ID next to it. Two adapters may choose the same ID, so that ID is only used to load the session again, never to identify a run.
- How a run was started (system, protocol, command, Teams tools) is saved with the run. Stopping it follows that record, not the agent's settings of the moment. An ACP session is continued only by the same adapter: if the agent was edited since, or the action was given to another agent, the run says so instead of loading the session with another one.
- The panel saves the processes that hold a session (process id and start time, or the WSL tag) while they run. If the app ends without stopping them, the next start does that before the session is used again; what it cannot stop is not reopened.
- A CLI message action in WSL that ends successfully is not swept: a Build may leave something running on purpose, such as the server it was asked to write, as it can outside WSL. ACP message actions and the panel's own questions are swept on teardown, because an ACP adapter runs as a long-lived server inside the distro and must not linger holding the session. Each WSL launch carries its own per-launch marker, independent of the session id, so stopping a continuation never sweeps processes left by an earlier successful run.
- The default WSL distribution is named explicitly at launch, so changing the default later does not send the stop, or the session, to another distribution.
- An ACP permission request that mentions files is decided as a file request, whatever its title says: titles are the agent's text, and a path can read like a Teams tool.
- The panel knows an agent by the name of its program, also behind a launcher (`npx`, `pnpm dlx`, `bunx`, `uvx`, `env`): such an agent is started the panel's way, without the options of its command that let it act unasked (Claude Code, Codex, Copilot and Antigravity get the panel's own arguments; Cursor its read-only mode; the others lose the approve-everything options their vendors document; what such an agent does by default when it runs once per question, with nobody to ask, stays its own). What the app does not know of a launcher is not passed on. A command the app does not recognize (a script, a shell, another wrapper) runs once per question as it is written, with the rights its author gave it.
- One question to an API agent runs at most 64 tool calls and keeps at most 4 MiB of tool results, enough for a long transcript. Past that the model is told, and answers with what it has.
- An API agent keeps no session. What continues one of its runs is a new request to the same agent; a session a command started is never continued by an API agent.
- A session is not opened in a terminal while a run still works in it, and Retry starts only after the old process is confirmed gone.
- A Build action's ACP file permissions are granted only for paths whose containment in the working folder is verified on the host filesystem, symlinks included. A working folder inside WSL cannot be verified from Windows, so such requests are denied.
- WSL agents (message actions and the panel's sessions and questions) are tagged with a per-launch environment marker. Teardown kills every tagged process inside the distro and confirms none is left; killing the Windows `wsl.exe` launcher alone can leave the Linux agent running. A session whose stop cannot be confirmed is not reopened, also after a restart of the app; for message actions the stop is tried again before anything else starts on that session. A process on this computer that outlived the app is recognized by the start time saved with its id; one that cannot be recognized is left running and counts as not stopped.
- An API key belongs to the server it was typed for. When the address moves to another server, the key is dropped and its field emptied; it comes back if the address returns.
- A launcher only proves that a terminal opened, not that the agent started in it. A session handed to a terminal therefore stays out of the panel, also after a crash in the middle of the handoff, until the user confirms that the terminal no longer uses it ("Continue here").
- ACP model discovery calls `session/new` to read advertised models and sends `session/close` when the adapter advertises `sessionCapabilities.close`; adapters without `session/close` may keep an empty probe session in their history.
