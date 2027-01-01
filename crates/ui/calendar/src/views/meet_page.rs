//! The page "Meet" of a personal account.

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

use super::join_dialog::open_join_with_id;
use super::widgets::page_header;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;

pub const JOIN_TAG: &str = "meet/join-with-id";
const PADDING: f32 = 16.;

pub struct MeetPage {
    state: Entity<AppState>,
    focus: FocusHandle,
}

impl MeetPage {
    pub fn new(state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        MeetPage {
            state,
            focus: cx.focus_handle(),
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }
}

impl Render for MeetPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.clone();
        let join = Button::new("meet-join-with-id")
            .debug_selector(|| JOIN_TAG.into())
            .outline()
            .icon(IconName::Hash)
            .label(tr("meet.join_with_id"))
            .on_click(move |_, window, cx| open_join_with_id(state.clone(), window, cx));
        v_flex()
            .id("meet-page")
            .debug_selector(|| "shell/islands/main/meet".into())
            .group_named(tr("meet.title"))
            .track_focus(&self.focus)
            .size_full()
            .bg(theme::surface())
            .rounded(px(10.))
            .overflow_hidden()
            .child(page_header(&tr("meet.title")))
            .child(h_flex().px(px(PADDING)).child(join))
    }
}
