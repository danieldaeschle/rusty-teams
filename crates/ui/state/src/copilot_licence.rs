//! Whether the account may use Copilot, one rule for the chat header and the message box.

use gpui_kit::Context;
use store::Store;

use crate::account_context::TeamsContext;
use crate::app_state::AppState;
use crate::runtime;

const META_COPILOT_LICENCE: &str = "copilot_licence";

/// The last answer Teams gave for this org, so the button is right before the next one arrives.
pub(crate) fn load(store: &Store) -> Option<bool> {
    match store.meta(META_COPILOT_LICENCE).ok().flatten()?.as_str() {
        "1" => Some(true),
        "0" => Some(false),
        _ => None,
    }
}

impl AppState {
    pub fn copilot_available(&self) -> bool {
        self.mode.demo || (self.account_can_ask_copilot() && self.licence_includes_copilot())
    }

    fn account_can_ask_copilot(&self) -> bool {
        !self.is_personal_account() && !self.is_guest_here()
    }

    /// The answer of Teams wins. Without one it counts as a yes until Copilot refuses, so nobody
    /// who has Copilot loses it.
    fn licence_includes_copilot(&self) -> bool {
        self.copilot_licence.unwrap_or(!self.copilot_refused)
    }

    /// The personal path has no engine, so Copilot could never answer there.
    fn is_personal_account(&self) -> bool {
        self.mode.context == TeamsContext::Personal
    }

    fn is_guest_here(&self) -> bool {
        self.orgs.active_guest().is_some_and(|org| !org.member)
    }

    pub fn refuse_copilot(&mut self, cx: &mut Context<Self>) {
        self.copilot_refused = true;
        self.changed(cx);
    }

    pub(crate) fn refresh_copilot_licence(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let read = runtime::spawn(async move { engine.copilot_licence().await.ok().flatten() });
        cx.spawn(async move |this, cx| {
            let answer = read.await.ok().flatten();
            this.update(cx, |state, cx| state.apply_copilot_licence(answer, cx))
                .ok();
        })
        .detach();
    }

    fn apply_copilot_licence(&mut self, answer: Option<bool>, cx: &mut Context<Self>) {
        let Some(licensed) = answer else {
            return;
        };
        if self.copilot_licence == Some(licensed) {
            return;
        }
        let stored = if licensed { "1" } else { "0" };
        if let Err(error) = self.store.set_meta(META_COPILOT_LICENCE, stored) {
            self.diagnostics
                .record_debug(format!("Copilot licence not saved: {error}"));
        }
        self.copilot_licence = Some(licensed);
        self.changed(cx);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use serde_json::json;

    use super::*;
    use crate::app_state::{Mode, TestAccount, test_engine_in};
    use crate::backend::{BackendEvent, Engine};

    #[test]
    fn copilot_follows_the_account_and_its_licence() {
        for account in [
            TestAccount::Work,
            TestAccount::MemberOrg,
            TestAccount::Guest,
            TestAccount::Personal,
        ] {
            for licence in [None, Some(true), Some(false)] {
                for refused in [false, true] {
                    let store = Arc::new(Store::open_in_memory().unwrap());
                    let mut state = AppState::new(store, Mode::default());
                    state.set_test_account(account);
                    state.copilot_licence = licence;
                    state.copilot_refused = refused;
                    let expected = matches!(account, TestAccount::Work | TestAccount::MemberOrg)
                        && licence.unwrap_or(!refused);
                    let at = format!("{account:?}, licence {licence:?}, refused {refused}");
                    assert_eq!(state.copilot_available(), expected, "{at}");
                    state.mode.demo = true;
                    assert!(state.copilot_available(), "demo, {at}");
                }
            }
        }
    }

    #[gpui_kit::test]
    fn the_last_answer_is_there_at_the_next_start(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let start = |cx: &mut TestAppContext| {
            let store = store.clone();
            cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())))
        };
        for (answer, remembered) in [
            (None, None),
            (Some(false), Some(false)),
            (None, Some(false)),
            (Some(true), Some(true)),
            (None, Some(true)),
        ] {
            let state = start(cx);
            state.update(cx, |state, cx| state.apply_copilot_licence(answer, cx));
            for state in [state, start(cx)] {
                state.read_with(cx, |state, _| {
                    assert_eq!(state.copilot_licence, remembered, "after {answer:?}");
                    assert_eq!(state.copilot_available(), remembered != Some(false));
                });
            }
        }
    }

    #[gpui_kit::test]
    fn an_answer_that_changes_nothing_redraws_nothing(cx: &mut TestAppContext) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let state = cx.new(|_| AppState::new(store, Mode::default()));
        let redraws = Arc::new(AtomicUsize::new(0));
        let counter = redraws.clone();
        cx.update(|cx| {
            cx.observe(&state, move |_, _| {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .detach()
        });
        for (answer, redraw) in [
            (None, 0),
            (Some(true), 1),
            (Some(true), 0),
            (Some(false), 1),
            (None, 0),
        ] {
            redraws.store(0, Ordering::SeqCst);
            state.update(cx, |state, cx| state.apply_copilot_licence(answer, cx));
            cx.run_until_parked();
            assert_eq!(redraws.load(Ordering::SeqCst), redraw, "{answer:?}");
        }
    }

    /// A Teams page that answers the authz request and fails every other one.
    struct TeamsPage {
        licensed: bool,
    }

    impl session::Transport for TeamsPage {
        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(
            &self,
            app: session::App,
            with_events: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            let answer = json!({
                "regionGtms": { "middleTier": "https://teams.microsoft.com/api/mt/emea" },
                "licenseDetails": { "isCopilot": self.licensed },
                "origin": "https://teams.microsoft.com",
            });
            Box::pin(async move {
                if app != session::App::Teams {
                    return Ok(None);
                }
                let mut tab = session::TabChannel::new(with_events);
                tokio::spawn(async move {
                    while let Some(call) = tab.commands.recv().await {
                        let script = call.params["expression"].as_str().unwrap_or_default();
                        let value = if script.contains("licenseDetails") {
                            answer.clone()
                        } else {
                            json!({ "noToken": true })
                        };
                        call.respond(Ok(json!({ "result": { "value": value } })));
                    }
                });
                Ok(Some((tab.control, tab.events)))
            })
        }

        fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn diagnose(
            &self,
            _: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            Box::pin(async { Ok(session::Diagnosis::default()) })
        }
    }

    /// The button once the account's licence turned from `!licensed` to `licensed` and `event`
    /// brought the news.
    fn button_after(
        licensed: bool,
        cx: &mut TestAppContext,
        event: impl FnOnce(&mut AppState, Arc<Engine>, &mut Context<AppState>),
    ) -> bool {
        // The engine answers from the network thread.
        cx.executor().allow_parking();
        let store = Arc::new(Store::open_in_memory().unwrap());
        let engine = test_engine_in(Arc::new(TeamsPage { licensed }), store.clone());
        let state = cx.new(|_| AppState::new(store, Mode::default()));
        state.update(cx, |state, cx| {
            state.apply_copilot_licence(Some(!licensed), cx);
            event(state, engine, cx);
        });
        wait_for_licence(&state, licensed, cx);
        state.read_with(cx, |state, _| state.copilot_available())
    }

    fn wait_for_licence(state: &Entity<AppState>, licensed: bool, cx: &mut TestAppContext) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            cx.run_until_parked();
            if state.read_with(cx, |state, _| state.copilot_licence) == Some(licensed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[gpui_kit::test]
    fn the_button_follows_what_teams_says_once_the_engine_is_there(cx: &mut TestAppContext) {
        for licensed in [false, true] {
            let button = button_after(licensed, cx, |state, engine, cx| {
                state.apply(BackendEvent::Engine(engine), cx)
            });
            assert_eq!(button, licensed);
        }
    }

    #[gpui_kit::test]
    fn the_licence_is_asked_again_with_a_full_sync(cx: &mut TestAppContext) {
        for licensed in [false, true] {
            let button = button_after(licensed, cx, |state, engine, cx| {
                state.engine = Some(engine);
                state.apply(
                    BackendEvent::Synced {
                        at: chrono::Utc::now(),
                        full: true,
                        closes_gap: true,
                    },
                    cx,
                )
            });
            assert_eq!(button, licensed);
        }
    }
}
