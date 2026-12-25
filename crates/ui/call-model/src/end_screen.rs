use calling::{EndKind, EndReason, MeetingTarget};
use chatsvc::sounds::CallTone;

use super::model::{ActiveCall, CallKind};

pub fn dismiss_label() -> &'static str {
    crate::i18n::tr_static("calls.model.dismiss")
}

pub fn end_tone(kind: CallKind, moving_rooms: bool) -> Option<CallTone> {
    if moving_rooms {
        return None;
    }
    Some(match kind {
        CallKind::Meeting => CallTone::MeetingLeft,
        CallKind::Test | CallKind::Direct | CallKind::Group => CallTone::CallEnded,
    })
}

pub fn join_tone(kind: CallKind) -> Option<CallTone> {
    (kind == CallKind::Meeting).then_some(CallTone::MeetingJoined)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndCause {
    Removed,
    Dropped,
}

pub fn end_cause(reason: &EndReason, kind: CallKind) -> Option<EndCause> {
    match reason {
        EndReason::Dropped => Some(EndCause::Dropped),
        EndReason::Remote(EndKind::Removed) if kind == CallKind::Meeting => Some(EndCause::Removed),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EndPeer {
    pub user_id: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallEndScreen {
    pub cause: EndCause,
    pub kind: CallKind,
    pub title: String,
    pub conversation_id: Option<String>,
    pub meeting_target: Option<MeetingTarget>,
    pub explicit_join_url: Option<String>,
    /// The call was a group chat's room, opened without ringing anyone.
    pub group_room: bool,
    pub peer: Option<EndPeer>,
}

impl CallEndScreen {
    pub fn for_call(call: &ActiveCall, reason: &EndReason) -> Option<Self> {
        let model = &call.model;
        let cause = end_cause(reason, model.kind)?;
        let peer = (model.kind == CallKind::Direct)
            .then(|| model.tiles.first())
            .flatten()
            .map(|tile| EndPeer {
                user_id: tile
                    .user_id
                    .clone()
                    .or_else(|| crate::model::user_id_from_mri(&tile.mri)),
                name: tile.name.clone(),
            });
        Some(CallEndScreen {
            cause,
            kind: model.kind,
            title: model.title.clone(),
            conversation_id: call.conversation_id.clone(),
            meeting_target: call.meeting_target.clone(),
            explicit_join_url: call.explicit_join_url.clone(),
            group_room: model.group_room,
            peer,
        })
    }

    fn is_two_party(&self) -> bool {
        matches!(self.kind, CallKind::Direct | CallKind::Test)
    }

    pub fn heading(&self) -> &'static str {
        match (self.cause, self.kind) {
            (EndCause::Removed, CallKind::Meeting) => {
                crate::i18n::tr_static("calls.model.end_removed_meeting")
            }
            (EndCause::Removed, _) => crate::i18n::tr_static("calls.model.end_removed_call"),
            (EndCause::Dropped, _) => crate::i18n::tr_static("calls.model.end_dropped"),
        }
    }

    pub fn description(&self) -> &'static str {
        match self.cause {
            EndCause::Removed if self.kind == CallKind::Meeting => {
                crate::i18n::tr_static("calls.model.end_removed_meeting_detail")
            }
            EndCause::Removed => crate::i18n::tr_static("calls.model.end_removed_call_detail"),
            EndCause::Dropped if self.is_two_party() => {
                crate::i18n::tr_static("calls.model.end_dropped_call_detail")
            }
            EndCause::Dropped => crate::i18n::tr_static("calls.model.end_dropped_meeting_detail"),
        }
    }

    pub fn retry_label(&self) -> &'static str {
        match self.cause {
            EndCause::Dropped if self.is_two_party() => {
                crate::i18n::tr_static("calls.model.end_call_back")
            }
            EndCause::Removed | EndCause::Dropped => {
                crate::i18n::tr_static("calls.model.end_rejoin")
            }
        }
    }

    pub fn can_retry(&self) -> bool {
        match self.kind {
            CallKind::Test => true,
            CallKind::Meeting => self.meeting_target.is_some(),
            CallKind::Direct | CallKind::Group => self.conversation_id.is_some(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(cause: EndCause, kind: CallKind) -> CallEndScreen {
        CallEndScreen {
            cause,
            kind,
            title: "Standup".to_owned(),
            conversation_id: Some("19:chat".to_owned()),
            meeting_target: None,
            explicit_join_url: None,
            group_room: false,
            peer: None,
        }
    }

    #[test]
    fn meetings_leave_with_the_meetup_tone_and_calls_with_the_call_tone() {
        assert_eq!(
            end_tone(CallKind::Meeting, false),
            Some(CallTone::MeetingLeft)
        );
        assert_eq!(end_tone(CallKind::Direct, false), Some(CallTone::CallEnded));
        assert_eq!(end_tone(CallKind::Group, false), Some(CallTone::CallEnded));
        assert_eq!(end_tone(CallKind::Test, false), Some(CallTone::CallEnded));
        assert_eq!(end_tone(CallKind::Meeting, true), None);
    }

    #[test]
    fn only_meetings_play_the_join_tone() {
        assert_eq!(join_tone(CallKind::Meeting), Some(CallTone::MeetingJoined));
        assert_eq!(join_tone(CallKind::Direct), None);
        assert_eq!(join_tone(CallKind::Group), None);
    }

    #[test]
    fn only_drops_and_removals_from_meetings_get_an_end_screen() {
        let removed = EndReason::Remote(EndKind::Removed);
        assert_eq!(
            end_cause(&EndReason::Dropped, CallKind::Direct),
            Some(EndCause::Dropped)
        );
        assert_eq!(
            end_cause(&removed, CallKind::Meeting),
            Some(EndCause::Removed)
        );
        assert_eq!(end_cause(&removed, CallKind::Direct), None);
        assert_eq!(end_cause(&EndReason::LocalHangup, CallKind::Meeting), None);
        assert_eq!(
            end_cause(&EndReason::Remote(EndKind::Normal), CallKind::Direct),
            None
        );
    }

    #[test]
    fn texts_follow_teams_per_case() {
        let removed = screen(EndCause::Removed, CallKind::Meeting);
        assert_eq!(removed.heading(), "Removed from the meeting");
        assert_eq!(removed.retry_label(), "Rejoin");
        let dropped_call = screen(EndCause::Dropped, CallKind::Direct);
        assert_eq!(dropped_call.heading(), "Call dropped");
        assert_eq!(dropped_call.retry_label(), "Call back");
        assert!(dropped_call.description().contains("try calling back"));
        let dropped_meeting = screen(EndCause::Dropped, CallKind::Meeting);
        assert_eq!(dropped_meeting.retry_label(), "Rejoin");
        assert!(
            dropped_meeting
                .description()
                .contains("back into the meeting")
        );
    }

    #[test]
    fn a_meeting_needs_its_target_to_rejoin() {
        let mut meeting = screen(EndCause::Removed, CallKind::Meeting);
        assert!(!meeting.can_retry());
        meeting.meeting_target = Some(MeetingTarget {
            thread_id: "19:meeting".to_owned(),
            message_id: None,
            tenant_id: "tenant".to_owned(),
            organizer_id: "organizer".to_owned(),
            meeting_data: None,
        });
        assert!(meeting.can_retry());
        assert!(screen(EndCause::Dropped, CallKind::Group).can_retry());
    }
}
