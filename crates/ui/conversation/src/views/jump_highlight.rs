//! The tint of a message somebody jumped to: it fades in once, holds and fades out once.

use std::time::{Duration, Instant};

use app_ui_kit::spoken::announcement;
use gpui_kit::prelude::*;
use gpui_kit::{Animation, AnimationExt as _, AnyElement, App, Div, ease_in_out};

use crate::theme;

pub const JUMP_HIGHLIGHT_PERIOD: Duration = Duration::from_millis(2400);
const FADE_IN: Duration = Duration::from_millis(240);
const FADE_OUT: Duration = Duration::from_millis(960);
const TINT: f32 = 0.3;

/// It keeps its own start: rows are named after their number, so an animation would start again
/// when messages load above.
#[derive(Debug, Clone, PartialEq)]
pub struct JumpHighlight {
    pub message_key: String,
    started: Instant,
    /// The tint it starts with, from 0 to 1.
    from: f32,
    /// How many jumps came before it while a tint was still there.
    number: usize,
}

impl JumpHighlight {
    /// A second jump to the same message keeps the tint it has and holds it longer.
    pub fn new(message_key: String, previous: Option<&Self>, now: Instant) -> Self {
        let from = previous
            .filter(|previous| previous.message_key == message_key)
            .map_or(0., |previous| previous.level(now));
        Self {
            message_key,
            started: now,
            from,
            number: previous.map_or(0, |previous| previous.number + 1),
        }
    }

    fn opacity(&self, now: Instant) -> f32 {
        ease_in_out(self.level(now))
    }

    fn level(&self, now: Instant) -> f32 {
        let elapsed = now - self.started;
        let left = JUMP_HIGHLIGHT_PERIOD.saturating_sub(elapsed);
        let fade_in = self.from + elapsed.as_secs_f32() / FADE_IN.as_secs_f32();
        let fade_out = left.as_secs_f32() / FADE_OUT.as_secs_f32();
        fade_in.min(fade_out).min(1.)
    }
}

/// A screen reader stays where it was, so it hears the message that a jump leads to.
pub fn jump_news(
    highlight: Option<&JumpHighlight>,
    message: Option<&str>,
) -> Option<impl IntoElement + use<>> {
    let (highlight, message) = highlight.zip(message)?;
    Some(announcement(
        ("jumped-to", highlight.number),
        message.to_owned(),
    ))
}

const JUMP_HIGHLIGHT_FPS: f32 = 30.;

/// Marks the tint of a jump, for the layout checks.
pub const JUMP_TINT_TAG: &str = "jump-highlight/tint";

/// `shape` is the empty box to tint. With reduced motion the tint is just there.
pub fn jump_tint(shape: Div, highlight: JumpHighlight, cx: &App) -> AnyElement {
    let tint = shape
        .debug_selector(|| JUMP_TINT_TAG.into())
        .absolute()
        .inset_0()
        .bg(theme::accent().opacity(TINT));
    if cx.reduce_motion() {
        return tint.into_any_element();
    }
    // Only asks for frames: one that ends would leave a second jump without them.
    let frames = Animation::new(JUMP_HIGHLIGHT_PERIOD)
        .repeat()
        .with_max_fps(JUMP_HIGHLIGHT_FPS);
    tint.with_animation("jump-highlight", frames, move |tint, _| {
        tint.opacity(highlight.opacity(Instant::now()))
    })
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(highlight: &JumpHighlight, start: Instant, millis: u64) -> f32 {
        highlight.opacity(start + Duration::from_millis(millis))
    }

    #[test]
    fn it_fades_in_holds_and_fades_out_once() {
        let start = Instant::now();
        let highlight = JumpHighlight::new("a".into(), None, start);
        assert_eq!(after(&highlight, start, 0), 0.);
        assert_eq!(after(&highlight, start, 240), 1.);
        assert_eq!(after(&highlight, start, 1440), 1.);
        assert!(after(&highlight, start, 1920) < 1.);
        assert_eq!(after(&highlight, start, 2400), 0.);
        assert_eq!(after(&highlight, start, 9000), 0.);
    }

    #[test]
    fn a_second_jump_goes_on_from_the_tint_it_has() {
        let start = Instant::now();
        let first = JumpHighlight::new("a".into(), None, start);
        for millis in [0, 120, 240, 1000, 1920, 2400] {
            let now = start + Duration::from_millis(millis);
            let again = JumpHighlight::new("a".into(), Some(&first), now);
            let (before, after) = (first.opacity(now), again.opacity(now));
            assert!((before - after).abs() < 0.01, "{millis}: {before} {after}");
            assert_eq!(again.opacity(now + Duration::from_millis(1440)), 1.);
            assert!(again.opacity(now + Duration::from_millis(2300)) > 0.);
            assert_eq!(again.opacity(now + JUMP_HIGHLIGHT_PERIOD), 0.);
            let other = JumpHighlight::new("b".into(), Some(&first), now);
            assert_eq!(other.opacity(now), 0., "{millis}");
        }
    }
}
