//! The header of a viewer covers the title bar of the window and moves the window in its place.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

#[derive(Default)]
struct Press {
    held: bool,
}

/// Buttons in the header need `occlude`, or a press on them moves the window.
pub(super) fn moves_window(
    header: Stateful<Div>,
    window: &mut Window,
    cx: &mut App,
) -> Stateful<Div> {
    if window.is_fullscreen() {
        return header;
    }
    let press = window.use_keyed_state("viewer-header-press", cx, |_, _| Press::default());
    let hold = |held: bool| {
        let press = press.clone();
        move |cx: &mut App| press.update(cx, |press, _| press.held = held)
    };
    let (pressed, released, left) = (hold(true), hold(false), hold(false));
    header
        // Windows moves the window by itself, the others need the calls below.
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, move |_, _, cx| pressed(cx))
        .on_mouse_up(MouseButton::Left, move |_, _, cx| released(cx))
        .on_mouse_down_out(move |_, _, cx| left(cx))
        .on_mouse_move(move |event, window, cx| {
            let held = press.update(cx, |press, _| std::mem::take(&mut press.held));
            if held && event.pressed_button == Some(MouseButton::Left) {
                start_move(window);
            }
        })
        .when(cfg!(not(windows)), |header| {
            header.on_click(|event, window, _| {
                if event.click_count() == 2 {
                    if cfg!(target_os = "macos") {
                        window.titlebar_double_click();
                    } else {
                        window.zoom_window();
                    }
                }
            })
        })
}

#[cfg(not(test))]
fn start_move(window: &Window) {
    window.start_window_move();
}

#[cfg(test)]
thread_local! {
    pub(super) static MOVES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The window of a test cannot move.
#[cfg(test)]
fn start_move(_: &Window) {
    MOVES.with(|moves| moves.set(moves.get() + 1));
}
