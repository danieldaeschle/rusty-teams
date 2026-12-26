//! `teams app quit` and `teams app update`.

use std::time::Duration;

use app_agents_state::agent_api::AppControl;
use gpui_kit::{App, Global, WeakEntity};

use crate::quit::{self, QuitFrom};
use crate::updater::UpdateStatus;
use crate::views::shell::AppShell;

/// The command gets its answer before the app is gone.
const ANSWER_TIME: Duration = Duration::from_millis(500);

/// The main window of the shown org, which holds the state of the update.
pub struct ShownShell(pub WeakEntity<AppShell>);

impl Global for ShownShell {}

pub fn install(cx: &mut App) {
    cx.set_global(AppControl { quit, update });
}

fn soon(cx: &App, run: impl FnOnce(&mut App) + 'static) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(ANSWER_TIME).await;
        cx.update(run);
    })
    .detach();
}

fn quit(cx: &mut App) -> &'static str {
    let asks = quit::would_ask(cx);
    soon(cx, |cx| quit::request(QuitFrom::MainWindow, cx));
    if asks { "asking" } else { "quitting" }
}

fn update(cx: &mut App) -> Result<&'static str, &'static str> {
    let shell = (cx.try_global::<ShownShell>()).and_then(|shell| shell.0.upgrade());
    if let Some(shell) = shell {
        match shell.read(cx).update_status() {
            UpdateStatus::Installing => return Ok("installing"),
            UpdateStatus::Ready if crate::loaded_orgs::call_holder(cx).is_some() => {
                return Err("an update is ready, but a call is running");
            }
            UpdateStatus::Ready => {
                soon(cx, move |cx| {
                    shell.update(cx, |shell, cx| shell.restart_into_update(cx));
                });
                return Ok("installing");
            }
            UpdateStatus::UpToDate | UpdateStatus::Failed(_) => {}
        }
    }
    if app_base::version::release_tag().is_none() || !crate::linux_update::checks_releases() {
        return Err("no update is ready, and this build does not look for one");
    }
    crate::main_window::show(cx);
    cx.defer(|cx| crate::linux_update::check(true, cx));
    Ok("checking")
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    #[gpui_kit::test]
    fn a_build_without_a_release_says_that_it_has_no_update(cx: &mut TestAppContext) {
        assert!(cx.update(super::update).is_err());
    }
}
