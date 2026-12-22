//! Offline clip replay metrics for camera background effects (`#1334`, Step 1).
//!
//! Scores consecutive alpha stability (p1/p5 IoU), transient dropout events,
//! torso coverage, halo outside the labelled person region, mask age, inference
//! errors / cleared masks, per-step timings, and CPU-vs-GPU output parity.

use std::collections::VecDeque;

use libwebrtc::video_frame::I420Buffer;
use serde::{Deserialize, Serialize};

const DROPOUT_START_THRESHOLD: f64 = 0.05;
const DROPOUT_EVENT_THRESHOLD: f64 = 0.20;
const DROPOUT_WINDOW_MS: u64 = 500;
const HEALTHY_AREA_EPSILON: f64 = 1e-4;
const RECOVERY_CONSECUTIVE_IOU: f64 = 0.95;

/// A rectangle in either normalized `[0, 1]` coordinates (when all four fields
/// are `<= 1.0`) or pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct BoxRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl BoxRect {
    /// Returns `(left, top, right, bottom)` in pixel indices clamped to `(width, height)`.
    pub fn to_pixel_bounds(self, width: usize, height: usize) -> (usize, usize, usize, usize) {
        let normalized = self.x <= 1.0 && self.y <= 1.0 && self.w <= 1.0 && self.h <= 1.0;
        let (scale_x, scale_y) = if normalized {
            (width as f64, height as f64)
        } else {
            (1.0, 1.0)
        };
        let left = (self.x.max(0.0) * scale_x).floor() as usize;
        let top = (self.y.max(0.0) * scale_y).floor() as usize;
        let right = ((self.x + self.w).max(0.0) * scale_x).ceil() as usize;
        let bottom = ((self.y + self.h).max(0.0) * scale_y).ceil() as usize;
        let left = left.min(width);
        let top = top.min(height);
        let right = right.max(left).min(width);
        let bottom = bottom.max(top).min(height);
        (left, top, right, bottom)
    }
}

/// Optional per-clip metadata stored in `clip.json`.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ClipMetadata {
    #[serde(default)]
    pub timestamps_ms: Vec<u64>,
    pub torso: Option<BoxRect>,
    pub person: Option<BoxRect>,
}

/// A labelled evaluation region: either a rectangle or a pixel bitmap.
#[derive(Clone, Debug)]
pub enum RegionMask {
    Box(BoxRect),
    Bitmap {
        width: usize,
        height: usize,
        inside: Vec<bool>,
    },
}

impl RegionMask {
    fn contains(&self, x: usize, y: usize, width: usize, height: usize) -> bool {
        match self {
            RegionMask::Box(rect) => {
                let (left, top, right, bottom) = rect.to_pixel_bounds(width, height);
                x >= left && x < right && y >= top && y < bottom
            }
            RegionMask::Bitmap {
                width: map_width,
                height: map_height,
                inside,
            } => {
                if *map_width == 0 || *map_height == 0 || inside.is_empty() {
                    return false;
                }
                let mx = (x * *map_width / width.max(1)).min(*map_width - 1);
                let my = (y * *map_height / height.max(1)).min(*map_height - 1);
                inside.get(my * *map_width + mx).copied().unwrap_or(false)
            }
        }
    }
}

/// One transient dropout: drop exceeding 20% that recovers within 500 ms.
/// `start_ms` marks the first `>= 5%` drop; `recovery_ms` marks full recovery.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct DropoutEvent {
    pub start_ms: u64,
    pub recovery_ms: u64,
    pub duration_ms: u64,
    pub max_drop: f64,
}

/// Per-frame timing breakdown in milliseconds.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct StepTimings {
    pub inference_ms: f64,
    pub propagate_ms: f64,
    pub refine_ms: f64,
    pub composite_ms: f64,
    pub gpu_compose_ms: Option<f64>,
}

/// Summary of CPU vs GPU composition parity across replayed frames.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
pub struct GpuParitySummary {
    pub frames: usize,
    pub max_sample_diff: u8,
    pub samples_over_one_pct: f64,
    pub passed: bool,
}

/// Aggregated offline evaluation report for a single `(clip, model)` replay.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ClipReport {
    pub clip: String,
    pub model: String,
    pub frames: usize,
    pub valid_frames: usize,
    pub consecutive_iou_p1: f64,
    pub consecutive_iou_p5: f64,
    pub dropouts: Vec<DropoutEvent>,
    pub dropout_count: usize,
    pub dropout_recovery_ms_mean: f64,
    pub dropout_recovery_ms_max: u64,
    pub torso_below_90_share: Option<f64>,
    pub torso_coverage_p5: Option<f64>,
    pub halo_mean: Option<f64>,
    pub halo_p95: Option<f64>,
    pub mask_age_mean: f64,
    pub mask_age_p95: f64,
    pub mask_age_max: u64,
    pub inference_errors: u64,
    pub cleared_mask_frames: usize,
    pub timings_mean: StepTimings,
    pub timings_p95: StepTimings,
    pub gpu_parity: Option<GpuParitySummary>,
}

/// Soft Intersection-over-Union over 8-bit alpha planes.
/// Returns `1.0` when both planes are completely empty.
pub fn soft_iou(a: &[u8], b: &[u8]) -> f64 {
    debug_assert_eq!(a.len(), b.len());
    let mut intersection = 0u64;
    let mut union = 0u64;
    for (&x, &y) in a.iter().zip(b) {
        intersection += u64::from(x.min(y));
        union += u64::from(x.max(y));
    }
    if union == 0 {
        1.0
    } else {
        intersection as f64 / union as f64
    }
}

/// Floor-indexed percentile `p` (`0.0..=100.0`) on an already sorted slice.
/// Returns `0.0` for empty slices.
pub fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let clamped = p.clamp(0.0, 100.0);
    let index = ((clamped / 100.0) * (sorted.len() - 1) as f64).floor() as usize;
    sorted[index.min(sorted.len() - 1)]
}

/// Mean alpha coverage (`0.0..=1.0`) inside `region` (`1.0` when empty).
pub fn torso_coverage(alpha: &[u8], width: usize, height: usize, region: &RegionMask) -> f64 {
    let mut sum = 0u64;
    let mut count = 0u64;
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            if region.contains(x, y, width, height) {
                sum += u64::from(alpha[row + x]);
                count += 1;
            }
        }
    }
    if count == 0 {
        1.0
    } else {
        sum as f64 / (255.0 * count as f64)
    }
}

/// Mean alpha (`0.0..=1.0`) outside `region` (`0.0` when every pixel is inside).
pub fn halo_outside(alpha: &[u8], width: usize, height: usize, region: &RegionMask) -> f64 {
    let mut sum = 0u64;
    let mut count = 0u64;
    for y in 0..height {
        let row = y * width;
        for x in 0..width {
            if !region.contains(x, y, width, height) {
                sum += u64::from(alpha[row + x]);
                count += 1;
            }
        }
    }
    if count == 0 {
        0.0
    } else {
        sum as f64 / (255.0 * count as f64)
    }
}

/// Compares Y, U, and V planes of CPU and GPU `I420Buffer` outputs.
/// Returns `(max_abs_diff, samples_over_one, total_samples)`.
pub fn compare_i420_parity(cpu: &I420Buffer, gpu: &I420Buffer) -> (u8, usize, usize) {
    let (cpu_y, cpu_u, cpu_v) = cpu.data();
    let (gpu_y, gpu_u, gpu_v) = gpu.data();
    let mut max_diff = 0u8;
    let mut over_one = 0usize;
    let mut total = 0usize;
    for (cp, gp) in [(cpu_y, gpu_y), (cpu_u, gpu_u), (cpu_v, gpu_v)] {
        for (&a, &b) in cp.iter().zip(gp) {
            let diff = a.abs_diff(b);
            max_diff = max_diff.max(diff);
            if diff > 1 {
                over_one += 1;
            }
            total += 1;
        }
    }
    (max_diff, over_one, total)
}

fn sorted_percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    percentile(&sorted, p)
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

fn median(values: impl Iterator<Item = f64>) -> f64 {
    let mut sorted: Vec<f64> = values.collect();
    if sorted.is_empty() {
        return 0.0;
    }
    sorted.sort_by(f64::total_cmp);
    sorted[sorted.len() / 2]
}

fn normalized_area(alpha: &[u8]) -> f64 {
    if alpha.is_empty() {
        return 0.0;
    }
    let sum: u64 = alpha.iter().map(|&v| u64::from(v)).sum();
    sum as f64 / (255.0 * alpha.len() as f64)
}

enum DropoutState {
    Healthy {
        window: VecDeque<(u64, f64)>,
        ref_alpha: Vec<u8>,
    },
    Dropping {
        start_ms: u64,
        first_over_20_ms: Option<u64>,
        max_drop: f64,
        ref_area: f64,
        ref_alpha: Vec<u8>,
    },
}

/// Accumulates frame-by-frame metrics for one `(clip, model)` replay.
pub struct ClipAccumulator {
    clip: String,
    model: String,
    torso_region: Option<RegionMask>,
    person_region: Option<RegionMask>,
    frames: usize,
    valid_frames: usize,
    cleared_mask_frames: usize,
    prev_alpha: Option<Vec<u8>>,
    consecutive_ious: Vec<f64>,
    dropouts: Vec<DropoutEvent>,
    dropout_state: DropoutState,
    torso_coverages: Vec<f64>,
    halos: Vec<f64>,
    mask_ages: Vec<u64>,
    inference_ms: Vec<f64>,
    propagate_ms: Vec<f64>,
    refine_ms: Vec<f64>,
    composite_ms: Vec<f64>,
    gpu_compose_ms: Vec<f64>,
    gpu_parity_frames: usize,
    gpu_parity_max_diff: u8,
    gpu_parity_over_one: usize,
    gpu_parity_total: usize,
}

impl ClipAccumulator {
    pub fn new(
        clip: impl Into<String>,
        model: impl Into<String>,
        torso_region: Option<RegionMask>,
        person_region: Option<RegionMask>,
    ) -> Self {
        ClipAccumulator {
            clip: clip.into(),
            model: model.into(),
            torso_region,
            person_region,
            frames: 0,
            valid_frames: 0,
            cleared_mask_frames: 0,
            prev_alpha: None,
            consecutive_ious: Vec::new(),
            dropouts: Vec::new(),
            dropout_state: DropoutState::Healthy {
                window: VecDeque::new(),
                ref_alpha: Vec::new(),
            },
            torso_coverages: Vec::new(),
            halos: Vec::new(),
            mask_ages: Vec::new(),
            inference_ms: Vec::new(),
            propagate_ms: Vec::new(),
            refine_ms: Vec::new(),
            composite_ms: Vec::new(),
            gpu_compose_ms: Vec::new(),
            gpu_parity_frames: 0,
            gpu_parity_max_diff: 0,
            gpu_parity_over_one: 0,
            gpu_parity_total: 0,
        }
    }

    /// Records a frame whose mask was cleared (e.g. due to an inference error).
    /// Breaks consecutive IoU continuity and cancels any in-progress dropout
    /// so inference errors are never double-counted as dropouts.
    pub fn record_cleared_mask(&mut self, _timestamp_ms: u64, mask_age: u64) {
        self.frames += 1;
        self.cleared_mask_frames += 1;
        self.mask_ages.push(mask_age);
        self.prev_alpha = None;
        self.dropout_state = DropoutState::Healthy {
            window: VecDeque::new(),
            ref_alpha: Vec::new(),
        };
    }

    /// Records a normal frame with a valid refined matte alpha plane.
    #[allow(clippy::too_many_arguments)]
    pub fn record_frame(
        &mut self,
        timestamp_ms: u64,
        alpha: &[u8],
        width: usize,
        height: usize,
        mask_age: u64,
        timings: StepTimings,
        gpu_parity: Option<(u8, usize, usize)>,
    ) {
        self.frames += 1;
        self.valid_frames += 1;
        self.mask_ages.push(mask_age);

        let consec_iou = self.prev_alpha.as_deref().and_then(|prev| {
            (prev.len() == alpha.len()).then(|| {
                let iou = soft_iou(prev, alpha);
                self.consecutive_ious.push(iou);
                iou
            })
        });

        let area = normalized_area(alpha);
        self.update_dropout_state(timestamp_ms, alpha, area, consec_iou);

        if let Some(region) = &self.torso_region {
            self.torso_coverages
                .push(torso_coverage(alpha, width, height, region));
        }
        if let Some(region) = &self.person_region {
            self.halos.push(halo_outside(alpha, width, height, region));
        }

        self.inference_ms.push(timings.inference_ms);
        self.propagate_ms.push(timings.propagate_ms);
        self.refine_ms.push(timings.refine_ms);
        self.composite_ms.push(timings.composite_ms);
        if let Some(gpu_ms) = timings.gpu_compose_ms {
            self.gpu_compose_ms.push(gpu_ms);
        }

        if let Some((max_diff, over_one, total)) = gpu_parity {
            self.gpu_parity_frames += 1;
            self.gpu_parity_max_diff = self.gpu_parity_max_diff.max(max_diff);
            self.gpu_parity_over_one += over_one;
            self.gpu_parity_total += total;
        }

        self.prev_alpha = Some(alpha.to_vec());
    }

    fn update_dropout_state(
        &mut self,
        timestamp_ms: u64,
        alpha: &[u8],
        area: f64,
        consec_iou: Option<f64>,
    ) {
        let consec_drop = consec_iou.map_or(0.0, |v| (1.0 - v).max(0.0));
        let next = match &mut self.dropout_state {
            DropoutState::Healthy { window, ref_alpha } => {
                while window
                    .front()
                    .is_some_and(|&(t, _)| timestamp_ms.saturating_sub(t) > DROPOUT_WINDOW_MS)
                {
                    if window.len() <= 1 {
                        break;
                    }
                    window.pop_front();
                }
                if ref_alpha.len() != alpha.len() {
                    window.clear();
                    window.push_back((timestamp_ms, area));
                    ref_alpha.clear();
                    ref_alpha.extend_from_slice(alpha);
                    None
                } else {
                    let ref_area = median(window.iter().map(|&(_, a)| a));
                    let rel_area_drop = if ref_area > HEALTHY_AREA_EPSILON {
                        ((ref_area - area) / ref_area).max(0.0)
                    } else {
                        0.0
                    };
                    let iou_vs_ref = soft_iou(ref_alpha, alpha);
                    let iou_drop = (1.0 - iou_vs_ref).max(0.0);
                    let drop = rel_area_drop.max(iou_drop);
                    if drop >= DROPOUT_START_THRESHOLD {
                        let peak = drop.max(consec_drop);
                        let over_20 =
                            drop > DROPOUT_EVENT_THRESHOLD || consec_drop > DROPOUT_EVENT_THRESHOLD;
                        Some(DropoutState::Dropping {
                            start_ms: timestamp_ms,
                            first_over_20_ms: over_20.then_some(timestamp_ms),
                            max_drop: peak,
                            ref_area,
                            ref_alpha: std::mem::take(ref_alpha),
                        })
                    } else {
                        window.push_back((timestamp_ms, area));
                        ref_alpha.clear();
                        ref_alpha.extend_from_slice(alpha);
                        None
                    }
                }
            }
            DropoutState::Dropping {
                start_ms,
                first_over_20_ms,
                max_drop,
                ref_area,
                ref_alpha,
            } => {
                let rel_area_drop = if *ref_area > HEALTHY_AREA_EPSILON {
                    ((*ref_area - area) / *ref_area).max(0.0)
                } else {
                    0.0
                };
                let iou_vs_ref = if ref_alpha.len() == alpha.len() {
                    soft_iou(ref_alpha, alpha)
                } else {
                    1.0
                };
                let iou_drop = (1.0 - iou_vs_ref).max(0.0);
                let drop = rel_area_drop.max(iou_drop);
                let peak = drop.max(consec_drop);
                if peak > *max_drop {
                    *max_drop = peak;
                }
                if first_over_20_ms.is_none()
                    && (drop > DROPOUT_EVENT_THRESHOLD || consec_drop > DROPOUT_EVENT_THRESHOLD)
                {
                    *first_over_20_ms = Some(timestamp_ms);
                }

                let recovered = rel_area_drop < DROPOUT_START_THRESHOLD
                    && (iou_vs_ref >= 1.0 - DROPOUT_EVENT_THRESHOLD
                        || consec_iou.is_some_and(|v| v >= RECOVERY_CONSECUTIVE_IOU));
                if recovered {
                    if let Some(over_20_ms) = *first_over_20_ms
                        && timestamp_ms.saturating_sub(over_20_ms) <= DROPOUT_WINDOW_MS
                    {
                        self.dropouts.push(DropoutEvent {
                            start_ms: *start_ms,
                            recovery_ms: timestamp_ms,
                            duration_ms: timestamp_ms.saturating_sub(*start_ms),
                            max_drop: *max_drop,
                        });
                    }
                    let mut window = VecDeque::new();
                    window.push_back((timestamp_ms, area));
                    Some(DropoutState::Healthy {
                        window,
                        ref_alpha: alpha.to_vec(),
                    })
                } else if timestamp_ms.saturating_sub(*start_ms) > DROPOUT_WINDOW_MS {
                    let mut window = VecDeque::new();
                    window.push_back((timestamp_ms, area));
                    Some(DropoutState::Healthy {
                        window,
                        ref_alpha: alpha.to_vec(),
                    })
                } else {
                    None
                }
            }
        };
        if let Some(state) = next {
            self.dropout_state = state;
        }
    }

    pub fn finish(self, inference_errors: u64) -> ClipReport {
        let dropout_count = self.dropouts.len();
        let dropout_recovery_ms_mean = if self.dropouts.is_empty() {
            0.0
        } else {
            self.dropouts
                .iter()
                .map(|d| d.duration_ms as f64)
                .sum::<f64>()
                / self.dropouts.len() as f64
        };
        let dropout_recovery_ms_max = self
            .dropouts
            .iter()
            .map(|d| d.duration_ms)
            .max()
            .unwrap_or(0);

        let (torso_below_90_share, torso_coverage_p5) = if self.torso_coverages.is_empty() {
            (None, None)
        } else {
            let below = self.torso_coverages.iter().filter(|&&c| c < 0.90).count();
            (
                Some(below as f64 / self.torso_coverages.len() as f64),
                Some(sorted_percentile(&self.torso_coverages, 5.0)),
            )
        };

        let (halo_mean, halo_p95) = if self.halos.is_empty() {
            (None, None)
        } else {
            (
                Some(mean(&self.halos)),
                Some(sorted_percentile(&self.halos, 95.0)),
            )
        };

        let age_f64: Vec<f64> = self.mask_ages.iter().map(|&a| a as f64).collect();
        let mask_age_mean = mean(&age_f64);
        let mask_age_p95 = sorted_percentile(&age_f64, 95.0);
        let mask_age_max = self.mask_ages.iter().copied().max().unwrap_or(0);

        let timings_mean = StepTimings {
            inference_ms: mean(&self.inference_ms),
            propagate_ms: mean(&self.propagate_ms),
            refine_ms: mean(&self.refine_ms),
            composite_ms: mean(&self.composite_ms),
            gpu_compose_ms: (!self.gpu_compose_ms.is_empty()).then(|| mean(&self.gpu_compose_ms)),
        };
        let timings_p95 = StepTimings {
            inference_ms: sorted_percentile(&self.inference_ms, 95.0),
            propagate_ms: sorted_percentile(&self.propagate_ms, 95.0),
            refine_ms: sorted_percentile(&self.refine_ms, 95.0),
            composite_ms: sorted_percentile(&self.composite_ms, 95.0),
            gpu_compose_ms: (!self.gpu_compose_ms.is_empty())
                .then(|| sorted_percentile(&self.gpu_compose_ms, 95.0)),
        };

        let gpu_parity = (self.gpu_parity_frames > 0).then(|| {
            let pct = if self.gpu_parity_total == 0 {
                0.0
            } else {
                self.gpu_parity_over_one as f64 * 100.0 / self.gpu_parity_total as f64
            };
            let passed = self.gpu_parity_max_diff <= 3
                && self.gpu_parity_over_one * 1000 <= self.gpu_parity_total;
            GpuParitySummary {
                frames: self.gpu_parity_frames,
                max_sample_diff: self.gpu_parity_max_diff,
                samples_over_one_pct: pct,
                passed,
            }
        });

        ClipReport {
            clip: self.clip,
            model: self.model,
            frames: self.frames,
            valid_frames: self.valid_frames,
            consecutive_iou_p1: sorted_percentile(&self.consecutive_ious, 1.0),
            consecutive_iou_p5: sorted_percentile(&self.consecutive_ious, 5.0),
            dropouts: self.dropouts,
            dropout_count,
            dropout_recovery_ms_mean,
            dropout_recovery_ms_max,
            torso_below_90_share,
            torso_coverage_p5,
            halo_mean,
            halo_p95,
            mask_age_mean,
            mask_age_p95,
            mask_age_max,
            inference_errors,
            cleared_mask_frames: self.cleared_mask_frames,
            timings_mean,
            timings_p95,
            gpu_parity,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill_fraction(total: usize, active: usize) -> Vec<u8> {
        let mut alpha = vec![0u8; total];
        for slot in alpha.iter_mut().take(active) {
            *slot = 255;
        }
        alpha
    }

    #[test]
    fn soft_iou_handles_identical_partial_and_empty_masks() {
        assert_eq!(soft_iou(&[0, 0, 0], &[0, 0, 0]), 1.0);
        assert_eq!(soft_iou(&[255, 0, 128], &[255, 0, 128]), 1.0);
        assert!((soft_iou(&[255, 255, 0, 0], &[255, 0, 255, 0]) - (1.0 / 3.0)).abs() < 1e-6);
        assert_eq!(soft_iou(&[255, 0], &[0, 255]), 0.0);
    }

    #[test]
    fn percentile_returns_p1_and_p5_accurately() {
        assert_eq!(percentile(&[], 5.0), 0.0);
        let values: Vec<f64> = (0..=100).map(|v| v as f64).collect();
        assert_eq!(percentile(&values, 1.0), 1.0);
        assert_eq!(percentile(&values, 5.0), 5.0);
        assert_eq!(percentile(&values, 95.0), 95.0);
        assert_eq!(percentile(&values, 100.0), 100.0);
    }

    #[test]
    fn dropout_detects_over_20pct_drop_recovering_within_500ms_and_measures_from_5pct() {
        let mut acc = ClipAccumulator::new("clip", "mediapipe", None, None);
        let t = StepTimings::default();
        let full = fill_fraction(100, 100);
        let dip_10 = fill_fraction(100, 90);
        let dip_30 = fill_fraction(100, 70);
        acc.record_frame(0, &full, 10, 10, 0, t, None);
        acc.record_frame(33, &dip_10, 10, 10, 0, t, None);
        acc.record_frame(66, &dip_30, 10, 10, 0, t, None);
        acc.record_frame(166, &full, 10, 10, 0, t, None);
        let report = acc.finish(0);
        assert_eq!(report.dropout_count, 1);
        assert_eq!(report.dropouts[0].start_ms, 33);
        assert_eq!(report.dropouts[0].recovery_ms, 166);
        assert_eq!(report.dropouts[0].duration_ms, 133);
        assert!((report.dropouts[0].max_drop - 0.30).abs() < 1e-6);
    }

    #[test]
    fn sustained_departure_beyond_500ms_is_not_a_dropout() {
        let mut acc = ClipAccumulator::new("clip", "mediapipe", None, None);
        let t = StepTimings::default();
        let full = fill_fraction(100, 100);
        let gone = fill_fraction(100, 50);
        acc.record_frame(0, &full, 10, 10, 0, t, None);
        acc.record_frame(33, &gone, 10, 10, 0, t, None);
        acc.record_frame(600, &gone, 10, 10, 0, t, None);
        acc.record_frame(633, &full, 10, 10, 0, t, None);
        let report = acc.finish(0);
        assert_eq!(report.dropout_count, 0);
    }

    #[test]
    fn inference_errors_are_counted_separately_from_dropouts() {
        let mut acc = ClipAccumulator::new("clip", "mediapipe", None, None);
        let t = StepTimings::default();
        let full = fill_fraction(100, 100);
        acc.record_frame(0, &full, 10, 10, 0, t, None);
        acc.record_cleared_mask(33, 1);
        acc.record_frame(66, &full, 10, 10, 0, t, None);
        let report = acc.finish(1);
        assert_eq!(report.dropout_count, 0);
        assert_eq!(report.cleared_mask_frames, 1);
        assert_eq!(report.inference_errors, 1);
        assert_eq!(report.valid_frames, 2);
        assert_eq!(report.frames, 3);
    }

    #[test]
    fn torso_coverage_and_halo_score_box_and_bitmap_regions() {
        // 10x10 frame where only the center 4x4 box (x=3..7, y=3..7) is inside.
        let rect = BoxRect {
            x: 0.3,
            y: 0.3,
            w: 0.4,
            h: 0.4,
        };
        let box_region = RegionMask::Box(rect);
        let mut alpha = vec![0u8; 100];
        for y in 3..7 {
            for x in 3..7 {
                alpha[y * 10 + x] = 255;
            }
        }
        // Add one halo pixel outside the region.
        alpha[0] = 255;
        assert!((torso_coverage(&alpha, 10, 10, &box_region) - 1.0).abs() < 1e-6);
        assert!((halo_outside(&alpha, 10, 10, &box_region) - (1.0 / 84.0)).abs() < 1e-6);

        let mut inside = vec![false; 100];
        for y in 3..7 {
            for x in 3..7 {
                inside[y * 10 + x] = true;
            }
        }
        let bitmap = RegionMask::Bitmap {
            width: 10,
            height: 10,
            inside,
        };
        assert!((torso_coverage(&alpha, 10, 10, &bitmap) - 1.0).abs() < 1e-6);
        assert!((halo_outside(&alpha, 10, 10, &bitmap) - (1.0 / 84.0)).abs() < 1e-6);
    }

    #[test]
    fn gpu_parity_matches_assert_close_threshold() {
        let mut cpu = I420Buffer::new(16, 16);
        let mut gpu = I420Buffer::new(16, 16);
        let (cy, cu, cv) = cpu.data_mut();
        cy.fill(100);
        cu.fill(128);
        cv.fill(128);
        let (gy, gu, gv) = gpu.data_mut();
        gy.fill(100);
        gu.fill(128);
        gv.fill(128);
        assert_eq!(compare_i420_parity(&cpu, &gpu).0, 0);

        gpu.data_mut().0[0] = 103;
        let (max_diff, over_one, total) = compare_i420_parity(&cpu, &gpu);
        assert_eq!(max_diff, 3);
        assert_eq!(over_one, 1);
        assert_eq!(total, 16 * 16 + 8 * 8 * 2);

        let mut acc = ClipAccumulator::new("clip", "mediapipe", None, None);
        let full = fill_fraction(16 * 16, 16 * 16);
        acc.record_frame(
            0,
            &full,
            16,
            16,
            0,
            StepTimings::default(),
            Some((max_diff, over_one, total)),
        );
        let report = acc.finish(0);
        assert!(!report.gpu_parity.unwrap().passed);

        let mut acc_pass = ClipAccumulator::new("clip", "mediapipe", None, None);
        acc_pass.record_frame(
            0,
            &full,
            16,
            16,
            0,
            StepTimings::default(),
            Some((2, 0, total)),
        );
        assert!(acc_pass.finish(0).gpu_parity.unwrap().passed);
    }
}
