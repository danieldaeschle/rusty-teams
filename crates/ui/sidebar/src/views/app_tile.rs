//! The pictures of the user's apps in the app bar.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::*;
use image::{Frame, RgbaImage};
use teams_core::BarApp;

use super::avatar::square_avatar;
use crate::data::Directory;

/// An outline in the colour of the text, kept for each picture, colour and whether it is filled.
#[derive(Default)]
struct Outlines(HashMap<(ImageId, u32, bool), Arc<RenderImage>>);

impl Global for Outlines {}

fn source(directory: &Directory, url: &str) -> Option<Resource> {
    if teams_core::is_account_image_url(url) {
        Some(Resource::Path(directory.image(url)?.path.clone().into()))
    } else {
        Some(Resource::Uri(url.to_owned().into()))
    }
}

/// The coloured icon, or the initials of the name until it is there.
pub(super) fn app_icon(directory: &Directory, app: &BarApp, size: f32) -> AnyElement {
    let radius = (size / 5.).round();
    let name = app.app.name.clone();
    let initials = move || square_avatar(&name, &name, size, radius).into_any_element();
    let icon = (app.app.icon_url.as_deref()).and_then(|url| source(directory, url));
    let Some(icon) = icon else {
        return initials();
    };
    div()
        .size(px(size))
        .flex_none()
        .rounded(px(radius))
        .overflow_hidden()
        .child(
            img(ImageSource::Resource(icon))
                .size_full()
                .object_fit(ObjectFit::Cover)
                .with_loading(initials.clone())
                .with_fallback(initials),
        )
        .into_any_element()
}

/// The outline as large as `size`, or the coloured icon of an app without one.
pub(super) fn app_outline(
    directory: &Directory,
    app: &BarApp,
    size: f32,
    color: Hsla,
    filled: bool,
) -> AnyElement {
    let outline = (app.outline_url.as_deref()).and_then(|url| source(directory, url));
    let Some(outline) = outline else {
        return app_icon(directory, app, size);
    };
    let tinted = move |window: &mut Window, cx: &mut App| {
        let picture = match window.use_asset::<ImgResourceLoader>(&outline, cx)? {
            Ok(picture) => picture,
            Err(error) => return Some(Err(error)),
        };
        let key = (picture.id, u32::from(Rgba::from(color)), filled);
        if let Some(known) = cx.default_global::<Outlines>().0.get(&key) {
            return Some(Ok(known.clone()));
        }
        let drawn = in_color(&picture, color, filled).map_or(picture, Arc::new);
        let outlines = &mut cx.default_global::<Outlines>().0;
        outlines.insert(key, drawn.clone());
        Some(Ok(drawn))
    };
    let (name, radius) = (app.app.name.clone(), (size / 5.).round());
    let initials = move || square_avatar(&name, &name, size, radius).into_any_element();
    img(ImageSource::Custom(Arc::new(tinted)))
        .size(px(size))
        .flex_none()
        .object_fit(ObjectFit::Contain)
        .with_loading(initials.clone())
        .with_fallback(initials)
        .into_any_element()
}

/// Outlines come in white on nothing, each with another margin, which is cut off. `None` for a
/// picture without transparent parts, which would become a plain square.
fn in_color(picture: &RenderImage, color: Hsla, filled: bool) -> Option<RenderImage> {
    let size = picture.size(0);
    let (width, height) = (i32::from(size.width), i32::from(size.height));
    let shape = Shape::new(picture.as_bytes(0)?, width, height)?;
    let shape = if filled {
        shape.filled()
    } else {
        shape.with_lines_of(LINE_WIDTH)
    };
    let (left, top, width, height) = shape.bounds()?;
    let color = Rgba::from(color);
    let part = |part: f32| (part * 255.).round() as u8;
    let pixels = RgbaImage::from_fn(width as u32, height as u32, |x, y| {
        let alpha = shape.at(left + x as i32, top + y as i32);
        // Blue comes first.
        image::Rgba([
            part(color.b),
            part(color.g),
            part(color.r),
            part(alpha * color.a),
        ])
    });
    Some(RenderImage::new(vec![Frame::new(pixels)]))
}

/// How much of each pixel the lines of a picture cover.
struct Shape {
    cover: Vec<f32>,
    width: i32,
    height: i32,
}

/// Outlines are 32 pixels wide. Filling a much larger one would hold up the window.
const LARGEST_SHAPE: i32 = 64;

/// How wide a line of our symbols is, as a part of the symbol. App outlines are finer.
const LINE_WIDTH: f32 = 0.1;
/// Lines can have gaps, as those of Copilot. Up to twice as many pixels are closed to fill them.
const WIDEST_GAP: i32 = 2;

const NEIGHBOURS: [(i32, i32); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];

impl Shape {
    fn new(pixels: &[u8], width: i32, height: i32) -> Option<Self> {
        let alpha: Vec<f32> = pixels.chunks_exact(4).map(|p| f32::from(p[3])).collect();
        let strongest = alpha.iter().copied().fold(0., f32::max);
        if strongest == 0. || alpha.iter().all(|alpha| *alpha > 0.) {
            return None;
        }
        let shape = Shape {
            cover: alpha.iter().map(|alpha| alpha / strongest).collect(),
            width,
            height,
        };
        Some(shape.at_most(LARGEST_SHAPE))
    }

    /// Each pixel becomes the average of the square it stands for.
    fn at_most(self, side: i32) -> Self {
        let step = (self.width.max(self.height) + side - 1) / side;
        if step <= 1 {
            return self;
        }
        let (width, height) = (
            (self.width + step - 1) / step,
            (self.height + step - 1) / step,
        );
        let cover = (0..width * height)
            .map(|index| {
                let (left, top) = (index % width * step, index / width * step);
                let sum: f32 = (0..step * step)
                    .map(|part| self.at(left + part % step, top + part / step))
                    .sum();
                sum / (step * step) as f32
            })
            .collect();
        Shape {
            cover,
            width,
            height,
        }
    }

    fn at(&self, x: i32, y: i32) -> f32 {
        let inside = (0..self.width).contains(&x) && (0..self.height).contains(&y);
        if inside {
            self.cover[(y * self.width + x) as usize]
        } else {
            0.
        }
    }

    fn is_line(&self, x: i32, y: i32) -> bool {
        self.at(x, y) >= 0.5
    }

    fn points(&self) -> impl Iterator<Item = (i32, i32)> + use<> {
        let (width, height) = (self.width, self.height);
        (0..height).flat_map(move |y| (0..width).map(move |x| (x, y)))
    }

    fn bounds(&self) -> Option<(i32, i32, i32, i32)> {
        let drawn = || self.points().filter(|(x, y)| self.at(*x, *y) > 0.25);
        let (left, right) = (drawn().map(|p| p.0).min()?, drawn().map(|p| p.0).max()?);
        let (top, bottom) = (drawn().map(|p| p.1).min()?, drawn().map(|p| p.1).max()?);
        Some((left, top, right - left + 1, bottom - top + 1))
    }

    /// What can be reached from the edge without coming as close as `gap` to a line, and what is
    /// as close to that.
    fn outside(&self, gap: i32) -> HashSet<(i32, i32)> {
        let around = disc(gap as f32);
        let near = |(x, y): (i32, i32)| around.iter().map(move |(dx, dy, _)| (x + dx, y + dy));
        let walls: HashSet<_> = (self.points())
            .filter(|(x, y)| self.is_line(*x, *y))
            .flat_map(near)
            .collect();
        let margin = gap + 1;
        let (columns, rows) = (-margin..self.width + margin, -margin..self.height + margin);
        let mut seen = HashSet::from([(-margin, -margin)]);
        let mut open = vec![(-margin, -margin)];
        while let Some((x, y)) = open.pop() {
            for (dx, dy) in NEIGHBOURS {
                let next = (x + dx, y + dy);
                let inside = columns.contains(&next.0) && rows.contains(&next.1);
                if inside && !walls.contains(&next) && seen.insert(next) {
                    open.push(next);
                }
            }
        }
        (seen.into_iter().flat_map(near))
            .filter(|(x, y)| !self.is_line(*x, *y))
            .collect()
    }

    fn encloses_an_area(&self, outside: &HashSet<(i32, i32)>) -> bool {
        let enclosed = self
            .points()
            .filter(|point| !outside.contains(point) && !self.is_line(point.0, point.1))
            .count();
        let (_, _, width, height) = self.bounds().unwrap_or_default();
        enclosed as i32 * 10 >= width * height
    }

    fn line_width(&self) -> f32 {
        let lines = || self.points().filter(|(x, y)| self.is_line(*x, *y));
        let sides = lines()
            .flat_map(|(x, y)| NEIGHBOURS.map(|(dx, dy)| (x + dx, y + dy)))
            .filter(|(x, y)| !self.is_line(*x, *y))
            .count();
        2. * lines().count() as f32 / sides.max(1) as f32
    }

    /// How much a line has to grow to each side to be as wide as this part of the outline.
    fn missing_width(&self, part: f32) -> f32 {
        let (_, _, width, height) = self.bounds().unwrap_or_default();
        ((part * width.max(height) as f32 - self.line_width()) / 2.).max(0.)
    }

    /// The same outline with lines as wide as this part of it, if they are finer.
    fn with_lines_of(&self, part: f32) -> Shape {
        let wider = self.missing_width(part);
        let room = wider.ceil() as i32;
        let around = disc(wider + 1.);
        let (width, height) = (self.width + 2 * room, self.height + 2 * room);
        let cover = (0..width * height)
            .map(|index| {
                let (x, y) = (index % width - room, index / width - room);
                (around.iter())
                    .map(|(dx, dy, distance)| {
                        self.at(x + dx, y + dy) * (wider + 1. - distance).min(1.)
                    })
                    .fold(0., f32::max)
            })
            .collect();
        Shape {
            cover,
            width,
            height,
        }
    }

    /// The same shape as an area, as the symbols of the other entries have a filled variant:
    /// what the lines enclose is filled, and the lines inside it are left out, as wide as the lines
    /// of the outline that is not filled.
    fn filled(&self) -> Shape {
        let (gap, outside) = (0..=WIDEST_GAP)
            .map(|gap| (gap, self.outside(gap)))
            .find(|(_, outside)| self.encloses_an_area(outside))
            .unwrap_or_else(|| (0, self.outside(0)));
        let gaps = self.with_lines_of(LINE_WIDTH);
        let room = (gaps.width - self.width) / 2;
        // One more pixel, because the edge of a line is half covered.
        let border = self.line_width() + self.missing_width(LINE_WIDTH) + 1.;
        let around = disc(border);
        let cover = self
            .points()
            .map(|(x, y)| {
                let cover = self.at(x, y);
                if outside.contains(&(x, y)) {
                    return cover;
                }
                let distance = (around.iter())
                    .filter(|(dx, dy, _)| outside.contains(&(x + dx, y + dy)))
                    .map(|(_, _, distance)| *distance)
                    .fold(f32::MAX, f32::min);
                if gap == 0 && distance <= 1. {
                    cover
                } else if distance <= border {
                    1.
                } else {
                    1. - gaps.at(x + room, y + room)
                }
            })
            .collect();
        Shape { cover, ..*self }
    }
}

/// The pixels around one up to this distance, with their distance.
fn disc(radius: f32) -> Vec<(i32, i32, f32)> {
    let reach = radius.ceil() as i32;
    (-reach..=reach)
        .flat_map(|dy| (-reach..=reach).map(move |dx| (dx, dy)))
        .map(|(dx, dy)| (dx, dy, ((dx * dx + dy * dy) as f32).sqrt()))
        .filter(|(_, _, distance)| *distance <= radius)
        .collect()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{RenderImage, hsla};
    use image::{Frame, RgbaImage};

    use super::{Shape, in_color};

    fn picture(pixels: &[u8]) -> RenderImage {
        let pixels = RgbaImage::from_raw(2, 1, pixels.to_vec()).unwrap();
        RenderImage::new(vec![Frame::new(pixels)])
    }

    fn shape(rows: &[&str]) -> Shape {
        let pixels: Vec<u8> = (rows.iter().flat_map(|row| row.chars()))
            .flat_map(|pixel| [255, 255, 255, if pixel == '#' { 255 } else { 0 }])
            .collect();
        Shape::new(&pixels, rows[0].len() as i32, rows.len() as i32).unwrap()
    }

    fn rows(shape: &Shape) -> Vec<String> {
        let sign = |x, y| if shape.is_line(x, y) { '#' } else { '.' };
        (0..shape.height)
            .map(|y| (0..shape.width).map(|x| sign(x, y)).collect())
            .collect()
    }

    #[test]
    fn an_outline_takes_the_colour_and_loses_its_margin() {
        let white = picture(&[255, 255, 255, 255, 255, 255, 255, 0]);
        let red = in_color(&white, hsla(0., 1., 0.5, 1.), false).unwrap();
        assert_eq!(red.as_bytes(0).unwrap(), [0, 0, 255, 255]);
    }

    #[test]
    fn a_picture_that_fills_its_square_stays_as_it_is() {
        let solid = picture(&[1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(in_color(&solid, hsla(0., 1., 0.5, 1.), false).is_none());
    }

    #[test]
    fn a_filled_outline_keeps_its_shape_and_shows_the_lines_inside_as_gaps() {
        let outline = shape(&[
            ".............",
            ".###########.",
            ".#....#....#.",
            ".#....#....#.",
            ".#....#....#.",
            ".#....#....#.",
            ".#....#....#.",
            ".###########.",
            ".............",
        ]);
        assert_eq!(
            rows(&outline.filled()),
            [
                ".............",
                ".###########.",
                ".###########.",
                ".#####.#####.",
                ".#####.#####.",
                ".#####.#####.",
                ".###########.",
                ".###########.",
                ".............",
            ]
        );
    }

    #[test]
    fn a_large_outline_is_made_smaller_first() {
        let row = ["#".repeat(150), ".".repeat(50)].concat();
        let large = shape(&[row.as_str(); 100]);
        assert_eq!((large.width, large.height), (50, 25));
        let small = rows(&large);
        assert!(small[0].starts_with(&"#".repeat(37)));
        assert!(small[0].ends_with(&".".repeat(12)));
    }

    #[test]
    fn an_outline_with_gaps_is_filled_too() {
        let gaps = shape(&[
            "..............",
            ".#####..#####.",
            ".#..........#.",
            ".#..........#.",
            ".#............",
            ".#............",
            ".#..........#.",
            ".#..........#.",
            ".############.",
            "..............",
        ]);
        let filled = rows(&gaps.filled());
        assert!(filled[3..8].iter().all(|row| row.contains("##########")));
        assert_eq!(filled[0], "..............");
    }

    #[test]
    fn fine_lines_get_as_wide_as_those_of_the_symbols() {
        let edge = ["#".repeat(30)];
        let side = [["#", &".".repeat(28), "#"].concat()];
        let lines: Vec<&str> = (0..30)
            .map(|row| match row {
                0 | 29 => edge[0].as_str(),
                _ => side[0].as_str(),
            })
            .collect();
        let fine = shape(&lines);
        let wider = fine.with_lines_of(0.1);
        assert!(fine.line_width() < 1.1);
        assert!((2.5..=3.5).contains(&wider.line_width()));
        let same = wider.with_lines_of(0.05);
        assert_eq!(rows(&same), rows(&wider));
    }

    #[test]
    fn the_gaps_of_a_filled_outline_are_as_wide_as_the_lines_of_the_symbols() {
        let edge = "#".repeat(30);
        let side = ["#", &".".repeat(13), "#", &".".repeat(14), "#"].concat();
        let lines: Vec<&str> = (0..30)
            .map(|row| if matches!(row, 0 | 29) { &edge } else { &side }.as_str())
            .collect();
        let filled = rows(&shape(&lines).filled());
        assert_eq!(
            filled[15],
            [&"#".repeat(13), "...", &"#".repeat(14)].concat()
        );
        assert_eq!(filled[0], edge);
    }

    #[test]
    fn an_open_outline_has_nothing_to_fill() {
        let open = shape(&[
            "............",
            ".##########.",
            ".#..........",
            ".#..........",
            ".#..........",
            ".#..........",
            ".#..........",
            ".#..........",
            ".#..........",
            ".##########.",
            "............",
        ]);
        assert_eq!(rows(&open.filled()), rows(&open));
    }
}
