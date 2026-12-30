use gpui_kit::{
    AppContext as _, Bounds, Context, InteractiveElement as _, IntoElement, Modifiers,
    ParentElement as _, Pixels, Render, ScrollDelta, ScrollHandle, ScrollWheelEvent,
    StatefulInteractiveElement as _, Styled as _, TestAppContext, TouchPhase, VisualTestContext,
    Window, div, left_to_right, mirrored, point, px, reading_key, set_mirrored_on_this_thread,
    size,
};

struct Row;

impl Render for Row {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let part = |name: &'static str| {
            div()
                .debug_selector(move || name.into())
                .w(px(50.))
                .h_full()
        };
        div()
            .flex()
            .size_full()
            .pl(px(10.))
            .child(part("first"))
            .child(left_to_right(
                div()
                    .debug_selector(|| "player".into())
                    .flex()
                    .w(px(100.))
                    .h_full()
                    .child(part("start").w(px(30.))),
            ))
            .child(part("corner").absolute().right(px(5.)).top_0())
    }
}

fn places(cx: &mut TestAppContext, from_right: bool) -> Vec<Bounds<Pixels>> {
    set_mirrored_on_this_thread(Some(from_right));
    let window = cx.open_window(size(px(400.), px(100.)), |_, _| Row);
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    visual.run_until_parked();
    let names = ["first", "player", "start", "corner"];
    let places = names.map(|name| visual.debug_bounds(name).expect(name));
    set_mirrored_on_this_thread(None);
    places.to_vec()
}

#[gpui_kit::test]
fn a_mirrored_window_starts_at_the_right(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let left =
        |places: Vec<Bounds<Pixels>>| places.iter().map(|place| place.left()).collect::<Vec<_>>();
    assert_eq!(
        left(places(cx, false)),
        [px(10.), px(60.), px(60.), px(345.)]
    );
    // The player moves with the row, what is in it still starts at its left.
    assert_eq!(
        left(places(cx, true)),
        [px(340.), px(240.), px(240.), px(5.)]
    );
}

#[test]
fn the_arrow_keys_follow_the_reading_direction() {
    assert!(!mirrored());
    assert_eq!(reading_key("left"), "left");
    set_mirrored_on_this_thread(Some(true));
    let keys = ["left", "right", "up"].map(reading_key);
    set_mirrored_on_this_thread(None);
    assert_eq!(keys, ["right", "left", "up"]);
}

struct Pages(ScrollHandle);

impl Render for Pages {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let page = |name: &'static str| {
            div()
                .debug_selector(move || name.into())
                .flex_none()
                .w(px(300.))
                .h_full()
        };
        div()
            .id("pages")
            .flex()
            .size_full()
            .overflow_x_scroll()
            .track_scroll(&self.0)
            .child(page("one"))
            .child(page("two"))
            .child(page("three"))
    }
}

#[gpui_kit::test]
fn a_mirrored_row_scrolls_from_its_start(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    set_mirrored_on_this_thread(Some(true));
    let handle = ScrollHandle::new();
    let scroll = handle.clone();
    let window = cx.open_window(size(px(400.), px(100.)), |_, _| Pages(scroll));
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    let mut left = |visual: &mut VisualTestContext, name| {
        visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        f32::from(visual.debug_bounds(name).expect(name).left())
    };
    assert_eq!(left(&mut visual, "one"), 100.);
    assert_eq!(handle.max_offset().x, px(500.));

    handle.set_offset(point(px(-300.), px(0.)));
    assert_eq!(left(&mut visual, "two"), 100.);

    // The content follows the fingers to the right, on to the next page.
    visual.simulate_event(ScrollWheelEvent {
        position: point(px(50.), px(50.)),
        delta: ScrollDelta::Pixels(point(px(40.), px(0.))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        ..Default::default()
    });
    assert_eq!(left(&mut visual, "two"), 140.);

    handle.scroll_to_item(2);
    left(&mut visual, "three");
    assert_eq!(left(&mut visual, "three"), 0.);
    handle.scroll_to_item(0);
    left(&mut visual, "one");
    assert_eq!(left(&mut visual, "one"), 100.);
    set_mirrored_on_this_thread(None);
}
