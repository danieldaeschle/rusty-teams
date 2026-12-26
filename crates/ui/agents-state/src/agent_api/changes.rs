//! Changes that others notice and the `teams` command asked for. Those of a group chat wait on a
//! card in that chat, those of the own status on one above the chat list.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use app_base::ui_locale::{tr, tr_with};
use chrono::{DateTime, Utc};
use gpui_kit::*;
use mcp::{ChangeOutcome, ChangeProposal, ReviewedChange, StatusChange, StatusChoice, TeamsSource};
use state::own_status::{choice_label, end_of_day, until_label};
use teams_core::{ForcedAvailability, ForcedKind, StatusNote, WorkLocationKind};

use super::handle;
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
        ReviewedChange::SetStatus(_) => "state.label.status",
        ReviewedChange::ResetStatus => "status_menu.reset_status",
    })
}

pub fn button_label(change: &ReviewedChange) -> String {
    match change {
        ReviewedChange::SetStatus(_) => tr("common.save"),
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
        ReviewedChange::AddPeople(people) | ReviewedChange::RemovePeople(people) => {
            let names: Vec<&str> = people.iter().map(|person| person.name.as_str()).collect();
            Some(names.join(", "))
        }
        ReviewedChange::SetStatus(change) => Some(status_detail(change)),
        ReviewedChange::Leave | ReviewedChange::ResetStatus => None,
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
fn home(cx: &App) -> Option<Entity<AppState>> {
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
    if proposal.change.is_status() {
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
    let Some(engine) = engine else {
        hub.resolve_change(&id, ChangeOutcome::Done, None);
        return;
    };
    let label = action_label(&change);
    let leaves = change == ReviewedChange::Leave;
    let receiver = crate::runtime::spawn({
        let conversation_id = conversation_id.clone();
        async move {
            let status = match change {
                ReviewedChange::SetStatus(change) => Some(change),
                ReviewedChange::ResetStatus => None,
                change => return source.change_chat(&conversation_id, change).await,
            };
            (set_status(&engine, status).await)
                .map_err(|error| mcp::SourceError::Failed(error.to_string()))
        }
    });
    let app = app.downgrade();
    cx.spawn(async move |cx| {
        let result = match receiver.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(short_error(&error)),
            Err(error) => Err(short_error(&error)),
        };
        match result {
            Ok(()) => {
                hub.resolve_change(&id, ChangeOutcome::Done, None);
                if leaves {
                    app.update(cx, |state, cx| state.chat_left(&conversation_id, cx))
                        .ok();
                }
            }
            Err(reason) => {
                let text = format!("{label}: {reason}");
                hub.resolve_change(&id, ChangeOutcome::Failed, Some(reason));
                app.update(cx, |state, cx| state.raise_notice(text, None, cx))
                    .ok();
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use mcp::{ProposalMention, ReviewedChange, StatusChange, StatusChoice};

    use super::{action_label, detail};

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
}
