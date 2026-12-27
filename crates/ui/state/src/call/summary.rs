//! The running call in plain words, for the `teams` command.

use calling::{CallCommand, CallState, HoldState, MeetingRole, MuteCommand};
use gpui_kit::Context;

use super::model::TileState;
use crate::app_state::AppState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallParticipantSummary {
    pub id: String,
    pub user_id: Option<String>,
    pub name: String,
    /// "in_call", "in_lobby", or "invited".
    pub state: &'static str,
    pub role: Option<&'static str>,
    pub muted: bool,
    pub hand_raised: bool,
    pub spotlighted: bool,
    pub is_self: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallParticipantsSnapshot {
    pub call_id: u64,
    pub title: String,
    pub can_invite: bool,
    /// A call of two, which becomes a group call with the first person added.
    pub direct: bool,
    pub can_manage: bool,
    pub can_lower_hands: bool,
    pub can_admit: bool,
    pub can_change_roles: bool,
    pub participants: Vec<CallParticipantSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSummary {
    pub title: String,
    /// ringing, connecting, connected or reconnecting.
    pub state: &'static str,
    pub conversation_id: Option<String>,
    pub incoming: bool,
    pub muted: bool,
    pub camera_on: bool,
    pub sharing: bool,
    pub on_hold: bool,
    pub recording: bool,
}

fn role_word(role: MeetingRole) -> &'static str {
    match role {
        MeetingRole::Organizer => "organizer",
        MeetingRole::Presenter => "presenter",
        MeetingRole::Attendee => "attendee",
    }
}

impl AppState {
    pub fn call_summary(&self) -> Option<CallSummary> {
        let call = self.call.as_ref()?;
        let model = &call.model;
        let state = match model.state {
            CallState::Idle | CallState::Connecting => "connecting",
            CallState::Connected { .. } => "connected",
            CallState::Reconnecting { .. } => "reconnecting",
            CallState::Ended { .. } => return None,
        };
        Some(CallSummary {
            title: model.title.clone(),
            state,
            conversation_id: call.conversation_id.clone(),
            incoming: model.incoming,
            muted: model.muted,
            camera_on: model.camera_on,
            sharing: model.local_share_source.is_some(),
            on_hold: model.hold != HoldState::Active,
            recording: model.recording,
        })
    }

    pub fn active_call_id(&self) -> Option<u64> {
        let call = self.call.as_ref()?;
        (!matches!(call.model.state, CallState::Ended { .. })).then_some(call.id)
    }

    pub fn call_participants_snapshot(&self) -> Option<CallParticipantsSnapshot> {
        let call = self.call.as_ref()?;
        if matches!(call.model.state, CallState::Ended { .. }) {
            return None;
        }
        let model = &call.model;
        // The model keeps the own entry apart from the tiles of the others.
        let own = CallParticipantSummary {
            id: model.own_mri.clone().unwrap_or_default(),
            user_id: self.directory.me.as_ref().map(|me| me.user_id.clone()),
            name: (self.directory.me.as_ref())
                .map(|me| me.display_name.clone())
                .unwrap_or_default(),
            state: "in_call",
            role: model.own_role.map(role_word),
            muted: model.muted,
            hand_raised: model.own_hand.is_some(),
            spotlighted: model.own_spotlight.is_some(),
            is_self: true,
        };
        let others = model
            .tiles
            .iter()
            .filter(|tile| {
                tile.state != TileState::Left && Some(&tile.mri) != model.own_mri.as_ref()
            })
            .map(|tile| CallParticipantSummary {
                id: tile.mri.clone(),
                user_id: tile.user_id.clone(),
                name: tile.name.clone(),
                state: match tile.state {
                    TileState::Present => "in_call",
                    TileState::InLobby => "in_lobby",
                    TileState::Invited => "invited",
                    TileState::Left => "left",
                },
                role: tile.role.map(role_word),
                muted: tile.muted,
                hand_raised: tile.hand.is_some(),
                spotlighted: tile.spotlight.is_some(),
                is_self: false,
            });
        let participants = std::iter::once(own).chain(others).collect();
        Some(CallParticipantsSnapshot {
            call_id: call.id,
            title: model.title.clone(),
            can_invite: model.can_invite(),
            direct: call.model.kind == super::model::CallKind::Direct,
            can_manage: model.can_manage(),
            can_lower_hands: model.can_lower_hands(),
            can_admit: model.can_admit(),
            can_change_roles: model.organizes_meeting(),
            participants,
        })
    }

    /// The call that rings, None without one.
    pub fn ringing_summary(&self) -> Option<CallSummary> {
        let entry = self.rings.get(self.rings.first_ringing_id()?)?;
        let (conversation_id, model) = self.incoming_call_model(entry);
        Some(CallSummary {
            title: model.title,
            state: "ringing",
            conversation_id,
            incoming: true,
            muted: false,
            camera_on: false,
            sharing: false,
            on_hold: false,
            recording: false,
        })
    }

    /// Calls the chat with the microphone and the camera off, unless `video` asks for the
    /// camera. False when no call started; a notice says why.
    pub fn call_chat_quietly(
        &mut self,
        conversation_id: &str,
        video: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if video {
            self.start_chat_video_call(conversation_id, cx);
        } else {
            self.start_chat_call(conversation_id, cx);
        }
        let started = self
            .call
            .as_ref()
            .is_some_and(|call| call.conversation_id.as_deref() == Some(conversation_id));
        if started {
            self.quiet_call(true, false, cx);
        }
        started
    }

    /// Never turns anything on. The summary already shows what was asked for: the call itself
    /// follows a moment later.
    pub fn quiet_call(
        &mut self,
        microphone: bool,
        camera: bool,
        cx: &mut Context<Self>,
    ) -> Option<CallSummary> {
        let mut summary = self.call_summary()?;
        if microphone && !summary.muted {
            self.send_call_command(CallCommand::Mute(MuteCommand::Mute));
            summary.muted = true;
        }
        if camera && summary.camera_on {
            self.send_call_command(CallCommand::SetCamera(false));
            summary.camera_on = false;
        }
        cx.notify();
        Some(summary)
    }
}
