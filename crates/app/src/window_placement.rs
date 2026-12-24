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
    let display = resolve_display(saved.display, cx);
    let bounds = fit_display(
        saved.bounds,
        min_size,
        default_size,
        display.map(|(_, visible)| visible),
        cfg!(target_os = "macos"),
    );
    options.display_id = display.map(|(id, _)| id);
    options.window_bounds = Some(if saved.maximized {
        WindowBounds::Maximized(bounds)
    } else {
        WindowBounds::Windowed(bounds)
    });
}

fn resolve_display(saved_display: Option<Uuid>, cx: &App) -> Option<(DisplayId, Bounds<Pixels>)> {
    let displays = cx.displays();
    let pick = |display: &dyn PlatformDisplay| {
        let visible = display.visible_bounds();
        is_usable_bounds(visible).then_some((display.id(), visible))
    };
    saved_display
        .and_then(|uuid| {
            displays
                .iter()
                .find(|display| display.uuid().ok() == Some(uuid))
                .and_then(|display| pick(display.as_ref()))
        })
        .or_else(|| {
            cx.primary_display()
                .and_then(|display| pick(display.as_ref()))
        })
        .or_else(|| displays.iter().find_map(|display| pick(display.as_ref())))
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

fn positive_finite(value: Pixels) -> Option<Pixels> {
    let raw = f32::from(value);
    (raw.is_finite() && raw > 0.).then_some(value)
}

fn is_finite_point(point: Point<Pixels>) -> bool {
    f32::from(point.x).is_finite() && f32::from(point.y).is_finite()
}

fn is_usable_bounds(bounds: Bounds<Pixels>) -> bool {
    let Some(width) = positive_finite(bounds.size.width).map(f32::from) else {
        return false;
    };
    let Some(height) = positive_finite(bounds.size.height).map(f32::from) else {
        return false;
    };
    if !is_finite_point(bounds.origin) {
        return false;
    }
    let left = f32::from(bounds.origin.x);
    let top = f32::from(bounds.origin.y);
    let right = left + width;
    let bottom = top + height;
    right.is_finite()
        && bottom.is_finite()
        && (right - left).is_finite()
        && (bottom - top).is_finite()
}

fn safe_min_size(min_size: Size<Pixels>) -> Size<Pixels> {
    size(
        positive_finite(min_size.width).unwrap_or(px(0.)),
        positive_finite(min_size.height).unwrap_or(px(0.)),
    )
}

fn safe_window_size(
    bounds_size: Size<Pixels>,
    min_size: Size<Pixels>,
    max_size: Size<Pixels>,
) -> Size<Pixels> {
    let min_size = safe_min_size(min_size);
    let pick = |wanted: Pixels, floor: Pixels, limit: Pixels| {
        positive_finite(wanted)
            .unwrap_or_else(|| floor.max(px(1.)))
            .max(floor)
            .min(limit)
    };
    size(
        pick(bounds_size.width, min_size.width, max_size.width),
        pick(bounds_size.height, min_size.height, max_size.height),
    )
}

fn safe_fallback_bounds(
    saved: Bounds<Pixels>,
    min_size: Size<Pixels>,
    default_size: Size<Pixels>,
) -> Bounds<Pixels> {
    let min_size = safe_min_size(min_size);
    let pick = |wanted: Pixels, default: Pixels, floor: Pixels| {
        positive_finite(wanted)
            .or_else(|| positive_finite(default))
            .unwrap_or(px(1.))
            .max(floor)
    };
    let width = pick(saved.size.width, default_size.width, min_size.width);
    let height = pick(saved.size.height, default_size.height, min_size.height);
    let safe_axis = |origin: Pixels, extent: Pixels| {
        let raw_origin = f32::from(origin);
        let raw_extent = f32::from(extent);
        let right = raw_origin + raw_extent;
        if raw_origin.is_finite() && right.is_finite() && (right - raw_origin).is_finite() {
            origin
        } else {
            px(0.)
        }
    };
    Bounds::new(
        point(
            safe_axis(saved.origin.x, width),
            safe_axis(saved.origin.y, height),
        ),
        size(width, height),
    )
}

fn center_in(visible: Bounds<Pixels>, window_size: Size<Pixels>) -> Bounds<Pixels> {
    let slack_x = (f32::from(visible.size.width) - f32::from(window_size.width)).max(0.) * 0.5;
    let slack_y = (f32::from(visible.size.height) - f32::from(window_size.height)).max(0.) * 0.5;
    // Avoid `Bounds::centered_at(visible.center(), _)`: `(origin + size/2) - win/2`
    // can drift below `origin` on scaled displays or overflow to `-inf` at `-f32::MAX`.
    let origin = point(
        (visible.left() + px(slack_x)).max(visible.left()),
        (visible.top() + px(slack_y)).max(visible.top()),
    );
    Bounds::new(origin, window_size)
}

fn fit_display(
    bounds: Bounds<Pixels>,
    min_size: Size<Pixels>,
    default_size: Size<Pixels>,
    visible: Option<Bounds<Pixels>>,
    center_only: bool,
) -> Bounds<Pixels> {
    let Some(visible) = visible.filter(|visible| is_usable_bounds(*visible)) else {
        return safe_fallback_bounds(bounds, min_size, default_size);
    };
    if center_only {
        // macOS reports a window's y with its screen's offset added but opens it without, so a
        // saved position does not come back right on a display above or below the main one.
        fit_centered(bounds.size, min_size, visible)
    } else {
        fit(bounds, min_size, visible)
    }
}

fn fit_centered(
    bounds_size: Size<Pixels>,
    min_size: Size<Pixels>,
    visible: Bounds<Pixels>,
) -> Bounds<Pixels> {
    if !is_usable_bounds(visible) {
        return safe_fallback_bounds(
            Bounds::new(point(px(0.), px(0.)), bounds_size),
            min_size,
            min_size,
        );
    }
    let window_size = safe_window_size(bounds_size, min_size, visible.size);
    center_in(visible, window_size)
}

/// `bounds` on a display with `visible` bounds: no larger than the display, no smaller than
/// `min_size` and moved inside the display, or centered when its title strip would not be
/// reachable (the window was on a part of the desktop that is gone, or the resolution dropped).
fn fit(bounds: Bounds<Pixels>, min_size: Size<Pixels>, visible: Bounds<Pixels>) -> Bounds<Pixels> {
    if !is_usable_bounds(visible) {
        return safe_fallback_bounds(bounds, min_size, min_size);
    }
    let window_size = safe_window_size(bounds.size, min_size, visible.size);
    let title_right = f32::from(bounds.origin.x) + f32::from(window_size.width);
    let title_bottom = f32::from(bounds.origin.y) + TITLE_STRIP;
    // Compare `y` as `f32` so `-0.0` (rounded from `-0.2`) stays reachable at `top == 0.0`.
    let reachable = is_finite_point(bounds.origin)
        && title_right.is_finite()
        && title_bottom.is_finite()
        && f32::from(bounds.origin.y) >= f32::from(visible.origin.y)
        && {
            let title_strip = Bounds::new(bounds.origin, size(window_size.width, px(TITLE_STRIP)));
            let shown = visible.intersect(&title_strip).size;
            shown.width >= px(MIN_VISIBLE) && shown.height >= px(TITLE_STRIP)
        };
    if !reachable {
        return center_in(visible, window_size);
    }
    // Avoid `visible.right() - window_size.width`: separate DPI division makes
    // `(origin + size) - size` round below `origin`, which panics in `Ord::clamp`.
    let max_x =
        (visible.left() + (visible.size.width - window_size.width).max(px(0.))).max(visible.left());
    let max_y =
        (visible.top() + (visible.size.height - window_size.height).max(px(0.))).max(visible.top());
    let origin = point(
        bounds.origin.x.clamp(visible.left(), max_x),
        bounds.origin.y.clamp(visible.top(), max_y),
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

    use super::{
        Placement, center_in, decode, encode, fit, fit_centered, fit_display, is_usable_bounds,
        safe_fallback_bounds,
    };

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

    #[test]
    fn fractional_dpi_x_axis_does_not_panic_when_shrunk_to_display() {
        for (scale, phys_left, phys_width) in [
            (1.5_f32, 2732., 1366.),
            (1.75, 2560., 1280.),
            (2.25, 3072., 1536.),
        ] {
            let display = rect(phys_left / scale, 0., phys_width / scale, 720.);
            let saved = rect(
                (phys_left / scale).round().max(phys_left / scale),
                0.,
                (phys_width / scale).ceil() + 2.,
                720.,
            );
            let fitted = fit(saved, MIN, display);
            assert_eq!(fitted, display, "scale={scale}");
        }
    }

    #[test]
    fn fractional_dpi_y_axis_does_not_panic_when_shrunk_to_display() {
        for (scale, phys_top, phys_height) in [
            (1.25_f32, 480., 864.),
            (1.5, -100., 1032.),
            (1.75, -100., 1032.),
        ] {
            let display = rect(0., phys_top / scale, 1280., phys_height / scale);
            let saved = rect(
                0.,
                (phys_top / scale).round().max(phys_top / scale),
                1280.,
                (phys_height / scale).ceil() + 2.,
            );
            let fitted = fit(saved, MIN, display);
            assert_eq!(fitted, display, "scale={scale}");
        }
    }

    #[test]
    fn sweep_common_windows_dpi_layouts_never_panics_and_stays_in_display() {
        let scales = [1.0_f32, 1.25, 1.5, 1.75, 2.0, 2.25, 2.5];
        let widths = [1280., 1366., 1440., 1920., 2560., 3840.];
        let heights = [680., 720., 864., 1032., 1080., 1392.];
        let x_offsets = [-3840., -2924., 0., 1920., 2560.];
        let y_offsets = [-1080., -100., 0., 480., 1080.];
        for scale in scales {
            for width in widths {
                for height in heights {
                    for x in x_offsets {
                        for y in y_offsets {
                            let display = rect(x / scale, y / scale, width / scale, height / scale);
                            assert_eq!(fit(display, MIN, display), display);

                            let rounded_saved = rect(
                                f32::from(display.origin.x).round(),
                                f32::from(display.origin.y).round(),
                                f32::from(display.size.width).round() + 18.,
                                f32::from(display.size.height).round() + 18.,
                            );
                            let fitted = fit(rounded_saved, MIN, display);
                            assert!(is_usable_bounds(fitted), "{rounded_saved:?} on {display:?}");
                            assert!(fitted.size.width <= display.size.width);
                            assert!(fitted.size.height <= display.size.height);
                            assert!(
                                fitted.left() >= display.left() && fitted.top() >= display.top(),
                                "scale={scale} saved={rounded_saved:?} display={display:?} fitted={fitted:?}"
                            );
                            let slack = px(0.001);
                            assert!(
                                fitted.right() <= display.right() + slack
                                    && fitted.bottom() <= display.bottom() + slack,
                                "scale={scale} saved={rounded_saved:?} display={display:?} fitted={fitted:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn reported_528_saved_bounds_decode_and_fit_safely() {
        // Verifies backward-compatible restore of the exact row from #528; the fractional DPI
        // tests above are the ones that trigger the pre-fix `Ord::clamp` panic.
        let raw = "maximized -2924 6 1554 879 78692035-3a04-52f3-a2bf-1133155ae828";
        let placement = decode(raw).expect("exact #528 row must decode");
        assert!(placement.maximized);
        assert_eq!(placement.bounds, rect(-2924., 6., 1554., 879.));
        assert_eq!(
            placement.display,
            Some("78692035-3a04-52f3-a2bf-1133155ae828".parse().unwrap())
        );
        assert_eq!(encode(placement).as_deref(), Some(raw));

        // Left secondary monitor slightly smaller than the saved bounds.
        let secondary = rect(-2924., 0., 1920. / 1.25, 1032. / 1.25);
        let on_secondary = fit(placement.bounds, MIN, secondary);
        assert_eq!(on_secondary.size, secondary.size);
        assert_eq!(on_secondary.left(), secondary.left());
        assert_eq!(on_secondary.top(), secondary.top());

        // Secondary monitor unplugged: centered safely on primary.
        let on_primary = fit(placement.bounds, MIN, screen());
        assert_eq!(on_primary, rect(183., 100.5, 1554., 879.));

        // Tiny monitor smaller than minimum window size.
        let tiny = rect(0., 0., 500., 400.);
        assert_eq!(fit(placement.bounds, MIN, tiny), tiny);
    }

    #[test]
    fn negative_zero_origin_and_degenerate_or_extreme_bounds_never_panic() {
        // `-0.0` saved y stays reachable on a display whose top is `+0.0`.
        let kept = fit(rect(100., -0.0, 1000., 700.), MIN, screen());
        assert_eq!(kept.origin.x, px(100.));
        assert_eq!(f32::from(kept.origin.y), 0.);
        assert_eq!(kept.size, size(px(1000.), px(700.)));

        let neg_zero_display = rect(-0.0, -0.0, 1000., 700.);
        let fitted = fit(rect(-0.0, -0.0, 1200., 900.), MIN, neg_zero_display);
        assert_eq!(fitted.size, size(px(1000.), px(700.)));
        assert_eq!(f32::from(fitted.origin.x), 0.);
        assert_eq!(f32::from(fitted.origin.y), 0.);

        for bad_visible in [
            rect(0., 0., 0., 1080.),
            rect(0., 0., 1920., 0.),
            rect(0., 0., -100., 1080.),
            rect(f32::NAN, 0., 1920., 1080.),
            rect(0., f32::INFINITY, 1920., 1080.),
            rect(2e38, 0., 2e38, 1080.),
            rect(-3.0 * 2_f32.powi(103), 0., f32::MAX, 1080.),
        ] {
            assert!(!is_usable_bounds(bad_visible), "{bad_visible:?}");
            let safe = fit(rect(100., 100., 1200., 800.), MIN, bad_visible);
            assert!(is_usable_bounds(safe), "{bad_visible:?} -> {safe:?}");
            assert_eq!(safe, rect(100., 100., 1200., 800.));
        }

        // Extreme origins center safely without overflow, and invalid sizes clamp to MIN.
        for (extreme, expected) in [
            (rect(1e38, 1e38, 1e38, 1e38), screen()),
            (rect(-1e38, -1e38, 1e38, 1e38), screen()),
            (
                rect(f32::MAX, 0., 1000., 700.),
                rect(460., 190., 1000., 700.),
            ),
            (
                rect(f32::MIN, 0., 1000., 700.),
                rect(460., 190., 1000., 700.),
            ),
            (
                rect(100., 100., f32::NAN, -5.),
                rect(100., 100., 640., 480.),
            ),
        ] {
            assert_eq!(fit(extreme, MIN, screen()), expected, "{extreme:?}");
        }

        // `center_in` stays finite even at `-f32::MAX` where `centered_at(center)` hits `-inf`.
        let edge_display = rect(-f32::MAX, 0., 3.0 * 2_f32.powi(104), 720.);
        assert!(is_usable_bounds(edge_display));
        let centered = center_in(edge_display, edge_display.size);
        assert_eq!(centered, edge_display);

        // Non-finite / negative min_size is sanitized cleanly.
        let bad_min = size(px(f32::NAN), px(-100.));
        assert_eq!(
            fit(rect(10., 10., 300., 200.), bad_min, screen()),
            rect(10., 10., 300., 200.)
        );
    }

    #[test]
    fn fallback_display_and_centered_helpers_handle_invalid_inputs() {
        let default = size(px(1240.), px(820.));
        let bad_min = size(px(f32::NAN), px(-10.));
        let bad_default = size(px(0.), px(f32::INFINITY));

        assert_eq!(
            safe_fallback_bounds(rect(f32::NAN, 20., -5., f32::INFINITY), MIN, default),
            rect(0., 20., 1240., 820.)
        );
        assert_eq!(
            safe_fallback_bounds(rect(2e38, 0., 2e38, 1080.), MIN, default),
            rect(0., 0., 2e38, 1080.)
        );
        assert_eq!(
            safe_fallback_bounds(rect(50., 60., 300., 200.), MIN, default),
            rect(50., 60., 640., 480.)
        );
        assert_eq!(
            safe_fallback_bounds(rect(10., 20., -1., f32::NAN), bad_min, bad_default),
            rect(10., 20., 1., 1.)
        );

        let display = rect(1920., 0., 1536., 864.);
        assert_eq!(
            fit_centered(size(px(1000.), px(600.)), MIN, display),
            rect(2188., 132., 1000., 600.)
        );
        assert_eq!(
            fit_centered(size(px(2400.), px(1400.)), MIN, display),
            display
        );
        assert_eq!(
            fit_centered(size(px(f32::NAN), px(-5.)), bad_min, display),
            rect(2687.5, 431.5, 1., 1.)
        );
        assert_eq!(
            fit_centered(size(px(1000.), px(600.)), MIN, rect(0., 0., 0., 0.)),
            rect(0., 0., 1000., 600.)
        );

        // `fit_display` falls back to `default_size` when display is absent or unusable.
        assert_eq!(
            fit_display(rect(10., 10., -5., 0.), MIN, default, None, false),
            rect(10., 10., 1240., 820.)
        );
        assert_eq!(
            fit_display(
                rect(10., 10., -5., 0.),
                MIN,
                default,
                Some(rect(0., 0., 0., 1080.)),
                true,
            ),
            rect(10., 10., 1240., 820.)
        );
        assert_eq!(
            fit_display(
                rect(2000., 100., 1000., 600.),
                MIN,
                default,
                Some(display),
                true,
            ),
            rect(2188., 132., 1000., 600.)
        );
    }
}
