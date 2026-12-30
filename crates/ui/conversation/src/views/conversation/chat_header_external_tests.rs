use std::sync::Arc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Entity, TestAppContext, VisualTestContext, WindowOptions, px, size,
};
use store::Store;

use super::ConversationView;
use super::chat_header_actions::EXTERNAL_BADGE;
use crate::app_state::{AppState, Mode, Selection};

const WIDE: f32 = 1400.;

struct Chat {
    app: Entity<AppState>,
    view: Entity<ConversationView>,
}

impl Chat {
    fn open(cx: &mut TestAppContext, selection: Selection) -> (Self, VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let app = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.selection = Some(selection);
                state
            })
        });
        let (window, view) = cx.update(|cx| {
            crate::agents::install(app.clone(), cx);
            let app = app.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let chat = Chat { app, view };
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_resize(size(px(WIDE), px(800.)));
        chat.draw(&mut visual);
        (chat, visual)
    }

    fn draw(&self, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
        cx.update(|window, cx| window.render_frame(cx));
    }

    fn change(&self, cx: &mut VisualTestContext, change: impl FnOnce(&mut AppState)) {
        self.app.update(cx, |state, cx| {
            change(state);
            state.changed(cx);
        });
        self.draw(cx);
    }

    fn shows_external_badge(&self, cx: &mut VisualTestContext) -> bool {
        cx.debug_bounds(EXTERNAL_BADGE).is_some()
    }
}

#[gpui_kit::test]
fn a_group_chat_with_an_external_member_shows_the_external_badge(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let (chat, mut visual) = Chat::open(cx, Selection::Chat(crate::demo::RELEASE_CHAT.to_owned()));
    assert!(!chat.shows_external_badge(&mut visual));
    chat.change(&mut visual, |state| {
        state.directory.external.insert(
            crate::demo::MARA_ID.to_owned(),
            Some("Other Corp".to_owned()),
        );
    });
    assert!(
        chat.shows_external_badge(&mut visual),
        "group chat with an external member"
    );
}

#[gpui_kit::test]
fn a_direct_chat_with_an_external_person_shows_the_external_badge(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let (chat, mut visual) = Chat::open(cx, Selection::Chat("demo-chat-jonas".to_owned()));
    assert!(!chat.shows_external_badge(&mut visual));
    chat.change(&mut visual, |state| {
        state.directory.external.insert(
            crate::demo::JONAS_ID.to_owned(),
            Some("Other Corp".to_owned()),
        );
    });
    assert!(
        chat.shows_external_badge(&mut visual),
        "direct chat with an external person"
    );
}
