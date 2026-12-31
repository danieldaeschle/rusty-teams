use gpui_kit::component::scroll::{ScrollableElement as _, Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::blocks::{Block, Inline, Script, StyleFlags, TableCell};
use super::blocks_words;
use super::flow_text::{FlowSegment, FlowText};
use super::hooks::quote_jump;
use super::selectable::{Pill, SelectableRichText};
use super::spoken_links::{has_links, spoken_links};
use super::syntax::{self, Token};
use crate::emoji::fluent;
use crate::scroll_edge::{EdgeTags, edge_lines};
use crate::spoken::{SpokenControl as _, announcement};
use crate::theme;
use crate::widgets::symbol;
use app_base::ui_locale::tr;
use teams_core::{Align, FontSize};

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
const QUOTE_NAME_LENGTH: usize = 80;
const COPIED_SHOWN: std::time::Duration = std::time::Duration::from_millis(1500);

// shortcut: one "Copied" at a time app-wide, which is all a click can produce.
// The click number lets a later click on the same block keep "Copied" for its full time.
static COPIED_BLOCK: std::sync::Mutex<Option<(String, u64)>> = std::sync::Mutex::new(None);
static COPY_CLICKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub const CODE_LINE_TAG: &str = "message/code-line";
pub const CODE_BLOCK_TAG: &str = "message/code-block";
pub const CODE_BODY_TAG: &str = "message/code-block-body";
pub const CODE_LINES_TAG: &str = "message/code-block-lines";
pub const TABLE_TAG: &str = "message/table";
pub const TABLE_SCROLL_TAG: &str = "message/table-scroll";
pub const TABLE_MORE_TAG: &str = "message/table-more";
pub const TABLE_BEFORE_TAG: &str = "message/table-before";

pub fn render_blocks(blocks: &[Block], id: &str, own: bool, cx: &App) -> AnyElement {
    render_blocks_with_images(blocks, id, own, None, cx, &|_, _| None)
}

/// For a small area that scrolls the blocks itself and must not hide any of them: code wraps and
/// takes its full height, and a wide table marks that it goes on.
pub fn render_blocks_in_full(blocks: &[Block], id: &str, cx: &App) -> AnyElement {
    render_block_list(
        blocks,
        id,
        false,
        ListDepth::default(),
        6.,
        None,
        true,
        cx,
        &|_, _| None,
    )
}

/// How many lists a block is inside of.
#[derive(Clone, Copy, Default)]
struct ListDepth {
    lists: usize,
    ordered: usize,
}

impl ListDepth {
    fn inside(self, ordered: bool) -> Self {
        ListDepth {
            lists: self.lists + 1,
            ordered: self.ordered + usize::from(ordered),
        }
    }
}

/// Teams' message styles: `ol ol` counts in letters, `ol ol ol` in roman numerals.
fn item_number(number: u32, ordered_depth: usize) -> String {
    match ordered_depth {
        0 => number.to_string(),
        1 => lower_latin(number),
        _ => lower_roman(number),
    }
}

fn lower_latin(number: u32) -> String {
    let mut letters = Vec::new();
    let mut rest = number;
    while rest > 0 {
        rest -= 1;
        letters.push(char::from(b'a' + (rest % 26) as u8));
        rest /= 26;
    }
    if letters.is_empty() {
        return number.to_string();
    }
    letters.iter().rev().collect()
}

fn lower_roman(number: u32) -> String {
    const NUMERALS: [(u32, &str); 13] = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    if !(1..4000).contains(&number) {
        return number.to_string();
    }
    let mut rest = number;
    let mut text = String::new();
    for (value, numeral) in NUMERALS {
        while rest >= value {
            text.push_str(numeral);
            rest -= value;
        }
    }
    text
}

type ImageView<'a> = dyn Fn(&str, &str) -> Option<AnyElement> + 'a;

/// `trailing_room` reserves that much room after the last line of text, for the time of a bubble.
pub fn render_blocks_with_images(
    blocks: &[Block],
    id: &str,
    own: bool,
    trailing_room: Option<usize>,
    cx: &App,
    image: &ImageView<'_>,
) -> AnyElement {
    render_block_list(
        blocks,
        id,
        own,
        ListDepth::default(),
        6.,
        trailing_room,
        false,
        cx,
        image,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_block_list(
    blocks: &[Block],
    id: &str,
    own: bool,
    depth: ListDepth,
    gap: f32,
    trailing_room: Option<usize>,
    in_full: bool,
    cx: &App,
    image: &ImageView<'_>,
) -> AnyElement {
    let last_index = blocks.len().saturating_sub(1);
    v_flex()
        .w_full()
        .gap(px(gap))
        .children(blocks.iter().enumerate().map(|(index, block)| {
            let room = trailing_room.filter(|_| index == last_index);
            render_block(
                block,
                format!("{id}-{index}"),
                own,
                depth,
                room,
                in_full,
                cx,
                image,
            )
        }))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_block(
    block: &Block,
    id: String,
    own: bool,
    depth: ListDepth,
    trailing_room: Option<usize>,
    in_full: bool,
    cx: &App,
    image: &ImageView<'_>,
) -> AnyElement {
    match block {
        Block::Paragraph(inline) => match trailing_room {
            Some(room) => {
                let padded = inline.with_trailing_room(room);
                render_inline(&padded, id, own, cx)
            }
            None => render_inline(inline, id, own, cx),
        },
        Block::Heading { level, inline } => div()
            .w_full()
            .text_size(px(heading_size(*level)))
            .line_height(relative(1.3))
            .font_weight(FontWeight::BOLD)
            .child(render_inline(inline, id, own, cx))
            .into_any_element(),
        Block::Code { language, code } => {
            left_to_right(render_code(language.as_deref(), code, id, own, in_full, cx))
                .into_any_element()
        }
        Block::CodeLine { code } => {
            left_to_right(render_code_line(code, id, own, cx)).into_any_element()
        }
        Block::Reply {
            message_id,
            children,
        } => div()
            .id(SharedString::from(format!("{id}-reply")))
            .w_full()
            .when_some(message_id.clone(), |quote, message_id| {
                let jump = quote_jump();
                let name = quote_name(block);
                quote
                    .map(|quote| match has_controls(children) {
                        // macOS leaves out what is inside a button.
                        true => quote.group_named(name),
                        false => quote.button_named(name),
                    })
                    .cursor_pointer()
                    .hover(|quote| quote.bg(theme::row_hover()))
                    .on_press(move |_, _, cx| {
                        cx.stop_propagation();
                        jump(message_id.clone(), cx);
                    })
            })
            .px(px(8.))
            .py(px(3.))
            .border_l(px(3.))
            .border_color(theme::accent())
            .rounded_r(px(4.))
            .bg(theme::quote_fill())
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .child(render_block_list(
                children, &id, own, depth, 6., None, in_full, cx, image,
            ))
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
            .child(render_block_list(
                children, &id, own, depth, 6., None, in_full, cx, image,
            ))
            .into_any_element(),
        Block::Indent { level, children } => div()
            .w_full()
            .pl(px(f32::from(*level) * INDENT_STEP))
            .child(render_block_list(
                children, &id, own, depth, 6., None, in_full, cx, image,
            ))
            .into_any_element(),
        Block::List {
            ordered,
            start,
            items,
        } => render_list(*ordered, *start, items, own, depth, |index, item| {
            render_block_list(
                item,
                &format!("{id}-{index}"),
                own,
                depth.inside(*ordered),
                LIST_GAP,
                trailing_room.filter(|_| index + 1 == items.len()),
                in_full,
                cx,
                image,
            )
        }),
        Block::Image { url } => image(url, &id).unwrap_or_else(|| div().into_any_element()),
        Block::Table { header, rows } => {
            render_table(*header, rows, &id, own, in_full, cx, &|_| None)
        }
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

fn render_code(
    language: Option<&str>,
    code: &str,
    id: String,
    own: bool,
    in_full: bool,
    cx: &App,
) -> AnyElement {
    let highlights = language
        .and_then(|language| syntax::highlight(code, language))
        .unwrap_or_default()
        .into_iter()
        .map(|(range, token)| (range, token_style(token)))
        .collect();
    let body = if in_full {
        wrapped_code(code, &highlights, &id, own)
    } else {
        scrolling_code(code, highlights, &id, own)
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
        .text_size(theme::text_small())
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

/// Lines do not wrap, so the numbers stay beside their lines; a long line scrolls sideways
/// and a tall block scrolls up and down with its numbers.
fn scrolling_code(code: &str, highlights: TextStyles, id: &str, own: bool) -> AnyElement {
    let (highlights, fonts) = code_emoji_fonts(code, highlights);
    let numbers = (1..=code.split('\n').count())
        .map(|number| number.to_string())
        .collect::<Vec<_>>()
        .join("\n");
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
                .child(
                    SelectableRichText::new(
                        ElementId::Name(id.to_owned().into()),
                        code.to_owned(),
                        highlights,
                    )
                    .font_overrides(fonts),
                ),
        );
    CodeBody {
        id: ElementId::Name(format!("{id}-body").into()),
        rows,
    }
    .into_any_element()
}

/// Every line with its number; a long line wraps beside it.
fn wrapped_code(code: &str, highlights: &TextStyles, id: &str, own: bool) -> AnyElement {
    let digits = code.split('\n').count().to_string().len();
    let mut first_number = 1;
    v_flex()
        .debug_selector(|| CODE_LINES_TAG.into())
        .w_full()
        .py(px(8.))
        .children(wrapped_code_parts(code).into_iter().map(|part| {
            let lines = &code[part.clone()];
            let next_number = first_number + lines.split('\n').count();
            let numbers: Vec<_> = (first_number..next_number)
                .map(|number| format!("{number:>digits$}"))
                .collect();
            let text_id = ElementId::Name(format!("{id}-{first_number}").into());
            first_number = next_number;
            let (highlights, fonts) = code_emoji_fonts(lines, highlights_within(highlights, part));
            h_flex()
                .w_full()
                .items_start()
                .px(px(10.))
                .gap(px(10.))
                .child(
                    div()
                        .flex_none()
                        .text_color(code_meta(own))
                        .child(numbers.join("\n")),
                )
                .child(
                    div().flex_1().min_w_0().child(
                        SelectableRichText::new(text_id, lines.to_owned(), highlights)
                            .font_overrides(fonts),
                    ),
                )
        }))
        .into_any_element()
}

/// Each line, together with the blank lines before it: on its own a blank line is not copied,
/// and it never wraps, so the numbers beside it stay in place.
fn wrapped_code_parts(code: &str) -> Vec<std::ops::Range<usize>> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut end = 0;
    for line in code.split('\n') {
        end += line.len();
        if !line.trim().is_empty() || end == code.len() {
            parts.push(start..end);
            start = end + 1;
        }
        end += 1;
    }
    parts
}

/// The highlights inside `part` of the text, counted from its start. They are in order, so a
/// line looks only at its own ones.
fn highlights_within(highlights: &TextStyles, part: std::ops::Range<usize>) -> TextStyles {
    let first = highlights.partition_point(|(range, _)| range.end <= part.start);
    highlights[first..]
        .iter()
        .take_while(|(range, _)| range.start < part.end)
        .map(|(range, style)| {
            let inside = range.start.max(part.start)..range.end.min(part.end);
            (inside, *style)
        })
        .filter(|(inside, _)| !inside.is_empty())
        .map(|(inside, style)| (inside.start - part.start..inside.end - part.start, style))
        .collect()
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

/// Code row text size and line height, the same as the chat's code blocks (`theme::text_small`).
const CODE_ROW_TEXT: f32 = theme::TEXT_SMALL;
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
        // The cap sits on this outer box, which bounds the absolutely placed scroll area.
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
    let (highlights, fonts) = code_emoji_fonts(code, Vec::new());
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
                .text_size(theme::text_small())
                .line_height(relative(1.5))
                .text_color(code_text(own))
                .child(
                    SelectableRichText::new(
                        ElementId::Name(id.into()),
                        code.to_owned(),
                        highlights,
                    )
                    .font_overrides(fonts),
                ),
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
    let click = COPIED_BLOCK.lock().ok().and_then(|block| {
        let (shown, click) = block.as_ref()?;
        (*shown == copy_id).then_some(*click)
    });
    let copied = click.is_some();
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
        .text_size(theme::text_caption())
        .text_color(muted)
        .child(language.to_owned())
        .children(click.map(|click| announcement(("code-copied", click), tr("common.copied"))))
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
                    Tooltip::new(if copied {
                        tr("common.copied")
                    } else {
                        tr("common.copy")
                    })
                    .build(window, cx)
                })
                .button_named(tr("card.copy_code"))
                .on_press(move |_, _, cx| {
                    if crate::copy_guard::refused(cx) {
                        return;
                    }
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

/// The message itself is read as a whole, so the start is enough to tell two quotes apart.
fn quote_name(quote: &Block) -> String {
    let words = blocks_words(std::slice::from_ref(quote));
    let words = words.replace('\n', ", ");
    words.chars().take(QUOTE_NAME_LENGTH).collect()
}

fn has_controls(blocks: &[Block]) -> bool {
    has_links(blocks) || has_code(blocks)
}

fn has_code(blocks: &[Block]) -> bool {
    blocks.iter().any(|block| match block {
        Block::Code { .. } => true,
        Block::Quote(children) | Block::Indent { children, .. } | Block::Reply { children, .. } => {
            has_code(children)
        }
        Block::List { items, .. } => items.iter().any(|item| has_code(item)),
        _ => false,
    })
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
    own: bool,
    depth: ListDepth,
    render_item: impl Fn(usize, &[Block]) -> AnyElement,
) -> AnyElement {
    let last_number = start as usize + items.len().saturating_sub(1);
    let marker_width = if ordered && (last_number >= 10 || (depth.ordered > 1 && last_number >= 3))
    {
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
            let own_checkbox = !ordered && item.first().is_some_and(Block::starts_with_checkbox);
            let marker = if own_checkbox {
                String::new()
            } else if ordered {
                format!("{}.", item_number(start + index as u32, depth.ordered))
            } else {
                BULLETS[depth.lists.min(BULLETS.len() - 1)].to_owned()
            };
            let rtl = item.first().is_some_and(Block::starts_rtl) != mirrored();
            h_flex()
                .w_full()
                .items_start()
                .when(rtl, |row| row.flex_row_reverse())
                .child(
                    div()
                        .flex_none()
                        .w(px(if own_checkbox { 0. } else { marker_width }))
                        .when(rtl && !ordered, |marker| marker.text_right())
                        .when(rtl && ordered, |marker| marker.pl(px(4.)))
                        .when(!rtl && ordered, |marker| marker.pr(px(4.)).text_right())
                        .text_color(marker_color)
                        .child(marker),
                )
                .child(div().flex_1().min_w_0().child(render_item(index, item)))
        }))
        .into_any_element()
}

/// Precomputed column measurements for a `Block::Table`, allowing bubble-width sizing and table
/// rendering in the same pass to share one text-measurement pass instead of measuring twice.
#[derive(Debug, Clone)]
pub struct TableLayout {
    widths: Vec<ColumnWidth>,
    preferred: f32,
}

impl TableLayout {
    pub fn preferred_width(&self) -> f32 {
        self.preferred
    }
}

/// `image` draws an image of a cell and gives its width; cells without a drawn image show only
/// their text. `in_full` marks a table that goes on beside its view.
pub fn render_table(
    header: bool,
    rows: &[Vec<TableCell>],
    id: &str,
    own: bool,
    in_full: bool,
    cx: &App,
    image: &dyn Fn(&str) -> Option<(AnyElement, f32)>,
) -> AnyElement {
    render_table_with_layout(header, rows, id, own, in_full, None, cx, image)
}

/// Like [`render_table`], reusing `precomputed` column widths from [`measure_table`] when
/// present. Callers passing `Some(layout)` must measure with the same cell image widths that
/// `image` returns for the same rows.
#[allow(clippy::too_many_arguments)]
pub fn render_table_with_layout(
    header: bool,
    rows: &[Vec<TableCell>],
    id: &str,
    own: bool,
    in_full: bool,
    precomputed: Option<&TableLayout>,
    cx: &App,
    image: &dyn Fn(&str) -> Option<(AnyElement, f32)>,
) -> AnyElement {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut images: Vec<Vec<Vec<(AnyElement, f32)>>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| cell.images.iter().filter_map(|url| image(url)).collect())
                .collect()
        })
        .collect();
    let computed_widths;
    let widths: &[ColumnWidth] = match precomputed.filter(|layout| layout.widths.len() == columns) {
        Some(layout) => &layout.widths,
        None => {
            let image_widths: Vec<Vec<f32>> = images
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|cell| cell.iter().map(|(_, width)| *width).fold(0., f32::max))
                        .collect()
                })
                .collect();
            computed_widths = table_column_widths(header, rows, columns, &image_widths, cx);
            &computed_widths
        }
    };
    let shrink = shrink_factors(widths);
    // The table asks for the width of every column's longest line, so the message grows with it
    // up to its widest; a narrower message shrinks the columns as `ColumnWidth::shrink_weight` says.
    // Below every column's floor it stops shrinking and scrolls sideways, as in a browser.
    let min_width = widths
        .iter()
        .map(|width| width.floor() + CELL_EDGE)
        .sum::<f32>()
        + 1.;
    let table = v_flex()
        .w(px(table_width(widths)))
        .max_w_full()
        .min_w(px(min_width))
        .border_t_1()
        .border_l_1()
        .border_color(theme::border_strong())
        .text_size(px(TABLE_TEXT_SIZE))
        .children(rows.iter().enumerate().map(|(row_index, row)| {
            let is_header = header && row_index == 0;
            let mut row_images = std::mem::take(&mut images[row_index]);
            h_flex()
                .w_full()
                .items_stretch()
                .when(is_header, |line| {
                    line.bg(theme::table_header())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_strong())
                })
                .children(widths.iter().enumerate().filter_map(|(column, _)| {
                    let place = row.get(column).map(|cell| cell.place).unwrap_or_default();
                    let end = (column + place.columns()).min(widths.len());
                    let (over, shrink) = (&widths[column..end], &shrink[column..end]);
                    if over.is_empty() {
                        return None;
                    }
                    let basis = over
                        .iter()
                        .map(|width| width.preferred + CELL_EDGE)
                        .sum::<f32>();
                    // Gives up as much room as the columns it covers do together.
                    let given_up: f32 = over
                        .iter()
                        .zip(shrink)
                        .map(|(width, shrink)| width.preferred * shrink)
                        .sum();
                    let shrink = match over {
                        [_] => shrink[0],
                        _ => given_up / (basis - CELL_EDGE).max(1.),
                    };
                    let cell = div()
                        .flex_basis(px(basis))
                        .flex_shrink(shrink)
                        .min_w(px(over.iter().map(|width| width.floor() + CELL_EDGE).sum()))
                        .px(px(CELL_PADDING_X))
                        .py(px(4.))
                        .border_r_1()
                        .when(!place.open(), |cell| cell.border_b_1())
                        .border_color(theme::border_strong());
                    let cell_images = row_images
                        .get_mut(column)
                        .map(std::mem::take)
                        .unwrap_or_default();
                    Some(match row.get(column) {
                        Some(content) => cell
                            .when(content.align == Align::Center, |cell| cell.text_center())
                            .when(content.align == Align::Right, |cell| cell.text_right())
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .children(cell_images.into_iter().map(|(element, _)| element))
                            .when(!content.inline.is_blank(), |cell| {
                                cell.child(render_inline(
                                    &content.inline,
                                    format!("{id}-{row_index}-{column}"),
                                    own,
                                    cx,
                                ))
                            }),
                        None => cell,
                    })
                }))
        }));
    TableScroll {
        id: SharedString::from(format!("{id}-scroll")).into(),
        table,
        marked: in_full,
    }
    .into_any_element()
}

#[derive(IntoElement)]
struct TableScroll {
    id: ElementId,
    table: Div,
    marked: bool,
}

impl RenderOnce for TableScroll {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let handle = window
            .use_keyed_state(self.id.clone(), cx, |_, _| ScrollHandle::default())
            .read(cx)
            .clone();

        // GPUI measures scroll extent from immediate children. Keep the table directly
        // inside the viewport so the columns' minimum widths contribute to that extent.
        div()
            .id(self.id)
            .relative()
            .max_w_full()
            .min_w_0()
            .child(
                div()
                    .id("viewport")
                    .flex()
                    .max_w_full()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .track_scroll(&handle)
                    .debug_selector(|| TABLE_SCROLL_TAG.into())
                    .when(self.marked, |viewport| viewport.pb(px(TABLE_BAR_ROOM)))
                    .child(self.table.flex_none().debug_selector(|| TABLE_TAG.into())),
            )
            .map(|area| {
                if !self.marked {
                    return area.horizontal_scrollbar(&handle);
                }
                let bar = Scrollbar::horizontal(&handle)
                    .id("bar")
                    .mode(ScrollbarMode::Always)
                    .viewport_from_layout();
                area.child(div().absolute().inset_0().child(bar))
                    .child(edge_lines(
                        &handle,
                        Axis::Horizontal,
                        EdgeTags {
                            start: TABLE_BEFORE_TAG,
                            end: TABLE_MORE_TAG,
                        },
                    ))
            })
    }
}

/// Measures a table's columns once so callers can size the containing bubble and reuse the
/// column widths in [`render_table_with_layout`].
pub fn measure_table(
    header: bool,
    rows: &[Vec<TableCell>],
    cx: &App,
    image_width: &dyn Fn(&str) -> Option<f32>,
) -> TableLayout {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let image_widths: Vec<Vec<f32>> = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|cell| {
                    cell.images
                        .iter()
                        .filter_map(|url| image_width(url))
                        .fold(0., f32::max)
                })
                .collect()
        })
        .collect();
    let widths = table_column_widths(header, rows, columns, &image_widths, cx);
    let preferred = table_width(&widths);
    TableLayout { widths, preferred }
}

/// The width a table asks for: every column at its longest line, plus the borders.
pub fn table_preferred_width(
    header: bool,
    rows: &[Vec<TableCell>],
    cx: &App,
    image_width: &dyn Fn(&str) -> Option<f32>,
) -> f32 {
    measure_table(header, rows, cx, image_width).preferred_width()
}

fn table_width(widths: &[ColumnWidth]) -> f32 {
    1. + widths
        .iter()
        .map(|width| width.preferred + CELL_EDGE)
        .sum::<f32>()
}

const TABLE_TEXT_SIZE: f32 = 13.;
/// Room below a marked table for its scrollbar, which stays visible.
const TABLE_BAR_ROOM: f32 = 14.;
const CELL_PADDING_X: f32 = 8.;
/// Both paddings and the right border of a cell.
const CELL_EDGE: f32 = 2. * CELL_PADDING_X + 1.;
/// The least room a cell with an image keeps; the image fits itself into what it gets.
const IMAGE_CELL_MIN: f32 = 48.;
/// A column never gets narrower than its longest word, up to this width: a table that does not
/// fit scrolls sideways instead, and only a longer word, like a link, breaks.
const COLUMN_FLOOR: f32 = 200.;

/// The text width of one column, as a browser lays out a table with automatic widths:
/// `preferred` fits the longest line without wrapping, `min` the longest word, so text only
/// wraps between words.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ColumnWidth {
    preferred: f32,
    min: f32,
}

impl ColumnWidth {
    /// Flex scales shrinking by the cell's content width (its flex basis without padding and
    /// border), so this weight makes each column give up room in proportion to its slack
    /// (`preferred - min`): every column reaches its longest word at the same table width, as
    /// in a browser.
    fn shrink_weight(&self) -> f32 {
        (self.preferred - self.min).max(1.) / self.preferred.max(1.)
    }

    /// A column keeps its longest word whole, unless that word is wider than `COLUMN_FLOOR`.
    fn floor(&self) -> f32 {
        self.min.min(COLUMN_FLOOR)
    }
}

/// The flex-shrink factor of each column. Flex hands out only part of the missing room when the
/// factors add up to less than one, so they are scaled to make the smallest one 1.
fn shrink_factors(widths: &[ColumnWidth]) -> Vec<f32> {
    let weights: Vec<f32> = widths.iter().map(ColumnWidth::shrink_weight).collect();
    let smallest = weights.iter().copied().fold(f32::INFINITY, f32::min);
    weights.iter().map(|weight| weight / smallest).collect()
}

/// The widths of a table's columns, measured once per table content and font.
fn table_column_widths(
    header: bool,
    rows: &[Vec<TableCell>],
    columns: usize,
    image_widths: &[Vec<f32>],
    cx: &App,
) -> Vec<ColumnWidth> {
    use std::hash::{Hash as _, Hasher as _};
    const CACHE_LIMIT: usize = 256;
    static CACHE: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<u64, Vec<ColumnWidth>>>,
    > = std::sync::LazyLock::new(Default::default);

    let fonts = CellFonts::new(cx);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (header, columns, &fonts.body, &fonts.mono).hash(&mut hasher);
    for (row, widths) in rows.iter().zip(image_widths) {
        row.len().hash(&mut hasher);
        for (cell, width) in row.iter().zip(widths) {
            cell.place.columns().hash(&mut hasher);
            cell.inline.text.hash(&mut hasher);
            for segment in &cell.inline.segments {
                (segment.range.clone(), segment.emoji.is_some()).hash(&mut hasher);
                hash_style_flags(segment.style, &mut hasher);
            }
            width.to_bits().hash(&mut hasher);
        }
    }
    let key = hasher.finish();
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(widths) = cache.get(&key) {
        return widths.clone();
    }
    let widths = column_widths(rows, columns, image_widths, &mut |cell, row_index| {
        fonts.advances(&cell.inline, header && row_index == 0)
    });
    if cache.len() >= CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(key, widths.clone());
    widths
}

fn hash_style_flags(style: StyleFlags, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash as _;
    (
        style.bold,
        style.italic,
        style.code,
        style.mention,
        style.link,
        style.strike,
        style.underline,
        match style.script {
            None => 0u8,
            Some(Script::Super) => 1,
            Some(Script::Sub) => 2,
        },
        match style.size {
            None => (0u8, 0u16),
            Some(FontSize::Small) => (1, 0),
            Some(FontSize::Large) => (2, 0),
            Some(FontSize::Hidden) => (3, 0),
            Some(FontSize::Pixels(px)) => (4, px),
        },
        style.color,
        style.background,
    )
        .hash(hasher);
}

/// `advances` gives every character of a cell's text with the width it is drawn at.
fn column_widths(
    rows: &[Vec<TableCell>],
    columns: usize,
    image_widths: &[Vec<f32>],
    advances: &mut dyn FnMut(&TableCell, usize) -> Vec<(char, f32)>,
) -> Vec<ColumnWidth> {
    let mut widths = vec![ColumnWidth::default(); columns];
    let mut wide = Vec::new();
    for (row_index, row) in rows.iter().enumerate() {
        for (column, cell) in row.iter().enumerate() {
            let (mut preferred, mut min) = line_and_word_width(&advances(cell, row_index));
            let image = image_widths
                .get(row_index)
                .and_then(|row| row.get(column))
                .copied()
                .unwrap_or(0.);
            if image > 0. {
                preferred = preferred.max(image);
                min = min.max(image.min(IMAGE_CELL_MIN));
            }
            if cell.place.columns() > 1 {
                wide.push((column, cell.place.columns(), preferred));
                continue;
            }
            let known = &mut widths[column];
            known.preferred = known.preferred.max(preferred);
            known.min = known.min.max(min);
        }
    }
    // A merged cell that needs more room than its columns have widens them evenly.
    for (column, count, preferred) in wide {
        let end = (column + count).min(widths.len());
        let over = &mut widths[column..end];
        let edges = CELL_EDGE * over.len().saturating_sub(1) as f32;
        let has = over.iter().map(|width| width.preferred).sum::<f32>() + edges;
        let more = (preferred - has).max(0.) / over.len().max(1) as f32;
        over.iter_mut().for_each(|width| width.preferred += more);
    }
    widths
}

/// The longest line and the longest piece the line wrapper keeps whole, by the rule of GPUI's
/// `LineLayout::compute_wrap_boundaries`: a line may break before a word character that follows
/// a space, and before any other character but a space, never before the first character that
/// is not a space, never right after a no-break space, a narrow no-break space or a
/// non-breaking hyphen. So `-` and no-break spaces stay inside a word, a break comes before
/// `/`, `?` and each CJK character, and the spaces after a word count with it. Rounded up by a
/// pixel so a measured line never wraps by a rounding error.
fn line_and_word_width(advances: &[(char, f32)]) -> (f32, f32) {
    let (mut line, mut piece, mut longest_line, mut longest_piece) = (0., 0., 0f32, 0f32);
    let (mut previous, mut started) = ('\n', false);
    for &(ch, advance) in advances {
        if ch == '\n' {
            longest_line = longest_line.max(line);
            longest_piece = longest_piece.max(piece);
            (line, piece, previous, started) = (0., 0., '\n', false);
            continue;
        }
        line += advance;
        let breaks = started
            && ch != ' '
            && ((!is_word_char(ch) && !is_glue_char(previous)) || previous == ' ');
        if breaks {
            longest_piece = longest_piece.max(piece);
            piece = 0.;
        }
        piece += advance;
        started |= ch != ' ';
        previous = ch;
    }
    let longest_line = longest_line.max(line);
    let longest_piece = longest_piece.max(piece);
    let round = |width: f32| if width > 0. { width.ceil() + 1. } else { 0. };
    (round(longest_line), round(longest_piece))
}

/// A copy of `LineWrapper::is_word_char` in `vendor/gpui-pre`, which is not public: the
/// characters a line never breaks before, unless a space comes before them.
fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(c, '\u{00C0}'..='\u{00FF}')
        || matches!(c, '\u{0100}'..='\u{017F}')
        || matches!(c, '\u{0180}'..='\u{024F}')
        || matches!(c, '\u{0370}'..='\u{03FF}')
        || matches!(c, '\u{1F00}'..='\u{1FFF}')
        || matches!(c, '\u{00B7}')
        || matches!(c, '\u{0400}'..='\u{04FF}')
        || matches!(c, '\u{1E00}'..='\u{1EFF}')
        || matches!(c, '\u{0300}'..='\u{036F}')
        || matches!(c, '\u{0980}'..='\u{09FF}')
        || matches!(c, '\u{0590}'..='\u{08FF}')
        || matches!(c, '\u{FB1D}'..='\u{FDFF}')
        || matches!(c, '\u{FE70}'..='\u{FEFC}')
        || matches!(
            c,
            '-' | '_'
                | '.'
                | '\''
                | '’'
                | '‘'
                | '$'
                | '%'
                | '@'
                | '#'
                | '^'
                | '~'
                | ','
                | '='
                | ':'
                | ';'
        )
        || matches!(c, '!' | '?' | ')' | ']' | '}' | '"' | '”' | '»' | '…')
        || matches!(c, '⋯')
        || is_glue_char(c)
}

/// A copy of `LineWrapper::is_glue_char` in `vendor/gpui-pre`: the characters a line never
/// breaks after.
fn is_glue_char(c: char) -> bool {
    matches!(c, '\u{202F}' | '\u{00A0}' | '\u{2011}')
}

/// The fonts a table cell is drawn with (`render_inline`): the body font, monospace for inline
/// code, the emoji font for Teams pictures and emoji, bold for bold text and mentions.
struct CellFonts {
    system: std::sync::Arc<TextSystem>,
    body: SharedString,
    mono: SharedString,
}

impl CellFonts {
    fn new(cx: &App) -> Self {
        Self {
            system: cx.text_system().clone(),
            body: theme::font_family(),
            mono: code_font(cx),
        }
    }

    fn advances(&self, inline: &Inline, header: bool) -> Vec<(char, f32)> {
        let emoji_glyphs = emoji_glyph_ranges(&inline.text);
        inline
            .text
            .char_indices()
            .map(|(at, ch)| {
                let segment = inline
                    .segments
                    .iter()
                    .find(|segment| segment.range.contains(&at));
                let style = segment.map(|segment| segment.style).unwrap_or_default();
                let emoji = segment.is_some_and(|segment| segment.emoji.is_some())
                    || emoji_glyphs.iter().any(|range| range.contains(&at));
                let family = if emoji {
                    SharedString::from(theme::EMOJI_FONT_FAMILY)
                } else if style.code {
                    self.mono.clone()
                } else {
                    self.body.clone()
                };
                let mut chosen = font(family);
                chosen.weight = if style.bold || style.mention {
                    FontWeight::BOLD
                } else if header {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                };
                if style.italic {
                    chosen.style = FontStyle::Italic;
                }
                let size = px(TABLE_TEXT_SIZE * style.font_scale());
                let id = self.system.resolve_font(&chosen);
                (ch, f32::from(self.system.layout_width(id, size, ch)))
            })
            .collect()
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
    if text.is_ascii() || !text.chars().any(may_show_as_emoji) {
        return Vec::new();
    }
    let mut ranges = keycap_ranges(text);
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
                    && crate::emoticons::shows_as_emoji(grapheme))
        })
        .map(|(start, grapheme)| start..start + grapheme.len())
        .collect();
    ranges.extend(glyphs);
    ranges.sort_by_key(|range| range.start);
    ranges
}

/// Whether text with this character can hold an emoji at all. Splitting text into graphemes is slow
/// and runs for every text in every frame; most letters outside ASCII, dashes and quotes rule it out.
fn may_show_as_emoji(character: char) -> bool {
    const FIRST_SYMBOL: char = '\u{203c}';
    match character {
        '\u{a9}' | '\u{ae}' | '\u{3030}' | '\u{303d}' | KEYCAP => true,
        _ if character < FIRST_SYMBOL => false,
        // Chinese, Japanese and Korean text with its punctuation and full-width forms.
        '\u{3000}'..='\u{31ff}' | '\u{3400}'..='\u{d7ff}' | '\u{ff00}'..='\u{ffef}' => false,
        _ => true,
    }
}

/// A one-line label whose emoji take the color emoji font. The parent keeps the same weight and
/// color: a name without emoji takes them from there, and truncation measures with them. Left to the system fallback, an
/// emoji in bold text comes out as a monochrome outline: for a heavier weight the fallback skips
/// the color font, which only has a regular face.
pub fn emoji_label(text: SharedString, weight: FontWeight, color: Hsla) -> StyledText {
    match emoji_label_runs(&text, weight, color) {
        Some(runs) => StyledText::new(text).with_runs(runs),
        None => StyledText::new(text),
    }
}

type TextStyles = Vec<(std::ops::Range<usize>, gpui_kit::HighlightStyle)>;
type TextFamilies = Vec<(std::ops::Range<usize>, SharedString)>;

/// Plain text, such as a message preview, whose emoji take the color emoji font. Everything else
/// comes from the parent: weight, color, italics. Left to the system fallback, an installed font
/// such as Segoe UI Emoji or DejaVu Sans can win and draw the emoji without color.
pub fn emoji_text(text: impl Into<SharedString>) -> StyledText {
    let text = text.into();
    let (splits, families) = emoji_text_styles(&text);
    let styled = StyledText::new(text);
    if families.is_empty() {
        return styled;
    }
    styled
        .with_highlights(splits)
        .with_font_family_overrides(families)
}

/// [`emoji_text`] with marks of its own, such as the words found in a search result.
pub fn emoji_text_with(
    text: String,
    highlights: Vec<(std::ops::Range<usize>, gpui_kit::HighlightStyle)>,
) -> StyledText {
    let (highlights, families) = code_emoji_fonts(&text, highlights);
    StyledText::new(text)
        .with_highlights(highlights)
        .with_font_family_overrides(families)
}

/// The emoji of a code block or code line in the color emoji font, over its syntax colors. As in
/// inline code they keep their color; the code font is the parent's, so the rest keeps it.
/// `highlights` are split at the emoji: a font override reaches only a run inside it.
fn code_emoji_fonts(code: &str, highlights: TextStyles) -> (TextStyles, TextFamilies) {
    let glyphs = emoji_glyph_ranges(code);
    let highlights = split_highlights(highlights, &glyphs, code.len());
    let fonts = glyphs
        .into_iter()
        .map(|range| (range, SharedString::from(theme::EMOJI_FONT_FAMILY)))
        .collect();
    (highlights, fonts)
}

/// The font is set per run, so the empty highlights are needed: they give every emoji a run of
/// its own.
fn emoji_text_styles(text: &str) -> (TextStyles, TextFamilies) {
    emoji_glyph_ranges(text)
        .into_iter()
        .map(|range| {
            (
                (range.clone(), gpui_kit::HighlightStyle::default()),
                (range, SharedString::from(theme::EMOJI_FONT_FAMILY)),
            )
        })
        .unzip()
}

fn emoji_label_runs(text: &str, weight: FontWeight, color: Hsla) -> Option<Vec<TextRun>> {
    let glyphs = emoji_glyph_ranges(text);
    if glyphs.is_empty() {
        return None;
    }
    let run = |len: usize, family: SharedString| TextRun {
        len,
        font: Font {
            weight,
            ..font(family)
        },
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let mut runs = Vec::new();
    let mut at = 0;
    for range in glyphs {
        if range.end <= at {
            continue;
        }
        let start = range.start.max(at);
        if at < start {
            runs.push(run(start - at, theme::font_family()));
        }
        runs.push(run(range.end - start, theme::EMOJI_FONT_FAMILY.into()));
        at = range.end;
    }
    if at < text.len() {
        runs.push(run(text.len() - at, theme::font_family()));
    }
    Some(runs)
}

/// The first code point of every emoji in the picker's index (emojibase). ✓, ★ and other
/// symbols that are not emoji are left out, so they keep the text font.
fn emoji_starts() -> &'static std::collections::HashSet<char> {
    static STARTS: std::sync::LazyLock<std::collections::HashSet<char>> =
        std::sync::LazyLock::new(|| {
            include_str!("../../../../app/assets/emoji/emoji.tsv")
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

/// Emoji drawn as glyphs, not under a Teams picture. Inline code included: they keep their color
/// inside the code pill.
fn emoji_glyphs(inline: &Inline) -> Vec<std::ops::Range<usize>> {
    emoji_glyph_ranges(&inline.text)
        .into_iter()
        .filter(|range| {
            !inline.segments.iter().any(|segment| {
                segment.emoji.is_some()
                    && segment.range.start < range.end
                    && range.start < segment.range.end
            })
        })
        .collect()
}

/// The font family of each part of `inline` that has one, sorted and without overlaps: monospace
/// for inline code around its emoji, the emoji font for emoji glyphs and Teams pictures.
fn inline_font_overrides(
    inline: &Inline,
    glyphs: &[std::ops::Range<usize>],
    mono: SharedString,
    emoji_family: SharedString,
) -> Vec<(std::ops::Range<usize>, SharedString)> {
    let pictures: Vec<_> = inline
        .segments
        .iter()
        .filter(|segment| segment.emoji.is_some())
        .map(|segment| segment.range.clone())
        .collect();
    let mut overrides: Vec<_> = inline
        .segments
        .iter()
        .filter(|segment| segment.style.code && segment.emoji.is_none())
        .flat_map(|segment| cut_out(segment.range.clone(), glyphs))
        .map(|range| (range, mono.clone()))
        .chain(
            glyphs
                .iter()
                .chain(&pictures)
                .map(|range| (range.clone(), emoji_family.clone())),
        )
        .collect();
    overrides.sort_by_key(|(range, _)| range.start);
    overrides
}

/// The cuts that touch `range`. `cuts` are sorted and do not overlap, as `emoji_glyph_ranges`
/// gives them, so a binary search finds both ends.
fn cuts_in<'a>(
    range: &std::ops::Range<usize>,
    cuts: &'a [std::ops::Range<usize>],
) -> &'a [std::ops::Range<usize>] {
    let first = cuts.partition_point(|cut| cut.end <= range.start);
    let last = cuts.partition_point(|cut| cut.start < range.end);
    &cuts[first..last.max(first)]
}

/// The parts of `range` outside every one of `cuts`, in one pass over the cuts inside it.
fn cut_out(
    range: std::ops::Range<usize>,
    cuts: &[std::ops::Range<usize>],
) -> Vec<std::ops::Range<usize>> {
    let mut parts = Vec::new();
    let mut start = range.start;
    for cut in cuts_in(&range, cuts) {
        if start < cut.start {
            parts.push(start..cut.start);
        }
        start = start.max(cut.end);
    }
    if start < range.end {
        parts.push(start..range.end);
    }
    parts
}

/// The pieces of flowed text (`FlowText`) with their fonts: each segment split at the emoji
/// glyphs, which take the emoji font, in inline code too.
fn flow_segments(
    inline: &Inline,
    glyphs: &[std::ops::Range<usize>],
    own: bool,
    mono: SharedString,
    emoji_family: SharedString,
) -> Vec<FlowSegment> {
    inline
        .segments
        .iter()
        .flat_map(|segment| {
            // Flowed text draws no inline images: an emoji glyph stays visible there.
            let highlight = match segment.emoji {
                Some(_) if is_placeholder(inline, segment) => HighlightStyle {
                    color: Some(transparent_black()),
                    ..Default::default()
                },
                _ => highlight_for(segment.style, own),
            };
            let piece = |range, family| FlowSegment {
                range,
                highlight,
                family,
                scale: segment.style.font_scale(),
                raise: segment.style.baseline_raise(),
            };
            if segment.emoji.is_some() {
                return vec![piece(segment.range.clone(), Some(emoji_family.clone()))];
            }
            let family = segment.style.code.then(|| mono.clone());
            let mut pieces: Vec<_> = cut_out(segment.range.clone(), glyphs)
                .into_iter()
                .map(|range| piece(range, family.clone()))
                .chain(cuts_in(&segment.range, glyphs).iter().filter_map(|glyph| {
                    let range =
                        glyph.start.max(segment.range.start)..glyph.end.min(segment.range.end);
                    (!range.is_empty()).then(|| piece(range, Some(emoji_family.clone())))
                }))
                .collect();
            pieces.sort_by_key(|piece| piece.range.start);
            pieces
        })
        .collect()
}

fn render_inline(inline: &Inline, id: String, own: bool, cx: &App) -> AnyElement {
    let mono = code_font(cx);
    let emoji_family = SharedString::from(theme::EMOJI_FONT_FAMILY);
    let glyphs = emoji_glyphs(inline);
    let font_overrides = inline_font_overrides(inline, &glyphs, mono.clone(), emoji_family.clone());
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
        let segments = flow_segments(inline, &glyphs, own, mono, emoji_family);
        return div()
            .w_full()
            .text_color(theme::text())
            .child(
                FlowText::new(ElementId::Name(id.into()), inline.text.clone(), segments)
                    .links(inline.links())
                    .spoken_links(spoken_links(inline))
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
            .right_to_left(inline.starts_rtl())
            .links(inline.links())
            .spoken_links(spoken_links(inline))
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
    let accent = if style.mention_of_me {
        theme::red_soft()
    } else {
        accent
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
    use crate::theme;
    use gpui_kit::{FontWeight, Rgba, black, rgb, transparent_black};

    use super::{
        ColumnWidth, IMAGE_CELL_MIN, MIN_CONTRAST, code_emoji_fonts, column_widths, contrast,
        cut_out, emoji_glyph_ranges, emoji_glyphs, emoji_label_runs, emoji_text_styles,
        flow_segments, hide_ranges, highlights_within, inline_font_overrides, keycap_ranges,
        line_and_word_width, readable, shrink_factors, split_highlights,
    };
    use crate::render::TableCell;
    use crate::render::blocks::{EMOJI_PLACEHOLDER, Inline, InlineEmoji, Segment, StyleFlags};

    #[test]
    fn my_name_is_red_also_inside_a_link() {
        let color = |mention_of_me, link| {
            let style = StyleFlags {
                mention: true,
                mention_of_me,
                link,
                ..StyleFlags::default()
            };
            super::highlight_for(style, false).color
        };
        for link in [false, true] {
            assert_eq!(color(true, link), Some(theme::red_soft()));
            assert_eq!(color(false, link), Some(theme::accent_text()));
        }
    }

    #[test]
    fn wrapped_code_keeps_blank_lines_with_the_line_after_them() {
        let parts = |code: &'static str| -> Vec<_> {
            let parts = super::wrapped_code_parts(code);
            parts.into_iter().map(|part| &code[part]).collect()
        };
        assert_eq!(parts("a\n\n  \nb\nc"), ["a", "\n  \nb", "c"]);
        assert_eq!(parts("\na\n"), ["\na", ""]);
        assert_eq!(parts("a\n\n"), ["a", "\n"]);
        assert_eq!(parts(""), [""]);
        for code in ["a\n\nb", "\r\n\r\né\n", "\n\n\n"] {
            assert_eq!(parts(code).join("\n"), code);
        }
    }

    #[test]
    fn a_line_of_code_keeps_its_share_of_the_highlights() {
        let style = gpui_kit::HighlightStyle::default();
        let comment_over_two_lines = vec![(2..12, style), (14..16, style)];
        let ranges = |part| -> Vec<_> {
            highlights_within(&comment_over_two_lines, part)
                .into_iter()
                .map(|(range, _)| (range.start, range.end))
                .collect()
        };
        assert_eq!(ranges(0..5), [(2, 5)]);
        assert_eq!(ranges(6..13), [(0, 6)]);
        assert_eq!(ranges(14..20), [(0, 2)]);
        assert!(ranges(12..14).is_empty() && ranges(5..5).is_empty());
    }

    /// Ten pixels a character.
    fn tens(text: &str) -> Vec<(char, f32)> {
        text.chars().map(|ch| (ch, 10.)).collect()
    }

    /// Sent text: plain `before`, then `code` as inline code.
    fn with_code(before: &str, code: &str) -> Inline {
        let segment = |range, code| Segment {
            range,
            style: StyleFlags {
                code,
                ..StyleFlags::default()
            },
            link: None,
            emoji: None,
        };
        Inline {
            text: format!("{before}{code}"),
            segments: vec![
                segment(0..before.len(), false),
                segment(before.len()..before.len() + code.len(), true),
            ],
        }
    }

    #[test]
    fn emoji_in_inline_code_take_the_emoji_font_and_the_code_font_goes_around_them() {
        let inline = with_code("Hi 😀 \u{263A} ", "code 😀 1\u{FE0F}\u{20E3} meow");
        let glyphs = emoji_glyphs(&inline);
        let fonts: Vec<_> = inline_font_overrides(&inline, &glyphs, "Mono".into(), "Emoji".into())
            .into_iter()
            .map(|(range, family)| (&inline.text[range], family.to_string()))
            .collect();
        let fonts: Vec<_> = fonts
            .iter()
            .map(|(text, family)| (*text, family.as_str()))
            .collect();
        assert_eq!(
            fonts,
            [
                ("😀", "Emoji"),
                ("code ", "Mono"),
                ("😀", "Emoji"),
                (" ", "Mono"),
                ("1\u{FE0F}\u{20E3}", "Emoji"),
                (" meow", "Mono"),
            ]
        );
    }

    /// Each piece with a font, as the text it covers and the font.
    fn named<'a>(
        inline: &'a Inline,
        pieces: impl IntoIterator<Item = (std::ops::Range<usize>, Option<String>)>,
    ) -> Vec<(&'a str, String)> {
        pieces
            .into_iter()
            .filter_map(|(range, family)| Some((&inline.text[range], family?)))
            .collect()
    }

    #[test]
    fn a_teams_picture_in_inline_code_takes_only_the_emoji_font() {
        let mut inline = with_code("Hi ", "a 😀 ");
        let start = inline.text.len();
        inline.text.push_str(EMOJI_PLACEHOLDER);
        inline.segments.push(Segment {
            range: start..inline.text.len(),
            style: StyleFlags {
                code: true,
                ..StyleFlags::default()
            },
            link: None,
            emoji: Some(InlineEmoji {
                url: "https://example.invalid/e.png".into(),
                words: "🙂".into(),
            }),
        });
        let glyphs = emoji_glyphs(&inline);
        let overrides = inline_font_overrides(&inline, &glyphs, "Mono".into(), "Emoji".into());
        assert!(
            overrides
                .windows(2)
                .all(|pair| pair[0].0.end <= pair[1].0.start)
        );
        let fonts = named(
            &inline,
            overrides
                .into_iter()
                .map(|(range, family)| (range, Some(family.to_string()))),
        );
        assert_eq!(
            fonts,
            [
                ("a ", "Mono".into()),
                ("😀", "Emoji".into()),
                (" ", "Mono".into()),
                (EMOJI_PLACEHOLDER, "Emoji".into()),
            ]
        );
    }

    #[test]
    fn an_emoji_that_overlaps_a_teams_picture_gets_no_second_font_run() {
        let mut inline = with_code("Hi ", "a");
        let start = inline.text.len();
        inline.text.push('\u{1F44B}');
        inline.segments.push(Segment {
            range: start..inline.text.len(),
            style: StyleFlags::default(),
            link: None,
            emoji: Some(InlineEmoji {
                url: "https://example.invalid/e.png".into(),
                words: "🙂".into(),
            }),
        });
        // The skin tone joins the picture's emoji to one grapheme that is longer than the picture.
        inline.text.push('\u{1F3FD}');
        assert!(emoji_glyphs(&inline).is_empty());
    }

    #[test]
    fn flowed_text_splits_at_emoji_and_gives_them_the_emoji_font() {
        let mut inline = with_code("Hi 😀 x", "code 😅 meow");
        inline.segments[0].style.script = Some(crate::render::blocks::Script::Super);
        let glyphs = emoji_glyphs(&inline);
        let pieces = flow_segments(&inline, &glyphs, false, "Mono".into(), "Emoji".into());
        assert!(
            pieces
                .windows(2)
                .all(|pair| pair[0].range.end == pair[1].range.start)
        );
        assert_eq!(
            pieces.last().map(|piece| piece.range.end),
            Some(inline.text.len())
        );
        let fonts = named(
            &inline,
            pieces
                .into_iter()
                .map(|piece| (piece.range, piece.family.map(|family| family.to_string()))),
        );
        assert_eq!(
            fonts,
            [
                ("😀", "Emoji".into()),
                ("code ", "Mono".into()),
                ("😅", "Emoji".into()),
                (" meow", "Mono".into()),
            ]
        );
    }

    #[test]
    fn cut_out_keeps_the_gaps_between_cuts_inside_the_range() {
        let cuts = [0..2, 4..6, 6..8, 12..14, 20..22];
        // Cuts at both edges, touching cuts, and cuts outside the range.
        assert_eq!(cut_out(4..14, &cuts), [8..12]);
        assert_eq!(cut_out(3..16, &cuts), [3..4, 8..12, 14..16]);
        assert_eq!(cut_out(1..5, &cuts), [2..4]);
        assert_eq!(cut_out(14..20, &cuts), [14..20]);
        assert_eq!(cut_out(4..8, &cuts), Vec::<std::ops::Range<usize>>::new());
        assert_eq!(cut_out(30..40, &cuts), [30..40]);
    }

    #[test]
    fn a_long_code_span_full_of_emoji_keeps_every_gap_in_the_code_font() {
        let code = "x😀".repeat(2_000);
        let inline = with_code("Hi ", &code);
        let glyphs = emoji_glyphs(&inline);
        let overrides = inline_font_overrides(&inline, &glyphs, "Mono".into(), "Emoji".into());
        assert_eq!(overrides.len(), 4_000);
        assert!(
            overrides
                .windows(2)
                .all(|pair| pair[0].0.end == pair[1].0.start)
        );
        assert!(
            overrides
                .iter()
                .enumerate()
                .all(|(index, (range, family))| {
                    let (text, font) = if index % 2 == 0 {
                        ("x", "Mono")
                    } else {
                        ("😀", "Emoji")
                    };
                    &inline.text[range.clone()] == text && family.as_ref() == font
                })
        );
    }

    #[test]
    fn a_cell_wants_its_longest_line_and_keeps_its_longest_word() {
        // One pixel more than measured, so rounding never wraps.
        // The space after a word wraps with it.
        assert_eq!(line_and_word_width(&tens("Example processor")), (171., 91.));
        assert_eq!(line_and_word_width(&tens("processor unit")).1, 101.);
        assert_eq!(line_and_word_width(&tens("ab\nlonger line")), (111., 71.));
        // The line wrapper keeps `-` and no-break spaces inside a word, and breaks before `/`
        // and before a CJK character, but not after it.
        assert_eq!(line_and_word_width(&tens("DEMO-CPU-14700K")).1, 151.);
        assert_eq!(line_and_word_width(&tens("10\u{a0}kg")).1, 51.);
        assert_eq!(line_and_word_width(&tens("3.40/LGA1700")).1, 81.);
        // No break after a no-break space, a narrow one or a non-breaking hyphen, so the
        // mark stays with its word.
        assert_eq!(line_and_word_width(&tens("ab cd\u{a0}?")).1, 41.);
        assert_eq!(line_and_word_width(&tens("ab cd\u{202f}?")).1, 41.);
        assert_eq!(line_and_word_width(&tens("ab cd\u{2011}/")).1, 41.);
        // `?` never starts a line, glue or not.
        assert_eq!(line_and_word_width(&tens("ab cdef?")).1, 51.);
        assert_eq!(line_and_word_width(&tens("好world")).1, 61.);
        assert_eq!(line_and_word_width(&tens("ab (cd)")).1, 41.);
        assert_eq!(line_and_word_width(&tens("Κοινή χρήση")).1, 61.);
        assert_eq!(line_and_word_width(&[]), (0., 0.));
    }

    #[test]
    fn a_column_takes_its_widest_cell_and_an_image_its_width() {
        let cell = |text: &str| TableCell {
            place: Default::default(),
            inline: crate::render::blocks::Inline::plain(text),
            images: Vec::new(),
            align: Default::default(),
        };
        let rows = vec![
            vec![cell("SKU"), cell("Description")],
            vec![
                cell("DEMO-CPU-14700K-BOX"),
                cell("Example processor, boxed"),
            ],
            vec![cell("X")],
        ];
        let images = vec![vec![0., 0.], vec![0., 0.], vec![300.]];
        let widths = column_widths(&rows, 2, &images, &mut |cell, _| tens(&cell.inline.text));
        let column = |preferred, min| ColumnWidth { preferred, min };
        assert_eq!(widths, [column(300., 191.), column(241., 111.)]);
        assert_eq!(
            column_widths(&rows[2..], 1, &[vec![30.]], &mut |_, _| Vec::new()),
            [column(30., 30_f32.min(IMAGE_CELL_MIN))]
        );
    }

    #[test]
    fn every_column_reaches_its_longest_word_at_the_same_table_width() {
        let widths = [
            ColumnWidth {
                preferred: 40.,
                min: 20.,
            },
            ColumnWidth {
                preferred: 400.,
                min: 200.,
            },
            ColumnWidth {
                preferred: 190.,
                min: 190.,
            },
        ];
        let factors = shrink_factors(&widths);
        assert!(factors.iter().all(|factor| *factor >= 1.));
        // Flex takes room in proportion to factor × content basis: that must follow the slack.
        let taken: Vec<f32> = widths
            .iter()
            .zip(&factors)
            .map(|(width, factor)| factor * width.preferred)
            .collect();
        let ratio = taken[1] / taken[0];
        assert!((ratio - 200. / 20.).abs() < 1e-3, "{ratio}");
        assert!(taken[2] < taken[0], "a column without slack barely shrinks");
    }

    #[test]
    fn no_emoji_starts_with_a_character_that_rules_emoji_out() {
        let ruled_out: Vec<char> = super::emoji_starts()
            .iter()
            .copied()
            .filter(|start| !start.is_ascii() && !super::may_show_as_emoji(*start))
            .collect();
        assert!(ruled_out.is_empty(), "{ruled_out:?}");
        for flag in [
            "🇮🇹",
            "🏴\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
            "1\u{20e3}",
        ] {
            assert_eq!(super::emoji_glyph_ranges(flag), [0..flag.len()], "{flag}");
        }
        for text in [
            "Grüße, „Zoë“ – naïve…",
            "Привет",
            "日本語、テキスト。（全角）",
            "안녕하세요",
        ] {
            assert!(!text.chars().any(super::may_show_as_emoji), "{text}");
        }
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

    #[test]
    fn a_label_gives_only_its_emoji_the_emoji_font() {
        let runs = |text| {
            emoji_label_runs(text, FontWeight::BOLD, black()).map(|runs| {
                runs.iter()
                    .map(|run| (run.len, run.font.family.to_string(), run.font.weight))
                    .collect::<Vec<_>>()
            })
        };
        let (text, emoji) = (
            theme::font_family().to_string(),
            theme::EMOJI_FONT_FAMILY.to_owned(),
        );
        assert_eq!(runs("Team ✔ ▶"), None);
        assert_eq!(
            runs("Team 🤘 now"),
            Some(vec![
                (5, text.clone(), FontWeight::BOLD),
                ("🤘".len(), emoji, FontWeight::BOLD),
                (4, text, FontWeight::BOLD),
            ])
        );
    }

    #[test]
    fn emoji_in_a_code_block_take_the_emoji_font_and_keep_their_syntax_color() {
        let code = "let s = \"hi 😀👍🏽\"; // ✔ done";
        let string = code.find('"').unwrap()..code.rfind('"').unwrap() + 1;
        let color = HighlightStyle {
            font_style: Some(gpui_kit::FontStyle::Italic),
            ..Default::default()
        };
        let (highlights, fonts) = code_emoji_fonts(code, vec![(string.clone(), color)]);
        let set: Vec<_> = fonts
            .iter()
            .map(|(range, _)| &code[range.clone()])
            .collect();
        assert_eq!(set, ["😀", "👍🏽"]);
        assert!(
            fonts
                .iter()
                .all(|(_, family)| family.as_ref() == theme::EMOJI_FONT_FAMILY)
        );
        // Every emoji is a run of its own, and the string keeps its color around and on them.
        for (glyph, _) in &fonts {
            assert!(highlights.iter().any(|(range, _)| range == glyph));
        }
        assert!(highlights.iter().all(|(range, style)| {
            let in_string = string.start <= range.start && range.end <= string.end;
            (*style == color) == in_string
        }));
        assert!(
            highlights
                .windows(2)
                .all(|pair| pair[0].0.end == pair[1].0.start)
        );
    }

    #[test]
    fn a_code_line_without_emoji_keeps_only_the_code_font() {
        let (highlights, fonts) = code_emoji_fonts("cargo t ✔ ☺", Vec::new());
        assert!(highlights.is_empty() && fonts.is_empty());
    }

    #[test]
    fn every_emoji_of_a_preview_gets_a_run_in_the_emoji_font() {
        let (splits, families) = emoji_text_styles("no emoji ✔");
        assert!(splits.is_empty() && families.is_empty());

        let text = "ok 😂👍 1\u{fe0f}\u{20e3}";
        let (splits, families) = emoji_text_styles(text);
        let emoji = ["😂", "👍", "1\u{fe0f}\u{20e3}"];
        let split: Vec<_> = splits
            .iter()
            .map(|(range, _)| &text[range.clone()])
            .collect();
        let set: Vec<_> = families
            .iter()
            .map(|(range, _)| &text[range.clone()])
            .collect();
        assert_eq!(split, emoji);
        assert_eq!(set, emoji);
        assert!(
            splits
                .iter()
                .all(|(_, style)| *style == HighlightStyle::default())
        );
        assert!(
            families
                .iter()
                .all(|(_, family)| *family == theme::EMOJI_FONT_FAMILY)
        );
    }
    use gpui_kit::HighlightStyle;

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
