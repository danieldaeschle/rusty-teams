//! An expired Teams session is not a sign-in yet. When every refresh token in Teams web has
//! expired, Teams flags a sign-in but keeps renewing in a hidden frame through the sign-in cookie
//! of login.microsoftonline.com, and that can work minutes later (after a suspend, the first try
//! may fail on the network). So the app shows "Connecting" for a while and asks to sign in only
//! when Teams did not renew the session by then. When Teams recorded `InteractionRequired`, that
//! is as soon as Teams web shows its own banner. A refusal by Microsoft itself (e.g. MFA) does
//! not wait: Teams cannot heal it.
//!
//! The diagnostics log gets one line when the wait starts, one when it runs out, and one when the
//! session comes back, with how long that took.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::backend::ConnectionState;
use app_base::diagnostics::SessionDiagnostics;

/// How long Teams web gets to renew an expired session before the app asks to sign in.
pub const WAIT: Duration = Duration::from_secs(2 * 60);

/// `interactionRequiredBannerDelay` of Teams web.
pub const WAIT_FOR_THE_USER: Duration = Duration::from_secs(30);

#[derive(Debug, Default)]
struct Expiry {
    since: Option<Instant>,
    /// Since when Microsoft wants the user, as Teams web recorded it.
    user_wanted: Option<Instant>,
    asked: bool,
    /// The chat folders already waited for Teams and asked, see `folder_login`.
    folders_ask: bool,
}

impl Expiry {
    /// The state to show for an expired session at `now`, and a line for the log.
    fn expired(&mut self, now: Instant, reason: &str) -> (ConnectionState, Option<String>) {
        let mut line = None;
        let since = *self.since.get_or_insert_with(|| {
            line = Some(format!(
                "session: Teams web asks to sign in again; waiting up to {} min for Teams to renew the session{}",
                WAIT.as_secs() / 60,
                if reason.is_empty() {
                    String::new()
                } else {
                    format!(" ({reason})")
                }
            ));
            now
        });
        if session::text_wants_the_user(reason) {
            self.user_wanted.get_or_insert(now);
        } else if !reason.is_empty() && !self.asked {
            self.user_wanted = None;
        }
        if !self.waited_out(now) {
            let state = if self.folders_ask {
                ConnectionState::LoginRequired
            } else {
                ConnectionState::Connecting
            };
            return (state, line);
        }
        if !std::mem::replace(&mut self.asked, true) {
            line = Some(format!(
                "session: Teams did not renew the session within {} s: asking to sign in",
                now.duration_since(since).as_secs()
            ));
        }
        (ConnectionState::LoginRequired, line)
    }

    fn waited_out(&self, now: Instant) -> bool {
        let past = |since: Option<Instant>, wait| {
            since.is_some_and(|since| now.duration_since(since) >= wait)
        };
        self.since.is_none() || past(self.since, WAIT) || past(self.user_wanted, WAIT_FOR_THE_USER)
    }

    /// The session works again; a line for the log when it had expired.
    fn renewed(&mut self, now: Instant) -> Option<String> {
        self.user_wanted = None;
        let since = self.since.take()?;
        let asked = std::mem::replace(&mut self.asked, false);
        let seconds = now.duration_since(since).as_secs();
        Some(format!(
            "session: renewed {}m {:02}s after it expired, {}",
            seconds / 60,
            seconds % 60,
            if asked {
                "after the app asked to sign in"
            } else {
                "without a sign-in"
            }
        ))
    }
}

/// Shared by the sync and live-update loops of one session.
#[derive(Debug, Default)]
pub struct RenewalWait {
    expiry: Mutex<Expiry>,
    log: SessionDiagnostics,
}

impl RenewalWait {
    pub fn new(log: SessionDiagnostics) -> Self {
        RenewalWait {
            log,
            ..RenewalWait::default()
        }
    }

    /// `Connecting` while Teams may still renew the session, then `LoginRequired`.
    pub fn expired(&self) -> ConnectionState {
        self.expired_by("")
    }

    /// Like [`Self::expired`]; `reason` goes in the log line when the wait starts, so it shows
    /// which request found no token.
    pub fn expired_by(&self, reason: &str) -> ConnectionState {
        let Ok(mut expiry) = self.expiry.lock() else {
            return ConnectionState::LoginRequired;
        };
        let (state, line) = expiry.expired(Instant::now(), reason);
        if let Some(line) = line {
            self.log.record(line);
        }
        state
    }

    /// Live updates stay refused while a sync works: the wait goes on if the session expired,
    /// any other refusal asks to sign in.
    pub fn refused(&self) -> ConnectionState {
        let Ok(mut expiry) = self.expiry.lock() else {
            return ConnectionState::LoginRequired;
        };
        if expiry.since.is_none() {
            return ConnectionState::LoginRequired;
        }
        let (state, line) = expiry.expired(Instant::now(), "");
        drop(expiry);
        if let Some(line) = line {
            self.log.record(line);
        }
        state
    }

    /// A real refusal by Microsoft (e.g. MFA) cancels any pending renewal wait so later syncs
    /// cannot overwrite `LoginRequired` with `Connecting`.
    pub fn abort(&self) {
        if let Ok(mut expiry) = self.expiry.lock() {
            expiry.since = None;
            expiry.user_wanted = None;
            expiry.asked = false;
        }
    }

    /// Whether Teams had its time to renew this session itself, whatever the folders say.
    pub fn waited_out(&self) -> bool {
        (self.expiry.lock()).map_or(true, |expiry| expiry.waited_out(Instant::now()))
    }

    /// While the folders ask for a sign-in, an expired session shows that instead of `Connecting`.
    pub fn folders_ask(&self, ask: bool) {
        if let Ok(mut expiry) = self.expiry.lock() {
            expiry.folders_ask = ask;
        }
    }

    /// A live connection started: the session is valid again.
    pub fn renewed(&self) {
        let line = self
            .expiry
            .lock()
            .ok()
            .and_then(|mut expiry| expiry.renewed(Instant::now()));
        if let Some(line) = line {
            self.log.record(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expired_session_asks_to_sign_in_only_after_the_wait() {
        let start = Instant::now();
        let mut expiry = Expiry::default();
        let (state, line) = expiry.expired(start, "");
        assert_eq!(state, ConnectionState::Connecting);
        assert!(line.is_some_and(|line| line.contains("waiting up to 2 min")));
        let (state, line) = expiry.expired(start + WAIT - Duration::from_secs(1), "");
        assert_eq!(state, ConnectionState::Connecting);
        assert_eq!(line, None);
        let (state, line) = expiry.expired(start + WAIT, "");
        assert_eq!(state, ConnectionState::LoginRequired);
        assert!(line.is_some_and(|line| line.contains("asking to sign in")));
        let (state, line) = expiry.expired(start + WAIT * 2, "");
        assert_eq!(state, ConnectionState::LoginRequired);
        assert_eq!(line, None);
    }

    #[test]
    fn teams_gets_only_its_own_half_minute_when_microsoft_wants_the_user() {
        let wanted = "no fresh token for x (token refresh failed in teams: interaction_required: \
                      Teams web asks to sign in again, Microsoft wants the user)";
        let second = Duration::from_secs(1);
        let start = Instant::now();
        let mut expiry = Expiry::default();
        let mut state = |now, reason| expiry.expired(now, reason).0;
        assert_eq!(state(start, ""), ConnectionState::Connecting);
        let recorded = start + second * 20;
        assert_eq!(state(recorded, wanted), ConnectionState::Connecting);
        let ends = recorded + WAIT_FOR_THE_USER;
        assert_eq!(state(ends - second, ""), ConnectionState::Connecting);
        assert_eq!(state(ends, ""), ConnectionState::LoginRequired);
        assert!(expiry.waited_out(ends));

        let failed = "no fresh token for x (token refresh failed in teams: interaction_required: \
                      Teams web asks to sign in again)";
        let (state, _) = expiry.expired(ends + second, failed);
        assert_eq!(state, ConnectionState::LoginRequired, "it goes on asking");

        expiry.renewed(ends);
        let (state, _) = expiry.expired(ends + second, "");
        assert_eq!(state, ConnectionState::Connecting);
        assert!(!expiry.waited_out(ends + WAIT_FOR_THE_USER + second));

        let mut expiry = Expiry::default();
        expiry.expired(start, wanted);
        expiry.expired(start + second * 15, failed);
        let (state, _) = expiry.expired(start + second * 45, failed);
        assert_eq!(state, ConnectionState::Connecting, "Teams took it back");
    }

    #[test]
    fn an_expired_session_does_not_take_back_the_prompt_of_the_folders() {
        let renewal = RenewalWait::default();
        renewal.folders_ask(true);
        assert!(renewal.waited_out(), "a refusal without a wait");
        assert_eq!(renewal.expired(), ConnectionState::LoginRequired);
        assert!(!renewal.waited_out(), "Teams keeps its time to renew");
        renewal.renewed();
        assert_eq!(renewal.expired(), ConnectionState::LoginRequired);
        renewal.renewed();
        renewal.folders_ask(false);
        assert_eq!(renewal.expired(), ConnectionState::Connecting);
    }

    #[test]
    fn a_renewal_is_logged_with_how_long_it_took() {
        let start = Instant::now();
        let mut expiry = Expiry::default();
        assert_eq!(expiry.renewed(start), None);
        expiry.expired(start, "");
        assert_eq!(
            expiry
                .renewed(start + Duration::from_secs(13 * 60 + 30))
                .as_deref(),
            Some("session: renewed 13m 30s after it expired, without a sign-in")
        );
        assert_eq!(expiry.renewed(start + WAIT), None);
        expiry.expired(start, "");
        expiry.expired(start + WAIT, "");
        assert!(
            expiry
                .renewed(start + WAIT + Duration::from_secs(5))
                .is_some_and(|line| line.ends_with("after the app asked to sign in"))
        );
    }

    #[test]
    fn a_new_expiry_waits_again() {
        let start = Instant::now();
        let mut expiry = Expiry::default();
        expiry.expired(start, "");
        expiry.expired(start + WAIT, "");
        expiry.renewed(start + WAIT);
        let later = start + WAIT * 3;
        assert_eq!(expiry.expired(later, "").0, ConnectionState::Connecting);
    }

    #[test]
    fn refused_continues_only_while_waiting_and_abort_stops_the_wait() {
        let renewal = RenewalWait::default();
        assert_eq!(renewal.refused(), ConnectionState::LoginRequired);
        assert_eq!(renewal.expired(), ConnectionState::Connecting);
        assert_eq!(renewal.refused(), ConnectionState::Connecting);
        renewal.abort();
        assert_eq!(renewal.refused(), ConnectionState::LoginRequired);
    }

    #[test]
    fn the_first_line_names_the_request_that_found_no_token() {
        let start = Instant::now();
        let mut expiry = Expiry::default();
        let (_, line) = expiry.expired(start, "no fresh token for https://x/Scope");
        assert!(
            line.unwrap()
                .ends_with("(no fresh token for https://x/Scope)")
        );
        let (_, line) = expiry.expired(start + Duration::from_secs(1), "other");
        assert!(line.is_none());
    }
}
