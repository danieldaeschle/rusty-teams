//! The running call in plain words, for the `teams` command.

use calling::{CallCommand, CallState, HoldState, MuteCommand};
use gpui_kit::Context;

use crate::app_state::AppState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallParticipantSummary {
    pub id: String,
    pub user_id: Option<String>,
    pub name: String,
    pub state: &'static str,
    pub role: &'static str,
    pub muted: bool,
    pub hand_raised: bool,
    pub spotlighted: bool,
    pub sharing: bool,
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

    pub fn call_participants(&self) -> Option<Vec<CallParticipantSummary>> {
        let call = self.call.as_ref()?;
        let model = &call.model;
        let items = model
            .tiles
            .iter()
            .filter(|tile| !matches!(tile.state, super::model::TileState::Left))
            .map(|tile| {
                let state = match tile.state {
                    super::model::TileState::Invited => "invited",
                    super::model::TileState::Present => "connected",
                    super::model::TileState::InLobby => "lobby",
                    super::model::TileState::Left => "left",
                };
                let role = match tile.role {
                    Some(calling::MeetingRole::Organizer) => "organizer",
                    Some(calling::MeetingRole::Presenter) => "presenter",
                    Some(calling::MeetingRole::Attendee) => "attendee",
                    None => "unknown",
                };
                CallParticipantSummary {
                    id: tile.mri.clone(),
                    user_id: tile.user_id.clone(),
                    name: tile.name.clone(),
                    state,
                    role,
                    muted: tile.muted,
                    hand_raised: tile.hand.is_some(),
                    spotlighted: tile.spotlight.is_some(),
                    sharing: model.screen_sharer.as_deref() == Some(tile.mri.as_str()),
                }
            })
            .collect();
        Some(items)
    }
}
