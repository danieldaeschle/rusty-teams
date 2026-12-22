use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::*;

use super::shortcuts::{Group, english_display_keys, label_text, shortcuts_in};
use super::widgets::symbol;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};
use crate::window_corners::WindowCorners as _;

const CARD_WIDTH: f32 = 520.;
const CARD_RADIUS: f32 = 10.;
const CARD_PADDING: f32 = 16.;
const CARD_MARGIN: f32 = 32.;
const SECTION_GAP: f32 = 12.;
const ROW_GAP: f32 = 6.;
const BACKDROP_OPACITY: f32 = 0.55;
const CLOSE_SIZE: f32 = 28.;
const CARD_TAG: &str = "shortcuts-card";

pub enum ShortcutsDialogEvent {
    Close,
}

pub struct ShortcutsDialog {
    previous_focus: Option<WeakFocusHandle>,
    input: Entity<InputState>,
    scroll: ScrollHandle,
}

impl EventEmitter<ShortcutsDialogEvent> for ShortcutsDialog {}

impl ShortcutsDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let previous_focus = window.focused(cx).map(|handle| handle.downgrade());
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr("shortcuts.search")));
        cx.subscribe(&input, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                this.scroll.set_offset(Default::default());
                cx.notify();
            }
        })
        .detach();
        cx.observe_global_in::<crate::active_locale::ActiveLocale>(window, |this, window, cx| {
            this.input.update(cx, |input, cx| {
                input.set_placeholder(tr("shortcuts.search"), window, cx)
            });
            cx.notify();
        })
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        Self {
            previous_focus,
            input,
            scroll: ScrollHandle::new(),
        }
    }

    pub(super) fn previous_focus(&self) -> Option<FocusHandle> {
        self.previous_focus.as_ref()?.upgrade()
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key != "escape" {
            return;
        }
        cx.emit(ShortcutsDialogEvent::Close);
        cx.stop_propagation();
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .w_full()
            .items_center()
            .gap(px(SECTION_GAP))
            .child(
                div()
                    .flex_1()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr("shortcuts.title")),
            )
            .child(
                div()
                    .id("shortcuts-close")
                    .size(px(CLOSE_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ShortcutsDialogEvent::Close)))
                    .child(symbol("close", 16., theme::text_muted())),
            )
    }
}

fn key_chip(keys: String) -> Div {
    div()
        .flex_none()
        .px(px(8.))
        .py(px(2.))
        .rounded(px(6.))
        .bg(theme::popup_hover())
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(keys)
}

fn normalize_keys(keys: &str) -> String {
    keys.replace('⌘', "Cmd+")
        .replace('⇧', &format!("{}+", tr("shortcuts.key.shift")))
        .replace('⌥', "Alt+")
        .split_whitespace()
        .collect::<String>()
        .to_lowercase()
}

fn group_block(group: Group, query: &str, keys: &str) -> Option<Div> {
    let rows: Vec<_> = shortcuts_in(group)
        .filter_map(|shortcut| {
            let label = label_text(shortcut.label);
            let display = shortcut.display_keys();
            if !label.to_lowercase().contains(query)
                && !normalize_keys(&display).contains(keys)
                && !normalize_keys(&english_display_keys(shortcut.keys_for_platform()))
                    .contains(keys)
            {
                return None;
            }
            Some(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(SECTION_GAP))
                    .text_size(theme::text_label())
                    .flex_none()
                    .child(div().flex_1().min_w_0().child(label))
                    .child(key_chip(display)),
            )
        })
        .collect();
    if rows.is_empty() {
        return None;
    }
    Some(
        v_flex()
            .flex_none()
            .w_full()
            .gap(px(ROW_GAP))
            .child(
                div()
                    .text_size(theme::text_small())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_muted())
                    .child(group.title()),
            )
            .children(rows),
    )
}

impl Render for ShortcutsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let value = self.input.read(cx).value();
        let query = value.trim().to_lowercase();
        let keys = normalize_keys(&query);
        let groups: Vec<_> = Group::ALL
            .into_iter()
            .filter_map(|group| group_block(group, &query, &keys))
            .collect();
        let empty = groups.is_empty();
        div()
            .id("shortcuts-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .p(px(CARD_MARGIN))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("shortcuts-backdrop")
                    .window_corners(window, cx)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(black().opacity(BACKDROP_OPACITY))
                    .occlude()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ShortcutsDialogEvent::Close))),
            )
            .child(
                v_flex()
                    .id("shortcuts-card")
                    .debug_selector(|| CARD_TAG.into())
                    .w(px(CARD_WIDTH))
                    .max_w(relative(1.))
                    .h_full()
                    .p(px(CARD_PADDING))
                    .gap(px(SECTION_GAP))
                    .rounded(px(CARD_RADIUS))
                    .dialog_surface()
                    .text_color(theme::text())
                    .occlude()
                    .capture_key_down(cx.listener(Self::on_key_down))
                    .child(self.header(cx))
                    .child(Input::new(&self.input).cleanable(true))
                    .child(
                        v_flex()
                            .id("shortcuts-body")
                            .flex_1()
                            .min_h_0()
                            .gap(px(SECTION_GAP))
                            .overflow_y_scrollbar()
                            .track_scroll(&self.scroll)
                            .children(groups)
                            .children(empty.then(|| {
                                div()
                                    .text_color(theme::text_muted())
                                    .child(tr("shortcuts.empty"))
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{CARD_TAG, Group, ShortcutsDialog, group_block, normalize_keys};
    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt as _;

    #[test]
    fn keys_ignore_spacing_and_keep_punctuation() {
        assert_eq!(normalize_keys("Ctrl + Shift + K"), "ctrl+shift+k");
        assert_eq!(normalize_keys("⌘⇧K"), normalize_keys("Cmd+Shift+K"));
        assert_ne!(normalize_keys("Ctrl+."), normalize_keys("Ctrl+,"));
    }

    #[gpui_kit::test]
    fn search_matches_localized_and_english_key_names(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("fr");
        cx.update(gpui_kit::init);
        cx.update(|_| {
            for query in ["page préc.", "page up"] {
                assert!(group_block(Group::Navigation, query, &normalize_keys(query)).is_some());
            }
        });
    }

    #[gpui_kit::test]
    fn search_remembers_the_focused_field_without_keeping_it_alive(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let previous = cx.update(|cx| cx.focus_handle());
        let (dialog, cx) = cx.add_window_view(|window, cx| {
            window.focus(&previous, cx);
            ShortcutsDialog::new(window, cx)
        });
        cx.update(|window, cx| {
            assert!(!previous.is_focused(window));
            assert!(dialog.read(cx).previous_focus().as_ref() == Some(&previous));
            drop(previous);
            assert!(dialog.read(cx).previous_focus().is_none());
        });
    }

    #[gpui_kit::test]
    fn escape_closes_the_dialog_while_searching(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let (dialog, cx) = cx.add_window_view(ShortcutsDialog::new);
        let closed = std::rc::Rc::new(std::cell::Cell::new(false));
        let observed = closed.clone();
        cx.update(|window, cx| {
            cx.subscribe(&dialog, move |_, _: &super::ShortcutsDialogEvent, _| {
                observed.set(true)
            })
            .detach();
            window.draw(cx).clear(cx);
            window.input("raise", cx);
        });
        cx.update(|window, cx| window.press("escape", cx));
        assert!(closed.get());
    }

    #[gpui_kit::test]
    fn shortcut_search_filters_and_clears(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let (dialog, cx) = cx.add_window_view(ShortcutsDialog::new);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| window.input("raise", cx));
        cx.update(|window, cx| {
            let input = dialog.read(cx).input.clone();
            assert_eq!(input.read(cx).value(), "raise");
            assert!(group_block(Group::Calls, "raise", "raise").is_some());
            assert!(group_block(Group::Navigation, "raise", "raise").is_none());
            assert!(group_block(Group::Calls, "no match", "nomatch").is_none());
            input.update(cx, |field, cx| field.set_value("", window, cx));
            assert!(
                Group::ALL
                    .into_iter()
                    .all(|g| group_block(g, "", "").is_some())
            );
        });
    }

    // The rows are far taller than any window, so the card must fill the window height
    // and not shrink to its header (the scrollable body then has no height to show rows in).
    #[gpui_kit::test]
    fn the_dialog_card_has_room_for_the_shortcut_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(ShortcutsDialog::new);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let card = cx.debug_bounds(CARD_TAG).expect("the dialog card is drawn");
        let window_height = cx.update(|window, _| window.viewport_size().height);
        assert!(
            card.size.height > window_height / 2.,
            "the card shrank to {:?} in a window {:?} tall",
            card.size.height,
            window_height
        );
    }
}
