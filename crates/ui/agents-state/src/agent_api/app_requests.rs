//! What the `teams` command asks the app itself, mostly about the running call.

use std::sync::Arc;

use gpui_kit::{App, Entity, Global, Task};
use mcp::{AppAnswer, AppRequest, CallNow};
use serde_json::{Value, json};
use state::call::summary::{
    CallParticipantsSnapshot, CallReactSnapshot, CallSummary, CallSwitch, CallSwitches,
    CallTransferSnapshot, DeviceSummary, QuietChange, ShareSnapshot,
};
use state::notify::settings as device_settings;
use store::Store;

use crate::app_state::{AppEvent, AppHandle, AppState};

const NOT_READY: &str = "the app is not ready yet";
const CAMERA_CAME_ON: &str = "the camera was turned on in the meantime, so nothing was changed";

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
        return Some(Err(NOT_READY.to_owned()));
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

/// Listing the devices takes too long for the thread of the window.
pub(super) fn list_devices(store: Arc<Store>, cx: &App) -> Task<AppAnswer> {
    cx.spawn(async move |cx| {
        let (audio, cameras) = cx
            .background_executor()
            .spawn(async {
                (
                    calling::devices::list_devices(&calling::devices::shared_factory()),
                    calling::camera::list_cameras(),
                )
            })
            .await;
        cx.update(|cx| {
            let Some(app) = super::app_of(&store, cx) else {
                return Err(NOT_READY.to_owned());
            };
            Ok(devices_json(app.read(cx).devices_snapshot(audio, cameras)))
        })
    })
}

/// The org in the window, or `home` while there is none.
fn in_window(home: &Entity<AppState>, cx: &App) -> Entity<AppState> {
    (cx.try_global::<AppHandle>()).map_or_else(|| home.clone(), |window| window.0.clone())
}

/// Answers for the account whose agent asks.
pub(super) fn answer(request: AppRequest, store: &Arc<Store>, cx: &mut App) -> AppAnswer {
    if let Some(answer) = control(&request, cx) {
        return answer;
    }
    let Some(app) = super::app_of(store, cx) else {
        return Err(NOT_READY.to_owned());
    };
    let of_own_agents = matches!(
        request,
        AppRequest::Agents
            | AppRequest::Runs
            | AppRequest::AskToRun { .. }
            | AppRequest::StopRun(_)
    );
    if of_own_agents && super::first(cx) != super::of(store, cx) {
        return Err("agents that Rusty Teams starts work with its first account only".to_owned());
    }
    let no_window = app.read(cx).mode.no_window;
    if no_window
        && matches!(
            request,
            AppRequest::Show { .. } | AppRequest::Join(_) | AppRequest::AskToRun { .. }
        )
    {
        return Err(mcp::NO_WINDOW.to_owned());
    }
    // The start dialog opens in the window, for the org that is there.
    if matches!(request, AppRequest::AskToRun { .. }) && !app.read(cx).shown {
        return Err("another organization is open in Rusty Teams".to_owned());
    }
    if let AppRequest::Join(target) = &request
        && target.starts_with("https://")
        && teams_core::parse_meeting_link(target).is_none()
    {
        return Err("this is not the link of a meeting".to_owned());
    }
    match &request {
        AppRequest::Orgs => return Ok(orgs(&app.read(cx).orgs)),
        AppRequest::Settings => return Ok(settings(in_window(&app, cx).read(cx), cx)),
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
            let wanted = match value.as_str() {
                "on" => "true",
                "off" => "false",
                other => other,
            };
            // All accounts share these settings, and the one in the window has them in memory.
            let window = in_window(&app, cx);
            if window != app {
                window.update(cx, |state, cx| {
                    if super::app_settings::value(state, key).is_some_and(|now| now != wanted) {
                        super::app_settings::set(state, key, wanted, cx);
                    }
                });
                // The region, the clock and the first day are saved as one value.
                let regional = window.read(cx).regional_prefs;
                app.update(cx, |state, cx| state.set_regional_prefs(regional, cx));
            }
            let answer = app.update(cx, |state, cx| {
                let current = device_settings::load(&state.store);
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
                // The notification centre saves them, and it comes with the window.
                if no_window {
                    device_settings::save(&state.store, &changed);
                } else {
                    cx.emit(AppEvent::DeviceSettings(Box::new(changed)));
                }
                json!({"key": key, "value": shown(wanted)})
            });
            // The change above set the date style of the whole app from this account's mailbox.
            if window != app {
                window.read(cx).apply_regional_format();
            }
            return Ok(answer);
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
        AppRequest::ShareSources { refresh } => {
            let state = app.read(cx);
            if *refresh {
                state.list_share_sources();
            }
            return Ok((state.share_snapshot()).map_or(Value::Null, share_json));
        }
        AppRequest::CallParticipants => {
            let snapshot = app.read(cx).call_participants_snapshot();
            return serde_json::to_value(snapshot.map(participants_json))
                .map_err(|error| error.to_string());
        }
        AppRequest::CallTransferCandidates => {
            let snapshot = app.read(cx).call_transfer_snapshot();
            return serde_json::to_value(snapshot.map(transfer_json))
                .map_err(|error| error.to_string());
        }
        AppRequest::RingingCall => {
            let snapshot = app.read(cx).ringing_snapshot();
            return Ok(snapshot.map_or(
                Value::Null,
                |ringing| json!({"ring_id": ringing.ring_id, "title": ringing.title}),
            ));
        }
        AppRequest::CallReactState => {
            let snapshot = app.read(cx).call_react_snapshot();
            return serde_json::to_value(snapshot.map(react_json))
                .map_err(|error| error.to_string());
        }
        AppRequest::CallSwitches => {
            let switches = app.read(cx).call_switches();
            return Ok(switches.map_or(Value::Null, switches_json));
        }
        AppRequest::Report => {
            let written = app.read(cx).create_support_bundle()?;
            return Ok(json!({"path": written.directory.to_string_lossy()}));
        }
        // Others see this change, so it has to go through the review card after all.
        AppRequest::QuietCall {
            background: Some(_),
            camera_off: false,
            ..
        } if app.read(cx).is_own_camera_seen() => return Err(CAMERA_CAME_ON.to_owned()),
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
            | AppRequest::StopRun(_) => None,
            AppRequest::Get => state.call_summary(),
            AppRequest::ShareSources { .. }
            | AppRequest::CallParticipants
            | AppRequest::CallTransferCandidates
            | AppRequest::RingingCall
            | AppRequest::CallReactState
            | AppRequest::CallSwitches
            | AppRequest::Devices => None,
            AppRequest::StopShare => {
                let summary = state.call_summary();
                if summary.is_some() {
                    state.stop_call_share(cx);
                }
                summary
            }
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
                if !state.shown {
                    // The pre-join screen belongs to this account, so the window has to show it.
                    cx.emit(AppEvent::ShowConversation);
                }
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
                let message_id = message_id.unwrap_or_default();
                match selection {
                    // Brings the account and its home org to the window first.
                    Some(_) if !state.shown => {
                        state.show_message_here(conversation_id, message_id, cx)
                    }
                    Some(selection) => state.open_message(selection, message_id, cx),
                    None => {}
                }
                None
            }
            AppRequest::QuietCall {
                mute,
                camera_off,
                lower_hand,
                captions,
                background,
            } => {
                let asked = QuietChange {
                    mute,
                    camera_off,
                    lower_hand,
                    captions,
                    background: background.map(super::changes::background_pick),
                };
                state.quiet_call(asked, cx)
            }
        })
        .map(call_now);
    serde_json::to_value(call).map_err(|error| error.to_string())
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

fn share_json(share: ShareSnapshot) -> Value {
    let sources = share
        .sources
        .into_iter()
        .map(|source| json!({"id": source.id, "kind": source.kind, "title": source.title}));
    json!({
        "call_id": share.call_id,
        "title": share.title,
        "can_share": share.can_share,
        "portal": share.portal,
        "listed": share.listed,
        "sources": sources.collect::<Vec<_>>(),
    })
}

fn participants_json(snapshot: CallParticipantsSnapshot) -> Value {
    let participants: Vec<Value> = snapshot
        .participants
        .into_iter()
        .map(|person| {
            json!({
                "id": person.id,
                "user_id": person.user_id,
                "name": person.name,
                "state": person.state,
                "role": person.role,
                "muted": person.muted,
                "hand_raised": person.hand_raised,
                "spotlighted": person.spotlighted,
                "self": person.is_self,
            })
        })
        .collect();
    json!({
        "call_id": snapshot.call_id,
        "title": snapshot.title,
        "can_invite": snapshot.can_invite,
        "direct": snapshot.direct,
        "can_manage": snapshot.can_manage,
        "can_lower_hands": snapshot.can_lower_hands,
        "can_admit": snapshot.can_admit,
        "can_change_roles": snapshot.can_change_roles,
        "participants": participants,
    })
}

fn transfer_json(snapshot: CallTransferSnapshot) -> Value {
    let candidates: Vec<Value> = snapshot
        .candidates
        .into_iter()
        .map(|candidate| {
            json!({
                "id": candidate.mri,
                "user_id": candidate.user_id,
                "name": candidate.name,
                "chat_id": candidate.chat_id,
            })
        })
        .collect();
    json!({
        "call_id": snapshot.call_id,
        "title": snapshot.title,
        "can_transfer": snapshot.can_transfer,
        "candidates": candidates,
    })
}

fn switches_json(switches: CallSwitches) -> Value {
    let shown = |switch: CallSwitch| json!({"on": switch.on, "can_turn_on": switch.can_turn_on});
    json!({
        "call_id": switches.call_id,
        "title": switches.title,
        "mic": shown(switches.mic),
        "camera": shown(switches.camera),
        "camera_starting": switches.camera_starting,
        "hand": shown(switches.hand),
        "captions": shown(switches.captions),
        "hold": shown(switches.hold),
        "record": {
            "recording": switches.record.recording,
            "audio_only": switches.record.audio_only,
            "transcribing": switches.record.transcribing,
            "pending": switches.record.pending,
            "can_start_video": switches.record.can_start_video,
            "can_start_audio": switches.record.can_start_audio,
            "can_start_transcript": switches.record.can_start_transcript,
            "can_stop": switches.record.can_stop,
            "can_stop_transcription": switches.record.can_stop_transcription,
        },
        "locked": {
            "on": switches.locked.on,
            "can_change": switches.locked.can_change,
        },
        "can_end_meeting": switches.can_end_meeting,
    })
}

fn react_json(snapshot: CallReactSnapshot) -> Value {
    json!({
        "call_id": snapshot.call_id,
        "title": snapshot.title,
        "can_react": snapshot.can_react,
    })
}

fn devices_json(items: Vec<DeviceSummary>) -> Value {
    let items: Vec<Value> = items
        .into_iter()
        .map(|device| {
            json!({
                "id": device.id,
                "kind": device.kind,
                "name": device.name,
                "default": device.default,
                "selected": device.selected,
            })
        })
        .collect();
    json!({"items": items})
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
        hand_raised: call.hand_raised,
        captions: call.captions,
    }
}
