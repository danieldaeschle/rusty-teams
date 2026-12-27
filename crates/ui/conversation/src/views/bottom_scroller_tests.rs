//! The message scroller of a Threads feed and of the thread pane rests against the bottom when its
//! rows are shorter than the view. These tests live here because `vendor/` is outside the workspace.

use gpui_kit::component::message_scroller::{MessageScroller, MessageScrollerState};
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, ParentElement as _, Styled as _, TestAppContext,
    VisualTestContext, Window, WindowOptions, div, px, size,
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
