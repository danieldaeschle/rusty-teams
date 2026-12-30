//! A tenant can end a login early (conditional access "sign-in frequency"). Microsoft then refuses
//! every new access token, while the ones already there still work: chats run on, the calendar,
//! calls and older messages do not load. Teams web does not flag that by itself.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Sign-in frequency ran out (70043 and 70044), or the password changed (50173).
const ENDED: [&str; 3] = ["AADSTS70043:", "AADSTS70044:", "AADSTS50173:"];

fn login_ended(reason: &str) -> bool {
    ENDED.iter().any(|code| reason.contains(code))
}

/// A refusal nobody repeated for this long says nothing any more: Teams may have renewed the login
/// and the scope was not asked for since.
const REFUSAL_COUNTS_FOR: Duration = Duration::from_secs(15 * 60);

#[derive(Debug, Default)]
pub(crate) struct LoginEnded(Mutex<Refused>);

#[derive(Debug, Default)]
struct Refused {
    /// With the time of the last refusal.
    scopes: HashMap<String, Instant>,
    since: Option<Instant>,
}

impl LoginEnded {
    pub(crate) fn token_refused(&self, scope: &str, reason: &str) {
        if login_ended(reason) {
            self.refused_at(scope, Instant::now());
        }
    }

    fn refused_at(&self, scope: &str, now: Instant) {
        let mut refused = self.0.lock().unwrap();
        refused.forget_old(now);
        refused.scopes.insert(scope.to_owned(), now);
        refused.since.get_or_insert(now);
    }

    /// Only this scope: it may still run on an older token while the others are refused.
    pub(crate) fn token_works(&self, scope: &str) {
        self.0.lock().unwrap().scopes.remove(scope);
    }

    pub(crate) fn clear(&self) {
        *self.0.lock().unwrap() = Refused::default();
    }

    pub(crate) fn lasted(&self) -> Option<Duration> {
        self.lasted_at(Instant::now())
    }

    fn lasted_at(&self, now: Instant) -> Option<Duration> {
        let mut refused = self.0.lock().unwrap();
        refused.forget_old(now);
        Some(now.duration_since(refused.since?))
    }
}

impl Refused {
    fn forget_old(&mut self, now: Instant) {
        self.scopes
            .retain(|_, last| now.duration_since(*last) < REFUSAL_COUNTS_FOR);
        if self.scopes.is_empty() {
            self.since = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REASON: &str = "teams: invalid_grant: AADSTS70043: The refresh token has expired or is \
        invalid due to sign-in frequency checks by conditional access.";

    #[test]
    fn an_ended_login_counts_until_the_refused_scopes_work_again() {
        let ended = LoginEnded::default();
        ended.token_refused("mail", "teams: invalid_grant: AADSTS65001: no consent");
        ended.token_refused("mail", "teams: invalid_grant: AADSTS700432: other");
        assert_eq!(ended.lasted(), None);
        ended.token_refused("mail", REASON);
        ended.token_refused("calls", REASON);
        ended.token_works("calls");
        assert!(ended.lasted().is_some(), "calls ran on an older token");
        ended.token_works("mail");
        assert_eq!(ended.lasted(), None);
    }

    #[test]
    fn a_refusal_that_is_not_repeated_stops_counting() {
        let ended = LoginEnded::default();
        let start = Instant::now();
        ended.refused_at("mail", start);
        let later = start + REFUSAL_COUNTS_FOR / 2;
        ended.refused_at("calls", later);
        assert_eq!(ended.lasted_at(later), Some(REFUSAL_COUNTS_FOR / 2));
        let still = start + REFUSAL_COUNTS_FOR;
        assert_eq!(ended.lasted_at(still), Some(REFUSAL_COUNTS_FOR));
        assert_eq!(ended.lasted_at(later + REFUSAL_COUNTS_FOR), None);
    }
}
