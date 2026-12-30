/// 200 ms RMS audio level that must be exceeded to start the speaking indicator (~`-28 dBFS`).
pub const SPEAKING_THRESHOLD: f32 = 0.04;
/// Lower threshold that must be exceeded to keep an already-active speaking indicator lit
/// (Schmitt-trigger hysteresis, ~`-34 dBFS`), preventing chatter around [`SPEAKING_THRESHOLD`].
pub const SPEAKING_SUSTAIN_THRESHOLD: f32 = 0.02;
/// Level above which speech activates immediately on the first tick (~`-20 dBFS`),
/// skipping attack debounce so clear speech has no extra latency.
pub const SPEAKING_INSTANT_THRESHOLD: f32 = 0.10;
/// Consecutive ticks above [`SPEAKING_THRESHOLD`] required before borderline levels
/// (between [`SPEAKING_THRESHOLD`] and [`SPEAKING_INSTANT_THRESHOLD`]) light up the ring.
/// At the 200 ms stats cadence this filters single-tick clicks, breaths, and noise puffs.
pub const SPEAKING_ATTACK_TICKS: u32 = 2;
/// Ticks the indicator stays lit after audio drops to or below [`SPEAKING_SUSTAIN_THRESHOLD`]
/// (`800 ms` at the 200 ms stats cadence).
pub const SPEAKING_HOLD_TICKS: u32 = 4;

/// Stateful speaking indicator detector with Schmitt-trigger hysteresis, borderline
/// attack debounce, and release hold.
#[derive(Debug, Clone)]
pub struct SpeakingDetector {
    start_threshold: f32,
    sustain_threshold: f32,
    instant_threshold: f32,
    attack_ticks: u32,
    hold_ticks: u32,
    active: bool,
    attack_count: u32,
    remaining: u32,
}

impl Default for SpeakingDetector {
    fn default() -> Self {
        SpeakingDetector::with_hysteresis(
            SPEAKING_THRESHOLD,
            SPEAKING_SUSTAIN_THRESHOLD,
            SPEAKING_INSTANT_THRESHOLD,
            SPEAKING_ATTACK_TICKS,
            SPEAKING_HOLD_TICKS,
        )
    }
}

impl SpeakingDetector {
    /// Creates a single-threshold detector with immediate activation (`attack_ticks = 1`)
    /// and a release hold of `hold_ticks`.
    pub fn new(threshold: f32, hold_ticks: u32) -> Self {
        SpeakingDetector::with_hysteresis(threshold, threshold, threshold, 1, hold_ticks)
    }

    /// Creates a detector with separate start, sustain, and instant-activation thresholds.
    ///
    /// Thresholds are normalized to maintain `0.0 <= sustain <= start <= instant`:
    /// non-finite `start_threshold` falls back to [`SPEAKING_THRESHOLD`], non-finite
    /// `sustain_threshold` falls back to `start_threshold`, `NaN` `instant_threshold`
    /// disables instant bypass (`f32::INFINITY`), and `attack_ticks` is clamped to `>= 1`.
    pub fn with_hysteresis(
        start_threshold: f32,
        sustain_threshold: f32,
        instant_threshold: f32,
        attack_ticks: u32,
        hold_ticks: u32,
    ) -> Self {
        let start_threshold = if start_threshold.is_finite() {
            start_threshold.max(0.0)
        } else {
            SPEAKING_THRESHOLD
        };
        let sustain_threshold = if sustain_threshold.is_finite() {
            sustain_threshold.clamp(0.0, start_threshold)
        } else {
            start_threshold
        };
        let instant_threshold = if instant_threshold.is_nan() {
            f32::INFINITY
        } else {
            instant_threshold.max(start_threshold)
        };
        SpeakingDetector {
            start_threshold,
            sustain_threshold,
            instant_threshold,
            attack_ticks: attack_ticks.max(1),
            hold_ticks,
            active: false,
            attack_count: 0,
            remaining: 0,
        }
    }

    /// Feeds one audio level sample (`0.0..=1.0`, non-finite treated as `0.0`) and
    /// returns whether the speaking indicator should be lit.
    pub fn update(&mut self, level: f32) -> bool {
        let level = if level.is_finite() { level } else { 0.0 };
        if self.active {
            if level > self.sustain_threshold {
                self.remaining = self.hold_ticks;
                return true;
            }
            if self.remaining > 0 {
                self.remaining -= 1;
                return true;
            }
            self.active = false;
            return false;
        }

        if level > self.instant_threshold {
            self.active = true;
            self.attack_count = 0;
            self.remaining = self.hold_ticks;
            return true;
        }
        if level > self.start_threshold {
            self.attack_count = self.attack_count.saturating_add(1);
            if self.attack_count >= self.attack_ticks {
                self.active = true;
                self.attack_count = 0;
                self.remaining = self.hold_ticks;
                return true;
            }
            return false;
        }
        self.attack_count = 0;
        false
    }

    /// Clears active state, pending attack count, and remaining hold ticks.
    pub fn reset(&mut self) {
        self.active = false;
        self.attack_count = 0;
        self.remaining = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_above_the_threshold_is_speaking() {
        let mut detector = SpeakingDetector::new(0.05, 0);
        assert!(!detector.update(0.05));
        assert!(detector.update(0.06));
        assert!(!detector.update(0.0));
    }

    #[test]
    fn hold_keeps_the_ring_through_short_pauses() {
        let mut detector = SpeakingDetector::new(0.05, 2);
        assert!(detector.update(0.5));
        assert!(detector.update(0.0));
        assert!(detector.update(0.0));
        assert!(!detector.update(0.0));
        assert!(detector.update(0.5));
    }

    #[test]
    fn reset_clears_the_hold() {
        let mut detector = SpeakingDetector::new(0.05, 3);
        detector.update(0.5);
        detector.reset();
        assert!(!detector.update(0.0));
    }

    #[test]
    fn ambient_noise_below_start_threshold_never_triggers() {
        let mut detector = SpeakingDetector::default();
        for level in [0.0, 0.01, 0.025, 0.039, 0.04, 0.03, 0.02] {
            assert!(
                !detector.update(level),
                "ambient level {level} should not trigger speaking"
            );
        }
    }

    #[test]
    fn single_borderline_spike_is_filtered_by_attack_debounce() {
        let mut detector = SpeakingDetector::default();
        assert!(!detector.update(0.06));
        assert!(!detector.update(0.01));
        assert!(!detector.update(0.08));
        assert!(!detector.update(0.03));
    }

    #[test]
    fn sustained_borderline_speech_activates_and_uses_hysteresis_and_hold() {
        let mut detector = SpeakingDetector::default();
        // Borderline speech needs SPEAKING_ATTACK_TICKS (2) consecutive ticks to start.
        assert!(!detector.update(0.06));
        assert!(detector.update(0.05));
        // Once active, softer syllables above sustain_threshold (0.02) keep it lit
        // and refresh the hold window without flickering.
        assert!(detector.update(0.025));
        assert!(detector.update(0.025));
        // Silence holds for SPEAKING_HOLD_TICKS (4) ticks, then turns off on the 5th.
        for _ in 0..SPEAKING_HOLD_TICKS {
            assert!(detector.update(0.0));
        }
        assert!(!detector.update(0.0));
    }

    #[test]
    fn clear_speech_activates_on_the_first_tick() {
        let mut detector = SpeakingDetector::default();
        assert!(detector.update(0.15));
    }

    #[test]
    fn exact_sustain_and_instant_boundaries_use_strict_inequality() {
        let mut detector = SpeakingDetector::default();
        // Exact instant_threshold (0.10) does not bypass attack debounce.
        assert!(!detector.update(SPEAKING_INSTANT_THRESHOLD));
        assert!(detector.update(SPEAKING_INSTANT_THRESHOLD));
        // Exact sustain_threshold (0.02) does not refresh hold; it counts down and turns off.
        for _ in 0..SPEAKING_HOLD_TICKS {
            assert!(detector.update(SPEAKING_SUSTAIN_THRESHOLD));
        }
        assert!(!detector.update(SPEAKING_SUSTAIN_THRESHOLD));
    }

    #[test]
    fn hold_window_can_be_rescued_on_the_final_tick() {
        let mut detector = SpeakingDetector::default();
        assert!(detector.update(0.2));
        for _ in 0..SPEAKING_HOLD_TICKS {
            assert!(detector.update(0.0));
        }
        // Soft speech right before expiry refreshes the full hold window.
        assert!(detector.update(0.025));
        for _ in 0..SPEAKING_HOLD_TICKS {
            assert!(detector.update(0.0));
        }
        assert!(!detector.update(0.0));
    }

    #[test]
    fn borderline_escalates_to_instant_and_retriggers_cleanly_after_hold() {
        let mut detector = SpeakingDetector::default();
        assert!(!detector.update(0.06));
        assert!(detector.update(0.15));
        for _ in 0..SPEAKING_HOLD_TICKS {
            assert!(detector.update(0.0));
        }
        assert!(!detector.update(0.0));
        // After returning to inactive, borderline speech still requires full attack debounce.
        assert!(!detector.update(0.06));
        assert!(detector.update(0.06));
    }

    #[test]
    fn with_hysteresis_sanitizes_invalid_thresholds_and_zero_counts() {
        // Negative sustain and zero counts never latch silence.
        let mut neg = SpeakingDetector::with_hysteresis(0.04, -0.1, 0.01, 0, 0);
        assert!(!neg.update(0.0));
        assert!(neg.update(0.05));
        assert!(!neg.update(0.0));

        // NaN start/sustain/instant fall back without bypassing attack debounce.
        let mut nan_cfg = SpeakingDetector::with_hysteresis(f32::NAN, f32::NAN, f32::NAN, 2, 1);
        assert!(!nan_cfg.update(0.5));
        assert!(nan_cfg.update(0.5));
        assert!(nan_cfg.update(0.0));
        assert!(!nan_cfg.update(0.0));

        // Explicit +inf instant threshold disables instant bypass intentionally.
        let mut no_instant = SpeakingDetector::with_hysteresis(0.04, 0.02, f32::INFINITY, 2, 0);
        assert!(!no_instant.update(0.9));
        assert!(no_instant.update(0.9));
        assert!(!no_instant.update(0.0));
    }

    #[test]
    fn non_finite_and_negative_levels_never_trigger_and_clear_attack() {
        let mut detector = SpeakingDetector::default();
        assert!(!detector.update(0.06));
        assert!(!detector.update(f32::NAN));
        assert!(!detector.update(0.06));
        assert!(!detector.update(f32::INFINITY));
        assert!(!detector.update(0.06));
        assert!(!detector.update(f32::NEG_INFINITY));
        assert!(!detector.update(-0.5));
        // Previous attack_count was cleared, so one borderline tick still does not trigger.
        assert!(!detector.update(0.06));
    }

    #[test]
    fn reset_clears_pending_attack_and_active_hold() {
        let mut detector = SpeakingDetector::default();
        assert!(!detector.update(0.06));
        detector.reset();
        assert!(!detector.update(0.06));
        assert!(detector.update(0.06));
        detector.reset();
        assert!(!detector.update(0.025));
    }
}
