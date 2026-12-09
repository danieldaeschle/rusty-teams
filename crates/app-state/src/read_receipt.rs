//! Read marks of a work account: sent once per conversation at a time, and failures logged by
//! kind only, never with a chat id or text.

use std::collections::HashSet;

/// Conversations whose read mark is on its way to the server.
#[derive(Default)]
pub(crate) struct ReadsInFlight(HashSet<String>);

impl ReadsInFlight {
    /// False while a read mark for the conversation is still on its way.
    pub(crate) fn begin(&mut self, conversation_id: &str) -> bool {
        self.0.insert(conversation_id.to_owned())
    }

    pub(crate) fn finish(&mut self, conversation_id: &str) {
        self.0.remove(conversation_id);
    }
}

/// What went wrong, without the ids, addresses or texts some errors carry.
pub(crate) fn failure_kind(error: &teams_core::Error) -> String {
    use teams_core::Error;
    match error {
        Error::Graph(graph::Error::Session(session)) => session_failure_kind(session),
        Error::Graph(graph::Error::NotAMember) => "not a member".to_owned(),
        Error::Graph(_) => "unexpected Graph answer".to_owned(),
        Error::Store(_) => "local store".to_owned(),
        Error::UnknownConversation(_) => "unknown conversation".to_owned(),
        Error::Folders(_) => "chat service".to_owned(),
        _ => "other".to_owned(),
    }
}

fn session_failure_kind(error: &session::Error) -> String {
    use session::Error;
    match error {
        Error::NoBrowser { .. } => "no browser".to_owned(),
        Error::NoAppTab => "no Teams tab".to_owned(),
        Error::LoginRequired(_) => "login required".to_owned(),
        Error::NoFreshToken { .. } => "no token".to_owned(),
        Error::Api { status, .. } => format!("HTTP {status}"),
        Error::Cdp(_) | Error::WriteInterrupted(_) => "browser connection".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_read_mark_per_conversation_at_a_time() {
        let mut in_flight = ReadsInFlight::default();
        assert!(in_flight.begin("c1"));
        assert!(!in_flight.begin("c1"));
        assert!(in_flight.begin("c2"));
        in_flight.finish("c1");
        assert!(in_flight.begin("c1"));
    }

    #[test]
    fn the_failure_kind_leaves_out_ids_and_addresses() {
        let api = teams_core::Error::Graph(graph::Error::Session(session::Error::api(
            403,
            "https://teams.example.com/conversations/19:secret@thread.v2/properties",
            serde_json::json!({"error": {"message": "Forbidden for 19:secret@thread.v2"}}),
        )));
        assert_eq!(failure_kind(&api), "HTTP 403");
        let unknown = teams_core::Error::UnknownConversation("19:secret@thread.v2".into());
        assert_eq!(failure_kind(&unknown), "unknown conversation");
    }
}
