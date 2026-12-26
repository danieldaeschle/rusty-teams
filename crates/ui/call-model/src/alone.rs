use std::time::{Duration, Instant};

/// Teams web has settings for both (`minutesFromSinglePersonMeetingToPopUpStaleMeetingDialog`,
/// `minutesFromStaleMeetingDialogPopUpToAutoEnd`), Microsoft announced 10 and 3 minutes.
pub const ASK_AFTER: Duration = Duration::from_secs(10 * 60);
pub const LEAVE_AFTER: Duration = Duration::from_secs(3 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AloneStep {
    Wait,
    /// Ask whether to stay, with the minutes that are left to answer.
    Ask(u64),
    Leave,
}

/// Watches whether everybody else left the meeting. Waiting for the first person never counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AloneWatch {
    had_company: bool,
    since: Option<Instant>,
    stays: bool,
}

impl AloneWatch {
    pub fn step(&mut self, others: bool, now: Instant) -> AloneStep {
        if others {
            *self = AloneWatch {
                had_company: true,
                ..AloneWatch::default()
            };
            return AloneStep::Wait;
        }
        if !self.had_company || self.stays {
            return AloneStep::Wait;
        }
        let alone = now.saturating_duration_since(*self.since.get_or_insert(now));
        match alone.checked_sub(ASK_AFTER) {
            None => AloneStep::Wait,
            Some(asked) if asked < LEAVE_AFTER => {
                AloneStep::Ask((LEAVE_AFTER - asked).as_secs().div_ceil(60).max(1))
            }
            Some(_) => AloneStep::Leave,
        }
    }

    /// The meeting is on hold, reconnecting or in a breakout room: the time starts over.
    pub fn pause(&mut self) {
        self.since = None;
    }

    /// The user stays. Teams does not ask again until somebody was there in between.
    pub fn stay(&mut self) {
        self.stays = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(start: Instant, seconds: u64) -> Instant {
        start + Duration::from_secs(seconds)
    }

    fn left_alone(start: Instant) -> AloneWatch {
        let mut watch = AloneWatch::default();
        watch.step(true, start);
        assert_eq!(watch.step(false, start), AloneStep::Wait);
        watch
    }

    #[test]
    fn it_asks_after_ten_minutes_and_leaves_three_minutes_later() {
        let start = Instant::now();
        let mut watch = left_alone(start);
        assert_eq!(watch.step(false, after(start, 599)), AloneStep::Wait);
        assert_eq!(watch.step(false, after(start, 601)), AloneStep::Ask(3));
        assert_eq!(watch.step(false, after(start, 721)), AloneStep::Ask(1));
        assert_eq!(watch.step(false, after(start, 780)), AloneStep::Leave);
    }

    #[test]
    fn waiting_for_the_first_person_never_asks() {
        let start = Instant::now();
        let mut watch = AloneWatch::default();
        watch.step(false, start);
        assert_eq!(watch.step(false, after(start, 7_200)), AloneStep::Wait);
    }

    #[test]
    fn somebody_who_joins_closes_the_question_and_the_time_starts_over() {
        let start = Instant::now();
        let mut watch = left_alone(start);
        watch.step(false, after(start, 650));
        assert_eq!(watch.step(true, after(start, 660)), AloneStep::Wait);
        assert_eq!(watch.step(false, after(start, 700)), AloneStep::Wait);
        assert_eq!(watch.step(false, after(start, 1_200)), AloneStep::Wait);
        assert_eq!(watch.step(false, after(start, 1_301)), AloneStep::Ask(3));
    }

    #[test]
    fn who_stays_is_not_asked_again_until_somebody_was_there() {
        let start = Instant::now();
        let mut watch = left_alone(start);
        watch.step(false, after(start, 610));
        watch.stay();
        assert_eq!(watch.step(false, after(start, 9_000)), AloneStep::Wait);
        watch.step(true, after(start, 9_001));
        watch.step(false, after(start, 9_002));
        assert_eq!(watch.step(false, after(start, 9_603)), AloneStep::Ask(3));
    }

    #[test]
    fn a_pause_starts_the_time_over() {
        let start = Instant::now();
        let mut watch = left_alone(start);
        watch.pause();
        assert_eq!(watch.step(false, after(start, 2_000)), AloneStep::Wait);
        assert_eq!(watch.step(false, after(start, 2_601)), AloneStep::Ask(3));
    }
}
