//! The chat folder read asks for a fresh token on every try, so it is refused as soon as the login
//! is gone. The chat token can work much longer, and the app would look online until it runs out,
//! with calls already unreachable.

use tokio::time::Instant;

use crate::renewal_wait::WAIT;

/// Whether to ask for a sign-in because of refused chat folders. Its own wait: `RenewalWait`
/// restarts with every live connection, also one on a chat token that still works.
#[derive(Debug, Default)]
pub(crate) struct FolderLogin {
    refused_since: Option<Instant>,
    asked: bool,
}

impl FolderLogin {
    /// Takes in a folder read that just ended. Only a refusal can start asking, so an old one
    /// never opens a sign-in that Teams made unnecessary since. A running call goes first: the
    /// sign-in window restarts the browser. Returns the line to log.
    pub(crate) fn read_ended(
        &mut self,
        error: Option<&str>,
        in_call: bool,
        now: Instant,
    ) -> Option<String> {
        let Some(error) = error else {
            return self.login_works(now);
        };
        if !session::text_asks_for_sign_in(error) {
            return if service_answered(error) {
                self.login_works(now)
            } else {
                None
            };
        }
        let Some(since) = self.refused_since else {
            self.refused_since = Some(now);
            return Some("session: chat folders refused, Teams web asks to sign in again".into());
        };
        if self.asked || in_call || now.duration_since(since) < WAIT {
            return None;
        }
        self.asked = true;
        Some("session: chat folders still refused: asking to sign in".into())
    }

    fn login_works(&mut self, now: Instant) -> Option<String> {
        let since = std::mem::take(self).refused_since?;
        Some(format!(
            "session: chat folders load again after {} s",
            now.duration_since(since).as_secs()
        ))
    }

    pub(crate) fn asks(&self) -> bool {
        self.asked
    }
}

/// The service turned the request down itself, so it got a token. `HTTP 0` never reached it, and a
/// failed token request can name an HTTP status too.
fn service_answered(error: &str) -> bool {
    !error.contains("no fresh token")
        && error
            .split("HTTP ")
            .skip(1)
            .any(|rest| rest.starts_with(|digit: char| ('1'..='9').contains(&digit)))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const REFUSED: Option<&str> = Some(
        "folder service: no fresh token for s (token refresh failed in teams: \
         interaction_required: Teams web asks to sign in again)",
    );

    fn refused_for(login: &mut FolderLogin, start: Instant, wait: Duration, in_call: bool) {
        login.read_ended(REFUSED, false, start);
        assert!(!login.asks());
        login.read_ended(REFUSED, in_call, start + wait);
    }

    #[test]
    fn refused_folders_ask_to_sign_in_after_the_wait_until_they_load() {
        let start = Instant::now();
        let mut login = FolderLogin::default();
        refused_for(&mut login, start, WAIT - Duration::from_secs(1), false);
        assert!(!login.asks());
        assert!(login.read_ended(REFUSED, false, start + WAIT).is_some());
        assert!(login.asks());
        assert_eq!(login.read_ended(REFUSED, false, start + WAIT * 2), None);
        assert!(login.asks());
        login.read_ended(None, false, start + WAIT * 3);
        assert!(!login.asks());
        login.read_ended(REFUSED, false, start + WAIT * 4);
        assert!(!login.asks(), "a new refusal waits again");
    }

    #[test]
    fn a_running_call_holds_the_sign_in_back() {
        let start = Instant::now();
        let mut login = FolderLogin::default();
        refused_for(&mut login, start, WAIT * 5, true);
        assert!(!login.asks());
        login.read_ended(REFUSED, false, start + WAIT * 6);
        assert!(login.asks());
    }

    #[test]
    fn an_answer_of_the_service_ends_it_but_a_dead_network_does_not() {
        let start = Instant::now();
        let offline = Some("folder service: HTTP 0: \"error sending request\" (csa)");
        let mut login = FolderLogin::default();
        refused_for(&mut login, start, WAIT, false);
        login.read_ended(offline, false, start + WAIT);
        assert!(login.asks());
        let no_token = Some("no fresh token for s (token refresh failed in teams: HTTP 502)");
        login.read_ended(no_token, false, start + WAIT);
        assert!(login.asks());
        login.read_ended(Some("HTTP 404: null (csa)"), false, start + WAIT);
        assert!(!login.asks(), "the login works, the folders do not");

        let mut login = FolderLogin::default();
        login.read_ended(offline, false, start);
        login.read_ended(offline, false, start + WAIT * 2);
        assert!(!login.asks());
    }
}
