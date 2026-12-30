use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::base::TextSelection;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, DevicePixels, Font, FontId,
    FontMetrics, FontRun, GlyphId, HeadlessAppContext, HighlightStyle, Hsla, IntoElement,
    LineLayout, NoopTextSystem, ParentElement as _, Pixels, PlatformTextSystem, Render,
    RenderGlyphParams, ShapedGlyph, ShapedRun, Size, Styled as _, StyledText, TextLayout,
    TextRenderingMode, Window, div, hsla, point, px, size,
};
use gpui_kit::{
    ElementId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
};
use unicode_bidi::BidiInfo;
use unicode_segmentation::UnicodeSegmentation as _;

use super::selectable::{PillLine, SelectableRichText, horizontal_stretches, range_lines};

const ADVANCE: f32 = 10.;
const FONT_SIZE: f32 = 16.;
const ROW_HEIGHT: f32 = 20.;
const COLUMN_WIDTH: f32 = 200.;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum GlyphOrder {
    LeftToRight,
    FromParagraphStart,
}

pub(super) struct ReorderingTextSystem {
    pub(super) fallback: NoopTextSystem,
    pub(super) order: GlyphOrder,
    /// Draws لا as one glyph, like most Arabic fonts.
    pub(super) ligatures: bool,
}

impl PlatformTextSystem for ReorderingTextSystem {
    fn add_fonts(&self, fonts: Vec<Cow<'static, [u8]>>) -> anyhow::Result<()> {
        self.fallback.add_fonts(fonts)
    }

    fn all_font_names(&self) -> Vec<String> {
        self.fallback.all_font_names()
    }

    fn font_id(&self, descriptor: &Font) -> anyhow::Result<FontId> {
        self.fallback.font_id(descriptor)
    }

    fn font_metrics(&self, font_id: FontId) -> FontMetrics {
        self.fallback.font_metrics(font_id)
    }

    fn typographic_bounds(
        &self,
        font_id: FontId,
        glyph_id: GlyphId,
    ) -> anyhow::Result<Bounds<f32>> {
        self.fallback.typographic_bounds(font_id, glyph_id)
    }

    fn advance(&self, font_id: FontId, glyph_id: GlyphId) -> anyhow::Result<Size<f32>> {
        self.fallback.advance(font_id, glyph_id)
    }

    fn glyph_for_char(&self, font_id: FontId, character: char) -> Option<GlyphId> {
        self.fallback.glyph_for_char(font_id, character)
    }

    fn glyph_raster_bounds(
        &self,
        params: &RenderGlyphParams,
    ) -> anyhow::Result<Bounds<DevicePixels>> {
        self.fallback.glyph_raster_bounds(params)
    }

    fn rasterize_glyph(
        &self,
        params: &RenderGlyphParams,
        raster_bounds: Bounds<DevicePixels>,
    ) -> anyhow::Result<(Size<DevicePixels>, Vec<u8>)> {
        self.fallback.rasterize_glyph(params, raster_bounds)
    }

    fn layout_line(&self, text: &str, font_size: Pixels, runs: &[FontRun]) -> LineLayout {
        let metrics = self.fallback.layout_line(text, font_size, runs);
        let from_right = self.order == GlyphOrder::FromParagraphStart && is_rtl_paragraph(text);
        let room = if self.order == GlyphOrder::LeftToRight {
            trailing_room_left_of_origin(text)
        } else {
            0
        };
        let mut glyphs: Vec<_> = visual_indices(text)
            .into_iter()
            .enumerate()
            .map(|(place, index)| ShapedGlyph {
                id: GlyphId(1),
                position: point(px((place as f32 - room as f32) * ADVANCE), px(0.)),
                index,
                is_emoji: false,
            })
            .collect();
        if self.ligatures {
            for (lam, _) in text.match_indices("لا") {
                let alef = lam + 'ل'.len_utf8();
                glyphs.retain(|glyph| glyph.index != lam);
                glyphs
                    .iter_mut()
                    .filter(|glyph| glyph.index == alef)
                    .for_each(|glyph| glyph.index = lam);
            }
        }
        if from_right {
            glyphs.reverse();
        }
        LineLayout {
            width: px(text.chars().count() as f32 * ADVANCE),
            runs: vec![ShapedRun {
                font_id: FontId(0),
                glyphs,
            }],
            ..metrics
        }
    }

    fn recommended_rendering_mode(&self, font_id: FontId, font_size: Pixels) -> TextRenderingMode {
        self.fallback.recommended_rendering_mode(font_id, font_size)
    }
}

fn visual_indices(text: &str) -> Vec<usize> {
    let bidi = BidiInfo::new(text, None);
    bidi.paragraphs
        .iter()
        .flat_map(|paragraph| bidi.visual_runs(paragraph, paragraph.range.clone()).1)
        .flat_map(|range| {
            let mut indices: Vec<_> = text[range.clone()]
                .char_indices()
                .map(|(offset, _)| range.start + offset)
                .collect();
            if bidi.levels[range.start].is_rtl() {
                indices.reverse();
            }
            indices
        })
        .collect()
}

fn is_rtl_paragraph(text: &str) -> bool {
    BidiInfo::new(text, None)
        .paragraphs
        .first()
        .is_some_and(|paragraph| paragraph.level.is_rtl())
}

fn trailing_room_left_of_origin(text: &str) -> usize {
    if is_rtl_paragraph(text) {
        text.chars().rev().take_while(|c| c.is_whitespace()).count()
    } else {
        0
    }
}

struct Message {
    text: StyledText,
    columns: f32,
    right_aligned: bool,
}

impl Render for Message {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let text = std::mem::replace(&mut self.text, StyledText::new(""));
        let body = div()
            .w(px(self.columns * ADVANCE))
            .text_size(px(FONT_SIZE))
            .line_height(px(ROW_HEIGHT))
            .child(text);
        if self.right_aligned {
            body.text_right()
        } else {
            body
        }
    }
}

struct Columns {
    cells: Vec<Vec<&'static str>>,
}

impl Render for Columns {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().children(self.cells.iter().enumerate().map(|(row, cells)| {
            div()
                .flex()
                .text_size(px(FONT_SIZE))
                .line_height(px(ROW_HEIGHT))
                .children(cells.iter().enumerate().map(move |(column, text)| {
                    div().w(px(COLUMN_WIDTH)).child(
                        SelectableRichText::new(
                            ElementId::Name(format!("{row}-{column}").into()),
                            *text,
                            vec![],
                        )
                        .right_to_left(true),
                    )
                }))
        }))
    }
}

struct SelectableWindow {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
}

impl SelectableWindow {
    fn new(cells: Vec<Vec<&'static str>>) -> Self {
        let mut cx = HeadlessAppContext::new(Arc::new(ReorderingTextSystem {
            fallback: NoopTextSystem::new(),
            order: GlyphOrder::LeftToRight,
            ligatures: false,
        }));
        cx.update(gpui_kit::init);
        let window = cx
            .open_window(size(px(600.), px(400.)), |window, cx: &mut App| {
                let columns = cx.new(|_| Columns { cells });
                cx.new(|cx| gpui_kit::base::Root::new(columns, window, cx))
            })
            .expect("open a headless window")
            .into();
        SelectableWindow { cx, window }
    }

    fn selected_after(&mut self, gesture: impl FnOnce(&mut Window, &mut App)) -> String {
        self.cx
            .update_window(self.window, |_, window, cx| {
                window.render_frame(cx);
                gesture(window, cx);
                window.render_frame(cx);
                TextSelection::selected_text(window, cx)
            })
            .expect("the window is open")
    }

    /// Presses `click_count` times on `from` and drags over `through` before letting go.
    fn selected_by_drag(&mut self, click_count: usize, from: f32, through: &[f32]) -> String {
        self.selected_after(|window, cx| {
            let at = |x: f32| point(px(x), px(5.));
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position: at(from),
                    click_count,
                    ..Default::default()
                }),
                cx,
            );
            for x in through {
                window.dispatch_event(
                    PlatformInput::MouseMove(MouseMoveEvent {
                        position: at(*x),
                        pressed_button: Some(MouseButton::Left),
                        ..Default::default()
                    }),
                    cx,
                );
            }
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position: at(through.last().copied().unwrap_or(from)),
                    click_count,
                    ..Default::default()
                }),
                cx,
            );
        })
    }

    /// A place inside `word`: every other word would be selected by a double click elsewhere.
    fn x_of(&mut self, word: &str) -> f32 {
        (1..120)
            .map(|step| step as f32 * 5.)
            .find(|x| self.selected_by_clicks(*x, 5., 2) == word)
            .expect("the word is on screen")
    }

    fn selected_by_clicks(&mut self, x: f32, y: f32, click_count: usize) -> String {
        self.selected_after(|window, cx| {
            let position = point(px(x), px(y));
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    click_count,
                    ..Default::default()
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    click_count,
                    ..Default::default()
                }),
                cx,
            );
        })
    }
}

struct Painted {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    layout: TextLayout,
}

impl Painted {
    fn new(text: StyledText, columns: f32, right_aligned: bool) -> Self {
        Self::shaped(text, columns, right_aligned, GlyphOrder::LeftToRight)
    }

    fn shaped(text: StyledText, columns: f32, right_aligned: bool, order: GlyphOrder) -> Self {
        let mut cx = HeadlessAppContext::new(Arc::new(ReorderingTextSystem {
            fallback: NoopTextSystem::new(),
            order,
            ligatures: false,
        }));
        let layout = text.layout().clone();
        let window = cx
            .open_window(size(px(600.), px(400.)), |_, cx: &mut App| {
                cx.new(|_| Message {
                    text,
                    columns,
                    right_aligned,
                })
            })
            .expect("open a headless window")
            .into();
        Painted { cx, window, layout }
    }

    fn rows(&self) -> Vec<String> {
        self.layout
            .wrapped_text()
            .lines()
            .map(|row| row.trim().to_owned())
            .collect()
    }

    fn stretches(&self, range: Range<usize>) -> Vec<(f32, f32, f32)> {
        self.layout
            .reordered_bounds_for_range(range)
            .expect("the line holds right-to-left text")
            .into_iter()
            .map(|bounds| {
                (
                    bounds.left().into(),
                    bounds.right().into(),
                    bounds.top().into(),
                )
            })
            .collect()
    }

    fn caret(&self, index: usize) -> (f32, f32) {
        let position = self.layout.position_for_index(index).expect("in the text");
        (position.x.into(), position.y.into())
    }

    fn selected_by_multi_click(&self, range: Range<usize>) -> Range<usize> {
        let [start, end] = self
            .layout
            .reordered_selection_points(range)
            .expect("the text holds right-to-left text")
            .map(|point| {
                self.layout
                    .reordered_caret_index(point)
                    .expect("the text holds right-to-left text")
            });
        start.min(end)..start.max(end)
    }

    fn background_stretches(&mut self, color: Hsla) -> Vec<(f32, f32)> {
        self.cx
            .update_window(self.window, |_, window, _| {
                let scale = window.scale_factor();
                window
                    .painted_quads()
                    .iter()
                    .filter(|quad| quad.background == color.into())
                    .map(|quad| {
                        let left = quad.bounds.origin.x.as_f32() / scale;
                        (left, left + quad.bounds.size.width.as_f32() / scale)
                    })
                    .collect()
            })
            .expect("the window is open")
    }
}

fn range_of(text: &str, part: &str) -> Range<usize> {
    let start = text.find(part).expect("part of the text");
    start..start + part.len()
}

#[test]
fn wrapped_arabic_reads_from_the_first_row_to_the_last() {
    let message = Painted::new(StyledText::new("واحد اثنان ثلاثة"), 11., true);
    assert_eq!(message.rows(), ["واحد اثنان", "ثلاثة"]);
}

#[test]
fn an_arabic_word_moves_to_the_next_row_whole() {
    let message = Painted::new(StyledText::new("سلام عليكم جميعا"), 8., true);
    assert_eq!(message.rows(), ["سلام", "عليكم", "جميعا"]);
}

#[test]
fn latin_words_keep_their_place_in_a_wrapped_arabic_message() {
    const TEXT: &str = "ابجد cd هو";
    let message = Painted::new(StyledText::new(TEXT), 5., true);
    assert_eq!(message.rows(), ["ابجد", "cd هو"]);
    assert_eq!(
        message.stretches(range_of(TEXT, "cd")),
        [(30., 50., ROW_HEIGHT)]
    );
    assert_eq!(
        message.stretches(range_of(TEXT, "هو")),
        [(0., 20., ROW_HEIGHT)]
    );
}

#[test]
fn room_for_the_time_does_not_wrap_a_message_that_fits() {
    let message = Painted::new(StyledText::new("سلام\u{a0}\u{a0}"), 6., false);
    assert_eq!(message.rows().len(), 1);
    assert_eq!(message.stretches(0.."سلام".len()), [(20., 60., 0.)]);
}

#[test]
fn a_right_aligned_message_is_found_where_it_is_painted() {
    const TEXT: &str = "سلام";
    let message = Painted::new(StyledText::new(TEXT), 10., true);
    assert_eq!(message.stretches(0..TEXT.len()), [(60., 100., 0.)]);
    assert_eq!(message.caret(0), (100., 0.));
    assert_eq!(message.caret(TEXT.len()), (60., 0.));
    let last_letter = message.layout.index_for_position(point(px(65.), px(5.)));
    assert_eq!(last_letter, Ok(range_of(TEXT, "م").start));
}

#[test]
fn each_style_stays_on_its_own_words_in_arabic() {
    const TEXT: &str = "اب cd هو";
    let marked = hsla(0.1, 1., 0.5, 1.);
    let style = HighlightStyle {
        background_color: Some(marked),
        ..Default::default()
    };
    let text = StyledText::new(TEXT).with_highlights([(range_of(TEXT, "cd"), style)]);
    let mut message = Painted::new(text, 20., false);
    assert_eq!(message.background_stretches(marked), [(30., 50.)]);
}

#[test]
fn left_to_right_text_keeps_the_usual_layout() {
    const TEXT: &str = "one two three";
    let message = Painted::new(StyledText::new(TEXT), 8., false);
    assert_eq!(message.rows(), ["one two", "three"]);
    assert_eq!(message.layout.reordered_bounds_for_range(0..3), None);
    assert_eq!(message.caret(4), (40., 0.));
}

#[test]
fn a_greek_word_moves_to_the_next_row_whole() {
    let message = Painted::new(StyledText::new("Κοινή χρήση οθόνης;"), 8., false);
    assert_eq!(message.rows(), ["Κοινή", "χρήση", "οθόνης;"]);
    let with_breathings = Painted::new(StyledText::new("ἡμέρα ἀγαθὴ ᾠδή"), 8., false);
    assert_eq!(with_breathings.rows(), ["ἡμέρα", "ἀγαθὴ", "ᾠδή"]);
    let raised_dot = Painted::new(StyledText::new("Καλή μέρα· ναι"), 9., false);
    assert_eq!(raised_dot.rows(), ["Καλή", "μέρα· ναι"]);
}

#[test]
fn a_shaper_that_starts_at_the_right_edge_gives_the_same_rows() {
    for (text, columns) in [
        ("واحد اثنان ثلاثة", 11.),
        ("ابجد cd هو حطي كلا", 11.),
        ("ابجد هو cd", 10.),
        ("سلام", 10.),
    ] {
        let from_left = Painted::new(StyledText::new(text), columns, true);
        let from_right = Painted::shaped(
            StyledText::new(text),
            columns,
            true,
            GlyphOrder::FromParagraphStart,
        );
        assert_eq!(from_left.rows(), from_right.rows());
        assert_eq!(
            from_left.stretches(0..text.len()),
            from_right.stretches(0..text.len())
        );
        assert!(
            from_right
                .stretches(0..text.len())
                .iter()
                .all(|(left, right, _)| *left >= 0. && *right <= columns * ADVANCE)
        );
    }
}

#[test]
fn a_double_click_selects_the_arabic_word_in_an_english_message() {
    const TEXT: &str = "hello ابجد world";
    let message = Painted::new(StyledText::new(TEXT), 30., false);
    for word in ["hello", "ابجد", "world"] {
        let range = range_of(TEXT, word);
        assert_eq!(message.selected_by_multi_click(range.clone()), range);
    }
}

#[test]
fn a_triple_click_selects_every_row_of_the_line() {
    for (text, columns, right_aligned) in [
        ("سلام عليكم جميعا", 8., true),
        ("واحد اثنان ثلاثة", 11., true),
        ("hello ابجد", 30., false),
    ] {
        let message = Painted::new(StyledText::new(text), columns, right_aligned);
        assert_eq!(
            message.selected_by_multi_click(0..text.len()),
            0..text.len()
        );
    }
}

#[test]
fn a_triple_click_keeps_to_its_line_when_the_message_mixes_directions() {
    const TEXT: &str = "سلام عليكم\none two three";
    let message = Painted::new(StyledText::new(TEXT), 8., true);
    for line in TEXT.lines() {
        let range = range_of(TEXT, line);
        assert_eq!(message.selected_by_multi_click(range.clone()), range);
    }
    assert_eq!(
        message.stretches(range_of(TEXT, "three")),
        [(30., 80., 3. * ROW_HEIGHT)]
    );
}

#[test]
fn a_drag_can_end_in_the_middle_of_a_row() {
    const TEXT: &str = "سلام عليكم جميعا";
    let message = Painted::new(StyledText::new(TEXT), 8., true);
    let caret = |x: f32, y: f32| message.layout.reordered_caret_index(point(px(x), px(y)));
    assert_eq!(caret(61., 5.), Some("سل".len()));
    assert_eq!(caret(61., 25.), Some("سلام عل".len()));
    assert_eq!(caret(500., 25.), Some("سلام ".len()));
    assert_eq!(caret(0., -5.), Some(0));
    assert_eq!(caret(0., 500.), Some(TEXT.len()));
}

#[test]
fn a_drag_after_a_double_click_grows_by_whole_words() {
    let mut window = SelectableWindow::new(vec![vec!["one two three four"]]);
    let [one, two, three, four] = ["one", "two", "three", "four"].map(|word| window.x_of(word));

    assert_eq!(window.selected_by_drag(2, two, &[two + 1.]), "two");
    assert_eq!(window.selected_by_drag(2, two, &[three]), "two three");
    assert_eq!(
        window.selected_by_drag(2, three, &[two, one]),
        "one two three"
    );
    // Back over the clicked word and on: it stays selected all the time.
    assert_eq!(
        window.selected_by_drag(2, three, &[one, four]),
        "three four"
    );
    assert_eq!(window.selected_by_drag(2, three, &[four, three]), "three");
    assert_eq!(
        window.selected_by_drag(3, three, &[one]),
        "one two three four"
    );
}

#[test]
fn clicking_selects_an_arabic_word_and_then_its_line() {
    let mut window = SelectableWindow::new(vec![vec!["سلام عليكم، جميعا"]]);
    assert_eq!(window.selected_by_clicks(115., 5., 2), "عليكم");
    assert_eq!(window.selected_by_clicks(115., 5., 3), "سلام عليكم، جميعا");
}

fn selected_cells(cells: Vec<Vec<&'static str>>, from: (f32, f32), to: (f32, f32)) -> Vec<String> {
    let selected = SelectableWindow::new(cells).selected_after(|window, cx| {
        window.drag(point(px(from.0), px(from.1)), point(px(to.0), px(to.1)), cx);
    });
    let mut lines: Vec<_> = selected.lines().map(str::to_owned).collect();
    lines.sort_unstable();
    lines
}

fn sorted(cells: &[&str]) -> Vec<String> {
    let mut cells: Vec<_> = cells.iter().map(|cell| (*cell).to_owned()).collect();
    cells.sort_unstable();
    cells
}

#[test]
fn a_double_click_takes_both_halves_of_a_persian_word() {
    let mut window = SelectableWindow::new(vec![vec!["می\u{200c}خواهم بروم"]]);
    assert_eq!(window.selected_by_clicks(195., 5., 2), "می\u{200c}خواهم");
}

#[test]
fn a_double_click_selects_a_greek_word_without_its_punctuation() {
    // The Greek question mark and the raised dot have code points among the letters.
    let mut window = SelectableWindow::new(vec![vec!["Τι ώρα\u{37e} ᾠδή\u{387}"]]);
    assert_eq!(window.selected_by_clicks(125., 5., 2), "ώρα");
    assert_eq!(window.selected_by_clicks(175., 5., 2), "ᾠδή");
}

#[test]
fn dragging_over_arabic_columns_selects_the_cells_between_the_two_points() {
    let cells = vec![vec!["اول", "ثاني"], vec!["ثالث", "رابع"]];
    let across = selected_cells(cells.clone(), (150., 5.), (250., 25.));
    assert!(across.contains(&"ثاني".to_owned()));
    assert!(across.contains(&"ثالث".to_owned()));
    let back = selected_cells(cells, (398., 5.), (10., 25.));
    assert_eq!(back, sorted(&["ثاني", "ثالث"]));
}

#[test]
fn a_vowel_mark_stays_with_its_letter() {
    const TEXT: &str = "مُحَمَّد";
    let message = Painted::new(StyledText::new(TEXT), 20., false);
    let starts: Vec<_> = TEXT
        .grapheme_indices(true)
        .map(|(start, _)| start)
        .collect();
    for x in 0..90 {
        let caret = message
            .layout
            .reordered_caret_index(point(px(x as f32), px(5.)))
            .expect("right-to-left text");
        assert!(caret == TEXT.len() || starts.contains(&caret));
    }
}

#[test]
fn a_narrow_row_never_starts_with_a_vowel_mark() {
    const TEXT: &str = "דָדָדָדָ";
    let message = Painted::new(StyledText::new(TEXT), 3., true);
    let rows = message.rows();
    assert!(rows.len() > 1);
    assert!(rows.iter().all(|row| row.starts_with('ד')));
}

#[test]
fn the_caret_before_a_trailing_space_is_not_at_the_end_of_the_row() {
    const TEXT: &str = "abc אבג דה";
    let message = Painted::new(StyledText::new(TEXT), 8., false);
    assert_eq!(message.rows(), ["abc אבג", "דה"]);
    let space = "abc אבג".len();
    assert_eq!(message.caret(space), (70., 0.));
    assert_eq!(message.caret(space + 1), (80., 0.));
}

#[test]
fn letters_between_two_selected_stretches_stay_unselected() {
    const TEXT: &str = "abc אבג";
    let message = Painted::new(StyledText::new(TEXT), 20., false);
    let selected = horizontal_stretches(0.."abc א".len(), &message.layout);
    assert_eq!(selected, [(px(0.), px(40.)), (px(60.), px(70.))]);
}

#[test]
fn a_pill_after_a_wrap_starts_at_its_right_aligned_row() {
    const TEXT: &str = "one two code";
    let message = Painted::new(StyledText::new(TEXT), 8., true);
    assert_eq!(message.rows(), ["one two", "code"]);
    assert_eq!(
        range_lines(TEXT, range_of(TEXT, "code"), &message.layout),
        [PillLine {
            left: px(40.),
            right: px(80.),
            top: px(ROW_HEIGHT),
        }]
    );
}
