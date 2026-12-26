//! Changes of a group chat that the `teams` command asked for: they wait on a card in that chat.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use app_base::ui_locale::{tr, tr_with};
use gpui_kit::*;
use mcp::{ChangeOutcome, ChangeProposal, ChatChange, ConversationKind, TeamsSource};

use super::handle;
use crate::app_state::{AppHandle, AppState, Selection};
use crate::notice::{NoticeAction, short_error, truncated};

const OFFER_DURATION: Duration = Duration::from_secs(60);
const TITLE_CHARS: usize = 40;

pub fn action_label(change: &ChatChange) -> String {
    tr(match change {
        ChatChange::Rename(_) => "state.label.rename_group",
        ChatChange::AddPeople(_) => "state.label.add_people",
        ChatChange::RemovePeople(_) => "state.label.remove_from_chat",
        ChatChange::Leave => "state.label.leave_chat",
    })
}

/// The new name, or the people it is about.
pub fn detail(change: &ChatChange) -> Option<String> {
    match change {
        ChatChange::Rename(title) => Some(title.clone()),
        ChatChange::AddPeople(people) | ChatChange::RemovePeople(people) => {
            let names: Vec<&str> = people.iter().map(|person| person.name.as_str()).collect();
            Some(names.join(", "))
        }
        ChatChange::Leave => None,
    }
}

/// As the Add people dialog says it.
pub fn note(change: &ChatChange) -> Option<String> {
    matches!(change, ChatChange::AddPeople(_)).then(|| tr("add_people.no_history"))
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
    if !hub
        .policy()
        .can_manage(ConversationKind::Chat, &conversation_id)
    {
        hub.resolve_change(&id, ChangeOutcome::Discarded, None);
        return;
    }
    if engine.is_none() {
        hub.resolve_change(&id, ChangeOutcome::Done, None);
        return;
    }
    let label = action_label(&change);
    let leaves = change == ChatChange::Leave;
    let receiver = crate::runtime::spawn({
        let conversation_id = conversation_id.clone();
        async move { source.change_chat(&conversation_id, change).await }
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
    use mcp::{ChatChange, ProposalMention};

    use super::{action_label, detail};

    #[test]
    fn the_card_names_the_people_or_the_new_title() {
        let person = |name: &str| ProposalMention {
            user_id: name.to_lowercase(),
            name: name.to_owned(),
        };
        let add = ChatChange::AddPeople(vec![person("Ada"), person("Bob")]);
        assert_eq!(action_label(&add), "Add people");
        assert_eq!(detail(&add).as_deref(), Some("Ada, Bob"));
        let rename = ChatChange::Rename("Release 43".to_owned());
        assert_eq!(detail(&rename).as_deref(), Some("Release 43"));
        assert_eq!(detail(&ChatChange::Leave), None);
    }
}
