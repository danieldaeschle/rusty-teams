#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaPath {
    Pending,
    Direct,
    Mixer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaAction {
    ApplyAnswer,
    ApplyAnswerThenEscalate,
    Escalate,
    ApplyOnNewPeer,
    ApplyOnSamePeer,
    AnswerOnNewPeer,
    AnswerOnSamePeer,
    RejectGlare,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaNegotiator {
    path: MediaPath,
    own_offer_pending: bool,
    same_peer_offer_pending: bool,
    path_before_server_escalation: Option<MediaPath>,
    path_before_own_answer: Option<MediaPath>,
}

impl Default for MediaNegotiator {
    fn default() -> Self {
        MediaNegotiator {
            path: MediaPath::Pending,
            own_offer_pending: false,
            same_peer_offer_pending: false,
            path_before_server_escalation: None,
            path_before_own_answer: None,
        }
    }
}

impl MediaNegotiator {
    pub fn path(&self) -> MediaPath {
        self.path
    }

    pub fn answered_incoming(&mut self, from_mixer: bool) {
        self.path = if from_mixer {
            MediaPath::Mixer
        } else {
            MediaPath::Direct
        };
    }

    pub fn on_acceptance(&mut self, from_mixer: bool, one_to_one_layout: bool) -> MediaAction {
        match (self.path, from_mixer) {
            (MediaPath::Pending, true) if one_to_one_layout => {
                self.path = MediaPath::Mixer;
                self.own_offer_pending = true;
                MediaAction::ApplyAnswerThenEscalate
            }
            (MediaPath::Pending, _) => {
                self.path = if from_mixer {
                    MediaPath::Mixer
                } else {
                    MediaPath::Direct
                };
                MediaAction::ApplyAnswer
            }
            (MediaPath::Direct, true) if !self.own_offer_pending => {
                self.own_offer_pending = true;
                MediaAction::Escalate
            }
            _ => MediaAction::Ignore,
        }
    }

    pub fn begin_same_peer_offer(&mut self) -> bool {
        if self.own_offer_pending || self.same_peer_offer_pending {
            return false;
        }
        self.same_peer_offer_pending = true;
        true
    }

    pub fn same_peer_offer_failed(&mut self) {
        self.same_peer_offer_pending = false;
    }

    pub fn on_media_answer(&mut self) -> MediaAction {
        if std::mem::take(&mut self.same_peer_offer_pending) {
            return MediaAction::ApplyOnSamePeer;
        }
        if !self.own_offer_pending {
            return MediaAction::Ignore;
        }
        self.own_offer_pending = false;
        self.path_before_own_answer = Some(self.path);
        self.path = MediaPath::Mixer;
        MediaAction::ApplyOnNewPeer
    }

    pub fn on_renegotiation(&mut self, new_offer: bool, escalation: bool) -> MediaAction {
        let new_peer = new_offer || escalation;
        if (self.own_offer_pending && new_peer) || (self.same_peer_offer_pending && !escalation) {
            return MediaAction::RejectGlare;
        }
        self.same_peer_offer_pending = false;
        if escalation {
            self.path_before_server_escalation.get_or_insert(self.path);
            self.path = MediaPath::Mixer;
        }
        if new_offer || escalation {
            MediaAction::AnswerOnNewPeer
        } else {
            MediaAction::AnswerOnSamePeer
        }
    }

    pub fn server_escalation_failed(&mut self) {
        if let Some(path) = self.path_before_server_escalation.take() {
            self.path = path;
        }
    }

    pub fn escalation_done(&mut self) {
        self.path_before_server_escalation = None;
        self.path_before_own_answer = None;
    }

    pub fn escalation_failed(&mut self) {
        self.own_offer_pending = false;
        if let Some(path) = self.path_before_own_answer.take() {
            self.path = path;
        }
    }

    pub fn escalate_after_mixer_answer(&mut self) -> bool {
        if self.path != MediaPath::Direct || self.own_offer_pending {
            return false;
        }
        self.path = MediaPath::Mixer;
        self.own_offer_pending = true;
        true
    }

    pub fn note_mixer_path(&mut self) {
        if self.path == MediaPath::Direct {
            self.path = MediaPath::Mixer;
        }
    }

    pub fn begin_conference_upgrade(&mut self) -> bool {
        if self.path != MediaPath::Mixer || self.own_offer_pending || self.same_peer_offer_pending {
            return false;
        }
        self.own_offer_pending = true;
        true
    }

    pub fn on_rejection(&mut self) -> RejectedOffer {
        if std::mem::take(&mut self.same_peer_offer_pending) {
            return RejectedOffer::SamePeer;
        }
        self.reject_new_peer()
    }

    pub(crate) fn reject_new_peer(&mut self) -> RejectedOffer {
        if std::mem::take(&mut self.own_offer_pending) {
            return RejectedOffer::NewPeer;
        }
        RejectedOffer::None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectedOffer {
    SamePeer,
    NewPeer,
    None,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mixer_answer_on_a_direct_call_starts_one_escalation() {
        let mut negotiator = MediaNegotiator::default();
        negotiator.on_acceptance(false, true);
        assert_eq!(negotiator.path(), MediaPath::Direct);
        assert!(negotiator.escalate_after_mixer_answer());
        assert_eq!(negotiator.path(), MediaPath::Mixer);
        assert!(!negotiator.escalate_after_mixer_answer());
        assert_eq!(negotiator.on_media_answer(), MediaAction::ApplyOnNewPeer);
    }

    #[test]
    fn a_server_escalation_wins_over_a_pending_same_peer_offer() {
        let mut negotiator = MediaNegotiator::default();
        negotiator.on_acceptance(false, true);
        assert!(negotiator.begin_same_peer_offer());
        assert_eq!(
            negotiator.on_renegotiation(false, false),
            MediaAction::RejectGlare
        );
        assert_eq!(
            negotiator.on_renegotiation(true, true),
            MediaAction::AnswerOnNewPeer
        );
        assert_eq!(negotiator.path(), MediaPath::Mixer);
        assert!(negotiator.begin_conference_upgrade());
        assert!(!negotiator.begin_conference_upgrade());
    }

    #[test]
    fn a_failed_server_escalation_goes_back_to_the_direct_path() {
        let mut negotiator = MediaNegotiator::default();
        negotiator.on_acceptance(false, true);
        assert_eq!(
            negotiator.on_renegotiation(true, true),
            MediaAction::AnswerOnNewPeer
        );
        assert_eq!(negotiator.path(), MediaPath::Mixer);
        negotiator.server_escalation_failed();
        assert_eq!(negotiator.path(), MediaPath::Direct);
    }

    #[test]
    fn a_remote_same_peer_offer_is_answered_while_our_escalation_runs() {
        let mut negotiator = MediaNegotiator::default();
        assert_eq!(
            negotiator.on_acceptance(true, true),
            MediaAction::ApplyAnswerThenEscalate
        );
        assert_eq!(
            negotiator.on_renegotiation(false, false),
            MediaAction::AnswerOnSamePeer
        );
        assert_eq!(
            negotiator.on_renegotiation(true, true),
            MediaAction::RejectGlare
        );
    }

    #[test]
    fn a_rejection_clears_the_pending_offer() {
        let mut negotiator = MediaNegotiator::default();
        assert_eq!(
            negotiator.on_acceptance(true, true),
            MediaAction::ApplyAnswerThenEscalate
        );
        assert_eq!(negotiator.on_rejection(), RejectedOffer::NewPeer);
        assert_eq!(negotiator.on_media_answer(), MediaAction::Ignore);
        assert!(negotiator.begin_same_peer_offer());
        assert_eq!(negotiator.on_rejection(), RejectedOffer::SamePeer);
        assert_eq!(negotiator.on_rejection(), RejectedOffer::None);
    }

    #[test]
    fn the_first_answer_decides_the_path() {
        let mut direct = MediaNegotiator::default();
        assert_eq!(direct.on_acceptance(false, false), MediaAction::ApplyAnswer);
        assert_eq!(direct.path(), MediaPath::Direct);
        let mut mixer = MediaNegotiator::default();
        assert_eq!(mixer.on_acceptance(true, false), MediaAction::ApplyAnswer);
        assert_eq!(mixer.path(), MediaPath::Mixer);
    }

    #[test]
    fn a_mixer_answer_during_a_direct_call_escalates_once() {
        let mut negotiator = MediaNegotiator::default();
        negotiator.on_acceptance(false, false);
        assert_eq!(negotiator.on_acceptance(true, false), MediaAction::Escalate);
        assert_eq!(negotiator.on_acceptance(true, false), MediaAction::Ignore);
        assert_eq!(negotiator.on_media_answer(), MediaAction::ApplyOnNewPeer);
        assert_eq!(negotiator.path(), MediaPath::Mixer);
        assert_eq!(negotiator.on_acceptance(true, false), MediaAction::Ignore);
    }

    #[test]
    fn a_mixer_answer_to_a_one_to_one_offer_applies_then_escalates_once() {
        let mut negotiator = MediaNegotiator::default();
        assert_eq!(
            negotiator.on_acceptance(true, true),
            MediaAction::ApplyAnswerThenEscalate
        );
        assert_eq!(negotiator.path(), MediaPath::Mixer);
        assert_eq!(negotiator.on_acceptance(true, true), MediaAction::Ignore);
        assert!(!negotiator.begin_same_peer_offer());
        assert_eq!(negotiator.on_media_answer(), MediaAction::ApplyOnNewPeer);
        let mut direct = MediaNegotiator::default();
        assert_eq!(direct.on_acceptance(false, true), MediaAction::ApplyAnswer);
    }

    #[test]
    fn later_acceptances_on_a_settled_path_are_ignored() {
        let mut mixer = MediaNegotiator::default();
        mixer.on_acceptance(true, false);
        assert_eq!(mixer.on_acceptance(true, false), MediaAction::Ignore);
        let mut direct = MediaNegotiator::default();
        direct.on_acceptance(false, false);
        assert_eq!(direct.on_acceptance(false, false), MediaAction::Ignore);
    }

    #[test]
    fn a_media_answer_without_our_offer_is_ignored() {
        let mut negotiator = MediaNegotiator::default();
        assert_eq!(negotiator.on_media_answer(), MediaAction::Ignore);
        negotiator.on_acceptance(false, false);
        assert_eq!(negotiator.on_media_answer(), MediaAction::Ignore);
    }

    #[test]
    fn an_incoming_escalation_gets_a_new_peer_and_moves_to_the_mixer() {
        let mut negotiator = MediaNegotiator::default();
        negotiator.answered_incoming(false);
        assert_eq!(negotiator.path(), MediaPath::Direct);
        assert_eq!(
            negotiator.on_renegotiation(true, true),
            MediaAction::AnswerOnNewPeer
        );
        assert_eq!(negotiator.path(), MediaPath::Mixer);
    }

    #[test]
    fn a_plain_renegotiation_stays_on_the_same_peer() {
        let mut negotiator = MediaNegotiator::default();
        negotiator.answered_incoming(true);
        assert_eq!(
            negotiator.on_renegotiation(false, false),
            MediaAction::AnswerOnSamePeer
        );
        assert_eq!(
            negotiator.on_renegotiation(true, false),
            MediaAction::AnswerOnNewPeer
        );
        assert_eq!(negotiator.path(), MediaPath::Mixer);
    }

    #[test]
    fn an_offer_on_the_same_peer_waits_for_its_answer_and_blocks_other_offers() {
        let mut negotiator = MediaNegotiator::default();
        negotiator.on_acceptance(false, false);
        assert!(negotiator.begin_same_peer_offer());
        assert!(!negotiator.begin_same_peer_offer());
        assert_eq!(
            negotiator.on_renegotiation(false, false),
            MediaAction::RejectGlare
        );
        assert_eq!(negotiator.on_media_answer(), MediaAction::ApplyOnSamePeer);
        assert_eq!(negotiator.on_media_answer(), MediaAction::Ignore);
        assert!(negotiator.begin_same_peer_offer());
        negotiator.same_peer_offer_failed();
        assert_eq!(
            negotiator.on_renegotiation(false, false),
            MediaAction::AnswerOnSamePeer
        );
    }

    #[test]
    fn an_answered_mixer_offer_that_never_connects_restores_the_direct_path() {
        let mut negotiator = MediaNegotiator::default();
        negotiator.on_acceptance(false, true);
        assert_eq!(negotiator.on_acceptance(true, true), MediaAction::Escalate);
        assert_eq!(negotiator.on_media_answer(), MediaAction::ApplyOnNewPeer);
        assert_eq!(negotiator.path(), MediaPath::Mixer);
        negotiator.escalation_failed();
        assert_eq!(negotiator.path(), MediaPath::Direct);
        assert!(negotiator.begin_same_peer_offer());
    }

    #[test]
    fn two_offers_at_once_are_glare() {
        let mut negotiator = MediaNegotiator::default();
        negotiator.on_acceptance(false, false);
        negotiator.on_acceptance(true, false);
        assert_eq!(
            negotiator.on_renegotiation(true, true),
            MediaAction::RejectGlare
        );
        negotiator.escalation_failed();
        assert_eq!(
            negotiator.on_renegotiation(true, true),
            MediaAction::AnswerOnNewPeer
        );
    }
}
