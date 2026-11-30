//! Decides when a call report is written.
//!
//! The report is written as soon as the call is over:
//! - when the engine sends its diagnostics (the last thing `run` sends, also when it stops
//!   before the call started),
//! - or [`REPORT_FALLBACK`] after the call ended, when the diagnostics never come,
//! - or when the update channel closes before either.
//!
//! When the fallback wrote the report and the diagnostics arrive later (a teardown slower
//! than the fallback), the same files are written once more with them. Nothing else
//! rewrites a written report.

use std::time::Duration;

use calling::{CallState, CallUpdate};

pub const REPORT_FALLBACK: Duration = Duration::from_secs(10);

pub fn missing_diagnostics_notice() -> String {
    format!(
        "Report written without engine diagnostics: they did not arrive within {} s after the call ended",
        REPORT_FALLBACK.as_secs()
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportStep {
    Wait,
    StartFallback,
    Write,
    Rewrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Running,
    Ended,
    WrittenWithout,
    Final,
}

#[derive(Debug, Clone, Default)]
pub struct ReportFinish {
    phase: Phase,
}

impl ReportFinish {
    pub fn observe(&mut self, update: &CallUpdate) -> ReportStep {
        match (self.phase, update) {
            (Phase::Final, _) => ReportStep::Wait,
            (Phase::WrittenWithout, CallUpdate::Diagnostics(_)) => {
                self.phase = Phase::Final;
                ReportStep::Rewrite
            }
            (Phase::WrittenWithout, _) => ReportStep::Wait,
            (_, CallUpdate::Diagnostics(_)) => {
                self.phase = Phase::Final;
                ReportStep::Write
            }
            (Phase::Running, CallUpdate::State(CallState::Ended { .. })) => {
                self.phase = Phase::Ended;
                ReportStep::StartFallback
            }
            _ => ReportStep::Wait,
        }
    }

    pub fn fallback_elapsed(&mut self) -> ReportStep {
        match self.phase {
            Phase::Running | Phase::Ended => {
                self.phase = Phase::WrittenWithout;
                ReportStep::Write
            }
            Phase::WrittenWithout | Phase::Final => ReportStep::Wait,
        }
    }

    pub fn channel_closed(&mut self) -> ReportStep {
        match self.phase {
            Phase::Running | Phase::Ended => {
                self.phase = Phase::Final;
                ReportStep::Write
            }
            Phase::WrittenWithout | Phase::Final => ReportStep::Wait,
        }
    }

    pub fn written(&self) -> bool {
        matches!(self.phase, Phase::WrittenWithout | Phase::Final)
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
    fn late_diagnostics_after_the_fallback_rewrite_the_report_once() {
        let mut finish = ReportFinish::default();
        assert_eq!(finish.observe(&ended()), ReportStep::StartFallback);
        assert_eq!(finish.fallback_elapsed(), ReportStep::Write);
        assert_eq!(finish.observe(&diagnostics()), ReportStep::Rewrite);
        assert_eq!(finish.observe(&diagnostics()), ReportStep::Wait);
        assert_eq!(finish.channel_closed(), ReportStep::Wait);
    }

    #[test]
    fn diagnostics_without_an_end_write_at_once() {
        let mut finish = ReportFinish::default();
        assert_eq!(finish.observe(&diagnostics()), ReportStep::Write);
        assert_eq!(finish.channel_closed(), ReportStep::Wait);
    }

    #[test]
    fn the_missing_diagnostics_notice_names_the_fallback_time() {
        let seconds = format!("within {} s", REPORT_FALLBACK.as_secs());
        assert!(missing_diagnostics_notice().contains(&seconds));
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
