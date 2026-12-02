//! Remembers the main window's size, position, display and maximized state.
//!
//! The main window opens with the bounds it had when it was last resized or moved, both after a
//! restart and after it was closed into the tray (on Linux and macOS that really closes it, see
//! `main_window`). Wayland gives clients no position, so there only the size and the maximized
//! state come back.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use store::Store;
use uuid::Uuid;

const MAIN_WINDOW_KEY: &str = "main_window_bounds";
/// A resize sends a bounds change per frame; the store is written once the window holds still.
const SAVE_DELAY: Duration = Duration::from_millis(500);
/// How much of the window's top strip must lie on its display for the position to be kept.
const MIN_VISIBLE: f32 = 64.;
/// The top strip of the window that holds the title bar, which must stay reachable.
const TITLE_STRIP: f32 = 32.;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Placement {
    maximized: bool,
    /// The windowed bounds, also while maximized: what un-maximizing goes back to.
    bounds: Bounds<Pixels>,
    display: Option<Uuid>,
}

/// The main window's tracking state, kept apart from its view: a placement not yet written, so a
/// reopen or a quit within [`SAVE_DELAY`] still sees the last change, and the window to read again
/// before writing.
#[derive(Default)]
struct Pending {
    placement: Option<Placement>,
    generation: u64,
    window: Option<AnyWindowHandle>,
    seen: Option<Seen>,
}

impl Global for Pending {}

/// What the window last reported that a later report may lack.
#[derive(Clone, Copy)]
struct Seen {
    windowed: Bounds<Pixels>,
    display: Option<Uuid>,
}

/// Sets the main window's bounds and display: the saved placement fitted to its display, or
/// `default_size` centered on the primary display when nothing is saved.
pub fn apply_main_window_placement(
    options: &mut WindowOptions,
    store: &Store,
    default_size: Size<Pixels>,
    min_size: Size<Pixels>,
    cx: &App,
) {
    let Some(saved) = saved_placement(store, cx) else {
        options.window_bounds = Some(WindowBounds::Windowed(Bounds::centered(
            None,
            default_size,
            cx,
        )));
        return;
    };
    let display = saved
        .display
        .and_then(|uuid| {
            cx.displays()
                .into_iter()
                .find(|display| display.uuid().ok() == Some(uuid))
        })
        .or_else(|| cx.primary_display());
    let bounds = match &display {
        // macOS reports a window's y with its screen's offset added but opens it without, so a
        // saved position does not come back right on a display above or below the main one.
        Some(display) if cfg!(target_os = "macos") => {
            let visible = display.visible_bounds();
            let window_size = saved.bounds.size.max(&min_size).min(&visible.size);
            Bounds::centered_at(visible.center(), window_size)
        }
        Some(display) => fit(saved.bounds, min_size, display.visible_bounds()),
        None => Bounds::new(saved.bounds.origin, saved.bounds.size.max(&min_size)),
    };
    options.display_id = display.map(|display| display.id());
    options.window_bounds = Some(if saved.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    });
}

/// Saves the window's placement [`SAVE_DELAY`] after its bounds last changed, and on quit. The
/// observer ends with the window.
pub fn track_main_window<T: 'static>(store: Arc<Store>, window: &mut Window, cx: &mut Context<T>) {
    if !cx.has_global::<Pending>() {
        cx.set_global(Pending::default());
        let store = store.clone();
        // Registered on the app, not the view: the view goes with a window closed into the tray.
        let app: &mut App = cx;
        app.on_app_quit(move |cx| {
            flush(&store, cx);
            async {}
        })
        .detach();
    }
    // A window opened maximized starts from the restore bounds it was opened with. Wayland names
    // the display only after the first configure, so the saved one stands in until then.
    let seen = Seen {
        windowed: window.window_bounds().get_bounds(),
        display: display_uuid(window, cx).or_else(|| saved_placement(&store, cx)?.display),
    };
    let pending = cx.global_mut::<Pending>();
    pending.window = Some(window.window_handle());
    pending.seen = Some(seen);
    cx.observe_window_bounds(window, move |_, window, cx| {
        let Some(mut seen) = cx.global::<Pending>().seen else {
            return;
        };
        // Only a guess: the read in `flush` decides, once the window holds still.
        let placement = read_placement(window, &mut seen, cx);
        let pending = cx.global_mut::<Pending>();
        pending.placement = Some(placement);
        pending.generation = pending.generation.wrapping_add(1);
        let generation = pending.generation;
        let store = store.clone();
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            cx.update(|cx| {
                if cx.global::<Pending>().generation == generation {
                    flush(&store, cx);
                }
            });
        })
        .detach();
    })
    .detach();
}

/// Writes the pending placement, read again from the window when it is still open: X11 reports
/// the maximized state apart from the bounds, so the state at the bounds event can be stale.
fn flush(store: &Store, cx: &mut App) {
    let Some(pending) = cx.try_global::<Pending>() else {
        return;
    };
    if pending.placement.is_none() {
        return;
    }
    let fresh = match (pending.window, pending.seen) {
        (Some(handle), Some(mut seen)) => cx
            .update_window(handle, |_, window, cx| {
                (read_placement(window, &mut seen, cx), seen)
            })
            .ok(),
        _ => None,
    };
    let pending = cx.global_mut::<Pending>();
    let placement = match fresh {
        Some((placement, seen)) => {
            pending.seen = Some(seen);
            Some(placement)
        }
        None => pending.placement,
    };
    pending.placement = None;
    if let Some(placement) = placement {
        save(store, placement);
    }
}

/// The window's placement. X11 and macOS give a maximized window's full size as its bounds, and
/// X11 reports a fullscreen window, or a maximized one while minimized, as windowed: a window
/// that covers its display counts as maximized and keeps the windowed bounds it had before.
fn read_placement(window: &Window, seen: &mut Seen, cx: &App) -> Placement {
    let display = window.display(cx);
    if let Some(uuid) = display.as_ref().and_then(|display| display.uuid().ok()) {
        seen.display = Some(uuid);
    }
    // The inner bounds leave out the client-side shadow that Wayland and X11 count as window.
    let inner = window.inner_window_bounds().get_bounds().size;
    let covers_display = display.as_ref().is_some_and(|display| {
        let visible = display.visible_bounds().size;
        inner.width >= visible.width && inner.height >= visible.height
    });
    let maximized = match window.window_bounds() {
        WindowBounds::Windowed(bounds) if !window.is_maximized() && !covers_display => {
            seen.windowed = bounds;
            false
        }
        WindowBounds::Windowed(_) | WindowBounds::Maximized(_) | WindowBounds::Fullscreen(_) => {
            true
        }
    };
    Placement {
        maximized,
        bounds: seen.windowed,
        display: seen.display,
    }
}

fn display_uuid(window: &Window, cx: &App) -> Option<Uuid> {
    window.display(cx)?.uuid().ok()
}

fn saved_placement(store: &Store, cx: &App) -> Option<Placement> {
    cx.try_global::<Pending>()
        .and_then(|pending| pending.placement)
        .or_else(|| {
            store
                .meta(MAIN_WINDOW_KEY)
                .ok()
                .flatten()
                .as_deref()
                .and_then(decode)
        })
}

fn save(store: &Store, placement: Placement) {
    let Some(text) = encode(placement) else {
        return;
    };
    if let Err(error) = store.set_meta(MAIN_WINDOW_KEY, &text) {
        log::warn!("main window placement not saved: {error}");
    }
}

/// `bounds` on a display with `visible` bounds: no larger than the display, no smaller than
/// `min_size` and moved inside the display, or centered when its title strip would not be
/// reachable (the window was on a part of the desktop that is gone, or the resolution dropped).
fn fit(bounds: Bounds<Pixels>, min_size: Size<Pixels>, visible: Bounds<Pixels>) -> Bounds<Pixels> {
    let window_size = bounds.size.max(&min_size).min(&visible.size);
    let title_strip = Bounds::new(bounds.origin, size(window_size.width, px(TITLE_STRIP)));
    let shown = visible.intersect(&title_strip).size;
    let reachable = bounds.origin.y >= visible.origin.y
        && shown.width >= px(MIN_VISIBLE)
        && shown.height >= px(TITLE_STRIP);
    if !reachable {
        return Bounds::centered_at(visible.center(), window_size);
    }
    let origin = point(
        bounds
            .origin
            .x
            .clamp(visible.left(), visible.right() - window_size.width),
        bounds
            .origin
            .y
            .clamp(visible.top(), visible.bottom() - window_size.height),
    );
    Bounds::new(origin, window_size)
}

/// `windowed|maximized x y width height [display uuid]`, in logical pixels.
fn encode(placement: Placement) -> Option<String> {
    let bounds = placement.bounds;
    let values = [
        f32::from(bounds.origin.x),
        f32::from(bounds.origin.y),
        f32::from(bounds.size.width),
        f32::from(bounds.size.height),
    ];
    if values.iter().any(|value| !value.is_finite()) || values[2] <= 0. || values[3] <= 0. {
        return None;
    }
    let state = if placement.maximized {
        "maximized"
    } else {
        "windowed"
    };
    let mut text = format!(
        "{state} {} {} {} {}",
        values[0].round(),
        values[1].round(),
        values[2].round(),
        values[3].round()
    );
    if let Some(display) = placement.display {
        text.push_str(&format!(" {display}"));
    }
    Some(text)
}

fn decode(text: &str) -> Option<Placement> {
    let mut parts = text.split_whitespace();
    let maximized = match parts.next()? {
        "windowed" => false,
        "maximized" => true,
        _ => return None,
    };
    let mut number = || {
        parts
            .next()?
            .parse::<f32>()
            .ok()
            .filter(|value| value.is_finite())
    };
    let (x, y, width, height) = (number()?, number()?, number()?, number()?);
    if width <= 0. || height <= 0. {
        return None;
    }
    let display = match parts.next() {
        Some(uuid) => Some(uuid.parse().ok()?),
        None => None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(Placement {
        maximized,
        bounds: Bounds::new(point(px(x), px(y)), size(px(width), px(height))),
        display,
    })
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, Pixels, Size, point, px, size};
    use uuid::Uuid;

    use super::{Placement, decode, encode, fit};

    fn rect(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    const MIN: Size<Pixels> = Size {
        width: px(640.),
        height: px(480.),
    };

    fn screen() -> Bounds<Pixels> {
        rect(0., 0., 1920., 1080.)
    }

    #[test]
    fn a_placement_survives_a_round_trip() {
        let placement = Placement {
            maximized: false,
            bounds: rect(120., 80., 1400., 900.),
            display: None,
        };
        let text = encode(placement).unwrap();
        assert_eq!(text, "windowed 120 80 1400 900");
        assert_eq!(decode(&text), Some(placement));
    }

    #[test]
    fn maximized_keeps_its_windowed_bounds_and_display() {
        let placement = Placement {
            maximized: true,
            bounds: rect(0., 0., 1300., 850.),
            display: Some(Uuid::from_u128(7)),
        };
        let text = encode(placement).unwrap();
        assert_eq!(
            text,
            "maximized 0 0 1300 850 00000000-0000-0000-0000-000000000007"
        );
        assert_eq!(decode(&text), Some(placement));
    }

    #[test]
    fn broken_text_is_ignored() {
        for text in [
            "",
            "windowed",
            "windowed 1 2 3",
            "windowed 1 2 3 4 not-a-uuid",
            "windowed 1 2 3 4 00000000-0000-0000-0000-000000000007 5",
            "tiled 1 2 3 4",
            "windowed 1 2 -3 4",
            "windowed 1 2 NaN 4",
            "windowed a b c d",
        ] {
            assert_eq!(decode(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_window_on_its_display_keeps_its_place() {
        let bounds = rect(100., 100., 1400., 900.);
        assert_eq!(fit(bounds, MIN, screen()), bounds);
    }

    #[test]
    fn a_window_beside_the_display_is_centered() {
        let bounds = rect(1900., 100., 1400., 900.);
        assert_eq!(fit(bounds, MIN, screen()), rect(260., 90., 1400., 900.));
    }

    #[test]
    fn a_title_bar_above_the_display_is_centered() {
        let bounds = rect(100., -800., 1400., 900.);
        assert_eq!(fit(bounds, MIN, screen()), rect(260., 90., 1400., 900.));
    }

    #[test]
    fn a_window_larger_than_the_display_shrinks_to_it() {
        let bounds = rect(0., 0., 3000., 1800.);
        assert_eq!(fit(bounds, MIN, screen()), screen());
    }

    #[test]
    fn a_window_past_the_right_edge_moves_inside() {
        let bounds = rect(1800., 100., 1400., 900.);
        assert_eq!(fit(bounds, MIN, screen()), rect(520., 100., 1400., 900.));
    }

    #[test]
    fn a_too_small_window_grows_to_the_minimum() {
        let bounds = rect(10., 10., 300., 200.);
        assert_eq!(fit(bounds, MIN, screen()), rect(10., 10., 640., 480.));
    }

    #[test]
    fn a_display_away_from_the_origin_works_the_same() {
        let display = rect(1920., 0., 2560., 1440.);
        let bounds = rect(2000., 50., 1400., 900.);
        assert_eq!(fit(bounds, MIN, display), bounds);
    }
}
