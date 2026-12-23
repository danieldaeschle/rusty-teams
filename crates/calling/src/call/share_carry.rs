use std::time::Duration;

use super::setup::DriveState;
use super::signaling_loop::report_stopped_share;
use super::*;

const WAIT: Duration = Duration::from_secs(3);
const MAX_ATTEMPTS: u8 = 3;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShareCarry {
    #[default]
    Idle,
    Waiting {
        until: Instant,
        failed_attempts: u8,
    },
    Offered {
        failed_attempts: u8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CarryStep {
    Nothing,
    Forget,
    Offer,
    WaitAgain,
    GiveUp,
}

impl ShareCarry {
    fn failed_attempts(self) -> u8 {
        match self {
            ShareCarry::Idle => 0,
            ShareCarry::Waiting {
                failed_attempts, ..
            }
            | ShareCarry::Offered { failed_attempts } => failed_attempts,
        }
    }

    fn waiting(failed_attempts: u8, now: Instant) -> Self {
        ShareCarry::Waiting {
            until: now + WAIT,
            failed_attempts,
        }
    }

    /// Keeps the failed attempts, so Teams cannot restart the count by escalating again.
    pub(super) fn lost_line(self, now: Instant) -> Self {
        Self::waiting(self.failed_attempts(), now)
    }

    pub(super) fn offered(self) -> Self {
        ShareCarry::Offered {
            failed_attempts: self.failed_attempts(),
        }
    }

    pub(super) fn after_failed_attempt(self, now: Instant) -> Self {
        Self::waiting(self.failed_attempts().saturating_add(1), now)
    }

    pub(super) fn exhausted(self) -> bool {
        self.failed_attempts() >= MAX_ATTEMPTS
    }

    pub(super) fn deadline(self) -> Option<Instant> {
        match self {
            ShareCarry::Waiting { until, .. } => Some(until),
            _ => None,
        }
    }

    /// Only the first upgrade may skip the wait; retries keep their spacing.
    pub(super) fn may_offer_early(self) -> bool {
        matches!(
            self,
            ShareCarry::Waiting {
                failed_attempts: 0,
                ..
            }
        )
    }

    /// Another negotiation has its own deadline, so waiting for it is not counted.
    pub(super) fn step(self, share_live: bool, held: bool, negotiating: bool) -> CarryStep {
        if !matches!(self, ShareCarry::Waiting { .. }) {
            CarryStep::Nothing
        } else if !share_live {
            CarryStep::Forget
        } else if held || self.exhausted() {
            CarryStep::GiveUp
        } else if negotiating {
            CarryStep::WaitAgain
        } else {
            CarryStep::Offer
        }
    }

    pub(super) fn wait_again(self, now: Instant) -> Self {
        match self {
            ShareCarry::Waiting { .. } => self.lost_line(now),
            other => other,
        }
    }
}

/// Group-call sharing needs a line of our own; an upgrade to a new peer brings one.
pub(super) async fn carry_share_to_own_line(
    s: &mut DriveState,
    options: &CallOptions,
    live: &mut Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    let negotiating = s.next.is_some() || s.same_peer.is_some() || s.glare_resend.is_some();
    let step = s
        .share_carry
        .step(s.local_video.share_live(), s.local_hold, negotiating);
    match step {
        CarryStep::Nothing => {}
        CarryStep::Forget => s.share_carry = ShareCarry::Idle,
        CarryStep::GiveUp => stop_carried_share(s, options, live, control, timeline),
        CarryStep::WaitAgain => s.share_carry = s.share_carry.wait_again(Instant::now()),
        CarryStep::Offer => {
            let pending = if s.negotiator.begin_conference_upgrade() {
                escalate(
                    &s.factory,
                    &s.grant,
                    options,
                    outgoing_track(s.software_audio.as_ref(), &s.track),
                    &s.remote,
                    &s.links,
                    &s.media_leg_id,
                    &s.media_links,
                    &mut s.negotiator,
                    live,
                    timeline,
                )
                .await
            } else {
                None
            };
            match pending {
                Some(pending) => {
                    s.next = Some(pending);
                    s.share_carry = s.share_carry.offered();
                }
                None => {
                    s.share_carry = s.share_carry.after_failed_attempt(Instant::now());
                    if s.share_carry.exhausted() {
                        stop_carried_share(s, options, live, control, timeline);
                    }
                }
            }
        }
    }
}

pub(super) fn stop_carried_share(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    s.share_carry = ShareCarry::Idle;
    if s.local_video.share_live() && !s.local_video.share_sending() {
        let share_mid = s.local_video.share_mid();
        s.share_takeover.on_local_share_stopped();
        s.local_video.stop_share();
        if let Some(mid) = share_mid {
            s.media_description_request.cancel_mid(&mid);
        }
        report_stopped_share(
            s,
            options,
            live,
            control,
            timeline,
            SHARE_STOPPED_GROUP_CALL_NOTICE.into(),
        );
    }
}

/// True when the failed upgrade was ours; it goes out again until it has failed too often.
pub(super) fn share_carry_failed(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) -> bool {
    if !matches!(s.share_carry, ShareCarry::Offered { .. }) {
        return false;
    }
    s.share_carry = s.share_carry.after_failed_attempt(Instant::now());
    if s.share_carry.exhausted() {
        stop_carried_share(s, options, live, control, timeline);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_waiting_share_is_carried() {
        let offered = ShareCarry::Idle.offered();
        assert_eq!(
            ShareCarry::Idle.step(true, false, false),
            CarryStep::Nothing
        );
        assert_eq!(offered.step(true, false, false), CarryStep::Nothing);
        assert_eq!(ShareCarry::Idle.deadline(), None);
        assert_eq!(offered.deadline(), None);
    }

    #[test]
    fn a_share_that_lost_its_line_is_offered_once_nothing_else_negotiates() {
        let now = Instant::now();
        let carry = ShareCarry::Idle.lost_line(now);
        assert_eq!(carry.deadline(), Some(now + WAIT));
        assert!(carry.may_offer_early());
        assert_eq!(carry.step(true, false, false), CarryStep::Offer);
    }

    #[test]
    fn a_share_stopped_meanwhile_is_forgotten() {
        let carry = ShareCarry::Idle.lost_line(Instant::now());
        assert_eq!(carry.step(false, false, false), CarryStep::Forget);
        assert_eq!(carry.step(false, true, true), CarryStep::Forget);
    }

    #[test]
    fn a_held_call_stops_the_share_instead_of_upgrading() {
        let carry = ShareCarry::Idle.lost_line(Instant::now());
        assert_eq!(carry.step(true, true, false), CarryStep::GiveUp);
    }

    #[test]
    fn waiting_for_another_negotiation_is_not_counted() {
        let now = Instant::now();
        let mut carry = ShareCarry::Idle.lost_line(now);
        for _ in 0..10 {
            assert_eq!(carry.step(true, false, true), CarryStep::WaitAgain);
            carry = carry.wait_again(now);
        }
        assert_eq!(carry, ShareCarry::Idle.lost_line(now));
    }

    #[test]
    fn failed_upgrades_are_retried_with_spacing_then_given_up() {
        let now = Instant::now();
        let mut carry = ShareCarry::Idle.lost_line(now);
        for _ in 1..MAX_ATTEMPTS {
            carry = carry.offered().after_failed_attempt(now);
            assert_eq!(carry.deadline(), Some(now + WAIT));
            assert!(!carry.may_offer_early());
            assert_eq!(carry.step(true, false, false), CarryStep::Offer);
        }
        carry = carry.offered().after_failed_attempt(now);
        assert!(carry.exhausted());
        assert_eq!(carry.step(true, false, false), CarryStep::GiveUp);
    }

    #[test]
    fn a_new_escalation_from_teams_keeps_the_failed_attempts() {
        let now = Instant::now();
        let yielded = ShareCarry::Idle
            .lost_line(now)
            .offered()
            .after_failed_attempt(now);
        assert_eq!(yielded.lost_line(now), yielded);
        assert_eq!(yielded.offered().lost_line(now), yielded);
    }
}
