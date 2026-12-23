//! Wheel steps glide in every `list` and scrolling `div` (`wheel_glide.rs` in
//! the vendored gpui, whose own tests do not build in this workspace).

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{
    Context, Div, InteractiveElement as _, IntoElement, ListAlignment, ListOffset, ListState,
    Modifiers, MouseButton, MouseMoveEvent, ParentElement as _, Pixels, Point, Render, ScrollDelta,
    ScrollHandle, ScrollWheelEvent, StatefulInteractiveElement as _, Styled as _, TestAppContext,
    VisualTestContext, Window, div, list, point, px,
};

const FRAME: Duration = Duration::from_millis(16);
const ROWS: usize = 100;
const ROW_HEIGHT: f32 = 50.;
const LIST_LINE: f32 = 20.;
const LEFT: Point<Pixels> = point(px(50.), px(50.));
const RIGHT: Point<Pixels> = point(px(250.), px(50.));

/// A `list` on the left and a `div` on the right that scrolls both ways, like
/// the chat and the panels beside it.
struct TwoPanes {
    left: ListState,
    left_height: Rc<Cell<f32>>,
    right: ScrollHandle,
    right_rows: Rc<Cell<usize>>,
}

fn row() -> Div {
    div().h(px(ROW_HEIGHT)).w_full().flex_none()
}

impl Render for TwoPanes {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .child(
                list(self.left.clone(), |_, _, _| row().into_any_element())
                    .w(px(200.))
                    .h(px(self.left_height.get())),
            )
            .child(
                div()
                    .id("right")
                    .w(px(200.))
                    .h(px(200.))
                    .overflow_scroll()
                    .track_scroll(&self.right)
                    .children((0..self.right_rows.get()).map(|_| row().w(px(1000.)))),
            )
    }
}

struct Panes<'a> {
    left: ListState,
    left_height: Rc<Cell<f32>>,
    right: ScrollHandle,
    right_rows: Rc<Cell<usize>>,
    cx: &'a mut VisualTestContext,
}

impl<'a> Panes<'a> {
    fn open(cx: &'a mut TestAppContext) -> Self {
        Self::with_list(cx, ListAlignment::Top)
    }

    fn with_list(cx: &'a mut TestAppContext, alignment: ListAlignment) -> Self {
        cx.update(gpui_kit::init);
        let left = ListState::new(ROWS, alignment, px(400.)).measure_all();
        let right = ScrollHandle::new();
        let left_height = Rc::new(Cell::new(200.));
        let right_rows = Rc::new(Cell::new(ROWS));
        let view = TwoPanes {
            left: left.clone(),
            left_height: left_height.clone(),
            right: right.clone(),
            right_rows: right_rows.clone(),
        };
        let (_, cx) = cx.add_window_view(move |_, _| view);
        let mut panes = Self {
            left,
            left_height,
            right,
            right_rows,
            cx,
        };
        panes.draw();
        panes
    }

    fn draw(&mut self) {
        self.cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    /// Draws again after something outside the panes changed.
    fn redraw(&mut self) {
        self.cx.update(|window, _| window.refresh());
        self.draw();
    }

    fn wheel(&mut self, position: Point<Pixels>, delta: ScrollDelta) {
        self.cx.simulate_event(ScrollWheelEvent {
            position,
            delta,
            ..Default::default()
        });
        self.draw();
    }

    fn turn(&mut self, position: Point<Pixels>, lines: f32) {
        self.wheel(position, ScrollDelta::Lines(point(0., -lines)));
    }

    /// Runs one frame and tells whether anything asked for it.
    fn next_frame(&mut self) -> bool {
        self.frame_after(FRAME) > 0
    }

    /// Runs one frame and counts the callbacks that asked for it.
    fn frame_after(&mut self, pause: Duration) -> usize {
        self.cx.executor().advance_clock(pause);
        let callbacks = self.cx.update(|window, cx| window.simulate_next_frame(cx));
        self.draw();
        callbacks
    }

    fn settle(&mut self) -> usize {
        (0..200).take_while(|_| self.next_frame()).count()
    }

    fn line_height(&mut self) -> f32 {
        self.cx.update(|window, _| f32::from(window.line_height()))
    }

    fn scrolled_left(&self) -> f32 {
        -f32::from(self.left.scroll_px_offset_for_scrollbar().y)
    }

    fn scrolled_right(&self) -> f32 {
        -f32::from(self.right.offset().y)
    }
}

#[track_caller]
fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 0.1,
        "{actual} is not {expected}"
    );
}

#[gpui_kit::test]
fn a_wheel_step_starts_at_once_and_glides_to_the_same_place(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.turn(LEFT, 3.);
    let mut seen = vec![0., panes.scrolled_left()];
    while panes.next_frame() {
        seen.push(panes.scrolled_left());
    }
    assert!(seen.is_sorted(), "{seen:?}");
    assert!(seen[1] > 0. && seen[1] < 3. * LIST_LINE, "{seen:?}");
    assert!((5..20).contains(&seen.len()), "{seen:?}");
    assert_close(panes.scrolled_left(), 3. * LIST_LINE);
}

#[gpui_kit::test]
fn a_scrolling_div_glides_by_its_own_line_height(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    let line = panes.line_height();
    panes.turn(RIGHT, 3.);
    let first = panes.scrolled_right();
    assert!(first > 0. && first < 3. * line);
    panes.settle();
    assert_close(panes.scrolled_right(), 3. * line);
    assert_eq!(panes.scrolled_left(), 0.);
}

#[gpui_kit::test]
fn steps_during_a_glide_add_up(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    for _ in 0..4 {
        panes.turn(LEFT, 3.);
        panes.turn(LEFT, 0.5);
        panes.next_frame();
    }
    panes.settle();
    assert_close(panes.scrolled_left(), 4. * 3.5 * LIST_LINE);
}

#[gpui_kit::test]
fn turning_back_does_not_finish_the_old_direction(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.turn(LEFT, 30.);
    let turned_at = panes.scrolled_left();
    panes.turn(LEFT, -3.);
    panes.settle();
    assert_close(panes.scrolled_left(), turned_at - 3. * LIST_LINE);
}

#[gpui_kit::test]
fn a_glide_past_the_edge_stays_there(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.turn(LEFT, 3.);
    panes.settle();
    panes.turn(LEFT, -500.);
    assert_eq!(panes.scrolled_left(), 0.);
    panes.settle();
    assert_eq!(panes.scrolled_left(), 0.);
    panes.turn(LEFT, 3.);
    panes.settle();
    assert_close(panes.scrolled_left(), 3. * LIST_LINE);
}

#[gpui_kit::test]
fn a_single_line_glides_and_finer_steps_do_not(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.turn(LEFT, 0.9);
    assert_close(panes.scrolled_left(), 0.9 * LIST_LINE);
    assert!(!panes.next_frame());
    panes.turn(LEFT, 1.);
    assert!(panes.scrolled_left() < 1.9 * LIST_LINE);
    panes.settle();
    assert_close(panes.scrolled_left(), 1.9 * LIST_LINE);
}

#[gpui_kit::test]
fn a_touchpad_scrolls_at_once(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    let swipe = ScrollDelta::Pixels(point(px(0.), px(-60.)));
    panes.wheel(LEFT, swipe);
    assert_close(panes.scrolled_left(), 60.);
    assert!(!panes.next_frame());
}

#[gpui_kit::test]
fn a_step_sideways_glides_too(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    let line = panes.line_height();
    panes.turn(RIGHT, 3.);
    panes.wheel(RIGHT, ScrollDelta::Lines(point(-3., 0.)));
    panes.settle();
    assert_close(-f32::from(panes.right.offset().x), 3. * line);
    assert_close(panes.scrolled_right(), 3. * line);
}

#[gpui_kit::test]
fn the_glide_takes_as_long_at_any_frame_rate(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    let glided = [(8, 6), (16, 3), (48, 1)].map(|(pause, frames)| {
        let start = panes.scrolled_left();
        panes.turn(LEFT, 10.);
        for _ in 0..frames {
            panes.frame_after(Duration::from_millis(pause));
        }
        let glided = panes.scrolled_left() - start;
        panes.settle();
        glided
    });
    assert!(glided[0] > 0.5 * 10. * LIST_LINE && glided[0] < 0.9 * 10. * LIST_LINE);
    assert_close(glided[0], glided[1]);
    assert_close(glided[0], glided[2]);
}

#[gpui_kit::test]
fn panes_glide_side_by_side_on_one_frame_callback(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    let line = panes.line_height();
    panes.turn(LEFT, 3.);
    panes.turn(LEFT, 3.);
    panes.turn(RIGHT, 3.);
    assert_eq!(panes.frame_after(FRAME), 1);
    panes.settle();
    assert_close(panes.scrolled_left(), 6. * LIST_LINE);
    assert_close(panes.scrolled_right(), 3. * line);
}

#[gpui_kit::test]
fn a_list_resting_on_its_last_item_glides_up(cx: &mut TestAppContext) {
    let mut panes = Panes::with_list(cx, ListAlignment::Bottom);
    let bottom = panes.scrolled_left();
    panes.turn(LEFT, -3.);
    assert!(panes.scrolled_left() < bottom);
    panes.settle();
    assert_close(panes.scrolled_left(), bottom - 3. * LIST_LINE);
}

/// Older messages arrive above while the wheel turns up.
#[gpui_kit::test]
fn items_added_above_keep_the_place(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.left.scroll_to(ListOffset {
        item_ix: 1,
        offset_in_item: px(0.),
    });
    panes.draw();
    panes.turn(LEFT, -8.);
    panes.left.splice(0..0, 20);
    panes.settle();
    let top = panes.left.logical_scroll_top();
    assert_eq!(top.item_ix, 17);
    assert_close(top.offset_in_item.into(), 4. * ROW_HEIGHT - 8. * LIST_LINE);
}

/// A sent message is replaced by the one the server confirmed.
#[gpui_kit::test]
fn a_replaced_item_below_keeps_the_place(cx: &mut TestAppContext) {
    let mut panes = Panes::with_list(cx, ListAlignment::Bottom);
    let bottom = panes.scrolled_left();
    panes.turn(LEFT, -1.);
    panes.left.splice(ROWS - 1..ROWS, 1);
    panes.settle();
    assert_close(panes.scrolled_left(), bottom - LIST_LINE);
}

#[gpui_kit::test]
fn a_list_that_is_never_drawn_again_stops_asking_for_frames(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.turn(LEFT, 3.);
    panes.left.splice(0..0, 1);
    let frames = (0..200)
        .take_while(|_| {
            panes.cx.executor().advance_clock(FRAME);
            panes.cx.update(|window, cx| window.simulate_next_frame(cx)) > 0
        })
        .count();
    assert!(frames < 20, "{frames}");
}

#[gpui_kit::test]
fn a_new_list_does_not_take_the_rest(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.turn(LEFT, 3.);
    panes.left.reset(ROWS);
    panes.settle();
    assert_eq!(panes.scrolled_left(), 0.);
}

#[gpui_kit::test]
fn a_new_list_drawn_before_the_next_frame_does_not_take_the_rest(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.turn(LEFT, 3.);
    panes.left.reset(ROWS);
    panes.redraw();
    panes.settle();
    assert_eq!(panes.scrolled_left(), 0.);
}

#[gpui_kit::test]
fn a_div_that_grows_during_the_glide_scrolls_into_its_new_rows(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.right_rows.set(5);
    panes.redraw();
    let line = panes.line_height();
    panes.turn(RIGHT, 10.);
    panes.right_rows.set(ROWS);
    panes.redraw();
    panes.settle();
    assert!(panes.scrolled_right() > 5. * ROW_HEIGHT - 200. + line);
}

#[gpui_kit::test]
fn a_list_that_shrinks_during_the_glide_still_reaches_its_end(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.turn(LEFT, 500.);
    panes.left_height.set(100.);
    panes.redraw();
    panes.settle();
    assert_close(panes.scrolled_left(), ROWS as f32 * ROW_HEIGHT - 100.);
}

/// A selection or a dragged slot follows what is under the pointer.
#[gpui_kit::test]
fn a_held_button_scrolls_at_once(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    let button = MouseButton::Left;
    panes
        .cx
        .simulate_mouse_down(LEFT, button, Modifiers::default());
    panes.turn(LEFT, 3.);
    assert_close(panes.scrolled_left(), 3. * LIST_LINE);
    assert!(!panes.next_frame());
    panes
        .cx
        .simulate_mouse_up(LEFT, button, Modifiers::default());
    panes.turn(LEFT, 3.);
    assert!(panes.scrolled_left() < 6. * LIST_LINE);
}

#[gpui_kit::test]
fn reduced_motion_jumps(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.cx.update(|_, cx| cx.set_reduce_motion(true));
    panes.turn(LEFT, 3.);
    assert_close(panes.scrolled_left(), 3. * LIST_LINE);
    assert!(!panes.next_frame());
}

#[gpui_kit::test]
fn a_click_a_key_or_a_touchpad_ends_the_glide(cx: &mut TestAppContext) {
    let ends: [fn(&mut Panes); 3] = [
        |panes| panes.cx.simulate_click(LEFT, Modifiers::default()),
        |panes| panes.cx.simulate_keystrokes("end"),
        |panes| {
            let still = ScrollDelta::Pixels(Point::default());
            panes.wheel(LEFT, still)
        },
    ];
    let mut panes = Panes::open(cx);
    for end in ends {
        let before = panes.scrolled_left();
        panes.turn(LEFT, 3.);
        let shown = panes.scrolled_left();
        assert!(shown < before + 3. * LIST_LINE, "nothing to end");
        end(&mut panes);
        panes.settle();
        assert_eq!(panes.scrolled_left(), shown);
    }
}

#[gpui_kit::test]
fn the_glide_stays_in_its_pane_when_the_pointer_leaves(cx: &mut TestAppContext) {
    let mut panes = Panes::open(cx);
    panes.turn(LEFT, 3.);
    panes.cx.simulate_event(MouseMoveEvent {
        position: RIGHT,
        ..Default::default()
    });
    panes.settle();
    assert_close(panes.scrolled_left(), 3. * LIST_LINE);
    assert_eq!(panes.scrolled_right(), 0.);
    let pointer = panes.cx.update(|window, _| window.mouse_position());
    assert_eq!(pointer, RIGHT);
}
