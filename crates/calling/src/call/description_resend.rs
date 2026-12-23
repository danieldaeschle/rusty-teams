use std::time::Duration;

use super::setup::DriveState;
use super::*;

/// The refusal can come back after the `retargetCompletion` that ends the escalation.
const AFTER_RETARGET: Duration = Duration::from_secs(1);
const NEGOTIATION_WAIT: Duration = Duration::from_secs(3);
const MAX_RESENDS: u8 = 3;

/// An `updateMediaDescriptions` the mixer refused while it was still taking the call over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Refusal {
    pub(super) mid: String,
    pub(super) request_id: u32,
    pub(super) resends: u8,
    pub(super) retargets_before: u32,
}

/// Numbers the `updateMediaDescriptions` requests and remembers the newest one per line.
pub(super) struct DescriptionRequests {
    last_id: u32,
    newest_by_mid: BTreeMap<String, u32>,
    retargets: u32,
    refusals: mpsc::UnboundedSender<Refusal>,
}

impl DescriptionRequests {
    pub(super) fn new(last_id: u32) -> (Self, mpsc::UnboundedReceiver<Refusal>) {
        let (refusals, received) = mpsc::unbounded_channel();
        let requests = DescriptionRequests {
            last_id,
            newest_by_mid: BTreeMap::new(),
            retargets: 0,
            refusals,
        };
        (requests, received)
    }

    pub(super) fn next_id(&mut self) -> u32 {
        self.last_id += 1;
        self.last_id
    }

    pub(super) fn next_for(&mut self, mid: &str) -> u32 {
        let request_id = self.next_id();
        self.newest_by_mid.insert(mid.to_owned(), request_id);
        request_id
    }

    pub(super) fn retarget_completed(&mut self) {
        self.retargets += 1;
    }

    pub(super) fn retargets(&self) -> u32 {
        self.retargets
    }

    pub(super) fn refusals(&self) -> mpsc::UnboundedSender<Refusal> {
        self.refusals.clone()
    }

    fn is_newest(&self, mid: &str, request_id: u32) -> bool {
        self.newest_by_mid.get(mid) == Some(&request_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RefusalOutcome {
    Waiting,
    Superseded,
    GaveUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResendStep {
    Nothing,
    WaitAgain,
    Send,
}

#[derive(Debug, Default)]
pub(super) struct DescriptionResend {
    waiting: BTreeMap<String, Refusal>,
    until: Option<Instant>,
}

impl DescriptionResend {
    /// A newer request for the same line already carries its current state. Until
    /// `retargetCompletion` comes, the line waits for it as long as the peer switch does.
    pub(super) fn refused(
        &mut self,
        refusal: Refusal,
        requests: &DescriptionRequests,
        now: Instant,
    ) -> RefusalOutcome {
        if !requests.is_newest(&refusal.mid, refusal.request_id) {
            return RefusalOutcome::Superseded;
        }
        if refusal.resends >= MAX_RESENDS {
            self.waiting.remove(&refusal.mid);
            if self.waiting.is_empty() {
                self.until = None;
            }
            return RefusalOutcome::GaveUp;
        }
        let wait = if requests.retargets > refusal.retargets_before {
            AFTER_RETARGET
        } else {
            RETARGET_WAIT
        };
        self.waiting.insert(refusal.mid.clone(), refusal);
        let at = now + wait;
        self.until = Some(self.until.map_or(at, |until| until.min(at)));
        RefusalOutcome::Waiting
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.until
    }

    /// Waiting for another negotiation is not counted as a resend.
    pub(super) fn step(&self, negotiating: bool) -> ResendStep {
        if self.waiting.is_empty() {
            ResendStep::Nothing
        } else if negotiating {
            ResendStep::WaitAgain
        } else {
            ResendStep::Send
        }
    }

    pub(super) fn wait_again(&mut self, now: Instant) {
        if !self.waiting.is_empty() {
            self.until = Some(now + NEGOTIATION_WAIT);
        }
    }

    /// Drops the lines that a newer request already announced.
    pub(super) fn take_due(&mut self, requests: &DescriptionRequests) -> Vec<Refusal> {
        self.until = None;
        std::mem::take(&mut self.waiting)
            .into_values()
            .filter(|refusal| requests.is_newest(&refusal.mid, refusal.request_id))
            .collect()
    }
}

pub(super) fn on_refusal(s: &mut DriveState, refusal: Refusal, timeline: &Timeline) {
    let mid = refusal.mid.clone();
    let request_id = refusal.request_id;
    match s
        .description_resend
        .refused(refusal, &s.media_description_request, Instant::now())
    {
        RefusalOutcome::Waiting => timeline.record(
            "updateMediaDescriptions waits",
            format!("mid {mid} request {request_id}: sent again once the escalation is done"),
        ),
        RefusalOutcome::Superseded => {}
        RefusalOutcome::GaveUp => timeline.record(
            "updateMediaDescriptions given up",
            format!("mid {mid} request {request_id}: refused again after {MAX_RESENDS} resends"),
        ),
    }
}

/// Sends the line's state of now, not the refused one.
pub(super) fn resend_refused_descriptions(s: &mut DriveState, timeline: &Timeline) {
    let negotiating = s.next.is_some() || s.same_peer.is_some() || s.glare_resend.is_some();
    match s.description_resend.step(negotiating) {
        ResendStep::Nothing => {}
        ResendStep::WaitAgain => s.description_resend.wait_again(Instant::now()),
        ResendStep::Send => {
            for refusal in s.description_resend.take_due(&s.media_description_request) {
                match current_description(&s.local_video, &refusal.mid) {
                    Some(description) => send_media_descriptions(
                        &s.remote,
                        &s.media_links,
                        description,
                        refusal.resends + 1,
                        &mut s.media_description_request,
                        timeline,
                    ),
                    None => timeline.record(
                        "updateMediaDescriptions skipped",
                        format!("mid {} is no longer ours to announce", refusal.mid),
                    ),
                }
            }
        }
    }
}

fn current_description(video: &LocalVideo, mid: &str) -> Option<MediaDescription> {
    let camera_mid = video.camera_mid().unwrap_or_else(|| CAMERA_MID.to_owned());
    if mid == camera_mid {
        return Some(MediaDescription::camera_line(camera_mid, video.camera_on()));
    }
    mixer_share_update(video).filter(|description| description.mid == mid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(mid: &str, request_id: u32, resends: u8, retargets_before: u32) -> Refusal {
        Refusal {
            mid: mid.to_owned(),
            request_id,
            resends,
            retargets_before,
        }
    }

    #[test]
    fn a_camera_refused_before_retarget_completion_waits_for_it() {
        let now = Instant::now();
        let (mut requests, _received) = DescriptionRequests::new(1);
        let request_id = requests.next_for("2");
        let mut resend = DescriptionResend::default();
        let refused = refusal("2", request_id, 0, requests.retargets());
        assert_eq!(
            resend.refused(refused.clone(), &requests, now),
            RefusalOutcome::Waiting
        );
        assert_eq!(resend.deadline(), Some(now + RETARGET_WAIT));
        requests.retarget_completed();
        assert_eq!(resend.step(false), ResendStep::Send);
        assert_eq!(resend.take_due(&requests), vec![refused]);
        assert_eq!(resend.deadline(), None);
        assert_eq!(resend.step(false), ResendStep::Nothing);
    }

    #[test]
    fn a_refusal_that_comes_back_after_retarget_completion_is_sent_again_soon() {
        let now = Instant::now();
        let (mut requests, _received) = DescriptionRequests::new(1);
        let request_id = requests.next_for("2");
        let retargets_before = requests.retargets();
        requests.retarget_completed();
        let mut resend = DescriptionResend::default();
        resend.refused(
            refusal("2", request_id, 0, retargets_before),
            &requests,
            now,
        );
        assert_eq!(resend.deadline(), Some(now + AFTER_RETARGET));
    }

    #[test]
    fn a_camera_turned_off_or_on_meanwhile_is_not_sent_again() {
        let now = Instant::now();
        let (mut requests, _received) = DescriptionRequests::new(1);
        let refused = requests.next_for("2");
        let mut resend = DescriptionResend::default();
        resend.refused(refusal("2", refused, 0, 0), &requests, now);
        requests.next_for("2");
        assert_eq!(resend.take_due(&requests), vec![]);

        let refused_late = requests.next_for("2");
        requests.next_for("2");
        assert_eq!(
            resend.refused(refusal("2", refused_late, 0, 0), &requests, now),
            RefusalOutcome::Superseded
        );
        assert_eq!(resend.step(false), ResendStep::Nothing);
    }

    #[test]
    fn another_line_does_not_supersede_the_camera() {
        let now = Instant::now();
        let (mut requests, _received) = DescriptionRequests::new(1);
        let camera = requests.next_for("2");
        let share = requests.next_for("11");
        let mut resend = DescriptionResend::default();
        resend.refused(refusal("2", camera, 0, 0), &requests, now);
        resend.refused(refusal("11", share, 0, 0), &requests, now);
        assert_eq!(
            resend.take_due(&requests),
            vec![refusal("11", share, 0, 0), refusal("2", camera, 0, 0)]
        );
    }

    #[test]
    fn the_earliest_deadline_wins() {
        let now = Instant::now();
        let (mut requests, _received) = DescriptionRequests::new(1);
        let camera = requests.next_for("2");
        let share = requests.next_for("11");
        requests.retarget_completed();
        let mut resend = DescriptionResend::default();
        resend.refused(refusal("2", camera, 0, 1), &requests, now);
        resend.refused(refusal("11", share, 0, 0), &requests, now);
        assert_eq!(resend.deadline(), Some(now + AFTER_RETARGET));
    }

    #[test]
    fn repeated_refusals_give_up() {
        let now = Instant::now();
        let (mut requests, _received) = DescriptionRequests::new(1);
        let mut resend = DescriptionResend::default();
        for resends in 0..MAX_RESENDS {
            let request_id = requests.next_for("2");
            assert_eq!(
                resend.refused(refusal("2", request_id, resends, 0), &requests, now),
                RefusalOutcome::Waiting
            );
            assert_eq!(resend.take_due(&requests).len(), 1);
        }
        let request_id = requests.next_for("2");
        assert_eq!(
            resend.refused(refusal("2", request_id, MAX_RESENDS, 0), &requests, now),
            RefusalOutcome::GaveUp
        );
        assert_eq!(resend.step(false), ResendStep::Nothing);
        assert_eq!(resend.deadline(), None);
    }

    #[test]
    fn waiting_for_another_negotiation_is_not_counted() {
        let now = Instant::now();
        let later = now + Duration::from_secs(10);
        let (mut requests, _received) = DescriptionRequests::new(1);
        let request_id = requests.next_for("2");
        let mut resend = DescriptionResend::default();
        resend.refused(refusal("2", request_id, 0, 0), &requests, now);
        assert_eq!(resend.step(true), ResendStep::WaitAgain);
        resend.wait_again(later);
        assert_eq!(resend.deadline(), Some(later + NEGOTIATION_WAIT));
        assert_eq!(
            resend.take_due(&requests),
            vec![refusal("2", request_id, 0, 0)]
        );
    }

    #[tokio::test]
    async fn the_resend_carries_the_lines_state_of_now() {
        let factory = devices::shared_factory();
        let (handle, control) = crate::control::call_channel();
        let video = LocalVideo::new(
            &factory,
            crate::video_send::VideoMode::Pattern,
            handle.video.clone(),
            control.updates(),
        );
        assert_eq!(
            current_description(&video, CAMERA_MID),
            Some(MediaDescription::camera_line(CAMERA_MID, false))
        );
        assert_eq!(current_description(&video, SHARE_MID), None);
        assert_eq!(current_description(&video, "7"), None);
    }

    #[test]
    fn request_ids_keep_counting_from_the_first_one() {
        let (mut requests, _received) = DescriptionRequests::new(1);
        assert_eq!(requests.next_for("2"), 2);
        assert_eq!(requests.next_id(), 3);
        assert_eq!(requests.next_for("11"), 4);
    }
}
