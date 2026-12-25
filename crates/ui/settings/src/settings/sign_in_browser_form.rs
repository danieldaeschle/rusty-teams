use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use browser::{BrowserPathError, InstalledBrowser, SignInBrowser, UserAgentError};

use crate::active_locale::localized_input;
use crate::i18n::tr;
use crate::theme;
use crate::views::settings_rows::{
    Choice, ROW_INSET, control_row, select, stacked_field, text_button,
};

static INSTALLED: LazyLock<Vec<InstalledBrowser>> = LazyLock::new(browser::installed_browsers);
static AUTOMATIC: LazyLock<Option<String>> =
    LazyLock::new(|| browser::automatic_browser(&INSTALLED).map(|browser| browser.name.clone()));
static LISTENS_ON_PORT: LazyLock<bool> =
    LazyLock::new(|| browser::Config::detect().is_ok_and(|config| config.listens_on_port()));
static PENDING_USER_AGENT_RESTART: Mutex<PendingRestart> = Mutex::new(PendingRestart::new());

/// Tracks the User-Agent the running browser started with whenever a save could not restart the
/// app, so closing and reopening Settings keeps prompting for a restart until the app restarts or
/// the saved value matches the running browser again.
struct PendingRestart {
    running_value: Option<Option<String>>,
}

impl PendingRestart {
    const fn new() -> Self {
        PendingRestart {
            running_value: None,
        }
    }

    fn record_saved(&mut self, previous: &Option<String>, saved: &Option<String>) {
        let running = self.running_value.get_or_insert_with(|| previous.clone());
        if running == saved {
            self.running_value = None;
        }
    }

    fn needs_restart(&mut self, saved: &Option<String>) -> bool {
        match &self.running_value {
            Some(running) if running == saved => {
                self.running_value = None;
                false
            }
            Some(_) => true,
            None => false,
        }
    }
}

fn user_agent_needs_restart(saved: &Option<String>) -> bool {
    PENDING_USER_AGENT_RESTART
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .needs_restart(saved)
}

fn record_user_agent_saved(previous: &Option<String>, saved: &Option<String>) {
    PENDING_USER_AGENT_RESTART
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .record_saved(previous, saved);
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_SAVED_USER_AGENT: std::cell::RefCell<Option<Option<String>>> =
        const { std::cell::RefCell::new(None) };
}

fn load_saved_user_agent() -> Option<String> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(value) = TEST_SAVED_USER_AGENT.with(|cell| cell.borrow().clone()) {
        return value;
    }
    browser::load_user_agent()
}

#[cfg(any(test, feature = "test-support"))]
pub fn set_thread_saved_user_agent(value: Option<Option<String>>) {
    TEST_SAVED_USER_AGENT.with(|cell| *cell.borrow_mut() = value);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormError {
    Path(BrowserPathError),
    Save,
    Restart,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UserAgentFormError {
    Invalid(UserAgentError),
    Save,
    Restart,
}

fn custom_program(saved: &SignInBrowser) -> Option<PathBuf> {
    match saved {
        SignInBrowser::Program(path) if !INSTALLED.iter().any(|browser| browser.path == *path) => {
            Some(path.clone())
        }
        _ => None,
    }
}

/// The Teams session browser picker. Changing the choice restarts the app, which stops the old
/// browser on the way out and starts the new one.
pub struct SignInBrowserForm {
    input: Entity<InputState>,
    custom_open: bool,
    error: Option<FormError>,
    user_agent_input: Entity<InputState>,
    saved_user_agent: Option<String>,
    user_agent_error: Option<UserAgentFormError>,
    user_agent_needs_restart: bool,
    /// The saved choice and whether this host can still run it. Both need host checks that can
    /// wait on `flatpak-spawn`, so they are read once here instead of on every redraw.
    saved: SignInBrowser,
    saved_usable: bool,
    /// Bumped per availability check, so an older background answer does not overwrite a newer one.
    availability_generation: u64,
    _subscriptions: [Subscription; 2],
}

impl SignInBrowserForm {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = SignInBrowser::load();
        let saved_custom = custom_program(&saved);
        let input = localized_input(
            || tr("settings.general.sign_in_browser_path_placeholder"),
            window,
            cx,
        );
        if let Some(path) = &saved_custom {
            let text = path.to_string_lossy().into_owned();
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        let saved_user_agent = load_saved_user_agent();
        let user_agent_needs_restart = user_agent_needs_restart(&saved_user_agent);
        let user_agent_input = localized_input(
            || tr("settings.general.sign_in_user_agent_placeholder"),
            window,
            cx,
        );
        if let Some(agent) = &saved_user_agent {
            let text = agent.clone();
            user_agent_input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        let subscriptions = [
            cx.subscribe_in(&input, window, Self::on_input_event),
            cx.subscribe_in(&user_agent_input, window, Self::on_user_agent_event),
        ];
        SignInBrowserForm {
            input,
            custom_open: saved_custom.is_some(),
            error: None,
            user_agent_input,
            saved_user_agent,
            user_agent_error: user_agent_needs_restart.then_some(UserAgentFormError::Restart),
            user_agent_needs_restart,
            saved: saved.clone(),
            saved_usable: saved.is_usable(),
            availability_generation: 0,
            _subscriptions: subscriptions,
        }
    }

    /// Reads the saved choice again after it changed, before the next redraw shows it. A check
    /// still running for the previous choice must not answer for this one.
    fn refresh_saved(&mut self) {
        self.saved = SignInBrowser::load();
        self.saved_usable = self.saved.is_usable();
        self.availability_generation += 1;
    }

    /// Checks whether the saved browser can still run, off the UI thread: on Flatpak the host
    /// checks are subprocesses, and the drive can be back or gone while Settings is open.
    pub(super) fn refresh_availability(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new_ua = load_saved_user_agent();
        if new_ua != self.saved_user_agent {
            let current = self.user_agent_input.read(cx).value().to_string();
            let untouched = current.trim() == self.saved_user_agent.as_deref().unwrap_or("");
            self.saved_user_agent = new_ua.clone();
            self.user_agent_needs_restart = user_agent_needs_restart(&new_ua);
            if !self.user_agent_needs_restart
                && self.user_agent_error == Some(UserAgentFormError::Restart)
            {
                self.user_agent_error = None;
            }
            if untouched {
                let text = new_ua.unwrap_or_default();
                self.user_agent_input
                    .update(cx, |input, cx| input.set_value(text, window, cx));
            }
        }
        let saved = SignInBrowser::load();
        if saved == SignInBrowser::Automatic {
            // Automatic never depends on a host check.
            self.saved = saved;
            self.saved_usable = true;
            self.availability_generation += 1;
            return;
        }
        self.saved = saved.clone();
        self.availability_generation += 1;
        let generation = self.availability_generation;
        cx.spawn(async move |this, cx| {
            let usable = cx
                .background_executor()
                .spawn(async move { saved.is_usable() })
                .await;
            this.update(cx, |this, cx| {
                if this.availability_generation != generation {
                    return;
                }
                if this.saved_usable != usable {
                    this.saved_usable = usable;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn on_input_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.submit(window, cx);
        }
    }

    fn on_user_agent_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.submit_user_agent(window, cx);
        }
    }

    fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().to_string();
        match browser::resolve_browser_path(&raw) {
            Ok(found) => match SignInBrowser::Program(found.path).save() {
                Ok(()) => {
                    self.refresh_saved();
                    if let Err(error) = restart_app(cx) {
                        record_restart_failure("sign-in browser", &error);
                        self.error = Some(FormError::Restart);
                        cx.notify();
                    }
                }
                Err(error) => {
                    app_base::diagnostics::record(format!("sign-in browser not saved: {error}"));
                    self.error = Some(FormError::Save);
                    cx.notify();
                }
            },
            Err(error) => {
                self.error = Some(FormError::Path(error));
                cx.notify();
            }
        }
    }

    fn submit_user_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.user_agent_input.read(cx).value().to_string();
        let validated = match browser::validate_user_agent(&raw) {
            Ok(value) => value,
            Err(error) => {
                self.user_agent_error = Some(UserAgentFormError::Invalid(error));
                cx.notify();
                return;
            }
        };
        let normalized = validated.as_deref().unwrap_or("");
        if raw != normalized {
            let text = normalized.to_owned();
            self.user_agent_input
                .update(cx, |input, cx| input.set_value(text, window, cx));
        }
        if validated == self.saved_user_agent && !self.user_agent_needs_restart {
            self.user_agent_error = None;
            cx.notify();
            return;
        }
        self.apply_user_agent(validated, cx);
    }

    fn reset_user_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.user_agent_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        if self.saved_user_agent.is_none() && !self.user_agent_needs_restart {
            self.user_agent_error = None;
            cx.notify();
            return;
        }
        self.apply_user_agent(None, cx);
    }

    fn apply_user_agent(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        let previous = self.saved_user_agent.clone();
        match browser::save_user_agent(value.as_deref()) {
            Ok(()) => {
                record_user_agent_saved(&previous, &value);
                self.saved_user_agent = value.clone();
                self.user_agent_needs_restart = user_agent_needs_restart(&value);
                if !self.user_agent_needs_restart {
                    self.user_agent_error = None;
                    cx.notify();
                    return;
                }
                if let Err(error) = restart_app(cx) {
                    record_restart_failure("sign-in user agent", &error);
                    self.user_agent_error = Some(UserAgentFormError::Restart);
                    cx.notify();
                }
            }
            Err(error) => {
                app_base::diagnostics::record(format!("sign-in user agent not saved: {error}"));
                self.user_agent_error = Some(UserAgentFormError::Save);
                cx.notify();
            }
        }
    }
}

impl Render for SignInBrowserForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let saved = self.saved.clone();
        let saved_usable = self.saved_usable;
        let missing_saved = matches!(saved, SignInBrowser::Program(_)) && !saved_usable;
        let restart_failed = self.error == Some(FormError::Restart);
        let active_saved = if saved_usable {
            saved.clone()
        } else {
            SignInBrowser::Automatic
        };
        let automatic_label = match AUTOMATIC.as_deref() {
            Some(name) => format!(
                "{} ({name})",
                tr("settings.general.sign_in_browser_automatic")
            ),
            None => tr("settings.general.sign_in_browser_automatic"),
        };
        let saved_is_automatic = saved == SignInBrowser::Automatic;
        let saved_custom = custom_program(&saved).filter(|_| saved_usable);
        let mut current_label = None;
        let mut choices = Vec::new();
        let form = cx.entity().clone();

        let automatic_selected = active_saved == SignInBrowser::Automatic;
        if automatic_selected {
            current_label = Some(automatic_label.clone());
        }
        let automatic_form = form.clone();
        choices.push(Choice::new(
            automatic_label.clone(),
            automatic_selected,
            move |cx| {
                if saved_is_automatic && !restart_failed {
                    return;
                }
                let error = save_and_restart(SignInBrowser::Automatic, cx);
                automatic_form.update(cx, |form, cx| {
                    form.refresh_saved();
                    form.error = error;
                    cx.notify();
                });
            },
        ));

        for browser in INSTALLED.iter() {
            let option = SignInBrowser::Program(browser.path.clone());
            let selected = option == active_saved;
            if selected {
                current_label = Some(browser.name.clone());
            }
            let (label, path) = (browser.name.clone(), browser.path.clone());
            let choice_form = form.clone();
            choices.push(Choice::new(label, selected, move |cx| {
                if selected && !restart_failed {
                    return;
                }
                let error = save_and_restart(SignInBrowser::Program(path.clone()), cx);
                choice_form.update(cx, |form, cx| {
                    form.refresh_saved();
                    form.error = error;
                    cx.notify();
                });
            }));
        }

        if let Some(path) = &saved_custom {
            let label = format!(
                "{} ({})",
                browser::browser_display_name(path),
                path.display()
            );
            current_label = Some(label.clone());
            let choice_form = form.clone();
            let retry_choice = saved.clone();
            choices.push(Choice::new(label, true, move |cx| {
                if !restart_failed {
                    return;
                }
                let error = save_and_restart(retry_choice.clone(), cx);
                choice_form.update(cx, |form, cx| {
                    form.refresh_saved();
                    form.error = error;
                    cx.notify();
                });
            }));
        }

        if browser::Platform::detect().uses_unix_paths() {
            choices.push(Choice::new(
                tr("settings.general.sign_in_browser_other"),
                false,
                move |cx| {
                    form.update(cx, |form, cx| {
                        form.custom_open = true;
                        form.error = None;
                        cx.notify();
                    });
                },
            ));
        }

        let current_label =
            current_label.unwrap_or_else(|| tr("settings.general.sign_in_browser_automatic"));
        let use_browser = cx.entity().clone();
        let save_ua = cx.entity().clone();
        let reset_ua = cx.entity().clone();
        let has_saved_ua = self.saved_user_agent.is_some();
        let error = self
            .error
            .or_else(|| missing_saved.then_some(FormError::Path(BrowserPathError::NotFound)));
        let mut detail = tr("settings.general.sign_in_browser_detail");
        if *LISTENS_ON_PORT {
            detail = format!(
                "{detail} {}",
                tr("settings.general.sign_in_browser_port_note")
            );
        }
        v_flex()
            .w_full()
            .child(control_row(
                tr("settings.general.sign_in_browser"),
                detail,
                select("settings-sign-in-browser", current_label, false, choices),
            ))
            .when(self.custom_open, |view| {
                view.child(stacked_field(
                    tr("settings.general.sign_in_browser_path"),
                    tr("settings.general.sign_in_browser_path_detail"),
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .items_center()
                        .child(div().flex_1().min_w_0().child(Input::new(&self.input)))
                        .child(
                            text_button(
                                "settings-sign-in-browser-use",
                                tr("settings.general.sign_in_browser_path_use"),
                            )
                            .on_click(move |_, window, cx| {
                                use_browser.update(cx, |form, cx| form.submit(window, cx));
                            }),
                        ),
                ))
            })
            .when_some(error, |view, error| view.child(error_line(error)))
            .child(stacked_field(
                tr("settings.general.sign_in_user_agent"),
                tr("settings.general.sign_in_user_agent_detail"),
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .debug_selector(|| "settings/general/user-agent-row".into())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(160.))
                            .max_w_full()
                            .debug_selector(|| "settings/general/user-agent-input".into())
                            .child(Input::new(&self.user_agent_input)),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .max_w_full()
                            .flex_wrap()
                            .gap(px(8.))
                            .items_center()
                            .debug_selector(|| "settings/general/user-agent-actions".into())
                            .child(
                                text_button(
                                    "settings-sign-in-user-agent-save",
                                    tr("settings.general.sign_in_user_agent_save"),
                                )
                                .debug_selector(|| "settings/general/user-agent-save".into())
                                .on_click(move |_, window, cx| {
                                    save_ua
                                        .update(cx, |form, cx| form.submit_user_agent(window, cx));
                                }),
                            )
                            .when(has_saved_ua, |row| {
                                row.child(
                                    text_button(
                                        "settings-sign-in-user-agent-reset",
                                        tr("settings.general.sign_in_user_agent_reset"),
                                    )
                                    .debug_selector(|| "settings/general/user-agent-reset".into())
                                    .on_click(
                                        move |_, window, cx| {
                                            reset_ua.update(cx, |form, cx| {
                                                form.reset_user_agent(window, cx)
                                            });
                                        },
                                    ),
                                )
                            }),
                    ),
            ))
            .when_some(self.user_agent_error, |view, error| {
                view.child(user_agent_error_line(error))
            })
    }
}

fn error_line(error: FormError) -> Div {
    let message = match error {
        FormError::Path(BrowserPathError::Empty) => {
            tr("settings.general.sign_in_browser_path_empty")
        }
        FormError::Path(BrowserPathError::NotFound) => {
            tr("settings.general.sign_in_browser_path_not_found")
        }
        FormError::Path(BrowserPathError::NotExecutable) => {
            tr("settings.general.sign_in_browser_path_not_executable")
        }
        FormError::Path(BrowserPathError::Unsupported) => {
            tr("settings.general.sign_in_browser_path_unsupported")
        }
        FormError::Save => tr("settings.general.sign_in_browser_path_save_failed"),
        FormError::Restart => tr("settings.general.sign_in_browser_restart_failed"),
    };
    error_text(message)
}

fn user_agent_error_line(error: UserAgentFormError) -> Div {
    let message = match error {
        UserAgentFormError::Invalid(UserAgentError::InvalidChars) => {
            tr("settings.general.sign_in_user_agent_invalid")
        }
        UserAgentFormError::Invalid(UserAgentError::TooLong) => {
            tr("settings.general.sign_in_user_agent_too_long")
        }
        UserAgentFormError::Save => tr("settings.general.sign_in_user_agent_save_failed"),
        UserAgentFormError::Restart => tr("settings.general.sign_in_user_agent_restart_failed"),
    };
    error_text(message)
}

fn error_text(message: String) -> Div {
    div()
        .px(px(ROW_INSET))
        .pb(px(4.))
        .text_size(theme::text_small())
        .text_color(theme::red_soft())
        .child(message)
}

fn save_and_restart(choice: SignInBrowser, cx: &mut App) -> Option<FormError> {
    match choice.save() {
        Ok(()) => match restart_app(cx) {
            Ok(()) => None,
            Err(error) => {
                record_restart_failure("sign-in browser", &error);
                Some(FormError::Restart)
            }
        },
        Err(error) => {
            app_base::diagnostics::record(format!("sign-in browser not saved: {error}"));
            Some(FormError::Save)
        }
    }
}

fn record_restart_failure(setting: &str, error: &std::io::Error) {
    app_base::diagnostics::record(format!("restart for the {setting} failed: {error}"));
}

pub(super) fn restart_app(cx: &mut App) -> Result<(), std::io::Error> {
    let open_link = cx
        .try_global::<crate::app_state::AppHandle>()
        .and_then(|handle| handle.0.read(cx).pending_link_to_keep().map(str::to_owned));
    let spawned = std::env::current_exe().and_then(|exe| {
        std::process::Command::new(exe)
            .args(app_base::start_flags::restart_arguments_with_link(
                open_link.as_deref(),
            ))
            .env(
                app_base::updater::RELAUNCH_ENV,
                std::process::id().to_string(),
            )
            .spawn()
    });
    match spawned {
        Ok(_) => {
            cx.quit();
            Ok(())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::PendingRestart;

    #[test]
    fn pending_restart_tracks_running_value_until_reverted() {
        let running = Some("Mozilla/5.0 Running/1.0".to_owned());
        let first = Some("Mozilla/5.0 First/2.0".to_owned());
        let second = Some("Mozilla/5.0 Second/3.0".to_owned());

        let mut pending = PendingRestart::new();
        assert!(!pending.needs_restart(&running));

        // Saving a different value requires a restart even after reopening Settings.
        pending.record_saved(&running, &first);
        assert!(pending.needs_restart(&first));

        // Saving the same value again retries the restart instead of clearing the flag.
        pending.record_saved(&first, &first);
        assert!(pending.needs_restart(&first));

        // Saving another value keeps tracking the original running User-Agent.
        pending.record_saved(&first, &second);
        assert!(pending.needs_restart(&second));

        // Reverting back to the running value clears the pending restart state.
        pending.record_saved(&second, &running);
        assert!(!pending.needs_restart(&running));

        // Starting from default (None) and resetting back to default also clears it.
        pending.record_saved(&None, &first);
        assert!(pending.needs_restart(&first));
        assert!(!pending.needs_restart(&None));
        assert!(!pending.needs_restart(&first));
    }
}
