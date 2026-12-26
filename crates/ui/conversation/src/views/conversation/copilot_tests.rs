use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Entity, TestAppContext, VisualTestContext, WindowOptions, px, size,
};
use store::Store;

use super::ConversationView;
use super::agents_chat::AGENTS_CHAT_BUTTON_TAG;
use super::chat_header_actions::{
    CHAT_HEADER_COPILOT_TAG, CHAT_HEADER_FIND_TAG, CHAT_HEADER_MORE_TAG,
};
use super::copilot::COPILOT_PANE_TAG;
use crate::agents::fixtures::write_with_test_agent;
use crate::app_state::{AppState, Mode, Selection, TestAccount};

const WIDE: f32 = 1400.;
const FOLDED: f32 = 460.;
const MENU_ROWS_SCANNED: usize = 8;

/// An open chat of a work account, outside demo mode.
struct Chat {
    app: Entity<AppState>,
    view: Entity<ConversationView>,
}

impl Chat {
    fn open(cx: &mut TestAppContext) -> (Self, VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let app = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.selection = Some(crate::demo::first_selection());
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
        chat.resize(&mut visual, WIDE);
        (chat, visual)
    }

    fn draw(&self, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
        cx.update(|window, cx| window.render_frame(cx));
    }

    fn resize(&self, cx: &mut VisualTestContext, width: f32) {
        cx.simulate_resize(size(px(width), px(800.)));
        self.draw(cx);
    }

    fn change(&self, cx: &mut VisualTestContext, change: impl FnOnce(&mut AppState)) {
        self.app.update(cx, |state, cx| {
            change(state);
            state.changed(cx);
        });
        self.draw(cx);
    }

    fn write_with_own_agent(&self, cx: &mut VisualTestContext, own: bool) {
        cx.update(|_, cx| write_with_test_agent(own, cx));
        self.draw(cx);
    }

    fn toggle_pane(&self, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            self.view
                .update(cx, |view, cx| view.toggle_copilot(window, cx))
        });
        self.draw(cx);
    }

    fn has_button(&self, cx: &mut VisualTestContext) -> bool {
        cx.debug_bounds(CHAT_HEADER_COPILOT_TAG).is_some()
    }

    /// Whether the More menu of the folded header names `label`.
    fn more_menu_has(&self, cx: &mut VisualTestContext, label: &str) -> bool {
        cx.update(|window, cx| window.click(CHAT_HEADER_MORE_TAG, cx));
        self.draw(cx);
        let found = cx.update(|window, _| {
            let menu = window.within("popup-menu");
            (0..MENU_ROWS_SCANNED)
                .filter_map(|index| menu.try_find(index))
                .any(|item| item.label() == Some(label))
        });
        cx.simulate_keystrokes("escape");
        self.draw(cx);
        found
    }
}

#[gpui_kit::test]
fn the_header_offers_copilot_only_when_somebody_can_answer(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let (chat, mut cx) = Chat::open(cx);
    let cx = &mut cx;
    for own_agent in [false, true] {
        chat.write_with_own_agent(cx, own_agent);
        for demo in [false, true] {
            for licence in [None, Some(true), Some(false)] {
                for refused in [false, true] {
                    chat.change(cx, |state| {
                        state.mode.demo = demo;
                        state.copilot_licence = licence;
                        state.copilot_refused = refused;
                    });
                    let expected = own_agent || demo || licence.unwrap_or(!refused);
                    assert_eq!(
                        chat.has_button(cx),
                        expected,
                        "own agent {own_agent}, demo {demo}, licence {licence:?}, refused {refused}"
                    );
                    assert!(cx.debug_bounds(CHAT_HEADER_FIND_TAG).is_some());
                }
            }
        }
    }
}

#[gpui_kit::test]
fn guests_and_personal_accounts_get_the_button_only_with_an_own_agent(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let (chat, mut cx) = Chat::open(cx);
    let cx = &mut cx;
    for account in [TestAccount::Guest, TestAccount::Personal] {
        for licence in [None, Some(true), Some(false)] {
            chat.change(cx, |state| {
                state.set_test_account(account);
                state.copilot_licence = licence;
            });
            for own_agent in [false, true] {
                chat.write_with_own_agent(cx, own_agent);
                assert_eq!(
                    chat.has_button(cx),
                    own_agent,
                    "{account:?}, licence {licence:?}, own agent {own_agent}"
                );
            }
        }
    }
}

/// The shell draws the conversation from its cache until the view asks for a new frame.
#[gpui_kit::test]
fn choosing_an_own_agent_redraws_the_header(cx: &mut TestAppContext) {
    let (chat, mut cx) = Chat::open(cx);
    let cx = &mut cx;
    chat.change(cx, |state| state.copilot_licence = Some(false));
    let redraws = Rc::new(Cell::new(0));
    cx.update(|_, cx| {
        let redraws = redraws.clone();
        cx.observe(&chat.view, move |_, _| redraws.set(redraws.get() + 1))
            .detach();
    });
    for own_agent in [true, false] {
        redraws.set(0);
        chat.write_with_own_agent(cx, own_agent);
        assert!(redraws.get() > 0, "own agent {own_agent}");
        assert_eq!(chat.has_button(cx), own_agent);
    }
}

#[gpui_kit::test]
fn the_folded_header_leaves_copilot_out_of_its_menu_too(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let (chat, mut cx) = Chat::open(cx);
    let cx = &mut cx;
    chat.resize(cx, FOLDED);
    assert!(
        cx.debug_bounds(CHAT_HEADER_FIND_TAG).is_none(),
        "not folded"
    );
    let label = chat.view.read_with(cx, |view, cx| view.copilot_label(cx));
    let find = crate::find_in_chat::find_in_chat();
    for (licence, offered) in [(Some(true), true), (Some(false), false)] {
        chat.change(cx, |state| state.copilot_licence = licence);
        assert_eq!(chat.more_menu_has(cx, &label), offered, "{licence:?}");
        assert!(chat.more_menu_has(cx, &find), "{licence:?}");
    }
}

/// The button and its place in the folded header's menu.
#[gpui_kit::test]
fn the_agents_button_in_place_of_copilot_needs_no_licence(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let (chat, mut cx) = Chat::open(cx);
    let cx = &mut cx;
    chat.change(cx, |state| state.copilot_licence = Some(false));
    for shown in [true, false] {
        cx.update(|_, cx| {
            crate::agents::runs_handle(cx)
                .unwrap()
                .update(cx, |runs, cx| {
                    runs.update_settings(
                        |settings| settings.show_agents_instead_of_copilot = shown,
                        cx,
                    )
                })
        });
        chat.resize(cx, WIDE);
        assert_eq!(cx.debug_bounds(AGENTS_CHAT_BUTTON_TAG).is_some(), shown);
        assert!(!chat.has_button(cx));
        let label = chat.view.read_with(cx, |view, cx| view.copilot_label(cx));
        chat.resize(cx, FOLDED);
        assert_eq!(chat.more_menu_has(cx, &label), shown);
    }
}

#[gpui_kit::test]
fn an_open_pane_stays_until_it_is_closed(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let (chat, mut cx) = Chat::open(cx);
    let cx = &mut cx;
    chat.toggle_pane(cx);
    chat.change(cx, |state| state.copilot_licence = Some(false));
    assert!(cx.debug_bounds(COPILOT_PANE_TAG).is_some());
    assert!(chat.has_button(cx));

    chat.toggle_pane(cx);
    assert!(cx.debug_bounds(COPILOT_PANE_TAG).is_none());
    assert!(!chat.has_button(cx));
}

#[gpui_kit::test]
fn another_chat_does_not_inherit_the_open_pane(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let (chat, mut cx) = Chat::open(cx);
    let cx = &mut cx;
    chat.toggle_pane(cx);
    chat.change(cx, |state| state.copilot_licence = Some(false));
    chat.app.update(cx, |state, cx| {
        state.select(Selection::Chat("demo-chat-mara".to_owned()), cx)
    });
    chat.draw(cx);
    assert!(cx.debug_bounds(COPILOT_PANE_TAG).is_none());
    assert!(!chat.has_button(cx));
}
