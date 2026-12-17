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

- **Read-only MCP endpoint:** `/mcp-readonly` exposes only the 9 read-only Teams tools and is authenticated by a separate per-run read-only bearer token that is rejected with `401` on `/mcp`.
- **Vendor interfaces:** Claude Code runs over bidirectional `stream-json` with app-answered `can_use_tool` permission checks, `--strict-mcp-config`, `--tools=`, and an allowlist of safe user flags. Codex runs via `codex app-server --stdio` with `sandbox: "read-only"`, `approvalPolicy: "untrusted"`, disabled shell/web/browser/app features, replaced `mcp_servers`, and all approval requests declined. GitHub Copilot CLI (`copilot --acp --stdio` with `--disable-builtin-mcps` and `--deny-tool=*` hardening), Antigravity (`agy acp`), and custom ACP agents run over ACP JSON-RPC with `session/request_permission` enforcement and automatic read-only/plan mode selection when advertised. Generic CLIs without a native session protocol fall back to `oneshot` (with `--resume` when supported).
- **Live model discovery:** The panel header splits into an Agent selector and a Model selector populated directly from each agent's live protocol (`initialize` control request for Claude, `model/list` for Codex, `models.availableModels` / `configOptions[category="model"]` for ACP, and `/models` for OpenAI/Anthropic APIs).
- **Session persistence:** Per-`(conversation_id, agent_id)` session IDs and transcripts stay in the local SQLite database (`agents.panel_sessions`), capped at 50 sessions and 50 turns per session. Switching chats shuts down the idle process while keeping the saved session ID so returning resumes it cleanly.

## Consequences

- Follow-up questions reuse the agent's own session memory and compaction instead of replaying Q&A transcripts; only newly arrived Teams messages (tracked by message ID) are appended.
- Users see live steps, streamed answers, and can stop a turn without destroying the session.
- Switching chats shuts down the previous chat's live CLI process to avoid accumulating idle background processes; returning to that chat resumes via the saved vendor session ID.
- ACP agents' built-in tools that do not request permission cannot be intercepted by the client; the panel activates read-only/plan mode when advertised and restricts MCP access via the read-only token.
- ACP message actions (Answer this, Build this) get no Teams MCP server at all, also when the profile has an MCP config flag: the read-write credential is never passed, and no config flag or file is added to the adapter's arguments. ACP runs are therefore not app sessions for the MCP server: they cannot schedule wakeups, be attributed a draft, or receive draft feedback. The prompt travels only over `session/prompt`; a `{prompt}` placeholder in the command or extra arguments is dropped.
- A Build action's ACP file permissions are granted only for paths whose containment in the working folder is verified on the host filesystem, symlinks included. A working folder inside WSL cannot be verified from Windows, so such requests are denied.
- WSL agents (ACP actions, the panel's ACP and Codex sessions) are tagged with a per-launch environment marker. Teardown kills every tagged process inside the distro and confirms none is left; killing the Windows `wsl.exe` launcher alone can leave the Linux agent running. A session whose stop cannot be confirmed is not reopened.
- ACP model discovery calls `session/new` to read advertised models and sends `session/close` when the adapter advertises `sessionCapabilities.close`; adapters without `session/close` may keep an empty probe session in their history.
