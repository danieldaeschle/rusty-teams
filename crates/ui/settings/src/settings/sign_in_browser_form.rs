use std::path::PathBuf;
use std::sync::LazyLock;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use browser::{BrowserPathError, InstalledBrowser, SignInBrowser};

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

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormError {
    Path(BrowserPathError),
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
    /// The saved choice and whether this host can still run it. Both need host checks that can
    /// wait on `flatpak-spawn`, so they are read once here instead of on every redraw.
    saved: SignInBrowser,
    saved_usable: bool,
    /// Bumped per availability check, so an older background answer does not overwrite a newer one.
    availability_generation: u64,
    _subscription: Subscription,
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
        let subscription = cx.subscribe_in(&input, window, Self::on_input_event);
        SignInBrowserForm {
            input,
            custom_open: saved_custom.is_some(),
            error: None,
            saved: saved.clone(),
            saved_usable: saved.is_usable(),
            availability_generation: 0,
            _subscription: subscription,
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
    pub(super) fn refresh_availability(&mut self, cx: &mut Context<Self>) {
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

    fn submit(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().to_string();
        match browser::resolve_browser_path(&raw) {
            Ok(found) => match SignInBrowser::Program(found.path).save() {
                Ok(()) => {
                    self.refresh_saved();
                    if let Err(error) = restart_app(cx) {
                        record_restart_failure(&error);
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
                record_restart_failure(&error);
                Some(FormError::Restart)
            }
        },
        Err(error) => {
            app_base::diagnostics::record(format!("sign-in browser not saved: {error}"));
            Some(FormError::Save)
        }
    }
}

fn record_restart_failure(error: &std::io::Error) {
    app_base::diagnostics::record(format!("restart for the sign-in browser failed: {error}"));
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
