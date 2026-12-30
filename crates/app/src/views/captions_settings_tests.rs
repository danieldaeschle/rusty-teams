use app_call::views::call_record::open_captions_settings;
use app_call_model::caption_style::CaptionColor;
use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, px, size};

use crate::layout_guard::frames::{collect, mount};

#[gpui_kit::test]
fn a_light_background_turns_the_white_captions_black(cx: &mut TestAppContext) {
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
        (CaptionColor::Black, CaptionColor::White)
    );
    assert_eq!(
        pick("captions-text-yellow"),
        (CaptionColor::Yellow, CaptionColor::Black)
    );
    assert_eq!(
        pick("captions-background-blue"),
        (CaptionColor::Yellow, CaptionColor::Blue)
    );
}
