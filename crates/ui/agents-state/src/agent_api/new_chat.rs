use std::time::Duration;

use app_base::ui_locale::{tr, tr_with};
use gpui_kit::*;
use state::chat_actions::DraftRefused;

use crate::app_state::{AppHandle, AppState};
use crate::notice::{NoticeAction, truncated};

/// The draft exists only in its notice.
const OFFER_DURATION: Duration = Duration::from_secs(120);
const PEOPLE_CHARS: usize = 80;

/// Offers an agent's draft_new_chat in a notice. New chat opens only with its button: it takes the
/// keyboard, and the user may be writing somewhere else right now.
pub fn offer(draft: mcp::NewChatDraft, cx: &mut App) -> Result<(), Option<DraftRefused>> {
    let Some(handle) = cx.try_global::<AppHandle>() else {
        return Err(None);
    };
    let people: Vec<store::MemberRecord> = (draft.people.iter())
        .map(|person| store::MemberRecord {
            user_id: Some(person.user_id.clone()),
            display_name: person.name.clone(),
        })
        .collect();
    handle.0.clone().update(cx, |state, cx| {
        state.check_drafted_chat(&people).map_err(Some)?;
        show(draft, people, state, cx);
        Ok(())
    })
}

fn show(
    draft: mcp::NewChatDraft,
    people: Vec<store::MemberRecord>,
    state: &mut AppState,
    cx: &mut Context<AppState>,
) {
    let names: Vec<&str> = (draft.people.iter())
        .map(|person| person.name.as_str())
        .collect();
    let text = tr_with(
        "agent_api.proposes_new_chat",
        &[
            ("agent", super::agent_label(draft.agent.as_deref())),
            ("people", &truncated(&names.join(", "), PEOPLE_CHARS)),
        ],
    );
    let action = NoticeAction::new(&tr("common.open"), move |state, cx| {
        let (topic, text) = (draft.topic.clone(), draft.text.clone());
        let opened = state.start_drafted_chat(people.clone(), topic, text, cx);
        if opened == Err(DraftRefused::NewChatOpen) {
            // The offer stays until the user is done with the chat that is open.
            show(draft.clone(), people.clone(), state, cx);
            state.raise_notice(tr("proposal.composer_busy"), None, cx);
        }
    });
    state.raise_lasting_notice(OFFER_DURATION, text, action, cx);
}

/// What draft_new_chat tells the agent when the app did not open New chat. A chat the user has
/// not shared with agents is not named.
pub fn refusal(refused: Option<DraftRefused>, policy: &mcp::AgentPolicy) -> String {
    match refused {
        None => "rusty-teams is not ready to show the draft".to_owned(),
        Some(DraftRefused::ReadOnly) => "rusty-teams is read-only".to_owned(),
        Some(DraftRefused::NewChatOpen) => {
            "the user has the New chat screen open: ask them to send or close it first".to_owned()
        }
        Some(DraftRefused::ChatExists(chat_id))
            if policy.can_write(mcp::ConversationKind::Chat, &chat_id) =>
        {
            format!(
                "a chat with this person exists: use write_message with conversation_id {chat_id}"
            )
        }
        Some(DraftRefused::ChatExists(_)) => {
            "a chat with this person exists and the user has not allowed agents to write there"
                .to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext, TestAppContext};
    use state::chat_actions::DraftRefused;
    use store::Store;

    use super::offer;
    use crate::app_state::{AppHandle, AppState, Mode};

    #[gpui_kit::test]
    fn new_chat_opens_only_with_the_button_of_the_notice(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let draft = mcp::NewChatDraft {
            id: "1".into(),
            people: vec![mcp::DraftPerson {
                email: "ann@contoso.com".into(),
                user_id: "ann".into(),
                name: "Ann Example".into(),
            }],
            topic: None,
            text: "Hi".into(),
            agent: Some("claude".into()),
        };
        cx.update(|cx| {
            assert_eq!(offer(draft.clone(), cx), Err(None));
            cx.set_global(AppHandle(app.clone()));
            assert_eq!(offer(draft.clone(), cx), Ok(()));
        });
        app.update(cx, |state, cx| {
            assert!(!state.new_chat);
            assert!(state.notice.as_ref().unwrap().text.contains("Ann Example"));
            state.run_notice_action(cx);
            assert!(state.new_chat);
            assert_eq!(state.new_chat_start.text.as_deref(), Some("Hi"));
        });
        let second = cx.update(|cx| offer(draft, cx));
        assert_eq!(second, Err(Some(DraftRefused::NewChatOpen)));
    }
}
