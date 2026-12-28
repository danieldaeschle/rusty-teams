use std::time::{Duration, Instant};

use super::center::CallToast;

/// What no change on the stack announces shows this fast: a minute that passed, an emoji picture
/// that was decoded, a new presence.
const UNANNOUNCED: Duration = Duration::from_millis(500);

/// What the fast tick itself moves on the cards.
#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct Shown {
    pub toasts: Vec<ShownToast>,
    pub queued: usize,
    pub calls: Vec<(CallToast, f32)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ShownToast {
    pub id: u64,
    pub count: u32,
    pub opacity: f32,
}

/// Decides which ticks draw the cards again. A card that only stands there needs no 30 pictures
/// a second, and without a graphics card they cost a processor core.
#[derive(Default)]
pub(super) struct Redraw {
    last: Option<(Instant, Shown)>,
}

impl Redraw {
    pub fn due(&mut self, shown: Shown, now: Instant) -> bool {
        if let Some((at, last)) = &self.last
            && *last == shown
            && now.saturating_duration_since(*at) < UNANNOUNCED
        {
            return false;
        }
        self.last = Some((now, shown));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{Instant, Redraw, Shown, ShownToast, UNANNOUNCED};
    use std::time::Duration;

    const TICK: Duration = Duration::from_millis(33);

    fn toast(count: u32, opacity: f32) -> Shown {
        Shown {
            toasts: vec![ShownToast {
                id: 1,
                count,
                opacity,
            }],
            ..Shown::default()
        }
    }

    #[test]
    fn a_card_that_stands_still_is_drawn_twice_a_second() {
        let start = Instant::now();
        let mut redraw = Redraw::default();
        let drawn = (0..300)
            .filter(|tick| redraw.due(toast(1, 1.), start + TICK * *tick))
            .count();
        assert!((18..=20).contains(&drawn), "{drawn} times in 10 seconds");
    }

    #[test]
    fn every_step_of_a_fade_and_every_new_message_is_drawn() {
        let start = Instant::now();
        let mut redraw = Redraw::default();
        for step in 0..=10u32 {
            assert!(redraw.due(toast(1, step as f32 / 10.), start + TICK * step));
        }
        let later = start + TICK * 11;
        assert!(!redraw.due(toast(1, 1.), later));
        assert!(redraw.due(toast(2, 1.), later));
        assert!(!redraw.due(toast(2, 1.), later + UNANNOUNCED - TICK));
        assert!(redraw.due(toast(2, 1.), later + UNANNOUNCED));
    }
}
