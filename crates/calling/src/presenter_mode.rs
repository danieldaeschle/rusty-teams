//! How the presenter shows in the picture of the shared content: the presenter modes of Teams.

use std::ops::Range;
use std::sync::Arc;

use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

use crate::blur::BlurSettings;
use crate::mask::Mask;
use crate::matte::{Planes, refine};

const CUTOUT_WIDTH: u32 = 480;
/// The person stands larger in `Reporter` and `SideBySide`, so the picture has more detail there.
const PICTURE_WIDTH: u32 = 960;
const STANDOUT_WIDTH: f32 = 0.22;
const STANDOUT_MARGIN: f32 = 0.03;
const STANDOUT_CORNER: f32 = 0.1;
/// Narrower content leaves no room for a person beside or over it.
const MIN_FRAME_WIDTH: usize = 292;
const MIN_FRAME_HEIGHT: usize = 90;

// Shares of the frame, measured in the pictures of the Microsoft help page.
const SIDE_LEFT: f32 = 0.063;
const SIDE_CONTENT: f32 = 0.595;
const SIDE_PERSON_LEFT: f32 = 0.676;
const SIDE_PERSON_WIDTH: f32 = 0.258;
const REPORTER_LEFT: f32 = 0.023;
const REPORTER_CONTENT: f32 = 0.645;
const REPORTER_CENTER: f32 = 0.815;
const REPORTER_HEIGHT: f32 = 0.72;
const REPORTER_MAX_HEIGHT: f32 = 0.405;
const CARD_CORNER: f32 = 0.008;

const BACKDROP_TOP: f32 = 78.;
const BACKDROP_BOTTOM: f32 = 38.;
const BACKDROP_BLUE: u8 = 132;
const BACKDROP_RED: u8 = 126;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PresenterMode {
    #[default]
    ContentOnly,
    /// The person over the lower right corner of the content.
    Standout,
    /// The content and the camera picture as two cards.
    SideBySide,
    /// The content at the left, the person in front of it at the right.
    Reporter,
}

impl PresenterMode {
    pub const ALL: [PresenterMode; 4] = [
        PresenterMode::ContentOnly,
        PresenterMode::Standout,
        PresenterMode::SideBySide,
        PresenterMode::Reporter,
    ];

    pub fn name(self) -> &'static str {
        match self {
            PresenterMode::ContentOnly => "content_only",
            PresenterMode::Standout => "standout",
            PresenterMode::SideBySide => "side_by_side",
            PresenterMode::Reporter => "reporter",
        }
    }

    pub fn from_name(name: &str) -> Option<PresenterMode> {
        PresenterMode::ALL
            .into_iter()
            .find(|mode| mode.name() == name)
    }

    /// Whether the person shows without the room behind them.
    pub fn cuts_out(self) -> bool {
        matches!(self, PresenterMode::Standout | PresenterMode::Reporter)
    }
}

#[derive(Clone, Copy)]
struct Rect {
    left: isize,
    top: isize,
    width: usize,
    height: usize,
}

impl Rect {
    /// Even, as the colour planes have half the size.
    fn of(left: f32, top: f32, width: f32, height: f32) -> Rect {
        Rect {
            left: left as isize & !1,
            top: top as isize & !1,
            width: (width as usize).max(2) & !1,
            height: (height as usize).max(2) & !1,
        }
    }
}

fn corner_coverage(column: usize, row: usize, width: usize, height: usize, radius: f32) -> u8 {
    let x = column as f32 + 0.5;
    let y = row as f32 + 0.5;
    let inner_x = x.clamp(radius, width as f32 - radius);
    let inner_y = y.clamp(radius, height as f32 - radius);
    let distance = ((x - inner_x).powi(2) + (y - inner_y).powi(2)).sqrt();
    ((radius - distance + 0.5).clamp(0., 1.) * 255. + 0.5) as u8
}

fn mix(below: u8, above: u8, alpha: u8) -> u8 {
    let weight = u32::from(alpha);
    ((u32::from(below) * (255 - weight) + u32::from(above) * weight + 127) / 255) as u8
}

/// Draws the part of `source` that starts at `offset` into `rect`. What lies outside the target
/// is left out. The columns from `solid` cover the target fully, so they are copied and not mixed;
/// they start at an even column.
fn draw(
    target: &mut I420Buffer,
    source: &I420Buffer,
    offset: (usize, usize),
    rect: Rect,
    solid: impl Fn(usize) -> Range<usize>,
    alpha: impl Fn(usize, usize) -> u8,
) {
    let (width, height) = (target.width() as isize, target.height() as isize);
    let (stride_y, stride_u, stride_v) = target.strides();
    let (from_y, from_u, from_v) = source.strides();
    let (source_y, source_u, source_v) = source.data();
    let (plane_y, plane_u, plane_v) = target.data_mut();
    let visible = |start: isize, length: usize, limit: isize| {
        let first = (-start).max(0) as usize;
        let last = (limit - start).clamp(0, length as isize) as usize;
        first..last.max(first)
    };
    for row in visible(rect.top, rect.height, height) {
        let y = (rect.top + row as isize) as usize;
        let down = offset.1 + row;
        let columns = visible(rect.left, rect.width, width);
        let solid = solid(row);
        let solid = solid.start.clamp(columns.start, columns.end)
            ..solid.end.clamp(columns.start, columns.end);
        if !solid.is_empty() {
            let x = (rect.left + solid.start as isize) as usize;
            let across = offset.0 + solid.start;
            let count = solid.len();
            plane_y[y * stride_y as usize + x..][..count]
                .copy_from_slice(&source_y[down * from_y as usize + across..][..count]);
            if y % 2 == 0 {
                let (x, y, across, down) = (x / 2, y / 2, across / 2, down / 2);
                let count = count.div_ceil(2);
                plane_u[y * stride_u as usize + x..][..count]
                    .copy_from_slice(&source_u[down * from_u as usize + across..][..count]);
                plane_v[y * stride_v as usize + x..][..count]
                    .copy_from_slice(&source_v[down * from_v as usize + across..][..count]);
            }
        }
        let solid_end = solid.end.max(solid.start);
        for column in (columns.start..solid.start).chain(solid_end..columns.end) {
            let covered = alpha(column, row);
            if covered == 0 {
                continue;
            }
            let x = (rect.left + column as isize) as usize;
            let across = offset.0 + column;
            let luma = &mut plane_y[y * stride_y as usize + x];
            *luma = mix(*luma, source_y[down * from_y as usize + across], covered);
            if x % 2 == 0 && y % 2 == 0 {
                let (x, y, across, down) = (x / 2, y / 2, across / 2, down / 2);
                let blue = &mut plane_u[y * stride_u as usize + x];
                *blue = mix(*blue, source_u[down * from_u as usize + across], covered);
                let red = &mut plane_v[y * stride_v as usize + x];
                *red = mix(*red, source_v[down * from_v as usize + across], covered);
            }
        }
    }
}

/// Draws into `rect` with round corners.
fn draw_card(
    target: &mut I420Buffer,
    source: &I420Buffer,
    offset: (usize, usize),
    rect: Rect,
    radius: f32,
) {
    let radius = radius.min(rect.width.min(rect.height) as f32 / 2.);
    let corner = (radius.ceil() as usize).next_multiple_of(2);
    let solid = |row: usize| {
        if row < corner || row + corner >= rect.height {
            corner..rect.width.saturating_sub(corner).max(corner)
        } else {
            0..rect.width
        }
    };
    draw(target, source, offset, rect, solid, |column, row| {
        corner_coverage(column, row, rect.width, rect.height, radius)
    });
}

fn backdrop(width: usize, height: usize) -> I420Buffer {
    let mut buffer = I420Buffer::new(width as u32, height as u32);
    let stride_y = buffer.strides().0 as usize;
    let (plane_y, plane_u, plane_v) = buffer.data_mut();
    for (row, line) in plane_y.chunks_mut(stride_y).enumerate() {
        let depth = row as f32 / height as f32;
        line.fill((BACKDROP_TOP + (BACKDROP_BOTTOM - BACKDROP_TOP) * depth) as u8);
    }
    plane_u.fill(BACKDROP_BLUE);
    plane_v.fill(BACKDROP_RED);
    buffer
}

/// What the camera adds to the shared content, made for one mode.
pub struct Cutout {
    mode: PresenterMode,
    width: usize,
    height: usize,
    luma: Vec<u8>,
    chroma_blue: Vec<u8>,
    chroma_red: Vec<u8>,
    /// Where the person is. `None` shows the whole picture.
    person: Option<PersonShape>,
}

struct PersonShape {
    width: usize,
    height: usize,
    alpha: Vec<u8>,
}

fn rows_of(plane: &[u8], stride: u32, width: usize, height: usize) -> Vec<u8> {
    plane
        .chunks(stride as usize)
        .take(height)
        .flat_map(|row| &row[..width])
        .copied()
        .collect()
}

fn fitted(camera: &mut I420Buffer, limit: u32) -> I420Buffer {
    let width = limit.min(camera.width()) & !1;
    let height =
        (u64::from(camera.height()) * u64::from(width) / u64::from(camera.width())) as u32 & !1;
    camera.scale(width as i32, height.max(2) as i32)
}

impl Cutout {
    /// The person without the room behind them.
    pub fn from_camera(
        camera: &mut I420Buffer,
        mask: &Mask,
        mode: PresenterMode,
    ) -> Option<Cutout> {
        if mask.is_empty() || camera.width() < 2 || camera.height() < 2 {
            return None;
        }
        let small = fitted(camera, CUTOUT_WIDTH);
        let (width, height) = (small.width() as usize, small.height() as usize);
        let mut alpha = refine(mask, Planes::of(&small)).alpha;
        if mode == PresenterMode::Standout {
            let radius = width as f32 * STANDOUT_CORNER;
            for (index, alpha) in alpha.iter_mut().enumerate() {
                let (column, row) = (index % width, index / width);
                *alpha = mix(
                    0,
                    *alpha,
                    corner_coverage(column, row, width, height, radius),
                );
            }
        }
        let person = PersonShape {
            width,
            height,
            alpha,
        };
        let picture = match mode {
            PresenterMode::Standout => small,
            _ => fitted(camera, PICTURE_WIDTH),
        };
        Some(Cutout::of(&picture, mode, Some(person)))
    }

    /// The whole camera picture as the others see it, so after blur and background.
    pub fn whole(camera: &mut I420Buffer) -> Option<Cutout> {
        if camera.width() < 2 || camera.height() < 2 {
            return None;
        }
        let picture = fitted(camera, PICTURE_WIDTH);
        Some(Cutout::of(&picture, PresenterMode::SideBySide, None))
    }

    fn of(picture: &I420Buffer, mode: PresenterMode, person: Option<PersonShape>) -> Cutout {
        let (width, height) = (picture.width() as usize, picture.height() as usize);
        let (stride_y, stride_u, stride_v) = picture.strides();
        let (plane_y, plane_u, plane_v) = picture.data();
        Cutout {
            mode,
            width,
            height,
            luma: rows_of(plane_y, stride_y, width, height),
            chroma_blue: rows_of(plane_u, stride_u, width / 2, height / 2),
            chroma_red: rows_of(plane_v, stride_v, width / 2, height / 2),
            person,
        }
    }

    fn scaled_to(&self, width: usize, height: usize) -> Picture {
        let buffer = |luma: &[u8], colours: Option<(&[u8], &[u8])>, from: (usize, usize)| {
            let mut buffer = I420Buffer::new(from.0 as u32, from.1 as u32);
            let (stride_y, stride_u, stride_v) = buffer.strides();
            let (plane_y, plane_u, plane_v) = buffer.data_mut();
            let fill = |plane: &mut [u8], stride: u32, rows: &[u8], width: usize| {
                for (line, row) in plane.chunks_mut(stride as usize).zip(rows.chunks(width)) {
                    line[..row.len()].copy_from_slice(row);
                }
            };
            fill(plane_y, stride_y, luma, from.0);
            if let Some((blue, red)) = colours {
                fill(plane_u, stride_u, blue, from.0 / 2);
                fill(plane_v, stride_v, red, from.0 / 2);
            }
            buffer.scale(width as i32, height as i32)
        };
        let colours = Some((&self.chroma_blue[..], &self.chroma_red[..]));
        Picture {
            picture: buffer(&self.luma, colours, (self.width, self.height)),
            person: (self.person.as_ref())
                .map(|person| buffer(&person.alpha, None, (person.width, person.height))),
        }
    }
}

struct Picture {
    picture: I420Buffer,
    /// The shape of the person in the luma plane.
    person: Option<I420Buffer>,
}

impl Picture {
    fn draw_person(&self, target: &mut I420Buffer, left: f32, top: usize) {
        let rect = Rect {
            left: left as isize & !1,
            top: top as isize,
            width: self.picture.width() as usize,
            height: self.picture.height() as usize,
        };
        let Some(person) = &self.person else {
            return;
        };
        let (stride, shape) = (person.strides().0 as usize, person.data().0);
        draw(
            target,
            &self.picture,
            (0, 0),
            rect,
            |_| 0..0,
            |column, row| shape[row * stride + column],
        );
    }
}

/// Puts the presenter into the frames of the shared content.
pub struct PresenterOverlay {
    settings: Arc<BlurSettings>,
    scaled: Option<ScaledCutout>,
}

struct ScaledCutout {
    source: Arc<Cutout>,
    size: (usize, usize),
    picture: Picture,
}

impl PresenterOverlay {
    pub fn new(settings: Arc<BlurSettings>) -> Self {
        PresenterOverlay {
            settings,
            scaled: None,
        }
    }

    /// The camera thread can still hand in a picture for the mode before.
    fn cutout(&self) -> Option<Arc<Cutout>> {
        let mode = self.settings.presenter_mode();
        self.settings
            .cutout()
            .filter(|cutout| cutout.mode == mode && mode != PresenterMode::ContentOnly)
    }

    pub fn is_active(&self) -> bool {
        self.cutout().is_some()
    }

    fn scaled(&mut self, source: Arc<Cutout>, size: (usize, usize)) -> &Picture {
        let scaled = self
            .scaled
            .take()
            .filter(|scaled| Arc::ptr_eq(&scaled.source, &source) && scaled.size == size)
            .unwrap_or_else(|| ScaledCutout {
                picture: source.scaled_to(size.0, size.1),
                source,
                size,
            });
        &self.scaled.insert(scaled).picture
    }

    /// The frame keeps its size, so the encoder and the viewers see no new format.
    pub fn apply(&mut self, frame: I420Buffer) -> I420Buffer {
        let Some(source) = self.cutout() else {
            self.scaled = None;
            return frame;
        };
        let (width, height) = (frame.width() as usize, frame.height() as usize);
        if width < MIN_FRAME_WIDTH || height < MIN_FRAME_HEIGHT {
            return frame;
        }
        match source.mode {
            PresenterMode::ContentOnly => frame,
            PresenterMode::Standout => self.standout(frame, source),
            PresenterMode::SideBySide => self.side_by_side(frame, source),
            PresenterMode::Reporter => self.reporter(frame, source),
        }
    }

    fn standout(&mut self, mut frame: I420Buffer, source: Arc<Cutout>) -> I420Buffer {
        let (frame_width, frame_height) = (frame.width() as usize, frame.height() as usize);
        let width = (frame_width as f32 * STANDOUT_WIDTH) as usize & !1;
        let height = (width * source.height / source.width) & !1;
        let margin = (frame_width as f32 * STANDOUT_MARGIN) as usize;
        if height < 2 || height + margin >= frame_height {
            return frame;
        }
        let left = (frame_width - width - margin) as f32;
        let top = (frame_height - height - margin) & !1;
        self.scaled(source, (width, height))
            .draw_person(&mut frame, left, top);
        frame
    }

    fn side_by_side(&mut self, frame: I420Buffer, source: Arc<Cutout>) -> I420Buffer {
        let (width, height) = (frame.width() as f32, frame.height() as f32);
        let (mut target, content) = card(frame, SIDE_LEFT, SIDE_CONTENT);
        let panel = Rect {
            top: content.top,
            height: content.height,
            ..Rect::of(
                width * SIDE_PERSON_LEFT,
                0.,
                width * SIDE_PERSON_WIDTH,
                height,
            )
        };
        // The camera picture fills the card and loses what stands out at the sides.
        let across = panel.width as f32 / source.width as f32;
        let down = panel.height as f32 / source.height as f32;
        let scale = across.max(down);
        let even = |length: usize, least: usize| {
            (((length as f32 * scale).ceil() as usize + 1) & !1).max(least)
        };
        let size = (
            even(source.width, panel.width),
            even(source.height, panel.height),
        );
        let offset = (
            ((size.0 - panel.width) / 2) & !1,
            ((size.1 - panel.height) / 2) & !1,
        );
        let picture = &self.scaled(source, size).picture;
        draw_card(&mut target, picture, offset, panel, width * CARD_CORNER);
        target
    }

    fn reporter(&mut self, frame: I420Buffer, source: Arc<Cutout>) -> I420Buffer {
        let (width, height) = (frame.width() as f32, frame.height() as f32);
        let (mut target, _) = card(frame, REPORTER_LEFT, REPORTER_CONTENT);
        let tall = (height * REPORTER_HEIGHT).min(width * REPORTER_MAX_HEIGHT);
        let wide = tall * source.width as f32 / source.height as f32;
        let size = ((wide as usize).max(2) & !1, (tall as usize).max(2) & !1);
        let left = width * REPORTER_CENTER - wide / 2.;
        let top = (height as usize - size.1) & !1;
        self.scaled(source, size)
            .draw_person(&mut target, left, top);
        target
    }
}

/// The content as a card on the backdrop, in the middle of the height.
fn card(frame: I420Buffer, left: f32, share: f32) -> (I420Buffer, Rect) {
    let (width, height) = (frame.width() as f32, frame.height() as f32);
    let rect = Rect::of(
        width * left,
        height * (1. - share) / 2.,
        width * share,
        height * share,
    );
    let mut target = backdrop(frame.width() as usize, frame.height() as usize);
    let content = frame.scale(rect.width as i32, rect.height as i32);
    draw_card(&mut target, &content, (0, 0), rect, width * CARD_CORNER);
    (target, rect)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: u8 = 16;
    const CAMERA: u8 = 235;

    fn gray_frame(width: u32, height: u32, luma: u8) -> I420Buffer {
        let mut buffer = I420Buffer::new(width, height);
        let (plane_y, plane_u, plane_v) = buffer.data_mut();
        plane_y.fill(luma);
        plane_u.fill(128);
        plane_v.fill(128);
        buffer
    }

    fn full_mask(value: f32) -> Mask {
        Mask::filled(256, 144, value)
    }

    fn luma_at(buffer: &I420Buffer, x: f32, y: f32) -> u8 {
        let column = (x * buffer.width() as f32) as usize;
        let row = (y * buffer.height() as f32) as usize;
        buffer.data().0[row * buffer.strides().0 as usize + column]
    }

    fn overlay_with(mode: PresenterMode, person: f32) -> (PresenterOverlay, Arc<BlurSettings>) {
        let settings = Arc::new(BlurSettings::default());
        settings.set_sent_camera(Some(Arc::default()));
        settings.set_presenter_mode(mode);
        let mut camera = gray_frame(640, 360, CAMERA);
        let cutout = match mode {
            PresenterMode::SideBySide => Cutout::whole(&mut camera),
            _ => Cutout::from_camera(&mut camera, &full_mask(person), mode),
        };
        settings.set_cutout(cutout.map(Arc::new));
        (PresenterOverlay::new(settings.clone()), settings)
    }

    fn shown(mode: PresenterMode, person: f32) -> I420Buffer {
        overlay_with(mode, person)
            .0
            .apply(gray_frame(1280, 720, SCREEN))
    }

    #[test]
    fn standout_lands_bottom_right_with_round_corners_and_the_rest_of_the_screen_stays() {
        let frame = shown(PresenterMode::Standout, 1.);
        assert_eq!(luma_at(&frame, 0.1, 0.1), SCREEN);
        assert!(luma_at(&frame, 0.92, 0.86) > 200);
        let (left, top) = (1. - 0.03 - 0.22 + 0.001, 1. - (0.22 + 0.03) * 16. / 9.);
        assert_eq!(luma_at(&frame, left, top + 0.06), SCREEN);
    }

    #[test]
    fn side_by_side_shows_two_cards_on_a_backdrop() {
        let frame = shown(PresenterMode::SideBySide, 0.);
        assert_eq!((frame.width(), frame.height()), (1280, 720));
        assert_eq!(luma_at(&frame, 0.3, 0.5), SCREEN);
        assert!(luma_at(&frame, 0.8, 0.5) > 200);
        for (x, y) in [
            (0.02, 0.5),
            (0.667, 0.5),
            (0.97, 0.5),
            (0.3, 0.1),
            (0.8, 0.9),
        ] {
            let luma = luma_at(&frame, x, y);
            assert!((30..90).contains(&luma), "{x} {y}: {luma}");
        }
    }

    #[test]
    fn reporter_puts_the_person_in_front_of_the_content() {
        let frame = shown(PresenterMode::Reporter, 1.);
        assert_eq!((frame.width(), frame.height()), (1280, 720));
        assert_eq!(luma_at(&frame, 0.2, 0.3), SCREEN);
        assert!(luma_at(&frame, 0.82, 0.99) > 200, "down to the edge");
        assert!(luma_at(&frame, 0.6, 0.7) > 200, "over the content");
        assert!((30..90).contains(&luma_at(&frame, 0.82, 0.1)));

        let frame = shown(PresenterMode::Reporter, 0.);
        assert_eq!(luma_at(&frame, 0.6, 0.7), SCREEN, "nobody in the picture");
        assert!((30..90).contains(&luma_at(&frame, 0.82, 0.99)));
    }

    #[test]
    fn every_mode_takes_odd_narrow_and_tall_content() {
        for mode in PresenterMode::ALL {
            let (mut overlay, _) = overlay_with(mode, 1.);
            for (width, height) in [
                (1279, 721),
                (301, 1001),
                (2001, 95),
                (5120, 90),
                (64, 36),
                (400, 1600),
            ] {
                let frame = overlay.apply(gray_frame(width, height, SCREEN));
                assert_eq!((frame.width(), frame.height()), (width, height), "{mode:?}");
            }
        }
    }

    #[test]
    fn no_person_in_the_mask_changes_nothing_in_standout() {
        let frame = shown(PresenterMode::Standout, 0.);
        assert_eq!(luma_at(&frame, 0.92, 0.86), SCREEN);
    }

    #[test]
    fn without_a_picture_for_the_mode_the_frame_passes_through() {
        let (mut overlay, settings) = overlay_with(PresenterMode::Standout, 1.);
        let old = settings.cutout();
        let mut stays = |why: &str| {
            let frame = overlay.apply(gray_frame(1280, 720, SCREEN));
            assert!(!overlay.is_active(), "{why}");
            assert_eq!(luma_at(&frame, 0.92, 0.86), SCREEN, "{why}");
        };
        settings.set_presenter_mode(PresenterMode::SideBySide);
        stays("no picture yet");
        settings.set_cutout(old.clone());
        stays("a late picture of the mode before");
        settings.set_presenter_mode(PresenterMode::ContentOnly);
        settings.set_cutout(old);
        stays("switched off");
    }

    #[test]
    fn a_missing_mask_gives_no_cutout() {
        let mut camera = gray_frame(640, 360, 100);
        for mode in [PresenterMode::Standout, PresenterMode::Reporter] {
            assert!(Cutout::from_camera(&mut camera, &Mask::default(), mode).is_none());
        }
    }

    #[test]
    fn the_names_lead_back_to_the_modes() {
        for mode in PresenterMode::ALL {
            assert_eq!(PresenterMode::from_name(mode.name()), Some(mode));
        }
        assert_eq!(PresenterMode::from_name("1"), None);
    }
}
