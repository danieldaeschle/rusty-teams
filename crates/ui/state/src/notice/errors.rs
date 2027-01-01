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
    } else {
        error
            .downcast_ref::<chatsvc::TranscriptError>()
            .map(describe_transcript)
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
        Error::NoAgentEntitlement => tr("errors.core.no_agent_entitlement"),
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
        Error::NoAgentEntitlement => tr("errors.core.no_agent_entitlement"),
        Error::UnreadableSeries => tr("calls.meeting.err_caldav_series"),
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
        Error::Upload(detail) => {
            if detail == "Chat members not loaded yet." {
                tr("errors.graph.members_not_loaded")
            } else {
                with_error("errors.graph.upload", detail)
            }
        }
        Error::SharingDenied(detail) => with_error("errors.graph.sharing_denied", detail),
        Error::LibraryItemChanged => tr("shared_tab.item_changed"),
        Error::LibraryNameTaken => tr("shared_tab.name_conflict"),
        Error::LibraryMutationUnconfirmed => tr("shared_tab.change_unconfirmed"),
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
        Error::BrowserStuck => tr("errors.session.browser_stuck"),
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
        Error::UploadLock => tr("errors.store.upload_lock"),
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

pub fn with_error(key: &str, error: &dyn std::fmt::Display) -> String {
    tr_with(key, &[("error", &error.to_string())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_text_is_the_display_text() {
        for error in [session::Error::NoAppTab, session::Error::BrowserStuck] {
            assert_eq!(describe_session(&error), error.to_string());
        }
        let error = graph::Error::NotAMember;
        assert_eq!(describe_graph(&error), error.to_string());
        let error = teams_core::Error::UnknownConversation("19:x".to_owned());
        assert_eq!(describe_core(&error), error.to_string());
        let error = chatsvc::TranscriptError::NoRecording;
        assert_eq!(describe_transcript(&error), error.to_string());
    }
}
