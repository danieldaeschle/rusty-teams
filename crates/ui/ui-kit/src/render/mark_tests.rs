//! Marks placed by the real Linux shaper. Noto Sans Arabic, the fallback for Arabic text, draws
//! the dots of most letters as their own glyphs: without an advance, moved into place by an offset.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::{
    App, AppContext as _, Bounds, Context, FontRun, HeadlessAppContext, HighlightStyle, Hsla,
    IntoElement, LineLayout, ParentElement as _, Pixels, PlatformTextSystem as _, Render,
    ShapedGlyph, Styled as _, StyledText, TextAlign, TextRun, TextSystem, Window, WindowTextSystem,
    WrappedLine, canvas, div, font, hsla, point, px, size,
};
use gpui_wgpu::CosmicTextSystem;
use unicode_segmentation::UnicodeSegmentation as _;

const FAMILY: &str = "Google Sans Flex";
const FONT_SIZE: f32 = 100.;
const ACUTE: &str = "\u{301}";

fn shaper() -> CosmicTextSystem {
    let shaper = CosmicTextSystem::new_without_system_fonts(FAMILY);
    shaper
        .add_fonts(vec![
            Cow::Borrowed(include_bytes!(
                "../../../../app/assets/fonts/GoogleSansFlex-Regular.ttf"
            )),
            Cow::Borrowed(include_bytes!(
                "../../tests/fixtures/NotoSansArabic-Subset.ttf"
            )),
        ])
        .expect("load the fonts");
    shaper
}

fn shape(text: &str) -> LineLayout {
    let shaper = shaper();
    let runs = [FontRun {
        len: text.len(),
        font_id: shaper.font_id(&font(FAMILY)).expect("the bundled font"),
    }];
    shaper.layout_line(text, px(FONT_SIZE), &runs)
}

fn glyphs_at(layout: &LineLayout, index: usize) -> Vec<&ShapedGlyph> {
    layout
        .runs
        .iter()
        .flat_map(|run| &run.glyphs)
        .filter(|glyph| glyph.index == index)
        .collect()
}

#[test]
fn a_mark_sits_on_its_letter() {
    let letter_width = f32::from(shape("b").width);
    let layout = shape(&format!("b{ACUTE}"));
    let [letter, mark] = glyphs_at(&layout, 0)[..] else {
        panic!("a letter and its mark: {layout:?}");
    };

    let mark_x = f32::from(mark.position.x);
    assert_eq!(letter.position.x, px(0.));
    assert!(mark_x > 0. && mark_x < letter_width, "{mark_x}");
    assert_eq!(letter.position.y, px(0.));
    assert!(mark.position.y < px(0.), "raised above the tall letter");
    assert_eq!(f32::from(layout.width), letter_width);
}

#[test]
fn a_number_at_the_start_of_a_right_to_left_line_is_drawn() {
    for text in ["1. نن", "12 نن", "1) نن 2", "۱. نن", "١. نن"] {
        let layout = shape(text);
        for (index, letter) in text.char_indices() {
            assert!(
                !glyphs_at(&layout, index).is_empty(),
                "{letter:?} at {index} in {text:?}"
            );
        }
        let letters = f32::from(shape(text.trim_start_matches(|c: char| c != 'ن')).width);
        let number = &glyphs_at(&layout, 0)[0];
        assert!(
            f32::from(number.position.x) > letters,
            "right of the letters"
        );
    }
}

fn wrapped(text: &str, wrap_width: Option<Pixels>) -> WrappedLine {
    let system = WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(shaper()))));
    let runs = [TextRun {
        len: text.len(),
        font: font(FAMILY),
        ..Default::default()
    }];
    system
        .shape_text(
            text.to_owned().into(),
            px(FONT_SIZE),
            &runs,
            wrap_width,
            None,
        )
        .expect("shape the text")
        .remove(0)
}

#[test]
fn a_persian_row_starts_at_its_last_letter_with_the_dot_above_it() {
    let text = "این";
    let line = wrapped(text, None);
    let letter_at = |part: char| {
        glyphs_at(
            &line.unwrapped_layout,
            text.find(part).expect("in the text"),
        )
    };

    let [noon, dot] = letter_at('ن')[..] else {
        panic!("a letter and its dot: {line:?}");
    };
    assert_eq!(noon.position, point(px(0.), px(0.)));
    let noon_width = glyphs_at(&line.unwrapped_layout, text.find('ی').expect("in the text"))[0]
        .position
        .x;
    assert!(dot.position.x > noon_width / 5. && dot.position.x < noon_width / 2.);
    assert!(
        dot.position.y > px(0.),
        "lowered into the bowl of the letter"
    );

    let alef = letter_at('ا')[0];
    let alef_end = alef.position.x + shape("ا").width;
    assert!((alef_end - line.width()).abs() < px(0.01));
}

#[test]
fn the_caret_stands_beside_a_persian_letter_and_not_on_its_dot() {
    let text = "این";
    let layout = shape(text);
    let before_noon = text.find('ن').expect("in the text");
    let before_yeh = text.find('ی').expect("in the text");

    assert!(layout.x_for_index(before_noon).abs() < px(0.01));
    let yeh = glyphs_at(&layout, before_yeh);
    let letter = yeh.last().expect("the letter after its dots");
    assert_eq!(letter.position.y, px(0.));
    assert_eq!(layout.x_for_index(before_yeh), letter.position.x);
}

#[test]
fn the_caret_of_a_text_box_stands_between_persian_letters_and_not_on_their_dots() {
    let system = WindowTextSystem::new(Arc::new(TextSystem::new(Arc::new(shaper()))));
    for text in ["این", "نش", "ناً"] {
        let runs = [TextRun {
            len: text.len(),
            font: font(FAMILY),
            ..Default::default()
        }];
        let line = system.shape_line(text.into(), px(FONT_SIZE), &runs, None);
        let carets = line.reordered().expect("right-to-left text");
        assert!(
            (carets.caret_x(0) - line.width()).abs() < px(0.01),
            "{text}"
        );
        for (index, letter) in text.grapheme_indices(true) {
            let end = index + letter.len();
            let left = line.x_for_index(index);
            let caret = carets.caret_x(end);
            assert!(
                (caret - left).abs() < px(0.01),
                "{text}: {caret:?}, {left:?}"
            );
        }
    }
}

#[test]
fn a_lone_letter_stays_at_the_start_of_its_row_whatever_the_side_of_its_mark() {
    for text in ["l\u{335}", "ن"] {
        let layout = shape(text);
        assert_eq!(glyphs_at(&layout, 0).len(), 2, "a letter and its mark");
        assert_eq!(layout.x_for_index(0), px(0.), "{text}");

        let line = wrapped(text, None);
        let letter = glyphs_at(&line.unwrapped_layout, 0)[0];
        assert_eq!(letter.position, point(px(0.), px(0.)), "{text}");
    }
}

/// The left and right edge of the background painted behind `marked` in `text`.
fn painted_background(text: &'static str, marked: &str) -> (f32, f32) {
    let color = hsla(0.1, 1., 0.5, 1.);
    let start = text.find(marked).expect("in the text");
    let style = HighlightStyle {
        background_color: Some(color),
        ..Default::default()
    };
    let mut cx = HeadlessAppContext::new(Arc::new(shaper()));
    let window = cx
        .open_window(size(px(600.), px(400.)), |_, cx: &mut App| {
            cx.new(|_| Highlighted {
                text,
                highlight: (start..start + marked.len(), style),
            })
        })
        .expect("open a headless window");
    cx.update_window(window.into(), |_, window, _| {
        let scale = window.scale_factor();
        let quads = window.painted_quads();
        let quad = quads
            .iter()
            .find(|quad| quad.background == color.into())
            .expect("a painted background");
        let left = quad.bounds.origin.x.as_f32() / scale;
        (left, left + quad.bounds.size.width.as_f32() / scale)
    })
    .expect("the window is open")
}

struct Highlighted {
    text: &'static str,
    highlight: (Range<usize>, HighlightStyle),
}

impl Render for Highlighted {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .font_family(FAMILY)
            .text_size(px(FONT_SIZE))
            .child(StyledText::new(self.text).with_highlights([self.highlight.clone()]))
    }
}

#[test]
fn a_mark_left_of_its_letter_does_not_move_the_painted_row() {
    for (text, letter) in [
        ("l\u{335}a", "l\u{335}"),
        ("l\u{335}", "l\u{335}"),
        ("ناً", "اً"),
    ] {
        let (left, right) = painted_background(text, letter);
        assert_eq!(left, 0., "{text}");
        assert!(right > 20., "{text}: {right}");
    }
}

#[test]
fn a_row_never_breaks_between_a_letter_and_its_mark() {
    let letter_width = shape("x").width;
    for tenths in 10..40 {
        let wrap_width = letter_width * (tenths as f32 / 10.);
        let line = wrapped(&format!("x{ACUTE}").repeat(6), Some(wrap_width));
        assert!(!line.wrap_boundaries().is_empty());
        for boundary in line.wrap_boundaries() {
            let glyphs = &line.runs()[boundary.run_ix].glyphs;
            let starts_cluster = boundary
                .glyph_ix
                .checked_sub(1)
                .is_none_or(|previous| glyphs[previous].index != glyphs[boundary.glyph_ix].index);
            assert!(starts_cluster, "split at {boundary:?} for {wrap_width:?}");
        }
    }
}

#[test]
fn the_rows_of_a_long_persian_word_stay_inside_the_width() {
    let letter_width = shape("ش").width;
    // The last letter of the word is a little wider than a single one.
    for tenths in 11..40 {
        let wrap_width = letter_width * (tenths as f32 / 10.);
        let line = wrapped(&"ش".repeat(12), Some(wrap_width));
        let starts = line.wrap_boundaries().iter().map(|boundary| {
            line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix]
                .position
                .x
        });
        let mut row_start = px(0.);
        for row_end in starts.chain([line.unwrapped_layout.width]) {
            let row_width = row_end - row_start;
            assert!(
                row_width <= wrap_width + px(0.01),
                "a row of {row_width:?} in {wrap_width:?}"
            );
            row_start = row_end;
        }
    }
}

/// The left edge of the background painted behind a line as the composer paints it: straight
/// from the shaper, without the row handling of a message.
fn background_start_in_the_composer(text: &'static str) -> f32 {
    let color = hsla(0.1, 1., 0.5, 1.);
    let mut cx = HeadlessAppContext::new(Arc::new(shaper()));
    let window = cx
        .open_window(size(px(600.), px(400.)), |_, cx: &mut App| {
            cx.new(|_| ShapedRow { text, color })
        })
        .expect("open a headless window");
    cx.update_window(window.into(), |_, window, _| {
        let quads = window.painted_quads();
        let quad = quads
            .iter()
            .find(|quad| quad.background == color.into())
            .expect("a painted background");
        quad.bounds.origin.x.as_f32() / window.scale_factor()
    })
    .expect("the window is open")
}

struct ShapedRow {
    text: &'static str,
    color: Hsla,
}

impl Render for ShapedRow {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let runs = [TextRun {
            len: self.text.len(),
            font: font(FAMILY),
            background_color: Some(self.color),
            ..Default::default()
        }];
        let text = self.text;
        let paint = move |bounds: Bounds<Pixels>, _, window: &mut Window, cx: &mut App| {
            window
                .text_system()
                .shape_line(text.into(), px(FONT_SIZE), &runs, None)
                .paint_background(bounds.origin, px(120.), TextAlign::Left, None, window, cx)
                .expect("paint the background");
        };
        div()
            .size_full()
            .child(canvas(|_, _, _| (), paint).size_full())
    }
}

#[test]
fn a_mark_at_the_end_of_a_persian_row_does_not_move_the_row_in_the_composer() {
    assert_eq!(
        background_start_in_the_composer("ناً"),
        background_start_in_the_composer("نا"),
    );
}
