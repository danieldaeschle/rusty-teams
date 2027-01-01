//! The meetings of a chat that have a recap. One of them is a stop of the Tab key, and the arrow
//! keys go to the others.

use app_ui_kit::list_cursor::{RING_WIDTH, TabStop as _};
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::recap_tab::{RecapCommand, RecapRun};
use crate::theme;

pub const MEETINGS_TAG: &str = "recap-meetings";
const PADDING_X: f32 = 12.;
const PADDING_Y: f32 = 4.;

#[derive(Clone, Default)]
pub struct MeetingStops {
    meetings: Vec<(SharedString, FocusHandle)>,
}

impl MeetingStops {
    /// A meeting can go, so each keeps its own focus.
    pub fn follow<'a>(&mut self, meetings: impl Iterator<Item = &'a str>, cx: &mut App) {
        let mut before = std::mem::take(&mut self.meetings);
        self.meetings = meetings
            .map(
                |id| match before.iter().position(|(known, _)| known == id) {
                    Some(at) => before.swap_remove(at),
                    None => (SharedString::from(id.to_owned()), cx.focus_handle()),
                },
            )
            .collect();
    }

    fn focused(&self, window: &Window) -> Option<usize> {
        self.meetings
            .iter()
            .position(|(_, focus)| focus.is_focused(window))
    }

    fn target(&self, event: &KeyDownEvent, window: &Window) -> Option<FocusHandle> {
        let at = self.focused(window)?;
        if event.keystroke.modifiers.modified() {
            return None;
        }
        let to = match reading_key(&event.keystroke.key) {
            "left" | "up" => at.saturating_sub(1),
            "right" | "down" => (at + 1).min(self.meetings.len() - 1),
            _ => return None,
        };
        self.meetings.get(to).map(|(_, focus)| focus.clone())
    }

    /// The meetings are the first row of the page, which can be scrolled away.
    fn on_key(&self, event: &KeyDownEvent, page: &ScrollHandle, window: &mut Window, cx: &mut App) {
        if let Some(meeting) = self.target(event, window) {
            cx.stop_propagation();
            page.set_offset(Point::default());
            window.focus(&meeting, cx);
        }
    }

    pub fn render(
        &self,
        names: impl IntoIterator<Item = String>,
        chosen: usize,
        page: &ScrollHandle,
        window: &Window,
        run: &RecapRun,
    ) -> Stateful<Div> {
        let stop = self.focused(window).unwrap_or(chosen);
        let chips = self.meetings.iter().zip(names).enumerate();
        let (keys, page) = (self.clone(), page.clone());
        h_flex()
            .id(MEETINGS_TAG)
            .debug_selector(|| MEETINGS_TAG.into())
            .gap(px(6.))
            .flex_wrap()
            .on_key_down(move |event, window, cx| keys.on_key(event, &page, window, cx))
            .children(chips.map(|(index, ((_, focus), name))| {
                let run = run.clone();
                chip(index, name, index == chosen)
                    .track_focus(&focus.clone().tab_stop(index == stop))
                    .on_press(move |_, window, cx| run(RecapCommand::Occurrence(index), window, cx))
            }))
    }
}

fn chip(index: usize, name: String, is_chosen: bool) -> Stateful<Div> {
    div()
        .id(("recap-occurrence", index))
        .button_named(name.clone())
        .aria_toggled(Toggled::from(is_chosen))
        .px(px(PADDING_X - RING_WIDTH))
        .py(px(PADDING_Y - RING_WIDTH))
        .tab_stop_with_ring()
        .rounded_full()
        .cursor_pointer()
        .text_size(theme::text_small())
        .map(|chip| match is_chosen {
            true => chip
                .bg(theme::accent())
                .text_color(theme::on_accent())
                .ring_on_accent(),
            false => chip
                .bg(theme::surface_raised())
                .text_color(theme::text_soft()),
        })
        .child(name)
}
