use crate::views::image_memory::bounded;
use std::rc::Rc;
use std::time::Duration;

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::base::PopoverState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::Gif;

use super::emoji_popup::custom_image;
use super::org_emoji::{
    add_button, add_prompt, choose_org_emoji, confirm_delete, emoji_menu, has_emoji_menu,
};
use super::skin_tone_choices::{tone_badge, tone_choices};
use super::sticker_editor::{StickerEditor, StickerEditorEvent};
use super::widgets::symbol;
use crate::active_locale::ActiveLocale;
use crate::app_state::{AppEvent, AppState};
use crate::emoji;
use crate::emoticons;
use crate::gifs::{self, GifError};
use crate::i18n::{tr, tr_with};
use crate::remote_image::{RemoteImage, image_source};
use crate::rows::custom_emoji_image;
use crate::stickers::{self, Sticker};
use crate::theme;

const TAB_KEY: &str = "fun_picker_tab";
const WIDTH: f32 = 360.;
const HEIGHT: f32 = 380.;
const PADDING: f32 = 8.;
const CONTENT_WIDTH: f32 = WIDTH - 2. * PADDING;
const EMOJI_COLUMNS: usize = 10;
const EMOJI_CELL: f32 =
    (CONTENT_WIDTH - EMOJI_GAP * (EMOJI_COLUMNS - 1) as f32) / EMOJI_COLUMNS as f32;
const EMOJI_GAP: f32 = 2.;
const EMOJI_SEARCH_LIMIT: usize = 240;
const EMOJI_ROW: f32 = EMOJI_CELL + EMOJI_GAP;
const SECTION_TAB: f32 = 28.;
const RECENT_LABEL: &str = "fun_picker.recent";
/// 🕘, the tab of the recent emoji.
const RECENT_TAB: &str = "\u{1F558}";
const GIF_COLUMNS: usize = 3;
const GIF_GAP: f32 = 6.;
const GIF_DEBOUNCE: Duration = Duration::from_millis(300);
const GIF_MIN_HEIGHT: f32 = 48.;
const GIF_MAX_HEIGHT: f32 = 200.;
const GIF_PLACEHOLDER_HEIGHTS: [f32; 9] = [90., 70., 110., 80., 100., 70., 100., 90., 80.];
const STICKER_COLUMNS: usize = 4;
const STICKER_GAP: f32 = 6.;
const TILE_RADIUS: f32 = 6.;
const EDIT_BADGE: f32 = 20.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Emoji,
    Gif,
    Sticker,
}

impl Tab {
    const ALL: [Tab; 3] = [Tab::Emoji, Tab::Gif, Tab::Sticker];

    fn key(self) -> &'static str {
        match self {
            Tab::Emoji => "emoji",
            Tab::Gif => "gif",
            Tab::Sticker => "sticker",
        }
    }

    fn from_key(key: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|tab| tab.key() == key)
    }

    fn label(self) -> String {
        match self {
            Tab::Emoji => tr("fun_picker.tab_emoji"),
            Tab::Gif => tr("fun_picker.tab_gif"),
            Tab::Sticker => tr("fun_picker.tab_sticker"),
        }
    }

    fn placeholder(self) -> String {
        match self {
            Tab::Emoji => tr("fun_picker.search_emoji"),
            Tab::Gif => tr("fun_picker.search_gifs"),
            Tab::Sticker => tr("fun_picker.search_stickers"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StickerChip {
    Popular,
    Category(&'static str),
}

enum GifState {
    Loading,
    Ready(Vec<Gif>),
    Failed,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EmojiRow {
    Header(&'static str),
    Cells(Vec<String>),
}

pub enum FunPickerEvent {
    Emoji(String),
    Image(RemoteImage),
    /// A sticker with a text of the user, as PNG.
    EditedSticker(Vec<u8>),
}

pub struct FunPicker {
    app: Entity<AppState>,
    input: Entity<InputState>,
    tab: Tab,
    query: String,
    /// The Emoji tab shows the org emoji alone.
    custom_only: bool,
    recent: emoji::Recent,
    popover: Option<WeakEntity<PopoverState>>,
    skin_tone: u8,
    tone_menu: Option<(String, Point<Pixels>)>,
    /// The right click menu of an org emoji.
    org_menu: Option<(String, Point<Pixels>)>,
    emoji_rows: Vec<EmojiRow>,
    emoji_scroll: UniformListScrollHandle,
    /// The section last clicked and where its list lands. A short last section never reaches the top.
    clicked_section: Option<(usize, Pixels)>,
    gifs: GifState,
    gif_generation: u64,
    gif_task: Option<Task<()>>,
    chip: StickerChip,
    sticker_rows: Vec<Vec<&'static Sticker>>,
    sticker_scroll: UniformListScrollHandle,
    sticker_editor: Option<(Entity<StickerEditor>, Subscription)>,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<FunPickerEvent> for FunPicker {}

fn chunked(glyphs: Vec<String>) -> Vec<EmojiRow> {
    glyphs
        .chunks(EMOJI_COLUMNS)
        .map(|chunk| EmojiRow::Cells(chunk.to_vec()))
        .collect()
}

/// The Custom tab's filter: match the name, with or without the colons.
fn matching_custom(query: &str, custom: &[String]) -> Vec<String> {
    let name = query.trim_matches(':').to_lowercase();
    custom
        .iter()
        .filter(|key| {
            chatsvc::custom_emoji(key)
                .is_some_and(|emoji| emoji.name.to_lowercase().contains(&name))
        })
        .cloned()
        .collect()
}

fn emoji_rows(query: &str, recent: &[String], custom: &[String]) -> Vec<EmojiRow> {
    if !query.is_empty() {
        let found = emoji::suggestions(
            query.trim_matches(':'),
            recent,
            custom,
            EMOJI_SEARCH_LIMIT,
            EMOJI_COLUMNS,
        )
        .into_iter()
        .map(|found| match found {
            emoji::Suggestion::BuiltIn(found) => found.glyph.to_owned(),
            emoji::Suggestion::Custom { key, .. } => key,
        })
        .collect();
        return chunked(found);
    }
    let mut rows = Vec::new();
    if !recent.is_empty() {
        rows.push(EmojiRow::Header(RECENT_LABEL));
        rows.extend(chunked(recent.to_vec()));
    }
    for category in emoji::categories() {
        rows.push(EmojiRow::Header(category.label));
        let glyphs = category.glyphs.into_iter().map(str::to_owned).collect();
        rows.extend(chunked(glyphs));
    }
    rows
}

/// The label, picture and first row of each section, for the bar above the list.
fn sections(rows: &[EmojiRow]) -> Vec<(&'static str, String, usize)> {
    rows.iter()
        .zip(rows.iter().skip(1))
        .enumerate()
        .filter_map(|(row, pair)| match pair {
            (EmojiRow::Header(RECENT_LABEL), _) => Some((RECENT_LABEL, RECENT_TAB.to_owned(), row)),
            (EmojiRow::Header(label), EmojiRow::Cells(glyphs)) => {
                Some((*label, glyphs.first()?.clone(), row))
            }
            _ => None,
        })
        .collect()
}

fn sticker_rows(query: &str, chip: StickerChip) -> Vec<Vec<&'static Sticker>> {
    let stickers = if !query.is_empty() {
        stickers::search(query)
    } else {
        match chip {
            StickerChip::Popular => stickers::popular(),
            StickerChip::Category(category) => stickers::in_category(category),
        }
    };
    stickers
        .chunks(STICKER_COLUMNS)
        .map(<[&Sticker]>::to_vec)
        .collect()
}

/// Indices per column; each item goes to the currently shortest column.
fn masonry(heights: &[f32], columns: usize) -> Vec<Vec<usize>> {
    let mut layout: Vec<Vec<usize>> = vec![Vec::new(); columns];
    let mut totals = vec![0_f32; columns];
    for (index, height) in heights.iter().enumerate() {
        let shortest = totals
            .iter()
            .enumerate()
            .min_by(|left, right| left.1.total_cmp(right.1))
            .map_or(0, |(column, _)| column);
        layout[shortest].push(index);
        totals[shortest] += height + GIF_GAP;
    }
    layout
}

fn gif_tile_width() -> f32 {
    (CONTENT_WIDTH - GIF_GAP * (GIF_COLUMNS - 1) as f32) / GIF_COLUMNS as f32
}

fn gif_tile_height(gif: &Gif) -> f32 {
    let ratio = gif.preview_height as f32 / gif.preview_width.max(1) as f32;
    (gif_tile_width() * ratio).clamp(GIF_MIN_HEIGHT, GIF_MAX_HEIGHT)
}

fn sticker_tile_size() -> f32 {
    (CONTENT_WIDTH - STICKER_GAP * (STICKER_COLUMNS - 1) as f32) / STICKER_COLUMNS as f32
}

fn section_header(label: &'static str) -> Div {
    div()
        .h(px(EMOJI_ROW))
        .flex()
        .items_end()
        .pb(px(4.))
        .text_size(theme::text_caption())
        .text_color(theme::text_muted())
        .child(tr(label))
}

/// Not every GIF comes with a title.
fn gif_name(gif: &Gif) -> String {
    let title = Some(gif.title.trim()).filter(|title| !title.is_empty());
    title.unwrap_or("GIF").to_owned()
}

impl FunPicker {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(Tab::Emoji.placeholder()));
        let subscriptions = [
            cx.subscribe(&app, Self::on_app_event),
            cx.subscribe_in(&input, window, Self::on_input_event),
            cx.observe_global_in::<ActiveLocale>(window, |this, window, cx| {
                this.input.update(cx, |input, cx| {
                    input.set_placeholder(this.tab.placeholder(), window, cx);
                });
                if this.tab == Tab::Emoji && !this.query.is_empty() {
                    this.refresh(false, cx);
                }
            }),
        ];
        let recent = emoji::Recent::load(&app.read(cx).store);
        let skin_tone = teams_core::skin_tone(&app.read(cx).store);
        FunPicker {
            app,
            input,
            tab: Tab::Emoji,
            query: String::new(),
            custom_only: false,
            emoji_rows: emoji_rows("", &recent.glyphs(), &[]),
            recent,
            popover: None,
            skin_tone,
            tone_menu: None,
            org_menu: None,
            emoji_scroll: UniformListScrollHandle::new(),
            clicked_section: None,
            gifs: GifState::Loading,
            gif_generation: 0,
            gif_task: None,
            chip: StickerChip::Popular,
            sticker_rows: sticker_rows("", StickerChip::Popular),
            sticker_scroll: UniformListScrollHandle::new(),
            sticker_editor: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn set_popover(&mut self, popover: WeakEntity<PopoverState>) {
        self.popover = Some(popover);
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.app.read(cx).store.clone();
        self.recent.reload(&store);
        self.skin_tone = teams_core::skin_tone(&store);
        self.app.update(cx, AppState::load_custom_emoji);
        self.custom_only = false;
        self.tab = store
            .meta(TAB_KEY)
            .ok()
            .flatten()
            .and_then(|key| Tab::from_key(&key))
            .unwrap_or(Tab::Emoji);
        self.show_tab(window, cx);
    }

    pub fn open_gifs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset(window, cx);
        self.set_tab(Tab::Gif, window, cx);
    }

    /// Without org emoji, and without the right to add one, there is no switch for them.
    fn has_custom_emoji(&self, cx: &App) -> bool {
        let app = self.app.read(cx);
        app.has_custom_emoji_switch() || app.may_add_org_emoji()
    }

    fn add_org_emoji(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(window, cx);
        choose_org_emoji(self.app.clone(), window, cx);
    }

    fn render_org_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (key, position) = self.org_menu.clone()?;
        let view = cx.entity().downgrade();
        let deleted = key.clone();
        let delete = cx.listener(move |this: &mut Self, _: &ClickEvent, window, cx| {
            this.org_menu = None;
            this.dismiss(window, cx);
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

    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if tab == self.tab {
            return;
        }
        self.tab = tab;
        let _ = self.app.read(cx).store.set_meta(TAB_KEY, tab.key());
        self.show_tab(window, cx);
    }

    fn show_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sticker_editor = None;
        self.query.clear();
        let placeholder = self.tab.placeholder();
        self.input.update(cx, |state, cx| {
            state.set_value("", window, cx);
            state.set_placeholder(placeholder, window, cx);
            state.focus(window, cx);
        });
        self.refresh(false, cx);
    }

    fn refresh(&mut self, debounce: bool, cx: &mut Context<Self>) {
        self.tone_menu = None;
        self.org_menu = None;
        match self.tab {
            Tab::Emoji => {
                self.rebuild_emoji_rows(cx);
                self.emoji_scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
            Tab::Gif => self.search_gifs(debounce, cx),
            Tab::Sticker => {
                self.sticker_rows = sticker_rows(&self.query, self.chip);
                self.sticker_scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
        }
        cx.notify();
    }

    fn rebuild_emoji_rows(&mut self, cx: &App) {
        let custom = &self.app.read(cx).offered_custom_emoji();
        self.emoji_rows = if self.custom_only {
            chunked(matching_custom(&self.query, custom))
        } else {
            emoji_rows(&self.query, &self.recent.reaction_glyphs(custom), custom)
        };
    }

    fn on_app_event(&mut self, _: Entity<AppState>, event: &AppEvent, cx: &mut Context<Self>) {
        match event {
            // Keeps the scroll position: the catalog can arrive while browsing.
            AppEvent::CustomEmoji => {
                self.custom_only &= self.has_custom_emoji(cx);
                self.rebuild_emoji_rows(cx);
                cx.notify();
            }
            // The name of who added the emoji can arrive.
            AppEvent::Refresh if self.org_menu.is_some() => cx.notify(),
            AppEvent::Images(_) if self.app.read(cx).has_offered_custom_emoji() => cx.notify(),
            _ => {}
        }
    }

    fn request_visible_images(&self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        let directory = &self.app.read(cx).directory;
        let images: Vec<_> = self.emoji_rows[range]
            .iter()
            .filter_map(|row| match row {
                EmojiRow::Cells(glyphs) => Some(glyphs),
                EmojiRow::Header(_) => None,
            })
            .flatten()
            .filter(|glyph| chatsvc::custom_emoji(glyph).is_some())
            .filter_map(|glyph| custom_emoji_image(glyph))
            .filter(|image| directory.image(&image.url).is_none())
            .collect();
        if !images.is_empty() {
            let app = self.app.clone();
            cx.defer(move |cx| app.update(cx, |state, cx| state.request_images(images, cx)));
        }
    }

    fn on_input_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                let query = input.read(cx).value().trim().to_owned();
                if query != self.query {
                    self.query = query;
                    self.refresh(true, cx);
                }
            }
            InputEvent::PressEnter { .. } if self.tab == Tab::Emoji => {
                let first = self.emoji_rows.iter().find_map(|row| match row {
                    EmojiRow::Cells(glyphs) => glyphs.first().cloned(),
                    EmojiRow::Header(_) => None,
                });
                if let Some(glyph) = first.filter(|_| !self.query.is_empty()) {
                    self.pick_emoji(&glyph, cx);
                }
            }
            _ => {}
        }
    }

    fn search_gifs(&mut self, debounce: bool, cx: &mut Context<Self>) {
        self.gif_generation += 1;
        let generation = self.gif_generation;
        self.gifs = GifState::Loading;
        let query = self.query.clone();
        let (demo, engine) = {
            let state = self.app.read(cx);
            (state.mode.demo, state.engine.clone())
        };
        self.gif_task = Some(cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor().timer(GIF_DEBOUNCE).await;
            }
            let outcome = gifs::search(engine, demo, query)
                .await
                .unwrap_or(Err(GifError::Failed));
            this.update(cx, |this, cx| {
                if this.gif_generation != generation {
                    return;
                }
                this.gifs = match outcome {
                    Ok(found) => GifState::Ready(found),
                    Err(GifError::Disabled) => GifState::Disabled,
                    Err(GifError::Failed) => GifState::Failed,
                };
                cx.notify();
            })
            .ok();
        }));
    }

    fn pick_emoji(&mut self, glyph: &str, cx: &mut Context<Self>) {
        self.recent.push(&emoticons::without_tone(glyph));
        self.refresh(false, cx);
        cx.emit(FunPickerEvent::Emoji(glyph.to_owned()));
    }

    fn pick_tone(&mut self, glyph: &str, tone: u8, cx: &mut Context<Self>) {
        self.skin_tone = tone;
        self.app
            .update(cx, |state, cx| state.set_skin_tone(tone, cx));
        self.pick_emoji(&emoticons::with_tone(glyph, tone), cx);
    }

    fn render_tone_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (glyph, position) = self.tone_menu.clone()?;
        let (pick_view, dismiss_view) = (cx.entity().downgrade(), cx.entity().downgrade());
        Some(tone_choices(
            "fun-picker-tones",
            position,
            &glyph.clone(),
            self.skin_tone,
            Rc::new(move |tone, _, cx| {
                pick_view
                    .update(cx, |this, cx| this.pick_tone(&glyph, tone, cx))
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

    pub fn is_open(&self, cx: &App) -> bool {
        let popover = self.popover.as_ref().and_then(WeakEntity::upgrade);
        popover.is_some_and(|popover| popover.read(cx).is_open())
    }

    /// Escape closes the text editor of a sticker first, which does that itself.
    pub fn escape(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let closes = self.sticker_editor.is_none();
        if closes {
            self.dismiss(window, cx);
        }
        closes
    }

    fn dismiss(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(popover) = &self.popover {
            popover
                .update(cx, |state, cx| state.dismiss(window, cx))
                .ok();
        }
    }

    fn pick_image(&mut self, image: RemoteImage, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss(window, cx);
        cx.emit(FunPickerEvent::Image(image));
    }

    fn pick_sticker(
        &mut self,
        sticker: &'static Sticker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(edit) = &sticker.edit else {
            self.pick_image(RemoteImage::sticker(sticker), window, cx);
            return;
        };
        let editor = cx.new(|cx| StickerEditor::new(sticker, edit, window, cx));
        let subscription = cx.subscribe_in(&editor, window, Self::on_sticker_edit);
        self.sticker_editor = Some((editor, subscription));
        cx.notify();
    }

    fn on_sticker_edit(
        &mut self,
        _: &Entity<StickerEditor>,
        event: &StickerEditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sticker_editor = None;
        match event {
            StickerEditorEvent::Done(png) => {
                self.dismiss(window, cx);
                cx.emit(FunPickerEvent::EditedSticker(png.clone()));
            }
            StickerEditorEvent::Cancel => {
                self.input.update(cx, |input, cx| input.focus(window, cx));
                cx.notify();
            }
        }
    }

    fn select_chip(&mut self, chip: StickerChip, cx: &mut Context<Self>) {
        self.chip = chip;
        self.refresh(false, cx);
    }

    fn tab_button(&self, tab: Tab, cx: &mut Context<Self>) -> Stateful<Div> {
        let selected = tab == self.tab;
        div()
            .id(("fun-picker-tab", tab as usize))
            .role(Role::Tab)
            .aria_label(tab.label())
            .aria_selected(selected)
            .h(px(32.))
            .px(px(14.))
            .flex()
            .items_center()
            .cursor_pointer()
            .text_size(theme::text_label())
            .font_weight(FontWeight::SEMIBOLD)
            .border_b_2()
            .border_color(if selected {
                theme::accent()
            } else {
                transparent_black()
            })
            .text_color(if selected {
                theme::accent_text()
            } else {
                theme::text_muted()
            })
            .hover(|button| button.text_color(theme::text_strong()))
            .child(tab.label())
            .on_click(cx.listener(move |this, _, window, cx| this.set_tab(tab, window, cx)))
    }

    fn category(&self, custom_only: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = tr(if custom_only {
            "fun_picker.custom"
        } else {
            "fun_picker.all_emojis"
        });
        div()
            .id(("fun-picker-category", usize::from(custom_only)))
            .button_named(label.clone())
            .aria_toggled((self.custom_only == custom_only).into())
            .cursor_pointer()
            .when(self.custom_only == custom_only, |category| {
                category.text_color(theme::accent_text())
            })
            .hover(|category| category.text_color(theme::text()))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.custom_only = custom_only;
                this.refresh(false, cx);
            }))
    }

    fn search_field(&self) -> Div {
        div()
            .h(px(32.))
            .px(px(8.))
            .flex()
            .flex_none()
            .items_center()
            .rounded(px(8.))
            .bg(theme::popup_hover())
            .child(Input::new(&self.input).appearance(false).bordered(false))
    }

    fn message(text: String) -> Div {
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .items_center()
            .justify_center()
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .child(text)
    }

    fn scrolled(&self) -> Pixels {
        let state = self.emoji_scroll.0.borrow();
        let max = state.base_handle.max_offset().y.max(px(0.));
        (-state.base_handle.offset().y).clamp(px(0.), max)
    }

    /// The section at the top of the list, and whether its header has scrolled away.
    fn section_at_top(
        &self,
        sections: &[(&'static str, String, usize)],
        window: &Window,
    ) -> Option<(usize, bool)> {
        let row_height = f32::from(window.pixel_snap(px(EMOJI_ROW)));
        let top = f32::from(self.scrolled()) / row_height + 0.01;
        let section = sections
            .iter()
            .rposition(|(_, _, row)| *row as f32 <= top)?;
        Some((section, top - sections[section].2 as f32 > 0.02))
    }

    fn section_bar(
        &self,
        sections: &[(&'static str, String, usize)],
        active: Option<usize>,
        cx: &mut Context<Self>,
    ) -> Div {
        let clicked = (self.clicked_section)
            .filter(|(_, lands)| (*lands - self.scrolled()).abs() < px(1.))
            .map(|(section, _)| section);
        let active = clicked.or(active);
        let tabs = sections
            .iter()
            .enumerate()
            .map(|(section, (label, glyph, row))| {
                let (label, row) = (*label, *row);
                div()
                    .id(("fun-picker-section", section))
                    .button_named(tr(label))
                    .size(px(SECTION_TAB))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .text_size(theme::text_heading())
                    .font_family(theme::EMOJI_FONT_FAMILY)
                    .cursor_pointer()
                    .when(active == Some(section), |tab| tab.bg(theme::popup_hover()))
                    .hover(|tab| tab.bg(theme::popup_hover()))
                    .child(emoticons::picture(glyph, 16.))
                    .tooltip(move |window, cx| Tooltip::new(tr(label)).build(window, cx))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.emoji_scroll
                            .scroll_to_item_strict(row, ScrollStrategy::Top);
                        let max = this.emoji_scroll.0.borrow().base_handle.max_offset().y;
                        let top = window.pixel_snap(px(EMOJI_ROW)) * row as f32;
                        this.clicked_section = Some((section, top.min(max.max(px(0.)))));
                        cx.notify();
                    }))
            })
            .collect::<Vec<_>>();
        h_flex().flex_none().justify_between().children(tabs)
    }

    fn emoji_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let row = match &self.emoji_rows[index] {
            EmojiRow::Header(key) => {
                return section_header(key).into_any_element();
            }
            EmojiRow::Cells(glyphs) => glyphs,
        };
        let cells = row.iter().enumerate().map(|(column, glyph)| {
            let org_key = chatsvc::custom_emoji(glyph).map(|_| glyph.clone());
            let cell_id = index * EMOJI_COLUMNS + column;
            let toneable = emoticons::is_toneable(glyph);
            let shown = emoticons::with_tone(glyph, self.skin_tone);
            let picked = shown.clone();
            let custom_name = chatsvc::custom_emoji(glyph).map(|emoji| format!(":{}:", emoji.name));
            div()
                .id(("fun-picker-emoji", cell_id))
                .button_named(custom_name.clone().unwrap_or_else(|| shown.clone()))
                .relative()
                .size(px(EMOJI_CELL))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .text_size(theme::text_title())
                .font_family(theme::EMOJI_FONT_FAMILY)
                .cursor_pointer()
                .hover(|cell| cell.bg(theme::popup_hover()))
                .map(|cell| match custom_name {
                    Some(name) => cell
                        .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx))
                        .child(custom_image(glyph, &self.app.read(cx).directory, 22.)),
                    None => cell.child(emoticons::picture(&shown, 20.)),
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
                .on_press(cx.listener(move |this, _, _, cx| this.pick_emoji(&picked, cx)))
        });
        h_flex()
            .h(px(EMOJI_ROW))
            .gap(px(EMOJI_GAP))
            .children(cells)
            .into_any_element()
    }

    fn render_emoji(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.emoji_rows.is_empty() {
            let app = self.app.read(cx);
            let none_yet = self.custom_only && self.query.is_empty() && !app.custom_emoji_loading();
            if none_yet && app.may_add_org_emoji() {
                let press = cx.listener(|this, _, window, cx| this.add_org_emoji(window, cx));
                return add_prompt(Box::new(press)).into_any_element();
            }
            let text = if !self.query.is_empty() {
                tr_with("fun_picker.no_emoji_results", &[("query", &self.query)])
            } else if self.app.read(cx).custom_emoji_loading() {
                tr("new_chat.searching")
            } else {
                tr("fun_picker.no_emoji_found")
            };
            return Self::message(text).into_any_element();
        }
        let list = uniform_list(
            "fun-picker-emoji-list",
            self.emoji_rows.len(),
            cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                this.request_visible_images(range.clone(), cx);
                range
                    .map(|index| this.emoji_row(index, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.emoji_scroll)
        .size_full();
        let sections = sections(&self.emoji_rows);
        if sections.is_empty() {
            return list.into_any_element();
        }
        let top = self.section_at_top(&sections, window);
        let sticky = (top.filter(|(_, header_gone)| *header_gone)).map(|(section, _)| {
            section_header(sections[section].0)
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .bg(theme::popup())
        });
        v_flex()
            .size_full()
            .gap(px(4.))
            .child(self.section_bar(&sections, top.map(|(section, _)| section), cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    // The wheel moves the list without a redraw of this view.
                    .on_scroll_wheel(cx.listener(|_, _, _, cx| cx.notify()))
                    .child(list)
                    .children(sticky),
            )
            .into_any_element()
    }

    fn gif_tile(&self, gif: &Gif, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let picked = RemoteImage::gif(gif);
        div()
            .id(("fun-picker-gif", index))
            .button_named(gif_name(gif))
            .w(px(gif_tile_width()))
            .h(px(gif_tile_height(gif)))
            .flex_none()
            .rounded(px(TILE_RADIUS))
            .overflow_hidden()
            .bg(theme::popup_hover())
            .cursor_pointer()
            .hover(|tile| tile.opacity(0.85))
            .child(
                img(bounded(image_source(&gif.preview_url)))
                    .id(("fun-picker-gif-image", index))
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
            .on_press(
                cx.listener(move |this, _, window, cx| this.pick_image(picked.clone(), window, cx)),
            )
            .into_any_element()
    }

    fn gif_columns(columns: Vec<Vec<AnyElement>>) -> AnyElement {
        h_flex()
            .w_full()
            .items_start()
            .gap(px(GIF_GAP))
            .children(
                columns
                    .into_iter()
                    .map(|column| v_flex().gap(px(GIF_GAP)).children(column)),
            )
            .into_any_element()
    }

    fn render_gifs(&self, cx: &mut Context<Self>) -> AnyElement {
        let body = match &self.gifs {
            GifState::Loading => {
                let layout = masonry(&GIF_PLACEHOLDER_HEIGHTS, GIF_COLUMNS);
                Self::gif_columns(
                    layout
                        .into_iter()
                        .map(|column| {
                            column
                                .into_iter()
                                .map(|index| {
                                    div()
                                        .w(px(gif_tile_width()))
                                        .h(px(GIF_PLACEHOLDER_HEIGHTS[index]))
                                        .flex_none()
                                        .rounded(px(TILE_RADIUS))
                                        .bg(theme::popup_hover())
                                        .into_any_element()
                                })
                                .collect()
                        })
                        .collect(),
                )
            }
            GifState::Ready(found) if found.is_empty() => {
                let text = if self.query.is_empty() {
                    tr("fun_picker.no_gifs")
                } else {
                    tr_with("fun_picker.no_gifs_results", &[("query", &self.query)])
                };
                return Self::message(text).into_any_element();
            }
            GifState::Ready(found) => {
                let heights: Vec<f32> = found.iter().map(gif_tile_height).collect();
                let layout = masonry(&heights, GIF_COLUMNS);
                Self::gif_columns(
                    layout
                        .into_iter()
                        .map(|column| {
                            column
                                .into_iter()
                                .map(|index| self.gif_tile(&found[index], index, cx))
                                .collect()
                        })
                        .collect(),
                )
            }
            GifState::Failed => {
                return Self::message(tr("fun_picker.gifs_failed"))
                    .child(
                        div()
                            .id("fun-picker-gif-retry")
                            .button_named(tr("common.retry"))
                            .h(px(28.))
                            .px(px(12.))
                            .flex()
                            .items_center()
                            .rounded(px(6.))
                            .bg(theme::popup_hover())
                            .text_color(theme::text())
                            .cursor_pointer()
                            .hover(|button| button.bg(theme::border_strong()))
                            .child(tr("common.retry"))
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(false, cx))),
                    )
                    .into_any_element();
            }
            GifState::Disabled => {
                return Self::message(tr("fun_picker.gifs_disabled")).into_any_element();
            }
        };
        div()
            .id("fun-picker-gifs")
            .size_full()
            .overflow_y_scrollbar()
            .child(body)
            .into_any_element()
    }

    fn sticker_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let size = sticker_tile_size();
        let tiles = self.sticker_rows[index]
            .iter()
            .enumerate()
            .map(|(column, sticker)| {
                let sticker = *sticker;
                let editable = sticker.edit.is_some();
                div()
                    .id(("fun-picker-sticker", index * STICKER_COLUMNS + column))
                    .button_named(sticker.name)
                    .debug_selector(move || format!("fun-picker/sticker-{}", sticker.id))
                    .relative()
                    .size(px(size))
                    .flex_none()
                    .p(px(4.))
                    .rounded(px(TILE_RADIUS))
                    .bg(theme::popup_hover())
                    .cursor_pointer()
                    .hover(|tile| tile.bg(theme::border_strong()))
                    .child(
                        img(bounded(image_source(&sticker.preview_url())))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    )
                    .when(editable, |tile| {
                        tile.child(
                            div()
                                .absolute()
                                .right(px(4.))
                                .bottom(px(4.))
                                .size(px(EDIT_BADGE))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_full()
                                .bg(theme::surface_raised())
                                .child(symbol("edit", EDIT_BADGE * 0.6, theme::text())),
                        )
                    })
                    .on_press(cx.listener(move |this, _, window, cx| {
                        this.pick_sticker(sticker, window, cx)
                    }))
            });
        h_flex()
            .h(px(size + STICKER_GAP))
            .gap(px(STICKER_GAP))
            .children(tiles)
            .into_any_element()
    }

    fn chip_button(&self, chip: StickerChip, cx: &mut Context<Self>) -> Stateful<Div> {
        let (label, id) = match chip {
            StickerChip::Popular => (tr("fun_picker.popular"), "popular"),
            StickerChip::Category(category) => (stickers::category_label(category), category),
        };
        let selected = self.query.is_empty() && chip == self.chip;
        div()
            .id(ElementId::Name(format!("fun-picker-chip-{id}").into()))
            .button_named(label.clone())
            .aria_toggled(selected.into())
            .h(px(26.))
            .px(px(10.))
            .flex_none()
            .flex()
            .items_center()
            .rounded_full()
            .cursor_pointer()
            .text_size(theme::text_small())
            .when(selected, |button| {
                button.bg(theme::accent()).text_color(theme::on_accent())
            })
            .when(!selected, |button| {
                button
                    .bg(theme::popup_hover())
                    .text_color(theme::text_muted())
                    .hover(|button| button.text_color(theme::text_strong()))
            })
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| this.select_chip(chip, cx)))
    }

    fn render_stickers(&self, cx: &mut Context<Self>) -> AnyElement {
        let chips = std::iter::once(StickerChip::Popular)
            .chain(
                stickers::categories()
                    .into_iter()
                    .map(StickerChip::Category),
            )
            .map(|chip| self.chip_button(chip, cx))
            .collect::<Vec<_>>();
        let grid = if self.sticker_rows.is_empty() {
            Self::message(tr_with(
                "fun_picker.no_stickers_results",
                &[("query", &self.query)],
            ))
            .into_any_element()
        } else {
            uniform_list(
                "fun-picker-sticker-list",
                self.sticker_rows.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range
                        .map(|index| this.sticker_row(index, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.sticker_scroll)
            .size_full()
            .into_any_element()
        };
        v_flex()
            .size_full()
            .gap(px(8.))
            .child(
                h_flex()
                    .id("fun-picker-chips")
                    .w_full()
                    .flex_none()
                    .gap(px(6.))
                    .overflow_x_scroll()
                    .children(chips),
            )
            .child(div().flex_1().min_h_0().child(grid))
            .into_any_element()
    }
}

impl Render for FunPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((editor, _)) = &self.sticker_editor {
            return v_flex()
                .w(px(WIDTH))
                .h(px(HEIGHT))
                .p(px(2. * PADDING))
                .child(editor.clone());
        }
        let tabs = Tab::ALL.map(|tab| self.tab_button(tab, cx));
        let categories = (self.tab == Tab::Emoji && self.has_custom_emoji(cx))
            .then(|| [false, true].map(|custom_only| self.category(custom_only, cx)));
        let may_add = self.app.read(cx).may_add_org_emoji();
        let add = cx.listener(|this, _, window, cx| this.add_org_emoji(window, cx));
        let add = may_add.then(|| add_button(self.app.read(cx), Box::new(add)));
        let body = match self.tab {
            Tab::Emoji => self.render_emoji(window, cx),
            Tab::Gif => self.render_gifs(cx),
            Tab::Sticker => self.render_stickers(cx),
        };
        v_flex()
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .gap(px(8.))
            .p(px(PADDING))
            .child(h_flex().flex_none().gap(px(2.)).children(tabs))
            .child(self.search_field())
            .child(div().flex_1().min_h_0().child(body))
            .children(categories.map(|categories| {
                h_flex()
                    .flex_none()
                    .gap(px(12.))
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .children(categories)
                    .child(div().flex_1())
                    .children(add)
            }))
            .children(self.render_tone_menu(cx))
            .children(self.render_org_menu(cx))
            .when(self.tab == Tab::Gif, |picker| {
                picker.child(
                    div()
                        .flex_none()
                        .flex()
                        .justify_end()
                        .text_size(theme::text_caption())
                        .text_color(theme::text_faint())
                        .child(tr("fun_picker.powered_by_giphy")),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        EmojiRow, RECENT_LABEL, RECENT_TAB, STICKER_COLUMNS, StickerChip, Tab, emoji, emoji_rows,
        masonry, matching_custom, sections, sticker_rows,
    };

    #[test]
    fn tabs_round_trip_through_their_keys() {
        for tab in Tab::ALL {
            assert_eq!(Tab::from_key(tab.key()), Some(tab));
        }
        assert_eq!(Tab::from_key("unknown"), None);
    }

    #[test]
    fn masonry_fills_the_shortest_column() {
        let layout = masonry(&[100., 50., 50., 50.], 2);
        assert_eq!(layout, vec![vec![0, 3], vec![1, 2]]);
    }

    #[test]
    fn emoji_rows_lead_with_recent_and_filter_by_query() {
        let recent = vec!["\u{1F44D}".to_owned()];
        let rows = emoji_rows("", &recent, &[]);
        assert!(matches!(rows[0], EmojiRow::Header("fun_picker.recent")));
        assert!(matches!(&rows[1], EmojiRow::Cells(cells) if cells == &recent));
        let sections = sections(&rows);
        assert_eq!(sections.len(), emoji::categories().len() + 1);
        assert_eq!(sections[0], (RECENT_LABEL, RECENT_TAB.to_owned(), 0));
        assert_eq!(sections[1].2, 2);
        let found = emoji_rows("thumbs", &recent, &[]);
        assert!(!found.is_empty());
        assert!(found.iter().all(|row| matches!(row, EmojiRow::Cells(_))));
    }

    #[test]
    fn org_emoji_are_found_by_name() {
        let custom = vec!["team-party;0-demo-d2-abc".to_owned()];
        assert_eq!(matching_custom("", &custom), custom);
        assert_eq!(matching_custom(":Team-Par", &custom), custom);
        assert!(matching_custom("coffee", &custom).is_empty());
        let found = emoji_rows("team-par", &[], &custom);
        assert!(matches!(&found[0], EmojiRow::Cells(cells) if cells[0] == custom[0]));
    }

    #[test]
    fn partial_org_matches_do_not_lead_the_search() {
        let custom = vec!["broken-heart-server;0-demo-d2-abc".to_owned()];
        let cells: Vec<String> = emoji_rows("heart", &[], &custom)
            .into_iter()
            .flat_map(|row| match row {
                EmojiRow::Cells(cells) => cells,
                EmojiRow::Header(_) => Vec::new(),
            })
            .collect();
        assert_ne!(cells[0], custom[0]);
        assert!(cells.contains(&custom[0]));
    }

    #[test]
    fn picker_search_follows_language_changes() {
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("de");
        assert_eq!(Tab::Emoji.placeholder(), "Emoji suchen");
        app_base::ui_locale::apply_locale("en");
        assert_eq!(Tab::Emoji.placeholder(), "Search emoji");
        assert_eq!(Tab::Gif.placeholder(), "Search GIFs");
        assert_eq!(Tab::Sticker.placeholder(), "Search stickers");
    }

    #[gpui_kit::test]
    fn open_picker_follows_language_changes_without_retyping(cx: &mut gpui_kit::TestAppContext) {
        use super::{AppState, FunPicker};
        use crate::app_state::Mode;
        use app_base::ui_locale::LocalePreference;
        use gpui_kit::{AppContext as _, test::TestWindowExt as _};
        use std::sync::Arc;
        use store::Store;

        let _guard = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (picker, cx) = cx.add_window_view(|window, cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            FunPicker::new(app, window, cx)
        });
        cx.update(|window, cx| {
            crate::active_locale::set_preference(LocalePreference::Fixed("de"), &store, cx);
            picker.update(cx, |picker, cx| picker.reset(window, cx));
            window.input("daumen", cx);
        });
        cx.update(|_, cx| {
            assert_eq!(picker.read(cx).query, "daumen");
            assert!(!picker.read(cx).emoji_rows.is_empty());
            crate::active_locale::set_preference(LocalePreference::Fixed("en"), &store, cx);
        });
        cx.update(|_, cx| {
            let picker = picker.read(cx);
            let input = picker.input.read(cx);
            assert_eq!(input.value(), "daumen");
            assert!(picker.emoji_rows.is_empty());
            assert_eq!(input.presentation().placeholder().as_ref(), "Search emoji");
        });
    }

    #[test]
    fn sticker_rows_hold_four_and_search_spans_categories() {
        let popular = sticker_rows("", StickerChip::Popular);
        assert_eq!(popular.len(), 2);
        assert_eq!(popular[0].len(), STICKER_COLUMNS);
        let found = sticker_rows("coffee", StickerChip::Category("Clippy"));
        assert!(
            found
                .iter()
                .flatten()
                .any(|sticker| sticker.id == "Octocorn_Coffee")
        );
    }

    #[gpui_kit::test]
    fn who_may_not_add_an_emoji_sees_no_switch_for_none(cx: &mut gpui_kit::TestAppContext) {
        use super::{AppState, FunPicker};
        use crate::app_state::Mode;
        use gpui_kit::AppContext as _;
        use std::sync::Arc;
        use store::Store;

        cx.update(gpui_kit::init);
        for demo in [false, true] {
            let store = Arc::new(Store::open_in_memory().unwrap());
            let mode = Mode {
                demo,
                ..Mode::default()
            };
            let (picker, cx) = cx.add_window_view(|window, cx| {
                let app = cx.new(|_| {
                    let mut state = AppState::new(store.clone(), mode);
                    state.custom_emoji.clear();
                    state
                });
                FunPicker::new(app, window, cx)
            });
            picker.update(cx, |picker, cx| {
                picker.custom_only = true;
                picker.refresh(false, cx);
            });
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds("add-org-emoji").is_some(), demo);
            assert_eq!(cx.debug_bounds("add-first-org-emoji").is_some(), demo);
        }
    }

    #[gpui_kit::test]
    fn an_editable_sticker_takes_a_text_first(cx: &mut gpui_kit::TestAppContext) {
        use super::{AppState, FunPicker, FunPickerEvent};
        use crate::app_state::Mode;
        use gpui_kit::http_client::{FakeHttpClient, Response};
        use gpui_kit::{AppContext as _, Modifiers, test::TestWindowExt as _};
        use std::{cell::RefCell, rc::Rc, sync::Arc};
        use store::Store;

        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_http_client(FakeHttpClient::create(|_| async {
                let mut png = std::io::Cursor::new(Vec::new());
                image::RgbaImage::from_pixel(334, 250, image::Rgba([255; 4]))
                    .write_to(&mut png, image::ImageFormat::Png)
                    .unwrap();
                Ok(Response::builder()
                    .status(200)
                    .body(png.into_inner().into())
                    .unwrap())
            }));
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (picker, cx) = cx.add_window_view(|window, cx| {
            let app = cx.new(|_| AppState::new(store.clone(), Mode::default()));
            FunPicker::new(app, window, cx)
        });
        let sent = Rc::new(RefCell::new(Vec::new()));
        cx.update(|window, cx| {
            let sent = sent.clone();
            cx.subscribe(&picker, move |_, event: &FunPickerEvent, _| {
                sent.borrow_mut().push(match event {
                    FunPickerEvent::EditedSticker(png) => {
                        image::load_from_memory(png).unwrap().into_rgba8()
                    }
                    _ => panic!("no edited sticker"),
                });
            })
            .detach();
            picker.update(cx, |picker, cx| picker.set_tab(Tab::Sticker, window, cx));
        });
        cx.run_until_parked();
        let open = |cx: &mut gpui_kit::VisualTestContext| {
            let tile = cx
                .debug_bounds("fun-picker/sticker-OfficeDrama_HighFive")
                .unwrap();
            cx.simulate_click(tile.center(), Modifiers::default());
            cx.run_until_parked();
            assert!(picker.read_with(cx, |picker, _| picker.sticker_editor.is_some()));
        };
        open(cx);
        cx.simulate_keystrokes("escape");
        assert!(picker.read_with(cx, |picker, _| picker.sticker_editor.is_none()));
        open(cx);
        cx.update(|window, cx| window.input("Well done", cx));
        cx.run_until_parked();
        let done = cx.debug_bounds("fun-picker/sticker-done").unwrap();
        cx.simulate_click(done.center(), Modifiers::default());
        cx.run_until_parked();
        let sent = sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].dimensions(), (334, 250));
        assert!(sent[0].pixels().any(|pixel| pixel.0[0] < 128), "has a text");
    }
}
