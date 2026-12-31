//! A whiteboard or a sheet of paper in front of the camera, shared as content: found in the
//! picture, pulled straight and made easy to read.

use std::time::{Duration, Instant};

pub use libwebrtc::video_frame::I420Buffer;
use libwebrtc::video_frame::VideoBuffer as _;

use crate::blur::BlurSettings;
use crate::camera::CameraSelection;
use crate::capture::Capture;
use crate::devices::DeviceChoice;
use crate::error::Result;
use crate::running_camera::RunningCamera;
use crate::screen::{SHARE_SEND_MAX_FS, fit_share_size};
use crate::video_quality::VideoQuality;

/// Reading needs a sharp picture and not a smooth one.
const FRAME_EVERY: Duration = Duration::from_millis(100);
const LOOK_EVERY: Duration = Duration::from_millis(400);
const SMALL_WIDTH: usize = 160;
/// Of the shorter side of the picture. Less is noise and not a moved sheet.
const MOVED: f32 = 0.025;
/// The sheet has to stay in its new place for this many looks.
const LOOKS_TO_MOVE: u32 = 2;
const LOOKS_TO_LOSE: u32 = 8;
const MIN_AREA: f32 = 0.12;
const MAX_AREA: f32 = 0.97;
const MIN_FOUR_SIDED: f32 = 0.9;
const MIN_FILLED: f32 = 0.6;
const BLACK: f32 = 16.;
const WHITE: f32 = 235.;
const NO_COLOR: f32 = 128.;
const LIGHT_TILE: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContentLook {
    #[default]
    Whiteboard,
    Document,
    /// The picture of the camera as it is.
    Video,
}

/// What the user shares from a camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentCamera {
    pub device: DeviceChoice,
    pub look: ContentLook,
    /// Clockwise, for a camera that stands on its side or its head.
    pub quarter_turns: u8,
}

type Corner = (f32, f32);
/// Top left, top right, bottom right, bottom left. From 0 to 1 of the picture.
type Sheet = [Corner; 4];

/// Opens the camera and hands out finished pictures until it is dropped, each with whether the
/// edges of the whiteboard or document are known.
pub fn open_content_camera(
    content: &ContentCamera,
    mut deliver: impl FnMut(I420Buffer, bool) + Send + 'static,
    failed: impl FnOnce(String) + Send + 'static,
) -> Result<RunningCamera> {
    let mut picture = ContentPicture::new(content.look, content.quarter_turns);
    let mut next = Instant::now();
    RunningCamera::open(
        CameraSelection::from(&content.device),
        VideoQuality::P1080,
        std::sync::Arc::new(BlurSettings::default()),
        move |frame| {
            let now = Instant::now();
            if content_waits(picture.look, now, &mut next) {
                return;
            }
            let finished = picture.finish(frame, now);
            deliver(finished, picture.follow.sheet.is_some());
        },
        failed,
        |_| {},
    )
}

pub(crate) fn capture_content(
    content: &ContentCamera,
    mut deliver: impl FnMut(I420Buffer) + Send + 'static,
    ended: impl FnOnce(Option<String>) + Send + 'static,
) -> Result<Capture> {
    open_content_camera(
        content,
        move |picture, _| deliver(picture),
        move |reason| ended(Some(reason)),
    )
    .map(RunningCamera::into_capture)
}

fn content_waits(look: ContentLook, now: Instant, next: &mut Instant) -> bool {
    if look == ContentLook::Video {
        return false;
    }
    if now < *next {
        return true;
    }
    *next = now + FRAME_EVERY;
    false
}

pub struct ContentPicture {
    look: ContentLook,
    quarter_turns: u8,
    follow: SheetFollow,
    looked: Option<Instant>,
}

impl ContentPicture {
    pub fn new(look: ContentLook, quarter_turns: u8) -> Self {
        ContentPicture {
            look,
            quarter_turns: quarter_turns % 4,
            follow: SheetFollow::default(),
            looked: None,
        }
    }

    pub fn finish(&mut self, frame: I420Buffer, now: Instant) -> I420Buffer {
        let turned = Planes::of(&frame).turned(self.quarter_turns);
        if self.look == ContentLook::Video {
            return if self.quarter_turns == 0 {
                frame
            } else {
                turned.into_buffer()
            };
        }
        if (self.looked).is_none_or(|looked| now.duration_since(looked) >= LOOK_EVERY) {
            self.looked = Some(now);
            self.follow.saw(find_sheet(&turned));
        }
        let mut straight = match self.follow.sheet {
            Some(sheet) => turned.straightened(&sheet),
            None => turned,
        };
        straight.make_readable(self.look);
        straight.into_buffer()
    }
}

/// Holds the sheet still while the user writes on it or a hand is in the way.
#[derive(Default)]
struct SheetFollow {
    sheet: Option<Sheet>,
    moving: Option<(Sheet, u32)>,
    missed: u32,
}

impl SheetFollow {
    fn saw(&mut self, found: Option<Sheet>) {
        let Some(found) = found else {
            self.missed += 1;
            self.moving = None;
            if self.missed >= LOOKS_TO_LOSE {
                self.sheet = None;
            }
            return;
        };
        self.missed = 0;
        if self.sheet.is_some_and(|sheet| near(&sheet, &found)) {
            self.moving = None;
            return;
        }
        let looks = match &self.moving {
            Some((place, looks)) if near(place, &found) => looks + 1,
            _ => 1,
        };
        if self.sheet.is_none() || looks >= LOOKS_TO_MOVE {
            self.sheet = Some(found);
            self.moving = None;
        } else {
            self.moving = Some((found, looks));
        }
    }
}

fn near(one: &Sheet, other: &Sheet) -> bool {
    one.iter()
        .zip(other)
        .all(|(a, b)| (a.0 - b.0).abs() < MOVED && (a.1 - b.1).abs() < MOVED)
}

/// A picture without gaps between its rows, with even sides.
struct Planes {
    width: usize,
    height: usize,
    light: Vec<u8>,
    blue: Vec<u8>,
    red: Vec<u8>,
}

impl Planes {
    fn of(frame: &I420Buffer) -> Self {
        let (width, height) = (
            frame.width() as usize & !1usize,
            frame.height() as usize & !1usize,
        );
        let (light, blue, red) = frame.data();
        let (light_stride, blue_stride, red_stride) = frame.strides();
        Planes {
            width,
            height,
            light: packed(light, light_stride as usize, width, height),
            blue: packed(blue, blue_stride as usize, width / 2, height / 2),
            red: packed(red, red_stride as usize, width / 2, height / 2),
        }
    }

    fn turned(self, quarter_turns: u8) -> Self {
        if quarter_turns == 0 {
            return self;
        }
        let (width, height) = (self.width, self.height);
        let plane = |bytes: &[u8], width, height| turned_plane(bytes, width, height, quarter_turns);
        Planes {
            light: plane(&self.light, width, height),
            blue: plane(&self.blue, width / 2, height / 2),
            red: plane(&self.red, width / 2, height / 2),
            width: if quarter_turns == 2 { width } else { height },
            height: if quarter_turns == 2 { height } else { width },
        }
    }

    fn into_buffer(self) -> I420Buffer {
        let mut buffer = I420Buffer::new(self.width as u32, self.height as u32);
        let (light_stride, blue_stride, red_stride) = buffer.strides();
        let (light, blue, red) = buffer.data_mut();
        unpack(&self.light, self.width, light, light_stride as usize);
        unpack(&self.blue, self.width / 2, blue, blue_stride as usize);
        unpack(&self.red, self.width / 2, red, red_stride as usize);
        buffer
    }

    fn straightened(&self, sheet: &Sheet) -> Self {
        let (across, down) = (self.width as f32, self.height as f32);
        let corners = sheet.map(|(x, y)| (x * across, y * down));
        let side = |from: usize, to: usize| {
            let (a, b) = (corners[from], corners[to]);
            (a.0 - b.0).hypot(a.1 - b.1)
        };
        let (width, height) = fit_share_size(
            side(0, 1).max(side(3, 2)).max(2.) as u32,
            side(0, 3).max(side(1, 2)).max(2.) as u32,
            SHARE_SEND_MAX_FS,
        );
        let (width, height) = (width as usize, height as usize);
        let place = Perspective::onto(&corners);
        let half = corners.map(|(x, y)| (x / 2., y / 2.));
        let half_place = Perspective::onto(&half);
        let (half_width, half_height) = (self.width / 2, self.height / 2);
        Planes {
            width,
            height,
            light: place.sample(&self.light, self.width, self.height, width, height),
            blue: half_place.sample(&self.blue, half_width, half_height, width / 2, height / 2),
            red: half_place.sample(&self.red, half_width, half_height, width / 2, height / 2),
        }
    }

    /// Paper gets white wherever a shadow or a lamp makes it grey or yellow.
    fn make_readable(&mut self, look: ContentLook) {
        // A document can have photos in it, a whiteboard only has strokes.
        let (darkest, brightest, color) = match look {
            ContentLook::Whiteboard => (0.35, 0.9, 1.5),
            _ => (0.12, 0.94, 1.1),
        };
        let paper = PaperLight::of(self);
        let (blue_cast, red_cast) = self.paper_color(&paper);
        let mut row_light = vec![0f32; self.width];
        let mut row_white = vec![0f32; self.width / 2];
        for row in 0..self.height {
            paper.row(row, &mut row_light);
            let start = row * self.width;
            let bytes = &mut self.light[start..start + self.width];
            for (column, (byte, paper)) in bytes.iter_mut().zip(&row_light).enumerate() {
                let share = (f32::from(*byte) - BLACK) / (paper - BLACK).max(1.);
                let share = ((share - darkest) / (brightest - darkest)).clamp(0., 1.);
                *byte = (BLACK + share * (WHITE - BLACK)) as u8;
                if row % 2 == 0 && column % 2 == 0 {
                    row_white[column / 2] = share;
                }
            }
            if row % 2 == 1 {
                let start = row / 2 * (self.width / 2);
                for (column, share) in row_white.iter().enumerate() {
                    // Only ink keeps its color, so that the paper does not flicker in tints.
                    let kept = color * (1. - share * share * share);
                    let kept = if look == ContentLook::Document {
                        kept.max(0.35)
                    } else {
                        kept
                    };
                    for (plane, cast) in [(&mut self.blue, blue_cast), (&mut self.red, red_cast)] {
                        let byte = &mut plane[start + column];
                        let value = NO_COLOR + (f32::from(*byte) - cast) * kept;
                        *byte = value.clamp(BLACK, 240.) as u8;
                    }
                }
            }
        }
    }

    /// The tint that the light of the room gives the paper.
    fn paper_color(&self, paper: &PaperLight) -> (f32, f32) {
        let (mut blue, mut red, mut count) = (0f32, 0f32, 0f32);
        let mut row_light = vec![0f32; self.width];
        for row in (0..self.height).step_by(8) {
            paper.row(row, &mut row_light);
            for column in (0..self.width).step_by(8) {
                if f32::from(self.light[row * self.width + column]) < row_light[column] * 0.92 {
                    continue;
                }
                let at = row / 2 * (self.width / 2) + column / 2;
                blue += f32::from(self.blue[at]);
                red += f32::from(self.red[at]);
                count += 1.;
            }
        }
        if count == 0. {
            return (NO_COLOR, NO_COLOR);
        }
        (blue / count, red / count)
    }
}

fn packed(bytes: &[u8], stride: usize, width: usize, height: usize) -> Vec<u8> {
    bytes
        .chunks(stride.max(1))
        .take(height)
        .flat_map(|row| &row[..width])
        .copied()
        .collect()
}

fn unpack(bytes: &[u8], width: usize, target: &mut [u8], stride: usize) {
    for (row, target) in bytes.chunks(width).zip(target.chunks_mut(stride)) {
        target[..width].copy_from_slice(row);
    }
}

fn turned_plane(bytes: &[u8], width: usize, height: usize, quarter_turns: u8) -> Vec<u8> {
    match quarter_turns {
        1 => (0..width)
            .flat_map(|x| (0..height).rev().map(move |y| y * width + x))
            .map(|at| bytes[at])
            .collect(),
        2 => bytes.iter().rev().copied().collect(),
        _ => (0..width)
            .rev()
            .flat_map(|x| (0..height).map(move |y| y * width + x))
            .map(|at| bytes[at])
            .collect(),
    }
}

/// How bright the empty paper is, tile by tile.
struct PaperLight {
    columns: usize,
    rows: usize,
    tiles: Vec<f32>,
}

impl PaperLight {
    fn of(planes: &Planes) -> Self {
        let columns = planes.width.div_ceil(LIGHT_TILE);
        let rows = planes.height.div_ceil(LIGHT_TILE);
        let mut tiles = Vec::with_capacity(columns * rows);
        for tile_row in 0..rows {
            for tile_column in 0..columns {
                tiles.push(bright_part(planes, tile_column, tile_row));
            }
        }
        let brightest = tiles.iter().copied().fold(BLACK + 1., f32::max);
        // A dark picture in the document would count as badly lit paper.
        let floor = BLACK + (brightest - BLACK) * 0.45;
        for tile in &mut tiles {
            *tile = tile.max(floor);
        }
        let around = |tiles: &[f32],
                      column: usize,
                      row: usize,
                      join: fn(&mut dyn Iterator<Item = f32>) -> f32| {
            let mut near = (row.saturating_sub(1)..(row + 2).min(rows)).flat_map(|row| {
                (column.saturating_sub(1)..(column + 2).min(columns))
                    .map(move |column| tiles[row * columns + column])
            });
            join(&mut near)
        };
        let spread = |tiles: &[f32], join| -> Vec<f32> {
            (0..rows * columns)
                .map(|at| around(tiles, at % columns, at / columns, join))
                .collect()
        };
        let tiles = spread(&tiles, |near| near.fold(0., f32::max));
        let tiles = spread(&tiles, |near| {
            let (sum, count) = near.fold((0., 0.), |(sum, count), tile| (sum + tile, count + 1.));
            sum / count
        });
        PaperLight {
            columns,
            rows,
            tiles,
        }
    }

    fn row(&self, row: usize, light: &mut [f32]) {
        let place = |at: usize, count: usize| {
            let at = ((at as f32 + 0.5) / LIGHT_TILE as f32 - 0.5).clamp(0., (count - 1) as f32);
            let first = at as usize;
            (first, (first + 1).min(count - 1), at - first as f32)
        };
        let (above, below, down) = place(row, self.rows);
        for (column, light) in light.iter_mut().enumerate() {
            let (left, right, across) = place(column, self.columns);
            let mix = |row: usize| {
                let row = &self.tiles[row * self.columns..];
                row[left] + (row[right] - row[left]) * across
            };
            *light = mix(above) + (mix(below) - mix(above)) * down;
        }
    }
}

fn bright_part(planes: &Planes, tile_column: usize, tile_row: usize) -> f32 {
    let mut counts = [0u32; 256];
    let mut total = 0;
    let rows = tile_row * LIGHT_TILE..((tile_row + 1) * LIGHT_TILE).min(planes.height);
    for row in rows.step_by(2) {
        let end = ((tile_column + 1) * LIGHT_TILE).min(planes.width);
        let row = row * planes.width;
        for byte in &planes.light[row + tile_column * LIGHT_TILE..row + end] {
            counts[usize::from(*byte)] += 1;
            total += 1;
        }
    }
    let mut brighter = 0;
    for (value, count) in counts.iter().enumerate().rev() {
        brighter += count;
        if brighter * 5 >= total {
            return value as f32;
        }
    }
    BLACK
}

/// Where a point of the straight picture lies in the picture of the camera.
struct Perspective([f32; 8]);

impl Perspective {
    fn onto(corners: &Sheet) -> Self {
        let [(x0, y0), (x1, y1), (x2, y2), (x3, y3)] = *corners;
        let (dx1, dx2, sx) = (x1 - x2, x3 - x2, x0 - x1 + x2 - x3);
        let (dy1, dy2, sy) = (y1 - y2, y3 - y2, y0 - y1 + y2 - y3);
        let whole = dx1 * dy2 - dx2 * dy1;
        let g = (sx * dy2 - dx2 * sy) / whole;
        let h = (dx1 * sy - sx * dy1) / whole;
        Perspective([
            x1 - x0 + g * x1,
            x3 - x0 + h * x3,
            x0,
            y1 - y0 + g * y1,
            y3 - y0 + h * y3,
            y0,
            g,
            h,
        ])
    }

    fn sample(
        &self,
        bytes: &[u8],
        from_width: usize,
        from_height: usize,
        width: usize,
        height: usize,
    ) -> Vec<u8> {
        let [a, b, c, d, e, f, g, h] = self.0;
        let (last_x, last_y) = ((from_width - 1) as f32, (from_height - 1) as f32);
        let mut straight = Vec::with_capacity(width * height);
        for row in 0..height {
            let v = (row as f32 + 0.5) / height as f32;
            for column in 0..width {
                let u = (column as f32 + 0.5) / width as f32;
                let depth = 1. / (g * u + h * v + 1.);
                let x = ((a * u + b * v + c) * depth - 0.5).clamp(0., last_x);
                let y = ((d * u + e * v + f) * depth - 0.5).clamp(0., last_y);
                let (left, top) = (x as usize, y as usize);
                let (right, bottom) = (
                    (left + 1).min(from_width - 1),
                    (top + 1).min(from_height - 1),
                );
                let (across, down) = (x - left as f32, y - top as f32);
                let at = |x: usize, y: usize| f32::from(bytes[y * from_width + x]);
                let upper = at(left, top) + (at(right, top) - at(left, top)) * across;
                let lower = at(left, bottom) + (at(right, bottom) - at(left, bottom)) * across;
                straight.push((upper + (lower - upper) * down + 0.5) as u8);
            }
        }
        straight
    }
}

/// The biggest bright area with four sides.
fn find_sheet(planes: &Planes) -> Option<Sheet> {
    let width = SMALL_WIDTH.min(planes.width);
    let height = (planes.height * width / planes.width).max(1);
    let small = shrunk(planes, width, height);
    let limit = bright_limit(&small);
    let area = biggest_bright_area(&small, width, height, limit);
    let hull = outline(&area);
    let hull_size = size_of(&hull);
    let corners = four_corners(&hull)?;
    let sheet_size = size_of(&corners);
    let picture = (width * height) as f32;
    let four_sided = sheet_size >= hull_size * MIN_FOUR_SIDED;
    let filled = area.len() as f32 >= hull_size * MIN_FILLED;
    let fits = (MIN_AREA..MAX_AREA).contains(&(sheet_size / picture));
    (four_sided && filled && fits).then(|| {
        from_top_left(corners)
            .map(|(x, y)| ((x / width as f32).min(1.), (y / height as f32).min(1.)))
    })
}

fn shrunk(planes: &Planes, width: usize, height: usize) -> Vec<u8> {
    let mut small = Vec::with_capacity(width * height);
    for row in 0..height {
        let rows = row * planes.height / height..((row + 1) * planes.height / height);
        for column in 0..width {
            let from = column * planes.width / width;
            let to = ((column + 1) * planes.width / width).max(from + 1);
            let (mut sum, mut count) = (0u32, 0u32);
            for row in rows.clone().step_by(2) {
                for byte in planes.light[row * planes.width..][from..to]
                    .iter()
                    .step_by(2)
                {
                    sum += u32::from(*byte);
                    count += 1;
                }
            }
            small.push((sum / count.max(1)) as u8);
        }
    }
    small
}

/// The brightness that splits the picture best into a dark and a bright part (Otsu).
fn bright_limit(small: &[u8]) -> u8 {
    let mut counts = [0f64; 256];
    for byte in small {
        counts[usize::from(*byte)] += 1.;
    }
    let total = small.len() as f64;
    let sum: f64 = (0..256).map(|value| value as f64 * counts[value]).sum();
    let (mut dark, mut dark_sum, mut best) = (0., 0., (0., 0u8));
    for value in 0..256 {
        dark += counts[value];
        dark_sum += value as f64 * counts[value];
        let bright = total - dark;
        if dark == 0. || bright == 0. {
            continue;
        }
        let apart = dark_sum / dark - (sum - dark_sum) / bright;
        let split = dark * bright * apart * apart;
        if split > best.0 {
            best = (split, value as u8);
        }
    }
    best.1
}

fn biggest_bright_area(
    small: &[u8],
    width: usize,
    height: usize,
    limit: u8,
) -> Vec<(usize, usize)> {
    let mut seen = vec![false; small.len()];
    let mut biggest = Vec::new();
    for start in 0..small.len() {
        if seen[start] || small[start] <= limit {
            continue;
        }
        seen[start] = true;
        let mut area = vec![(start % width, start / width)];
        let mut next = 0;
        while let Some(&(x, y)) = area.get(next) {
            next += 1;
            let around = [
                (x.wrapping_sub(1), y),
                (x + 1, y),
                (x, y.wrapping_sub(1)),
                (x, y + 1),
            ];
            for (x, y) in around {
                if x < width && y < height && !seen[y * width + x] && small[y * width + x] > limit {
                    seen[y * width + x] = true;
                    area.push((x, y));
                }
            }
        }
        if area.len() > biggest.len() {
            biggest = area;
        }
    }
    biggest
}

fn turn(a: Corner, b: Corner, c: Corner) -> f32 {
    (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
}

/// The convex outline of the area, around its pixels and not through their middle.
fn outline(area: &[(usize, usize)]) -> Vec<Corner> {
    let mut points: Vec<(usize, usize)> = area
        .iter()
        .flat_map(|&(x, y)| [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)])
        .collect();
    points.sort_unstable();
    points.dedup();
    let points: Vec<Corner> = points
        .into_iter()
        .map(|(x, y)| (x as f32, y as f32))
        .collect();
    let half = |points: &mut dyn Iterator<Item = &Corner>| {
        let mut side: Vec<Corner> = Vec::new();
        for &point in points {
            while side.len() > 1 && turn(side[side.len() - 2], side[side.len() - 1], point) <= 0. {
                side.pop();
            }
            side.push(point);
        }
        side.pop();
        side
    };
    let mut hull = half(&mut points.iter());
    hull.extend(half(&mut points.iter().rev()));
    hull
}

fn size_of(corners: &[Corner]) -> f32 {
    let after = corners.iter().cycle().skip(1);
    let twice: f32 = corners
        .iter()
        .zip(after)
        .map(|(a, b)| a.0 * b.1 - b.0 * a.1)
        .sum();
    twice.abs() / 2.
}

/// The four points of the outline that span the most.
fn four_corners(hull: &[Corner]) -> Option<Sheet> {
    let count = hull.len();
    let mut best: Option<(f32, Sheet)> = None;
    for from in 0..count {
        for to in from + 2..count {
            let far = |points: &mut dyn Iterator<Item = usize>| {
                points
                    .map(|at| (turn(hull[from], hull[to], hull[at]).abs(), hull[at]))
                    .max_by(|a, b| a.0.total_cmp(&b.0))
            };
            let one = far(&mut (from + 1..to));
            let other = far(&mut (to + 1..count).chain(0..from));
            let (Some(one), Some(other)) = (one, other) else {
                continue;
            };
            let size = one.0 + other.0;
            if best.is_none_or(|(most, _)| size > most) {
                best = Some((size, [hull[from], one.1, hull[to], other.1]));
            }
        }
    }
    best.map(|(_, corners)| corners)
}

/// The outline runs clockwise on the screen, so only the start has to be found.
fn from_top_left(mut corners: Sheet) -> Sheet {
    let first = (0..4)
        .min_by(|a, b| {
            let sum = |at: &usize| corners[*at].0 + corners[*at].1;
            sum(a).total_cmp(&sum(b))
        })
        .unwrap_or(0);
    corners.rotate_left(first);
    corners
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

    use super::{
        ContentLook, ContentPicture, LOOKS_TO_LOSE, Perspective, Planes, Sheet, SheetFollow,
        find_sheet, near,
    };

    const SHEET: Sheet = [(0.2, 0.15), (0.75, 0.25), (0.8, 0.85), (0.12, 0.8)];

    /// A sheet in warm light that gets darker to the right, with a stroke across its middle.
    fn photo(sheet: &Sheet) -> Planes {
        let (width, height) = (640usize, 480usize);
        let corners = sheet.map(|(x, y)| (x * width as f32, y * height as f32));
        let mut planes = Planes {
            width,
            height,
            light: vec![60; width * height],
            blue: vec![128; width * height / 4],
            red: vec![128; width * height / 4],
        };
        let place = Perspective::onto(&corners);
        let [a, b, c, d, e, f, g, h] = place.0;
        for step in 0..1200 * 1200 {
            let (u, v) = ((step % 1200) as f32 / 1200., (step / 1200) as f32 / 1200.);
            let depth = 1. / (g * u + h * v + 1.);
            let x = ((a * u + b * v + c) * depth) as usize;
            let y = ((d * u + e * v + f) * depth) as usize;
            let ink = (0.48..0.52).contains(&v) && (0.1..0.9).contains(&u);
            let light = 210. - 60. * u;
            planes.light[y * width + x] = if ink { light * 0.4 } else { light } as u8;
            planes.blue[y / 2 * (width / 2) + x / 2] = 112;
            planes.red[y / 2 * (width / 2) + x / 2] = 138;
        }
        planes
    }

    fn light_at(picture: &I420Buffer, across: f32, down: f32) -> u8 {
        let x = (picture.width() as f32 * across) as usize;
        let y = (picture.height() as f32 * down) as usize;
        picture.data().0[y * picture.strides().0 as usize + x]
    }

    #[test]
    fn a_tilted_sheet_is_found_and_other_pictures_have_none() {
        let found = find_sheet(&photo(&SHEET)).expect("the sheet");
        assert!(near(&found, &SHEET), "{found:?}");
        let small = [(0.4, 0.4), (0.5, 0.4), (0.5, 0.5), (0.4, 0.5)];
        assert!(find_sheet(&photo(&small)).is_none(), "too small");
        let mut plain = photo(&SHEET);
        plain.light.fill(180);
        assert!(find_sheet(&plain).is_none(), "nothing stands out");
    }

    #[test]
    fn the_paper_gets_straight_white_and_without_tint() {
        let now = Instant::now();
        for look in [ContentLook::Whiteboard, ContentLook::Document] {
            let picture = ContentPicture::new(look, 0).finish(photo(&SHEET).into_buffer(), now);
            let shape = picture.width() as f32 / picture.height() as f32;
            assert!((1.2..1.6).contains(&shape), "{shape}");
            for (across, down) in [(0.05, 0.1), (0.95, 0.1), (0.95, 0.9), (0.05, 0.9)] {
                let light = light_at(&picture, across, down);
                assert!(light > 225, "{look:?} paper at {across} {down}: {light}");
            }
            for across in [0.2, 0.8] {
                let light = light_at(&picture, across, 0.5);
                assert!(light < 120, "{look:?} ink at {across}: {light}");
            }
            let blue = picture.data().1[picture.strides().1 as usize * 4 + 20];
            assert!((125..=131).contains(&blue), "{look:?}: {blue}");
        }
    }

    #[test]
    fn a_picture_without_a_sheet_and_a_video_keep_their_size() {
        let now = Instant::now();
        let mut plain = photo(&SHEET);
        plain.light.fill(180);
        let board =
            ContentPicture::new(ContentLook::Whiteboard, 0).finish(plain.into_buffer(), now);
        assert_eq!((board.width(), board.height()), (640, 480));
        let video =
            ContentPicture::new(ContentLook::Video, 1).finish(photo(&SHEET).into_buffer(), now);
        assert_eq!((video.width(), video.height()), (480, 640));
    }

    #[test]
    fn a_quarter_turn_goes_clockwise() {
        let picture = |turns| {
            Planes {
                width: 4,
                height: 2,
                light: vec![1, 2, 3, 4, 5, 6, 7, 8],
                blue: vec![1, 2],
                red: vec![1, 2],
            }
            .turned(turns)
        };
        assert_eq!(picture(1).light, [5, 1, 6, 2, 7, 3, 8, 4]);
        assert_eq!(picture(1).blue, [1, 2]);
        assert_eq!(picture(2).light, [8, 7, 6, 5, 4, 3, 2, 1]);
        assert_eq!(picture(3).light, [4, 8, 3, 7, 2, 6, 1, 5]);
        assert_eq!((picture(3).width, picture(3).height), (2, 4));
    }

    #[test]
    fn a_hand_in_front_does_not_move_the_sheet() {
        let mut follow = SheetFollow::default();
        follow.saw(Some(SHEET));
        let moved = SHEET.map(|(x, y)| (x + 0.1, y));
        follow.saw(Some(moved));
        assert_eq!(follow.sheet, Some(SHEET), "one look is not enough");
        follow.saw(Some(moved));
        assert_eq!(follow.sheet, Some(moved));
        for _ in 1..LOOKS_TO_LOSE {
            follow.saw(None);
        }
        assert_eq!(follow.sheet, Some(moved));
        follow.saw(None);
        assert_eq!(follow.sheet, None);
    }

    /// Run with `--ignored --nocapture` in a release build for the real cost.
    #[test]
    #[ignore = "measures"]
    fn cost_of_a_full_hd_picture() {
        let small = photo(&SHEET);
        let whole = [(0., 0.), (1., 0.), (1., 1.), (0., 1.)].map(|(x, y)| (x * 640., y * 480.));
        let place = Perspective::onto(&whole);
        let half = Perspective::onto(&whole.map(|(x, y)| (x / 2., y / 2.)));
        let big = || Planes {
            width: 1920,
            height: 1080,
            light: place.sample(&small.light, 640, 480, 1920, 1080),
            blue: half.sample(&small.blue, 320, 240, 960, 540),
            red: half.sample(&small.red, 320, 240, 960, 540),
        };
        let mut picture = ContentPicture::new(ContentLook::Whiteboard, 0);
        let mut now = Instant::now();
        for _ in 0..5 {
            let frame = big().into_buffer();
            let started = Instant::now();
            picture.finish(frame, now);
            println!("{:?}", started.elapsed());
            now += Duration::from_secs(1);
        }
    }
}
