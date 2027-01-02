//! Changes that others notice and the `teams` command asked for. Those of a group chat wait on a
//! card in that chat, those of the user (status, absence, invitations) on one above the chat list.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use agent_source::AppSource;
use app_base::ui_locale::{tr, tr_with};
use calling::{CallState, MeetingRole};
use chrono::{DateTime, Utc};
use gpui_kit::*;
use mcp::{
    AbsenceChange, CallParticipantAction, CallParticipantRole, ChangeOutcome, ChangeProposal,
    MeetingAnswer, ReviewedChange, StatusChange, StatusChoice, TeamsSource,
};
use state::call::features::TransferCandidate;
use state::call::model::{CallKind, TileState};
use state::call::summary::{RingAnswer, TurnOn};
use state::out_of_office::{OutOfOfficeSettings, summary_label};
use state::own_status::{choice_label, end_of_day, until_label};
use store::Store;
use teams_core::{ForcedAvailability, ForcedKind, StatusNote, WorkLocationKind};

use super::{app_of, of};
use crate::app_state::{AppEvent, AppState, Selection};
use crate::backend::Engine;
use crate::notice::{NoticeAction, short_error, truncated};

const OFFER_DURATION: Duration = Duration::from_secs(60);
const TITLE_CHARS: usize = 40;

pub fn action_label(change: &ReviewedChange) -> String {
    tr(match change {
        ReviewedChange::Rename(_) => "state.label.rename_group",
        ReviewedChange::AddPeople(_) => "state.label.add_people",
        ReviewedChange::RemovePeople(_) => "state.label.remove_from_chat",
        ReviewedChange::Leave => "state.label.leave_chat",
        ReviewedChange::ClearHistory => "state.label.remove_history",
        ReviewedChange::PinMessage { pinned: true, .. } => "message_menu.pin",
        ReviewedChange::PinMessage { pinned: false, .. } => "message_menu.unpin",
        ReviewedChange::RestoreMessage { .. } => "team_page.restore",
        ReviewedChange::DeleteRecording { .. } => "common.delete",
        ReviewedChange::NewChat { .. } => "sidebar.new_chat",
        ReviewedChange::SetStatus(_) => "state.label.status",
        ReviewedChange::ResetStatus => "status_menu.reset_status",
        ReviewedChange::SetAbsence(_) => "out_of_office.turn_on",
        ReviewedChange::ClearAbsence => "out_of_office.turn_off",
        ReviewedChange::Respond(response) => match response.answer {
            MeetingAnswer::Yes => "calendar.peek.accept",
            MeetingAnswer::No => "calendar.peek.decline",
            MeetingAnswer::Maybe => "calendar.peek.tentative_action",
        },
        ReviewedChange::DeleteMeeting { cancels: true, .. } => "calendar.actions.cancel_meeting",
        ReviewedChange::DeleteMeeting { cancels: false, .. } => "common.delete",
        ReviewedChange::ForwardMeeting(_) => "calendar.peek.forward",
        ReviewedChange::EditMeeting(_) => "calls.meeting.edit_title",
        ReviewedChange::SetMeetingOptions { .. } => "calls.options.title",
        ReviewedChange::AddFiles { .. } => "composer.attach.upload",
        ReviewedChange::Call { video: true } => "calls.chrome.video_call",
        ReviewedChange::Call { video: false } => "calls.chrome.audio_call",
        ReviewedChange::CallShare { .. } => "calls.chrome.share",
        ReviewedChange::CallParticipants { action, .. } => match action {
            CallParticipantAction::Add { .. } => "state.label.add_people",
            CallParticipantAction::Remove { .. } => "common.remove",
            CallParticipantAction::Admit { .. } => "common.admit",
            CallParticipantAction::Deny { .. } => "common.deny",
            // One change is on the button, more of them are in the lines above it.
            CallParticipantAction::Set { .. } => match changes_of_participants(action)[..] {
                [change] => change,
                _ => "common.save",
            },
        },
        ReviewedChange::CallAccept { video: true, .. } => "shortcuts.label.accept_video_call",
        ReviewedChange::CallAccept { video: false, .. } => "shortcuts.label.accept_audio_call",
        ReviewedChange::CallTransfer { .. } => "calls.chrome.transfer",
        ReviewedChange::CallReact { .. } => "calls.chrome.reactions",
        ReviewedChange::CallSet { .. } => match turned_on(change)[..] {
            [only] => only,
            _ => "common.save",
        },
        ReviewedChange::CallEnd { .. } => "calls.chrome.end_meeting_for_all",
    })
}

/// What the card turns on, in words the app has for it.
fn turned_on(change: &ReviewedChange) -> Vec<&'static str> {
    let ReviewedChange::CallSet {
        mic,
        camera,
        hand,
        hold,
        record,
        locked,
        background,
        ..
    } = change
    else {
        return Vec::new();
    };
    [
        mic.then_some("calls.notice.unmute"),
        camera.then_some("calls.people.camera_on"),
        hand.then_some("calls.chrome.raise_hand"),
        hold.map(|hold| match hold {
            true => "calls.organizer.hold",
            false => "common.resume",
        }),
        record.map(|record| match record {
            mcp::RecordMode::Off => "calls.model.rec_stop",
            mcp::RecordMode::Audio => "calls.model.rec_audio_only",
            mcp::RecordMode::Video => "calls.model.rec_start",
            mcp::RecordMode::Transcript => "calls.model.rec_transcript_only",
        }),
        locked.map(|locked| match locked {
            true => "calls.people.lock_meeting",
            false => "calls.people.unlock_meeting",
        }),
        background.as_ref().map(|background| match background {
            mcp::BackgroundTarget::None => "calls.chrome.background_none",
            mcp::BackgroundTarget::Blur => "calls.chrome.background_standard_blur",
            mcp::BackgroundTarget::Path(_) => "calls.prejoin.background",
        }),
    ]
    .into_iter()
    .flatten()
    .collect()
}

pub(super) fn background_pick(target: mcp::BackgroundTarget) -> state::call::BackgroundPick {
    match target {
        mcp::BackgroundTarget::None => state::call::BackgroundPick::None,
        mcp::BackgroundTarget::Blur => state::call::BackgroundPick::Blur,
        mcp::BackgroundTarget::Path(path) => {
            state::call::BackgroundPick::Custom(std::path::PathBuf::from(path))
        }
    }
}

pub fn button_label(change: &ReviewedChange) -> String {
    match change {
        ReviewedChange::SetStatus(_)
        | ReviewedChange::SetAbsence(_)
        | ReviewedChange::ClearAbsence
        | ReviewedChange::SetMeetingOptions { .. } => tr("common.save"),
        change => action_label(change),
    }
}

fn forced_kind(choice: StatusChoice) -> ForcedKind {
    match choice {
        StatusChoice::Available => ForcedKind::Available,
        StatusChoice::Busy => ForcedKind::Busy,
        StatusChoice::Dnd => ForcedKind::DoNotDisturb,
        StatusChoice::Brb => ForcedKind::BeRightBack,
        StatusChoice::Away => ForcedKind::Away,
        StatusChoice::Offline => ForcedKind::Offline,
    }
}

fn ends_at(change: &StatusChange) -> Option<DateTime<Utc>> {
    let seconds = i64::try_from(change.for_seconds?).ok()?;
    Some(Utc::now() + chrono::Duration::seconds(seconds))
}

fn status_detail(change: &StatusChange) -> String {
    let place = change.at_office.map(|office| {
        tr(if office {
            "status_menu.office"
        } else {
            "status_menu.remote"
        })
    });
    [
        change.availability.map(|it| choice_label(forced_kind(it))),
        change.message.clone(),
        place,
        ends_at(change).map(|end| until_label(end, &chrono::Local::now())),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n")
}

fn moment_label(moment: chrono::DateTime<chrono::Utc>) -> String {
    let moment = moment.with_timezone(&chrono::Local);
    format!(
        "{} {}",
        app_base::format::weekday_date_label(moment.date_naive()),
        app_base::format::clock_label(&moment)
    )
}

/// The meeting as it is, then what will be new in it.
fn edit_detail(edit: &mcp::MeetingEdit) -> String {
    let line = |label: &str, value: &str| format!("{}: {value}", tr(label));
    let mut lines = vec![meeting_detail(&edit.meeting.title, edit.meeting.start, [])];
    lines.extend((edit.title.as_ref()).map(|title| line("calls.meeting.title_label", title)));
    if let Some((start, end)) = edit.time {
        lines.push(line("calls.meeting.start", &moment_label(start)));
        lines.push(line("calls.meeting.end", &moment_label(end)));
    }
    lines.extend((edit.location.as_ref()).map(|place| line("calls.meeting.location", place)));
    if !edit.invite.is_empty() {
        lines.push(line("calls.meeting.people", &edit.invite.join(", ")));
    }
    lines.extend((edit.description.as_ref()).map(|text| line("calls.meeting.details", text)));
    lines.join("\n")
}

fn meeting_detail<const COUNT: usize>(
    title: &str,
    start: chrono::DateTime<chrono::Utc>,
    more: [String; COUNT],
) -> String {
    let mut lines = vec![title.to_owned(), moment_label(start)];
    lines.extend(more.into_iter().filter(|line| !line.is_empty()));
    lines.join("\n")
}

fn absence_detail(change: &AbsenceChange) -> String {
    let mut lines = vec![change.reply.clone()];
    if let Some(external) = &change.external_reply {
        lines.push(format!("{}: {external}", tr("out_of_office.outside_org")));
    }
    if change.window.is_some() {
        let settings = with_absence(OutOfOfficeSettings::default_at(Utc::now()), Some(change));
        lines.push(summary_label(Some(&settings)));
    }
    lines.join("\n")
}

/// None turns the replies off and keeps their texts, as the switch in Settings does.
fn with_absence(
    mut settings: OutOfOfficeSettings,
    change: Option<&AbsenceChange>,
) -> OutOfOfficeSettings {
    settings.enabled = change.is_some();
    let Some(change) = change else {
        return settings;
    };
    settings.internal_message = change.reply.clone();
    settings.send_outside_org = change.external_reply.is_some();
    if let Some(external) = &change.external_reply {
        settings.external_message = external.clone();
    }
    settings.scheduled = change.window.is_some();
    settings.raw_start = None;
    settings.raw_end = None;
    settings.start_unresolved = false;
    settings.end_unresolved = false;
    if let Some((start, end)) = change.window {
        settings.start = start;
        settings.end = end;
    }
    settings
}

/// Reads the settings first: Outlook may have changed them, and what is not asked for stays.
fn save_absence(
    app: &Entity<AppState>,
    change: Option<AbsenceChange>,
    cx: &mut App,
) -> Task<Result<(), String>> {
    let loading = app.update(cx, |state, cx| state.refresh_out_of_office(cx));
    let app = app.downgrade();
    let failed = || tr("out_of_office.save_failed");
    cx.spawn(async move |cx| {
        let loaded = loading.await.map_err(|_| failed())??;
        let settings = with_absence(loaded.settings, change.as_ref());
        let saving = app
            .update(cx, |state, cx| {
                state.save_out_of_office_checked(settings, loaded.snapshot, cx)
            })
            .map_err(|_| failed())?;
        let saved = saving.await.map_err(|_| failed())?;
        saved.map_err(|error| error.message())
    })
}

/// Sets each part in turn, so a failure names what Teams refused.
async fn set_status(engine: &Engine, change: Option<StatusChange>) -> teams_core::Result<()> {
    let Some(change) = change else {
        engine.set_own_availability(None).await?;
        engine.set_own_status_note(None).await?;
        return engine.set_own_work_location(None).await;
    };
    let expires_at = ends_at(&change);
    if let Some(choice) = change.availability {
        let kind = forced_kind(choice);
        let forced = ForcedAvailability { kind, expires_at };
        engine.set_own_availability(Some(forced)).await?;
    }
    if let Some(text) = change.message {
        let note = StatusNote {
            text,
            show_when_messaged: false,
            expires_at,
            mentions: Vec::new(),
        };
        engine.set_own_status_note(Some(note)).await?;
    }
    if let Some(office) = change.at_office {
        let kind = if office {
            WorkLocationKind::Office
        } else {
            WorkLocationKind::Remote
        };
        let today = end_of_day(&chrono::Local::now());
        engine.set_own_work_location(Some((kind, today))).await?;
    }
    Ok(())
}

/// The new name, or the people it is about.
pub fn detail(change: &ReviewedChange) -> Option<String> {
    match change {
        ReviewedChange::Rename(title) => Some(title.clone()),
        ReviewedChange::PinMessage { preview, .. } => Some(preview.clone()),
        // Teams took its text, so the time tells which one it is.
        ReviewedChange::RestoreMessage {
            sent_at, channel, ..
        } => {
            let lines = [
                channel.clone().unwrap_or_default(),
                moment_label(*sent_at),
                tr("sidebar.chat_message_deleted"),
            ];
            let lines = lines.into_iter().filter(|line| !line.is_empty());
            Some(lines.collect::<Vec<_>>().join("\n"))
        }
        ReviewedChange::DeleteRecording {
            name,
            start,
            channel,
            ..
        } => {
            let lines = [
                name.clone().unwrap_or_default(),
                channel.clone().unwrap_or_default(),
                moment_label(*start),
                tr("base.recap.delete_question"),
            ];
            let lines = lines.into_iter().filter(|line| !line.is_empty());
            Some(lines.collect::<Vec<_>>().join("\n"))
        }
        ReviewedChange::ClearHistory => Some(tr("chat_menu.remove_history_text")),
        ReviewedChange::NewChat { people, title } => {
            let names: Vec<&str> = people.iter().map(|person| person.name.as_str()).collect();
            let names = names.join(", ");
            Some(match title {
                Some(title) => format!("{title}\n{names}"),
                None => names,
            })
        }
        ReviewedChange::AddPeople(people) | ReviewedChange::RemovePeople(people) => {
            let names: Vec<&str> = people.iter().map(|person| person.name.as_str()).collect();
            Some(names.join(", "))
        }
        ReviewedChange::SetStatus(change) => Some(status_detail(change)),
        ReviewedChange::SetAbsence(change) => Some(absence_detail(change)),
        ReviewedChange::Respond(response) => Some(meeting_detail(
            &response.title,
            response.start,
            [response.comment.clone()],
        )),
        ReviewedChange::DeleteMeeting { meeting, .. } => {
            Some(meeting_detail(&meeting.title, meeting.start, []))
        }
        ReviewedChange::EditMeeting(edit) => Some(edit_detail(edit)),
        ReviewedChange::SetMeetingOptions { meeting, options } => {
            let mut lines = vec![meeting_detail(&meeting.title, meeting.start, [])];
            lines.extend(super::meeting_options::detail(options));
            Some(lines.join("\n"))
        }
        ReviewedChange::AddFiles { channel, files, .. } => {
            let size = |file: &mcp::ProposalFile| {
                app_base::format::file_size_label(file.bytes.len() as u64)
            };
            let lines = files
                .iter()
                .map(|file| format!("{} ({})", file.name, size(file)));
            Some(
                std::iter::once(channel.clone())
                    .chain(lines)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        }
        ReviewedChange::ForwardMeeting(forward) => {
            let people = tr_with("forward.to", &[("title", &forward.to.join(", "))]);
            Some(meeting_detail(
                &forward.meeting.title,
                forward.meeting.start,
                [people, forward.comment.clone()],
            ))
        }
        ReviewedChange::Leave
        | ReviewedChange::ResetStatus
        | ReviewedChange::ClearAbsence
        | ReviewedChange::Call { .. } => None,
        ReviewedChange::CallShare {
            call_title,
            source_title,
            screen,
            sound,
            ..
        } => Some(call_share_detail(call_title, source_title, *screen, *sound)),
        ReviewedChange::CallParticipants {
            call_title, action, ..
        } => Some(call_participants_detail(call_title, action)),
        ReviewedChange::CallAccept { call_title, .. } => {
            (!call_title.is_empty()).then(|| call_title.clone())
        }
        ReviewedChange::CallTransfer {
            call_title, target, ..
        } => {
            let title = (!call_title.is_empty()).then(|| call_title.as_str());
            let lines: Vec<&str> = title.into_iter().chain([target.name.as_str()]).collect();
            Some(lines.join("\n"))
        }
        ReviewedChange::CallReact {
            call_title,
            reaction,
            ..
        } => {
            let title = (!call_title.is_empty()).then(|| call_title.as_str());
            let reaction = tr(&format!("calls.reaction.{reaction}"));
            let lines: Vec<&str> = title.into_iter().chain([reaction.as_str()]).collect();
            Some(lines.join("\n"))
        }
        ReviewedChange::CallSet {
            call_title,
            background,
            ..
        } => {
            let lines = [call_title.clone()].into_iter().filter(|it| !it.is_empty());
            let lines = lines.chain(turned_on(change).into_iter().map(|key| match key {
                "calls.notice.unmute" => format!("{}: {}", tr("calls.prejoin.microphone"), tr(key)),
                "calls.chrome.background_none" | "calls.chrome.background_standard_blur" => {
                    format!("{}: {}", tr("calls.prejoin.background"), tr(key))
                }
                "calls.prejoin.background" => {
                    let name = match background.as_ref() {
                        Some(mcp::BackgroundTarget::Path(path)) => std::path::Path::new(path)
                            .file_name()
                            .and_then(|name| name.to_str()),
                        _ => None,
                    };
                    match name {
                        Some(name) => format!("{}: {name}", tr(key)),
                        None => tr(key),
                    }
                }
                _ => tr(key),
            }));
            Some(lines.collect::<Vec<_>>().join("\n"))
        }
        ReviewedChange::CallEnd { call_title, .. } => {
            (!call_title.is_empty()).then(|| call_title.clone())
        }
    }
}

/// As the Add people dialog says it.
pub fn note(change: &ReviewedChange) -> Option<String> {
    matches!(change, ReviewedChange::AddPeople(_)).then(|| tr("add_people.no_history"))
}

pub fn pending_in(store: &Arc<Store>, conversation_id: &str, cx: &App) -> Vec<ChangeProposal> {
    let Some(api) = of(store, cx) else {
        return Vec::new();
    };
    let mut pending = api.read(cx).hub.pending_changes();
    pending.retain(|proposal| proposal.conversation_id == conversation_id);
    pending
}

/// `app`: the home org, whose chats these are. `announced`: the open changes with their notices,
/// which go once the change is decided.
pub(super) fn announce(
    announced: &mut HashMap<String, Option<u64>>,
    pending: Vec<ChangeProposal>,
    app: Option<Entity<AppState>>,
    cx: &mut App,
) {
    let mut before = std::mem::take(announced);
    for proposal in pending {
        let notice = before.remove(&proposal.id).unwrap_or_else(|| {
            let app = app.as_ref()?;
            offer(app, &proposal, cx)
        });
        announced.insert(proposal.id, notice);
    }
    if let Some(app) = app {
        for notice in before.into_values().flatten() {
            app.update(cx, |state, cx| state.withdraw_notice(notice, cx));
        }
    }
}

/// Gives the id of the notice.
fn offer(app: &Entity<AppState>, proposal: &ChangeProposal, cx: &mut App) -> Option<u64> {
    let chat = Selection::Chat(proposal.conversation_id.clone());
    if proposal.change.is_personal() {
        let action = NoticeAction::new(&tr("agents.toast.review"), |_, cx| {
            cx.emit(AppEvent::ShowConversation)
        });
        let text = header(proposal);
        return super::notices::raise(app, text, Some(action), Some(OFFER_DURATION), cx);
    }
    let (text, action) = {
        let state = app.read(cx);
        if state.shown && state.selection.as_ref() == Some(&chat) {
            return None;
        }
        let title = (state.store.chat(&proposal.conversation_id).ok().flatten())
            .map(|chat| crate::app_state::chat_title(&chat))
            .unwrap_or_default();
        let text = format!("{} - {}", header(proposal), truncated(&title, TITLE_CHARS));
        let action = NoticeAction::new(&tr("agents.toast.review"), move |state, cx| {
            state.select(chat.clone(), cx)
        });
        (text, action)
    };
    super::notices::raise(app, text, Some(action), Some(OFFER_DURATION), cx)
}

pub fn header(proposal: &ChangeProposal) -> String {
    tr_with(
        "agent_api.proposes_change",
        &[
            ("agent", super::agent_label(proposal.agent.as_deref())),
            ("action", &action_label(&proposal.change)),
        ],
    )
}

pub fn discard(store: &Arc<Store>, proposal_id: &str, cx: &mut App) {
    let Some(hub) = of(store, cx).map(|api| api.read(cx).hub.clone()) else {
        return;
    };
    if hub.take_change(proposal_id).is_some() {
        hub.resolve_change(proposal_id, ChangeOutcome::Discarded, None);
    }
}

/// Makes the change in the account whose agent asked for it.
pub fn accept(store: &Arc<Store>, proposal_id: &str, cx: &mut App) {
    let (Some(api), Some(app)) = (of(store, cx), app_of(store, cx)) else {
        return;
    };
    let (hub, source) = {
        let api = api.read(cx);
        (api.hub.clone(), api.source.clone())
    };
    let waiting = hub.pending_changes();
    let in_call = (waiting.iter())
        .any(|waiting| waiting.id == proposal_id && waiting.change.is_about_a_call());
    let engine = app.update(cx, |state, cx| {
        // Says so itself when the app is read-only.
        let engine = state.chat_action_engine(cx);
        // A personal account has calls, but no engine for its chats.
        engine.or_else(|| (in_call && !state.mode.read_only).then_some(None))
    });
    let Some(engine) = engine else {
        return;
    };
    let Some(proposal) = hub.take_change(proposal_id) else {
        return;
    };
    let ChangeProposal {
        id,
        conversation_id,
        change,
        ..
    } = proposal;
    if !hub.policy().can_change(&change, &conversation_id) {
        hub.resolve_change(&id, ChangeOutcome::Discarded, None);
        return;
    }
    if let ReviewedChange::Call { video } = change {
        let started = app.update(cx, |state, cx| {
            state.call_chat_quietly(&conversation_id, video, cx)
        });
        let outcome = if started {
            ChangeOutcome::Done
        } else {
            ChangeOutcome::Failed
        };
        hub.resolve_change(&id, outcome, None);
        return;
    }
    if let ReviewedChange::CallShare {
        call_id,
        source_id,
        source_title,
        sound,
        ..
    } = change
    {
        let listed = app.read(cx).share_snapshot().map(|share| share.listed);
        app.read(cx).list_share_sources();
        cx.spawn(async move |cx| {
            // The window may have closed or changed while the card waited.
            for _ in 0..30 {
                let now = cx.update(|cx| {
                    let share = app.read(cx).share_snapshot()?;
                    Some((share.listed, share.portal))
                });
                if now.is_none_or(|(now, portal)| portal || Some(now) != listed) {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
            cx.update(|cx| {
                let shared = app.update(cx, |state, cx| {
                    let share = state.share_snapshot();
                    let fresh = share.is_some_and(|share| {
                        share.call_id == call_id && (share.portal || Some(share.listed) != listed)
                    });
                    let target = fresh
                        .then(|| state.share_target(&source_id, &source_title))
                        .flatten();
                    let Some(target) = target else {
                        return false;
                    };
                    state.start_share_once(target, sound, cx);
                    true
                });
                let (outcome, feedback) = if shared {
                    (ChangeOutcome::Done, None)
                } else {
                    super::notices::raise(&app, tr("calls.notice.card_outdated"), None, None, cx);
                    let feedback =
                        "the call, the screen or the window changed, or the call is on hold";
                    (ChangeOutcome::Stale, Some(feedback.to_owned()))
                };
                hub.resolve_change(&id, outcome, feedback);
            });
        })
        .detach();
        return;
    }
    if let ReviewedChange::CallParticipants {
        call_id, action, ..
    } = change
    {
        let applied = app.update(cx, |state, cx| {
            apply_call_participants(state, call_id, &action, cx)
        });
        let (outcome, feedback) = if applied {
            (ChangeOutcome::Done, None)
        } else {
            super::notices::raise(&app, tr("calls.notice.card_outdated"), None, None, cx);
            (
                ChangeOutcome::Stale,
                Some("the call or participants changed".to_owned()),
            )
        };
        hub.resolve_change(&id, outcome, feedback);
        return;
    }
    if let ReviewedChange::CallAccept { ring_id, video, .. } = change {
        let answer = app.update(cx, |state, cx| {
            state.accept_ringing_call_by_id(ring_id, video, cx)
        });
        let (outcome, feedback) = match answer {
            RingAnswer::Answered => (ChangeOutcome::Done, None),
            RingAnswer::Gone => {
                super::notices::raise(&app, tr("calls.notice.card_outdated"), None, None, cx);
                (
                    ChangeOutcome::Stale,
                    Some("the call no longer rings".to_owned()),
                )
            }
            RingAnswer::CannotNow => (
                ChangeOutcome::Failed,
                Some("the running call cannot make room for this call now".to_owned()),
            ),
        };
        hub.resolve_change(&id, outcome, feedback);
        return;
    }
    if let ReviewedChange::CallTransfer {
        call_id, target, ..
    } = change
    {
        let transferred = app.update(cx, |state, cx| {
            state.transfer_call_by_mri(call_id, &target.user_id, cx)
        });
        let (outcome, feedback) = if transferred {
            (ChangeOutcome::Done, None)
        } else {
            super::notices::raise(&app, tr("calls.notice.card_outdated"), None, None, cx);
            (
                ChangeOutcome::Stale,
                Some("the call or transfer target changed".to_owned()),
            )
        };
        hub.resolve_change(&id, outcome, feedback);
        return;
    }
    if let ReviewedChange::CallReact {
        call_id, reaction, ..
    } = change
    {
        let reacted = app.update(cx, |state, cx| {
            state.send_call_reaction_for_call(call_id, &reaction, cx)
        });
        let (outcome, feedback) = if reacted {
            (ChangeOutcome::Done, None)
        } else {
            super::notices::raise(&app, tr("calls.notice.card_outdated"), None, None, cx);
            (
                ChangeOutcome::Stale,
                Some("the call ended or changed".to_owned()),
            )
        };
        hub.resolve_change(&id, outcome, feedback);
        return;
    }
    if let ReviewedChange::CallSet {
        call_id,
        mic,
        camera,
        hand,
        hold,
        record,
        locked,
        background,
        ..
    } = change
    {
        let asked = TurnOn {
            mic,
            camera,
            hand,
            hold,
            record: record.map(|mode| {
                let is_only_transcribing = app.read(cx).call_switches().is_some_and(|switches| {
                    !switches.record.recording && switches.record.transcribing
                });
                match mode {
                    mcp::RecordMode::Off => {
                        state::call::RecordAction::Stop(if is_only_transcribing {
                            calling::StopScope::TranscriptionOnly
                        } else {
                            calling::StopScope::Both
                        })
                    }
                    mcp::RecordMode::Audio => {
                        state::call::RecordAction::Start(calling::RecordingKind::AudioOnly)
                    }
                    mcp::RecordMode::Video => {
                        state::call::RecordAction::Start(calling::RecordingKind::Video)
                    }
                    mcp::RecordMode::Transcript => {
                        state::call::RecordAction::Start(calling::RecordingKind::TranscriptOnly)
                    }
                }
            }),
            locked,
            background: background.map(background_pick),
        };
        let done = app.update(cx, |state, cx| state.turn_on_in_call(call_id, asked, cx));
        let (outcome, feedback) = if done {
            (ChangeOutcome::Done, None)
        } else {
            super::notices::raise(&app, tr("calls.notice.card_outdated"), None, None, cx);
            let feedback = "the call ended or cannot do this any more";
            (ChangeOutcome::Stale, Some(feedback.to_owned()))
        };
        hub.resolve_change(&id, outcome, feedback);
        return;
    }
    if let ReviewedChange::CallEnd { call_id, .. } = change {
        let done = app.update(cx, |state, cx| state.end_meeting_for_call(call_id, cx));
        let (outcome, feedback) = if done {
            (ChangeOutcome::Done, None)
        } else {
            super::notices::raise(&app, tr("calls.notice.card_outdated"), None, None, cx);
            let feedback = "the call ended or cannot do this any more";
            (ChangeOutcome::Stale, Some(feedback.to_owned()))
        };
        hub.resolve_change(&id, outcome, feedback);
        return;
    }
    let restored = match &change {
        ReviewedChange::RestoreMessage {
            conversation_id,
            message_id,
            ..
        } => Some((conversation_id.clone(), message_id.clone())),
        _ => None,
    };
    if let Some((conversation_id, message_id)) = &restored
        && !still_restorable(app.read(cx), conversation_id, message_id)
    {
        super::notices::raise(
            &app,
            state::restorable_deletes::restore_failed_notice(),
            None,
            None,
            cx,
        );
        let feedback = "the message is back already, or its 24 hours are over";
        hub.resolve_change(&id, ChangeOutcome::Stale, Some(feedback.to_owned()));
        return;
    }
    let Some(engine) = engine else {
        hub.resolve_change(&id, ChangeOutcome::Done, None);
        return;
    };
    // No second one, from "Undo" or another card, while this one is on its way.
    let restoring = restored.and_then(|(conversation_id, message_id)| {
        let deleted_at = app.update(cx, |state, _| {
            (state.restorable_deletes).forget(&state.store, &conversation_id, &message_id)
        })?;
        Some((conversation_id, message_id, deleted_at))
    });
    let label = action_label(&change);
    let leaves = change == ReviewedChange::Leave;
    let in_calendar = matches!(
        change,
        ReviewedChange::Respond(_)
            | ReviewedChange::DeleteMeeting { .. }
            | ReviewedChange::EditMeeting(_)
    );
    let absence = match &change {
        ReviewedChange::SetAbsence(change) => Some(Some(change.clone())),
        ReviewedChange::ClearAbsence => Some(None),
        _ => None,
    };
    let work = match absence {
        Some(absence) => save_absence(&app, absence, cx),
        None => run(source, engine, conversation_id.clone(), change, cx),
    };
    let app = app.downgrade();
    cx.spawn(async move |cx| match work.await {
        Ok(()) => {
            hub.resolve_change(&id, ChangeOutcome::Done, None);
            if leaves {
                app.update(cx, |state, cx| state.chat_left(&conversation_id, cx))
                    .ok();
            }
            if in_calendar {
                app.update(cx, |state, cx| state.refresh_calendar(cx)).ok();
            }
        }
        Err(reason) => {
            if let Some((conversation_id, message_id, deleted_at)) = restoring {
                app.update(cx, |state, _| {
                    (state.restorable_deletes).remember(
                        &state.store,
                        &conversation_id,
                        &message_id,
                        deleted_at,
                    )
                })
                .ok();
            }
            let text = format!("{label}: {reason}");
            hub.resolve_change(&id, ChangeOutcome::Failed, Some(reason));
            cx.update(|cx| {
                if let Some(app) = app.upgrade() {
                    super::notices::raise(&app, text, None, None, cx);
                }
            });
        }
    })
    .detach();
}

/// The user may have clicked "Undo" while the card waited.
fn still_restorable(state: &AppState, conversation_id: &str, message_id: &str) -> bool {
    let deleted = (state.store)
        .messages_by_id(conversation_id, &[message_id.to_owned()])
        .ok()
        .and_then(|mut found| found.remove(message_id))
        .is_some_and(|message| message.deleted);
    (state.restorable_deletes).can_undo(conversation_id, message_id, true, deleted)
}

fn run(
    source: Arc<AppSource>,
    engine: Arc<Engine>,
    conversation_id: String,
    change: ReviewedChange,
    cx: &mut App,
) -> Task<Result<(), String>> {
    let receiver = crate::runtime::spawn(async move {
        let status = match change {
            ReviewedChange::SetStatus(change) => Some(change),
            ReviewedChange::ResetStatus => None,
            change => return source.change_chat(&conversation_id, change).await,
        };
        (set_status(&engine, status).await)
            .map_err(|error| mcp::SourceError::Failed(error.to_string()))
    });
    cx.background_spawn(async move {
        match receiver.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(short_error(&error)),
            Err(error) => Err(short_error(&error)),
        }
    })
}

fn call_share_detail(call_title: &str, source_title: &str, screen: bool, sound: bool) -> String {
    let what = tr(if screen {
        "calls.chrome.share_entire_screen"
    } else {
        "calls.chrome.share_window"
    });
    // Where the system asks for the window, there is no title yet.
    let what = if source_title.is_empty() || source_title == what {
        what
    } else {
        format!("{what}: {source_title}")
    };
    let title = (!call_title.is_empty()).then(|| call_title.to_owned());
    let sound = sound.then(|| tr("calls.chrome.include_computer_sound"));
    let lines: Vec<String> = title.into_iter().chain([what]).chain(sound).collect();
    lines.join("\n")
}

fn mention_names(people: &[mcp::ProposalMention]) -> String {
    people
        .iter()
        .map(|person| person.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn call_participants_detail(call_title: &str, action: &CallParticipantAction) -> String {
    let (people, everyone) = match action {
        CallParticipantAction::Add { people }
        | CallParticipantAction::Remove { people }
        | CallParticipantAction::Deny { people } => (people, false),
        CallParticipantAction::Admit { people, everyone }
        | CallParticipantAction::Set {
            people, everyone, ..
        } => (people, *everyone),
    };
    let who = if everyone {
        tr("calls.options.choice.everyone")
    } else {
        mention_names(people)
    };
    let title = (!call_title.is_empty()).then(|| call_title.to_owned());
    let changes = (changes_of_participants(action).into_iter().map(tr)).collect::<Vec<_>>();
    let changes = (!changes.is_empty()).then(|| changes.join(", "));
    let lines: Vec<String> = title.into_iter().chain([who]).chain(changes).collect();
    lines.join("\n")
}

fn changes_of_participants(action: &CallParticipantAction) -> Vec<&'static str> {
    let CallParticipantAction::Set {
        muted,
        hand,
        spotlight,
        role,
        ..
    } = action
    else {
        return Vec::new();
    };
    let spotlight = spotlight.map(|on| {
        if on {
            "calls.organizer.spotlight"
        } else {
            "calls.organizer.stop_spotlight"
        }
    });
    let role = role.map(|role| match role {
        CallParticipantRole::Presenter => "calls.organizer.make_presenter",
        CallParticipantRole::Attendee => "calls.organizer.make_attendee",
    });
    let muted = (*muted == Some(true)).then_some("calls.organizer.mute");
    let hand = (*hand == Some(false)).then_some("calls.chrome.lower_hand");
    [muted, hand, spotlight, role]
        .into_iter()
        .flatten()
        .collect()
}

fn resolve_call_mri(
    tiles: &[state::call::model::Tile],
    id: &str,
    expected: TileState,
) -> Option<String> {
    tiles
        .iter()
        .find(|tile| {
            tile.state == expected && (tile.mri == id || tile.user_id.as_deref() == Some(id))
        })
        .map(|tile| tile.mri.clone())
}

fn apply_call_participants(
    state: &mut AppState,
    call_id: u64,
    action: &CallParticipantAction,
    cx: &mut Context<AppState>,
) -> bool {
    let Some(call) = state
        .call
        .as_ref()
        .filter(|call| call.id == call_id && !matches!(call.model.state, CallState::Ended { .. }))
    else {
        return false;
    };
    let model = &call.model;
    match action {
        CallParticipantAction::Add { people } => {
            // Each person added to a call of two would open a group of its own.
            if !state.can_invite_to(model)
                || people.is_empty()
                || people.len() > 1 && model.kind == CallKind::Direct
            {
                return false;
            }
            let candidates: Vec<TransferCandidate> = people
                .iter()
                .map(|person| {
                    let mri = if person.user_id.starts_with("8:") {
                        person.user_id.clone()
                    } else {
                        format!("8:orgid:{}", person.user_id)
                    };
                    let user_id = person
                        .user_id
                        .strip_prefix("8:orgid:")
                        .unwrap_or(&person.user_id)
                        .to_owned();
                    TransferCandidate {
                        mri,
                        name: person.name.clone(),
                        user_id: Some(user_id),
                        chat_id: String::new(),
                    }
                })
                .collect();
            let already_here = candidates.iter().any(|candidate| {
                model.tiles.iter().any(|tile| {
                    tile.state != TileState::Left
                        && (tile.mri == candidate.mri
                            || tile.user_id.as_deref() == candidate.user_id.as_deref())
                })
            });
            if already_here {
                return false;
            }
            for candidate in candidates {
                state.invite_call_person(candidate, cx);
            }
            true
        }
        CallParticipantAction::Remove { people } => {
            if !model.can_manage() || people.is_empty() {
                return false;
            }
            let mut mris = Vec::with_capacity(people.len());
            for person in people {
                let Some(mri) = resolve_call_mri(&model.tiles, &person.user_id, TileState::Present)
                else {
                    return false;
                };
                if model.own_mri.as_deref() == Some(mri.as_str()) {
                    return false;
                }
                mris.push(mri);
            }
            for mri in mris {
                state.remove_call_participant(mri, cx);
            }
            true
        }
        CallParticipantAction::Set {
            people,
            everyone,
            muted,
            hand,
            spotlight,
            role,
        } => {
            if (muted.is_some() || spotlight.is_some()) && !model.can_manage() {
                return false;
            }
            if spotlight.is_some() && !model.is_active() {
                return false;
            }
            if hand.is_some() && !model.can_lower_hands() {
                return false;
            }
            if role.is_some() && !model.organizes_meeting() {
                return false;
            }
            if *everyone {
                let others: Vec<(String, bool)> = model
                    .tiles
                    .iter()
                    .filter(|tile| {
                        tile.state == TileState::Present
                            && model.own_mri.as_deref() != Some(tile.mri.as_str())
                    })
                    .map(|tile| (tile.mri.clone(), tile.spotlight.is_some()))
                    .collect();
                if others.is_empty() {
                    return false;
                }
                // "Lower all hands" would lower the own one too.
                let raised: Vec<String> = (model.tiles.iter())
                    .filter(|tile| {
                        tile.state == TileState::Present
                            && tile.hand.is_some()
                            && model.own_mri.as_deref() != Some(tile.mri.as_str())
                    })
                    .map(|tile| tile.mri.clone())
                    .collect();
                if *muted == Some(true) {
                    state.mute_all_call(cx);
                }
                if *hand == Some(false) {
                    for mri in raised {
                        state.lower_call_hand(mri, cx);
                    }
                }
                for (mri, is_spotlit) in others {
                    if let Some(spot) = spotlight
                        && is_spotlit != *spot
                    {
                        state.toggle_call_spotlight(mri.clone(), cx);
                    }
                    if let Some(role) = role {
                        state.set_call_role(
                            mri,
                            match role {
                                CallParticipantRole::Presenter => MeetingRole::Presenter,
                                CallParticipantRole::Attendee => MeetingRole::Attendee,
                            },
                            cx,
                        );
                    }
                }
                return true;
            }
            if people.is_empty() {
                return false;
            }
            let mut targets = Vec::with_capacity(people.len());
            for person in people {
                let Some(mri) = resolve_call_mri(&model.tiles, &person.user_id, TileState::Present)
                else {
                    return false;
                };
                if muted.is_some() && model.own_mri.as_deref() == Some(mri.as_str()) {
                    return false;
                }
                if role.is_some() && !model.can_change_roles(&mri) {
                    return false;
                }
                let spotlit = model.is_spotlighted(&mri);
                targets.push((mri, spotlit));
            }
            for (mri, is_spotlit) in targets {
                if *muted == Some(true) {
                    state.mute_call_participant(mri.clone(), cx);
                }
                if *hand == Some(false) {
                    state.lower_call_hand(mri.clone(), cx);
                }
                if let Some(spot) = spotlight
                    && is_spotlit != *spot
                {
                    state.toggle_call_spotlight(mri.clone(), cx);
                }
                if let Some(role) = role {
                    state.set_call_role(
                        mri,
                        match role {
                            CallParticipantRole::Presenter => MeetingRole::Presenter,
                            CallParticipantRole::Attendee => MeetingRole::Attendee,
                        },
                        cx,
                    );
                }
            }
            true
        }
        CallParticipantAction::Admit { people, everyone } => {
            if !model.can_admit() {
                return false;
            }
            if *everyone {
                if model.lobby_guests().is_empty() {
                    return false;
                }
                state.admit_all_call_guests(cx);
                return true;
            }
            if people.is_empty() {
                return false;
            }
            let mut mris = Vec::with_capacity(people.len());
            for person in people {
                let Some(mri) = resolve_call_mri(&model.tiles, &person.user_id, TileState::InLobby)
                else {
                    return false;
                };
                mris.push(mri);
            }
            for mri in mris {
                state.admit_call_guest(mri, cx);
            }
            true
        }
        CallParticipantAction::Deny { people } => {
            if !model.can_admit() || people.is_empty() {
                return false;
            }
            let mut mris = Vec::with_capacity(people.len());
            for person in people {
                let Some(mri) = resolve_call_mri(&model.tiles, &person.user_id, TileState::InLobby)
                else {
                    return false;
                };
                mris.push(mri);
            }
            for mri in mris {
                state.deny_call_guest(mri, cx);
            }
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use mcp::{ProposalMention, ReviewedChange, StatusChange, StatusChoice};

    use super::{action_label, detail, with_absence};

    #[test]
    fn the_card_names_the_people_or_the_new_title() {
        let person = |name: &str| ProposalMention {
            user_id: name.to_lowercase(),
            name: name.to_owned(),
        };
        let add = ReviewedChange::AddPeople(vec![person("Ada"), person("Bob")]);
        assert_eq!(action_label(&add), "Add people");
        assert_eq!(detail(&add).as_deref(), Some("Ada, Bob"));
        let rename = ReviewedChange::Rename("Release 43".to_owned());
        assert_eq!(detail(&rename).as_deref(), Some("Release 43"));
        assert_eq!(detail(&ReviewedChange::Leave), None);
        let status = ReviewedChange::SetStatus(StatusChange {
            availability: Some(StatusChoice::Dnd),
            message: Some("Focus".to_owned()),
            at_office: Some(false),
            for_seconds: None,
        });
        assert_eq!(
            detail(&status).as_deref(),
            Some("Do not disturb\nFocus\nRemote")
        );
    }

    #[test]
    fn the_card_of_a_restored_message_names_its_channel_and_time() {
        let restore = |channel: Option<&str>| ReviewedChange::RestoreMessage {
            conversation_id: "19:a".to_owned(),
            message_id: "1".to_owned(),
            sent_at: chrono::Utc::now(),
            channel: channel.map(str::to_owned),
        };
        assert_eq!(action_label(&restore(None)), "Restore");
        let in_chat = detail(&restore(None)).unwrap();
        assert!(in_chat.ends_with("\nThis message was deleted"), "{in_chat}");
        assert_eq!(in_chat.lines().count(), 2);
        let in_channel = detail(&restore(Some("General"))).unwrap();
        assert!(in_channel.starts_with("General\n"), "{in_channel}");
    }

    #[test]
    fn the_card_of_a_deleted_recording_names_it_and_says_for_whom() {
        let change = ReviewedChange::DeleteRecording {
            conversation_id: "19:a".to_owned(),
            message_id: "1".to_owned(),
            url: "https://example.sharepoint.com/a".to_owned(),
            name: Some("Sprint review.mp4".to_owned()),
            start: chrono::Utc::now(),
            channel: None,
        };
        assert_eq!(action_label(&change), "Delete");
        let text = detail(&change).unwrap();
        assert!(text.starts_with("Sprint review.mp4\n"), "{text}");
        assert!(
            text.ends_with("\nDelete this recording for everyone?"),
            "{text}"
        );
    }

    #[test]
    fn an_absence_keeps_what_was_not_asked_for() {
        let now = chrono::Utc::now();
        let mut before = state::out_of_office::OutOfOfficeSettings::default_at(now);
        before.external_message = "old".to_owned();
        let window = Some((now, now + chrono::Duration::days(7)));
        let change = mcp::AbsenceChange {
            reply: "Away".to_owned(),
            external_reply: None,
            window,
        };
        let on = with_absence(before, Some(&change));
        assert!(on.enabled && on.scheduled && !on.send_outside_org);
        assert_eq!((on.start, on.end), window.unwrap());
        assert_eq!(on.external_message, "old");
        let off = with_absence(on, None);
        assert!(!off.enabled);
        assert_eq!(off.internal_message, "Away");
        let text = detail(&ReviewedChange::SetAbsence(change)).unwrap();
        assert!(text.starts_with("Away\n"), "{text}");
    }

    #[test]
    fn a_card_for_people_in_a_call_says_what_it_does() {
        use mcp::{CallParticipantAction, CallParticipantRole};
        let card = |muted, role| ReviewedChange::CallParticipants {
            call_id: 1,
            call_title: "Standup".to_owned(),
            action: CallParticipantAction::Set {
                people: Vec::new(),
                everyone: true,
                muted,
                hand: None,
                spotlight: None,
                role,
            },
        };
        let one = card(Some(true), None);
        assert_eq!(action_label(&one), "Mute");
        assert_eq!(detail(&one).unwrap(), "Standup\nEveryone\nMute");
        let two = card(Some(true), Some(CallParticipantRole::Attendee));
        assert_eq!(action_label(&two), "Save");
        assert!(detail(&two).unwrap().ends_with("Mute, Make attendee"));
    }

    #[gpui_kit::test]
    fn outdated_call_participant_card_does_nothing(cx: &mut gpui_kit::TestAppContext) {
        use calling::{CallCommand, CallState, CallUpdate, MeetingRole, RosterEntry, call_channel};
        use gpui_kit::AppContext as _;
        use state::app_state::{AppState, Mode};
        use state::call::{ActiveCall, CallModel};
        use std::sync::Arc;
        use store::Store;

        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let (handle, mut control) = call_channel();
        let mut model = CallModel::meeting("Standup", true);
        model.apply(CallUpdate::State(CallState::Connected {
            since: std::time::Instant::now(),
        }));
        model.own_mri = Some("8:orgid:me".to_owned());
        model.apply(CallUpdate::Roster(vec![
            RosterEntry {
                mri: "8:orgid:me".to_owned(),
                display_name: "Me".to_owned(),
                organizer: true,
                role: Some(MeetingRole::Organizer),
                ..Default::default()
            },
            RosterEntry {
                mri: "8:orgid:ada".to_owned(),
                display_name: "Ada".to_owned(),
                role: Some(MeetingRole::Attendee),
                ..Default::default()
            },
        ]));
        app.update(cx, |state, _| {
            state.call = Some(ActiveCall::new(
                41,
                model,
                handle.commands,
                None,
                handle.video,
            ));
        });

        let mute_ada = mcp::CallParticipantAction::Set {
            people: vec![mcp::ProposalMention {
                user_id: "8:orgid:ada".to_owned(),
                name: "Ada".to_owned(),
            }],
            everyone: false,
            muted: Some(true),
            hand: None,
            spotlight: None,
            role: None,
        };

        let rows = app.read_with(cx, |state, _| state.call_participants_snapshot().unwrap());
        let own: Vec<bool> = rows.participants.iter().map(|row| row.is_self).collect();
        assert_eq!(own, [true, false], "{:?}", rows.participants);

        // Wrong call_id (another call is active): must do nothing and return false.
        let wrong_call = app.update(cx, |state, cx| {
            super::apply_call_participants(state, 99, &mute_ada, cx)
        });
        assert!(!wrong_call);
        assert!(control.try_recv_command().is_none());

        // Right call_id, Ada present: must send MuteParticipant and return true.
        let ok = app.update(cx, |state, cx| {
            super::apply_call_participants(state, 41, &mute_ada, cx)
        });
        assert!(ok);
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::MuteParticipant {
                mri: "8:orgid:ada".to_owned()
            })
        );

        // Ada leaves the call: repeating the card must do nothing.
        app.update(cx, |state, _| {
            state
                .call
                .as_mut()
                .unwrap()
                .model
                .apply(CallUpdate::Roster(vec![RosterEntry {
                    mri: "8:orgid:me".to_owned(),
                    display_name: "Me".to_owned(),
                    organizer: true,
                    role: Some(MeetingRole::Organizer),
                    ..Default::default()
                }]));
        });
        let after_leave = app.update(cx, |state, cx| {
            super::apply_call_participants(state, 41, &mute_ada, cx)
        });
        assert!(!after_leave);
        assert!(control.try_recv_command().is_none());
    }

    #[test]
    fn a_card_for_a_share_names_the_window_and_the_sound() {
        let share = |title: &str, screen, sound| {
            detail(&ReviewedChange::CallShare {
                call_id: 1,
                call_title: "Standup".to_owned(),
                source_id: "window:7".to_owned(),
                source_title: title.to_owned(),
                screen,
                sound,
            })
            .unwrap()
        };
        assert_eq!(
            share("Editor", false, false),
            "Standup\nShare a window: Editor"
        );
        assert_eq!(
            share("", true, true),
            "Standup\nShare entire screen\nInclude computer sound"
        );
    }

    #[gpui_kit::test]
    fn transfer_and_react_cards_name_the_call_and_reject_stale_calls(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use calling::{CallState, CallUpdate, call_channel};
        use gpui_kit::AppContext as _;
        use state::app_state::{AppState, Mode};
        use state::call::{ActiveCall, CallModel};
        use std::sync::Arc;
        use store::Store;

        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let (handle, mut control) = call_channel();
        let mut model = CallModel::meeting("Standup", true);
        model.apply(CallUpdate::State(CallState::Connected {
            since: std::time::Instant::now(),
        }));
        app.update(cx, |state, _| {
            state.call = Some(ActiveCall::new(
                41,
                model,
                handle.commands,
                None,
                handle.video,
            ));
        });

        let transfer_detail = detail(&ReviewedChange::CallTransfer {
            call_id: 41,
            call_title: "Standup".to_owned(),
            target: ProposalMention {
                user_id: "8:orgid:ada".to_owned(),
                name: "Ada".to_owned(),
            },
        })
        .unwrap();
        assert_eq!(transfer_detail, "Standup\nAda");

        let react_detail = detail(&ReviewedChange::CallReact {
            call_id: 41,
            call_title: "Standup".to_owned(),
            reaction: "like".to_owned(),
        })
        .unwrap();
        assert_eq!(react_detail, "Standup\nLike");

        let set = |camera| ReviewedChange::CallSet {
            call_id: 41,
            call_title: "Standup".to_owned(),
            mic: true,
            camera,
            hand: false,
            hold: None,
            record: None,
            locked: None,
            background: None,
        };
        assert_eq!(action_label(&set(false)), "Unmute");
        assert_eq!(action_label(&set(true)), "Save");
        assert_eq!(
            detail(&set(true)).unwrap(),
            "Standup\nMicrophone: Unmute\nCamera on"
        );

        let record_and_lock = ReviewedChange::CallSet {
            call_id: 41,
            call_title: "Standup".to_owned(),
            mic: false,
            camera: false,
            hand: false,
            hold: None,
            record: Some(mcp::RecordMode::Video),
            locked: Some(true),
            background: Some(mcp::BackgroundTarget::Blur),
        };
        assert_eq!(action_label(&record_and_lock), "Save");
        assert_eq!(
            detail(&record_and_lock).unwrap(),
            "Standup\nStart recording\nLock meeting\nBackground: Standard blur"
        );

        let end_meeting = ReviewedChange::CallEnd {
            call_id: 41,
            call_title: "Standup".to_owned(),
        };
        assert_eq!(action_label(&end_meeting), "End meeting for everyone");
        assert_eq!(detail(&end_meeting).unwrap(), "Standup");

        // Wrong call_id must not transfer or react.
        let wrong_transfer = app.update(cx, |state, cx| {
            state.transfer_call_by_mri(99, "8:orgid:ada", cx)
        });
        assert!(!wrong_transfer);
        let wrong_react = app.update(cx, |state, cx| {
            state.send_call_reaction_for_call(99, "like", cx)
        });
        assert!(!wrong_react);
        assert!(control.try_recv_command().is_none());
    }
}
