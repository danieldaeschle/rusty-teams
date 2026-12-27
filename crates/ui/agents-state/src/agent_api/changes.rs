//! Changes that others notice and the `teams` command asked for. Those of a group chat wait on a
//! card in that chat, those of the user (status, absence, invitations) on one above the chat list.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use app_base::ui_locale::{tr, tr_with};
use chrono::{DateTime, Utc};
use gpui_kit::*;
use mcp::{
    AbsenceChange, ChangeOutcome, ChangeProposal, MeetingAnswer, ReviewedChange, StatusChange,
    StatusChoice, TeamsSource,
};
use state::out_of_office::{OutOfOfficeSettings, summary_label};
use state::own_status::{choice_label, end_of_day, until_label};
use teams_core::{ForcedAvailability, ForcedKind, StatusNote, WorkLocationKind};

use super::handle;
use super::source::AppSource;
use crate::app_state::{AppEvent, AppHandle, AppState, Selection};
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
        ReviewedChange::TransferCall { .. } => "calls.chrome.transfer",
        ReviewedChange::ReactInCall { .. } => "calls.chrome.reactions",
        ReviewedChange::AddCallParticipants { .. } => "state.label.add_people",
        ReviewedChange::RemoveCallParticipants { .. } => "common.remove",
        ReviewedChange::SetCallParticipants { .. } => "calls.chrome.call_options",
        ReviewedChange::AdmitCallParticipants { .. } => "common.admit",
        ReviewedChange::DenyCallParticipants { .. } => "common.deny",
        ReviewedChange::StartCallShare { .. } => "calls.chrome.share",
    })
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
        ReviewedChange::TransferCall { person } => Some(person.name.clone()),
        ReviewedChange::ReactInCall { emoji } => Some(emoji.clone()),
        ReviewedChange::AddCallParticipants { people }
        | ReviewedChange::RemoveCallParticipants { people }
        | ReviewedChange::DenyCallParticipants { people } => {
            let names: Vec<&str> = people.iter().map(|person| person.name.as_str()).collect();
            Some(names.join(", "))
        }
        ReviewedChange::AdmitCallParticipants { people, everyone } => {
            if *everyone {
                Some("everyone".to_owned())
            } else {
                let names: Vec<&str> = people.iter().map(|person| person.name.as_str()).collect();
                Some(names.join(", "))
            }
        }
        ReviewedChange::SetCallParticipants {
            people,
            everyone,
            muted,
            hand_off,
            spotlight,
            role,
        } => {
            let target = if *everyone {
                "everyone".to_owned()
            } else {
                people
                    .iter()
                    .map(|person| person.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let mut parts = vec![target];
            if *muted {
                parts.push("muted".to_owned());
            }
            if *hand_off {
                parts.push("hand off".to_owned());
            }
            if let Some(on) = spotlight {
                parts.push(format!("spotlight {}", if *on { "on" } else { "off" }));
            }
            if let Some(role) = role {
                parts.push(format!("role {role}"));
            }
            Some(parts.join(" · "))
        }
        ReviewedChange::StartCallShare { name, sound, .. } => {
            if sound == &Some(true) {
                Some(format!("{name} (sound on)"))
            } else {
                Some(name.clone())
            }
        }
        ReviewedChange::Leave
        | ReviewedChange::ResetStatus
        | ReviewedChange::ClearAbsence
        | ReviewedChange::Call { .. } => None,
    }
}

/// As the Add people dialog says it.
pub fn note(change: &ReviewedChange) -> Option<String> {
    matches!(change, ReviewedChange::AddPeople(_)).then(|| tr("add_people.no_history"))
}

pub fn pending_in(conversation_id: &str, cx: &App) -> Vec<ChangeProposal> {
    let Some(api) = handle(cx) else {
        return Vec::new();
    };
    let mut pending = api.read(cx).hub.pending_changes();
    pending.retain(|proposal| proposal.conversation_id == conversation_id);
    pending
}

/// The home org, whose chats these are.
pub(super) fn home(cx: &App) -> Option<Entity<AppState>> {
    let store = handle(cx)?.read(cx).store.clone();
    let app = cx.try_global::<AppHandle>()?.0.clone();
    Arc::ptr_eq(&app.read(cx).store, &store).then_some(app)
}

pub(super) fn announce(
    announced: &mut HashSet<String>,
    pending: Vec<ChangeProposal>,
    cx: &mut App,
) {
    if let Some(app) = home(cx) {
        for proposal in pending.iter().filter(|it| !announced.contains(&it.id)) {
            offer(&app, proposal, cx);
        }
    }
    *announced = pending.into_iter().map(|proposal| proposal.id).collect();
}

fn offer(app: &Entity<AppState>, proposal: &ChangeProposal, cx: &mut App) {
    let chat = Selection::Chat(proposal.conversation_id.clone());
    if proposal.change.is_personal() {
        let action = NoticeAction::new(&tr("agents.toast.review"), |_, cx| {
            cx.emit(AppEvent::ShowConversation)
        });
        let text = header(proposal);
        app.update(cx, |state, cx| {
            state.raise_lasting_notice(OFFER_DURATION, text, action, cx)
        });
        return;
    }
    app.update(cx, |state, cx| {
        if state.selection.as_ref() == Some(&chat) {
            return;
        }
        let title = (state.store.chat(&proposal.conversation_id).ok().flatten())
            .map(|chat| crate::app_state::chat_title(&chat))
            .unwrap_or_default();
        let text = format!("{} - {}", header(proposal), truncated(&title, TITLE_CHARS));
        let action = NoticeAction::new(&tr("agents.toast.review"), move |state, cx| {
            state.select(chat.clone(), cx)
        });
        state.raise_lasting_notice(OFFER_DURATION, text, action, cx);
    });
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

pub fn discard(proposal_id: &str, cx: &mut App) {
    let Some(hub) = handle(cx).map(|api| api.read(cx).hub.clone()) else {
        return;
    };
    if hub.take_change(proposal_id).is_some() {
        hub.resolve_change(proposal_id, ChangeOutcome::Discarded, None);
    }
}

pub fn accept(proposal_id: &str, cx: &mut App) {
    let (Some(api), Some(app)) = (handle(cx), home(cx)) else {
        return;
    };
    // Says so itself when the app is read-only.
    let Some(engine) = app.update(cx, |state, cx| state.chat_action_engine(cx)) else {
        return;
    };
    let (hub, source) = {
        let api = api.read(cx);
        (api.hub.clone(), api.source.clone())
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
    if let Some(outcome) = apply_live_call_change(&app, &change, cx) {
        hub.resolve_change(&id, outcome, None);
        return;
    }
    let Some(engine) = engine else {
        hub.resolve_change(&id, ChangeOutcome::Done, None);
        return;
    };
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
            let text = format!("{label}: {reason}");
            hub.resolve_change(&id, ChangeOutcome::Failed, Some(reason));
            app.update(cx, |state, cx| state.raise_notice(text, None, cx))
                .ok();
        }
    })
    .detach();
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

fn apply_live_call_change(
    app: &Entity<AppState>,
    change: &ReviewedChange,
    cx: &mut App,
) -> Option<ChangeOutcome> {
    let outcome = match change {
        ReviewedChange::TransferCall { person } => app.update(cx, |state, cx| {
            if !state.can_transfer_call() {
                return ChangeOutcome::Failed;
            }
            let candidate = state.transfer_candidates().into_iter().find(|it| {
                it.user_id.as_deref() == Some(person.user_id.as_str()) || it.mri == person.user_id
            });
            let Some(candidate) = candidate else {
                return ChangeOutcome::Failed;
            };
            state.transfer_call_blind(candidate, cx);
            ChangeOutcome::Done
        }),
        ReviewedChange::ReactInCall { emoji } => app.update(cx, |state, cx| {
            let Some(reaction) = calling::Reaction::from_name(emoji) else {
                return ChangeOutcome::Failed;
            };
            let allowed = state
                .call
                .as_ref()
                .is_some_and(|call| call.model.is_active() && call.model.has_reaction_controls());
            if !allowed {
                return ChangeOutcome::Failed;
            }
            state.send_call_reaction(reaction, cx);
            ChangeOutcome::Done
        }),
        ReviewedChange::AddCallParticipants { people } => app.update(cx, |state, cx| {
            if !state
                .call
                .as_ref()
                .is_some_and(|call| call.model.can_invite())
            {
                return ChangeOutcome::Failed;
            }
            let candidates = state.invite_candidates();
            let chosen: Vec<_> = people
                .iter()
                .filter_map(|person| {
                    candidates
                        .iter()
                        .find(|it| {
                            it.user_id.as_deref() == Some(person.user_id.as_str())
                                || it.mri == person.user_id
                        })
                        .cloned()
                })
                .collect();
            if chosen.len() != people.len() {
                return ChangeOutcome::Failed;
            }
            for candidate in chosen {
                state.invite_call_person(candidate, cx);
            }
            ChangeOutcome::Done
        }),
        ReviewedChange::RemoveCallParticipants { people } => app.update(cx, |state, cx| {
            if !state
                .call
                .as_ref()
                .is_some_and(|call| call.model.can_manage())
            {
                return ChangeOutcome::Failed;
            }
            let mris = matching_mris(state, people);
            if mris.len() != people.len() {
                return ChangeOutcome::Failed;
            }
            for mri in mris {
                state.remove_call_participant(mri, cx);
            }
            ChangeOutcome::Done
        }),
        ReviewedChange::SetCallParticipants {
            people,
            everyone,
            muted,
            hand_off,
            spotlight,
            role,
        } => app.update(cx, |state, cx| {
            let Some(call) = state.call.as_ref() else {
                return ChangeOutcome::Failed;
            };
            if *everyone {
                if *muted && !call.model.can_manage() {
                    return ChangeOutcome::Failed;
                }
                if *hand_off && (!call.model.can_lower_hands() || !call.model.any_hand_raised()) {
                    return ChangeOutcome::Failed;
                }
                if *muted {
                    state.mute_all_call(cx);
                }
                if *hand_off {
                    state.lower_all_call_hands(cx);
                }
                return ChangeOutcome::Done;
            }
            let mris = matching_mris(state, people);
            if mris.len() != people.len() {
                return ChangeOutcome::Failed;
            }
            let parsed_role = role.as_deref().and_then(|value| match value {
                "presenter" => Some(calling::MeetingRole::Presenter),
                "attendee" => Some(calling::MeetingRole::Attendee),
                _ => None,
            });
            if (*muted || spotlight.is_some())
                && !(call.model.can_manage() && call.model.is_active())
            {
                return ChangeOutcome::Failed;
            }
            if *hand_off && !call.model.can_lower_hands() {
                return ChangeOutcome::Failed;
            }
            if parsed_role.is_some() && !mris.iter().all(|mri| call.model.can_change_roles(mri)) {
                return ChangeOutcome::Failed;
            }
            for mri in mris {
                if *muted {
                    state.mute_call_participant(mri.clone(), cx);
                }
                if *hand_off {
                    state.lower_call_hand(mri.clone(), cx);
                }
                if let Some(want_spotlight) = spotlight {
                    let is_now = state
                        .call
                        .as_ref()
                        .is_some_and(|call| call.model.is_spotlighted(&mri));
                    if is_now != *want_spotlight {
                        state.toggle_call_spotlight(mri.clone(), cx);
                    }
                }
                if let Some(role) = parsed_role {
                    state.set_call_role(mri, role, cx);
                }
            }
            ChangeOutcome::Done
        }),
        ReviewedChange::AdmitCallParticipants { people, everyone } => {
            app.update(cx, |state, cx| {
                let allowed = state.call.as_ref().is_some_and(|call| {
                    call.model.can_admit() && !call.model.lobby_guests().is_empty()
                });
                if !allowed {
                    return ChangeOutcome::Failed;
                }
                if *everyone {
                    state.admit_all_call_guests(cx);
                    return ChangeOutcome::Done;
                }
                let mris = matching_mris(state, people);
                if mris.len() != people.len() {
                    return ChangeOutcome::Failed;
                }
                for mri in mris {
                    state.admit_call_guest(mri, cx);
                }
                ChangeOutcome::Done
            })
        }
        ReviewedChange::DenyCallParticipants { people } => app.update(cx, |state, cx| {
            if !state
                .call
                .as_ref()
                .is_some_and(|call| call.model.can_admit())
            {
                return ChangeOutcome::Failed;
            }
            let mris = matching_mris(state, people);
            if mris.len() != people.len() {
                return ChangeOutcome::Failed;
            }
            for mri in mris {
                state.deny_call_guest(mri, cx);
            }
            ChangeOutcome::Done
        }),
        ReviewedChange::StartCallShare {
            source_id, sound, ..
        } => app.update(cx, |state, cx| {
            let source = state.call.as_ref().and_then(|call| {
                call.model
                    .share_sources
                    .iter()
                    .find(|it| it.id == *source_id)
                    .cloned()
            });
            let Some(source) = source else {
                return ChangeOutcome::Failed;
            };
            if let Some(on) = sound {
                state.set_call_share_sound(*on, cx);
            }
            state.start_call_share(source, cx);
            ChangeOutcome::Done
        }),
        _ => return None,
    };
    Some(outcome)
}

fn matching_mris(state: &AppState, people: &[mcp::ProposalMention]) -> Vec<String> {
    let Some(call) = state.call.as_ref() else {
        return Vec::new();
    };
    people
        .iter()
        .filter_map(|person| {
            call.model
                .tiles
                .iter()
                .find(|tile| {
                    tile.mri == person.user_id
                        || tile.user_id.as_deref() == Some(person.user_id.as_str())
                })
                .map(|tile| tile.mri.clone())
        })
        .collect()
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
    fn live_call_changes_have_valid_labels_and_details() {
        let bob = mcp::ProposalMention {
            user_id: "8:orgid:bob".to_owned(),
            name: "Bob".to_owned(),
        };
        let samples = [
            ReviewedChange::TransferCall {
                person: bob.clone(),
            },
            ReviewedChange::ReactInCall {
                emoji: "like".to_owned(),
            },
            ReviewedChange::AddCallParticipants {
                people: vec![bob.clone()],
            },
            ReviewedChange::RemoveCallParticipants {
                people: vec![bob.clone()],
            },
            ReviewedChange::SetCallParticipants {
                people: vec![bob.clone()],
                everyone: false,
                muted: true,
                hand_off: false,
                spotlight: Some(true),
                role: Some("presenter".to_owned()),
            },
            ReviewedChange::AdmitCallParticipants {
                people: vec![bob.clone()],
                everyone: false,
            },
            ReviewedChange::DenyCallParticipants { people: vec![bob] },
            ReviewedChange::StartCallShare {
                source_id: 1,
                name: "Screen 1".to_owned(),
                sound: Some(true),
            },
        ];
        for change in samples {
            let label = action_label(&change);
            assert!(!label.is_empty() && !label.contains('.'), "{label}");
            assert!(detail(&change).is_some());
        }
    }
}
