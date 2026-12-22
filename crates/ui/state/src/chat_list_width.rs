//! The width of the chat list column, dragged by the user. Like the theme, it is kept in the
//! org's local database, so sign-out removes it with the rest of the org's data.

use app_ui_kit::layout::{ISLAND_GAP, SIDEBAR_WIDTH, rail_collapsed, rail_space};
use gpui_kit::Context;
use store::Store;

use crate::app_state::AppState;

pub const CHAT_LIST_MIN_WIDTH: f32 = 240.;
/// The floor once the rail has folded away in a narrow window, where every pixel goes to the conversation.
pub const CHAT_LIST_NARROW_MIN_WIDTH: f32 = 200.;
pub const CHAT_LIST_MAX_WIDTH: f32 = 520.;
/// The list gives way before the conversation gets narrower than this, down to its own minimum.
const MAIN_MIN_WIDTH: f32 = 360.;
const META_CHAT_LIST_WIDTH: &str = "ui.chat_list_width";

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct ChatListWidth {
    /// What the user dragged; `None` is the default.
    chosen: Option<f32>,
}

impl ChatListWidth {
    pub fn load(store: &Store) -> Self {
        let chosen = store
            .meta(META_CHAT_LIST_WIDTH)
            .ok()
            .flatten()
            .and_then(|value| value.parse::<f32>().ok())
            .filter(|width| width.is_finite());
        ChatListWidth { chosen }
    }

    /// The width on screen: the chosen one, narrower while the window has no room for it.
    pub fn shown(&self, window_width: f32) -> f32 {
        fit(self.chosen.unwrap_or(SIDEBAR_WIDTH), window_width)
    }

    /// The width after the pointer moved to `width` during a drag that started at `start`.
    /// A push against the limit of a narrow window is not a new choice: the wider width the
    /// drag started with stays for a wider window later.
    pub fn dragged(start: ChatListWidth, width: f32, window_width: f32) -> ChatListWidth {
        let wanted = width
            .round()
            .clamp(min_width(window_width), CHAT_LIST_MAX_WIDTH);
        let shown = fit(wanted, window_width);
        let limit = fit(CHAT_LIST_MAX_WIDTH, window_width);
        let started = start.chosen.unwrap_or(SIDEBAR_WIDTH);
        let chosen = if shown == limit && started > shown {
            start.chosen
        } else {
            Some(shown)
        };
        ChatListWidth { chosen }
    }
}

fn fit(width: f32, window_width: f32) -> f32 {
    let room = window_width - rail_space(window_width) - 2. * ISLAND_GAP - MAIN_MIN_WIDTH;
    width
        .min(room)
        .clamp(min_width(window_width), CHAT_LIST_MAX_WIDTH)
}

fn min_width(window_width: f32) -> f32 {
    if rail_collapsed(window_width) {
        CHAT_LIST_NARROW_MIN_WIDTH
    } else {
        CHAT_LIST_MIN_WIDTH
    }
}

impl AppState {
    /// Keeps a width at the end of a drag, or the default after a double click.
    pub fn set_chat_list_width(&mut self, width: ChatListWidth, cx: &mut Context<Self>) {
        if width == self.chat_list_width {
            return;
        }
        self.chat_list_width = width;
        let value = width
            .chosen
            .map(|width| width.to_string())
            .unwrap_or_default();
        if let Err(error) = self.store.set_meta(META_CHAT_LIST_WIDTH, &value) {
            self.diagnostics
                .record_debug(format!("warn state: chat list width not saved: {error}"));
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};

    use super::*;
    use crate::app_state::Mode;
    use app_ui_kit::layout::{RAIL_COLLAPSE_WIDTH, RAIL_WIDTH};

    #[test]
    fn the_list_keeps_its_limits_and_leaves_room_for_the_conversation() {
        assert_eq!(fit(SIDEBAR_WIDTH, 1280.), SIDEBAR_WIDTH);
        assert_eq!(fit(100., 1280.), CHAT_LIST_MIN_WIDTH);
        assert_eq!(fit(900., 1920.), CHAT_LIST_MAX_WIDTH);
        assert_eq!(fit(500., 900.), 900. - RAIL_WIDTH - 2. * ISLAND_GAP - 360.);
        // The rail has folded away at 640, so the list gets its room.
        assert_eq!(fit(500., 640.), 640. - ISLAND_GAP - 2. * ISLAND_GAP - 360.);
        assert_eq!(fit(100., 640.), CHAT_LIST_NARROW_MIN_WIDTH);
        // The lower floor starts where the rail folds, not before.
        assert_eq!(fit(100., RAIL_COLLAPSE_WIDTH), CHAT_LIST_MIN_WIDTH);
        assert_eq!(
            fit(100., RAIL_COLLAPSE_WIDTH - 1.),
            CHAT_LIST_NARROW_MIN_WIDTH
        );
    }

    #[test]
    fn a_narrow_window_holds_the_list_back_without_changing_the_choice() {
        let start = ChatListWidth { chosen: Some(450.) };
        assert_eq!(start.shown(1920.), 450.);
        assert_eq!(
            start.shown(RAIL_COLLAPSE_WIDTH),
            RAIL_COLLAPSE_WIDTH - RAIL_WIDTH - 2. * ISLAND_GAP - 360.
        );
        assert_eq!(start.shown(700.), 322.);
        // Narrower and back to the limit within one drag keeps the wider width.
        let narrower = ChatListWidth::dragged(start, 250., 700.);
        assert_eq!(narrower.chosen, Some(250.));
        assert_eq!(ChatListWidth::dragged(start, 600., 700.), start);
        assert_eq!(ChatListWidth::dragged(start, 322., 700.), start);
        // From the default in a narrow window, pushing wider keeps the default.
        let default = ChatListWidth::default();
        assert_eq!(ChatListWidth::dragged(default, 600., 600.), default);
        // In a wide window the drag is the new choice.
        assert_eq!(
            ChatListWidth::dragged(start, 300.4, 1920.).chosen,
            Some(300.)
        );
    }

    #[gpui_kit::test]
    fn a_drag_and_a_reset_are_still_there_after_a_restart(cx: &mut TestAppContext) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        let restarted = || ChatListWidth::load(&store).shown(1920.);
        assert_eq!(restarted(), SIDEBAR_WIDTH);
        app.update(cx, |state, cx| {
            state.set_chat_list_width(ChatListWidth { chosen: Some(450.) }, cx);
            assert_eq!(restarted(), 450.);
            state.set_chat_list_width(ChatListWidth::default(), cx);
            assert_eq!(restarted(), SIDEBAR_WIDTH);
        });
    }
}
