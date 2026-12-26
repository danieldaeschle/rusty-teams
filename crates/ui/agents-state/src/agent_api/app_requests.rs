//! What the `teams` command asks the app itself, mostly about the running call.

use gpui_kit::App;
use mcp::{AppAnswer, AppRequest, CallNow};
use serde_json::{Value, json};
use state::call::summary::CallSummary;
use state::notify::settings as device_settings;

use crate::app_state::AppEvent;

pub(super) fn answer(request: AppRequest, cx: &mut App) -> AppAnswer {
    let Some(app) = super::changes::home(cx) else {
        return Err("another organization is open in Rusty Teams".to_owned());
    };
    if let AppRequest::Join(target) = &request
        && target.starts_with("https://")
        && teams_core::parse_meeting_link(target).is_none()
    {
        return Err("this is not the link of a meeting".to_owned());
    }
    match &request {
        AppRequest::Orgs => return Ok(orgs(&app.read(cx).orgs)),
        AppRequest::Settings => return Ok(settings(&app.read(cx).store)),
        AppRequest::SetSetting { key, value } => {
            return Ok(app.update(cx, |state, cx| {
                let current = device_settings::load(&state.store);
                let wanted = match value.as_str() {
                    "on" => "true",
                    "off" => "false",
                    other => other,
                };
                let Some(changed) = device_settings::changed(&current, key, wanted) else {
                    return Value::Null;
                };
                cx.emit(AppEvent::DeviceSettings(Box::new(changed)));
                json!({"key": key, "value": shown(wanted)})
            }));
        }
        AppRequest::Agents => return Ok(super::agent_runs::agents(cx)),
        AppRequest::Runs => return Ok(super::agent_runs::runs(cx)),
        AppRequest::AskToRun {
            action_id,
            conversation_id,
            message_id,
        } => {
            let request = crate::agents::runs::StartRequest {
                action_id: action_id.clone(),
                conversation_id: conversation_id.clone(),
                message_id: message_id.clone(),
            };
            return Ok(super::agent_runs::ask_to_run(&app, request, cx));
        }
        AppRequest::StopRun(run_id) => return Ok(super::agent_runs::stop(*run_id, cx)),
        AppRequest::Report => {
            let written = app.read(cx).create_support_bundle()?;
            return Ok(json!({"path": written.directory.to_string_lossy()}));
        }
        _ => {}
    }
    let call = app
        .update(cx, |state, cx| match request {
            AppRequest::Orgs
            | AppRequest::Report
            | AppRequest::Agents
            | AppRequest::Settings
            | AppRequest::SetSetting { .. }
            | AppRequest::Runs
            | AppRequest::AskToRun { .. }
            | AppRequest::StopRun(_) => None,
            AppRequest::Get => state.call_summary(),
            AppRequest::Leave => {
                let summary = state.call_summary();
                if summary.is_some() {
                    state.leave_call(cx);
                }
                summary
            }
            AppRequest::Decline => {
                let ringing = state.ringing_summary();
                state.decline_ringing_call(cx);
                ringing
            }
            AppRequest::Join(target) => {
                if target.starts_with("https://") {
                    state.join_meeting_link(&target, cx);
                } else {
                    state.join_chat_meeting(&target, cx);
                }
                state.call_summary()
            }
            AppRequest::KeepPerson {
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
            AppRequest::ShowCalendar { calendar_id, shown } => {
                cx.emit(AppEvent::ShowCalendar { calendar_id, shown });
                None
            }
            AppRequest::Show {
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
            AppRequest::TurnOff { microphone, camera } => state.quiet_call(microphone, camera, cx),
        })
        .map(call_now);
    serde_json::to_value(call).map_err(|error| error.to_string())
}

fn settings(store: &store::Store) -> Value {
    let items = device_settings::items(&device_settings::load(store)).into_iter();
    items
        .map(|(key, value)| json!({"key": key, "value": shown(&value)}))
        .collect()
}

fn shown(value: &str) -> &str {
    match value {
        "true" => "on",
        "false" => "off",
        other => other,
    }
}

fn orgs(orgs: &app_base::orgs::Orgs) -> Value {
    let items = orgs.list.iter().map(|org| {
        json!({
            "id": org.id,
            "name": org.name,
            "guest": org.guest && !org.member,
            "shown": orgs.is_active(org),
        })
    });
    items.collect()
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
