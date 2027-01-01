use crate::i18n::tr;
use std::collections::HashSet;
use std::rc::Rc;

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::base::PopoverState;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use gpui_kit::assets::IconName;
use gpui_kit::component::tooltip::Tooltip;

use super::customize_reactions::open_customize_reactions;
use super::org_emoji::{
    add_button, add_prompt, choose_org_emoji, confirm_delete, emoji_menu, has_emoji_menu,
};
use super::skin_tone_choices::{tone_badge, tone_choices};
use super::widgets::icon;
use crate::app_state::{AppEvent, AppState};
use crate::default_reactions::reaction_id_for_glyph;
use crate::emoji;
use crate::emoticons;
use crate::rows::{custom_emoji_image, reaction_glyph};
use crate::theme;
use crate::views::image_memory::bounded;

/// Screen readers have words for the standard ones.
pub(super) fn emoji_name(glyph: &str) -> String {
    chatsvc::custom_emoji(glyph).map_or(glyph.to_owned(), |emoji| format!(":{}:", emoji.name))
}

const PICKER_QUICK: [&str; 6] = [
    "\u{1F44D}",
    "\u{2764}",
    "\u{1F602}",
    "\u{1F62E}",
    "\u{1F622}",
    "\u{1F64F}",
];
const FALLBACK_RECENT: [&str; 16] = [
    "\u{1F389}",
    "\u{1F525}",
    "\u{1F440}",
    "\u{2705}",
    "\u{1F4AF}",
    "\u{1F680}",
    "\u{1F605}",
    "\u{1F914}",
    "\u{1F44F}",
    "\u{1F64C}",
    "\u{1F60A}",
    "\u{1F4A1}",
    "\u{1F4CC}",
    "\u{1F41E}",
    "\u{1F9EA}",
    "\u{2615}",
];
const PICKER_WIDTH: f32 = 296.;
const CELL_SIZE: f32 = 32.;
const GRID_COLUMNS: usize = 8;
const GRID_LIMIT: usize = 32;
const ROW_HEIGHT: f32 = CELL_SIZE + 2.;
/// Rows shown while browsing every emoji by category.
const BROWSE_ROWS: usize = 7;
const CATEGORY_TAB_SIZE: f32 = 28.;
const TAB_DIVIDER_GAP: f32 = 4.;
/// One line of 11px text.
const HEADER_HEIGHT: f32 = 18.;
const GAP: f32 = 8.;
const RECENT_LABEL: &str = "fun_picker.recent";
/// 🕘, the tab of the recent emoji.
const RECENT_TAB: &str = "\u{1F558}";

/// One line of the grid: a category name, or up to a row of emoji with their cell index.
enum GridRow {
    Header(&'static str),
    Cells(Vec<(usize, String)>),
}

pub type PickHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;
pub type DoneHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Emoji the picker offers: a chat needs a Teams reaction key, a default a Teams reaction id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offer {
    Any,
    ChatReactions,
    DefaultReactions,
}

impl Offer {
    fn allows(self, glyph: &str) -> bool {
        match self {
            Offer::Any => true,
            Offer::ChatReactions => chatsvc::reaction_key(glyph).is_some(),
            Offer::DefaultReactions => reaction_id_for_glyph(glyph).is_some(),
        }
    }
}

#[derive(Clone)]
struct PickTarget {
    on_pick: PickHandler,
    on_done: DoneHandler,
    popover: WeakEntity<PopoverState>,
}

pub struct ReactionPicker {
    app: Entity<AppState>,
    input: Entity<InputState>,
    query: String,
    custom_tab: bool,
    results: Vec<String>,
    rows: Vec<GridRow>,
    /// Row of each category header, for the category tabs.
    category_rows: Vec<(&'static str, &'static str, usize)>,
    /// The tab last clicked, kept until a manual scroll (short last sections never reach the top).
    clicked_tab: Option<(usize, Pixels)>,
    scroll: UniformListScrollHandle,
    recent: Entity<emoji::Recent>,
    selected: HashSet<String>,
    target: Option<PickTarget>,
    skin_tone: u8,
    tone_menu: Option<(String, Point<Pixels>)>,
    /// The right click menu of an org emoji.
    org_menu: Option<(String, Point<Pixels>)>,
    customizing: bool,
    offer: Offer,
    _subscriptions: [Subscription; 2],
}

impl ReactionPicker {
    pub fn new(
        app: Entity<AppState>,
        recent: Entity<emoji::Recent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let subscription = cx.subscribe_in(&input, window, Self::on_input_event);
        let images = cx.subscribe(&app, |this, _, event: &AppEvent, cx| {
            if this.target.is_some() {
                match event {
                    AppEvent::CustomEmoji => {
                        this.custom_tab &= this.has_custom_tab(cx);
                        this.refresh_results(false, cx);
                    }
                    AppEvent::Refresh if this.org_menu.is_some() => cx.notify(),
                    AppEvent::Images(_) if this.app.read(cx).has_offered_custom_emoji() => {
                        cx.notify()
                    }
                    _ => {}
                }
            }
        });
        ReactionPicker {
            app,
            input,
            query: String::new(),
            custom_tab: false,
            results: Vec::new(),
            rows: Vec::new(),
            category_rows: Vec::new(),
            clicked_tab: None,
            scroll: UniformListScrollHandle::new(),
            recent,
            selected: HashSet::new(),
            target: None,
            skin_tone: 0,
            tone_menu: None,
            org_menu: None,
            customizing: false,
            offer: Offer::Any,
            _subscriptions: [subscription, images],
        }
    }

    pub fn for_customizing(mut self) -> Self {
        self.customizing = true;
        self
    }

    pub fn set_target(
        &mut self,
        on_pick: PickHandler,
        on_done: DoneHandler,
        popover: WeakEntity<PopoverState>,
        selected: HashSet<String>,
        offer: Offer,
        cx: &mut Context<Self>,
    ) {
        self.target = Some(PickTarget {
            on_pick,
            on_done,
            popover,
        });
        self.selected = selected
            .iter()
            .map(|glyph| emoticons::without_tone(glyph))
            .collect();
        if self.offer != offer {
            self.offer = offer;
            self.refresh_results(true, cx);
        }
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.app.read(cx).store.clone();
        self.skin_tone = teams_core::skin_tone(&store);
        self.tone_menu = None;
        self.org_menu = None;
        self.recent.update(cx, |recent, cx| {
            recent.reload(&store);
            cx.notify();
        });
        self.query.clear();
        self.custom_tab = false;
        self.app.update(cx, AppState::load_custom_emoji);
        self.refresh_results(true, cx);
        self.input.update(cx, |state, cx| {
            state.set_value("", window, cx);
            state.set_placeholder(tr("fun_picker.search_emoji"), window, cx);
            state.focus(window, cx);
        });
    }

    /// The dialog for the own quick reactions only offers what there is.
    fn may_add(&self, cx: &App) -> bool {
        !self.customizing && self.app.read(cx).may_add_org_emoji()
    }

    fn has_custom_tab(&self, cx: &App) -> bool {
        self.app.read(cx).has_offered_custom_emoji() || self.may_add(cx)
    }

    fn custom(&self, cx: &App) -> Vec<String> {
        self.app.read(cx).offered_custom_emoji()
    }

    fn on_input_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.query = input.read(cx).value().trim().to_owned();
                self.refresh_results(true, cx);
            }
            // Not the Enter that opened the picker, while it is held.
            InputEvent::PressEnter { .. } if !window.key_is_held() => {
                if let Some(first) = self.results.first().cloned() {
                    self.pick(&first, false, window, cx);
                }
            }
            _ => {}
        }
    }

    /// `to_top` for a new search or tab; custom emoji that load later keep the scroll position.
    fn refresh_results(&mut self, to_top: bool, cx: &mut Context<Self>) {
        self.results = self.results(cx);
        let offer = self.offer;
        self.results.retain(|glyph| offer.allows(glyph));
        let mut rows = Vec::new();
        let previous_sections = std::mem::take(&mut self.category_rows);
        if self.shows_recent_section() {
            // Like Teams: the recent emoji are the first section, behind a clock tab.
            self.category_rows.push((RECENT_LABEL, RECENT_TAB, 0));
            rows.push(GridRow::Header(RECENT_LABEL));
        }
        rows.extend(grid_cells(self.results.iter().cloned().enumerate()));
        if self.browsing() {
            // The quick reactions take the indices right after the results.
            let mut next = self.results.len() + PICKER_QUICK.len();
            for mut category in emoji::categories() {
                category.glyphs.retain(|glyph| offer.allows(glyph));
                if category.glyphs.is_empty() {
                    continue;
                }
                let count = category.glyphs.len();
                self.category_rows
                    .push((category.label, category.glyphs[0], rows.len()));
                rows.push(GridRow::Header(category.label));
                rows.extend(grid_cells(
                    (next..).zip(category.glyphs.into_iter().map(str::to_owned)),
                ));
                next += count;
            }
        }
        self.rows = rows;
        if self.category_rows != previous_sections {
            // Sections moved, so the clicked tab no longer matches its row.
            self.clicked_tab = None;
        }
        if to_top {
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            // The scroll above lands after this render; the tabs read the top already.
            self.scroll
                .0
                .borrow()
                .base_handle
                .set_offset(Point::default());
            self.clicked_tab = None;
        }
        cx.notify();
    }

    /// No search and not the custom tab: every emoji shows below the recent ones.
    fn browsing(&self) -> bool {
        self.query.is_empty() && !self.custom_tab
    }

    /// Browsing with at least one recent emoji this picker can offer.
    fn shows_recent_section(&self) -> bool {
        self.browsing() && !self.results.is_empty()
    }

    fn results(&self, cx: &App) -> Vec<String> {
        let custom = self.custom(cx);
        let recent = self.recent.read(cx).reaction_glyphs(&custom);
        if self.query.is_empty() {
            if self.custom_tab {
                return custom;
            }
            let fill = FALLBACK_RECENT
                .iter()
                .map(|glyph| (*glyph).to_owned())
                .filter(|glyph| !recent.contains(glyph));
            return recent
                .iter()
                .cloned()
                .chain(fill)
                .take(GRID_LIMIT)
                .collect();
        }
        search_reactions(&self.query, &recent, &custom)
    }

    fn pick(&mut self, glyph: &str, keep_open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let target = if keep_open {
            self.target.clone()
        } else {
            self.target.take()
        };
        let Some(target) = target else {
            return;
        };
        self.tone_menu = None;
        let normalized = emoticons::without_tone(&reaction_glyph(glyph));
        if !self.selected.remove(&normalized) {
            self.selected.insert(normalized);
        }
        (target.on_pick)(glyph, window, cx);
        if keep_open {
            cx.notify();
            return;
        }
        target
            .popover
            .update(cx, |state, cx| state.dismiss(window, cx))
            .ok();
        (target.on_done)(window, cx);
    }

    fn pick_tone(&mut self, glyph: &str, tone: u8, window: &mut Window, cx: &mut Context<Self>) {
        self.skin_tone = tone;
        if !self.customizing {
            self.app
                .update(cx, |state, cx| state.set_skin_tone(tone, cx));
        }
        self.pick(&emoticons::with_tone(glyph, tone), false, window, cx);
    }

    fn org_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (key, position) = self.org_menu.clone()?;
        let view = cx.entity().downgrade();
        let deleted = key.clone();
        let delete = cx.listener(move |this: &mut Self, _: &ClickEvent, window, cx| {
            this.org_menu = None;
            this.close(window, cx);
            confirm_delete(this.app.clone(), deleted.clone(), window, cx);
        });
        let dismiss = Rc::new(move |_: &mut Window, cx: &mut App| {
            view.update(cx, |this, cx| {
                this.org_menu = None;
                cx.notify();
            })
            .ok();
        });
        let app = self.app.read(cx);
        Some(emoji_menu(&key, position, app, Box::new(delete), dismiss))
    }

    fn add_org_emoji(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close(window, cx);
        choose_org_emoji(self.app.clone(), window, cx);
    }

    fn open_customize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close(window, cx);
        open_customize_reactions(self.app.clone(), window, cx);
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.target.take() {
            target
                .popover
                .update(cx, |state, cx| state.dismiss(window, cx))
                .ok();
            (target.on_done)(window, cx);
        }
    }

    fn customize_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        (!self.customizing).then(|| {
            div()
                .id("customize-reactions-trigger")
                .button_named(tr("reactions.customize_tooltip"))
                .size(px(CELL_SIZE))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .cursor_pointer()
                .hover(|button| button.bg(theme::popup_hover()))
                .child(icon(IconName::Settings, 16., theme::text_soft()))
                .tooltip(|window, cx| {
                    Tooltip::new(tr("reactions.customize_tooltip")).build(window, cx)
                })
                .on_click(cx.listener(|this, _, window, cx| this.open_customize(window, cx)))
                .into_any_element()
        })
    }

    fn tone_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (base, position) = self.tone_menu.clone()?;
        let (pick_view, dismiss_view) = (cx.entity().downgrade(), cx.entity().downgrade());
        let glyph = base.clone();
        Some(tone_choices(
            "reaction-picker-tones",
            position,
            &glyph,
            self.skin_tone,
            Rc::new(move |tone, window, cx| {
                pick_view
                    .update(cx, |this, cx| this.pick_tone(&base, tone, window, cx))
                    .ok();
            }),
            Rc::new(move |_, cx| {
                dismiss_view
                    .update(cx, |this, cx| {
                        this.tone_menu = None;
                        cx.notify();
                    })
                    .ok();
            }),
        ))
    }

    fn cell(
        &self,
        glyph: String,
        index: usize,
        toned: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let toneable = toned && emoticons::is_toneable(&glyph);
        let shown = if toneable {
            emoticons::with_tone(&glyph, self.skin_tone)
        } else {
            glyph.clone()
        };
        let picked = shown.clone();
        let org_key =
            (!self.customizing && chatsvc::custom_emoji(&glyph).is_some()).then(|| glyph.clone());
        let selected = self
            .selected
            .contains(&emoticons::without_tone(&reaction_glyph(&glyph)));
        div()
            .id(("reaction-picker-cell", index))
            .button_named(emoji_name(&shown))
            .aria_toggled(selected.into())
            .relative()
            .size(px(CELL_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .text_size(theme::text_title())
            .font_family(theme::EMOJI_FONT_FAMILY)
            .cursor_pointer()
            .when(selected, |cell| cell.bg(theme::reaction_on_own()))
            .hover(|cell| cell.bg(theme::popup_hover()))
            .map(|cell| {
                let Some(emoji) = chatsvc::custom_emoji(&shown) else {
                    return cell.child(emoticons::picture(&shown, 20.));
                };
                let label = emoji_name(&shown);
                let cell =
                    cell.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx));
                match self.app.read(cx).directory.image(&emoji.image_url()) {
                    Some(image) => cell.child(
                        img(bounded(image.path.clone()))
                            .id(ElementId::Name(
                                format!("reaction-picker-emoji-{}", emoji.object_id).into(),
                            ))
                            .size(px(22.))
                            .object_fit(ObjectFit::Contain),
                    ),
                    None => cell.child(
                        div()
                            .truncate()
                            .text_size(theme::text_caption())
                            .child(emoji.name.to_owned()),
                    ),
                }
            })
            .when(toneable, |cell| {
                let base = glyph.clone();
                cell.child(tone_badge()).on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.tone_menu = Some((base.clone(), event.position));
                        cx.notify();
                    }),
                )
            })
            .when_some(org_key, |cell, key| {
                cell.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        if has_emoji_menu(&key, &this.app, cx) {
                            this.org_menu = Some((key.clone(), event.position));
                            cx.notify();
                        }
                    }),
                )
            })
            .on_press(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.pick(&picked, event.modifiers().shift, window, cx)
            }))
    }

    fn grid_rows(&self, range: std::ops::Range<usize>, cx: &mut Context<Self>) -> Vec<Div> {
        let mut images = Vec::new();
        let rows = self.rows[range]
            .iter()
            .map(|row| match row {
                GridRow::Header(label) => h_flex()
                    .h(px(ROW_HEIGHT))
                    .flex_none()
                    .items_end()
                    .pb(px(4.))
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(tr(label)),
                GridRow::Cells(cells) => {
                    let cells = cells.iter().map(|(index, glyph)| {
                        if let Some(image) = custom_emoji_image(glyph)
                            && self.app.read(cx).directory.image(&image.url).is_none()
                        {
                            images.push(image);
                        }
                        self.cell(glyph.clone(), *index, true, cx)
                    });
                    h_flex()
                        .h(px(ROW_HEIGHT))
                        .flex_none()
                        .gap(px(2.))
                        .children(cells.collect::<Vec<_>>())
                }
            })
            .collect();
        if !images.is_empty() {
            let app = self.app.clone();
            cx.defer(move |cx| app.update(cx, |state, cx| state.request_images(images, cx)));
        }
        rows
    }

    /// The tab of the section at the top of the list, like Teams.
    fn active_tab(&self, window: &Window) -> Option<usize> {
        if let Some((tab, _)) = self.clicked_tab {
            return Some(tab);
        }
        // Rows are snapped to device pixels, so at 125 % a row is not quite ROW_HEIGHT.
        let row_height = f32::from(window.pixel_snap(px(ROW_HEIGHT)));
        let top_row = (f32::from(self.scrolled()) / row_height + 0.01) as usize;
        self.category_rows
            .iter()
            .rposition(|(_, _, row)| *row <= top_row)
    }

    /// Scroll offset; a wheel tick can overshoot until layout clamps it.
    fn scrolled(&self) -> Pixels {
        let state = self.scroll.0.borrow();
        let max = state.base_handle.max_offset().y.max(px(0.));
        (-state.base_handle.offset().y).clamp(px(0.), max)
    }

    /// Empty but as tall during a search, so the popup keeps its size.
    fn category_tabs(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let row = h_flex().h(px(CATEGORY_TAB_SIZE)).justify_between();
        let divider = div()
            .w_full()
            .h(px(1.))
            .when(self.browsing(), |line| line.bg(theme::border_strong()));
        let tabs = v_flex().gap(px(TAB_DIVIDER_GAP)).child(divider);
        if !self.browsing() {
            return tabs.child(row);
        }
        let active = self.active_tab(window);
        let buttons = self
            .category_rows
            .iter()
            .enumerate()
            .map(|(position, &(label, glyph, row))| {
                self.category_tab(position, label, glyph, row, active == Some(position), cx)
            })
            .collect::<Vec<_>>();
        tabs.child(row.children(buttons))
    }

    /// A click scrolls the list to the first row of the tab's section.
    fn category_tab(
        &self,
        position: usize,
        label: &'static str,
        glyph: &'static str,
        row: usize,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        div()
            .id(("reaction-picker-category", position))
            .button_named(tr(label))
            .size(px(CATEGORY_TAB_SIZE))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .text_size(theme::text_heading())
            .font_family(theme::EMOJI_FONT_FAMILY)
            .cursor_pointer()
            .when(active, |tab| tab.bg(theme::popup_hover()))
            .hover(|tab| tab.bg(theme::popup_hover()))
            .child(emoticons::picture(glyph, 16.))
            .tooltip(move |window, cx| Tooltip::new(tr(label)).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.scroll.scroll_to_item_strict(row, ScrollStrategy::Top);
                // Where the list lands once layout applies the scroll.
                let max = this.scroll.0.borrow().base_handle.max_offset().y;
                let lands = (window.pixel_snap(px(ROW_HEIGHT)) * row as f32).min(max.max(px(0.)));
                this.clicked_tab = Some((position, lands));
                cx.notify();
            }))
    }

    fn quick_row(&self, cx: &mut Context<Self>) -> Div {
        let quick = PICKER_QUICK
            .iter()
            .enumerate()
            .map(|(index, glyph)| {
                self.cell((*glyph).to_owned(), self.results.len() + index, false, cx)
            })
            .collect::<Vec<_>>();
        h_flex().gap(px(2.)).children(quick)
    }

    fn search_row(&self, cx: &mut Context<Self>) -> Div {
        h_flex()
            .gap(px(4.))
            .items_center()
            .child(
                div()
                    .flex_1()
                    .h(px(32.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(8.))
                    .bg(theme::popup_hover())
                    .child(Input::new(&self.input).appearance(false).bordered(false)),
            )
            .children(self.customize_button(cx))
    }

    /// None while browsing with no custom emoji: the list shows its own section names.
    fn header(&self, cx: &mut Context<Self>) -> Option<Div> {
        let header = h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .gap(px(12.))
            .text_size(theme::text_caption())
            .text_color(theme::text_muted());
        if self.query.is_empty() && self.has_custom_tab(cx) {
            let press = cx.listener(|this, _, window, cx| this.add_org_emoji(window, cx));
            let add = (self.may_add(cx)).then(|| add_button(self.app.read(cx), Box::new(press)));
            Some(
                header
                    .child(self.category(false, cx))
                    .child(self.category(true, cx))
                    .child(div().flex_1())
                    .children(add),
            )
        } else if self.browsing() {
            None
        } else {
            Some(header.child(self.search_status(cx)))
        }
    }

    fn offers_first_emoji(&self, cx: &App) -> bool {
        self.custom_tab
            && self.query.is_empty()
            && self.results.is_empty()
            && self.may_add(cx)
            && !self.app.read(cx).custom_emoji_loading()
    }

    fn search_status(&self, cx: &App) -> String {
        if self.results.is_empty() && self.app.read(cx).custom_emoji_loading() {
            tr("new_chat.searching")
        } else if self.results.is_empty() {
            tr("fun_picker.no_emoji_found")
        } else {
            tr("fun_picker.results")
        }
    }

    /// One height for browsing and search, so the popup does not jump while typing.
    fn reaction_grid(&self, height: f32, cx: &mut Context<Self>) -> impl IntoElement {
        uniform_list(
            "reaction-grid",
            self.rows.len(),
            cx.processor(|this, range, _, cx| this.grid_rows(range, cx)),
        )
        .track_scroll(&self.scroll)
        .on_scroll_wheel(cx.listener(|this, _, _, cx| {
            // The list has scrolled already; a tick that moves nothing keeps the click.
            if this
                .clicked_tab
                .is_some_and(|(_, at)| (this.scrolled() - at).abs() > px(0.5))
            {
                this.clicked_tab = None;
                cx.notify();
            }
        }))
        .w_full()
        .h(px(height))
    }

    fn category(&self, custom: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = tr(if custom {
            "fun_picker.custom"
        } else {
            "fun_picker.all_emojis"
        });
        div()
            .id(if custom {
                "custom-reactions"
            } else {
                "all-reactions"
            })
            .button_named(label.clone())
            .aria_toggled((self.custom_tab == custom).into())
            .cursor_pointer()
            .when(self.custom_tab == custom, |tab| {
                tab.text_color(theme::accent_text())
            })
            .hover(|tab| tab.text_color(theme::text()))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.custom_tab = custom;
                this.refresh_results(true, cx);
            }))
    }
}

/// Rows of up to GRID_COLUMNS cells.
fn grid_cells(glyphs: impl Iterator<Item = (usize, String)>) -> Vec<GridRow> {
    let cells: Vec<_> = glyphs.collect();
    cells
        .chunks(GRID_COLUMNS)
        .map(|chunk| GridRow::Cells(chunk.to_vec()))
        .collect()
}

fn search_reactions(query: &str, recent: &[String], custom: &[String]) -> Vec<String> {
    emoji::suggestions(
        query.trim_matches(':'),
        recent,
        custom,
        GRID_LIMIT,
        GRID_COLUMNS,
    )
    .into_iter()
    .map(|found| match found {
        emoji::Suggestion::BuiltIn(found) => found.glyph.to_owned(),
        emoji::Suggestion::Custom { key, .. } => key,
    })
    .collect()
}

impl Render for ReactionPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.header(cx);
        // The list takes the room of a missing header, so the popup keeps its height.
        let list_height = ROW_HEIGHT * BROWSE_ROWS as f32
            + if header.is_none() {
                HEADER_HEIGHT + GAP
            } else {
                0.
            };
        v_flex()
            .w(px(PICKER_WIDTH))
            .gap(px(GAP))
            .p(px(8.))
            .child(self.quick_row(cx))
            .child(self.search_row(cx))
            .children(header)
            .child(match self.offers_first_emoji(cx) {
                true => {
                    let press = cx.listener(|this, _, window, cx| this.add_org_emoji(window, cx));
                    let prompt = add_prompt(Box::new(press)).h(px(list_height));
                    prompt.into_any_element()
                }
                false => self.reaction_grid(list_height, cx).into_any_element(),
            })
            .child(self.category_tabs(window, cx))
            .children(self.tone_menu(cx))
            .children(self.org_menu(cx))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use store::Store;

    use super::{GRID_COLUMNS, Offer, ReactionPicker, search_reactions};
    use crate::app_state::{AppState, Mode};
    use crate::emoji;

    #[gpui_kit::test]
    fn customizing_offers_the_org_emoji(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let custom = "party;0-demo-abc".to_owned();
        let (_, picker) = cx.update(|cx| {
            let store = Arc::new(Store::open_in_memory().unwrap());
            let recent = cx.new(|_| emoji::Recent::load(&store));
            let app = cx.new(|_| {
                let mut state = AppState::new(store.clone(), Mode::default());
                // Online: offline offers only the org emoji whose picture is saved.
                state.engine = Some(crate::app_state::test_engine(store));
                state.custom_emoji = vec![custom.clone()];
                state
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ReactionPicker::new(app, recent, window, cx).for_customizing())
            })
            .unwrap()
        });
        picker.update(cx, |picker, cx| {
            picker.offer = Offer::DefaultReactions;
            picker.custom_tab = true;
            picker.refresh_results(true, cx);
            assert_eq!(picker.results, [custom]);
        });
    }

    #[gpui_kit::test]
    fn offline_the_picker_has_no_custom_tab_without_a_saved_picture(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.new(|_| {
            let mut state = AppState::new(store.clone(), Mode::default());
            state.custom_emoji = vec!["party;0-demo-abc".to_owned()];
            state
        });
        let recent = cx.new(|_| emoji::Recent::load(&store));
        let (_picker, cx) =
            cx.add_window_view(|window, cx| ReactionPicker::new(app, recent, window, cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("custom-reactions").is_none());
    }

    #[test]
    fn a_chat_and_customizing_offer_only_emoji_teams_can_send_or_save() {
        let (thumbs_up, french_flag, custom) =
            ("\u{1F44D}", "\u{1F1EB}\u{1F1F7}", "party;0-demo-abc");
        assert!(Offer::Any.allows(french_flag));
        assert!(Offer::ChatReactions.allows(thumbs_up));
        assert!(Offer::ChatReactions.allows(custom));
        assert!(!Offer::ChatReactions.allows(french_flag));
        assert!(Offer::DefaultReactions.allows(thumbs_up));
        assert!(Offer::DefaultReactions.allows(custom));
        assert!(!Offer::DefaultReactions.allows(french_flag));
    }

    #[test]
    fn search_by_name_returns_the_full_key_for_enter_and_never_matches_the_object_id() {
        let custom = ["party;0-demo-abc", "party-hat;0-demo-xyz"].map(str::to_owned);
        let hits = search_reactions(":PARTY:", &[], &custom);
        assert_eq!(hits[0], custom[0]);
        assert!(hits.contains(&custom[1]));
        assert!(hits.iter().any(|hit| chatsvc::custom_emoji(hit).is_none()));
        assert!(search_reactions("0-demo", &[], &custom).is_empty());
        assert!(search_reactions(":", &[], &custom).is_empty());
    }

    #[test]
    fn custom_matches_are_reachable_with_a_full_grid_of_builtin_hits() {
        let custom: Vec<_> = (0..50).map(|i| format!("team-{i};0-demo-{i}")).collect();
        let hits = search_reactions("a", &[], &custom);
        assert!(hits[..=GRID_COLUMNS].contains(&custom[0]));
        assert!(hits.contains(&custom[49]));
    }
}
