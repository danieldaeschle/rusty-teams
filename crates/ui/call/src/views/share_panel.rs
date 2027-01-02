//! Pick what to share, built like the share panel of Teams: screens and windows on the left, the
//! picked one large on the right with the options and the Share button.

use std::cell::Cell;
use std::collections::HashSet;
use std::sync::Arc;

use calling::{ShareKind, ShareSource};
use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    Disableable as _, FocusTrapElement as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::call_share_prompt::{ShareStart, start_share};
use super::call_view::HEADER_HEIGHT;
use super::call_view_menu::menu_switch;
use super::covers::Covers;
use super::presenter_mode::mode_tiles;
use super::share_camera::{content_camera_row, more_row};
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::{ActiveCall, CallModel};
use crate::i18n::{tr, tr_with};
use crate::theme::{self, ElevatedSurface as _};
use app_ui_kit::key_stops::{StopScroll, held_key_presses_nothing};
use app_ui_kit::layout::ISLAND_GAP;
use app_ui_kit::list_cursor::{RING_WIDTH, TabStop as _};
use app_ui_kit::spoken::{SpokenControl as _, joined, open_words, read_heading, read_text};

pub const SHARE_PANEL_TAG: &str = "call-share-panel";
pub const SHARE_CONFIRM_TAG: &str = "call-share-panel/share";
pub const SHARE_PREVIEW_TAG: &str = "call-share-panel/preview";
pub const SHARE_LIST_VIEW_TAG: &str = "call-share-panel/list-view";

const PANEL_WIDTH: f32 = 900.;
const PANEL_HEIGHT: f32 = 620.;
const PANEL_RADIUS: f32 = 10.;
const PANEL_PADDING: f32 = 20.;
const PANEL_MARGIN: f32 = 12.;
const PREVIEW_WIDTH: f32 = 380.;
const PREVIEW_WIDTH_SMALL: f32 = 230.;
/// The sources keep this width, else the preview gets small by itself.
const SOURCES_MIN_WIDTH: f32 = 380.;
/// Narrower than this, the cards stand in one column.
const TWO_COLUMNS_FROM: f32 = 340.;
const CARD_GAP: f32 = 12.;
const CARD_PADDING: f32 = 8.;
const CARD_RADIUS: f32 = 8.;
const PICTURE_RADIUS: f32 = 6.;
const RING_GAP: f32 = 1.;
const OPTION_PADDING: f32 = 6.;
const SECTION_HEIGHT: f32 = 32.;
const LIST_ROW_HEIGHT: f32 = 36.;
const APP_ICON: f32 = 16.;
const EMPTY_ICON: f32 = 28.;
const WIDE: f32 = 16. / 9.;

type SourceKey = (ShareKind, u64);

/// The parts of the left side, which can be folded.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Section {
    Screens,
    Windows,
    More,
}

impl Section {
    fn id(self) -> &'static str {
        match self {
            Section::Screens => "call-share-screens",
            Section::Windows => "call-share-windows",
            Section::More => "call-share-more",
        }
    }

    fn kind(self) -> Option<ShareKind> {
        match self {
            Section::Screens => Some(ShareKind::Screen),
            Section::Windows => Some(ShareKind::Window),
            Section::More => None,
        }
    }

    fn title(self) -> String {
        tr(match self {
            Section::Screens => "calls.share.entire_screen",
            Section::Windows => "calls.share.windows",
            Section::More => "calls.share.more",
        })
    }
}

fn key_of(source: &ShareSource) -> SourceKey {
    (source.kind, source.id)
}

pub fn card_tag((kind, id): SourceKey) -> String {
    let kind = match kind {
        ShareKind::Screen => "screen",
        ShareKind::Window => "window",
        ShareKind::Camera => "camera",
    };
    format!("{SHARE_PANEL_TAG}/{kind}-{id}")
}

/// The panel over the call while the user picks what to share. The system's own picker replaces
/// it where the system has one.
pub fn share_panel(
    app: &Entity<AppState>,
    call: &ActiveCall,
    covers: &Covers,
    width: f32,
) -> Option<AnyElement> {
    is_open(call).then(|| {
        ShareLayer {
            app: app.clone(),
            focus: covers.share_panel(),
            width,
        }
        .into_any_element()
    })
}

pub fn is_open(call: &ActiveCall) -> bool {
    let model = &call.model;
    call.share_menu_open
        && !model.uses_portal_picker()
        && model.can_share()
        && model.local_share_source.is_none()
}

/// Keeps the panel's state from the moment it opens until it closes.
#[derive(IntoElement)]
struct ShareLayer {
    app: Entity<AppState>,
    focus: FocusHandle,
    width: f32,
}

impl RenderOnce for ShareLayer {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { app, focus, width } = self;
        let panel = window.use_keyed_state("call-share-panel-state", cx, |_, cx| {
            SharePanel::new(app, focus, cx)
        });
        panel.update(cx, |panel, _| panel.width = width);
        panel
    }
}

pub struct SharePanel {
    app: Entity<AppState>,
    /// While it has the keyboard itself, the keys pick and share a source.
    focus: FocusHandle,
    sources_scroll: StopScroll,
    preview_scroll: StopScroll,
    /// The picked source, where the keyboard is now, can lie outside the view.
    shows_picked: Cell<bool>,
    /// The panel itself, none of its controls, when it was last drawn.
    has_keyboard: bool,
    width: f32,
    chosen: Option<SourceKey>,
    folded: HashSet<Section>,
    _app_changes: Subscription,
}

impl SharePanel {
    fn new(app: Entity<AppState>, focus: FocusHandle, cx: &mut Context<Self>) -> Self {
        let changes = cx.observe(&app, |_, _, cx| cx.notify());
        SharePanel {
            app,
            focus,
            sources_scroll: StopScroll::default(),
            preview_scroll: StopScroll::default(),
            shows_picked: Cell::new(false),
            has_keyboard: false,
            width: PANEL_WIDTH,
            chosen: None,
            folded: HashSet::new(),
            _app_changes: changes,
        }
    }

    /// The first source until the user picks one. A picked window that was closed since leaves
    /// nothing picked, so Share never sends something else instead.
    fn picked(&self, model: &CallModel) -> Option<ShareSource> {
        match self.chosen {
            Some(chosen) => model
                .share_sources
                .iter()
                .find(|source| key_of(source) == chosen)
                .cloned(),
            None => model
                .screens()
                .into_iter()
                .chain(model.windows())
                .next()
                .cloned(),
        }
    }

    /// The Tab key can come back to the sources when the picked one is out of view.
    fn follow_keyboard(&mut self, window: &Window) {
        let had_keyboard = self.has_keyboard;
        self.has_keyboard = self.focus.is_focused(window);
        if self.has_keyboard && !had_keyboard && window.last_input_was_keyboard() {
            self.shows_picked.set(true);
        }
    }

    fn close(&self, cx: &mut Context<Self>) {
        self.app
            .update(cx, |state, cx| state.set_call_share_menu(false, cx));
    }

    fn share(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let source = {
            let state = self.app.read(cx);
            state
                .call
                .as_ref()
                .and_then(|call| self.picked(&call.model))
        };
        let Some(source) = source else {
            return;
        };
        self.close(cx);
        start_share(&self.app, ShareStart::Source(source), window, cx);
    }

    /// The shown sources, line by line.
    fn lines(&self, model: &CallModel, list: bool) -> Vec<Vec<SourceKey>> {
        let columns = self.columns(model.view.share_preview_small);
        let keys = |sources: Vec<&ShareSource>, folded: bool, columns: usize| {
            let keys: Vec<SourceKey> = sources
                .into_iter()
                .filter(|_| !folded)
                .map(key_of)
                .collect();
            keys.chunks(columns).map(<[_]>::to_vec).collect::<Vec<_>>()
        };
        let mut lines = keys(model.screens(), !self.is_open(Section::Screens), columns);
        let columns = if list { 1 } else { columns };
        lines.extend(keys(
            model.windows(),
            !self.is_open(Section::Windows),
            columns,
        ));
        lines
    }

    fn step(&mut self, key: &str, cx: &mut Context<Self>) {
        let chosen = {
            let state = self.app.read(cx);
            let Some(call) = state.call.as_ref() else {
                return;
            };
            let lines = self.lines(&call.model, call.model.view.share_as_list);
            let current = self.picked(&call.model).map(|source| key_of(&source));
            next_source(&lines, current, key)
        };
        self.chosen = chosen.or(self.chosen);
        self.shows_picked.set(true);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        // A control of the panel takes its keys itself.
        let on_sources = self.focus.is_focused(window);
        match reading_key(&event.keystroke.key) {
            "escape" => self.close(cx),
            "enter" if on_sources && !event.is_held => self.share(window, cx),
            key @ ("up" | "down" | "left" | "right") if on_sources => self.step(key, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn panel_width(&self) -> f32 {
        (self.width - 2. * PANEL_MARGIN).clamp(0., PANEL_WIDTH)
    }

    fn preview_width(&self, small: bool) -> f32 {
        if small || self.panel_width() - PREVIEW_WIDTH < SOURCES_MIN_WIDTH {
            PREVIEW_WIDTH_SMALL
        } else {
            PREVIEW_WIDTH
        }
    }

    fn sources_width(&self, small: bool) -> f32 {
        self.panel_width() - self.preview_width(small) - 2. * PANEL_PADDING
    }

    fn columns(&self, small: bool) -> usize {
        if self.sources_width(small) < TWO_COLUMNS_FROM {
            1
        } else {
            2
        }
    }

    fn is_open(&self, section: Section) -> bool {
        !self.folded.contains(&section)
    }

    fn fold(&mut self, section: Section, cx: &mut Context<Self>) {
        if !self.folded.remove(&section) {
            self.folded.insert(section);
        }
        cx.notify();
    }

    /// The header stands for the picked source while that is folded away.
    fn section_header(
        &self,
        section: Section,
        shown: &Shown,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (open, title) = (self.is_open(section), section.title());
        let arrow = if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        let panel = cx.weak_entity();
        let is_open = move |cx: &App| {
            let panel = panel.upgrade();
            panel.is_some_and(|panel| panel.read(cx).is_open(section))
        };
        h_flex()
            .id(section.id())
            .flex_1()
            .min_w_0()
            .h(px(SECTION_HEIGHT))
            .gap(px(8.))
            .items_center()
            .cursor_pointer()
            .rounded(px(PICTURE_RADIUS))
            .tab_stop_with_ring_inside()
            .button_named(joined([title.clone(), open_words(open)]))
            .when(!open && shown.picks_from(section), |header| {
                let header = header.child(self.mark_on_picked(PICTURE_RADIUS));
                header.when(self.has_keyboard, |header| header.aria_active_descendant())
            })
            .child(icon(arrow, 14., theme::text_muted()))
            .child(
                div()
                    .truncate()
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .on_fold(
                open,
                is_open,
                cx.listener(move |panel, _, _, cx| panel.fold(section, cx)),
            )
    }

    fn view_switch(&self, list: bool, cx: &mut Context<Self>) -> Div {
        let side = |id: &'static str, tag: &'static str, glyph, label: String, as_list: bool| {
            let shown = list == as_list;
            let color = if shown {
                theme::accent_text()
            } else {
                theme::text_muted()
            };
            div()
                .id(id)
                .debug_selector(move || tag.into())
                .size(px(SECTION_HEIGHT))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(PICTURE_RADIUS))
                .cursor_pointer()
                .when(shown, |button| button.bg(theme::popup_hover()))
                .hover(|button| button.bg(theme::popup_hover()))
                .tab_stop_with_ring_inside()
                .icon_button_named(label)
                .aria_toggled(Toggled::from(shown))
                .child(icon(glyph, 16., color))
                .on_press(cx.listener(move |panel, _, _, cx| {
                    panel
                        .app
                        .update(cx, |state, cx| state.set_call_share_as_list(as_list, cx));
                }))
        };
        h_flex()
            .flex_none()
            .gap(px(4.))
            .child(side(
                "call-share-grid-view",
                "call-share-panel/grid-view",
                IconName::LayoutGrid,
                tr("calls.share.grid_view"),
                false,
            ))
            .child(side(
                "call-share-list-view",
                SHARE_LIST_VIEW_TAG,
                IconName::List,
                tr("calls.share.list_view"),
                true,
            ))
    }

    fn source_item(
        &self,
        source: &ShareSource,
        entry: Entry,
        picked: bool,
        as_row: bool,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let key = key_of(source);
        let tag = card_tag(key);
        let selector = tag.clone();
        let color = if picked {
            theme::on_accent()
        } else {
            theme::text()
        };
        let name = h_flex()
            .w_full()
            .min_w_0()
            .gap(px(8.))
            .items_center()
            .text_size(theme::text_label())
            .text_color(color)
            .child(entry.icon(source.kind, color))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(entry.title.clone()),
            );
        let tooltip = entry.title.clone();
        div()
            .id(ElementId::Name(tag.into()))
            .debug_selector(move || selector)
            .w(px(width))
            .flex_none()
            .rounded(px(CARD_RADIUS))
            .cursor_pointer()
            .role(Role::RadioButton)
            .aria_label(entry.spoken())
            .aria_toggled(Toggled::from(picked))
            .when(picked, |item| {
                item.aria_active_descendant()
                    .bg(theme::accent())
                    .child(self.mark_on_picked(CARD_RADIUS))
            })
            .when(!picked, |item| {
                item.when(!as_row, |item| item.bg(theme::surface_raised()))
                    .hover(|item| item.bg(theme::popup_hover()))
            })
            .map(|item| {
                if as_row {
                    item.h(px(LIST_ROW_HEIGHT))
                        .px(px(CARD_PADDING))
                        .flex()
                        .items_center()
                        .child(name)
                } else {
                    let picture_width = width - 2. * CARD_PADDING;
                    item.p(px(CARD_PADDING)).child(
                        v_flex()
                            .w_full()
                            .gap(px(CARD_PADDING))
                            .child(picture(source.kind, entry.picture, picture_width))
                            .child(name),
                    )
                }
            })
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_press(cx.listener(move |panel, event: &ClickEvent, window, cx| {
                panel.chosen = Some(key);
                if event.click_count() == 2 {
                    panel.share(window, cx);
                } else {
                    cx.notify();
                }
            }))
    }

    /// Lies over the picked source: the ring of the keyboard, and what brings it into view.
    fn mark_on_picked(&self, radius: f32) -> impl IntoElement + use<> {
        let comes_into_view = self.shows_picked.take();
        let (focus, scroll) = (self.focus.clone(), self.sources_scroll.clone());
        canvas(
            |_, _, _| {},
            move |source, _, window, cx| {
                let ring = source.dilate(px(RING_GAP + RING_WIDTH));
                if focus.is_focused(window) && window.last_input_was_keyboard() {
                    let radius = radius + RING_GAP + RING_WIDTH;
                    let ring = outline(ring, theme::text(), BorderStyle::Solid)
                        .border_widths(px(RING_WIDTH))
                        .corner_radii(px(radius));
                    window.paint_quad(ring);
                }
                if comes_into_view {
                    scroll.scroll_to(ring, window, cx);
                }
            },
        )
        .absolute()
        .inset_0()
    }

    fn sources(&self, shown: &Shown, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self.sources_width(shown.preview_small);
        let columns = self.columns(shown.preview_small) as f32;
        let card = ((width - CARD_GAP * (columns - 1.)) / columns).floor();
        let mut items = |section: Section, kind: ShareKind, as_row: bool| {
            let width = if as_row { width } else { card };
            let entries: Vec<_> = shown
                .entries
                .iter()
                .filter(|(source, _)| source.kind == kind)
                .map(|(source, entry)| {
                    let picked = shown.picked.as_ref() == Some(source);
                    self.source_item(source, entry.clone(), picked, as_row, width, cx)
                })
                .collect();
            h_flex()
                .id((section.id(), 1usize))
                .role(Role::RadioGroup)
                .aria_label(section.title())
                .w_full()
                .flex_wrap()
                .items_start()
                .gap(px(if as_row { 2. } else { CARD_GAP }))
                .children(entries)
        };
        let no_windows = !shown
            .entries
            .iter()
            .any(|(source, _)| source.kind == ShareKind::Window);
        let screens = self
            .is_open(Section::Screens)
            .then(|| items(Section::Screens, ShareKind::Screen, false));
        let windows = (self.is_open(Section::Windows) && !no_windows)
            .then(|| items(Section::Windows, ShareKind::Window, shown.as_list));
        let sections = v_flex()
            .w_full()
            .gap(px(8.))
            .child(
                h_flex()
                    .w_full()
                    .child(self.section_header(Section::Screens, shown, cx)),
            )
            .children(screens)
            .child(
                h_flex()
                    .w_full()
                    .pt(px(8.))
                    .gap(px(8.))
                    .child(self.section_header(Section::Windows, shown, cx))
                    .child(self.view_switch(shown.as_list, cx)),
            )
            .children(windows)
            .when(no_windows && self.is_open(Section::Windows), |list| {
                list.child(
                    read_text("call-share-no-windows", tr("calls.chrome.no_windows"))
                        .text_size(theme::text_label())
                        .text_color(theme::text_muted()),
                )
            })
            .child(h_flex().w_full().pt(px(8.)).child(self.section_header(
                Section::More,
                shown,
                cx,
            )))
            .when(self.is_open(Section::More), |list| {
                list.child(content_camera_row(&self.app)).children(
                    self.app
                        .read(cx)
                        .can_share_board()
                        .then(|| whiteboard_row(&self.app)),
                )
            });
        div().flex_1().min_w_0().h_full().child(
            v_flex()
                .id("call-share-sources")
                .size_full()
                .overflow_y_scrollbar()
                .track_scroll(&self.sources_scroll.handle)
                .p(px(PANEL_PADDING))
                .child(self.sources_scroll.content(sections)),
        )
    }

    fn preview(&self, shown: &Shown, cx: &mut Context<Self>) -> impl IntoElement {
        let width = self.preview_width(shown.preview_small);
        let small = shown.preview_small;
        let toggle_label = if small {
            tr("calls.share.expand_preview")
        } else {
            tr("calls.share.minimize_preview")
        };
        let toggle = div()
            .id("call-share-preview-size")
            .size(px(SECTION_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(PICTURE_RADIUS))
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .tab_stop_with_ring_inside()
            .icon_button_named(toggle_label)
            .child(icon(IconName::PanelRight, 16., theme::text()))
            .on_press(cx.listener(move |panel, _, _, cx| {
                panel.app.update(cx, |state, cx| {
                    state.set_call_share_preview_small(!small, cx)
                });
            }));
        let entry = shown.picked.as_ref().and_then(|picked| {
            let mut entries = shown.entries.iter();
            entries.find(|(source, _)| source == picked)
        });
        let name = entry.map(|(source, entry)| {
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(8.))
                .items_center()
                .text_size(theme::text_label())
                .text_color(theme::text_soft())
                .child(entry.icon(source.kind, theme::text_soft()))
                .child(
                    read_text("call-share-preview-name", entry.title.clone())
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
        });
        let shown_picture = entry.map(|(source, entry)| {
            picture(
                source.kind,
                entry.picture.clone(),
                width - 2. * PANEL_PADDING,
            )
            .debug_selector(|| SHARE_PREVIEW_TAG.into())
        });
        let heading = |id: &'static str, text: String| {
            read_heading(id, text)
                .text_size(theme::text_body())
                .font_weight(FontWeight::SEMIBOLD)
        };
        let share = Button::new("call-share-confirm")
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(theme::accent())
                    .foreground(theme::on_accent())
                    .hover(theme::accent().opacity(0.9))
                    .active(theme::accent().opacity(0.8)),
            )
            .label(tr("calls.chrome.share"))
            .h(px(SECTION_HEIGHT))
            .min_w(px(140.))
            // A custom button shows its colour faintly, unlike the one that starts the action.
            .when(shown.picked.is_some(), |button| button.bg(theme::accent()))
            .disabled(shown.picked.is_none())
            .on_click(cx.listener(|panel, _, window, cx| panel.share(window, cx)));
        let parts = v_flex()
            .w_full()
            .gap(px(12.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .items_center()
                    .child(heading(
                        "call-share-preview-title",
                        tr("calls.share.preview"),
                    ))
                    .child(toggle),
            )
            .children(name)
            .children(shown_picture)
            .child(heading("call-share-options-title", tr("calls.share.options")).pt(px(8.)))
            .children(self.options(cx))
            .child(mode_tiles(&self.app, width - 2. * PANEL_PADDING, cx));
        v_flex()
            .w(px(width))
            .flex_none()
            .h_full()
            .bg(theme::surface())
            .child(
                v_flex()
                    .id("call-share-preview")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .track_scroll(&self.preview_scroll.handle)
                    .p(px(PANEL_PADDING))
                    .child(self.preview_scroll.content(parts)),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .justify_end()
                    .px(px(PANEL_PADDING))
                    .pb(px(PANEL_PADDING))
                    .pt(px(12.))
                    .child(
                        div()
                            .debug_selector(|| SHARE_CONFIRM_TAG.into())
                            .child(share),
                    ),
            )
    }

    /// In the order of Teams: sound, then video.
    fn options(&self, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let state = self.app.read(cx);
        let (sound, motion) = (state.call_share_sound, state.call_share_motion);
        [
            option_row(
                "call-share-sound",
                tr("calls.chrome.include_computer_sound"),
                sound,
                cx.listener(move |panel, _, _, cx| {
                    panel
                        .app
                        .update(cx, |state, cx| state.set_call_share_sound(!sound, cx))
                }),
            ),
            option_row(
                "call-share-motion",
                tr("calls.chrome.optimize_motion"),
                motion,
                cx.listener(move |panel, _, _, cx| {
                    panel
                        .app
                        .update(cx, |state, cx| state.set_call_share_motion(!motion, cx))
                }),
            ),
        ]
    }
}

fn whiteboard_row(app: &Entity<AppState>) -> impl IntoElement {
    let app = app.clone();
    more_row(
        "call-share-whiteboard",
        "call-share-panel/whiteboard",
        IconName::Frame,
        tr("calls.share.whiteboard"),
        Some(tr("calls.share.whiteboard_detail")),
        move |cx| app.update(cx, |state, cx| state.share_call_board(cx)),
    )
}

/// A switch with its label.
fn option_row(
    id: &'static str,
    label: String,
    on: bool,
    toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    v_flex()
        .id(ElementId::Name(format!("{id}-row").into()))
        .debug_selector(move || format!("{SHARE_PANEL_TAG}/{}", &id["call-share-".len()..]))
        // The ring of the keyboard stands beside the text, which stays in line with the others.
        .mx(px(-OPTION_PADDING))
        .px(px(OPTION_PADDING))
        .py(px(OPTION_PADDING / 2.))
        .my(px(-OPTION_PADDING / 2.))
        .rounded(px(PICTURE_RADIUS))
        .tab_stop_with_ring_inside()
        .role(Role::Switch)
        .aria_label(label.clone())
        .aria_toggled(Toggled::from(on))
        .child(
            h_flex()
                .w_full()
                .gap(px(16.))
                .items_center()
                .justify_between()
                .text_size(theme::text_body())
                .child(div().flex_1().min_w_0().child(label))
                .child(menu_switch(id, on)),
        )
        .cursor_pointer()
        .on_press(toggle)
        .into_any_element()
}

fn picture(kind: ShareKind, picture: Option<Arc<RenderImage>>, width: f32) -> Div {
    let frame = div()
        .flex_none()
        .w(px(width))
        .h(px((width / WIDE).round()))
        .rounded(px(PICTURE_RADIUS))
        .overflow_hidden()
        .bg(theme::background())
        .flex()
        .items_center()
        .justify_center();
    match picture {
        Some(picture) => frame.child(
            img(ImageSource::Render(picture))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .rounded(px(PICTURE_RADIUS)),
        ),
        None => frame.child(icon(kind_icon(kind), EMPTY_ICON, theme::text_muted())),
    }
}

fn kind_icon(kind: ShareKind) -> IconName {
    match kind {
        ShareKind::Screen => IconName::Monitor,
        ShareKind::Window => IconName::AppWindow,
        ShareKind::Camera => IconName::Camera,
    }
}

/// The next source an arrow key goes to: along a line with left and right, to the line above or
/// below with up and down.
fn next_source(
    lines: &[Vec<SourceKey>],
    current: Option<SourceKey>,
    key: &str,
) -> Option<SourceKey> {
    let place = lines.iter().enumerate().find_map(|(line, sources)| {
        let column = sources.iter().position(|source| Some(*source) == current)?;
        Some((line, column))
    });
    let Some((line, column)) = place else {
        return lines.first()?.first().copied();
    };
    let all = || lines.iter().flatten().copied();
    let index = all().position(|source| Some(source) == current)?;
    match key {
        "left" => all().nth(index.checked_sub(1)?),
        "right" => all().nth(index + 1),
        up_or_down => {
            let line = if up_or_down == "up" {
                line.checked_sub(1)?
            } else {
                line + 1
            };
            let sources = lines.get(line)?;
            sources.get(column.min(sources.len() - 1)).copied()
        }
    }
}

#[derive(Clone)]
struct Entry {
    title: String,
    app: Option<crate::call::ListedApp>,
    picture: Option<Arc<RenderImage>>,
}

impl Entry {
    fn icon(&self, kind: ShareKind, color: Hsla) -> AnyElement {
        match self.app.as_ref().and_then(|app| app.icon.clone()) {
            Some(image) => img(ImageSource::Render(image))
                .size(px(APP_ICON))
                .flex_none()
                .into_any_element(),
            None => icon(kind_icon(kind), APP_ICON, color).into_any_element(),
        }
    }

    fn spoken(&self) -> String {
        match &self.app {
            Some(app) if !self.title.contains(&app.name) => {
                format!("{}, {}", self.title, app.name)
            }
            _ => self.title.clone(),
        }
    }
}

struct Shown {
    entries: Vec<(ShareSource, Entry)>,
    picked: Option<ShareSource>,
    as_list: bool,
    preview_small: bool,
}

impl Shown {
    fn picks_from(&self, section: Section) -> bool {
        let picked = self.picked.as_ref().map(|source| source.kind);
        picked.is_some() && picked == section.kind()
    }

    fn of(panel: &SharePanel, model: &CallModel) -> Self {
        let screens = model
            .screens()
            .into_iter()
            .enumerate()
            .map(|(index, source)| {
                let number = (index + 1).to_string();
                (source, tr_with("calls.share.screen_n", &[("n", &number)]))
            });
        let windows = model
            .windows()
            .into_iter()
            .map(|source| (source, source.label()));
        let entries = screens
            .chain(windows)
            .map(|(source, title)| {
                let entry = Entry {
                    title,
                    app: (source.kind == ShareKind::Window)
                        .then(|| model.share_app(source.id).cloned())
                        .flatten(),
                    picture: model.share_thumbnail(source),
                };
                (source.clone(), entry)
            })
            .collect();
        Shown {
            entries,
            picked: panel.picked(model),
            as_list: model.view.share_as_list,
            preview_small: model.view.share_preview_small,
        }
    }
}

impl Render for SharePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_keyboard(window);
        let shown = {
            let state = self.app.read(cx);
            state.call.as_ref().map(|call| Shown::of(self, &call.model))
        };
        let layer = div()
            .id("call-share-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full();
        let Some(shown) = shown else {
            return layer;
        };
        layer
            .occlude()
            .on_click(cx.listener(|panel, _, _, cx| panel.close(cx)))
            .pt(px(HEADER_HEIGHT + ISLAND_GAP))
            .px(px(PANEL_MARGIN))
            .pb(px(PANEL_MARGIN))
            .flex()
            .justify_center()
            .child(
                held_key_presses_nothing(h_flex().id(SHARE_PANEL_TAG))
                    .debug_selector(|| SHARE_PANEL_TAG.into())
                    .on_key_down(cx.listener(Self::on_key_down))
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .occlude()
                    .w(px(self.panel_width()))
                    .h_full()
                    .max_h(px(PANEL_HEIGHT))
                    .items_start()
                    .rounded(px(PANEL_RADIUS))
                    .overflow_hidden()
                    .dialog_surface()
                    .text_color(theme::text())
                    .role(Role::Dialog)
                    .aria_label(tr("calls.chrome.share"))
                    .child(self.sources(&shown, cx))
                    .child(self.preview(&shown, cx))
                    .focus_trap("call-share-keyboard", &self.focus),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{ShareKind, SourceKey, next_source};

    const SCREEN: SourceKey = (ShareKind::Screen, 1);

    fn window(id: u64) -> SourceKey {
        (ShareKind::Window, id)
    }

    #[test]
    fn arrow_keys_walk_through_the_cards() {
        let lines = vec![vec![SCREEN], vec![window(2), window(3)], vec![window(4)]];
        for (from, key, to) in [
            (SCREEN, "down", Some(window(2))),
            (SCREEN, "up", None),
            (window(2), "right", Some(window(3))),
            (window(3), "right", Some(window(4))),
            (window(3), "down", Some(window(4))),
            (window(3), "up", Some(SCREEN)),
            (window(2), "left", Some(SCREEN)),
            (window(4), "down", None),
            (window(9), "down", Some(SCREEN)),
        ] {
            assert_eq!(next_source(&lines, Some(from), key), to, "{from:?} {key}");
        }
        assert_eq!(next_source(&[], None, "down"), None);
    }
}
