//! A screen reader's press on a control that is scrolled out of view (`click_a11y_node` in the
//! vendored gpui, whose own tests do not build in this workspace).

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::{
    AccessibleAction, AnyElement, AppContext as _, Context, Div, Entity, InteractiveElement as _,
    IntoElement, ListAlignment, ListOffset, ListState, ParentElement as _, Render, Role,
    ScrollHandle, StatefulInteractiveElement as _, StyleRefinement, Styled as _, TestAppContext,
    Window, div, list, point, px, set_mirrored_on_this_thread,
};

const AREA: f32 = 200.;
const TARGET: &str = "Target";

/// How often a press reached the control, and what lies around it.
#[derive(Clone, Default)]
struct Clicks {
    target: Rc<Cell<usize>>,
    around: Rc<Cell<usize>>,
}

type Arrange = Rc<dyn Fn(Clicks) -> AnyElement>;

struct Screen {
    arrange: Arrange,
    clicks: Clicks,
}

impl Render for Screen {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let around = self.clicks.around.clone();
        div()
            .id("around")
            .size_full()
            .p(px(100.))
            .on_click(move |_, _, _| around.set(around.get() + 1))
            .child((self.arrange)(self.clicks.clone()))
    }
}

fn target(clicks: Clicks) -> Div {
    let pressed = clicks.target;
    div().flex_none().child(
        div()
            .id("target")
            .role(Role::Button)
            .aria_label(TARGET)
            .size(px(40.))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                pressed.set(pressed.get() + 1);
            }),
    )
}

fn space(length: f32) -> Div {
    div().flex_none().w(px(length)).h(px(length))
}

fn area() -> Div {
    div().w(px(AREA)).h(px(AREA)).flex_none()
}

/// Presses the control as a screen reader does. Returns the clicks on it and those around it.
fn press(
    cx: &mut TestAppContext,
    arrange: impl Fn(Clicks) -> AnyElement + 'static,
) -> (usize, usize) {
    cx.update(gpui_kit::init);
    let clicks = Clicks::default();
    let view = Screen {
        arrange: Rc::new(arrange),
        clicks: clicks.clone(),
    };
    let (_, visual) = cx.add_window_view(move |window, _| {
        window.activate_a11y_for_test();
        view
    });
    visual.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        window.request_a11y_action_for_test(TARGET, AccessibleAction::Click, cx);
    });
    (clicks.target.get(), clicks.around.get())
}

fn below(clicks: Clicks) -> AnyElement {
    let rows = div().id("rows").w(px(AREA)).h(px(AREA)).flex_none();
    rows.overflow_y_scroll()
        .child(space(500.))
        .child(target(clicks))
        .child(space(500.))
        .into_any_element()
}

fn beside(clicks: Clicks) -> AnyElement {
    let columns = div().id("columns").w(px(AREA)).h(px(AREA)).flex_none();
    columns
        .flex()
        .overflow_x_scroll()
        .child(space(500.))
        .child(target(clicks))
        .child(space(500.))
        .into_any_element()
}

#[gpui_kit::test]
fn a_control_below_or_beside_what_shows_is_pressed(cx: &mut TestAppContext) {
    assert_eq!(press(cx, below), (1, 0));
    assert_eq!(press(cx, beside), (1, 0));
}

#[gpui_kit::test]
fn a_control_beside_what_shows_is_pressed_when_mirrored(cx: &mut TestAppContext) {
    set_mirrored_on_this_thread(Some(true));
    let clicks = press(cx, beside);
    set_mirrored_on_this_thread(None);
    assert_eq!(clicks, (1, 0));
}

#[gpui_kit::test]
fn every_area_around_the_control_scrolls(cx: &mut TestAppContext) {
    let arrange = |clicks: Clicks| {
        let outer = div().id("outer").w(px(AREA)).h(px(AREA));
        let inner = [below(clicks.clone()), space(500.).into_any_element()];
        outer
            .overflow_y_scroll()
            .child(space(700.))
            .children(inner)
            .into_any_element()
    };
    assert_eq!(press(cx, arrange), (1, 0));
}

#[gpui_kit::test]
fn a_control_that_shows_in_part_is_pressed_there(cx: &mut TestAppContext) {
    // Its middle is cut off, and nothing scrolls.
    let clipped = |clicks: Clicks| {
        let rows = area().overflow_hidden().child(space(AREA - 10.));
        rows.child(target(clicks)).into_any_element()
    };
    assert_eq!(press(cx, clipped), (1, 0));
    let scrolls = |clicks: Clicks| {
        let rows = div().id("rows").w(px(AREA)).h(px(AREA));
        rows.overflow_y_scroll()
            .child(space(AREA - 10.))
            .child(target(clicks))
            .into_any_element()
    };
    assert_eq!(press(cx, scrolls), (1, 0));
}

#[gpui_kit::test]
fn a_control_that_cannot_be_shown_is_not_pressed_and_nothing_else_is(cx: &mut TestAppContext) {
    let arrange = |clicks: Clicks| {
        let rows = area().overflow_hidden().child(space(AREA + 10.));
        rows.child(target(clicks)).into_any_element()
    };
    assert_eq!(press(cx, arrange), (0, 0));
}

/// A fixed header lies over the first rows, as in the agenda of the calendar.
#[gpui_kit::test]
fn a_control_under_a_fixed_header_is_pressed(cx: &mut TestAppContext) {
    let under_header = |space_before: f32, scrolled: f32| {
        let handle = ScrollHandle::new();
        handle.set_offset(point(px(0.), px(-scrolled)));
        move |clicks: Clicks| {
            let rows = div().id("rows").size_full().overflow_y_scroll();
            let header = div().absolute().top_0().w_full().h(px(60.)).occlude();
            let rows = rows
                .track_scroll(&handle)
                .child(space(space_before))
                .child(target(clicks))
                .child(space(500.));
            let shown = area().relative().child(rows).child(header);
            shown.into_any_element()
        }
    };
    for (space_before, scrolled) in [(500., 0.), (300., 300.), (300., 320.)] {
        assert_eq!(press(cx, under_header(space_before, scrolled)), (1, 0));
    }
    // The first row cannot leave the header, and what lies there is not pressed instead.
    assert_eq!(press(cx, under_header(0., 0.)), (0, 0));
}

/// The control lies `before` down in the inner area, which is out of view in the outer one.
fn nested(outer: &ScrollHandle, inner: &ScrollHandle, before: f32) -> Arrange {
    let (outer, inner) = (outer.clone(), inner.clone());
    Rc::new(move |clicks| {
        let rows = div().id("inner").w(px(AREA)).h(px(AREA)).flex_none();
        let rows = rows
            .overflow_y_scroll()
            .track_scroll(&inner)
            .child(space(before))
            .child(target(clicks))
            .child(space(500.));
        let page = div().id("outer").w(px(AREA)).h(px(AREA));
        page.overflow_y_scroll()
            .track_scroll(&outer)
            .child(space(500.))
            .child(rows)
            .child(space(500.))
            .into_any_element()
    })
}

#[gpui_kit::test]
fn an_area_that_shows_the_control_does_not_scroll(cx: &mut TestAppContext) {
    let (outer, inner) = (ScrollHandle::new(), ScrollHandle::new());
    let arrange = nested(&outer, &inner, 120.);
    assert_eq!(press(cx, move |clicks| arrange(clicks)), (1, 0));
    assert_eq!(inner.offset().y, px(0.));
    assert!(outer.offset().y < px(0.));
}

/// The area is higher than what shows of it, and the control is in its part below that.
#[gpui_kit::test]
fn a_control_in_the_cut_off_part_of_an_area_is_pressed(cx: &mut TestAppContext) {
    let arrange = |clicks: Clicks| {
        let rows = div().id("rows").w_full().h(px(2. * AREA)).flex_none();
        let rows = rows
            .overflow_y_scroll()
            .child(space(AREA + 100.))
            .child(target(clicks))
            .child(space(500.));
        area().overflow_hidden().child(rows).into_any_element()
    };
    assert_eq!(press(cx, arrange), (1, 0));
}

/// A press in the chat while a dialog is open.
#[gpui_kit::test]
fn nothing_scrolls_behind_a_dialog(cx: &mut TestAppContext) {
    for before in [120., 500.] {
        let (outer, inner) = (ScrollHandle::new(), ScrollHandle::new());
        let page = nested(&outer, &inner, before);
        let arrange = move |clicks: Clicks| {
            let dialog = div().absolute().size_full().top_0().left_0().occlude();
            let shown = area().relative().child(page(clicks)).child(dialog);
            shown.into_any_element()
        };
        assert_eq!(press(cx, arrange), (0, 0));
        assert_eq!((outer.offset().y, inner.offset().y), (px(0.), px(0.)));
    }
}

struct Rows {
    state: ListState,
    clicks: Clicks,
}

impl Render for Rows {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let clicks = self.clicks.clone();
        list(self.state.clone(), move |row, _, _| match row {
            3 => div()
                .child(space(100.))
                .child(target(clicks.clone()))
                .child(space(100.))
                .into_any_element(),
            _ => space(50.).into_any_element(),
        })
        .size_full()
    }
}

struct Cached {
    rows: Entity<Rows>,
    around: Rc<Cell<usize>>,
}

impl Render for Cached {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let around = self.around.clone();
        let style = StyleRefinement::default().size_full();
        div()
            .id("around")
            .size_full()
            .p(px(100.))
            .on_click(move |_, _, _| around.set(around.get() + 1))
            .child(area().child(self.rows.clone().cached(style)))
    }
}

/// Of the middle row only the start or the end shows. The view keeps what it drew before.
#[gpui_kit::test]
fn a_row_of_a_list_in_a_cached_view_is_pressed(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for alignment in [ListAlignment::Top, ListAlignment::Bottom] {
        let clicks = Clicks::default();
        let around = clicks.around.clone();
        let state = ListState::new(7, alignment, px(400.)).measure_all();
        let rows = Rows {
            state,
            clicks: clicks.clone(),
        };
        let (_, visual) = cx.add_window_view(move |window, cx| {
            window.activate_a11y_for_test();
            let rows = cx.new(|_| rows);
            Cached { rows, around }
        });
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window.draw(cx).clear(cx);
            window.request_a11y_action_for_test(TARGET, AccessibleAction::Click, cx);
        });
        assert_eq!((clicks.target.get(), clicks.around.get()), (1, 0));
    }
}

struct LongChat {
    state: ListState,
    clicks: Clicks,
}

/// The row of a long message, which starts with the control.
const LONG_MESSAGE: usize = 30;

impl Render for LongChat {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let clicks = self.clicks.clone();
        let rows = list(self.state.clone(), move |row, _, _| match row {
            LONG_MESSAGE => div()
                .child(target(clicks.clone()))
                .child(space(900.))
                .into_any_element(),
            _ => space(50.).into_any_element(),
        });
        area().child(rows.size_full())
    }
}

/// The rows between the first ones and the long message were never drawn, so their heights are
/// not known.
#[gpui_kit::test]
fn a_control_at_the_start_of_a_long_message_is_pressed(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let clicks = Clicks::default();
    let state = ListState::new(60, ListAlignment::Top, px(100.));
    let chat = LongChat {
        state: state.clone(),
        clicks: clicks.clone(),
    };
    let (_, visual) = cx.add_window_view(move |window, _| {
        window.activate_a11y_for_test();
        chat
    });
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        state.scroll_to(ListOffset {
            item_ix: LONG_MESSAGE,
            offset_in_item: px(700.),
        });
        window.refresh();
        window.draw(cx).clear(cx);
        window.request_a11y_action_for_test(TARGET, AccessibleAction::Click, cx);
    });
    assert_eq!(clicks.target.get(), 1);
    assert_eq!(state.logical_scroll_top().item_ix, LONG_MESSAGE);
}
