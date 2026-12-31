//! Agent actions run on the composer draft through the «Write with» pipeline.

use agents::{
    AgentAction, AgentProfile, AgentSettings, MessageContext, ThreadMessage, build_prompt,
    template_without_tools,
};

/// The chat profile that runs `action` on a draft: the action's own agent when it is a chat API
/// profile, else the «Write with» profile. `None` means Teams Copilot. Command agents (Claude Code,
/// Codex, Copilot CLI) are never used here: they run as processes, not as one chat request.
pub fn draft_writer<'a>(
    settings: &'a AgentSettings,
    action: &AgentAction,
) -> Option<&'a AgentProfile> {
    settings
        .agents
        .iter()
        .find(|agent| agent.id == action.agent_id && agent.is_chat())
        .or_else(|| settings.write_with_profile())
}

/// Said at the end of the prompt, so it reaches Teams Copilot (which takes no system line) too.
pub const REPLY_RULE: &str = "Reply with only the text of the message I will send.";
const NO_TOOLS_RULE: &str =
    "No tools are available here: ignore any instruction to call a tool or to send anything.";

/// The system line of a chat profile that runs an action on a draft.
pub const DRAFT_SYSTEM: &str = "You write a Teams chat message for me. Follow the task. My notes, if any, say what I want to write.";

/// The action's prompt for a draft of notes: `{message}`, `{sender}` and `{message_id}` are the
/// newest chat message, `{thread}` the ones before it and `{extra}` the draft (empty: no notes).
/// `None` when the chat has no message.
pub fn draft_prompt(
    action: &AgentAction,
    chat: &str,
    conversation_id: &str,
    draft: &str,
    mut thread: Vec<ThreadMessage>,
) -> Option<String> {
    let newest = thread.pop()?;
    let context = MessageContext {
        sender: newest.sender,
        chat: chat.to_owned(),
        conversation_id: conversation_id.to_owned(),
        message_id: newest.message_id,
        message: newest.text,
        thread,
    };
    let notes = draft.trim();
    let extra = if notes.is_empty() {
        String::new()
    } else {
        format!("My notes for the reply: {notes}")
    };
    // The profile only picks a variant of the Build this template, which the composer does not offer.
    let agent = AgentProfile {
        id: action.agent_id.clone(),
        ..AgentProfile::default()
    };
    let action = AgentAction {
        prompt_template: template_without_tools(&action.prompt_template),
        ..action.clone()
    };
    let mut prompt = build_prompt(&action, &context, &extra, "", &agent);
    if !extra.is_empty() && !action.prompt_template.contains("{extra}") {
        prompt = format!("{prompt}\n\n{extra}");
    }
    if action.prompt_template.contains("MCP") {
        prompt = format!("{prompt}\n\n{NO_TOOLS_RULE}");
    }
    Some(format!("{prompt}\n\n{REPLY_RULE}"))
}

#[cfg(test)]
mod tests {
    use agents::AgentBackend;

    use super::*;

    fn chat_profile(id: &str) -> AgentProfile {
        AgentProfile {
            id: id.to_owned(),
            name: format!("{id} chat"),
            backend: AgentBackend::Anthropic {
                model: "model".to_owned(),
                api_key: String::new(),
            },
            ..AgentProfile::default()
        }
    }

    fn settings(write_with: &str) -> AgentSettings {
        AgentSettings {
            agents: vec![
                AgentProfile::claude_wsl(),
                chat_profile("helper"),
                chat_profile("writer"),
            ],
            write_with: write_with.to_owned(),
            ..AgentSettings::default()
        }
    }

    fn action_on(agent_id: &str, template: &str) -> AgentAction {
        AgentAction {
            id: "act".to_owned(),
            label: "Act".to_owned(),
            agent_id: agent_id.to_owned(),
            prompt_template: template.to_owned(),
            ..AgentAction::default()
        }
    }

    #[test]
    fn a_chat_agent_runs_its_own_action() {
        let settings = settings("writer");
        let writer = draft_writer(&settings, &action_on("helper", "{message}"));
        assert_eq!(writer.map(|profile| profile.id.as_str()), Some("helper"));
    }

    #[test]
    fn a_command_agent_hands_the_draft_to_write_with() {
        let settings = settings("writer");
        let writer = draft_writer(&settings, &action_on("claude", "{message}"));
        assert_eq!(writer.map(|profile| profile.id.as_str()), Some("writer"));
    }

    #[test]
    fn a_command_agent_without_write_with_falls_back_to_copilot() {
        let settings = settings("");
        assert!(draft_writer(&settings, &action_on("claude", "{message}")).is_none());
    }

    fn message(sender: &str, text: &str, id: &str) -> ThreadMessage {
        ThreadMessage {
            sender: sender.to_owned(),
            text: text.to_owned(),
            time: "2026-12-09 10:00".to_owned(),
            message_id: id.to_owned(),
        }
    }

    #[test]
    fn the_newest_message_is_the_message_and_the_draft_is_the_notes() {
        let thread = vec![
            message("Ben", "Hi all", "m1"),
            message("Anna", "Can you send the report?", "m2"),
        ];
        let prompt = draft_prompt(
            &AgentAction::answer_this("helper"),
            "Project",
            "19:chat",
            "  yes, tomorrow  ",
            thread,
        )
        .unwrap();
        assert!(
            prompt.contains("From: Anna\nChat: Project\nMessage:\nCan you send the report?"),
            "{prompt}"
        );
        assert!(prompt.contains("Write my reply to this message."));
        assert!(
            !prompt.contains("MCP") && !prompt.contains("tool"),
            "{prompt}"
        );
        assert!(
            prompt.contains("My notes for the reply: yes, tomorrow"),
            "{prompt}"
        );
        assert!(
            prompt.contains("Ben (2026-12-09 10:00): Hi all"),
            "{prompt}"
        );
        assert!(!prompt.contains("From: Me"), "{prompt}");
        assert!(prompt.ends_with(REPLY_RULE), "{prompt}");
    }

    #[test]
    fn notes_are_kept_when_the_template_has_no_extra_placeholder() {
        let prompt = draft_prompt(
            &action_on("helper", "Translate {message}"),
            "Project",
            "19:chat",
            "keep it short",
            vec![message("Anna", "Ping", "m1")],
        )
        .unwrap();
        assert_eq!(
            prompt,
            format!("Translate Ping\n\nMy notes for the reply: keep it short\n\n{REPLY_RULE}")
        );
    }

    #[test]
    fn an_own_text_about_tools_gets_told_that_there_are_none() {
        let action = action_on("helper", "{message} Use the `jira` MCP server.");
        let thread = vec![message("Anna", "Ping", "m1")];
        let prompt = draft_prompt(&action, "Project", "19:chat", "", thread).unwrap();
        assert!(prompt.contains(NO_TOOLS_RULE), "{prompt}");
    }

    #[test]
    fn an_empty_draft_means_no_notes() {
        let prompt = draft_prompt(
            &AgentAction::answer_this("helper"),
            "Project",
            "19:chat",
            "  ",
            vec![message("Anna", "Ping", "m1")],
        )
        .unwrap();
        assert!(!prompt.contains("My notes"), "{prompt}");
        assert!(prompt.ends_with(REPLY_RULE), "{prompt}");
    }

    #[test]
    fn a_chat_without_messages_has_no_prompt() {
        let prompt = draft_prompt(
            &AgentAction::answer_this("helper"),
            "Project",
            "19:chat",
            "notes",
            Vec::new(),
        );
        assert!(prompt.is_none());
    }
}
