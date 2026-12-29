use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    App, AppContext as _, Bounds, Entity, Pixels, Subscription, TestAppContext, VisualTestContext,
    Window, WindowOptions, px, size,
};
use store::Store;

use super::ConversationView;
use crate::app_state::{AppState, Mode, Selection};
use crate::views::composer::{COMPOSER_SEND_TAG, Composer, ComposerEvent};

const THREAD_ROOT: &str = "u2";
const COVERED: f32 = 560.;
const BESIDE: f32 = 1400.;

type Sent = Rc<RefCell<Vec<String>>>;

struct Chat {
    view: Entity<ConversationView>,
    sent: Sent,
    subscriptions: Vec<Subscription>,
}

impl Chat {
    fn open(cx: &mut TestAppContext, width: f32) -> (Self, VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let app = cx.update(|cx| {
            cx.new(|_| {
                let mut state = AppState::new(store, mode);
                state.selection = Some(Selection::Chat("demo-chat-atlas".into()));
                state
            })
        });
        let (window, view) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(app, window, cx))
                })
            })
            .unwrap();
        let mut cx = VisualTestContext::from_window(window, cx);
        cx.simulate_resize(size(px(width), px(800.)));
        let mut chat = Self {
            view,
            sent: Sent::default(),
            subscriptions: Vec::new(),
        };
        let composer = cx.update(|_, cx| chat.view.read(cx).composer.clone());
        chat.write(&composer, "draft of the chat", &mut cx);
        (chat, cx)
    }

    /// Fills the message box and notes what it sends from now on.
    fn write(&mut self, composer: &Entity<Composer>, text: &str, cx: &mut VisualTestContext) {
        let sent = self.sent.clone();
        cx.update(|window, cx| {
            composer.update(cx, |composer, cx| composer.set_text(text, window, cx));
            self.subscriptions
                .push(cx.subscribe(composer, move |_, event, _| {
                    if let ComposerEvent::Submit(outgoing) = event {
                        sent.borrow_mut().push(outgoing.text().to_owned());
                    }
                }));
        });
        draw(cx);
    }

    fn change(
        &self,
        cx: &mut VisualTestContext,
        change: impl FnOnce(
            &mut ConversationView,
            &mut Window,
            &mut gpui_kit::Context<ConversationView>,
        ),
    ) {
        cx.update(|window, cx: &mut App| self.view.update(cx, |view, cx| change(view, window, cx)));
        draw(cx);
    }
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.render_frame(cx));
    cx.update(|window, cx| window.render_frame(cx));
}

/// The Send button drawn last, which is the one of an open thread.
fn send_button(cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.debug_bounds(COMPOSER_SEND_TAG).unwrap()
}

#[gpui_kit::test]
fn send_in_a_thread_never_sends_the_draft_of_the_chat(cx: &mut TestAppContext) {
    for width in [COVERED, BESIDE] {
        let (mut chat, mut cx) = Chat::open(cx, width);
        let chat_send = send_button(&mut cx);
        chat.change(&mut cx, |view, window, cx| {
            view.open_thread(THREAD_ROOT.into(), window, cx)
        });
        let pane = cx.update(|_, cx| {
            let pane = chat.view.read(cx).thread_pane.as_ref().unwrap();
            pane.view.read(cx).composer.clone()
        });
        chat.write(&pane, "reply in the thread", &mut cx);

        let thread_send = send_button(&mut cx).center();
        assert_eq!(chat_send.contains(&thread_send), width == COVERED);
        cx.simulate_click(thread_send, Default::default());
        assert_eq!(*chat.sent.borrow(), ["reply in the thread"], "{width}");
    }
}

#[gpui_kit::test]
fn a_click_in_the_find_panel_never_sends_the_draft_below_it(cx: &mut TestAppContext) {
    let (chat, mut cx) = Chat::open(cx, COVERED);
    let chat_send = send_button(&mut cx).center();
    chat.change(&mut cx, |view, window, cx| view.open_find(window, cx));
    cx.simulate_click(chat_send, Default::default());
    assert!(chat.sent.borrow().is_empty());

    chat.change(&mut cx, |view, window, cx| view.close_find(window, cx));
    cx.simulate_click(chat_send, Default::default());
    assert_eq!(*chat.sent.borrow(), ["draft of the chat"]);
}
