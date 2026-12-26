use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::*;

pub const OWN_APPEAR: Duration = Duration::from_millis(320);
pub const INCOMING_APPEAR: Duration = Duration::from_millis(240);

const OWN_START_OPACITY: f32 = 0.5;
const OWN_FADE_SHARE: f32 = 0.4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppearKind {
    Own,
    Incoming,
}

impl AppearKind {
    pub fn duration(self) -> Duration {
        match self {
            Self::Own => OWN_APPEAR,
            Self::Incoming => INCOMING_APPEAR,
        }
    }
}

/// A row on its way in.
#[derive(Debug, Clone)]
pub struct Appear {
    pub kind: AppearKind,
    /// The full height of the row, known once it was laid out.
    pub height: Rc<Cell<f32>>,
    /// The room it takes over from the typing bubble that left with it.
    pub from: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppearFrame {
    pub height: f32,
    pub opacity: f32,
}

pub fn appear_frame(kind: AppearKind, from: f32, full: f32, progress: f32) -> AppearFrame {
    let progress = progress.clamp(0., 1.);
    let (grown, opacity) = match kind {
        AppearKind::Own => {
            let fade = ease_out_cubic(progress / OWN_FADE_SHARE);
            (
                ease_out_quart(progress),
                OWN_START_OPACITY + (1. - OWN_START_OPACITY) * fade,
            )
        }
        AppearKind::Incoming => (ease_out_quart(progress), ease_out_cubic(progress)),
    };
    let from = from.min(full);
    AppearFrame {
        height: from + (full - from) * grown,
        opacity,
    }
}

/// Lets the whole row grow from nothing, with its day line. The rows above move up with it
/// instead of jumping by its height.
pub fn appear(row: Div, message_key: &str, appear: Appear) -> impl IntoElement {
    let Appear { kind, height, from } = appear;
    let measured = height.clone();
    div()
        .relative()
        .w_full()
        .overflow_hidden()
        .child(
            row.absolute().top_0().left_0().right_0().child(
                canvas(
                    move |bounds, _, _| measured.set(f32::from(bounds.size.height)),
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            ),
        )
        .with_animation(
            SharedString::from(format!("message-appear/{message_key}")),
            Animation::new(kind.duration()),
            move |row, progress| {
                let frame = appear_frame(kind, from, height.get(), progress);
                row.h(px(frame.height)).opacity(frame.opacity)
            },
        )
}

fn ease_out_cubic(progress: f32) -> f32 {
    1. - (1. - progress.clamp(0., 1.)).powi(3)
}

fn ease_out_quart(progress: f32) -> f32 {
    1. - (1. - progress.clamp(0., 1.)).powi(4)
}

#[cfg(test)]
mod tests {
    use super::{AppearFrame, AppearKind, appear_frame};

    const KINDS: [AppearKind; 2] = [AppearKind::Own, AppearKind::Incoming];

    #[test]
    fn a_row_grows_to_its_full_height_without_going_back() {
        for kind in KINDS {
            let heights: Vec<f32> = (0..=100)
                .map(|step| appear_frame(kind, 0., 80., step as f32 / 100.).height)
                .collect();
            assert_eq!(heights[0], 0.);
            assert!(heights.windows(2).all(|pair| pair[0] <= pair[1]));
            assert_eq!(
                appear_frame(kind, 0., 80., 1.),
                AppearFrame {
                    height: 80.,
                    opacity: 1.
                }
            );
        }
    }

    #[test]
    fn a_message_takes_over_the_room_of_the_typing_bubble() {
        let start = appear_frame(AppearKind::Incoming, 36., 80., 0.);
        assert_eq!(start.height, 36.);
        let short = appear_frame(AppearKind::Incoming, 36., 20., 0.);
        assert_eq!(short.height, 20., "never higher than the row");
    }
}
