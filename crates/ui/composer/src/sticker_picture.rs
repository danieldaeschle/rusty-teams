//! Writes the caption into an editable sticker, laid out like the sticker editor of Teams.

use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};

use image::RgbaImage;
use resvg::{tiny_skia, usvg};

use crate::stickers::{Area, Caption};

const FALLBACK_FONT: &[u8] = include_bytes!("../../../app/assets/fonts/GoogleSansFlex-Bold.ttf");
const FALLBACK_FAMILY: &str = "Google Sans Flex";
const CAPTION_FAMILY: &str = "Comic Sans MS";
const MEME_FAMILY: &str = "Impact";
/// Only the proportions of the text count: it is scaled to its area.
const FONT_SIZE: f32 = 20.;
const LINE_GAP: f32 = 2.;
const MEME_MARGIN: u32 = 20;
const MEME_AREA_HEIGHT: u32 = 50;
/// Teams takes the width of an average letter from these.
const AVERAGE_LETTERS: &str = "AaBbCcDdEeFfGgHhIiJjKkLlMmNnOoPpQqRrSsTtUuVv.,?!";

struct Line {
    text: String,
    center: f32,
    baseline: f32,
}

struct Style {
    family: &'static str,
    color: &'static str,
    outlined: bool,
}

/// The system's fonts take a moment to load: not for the main thread.
fn options() -> &'static usvg::Options<'static> {
    static OPTIONS: OnceLock<usvg::Options<'static>> = OnceLock::new();
    OPTIONS.get_or_init(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_font_data(FALLBACK_FONT.to_vec());
        fonts.load_system_fonts();
        usvg::Options {
            font_family: FALLBACK_FAMILY.to_owned(),
            fontdb: Arc::new(fonts),
            ..usvg::Options::default()
        }
    })
}

fn svg(width: u32, height: u32, size: f32, lines: &[Line], style: &Style) -> String {
    let mut texts = String::new();
    for line in lines {
        let _ = write!(
            texts,
            r#"<text x="{}" y="{}">{}</text>"#,
            line.center,
            line.baseline,
            teams_core::escape_html(&line.text)
        );
    }
    // Behind the letters: a font whose shapes overlap would show lines inside them.
    let outline = match style.outlined {
        true => format!(
            r#"<g fill="black" stroke="black" stroke-width="3" stroke-linejoin="round">{texts}</g>"#
        ),
        false => String::new(),
    };
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}"><g font-family="'{}', '{FALLBACK_FAMILY}'" font-size="{size}" text-anchor="middle">{outline}<g fill="{}">{texts}</g></g></svg>"#,
        style.family, style.color
    )
}

fn text_width(text: &str, style: &Style) -> f32 {
    let line = Line {
        text: text.to_owned(),
        center: 0.,
        baseline: 0.,
    };
    let plain = Style {
        outlined: false,
        ..*style
    };
    usvg::Tree::from_str(&svg(1, 1, FONT_SIZE, &[line], &plain), options())
        .map_or(0., |tree| tree.root().bounding_box().width())
}

/// Spaces where the text breaks, so that its lines fill an area `height_ratio` times as high as it
/// is wide. `letter_ratio` is the same for one letter.
fn line_breaks(text: &[char], height_ratio: f32, letter_ratio: f32) -> Vec<usize> {
    let count = (height_ratio * text.len() as f32 / letter_ratio).sqrt() as usize;
    let mut breaks = Vec::new();
    let Some(length) = text.len().checked_div(count) else {
        return breaks;
    };
    for line in 1..count {
        let ideal = length * line;
        let after = text[ideal..].iter().position(|letter| *letter == ' ');
        let before = text[..=ideal].iter().rposition(|letter| *letter == ' ');
        let nearest = match (before, after) {
            (Some(before), Some(after)) if ideal - before < after => before,
            (_, Some(after)) => ideal + after,
            (Some(before), None) if ideal - before < text.len() - ideal => before,
            _ => continue,
        };
        if nearest > breaks.last().copied().unwrap_or(0) {
            breaks.push(nearest);
        }
    }
    breaks
}

/// The lines in the middle of `area`, as large as they fit, and their font size.
fn layout(text: &str, area: Area, width_of: &dyn Fn(&str) -> f32) -> (Vec<Line>, f32) {
    let (width, height) = (
        (area.right - area.left) as f32,
        (area.bottom - area.top) as f32,
    );
    let letters: Vec<char> = text.chars().collect();
    let letter_width = width_of(AVERAGE_LETTERS) / AVERAGE_LETTERS.len() as f32;
    let breaks = line_breaks(&letters, height / width, FONT_SIZE / letter_width.max(1.));
    let mut start = 0;
    let texts: Vec<String> = breaks
        .into_iter()
        .chain([letters.len()])
        .map(|end| {
            let line = letters[start..end].iter().collect();
            start = end + 1;
            line
        })
        .collect();
    let widest = texts.iter().map(|line| width_of(line)).fold(1., f32::max);
    let full_height = texts.len() as f32 * FONT_SIZE;
    let scale = (width / widest).min(height / full_height);
    let size = FONT_SIZE * scale;
    let first = area.top as f32 + (height - full_height * scale) / 2. + size;
    let lines = texts
        .into_iter()
        .enumerate()
        .map(|(row, text)| Line {
            text,
            center: area.left as f32 + width / 2.,
            baseline: first + row as f32 * (size + LINE_GAP),
        })
        .collect();
    (lines, size)
}

/// The top and the bottom line of a meme.
fn meme_areas(width: u32, height: u32) -> [Area; 2] {
    let right = width.saturating_sub(MEME_MARGIN).max(MEME_MARGIN + 1);
    let area = |top: u32| Area {
        left: MEME_MARGIN,
        top,
        right,
        bottom: top + MEME_AREA_HEIGHT,
    };
    [
        area(MEME_MARGIN),
        area(height.saturating_sub(MEME_MARGIN + MEME_AREA_HEIGHT)),
    ]
}

fn write_into(picture: &mut RgbaImage, text: &str, area: Area, style: &Style) {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return;
    }
    let (lines, size) = layout(&text, area, &|line| text_width(line, style));
    let (width, height) = picture.dimensions();
    let drawn = usvg::Tree::from_str(&svg(width, height, size, &lines, style), options()).ok();
    let (Some(tree), Some(mut pixels)) = (drawn, tiny_skia::Pixmap::new(width, height)) else {
        return;
    };
    resvg::render(
        &tree,
        tiny_skia::Transform::identity(),
        &mut pixels.as_mut(),
    );
    let mut layer = RgbaImage::new(width, height);
    for (pixel, drawn) in layer.pixels_mut().zip(pixels.pixels()) {
        let color = drawn.demultiply();
        pixel.0 = [color.red(), color.green(), color.blue(), color.alpha()];
    }
    image::imageops::overlay(picture, &layer, 0, 0);
}

/// `template` with one text, or the two of a meme.
pub fn with_caption(template: &RgbaImage, caption: Caption, texts: &[String]) -> RgbaImage {
    let mut picture = template.clone();
    match caption {
        Caption::Region { area, color, .. } => {
            let style = Style {
                family: CAPTION_FAMILY,
                color,
                outlined: false,
            };
            if let Some(text) = texts.first() {
                write_into(&mut picture, text, area, &style);
            }
        }
        Caption::TopAndBottom => {
            let style = Style {
                family: MEME_FAMILY,
                color: "white",
                outlined: true,
            };
            let areas = meme_areas(template.width(), template.height());
            for (text, area) in texts.iter().zip(areas) {
                write_into(&mut picture, &text.to_uppercase(), area, &style);
            }
        }
    }
    picture
}

#[cfg(test)]
mod tests {
    use super::{layout, with_caption};
    use crate::stickers::{Area, Caption};
    use image::{Rgba, RgbaImage};

    const AREA: Area = Area {
        left: 20,
        top: 28,
        right: 136,
        bottom: 216,
    };

    fn lines(text: &str, area: Area) -> (Vec<String>, f32) {
        let ten_a_letter = |line: &str| line.chars().count() as f32 * 10.;
        let (lines, size) = layout(text, area, &ten_a_letter);
        for line in &lines {
            assert!(ten_a_letter(&line.text) * size / super::FONT_SIZE <= 117.);
            assert!(line.baseline >= area.top as f32);
        }
        (lines.into_iter().map(|line| line.text).collect(), size)
    }

    #[test]
    fn a_caption_breaks_at_spaces_to_fill_a_high_area() {
        let (found, _) = lines("THAT'S SO COOL", AREA);
        assert_eq!(found, ["THAT'S", "SO", "COOL"]);
        assert_eq!(lines("Hey", AREA).0, ["Hey"]);
        assert_eq!(lines("Unbreakable", AREA).0, ["Unbreakable"]);
    }

    #[test]
    fn a_longer_caption_is_smaller() {
        let words = "word ".repeat(30);
        let (found, small) = lines(words.trim(), AREA);
        assert!(found.len() > 4 && found.iter().all(|line| !line.is_empty()));
        assert!(small < lines("word word", AREA).1);
    }

    #[test]
    fn the_text_stays_in_its_area_of_the_picture() {
        let white = Rgba([255, 255, 255, 255]);
        let template = RgbaImage::from_pixel(334, 250, white);
        let caption = Caption::Region {
            area: AREA,
            color: "#000000",
            text: "",
        };
        let changed = |texts: &[&str]| {
            let texts: Vec<String> = texts.iter().map(|text| (*text).to_owned()).collect();
            let picture = with_caption(&template, caption, &texts);
            let inked: Vec<(u32, u32)> = picture
                .enumerate_pixels()
                .filter(|(_, _, pixel)| **pixel != white)
                .map(|(x, y, _)| (x, y))
                .collect();
            inked
        };
        assert!(changed(&["  "]).is_empty());
        let inked = changed(&["Tom & <Ada>"]);
        assert!(!inked.is_empty());
        assert!(
            inked
                .iter()
                .all(|(x, y)| (15..=141).contains(x) && *y >= 28)
        );
    }

    #[test]
    fn a_meme_has_a_line_at_the_top_and_one_at_the_bottom() {
        let template = RgbaImage::from_pixel(250, 249, Rgba([90, 90, 90, 255]));
        let rows = |texts: [&str; 2]| {
            let picture = with_caption(&template, Caption::TopAndBottom, &texts.map(str::to_owned));
            picture
                .enumerate_pixels()
                .filter(|(_, _, pixel)| pixel.0[0] != 90)
                .map(|(_, y, _)| y)
                .collect::<Vec<_>>()
        };
        // Inside a letter is no trace of its outline.
        let stem = with_caption(&template, Caption::TopAndBottom, &["H".into()]);
        let dark = |y: u32| (0..250).filter(|x| stem.get_pixel(*x, y).0[0] < 20).count();
        // Above the bar: the two edges of each of the two stems.
        let above_bar = (34..46).map(dark).filter(|dark| *dark > 0);
        assert!(above_bar.clone().count() > 5 && above_bar.max() <= Some(12));
        assert!(rows(["one", ""]).iter().all(|y| *y < 100));
        assert!(rows(["", "two"]).iter().all(|y| *y > 150));
    }
}
