//! Read marks of a work account: one per conversation at a time, a pause after a failure, and
//! failures logged by kind only, never with a chat id or text.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// How long a conversation whose read mark failed waits before the next try.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// A read mark that has not answered by then counts as failed, so the next one can go.
pub(crate) const ANSWER_WITHIN: Duration = Duration::from_secs(120);

/// Read marks on their way to the server, and when one last failed, by conversation.
#[derive(Default)]
pub(crate) struct WorkReadMarks {
    in_flight: HashSet<String>,
    failed_at: HashMap<String, Instant>,
}

impl WorkReadMarks {
    /// False while a read mark for the conversation is on its way or failed less than a
    /// minute ago: every sync asks again for the open chat, and a refused one would be sent
    /// on each of them.
    pub(crate) fn begin(&mut self, conversation_id: &str, now: Instant) -> bool {
        if self
            .failed_at
            .get(conversation_id)
            .is_some_and(|failed_at| now.duration_since(*failed_at) < RETRY_AFTER)
        {
            return false;
        }
        self.in_flight.insert(conversation_id.to_owned())
    }

    pub(crate) fn finish(&mut self, conversation_id: &str, sent: bool, now: Instant) {
        self.in_flight.remove(conversation_id);
        if sent {
            self.failed_at.remove(conversation_id);
        } else {
            self.failed_at.insert(conversation_id.to_owned(), now);
        }
    }

    pub(crate) fn is_on_its_way(&self, conversation_id: &str) -> bool {
        self.in_flight.contains(conversation_id)
    }

    /// A connection that is back may take the read marks that failed without it.
    pub(crate) fn connection_back(&mut self) {
        self.failed_at.clear();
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
        Error::NoBrowser { .. } | Error::BrowserStuck => "no browser".to_owned(),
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
        let now = Instant::now();
        let mut marks = WorkReadMarks::default();
        assert!(marks.begin("c1", now));
        assert!(!marks.begin("c1", now));
        assert!(marks.is_on_its_way("c1"));
        assert!(marks.begin("c2", now));
        marks.finish("c1", true, now);
        assert!(!marks.is_on_its_way("c1"));
        assert!(marks.begin("c1", now));
    }

    #[test]
    fn a_failed_read_mark_waits_before_the_next_try() {
        let now = Instant::now();
        let mut marks = WorkReadMarks::default();
        assert!(marks.begin("c1", now));
        marks.finish("c1", false, now);
        assert!(!marks.begin("c1", now + Duration::from_secs(30)));
        assert!(marks.begin("c1", now + RETRY_AFTER));
        marks.finish("c1", false, now);

        marks.connection_back();
        assert!(marks.begin("c1", now));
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
