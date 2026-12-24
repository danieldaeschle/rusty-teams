use std::time::Duration;

use super::setup::DriveState;
use super::*;

/// The refusal can come back after the `retargetCompletion` that ends the escalation.
const AFTER_RETARGET: Duration = Duration::from_secs(1);
/// A request whose answer got lost. It only states how the line is, so twice does no harm.
const AFTER_LOST_ANSWER: Duration = Duration::from_secs(1);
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

/// Outcome of a queued `updateMediaDescriptions` POST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DescriptionOutcome {
    Accepted {
        leg_generation: u64,
        request_id: u32,
    },
    EscalationInProgress {
        leg_generation: u64,
        refusal: Refusal,
    },
    /// No answer came, or one that does not say whether the mixer has the change.
    Unanswered {
        leg_generation: u64,
        refusal: Refusal,
    },
    Failed {
        leg_generation: u64,
        refusal: Refusal,
    },
    Superseded {
        leg_generation: u64,
        request_id: u32,
    },
}

impl DescriptionOutcome {
    fn leg_generation(&self) -> u64 {
        match self {
            DescriptionOutcome::Accepted { leg_generation, .. }
            | DescriptionOutcome::EscalationInProgress { leg_generation, .. }
            | DescriptionOutcome::Unanswered { leg_generation, .. }
            | DescriptionOutcome::Failed { leg_generation, .. }
            | DescriptionOutcome::Superseded { leg_generation, .. } => *leg_generation,
        }
    }
}

struct QueuedDescription {
    signaling: Arc<Signaling>,
    url: String,
    description: MediaDescription,
    request_id: u32,
    resends: u8,
    retargets_before: u32,
    outcomes: mpsc::UnboundedSender<DescriptionOutcome>,
    timeline: Timeline,
}

type SharedNewestByMid = Arc<std::sync::Mutex<BTreeMap<String, u32>>>;

/// Sends `updateMediaDescriptions` one at a time per leg so rapid start/stop
/// updates cannot overtake each other on the wire (matching TsCalling's
/// operation chain) while skipping queued items already superseded by a newer
/// request for the same mid.
struct DescriptionWorker {
    url: String,
    queue: mpsc::UnboundedSender<QueuedDescription>,
    task: JoinHandle<()>,
}

impl DescriptionWorker {
    fn start(url: String, leg_generation: u64, newest_by_mid: SharedNewestByMid) -> Self {
        let (queue, mut jobs) = mpsc::unbounded_channel::<QueuedDescription>();
        let task = tokio::spawn(async move {
            while let Some(job) = jobs.recv().await {
                let is_current = newest_by_mid
                    .lock()
                    .expect("description mid lock")
                    .get(&job.description.mid)
                    == Some(&job.request_id);
                if !is_current {
                    let _ = job.outcomes.send(DescriptionOutcome::Superseded {
                        leg_generation,
                        request_id: job.request_id,
                    });
                    continue;
                }
                let mid = job.description.mid.clone();
                let refusal = Refusal {
                    mid: mid.clone(),
                    request_id: job.request_id,
                    resends: job.resends,
                    retargets_before: job.retargets_before,
                };
                let sent = format!(
                    "{mid} {} request {}",
                    job.description.direction, job.request_id
                );
                match job
                    .signaling
                    .update_media_descriptions(&job.url, &[job.description], job.request_id)
                    .await
                {
                    Ok(DescriptionsAnswer::Accepted) => {
                        let _ = job.outcomes.send(DescriptionOutcome::Accepted {
                            leg_generation,
                            request_id: job.request_id,
                        });
                    }
                    Ok(DescriptionsAnswer::EscalationInProgress) => {
                        job.timeline.record(
                            "updateMediaDescriptions failed",
                            format!("{sent}: 491 escalation in progress"),
                        );
                        let _ = job.outcomes.send(DescriptionOutcome::EscalationInProgress {
                            leg_generation,
                            refusal,
                        });
                    }
                    Err(error) => {
                        job.timeline
                            .record("updateMediaDescriptions failed", format!("{sent}: {error}"));
                        let outcome = if error.delivery_uncertain() {
                            DescriptionOutcome::Unanswered {
                                leg_generation,
                                refusal,
                            }
                        } else {
                            DescriptionOutcome::Failed {
                                leg_generation,
                                refusal,
                            }
                        };
                        let _ = job.outcomes.send(outcome);
                    }
                }
            }
        });
        DescriptionWorker { url, queue, task }
    }
}

impl Drop for DescriptionWorker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Numbers the `updateMediaDescriptions` requests and remembers the newest one per line.
pub(super) struct DescriptionRequests {
    last_id: u32,
    newest_by_mid: SharedNewestByMid,
    /// The newest request of each line until the mixer accepted or refused it for good.
    unsettled: BTreeMap<String, u32>,
    retargets: u32,
    leg_generation: u64,
    outcomes: mpsc::UnboundedSender<DescriptionOutcome>,
    worker: Option<DescriptionWorker>,
}

impl DescriptionRequests {
    pub(super) fn new(last_id: u32) -> (Self, mpsc::UnboundedReceiver<DescriptionOutcome>) {
        let (outcomes, received) = mpsc::unbounded_channel();
        let requests = DescriptionRequests {
            last_id,
            newest_by_mid: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
            unsettled: BTreeMap::new(),
            retargets: 0,
            leg_generation: 0,
            outcomes,
            worker: None,
        };
        (requests, received)
    }

    pub(super) fn next_id(&mut self) -> u32 {
        self.last_id += 1;
        self.last_id
    }

    pub(super) fn next_for(&mut self, mid: &str) -> u32 {
        let request_id = self.next_id();
        self.newest_by_mid
            .lock()
            .expect("description mid lock")
            .insert(mid.to_owned(), request_id);
        request_id
    }

    /// Cancels any unsent queued descriptions or pending 491 resends for `mid`.
    pub(super) fn cancel_mid(&mut self, mid: &str) {
        self.unsettled.remove(mid);
        self.newest_by_mid
            .lock()
            .expect("description mid lock")
            .remove(mid);
    }

    /// Retires the previous leg's queue so a stalled old-leg POST cannot block
    /// descriptions on a replacement leg and stale outcomes are ignored.
    pub(super) fn reset_leg(&mut self) {
        self.worker = None;
        self.leg_generation += 1;
        self.unsettled.clear();
        self.newest_by_mid = Arc::new(std::sync::Mutex::new(BTreeMap::new()));
    }

    fn settled(&mut self, request_id: u32) {
        self.unsettled.retain(|_, id| *id != request_id);
    }

    fn unsettled_mids(&self) -> Vec<String> {
        self.unsettled.keys().cloned().collect()
    }

    pub(super) fn is_current_leg(&self, leg_generation: u64) -> bool {
        self.leg_generation == leg_generation
    }

    pub(super) fn retarget_completed(&mut self) {
        self.retargets += 1;
    }

    #[cfg(test)]
    fn retargets(&self) -> u32 {
        self.retargets
    }

    pub(super) fn enqueue(
        &mut self,
        signaling: Arc<Signaling>,
        url: String,
        description: MediaDescription,
        resends: u8,
        timeline: Timeline,
    ) -> u32 {
        if self.worker.as_ref().is_some_and(|worker| worker.url != url) {
            self.reset_leg();
        }
        let request_id = self.next_for(&description.mid);
        self.unsettled.insert(description.mid.clone(), request_id);
        let retargets_before = self.retargets;
        let leg_generation = self.leg_generation;
        let outcomes = self.outcomes.clone();
        let newest_by_mid = self.newest_by_mid.clone();
        let worker = self.worker.get_or_insert_with(|| {
            DescriptionWorker::start(url.clone(), leg_generation, newest_by_mid)
        });
        let _ = worker.queue.send(QueuedDescription {
            signaling,
            url,
            description,
            request_id,
            resends,
            retargets_before,
            outcomes,
            timeline,
        });
        request_id
    }

    pub(super) fn is_newest(&self, mid: &str, request_id: u32) -> bool {
        self.newest_by_mid
            .lock()
            .expect("description mid lock")
            .get(mid)
            == Some(&request_id)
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
    waiting: BTreeMap<String, WaitingLine>,
}

#[derive(Debug)]
struct WaitingLine {
    refusal: Refusal,
    at: Instant,
    /// The next `retargetCompletion` ends the wait early.
    for_retarget: bool,
}

impl WaitingLine {
    fn is_due(&self, requests: &DescriptionRequests, now: Instant) -> bool {
        self.at <= now || self.for_retarget && requests.retargets > self.refusal.retargets_before
    }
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
        let for_retarget = requests.retargets <= refusal.retargets_before;
        let wait = if for_retarget {
            RETARGET_WAIT
        } else {
            AFTER_RETARGET
        };
        self.send_again(refusal, requests, now + wait, for_retarget)
    }

    fn send_again(
        &mut self,
        refusal: Refusal,
        requests: &DescriptionRequests,
        at: Instant,
        for_retarget: bool,
    ) -> RefusalOutcome {
        if !requests.is_newest(&refusal.mid, refusal.request_id) {
            return RefusalOutcome::Superseded;
        }
        if refusal.resends >= MAX_RESENDS {
            self.waiting.remove(&refusal.mid);
            return RefusalOutcome::GaveUp;
        }
        self.waiting.insert(
            refusal.mid.clone(),
            WaitingLine {
                refusal,
                at,
                for_retarget,
            },
        );
        RefusalOutcome::Waiting
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.waiting.values().map(|line| line.at).min()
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

    pub(super) fn wait_again(&mut self, requests: &DescriptionRequests, now: Instant) {
        for line in self.waiting.values_mut() {
            if line.is_due(requests, now) {
                line.at = now + NEGOTIATION_WAIT;
            }
        }
    }

    /// Drops the lines that a newer request already announced.
    pub(super) fn take_due(
        &mut self,
        requests: &DescriptionRequests,
        now: Instant,
    ) -> Vec<Refusal> {
        self.waiting
            .retain(|mid, line| requests.is_newest(mid, line.refusal.request_id));
        let due: Vec<String> = self
            .waiting
            .iter()
            .filter(|(_, line)| line.is_due(requests, now))
            .map(|(mid, _)| mid.clone())
            .collect();
        due.iter()
            .filter_map(|mid| self.waiting.remove(mid))
            .map(|line| line.refusal)
            .collect()
    }
}

pub(super) fn on_description_outcome(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    outcome: DescriptionOutcome,
    timeline: &Timeline,
) {
    if !s
        .media_description_request
        .is_current_leg(outcome.leg_generation())
    {
        return;
    }
    match outcome {
        DescriptionOutcome::Accepted { request_id, .. } => {
            s.media_description_request.settled(request_id);
            s.share_takeover.commit_share_request(request_id);
        }
        DescriptionOutcome::EscalationInProgress { refusal, .. } => {
            let wait = "once the escalation is done";
            send_again_later(
                s,
                options,
                live,
                control,
                timeline,
                refusal,
                wait,
                false,
                |s, refusal| {
                    let requests = &s.media_description_request;
                    s.description_resend
                        .refused(refusal, requests, Instant::now())
                },
            );
        }
        DescriptionOutcome::Unanswered { refusal, .. } => {
            if s.share_takeover.is_confirmed(refusal.request_id) {
                s.media_description_request.settled(refusal.request_id);
                s.share_takeover.commit_share_request(refusal.request_id);
                return;
            }
            let wait = "in a moment, its answer got lost";
            send_again_later(
                s,
                options,
                live,
                control,
                timeline,
                refusal,
                wait,
                true,
                |s, refusal| {
                    let requests = &s.media_description_request;
                    let at = Instant::now() + AFTER_LOST_ANSWER;
                    s.description_resend
                        .send_again(refusal, requests, at, false)
                },
            );
        }
        DescriptionOutcome::Failed { refusal, .. }
            if s.share_takeover.depends_on(refusal.request_id)
                && s.share_takeover.may_be_taken() =>
        {
            // The others may see the share from an earlier request. The resends give the roster
            // time to say so before the share ends.
            let wait = "in a moment, an earlier answer got lost";
            send_again_later(
                s,
                options,
                live,
                control,
                timeline,
                refusal,
                wait,
                false,
                |s, refusal| {
                    let requests = &s.media_description_request;
                    let at = Instant::now() + AFTER_LOST_ANSWER;
                    s.description_resend
                        .send_again(refusal, requests, at, false)
                },
            );
        }
        DescriptionOutcome::Failed { refusal, .. } => {
            let request_id = refusal.request_id;
            s.media_description_request.settled(request_id);
            if s.share_takeover.depends_on(request_id) {
                end_refused_share(s, options, live, control, timeline);
            } else if s.share_takeover.rollback_share_request(request_id) {
                signaling_loop::reconcile_share_takeover(s, options, live, control, timeline);
            }
        }
        DescriptionOutcome::Superseded { request_id, .. } => {
            if s.share_takeover.drop_pending_share_request(request_id) {
                signaling_loop::reconcile_share_takeover(s, options, live, control, timeline);
            }
        }
    }
}

/// The mixer never took the share, so nobody sees it.
fn end_refused_share(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
) {
    if !s.local_video.share_live() {
        return;
    }
    let end = ShareEnd::Refusal(SHARE_REFUSED_NOTICE.into());
    commands::stop_mixer_share(s, options, live, control, timeline, end);
    send_receive_change(control, s.video.reselect(&s.roster));
}

#[allow(clippy::too_many_arguments)]
fn send_again_later(
    s: &mut DriveState,
    options: &CallOptions,
    live: &Live,
    control: &mut CallControl,
    timeline: &Timeline,
    refusal: Refusal,
    wait: &str,
    maybe_taken: bool,
    schedule: impl FnOnce(&mut DriveState, Refusal) -> RefusalOutcome,
) {
    let mid = refusal.mid.clone();
    let request_id = refusal.request_id;
    let only_request = s.share_takeover.depends_on(request_id);
    // The mixer may have taken an unanswered first request, so the roster can still speak for it.
    // With an earlier request to fall back to, that one counts again at once.
    let keep = maybe_taken && only_request;
    if maybe_taken {
        s.share_takeover.note_lost_answer(request_id);
    }
    if !keep && s.share_takeover.rollback_share_request(request_id) {
        signaling_loop::reconcile_share_takeover(s, options, live, control, timeline);
    }
    let outcome = schedule(s, refusal);
    if keep && outcome != RefusalOutcome::Waiting {
        s.share_takeover.drop_pending_share_request(request_id);
    }
    match outcome {
        RefusalOutcome::Waiting => timeline.record(
            "updateMediaDescriptions waits",
            format!("mid {mid} request {request_id}: sent again {wait}"),
        ),
        RefusalOutcome::Superseded => {}
        RefusalOutcome::GaveUp => {
            timeline.record(
                "updateMediaDescriptions given up",
                format!("mid {mid} request {request_id}: failed again after {MAX_RESENDS} resends"),
            );
            s.media_description_request.settled(request_id);
            if only_request {
                end_refused_share(s, options, live, control, timeline);
            }
        }
    }
}

/// Moves to a new `updateMediaDescriptions` link of the same peer. Requests the old link has not
/// accepted would be lost with it, so their lines are announced again as they are now. With
/// `announce_live`, so are the lines that send.
pub(super) fn follow_description_link(
    s: &mut DriveState,
    old_link: Option<&String>,
    announce_live: bool,
    timeline: &Timeline,
) {
    if s.media_links.get("updateMediaDescriptions") == old_link {
        return;
    }
    let open = s.media_description_request.unsettled_mids();
    s.media_description_request.reset_leg();
    if s.layout != Layout::Conference || !s.local_video.has_lines() {
        return;
    }
    if announce_live {
        s.send_capabilities = SendCapabilityReporter::default();
    }
    let camera_mid = s
        .local_video
        .camera_mid()
        .unwrap_or_else(|| CAMERA_MID.to_owned());
    if open.contains(&camera_mid) || announce_live && s.local_video.camera_on() {
        tell_media_descriptions(
            &s.remote,
            &s.media_links,
            MediaDescription::camera_line(camera_mid, s.local_video.camera_on()),
            &mut s.media_description_request,
            timeline,
        );
    }
    let share_open = s
        .local_video
        .share_mid()
        .is_some_and(|mid| open.contains(&mid));
    if s.local_video.share_live() && (announce_live || share_open) {
        s.share_takeover.on_new_media_leg();
        commands::tell_bound_mixer_share(s, timeline);
    } else if share_open {
        commands::tell_mixer_share(s, timeline);
    }
}

/// Sends the line's state of now, not the refused one.
pub(super) fn resend_refused_descriptions(s: &mut DriveState, timeline: &Timeline) {
    let negotiating = s.next.is_some() || s.same_peer.is_some() || s.glare_resend.is_some();
    match s.description_resend.step(negotiating) {
        ResendStep::Nothing => {}
        ResendStep::WaitAgain => s
            .description_resend
            .wait_again(&s.media_description_request, Instant::now()),
        ResendStep::Send => {
            let camera_mid = s
                .local_video
                .camera_mid()
                .unwrap_or_else(|| CAMERA_MID.to_owned());
            let replace_existing = s.share_takeover.should_replace(
                &s.roster,
                &s.own_mri,
                &s.participant.endpoint_id,
                &s.participant.participant_id,
                s.content_share.as_ref(),
            );
            let due = s
                .description_resend
                .take_due(&s.media_description_request, Instant::now());
            for refusal in due {
                if s.share_takeover.is_confirmed(refusal.request_id) {
                    // The roster answered in place of the lost answer.
                    s.media_description_request.settled(refusal.request_id);
                    s.share_takeover.commit_share_request(refusal.request_id);
                    continue;
                }
                match current_description(&s.local_video, &refusal.mid, replace_existing) {
                    Some(description) => {
                        let sending_share =
                            description.mid != camera_mid && s.local_video.share_live();
                        let request_id = send_media_descriptions(
                            &s.remote,
                            &s.media_links,
                            description,
                            refusal.resends + 1,
                            &mut s.media_description_request,
                            timeline,
                        );
                        if sending_share && let Some(request_id) = request_id {
                            s.share_takeover.note_share_request(request_id);
                        }
                        s.share_takeover
                            .drop_pending_share_request(refusal.request_id);
                    }
                    None => timeline.record(
                        "updateMediaDescriptions skipped",
                        format!("mid {} is no longer ours to announce", refusal.mid),
                    ),
                }
            }
        }
    }
}

fn current_description(
    video: &LocalVideo,
    mid: &str,
    replace_existing: bool,
) -> Option<MediaDescription> {
    let camera_mid = video.camera_mid().unwrap_or_else(|| CAMERA_MID.to_owned());
    if mid == camera_mid {
        return Some(MediaDescription::camera_line(camera_mid, video.camera_on()));
    }
    mixer_share_update(video, replace_existing).filter(|description| description.mid == mid)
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
        assert_eq!(resend.take_due(&requests, now), vec![]);
        requests.retarget_completed();
        assert_eq!(resend.step(false), ResendStep::Send);
        assert_eq!(resend.take_due(&requests, now), vec![refused]);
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
        assert_eq!(resend.take_due(&requests, now + RETARGET_WAIT), vec![]);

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
            resend.take_due(&requests, now + RETARGET_WAIT),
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
    fn a_lost_camera_answer_does_not_use_up_the_waits_of_the_share() {
        let now = Instant::now();
        let (mut requests, _received) = DescriptionRequests::new(1);
        let camera = requests.next_for("2");
        let share = requests.next_for("11");
        let mut resend = DescriptionResend::default();
        resend.refused(refusal("11", share, 0, 0), &requests, now);
        let soon = now + AFTER_LOST_ANSWER;
        resend.send_again(refusal("2", camera, 0, 0), &requests, soon, false);
        assert_eq!(resend.deadline(), Some(soon));
        assert_eq!(
            resend.take_due(&requests, soon),
            vec![refusal("2", camera, 0, 0)]
        );
        assert_eq!(resend.deadline(), Some(now + RETARGET_WAIT));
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
            assert_eq!(resend.take_due(&requests, now + RETARGET_WAIT).len(), 1);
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
        let later = now + RETARGET_WAIT;
        let (mut requests, _received) = DescriptionRequests::new(1);
        let request_id = requests.next_for("2");
        let mut resend = DescriptionResend::default();
        resend.refused(refusal("2", request_id, 0, 0), &requests, now);
        assert_eq!(resend.step(true), ResendStep::WaitAgain);
        resend.wait_again(&requests, later);
        assert_eq!(resend.deadline(), Some(later + NEGOTIATION_WAIT));
        assert_eq!(
            resend.take_due(&requests, later + NEGOTIATION_WAIT),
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
            current_description(&video, CAMERA_MID, false),
            Some(MediaDescription::camera_line(CAMERA_MID, false))
        );
        assert_eq!(current_description(&video, SHARE_MID, false), None);
        assert_eq!(current_description(&video, SHARE_MID, true), None);
        assert_eq!(current_description(&video, "7", false), None);
    }

    #[test]
    fn request_ids_keep_counting_from_the_first_one() {
        let (mut requests, _received) = DescriptionRequests::new(1);
        assert_eq!(requests.next_for("2"), 2);
        assert_eq!(requests.next_id(), 3);
        assert_eq!(requests.next_for("11"), 4);
    }

    struct GatedDescriptionTransport {
        gate_url: String,
        gate: Arc<tokio::sync::Notify>,
        gate_hit: Arc<tokio::sync::Notify>,
        posted: Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl session::Transport for GatedDescriptionTransport {
        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(
            &self,
            _: session::App,
            _: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            let gate_url = self.gate_url.clone();
            let gate = self.gate.clone();
            let gate_hit = self.gate_hit.clone();
            let posted = self.posted.clone();
            Box::pin(async move {
                let session::TabChannel {
                    control,
                    mut commands,
                    ..
                } = session::TabChannel::new(false);
                tokio::spawn(async move {
                    while let Some(command) = commands.recv().await {
                        let script = command.params["expression"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        posted.lock().unwrap().push(script.clone());
                        if script.contains(&gate_url) {
                            let gate = gate.clone();
                            let gate_hit = gate_hit.clone();
                            tokio::spawn(async move {
                                gate_hit.notify_one();
                                gate.notified().await;
                                command.respond(Ok(serde_json::json!(
                                    {"result":{"value":{"results":[{"status":200,"body":{}}]}}}
                                )));
                            });
                        } else {
                            command.respond(Ok(serde_json::json!(
                                {"result":{"value":{"results":[{"status":200,"body":{}}]}}}
                            )));
                        }
                    }
                });
                Ok(Some((control, None)))
            })
        }

        fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            unreachable!()
        }

        fn diagnose(
            &self,
            _: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            unreachable!()
        }
    }

    async fn test_signaling(
        gate_url: &str,
    ) -> (
        Arc<Signaling>,
        Arc<tokio::sync::Notify>,
        Arc<tokio::sync::Notify>,
        Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        let gate = Arc::new(tokio::sync::Notify::new());
        let gate_hit = Arc::new(tokio::sync::Notify::new());
        let posted = Arc::new(std::sync::Mutex::new(Vec::new()));
        let transport = Arc::new(GatedDescriptionTransport {
            gate_url: gate_url.to_owned(),
            gate: gate.clone(),
            gate_hit: gate_hit.clone(),
            posted: posted.clone(),
        });
        let session = Session::with_transport(
            transport,
            session::SessionConfig {
                native_http: false,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let signaling = Arc::new(Signaling::new(
            session.clone(),
            session,
            TenantRouting::default(),
            Timeline::new(false),
        ));
        (signaling, gate, gate_hit, posted)
    }

    #[tokio::test]
    async fn stalled_old_leg_post_does_not_block_replacement_leg_description() {
        const OLD_LEG: &str = "https://teams.microsoft.com/leg1/update";
        const NEW_LEG: &str = "https://teams.microsoft.com/leg2/update";
        let (signaling, _never_released, gate_hit, _posted) = test_signaling(OLD_LEG).await;
        let (mut requests, mut outcomes) = DescriptionRequests::new(1);

        let old_id = requests.enqueue(
            signaling.clone(),
            OLD_LEG.into(),
            MediaDescription::camera(true),
            0,
            Timeline::new(false),
        );
        assert_eq!(old_id, 2);
        timeout(Duration::from_secs(5), gate_hit.notified())
            .await
            .expect("old-leg POST started");

        // Switching to a replacement leg URL retires the stalled old-leg worker
        // and dispatches immediately on the new leg.
        let new_id = requests.enqueue(
            signaling,
            NEW_LEG.into(),
            MediaDescription::share(true).with_replacement(),
            0,
            Timeline::new(false),
        );
        assert_eq!(new_id, 3);
        assert!(!requests.is_current_leg(0));
        assert!(requests.is_current_leg(1));

        let outcome = timeout(Duration::from_secs(5), outcomes.recv())
            .await
            .expect("new-leg POST must not wait on stalled old leg")
            .unwrap();
        assert_eq!(
            outcome,
            DescriptionOutcome::Accepted {
                leg_generation: 1,
                request_id: 3,
            }
        );
    }

    #[tokio::test]
    async fn superseded_queued_sendonly_replacement_is_skipped_before_dispatch() {
        const LEG_URL: &str = "https://teams.microsoft.com/leg1/update";
        let (signaling, gate, gate_hit, posted) = test_signaling(r#"\"mid\":\"1\""#).await;
        let (mut requests, mut outcomes) = DescriptionRequests::new(1);

        // Camera description blocks the worker on this leg.
        let cam_id = requests.enqueue(
            signaling.clone(),
            LEG_URL.into(),
            MediaDescription::camera(true),
            0,
            Timeline::new(false),
        );
        timeout(Duration::from_secs(5), gate_hit.notified())
            .await
            .expect("camera POST in flight");

        // Queue a share takeover (`sendonly` + `replacementContext`), then stop sharing (`recvonly`)
        // before the camera POST finishes.
        let share_start_id = requests.enqueue(
            signaling.clone(),
            LEG_URL.into(),
            MediaDescription::share(true).with_replacement(),
            0,
            Timeline::new(false),
        );
        let share_stop_id = requests.enqueue(
            signaling,
            LEG_URL.into(),
            MediaDescription::share(false),
            0,
            Timeline::new(false),
        );
        gate.notify_one();

        let mut received = Vec::new();
        for _ in 0..3 {
            received.push(
                timeout(Duration::from_secs(5), outcomes.recv())
                    .await
                    .expect("description outcome")
                    .unwrap(),
            );
        }
        assert_eq!(
            received,
            vec![
                DescriptionOutcome::Accepted {
                    leg_generation: 0,
                    request_id: cam_id,
                },
                DescriptionOutcome::Superseded {
                    leg_generation: 0,
                    request_id: share_start_id,
                },
                DescriptionOutcome::Accepted {
                    leg_generation: 0,
                    request_id: share_stop_id,
                },
            ]
        );
        let posted = posted.lock().unwrap();
        assert_eq!(posted.len(), 2, "obsolete sendonly must never be posted");
        assert!(
            !posted
                .iter()
                .any(|script| script.contains("replacementContext")),
            "obsolete replacementContext must never reach the wire"
        );
        assert!(posted[1].contains("recvonly"));
    }
}
