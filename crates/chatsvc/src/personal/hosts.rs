//! Proven personal Teams Free hosts from a sanitised live capture (ADR 0031).
//! Thread and account ids are never hard-coded; callers pass conversation ids.

/// Origin of the personal web client.
pub const PERSONAL_ORIGIN: &str = "https://teams.live.com";

/// Chatsvc base for personal message read/write (`consumer` region).
pub const CHATSVC_CONVERSATIONS: &str =
    "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations";

/// Chatsvc user properties endpoint for personal accounts (`consumer` region).
pub const CHATSVC_USER_PROPERTIES: &str =
    "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/properties";

/// Chatsvc base for personal thread rosters (`consumer` region).
pub const CHATSVC_THREADS: &str = "https://teams.live.com/api/chatsvc/consumer/v1/threads";

const CHATSVC_VIEW: &str = "view=msnp24Equivalent";

/// Conversation folders / Favorites (CSA v1 on `teams.live.com`, no region segment).
pub const CSA_FOLDERS_URL: &str = "https://teams.live.com/api/csa/api/v1/teams/users/me/conversationFolders?supportsAdditionalSystemGeneratedFolders=true&supportsSliceItems=true";

/// Conversation list / delta feed (CSA updates).
/// Initial sync uses `syncToken=0`; an empty syncToken is rejected by the service.
pub const CSA_UPDATES_BASE: &str = "https://teams.live.com/api/csa/api/v3/teams/users/me/updates";
pub const CSA_UPDATES: &str =
    "https://teams.live.com/api/csa/api/v3/teams/users/me/updates?syncToken=0";

/// The CSA response returns the next token in `metadata.syncToken`. Reuse it until the
/// service rejects it; a rejected token falls back to the initial `0` sync.
pub fn csa_updates_url(token: Option<&str>) -> String {
    let token = token
        .filter(|token| !token.is_empty() && *token != "0")
        .unwrap_or("0");
    format!("{CSA_UPDATES_BASE}?syncToken={}", encode_component(token))
}

/// Middle-tier people lookup (New chat). Needs the page MSAL `mtsvc` bearer plus SkypeToken.
pub const PEOPLE_SEARCH_USERS: &str = "https://teams.live.com/api/mt/beta/users/searchUsers";

/// The events between two times.
pub const CALENDAR_VIEW: &str =
    "https://teams.live.com/api/mt/v2.0/me/calendars/default/calendarView";

/// Notes chat id used by the personal client (self notes).
pub const NOTES_CONVERSATION_ID: &str = "48:notes";

/// Activity feed conversation URL on the consumer chatsvc host (`48:notifications`).
pub fn activity_feed_url() -> String {
    format!(
        "{CHATSVC_CONVERSATIONS}/{}",
        encode_component(crate::ACTIVITY_FEED_ID)
    )
}

pub fn messages_url(conversation_id: &str) -> String {
    format!(
        "{}/{}/messages",
        CHATSVC_CONVERSATIONS,
        encode_component(conversation_id)
    )
}

/// First page of messages for a personal conversation (newest first).
pub fn messages_page_url(conversation_id: &str, page_size: usize) -> String {
    format!(
        "{}?{CHATSVC_VIEW}&pageSize={page_size}",
        messages_url(conversation_id)
    )
}

/// Rewrites a chatsvc message `_metadata.backwardLink` onto `teams.live.com` so pagination stays
/// on the personal origin even when the server echoes an internal chatsvc host.
pub fn messages_backward_url(conversation_id: &str, backward_link: &str) -> Option<String> {
    let parsed = url::Url::parse(backward_link).ok()?;
    let query = parsed.query().filter(|query| !query.is_empty())?;
    Some(format!("{}?{query}", messages_url(conversation_id)))
}

pub fn conversation_properties_url(conversation_id: &str) -> String {
    format!(
        "{}/{}/properties",
        CHATSVC_CONVERSATIONS,
        encode_component(conversation_id)
    )
}

/// First page of the consumer chatsvc conversation list (newest first).
pub fn conversations_page_url(page_size: usize) -> String {
    format!("{CHATSVC_CONVERSATIONS}?{CHATSVC_VIEW}&pageSize={page_size}")
}

/// Rewrites a chatsvc `_metadata.backwardLink` onto `teams.live.com` so pagination stays on the
/// personal origin even when the server echoes an internal chatsvc host.
pub fn conversations_backward_url(backward_link: &str) -> Option<String> {
    let parsed = url::Url::parse(backward_link).ok()?;
    let query = parsed.query().filter(|query| !query.is_empty())?;
    Some(format!("{CHATSVC_CONVERSATIONS}?{query}"))
}

/// Thread details and member roster for a personal `19:…` conversation.
pub fn thread_url(thread_id: &str) -> String {
    format!(
        "{CHATSVC_THREADS}/{}?{CHATSVC_VIEW}",
        encode_component(thread_id)
    )
}

fn encode_component(value: &str) -> String {
    percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_url_encodes_thread_separators() {
        assert_eq!(
            messages_url("48:notes"),
            "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations/48%3Anotes/messages"
        );
    }

    #[test]
    fn csa_folders_url_is_on_teams_live() {
        assert!(CSA_FOLDERS_URL.starts_with(PERSONAL_ORIGIN));
        assert!(CSA_FOLDERS_URL.contains("/api/csa/api/v1/teams/users/me/conversationFolders?"));
        assert!(CSA_FOLDERS_URL.contains("supportsAdditionalSystemGeneratedFolders=true"));
        assert!(CSA_FOLDERS_URL.contains("supportsSliceItems=true"));
    }

    #[test]
    fn csa_updates_is_on_teams_live() {
        assert!(CSA_UPDATES.starts_with(PERSONAL_ORIGIN));
        assert!(CSA_UPDATES.contains("/api/csa/"));
        assert!(CSA_UPDATES.contains("syncToken=0"));
    }

    #[test]
    fn csa_updates_url_defaults_to_the_initial_sync() {
        assert_eq!(csa_updates_url(None), CSA_UPDATES);
        assert_eq!(csa_updates_url(Some("")), CSA_UPDATES);
        assert_eq!(csa_updates_url(Some("0")), CSA_UPDATES);
    }

    #[test]
    fn csa_updates_url_encodes_a_returned_token() {
        assert_eq!(
            csa_updates_url(Some("a+b/c=")),
            "https://teams.live.com/api/csa/api/v3/teams/users/me/updates?syncToken=a%2Bb%2Fc%3D"
        );
    }

    #[test]
    fn conversations_and_thread_urls_stay_on_teams_live() {
        assert_eq!(
            conversations_page_url(200),
            "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations?view=msnp24Equivalent&pageSize=200"
        );
        assert_eq!(
            conversations_backward_url(
                "https://msgapi.teams.live.com/v1/users/ME/conversations?startTime=1&pageSize=200"
            )
            .as_deref(),
            Some(
                "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations?startTime=1&pageSize=200"
            )
        );
        assert_eq!(
            conversations_backward_url(
                "https://teams.live.com/api/chatsvc/consumer/v1/users/ME/conversations"
            ),
            None
        );
        assert_eq!(
            thread_url("19:uni01_example@thread.v2"),
            "https://teams.live.com/api/chatsvc/consumer/v1/threads/19%3Auni01%5Fexample%40thread%2Ev2?view=msnp24Equivalent"
        );
    }
}
