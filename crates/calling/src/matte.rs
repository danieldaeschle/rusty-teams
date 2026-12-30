use libwebrtc::video_frame::{I420Buffer, VideoBuffer as _};

use crate::camera::i420_from_rgba;
use crate::mask::{Axis, Mask, axis};

const GUIDE_WIDTH: usize = 160;
const FILTER_RADIUS: usize = 3;
const FILTER_EPSILON: f32 = 3e-3;
pub(crate) const CHROMA_WEIGHT: f32 = 2.;
const MATTE_LOW: f32 = 0.25;
const MATTE_HIGH: f32 = 0.55;
const SURE_PERSON: f32 = 0.95;
const SURE_BACKGROUND: f32 = 0.05;
pub(crate) const CERTAINTY_RAMP: f32 = 0.05;
const MAX_BANDS: usize = 4;
const CHANNELS: usize = 3;

/// How the low-resolution mask becomes the full-resolution matte.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RefineSettings {
    pub guide_width: usize,
    pub edge_low: f32,
    pub edge_high: f32,
    pub sure_person: f32,
    pub sure_background: f32,
}

impl Default for RefineSettings {
    fn default() -> Self {
        RefineSettings {
            guide_width: GUIDE_WIDTH,
            edge_low: MATTE_LOW,
            edge_high: MATTE_HIGH,
            sure_person: SURE_PERSON,
            sure_background: SURE_BACKGROUND,
        }
    }
}

/// Person alpha (0..255) per pixel of a `width` x `height` frame.
pub struct Matte {
    pub width: usize,
    pub height: usize,
    pub alpha: Vec<u8>,
}

impl Matte {
    /// Same matte at half resolution, for 4:2:0 chroma planes.
    pub fn halved(&self) -> Matte {
        let (width, height) = (self.width.div_ceil(2), self.height.div_ceil(2));
        let mut alpha = vec![0u8; width * height];
        for (row, line) in alpha.chunks_exact_mut(width).enumerate() {
            let (top, bottom) = (row * 2, (row * 2 + 1).min(self.height - 1));
            for (column, slot) in line.iter_mut().enumerate() {
                let (left, right) = (column * 2, (column * 2 + 1).min(self.width - 1));
                let sum: u32 = [(top, left), (top, right), (bottom, left), (bottom, right)]
                    .iter()
                    .map(|&(y, x)| u32::from(self.alpha[y * self.width + x]))
                    .sum();
                *slot = ((sum + 2) / 4) as u8;
            }
        }
        Matte {
            width,
            height,
            alpha,
        }
    }
}

/// The 4:2:0 planes of the frame the matte follows.
#[derive(Clone, Copy)]
pub struct Planes<'a> {
    pub luma: &'a [u8],
    pub luma_stride: usize,
    pub blue: &'a [u8],
    pub blue_stride: usize,
    pub red: &'a [u8],
    pub red_stride: usize,
    pub width: usize,
    pub height: usize,
}

impl<'a> Planes<'a> {
    pub fn of(buffer: &'a I420Buffer) -> Planes<'a> {
        let (luma_stride, blue_stride, red_stride) = buffer.strides();
        let (luma, blue, red) = buffer.data();
        Planes {
            luma,
            luma_stride: luma_stride as usize,
            blue,
            blue_stride: blue_stride as usize,
            red,
            red_stride: red_stride as usize,
            width: buffer.width() as usize,
            height: buffer.height() as usize,
        }
    }

    fn pixel(&self, column: usize, row: usize) -> [f32; CHANNELS] {
        let chroma = |plane: &[u8], stride: usize| {
            (f32::from(plane[row / 2 * stride + column / 2]) - 128.) * CHROMA_WEIGHT / 255.
        };
        [
            f32::from(self.luma[row * self.luma_stride + column]) / 255.,
            chroma(self.blue, self.blue_stride),
            chroma(self.red, self.red_stride),
        ]
    }
}

fn ramp(value: f32, start: f32) -> f32 {
    ((value - start) / CERTAINTY_RAMP).clamp(0., 1.)
}

fn edge_curve(value: f32, settings: &RefineSettings) -> f32 {
    smooth_step(value, settings.edge_low, settings.edge_high)
}

fn smooth_step(value: f32, low: f32, high: f32) -> f32 {
    let t = ((value - low) / (high - low)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

/// Cap the outline by how much of the surrounding area belongs to the person.
/// Matting masks are left untouched, and off-frame cells along the bottom and
/// side edges count as person so a seated subject is not trimmed there.
/// A straight edge moves inward by about one cell at 320px, while narrow spikes
/// lose support on both sides. A cap cannot grow the mask into the room.
pub fn tighten_edges(mask: &mut Mask) {
    if mask.is_empty() || mask.matte || mask.tight {
        return;
    }
    let radius = mask.width.div_ceil(160);
    let support = edge_support(&mask.values, mask.width, mask.height, radius);
    for (alpha, nearby) in mask.values.iter_mut().zip(support) {
        *alpha = alpha.min(smooth_step(nearby, 0.45, 0.95));
    }
}

fn edge_support(input: &[f32], width: usize, height: usize, radius: usize) -> Vec<f32> {
    let window = 2 * radius + 1;
    let mut across = vec![0f32; input.len()];
    let mut prefix = vec![0f32; width + 1];
    for (line, output) in input
        .chunks_exact(width)
        .zip(across.chunks_exact_mut(width))
    {
        for (index, &value) in line.iter().enumerate() {
            prefix[index + 1] = prefix[index] + value;
        }
        for (index, slot) in output.iter_mut().enumerate() {
            let low = index.saturating_sub(radius);
            let high = (index + radius + 1).min(width);
            let outside = window - (high - low);
            *slot = (prefix[high] - prefix[low] + outside as f32) / window as f32;
        }
    }
    let mut output = vec![0f32; input.len()];
    let mut sums = vec![0f32; width];
    for line in across.chunks_exact(width).take(radius.min(height)) {
        sums.iter_mut()
            .zip(line)
            .for_each(|(sum, value)| *sum += value);
    }
    for row in 0..height {
        if row + radius < height {
            sums.iter_mut()
                .zip(&across[(row + radius) * width..][..width])
                .for_each(|(sum, value)| *sum += value);
        }
        if row > radius {
            sums.iter_mut()
                .zip(&across[(row - radius - 1) * width..][..width])
                .for_each(|(sum, value)| *sum -= value);
        }
        let in_frame = (row + radius + 1).min(height) - row.saturating_sub(radius);
        let bottom_outside = (row + radius + 1).saturating_sub(height);
        let count = (in_frame + bottom_outside) as f32;
        output[row * width..][..width]
            .iter_mut()
            .zip(&sums)
            .for_each(|(slot, sum)| *slot = (sum + bottom_outside as f32) / count);
    }
    output
}

#[derive(Default)]
pub(crate) struct BoxScratch {
    across: Vec<f32>,
    prefix: Vec<f32>,
    sums: Vec<f32>,
}

/// The mean of the `2 * radius + 1` values around each index, clamped at both ends. `prefix`
/// holds the running sums. The windows away from the ends all have the same length: with one
/// divisor and no bounds check per value the compiler turns that loop into SIMD.
fn average_windows(prefix: &[f32], output: &mut [f32], radius: usize) {
    let width = output.len();
    let window = 2 * radius + 1;
    let start = radius.min(width);
    let end = width.saturating_sub(radius).max(start);
    let count = window as f32;
    for (slot, sums) in output[start..end]
        .iter_mut()
        .zip(prefix.windows(window + 1))
    {
        *slot = (sums[window] - sums[0]) / count;
    }
    for index in (0..start).chain(end..width) {
        let low = index.saturating_sub(radius);
        let high = (index + radius + 1).min(width);
        output[index] = (prefix[high] - prefix[low]) / (high - low) as f32;
    }
}

pub(crate) fn box_filter_into(
    input: &[f32],
    output: &mut [f32],
    scratch: &mut BoxScratch,
    width: usize,
    height: usize,
    radius: usize,
) {
    debug_assert_eq!(input.len(), width * height);
    debug_assert_eq!(output.len(), input.len());
    scratch.across.resize(input.len(), 0.);
    scratch.prefix.resize(width + 1, 0.);
    scratch.prefix[0] = 0.;
    for (line, across_line) in input
        .chunks_exact(width)
        .zip(scratch.across.chunks_exact_mut(width))
    {
        let mut total = 0.;
        for (slot, &value) in scratch.prefix[1..].iter_mut().zip(line) {
            total += value;
            *slot = total;
        }
        average_windows(&scratch.prefix, across_line, radius);
    }
    scratch.sums.resize(width, 0.);
    scratch.sums.fill(0.);
    for line in scratch.across.chunks_exact(width).take(radius.min(height)) {
        scratch
            .sums
            .iter_mut()
            .zip(line)
            .for_each(|(sum, value)| *sum += value);
    }
    for row in 0..height {
        if row + radius < height {
            scratch
                .sums
                .iter_mut()
                .zip(&scratch.across[(row + radius) * width..][..width])
                .for_each(|(sum, value)| *sum += value);
        }
        if row > radius {
            scratch
                .sums
                .iter_mut()
                .zip(&scratch.across[(row - radius - 1) * width..][..width])
                .for_each(|(sum, value)| *sum -= value);
        }
        let count = ((row + radius + 1).min(height) - row.saturating_sub(radius)) as f32;
        output[row * width..][..width]
            .iter_mut()
            .zip(&scratch.sums)
            .for_each(|(slot, sum)| *slot = sum / count);
    }
}

#[cfg(test)]
fn box_filter(input: &[f32], width: usize, height: usize, radius: usize) -> Vec<f32> {
    let mut output = vec![0f32; input.len()];
    let mut scratch = BoxScratch::default();
    box_filter_into(input, &mut output, &mut scratch, width, height, radius);
    output
}

#[allow(clippy::too_many_arguments)]
fn cell_means_into(
    plane: &[u8],
    stride: usize,
    subsampling: usize,
    (plane_width, plane_height): (usize, usize),
    factor: usize,
    (small_width, small_height): (usize, usize),
    columns: &mut Vec<std::ops::Range<usize>>,
    sums: &mut Vec<u32>,
    output: &mut Vec<f32>,
    transform: impl Fn(f32) -> f32,
) {
    let span = |cell: usize, limit: usize| {
        let first = (cell * factor / subsampling).min(limit - 1);
        first
            ..((cell + 1) * factor)
                .div_ceil(subsampling)
                .clamp(first + 1, limit)
    };
    columns.clear();
    columns.extend((0..small_width).map(|column| span(column, plane_width)));
    output.clear();
    output.reserve(small_width * small_height);
    sums.resize(plane_width, 0);
    for row in 0..small_height {
        let rows = span(row, plane_height);
        sums.fill(0);
        for line in rows.clone() {
            sums.iter_mut()
                .zip(&plane[line * stride..][..plane_width])
                .for_each(|(sum, &value)| *sum += u32::from(value));
        }
        for range in columns.iter() {
            let mean =
                sums[range.clone()].iter().sum::<u32>() as f32 / (rows.len() * range.len()) as f32;
            output.push(transform(mean));
        }
    }
}

#[cfg(test)]
fn small_guide(planes: &Planes, factor: usize) -> ([Vec<f32>; CHANNELS], usize, usize) {
    let mut scratch = GuideScratch::default();
    let (small_width, small_height) = scratch.fill_small_guide(planes, factor);
    (scratch.guide, small_width, small_height)
}

/// Reusable scratch buffers for computing the downscaled guide image, resampled prior mask,
/// and guided-filter linear coefficients without per-frame heap allocations.
#[derive(Default)]
pub(crate) struct GuideScratch {
    columns: Vec<std::ops::Range<usize>>,
    sums: Vec<u32>,
    guide: [Vec<f32>; CHANNELS],
    prior: Vec<f32>,
    box_scratch: BoxScratch,
    product: Vec<f32>,
    mean_guide: [Vec<f32>; CHANNELS],
    mean_person: Vec<f32>,
    mean_product: [Vec<f32>; CHANNELS],
    mean_pair: [Vec<f32>; 6],
    slope: [Vec<f32>; CHANNELS],
    raw_offset: Vec<f32>,
    smooth_slope: [Vec<f32>; CHANNELS],
    offset: Vec<f32>,
}

impl GuideScratch {
    fn fill_small_guide(&mut self, planes: &Planes, factor: usize) -> (usize, usize) {
        let small = (
            planes.width.div_ceil(factor),
            planes.height.div_ceil(factor),
        );
        let chroma = (planes.width.div_ceil(2), planes.height.div_ceil(2));
        cell_means_into(
            planes.luma,
            planes.luma_stride,
            1,
            (planes.width, planes.height),
            factor,
            small,
            &mut self.columns,
            &mut self.sums,
            &mut self.guide[0],
            |value| value / 255.,
        );
        let chroma_scale = |value: f32| (value - 128.) * CHROMA_WEIGHT / 255.;
        cell_means_into(
            planes.blue,
            planes.blue_stride,
            2,
            chroma,
            factor,
            small,
            &mut self.columns,
            &mut self.sums,
            &mut self.guide[1],
            chroma_scale,
        );
        cell_means_into(
            planes.red,
            planes.red_stride,
            2,
            chroma,
            factor,
            small,
            &mut self.columns,
            &mut self.sums,
            &mut self.guide[2],
            chroma_scale,
        );
        small
    }

    fn compute_coefficients_from_guide(&mut self, width: usize, height: usize) {
        let length = self.prior.len();
        self.product.resize(length, 0.);
        for channel in 0..CHANNELS {
            self.mean_guide[channel].resize(length, 0.);
            box_filter_into(
                &self.guide[channel],
                &mut self.mean_guide[channel],
                &mut self.box_scratch,
                width,
                height,
                FILTER_RADIUS,
            );
        }
        self.mean_person.resize(length, 0.);
        box_filter_into(
            &self.prior,
            &mut self.mean_person,
            &mut self.box_scratch,
            width,
            height,
            FILTER_RADIUS,
        );
        for channel in 0..CHANNELS {
            for ((destination, &guide_value), &person_value) in self
                .product
                .iter_mut()
                .zip(&self.guide[channel])
                .zip(&self.prior)
            {
                *destination = guide_value * person_value;
            }
            self.mean_product[channel].resize(length, 0.);
            box_filter_into(
                &self.product,
                &mut self.mean_product[channel],
                &mut self.box_scratch,
                width,
                height,
                FILTER_RADIUS,
            );
        }
        let pairs = [(0, 0), (0, 1), (0, 2), (1, 1), (1, 2), (2, 2)];
        for (pair_index, &(first, second)) in pairs.iter().enumerate() {
            for ((destination, &first_value), &second_value) in self
                .product
                .iter_mut()
                .zip(&self.guide[first])
                .zip(&self.guide[second])
            {
                *destination = first_value * second_value;
            }
            self.mean_pair[pair_index].resize(length, 0.);
            box_filter_into(
                &self.product,
                &mut self.mean_pair[pair_index],
                &mut self.box_scratch,
                width,
                height,
                FILTER_RADIUS,
            );
        }
        for slope in &mut self.slope {
            slope.resize(length, 0.);
        }
        self.raw_offset.resize(length, 0.);
        for index in 0..length {
            let mut covariance = [[0f32; CHANNELS]; CHANNELS];
            for (&(first, second), pair) in pairs.iter().zip(&self.mean_pair) {
                let value = pair[index]
                    - self.mean_guide[first][index] * self.mean_guide[second][index]
                    + if first == second { FILTER_EPSILON } else { 0. };
                covariance[first][second] = value;
                covariance[second][first] = value;
            }
            let target = std::array::from_fn(|channel| {
                self.mean_product[channel][index]
                    - self.mean_guide[channel][index] * self.mean_person[index]
            });
            let solution = solve(covariance, target);
            self.raw_offset[index] = self.mean_person[index]
                - (0..CHANNELS)
                    .map(|channel| solution[channel] * self.mean_guide[channel][index])
                    .sum::<f32>();
            for channel in 0..CHANNELS {
                self.slope[channel][index] = solution[channel];
            }
        }
        for channel in 0..CHANNELS {
            self.smooth_slope[channel].resize(length, 0.);
            box_filter_into(
                &self.slope[channel],
                &mut self.smooth_slope[channel],
                &mut self.box_scratch,
                width,
                height,
                FILTER_RADIUS,
            );
        }
        self.offset.resize(length, 0.);
        box_filter_into(
            &self.raw_offset,
            &mut self.offset,
            &mut self.box_scratch,
            width,
            height,
            FILTER_RADIUS,
        );
    }

    pub(crate) fn compute(
        &mut self,
        planes: &Planes,
        factor: usize,
        mask: &Mask,
    ) -> (usize, usize) {
        let (small_width, small_height) = self.fill_small_guide(planes, factor);
        mask.resampled_into(small_width, small_height, &mut self.prior);
        self.compute_coefficients_from_guide(small_width, small_height);
        (small_width, small_height)
    }

    pub(crate) fn prior(&self) -> &[f32] {
        &self.prior
    }

    pub(crate) fn slope(&self) -> &[Vec<f32>; CHANNELS] {
        &self.smooth_slope
    }

    pub(crate) fn offset(&self) -> &[f32] {
        &self.offset
    }
}

pub(crate) struct Coefficients {
    pub(crate) slope: [Vec<f32>; CHANNELS],
    pub(crate) offset: Vec<f32>,
    width: usize,
}

fn solve(covariance: [[f32; CHANNELS]; CHANNELS], target: [f32; CHANNELS]) -> [f32; CHANNELS] {
    let [[a, b, c], [_, d, e], [_, _, f]] = covariance;
    let cofactors = [
        [d * f - e * e, c * e - b * f, b * e - c * d],
        [c * e - b * f, a * f - c * c, b * c - a * e],
        [b * e - c * d, b * c - a * e, a * d - b * b],
    ];
    let determinant = a * cofactors[0][0] + b * cofactors[0][1] + c * cofactors[0][2];
    std::array::from_fn(|row| {
        (0..CHANNELS)
            .map(|column| cofactors[row][column] * target[column])
            .sum::<f32>()
            / determinant
    })
}

#[cfg(test)]
fn coefficients(
    guide: &[Vec<f32>; CHANNELS],
    person: &[f32],
    width: usize,
    height: usize,
) -> Coefficients {
    let mut scratch = GuideScratch::default();
    for channel in 0..CHANNELS {
        scratch.guide[channel].extend_from_slice(&guide[channel]);
    }
    scratch.prior.extend_from_slice(person);
    scratch.compute_coefficients_from_guide(width, height);
    Coefficients {
        slope: scratch.smooth_slope,
        offset: scratch.offset,
        width,
    }
}

struct Upsampler<'a> {
    settings: RefineSettings,
    coefficients: &'a Coefficients,
    prior: &'a [f32],
    planes: Planes<'a>,
    across: Axis,
    down: Axis,
}

impl Upsampler<'_> {
    fn rows(&self, alpha: &mut [u8], first_row: usize) {
        let small_width = self.coefficients.width;
        let mut lines = vec![[0f32; CHANNELS + 2]; small_width];
        for (offset, line) in alpha.chunks_exact_mut(self.planes.width).enumerate() {
            let row = first_row + offset;
            let (top, bottom, vertical) = (
                self.down.first[row] * small_width,
                self.down.second[row] * small_width,
                self.down.weight[row],
            );
            let blend = |grid: &[f32], column: usize| {
                grid[top + column] * (1. - vertical) + grid[bottom + column] * vertical
            };
            for (column, slot) in lines.iter_mut().enumerate() {
                *slot = [
                    blend(&self.coefficients.slope[0], column),
                    blend(&self.coefficients.slope[1], column),
                    blend(&self.coefficients.slope[2], column),
                    blend(&self.coefficients.offset, column),
                    blend(self.prior, column),
                ];
            }
            for (column, slot) in line.iter_mut().enumerate() {
                let (left, right, horizontal) = (
                    &lines[self.across.first[column]],
                    &lines[self.across.second[column]],
                    self.across.weight[column],
                );
                let at = |index: usize| left[index] * (1. - horizontal) + right[index] * horizontal;
                let prior = at(4);
                let (floor, ceiling) = (
                    ramp(prior, self.settings.sure_person),
                    ramp(prior, self.settings.sure_background - CERTAINTY_RAMP),
                );
                if floor >= 1. || ceiling <= 0. {
                    *slot = if floor >= 1. { u8::MAX } else { 0 };
                    continue;
                }
                let guide = self.planes.pixel(column, row);
                let person = at(0) * guide[0] + at(1) * guide[1] + at(2) * guide[2] + at(3);
                *slot =
                    (edge_curve(person, &self.settings).max(floor).min(ceiling) * 255. + 0.5) as u8;
            }
        }
    }
}

pub(crate) fn guide_factor(width: usize, settings: &RefineSettings) -> usize {
    (width / settings.guide_width).max(1)
}

/// Snaps the low-resolution `mask` to the colour edges of the full-resolution frame with a fast colour guided filter.
pub fn refine(mask: &Mask, planes: Planes) -> Matte {
    refine_with(mask, planes, RefineSettings::default())
}

pub fn refine_with(mask: &Mask, planes: Planes, settings: RefineSettings) -> Matte {
    let (width, height) = (planes.width, planes.height);
    if mask.matte {
        return upscaled(mask, width, height);
    }
    let mut scratch = GuideScratch::default();
    let (small_width, small_height) =
        scratch.compute(&planes, guide_factor(width, &settings), mask);
    let prior = scratch.prior;
    let coefficients = Coefficients {
        slope: scratch.smooth_slope,
        offset: scratch.offset,
        width: small_width,
    };
    let upsampler = Upsampler {
        settings,
        coefficients: &coefficients,
        prior: &prior,
        planes,
        across: axis(width, small_width),
        down: axis(height, small_height),
    };
    let mut alpha = vec![0u8; width * height];
    let bands = crate::blur_pool::parallelism().min(MAX_BANDS);
    let rows_per_band = height.div_ceil(bands);
    crate::blur_pool::scope(|scope| {
        for (index, band) in alpha.chunks_mut(rows_per_band * width).enumerate() {
            let upsampler = &upsampler;
            scope.spawn(move || upsampler.rows(band, index * rows_per_band));
        }
    });
    Matte {
        width,
        height,
        alpha,
    }
}

/// A matting model's alpha already follows hair and edges; bilinear scaling keeps it, a guided filter only costs time.
fn upscaled(mask: &Mask, width: usize, height: usize) -> Matte {
    let (across, down) = (axis(width, mask.width), axis(height, mask.height));
    let mut alpha = vec![0u8; width * height];
    let bands = crate::blur_pool::parallelism().min(MAX_BANDS);
    let rows_per_band = height.div_ceil(bands);
    crate::blur_pool::scope(|scope| {
        for (index, band) in alpha.chunks_mut(rows_per_band * width).enumerate() {
            let (across, down) = (&across, &down);
            scope.spawn(move || {
                for (offset, line) in band.chunks_exact_mut(width).enumerate() {
                    let row = index * rows_per_band + offset;
                    let (top, bottom, vertical) = (
                        down.first[row] * mask.width,
                        down.second[row] * mask.width,
                        down.weight[row],
                    );
                    for (column, slot) in line.iter_mut().enumerate() {
                        let (left, right, horizontal) = (
                            across.first[column],
                            across.second[column],
                            across.weight[column],
                        );
                        let upper = mask.values[top + left] * (1. - horizontal)
                            + mask.values[top + right] * horizontal;
                        let lower = mask.values[bottom + left] * (1. - horizontal)
                            + mask.values[bottom + right] * horizontal;
                        *slot = ((upper * (1. - vertical) + lower * vertical) * 255. + 0.5) as u8;
                    }
                }
            });
        }
    });
    Matte {
        width,
        height,
        alpha,
    }
}

pub fn refine_rgba(mask: &Mask, rgba: &[u8], width: usize, height: usize) -> Matte {
    refine(
        mask,
        Planes::of(&i420_from_rgba(rgba, width as u32, height as u32)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASK_WIDTH: usize = 256;
    const MASK_HEIGHT: usize = 144;
    const WIDTH: usize = 1280;
    const HEIGHT: usize = 720;
    const LEFT: usize = 403;
    const RIGHT: usize = 877;
    const TOP: usize = 161;
    const BOTTOM: usize = 598;
    const BLOCK: usize = 3;

    fn frame(width: usize, height: usize, luma: impl Fn(usize, usize) -> u8) -> I420Buffer {
        let mut buffer = I420Buffer::new(width as u32, height as u32);
        let stride = buffer.strides().0 as usize;
        let (plane_y, plane_u, plane_v) = buffer.data_mut();
        for row in 0..height {
            for column in 0..width {
                plane_y[row * stride + column] = luma(column, row);
            }
        }
        plane_u.fill(128);
        plane_v.fill(128);
        buffer
    }

    fn square_frame() -> I420Buffer {
        frame(WIDTH, HEIGHT, |column, row| {
            if (LEFT..RIGHT).contains(&column) && (TOP..BOTTOM).contains(&row) {
                200
            } else {
                50
            }
        })
    }

    fn blocky_mask() -> Mask {
        let values = (0..MASK_WIDTH * MASK_HEIGHT)
            .map(|index| {
                let (block_column, block_row) = (
                    (index % MASK_WIDTH) / BLOCK * BLOCK,
                    (index / MASK_WIDTH) / BLOCK * BLOCK,
                );
                let center_x =
                    (block_column as f32 + BLOCK as f32 / 2.) * WIDTH as f32 / MASK_WIDTH as f32;
                let center_y =
                    (block_row as f32 + BLOCK as f32 / 2.) * HEIGHT as f32 / MASK_HEIGHT as f32;
                let inside = (LEFT as f32..RIGHT as f32).contains(&center_x)
                    && (TOP as f32..BOTTOM as f32).contains(&center_y);
                if inside { 0.9 } else { 0.1 }
            })
            .collect();
        Mask::new(MASK_WIDTH, MASK_HEIGHT, values)
    }

    fn crossing(values: impl Iterator<Item = u8>) -> Vec<usize> {
        let values: Vec<u8> = values.collect();
        values
            .windows(2)
            .enumerate()
            .filter(|(_, pair)| (pair[0] < 128) != (pair[1] < 128))
            .map(|(index, _)| index + 1)
            .collect()
    }

    #[test]
    fn a_blocky_mask_snaps_to_the_sharp_edge_of_the_frame() {
        let matte = refine(&blocky_mask(), Planes::of(&square_frame()));
        for row in [TOP + 40, HEIGHT / 2, BOTTOM - 40] {
            let edges = crossing(matte.alpha[row * WIDTH..][..WIDTH].iter().copied());
            assert_eq!(edges.len(), 2, "row {row}: {edges:?}");
            assert!(
                edges[0].abs_diff(LEFT) <= 2 && edges[1].abs_diff(RIGHT) <= 2,
                "row {row}: {edges:?}"
            );
        }
        for column in [LEFT + 40, WIDTH / 2, RIGHT - 40] {
            let edges = crossing((0..HEIGHT).map(|row| matte.alpha[row * WIDTH + column]));
            assert!(
                edges.len() == 2 && edges[0].abs_diff(TOP) <= 2 && edges[1].abs_diff(BOTTOM) <= 2,
                "column {column}: {edges:?}"
            );
        }
    }

    #[test]
    fn a_colour_edge_without_a_brightness_step_still_guides_the_matte() {
        let mut colour = frame(WIDTH, HEIGHT, |_, _| 120);
        let stride = colour.strides().1 as usize;
        let blue = colour.data_mut().1;
        for row in 0..HEIGHT / 2 {
            for column in 0..WIDTH / 2 {
                let inside =
                    (LEFT / 2..RIGHT / 2).contains(&column) && (TOP / 2..BOTTOM / 2).contains(&row);
                blue[row * stride + column] = if inside { 170 } else { 90 };
            }
        }
        let matte = refine(&blocky_mask(), Planes::of(&colour));
        let edges = crossing(matte.alpha[HEIGHT / 2 * WIDTH..][..WIDTH].iter().copied());
        assert!(
            edges.len() == 2 && edges[0].abs_diff(LEFT) <= 2 && edges[1].abs_diff(RIGHT) <= 2,
            "{edges:?}"
        );
    }

    #[test]
    fn no_background_shows_outside_the_true_edge() {
        let matte = refine(&blocky_mask(), Planes::of(&square_frame()));
        let line = &matte.alpha[HEIGHT / 2 * WIDTH..][..WIDTH];
        assert!(
            line[..LEFT - 1]
                .iter()
                .chain(&line[RIGHT + 1..])
                .all(|&alpha| alpha == 0),
            "{:?} {:?}",
            &line[LEFT - 8..LEFT + 2],
            &line[RIGHT - 2..RIGHT + 8]
        );
        assert!(
            line[LEFT + 1..RIGHT - 1].iter().all(|&alpha| alpha > 128),
            "{:?}",
            &line[RIGHT - 16..RIGHT]
        );
    }

    #[test]
    fn flat_regions_keep_the_mask_and_halving_averages() {
        let flat = frame(64, 36, |_, _| 120);
        let everyone = refine(
            &Mask::filled(MASK_WIDTH, MASK_HEIGHT, 1.),
            Planes::of(&flat),
        );
        assert!(everyone.alpha.iter().all(|&alpha| alpha == 255));
        let nobody = refine(
            &Mask::filled(MASK_WIDTH, MASK_HEIGHT, 0.),
            Planes::of(&flat),
        );
        assert!(nobody.alpha.iter().all(|&alpha| alpha == 0));
        let step = Mask::new(2, 1, vec![0., 1.]).into_matte();
        let upscaled = refine(&step, Planes::of(&frame(4, 2, |_, _| 120)));
        assert_eq!(&upscaled.alpha[..4], &[0, 64, 191, 255]);
        let halved = Matte {
            width: 3,
            height: 2,
            alpha: vec![0, 255, 255, 0, 255, 255],
        }
        .halved();
        assert_eq!(
            (halved.width, halved.height, halved.alpha),
            (2, 1, vec![128, 255])
        );
    }

    #[test]
    fn background_edges_reject_thin_spikes_but_keep_a_soft_shoulder() {
        let mut mask = Mask::from_fn(320, 192, |x, _| if x < 0.5 { 1. } else { 0. });
        for row in 95..97 {
            mask.values[row * 320 + 160..row * 320 + 168].fill(1.);
        }
        let original = mask.clone();
        tighten_edges(&mut mask);
        assert_eq!(mask.values[96 * 320 + 165], 0., "spike outside the sleeve");
        let edge = &mask.values[60 * 320..][..320];
        assert_eq!(edge[0], 1., "no border along the frame");
        assert_eq!(edge[157], 1.);
        assert!(edge[158] > 0.5 && edge[158] < 1.);
        assert!(edge[159] > 0. && edge[159] < 0.5);
        assert!(
            mask.values
                .iter()
                .zip(original.values)
                .all(|(&a, b)| a <= b)
        );
    }

    /// The camera of Windows delivers 448 cells across. Our filter closed the gap, because the
    /// arm and the wall have the same brightness.
    #[test]
    fn a_finished_mask_keeps_a_narrow_gap_beside_an_arm() {
        let gap = 600..612;
        let mask = Mask::from_fn(448, 256, |x, _| {
            f32::from(!gap.contains(&((x * WIDTH as f32) as usize)))
        });
        let alpha = |mask: &Mask| {
            let matte = refine(mask, Planes::of(&frame(WIDTH, HEIGHT, |_, _| 100)));
            matte.alpha[HEIGHT / 2 * WIDTH + 606]
        };
        assert!(alpha(&mask) > 200, "{}", alpha(&mask));
        let finished = mask.into_matte();
        assert!(alpha(&finished) < 60, "{}", alpha(&finished));
    }

    #[test]
    fn tighten_edges_leaves_matting_masks_untouched() {
        let mut mask = Mask::from_fn(320, 192, |x, _| if x < 0.5 { 1. } else { 0. }).into_matte();
        for row in 95..97 {
            mask.values[row * 320 + 160..row * 320 + 168].fill(1.);
        }
        let original = mask.clone();
        tighten_edges(&mut mask);
        assert_eq!(mask.values, original.values);
    }

    #[test]
    fn tighten_edges_keeps_a_person_touching_the_bottom_and_side_edges() {
        let width = 320usize;
        let height = 192usize;
        let mut values = vec![0f32; width * height];
        for row in 0..height {
            for column in 0..width {
                let bottom_strip = row >= 190 && (100..220).contains(&column);
                let top_strip = row < 2 && (100..220).contains(&column);
                let left_strip = column < 2 && (60..120).contains(&row);
                let right_strip = column >= 318 && (60..120).contains(&row);
                if bottom_strip || top_strip || left_strip || right_strip {
                    values[row * width + column] = 1.;
                }
            }
        }
        let original = values.clone();
        let mut mask = Mask::new(width, height, values);
        tighten_edges(&mut mask);
        assert!(mask.values[191 * width + 160] > 0.7, "bottom edge support");
        assert!(mask.values[90 * width] > 0.7, "left edge support");
        assert!(mask.values[90 * width + 319] > 0.7, "right edge support");
        assert!(
            mask.values[160] < 0.5,
            "top edge remains clamped and attenuates thin strip"
        );
        assert!(
            mask.values
                .iter()
                .zip(original)
                .all(|(&after, before)| after <= before)
        );
    }

    #[test]
    fn the_box_filter_equals_the_plain_mean_of_each_window() {
        // Widths below, at and above one window, a radius above the width, and radius 0.
        for (width, height, radius) in [
            (3, 2, 5),
            (3, 2, 2),
            (5, 5, 2),
            (6, 4, 2),
            (23, 9, 4),
            (7, 3, 0),
        ] {
            let input: Vec<f32> = (0..width * height)
                .map(|i| ((i * 37) % 101) as f32)
                .collect();
            let filtered = box_filter(&input, width, height, radius);
            for row in 0..height {
                for column in 0..width {
                    let rows = row.saturating_sub(radius)..(row + radius + 1).min(height);
                    let columns = column.saturating_sub(radius)..(column + radius + 1).min(width);
                    let count = (rows.len() * columns.len()) as f32;
                    let sum: f32 = rows
                        .flat_map(|y| columns.clone().map(move |x| (y, x)))
                        .map(|(y, x)| input[y * width + x])
                        .sum();
                    let found = filtered[row * width + column];
                    assert!(
                        (found - sum / count).abs() < 1e-3,
                        "{width}x{height} radius {radius} at {column},{row}: {found}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_box_filter_averages_clamped_windows() {
        let filtered = box_filter(&[0., 3., 6., 9.], 4, 1, 1);
        assert_eq!(filtered, vec![1.5, 3., 6., 7.5]);
        let tall = box_filter(&[0., 3., 6., 9.], 1, 4, 1);
        assert_eq!(tall, vec![1.5, 3., 6., 7.5]);
    }

    #[test]
    fn guide_scratch_matches_fresh_computation_and_reuses_buffers() {
        let mut frame = I420Buffer::new(320, 180);
        let (y, u, v) = frame.data_mut();
        for (index, pixel) in y.iter_mut().enumerate() {
            *pixel = ((index * 13 + 7) % 256) as u8;
        }
        for (index, pixel) in u.iter_mut().enumerate() {
            *pixel = ((index * 5 + 90) % 256) as u8;
        }
        for (index, pixel) in v.iter_mut().enumerate() {
            *pixel = ((index * 7 + 140) % 256) as u8;
        }
        let mask_values: Vec<f32> = (0..64 * 36)
            .map(|index| ((index % 17) as f32) / 16.)
            .collect();
        let mask = Mask::new(64, 36, mask_values);
        let planes = Planes::of(&frame);
        let factor = guide_factor(320, &RefineSettings::default());

        let (guide, small_width, small_height) = small_guide(&planes, factor);
        let expected_prior = mask.resampled(small_width, small_height);
        let expected_coeff = coefficients(&guide, &expected_prior, small_width, small_height);

        let mut scratch = GuideScratch::default();
        let (got_w, got_h) = scratch.compute(&planes, factor, &mask);
        assert_eq!((got_w, got_h), (small_width, small_height));
        assert_eq!(scratch.prior(), expected_prior.as_slice());
        assert_eq!(scratch.slope(), &expected_coeff.slope);
        assert_eq!(scratch.offset(), expected_coeff.offset.as_slice());

        let prior_ptr = scratch.prior().as_ptr();
        let offset_ptr = scratch.offset().as_ptr();
        let (got_w2, got_h2) = scratch.compute(&planes, factor, &mask);
        assert_eq!((got_w2, got_h2), (small_width, small_height));
        assert_eq!(scratch.prior().as_ptr(), prior_ptr);
        assert_eq!(scratch.offset().as_ptr(), offset_ptr);
        assert_eq!(scratch.offset(), expected_coeff.offset.as_slice());

        // Shrink to an odd resolution and grow back: no stale tail or stride mismatch.
        let mut smaller = I420Buffer::new(161, 91);
        let (sy, su, sv) = smaller.data_mut();
        for (index, pixel) in sy.iter_mut().enumerate() {
            *pixel = ((index * 11 + 3) % 256) as u8;
        }
        su.fill(120);
        sv.fill(136);
        let small_planes = Planes::of(&smaller);
        let small_factor = guide_factor(161, &RefineSettings::default());
        let (exp_guide_s, exp_ws, exp_hs) = small_guide(&small_planes, small_factor);
        let exp_prior_s = mask.resampled(exp_ws, exp_hs);
        let exp_coeff_s = coefficients(&exp_guide_s, &exp_prior_s, exp_ws, exp_hs);

        let (got_ws, got_hs) = scratch.compute(&small_planes, small_factor, &mask);
        assert_eq!((got_ws, got_hs), (exp_ws, exp_hs));
        assert_eq!(scratch.prior(), exp_prior_s.as_slice());
        assert_eq!(scratch.slope(), &exp_coeff_s.slope);
        assert_eq!(scratch.offset(), exp_coeff_s.offset.as_slice());

        let (got_w3, got_h3) = scratch.compute(&planes, factor, &mask);
        assert_eq!((got_w3, got_h3), (small_width, small_height));
        assert_eq!(scratch.prior(), expected_prior.as_slice());
        assert_eq!(scratch.offset(), expected_coeff.offset.as_slice());
    }
}
