use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl as _, joined, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::call_view::side_panel;
use super::scroll_edge::with_top_edge;
use super::widgets::icon;
use crate::active_locale::localized_input;
use crate::app_state::AppState;
use crate::call::clock_label;
use crate::i18n::tr;
use crate::theme;

const TRANSCRIPT_SCROLL_DIVIDER: &str = "shell/islands/main/call-transcript/divider-scroll";
const SEARCH_HEIGHT: f32 = 34.;
const AT_BOTTOM_SLACK: f32 = 4.;

pub struct TranscriptPanel {
    app: Entity<AppState>,
    search: Entity<InputState>,
    scroll: ScrollHandle,
    follow: Follow,
    _subscriptions: Vec<Subscription>,
}

/// Whether the list stays on the newest line. A wheel step glides over several
/// frames, so the answer is taken anew until the list rests.
struct Follow {
    latest: bool,
    scrolling: bool,
    seen_offset: Pixels,
}

impl Follow {
    fn new() -> Self {
        Follow {
            latest: true,
            scrolling: false,
            seen_offset: px(0.),
        }
    }

    fn update(&mut self, offset: Pixels, reach: Pixels) {
        if self.scrolling {
            self.latest = f32::from(offset + reach) <= AT_BOTTOM_SLACK;
            self.scrolling = offset != self.seen_offset;
        }
        self.seen_offset = offset;
    }
}

impl TranscriptPanel {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = localized_input(|| tr("calls.transcript.search"), window, cx);
        let subscriptions = vec![
            cx.observe(&app, |_, _, cx| cx.notify()),
            cx.subscribe_in(&search, window, |_, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        TranscriptPanel {
            app,
            search,
            scroll: ScrollHandle::new(),
            follow: Follow::new(),
            _subscriptions: subscriptions,
        }
    }

    fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        self.follow = Follow::new();
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    fn jump_chip(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("call-transcript-jump")
            .absolute()
            .bottom(px(12.))
            .left_0()
            .right_0()
            .flex()
            .justify_center()
            .child(
                h_flex()
                    .id("call-transcript-jump-chip")
                    .h(px(28.))
                    .px(px(12.))
                    .gap(px(6.))
                    .items_center()
                    .rounded_full()
                    .bg(theme::accent())
                    .text_color(theme::white())
                    .text_size(theme::text_small())
                    .font_weight(FontWeight::SEMIBOLD)
                    .cursor_pointer()
                    .child(icon(IconName::ArrowDown, 13., theme::white()))
                    .tab_stop_with_ring_inside()
                    .button_named(tr("calls.transcript.jump_latest"))
                    .child(tr("calls.transcript.jump_latest"))
                    .on_press(cx.listener(|this, _, _, cx| this.jump_to_latest(cx))),
            )
    }
}

impl Render for TranscriptPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_read = window.is_a11y_active();
        self.follow
            .update(self.scroll.offset().y, self.scroll.max_offset().y);
        if self.follow.latest {
            self.scroll.scroll_to_bottom();
        }
        let query = self.search.read(cx).value().to_string();
        let state = self.app.read(cx);
        let transcript = state.call.as_ref().map(|call| &call.model.transcript);
        let empty = transcript.is_none_or(|transcript| transcript.is_empty());
        let rows: Vec<AnyElement> = transcript
            .map(|transcript| transcript.filtered_rows(&query))
            .unwrap_or_default()
            .into_iter()
            .map(|(row, entry)| {
                let time = clock_label(entry.offset);
                v_flex()
                    .id(("transcript", row))
                    .when(is_read, |line| {
                        let words = [&entry.speaker, &time, &entry.text];
                        line.text_reading(joined(words.map(String::clone)))
                    })
                    .gap(px(2.))
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .items_baseline()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(theme::text_label())
                                    .font_weight(FontWeight::BOLD)
                                    .child(entry.speaker.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(theme::text_caption())
                                    .text_color(theme::text_muted())
                                    .child(time),
                            ),
                    )
                    .child(
                        div()
                            .text_size(theme::text_label())
                            .child(entry.text.clone()),
                    )
                    .into_any_element()
            })
            .collect();
        let hint = rows.is_empty().then(|| {
            if empty {
                tr("calls.transcript.empty")
            } else {
                tr("calls.transcript.no_match")
            }
        });
        let app = self.app.clone();
        let search = h_flex()
            .h(px(SEARCH_HEIGHT))
            .mx(px(12.))
            .px(px(10.))
            .gap(px(8.))
            .flex_none()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(theme::border())
            .child(icon(IconName::Search, 14., theme::text_muted()))
            .child(
                div()
                    .flex_1()
                    .child(Input::new(&self.search).appearance(false).bordered(false)),
            );
        let list = div()
            .id("call-transcript-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .track_scroll(&self.scroll)
            .on_scroll_wheel(cx.listener(|this, _, _, cx| {
                this.follow.scrolling = true;
                cx.notify();
            }))
            .child(
                v_flex()
                    .px(px(20.))
                    .py(px(12.))
                    .gap(px(12.))
                    .children(rows)
                    .children(hint.map(|text| {
                        read_text("hint", text)
                            .text_size(theme::text_label())
                            .text_color(theme::text_muted())
                    })),
            );
        let body = v_flex()
            .size_full()
            .min_h_0()
            .gap(px(8.))
            .child(search)
            .child(
                with_top_edge(list, &self.scroll, TRANSCRIPT_SCROLL_DIVIDER)
                    .when(!self.follow.latest, |area| area.child(self.jump_chip(cx))),
            );
        side_panel(
            "call-transcript-panel",
            tr("calls.transcript.title"),
            tr("calls.transcript.close"),
            move |cx| app.update(cx, |state, cx| state.close_call_transcript(cx)),
            body,
        )
        .debug_selector(|| "shell/islands/main/call-transcript".into())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use app_base::ui_locale::LocalePreference;
    use gpui_kit::{AppContext as _, Empty, TestAppContext, px};
    use store::Store;

    use super::{AppState, Follow, TranscriptPanel};
    use crate::app_state::Mode;

    const REACH: f32 = 400.;

    /// One wheel event, then the list drawn at each distance from its end.
    fn wheel(follow: &mut Follow, distances: &[f32]) {
        follow.scrolling = true;
        for distance in distances {
            follow.update(px(distance - REACH), px(REACH));
        }
    }

    #[gpui_kit::test]
    fn the_search_box_follows_the_language(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
        let (_, cx) = cx.add_window_view(|_, _| Empty);
        let panel = cx.update(|window, cx| cx.new(|cx| TranscriptPanel::new(app, window, cx)));
        let mut shown_in = |language| {
            cx.update(|_, cx| {
                crate::active_locale::set_preference(LocalePreference::Fixed(language), &store, cx)
            });
            cx.update(|_, cx| {
                let search = panel.read(cx).search.read(cx);
                search.presentation().placeholder().to_string()
            })
        };
        assert_eq!(shown_in("de"), "Im Transkript suchen");
        assert_eq!(shown_in("en"), "Search transcript");
    }

    #[test]
    fn a_glide_back_to_the_end_follows_again() {
        let mut follow = Follow::new();
        wheel(&mut follow, &[20., 50., 60., 60.]);
        assert!(!follow.latest);
        wheel(&mut follow, &[40., 10., 0., 0.]);
        assert!(follow.latest);
    }

    #[test]
    fn new_lines_below_do_not_count_as_scrolling() {
        let mut follow = Follow::new();
        wheel(&mut follow, &[60., 60.]);
        follow.update(px(60. - REACH), px(REACH + 80.));
        assert!(!follow.latest);
        let mut resting = Follow::new();
        resting.update(px(-REACH), px(REACH + 80.));
        assert!(resting.latest);
    }
}
