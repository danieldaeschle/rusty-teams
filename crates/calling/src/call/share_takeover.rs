use std::collections::BTreeSet;

use serde_json::Value;

use crate::roster::{ActivePresenter, OwnShareState, Roster};
use crate::trouter_events::find_key;
use crate::whiteboard::ContentShare;

/// Why a live mixer screen share had to stop because another presentation took over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShareStolenReason {
    RemotePresenter,
    OwnStreamDowngraded(u32),
    RemoteContentShare,
}

impl ShareStolenReason {
    pub(super) fn summary(self) -> String {
        match self {
            ShareStolenReason::RemotePresenter => {
                "stopped: another participant started sharing".into()
            }
            ShareStolenReason::OwnStreamDowngraded(request_id) => {
                format!("stopped: mixer ended our share (request {request_id})")
            }
            ShareStolenReason::RemoteContentShare => {
                "stopped: another participant started sharing content".into()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TrackedContentShare {
    session_id: String,
    presenter: Option<String>,
}

impl TrackedContentShare {
    fn is_remote(&self, own_mri: &str) -> bool {
        self.presenter
            .as_deref()
            .is_some_and(|presenter| presenter != own_mri)
    }
}

/// Whether `presenter` is listed, whatever source ID the stream has by now.
fn lists_endpoint(presenters: &BTreeSet<ActivePresenter>, presenter: &ActivePresenter) -> bool {
    presenters
        .iter()
        .any(|other| other.mri == presenter.mri && other.endpoint_id == presenter.endpoint_id)
}

/// Tracks meeting presentation ownership so we send `replacementContext` when
/// taking over an active share and stop cleanly when someone else takes over
/// from us (`sharingStolen`), without falsely stopping our own takeover while
/// the previous presenter(s) are still leaving the roster.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct ShareTakeover {
    remote_presenters: BTreeSet<ActivePresenter>,
    replacing_presenters: BTreeSet<ActivePresenter>,
    active_request_id: Option<u32>,
    /// Saved previous `active_request_id` while a newer share
    /// `UpdateMediaDescriptions` request is in flight, rolled back if the mixer
    /// rejects it (matching TsCalling's `lastSharingMdRequestId` rollback).
    rollback_request_id: Option<Option<u32>>,
    /// In-flight live share-start request IDs so camera or share-stop outcomes
    /// from `DescriptionWorker` never pollute share rollback state.
    pending_share_requests: BTreeSet<u32>,
    /// Share request IDs echoed as sending in the roster during the current
    /// live share, preserved across superseded commits and rollbacks.
    confirmed_requests: BTreeSet<u32>,
    /// Requests whose answer got lost, also while a newer one repeats or replaces them. The mixer may have taken them,
    /// so the roster can still show one as sending.
    unanswered_requests: BTreeSet<u32>,
    active_content_session: Option<TrackedContentShare>,
    replacing_content_session: Option<String>,
    replacing_active_share: bool,
    /// Roster or content updates arrived while a hold was pending or active on
    /// a live share; re-check once hold resolves so no takeover is swallowed.
    pending_hold_recheck: bool,
    deferred_content_share: Option<ContentShare>,
}

impl ShareTakeover {
    pub(super) fn new(initial_presenters: BTreeSet<ActivePresenter>) -> Self {
        ShareTakeover {
            remote_presenters: initial_presenters,
            ..ShareTakeover::default()
        }
    }

    pub(super) fn on_local_share_started(
        &mut self,
        current_presenters: BTreeSet<ActivePresenter>,
        content_share: Option<&ContentShare>,
        own_mri: &str,
    ) {
        let remote_content = content_share
            .filter(|share| {
                share
                    .presenter
                    .as_deref()
                    .is_some_and(|presenter| presenter != own_mri)
            })
            .map(|share| TrackedContentShare {
                session_id: share.session_id.clone(),
                presenter: share.presenter.clone(),
            })
            .or_else(|| {
                self.active_content_session
                    .as_ref()
                    .filter(|tracked| tracked.is_remote(own_mri))
                    .cloned()
            });
        self.remote_presenters = current_presenters.clone();
        self.replacing_presenters = current_presenters;
        self.replacing_content_session = remote_content
            .as_ref()
            .filter(|tracked| !tracked.session_id.is_empty())
            .map(|tracked| tracked.session_id.clone());
        let has_remote_content = remote_content.is_some();
        if let Some(tracked) = remote_content {
            self.active_content_session = Some(tracked);
        }
        if !has_remote_content {
            // Content that runs without a known presenter. The name can come later.
            self.replacing_content_session = self
                .active_content_session
                .as_ref()
                .filter(|tracked| tracked.presenter.is_none() && !tracked.session_id.is_empty())
                .map(|tracked| tracked.session_id.clone());
        }
        self.replacing_active_share = !self.replacing_presenters.is_empty() || has_remote_content;
        self.active_request_id = None;
        self.rollback_request_id = None;
        self.pending_share_requests.clear();
        self.confirmed_requests.clear();
        self.unanswered_requests.clear();
        self.pending_hold_recheck = false;
        self.deferred_content_share = None;
    }

    pub(super) fn on_local_share_stopped(&mut self) {
        self.replacing_presenters.clear();
        self.replacing_content_session = None;
        self.replacing_active_share = false;
        self.active_request_id = None;
        self.rollback_request_id = None;
        self.pending_share_requests.clear();
        self.confirmed_requests.clear();
        self.unanswered_requests.clear();
        self.pending_hold_recheck = false;
        self.deferred_content_share = None;
    }

    /// A promoted peer or new `updateMediaDescriptions` URL starts a new mixer
    /// share announcement while preserving any pending takeover context.
    pub(super) fn on_new_media_leg(&mut self) {
        self.active_request_id = None;
        self.rollback_request_id = None;
        self.pending_share_requests.clear();
        self.confirmed_requests.clear();
        self.unanswered_requests.clear();
    }

    pub(super) fn note_share_request(&mut self, request_id: u32) {
        if self.rollback_request_id.is_none() {
            self.rollback_request_id = Some(self.active_request_id);
        }
        self.active_request_id = Some(request_id);
        self.pending_share_requests.insert(request_id);
    }

    pub(super) fn commit_share_request(&mut self, request_id: u32) {
        if !self.pending_share_requests.remove(&request_id) {
            return;
        }
        if self.active_request_id == Some(request_id) {
            self.rollback_request_id = None;
            self.unanswered_requests.clear();
        } else if let Some(previous) = &mut self.rollback_request_id
            && previous.is_none_or(|prev| request_id > prev)
        {
            *previous = Some(request_id);
        }
    }

    /// Whether the mixer has accepted no other request of this share, so without `request_id`
    /// nobody sees it.
    pub(super) fn depends_on(&self, request_id: u32) -> bool {
        self.active_request_id == Some(request_id)
            && self.pending_share_requests.contains(&request_id)
            && self.rollback_request_id == Some(None)
    }

    /// The roster shows this request as sending, whatever happened to its answer.
    pub(super) fn is_confirmed(&self, request_id: u32) -> bool {
        self.confirmed_requests.contains(&request_id)
    }

    /// Rolls back `request_id` when the mixer refuses or fails it. Returns
    /// `true` when an earlier share request ID was restored and should be
    /// rechecked against the current roster.
    pub(super) fn rollback_share_request(&mut self, request_id: u32) -> bool {
        if !self.pending_share_requests.remove(&request_id) {
            return false;
        }
        if self.active_request_id == Some(request_id)
            && let Some(previous) = self.rollback_request_id.take()
        {
            self.active_request_id = previous;
            return previous.is_some();
        }
        false
    }

    /// Clears a queued share request skipped before dispatch because a newer
    /// description for the same mid superseded or cancelled it.
    pub(super) fn drop_pending_share_request(&mut self, request_id: u32) -> bool {
        if self.active_request_id == Some(request_id) {
            return self.rollback_share_request(request_id);
        }
        self.pending_share_requests.remove(&request_id);
        false
    }

    /// The answer to `request_id` got lost. The roster can still confirm it.
    pub(super) fn note_lost_answer(&mut self, request_id: u32) {
        if self.pending_share_requests.contains(&request_id) {
            self.unanswered_requests.insert(request_id);
        }
    }

    /// Whether the mixer may have the share from a request whose answer got lost.
    pub(super) fn may_be_taken(&self) -> bool {
        !self.unanswered_requests.is_empty()
    }

    /// The roster shows an unanswered request as sending, so the mixer has the share. Newer
    /// requests that fail fall back to it, and it replaces an older one.
    fn adopt_unanswered_request(&mut self, request_id: u32) {
        match &mut self.rollback_request_id {
            Some(previous) if previous.is_none_or(|previous| request_id > previous) => {
                *previous = Some(request_id);
            }
            None if self
                .active_request_id
                .is_none_or(|active| request_id > active) =>
            {
                self.active_request_id = Some(request_id);
            }
            _ => {}
        }
    }

    /// Whether anything of a local share is still remembered.
    #[cfg(test)]
    pub(super) fn tracks_local_share(&self) -> bool {
        self.active_request_id.is_some()
            || self.replacing_active_share
            || !self.pending_share_requests.is_empty()
            || self.pending_hold_recheck
    }

    #[cfg(test)]
    pub(super) fn awaits_answer(&self) -> bool {
        !self.pending_share_requests.is_empty()
    }

    pub(super) fn needs_hold_recheck(&self) -> bool {
        self.pending_hold_recheck
    }

    pub(super) fn take_deferred_content_share(&mut self) -> Option<ContentShare> {
        self.deferred_content_share.take()
    }

    pub(super) fn should_replace(
        &self,
        roster: &Roster,
        own_mri: &str,
        own_endpoint_id: &str,
        own_participant_id: &str,
        content_share: Option<&ContentShare>,
    ) -> bool {
        let remote_screen = !roster
            .other_screen_sharers(own_mri, own_endpoint_id, own_participant_id)
            .is_empty();
        let remote_content = content_share.is_some_and(|share| {
            share
                .presenter
                .as_deref()
                .is_some_and(|presenter| presenter != own_mri)
        }) || self
            .active_content_session
            .as_ref()
            .is_some_and(|tracked| tracked.is_remote(own_mri));
        remote_screen || remote_content || self.replacing_active_share
    }

    fn presenter_appeared(&self, current: &BTreeSet<ActivePresenter>) -> bool {
        current.iter().any(|presenter| {
            !self.remote_presenters.contains(presenter)
                && !lists_endpoint(&self.replacing_presenters, presenter)
        })
    }

    pub(super) fn on_roster_update(
        &mut self,
        roster: &Roster,
        own_mri: &str,
        own_endpoint_id: &str,
        own_participant_id: &str,
        share_live: bool,
        held: bool,
    ) -> Option<ShareStolenReason> {
        if share_live && held {
            self.pending_hold_recheck = true;
            return None;
        }
        self.pending_hold_recheck = false;

        let current_presenters =
            roster.other_screen_sharers(own_mri, own_endpoint_id, own_participant_id);
        let newly_appeared = self.presenter_appeared(&current_presenters);
        self.remote_presenters = current_presenters.clone();
        self.replacing_presenters
            .retain(|presenter| lists_endpoint(&current_presenters, presenter));
        if self.replacing_presenters.is_empty() && self.replacing_content_session.is_none() {
            self.replacing_active_share = false;
        }

        if !share_live {
            return None;
        }

        for id in roster.own_sending_share_request_ids(own_mri, own_endpoint_id, own_participant_id)
        {
            if self.unanswered_requests.remove(&id) {
                self.adopt_unanswered_request(id);
            }
            if self.active_request_id == Some(id)
                || self.pending_share_requests.contains(&id)
                || self.rollback_request_id == Some(Some(id))
            {
                self.confirmed_requests.insert(id);
            }
        }

        if let Some(request_id) = self.active_request_id {
            let confirmed = self.confirmed_requests.contains(&request_id);
            match roster.own_share_state(
                own_mri,
                own_endpoint_id,
                own_participant_id,
                request_id,
                confirmed,
            ) {
                OwnShareState::Sending => {
                    self.confirmed_requests.insert(request_id);
                }
                OwnShareState::Downgraded => {
                    self.on_local_share_stopped();
                    return Some(ShareStolenReason::OwnStreamDowngraded(request_id));
                }
                OwnShareState::Absent => {}
            }
        }

        if newly_appeared {
            self.on_local_share_stopped();
            return Some(ShareStolenReason::RemotePresenter);
        }
        None
    }

    pub(super) fn on_content_share_update(
        &mut self,
        parsed: Option<&ContentShare>,
        own_mri: &str,
        share_live: bool,
        held: bool,
    ) -> bool {
        let Some(share) = parsed else {
            return false;
        };
        if share_live && held {
            self.pending_hold_recheck = true;
            let same_deferred = !share.session_id.is_empty()
                && self
                    .deferred_content_share
                    .as_ref()
                    .is_some_and(|prev| prev.session_id == share.session_id);
            if same_deferred {
                if let Some(prev) = self.deferred_content_share.as_mut() {
                    if share.presenter.is_some() {
                        prev.presenter = share.presenter.clone();
                    }
                    if !share.subject.is_empty() {
                        prev.subject = share.subject.clone();
                    }
                    if share.url.is_some() {
                        prev.url = share.url.clone();
                    }
                    prev.whiteboard |= share.whiteboard;
                }
            } else {
                self.deferred_content_share = Some(share.clone());
            }
            return false;
        }
        let remote_presenter = share
            .presenter
            .as_deref()
            .is_some_and(|presenter| presenter != own_mri);
        let same_session = !share.session_id.is_empty()
            && self
                .active_content_session
                .as_ref()
                .is_some_and(|tracked| tracked.session_id == share.session_id);
        if same_session {
            let tracked = self
                .active_content_session
                .as_mut()
                .expect("checked same_session above");
            if share.presenter.is_none() || share.presenter == tracked.presenter {
                return false;
            }
            let named_late = tracked.presenter.is_none();
            tracked.presenter = share.presenter.clone();
            if named_late
                && self.replacing_content_session.as_deref() == Some(share.session_id.as_str())
            {
                return false;
            }
            if self.replacing_content_session.as_deref() == Some(share.session_id.as_str()) {
                self.replacing_content_session = None;
                self.replacing_active_share = !self.replacing_presenters.is_empty();
            }
            if !share_live || !remote_presenter {
                return false;
            }
            self.on_local_share_stopped();
            return true;
        }
        let is_replacing = !share.session_id.is_empty()
            && self.replacing_content_session.as_deref() == Some(share.session_id.as_str());
        self.active_content_session = Some(TrackedContentShare {
            session_id: share.session_id.clone(),
            presenter: share.presenter.clone(),
        });
        if is_replacing {
            return false;
        }
        self.replacing_content_session = None;
        self.replacing_active_share = !self.replacing_presenters.is_empty();
        if !share_live || !remote_presenter {
            return false;
        }
        self.on_local_share_stopped();
        true
    }

    pub(super) fn on_content_share_ended(&mut self, body: &Value) {
        let ended_session = find_key(body, "sessionId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty());
        if let Some(deferred) = self.deferred_content_share.as_ref()
            && ended_session
                .is_none_or(|id| deferred.session_id.is_empty() || deferred.session_id == id)
        {
            self.deferred_content_share = None;
        }
        let Some(active) = self
            .active_content_session
            .as_ref()
            .map(|tracked| tracked.session_id.as_str())
        else {
            return;
        };
        let matches_active = ended_session.is_none_or(|id| active.is_empty() || active == id);
        if matches_active {
            self.active_content_session = None;
            self.replacing_content_session = None;
            self.replacing_active_share = !self.replacing_presenters.is_empty();
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ME: &str = "8:orgid:me";
    const EP: &str = "ep-me";
    const LEG: &str = "leg-me";

    #[test]
    fn a_replaced_presenter_with_a_new_source_is_still_the_old_one() {
        let presenter = |source_id| {
            BTreeSet::from([ActivePresenter {
                mri: "8:orgid:ana".into(),
                endpoint_id: "ep-ana".into(),
                source_id,
            }])
        };
        let mut takeover = ShareTakeover::new(presenter(None));
        takeover.on_local_share_started(presenter(None), None, ME);
        assert!(!takeover.presenter_appeared(&presenter(Some(7))));
        takeover.on_local_share_stopped();
        assert!(takeover.presenter_appeared(&presenter(Some(7))));
    }

    #[test]
    fn a_name_that_comes_late_does_not_make_old_content_new() {
        let content = |presenter: Option<&str>| ContentShare {
            session_id: "s".into(),
            presenter: presenter.map(str::to_owned),
            subject: "Whiteboard".into(),
            url: None,
            whiteboard: true,
            app_id: None,
            pass_through: None,
        };
        let mut takeover = ShareTakeover::default();
        takeover.on_content_share_update(Some(&content(None)), ME, false, false);
        takeover.on_local_share_started(BTreeSet::new(), Some(&content(None)), ME);
        assert!(!takeover.on_content_share_update(
            Some(&content(Some("8:orgid:ana"))),
            ME,
            true,
            false
        ));
        assert!(
            takeover.on_content_share_update(Some(&content(Some("8:orgid:bo"))), ME, true, false),
            "another presenter takes over"
        );
    }

    fn roster_with(version: u64, participants: Value) -> Roster {
        let mut roster = Roster::for_self(ME);
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": version,
            "participants": participants,
        }));
        roster
    }

    fn member_stream(
        version: u64,
        endpoint: &str,
        participant_id: &str,
        direction: &str,
        source_id: u32,
        md_request_id: Option<u32>,
    ) -> Value {
        let mut stream = json!({
            "type": "applicationsharing-video",
            "direction": direction,
            "sourceId": source_id,
        });
        if let Some(request_id) = md_request_id {
            stream["mdRequestId"] = json!(request_id);
        }
        json!({
            "version": version,
            "state": "active",
            "endpoints": {
                (endpoint): {
                    "participantId": participant_id,
                    "call": {"mediaStreams": [stream]},
                }
            }
        })
    }

    #[test]
    fn remote_presenter_appearing_while_sharing_steals_local_share() {
        let mut takeover = ShareTakeover::default();
        takeover.on_local_share_started(BTreeSet::new(), None, ME);
        takeover.note_share_request(2);
        assert!(!takeover.should_replace(&Roster::for_self(ME), ME, EP, LEG, None));

        let roster = roster_with(
            1,
            json!({
                (ME): member_stream(1, EP, LEG, "sendonly", 101, Some(2)),
                "8:orgid:bo": member_stream(1, "ep-bo", "leg-bo", "sendonly", 202, Some(1)),
            }),
        );
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            Some(ShareStolenReason::RemotePresenter)
        );
    }

    #[test]
    fn taking_over_from_existing_presenter_ignores_that_presenter_until_they_clear() {
        let mut roster = roster_with(
            1,
            json!({
                (ME): member_stream(1, EP, LEG, "recvonly", 101, Some(1)),
                "8:orgid:ana": member_stream(1, "ep-ana", "leg-ana", "sendonly", 301, Some(1)),
            }),
        );
        let mut takeover = ShareTakeover::new(roster.other_screen_sharers(ME, EP, LEG));
        takeover.on_local_share_started(roster.other_screen_sharers(ME, EP, LEG), None, ME);
        assert!(takeover.should_replace(&roster, ME, EP, LEG, None));
        takeover.note_share_request(2);

        // Unrelated delta while Ana is still in the roster and our stream still shows old request 1.
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            None
        );
        assert!(takeover.should_replace(&roster, ME, EP, LEG, None));

        // Mixer completes our takeover: Ana drops to recvonly and our request 2 echoes sendonly.
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 2,
            "participants": {
                (ME): member_stream(2, EP, LEG, "sendonly", 101, Some(2)),
                "8:orgid:ana": member_stream(2, "ep-ana", "leg-ana", "recvonly", 301, Some(1)),
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            None
        );
        assert!(!takeover.should_replace(&roster, ME, EP, LEG, None));

        // Later Ana takes over back, even reusing the same source id: must steal our share.
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 3,
            "participants": {
                (ME): member_stream(3, EP, LEG, "sendonly", 101, Some(2)),
                "8:orgid:ana": member_stream(3, "ep-ana", "leg-ana", "sendonly", 301, Some(2)),
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            Some(ShareStolenReason::RemotePresenter)
        );
    }

    #[test]
    fn overlapping_outgoing_presenters_do_not_falsely_steal_our_takeover() {
        let mut roster = roster_with(
            1,
            json!({
                (ME): member_stream(1, EP, LEG, "recvonly", 101, Some(1)),
                "8:orgid:ana": member_stream(1, "ep-ana", "leg-ana", "sendonly", 301, Some(1)),
                "8:orgid:bo": member_stream(1, "ep-bo", "leg-bo", "sendonly", 401, Some(1)),
            }),
        );
        let mut takeover = ShareTakeover::new(roster.other_screen_sharers(ME, EP, LEG));
        takeover.on_local_share_started(roster.other_screen_sharers(ME, EP, LEG), None, ME);
        takeover.note_share_request(2);

        // Ana clears before Bo: Bo was already being replaced and must not steal our takeover.
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 2,
            "participants": {
                "8:orgid:ana": member_stream(2, "ep-ana", "leg-ana", "recvonly", 301, Some(1)),
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            None
        );

        // Once Bo clears too, replacement finishes cleanly.
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 3,
            "participants": {
                (ME): member_stream(3, EP, LEG, "sendonly", 101, Some(2)),
                "8:orgid:bo": member_stream(3, "ep-bo", "leg-bo", "recvonly", 401, Some(1)),
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            None
        );
        assert!(!takeover.should_replace(&roster, ME, EP, LEG, None));
    }

    #[test]
    fn companion_device_under_own_mri_triggers_replacement_and_remote_takeover() {
        let mut roster = roster_with(
            1,
            json!({
                (ME): {
                    "version": 1,
                    "state": "active",
                    "endpoints": {
                        (EP): {
                            "participantId": LEG,
                            "call": {"mediaStreams": [{
                                "type": "applicationsharing-video", "direction": "recvonly", "sourceId": 101, "mdRequestId": 1
                            }]}
                        },
                        "ep-phone": {
                            "participantId": "leg-phone",
                            "call": {"mediaStreams": [{
                                "type": "applicationsharing-video", "direction": "sendonly", "sourceId": 109, "mdRequestId": 1
                            }]}
                        }
                    }
                }
            }),
        );
        let mut takeover = ShareTakeover::new(roster.other_screen_sharers(ME, EP, LEG));
        assert!(takeover.should_replace(&roster, ME, EP, LEG, None));
        takeover.on_local_share_started(roster.other_screen_sharers(ME, EP, LEG), None, ME);
        takeover.note_share_request(2);

        // Companion device clears and our PC takes over.
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 2,
            "participants": {
                (ME): {
                    "version": 2,
                    "state": "active",
                    "endpoints": {
                        (EP): {
                            "participantId": LEG,
                            "call": {"mediaStreams": [{
                                "type": "applicationsharing-video", "direction": "sendonly", "sourceId": 101, "mdRequestId": 2
                            }]}
                        },
                        "ep-phone": {
                            "participantId": "leg-phone",
                            "call": {"mediaStreams": [{
                                "type": "applicationsharing-video", "direction": "recvonly", "sourceId": 109, "mdRequestId": 1
                            }]}
                        }
                    }
                }
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            None
        );

        // Companion device takes over back: detected as RemotePresenter even before our own endpoint updates.
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 3,
            "participants": {
                (ME): {
                    "version": 3,
                    "state": "active",
                    "endpoints": {
                        (EP): {
                            "participantId": LEG,
                            "call": {"mediaStreams": [{
                                "type": "applicationsharing-video", "direction": "sendonly", "sourceId": 101, "mdRequestId": 2
                            }]}
                        },
                        "ep-phone": {
                            "participantId": "leg-phone",
                            "call": {"mediaStreams": [{
                                "type": "applicationsharing-video", "direction": "sendonly", "sourceId": 110, "mdRequestId": 2
                            }]}
                        }
                    }
                }
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            Some(ShareStolenReason::RemotePresenter)
        );
    }

    #[test]
    fn third_participant_taking_over_during_pending_takeover_steals_share() {
        let mut roster = roster_with(
            1,
            json!({
                (ME): member_stream(1, EP, LEG, "recvonly", 101, Some(1)),
                "8:orgid:ana": member_stream(1, "ep-ana", "leg-ana", "sendonly", 301, Some(1)),
            }),
        );
        let mut takeover = ShareTakeover::new(roster.other_screen_sharers(ME, EP, LEG));
        takeover.on_local_share_started(roster.other_screen_sharers(ME, EP, LEG), None, ME);
        takeover.note_share_request(2);

        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 2,
            "participants": {
                "8:orgid:ana": member_stream(2, "ep-ana", "leg-ana", "recvonly", 301, Some(1)),
                "8:orgid:cy": member_stream(2, "ep-cy", "leg-cy", "sendonly", 501, Some(1)),
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            Some(ShareStolenReason::RemotePresenter)
        );
    }

    #[test]
    fn own_stream_downgrade_echoing_our_request_id_steals_share_even_without_new_presenter() {
        let mut roster = roster_with(
            1,
            json!({
                (ME): member_stream(1, EP, LEG, "sendonly", 101, Some(3)),
            }),
        );
        let mut takeover = ShareTakeover::default();
        takeover.on_local_share_started(BTreeSet::new(), None, ME);
        takeover.note_share_request(3);

        // Request 3 confirmed as sendonly.
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            None
        );

        // Mixer revokes our share (e.g. takeover or role demotion) while echoing request 3.
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 2,
            "participants": {
                (ME): member_stream(2, EP, LEG, "recvonly", 101, Some(3)),
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            Some(ShareStolenReason::OwnStreamDowngraded(3))
        );
    }

    #[test]
    fn rejected_source_switch_rolls_back_to_previous_accepted_request_id() {
        let mut roster = roster_with(
            1,
            json!({
                (ME): member_stream(1, EP, LEG, "sendonly", 101, Some(2)),
            }),
        );
        let mut takeover = ShareTakeover::default();
        takeover.on_local_share_started(BTreeSet::new(), None, ME);
        takeover.note_share_request(2);
        takeover.commit_share_request(2);
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            None
        );

        // User switches screen (request 3), an unrelated camera/stop request 4 completes,
        // and request 3 fails with 491/500: rollback must still restore request 2 (never 4).
        takeover.note_share_request(3);
        takeover.commit_share_request(4);
        assert!(takeover.rollback_share_request(3));

        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 2,
            "participants": {
                (ME): member_stream(2, EP, LEG, "recvonly", 101, Some(2)),
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            Some(ShareStolenReason::OwnStreamDowngraded(2))
        );
    }

    #[test]
    fn commit_of_earlier_confirmed_request_preserves_confirmation_across_rollback() {
        let mut roster = roster_with(
            1,
            json!({
                (ME): member_stream(1, EP, LEG, "sendonly", 101, Some(2)),
            }),
        );
        let mut takeover = ShareTakeover::default();
        takeover.on_local_share_started(BTreeSet::new(), None, ME);
        takeover.note_share_request(2);
        // Roster confirms request 2 before its HTTP response settles.
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            None
        );

        // User switches screen (request 3) before request 2's HTTP 200 completes;
        // then request 2 commits asynchronously and request 3 fails/rolls back.
        takeover.note_share_request(3);
        takeover.commit_share_request(2);
        assert!(takeover.rollback_share_request(3));

        // Subsequent ID-less recvonly downgrade still fires because request 2's
        // confirmation was preserved across commit + rollback.
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 2,
            "participants": {
                (ME): member_stream(2, EP, LEG, "recvonly", 101, None),
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            Some(ShareStolenReason::OwnStreamDowngraded(2))
        );
    }

    #[test]
    fn deferred_content_share_across_hold_preserves_presenter_across_same_session_deltas() {
        let mut takeover = ShareTakeover::default();
        takeover.on_local_share_started(BTreeSet::new(), None, ME);

        let started = ContentShare {
            session_id: "wb-1".into(),
            presenter: Some("8:orgid:ana".into()),
            subject: "Whiteboard".into(),
            url: None,
            whiteboard: true,
            app_id: None,
            pass_through: None,
        };
        let url_delta = ContentShare {
            session_id: "wb-1".into(),
            presenter: None,
            subject: String::new(),
            url: Some("https://app.whiteboard.microsoft.com/me/whiteboards/1".into()),
            whiteboard: true,
            app_id: None,
            pass_through: None,
        };
        assert!(!takeover.on_content_share_update(Some(&started), ME, true, true));
        assert!(!takeover.on_content_share_update(Some(&url_delta), ME, true, true));
        assert!(takeover.needs_hold_recheck());

        let deferred = takeover
            .take_deferred_content_share()
            .expect("deferred content share kept");
        assert_eq!(deferred.presenter.as_deref(), Some("8:orgid:ana"));
        assert!(takeover.on_content_share_update(Some(&deferred), ME, true, false));
    }

    #[test]
    fn confirmed_share_downgraded_without_md_request_id_still_steals_share() {
        let mut roster = roster_with(
            1,
            json!({
                (ME): member_stream(1, EP, LEG, "sendonly", 101, Some(4)),
            }),
        );
        let mut takeover = ShareTakeover::default();
        takeover.on_local_share_started(BTreeSet::new(), None, ME);
        takeover.note_share_request(4);
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            None
        );

        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 2,
            "participants": {
                (ME): member_stream(2, EP, LEG, "recvonly", 101, None),
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            Some(ShareStolenReason::OwnStreamDowngraded(4))
        );
    }

    #[test]
    fn rejected_takeover_echoed_as_recvonly_for_our_request_id_stops_share() {
        let mut roster = roster_with(
            1,
            json!({
                (ME): member_stream(1, EP, LEG, "recvonly", 101, Some(1)),
                "8:orgid:ana": member_stream(1, "ep-ana", "leg-ana", "sendonly", 301, Some(1)),
            }),
        );
        let mut takeover = ShareTakeover::new(roster.other_screen_sharers(ME, EP, LEG));
        takeover.on_local_share_started(roster.other_screen_sharers(ME, EP, LEG), None, ME);
        takeover.note_share_request(2);

        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 2,
            "participants": {
                (ME): member_stream(2, EP, LEG, "recvonly", 101, Some(2)),
            }
        }));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            Some(ShareStolenReason::OwnStreamDowngraded(2))
        );
    }

    #[test]
    fn takeover_during_pending_hold_is_rechecked_once_hold_clears() {
        let roster = roster_with(
            1,
            json!({
                (ME): member_stream(1, EP, LEG, "sendonly", 101, Some(2)),
                "8:orgid:bo": member_stream(1, "ep-bo", "leg-bo", "sendonly", 202, Some(1)),
            }),
        );
        let mut takeover = ShareTakeover::default();
        takeover.on_local_share_started(BTreeSet::new(), None, ME);
        takeover.note_share_request(2);

        // Suppressed while hold is pending, without swallowing Bo into remote_presenters.
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, true),
            None
        );
        assert!(takeover.needs_hold_recheck());

        // Once the hold offer is rejected or resumed, recheck detects Bo's takeover.
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            Some(ShareStolenReason::RemotePresenter)
        );
        assert!(!takeover.needs_hold_recheck());

        // Inactive share never fires.
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, false, false),
            None
        );
    }

    #[test]
    fn remote_content_share_handles_presenter_handoffs_and_empty_session_ids() {
        let mut takeover = ShareTakeover::default();
        let existing = ContentShare {
            session_id: "s-1".into(),
            presenter: Some("8:orgid:ana".into()),
            subject: "Deck".into(),
            url: Some("https://contoso.sharepoint.com/deck".into()),
            whiteboard: false,
            app_id: None,
            pass_through: None,
        };

        // Pre-existing content share being replaced by our screen share does not steal on delta.
        assert!(!takeover.on_content_share_update(Some(&existing), ME, false, false));
        takeover.on_local_share_started(BTreeSet::new(), Some(&existing), ME);
        assert!(takeover.should_replace(&Roster::for_self(ME), ME, EP, LEG, Some(&existing)));
        assert!(!takeover.on_content_share_update(Some(&existing), ME, true, false));

        // Same-session handoff to a different remote presenter steals our screen share.
        let bo_took_control = ContentShare {
            presenter: Some("8:orgid:bo".into()),
            ..existing.clone()
        };
        assert!(takeover.on_content_share_update(Some(&bo_took_control), ME, true, false));

        // Local user takes control of s-1: no longer counted as remote, and a later remote handoff steals again.
        let self_control = ContentShare {
            presenter: Some(ME.into()),
            ..existing.clone()
        };
        assert!(!takeover.on_content_share_update(Some(&self_control), ME, false, false));
        assert!(!takeover.should_replace(&Roster::for_self(ME), ME, EP, LEG, Some(&self_control)));
        takeover.on_local_share_started(BTreeSet::new(), Some(&self_control), ME);
        assert!(takeover.on_content_share_update(Some(&bo_took_control), ME, true, false));

        // Ending an unrelated session does not clear s-1; ending s-1 does.
        takeover.on_content_share_ended(&json!({"sessionId": "s-other"}));
        assert!(takeover.should_replace(&Roster::for_self(ME), ME, EP, LEG, None));
        takeover.on_content_share_ended(&json!({"sessionId": "s-1"}));
        assert!(!takeover.should_replace(&Roster::for_self(ME), ME, EP, LEG, None));

        // Distinct updates with empty session_id never collide as the same session.
        let empty_own = ContentShare {
            session_id: String::new(),
            presenter: Some(ME.into()),
            subject: "Whiteboard".into(),
            url: None,
            whiteboard: true,
            app_id: None,
            pass_through: None,
        };
        let empty_remote = ContentShare {
            session_id: String::new(),
            presenter: Some("8:orgid:bo".into()),
            subject: "Whiteboard".into(),
            url: None,
            whiteboard: true,
            app_id: None,
            pass_through: None,
        };
        assert!(!takeover.on_content_share_update(Some(&empty_own), ME, true, false));
        assert!(takeover.on_content_share_update(Some(&empty_remote), ME, true, false));
    }

    #[test]
    fn new_media_leg_resets_request_id_without_dropping_takeover_guard() {
        let roster = roster_with(
            1,
            json!({
                (ME): member_stream(1, EP, LEG, "recvonly", 101, Some(2)),
                "8:orgid:ana": member_stream(1, "ep-ana", "leg-ana", "sendonly", 301, Some(1)),
            }),
        );
        let mut takeover = ShareTakeover::new(roster.other_screen_sharers(ME, EP, LEG));
        takeover.on_local_share_started(roster.other_screen_sharers(ME, EP, LEG), None, ME);
        takeover.note_share_request(2);
        takeover.on_new_media_leg();

        assert!(takeover.should_replace(&roster, ME, EP, LEG, None));
        assert_eq!(
            takeover.on_roster_update(&roster, ME, EP, LEG, true, false),
            None
        );
    }
}
