use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::blocks::{Block, Inline, StyleFlags, TableCell};
use super::flow_text::{FlowSegment, FlowText};
use super::hooks::jump_to_quoted;
use super::selectable::{Pill, SelectableRichText};
use super::syntax::{self, Token};
use crate::widgets::symbol;
use app_base::emoji::fluent;
use app_base::theme;

const LIST_GAP: f32 = 2.;
const INDENT_STEP: f32 = teams_core::INDENT_PIXELS as f32;
const MARKER_WIDTH: f32 = 18.;
const WIDE_MARKER_WIDTH: f32 = 26.;
const BULLETS: [&str; 3] = ["\u{2022}", "\u{25e6}", "\u{25aa}"];
const MIN_CONTRAST: f32 = 4.5;
const HIGHLIGHT_ALPHA: f32 = 0.3;
const CODE_LINE_PADDING_X: f32 = 6.;
const CODE_LINE_PADDING_Y: f32 = 4.;
const CODE_LINE_RADIUS: f32 = 4.;
const COPIED_SHOWN: std::time::Duration = std::time::Duration::from_millis(1500);

// shortcut: one "Copied" at a time app-wide, which is all a click can produce.
// The click number lets a later click on the same block keep "Copied" for its full time.
static COPIED_BLOCK: std::sync::Mutex<Option<(String, u64)>> = std::sync::Mutex::new(None);
static COPY_CLICKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub const CODE_LINE_TAG: &str = "message/code-line";
pub const CODE_BLOCK_TAG: &str = "message/code-block";
pub const CODE_BODY_TAG: &str = "message/code-block-body";
pub const CODE_LINES_TAG: &str = "message/code-block-lines";

pub fn render_blocks(blocks: &[Block], id: &str, own: bool, cx: &App) -> AnyElement {
    render_block_list(blocks, id, own, 0, cx)
}

fn render_block_list(blocks: &[Block], id: &str, own: bool, depth: usize, cx: &App) -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(6.))
        .children(
            blocks
                .iter()
                .enumerate()
                .map(|(index, block)| render_block(block, format!("{id}-{index}"), own, depth, cx)),
        )
        .into_any_element()
}

fn render_block(block: &Block, id: String, own: bool, depth: usize, cx: &App) -> AnyElement {
    match block {
        Block::Paragraph(inline) => render_inline(inline, id, own, cx),
        Block::Heading { level, inline } => div()
            .w_full()
            .text_size(px(heading_size(*level)))
            .line_height(relative(1.3))
            .font_weight(FontWeight::BOLD)
            .child(render_inline(inline, id, own, cx))
            .into_any_element(),
        Block::Code { language, code } => render_code(language.as_deref(), code, id, own, cx),
        Block::CodeLine { code } => render_code_line(code, id, own, cx),
        Block::Reply {
            message_id,
            children,
        } => div()
            .id(SharedString::from(format!("{id}-reply")))
            .w_full()
            .when_some(message_id.clone(), |quote, message_id| {
                quote
                    .cursor_pointer()
                    .hover(|quote| quote.bg(theme::row_hover()))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        jump_to_quoted(message_id.clone(), cx);
                    })
            })
            .px(px(8.))
            .py(px(3.))
            .border_l(px(3.))
            .border_color(theme::accent())
            .rounded_r(px(4.))
            .bg(theme::quote_fill())
            .text_size(px(12.5))
            .text_color(theme::text_muted())
            .child(render_block_list(children, &id, own, depth, cx))
            .into_any_element(),
        Block::Quote(children) => div()
            .w_full()
            .px(px(8.))
            .py(px(2.))
            .border_l(px(3.))
            .border_color(theme::border_strong())
            .rounded_r(px(4.))
            .bg(theme::quote_fill())
            .text_color(theme::text_soft())
            .child(render_block_list(children, &id, own, depth, cx))
            .into_any_element(),
        Block::Indent { level, children } => div()
            .w_full()
            .pl(px(f32::from(*level) * INDENT_STEP))
            .child(render_block_list(children, &id, own, depth, cx))
            .into_any_element(),
        Block::List {
            ordered,
            start,
            items,
        } => render_list(*ordered, *start, items, &id, own, depth, cx),
        Block::Image { .. } => div().into_any_element(),
        Block::Table { header, rows } => render_table(*header, rows, &id, own, cx, &|_| None),
        Block::Rule => div()
            .w_full()
            .h(px(1.))
            .my(px(2.))
            .bg(theme::rule(own))
            .into_any_element(),
    }
}

fn heading_size(level: u8) -> f32 {
    match level {
        1 => 18.,
        2 => 16.,
        _ => 14.,
    }
}

fn render_code(language: Option<&str>, code: &str, id: String, own: bool, cx: &App) -> AnyElement {
    let highlights = language
        .and_then(|language| syntax::highlight(code, language))
        .unwrap_or_default()
        .into_iter()
        .map(|(range, token)| (range, token_style(token)))
        .collect();
    let numbers = (1..=code.split('\n').count())
        .map(|number| number.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    // Lines do not wrap, so the numbers stay beside their lines; a long line scrolls sideways
    // and a tall block scrolls up and down with its numbers.
    let rows = h_flex()
        .w_full()
        // The scroll area is a row flex box: without this the rows stretch to its height and
        // never overflow vertically.
        .self_start()
        .items_start()
        .py(px(8.))
        .child(
            div()
                .flex_none()
                .pl(px(10.))
                .pr(px(10.))
                .text_right()
                .text_color(code_meta(own))
                .child(numbers),
        )
        .child(
            // flex_none keeps the text at its natural width so it overflows the scroll area
            // instead of being squeezed to the block's width.
            div()
                .flex_none()
                .pr(px(10.))
                .whitespace_nowrap()
                .debug_selector(|| CODE_LINES_TAG.into())
                .child(SelectableRichText::new(
                    ElementId::Name(id.clone().into()),
                    code.to_owned(),
                    highlights,
                )),
        );
    let body = CodeBody {
        id: ElementId::Name(format!("{id}-body").into()),
        rows,
    };
    v_flex()
        .debug_selector(|| CODE_BLOCK_TAG.into())
        .w_full()
        .rounded(px(8.))
        .overflow_hidden()
        .border_1()
        .border_color(theme::code_frame())
        .bg(theme::code_surface())
        .text_color(theme::text_strong())
        .font_family(code_font(cx))
        .text_size(px(12.5))
        .line_height(relative(1.5))
        .child(code_header(
            {
                let id = language.unwrap_or(teams_core::PLAIN_LANGUAGE);
                teams_core::code_language(id).map_or(id, |language| language.name)
            },
            code,
            &id,
            own,
        ))
        .child(body)
        .into_any_element()
}

/// Colours for a whole file in `language`; empty when the language has no grammar. Skips the
/// highlight cache: it is thread-local and sized for message code blocks, not files.
pub fn highlight_styles(
    code: &str,
    language: &str,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    syntax::highlight_uncached(code, language)
        .unwrap_or_default()
        .into_iter()
        .map(|(range, token)| (range, token_style(token)))
        .collect()
}

/// Code row text size and line height, the same as the chat's code blocks.
const CODE_ROW_TEXT: f32 = 12.5;
const CODE_ROW_LINE: f32 = 1.5;
/// The height of one unwrapped code row.
pub const CODE_ROW_HEIGHT: f32 = CODE_ROW_TEXT * CODE_ROW_LINE;

/// One line of a file for a virtualized list: its number, then the text, which wraps; a
/// wrapped row has no number of its own. `last_number` sizes the number column, so every row
/// gets the same width. The row text is plain, not window-selectable: the caller owns the
/// selection and passes the `selected` byte range to paint.
pub fn render_code_row(
    number: usize,
    last_number: usize,
    text: &str,
    highlights: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    selected: Option<std::ops::Range<usize>>,
    layout_sink: impl FnOnce(TextLayout) + 'static,
    cx: &App,
) -> AnyElement {
    let text_system = cx.text_system();
    let digit = text_system
        .advance(
            text_system.resolve_font(&font(code_font(cx))),
            px(CODE_ROW_TEXT),
            '0',
        )
        .map_or(8., |advance| f32::from(advance.width));
    let digits = last_number.max(1).ilog10() as f32 + 1.;
    let fill = HighlightStyle {
        background_color: Some(gpui_kit::base::Theme::global(cx).tokens.colors.selection),
        ..Default::default()
    };
    let selected =
        selected.map(|range| (range.start.min(text.len())..range.end.min(text.len()), fill));
    let highlights: Vec<_> = combine_highlights(highlights, selected).collect();
    let styled = StyledText::new(text.to_owned()).with_highlights(highlights);
    let layout = styled.layout().clone();
    h_flex()
        .w_full()
        .items_start()
        .font_family(code_font(cx))
        .text_size(px(CODE_ROW_TEXT))
        .line_height(relative(CODE_ROW_LINE))
        .text_color(theme::text_strong())
        .child(
            div()
                .flex_none()
                .w(px((digits * digit.ceil() + 12.).max(56.)))
                .pr(px(12.))
                .text_right()
                .text_color(theme::text_muted())
                .child(number.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .min_h(px(CODE_ROW_HEIGHT))
                .relative()
                .child(styled)
                .child(
                    // Hands the laid out text to the caller once it is prepainted, so a
                    // pointer position maps to a text index (wrapped rows included).
                    canvas(move |_, _, _| layout_sink(layout), |_, _, _, _| {}).absolute(),
                ),
        )
        .into_any_element()
}

/// Teams caps a code block at this height; the rest scrolls.
const CODE_BLOCK_MAX_HEIGHT: f32 = 372.;

/// The scrolling part of a code block. A block taller than its cap keeps the wheel while hovered,
/// even at its top or bottom; a short block leaves the wheel to the chat.
#[derive(IntoElement)]
struct CodeBody {
    id: ElementId,
    rows: Div,
}

impl RenderOnce for CodeBody {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window
            .use_keyed_state(self.id.clone(), cx, |_, _| ScrollHandle::default())
            .read(cx)
            .clone();
        let consumes = std::rc::Rc::new(std::cell::Cell::new(false));
        let guard = {
            let handle = handle.clone();
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |_, hitbox, window, _| {
                    // Capture decides before the scroll area moves; the bubble pass runs after it
                    // (this canvas is painted first) and keeps the chat from moving too.
                    let (decide, stop) = (consumes.clone(), consumes.clone());
                    let handle = handle.clone();
                    let hit = hitbox.clone();
                    window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, _| {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        let delta = event.delta.pixel_delta(window.line_height());
                        let hovered = hit.should_handle_scroll(window);
                        let max = handle.max_offset();
                        decide.set(hovered && !delta.y.is_zero() && max.y > px(0.));
                    });
                    window.on_mouse_event(move |_: &ScrollWheelEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble && stop.replace(false) {
                            cx.stop_propagation();
                        }
                    });
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full()
        };
        // The cap sits on this outer box: the scrollable copies its own max height onto its
        // content too, which would stop the content from overflowing.
        v_flex()
            .debug_selector(|| CODE_BODY_TAG.into())
            .relative()
            .w_full()
            .max_h(px(CODE_BLOCK_MAX_HEIGHT))
            .child(guard)
            .child(
                self.rows
                    .overflow_scrollbar()
                    .id(self.id)
                    .track_scroll(&handle),
            )
    }
}

fn render_code_line(code: &str, id: String, own: bool, cx: &App) -> AnyElement {
    h_flex()
        .w_full()
        .child(
            div()
                .debug_selector(|| CODE_LINE_TAG.into())
                .min_w_0()
                .flex_shrink(1.)
                .px(px(CODE_LINE_PADDING_X))
                .py(px(CODE_LINE_PADDING_Y))
                .rounded(px(CODE_LINE_RADIUS))
                .border_1()
                .border_color(theme::code_frame())
                .font_family(code_font(cx))
                .text_size(px(12.5))
                .line_height(relative(1.5))
                .text_color(code_text(own))
                .child(SelectableRichText::new(
                    ElementId::Name(id.into()),
                    code.to_owned(),
                    Vec::new(),
                )),
        )
        .into_any_element()
}

fn code_text(own: bool) -> Hsla {
    if own {
        theme::accent_soft()
    } else {
        theme::red_soft()
    }
}

fn code_meta(own: bool) -> Hsla {
    if own {
        theme::own_meta()
    } else {
        theme::text_muted()
    }
}

fn code_header(language: &str, code: &str, id: &str, own: bool) -> Div {
    let muted = code_meta(own);
    let code = code.to_owned();
    let copy_id = format!("{id}-copy");
    let copied = COPIED_BLOCK
        .lock()
        .is_ok_and(|block| block.as_ref().is_some_and(|(shown, _)| *shown == copy_id));
    h_flex()
        .w_full()
        .h(px(26.))
        .pl(px(10.))
        .pr(px(4.))
        .border_b_1()
        .border_color(theme::code_frame())
        .justify_between()
        .items_center()
        .font_family(theme::font_family())
        .text_size(px(11.))
        .text_color(muted)
        .child(language.to_owned())
        .child(
            h_flex()
                .id(ElementId::Name(copy_id.clone().into()))
                .size(px(20.))
                .justify_center()
                .items_center()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|button| button.bg(theme::inline_code_fill(false)))
                .tooltip(move |window, cx| {
                    Tooltip::new(if copied { "Copied" } else { "Copy" }).build(window, cx)
                })
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                    show_copied(copy_id.clone(), cx);
                })
                .child(symbol(
                    if copied { "check" } else { "content_copy" },
                    13.,
                    muted,
                )),
        )
}

fn show_copied(copy_id: String, cx: &mut App) {
    let click = COPY_CLICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if let Ok(mut block) = COPIED_BLOCK.lock() {
        *block = Some((copy_id.clone(), click));
    }
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(COPIED_SHOWN).await;
        let ended = COPIED_BLOCK
            .lock()
            .is_ok_and(|mut block| block.take_if(|shown| shown.1 == click).is_some());
        if ended {
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}

pub(crate) fn token_style(token: Token) -> HighlightStyle {
    match token {
        Token::Keyword => HighlightStyle {
            color: Some(theme::accent_text()),
            ..Default::default()
        },
        Token::String | Token::Number => HighlightStyle {
            color: Some(theme::accent_soft()),
            ..Default::default()
        },
        Token::Comment => HighlightStyle {
            color: Some(theme::text_faint()),
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
        Token::Type => HighlightStyle {
            color: Some(theme::green()),
            ..Default::default()
        },
        Token::Title => HighlightStyle {
            color: Some(theme::amber()),
            ..Default::default()
        },
        Token::Tag => HighlightStyle {
            color: Some(theme::accent_text()),
            ..Default::default()
        },
        Token::Attribute => HighlightStyle {
            color: Some(theme::amber()),
            ..Default::default()
        },
        Token::Heading => HighlightStyle {
            color: Some(theme::accent_text()),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        },
        Token::Strong => HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        },
        Token::Emphasis => HighlightStyle {
            font_style: Some(FontStyle::Italic),
            ..Default::default()
        },
        Token::Link => HighlightStyle {
            color: Some(theme::accent_soft()),
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(theme::accent_soft()),
                wavy: false,
            }),
            ..Default::default()
        },
    }
}

fn render_list(
    ordered: bool,
    start: u32,
    items: &[Vec<Block>],
    id: &str,
    own: bool,
    depth: usize,
    cx: &App,
) -> AnyElement {
    let last_number = start as usize + items.len().saturating_sub(1);
    let marker_width = if ordered && last_number >= 10 {
        WIDE_MARKER_WIDTH
    } else {
        MARKER_WIDTH
    };
    let marker_color = if own {
        theme::own_meta()
    } else {
        theme::text_muted()
    };
    v_flex()
        .w_full()
        .gap(px(LIST_GAP))
        .children(items.iter().enumerate().map(|(index, item)| {
            let marker = if ordered {
                format!("{}.", start as usize + index)
            } else {
                BULLETS[depth.min(BULLETS.len() - 1)].to_owned()
            };
            h_flex()
                .w_full()
                .items_start()
                .child(
                    div()
                        .flex_none()
                        .w(px(marker_width))
                        .when(ordered, |marker| marker.pr(px(4.)).text_right())
                        .text_color(marker_color)
                        .child(marker),
                )
                .child(div().flex_1().min_w_0().child(render_list_item(
                    item,
                    &format!("{id}-{index}"),
                    own,
                    depth + 1,
                    cx,
                )))
        }))
        .into_any_element()
}

fn render_list_item(blocks: &[Block], id: &str, own: bool, depth: usize, cx: &App) -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(LIST_GAP))
        .children(
            blocks
                .iter()
                .enumerate()
                .map(|(index, block)| render_block(block, format!("{id}-{index}"), own, depth, cx)),
        )
        .into_any_element()
}

/// `image` draws an image of a cell; cells without a drawn image show only their text.
pub fn render_table(
    header: bool,
    rows: &[Vec<TableCell>],
    id: &str,
    own: bool,
    cx: &App,
    image: &dyn Fn(&str) -> Option<AnyElement>,
) -> AnyElement {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths = column_widths(rows, columns, header, &text_width(cx));
    let shrink = shrink_factors(&widths);
    // The table asks for the width of every column's longest line, so the message grows with it
    // up to its widest; a narrower message shrinks the columns as `ColumnWidth::shrink_weight` says.
    let table_width: f32 = 1.
        + widths
            .iter()
            .map(|width| width.preferred + CELL_EDGE)
            .sum::<f32>();
    v_flex()
        .w(px(table_width))
        .max_w_full()
        .min_w_0()
        .border_t_1()
        .border_l_1()
        .border_color(theme::border_strong())
        .text_size(px(TABLE_TEXT_SIZE))
        .children(rows.iter().enumerate().map(|(row_index, row)| {
            let is_header = header && row_index == 0;
            h_flex()
                .w_full()
                .items_stretch()
                .when(is_header, |line| {
                    line.bg(theme::table_header())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_strong())
                })
                .children(widths.iter().enumerate().map(|(column, width)| {
                    let cell = div()
                        .flex_basis(px(width.preferred + CELL_EDGE))
                        .flex_shrink(shrink[column])
                        .min_w_0()
                        .px(px(CELL_PADDING_X))
                        .py(px(4.))
                        .border_r_1()
                        .border_b_1()
                        .border_color(theme::border_strong());
                    match row.get(column) {
                        Some(content) => cell
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .children(content.images.iter().filter_map(|url| image(url)))
                            .when(!content.inline.is_blank(), |cell| {
                                cell.child(render_inline(
                                    &content.inline,
                                    format!("{id}-{row_index}-{column}"),
                                    own,
                                    cx,
                                ))
                            }),
                        None => cell,
                    }
                }))
        }))
        .into_any_element()
}

const TABLE_TEXT_SIZE: f32 = 13.;
const CELL_PADDING_X: f32 = 8.;
/// Both paddings and the right border of a cell.
const CELL_EDGE: f32 = 2. * CELL_PADDING_X + 1.;
/// A cell with an image asks for this much room; the image fits itself into what it gets.
const IMAGE_CELL_PREFERRED: f32 = 160.;
const IMAGE_CELL_MIN: f32 = 48.;

/// The text width of one column, as a browser lays out a table with automatic widths:
/// `preferred` fits the longest line without wrapping, `min` the longest word, so text only
/// wraps between words.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ColumnWidth {
    preferred: f32,
    min: f32,
}

impl ColumnWidth {
    /// Flex scales shrinking by the cell's width, so this weight makes each column give up room
    /// in proportion to its slack (`preferred - min`): every column reaches its longest word at
    /// the same table width, as in a browser. Below that the columns with slack break words
    /// first; one without slack shrinks only a little, so the table never runs out of the message.
    fn shrink_weight(&self) -> f32 {
        (self.preferred - self.min).max(1.) / (self.preferred + CELL_EDGE)
    }
}

/// The flex-shrink factor of each column. Flex hands out only part of the missing room when the
/// factors add up to less than one, so they are scaled to make the smallest one 1.
fn shrink_factors(widths: &[ColumnWidth]) -> Vec<f32> {
    let weights: Vec<f32> = widths.iter().map(ColumnWidth::shrink_weight).collect();
    let smallest = weights.iter().copied().fold(f32::INFINITY, f32::min);
    weights.iter().map(|weight| weight / smallest).collect()
}

fn column_widths(
    rows: &[Vec<TableCell>],
    columns: usize,
    header: bool,
    width: &dyn Fn(&str, bool) -> f32,
) -> Vec<ColumnWidth> {
    let mut widths = vec![ColumnWidth::default(); columns];
    for (row_index, row) in rows.iter().enumerate() {
        let bold = header && row_index == 0;
        for (column, cell) in row.iter().enumerate() {
            let text = cell.inline.plain_text();
            let measure = |part: &str| width(part, bold);
            let mut preferred = text
                .lines()
                .map(|line| measure(line.trim()))
                .fold(0., f32::max);
            let mut min = text.split_whitespace().map(measure).fold(0., f32::max);
            if !cell.images.is_empty() {
                preferred = preferred.max(IMAGE_CELL_PREFERRED);
                min = min.max(IMAGE_CELL_MIN);
            }
            let known = &mut widths[column];
            known.preferred = known.preferred.max(preferred);
            known.min = known.min.max(min);
        }
    }
    widths
}

/// The width of a single line of table text, from the font's advances. Rounded up by a pixel so
/// a measured word never wraps by a rounding error.
fn text_width(cx: &App) -> impl Fn(&str, bool) -> f32 {
    let system = cx.text_system();
    let font_id = |weight| {
        let mut font = font(theme::font_family());
        font.weight = weight;
        system.resolve_font(&font)
    };
    let (regular, bold) = (font_id(FontWeight::NORMAL), font_id(FontWeight::SEMIBOLD));
    let size = px(TABLE_TEXT_SIZE);
    move |text, is_bold| {
        let id = if is_bold { bold } else { regular };
        let advance: f32 = text
            .chars()
            .map(|ch| {
                system
                    .advance(id, size, ch)
                    .map(|advance| f32::from(advance.width))
                    .unwrap_or(TABLE_TEXT_SIZE * 0.6)
            })
            .sum();
        if advance > 0. {
            advance.ceil() + 1.
        } else {
            0.
        }
    }
}

fn code_font(cx: &App) -> SharedString {
    use gpui_kit::component::ActiveTheme as _;
    cx.theme().mono_font_family.clone()
}

const KEYCAP: char = '\u{20e3}';
const VARIATION_SELECTOR: char = '\u{fe0f}';

/// Every emoji in the text that shows as a picture: keycaps, flags and the rest. The caller
/// drops those Teams draws with its own picture. The others take the app's color emoji font;
/// a fallback face such as an installed Segoe UI Emoji (COLR) would draw without color.
pub fn emoji_glyph_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    use unicode_segmentation::UnicodeSegmentation as _;
    let mut ranges = keycap_ranges(text);
    if !text.is_ascii() {
        let glyphs: Vec<_> = text
            .grapheme_indices(true)
            // A lone digit, # or * is text: the keycaps that start with one are found above.
            .filter(|(_, grapheme)| !grapheme.starts_with(|first: char| first.is_ascii()))
            .filter(|(_, grapheme)| {
                is_flag(grapheme)
                    || (grapheme
                        .chars()
                        .next()
                        .is_some_and(|first| emoji_starts().contains(&first))
                        && app_base::emoticons::shows_as_emoji(grapheme))
            })
            .map(|(start, grapheme)| start..start + grapheme.len())
            .collect();
        ranges.extend(glyphs);
    }
    ranges.sort_by_key(|range| range.start);
    ranges
}

/// The first code point of every emoji in the picker's index (emojibase). ✓, ★ and other
/// symbols that are not emoji are left out, so they keep the text font.
fn emoji_starts() -> &'static std::collections::HashSet<char> {
    static STARTS: std::sync::LazyLock<std::collections::HashSet<char>> =
        std::sync::LazyLock::new(|| {
            include_str!("../../../app/assets/emoji/emoji.tsv")
                .lines()
                .filter_map(|line| line.chars().next())
                .collect()
        });
    &STARTS
}

/// A pair of regional indicators (🇮🇹) or a black flag with tag characters (🏴󠁧󠁢󠁳󠁣󠁴󠁿).
fn is_flag(grapheme: &str) -> bool {
    const REGIONAL: std::ops::RangeInclusive<char> = '\u{1f1e6}'..='\u{1f1ff}';
    const TAGS: std::ops::RangeInclusive<char> = '\u{e0020}'..='\u{e007f}';
    let mut characters = grapheme.chars();
    match characters.next() {
        Some(first) if REGIONAL.contains(&first) => characters
            .next()
            .is_some_and(|second| REGIONAL.contains(&second)),
        Some('\u{1f3f4}') => {
            let rest: Vec<char> = characters.collect();
            !rest.is_empty() && rest.iter().all(|character| TAGS.contains(character))
        }
        _ => false,
    }
}

/// Font fallback maps the keycap base digit to the text font and leaves the combining keycap as a box.
pub fn keycap_ranges(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    for (keycap_at, _) in text.match_indices(KEYCAP) {
        let before = &text[..keycap_at];
        let before = before.strip_suffix(VARIATION_SELECTOR).unwrap_or(before);
        let Some(base) = before.chars().next_back() else {
            continue;
        };
        if base.is_ascii_digit() || base == '#' || base == '*' {
            ranges.push(before.len() - base.len_utf8()..keycap_at + KEYCAP.len_utf8());
        }
    }
    ranges
}

/// gpui applies a font override only to a run that lies inside it, so every cut range gets runs of its own.
pub fn split_highlights(
    highlights: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    cuts: &[std::ops::Range<usize>],
    text_len: usize,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    if cuts.is_empty() {
        return highlights;
    }
    let mut covered = Vec::new();
    let mut cursor = 0;
    for (range, style) in highlights {
        if cursor < range.start {
            covered.push((cursor..range.start, HighlightStyle::default()));
        }
        cursor = cursor.max(range.end);
        covered.push((range, style));
    }
    if cursor < text_len {
        covered.push((cursor..text_len, HighlightStyle::default()));
    }
    let mut points: Vec<usize> = cuts.iter().flat_map(|cut| [cut.start, cut.end]).collect();
    points.sort_unstable();
    covered
        .into_iter()
        .flat_map(|(range, style)| {
            let mut start = range.start;
            let mut pieces = Vec::new();
            for &point in points
                .iter()
                .filter(|&&point| range.start < point && point < range.end)
            {
                pieces.push((start..point, style));
                start = point;
            }
            pieces.push((start..range.end, style));
            pieces
        })
        .collect()
}

fn render_inline(inline: &Inline, id: String, own: bool, cx: &App) -> AnyElement {
    let mono = code_font(cx);
    let emoji_family = SharedString::from(theme::EMOJI_FONT_FAMILY);
    let keycaps = keycap_ranges(&inline.text);
    // Emoji drawn as glyphs: not under a Teams picture, and not in inline code, which keeps its
    // monospace font (keycaps there as before).
    let glyphs: Vec<_> = emoji_glyph_ranges(&inline.text)
        .into_iter()
        .filter(|range| {
            inline.segments.iter().all(|segment| {
                let pictured = segment.emoji.is_some() && segment.range == *range;
                let in_code = segment.style.code
                    && segment.range.start <= range.start
                    && range.end <= segment.range.end
                    && !keycaps.contains(range);
                !pictured && !in_code
            })
        })
        .collect();
    let mut font_overrides: Vec<_> = inline
        .segments
        .iter()
        .filter(|segment| segment.style.code)
        .map(|segment| (segment.range.clone(), mono.clone()))
        .chain(
            glyphs
                .iter()
                .map(|range| (range.clone(), emoji_family.clone())),
        )
        .chain(
            inline
                .segments
                .iter()
                .filter(|segment| segment.emoji.is_some())
                .map(|segment| (segment.range.clone(), emoji_family.clone())),
        )
        .collect();
    font_overrides.sort_by_key(|(range, _)| range.start);
    // Teams' own pictures, then Fluent Emoji 3D for the emoji drawn as glyphs that have one.
    let inline_images: Vec<_> = inline
        .emoji()
        .into_iter()
        .filter_map(|(range, url)| {
            Some((
                range,
                Resource::Path(super::hooks::inline_image(&url, cx)?.into()),
            ))
        })
        .chain(glyphs.iter().filter_map(|range| {
            let path = fluent::picture_path(&inline.text[range.clone()])?;
            Some((range.clone(), Resource::Embedded(path.into())))
        }))
        .collect();
    // A placeholder is hidden under its image; an emoji glyph only once its image is there to
    // cover it, so it still shows while the image loads or when it cannot. One highlight per
    // segment keeps the runs in text order without overlaps, as the text layout needs them.
    let highlights = inline
        .segments
        .iter()
        .filter_map(|segment| {
            let hidden = segment.emoji.is_some()
                && (is_placeholder(inline, segment)
                    || inline_images
                        .iter()
                        .any(|(range, _)| *range == segment.range));
            let mut style = (!segment.style.is_plain()).then(|| highlight_for(segment.style, own));
            if hidden {
                style.get_or_insert_with(HighlightStyle::default).color = Some(transparent_black());
            }
            Some((segment.range.clone(), style?))
        })
        .collect::<Vec<_>>();
    let pills = inline
        .segments
        .iter()
        .filter_map(|segment| pill_for(segment.range.clone(), segment.style, own))
        .collect();
    if inline
        .segments
        .iter()
        .any(|segment| segment.style.is_flowed())
    {
        let segments = inline
            .segments
            .iter()
            .map(|segment| FlowSegment {
                range: segment.range.clone(),
                // Flowed text draws no inline images: an emoji glyph stays visible there.
                highlight: match segment.emoji {
                    Some(_) if is_placeholder(inline, segment) => HighlightStyle {
                        color: Some(transparent_black()),
                        ..Default::default()
                    },
                    _ => highlight_for(segment.style, own),
                },
                family: if segment.emoji.is_some() {
                    Some(SharedString::from(theme::EMOJI_FONT_FAMILY))
                } else {
                    segment.style.code.then(|| mono.clone())
                },
                scale: segment.style.font_scale(),
                raise: segment.style.baseline_raise(),
            })
            .collect();
        return div()
            .w_full()
            .text_color(theme::text())
            .child(
                FlowText::new(ElementId::Name(id.into()), inline.text.clone(), segments)
                    .links(inline.links())
                    .pills(pills),
            )
            .into_any_element();
    }
    div()
        .w_full()
        .text_color(theme::text())
        .child(
            SelectableRichText::new(
                ElementId::Name(id.into()),
                inline.text.clone(),
                hide_ranges(
                    split_highlights(highlights, &glyphs, inline.text.len()),
                    &glyphs,
                    theme::text(),
                ),
            )
            .links(inline.links())
            .font_overrides(font_overrides)
            .pills(pills)
            .inline_images(inline_images)
            .emoji_glyphs(glyphs),
        )
        .into_any_element()
}

/// Makes the text under `ranges` transparent: those emoji are drawn again at picture size.
/// `highlights` covers the whole text, cut at the ranges' edges, as `split_highlights` gives it.
/// An underline or strikethrough that took the text color keeps it (`text` when unset).
fn hide_ranges(
    highlights: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    ranges: &[std::ops::Range<usize>],
    text: Hsla,
) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
    let hidden = |range: &std::ops::Range<usize>| {
        ranges
            .iter()
            .any(|glyph| glyph.start <= range.start && range.end <= glyph.end)
    };
    highlights
        .into_iter()
        .map(|(range, mut style)| {
            if hidden(&range) {
                let shown = style.color.unwrap_or(text);
                if let Some(underline) = style.underline.as_mut() {
                    underline.color.get_or_insert(shown);
                }
                if let Some(strikethrough) = style.strikethrough.as_mut() {
                    strikethrough.color.get_or_insert(shown);
                }
                style.color = Some(transparent_black());
            }
            (range, style)
        })
        .collect()
}

fn is_placeholder(inline: &Inline, segment: &super::blocks::Segment) -> bool {
    &inline.text[segment.range.clone()] == super::blocks::EMOJI_PLACEHOLDER
}

fn pill_for(range: std::ops::Range<usize>, style: StyleFlags, own: bool) -> Option<Pill> {
    if style.code {
        return Some(Pill {
            range,
            fill: theme::inline_code_fill(own),
            border: Some(theme::code_frame()),
            radius: px(4.),
        });
    }
    Some(Pill {
        range,
        fill: highlight_fill(style.background?),
        border: None,
        radius: px(3.),
    })
}

fn highlight_for(style: StyleFlags, own: bool) -> HighlightStyle {
    let mut highlight = HighlightStyle::default();
    if style.bold {
        highlight.font_weight = Some(FontWeight::BOLD);
    }
    if style.italic {
        highlight.font_style = Some(FontStyle::Italic);
    }
    if let Some(color) = style.color {
        highlight.color = Some(readable(color, own));
    }
    if style.code {
        highlight.color = Some(code_text(own));
    }
    if style.underline {
        highlight.underline = Some(UnderlineStyle {
            thickness: px(1.),
            color: None,
            wavy: false,
        });
    }
    if style.strike {
        highlight.color = Some(if own {
            theme::own_meta()
        } else {
            theme::text_muted()
        });
        highlight.strikethrough = Some(StrikethroughStyle {
            thickness: px(1.),
            color: None,
        });
    }
    let accent = if own {
        theme::accent_soft()
    } else {
        theme::accent_text()
    };
    if style.mention {
        highlight.font_weight = Some(FontWeight::BOLD);
        highlight.color = Some(accent);
    }
    if style.link {
        highlight.color = Some(accent);
        highlight.underline = Some(UnderlineStyle {
            thickness: px(1.),
            color: Some(accent),
            wavy: false,
        });
    }
    highlight
}

pub fn highlight_fill(color: u32) -> Hsla {
    let mut fill: Hsla = rgb(color).into();
    fill.a = HIGHLIGHT_ALPHA;
    fill
}

fn readable(color: u32, own: bool) -> Hsla {
    readable_on(
        color,
        if own {
            theme::bubble_own()
        } else {
            theme::bubble_other()
        },
    )
}

/// `color` moved towards black or white until it reads on `background`.
pub fn readable_on(color: u32, background: Hsla) -> Hsla {
    let background = Rgba::from(background);
    let mut foreground = rgb(color);
    let target = if luminance(background) > 0.5 { 0. } else { 1. };
    for _ in 0..10 {
        if contrast(foreground, background) >= MIN_CONTRAST {
            break;
        }
        foreground = Rgba {
            r: foreground.r + (target - foreground.r) * 0.2,
            g: foreground.g + (target - foreground.g) * 0.2,
            b: foreground.b + (target - foreground.b) * 0.2,
            a: 1.,
        };
    }
    foreground.into()
}

fn contrast(first: Rgba, second: Rgba) -> f32 {
    let (lighter, darker) = {
        let (a, b) = (luminance(first), luminance(second));
        if a > b { (a, b) } else { (b, a) }
    };
    (lighter + 0.05) / (darker + 0.05)
}

fn luminance(color: Rgba) -> f32 {
    let channel = |value: f32| {
        if value <= 0.03928 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Rgba, rgb, transparent_black};

    use super::{
        ColumnWidth, IMAGE_CELL_MIN, IMAGE_CELL_PREFERRED, MIN_CONTRAST, column_widths, contrast,
        emoji_glyph_ranges, hide_ranges, keycap_ranges, readable, split_highlights,
    };
    use crate::render::TableCell;

    #[test]
    fn a_table_column_wants_its_longest_line_and_never_breaks_a_word() {
        let cell = |text: &str| TableCell {
            inline: crate::render::blocks::Inline::plain(text),
            images: Vec::new(),
        };
        let rows = vec![
            vec![cell("SKU"), cell("Qty"), cell("Description")],
            vec![
                cell("DEMO-CPU-14700K-BOX"),
                cell("2"),
                cell("Example processor, boxed"),
            ],
            vec![cell("X"), cell("10")],
        ];
        // Ten pixels a character, twelve in the header row.
        let width =
            |text: &str, bold: bool| text.chars().count() as f32 * if bold { 12. } else { 10. };
        let widths = column_widths(&rows, 3, true, &width);
        let column = |preferred, min| ColumnWidth { preferred, min };
        assert_eq!(
            widths,
            [column(190., 190.), column(36., 36.), column(240., 132.)]
        );

        let factors = super::shrink_factors(&widths);
        assert_eq!(factors[0], 1., "the column without slack shrinks least");
        assert!(factors.iter().all(|factor| *factor >= 1.));
        assert!(factors[2] > factors[1] && factors[1] >= factors[0]);

        let image = TableCell {
            inline: Default::default(),
            images: vec!["a".into()],
        };
        assert_eq!(
            column_widths(&[vec![image]], 1, false, &width),
            [column(IMAGE_CELL_PREFERRED, IMAGE_CELL_MIN)]
        );
    }

    #[test]
    fn digits_beside_emoji_stay_text() {
        let text = "3D \u{1f600} #1 *2 1\u{fe0f}\u{20e3} #\u{20e3}";
        let glyphs: Vec<_> = emoji_glyph_ranges(text)
            .into_iter()
            .map(|range| &text[range])
            .collect();
        assert_eq!(glyphs, ["\u{1f600}", "1\u{fe0f}\u{20e3}", "#\u{20e3}"]);
    }

    #[test]
    fn emoji_drawn_again_are_hidden_in_the_text_and_nothing_else() {
        let bold = HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let text = "hi 😀 there";
        let glyphs = [3..7];
        let hidden = hide_ranges(
            split_highlights(vec![(0..text.len(), bold)], &glyphs, text.len()),
            &glyphs,
            gpui_kit::white(),
        );
        let colors: Vec<_> = hidden
            .iter()
            .map(|(range, style)| (range.clone(), style.color, style.font_weight))
            .collect();
        assert_eq!(
            colors,
            vec![
                (0..3, None, Some(FontWeight::BOLD)),
                (3..7, Some(transparent_black()), Some(FontWeight::BOLD)),
                (7..text.len(), None, Some(FontWeight::BOLD)),
            ]
        );
    }

    #[test]
    fn emoji_drawn_as_glyphs_get_the_emoji_font_and_text_symbols_do_not() {
        // ©, ✓, ★, ● and a bare ❤ are text; the rest show as emoji.
        let text = "ciao \u{1f600} \u{a9} 1\u{fe0f}\u{20e3} \u{1f44d}\u{1f3fd} \u{1f1ee}\u{1f1f9} \
                    \u{2713} \u{2605} \u{25cf} \u{2764} \u{1f468}\u{200d}\u{1f4bb} ok";
        let found: Vec<&str> = emoji_glyph_ranges(text)
            .into_iter()
            .map(|range| &text[range])
            .collect();
        assert_eq!(
            found,
            [
                "\u{1f600}",
                "1\u{fe0f}\u{20e3}",
                "\u{1f44d}\u{1f3fd}",
                "\u{1f1ee}\u{1f1f9}",
                "\u{1f468}\u{200d}\u{1f4bb}"
            ]
        );
        assert!(emoji_glyph_ranges("plain text").is_empty());
    }
    use app_base::theme;
    use gpui_kit::{FontWeight, HighlightStyle};

    #[test]
    fn a_keycap_inside_bold_text_gets_runs_of_its_own() {
        let bold = HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let split = split_highlights(vec![(0..10, bold)], &[2..9, 12..15], 20);
        let ranges: Vec<_> = split.iter().map(|(range, _)| range.clone()).collect();
        assert_eq!(ranges, [0..2, 2..9, 9..10, 10..12, 12..15, 15..20]);
        assert_eq!(split[1].1, bold);
        assert_eq!(split[4].1, HighlightStyle::default());
    }

    #[test]
    fn keycap_sequences_cover_the_base_the_selector_and_the_keycap() {
        let text = "\u{1f522} 4\u{fe0f}\u{20e3} After #\u{20e3} x\u{20e3}";
        let found: Vec<&str> = keycap_ranges(text)
            .into_iter()
            .map(|range| &text[range])
            .collect();
        assert_eq!(found, ["4\u{fe0f}\u{20e3}", "#\u{20e3}"]);
    }

    #[test]
    fn dark_text_color_is_lifted_to_readable_contrast() {
        let lifted = Rgba::from(readable(0x000080, false));
        assert!(contrast(lifted, Rgba::from(theme::bubble_other())) >= MIN_CONTRAST);
    }

    #[test]
    fn light_text_color_stays_as_sent() {
        assert_eq!(Rgba::from(readable(0xffd700, false)), rgb(0xffd700));
    }

    #[test]
    fn light_text_color_is_darkened_on_a_light_bubble() {
        theme::set_thread_shade(Some(theme::Shade::Light));
        let darkened = Rgba::from(readable(0xffd700, false));
        let bubble = Rgba::from(theme::bubble_other());
        theme::set_thread_shade(None);
        assert!(contrast(darkened, bubble) >= MIN_CONTRAST);
        assert!(darkened.r < 1.);
    }
}
