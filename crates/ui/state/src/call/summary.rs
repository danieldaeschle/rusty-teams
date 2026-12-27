//! The running call in plain words, for the `teams` command.

use calling::{CallCommand, CallState, HoldState, MuteCommand, ShareKind};
use gpui_kit::Context;

use crate::app_state::AppState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareSourceSummary {
    pub id: u64,
    pub kind: &'static str,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareSourcesSnapshot {
    pub call_id: u64,
    pub title: String,
    pub can_share: bool,
    pub sharing: bool,
    pub uses_portal_picker: bool,
    pub sources: Vec<ShareSourceSummary>,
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

    pub fn active_call_id(&self) -> Option<u64> {
        let call = self.call.as_ref()?;
        (!matches!(call.model.state, CallState::Ended { .. })).then_some(call.id)
    }

    pub fn share_sources_snapshot(&self) -> Option<ShareSourcesSnapshot> {
        let call = self.call.as_ref()?;
        if matches!(call.model.state, CallState::Ended { .. }) {
            return None;
        }
        self.list_share_sources_while_empty();
        let model = &call.model;
        let sources = model
            .share_sources
            .iter()
            .map(|source| ShareSourceSummary {
                id: source.id,
                kind: match source.kind {
                    ShareKind::Screen => "screen",
                    ShareKind::Window => "window",
                },
                title: source.label(),
            })
            .collect();
        Some(ShareSourcesSnapshot {
            call_id: call.id,
            title: model.title.clone(),
            can_share: model.is_live(),
            sharing: model.local_share_source.is_some(),
            uses_portal_picker: model.uses_portal_picker(),
            sources,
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
