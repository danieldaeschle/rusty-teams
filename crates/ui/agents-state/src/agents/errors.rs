//! Display text of the errors and messages of the `agents` crate, which has no i18n.

use app_base::ui_locale::{tr, tr_with};

use crate::notice::errors::with_error;

pub fn describe_invocation(error: &agents::InvocationError) -> String {
    use agents::InvocationError;
    match error {
        InvocationError::EmptyCommand => tr("errors.invocation.empty_command"),
        InvocationError::UnknownPlaceholder(_) => error.to_string(),
        InvocationError::McpConfig(detail) => with_error("errors.invocation.mcp_config", detail),
        InvocationError::CannotResume => tr("errors.invocation.cannot_resume"),
        InvocationError::InvalidSessionId => tr("errors.invocation.invalid_session_id"),
    }
}

/// Text of the messages the `agents` crate builds as plain strings (run failures, delivery,
/// the settings Test button). Unknown text is returned unchanged.
pub fn localize_agent_message(message: &str) -> String {
    const EXACT: &[(&str, &str)] = &[
        (
            "cannot attach to the process pipes",
            "errors.agent.no_pipes",
        ),
        ("exited without a result", "errors.agent.no_result"),
        (
            "stopped after too many tool calls",
            "errors.agent.too_many_tool_calls",
        ),
        ("no answer within 10 seconds", "errors.agent.no_answer"),
        (
            "this agent is a command, not a chat API",
            "errors.agent.not_chat_api",
        ),
        ("this agent is a command", "errors.agent.is_command"),
        ("the endpoint listed no models", "errors.agent.no_models"),
        ("the Anthropic key is empty", "errors.agent.key_empty"),
        ("not an Anthropic profile", "errors.agent.not_anthropic"),
        ("choose a model first", "errors.agent.choose_model"),
        (
            "the address of this agent is not complete: it needs https:// (or http://) and a host",
            "errors.agent.address_incomplete",
        ),
        (
            "the model returned an empty answer",
            "errors.agent.empty_answer",
        ),
        (
            "the session does not accept messages",
            "errors.agent.session_no_messages",
        ),
        (
            "the session's message key is not readable",
            "errors.agent.session_key",
        ),
        (
            "delivery to Windows-native sessions is not supported",
            "errors.agent.windows_delivery",
        ),
        (
            "the session is no longer running",
            "errors.delivery.session_gone",
        ),
    ];
    if let Some((_, key)) = EXACT.iter().find(|(text, _)| *text == message) {
        return tr(key);
    }
    const PREFIXED: &[(&str, &str)] = &[
        ("cannot start ", "errors.agent.cannot_start"),
        (
            "cannot connect to the session: ",
            "errors.agent.cannot_connect",
        ),
        ("send failed: ", "errors.agent.send_failed"),
        ("delivery failed: ", "errors.agent.delivery_failed"),
    ];
    for (prefix, key) in PREFIXED {
        if let Some(rest) = message.strip_prefix(prefix) {
            return match *key {
                "errors.agent.cannot_start" => match rest.split_once(": ") {
                    Some((program, error)) => {
                        tr_with(key, &[("program", program), ("error", error)])
                    }
                    None => message.to_owned(),
                },
                _ => tr_with(key, &[("error", rest)]),
            };
        }
    }
    if let Some(code) = message.strip_prefix("exited with code ") {
        return tr_with("errors.agent.exited_with_code", &[("code", code)]);
    }
    if let Some(count) = message.strip_suffix(" models")
        && count.chars().all(|c| c.is_ascii_digit())
        && !count.is_empty()
    {
        return tr_with("agents.settings.models_many", &[("count", count)]);
    }
    message.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_messages_keep_their_english_text() {
        for message in [
            "cannot attach to the process pipes",
            "cannot start claude: no such file",
            "exited with code 2",
            "choose a model first",
            "send failed: broken pipe",
            "something unknown",
        ] {
            assert_eq!(localize_agent_message(message), message);
        }
    }

    #[test]
    fn an_address_without_a_host_is_refused_with_a_translated_message() {
        let _guard = app_base::ui_locale::locale_test_lock();
        let profile = agents::AgentProfile {
            backend: agents::AgentBackend::OpenAi {
                base_url: "https://".to_owned(),
                model: "m".to_owned(),
                api_key: String::new(),
            },
            ..agents::AgentProfile::default()
        };
        let models = agents::list_models(&profile);
        let refused = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(models)
            .unwrap_err();
        assert_eq!(refused, tr("errors.agent.address_incomplete"));
        app_base::ui_locale::apply_locale("de");
        assert!(localize_agent_message(&refused).contains("unvollständig"));
    }
}
