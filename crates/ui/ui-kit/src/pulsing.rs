use std::time::Duration;

use gpui_kit::*;

pub const PULSE_PERIOD: Duration = Duration::from_millis(1400);
const PULSE_FPS: f32 = 12.;

pub fn pulsing(element: impl IntoElement + 'static, id: &'static str) -> AnyElement {
    div()
        .child(element)
        .with_animation(
            id,
            Animation::new(PULSE_PERIOD)
                .repeat()
                .with_max_fps(PULSE_FPS),
            |element, delta| {
                let wave = 1. - (delta * 2. - 1.).abs();
                element.opacity(0.45 + 0.55 * wave)
            },
        )
        .into_any_element()
}
