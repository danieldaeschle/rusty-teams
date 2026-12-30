use chatsvc::busy_on_busy::BusyOnBusy;
use gpui_kit::Context;

use crate::app_state::AppState;
use crate::runtime;

/// What happens with a call that comes in during another one. Teams keeps it in the account, and
/// shows it only when the organization leaves the choice to the user.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SecondCall {
    #[default]
    Hidden,
    Known {
        choice: BusyOnBusy,
        saving: bool,
    },
}

impl SecondCall {
    pub fn settled(choice: BusyOnBusy) -> SecondCall {
        SecondCall::Known {
            choice,
            saving: false,
        }
    }
}

impl AppState {
    pub fn refresh_second_call(&mut self, cx: &mut Context<Self>) {
        if !self.mode.capabilities().teams_and_channels
            || self.mode.demo
            || matches!(self.second_call, SecondCall::Known { saving: true, .. })
        {
            return;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            return;
        };
        self.second_call_request = self.second_call_request.wrapping_add(1);
        let request = self.second_call_request;
        let read = runtime::spawn(async move { launcher.busy_on_busy().await });
        cx.spawn(async move |this, cx| {
            let result = read.await.map_err(|error| error.to_string()).flatten();
            this.update(cx, |state, cx| {
                state.finish_second_call_read(request, result, cx)
            })
            .ok();
        })
        .detach();
    }

    pub fn set_second_call(&mut self, choice: BusyOnBusy, cx: &mut Context<Self>) {
        let SecondCall::Known {
            choice: before,
            saving: false,
        } = self.second_call
        else {
            return;
        };
        if self.mode.read_only || before == choice {
            return;
        }
        if self.mode.demo {
            self.second_call = SecondCall::settled(choice);
            cx.notify();
            return;
        }
        let Some(launcher) = self.call_launcher.clone() else {
            return;
        };
        self.second_call_request = self.second_call_request.wrapping_add(1);
        let request = self.second_call_request;
        self.second_call = SecondCall::Known {
            choice,
            saving: true,
        };
        cx.notify();
        let write = runtime::spawn(async move { launcher.save_busy_on_busy(choice).await });
        cx.spawn(async move |this, cx| {
            let result = write.await.map_err(|error| error.to_string()).flatten();
            this.update(cx, |state, cx| {
                state.finish_second_call_write(request, before, choice, result, cx)
            })
            .ok();
        })
        .detach();
    }

    fn finish_second_call_read(
        &mut self,
        request: u64,
        result: Result<Option<BusyOnBusy>, String>,
        cx: &mut Context<Self>,
    ) {
        if self.second_call_request != request {
            return;
        }
        match result {
            Ok(choice) => {
                self.second_call = choice.map_or(SecondCall::Hidden, SecondCall::settled);
                cx.notify();
            }
            Err(error) => self
                .diagnostics
                .record(format!("calls: second call setting not read: {error}")),
        }
    }

    fn finish_second_call_write(
        &mut self,
        request: u64,
        before: BusyOnBusy,
        choice: BusyOnBusy,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        if self.second_call_request != request {
            return;
        }
        let saved = result.is_ok();
        self.second_call = SecondCall::settled(if saved { choice } else { before });
        cx.notify();
        if let Err(error) = result {
            self.diagnostics
                .record(format!("calls: second call setting not saved: {error}"));
            self.raise_notice(
                app_base::ui_locale::tr("calls.notice.second_call_save_failed"),
                None,
                cx,
            );
            // Teams may have saved it although the answer was lost.
            self.refresh_second_call(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};
    use store::Store;

    use super::*;
    use crate::app_state::Mode;

    fn app(mode: Mode, cx: &mut TestAppContext) -> gpui_kit::Entity<AppState> {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        cx.new(|_| AppState::new(store, mode))
    }

    #[gpui_kit::test]
    fn the_setting_shows_once_teams_allows_it(cx: &mut TestAppContext) {
        let app = app(Mode::default(), cx);
        app.update(cx, |state, cx| {
            state.set_second_call(BusyOnBusy::PlayBusySignal, cx);
            assert_eq!(state.second_call, SecondCall::Hidden);
            state.finish_second_call_read(0, Ok(Some(BusyOnBusy::RingUser)), cx);
            let ring = SecondCall::settled(BusyOnBusy::RingUser);
            assert_eq!(state.second_call, ring);
            state.finish_second_call_read(0, Err("offline".into()), cx);
            assert_eq!(state.second_call, ring);
            state.finish_second_call_read(7, Ok(None), cx);
            assert_eq!(state.second_call, ring);
            state.finish_second_call_read(0, Ok(None), cx);
            assert_eq!(state.second_call, SecondCall::Hidden);
        });
    }

    #[gpui_kit::test]
    fn a_failed_save_goes_back_and_says_so(cx: &mut TestAppContext) {
        let app = app(Mode::default(), cx);
        app.update(cx, |state, cx| {
            let (ring, busy) = (BusyOnBusy::RingUser, BusyOnBusy::PlayBusySignal);
            state.second_call = SecondCall::Known {
                choice: busy,
                saving: true,
            };
            state.finish_second_call_write(0, ring, busy, Err("offline".into()), cx);
            assert_eq!(state.second_call, SecondCall::settled(ring));
            assert!(state.notice.is_some());
            state.finish_second_call_write(0, ring, busy, Ok(()), cx);
            assert_eq!(state.second_call, SecondCall::settled(busy));
        });
    }

    #[gpui_kit::test]
    fn the_demo_changes_it_on_the_spot(cx: &mut TestAppContext) {
        let demo = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = app(demo, cx);
        app.update(cx, |state, cx| {
            state.set_second_call(BusyOnBusy::RedirectAsUnansweredCall, cx);
            assert_eq!(
                state.second_call,
                SecondCall::settled(BusyOnBusy::RedirectAsUnansweredCall)
            );
        });
    }
}
