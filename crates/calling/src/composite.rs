use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};

use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

use crate::camera::i420_from_rgba;
use crate::mask::{Axis, axis};
use crate::matte::{BoxScratch, Matte, box_filter_into};

pub(crate) const BACKGROUND_SCALE: usize = 4;
const BLUR_RADIUS: usize = 3;
const BLUR_PASSES: usize = 2;
const LIGHT_BLUR_RADIUS: usize = 1;
pub(crate) const ESTIMATE_REGULARISER: f32 = 0.005;
const DEBLEED_RADIUS: usize = 2;
pub(crate) const MIN_FOREGROUND_ALPHA: f32 = 0.05;
pub(crate) const WRAP_RADIUS: usize = 1;
pub(crate) const WRAP_PASSES: usize = 2;
pub(crate) const WRAP_STRENGTH: f32 = 0.3;
const MAX_BANDS: usize = 4;

struct Grid<'a> {
    values: Cow<'a, [f32]>,
    width: usize,
    across: Axis,
    down: Axis,
}

impl<'a> Grid<'a> {
    fn new(
        values: Cow<'a, [f32]>,
        (width, height): (usize, usize),
        (plane_width, plane_height): (usize, usize),
    ) -> Grid<'a> {
        Grid {
            values,
            width,
            across: axis(plane_width, width),
            down: axis(plane_height, height),
        }
    }

    fn row(&self, row: usize) -> (usize, usize, f32) {
        (
            self.down.first[row] * self.width,
            self.down.second[row] * self.width,
            self.down.weight[row],
        )
    }

    fn at(&self, (top, bottom, vertical): (usize, usize, f32), column: usize) -> f32 {
        let (left, right, horizontal) = (
            self.across.first[column],
            self.across.second[column],
            self.across.weight[column],
        );
        let upper =
            self.values[top + left] * (1. - horizontal) + self.values[top + right] * horizontal;
        let lower = self.values[bottom + left] * (1. - horizontal)
            + self.values[bottom + right] * horizontal;
        upper * (1. - vertical) + lower * vertical
    }
}

fn cell_means(
    plane: &[u8],
    stride: usize,
    width: usize,
    height: usize,
    factor: usize,
) -> (Vec<f32>, usize, usize) {
    let (small_width, small_height) = (width.div_ceil(factor), height.div_ceil(factor));
    let mut small = vec![0f32; small_width * small_height];
    let mut sums = vec![0u32; small_width];
    for (row, line) in small.chunks_exact_mut(small_width).enumerate() {
        let rows = row * factor..((row + 1) * factor).min(height);
        sums.fill(0);
        for source_row in rows.clone() {
            for (sum, group) in sums
                .iter_mut()
                .zip(plane[source_row * stride..][..width].chunks(factor))
            {
                *sum += group.iter().map(|&value| u32::from(value)).sum::<u32>();
            }
        }
        for (column, (slot, sum)) in line.iter_mut().zip(&sums).enumerate() {
            let columns = factor.min(width - column * factor);
            *slot = *sum as f32 / (rows.len() * columns) as f32;
        }
    }
    (small, small_width, small_height)
}

fn blurred_with_scratch(
    values: &[f32],
    scratch: &mut BoxScratch,
    width: usize,
    height: usize,
    radius: usize,
    passes: usize,
) -> Vec<f32> {
    if passes == 0 {
        return values.to_vec();
    }
    let mut current = vec![0f32; values.len()];
    box_filter_into(values, &mut current, scratch, width, height, radius);
    if passes == 1 {
        return current;
    }
    let mut next = vec![0f32; values.len()];
    for _ in 1..passes {
        box_filter_into(&current, &mut next, scratch, width, height, radius);
        std::mem::swap(&mut current, &mut next);
    }
    current
}

fn dilated(values: &[f32], width: usize, height: usize) -> Vec<f32> {
    let mut across = vec![0f32; values.len()];
    for (line, output) in values
        .chunks_exact(width)
        .zip(across.chunks_exact_mut(width))
    {
        for (column, slot) in output.iter_mut().enumerate() {
            *slot = line[column.saturating_sub(1)..(column + 2).min(width)]
                .iter()
                .copied()
                .fold(0f32, f32::max);
        }
    }
    let mut output = vec![0f32; values.len()];
    for row in 0..height {
        let (first, last) = (row.saturating_sub(1), (row + 1).min(height - 1));
        let target = &mut output[row * width..][..width];
        for neighbour in first..=last {
            target
                .iter_mut()
                .zip(&across[neighbour * width..][..width])
                .for_each(|(slot, &value)| *slot = slot.max(value));
        }
    }
    output
}

/// How far the background estimate reaches into the person, by backdrop.
pub(crate) fn reach(backdrop: Backdrop) -> (usize, usize) {
    match backdrop {
        Backdrop::Blur => (BLUR_RADIUS, BLUR_PASSES),
        Backdrop::LightBlur => (LIGHT_BLUR_RADIUS, BLUR_PASSES),
        Backdrop::Picture(_) => (DEBLEED_RADIUS, 1),
    }
}

/// The person on the small background grid, the same for luma and both chroma planes.
pub(crate) struct PersonGrid {
    pub(crate) width: usize,
    pub(crate) height: usize,
    weight: Vec<f32>,
    blurred_weight: Vec<f32>,
    pub(crate) wide: Option<Vec<f32>>,
}

impl PersonGrid {
    fn new(matte: &Matte, reach: (usize, usize), wrap: bool) -> PersonGrid {
        let (person, width, height) = cell_means(
            &matte.alpha,
            matte.width,
            matte.width,
            matte.height,
            BACKGROUND_SCALE,
        );
        PersonGrid::from_means(person, (width, height), reach, wrap)
    }

    /// `person`: mean matte alpha (0..255) per `BACKGROUND_SCALE` cell.
    pub(crate) fn from_means(
        person: Vec<f32>,
        (width, height): (usize, usize),
        (radius, passes): (usize, usize),
        wrap: bool,
    ) -> PersonGrid {
        let weight: Vec<f32> = dilated(&person, width, height)
            .iter()
            .map(|&alpha| (1. - alpha / 255.).powi(2))
            .collect();
        let mut scratch = BoxScratch::default();
        let blurred_weight =
            blurred_with_scratch(&weight, &mut scratch, width, height, radius, passes);
        let wide = wrap.then(|| {
            blurred_with_scratch(
                &person,
                &mut scratch,
                width,
                height,
                WRAP_RADIUS,
                WRAP_PASSES,
            )
            .iter()
            .map(|alpha| alpha / 255.)
            .collect()
        });
        PersonGrid {
            width,
            height,
            weight,
            blurred_weight,
            wide,
        }
    }
}

/// Normalised convolution: only pixels the matte calls background count, so the person never bleeds into it.
fn background_estimate(
    plane: &[u8],
    stride: usize,
    (width, height): (usize, usize),
    factor: usize,
    person: &PersonGrid,
    reach: (usize, usize),
) -> Vec<f32> {
    let (values, small_width, small_height) = cell_means(plane, stride, width, height, factor);
    debug_assert_eq!((small_width, small_height), (person.width, person.height));
    estimate_from_means(&values, person, reach)
}

/// The background estimate from the plane's cell means on the person grid.
pub(crate) fn estimate_from_means(
    values: &[f32],
    person: &PersonGrid,
    (radius, passes): (usize, usize),
) -> Vec<f32> {
    let (small_width, small_height) = (person.width, person.height);
    let weighted: Vec<f32> = values
        .iter()
        .zip(&person.weight)
        .map(|(value, weight)| value * weight)
        .collect();
    let mut scratch = BoxScratch::default();
    let (weighted, plain) = (
        blurred_with_scratch(
            &weighted,
            &mut scratch,
            small_width,
            small_height,
            radius,
            passes,
        ),
        blurred_with_scratch(
            values,
            &mut scratch,
            small_width,
            small_height,
            radius,
            passes,
        ),
    );
    weighted
        .iter()
        .zip(&person.blurred_weight)
        .zip(&plain)
        .map(|((weighted, weight), plain)| {
            (weighted + ESTIMATE_REGULARISER * plain) / (weight + ESTIMATE_REGULARISER)
        })
        .collect()
}

static NEXT_PICTURE_ID: AtomicU64 = AtomicU64::new(1);

pub struct PicturePlanes {
    /// Unique per built picture, so a GPU copy of it can tell when it is stale.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) id: u64,
    width: usize,
    height: usize,
    /// Y, U and V without row padding.
    pub(crate) planes: [Vec<u8>; 3],
    /// Blurred cell means per plane, with their grid size.
    pub(crate) soft: [(Vec<f32>, usize, usize); 3],
}

impl PicturePlanes {
    pub fn new(rgb: &[u8], width: usize, height: usize) -> PicturePlanes {
        let rgba: Vec<u8> = rgb
            .chunks_exact(3)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
            .collect();
        let buffer = i420_from_rgba(&rgba, width as u32, height as u32);
        let (stride_y, stride_u, stride_v) = buffer.strides();
        let (plane_y, plane_u, plane_v) = buffer.data();
        let (chroma_width, chroma_height) = (width.div_ceil(2), height.div_ceil(2));
        let copy = |plane: &[u8], stride: u32, plane_width: usize, plane_height: usize| {
            (0..plane_height)
                .flat_map(|row| plane[row * stride as usize..][..plane_width].to_vec())
                .collect::<Vec<u8>>()
        };
        let planes = [
            copy(plane_y, stride_y, width, height),
            copy(plane_u, stride_u, chroma_width, chroma_height),
            copy(plane_v, stride_v, chroma_width, chroma_height),
        ];
        let mut scratch = BoxScratch::default();
        let soft = std::array::from_fn(|index| {
            let (plane_width, plane_height, factor) = if index == 0 {
                (width, height, BACKGROUND_SCALE)
            } else {
                (chroma_width, chroma_height, BACKGROUND_SCALE / 2)
            };
            let (values, small_width, small_height) = cell_means(
                &planes[index],
                plane_width,
                plane_width,
                plane_height,
                factor,
            );
            (
                blurred_with_scratch(
                    &values,
                    &mut scratch,
                    small_width,
                    small_height,
                    BLUR_RADIUS,
                    BLUR_PASSES,
                ),
                small_width,
                small_height,
            )
        });
        PicturePlanes {
            id: NEXT_PICTURE_ID.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            planes,
            soft,
        }
    }

    pub fn fits(&self, width: usize, height: usize) -> bool {
        (self.width, self.height) == (width, height)
    }
}

#[derive(Clone, Copy)]
pub enum Backdrop<'a> {
    Blur,
    /// Teams: "Portrait blur".
    LightBlur,
    Picture(&'a PicturePlanes),
}

impl<'a> Backdrop<'a> {
    pub(crate) fn picture(self) -> Option<&'a PicturePlanes> {
        match self {
            Backdrop::Picture(picture) => Some(picture),
            _ => None,
        }
    }

    /// A picture of another size gives way to the blur.
    pub(crate) fn fitting(self, width: usize, height: usize) -> Backdrop<'a> {
        match self {
            Backdrop::Picture(picture) if !picture.fits(width, height) => Backdrop::Blur,
            backdrop => backdrop,
        }
    }
}

impl<'a> From<Option<&'a PicturePlanes>> for Backdrop<'a> {
    fn from(picture: Option<&'a PicturePlanes>) -> Self {
        picture.map_or(Backdrop::Blur, Backdrop::Picture)
    }
}

struct PlaneJob<'a> {
    matte: &'a Matte,
    estimate: Grid<'a>,
    picture: Option<(&'a [u8], Grid<'a>, Grid<'a>)>,
}

impl PlaneJob<'_> {
    fn rows(&self, plane: &mut [u8], stride: usize, first_row: usize) {
        for (offset, line) in plane.chunks_mut(stride).enumerate() {
            let length = self.matte.width.min(line.len());
            self.row(&mut line[..length], first_row + offset);
        }
    }

    fn row(&self, line: &mut [u8], row: usize) {
        let width = self.matte.width;
        let alphas = &self.matte.alpha[row * width..][..width];
        let estimate_row = self.estimate.row(row);
        match &self.picture {
            None => {
                for (column, (value, &alpha)) in line.iter_mut().zip(alphas).enumerate() {
                    if alpha == u8::MAX {
                        continue;
                    }
                    let person = f32::from(alpha) / 255.;
                    *value = (f32::from(*value) * person
                        + self.estimate.at(estimate_row, column) * (1. - person)
                        + 0.5) as u8;
                }
            }
            Some((picture, soft, wide_alpha)) => {
                let picture = &picture[row * width..][..width];
                let (soft_row, wide_row) = (soft.row(row), wide_alpha.row(row));
                for (column, (value, &alpha)) in line.iter_mut().zip(alphas).enumerate() {
                    // Outside the mask, copy the background pixel directly.
                    if alpha == 0 {
                        *value = picture[column];
                        continue;
                    }
                    let wrap = WRAP_STRENGTH * (1. - wide_alpha.at(wide_row, column));
                    if alpha == u8::MAX && wrap < 1e-3 {
                        continue;
                    }
                    let person = f32::from(alpha) / 255.;
                    let background = f32::from(picture[column]);
                    let foreground = if person >= 1. {
                        f32::from(*value)
                    } else {
                        ((f32::from(*value)
                            - (1. - person) * self.estimate.at(estimate_row, column))
                            / person.max(MIN_FOREGROUND_ALPHA))
                        .clamp(0., 255.)
                    };
                    let wrapped = foreground + wrap * (soft.at(soft_row, column) - foreground);
                    *value =
                        (wrapped * person + background * (1. - person) + 0.5).clamp(0., 255.) as u8;
                }
            }
        }
    }
}

fn plane_job<'a>(
    plane: &[u8],
    stride: usize,
    matte: &'a Matte,
    factor: usize,
    person: &'a PersonGrid,
    reach: (usize, usize),
    picture: Option<(&'a [u8], &'a (Vec<f32>, usize, usize))>,
) -> PlaneJob<'a> {
    let size = (matte.width, matte.height);
    let estimate = background_estimate(plane, stride, size, factor, person, reach);
    let picture = picture.map(|(planar, (soft, soft_width, soft_height))| {
        let wide = match &person.wide {
            Some(wide) => Cow::Borrowed(wide.as_slice()),
            None => Cow::Owned(vec![0.; person.width * person.height]),
        };
        (
            planar,
            Grid::new(
                Cow::Borrowed(soft.as_slice()),
                (*soft_width, *soft_height),
                size,
            ),
            Grid::new(wide, (person.width, person.height), size),
        )
    });
    PlaneJob {
        matte,
        estimate: Grid::new(Cow::Owned(estimate), (person.width, person.height), size),
        picture,
    }
}

pub fn composite(buffer: &mut I420Buffer, matte: &Matte, backdrop: Backdrop) {
    let (width, height) = (buffer.width() as usize, buffer.height() as usize);
    let chroma_height = height.div_ceil(2);
    let (stride_y, stride_u, stride_v) = buffer.strides();
    let (stride_y, stride_u, stride_v) = (stride_y as usize, stride_u as usize, stride_v as usize);
    let backdrop = backdrop.fitting(width, height);
    let (picture, reach) = (backdrop.picture(), reach(backdrop));
    let mut halved = None;
    let person = crate::blur_pool::scope(|scope| {
        scope.spawn(|| halved = Some(matte.halved()));
        PersonGrid::new(matte, reach, picture.is_some())
    });
    let chroma_matte = halved.expect("chroma matte");
    let (plane_y, plane_u, plane_v) = buffer.data_mut();
    let layer = |index: usize| {
        picture.map(|picture| (picture.planes[index].as_slice(), &picture.soft[index]))
    };
    let mut blue_job = None;
    let mut red_job = None;
    let luma = crate::blur_pool::scope(|scope| {
        let (person, chroma_matte, layer) = (&person, &chroma_matte, &layer);
        let (blue, red) = (&*plane_u, &*plane_v);
        scope.spawn(|| {
            blue_job = Some(plane_job(
                blue,
                stride_u,
                chroma_matte,
                BACKGROUND_SCALE / 2,
                person,
                reach,
                layer(1),
            ));
        });
        scope.spawn(|| {
            red_job = Some(plane_job(
                red,
                stride_v,
                chroma_matte,
                BACKGROUND_SCALE / 2,
                person,
                reach,
                layer(2),
            ));
        });
        plane_job(
            plane_y,
            stride_y,
            matte,
            BACKGROUND_SCALE,
            person,
            reach,
            layer(0),
        )
    });
    let jobs = [luma, blue_job.expect("blue job"), red_job.expect("red job")];
    let bands = crate::blur_pool::parallelism().min(MAX_BANDS);
    crate::blur_pool::scope(|scope| {
        for (job, plane, stride, rows) in [
            (&jobs[0], plane_y, stride_y, height),
            (&jobs[1], plane_u, stride_u, chroma_height),
            (&jobs[2], plane_v, stride_v, chroma_height),
        ] {
            let rows_per_band = rows.div_ceil(bands);
            for (index, band) in plane.chunks_mut(rows_per_band * stride).enumerate() {
                scope.spawn(move || job.rows(band, stride, index * rows_per_band));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = 320;
    const HEIGHT: usize = 180;
    const LEFT: usize = 120;
    const RIGHT: usize = 200;

    fn frame(person_luma: u8, background_luma: u8) -> I420Buffer {
        let mut buffer = I420Buffer::new(WIDTH as u32, HEIGHT as u32);
        let stride = buffer.strides().0 as usize;
        let (plane_y, plane_u, plane_v) = buffer.data_mut();
        for row in 0..HEIGHT {
            for column in 0..WIDTH {
                plane_y[row * stride + column] = if (LEFT..RIGHT).contains(&column) {
                    person_luma
                } else {
                    background_luma
                };
            }
        }
        plane_u.fill(128);
        plane_v.fill(128);
        buffer
    }

    fn matte(edge: impl Fn(usize) -> u8) -> Matte {
        Matte {
            width: WIDTH,
            height: HEIGHT,
            alpha: (0..WIDTH * HEIGHT)
                .map(|index| edge(index % WIDTH))
                .collect(),
        }
    }

    fn luma(buffer: &I420Buffer, column: usize) -> u8 {
        let stride = buffer.strides().0 as usize;
        buffer.data().0[HEIGHT / 2 * stride + column]
    }

    #[test]
    fn where_nobody_is_the_picture_shows_unchanged() {
        let mut buffer = frame(250, 60);
        let soft_edges = matte(|column| match column {
            LEFT..RIGHT => 255,
            _ if column + 8 >= LEFT && column < RIGHT + 8 => 90,
            _ => 0,
        });
        let rgb: Vec<u8> = (0..WIDTH * HEIGHT * 3)
            .map(|index| (index * 7 + index / 251) as u8)
            .collect();
        let picture = PicturePlanes::new(&rgb, WIDTH, HEIGHT);
        composite(&mut buffer, &soft_edges, Backdrop::Picture(&picture));
        let stride = buffer.strides().0 as usize;
        let (drawn, _, _) = buffer.data();
        for (index, _) in soft_edges
            .alpha
            .iter()
            .enumerate()
            .filter(|(_, alpha)| **alpha == 0)
        {
            let (column, row) = (index % WIDTH, index / WIDTH);
            assert_eq!(
                drawn[row * stride + column],
                picture.planes[0][index],
                "{column} {row}"
            );
        }
    }

    #[test]
    fn the_blurred_background_takes_no_colour_from_the_person() {
        let exact = matte(|column| {
            if (LEFT..RIGHT).contains(&column) {
                255
            } else {
                0
            }
        });
        for backdrop in [Backdrop::Blur, Backdrop::LightBlur] {
            let mut buffer = frame(250, 60);
            composite(&mut buffer, &exact, backdrop);
            for column in [LEFT - 2, LEFT - 6, RIGHT + 1, RIGHT + 5] {
                assert!(
                    luma(&buffer, column).abs_diff(60) <= 3,
                    "column {column}: {}",
                    luma(&buffer, column)
                );
            }
            assert_eq!(luma(&buffer, WIDTH / 2), 250);
        }
    }

    #[test]
    fn the_light_blur_keeps_more_of_the_room() {
        let nobody = matte(|_| 0);
        let contrast = |backdrop| {
            let mut buffer = frame(60, 60);
            let stride = buffer.strides().0 as usize;
            for line in buffer.data_mut().0.chunks_mut(stride) {
                for (column, value) in line.iter_mut().enumerate() {
                    *value = if column / 16 % 2 == 0 { 40 } else { 200 };
                }
            }
            composite(&mut buffer, &nobody, backdrop);
            let row = (64..160).map(|column| luma(&buffer, column));
            row.clone().max().unwrap() - row.min().unwrap()
        };
        let (light, standard) = (contrast(Backdrop::LightBlur), contrast(Backdrop::Blur));
        assert!(
            light < 150 && light > standard + 40,
            "{light} against {standard}"
        );
    }

    #[test]
    fn a_picture_replaces_the_old_background_inside_soft_edges() {
        let mut buffer = frame(40, 240);
        let soft = matte(|column| match column {
            column if (LEFT + 4..RIGHT - 4).contains(&column) => 255,
            column if (LEFT..RIGHT).contains(&column) => 128,
            _ => 0,
        });
        let stride = buffer.strides().0 as usize;
        let plane = buffer.data_mut().0;
        for row in 0..HEIGHT {
            for column in (LEFT..LEFT + 4).chain(RIGHT - 4..RIGHT) {
                plane[row * stride + column] = 140;
            }
        }
        let black = PicturePlanes::new(&vec![0u8; WIDTH * HEIGHT * 3], WIDTH, HEIGHT);
        composite(&mut buffer, &soft, Backdrop::Picture(&black));
        let edge = luma(&buffer, LEFT + 1);
        assert!(
            edge < 50,
            "the old bright background shows through the soft edge: {edge}"
        );
        assert!(luma(&buffer, 4) <= 17, "background {}", luma(&buffer, 4));
        assert!(luma(&buffer, WIDTH / 2).abs_diff(40) <= 1);
    }

    #[test]
    fn light_from_the_picture_wraps_onto_the_edge_of_the_person() {
        let mut buffer = frame(40, 40);
        let exact = matte(|column| {
            if (LEFT..RIGHT).contains(&column) {
                255
            } else {
                0
            }
        });
        let white = PicturePlanes::new(&vec![255u8; WIDTH * HEIGHT * 3], WIDTH, HEIGHT);
        composite(&mut buffer, &exact, Backdrop::Picture(&white));
        assert!(luma(&buffer, LEFT) > 60, "edge {}", luma(&buffer, LEFT));
        assert!(luma(&buffer, WIDTH / 2).abs_diff(40) <= 1);
    }
}
