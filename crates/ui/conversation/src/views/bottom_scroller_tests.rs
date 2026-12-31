//! The message scroller of a Threads feed and of the thread pane rests against the bottom when its
//! rows are shorter than the view, and its jump button keeps clicks from the rows. These tests live here because `vendor/` is outside the workspace.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::{
    AccessibleAction, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    Modifiers, ParentElement as _, ScrollDelta, ScrollWheelEvent, StatefulInteractiveElement as _,
    Styled as _, TestAppContext, VisualTestContext, Window, WindowOptions, div, point, px, size,
};

struct Host {
    state: Entity<MessageScrollerState>,
    bottom_aligned: bool,
}

impl gpui_kit::Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            MessageScroller::new("hosted", self.state.clone(), |_, _, _| {
                div().h(px(50.)).w_full()
            })
            .scrollbar(false)
            .jump_button(false)
            .bottom_aligned(self.bottom_aligned),
        )
    }
}

fn settle(visual: &mut VisualTestContext) {
    for _ in 0..4 {
        visual.update(|window, _| window.refresh());
        visual.run_until_parked();
    }
}

fn hosted(
    cx: &mut TestAppContext,
    rows: usize,
    bottom_aligned: bool,
) -> (Entity<MessageScrollerState>, VisualTestContext) {
    cx.update(gpui_kit::init);
    let state = cx.new(|cx| MessageScrollerState::new(rows, cx));
    let host_state = state.clone();
    let handle = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
            cx.new(|_| Host {
                state: host_state,
                bottom_aligned,
            })
        })
        .unwrap()
        .0
    });
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(300.), px(400.)));
    settle(&mut visual);
    (state, visual)
}

#[gpui_kit::test]
fn a_short_bottom_aligned_list_rests_at_the_bottom(cx: &mut TestAppContext) {
    let (state, mut visual) = hosted(cx, 3, true);
    visual.update(|_, cx| {
        let state = state.read(cx);
        // Three rows of 50 px in a 400 px view: the free room is above them.
        let first = state.item_bounds(0).expect("first row");
        let last = state.item_bounds(2).expect("last row");
        assert!(first.top() > px(150.), "first row {first:?}");
        assert!(last.bottom() > px(380.), "last row {last:?}");
        // The first row is the top of the view, not the sentinel past the last row.
        assert_eq!(state.top_item(), 0);
        assert!(!state.is_scrolled_from_top());
        assert!(!state.is_scrolled_up());
    });
}

#[gpui_kit::test]
fn a_short_top_aligned_list_keeps_its_rows_at_the_top(cx: &mut TestAppContext) {
    let (state, mut visual) = hosted(cx, 3, false);
    visual.update(|_, cx| {
        let first = state.read(cx).item_bounds(0).expect("first row");
        assert!(first.top() < px(20.), "first row {first:?}");
    });
}

struct JumpHost {
    state: Entity<MessageScrollerState>,
    jumps: Rc<Cell<usize>>,
    row_clicks: Rc<Cell<usize>>,
}

impl gpui_kit::Render for JumpHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (jumps, row_clicks) = (self.jumps.clone(), self.row_clicks.clone());
        let rows = MessageScroller::new("hosted", self.state.clone(), move |row, _, _| {
            let clicks = row_clicks.clone();
            div()
                .id(row)
                .h(px(50.))
                .w_full()
                .on_click(move |_, _, _| clicks.set(clicks.get() + 1))
        });
        div().size_full().child(
            rows.force_jump_button(true)
                .with_jump_button_label("Jump")
                .on_jump(move |_, _| jumps.set(jumps.get() + 1)),
        )
    }
}

#[gpui_kit::test]
fn the_jump_button_takes_the_clicks_and_not_the_wheel(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let state = cx.new(|cx| MessageScrollerState::new(40, cx));
    let (jumps, row_clicks) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let host = JumpHost {
        state: state.clone(),
        jumps: jumps.clone(),
        row_clicks: row_clicks.clone(),
    };
    let (_, visual) = cx.add_window_view(move |window, _| {
        window.activate_a11y_for_test();
        host
    });
    settle(visual);
    visual.update(|window, cx| {
        window.request_a11y_action_for_test("Jump", AccessibleAction::Click, cx);
    });
    assert_eq!((jumps.get(), row_clicks.get()), (1, 0));

    let size = visual.update(|window, _| window.viewport_size());
    let on_button = point(size.width / 2., size.height - px(24.));
    visual.simulate_click(on_button, Modifiers::default());
    assert_eq!((jumps.get(), row_clicks.get()), (2, 0));
    assert!(!state.read_with(visual, |state, _| state.is_scrolled_up()));
    visual.simulate_event(ScrollWheelEvent {
        position: on_button,
        delta: ScrollDelta::Pixels(point(px(0.), px(200.))),
        ..Default::default()
    });
    settle(visual);
    assert!(state.read_with(visual, |state, _| state.is_scrolled_up()));
}
