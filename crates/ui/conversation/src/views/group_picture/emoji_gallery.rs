//! A group picture made from an emoji.

use std::ops::Range;

use app_ui_kit::scroll_edge::{EdgeTags, edge_lines};
use gpui_kit::component::h_flex;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::*;

use super::super::reaction_picker::emoji_name;
use super::grid::{TILE_SIZE, TileState, choice, download, step};
use super::{DIALOG_PADDING, GroupPictureForm, NOT_LOADED};
use crate::i18n::tr;
use crate::{emoji, emoticons, theme};

pub const GROUP_PICTURE_EMOJI: &str = "shell/islands/main/group-picture-emoji";
/// As many as in Teams web.
const COLUMNS: usize = 8;
const COLUMN_GAP: f32 = 8.;
const ROW_HEIGHT: f32 = TILE_SIZE + 4.;
const EMOJI_SIZE: f32 = 32.;
const EDGES: EdgeTags = EdgeTags {
    start: "group-picture-emoji/line-top",
    end: "group-picture-emoji/line-bottom",
};

enum Row {
    Header(&'static str),
    Tiles(Range<usize>),
}

pub(super) struct EmojiGallery {
    glyphs: Vec<(&'static str, FocusHandle)>,
    rows: Vec<Row>,
    scroll: UniformListScrollHandle,
    chosen: Option<usize>,
    /// Where the Tab key goes.
    stop: usize,
}

impl EmojiGallery {
    /// Teams offers the emoji that it has a picture of, without skin tones.
    pub(super) fn new(cx: &App) -> Self {
        let mut glyphs = Vec::new();
        let mut rows = Vec::new();
        for category in emoji::categories() {
            let start = glyphs.len();
            let known = (category.glyphs.into_iter())
                .filter(|glyph| emoticons::large_image_url(glyph).is_some());
            glyphs.extend(known.map(|glyph| (glyph, cx.focus_handle())));
            if glyphs.len() > start {
                rows.push(Row::Header(category.label));
                let tiles = (start..glyphs.len()).step_by(COLUMNS);
                rows.extend(tiles.map(|at| Row::Tiles(at..(at + COLUMNS).min(glyphs.len()))));
            }
        }
        EmojiGallery {
            glyphs,
            rows,
            scroll: UniformListScrollHandle::new(),
            chosen: None,
            stop: 0,
        }
    }

    pub(super) fn forget_choice(&mut self) {
        self.chosen = None;
    }

    fn scroll_to_stop(&self) {
        // With the title above the first row.
        let row = match self.stop {
            0 => 0,
            stop => self.row_of(stop),
        };
        (self.scroll).scroll_to_item(row, ScrollStrategy::Nearest);
    }

    fn row_of(&self, tile: usize) -> usize {
        let holds = |row: &Row| matches!(row, Row::Tiles(tiles) if tiles.contains(&tile));
        self.rows.iter().position(holds).unwrap_or_default()
    }
}

impl GroupPictureForm {
    pub(super) fn show_emoji(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gallery = self.emoji.get_or_insert_with(|| EmojiGallery::new(cx));
        if let Some((_, focus)) = gallery.glyphs.get(gallery.stop) {
            window.focus(focus, cx);
            gallery.scroll_to_stop();
        }
        self.shows_emoji = true;
        cx.notify();
    }

    fn choose_emoji(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(gallery) = &mut self.emoji else {
            return;
        };
        let Some(url) = emoticons::large_image_url(gallery.glyphs[index].0) else {
            return;
        };
        let demo = self.app.read(cx).mode.demo;
        let client = cx.http_client();
        let read_number = self.start_reading();
        if let Some(gallery) = &mut self.emoji {
            gallery.chosen = Some(index);
            gallery.stop = index;
        }
        cx.notify();
        let picture = cx.background_executor().spawn(async move {
            match demo {
                true => app_demo::demo_group_pictures::picture(index),
                false => download(client, url).await,
            }
        });
        cx.spawn(async move |this, cx| {
            let picture = picture.await;
            this.update(cx, |this, cx| {
                if read_number != this.reads {
                    return;
                }
                this.reading = false;
                match picture {
                    Some(picture) => this.show_offered(&picture, cx),
                    None => {
                        this.chosen = None;
                        this.problem = Some(NOT_LOADED);
                    }
                }
                if let Some(gallery) = &mut this.emoji
                    && this.chosen.is_none()
                {
                    gallery.forget_choice();
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn emoji_grid(&self, room: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let gallery = self.emoji.as_ref()?;
        let list = uniform_list(
            "group-picture-emoji-rows",
            gallery.rows.len(),
            cx.processor(|form, range, _, cx| form.emoji_rows(range, cx)),
        )
        .track_scroll(&gallery.scroll)
        .w_full()
        .h(px(room))
        .px(px(DIALOG_PADDING));
        let handle = gallery.scroll.0.borrow().base_handle.clone();
        let area = div()
            .id("group-picture-emoji")
            .role(Role::RadioGroup)
            .aria_label(tr("group_picture.select_emoji"))
            .relative()
            .mx(px(-DIALOG_PADDING))
            .on_key_down(cx.listener(|form, event: &KeyDownEvent, window, cx| {
                form.go_to_emoji(event, window, cx)
            }))
            .child(list)
            .vertical_scrollbar(&handle)
            .child(edge_lines(&handle, Axis::Vertical, EDGES));
        Some(area.into_any_element())
    }

    fn emoji_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<Div> {
        let Some(gallery) = &self.emoji else {
            return Vec::new();
        };
        let is_drawn = range.contains(&gallery.row_of(gallery.stop));
        let first_drawn = gallery.rows[range.clone()]
            .iter()
            .find_map(|row| match row {
                Row::Tiles(tiles) => Some(tiles.start),
                Row::Header(_) => None,
            });
        // The Tab key must find one of those that are drawn.
        let stop = match is_drawn {
            true => gallery.stop,
            false => first_drawn.unwrap_or(gallery.stop),
        };
        let rows = gallery.rows[range].iter().map(|row| match row {
            Row::Header(label) => h_flex()
                .h(px(ROW_HEIGHT))
                .flex_none()
                .items_end()
                .pb(px(6.))
                .text_size(theme::text_caption())
                .text_color(theme::text_muted())
                .child(tr(label)),
            Row::Tiles(tiles) => h_flex()
                .h(px(ROW_HEIGHT))
                .flex_none()
                .gap(px(COLUMN_GAP))
                .children(tiles.clone().map(|index| {
                    let (glyph, focus) = &gallery.glyphs[index];
                    let state = TileState {
                        name: emoji_name(glyph),
                        chosen: gallery.chosen == Some(index),
                        focus: focus.clone(),
                        is_stop: index == stop,
                    };
                    let id = ("group-picture-emoji-tile", index).into();
                    let tag = format!("{GROUP_PICTURE_EMOJI}/{index}");
                    choice(
                        id,
                        state,
                        cx.listener(move |form, _, _, cx| form.choose_emoji(index, cx)),
                    )
                    .debug_selector(move || tag)
                    .child(emoticons::picture(glyph, EMOJI_SIZE))
                })),
        });
        rows.collect()
    }

    fn go_to_emoji(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(gallery) = &mut self.emoji else {
            return;
        };
        let has_keys = |(_, focus): &(&str, FocusHandle)| focus.is_focused(window);
        let Some(here) = gallery.glyphs.iter().position(has_keys) else {
            return;
        };
        let tiles = gallery.rows.iter().filter_map(|row| match row {
            Row::Tiles(tiles) => Some(tiles.clone()),
            Row::Header(_) => None,
        });
        let Some(next) = step(&tiles.collect::<Vec<_>>(), here, &event.keystroke) else {
            return;
        };
        cx.stop_propagation();
        gallery.stop = next;
        gallery.scroll_to_stop();
        window.focus(&gallery.glyphs[next].1, cx);
        cx.notify();
    }
}
