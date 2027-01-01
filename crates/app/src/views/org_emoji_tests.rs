use app_composer::views::org_emoji::{confirm_delete, emoji_picture, open_org_emoji};
use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};

use crate::app_state::AppState;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::{collect, mount};

fn opened(cx: &mut TestAppContext, file: &str) -> (VisualTestContext, Entity<AppState>) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1000.), px(800.)));
    collect(&mut visual, None);
    let mut png = std::io::Cursor::new(Vec::new());
    let still = image::RgbImage::from_pixel(40, 20, image::Rgb([200, 0, 0]));
    still.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let picture = emoji_picture(png.into_inner()).unwrap();
    visual.update(|window, cx| open_org_emoji(app.clone(), file, picture, window, cx));
    visual.run_until_parked();
    collect(&mut visual, None);
    (visual, app)
}

fn press(visual: &mut VisualTestContext, tag: &'static str) {
    let bounds = visual.debug_bounds(tag).expect(tag);
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    collect(visual, None);
}

fn notice(visual: &mut VisualTestContext, app: &Entity<AppState>) -> Option<String> {
    let text = |app: &AppState| Some(app.notice.as_ref()?.text.to_string());
    visual.read(|cx| text(app.read(cx)))
}

fn typed(visual: &mut VisualTestContext, name: &str) {
    visual.simulate_keystrokes("secondary-a");
    visual.simulate_input(name);
    visual.run_until_parked();
    collect(visual, None);
}

#[gpui_kit::test]
fn an_emoji_takes_the_name_of_its_file_and_is_offered(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, "Ship It");
    press(&mut visual, "org-emoji-add");
    assert!(visual.debug_bounds("org-emoji-form").is_none());
    assert_eq!(
        notice(&mut visual, &app).as_deref(),
        Some(":ship-it: was added")
    );
    let offered = visual.read(|cx| app.read(cx).offered_custom_emoji());
    assert!(offered.contains(&"ship-it;demo-ship-it".to_owned()));
}

#[gpui_kit::test]
fn a_name_that_does_not_fit_or_is_taken_adds_nothing(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, "team-party");
    let before = visual.read(|cx| app.read(cx).offered_custom_emoji());
    press(&mut visual, "org-emoji-add");
    typed(&mut visual, "Ship It");
    press(&mut visual, "org-emoji-add");
    assert!(visual.debug_bounds("org-emoji-form").is_some());
    assert_eq!(
        visual.read(|cx| app.read(cx).offered_custom_emoji()),
        before
    );
    typed(&mut visual, "ship-it");
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    collect(&mut visual, None);
    assert!(visual.debug_bounds("org-emoji-form").is_none());
}

#[gpui_kit::test]
fn deleting_an_emoji_asks_first(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (handle, app) = mount(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    collect(&mut visual, None);
    let key = "team-party;demo-party".to_owned();
    let offers = |visual: &mut VisualTestContext| {
        visual.read(|cx| app.read(cx).offered_custom_emoji().contains(&key))
    };
    visual.update(|window, cx| confirm_delete(app.clone(), key.clone(), window, cx));
    visual.run_until_parked();
    collect(&mut visual, None);
    assert!(offers(&mut visual));
    press(&mut visual, "confirm-delete-org-emoji");
    assert!(!offers(&mut visual));
    assert_eq!(
        notice(&mut visual, &app).as_deref(),
        Some(":team-party: deleted for your organization.")
    );
}
