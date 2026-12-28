//! A list that rests on its last item (`ListAlignment::Bottom`), like a chat. The position of its
//! view is "past the last row" there, and what reads it must not take that for a row. These tests
//! live here because the vendored gpui does not build its own tests in this workspace.

use gpui_kit::{
    Context, IntoElement, ListAlignment, ListState, Render, Styled as _, TestAppContext,
    VisualTestContext, Window, div, list, px,
};

const ROWS: usize = 100;
const ROW_HEIGHT: f32 = 50.;
const VIEW_HEIGHT: f32 = 200.;

struct Host {
    list: ListState,
    padding: f32,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        list(self.list.clone(), |_, _, _| {
            div()
                .h(px(ROW_HEIGHT))
                .w_full()
                .flex_none()
                .into_any_element()
        })
        .w(px(200.))
        .h(px(VIEW_HEIGHT))
        .py(px(self.padding))
    }
}

fn open(cx: &mut TestAppContext, alignment: ListAlignment) -> (ListState, VisualTestContext) {
    open_padded(cx, alignment, 0.)
}

fn open_padded(
    cx: &mut TestAppContext,
    alignment: ListAlignment,
    padding: f32,
) -> (ListState, VisualTestContext) {
    cx.update(gpui_kit::init);
    let list = ListState::new(ROWS, alignment, px(400.)).measure_all();
    let host = Host {
        list: list.clone(),
        padding,
    };
    let (_, cx) = cx.add_window_view(move |_, _| host);
    let mut cx = cx.clone();
    draw(&mut cx);
    (list, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Draws again after something outside the list changed.
fn redraw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    draw(cx);
}

fn scrolled(list: &ListState) -> f32 {
    -f32::from(list.scroll_px_offset_for_scrollbar().y)
}

#[track_caller]
fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 0.1,
        "{actual} is not {expected}"
    );
}

#[gpui_kit::test]
fn a_list_resting_on_its_last_item_reports_the_first_row_in_view(cx: &mut TestAppContext) {
    let (list, _cx) = open(cx, ListAlignment::Bottom);
    // 200 px of 50 px rows: the last four rows are in view.
    assert_eq!(list.logical_scroll_top().item_ix, ROWS);
    let top = list.shown_scroll_top();
    assert_eq!(top.item_ix, ROWS - 4);
    assert_eq!(top.offset_in_item, px(0.));
    let last = list.bounds_for_item(ROWS - 1).expect("the last row");
    assert_close(
        f32::from(last.bottom()),
        f32::from(list.viewport_bounds().bottom()),
    );
}

#[gpui_kit::test]
fn a_list_resting_on_its_last_item_knows_which_rows_are_out_of_view(cx: &mut TestAppContext) {
    let (list, _cx) = open(cx, ListAlignment::Bottom);
    assert_eq!(list.item_is_above_viewport(0), Some(true));
    assert_eq!(list.item_is_above_viewport(ROWS - 1), Some(false));
    assert_eq!(list.item_is_below_viewport(0), Some(false));
    assert_eq!(list.item_is_below_viewport(ROWS - 1), Some(false));
}

#[gpui_kit::test]
fn scrolling_up_from_the_end_moves_by_the_distance(cx: &mut TestAppContext) {
    let (list, mut cx) = open(cx, ListAlignment::Bottom);
    let end = scrolled(&list);
    list.scroll_by(px(-100.));
    draw(&mut cx);
    assert_close(scrolled(&list), end - 100.);
}

#[gpui_kit::test]
fn a_list_shorter_than_its_view_rests_at_the_bottom(cx: &mut TestAppContext) {
    let (list, mut cx) = open(cx, ListAlignment::Bottom);
    list.splice(0..ROWS, 2);
    redraw(&mut cx);
    let view = list.viewport_bounds();
    // Two rows of 50 px in 200 px: the free room is above the rows.
    let first = list.bounds_for_item(0).expect("the first row");
    let last = list.bounds_for_item(1).expect("the last row");
    assert_close(f32::from(first.top() - view.top()), 100.);
    assert_close(f32::from(last.bottom()), f32::from(view.bottom()));
    assert_eq!(list.shown_scroll_top().item_ix, 0);
}

#[gpui_kit::test]
fn a_list_keeps_its_end_when_it_stops_being_bottom_aligned(cx: &mut TestAppContext) {
    let (list, mut cx) = open(cx, ListAlignment::Bottom);
    let end = scrolled(&list);
    list.set_alignment(ListAlignment::Top);
    redraw(&mut cx);
    assert_close(scrolled(&list), end);
}

#[gpui_kit::test]
fn the_padding_lies_between_the_last_row_and_the_edge(cx: &mut TestAppContext) {
    let (list, _cx) = open_padded(cx, ListAlignment::Bottom, 8.);
    let last = list.bounds_for_item(ROWS - 1).expect("the last row");
    let end = list.viewport_bounds().bottom();
    assert_close(f32::from(end - last.bottom()), 8.);
}
