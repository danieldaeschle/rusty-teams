//! Marks placed by the real Linux shaper. Noto Sans Arabic, the fallback for Arabic text, draws
//! the dots of most letters as their own glyphs: without an advance, moved into place by an offset.

use std::borrow::Cow;
use std::sync::Arc;

use gpui_kit::{
    FontRun, LineLayout, Pixels, PlatformTextSystem as _, ShapedGlyph, TextRun, TextSystem,
    WindowTextSystem, WrappedLine, font, point, px,
};
use gpui_wgpu::CosmicTextSystem;

const FAMILY: &str = "Google Sans Flex";
const FONT_SIZE: f32 = 100.;
const ACUTE: &str = "\u{301}";

fn shaper() -> CosmicTextSystem {
    let shaper = CosmicTextSystem::new_without_system_fonts(FAMILY);
    shaper
        .add_fonts(vec![
            Cow::Borrowed(include_bytes!(
                "../../../app/assets/fonts/GoogleSansFlex-Regular.ttf"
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
