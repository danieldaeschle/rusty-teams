use app_call::views::call_record::open_captions_settings;
use app_call_model::caption_style::{CaptionColor, CaptionHeight};
use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, px, size};

use crate::layout_guard::frames::{collect, mount};

#[gpui_kit::test]
fn the_captions_take_the_picked_colours_and_leave_the_other_one(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    visual.update(|window, cx| open_captions_settings(&app, window, cx));
    collect(&mut visual, None);
    let mut pick = |tag: &'static str| {
        let bounds = visual.debug_bounds(tag).expect(tag);
        visual.simulate_click(bounds.center(), Modifiers::default());
        collect(&mut visual, None);
        let colors = visual.read(|cx| app.read(cx).call_view.caption_colors);
        (colors.text(), colors.background())
    };

    assert_eq!(
        pick("captions-background-white"),
        (CaptionColor::White, CaptionColor::White)
    );
    assert_eq!(
        pick("captions-text-red"),
        (CaptionColor::Red, CaptionColor::White)
    );
    assert_eq!(
        pick("captions-background-blue"),
        (CaptionColor::Red, CaptionColor::Blue)
    );
}

#[gpui_kit::test]
fn the_height_and_the_profanity_filter_are_set_in_the_captions_settings(cx: &mut TestAppContext) {
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(900.)));
    visual.update(|window, cx| open_captions_settings(&app, window, cx));
    collect(&mut visual, None);
    let mut press = |tag: &'static str| {
        let bounds = visual.debug_bounds(tag).expect(tag);
        visual.simulate_click(bounds.center(), Modifiers::default());
        collect(&mut visual, None);
        visual.read(|cx| {
            let state = app.read(cx);
            (state.call_view.caption_height, state.filters_profanity())
        })
    };

    assert_eq!(press("captions-height-large"), (CaptionHeight::Large, true));
    assert_eq!(
        press("captions-settings-filter-profanity"),
        (CaptionHeight::Large, false)
    );
    assert_eq!(
        press("captions-settings-filter-profanity"),
        (CaptionHeight::Large, true)
    );
}
