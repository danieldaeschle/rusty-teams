use std::time::{Duration, Instant};

use calling::MeetingRole;
use chrono::{DateTime, Utc};

/// Teams: `FIVE_MINUTES_IN_MILISECONDS`, the notice stays for 20 seconds.
const END_LEAD: chrono::Duration = chrono::Duration::minutes(5);
const END_SHOWN: chrono::Duration = chrono::Duration::seconds(20);
/// Teams: `lowerHandUfdDelayInMs`, and 12 seconds for a notice of this kind.
const HAND_DELAY: Duration = Duration::from_secs(3);
const HAND_SHOWN: Duration = Duration::from_secs(12);
const SPOTLIGHT_SHOWN: Duration = HAND_SHOWN;
const ROLE_SHOWN: Duration = HAND_SHOWN;
const LOBBY_MUTE_SHOWN: Duration = HAND_SHOWN;
const RENAME_SHOWN: Duration = HAND_SHOWN;
/// Teams waits this long before it says that somebody has another name.
const RENAMED_DELAY: Duration = Duration::from_secs(5);

/// Says once that the planned end is five minutes away. Whoever joins later than that is not told.
#[derive(Debug, Clone, Default)]
pub struct EndAlert {
    armed: Option<DateTime<Utc>>,
    shown_at: Option<DateTime<Utc>>,
}

impl EndAlert {
    pub fn step(&mut self, end: Option<DateTime<Utc>>, now: DateTime<Utc>) {
        if self.shown_at.is_some_and(|shown| now >= shown + END_SHOWN) {
            self.shown_at = None;
        }
        match end {
            Some(end) if now < end - END_LEAD => self.armed = Some(end),
            Some(end) if self.armed == Some(end) => {
                self.armed = None;
                self.shown_at = (now < end).then_some(now);
            }
            _ => self.armed = None,
        }
    }

    pub fn is_shown(&self) -> bool {
        self.shown_at.is_some()
    }

    pub fn close(&mut self) {
        self.shown_at = None;
    }
}

/// Lowers the own raised hand some seconds after its owner spoke, unless they keep it raised.
#[derive(Debug, Clone, Default)]
pub struct HandAlert {
    was_speaking: bool,
    due: Option<Instant>,
    shown_at: Option<Instant>,
    done: bool,
}

impl HandAlert {
    /// True when the hand goes down now.
    pub fn step(&mut self, raised: bool, speaking: bool, now: Instant) -> bool {
        let was_speaking = std::mem::replace(&mut self.was_speaking, speaking);
        let started = speaking && !was_speaking;
        if !raised {
            *self = HandAlert {
                was_speaking: speaking,
                ..Default::default()
            };
            return false;
        }
        if let Some(shown) = self.shown_at {
            let over = now >= shown + HAND_SHOWN;
            if over {
                self.shown_at = None;
            }
            return over;
        }
        if self.done {
            return false;
        }
        if started {
            self.due = Some(now + HAND_DELAY);
        }
        if self.due.is_some_and(|due| now >= due) {
            self.done = true;
            self.shown_at = Some(now);
        }
        false
    }

    pub fn is_shown(&self) -> bool {
        self.shown_at.is_some()
    }

    pub fn keep_raised(&mut self) {
        self.shown_at = None;
    }
}

/// Says that everybody sees the own video big, and when that is over.
#[derive(Debug, Clone, Default)]
pub struct SpotlightAlert {
    spotlit: bool,
    shown_at: Option<Instant>,
}

impl SpotlightAlert {
    pub fn step(&mut self, spotlit: bool, now: Instant) {
        if spotlit != self.spotlit {
            self.spotlit = spotlit;
            self.shown_at = Some(now);
        } else if (self.shown_at).is_some_and(|shown| now >= shown + SPOTLIGHT_SHOWN) {
            self.shown_at = None;
        }
    }

    /// While it is shown: true for the start of the spotlight, false for its end.
    pub fn shown(&self) -> Option<bool> {
        self.shown_at.map(|_| self.spotlit)
    }
}

/// Says that somebody gave you another role. The role on joining is not told.
#[derive(Debug, Clone, Default)]
pub struct RoleAlert {
    role: Option<MeetingRole>,
    shown_at: Option<Instant>,
}

impl RoleAlert {
    pub fn step(&mut self, role: Option<MeetingRole>, now: Instant) {
        if role.is_some() && role != self.role {
            self.shown_at = self.role.map(|_| now);
            self.role = role;
        } else if (self.shown_at).is_some_and(|shown| now >= shown + ROLE_SHOWN) {
            self.shown_at = None;
        }
    }

    pub fn shown(&self) -> Option<MeetingRole> {
        self.role.filter(|_| self.shown_at.is_some())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameNews {
    /// People can change their name in this meeting.
    Allowed,
    /// Somebody did.
    Used,
}

/// Says once per meeting that names can be changed, and once that somebody changed theirs.
#[derive(Debug, Clone, Default)]
pub struct RenameAlert {
    first_seen: Option<Instant>,
    told_use: bool,
    shown: Option<(RenameNews, Instant)>,
}

impl RenameAlert {
    pub fn step(&mut self, allowed: bool, used: bool, now: Instant) {
        if (self.shown).is_some_and(|(_, shown)| now >= shown + RENAME_SHOWN) {
            self.shown = None;
        }
        if !allowed {
            return;
        }
        let first_seen = *self.first_seen.get_or_insert_with(|| {
            self.shown = Some((RenameNews::Allowed, now));
            now
        });
        if used && !self.told_use && now >= first_seen + RENAMED_DELAY {
            self.told_use = true;
            self.shown = Some((RenameNews::Used, now));
        }
    }

    pub fn shown(&self) -> Option<RenameNews> {
        self.shown.map(|(news, _)| news)
    }

    pub fn close(&mut self) {
        self.shown = None;
    }
}

/// The lobby notice, turned off for the rest of the meeting. Says so for a while, with Undo.
#[derive(Debug, Clone, Copy, Default)]
pub struct LobbyMute {
    muted: bool,
    shown_at: Option<Instant>,
}

impl LobbyMute {
    pub fn set(&mut self, muted: bool, now: Instant) {
        self.muted = muted;
        self.shown_at = muted.then_some(now);
    }

    pub fn step(&mut self, now: Instant) {
        if (self.shown_at).is_some_and(|shown| now >= shown + LOBBY_MUTE_SHOWN) {
            self.shown_at = None;
        }
    }

    pub fn is_muted(&self) -> bool {
        self.muted
    }

    pub fn is_shown(&self) -> bool {
        self.shown_at.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_names_are_told_once_and_not_right_away() {
        let mut alert = RenameAlert::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        alert.step(false, true, at(0));
        assert_eq!(alert.shown(), None);
        alert.step(true, true, at(1));
        alert.step(true, true, at(5));
        assert_eq!(alert.shown(), Some(RenameNews::Allowed));
        alert.step(true, true, at(6));
        assert_eq!(alert.shown(), Some(RenameNews::Used));
        alert.close();
        alert.step(true, true, at(7));
        assert_eq!(alert.shown(), None);

        let mut alert = RenameAlert::default();
        alert.step(true, false, at(0));
        alert.step(true, false, at(12));
        assert_eq!(alert.shown(), None);
        alert.step(true, true, at(40));
        assert_eq!(alert.shown(), Some(RenameNews::Used));
    }

    #[test]
    fn a_new_role_is_told_but_not_the_first_one() {
        let start = Instant::now();
        let mut alert = RoleAlert::default();
        let mut shown = |role, seconds| {
            alert.step(role, start + Duration::from_secs(seconds));
            alert.shown()
        };
        let (presenter, attendee) = (Some(MeetingRole::Presenter), Some(MeetingRole::Attendee));
        assert_eq!(shown(None, 0), None);
        assert_eq!(shown(presenter, 1), None);
        assert_eq!(shown(attendee, 2), attendee);
        assert_eq!(shown(None, 3), attendee);
        assert_eq!(shown(attendee, 14), None);
        assert_eq!(shown(None, 15), None);
        assert_eq!(shown(attendee, 16), None);
        assert_eq!(shown(presenter, 17), presenter);
    }

    #[test]
    fn the_end_is_told_once_five_minutes_before_and_goes_away() {
        let end = DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::hours(1);
        let before = |seconds| end - chrono::Duration::seconds(seconds);
        let mut alert = EndAlert::default();
        let mut shown_at = |seconds| {
            alert.step(Some(end), before(seconds));
            alert.is_shown()
        };
        assert!(!shown_at(301));
        assert!(shown_at(300));
        assert!(shown_at(281));
        assert!(!shown_at(280));
        assert!(!shown_at(200));

        let mut late = EndAlert::default();
        late.step(Some(end), before(200));
        assert!(!late.is_shown());
        let mut unknown = EndAlert::default();
        unknown.step(None, before(300));
        assert!(!unknown.is_shown());
    }

    #[test]
    fn the_own_spotlight_is_told_when_it_starts_and_when_it_ends() {
        let start = Instant::now();
        let mut alert = SpotlightAlert::default();
        let mut shown = |spotlit, seconds| {
            alert.step(spotlit, start + Duration::from_secs(seconds));
            alert.shown()
        };
        assert_eq!(shown(false, 0), None);
        assert_eq!(shown(true, 1), Some(true));
        assert_eq!(shown(true, 12), Some(true));
        assert_eq!(shown(true, 13), None);
        assert_eq!(shown(true, 60), None);
        assert_eq!(shown(false, 61), Some(false));
        assert_eq!(shown(true, 62), Some(true));
        assert_eq!(shown(false, 63), Some(false));
        assert_eq!(shown(false, 75), None);
    }

    #[test]
    fn a_muted_lobby_stays_muted_after_its_notice() {
        let start = Instant::now();
        let mut mute = LobbyMute::default();
        assert!(!mute.is_muted() && !mute.is_shown());
        mute.set(true, start);
        mute.step(start + Duration::from_secs(11));
        assert!(mute.is_muted() && mute.is_shown());
        mute.step(start + Duration::from_secs(12));
        assert!(mute.is_muted() && !mute.is_shown());
        mute.set(false, start);
        assert!(!mute.is_muted() && !mute.is_shown());
    }

    #[test]
    fn a_meeting_that_got_longer_is_told_at_its_new_end() {
        let end = DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::hours(1);
        let later = end + chrono::Duration::minutes(30);
        let mut alert = EndAlert::default();
        alert.step(Some(end), end - chrono::Duration::minutes(6));
        alert.step(Some(later), end - chrono::Duration::minutes(5));
        assert!(!alert.is_shown());
        alert.step(Some(later), later - chrono::Duration::minutes(5));
        assert!(alert.is_shown());
    }

    #[test]
    fn a_hand_goes_down_after_its_owner_spoke() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut alert = HandAlert::default();
        // Talking while raising the hand is not yet the turn.
        assert!(!alert.step(false, true, at(0)));
        assert!(!alert.step(true, true, at(10)));
        assert!(!alert.is_shown());
        alert.step(true, false, at(11));
        alert.step(true, true, at(12));
        alert.step(true, false, at(14));
        assert!(!alert.is_shown());
        alert.step(true, false, at(15));
        assert!(alert.is_shown());
        assert!(!alert.step(true, false, at(26)));
        assert!(alert.step(true, false, at(27)));
    }

    #[test]
    fn a_hand_kept_raised_is_not_asked_about_again() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut alert = HandAlert::default();
        let speak = |alert: &mut HandAlert, from| {
            alert.step(true, false, at(from));
            alert.step(true, true, at(from + 1));
            alert.step(true, true, at(from + 4));
        };
        speak(&mut alert, 0);
        alert.keep_raised();
        assert!(!alert.step(true, true, at(60)));
        speak(&mut alert, 70);
        assert!(!alert.is_shown());
        alert.step(false, false, at(80));
        speak(&mut alert, 90);
        assert!(alert.is_shown());
    }
}
