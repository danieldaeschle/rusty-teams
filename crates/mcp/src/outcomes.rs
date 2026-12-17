use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const CAPACITY: usize = 200;
/// How long after its last call an agent still counts as there: one wait_for_event lasts up to 50 s.
pub const LISTEN_WINDOW: Duration = Duration::from_secs(70);

/// What became of one reviewed write, kept until the agent that wrote it has been told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnseenOutcome {
    pub seq: u64,
    pub proposal_id: String,
    pub conversation_id: String,
    pub kind: OutcomeKind,
    pub outcome: String,
    #[serde(default)]
    pub feedback: Option<String>,
    #[serde(default)]
    pub writer: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OutcomeKind {
    Message,
    Reaction { message_id: String },
    MessageChange { message_id: String, action: String },
}

impl UnseenOutcome {
    /// The same shape wait_for_event uses for the event this outcome stands for.
    pub fn to_event(&self) -> Value {
        let mut event = match &self.kind {
            OutcomeKind::Message => json!({ "type": "proposal_resolved" }),
            OutcomeKind::Reaction { message_id } => {
                json!({ "type": "reaction_resolved", "message_id": message_id })
            }
            OutcomeKind::MessageChange { message_id, action } => json!({
                "type": "message_change_resolved",
                "message_id": message_id,
                "action": action,
            }),
        };
        event["seq"] = json!(self.seq);
        event["proposal_id"] = json!(self.proposal_id);
        event["conversation_id"] = json!(self.conversation_id);
        event["outcome"] = json!(self.outcome);
        if let Some(feedback) = &self.feedback {
            event["feedback"] = json!(feedback);
        }
        event
    }
}

/// Who is asking: the writer identities this connection used and the agent its client names.
#[derive(Debug, Clone, Copy)]
pub struct Caller<'a> {
    pub writers: &'a [String],
    pub agent: Option<&'a str>,
}

#[derive(Debug, Default)]
pub struct Outcomes {
    unseen: Vec<UnseenOutcome>,
    last_seen: HashMap<String, Instant>,
}

impl Outcomes {
    pub fn restore(&mut self, unseen: Vec<UnseenOutcome>) {
        self.unseen = unseen;
    }

    pub fn unseen(&self) -> &[UnseenOutcome] {
        &self.unseen
    }

    pub fn record(&mut self, outcome: UnseenOutcome) {
        self.unseen
            .retain(|existing| existing.proposal_id != outcome.proposal_id);
        if self.unseen.len() == CAPACITY {
            self.unseen.remove(0);
        }
        self.unseen.push(outcome);
    }

    pub fn touch(&mut self, writers: &[String], now: Instant) {
        for writer in writers {
            self.last_seen.insert(writer.clone(), now);
        }
    }

    pub fn listening(&self, writer: &str, now: Instant) -> bool {
        self.last_seen
            .get(writer)
            .is_some_and(|seen| now.duration_since(*seen) < LISTEN_WINDOW)
    }

    /// Removes and returns what this caller has not been told yet.
    pub fn take(&mut self, caller: Caller<'_>, now: Instant) -> Vec<UnseenOutcome> {
        let (taken, kept) = std::mem::take(&mut self.unseen)
            .into_iter()
            .partition(|outcome| self.belongs_to(outcome, caller, now));
        self.unseen = kept;
        taken
    }

    /// Drops what this caller already read as events; another agent's results stay.
    pub fn forget_seen(&mut self, proposal_ids: &[&str], caller: Caller<'_>, now: Instant) -> bool {
        let (seen, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.unseen)
            .into_iter()
            .partition(|outcome| {
                proposal_ids.contains(&outcome.proposal_id.as_str())
                    && self.belongs_to(outcome, caller, now)
            });
        self.unseen = kept;
        !seen.is_empty()
    }

    pub fn forget(&mut self, proposal_ids: &[&str]) -> bool {
        let before = self.unseen.len();
        self.unseen
            .retain(|outcome| !proposal_ids.contains(&outcome.proposal_id.as_str()));
        self.unseen.len() != before
    }

    fn belongs_to(&self, outcome: &UnseenOutcome, caller: Caller<'_>, now: Instant) -> bool {
        if let Some(writer) = &outcome.writer
            && caller.writers.contains(writer)
        {
            return true;
        }
        if let Some(session_id) = &outcome.session_id
            && caller
                .writers
                .iter()
                .any(|writer| writer.strip_prefix("session:") == Some(session_id))
        {
            return true;
        }
        // A connection ends with the client or the app; its agent reconnects under a new id.
        let orphaned = match &outcome.writer {
            Some(writer) => writer.starts_with("connection:") && !self.listening(writer, now),
            None => outcome.session_id.is_none(),
        };
        orphaned && caller.agent.is_some() && outcome.agent.as_deref() == caller.agent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(proposal_id: &str, writer: Option<&str>, agent: Option<&str>) -> UnseenOutcome {
        UnseenOutcome {
            seq: 1,
            proposal_id: proposal_id.to_owned(),
            conversation_id: "c1".to_owned(),
            kind: OutcomeKind::Message,
            outcome: "sent".to_owned(),
            feedback: None,
            writer: writer.map(str::to_owned),
            agent: agent.map(str::to_owned),
            session_id: None,
        }
    }

    fn writers(list: &[&str]) -> Vec<String> {
        list.iter().map(|writer| (*writer).to_owned()).collect()
    }

    #[test]
    fn the_writer_gets_its_outcome_once() {
        let mut outcomes = Outcomes::default();
        outcomes.record(outcome("p1", Some("connection:a"), Some("claude")));
        let mine = writers(&["connection:a"]);
        let caller = Caller {
            writers: &mine,
            agent: Some("claude"),
        };
        let now = Instant::now();
        assert_eq!(outcomes.take(caller, now).len(), 1);
        assert!(outcomes.take(caller, now).is_empty());
    }

    #[test]
    fn another_live_connection_of_the_same_agent_does_not_take_it() {
        let mut outcomes = Outcomes::default();
        let now = Instant::now();
        outcomes.touch(&writers(&["connection:a"]), now);
        outcomes.record(outcome("p1", Some("connection:a"), Some("claude")));
        let other = writers(&["connection:b"]);
        let caller = Caller {
            writers: &other,
            agent: Some("claude"),
        };
        assert!(outcomes.take(caller, now).is_empty());
    }

    #[test]
    fn a_reconnected_agent_gets_what_its_gone_connection_left() {
        let mut outcomes = Outcomes::default();
        let start = Instant::now();
        outcomes.touch(&writers(&["connection:a"]), start);
        outcomes.record(outcome("p1", Some("connection:a"), Some("claude")));
        let later = start + LISTEN_WINDOW + Duration::from_secs(1);
        let other = writers(&["connection:b"]);
        let codex = Caller {
            writers: &other,
            agent: Some("codex"),
        };
        assert!(outcomes.take(codex, later).is_empty());
        let claude = Caller {
            writers: &other,
            agent: Some("claude"),
        };
        assert_eq!(outcomes.take(claude, later).len(), 1);
    }

    #[test]
    fn a_session_outcome_goes_only_to_that_session() {
        let mut outcomes = Outcomes::default();
        let mut entry = outcome("p1", Some("session:s1"), Some("claude"));
        entry.session_id = Some("s1".to_owned());
        outcomes.record(entry);
        let now = Instant::now();
        let stranger = writers(&["connection:x"]);
        let caller = Caller {
            writers: &stranger,
            agent: Some("claude"),
        };
        assert!(outcomes.take(caller, now).is_empty());
        let session = writers(&["session:s1"]);
        let caller = Caller {
            writers: &session,
            agent: Some("claude"),
        };
        assert_eq!(outcomes.take(caller, now).len(), 1);
    }

    #[test]
    fn a_newer_outcome_of_the_same_proposal_replaces_the_older() {
        let mut outcomes = Outcomes::default();
        outcomes.record(outcome("p1", Some("connection:a"), None));
        let mut again = outcome("p1", Some("connection:a"), None);
        again.outcome = "discarded".to_owned();
        outcomes.record(again);
        assert_eq!(outcomes.unseen().len(), 1);
        assert_eq!(outcomes.unseen()[0].outcome, "discarded");
    }

    #[test]
    fn reading_an_event_forgets_only_the_readers_own_outcome() {
        let mut outcomes = Outcomes::default();
        let now = Instant::now();
        outcomes.touch(&writers(&["connection:a", "connection:b"]), now);
        outcomes.record(outcome("p1", Some("connection:a"), Some("claude")));
        outcomes.record(outcome("p2", Some("connection:b"), Some("claude")));
        let mine = writers(&["connection:a"]);
        let caller = Caller {
            writers: &mine,
            agent: Some("claude"),
        };
        assert!(outcomes.forget_seen(&["p1", "p2"], caller, now));
        assert_eq!(outcomes.unseen().len(), 1);
        assert_eq!(outcomes.unseen()[0].proposal_id, "p2");
    }

    #[test]
    fn the_event_shape_matches_wait_for_event() {
        let mut entry = outcome("p1", None, None);
        entry.outcome = "revision_requested".to_owned();
        entry.feedback = Some("shorter".to_owned());
        let event = entry.to_event();
        assert_eq!(event["type"], "proposal_resolved");
        assert_eq!(event["feedback"], "shorter");
        let mut change = outcome("p2", None, None);
        change.kind = OutcomeKind::MessageChange {
            message_id: "m1".to_owned(),
            action: "delete".to_owned(),
        };
        assert_eq!(change.to_event()["type"], "message_change_resolved");
        assert_eq!(change.to_event()["action"], "delete");
    }
}
