//! What the `teams` command asks the app itself, mostly about the running call.

use gpui_kit::{App, Global};
use mcp::{AppAnswer, AppRequest, CallNow};
use serde_json::{Value, json};
use state::call::summary::CallSummary;
use state::notify::settings as device_settings;
use store::Store;

use crate::app_state::{AppEvent, AppState};

/// What the program itself does for the command. Each answers with what happens now.
#[derive(Clone, Copy)]
pub struct AppControl {
    pub quit: fn(&mut App) -> &'static str,
    pub update: fn(&mut App) -> Result<&'static str, &'static str>,
    /// The settings that apply in the whole program, by key.
    pub settings: fn(&App) -> Vec<(&'static str, String)>,
    /// False when the setting cannot have this value.
    pub set_setting: fn(&str, &str, &Store, &mut App) -> bool,
}

impl Global for AppControl {}

fn control(request: &AppRequest, cx: &mut App) -> Option<AppAnswer> {
    if !matches!(request, AppRequest::Quit | AppRequest::Update) {
        return None;
    }
    let Some(control) = cx.try_global::<AppControl>().copied() else {
        return Some(Err("the app is not ready yet".to_owned()));
    };
    let state = if matches!(request, AppRequest::Quit) {
        Ok((control.quit)(cx))
    } else {
        (control.update)(cx)
    };
    Some(
        state
            .map(|state| json!({"state": state}))
            .map_err(str::to_owned),
    )
}

pub(super) fn answer(request: AppRequest, cx: &mut App) -> AppAnswer {
    if let Some(answer) = control(&request, cx) {
        return answer;
    }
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
        AppRequest::Settings => return Ok(settings(app.read(cx), cx)),
        AppRequest::SetSetting { key, value } => {
            if let Some(control) = cx.try_global::<AppControl>().copied()
                && (control.settings)(cx).iter().any(|(known, _)| known == key)
            {
                let store = app.read(cx).store.clone();
                let set = (control.set_setting)(key, value, &store, cx);
                return Ok(set
                    .then(|| json!({"key": key, "value": value}))
                    .unwrap_or_default());
            }
            return Ok(app.update(cx, |state, cx| {
                let current = device_settings::load(&state.store);
                let wanted = match value.as_str() {
                    "on" => "true",
                    "off" => "false",
                    other => other,
                };
                if let Some(now) = super::app_settings::value(state, key) {
                    if now != wanted && !super::app_settings::set(state, key, wanted, cx) {
                        return Value::Null;
                    }
                    let now = super::app_settings::value(state, key).unwrap_or_default();
                    return json!({"key": key, "value": shown(&now)});
                }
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
        AppRequest::Participants => return Ok(participants(app.read(cx))),
        AppRequest::ShareSources => {
            return Ok(app.update(cx, |state, _| share_sources(state)));
        }
        AppRequest::Devices => return Ok(devices(app.read(cx))),
        AppRequest::Report => {
            let written = app.read(cx).create_support_bundle()?;
            return Ok(json!({"path": written.directory.to_string_lossy()}));
        }
        _ => {}
    }
    let call = app
        .update(cx, |state, cx| match request {
            AppRequest::Orgs
            | AppRequest::Quit
            | AppRequest::Update
            | AppRequest::Report
            | AppRequest::Agents
            | AppRequest::Settings
            | AppRequest::SetSetting { .. }
            | AppRequest::Runs
            | AppRequest::AskToRun { .. }
            | AppRequest::StopRun(_)
            | AppRequest::Participants
            | AppRequest::ShareSources
            | AppRequest::Devices => None,
            AppRequest::StopShare => {
                let summary = state.call_summary();
                if summary.is_some() {
                    state.stop_call_share(cx);
                }
                summary
            }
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

fn participants(state: &AppState) -> Value {
    let Some(items) = state.call_participants() else {
        return Value::Null;
    };
    Value::Array(
        items
            .into_iter()
            .map(|item| {
                json!({
                    "id": item.id,
                    "user_id": item.user_id,
                    "name": item.name,
                    "state": item.state,
                    "role": item.role,
                    "muted": item.muted,
                    "hand_raised": item.hand_raised,
                    "spotlighted": item.spotlighted,
                    "sharing": item.sharing,
                })
            })
            .collect(),
    )
}

fn share_sources(state: &mut AppState) -> Value {
    let Some(call) = state.call.as_ref() else {
        return Value::Null;
    };
    if call.model.uses_portal_picker() {
        return Value::Array(Vec::new());
    }
    let sources = if call.model.share_sources.is_empty() && !state.mode.demo {
        let listed = calling::screen::list_share_sources();
        if let Some(call) = state.call.as_mut() {
            call.model.share_sources = listed.clone();
        }
        listed
    } else {
        call.model.share_sources.clone()
    };
    let items: Vec<Value> = sources
        .iter()
        .map(|source| {
            let kind = match source.kind {
                calling::ShareKind::Screen => "screen",
                calling::ShareKind::Window => "window",
            };
            json!({
                "id": source.id.to_string(),
                "name": source.label(),
                "kind": kind,
            })
        })
        .collect();
    Value::Array(items)
}

fn devices(state: &AppState) -> Value {
    let entry_id = |choice: &calling::DeviceChoice| match choice {
        calling::DeviceChoice::SystemDefault => "default".to_owned(),
        calling::DeviceChoice::Device(id) => id.clone(),
    };
    let map_entries =
        |kind: &str, entries: Vec<calling::DeviceEntry>, selected: &calling::DeviceChoice| {
            entries
                .into_iter()
                .map(|entry| {
                    let is_selected = &entry.choice == selected;
                    json!({
                        "id": entry_id(&entry.choice),
                        "name": entry.label,
                        "kind": kind,
                        "selected": is_selected,
                    })
                })
                .collect::<Vec<_>>()
        };
    let audio = if state.mode.demo {
        calling::devices::DeviceLists::default()
    } else {
        calling::devices::list_devices(&calling::devices::shared_factory())
    };
    let cameras = if state.mode.demo {
        state
            .call
            .as_ref()
            .map(|call| call.model.cameras.clone())
            .unwrap_or_default()
    } else {
        calling::camera::list_cameras()
    };
    let mut items = Vec::new();
    items.extend(map_entries("mic", audio.input_entries(), &state.call_input));
    items.extend(map_entries(
        "speaker",
        audio.output_entries(),
        &state.call_output,
    ));
    items.extend(map_entries(
        "camera",
        calling::camera_entries(&cameras),
        &state.call_camera,
    ));
    Value::Array(items)
}

fn settings(state: &AppState, cx: &App) -> Value {
    let of_program = cx
        .try_global::<AppControl>()
        .map(|control| (control.settings)(cx))
        .unwrap_or_default();
    let of_program = of_program
        .into_iter()
        .chain(super::app_settings::items(state))
        .map(|(key, value)| (key.to_owned(), value));
    of_program
        .chain(device_settings::items(&device_settings::load(&state.store)))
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
