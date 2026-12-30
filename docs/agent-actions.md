# Agent actions

Delegate a message to a coding-agent CLI. Hover a message, click the robot button, pick an action.

## Setup

| Step | What |
|---|---|
| 1 | Install the agent CLI and log in once, inside WSL for the WSL presets |
| 2 | WSL: set `networkingMode=mirrored` in `%UserProfile%\.wslconfig`, so the agent reaches the app's MCP endpoint on `127.0.0.1` |
| 3 | Settings > Agents: pick or add an agent, press Test |
| 4 | Settings > Agents: add actions. Their order is the order in the toolbar menu |

## Flow

| Where | What |
|---|---|
| Hover toolbar | Robot button before "..." lists the actions, "Manage actions..." opens Settings > Agents. Actions of a deleted agent are hidden until you pick another agent for them there |
| Start dialog | Only for actions with "Ask for extra instructions", or for chats agents cannot see yet. Ctrl+Enter (Cmd+Enter on a Mac) starts, Esc cancels, "Show prompt" shows the rendered prompt |
| Chip under the message | Step, time, Stop. Click expands the last 6 steps. Failed: Log, Retry |
| Rail > Agents | Own page like Saved, Ctrl+6. Shown when at least one action exists. Badge = running runs. Running and Done lists, row click jumps to the message |
| Toast | On finish or failure: Open chat, Open session (Retry when failed) |
| Open session | Starts the agent's resume command in a terminal. Runs stay after a restart (last 50) |
| Wake-up | An agent can end its turn and ask to be resumed later (`schedule_wakeup`), for example to check CI. Its command needs `--session-id {session_id}`, as in the Claude Code and Copilot CLI presets. Any other command, such as Codex CLI, is refused at once and told to finish now or tell you what to check |

## Placeholders

| Placeholder | Where | Value |
|---|---|---|
| `{message}` | prompt, extra args | Text of the message |
| `{sender}` | prompt, extra args | Sender of the message |
| `{chat}` | prompt, extra args | Chat or channel title |
| `{thread}` | prompt, extra args | Up to 20 earlier messages, oldest first |
| `{extra}` | prompt, extra args | Text from the start dialog |
| `{conversation_id}` | prompt, extra args | Teams conversation id |
| `{message_id}` | prompt, extra args | Teams message id |
| `{session_id}` | all | New session id of the run |
| `{agent}` | all | Agent id |
| `{prompt}` | command | Rendered prompt as one argument, which other users of the computer can read while the agent runs. Without it the prompt goes to stdin |
| `{cwd}` | command, open session | Working dir of the action |

## Presets

| Preset | Runs in | Output | Open session |
|---|---|---|---|
| Claude Code (WSL) | WSL default distro | Claude stream-json | `wt.exe wsl.exe --cd {cwd} -e claude --resume {session_id}` |
| Claude Code (Windows) | Windows | Claude stream-json | `wt.exe -d {cwd} claude --resume {session_id}` |
| Copilot CLI (WSL) | WSL default distro | Copilot JSON | `wt.exe wsl.exe --cd {cwd} -e copilot --resume {session_id}` |
| DeepSeek Harness | This computer | Plain text | empty |
| Hermes Agent | This computer | Plain text | empty |
| Custom | Windows | Plain text | empty |

DeepSeek Harness and Hermes Agent take no MCP config file flag. To let them reply inside
Teams, add the app's `teams` MCP server (Streamable HTTP; URL and token in Settings > MCP and CLI)
to the CLI's own configuration: Hermes Agent's MCP server settings, or an
`@deepseek-ai/dsh-mcp-client` row with `serverName: teams`, transport `streamable-http` and
the `Authorization: Bearer <token>` header in the DeepSeek Harness profile the command uses.

## Message permissions

In **Settings > MCP and CLI**, choose which chats and channels agents can read. This includes attached files: `get_file` saves one in the app's data folder (`agent-files`) and removes it after a week. Turn on **Write messages and reactions** to let agents propose changes. Agents can edit or delete only your own messages and remove only your own reactions.

**Review before sending** is on by default. Review drafts above the composer and accept or discard other changes under the original message. Turning off review lets agents act as you wherever they have write access. Local paths have an extra safeguard described below.

Agents read and write chats of your home organization only. While another organization is shown, its chats have no **Delegate** and no **Let an agent write here**, and an agent's draft in Activity or in a notification opens in your home organization.

You can also skip review for a limited time in one chat. The control you use determines who gets access.

| Control | Effect |
|---|---|
| **Send and allow for** on a draft | Only the session or MCP connection that proposed the draft can skip review. The timer starts immediately, even if the draft fails to send. |
| **Let an agent write here** in the chat menu | All connected agents can read and write in this chat, even if you left it out of your selection in Settings. This starts the MCP server if it was off. |

Both options let agents send messages, edit or delete your messages, and add or remove your reactions without review. The same safeguard applies to local paths. Your usual settings apply again when time runs out or you select **Stop** in the chat.

### Sending local attachments without review

By default, a local path in `write_message` or `teams message send` requires a click. To automate reports, turn on **Send files and images from allowed folders without review** under **Settings > MCP and CLI** and select **Add folder**. Choose a dedicated output folder. A misled agent could send private files, and anyone who can write there can change what gets sent.

- The folder list applies to all writers on this account and device. It grants no chat access. The writer must already be able to send without review in that conversation. A temporary window with local access switched off does not enable automatic path attachments.
- An empty list allows nothing. Every local attachment must resolve inside a selected folder or its subfolders. Hidden names, parent traversal, files with multiple hard links, keychains and common private key files still require review. If one attachment needs review, the whole message waits.
- The app snapshots the bytes when the request arrives. Limits are unchanged (four files and four images, 4 MiB per image, 16 MiB total). Removing a folder or ending the write window can stop a pending upload. It cannot recall a queued message.
- A file can be visible in cloud storage before its message is queued. After an interruption, the app retries cleanup of recorded, unchanged uploads on the next full sync. If the upload was never recorded, a cloud copy can remain.
- The same settings page shows up to five confirmed automatic sends by path from the current app session, with the local paths and the writer’s session or connection ID. These details stay on this device.
