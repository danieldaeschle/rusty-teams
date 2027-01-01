//! Notices about what an agent asks for. The user sees only the ones of the org in the window, and an
//! agent can belong to another account, or the window can show a guest org.

use std::time::Duration;

use gpui_kit::{App, Entity};

use crate::app_state::{AppEvent, AppHandle, AppState};
use crate::notice::NoticeAction;

/// Raises a notice of `home` and gives its id. While another org is in the window it stands there
/// too, with the account it is about, and its button brings `home` to the window first. When one of
/// the two goes, the other one goes too. `lasting`: how long a notice stays whose action exists
/// nowhere else.
pub fn raise(
    home: &Entity<AppState>,
    text: String,
    action: Option<NoticeAction>,
    lasting: Option<Duration>,
    cx: &mut App,
) -> Option<u64> {
    let elsewhere = (cx.try_global::<AppHandle>())
        .map(|window| window.0.clone())
        .filter(|window| window != home && !home.read(cx).shown);
    let own = home.update(cx, |state, cx| {
        raise_on(state, text.clone(), action.clone(), lasting, cx)
    });
    let Some(window) = elsewhere else {
        return own;
    };
    let account = home.read(cx).own_email.clone();
    let text = if account.is_empty() {
        text
    } else {
        format!("{text} ({account})")
    };
    let action = action.map(|action| {
        let home = home.clone();
        NoticeAction::new(&action.label.clone(), move |_, cx| {
            home.update(cx, |_, cx| cx.emit(AppEvent::ShowConversation));
            // The window gets the views of `home` only after a chain of events, and they have to be
            // there to hear what the action asks for.
            let (home, run) = (home.clone(), action.run.clone());
            cx.spawn(async move |_, cx| {
                cx.update(|cx| home.update(cx, |state, cx| run(state, cx)));
            })
            .detach();
        })
    });
    let in_window = window.update(cx, |state, cx| raise_on(state, text, action, lasting, cx));
    if let (Some(own), Some(in_window)) = (own, in_window) {
        home.update(cx, |state, _| state.copy_notice_is(&window, in_window));
        window.update(cx, |state, _| state.copy_notice_is(home, own));
    }
    own
}

/// Gives the id of the notice.
fn raise_on(
    state: &mut AppState,
    text: String,
    action: Option<NoticeAction>,
    lasting: Option<Duration>,
    cx: &mut gpui_kit::Context<AppState>,
) -> Option<u64> {
    match (lasting, action) {
        (Some(duration), Some(action)) => state.raise_lasting_notice(duration, text, action, cx),
        (_, action) => state.raise_notice(text, action, cx),
    }
    state.notice.as_ref().map(|notice| notice.id)
}
