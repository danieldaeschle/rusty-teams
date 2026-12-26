use std::sync::{Mutex, MutexGuard};

use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;

/// What an agent token opens. The user's own MCP token is not one of these: it opens `/mcp`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Grant {
    /// `/mcp-readonly`: the read tools, for the Agents panel of a chat.
    ReadOnly,
    /// `/mcp-run`: the tools the app approves for an agent it runs over ACP, as the app session
    /// with this id and no other. What the caller says about its session is ignored, so an agent
    /// cannot act as another one.
    Session(String),
}

#[derive(Clone)]
pub(crate) struct Issued {
    pub(crate) token: String,
    pub(crate) grant: Grant,
    /// Cancelled when the token is revoked, which also ends the open connections it made.
    pub(crate) revoked: CancellationToken,
    agent_id: String,
    /// Its run has not taken up its prompt yet: the calls that come with it wait.
    held: bool,
}

/// Tokens the app hands to one agent each, so one can be taken back without the others noticing.
/// They live in memory only: after a restart every agent gets a new one.
#[derive(Default)]
pub struct AgentTokens {
    issued: Mutex<Vec<Issued>>,
}

impl AgentTokens {
    fn lock(&self) -> MutexGuard<'_, Vec<Issued>> {
        self.issued
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The read-only token of `agent_id`, the same one until it is revoked.
    pub fn read_only(&self, agent_id: &str) -> String {
        let mut issued = self.lock();
        if let Some(known) = issued
            .iter()
            .find(|known| known.agent_id == agent_id && known.grant == Grant::ReadOnly)
        {
            return known.token.clone();
        }
        issue(&mut issued, agent_id, Grant::ReadOnly)
    }

    /// A new token for one run of `agent_id` in the app session `session_id`.
    pub fn for_run(&self, agent_id: &str, session_id: &str) -> String {
        issue(
            &mut self.lock(),
            agent_id,
            Grant::Session(session_id.to_owned()),
        )
    }

    /// The app session the run token `token` is for.
    pub(crate) fn session_of(&self, token: &str) -> Option<String> {
        match self.find(token)?.grant {
            Grant::Session(session_id) => Some(session_id),
            Grant::ReadOnly => None,
        }
    }

    /// Holds the calls that come with `token` until its run took up its prompt
    /// ([`AgentHub::prompt_taken`](crate::AgentHub::prompt_taken)). An adapter has its token
    /// before it loaded the session: were it to write, or to hear what became of its drafts, and
    /// then fail to load it, the run that comes next would not have that.
    pub fn hold(&self, token: &str) {
        self.set_held(token, true);
    }

    pub(crate) fn set_held(&self, token: &str, held: bool) {
        for known in self.lock().iter_mut().filter(|known| known.token == token) {
            known.held = held;
        }
    }

    pub(crate) fn is_held(&self, token: &str) -> bool {
        self.find(token).is_some_and(|known| known.held)
    }

    /// The app session `from` is called `to` now: its runs go on as that one.
    pub(crate) fn rename_session(&self, from: &str, to: &str) {
        for known in self.lock().iter_mut() {
            if matches!(&known.grant, Grant::Session(session_id) if session_id == from) {
                known.grant = Grant::Session(to.to_owned());
            }
        }
    }

    pub fn revoke(&self, token: &str) {
        self.revoke_where(|known| known.token == token);
    }

    /// Takes back every token of a deleted agent.
    pub fn revoke_agent(&self, agent_id: &str) {
        self.revoke_where(|known| known.agent_id == agent_id);
    }

    fn revoke_where(&self, matches: impl Fn(&Issued) -> bool) {
        self.lock().retain(|known| {
            let revoke = matches(known);
            if revoke {
                known.revoked.cancel();
            }
            !revoke
        });
    }

    /// Compares with every token, so the time taken does not tell which one nearly matched.
    pub(crate) fn find(&self, presented: &str) -> Option<Issued> {
        self.lock().iter().fold(None, |found, known| {
            let same: bool = presented.as_bytes().ct_eq(known.token.as_bytes()).into();
            if same { Some(known.clone()) } else { found }
        })
    }
}

fn issue(issued: &mut Vec<Issued>, agent_id: &str, grant: Grant) -> String {
    let token = uuid::Uuid::new_v4().simple().to_string();
    issued.push(Issued {
        token: token.clone(),
        grant,
        revoked: CancellationToken::new(),
        agent_id: agent_id.to_owned(),
        held: false,
    });
    token
}

#[cfg(test)]
mod tests {
    use super::{AgentTokens, Grant};

    #[test]
    fn an_agent_keeps_its_read_only_token_until_it_is_revoked() {
        let tokens = AgentTokens::default();
        let first = tokens.read_only("a");
        assert_eq!(tokens.read_only("a"), first);
        assert_ne!(tokens.read_only("b"), first);

        let issued = tokens.find(&first).unwrap();
        tokens.revoke_agent("a");
        assert!(issued.revoked.is_cancelled());
        assert!(tokens.find(&first).is_none());
        assert!(tokens.find(&tokens.read_only("b")).is_some());
        assert_ne!(tokens.read_only("a"), first);
    }

    #[test]
    fn every_run_gets_its_own_token() {
        let tokens = AgentTokens::default();
        let (first, second) = (tokens.for_run("a", "s1"), tokens.for_run("a", "s1"));
        assert_ne!(first, second);
        tokens.revoke(&first);
        assert!(tokens.find(&first).is_none());
        assert_eq!(
            tokens.find(&second).unwrap().grant,
            Grant::Session("s1".to_owned())
        );
        assert!(tokens.find("").is_none());
    }
}
