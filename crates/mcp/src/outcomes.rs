use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Per writer: one agent's backlog does not push out another's results.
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
        let same_writer = |existing: &UnseenOutcome| existing.writer == outcome.writer;
        if self
            .unseen
            .iter()
            .filter(|existing| same_writer(existing))
            .count()
            >= CAPACITY
            && let Some(oldest) = self.unseen.iter().position(same_writer)
        {
            self.unseen.remove(oldest);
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

    pub fn deadline(&self, writer: &str) -> Option<Instant> {
        self.last_seen.get(writer).map(|seen| *seen + LISTEN_WINDOW)
    }

    /// The writer `from` goes on as `to`. Tells whether an unseen outcome was its.
    pub fn rename_writer(&mut self, from: &str, to: &str) -> bool {
        if let Some(seen) = self.last_seen.remove(from) {
            let last = self.last_seen.entry(to.to_owned()).or_insert(seen);
            *last = seen.max(*last);
        }
        let mut renamed = false;
        for outcome in &mut self.unseen {
            if outcome.writer.as_deref() == Some(from) {
                outcome.writer = Some(to.to_owned());
                renamed = true;
            }
        }
        renamed
    }

    /// Take visible outcomes from this writer without changing the order of withheld entries.
    pub fn take(
        &mut self,
        writers: &[String],
        readable: impl Fn(&UnseenOutcome) -> bool,
    ) -> Vec<UnseenOutcome> {
        let (taken, kept) = std::mem::take(&mut self.unseen)
            .into_iter()
            .partition(|outcome| outcome.belongs_to(writers) && readable(outcome));
        self.unseen = kept;
        taken
    }

    pub fn forget_seen(&mut self, proposal_ids: &[&str], writers: &[String]) -> bool {
        let before = self.unseen.len();
        self.unseen.retain(|outcome| {
            !(proposal_ids.contains(&outcome.proposal_id.as_str()) && outcome.belongs_to(writers))
        });
        self.unseen.len() != before
    }

    pub fn forget(&mut self, proposal_ids: &[&str]) -> bool {
        let before = self.unseen.len();
        self.unseen
            .retain(|outcome| !proposal_ids.contains(&outcome.proposal_id.as_str()));
        self.unseen.len() != before
    }
}

impl UnseenOutcome {
    fn belongs_to(&self, writers: &[String]) -> bool {
        self.writer
            .as_ref()
            .is_some_and(|writer| writers.contains(writer))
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

    #[test]
    fn one_writers_backlog_does_not_push_out_another_writers_result() {
        let mut outcomes = Outcomes::default();
        outcomes.record(outcome("theirs", Some("connection:b"), None));
        for index in 0..CAPACITY + 5 {
            outcomes.record(outcome(
                &format!("mine-{index}"),
                Some("connection:a"),
                None,
            ));
        }
        assert!(
            outcomes
                .unseen()
                .iter()
                .any(|entry| entry.proposal_id == "theirs")
        );
        let mine = outcomes
            .unseen()
            .iter()
            .filter(|entry| entry.writer.as_deref() == Some("connection:a"))
            .count();
        assert_eq!(mine, CAPACITY);
        assert!(
            !outcomes
                .unseen()
                .iter()
                .any(|entry| entry.proposal_id == "mine-0")
        );
    }

    fn writers(list: &[&str]) -> Vec<String> {
        list.iter().map(|writer| (*writer).to_owned()).collect()
    }

    #[test]
    fn only_the_original_writer_gets_the_outcome() {
        let mut outcomes = Outcomes::default();
        outcomes.record(outcome("p1", Some("connection:a"), Some("claude")));
        assert!(
            outcomes
                .take(&writers(&["connection:b"]), |_| true)
                .is_empty()
        );
        assert_eq!(
            outcomes.take(&writers(&["connection:a"]), |_| true).len(),
            1
        );
        assert!(
            outcomes
                .take(&writers(&["connection:a"]), |_| true)
                .is_empty()
        );
    }

    #[test]
    fn a_claimed_session_label_never_replaces_the_resolved_writer() {
        let mut outcomes = Outcomes::default();
        let mut entry = outcome("p1", Some("connection:a"), Some("claude"));
        entry.session_id = Some("s1".into());
        outcomes.record(entry);
        assert!(
            outcomes
                .take(&writers(&["session:s1"]), |_| true)
                .is_empty()
        );
        assert_eq!(
            outcomes.take(&writers(&["connection:a"]), |_| true).len(),
            1
        );
    }

    #[test]
    fn a_withheld_outcome_keeps_its_queue_position() {
        let mut outcomes = Outcomes::default();
        for index in 0..CAPACITY {
            outcomes.record(outcome(&index.to_string(), Some("connection:a"), None));
        }
        assert!(
            outcomes
                .take(&writers(&["connection:a"]), |_| false)
                .is_empty()
        );
        outcomes.record(outcome("new", Some("connection:a"), None));
        assert_eq!(outcomes.unseen().first().unwrap().proposal_id, "1");
    }
}
