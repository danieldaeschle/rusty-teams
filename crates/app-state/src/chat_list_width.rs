//! The width of the chat list column, dragged by the user and the same in every org.

use std::path::PathBuf;

use app_base::app_settings::AppSettings;
use app_ui_kit::layout::{ISLAND_GAP, RAIL_WIDTH, SIDEBAR_WIDTH};
use gpui_kit::Context;

use crate::app_state::AppState;

pub const CHAT_LIST_MIN_WIDTH: f32 = 240.;
pub const CHAT_LIST_MAX_WIDTH: f32 = 520.;
/// The list gives way before the conversation gets narrower than this, down to its own minimum.
const MAIN_MIN_WIDTH: f32 = 360.;

#[derive(Debug, Default)]
pub struct ChatListWidth {
    /// What the user dragged; `None` is the default.
    chosen: Option<f32>,
    unsaved: bool,
    /// `None` in the demo, which must not touch the settings of the installed app.
    file: Option<PathBuf>,
}

impl ChatListWidth {
    pub fn load(file: Option<PathBuf>) -> Self {
        ChatListWidth {
            chosen: file
                .as_deref()
                .and_then(|path| AppSettings::load(path).chat_list_width),
            unsaved: false,
            file,
        }
    }

    /// The width on screen: the chosen one, narrower while the window has no room for it.
    pub fn shown(&self, window_width: f32) -> f32 {
        fit(self.chosen.unwrap_or(SIDEBAR_WIDTH), window_width)
    }
}

fn fit(width: f32, window_width: f32) -> f32 {
    let room = window_width - RAIL_WIDTH - 2. * ISLAND_GAP - MAIN_MIN_WIDTH;
    width
        .min(room)
        .clamp(CHAT_LIST_MIN_WIDTH, CHAT_LIST_MAX_WIDTH)
}

impl AppState {
    pub fn drag_chat_list_width(&mut self, width: f32, window_width: f32, cx: &mut Context<Self>) {
        let width = fit(width.round(), window_width);
        // Unchanged also means held back by a narrow window: the wider choice stays for later.
        if width != self.chat_list_width.shown(window_width) {
            self.chat_list_width.chosen = Some(width);
            self.chat_list_width.unsaved = true;
            cx.notify();
        }
    }

    pub fn reset_chat_list_width(&mut self, cx: &mut Context<Self>) {
        self.chat_list_width.chosen = None;
        self.chat_list_width.unsaved = true;
        self.save_chat_list_width();
        cx.notify();
    }

    /// Writes a dragged width. Does nothing when no drag changed it.
    pub fn save_chat_list_width(&mut self) {
        if !std::mem::take(&mut self.chat_list_width.unsaved) {
            return;
        }
        let chosen = self.chat_list_width.chosen;
        if let Some(file) = &self.chat_list_width.file
            && let Err(error) =
                AppSettings::update(file, |settings| settings.chat_list_width = chosen)
        {
            log::warn!("chat list width not saved: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};

    use super::*;
    use crate::app_state::Mode;

    #[test]
    fn the_list_keeps_its_limits_and_leaves_room_for_the_conversation() {
        assert_eq!(fit(SIDEBAR_WIDTH, 1280.), SIDEBAR_WIDTH);
        assert_eq!(fit(100., 1280.), CHAT_LIST_MIN_WIDTH);
        assert_eq!(fit(900., 1920.), CHAT_LIST_MAX_WIDTH);
        assert_eq!(fit(500., 900.), 900. - RAIL_WIDTH - 2. * ISLAND_GAP - 360.);
        assert_eq!(fit(500., 640.), CHAT_LIST_MIN_WIDTH);
    }

    #[test]
    fn a_saved_width_gives_way_to_a_narrow_window() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("app-settings.json");
        AppSettings::update(&file, |settings| settings.chat_list_width = Some(410.)).unwrap();
        let width = ChatListWidth::load(Some(file));
        assert_eq!(width.shown(1920.), 410.);
        assert_eq!(width.shown(700.), 268.);
        assert_eq!(ChatListWidth::load(None).shown(1920.), SIDEBAR_WIDTH);
    }

    #[gpui_kit::test]
    fn a_drag_and_a_reset_are_still_there_after_a_restart(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("app-settings.json");
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let restarted = || ChatListWidth::load(Some(file.clone())).shown(1920.);
        app.update(cx, |state, cx| {
            state.chat_list_width = ChatListWidth::load(Some(file.clone()));
            state.drag_chat_list_width(450., 1920., cx);
            state.save_chat_list_width();
            assert_eq!(restarted(), 450.);

            // A push against the limit of a narrow window is not a new choice.
            state.drag_chat_list_width(470., 700., cx);
            state.save_chat_list_width();
            assert_eq!(restarted(), 450.);

            state.reset_chat_list_width(cx);
            assert_eq!(restarted(), SIDEBAR_WIDTH);
        });
    }
}
