//! What the `teams` command asks about the running call.

use gpui_kit::App;
use mcp::{CallAnswer, CallNow, CallRequest};
use state::call::summary::CallSummary;

pub(super) fn answer(request: CallRequest, cx: &mut App) -> CallAnswer {
    let Some(app) = super::changes::home(cx) else {
        return Err("another organization is open in Rusty Teams".to_owned());
    };
    if let CallRequest::Join(target) = &request
        && target.starts_with("https://")
        && teams_core::parse_meeting_link(target).is_none()
    {
        return Err("this is not the link of a meeting".to_owned());
    }
    Ok(app
        .update(cx, |state, cx| match request {
            CallRequest::Get => state.call_summary(),
            CallRequest::Leave => {
                let summary = state.call_summary();
                if summary.is_some() {
                    state.leave_call(cx);
                }
                summary
            }
            CallRequest::Decline => {
                let ringing = state.ringing_summary();
                state.decline_ringing_call(cx);
                ringing
            }
            CallRequest::Join(target) => {
                if target.starts_with("https://") {
                    state.join_meeting_link(&target, cx);
                } else {
                    state.join_chat_meeting(&target, cx);
                }
                state.call_summary()
            }
            CallRequest::KeepPerson {
                user_id,
                name,
                followed,
                speed_dial,
            } => {
                if let Some(followed) = followed {
                    state.set_presence_followed(&user_id, &name, followed, cx);
                }
                match speed_dial {
                    Some(true) => state.add_to_speed_dial(&user_id, &name, cx),
                    Some(false) => state.remove_from_speed_dial(&user_id, cx),
                    None => {}
                }
                None
            }
            CallRequest::Show {
                conversation_id,
                message_id,
            } => {
                let selection = crate::app_state::selection_for_or_store(
                    &state.sidebar,
                    &state.store,
                    &conversation_id,
                );
                if let Some(selection) = selection {
                    state.open_message(selection, message_id.unwrap_or_default(), cx);
                }
                None
            }
            CallRequest::TurnOff { microphone, camera } => state.quiet_call(microphone, camera, cx),
        })
        .map(call_now))
}

fn call_now(call: CallSummary) -> CallNow {
    CallNow {
        title: call.title,
        state: call.state,
        conversation_id: call.conversation_id,
        incoming: call.incoming,
        muted: call.muted,
        camera_on: call.camera_on,
        sharing: call.sharing,
        on_hold: call.on_hold,
        recording: call.recording,
    }
}
