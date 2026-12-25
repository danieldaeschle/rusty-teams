use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::*;

use super::custom_keys::{self, KeyProblem};
use super::shortcuts::{
    Group, Shortcut, display_keys, english_display_keys, label_text, shortcuts_in,
};
use super::widgets::symbol;
use crate::i18n::{tr, tr_with};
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
const EDIT_SIZE: f32 = 24.;
const CARD_TAG: &str = "shortcuts-card";
const KEY_FIELD_TAG: &str = "shortcuts-card/keys";
/// Keys that arrive on their own while the rest of a combination is still to come.
const MODIFIER_KEYS: &[&str] = &[
    "", "alt", "control", "ctrl", "function", "platform", "shift",
];

pub enum ShortcutsDialogEvent {
    Close,
}

pub struct ShortcutsDialog {
    previous_focus: Option<WeakFocusHandle>,
    input: Entity<InputState>,
    scroll: ScrollHandle,
    editor: Option<KeyEditor>,
}

/// The open row, where the next key combination is recorded.
struct KeyEditor {
    shortcut: &'static Shortcut,
    pressed: Option<Keystroke>,
    field: FocusHandle,
    /// Sees keys before any shortcut does, so pressing one here does not run it.
    _recorder: Subscription,
}

impl KeyEditor {
    fn problem(&self) -> Option<KeyProblem> {
        custom_keys::problem_of(self.pressed.as_ref()?)
    }

    fn in_use_by(&self) -> Vec<String> {
        self.pressed
            .iter()
            .flat_map(|keys| custom_keys::conflicts(self.shortcut, &keys.unparse()))
            .map(|other| label_text(other.label))
            .collect()
    }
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
            editor: None,
        }
    }

    fn edit(&mut self, shortcut: &'static Shortcut, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.focus_handle();
        window.focus(&field, cx);
        let (this, own_window) = (cx.weak_entity(), window.window_handle());
        let recorder = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != own_window {
                return;
            }
            let recorded = this.update(cx, |this, cx| {
                let recording = this
                    .editor
                    .as_ref()
                    .is_some_and(|editor| editor.field.is_focused(window));
                if recording {
                    this.record(&event.keystroke, window, cx);
                }
                recording
            });
            if recorded.unwrap_or(false) {
                cx.stop_propagation();
            }
        });
        self.editor = Some(KeyEditor {
            shortcut,
            pressed: None,
            field,
            _recorder: recorder,
        });
        cx.notify();
    }

    fn record(&mut self, keys: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &mut self.editor else {
            return;
        };
        let plain = !keys.modifiers.modified();
        match keys.key.as_str() {
            "escape" if plain => return self.close_editor(window, cx),
            "backspace" if plain => editor.pressed = None,
            key if MODIFIER_KEYS.contains(&key) => {}
            _ => {
                editor.pressed = Some(Keystroke {
                    key_char: None,
                    ..keys.clone()
                })
            }
        }
        cx.notify();
    }

    fn close_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self
            .editor
            .as_ref()
            .filter(|editor| editor.problem().is_none())
        else {
            return;
        };
        let Some(keys) = editor.pressed.as_ref().map(Keystroke::unparse) else {
            return;
        };
        let shortcut = editor.shortcut;
        with_store(cx, |store, cx| {
            custom_keys::assign(shortcut, Some(&keys), store, cx)
        });
        self.close_editor(window, cx);
    }

    fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shortcut) = self.editor.as_ref().map(|editor| editor.shortcut) else {
            return;
        };
        with_store(cx, |store, cx| {
            custom_keys::assign(shortcut, None, store, cx)
        });
        self.close_editor(window, cx);
    }

    fn row(&self, shortcut: &'static Shortcut, cx: &Context<Self>) -> Div {
        let group = SharedString::from(format!("shortcut-row-{}", shortcut.label));
        let keys = match shortcut.current_keys() {
            Some(keys) => display_keys(&keys),
            None => tr("shortcuts.not_set"),
        };
        let line = h_flex()
            .group(group.clone())
            .w_full()
            .items_center()
            .gap(px(ROW_GAP))
            .child(div().flex_1().min_w_0().child(label_text(shortcut.label)))
            .child(
                div()
                    .id(ElementId::Name(
                        format!("shortcut-edit-{}", shortcut.label).into(),
                    ))
                    .size(px(EDIT_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .opacity(0.)
                    .group_hover(group, |button| button.opacity(1.))
                    .hover(|button| button.bg(theme::popup_hover()))
                    .tooltip(|window, cx| Tooltip::new(tr("shortcuts.edit")).build(window, cx))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.edit(shortcut, window, cx)),
                    )
                    .child(symbol("edit", 14., theme::text_muted())),
            )
            .child(key_chip(keys));
        let editor = self
            .editor
            .as_ref()
            .filter(|editor| editor.shortcut.label == shortcut.label)
            .map(|editor| self.editor_box(editor, cx));
        v_flex()
            .w_full()
            .flex_none()
            .gap(px(ROW_GAP))
            .text_size(theme::text_label())
            .child(line)
            .children(editor)
    }

    fn editor_box(&self, editor: &KeyEditor, cx: &Context<Self>) -> Div {
        let problem = editor.problem();
        let used_by = editor.in_use_by();
        let hint = match problem {
            Some(KeyProblem::Reserved) => Some((tr("shortcuts.reserved"), theme::red())),
            Some(KeyProblem::NoModifier) => Some((tr("shortcuts.needs_modifier"), theme::red())),
            None if !used_by.is_empty() => Some((
                tr_with("shortcuts.in_use", &[("name", &used_by.join(", "))]),
                theme::amber(),
            )),
            None => None,
        };
        let (text, color) = match &editor.pressed {
            Some(keys) => (display_keys(&keys.unparse()), theme::text()),
            None => (tr("shortcuts.press_keys"), theme::text_muted()),
        };
        let field = editor.field.clone();
        v_flex()
            .w_full()
            .p(px(12.))
            .gap(px(8.))
            .rounded(px(8.))
            .bg(theme::surface_raised())
            .child(
                div()
                    .id("shortcut-keys")
                    .debug_selector(|| KEY_FIELD_TAG.into())
                    .track_focus(&editor.field)
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(theme::surface())
                    .text_color(color)
                    .on_click(move |_, window, cx| window.focus(&field, cx))
                    .child(text),
            )
            .children(hint.map(|(text, color)| {
                div()
                    .text_size(theme::text_small())
                    .text_color(color)
                    .child(text)
            }))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        Button::new("shortcut-save")
                            .primary()
                            .small()
                            .label(tr("common.save"))
                            .disabled(editor.pressed.is_none() || problem.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
                    )
                    .child(
                        Button::new("shortcut-cancel")
                            .small()
                            .label(tr("common.cancel"))
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_editor(window, cx)),
                            ),
                    )
                    .child(div().flex_1())
                    .children(custom_keys::is_custom(editor.shortcut.label).then(|| {
                        Button::new("shortcut-reset")
                            .ghost()
                            .small()
                            .label(tr("shortcuts.reset"))
                            .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx)))
                    })),
            )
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
            .children(custom_keys::any_custom().then(|| {
                Button::new("shortcuts-reset-all")
                    .ghost()
                    .small()
                    .label(tr("shortcuts.reset_all"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        with_store(cx, custom_keys::reset_all);
                        this.close_editor(window, cx);
                    }))
            }))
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

fn with_store(cx: &mut App, change: impl FnOnce(Option<&store::Store>, &mut App)) {
    let store = cx
        .try_global::<crate::app_state::AppHandle>()
        .map(|state| state.0.clone())
        .map(|state| state.read(cx).store.clone());
    change(store.as_deref(), cx);
}

fn matching(group: Group, query: &str, keys: &str) -> Vec<&'static Shortcut> {
    shortcuts_in(group)
        .filter(|shortcut| {
            let current = shortcut.current_keys().unwrap_or_default();
            label_text(shortcut.label).to_lowercase().contains(query)
                || normalize_keys(&display_keys(&current)).contains(keys)
                || normalize_keys(&english_display_keys(&current)).contains(keys)
        })
        .collect()
}

fn group_block(group: Group, rows: Vec<Div>) -> Div {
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
        .children(rows)
}

impl Render for ShortcutsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let value = self.input.read(cx).value();
        let query = value.trim().to_lowercase();
        let keys = normalize_keys(&query);
        let groups: Vec<_> = Group::ALL
            .into_iter()
            .map(|group| (group, matching(group, &query, &keys)))
            .filter(|(_, shortcuts)| !shortcuts.is_empty())
            .map(|(group, shortcuts)| {
                let rows = shortcuts
                    .into_iter()
                    .map(|shortcut| self.row(shortcut, cx))
                    .collect();
                group_block(group, rows)
            })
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
    use super::{CARD_TAG, Group, KEY_FIELD_TAG, ShortcutsDialog, matching, normalize_keys};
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
                assert!(!matching(Group::Navigation, query, &normalize_keys(query)).is_empty());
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
            assert_eq!(matching(Group::Calls, "raise", "raise").len(), 1);
            assert!(matching(Group::Navigation, "raise", "raise").is_empty());
            assert!(matching(Group::Calls, "no match", "nomatch").is_empty());
            input.update(cx, |field, cx| field.set_value("", window, cx));
            assert!(
                Group::ALL
                    .into_iter()
                    .all(|g| !matching(g, "", "").is_empty())
            );
        });
    }

    #[gpui_kit::test]
    fn a_recorded_combination_is_saved_and_does_not_run_while_recording(cx: &mut TestAppContext) {
        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        cx.update(crate::views::shell::bind_keys);
        let (dialog, cx) = cx.add_window_view(ShortcutsDialog::new);
        let raise = matching(Group::Calls, "raise", "raise")[0];
        let ran = std::rc::Rc::new(std::cell::Cell::new(false));
        let seen = ran.clone();
        cx.update(|window, cx| {
            cx.on_action(move |_: &crate::views::shortcuts::ToggleCallCamera, _| seen.set(true));
            dialog.update(cx, |dialog, cx| dialog.edit(raise, window, cx));
            window.draw(cx).clear(cx);
        });
        assert!(cx.debug_bounds(KEY_FIELD_TAG).is_some());
        cx.simulate_keystrokes("ctrl-c");
        cx.update(|_, cx| {
            let dialog = dialog.read(cx);
            let editor = dialog.editor.as_ref().unwrap();
            assert_eq!(editor.problem().is_some(), !cfg!(target_os = "macos"));
        });
        // The keys of the camera: taken over, not run.
        cx.simulate_keystrokes("ctrl-shift-o");
        assert!(!ran.get());
        cx.update(|window, cx| {
            dialog.update(cx, |dialog, cx| {
                assert_eq!(dialog.editor.as_ref().unwrap().in_use_by().len(), 1);
                dialog.save(window, cx);
                assert!(dialog.editor.is_none());
            });
        });
        assert_eq!(raise.current_keys().as_deref(), Some("ctrl-shift-o"));
        cx.update(|_, cx| crate::views::custom_keys::reset_all(None, cx));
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
