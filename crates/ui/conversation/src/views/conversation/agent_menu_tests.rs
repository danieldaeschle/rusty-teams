use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use agents::AgentSettings;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, ElementId, Entity, TestAppContext, VisualTestContext, WindowOptions, point,
    px, size,
};
use store::Store;

use super::ConversationView;
use crate::agents::{AgentRunsEvent, runs_handle};
use crate::app_state::{AppState, Mode, Selection};

const MENU_ROWS_SCANNED: usize = 8;

/// An open demo chat with the default agents: Claude Code and Copilot, both actions on Claude Code.
struct AgentChat {
    view: Entity<ConversationView>,
    message: String,
    asked: Rc<RefCell<Vec<String>>>,
}

impl AgentChat {
    fn open(cx: &mut TestAppContext) -> (Self, VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let Selection::Chat(chat) = crate::demo::first_selection() else {
            unreachable!("the demo opens a chat");
        };
        let messages = store.messages(&chat, None, 1000).unwrap();
        let message = messages.last().unwrap().message_id.clone();
        let (window, view) = cx.update(|cx| {
            let app = cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.selection = Some(crate::demo::first_selection());
                state
            });
            crate::agents::install(app.clone(), cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::new(app, window, cx))
            })
            .unwrap()
        });
        let asked = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            let asked = asked.clone();
            cx.subscribe(&runs_handle(cx).unwrap(), move |_, event, _| {
                asked.borrow_mut().push(match event {
                    AgentRunsEvent::StartRequested(request) => request.action_id.clone(),
                    AgentRunsEvent::OpenSettings => "settings".to_owned(),
                    AgentRunsEvent::Finished(_) => "finished".to_owned(),
                })
            })
            .detach();
        });
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.simulate_resize(size(px(1000.), px(800.)));
        let chat = AgentChat {
            view,
            message,
            asked,
        };
        chat.draw(&mut visual);
        (chat, visual)
    }

    fn draw(&self, cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
    }

    fn change_settings(&self, cx: &mut VisualTestContext, change: impl FnOnce(&mut AgentSettings)) {
        cx.update(|_, cx| {
            let runs = runs_handle(cx).unwrap();
            runs.update(cx, |runs, cx| runs.update_settings(change, cx))
        });
    }

    /// Label and agent of each offered action, and whether "Manage actions..." is there.
    fn offered(&self, cx: &mut VisualTestContext) -> (Vec<(String, String)>, bool) {
        self.view.read_with(cx, |view, cx| {
            let (entries, manage) = view.delegate_entries(&self.message, cx);
            let entries = entries
                .into_iter()
                .map(|entry| (entry.label, entry.agent_name));
            (entries.collect(), manage.is_some())
        })
    }

    fn toolbar_button(&self) -> ElementId {
        ElementId::Name(format!("message-delegate-{}", self.message).into())
    }

    fn hover_message(&self, cx: &mut VisualTestContext) {
        self.view.update(cx, |view, cx| {
            view.toolbar_suppressed = None;
            view.hovered_message = Some(self.message.clone());
            cx.notify();
        });
        self.draw(cx);
    }

    fn has_toolbar_button(&self, cx: &mut VisualTestContext) -> bool {
        self.hover_message(cx);
        cx.update(|window, _| window.try_find(self.toolbar_button()).is_some())
    }

    /// Opens the toolbar menu, clicks the row at `index` and returns what the click asked for.
    fn click_in_toolbar_menu(&self, cx: &mut VisualTestContext, index: usize) -> Vec<String> {
        self.hover_message(cx);
        cx.update(|window, cx| window.click(self.toolbar_button(), cx));
        self.draw(cx);
        cx.update(|window, cx| window.within("popup-menu").click(index, cx));
        self.draw(cx);
        self.asked.take()
    }

    fn right_click_menu_has_agents(&self, cx: &mut VisualTestContext) -> bool {
        self.view.update_in(cx, |view, window, cx| {
            view.open_context_menu(&self.message, point(px(300.), px(200.)), None, window, cx);
            cx.notify();
        });
        self.draw(cx);
        let found = cx.update(|window, _| {
            let menu = window.within("popup-menu");
            (0..MENU_ROWS_SCANNED)
                .filter_map(|index| menu.try_find(index))
                .any(|item| item.label() == Some("Agents"))
        });
        self.view.update_in(cx, |view, window, cx| {
            view.close_context_menu(false, window, cx)
        });
        self.draw(cx);
        found
    }
}

fn delete_agent(settings: &mut AgentSettings, id: &str) {
    settings.agents.retain(|agent| agent.id != id);
}

fn entry(label: &str, agent: &str) -> (String, String) {
    (label.to_owned(), agent.to_owned())
}

#[gpui_kit::test]
fn message_menus_offer_only_actions_whose_agent_exists(cx: &mut TestAppContext) {
    let _guard = crate::i18n::locale_test_lock();
    let (chat, mut cx) = AgentChat::open(cx);
    let cx = &mut cx;
    let (claude, copilot) = cx.update(|_, cx| {
        let settings = runs_handle(cx).unwrap().read(cx).settings().clone();
        (
            settings.agents[0].name.clone(),
            settings.agents[1].name.clone(),
        )
    });

    let both = vec![entry("Answer this", &claude), entry("Build this", &claude)];
    assert_eq!(chat.offered(cx), (both, true));
    assert_eq!(chat.click_in_toolbar_menu(cx, 0), ["answer-this"]);

    chat.change_settings(cx, |settings| {
        settings.actions[1].agent_id = "copilot".to_owned();
        delete_agent(settings, "claude");
    });
    let build = vec![entry("Build this", &copilot)];
    assert_eq!(chat.offered(cx), (build, true));
    assert!(chat.right_click_menu_has_agents(cx));
    assert_eq!(chat.click_in_toolbar_menu(cx, 0), ["build-this"]);

    // Every agent is gone: only "Manage actions..." is left, and it opens the settings.
    chat.change_settings(cx, |settings| delete_agent(settings, "copilot"));
    assert_eq!(chat.offered(cx), (Vec::new(), true));
    assert!(chat.has_toolbar_button(cx));
    assert!(chat.right_click_menu_has_agents(cx));
    assert_eq!(chat.click_in_toolbar_menu(cx, 0), ["settings"]);

    chat.change_settings(cx, |settings| {
        settings.agents.push(agents::AgentProfile::codex_host());
        settings.actions[0].agent_id = "codex".to_owned();
    });
    let codex = agents::AgentProfile::codex_host().name;
    let answer = vec![entry("Answer this", &codex)];
    assert_eq!(chat.offered(cx), (answer, true));
    assert_eq!(chat.click_in_toolbar_menu(cx, 0), ["answer-this"]);

    // Without any action there is nothing to manage from a message.
    chat.change_settings(cx, |settings| settings.actions.clear());
    assert_eq!(chat.offered(cx), (Vec::new(), false));
    assert!(!chat.has_toolbar_button(cx));
    assert!(!chat.right_click_menu_has_agents(cx));
}
