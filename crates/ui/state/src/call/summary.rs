//! The running call in plain words, for the `teams` command.

use calling::{CallCommand, CallState, HoldState, MuteCommand};
use gpui_kit::Context;

use crate::app_state::AppState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSummary {
    pub title: String,
    /// connecting, connected or reconnecting.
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
