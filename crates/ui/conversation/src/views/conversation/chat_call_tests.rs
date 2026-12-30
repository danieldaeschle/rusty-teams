use std::sync::Arc;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AppContext as _, TestAppContext, VisualTestContext, WindowOptions};
use store::Store;

use super::ConversationView;
use crate::app_state::{AppState, Mode, Selection};
use crate::call::prejoin::BannerRoster;
use crate::call::{Attendance, Attendee};

const GROUP: &str = "demo-chat-muted-lunch";
const OTHER_CHAT: &str = "demo-chat-release";

#[gpui_kit::test]
fn a_running_call_is_followed_only_while_its_header_shows(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(cx);
    });
    let store = Arc::new(Store::open_in_memory().unwrap());
    crate::demo::seed(&store);
    let app = cx.update(|cx| {
        cx.new(|_| {
            let mut state = AppState::new(store, Mode::default());
            state.sidebar = state.store.sidebar().unwrap();
            state.selection = Some(Selection::Chat(GROUP.to_owned()));
            state.demo_live_meetings();
            let live = state.live_meetings.get_mut(GROUP).unwrap();
            live.conversation_url = Some("https://api.conv.skype.com/conv/42".to_owned());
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
    let mut visual = VisualTestContext::from_window(window, cx);
    let draw = |visual: &mut VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.render_frame(cx));
        visual.run_until_parked();
    };
    // Every way out of the header, each with an observation of its own.
    for leave in ["covered", "another chat", "another org"] {
        let (roster, updates) = app.update(&mut visual, |state, _| {
            BannerRoster::fed_by_test(state, GROUP)
        });
        view.update(&mut visual, |_, cx| cx.notify());
        draw(&mut visual);
        drop(roster);
        assert_eq!(updates.receiver_count(), 2, "{leave}: roster and follower");

        updates.send_replace(Arc::new(Attendance {
            count: 1,
            people: vec![Attendee {
                user_id: None,
                name: "Ana".to_owned(),
            }],
            ..Default::default()
        }));
        draw(&mut visual);
        view.read_with(&visual, |view, _| {
            assert_eq!(view.header_call_faces.get(), (1, 0), "{leave}")
        });

        match leave {
            "covered" => view.update(&mut visual, |view, cx| view.set_covered(true, cx)),
            "another chat" => app.update(&mut visual, |state, cx| {
                state.select(Selection::Chat(OTHER_CHAT.to_owned()), cx)
            }),
            _ => app.update(&mut visual, |state, cx| state.set_shown(false, cx)),
        }
        visual.run_until_parked();
        assert_eq!(updates.receiver_count(), 0, "{leave}: nothing listens");

        view.update(&mut visual, |view, cx| view.set_covered(false, cx));
        app.update(&mut visual, |state, cx| {
            state.shown = true;
            state.select(Selection::Chat(GROUP.to_owned()), cx)
        });
        draw(&mut visual);
    }
}
