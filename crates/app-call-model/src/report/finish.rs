//! Decides when a call report is written.
//!
//! The report is written once per call, as soon as the call is over:
//! - when the engine sends its diagnostics (the last thing `run` sends after teardown),
//! - or [`REPORT_FALLBACK`] after the call ended, when the diagnostics never come,
//! - or when the update channel closes before either.
//!
//! A written report is final. Updates that arrive later never rewrite it: a second write
//! would race the first on the same files and raise a second notice. A report written by
//! the fallback says that the diagnostics were missing, which is itself the finding.

use std::time::Duration;

use calling::{CallState, CallUpdate};

pub const REPORT_FALLBACK: Duration = Duration::from_secs(10);

pub const MISSING_DIAGNOSTICS_NOTICE: &str = "Report written without engine diagnostics: they did not arrive within 10 s after the call ended";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportStep {
    Wait,
    StartFallback,
    Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Running,
    Ended,
    Written,
}

#[derive(Debug, Clone, Default)]
pub struct ReportFinish {
    phase: Phase,
}

impl ReportFinish {
    pub fn observe(&mut self, update: &CallUpdate) -> ReportStep {
        match (self.phase, update) {
            (Phase::Written, _) => ReportStep::Wait,
            (_, CallUpdate::Diagnostics(_)) => self.write(),
            (Phase::Running, CallUpdate::State(CallState::Ended { .. })) => {
                self.phase = Phase::Ended;
                ReportStep::StartFallback
            }
            _ => ReportStep::Wait,
        }
    }

    pub fn fallback_elapsed(&mut self) -> ReportStep {
        match self.phase {
            Phase::Written => ReportStep::Wait,
            _ => self.write(),
        }
    }

    pub fn channel_closed(&mut self) -> ReportStep {
        self.fallback_elapsed()
    }

    pub fn written(&self) -> bool {
        self.phase == Phase::Written
    }

    fn write(&mut self) -> ReportStep {
        self.phase = Phase::Written;
        ReportStep::Write
    }
}

#[cfg(test)]
mod tests {
    use calling::EndReason;

    use super::*;

    fn ended() -> CallUpdate {
        CallUpdate::State(CallState::Ended {
            reason: EndReason::LocalHangup,
        })
    }

    fn diagnostics() -> CallUpdate {
        CallUpdate::Diagnostics(Box::default())
    }

    #[test]
    fn diagnostics_write_the_report_once() {
        let mut finish = ReportFinish::default();
        assert_eq!(finish.observe(&ended()), ReportStep::StartFallback);
        assert_eq!(finish.observe(&diagnostics()), ReportStep::Write);
        assert!(finish.written());
        assert_eq!(finish.fallback_elapsed(), ReportStep::Wait);
        assert_eq!(finish.observe(&diagnostics()), ReportStep::Wait);
        assert_eq!(finish.channel_closed(), ReportStep::Wait);
    }

    #[test]
    fn the_fallback_writes_when_diagnostics_never_come() {
        let mut finish = ReportFinish::default();
        assert_eq!(finish.observe(&ended()), ReportStep::StartFallback);
        assert_eq!(finish.fallback_elapsed(), ReportStep::Write);
        assert_eq!(finish.observe(&diagnostics()), ReportStep::Wait);
        assert_eq!(finish.channel_closed(), ReportStep::Wait);
    }

    #[test]
    fn a_second_end_does_not_start_another_fallback() {
        let mut finish = ReportFinish::default();
        assert_eq!(finish.observe(&ended()), ReportStep::StartFallback);
        assert_eq!(finish.observe(&ended()), ReportStep::Wait);
    }

    #[test]
    fn a_closed_channel_writes_when_nothing_else_did() {
        let mut finish = ReportFinish::default();
        assert_eq!(
            finish.observe(&CallUpdate::State(CallState::Connecting)),
            ReportStep::Wait
        );
        assert_eq!(finish.channel_closed(), ReportStep::Write);
        assert_eq!(finish.channel_closed(), ReportStep::Wait);
    }
}
