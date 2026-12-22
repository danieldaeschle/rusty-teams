use std::ops::Range;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::active_appearance;
use crate::app_state::AppState;
use crate::fuzzy;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::widgets::symbol;

const PANEL_WIDTH: f32 = 360.;
const PANEL_GAP: f32 = 4.;
const PANEL_RADIUS: f32 = 10.;
const WINDOW_MARGIN: f32 = 8.;
const LIST_MAX_HEIGHT: f32 = 240.;
const ROW_HEIGHT: f32 = 32.;
const ROW_RADIUS: f32 = 6.;
const CHECK_SIZE: f32 = 16.;

/// Which font the list is choosing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FontTarget {
    Interface,
    Code,
}

impl FontTarget {
    /// The font picked for this target, or `None` for the default. A picked font that is not
    /// installed counts as the default, since that is what the app shows instead.
    pub fn chosen(self, cx: &App) -> Option<SharedString> {
        let current = active_appearance::current(cx);
        let (picked, in_use) = match self {
            FontTarget::Interface => (current.ui_font, theme::font_family()),
            FontTarget::Code => (current.code_font, cx.theme().mono_font_family.clone()),
        };
        picked.filter(|font| *font == in_use)
    }
}

#[derive(Clone)]
struct Item {
    /// The font family. Empty for the default font.
    family: SharedString,
    label: SharedString,
}

/// Searchable list of the fonts installed on this device.
pub struct FontPicker {
    app: Entity<AppState>,
    /// Takes the focus back when the list closes, so Escape still reaches the dialog.
    dialog_focus: FocusHandle,
    target: Option<FontTarget>,
    /// The press that closed the list from outside. When it was on the button that opened the
    /// list, the click it ends arrives as a toggle and must not open the list again.
    dismissed: Option<(FontTarget, Point<Pixels>)>,
    /// The installed families, read once: listing them takes about 100 ms on macOS.
    families: Option<Vec<SharedString>>,
    items: Vec<Item>,
    highlighted: usize,
    search: Entity<InputState>,
    list_scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

impl FontPicker {
    pub fn new(
        app: Entity<AppState>,
        dialog_focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("settings.appearance.search")));
        let subscription = cx.subscribe_in(&search, window, Self::on_search_event);
        FontPicker {
            app,
            dialog_focus,
            target: None,
            dismissed: None,
            families: None,
            items: Vec::new(),
            highlighted: 0,
            search,
            list_scroll: UniformListScrollHandle::new(),
            _subscription: subscription,
        }
    }

    pub fn target(&self) -> Option<FontTarget> {
        self.target
    }

    fn font_items(&mut self, cx: &App) -> Vec<Item> {
        let default = Item {
            family: SharedString::default(),
            label: tr("settings.appearance.default_font").into(),
        };
        let families = self
            .families
            .get_or_insert_with(|| theme::installed_fonts(cx));
        let fonts = families.iter().map(|family| Item {
            label: family.clone(),
            family: family.clone(),
        });
        std::iter::once(default).chain(fonts).collect()
    }

    /// Opens the list for `target`, or closes it. `click` is the button click that asks.
    pub fn toggle(
        &mut self,
        target: FontTarget,
        click: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.target == Some(target) {
            self.close(cx);
            return;
        }
        let press = match click {
            ClickEvent::Mouse(click) => Some(click.down.position),
            ClickEvent::Touch(tap) => Some(tap.position),
            ClickEvent::Keyboard(_) => None,
        };
        let dismissed_by_this_click = self
            .dismissed
            .take()
            .is_some_and(|dismissed| Some(dismissed) == press.map(|press| (target, press)));
        if dismissed_by_this_click {
            return;
        }
        self.items = self.font_items(cx);
        self.target = Some(target);
        self.reset_highlight();
        self.search.update(cx, |input, cx| {
            input.set_placeholder(tr("settings.appearance.search"), window, cx);
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.target = None;
        cx.notify();
    }

    fn dismiss(&mut self, press: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        self.dismissed = self.target.map(|target| (target, press));
        self.close(cx);
        window.focus(&self.dialog_focus, cx);
    }

    fn reset_highlight(&mut self) {
        self.highlighted = 0;
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    fn visible(&self, cx: &App) -> Vec<Item> {
        let query = self.search.read(cx).value();
        let items: Vec<(String, Item)> = self
            .items
            .iter()
            .map(|item| (item.label.to_string(), item.clone()))
            .collect();
        fuzzy::rank(&query, &items, items.len())
    }

    fn on_search_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.reset_highlight();
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                if let Some(item) = self.visible(cx).get(self.highlighted) {
                    self.choose(item.family.clone(), window, cx);
                }
            }
            _ => {}
        }
    }

    fn choose(&mut self, family: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.target.take() else {
            return;
        };
        window.focus(&self.dialog_focus, cx);
        let store = self.app.read(cx).store.clone();
        let font = (!family.is_empty()).then_some(family);
        match target {
            FontTarget::Interface => active_appearance::set_ui_font(font, &store, cx),
            FontTarget::Code => active_appearance::set_code_font(font, &store, cx),
        }
        cx.notify();
    }

    fn move_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.visible(cx).len();
        if count == 0 {
            return;
        }
        let last = count as isize - 1;
        self.highlighted = (self.highlighted as isize + delta).clamp(0, last) as usize;
        self.list_scroll
            .scroll_to_item(self.highlighted, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => {
                self.close(cx);
                window.focus(&self.dialog_focus, cx);
                cx.stop_propagation();
            }
            "down" => self.move_highlight(1, cx),
            "up" => self.move_highlight(-1, cx),
            _ => {}
        }
    }

    fn row(
        &self,
        index: usize,
        item: &Item,
        chosen: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let family = item.family.clone();
        h_flex()
            .id(("font-picker-row", index))
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .px(px(8.))
            .gap(px(8.))
            .items_center()
            .rounded(px(ROW_RADIUS))
            .cursor_pointer()
            .when(index == self.highlighted, |row| row.bg(theme::row_hover()))
            .hover(|row| row.bg(theme::popup_hover()))
            .on_click(
                cx.listener(move |picker, _, window, cx| picker.choose(family.clone(), window, cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(theme::text_label())
                    .text_color(theme::text())
                    .child(item.label.clone()),
            )
            .when(chosen, |row| {
                row.child(symbol("check", CHECK_SIZE, theme::accent_text()))
            })
    }
}

impl Render for FontPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(target) = self.target else {
            return div().into_any_element();
        };
        let chosen = target.chosen(cx).unwrap_or_default();
        let visible = self.visible(cx);
        let count = visible.len();
        let list_height = (count as f32 * ROW_HEIGHT).min(LIST_MAX_HEIGHT);
        let rows = uniform_list(
            "font-picker-list",
            count,
            cx.processor(move |picker, range: Range<usize>, _, cx| {
                range
                    .map(|index| {
                        let item = &visible[index];
                        picker.row(index, item, item.family == chosen, cx)
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.list_scroll)
        .w_full()
        .h(px(list_height));
        let empty = (count == 0).then(|| tr("settings.appearance.no_matching_fonts"));
        let panel = v_flex()
            .id("font-picker")
            .w(px(PANEL_WIDTH))
            .p(px(8.))
            .gap(px(6.))
            .rounded(px(PANEL_RADIUS))
            .flyout_surface()
            .occlude()
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down_out(cx.listener(|picker, event: &MouseDownEvent, window, cx| {
                picker.dismiss(event.position, window, cx)
            }))
            .child(Input::new(&self.search))
            .child(rows)
            .children(empty.map(|text| {
                div()
                    .px(px(8.))
                    .py(px(4.))
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted())
                    .child(text)
            }));
        deferred(
            anchored()
                .anchor(Anchor::TopLeft)
                .offset(point(px(0.), px(PANEL_GAP)))
                .snap_to_window_with_margin(px(WINDOW_MARGIN))
                .child(panel),
        )
        .with_priority(2)
        .into_any_element()
    }
}
