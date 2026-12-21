//! Display text of the typed errors of crates that cannot reach the i18n catalog.
//!
//! The wording of every message stays the one of the error's `Display`, so tests in the `en`
//! locale see the original text. Technical details (OS errors, HTTP answers) are kept as they are.

use std::any::Any;

use app_base::ui_locale::{tr, tr_with};

pub fn describe_known(error: &dyn Any) -> Option<String> {
    if let Some(error) = error.downcast_ref::<teams_core::Error>() {
        Some(describe_core(error))
    } else if let Some(error) = error.downcast_ref::<chatsvc::Error>() {
        Some(describe_chatsvc(error))
    } else if let Some(error) = error.downcast_ref::<graph::Error>() {
        Some(describe_graph(error))
    } else if let Some(error) = error.downcast_ref::<session::Error>() {
        Some(describe_session(error))
    } else if let Some(error) = error.downcast_ref::<store::Error>() {
        Some(describe_store(error))
    } else if let Some(error) = error.downcast_ref::<chatsvc::TranscriptError>() {
        Some(describe_transcript(error))
    } else if let Some(error) = error.downcast_ref::<agents::InvocationError>() {
        Some(describe_invocation(error))
    } else {
        error
            .downcast_ref::<agents::DeliveryError>()
            .map(describe_delivery)
    }
}

pub fn describe_core(error: &teams_core::Error) -> String {
    use teams_core::Error;
    match error {
        Error::Graph(error) => describe_graph(error),
        Error::Store(error) => describe_store(error),
        Error::Io(error) => with_error("errors.core.cannot_write", error),
        Error::Folders(message) => with_error("errors.core.folders", message),
        Error::UnknownConversation(id) => {
            tr_with("errors.core.unknown_conversation", &[("id", id)])
        }
        Error::GifsDisabled => tr("errors.gifs_disabled"),
        Error::Unsupported(what) => tr_with("errors.core.unsupported", &[("what", what)]),
        Error::BannerImage(reason) => {
            let reason = match *reason {
                "the picked file is gone" => tr("errors.core.banner_gone"),
                "not a PNG" => tr("errors.core.banner_not_png"),
                other => other.to_owned(),
            };
            tr_with("errors.core.banner_image", &[("reason", &reason)])
        }
        Error::ChatPicture(reason) => match *reason {
            "the picture is larger than 4 MB" => tr("errors.core.picture_too_large"),
            "not a PNG or JPEG picture" => tr("errors.core.picture_format"),
            "the picture cannot be read" => tr("errors.core.picture_unreadable"),
            "the picture cannot be made small enough" => {
                tr("errors.core.picture_too_big_to_shrink")
            }
            other => other.to_owned(),
        },
        Error::PostedWithoutBanner => tr("errors.core.posted_without_banner"),
        Error::StaleOlderLink => tr("errors.core.stale_older_link"),
    }
}

pub fn describe_chatsvc(error: &chatsvc::Error) -> String {
    use chatsvc::Error;
    match error {
        Error::Session(error) => describe_session(error),
        Error::UnexpectedAnswer(detail) => {
            let detail = match detail.as_str() {
                "Copilot did not answer" => tr("errors.chatsvc.copilot_no_answer"),
                "Copilot gave no answer" => tr("errors.chatsvc.copilot_gave_no_answer"),
                other => other.to_owned(),
            };
            with_error("errors.chatsvc.unexpected_answer", &detail)
        }
        Error::StaleLink(detail) => with_error("errors.chatsvc.stale_link", detail),
        Error::NoFavoritesFolder => tr("errors.chatsvc.no_favorites"),
        Error::UnknownFolder(id) => tr_with("errors.chatsvc.unknown_folder", &[("id", id)]),
        Error::SystemFolder(id) => tr_with("errors.chatsvc.system_folder", &[("id", id)]),
        Error::VersionConflict => tr("errors.chatsvc.version_conflict"),
        Error::GifsDisabled => tr("errors.gifs_disabled"),
        Error::AccessDenied => tr("errors.chatsvc.access_denied"),
        Error::Decode(detail) => with_error("errors.chatsvc.decode", detail),
    }
}

pub fn describe_graph(error: &graph::Error) -> String {
    use graph::Error;
    match error {
        Error::Session(error) => describe_session(error),
        Error::Parse(error) => with_error("errors.graph.parse", error),
        Error::ForeignNextLink => tr("errors.graph.foreign_next_link"),
        Error::Decode(detail) => with_error("errors.graph.decode", detail),
        Error::NotAMember => tr("errors.graph.not_a_member"),
        Error::EmptyUpload => tr("errors.graph.empty_upload"),
        Error::LibraryConflictChanged => tr("errors.graph.library_conflict_changed"),
        Error::LibraryOperation(detail) => with_error("errors.graph.library_operation", detail),
        Error::Upload(detail) => {
            if detail == "Chat members not loaded yet." {
                tr("errors.graph.members_not_loaded")
            } else {
                with_error("errors.graph.upload", detail)
            }
        }
        Error::SharingDenied(detail) => with_error("errors.graph.sharing_denied", detail),
        Error::Download(detail) => with_error("errors.graph.download", detail),
    }
}

pub fn describe_session(error: &session::Error) -> String {
    use session::Error;
    match error {
        Error::NoBrowser { endpoint, reason } => tr_with(
            "errors.session.no_browser",
            &[("endpoint", endpoint), ("reason", reason)],
        ),
        Error::NoAppTab => tr("errors.session.no_app_tab"),
        Error::LoginRequired(detail) => with_error("errors.session.login_required", detail),
        Error::NoFreshToken { scope, detail } => tr_with(
            "errors.session.no_fresh_token",
            &[("scope", scope), ("detail", detail)],
        ),
        Error::Cdp(detail) => with_error("errors.session.cdp", detail),
        Error::WriteInterrupted(detail) => with_error("errors.session.write_interrupted", detail),
        Error::Api { .. } => error.to_string(),
    }
}

pub fn describe_store(error: &store::Error) -> String {
    use store::Error;
    match error {
        Error::Sqlite(error) => with_error("errors.store.database", error),
        Error::DataDirectory { path, source } => tr_with(
            "errors.store.data_directory",
            &[("path", path), ("error", &source.to_string())],
        ),
        Error::NoDataDirectory => tr("errors.store.no_data_directory"),
        Error::SchemaTooNew { found, supported } => tr_with(
            "errors.store.schema_too_new",
            &[
                ("found", &found.to_string()),
                ("supported", &supported.to_string()),
            ],
        ),
        Error::ImageFiles(error) => with_error("errors.store.image_files", error),
        Error::GoogleCredentials => tr("errors.store.google_credentials"),
        Error::Poisoned => tr("errors.store.poisoned"),
    }
}

pub fn describe_transcript(error: &chatsvc::TranscriptError) -> String {
    use chatsvc::TranscriptError;
    match error {
        TranscriptError::NoRecording => tr("errors.transcript.no_recording"),
        TranscriptError::NoTranscript => tr("errors.transcript.no_transcript"),
        TranscriptError::AccessDenied => tr("errors.transcript.access_denied"),
        TranscriptError::Request(error) => describe_session(error),
    }
}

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

pub fn describe_delivery(error: &agents::DeliveryError) -> String {
    use agents::DeliveryError;
    match error {
        DeliveryError::SessionGone => tr("errors.delivery.session_gone"),
        DeliveryError::Failed(message) => localize_agent_message(message),
    }
}

fn with_error(key: &str, error: &dyn std::fmt::Display) -> String {
    tr_with(key, &[("error", &error.to_string())])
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
    fn english_text_is_the_display_text() {
        let error = session::Error::NoAppTab;
        assert_eq!(describe_session(&error), error.to_string());
        let error = graph::Error::NotAMember;
        assert_eq!(describe_graph(&error), error.to_string());
        let error = graph::Error::LibraryConflictChanged;
        assert_eq!(describe_graph(&error), error.to_string());
        let error =
            graph::Error::LibraryOperation("copy completion could not be verified".to_owned());
        assert_eq!(describe_graph(&error), error.to_string());
        let error = teams_core::Error::UnknownConversation("19:x".to_owned());
        assert_eq!(describe_core(&error), error.to_string());
        let error = chatsvc::TranscriptError::NoRecording;
        assert_eq!(describe_transcript(&error), error.to_string());
    }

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
}
