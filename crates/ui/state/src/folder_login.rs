//! The chat folder read asks for a fresh token on every try, so it is refused as soon as the login
//! is gone. The chat token can work much longer, and the app would look online until it runs out,
//! with calls already unreachable.

use tokio::time::Instant;

use crate::renewal_wait::{WAIT, WAIT_FOR_THE_USER};

/// Whether to ask for a sign-in because of refused chat folders. Its own wait: `RenewalWait`
/// restarts with every live connection, also one on a chat token that still works.
#[derive(Debug, Default)]
pub(crate) struct FolderLogin {
    refused_since: Option<Instant>,
    /// Since when Microsoft wants the user, see `renewal_wait`.
    user_wanted: Option<Instant>,
    asked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FolderAnswer {
    /// This read was refused, after Teams had its time to renew the login.
    SignIn,
    /// The app asked for a sign-in, and the login works again.
    Works,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct FolderRead {
    pub(crate) login: Option<FolderAnswer>,
    pub(crate) line: Option<String>,
}

impl FolderLogin {
    /// Takes in a folder read that just ended.
    pub(crate) fn read_ended(&mut self, error: Option<&str>, now: Instant) -> FolderRead {
        let Some(error) = error else {
            return self.login_works(now);
        };
        if !session::text_asks_for_sign_in(error) {
            if service_answered(error) {
                return self.login_works(now);
            }
            // The sign-in page is still open. Says so again: a lost network shows in between.
            if self.asked && session::text_sign_in_pending(error) {
                return FolderRead {
                    login: Some(FolderAnswer::SignIn),
                    line: None,
                };
            }
            self.sync_failed(error);
            return FolderRead::default();
        }
        if session::text_wants_the_user(error) {
            self.user_wanted.get_or_insert(now);
        } else if !self.asked {
            self.user_wanted = None;
        }
        let Some(since) = self.refused_since else {
            self.refused_since = Some(now);
            return FolderRead {
                login: None,
                line: Some("session: chat folders refused, Teams web asks to sign in again".into()),
            };
        };
        let user_waited = (self.user_wanted)
            .is_some_and(|wanted| now.duration_since(wanted) >= WAIT_FOR_THE_USER);
        if !user_waited && now.duration_since(since) < WAIT {
            return FolderRead::default();
        }
        let first = !std::mem::replace(&mut self.asked, true);
        FolderRead {
            login: Some(FolderAnswer::SignIn),
            line: first.then(|| "session: chat folders still refused: asking to sign in".into()),
        }
    }

    /// Teams can not renew without a network, so its time starts over. Also for a sync that failed
    /// before it came to the folders.
    pub(crate) fn sync_failed(&mut self, error: &str) {
        if !self.asked && session::text_network_failed(error) {
            self.refused_since = None;
            self.user_wanted = None;
        }
    }

    fn login_works(&mut self, now: Instant) -> FolderRead {
        let FolderLogin {
            refused_since,
            asked,
            ..
        } = std::mem::take(self);
        FolderRead {
            login: asked.then_some(FolderAnswer::Works),
            line: refused_since.map(|since| {
                format!(
                    "session: chat folders load again after {} s",
                    now.duration_since(since).as_secs()
                )
            }),
        }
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

    #[test]
    fn refused_folders_ask_to_sign_in_after_the_wait_until_they_load() {
        let start = Instant::now();
        let mut login = FolderLogin::default();
        assert_eq!(login.read_ended(REFUSED, start).login, None);
        let early = start + WAIT - Duration::from_secs(1);
        assert_eq!(login.read_ended(REFUSED, early).login, None);
        assert!(!login.asks());

        let asking = login.read_ended(REFUSED, start + WAIT);
        assert_eq!(asking.login, Some(FolderAnswer::SignIn));
        assert!(asking.line.is_some());
        let again = login.read_ended(REFUSED, start + WAIT * 2);
        assert_eq!(again.login, Some(FolderAnswer::SignIn));
        assert_eq!(again.line, None, "logged once");
        assert!(login.asks());

        let works = login.read_ended(None, start + WAIT * 3);
        assert_eq!(works.login, Some(FolderAnswer::Works));
        assert!(!login.asks());
        let refused_again = login.read_ended(REFUSED, start + WAIT * 4);
        assert_eq!(refused_again.login, None, "a new refusal waits again");
    }

    #[test]
    fn folders_ask_half_a_minute_after_microsoft_wants_the_user() {
        let wanted = REFUSED
            .unwrap()
            .replace("again)", "again, Microsoft wants the user)");
        let second = Duration::from_secs(1);
        let start = Instant::now();
        let mut login = FolderLogin::default();
        login.read_ended(REFUSED, start);
        let recorded = start + second * 60;
        assert_eq!(login.read_ended(Some(&wanted), recorded).login, None);
        let ends = recorded + WAIT_FOR_THE_USER;
        assert_eq!(login.read_ended(Some(&wanted), ends - second).login, None);
        let asking = login.read_ended(Some(&wanted), ends);
        assert_eq!(asking.login, Some(FolderAnswer::SignIn));
        let again = login.read_ended(REFUSED, ends + second);
        assert_eq!(again.login, Some(FolderAnswer::SignIn), "it goes on asking");
    }

    #[test]
    fn a_dead_network_before_the_prompt_starts_the_wait_again() {
        let start = Instant::now();
        let mut login = FolderLogin::default();
        login.read_ended(REFUSED, start);
        let offline = Some("folder service: HTTP 0: \"error sending request\" (csa)");
        assert_eq!(
            login.read_ended(offline, start + WAIT),
            FolderRead::default()
        );
        let back = start + WAIT * 2;
        assert_eq!(login.read_ended(REFUSED, back).login, None);
        let asking = login.read_ended(REFUSED, back + WAIT);
        assert_eq!(asking.login, Some(FolderAnswer::SignIn));
    }

    #[test]
    fn a_sync_that_fails_before_the_folders_starts_the_wait_again_only_without_a_network() {
        let start = Instant::now();
        for (error, answer) in [
            ("HTTP 0: \"error sending request\"", None),
            ("HTTP 503: busy", Some(FolderAnswer::SignIn)),
            ("unexpected service answer: x", Some(FolderAnswer::SignIn)),
            (REFUSED.unwrap(), Some(FolderAnswer::SignIn)),
        ] {
            let mut login = FolderLogin::default();
            login.read_ended(REFUSED, start);
            login.sync_failed(error);
            let read = login.read_ended(REFUSED, start + WAIT);
            assert_eq!(read.login, answer, "{error}");
        }
        let mut asking = FolderLogin::default();
        asking.read_ended(REFUSED, start);
        asking.read_ended(REFUSED, start + WAIT);
        asking.sync_failed("HTTP 0: \"error sending request\"");
        let read = asking.read_ended(REFUSED, start + WAIT);
        assert_eq!(read.login, Some(FolderAnswer::SignIn), "it goes on asking");
        let page_open = Some("Microsoft 365 login required: sign in in the browser window");
        let read = asking.read_ended(page_open, start + WAIT);
        assert_eq!(read.login, Some(FolderAnswer::SignIn));
        let read = FolderLogin::default().read_ended(page_open, start);
        assert_eq!(read.login, None, "no prompt from the open page alone");
    }

    #[test]
    fn an_answer_of_the_service_ends_it_but_a_dead_network_does_not() {
        let start = Instant::now();
        let mut login = FolderLogin::default();
        login.read_ended(REFUSED, start);
        login.read_ended(REFUSED, start + WAIT);
        for unclear in [
            "folder service: HTTP 0: \"error sending request\" (csa)",
            "no fresh token for s (token refresh failed in teams: HTTP 502)",
        ] {
            let read = login.read_ended(Some(unclear), start + WAIT);
            assert_eq!(read, FolderRead::default(), "{unclear}");
            assert!(login.asks());
        }
        // The service's own words are no refusal of the login.
        let answer = Some("HTTP 404: Teams web asks to sign in again (csa)");
        let read = login.read_ended(answer, start + WAIT);
        assert_eq!(read.login, Some(FolderAnswer::Works));
        assert!(!login.asks());
    }
}
