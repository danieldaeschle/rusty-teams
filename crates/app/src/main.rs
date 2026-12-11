#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

mod active_appearance;
mod active_locale;
mod agent_direct;
pub mod agents;
#[cfg(target_os = "macos")]
mod app_menu;
pub mod call;
mod i18n;
mod inline_video;
#[cfg(test)]
mod layout_guard;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux_browser;
#[cfg(target_os = "linux")]
mod linux_install;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux_park;
mod linux_update;
#[cfg(any(target_os = "macos", test))]
mod mac_terminate;
mod main_window;
mod mermaid;
pub mod notify;
mod quit;
mod reopen_view;
mod settings;
mod sign_out;
mod video_player;
mod views;
mod window_corners;
mod window_placement;

pub use state::*;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use store::Store;

use crate::app_state::{AppState, Mode};
use crate::call::remote_command::{
    ADMIT_ALL_FLAG, CALL_FLAG, HANG_UP_FLAG, JOIN_FLAG, RemoteCommand, UNMUTE_FLAG,
};
pub use app_base::updater;
use views::shell::{AppShell, OpenTarget, Startup, bind_keys};

const LINUX_APP_ID: &str = "rusty-teams";
const VERSION_MARKER: &str = concat!("teams-build:", env!("TEAMS_BUILD_VERSION"));
const HTTP_USER_AGENT: &str = "teams-linux";
const WINDOW_WIDTH: f32 = 1240.;
const WINDOW_HEIGHT: f32 = 820.;
const WINDOW_MIN_WIDTH: f32 = 640.;
const WINDOW_MIN_HEIGHT: f32 = 480.;
const ENDPOINT_UNREGISTER_TIMEOUT: Duration = Duration::from_millis(800);
const SINGLE_INSTANCE_NAME: &str = "rusty-teams";
#[cfg(windows)]
const WEBVIEW_FOLDER: &str = "WebView2";
#[cfg(windows)]
const DEMO_WEBVIEW_FOLDER: &str = "rusty-teams-demo-WebView2";

#[derive(Default)]
struct Arguments {
    demo: bool,
    /// Demo fixtures without work-only Teams/channel chrome (ADR 0031).
    demo_personal: bool,
    /// Live personal Teams Free path (`teams.live.com`).
    personal: bool,
    account: Option<String>,
    read_only: bool,
    database: Option<PathBuf>,
    endpoint: Option<String>,
    open_target: Option<OpenTarget>,
    switcher_query: Option<String>,
    composer_text: Option<String>,
    reply_to_last: bool,
    channels_tab: bool,
    autostart: bool,
    demo_sync: Option<Duration>,
    remote_command: Option<RemoteCommand>,
    refused_org: Option<String>,
}

fn parse_arguments(input: impl IntoIterator<Item = String>) -> Result<Arguments, String> {
    let mut arguments = Arguments::default();
    let mut input = input.into_iter();
    while let Some(flag) = input.next() {
        if let Some(name) = flag
            .strip_prefix(store::account::ACCOUNT_FLAG)
            .and_then(|rest| rest.strip_prefix('='))
        {
            arguments.account = Some(name.to_owned());
            continue;
        }
        match flag.as_str() {
            "--demo" => arguments.demo = true,
            "--demo-personal" => {
                arguments.demo = true;
                arguments.demo_personal = true;
            }
            "--personal" => arguments.personal = true,
            store::account::ACCOUNT_FLAG => {
                arguments.account = Some(input.next().unwrap_or_default())
            }
            diagnostics::DEBUG_LOG_FLAG => {}
            "--read-only" => arguments.read_only = true,
            "--switcher" => {
                arguments.switcher_query.get_or_insert_with(String::new);
            }
            "--query" => arguments.switcher_query = input.next(),
            "--type" => arguments.composer_text = input.next(),
            "--reply-last" => arguments.reply_to_last = true,
            "--channels-tab" => arguments.channels_tab = true,
            autostart::AUTOSTART_FLAG => arguments.autostart = true,
            "--demo-sync" => {
                arguments.demo_sync = input
                    .next()
                    .and_then(|value| value.parse().ok())
                    .map(Duration::from_secs_f32)
            }
            JOIN_FLAG => arguments.remote_command = input.next().map(RemoteCommand::Join),
            HANG_UP_FLAG => arguments.remote_command = Some(RemoteCommand::HangUp),
            ADMIT_ALL_FLAG => arguments.remote_command = Some(RemoteCommand::AdmitAll),
            UNMUTE_FLAG => arguments.remote_command = Some(RemoteCommand::Unmute),
            CALL_FLAG => {
                arguments.remote_command =
                    input.next().and_then(|text| RemoteCommand::decode(&text))
            }
            "--database" => arguments.database = input.next().map(PathBuf::from),
            "--endpoint" => arguments.endpoint = input.next(),
            "--open" => {
                arguments.open_target = input
                    .next()
                    .and_then(|value| value.parse().ok())
                    .map(OpenTarget::Chat)
            }
            app_base::orgs::OPEN_CONVERSATION_FLAG => {
                arguments.open_target = input.next().map(OpenTarget::Conversation)
            }
            app_base::orgs::REFUSED_ORG_FLAG => arguments.refused_org = input.next(),
            "--open-channel" => {
                arguments.open_target = input
                    .next()
                    .and_then(|value| value.parse().ok())
                    .map(OpenTarget::Channel)
            }
            _ => return Err(format!("unknown argument {flag:?}")),
        }
    }
    Ok(arguments)
}

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);

fn data_path(name: &str) -> PathBuf {
    account_data_path(store::account::process(), name)
}

fn account_data_path(account: &store::account::Account, name: &str) -> PathBuf {
    account
        .dirs()
        .map(|directories| directories.data_local_dir().join(name))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Drops the work WebView2 profile once, so Microsoft's account picker shows after a refused
/// consumer token. The previous process may hold it a moment longer, hence the retries.
#[cfg(windows)]
fn drop_work_profile(account: &store::account::Account) {
    let folder = account_data_path(account, WEBVIEW_FOLDER);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while folder.exists() && std::time::Instant::now() < deadline {
        if std::fs::remove_dir_all(&folder).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    if folder.exists() {
        app_base::diagnostics::record("os sso: the work profile could not be removed");
    } else {
        // Keep OS SSO off, but do not drop a fresh sign-in on every later start.
        app_base::account_context::mark_os_sso_profile_dropped(account);
    }
}

fn transport(
    endpoint: Option<&str>,
    database: Option<&std::path::Path>,
    #[cfg(windows)] account: &store::account::Account,
    #[cfg(windows)] account_context: &app_base::account_context::AccountContext,
    #[cfg(windows)] task_dialog_host: &mut Option<Arc<webview::WebViewTransport>>,
    #[cfg(windows)] sign_in_title: String,
    #[cfg(windows)] os_sso: bool,
    #[cfg(not(windows))] store: &Arc<Store>,
    #[cfg(any(target_os = "linux", target_os = "macos"))] browser: Option<
        &linux_browser::BrowserHost,
    >,
) -> Arc<dyn session::Transport> {
    #[cfg(windows)]
    if endpoint.is_none() {
        let webview_folder = match account_context.context {
            app_base::account_context::TeamsContext::Work => WEBVIEW_FOLDER,
            app_base::account_context::TeamsContext::Personal => "WebView2-personal",
        };
        let user_data_folder = match database.and_then(std::path::Path::parent) {
            Some(directory) => directory.join(webview_folder),
            None => account_data_path(account, webview_folder),
        };
        inline_video::configure(user_data_folder.clone(), os_sso);
        let transport = webview::start(webview::HostConfig {
            user_data_folder,
            os_sso,
            window_title: sign_in_title,
            log: |line| app_base::diagnostics::record(line),
            apps: match account_context.context {
                app_base::account_context::TeamsContext::Work => &session::App::ALL,
                app_base::account_context::TeamsContext::Personal => &session::App::PERSONAL,
            },
        });
        *task_dialog_host = Some(transport.clone());
        return transport;
    }
    #[cfg(not(windows))]
    let _ = database;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if let Some(browser) = browser {
        return browser.start(store.clone());
    }
    Arc::new(session::CdpTransport::new(
        endpoint.unwrap_or(session::DEFAULT_ENDPOINT),
    ))
}

fn main_window_options(store: &Store, cx: &App) -> WindowOptions {
    let min_size = size(px(WINDOW_MIN_WIDTH), px(WINDOW_MIN_HEIGHT));
    let mut options = views::title_bar::window_options();
    window_placement::apply_main_window_placement(
        &mut options,
        store,
        size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)),
        min_size,
        cx,
    );
    options.window_min_size = Some(min_size);
    options.app_id = Some(
        ::store::account::process()
            .scoped(LINUX_APP_ID)
            .into_owned(),
    );
    if let Some(titlebar) = options.titlebar.as_mut() {
        titlebar.title = Some(app_base::app_name().into());
    }
    options
}

const STORE_OPEN_ATTEMPTS: u32 = 20;
const STORE_OPEN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

fn open_store(path: &std::path::Path) -> Store {
    for _ in 1..STORE_OPEN_ATTEMPTS {
        match Store::open(path) {
            Ok(store) => return store,
            Err(_) => std::thread::sleep(STORE_OPEN_INTERVAL),
        }
    }
    Store::open(path).expect("cache database")
}

fn main() {
    video_player::prepare_locale();
    // Hidden mode of the Markdown preview: render one diagram and exit, before any app setup.
    let mut raw = std::env::args().skip(1);
    if raw.next().as_deref() == Some(mermaid::RENDER_FLAG) {
        mermaid::run_child(raw.next().as_deref() == Some(mermaid::DARK_ARGUMENT));
    }
    let arguments = match parse_arguments(std::env::args().skip(1)) {
        Ok(arguments) => arguments,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    if let Some(account) = &arguments.account
        && let Err(error) = store::account::select(account)
    {
        eprintln!("{error}");
        std::process::exit(2);
    }
    let folder_move = (!arguments.demo
        && arguments.database.is_none()
        && std::env::var_os(updater::RELAUNCH_ENV).is_none()
        && !single_instance::is_running(&store::account::process().scoped(SINGLE_INSTANCE_NAME)))
    .then(|| store::account::process().move_legacy_folders());
    session::ensure_crypto_provider();
    app_base::version::set_build_version(VERSION_MARKER.trim_start_matches("teams-build:"));
    if let Some(key) = option_env!("TEAMS_RELEASE_PUBLIC_KEY").filter(|key| !key.is_empty()) {
        if let Err(error) = app_base::release_signature::set_public_keys(key) {
            log::error!("release public key unusable, updates stay off: {error}");
        }
    } else {
        log::info!("no release verification key: updates open the release page only");
    }
    if let Some(tag) = option_env!("TEAMS_RELEASE_TAG") {
        app_base::version::set_release_tag(tag);
    }
    crash_log::install(
        app_base::support::crash_log_path().unwrap_or_else(|| data_path(crash_log::CRASH_LOG_FILE)),
    );
    app_base::native_dumps::install(
        data_path("native-dumps"),
        app_base::support::crash_log_path().unwrap_or_else(|| data_path(crash_log::CRASH_LOG_FILE)),
    );
    diagnostics::install(
        app_base::support::diagnostics_log_path()
            .unwrap_or_else(|| data_path(diagnostics::DIAGNOSTICS_FILE)),
    );
    let _ = diagnostics::enable_from_override();
    if let Some(Err(error)) = folder_move {
        diagnostics::record(format!("data folder: {error}"));
    }
    store::report_slow_locks_to(|message| diagnostics::record(message));
    #[cfg(target_os = "linux")]
    app_base::linux_fonts::hide_system_color_emoji();
    let mut sign_out_notice = None;
    if !arguments.demo && arguments.database.is_none() {
        let relaunch_value = std::env::var(updater::RELAUNCH_ENV).ok();
        if let Some(value) = &relaunch_value {
            updater::wait_for_previous_exit(value);
        }
        let relaunched = relaunch_value.is_some();
        let command = arguments
            .remote_command
            .as_ref()
            .map(RemoteCommand::encode)
            .unwrap_or_default();
        if single_instance::claim(
            &store::account::process().scoped(SINGLE_INSTANCE_NAME),
            relaunched,
            &command,
        ) == single_instance::Claim::Forwarded
        {
            return;
        }
        sign_out_notice = sign_out::finish_pending(store::account::process());
    }
    #[cfg(any(windows, target_os = "linux"))]
    updater::clean_up_old_binary();
    // Cold start (ADR 0031): if there is neither a persisted account context nor an existing
    // Work browser profile (WebView2 folder on Windows, managed Chromium on Linux/macOS), ask
    // for an email before opening any browser/backend.
    let session_account = store::account::process().clone();
    let mut needs_email_prompt = false;
    let account = if arguments.demo {
        app_base::account_context::AccountContext {
            context: if arguments.demo_personal {
                app_base::account_context::TeamsContext::Personal
            } else {
                app_base::account_context::TeamsContext::Work
            },
            account_key: String::new(),
        }
    } else if arguments.personal {
        app_base::account_context::adopt_personal(&session_account, "")
    } else if arguments.endpoint.is_some() {
        // `--endpoint` drives a browser the app does not manage, so there is no profile of
        // ours to migrate from: assume work rather than ask for an email an upgrade cannot
        // answer (ADR 0031).
        app_base::account_context::load_or_assume_work_for_external_endpoint(&session_account)
    } else {
        match app_base::account_context::load_or_detect_existing(&session_account) {
            Some(account) => account,
            None => {
                needs_email_prompt = true;
                app_base::account_context::AccountContext::default()
            }
        }
    };
    // A refused consumer token on the work path left the Windows account signed in the work
    // profile. Start without OS single sign-on and drop that profile once, so Microsoft's
    // account picker shows instead of the same silent sign-in (issue #350). The personal path
    // keeps both: there the personal account is the point.
    #[cfg(windows)]
    let os_sso = arguments.demo
        || account.context == app_base::account_context::TeamsContext::Personal
        || !app_base::account_context::os_sso_refused(&session_account);
    #[cfg(windows)]
    if !arguments.demo
        && arguments.database.is_none()
        && arguments.endpoint.is_none()
        && !os_sso
        && account.context == app_base::account_context::TeamsContext::Work
        && !app_base::account_context::os_sso_profile_dropped(&session_account)
    {
        drop_work_profile(&session_account);
    }
    let mode = Mode {
        demo: arguments.demo,
        read_only: arguments.read_only,
        demo_sync: arguments.demo_sync,
        context: account.context,
        needs_email_prompt,
        demo_downloads: true,
    };
    #[cfg(windows)]
    if arguments.demo {
        inline_video::configure(
            std::env::temp_dir().join(&*store::account::process().scoped(DEMO_WEBVIEW_FOLDER)),
            true,
        );
    }
    let orgs = if arguments.demo
        || matches!(
            account.context,
            app_base::account_context::TeamsContext::Personal
        ) {
        app_base::orgs::Orgs::default()
    } else {
        app_base::orgs::Orgs::path(&session_account)
            .map(|path| app_base::orgs::Orgs::load(&path))
            .unwrap_or_default()
    };
    let store = if arguments.demo {
        let store = Store::open_in_memory().expect("in-memory store");
        if arguments.demo_personal {
            demo::seed_personal(&store);
        } else {
            demo::seed(&store);
        }
        store
    } else {
        let path = arguments.database.clone().unwrap_or_else(|| {
            let file = match account.context {
                app_base::account_context::TeamsContext::Personal => account.database_file_name(),
                app_base::account_context::TeamsContext::Work => orgs.database_file(),
            };
            account_data_path(&session_account, &file)
        });
        open_store(&path)
    };
    let store = Arc::new(store);
    let stored_diag = store
        .meta(diagnostics::DIAGNOSTICS_SETTING_KEY)
        .ok()
        .flatten();
    diagnostics::load_enabled_from_store(stored_diag.as_deref());
    let ui_locale = app_base::ui_locale::effective_locale(app_base::ui_locale::load(&store));
    app_base::ui_locale::apply_locale(ui_locale);
    let call_reports = app_call_model::report::load_enabled(&store);
    app_base::support::record_startup_client_line(
        env!("CARGO_PKG_VERSION"),
        ui_locale,
        crate::data::me(&store).is_some(),
        call_reports,
    );
    #[cfg(windows)]
    let sign_in_title = format!(
        "{} - {}",
        app_base::app_name(),
        app_base::ui_locale::tr("auth.sign_in")
    );
    let user_input = user_activity::UserInput::new();
    // No browser/backend while the cold-start email prompt is up: nothing is known yet about
    // which path (work/personal) to even try (ADR 0031).
    let backend_runs = !arguments.demo && !needs_email_prompt;
    let (ui_events, ui_receiver) = tokio::sync::mpsc::unbounded_channel();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let browser = (backend_runs && arguments.endpoint.is_none()).then(|| {
        let stale_guest_logins = match orgs.active_guest() {
            Some(_) => Vec::new(),
            None => orgs
                .list
                .iter()
                .filter(|org| org.guest)
                .map(|org| org.id.clone())
                .collect(),
        };
        linux_browser::BrowserHost::new(
            session_account.clone(),
            account.context,
            ui_events.clone(),
            stale_guest_logins,
        )
    });
    #[cfg(windows)]
    let mut task_dialog_host = None;
    let presence = presence_link::Unregister::default();
    let receiver = backend_runs.then(|| {
        #[cfg(windows)]
        let transport = transport(
            arguments.endpoint.as_deref(),
            arguments.database.as_deref(),
            &session_account,
            &account,
            &mut task_dialog_host,
            sign_in_title.clone(),
            os_sso,
        );
        #[cfg(not(windows))]
        let transport = transport(
            arguments.endpoint.as_deref(),
            arguments.database.as_deref(),
            &store,
            browser.as_ref(),
        );
        let activity = user_activity::track(user_input.clone());
        let guest_tenant = orgs.active_guest().map(|org| org.id.clone());
        let mut backend_events = backend::start_with_context(
            session_account.clone(),
            store.clone(),
            transport,
            !arguments.read_only && mode.capabilities().work_presence,
            activity,
            guest_tenant,
            arguments.refused_org.clone(),
            account.context,
            presence.clone(),
        );
        app_base::runtime::handle().spawn(async move {
            while let Some(event) = backend_events.recv().await {
                if ui_events.send(event).is_err() {
                    break;
                }
            }
        });
        ui_receiver
    });

    #[cfg(target_os = "linux")]
    let browser_on_exit = browser.clone();
    let startup_zoom = appearance::load(&store).zoom;
    let platform = zoom::wrap(
        gpui_kit::platform::current_platform(false),
        startup_zoom,
        ::store::account::process()
            .scoped(LINUX_APP_ID)
            .into_owned(),
    );
    let mut application = Application::with_platform(platform);
    if let Ok(http_client) = reqwest_client::ReqwestClient::user_agent(HTTP_USER_AGENT) {
        application = application.with_http_client(Arc::new(http_client));
    }
    // A Dock click with no window open reopens the main window closed into the tray.
    // GPUI runs this callback outside an update, so `show`'s deferred work would wait
    // for the next unrelated update. A spawned task runs it in its own update.
    #[cfg(target_os = "macos")]
    application.on_reopen(|cx| {
        cx.spawn(async |cx| cx.update(main_window::show)).detach();
    });

    // The Dock menu's Quit, a `quit` Apple Event and log out ask or hang up like Cmd+Q.
    #[cfg(target_os = "macos")]
    mac_terminate::install();

    application
        .with_assets(app_base::assets::AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            #[cfg(target_os = "macos")]
            let browser_on_quit = browser.clone();
            cx.on_app_quit(move |cx| {
                // The process ends after this: a call report still waiting for its
                // diagnostics or for the writer task is written now, or it is lost.
                if let Some(state) = cx.try_global::<crate::app_state::AppHandle>() {
                    let state = state.0.clone();
                    state.update(cx, |state, _| state.write_call_reports_on_quit());
                }
                // On macOS `run` never returns (NSApp terminates the process), so the
                // cleanup after it never runs. Stop the managed Chrome here instead.
                #[cfg(target_os = "macos")]
                if let Some(browser) = &browser_on_quit {
                    browser.stop();
                }
                updater::exit_after_grace();
                async {}
            })
            .detach();
            theme::load_fonts(cx);
            active_appearance::install(&store, cx);
            #[cfg(target_os = "linux")]
            if !mode.demo {
                active_appearance::show_app_icon_on_desktop(cx);
            }
            // Linux desktops round their windows; the frame here is drawn by the app.
            #[cfg(target_os = "linux")]
            cx.set_global(gpui_kit::component::WindowCornerRadius(px(
                window_corners::window_corner_radius(),
            )));
            // Window buttons draw their glyphs at the icon theme's weight, read in the background.
            #[cfg(target_os = "linux")]
            gpui_kit::component::preload_window_controls();
            active_locale::install(&store, cx);
            theme::apply(cx);
            #[cfg(target_os = "macos")]
            app_menu::bind_keys(cx);
            bind_keys(cx);
            let state = cx.new(|_| {
                let mut state = AppState::new(store, mode);
                state.start_on_channels = arguments.channels_tab;
                state.account = session_account;
                #[cfg(windows)]
                {
                    state.task_dialog_host = task_dialog_host;
                }
                state.orgs = orgs;
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                {
                    state.browser = browser.clone().map(|browser| {
                        Arc::new(browser) as Arc<dyn browser_control::BrowserControl>
                    });
                }
                state.refused_org = arguments.refused_org.clone();
                state
            });
            if let Some(key) = sign_out_notice {
                state.update(cx, |state, cx| {
                    state.raise_notice(app_base::ui_locale::tr(key), None, cx)
                });
            }
            views::shell::install_globals(&state, user_input, cx);
            #[cfg(target_os = "macos")]
            mac_terminate::attach(&state, cx);
            #[cfg(target_os = "macos")]
            app_menu::install(state.clone(), cx);
            if mode.capabilities().mcp_agents {
                agent_api::init(state.read(cx).store.clone(), arguments.demo, cx);
                agents::install(state.clone(), cx);
                agent_direct::install(state.clone(), cx);
            }
            if arguments.demo {
                demo::start_session(&state, cx);
            }
            if let Some(mut receiver) = receiver {
                let state = state.clone();
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                let browser = browser.clone();
                cx.spawn(async move |cx| {
                    while let Some(event) = receiver.recv().await {
                        let kind = event.kind();
                        let started = std::time::Instant::now();
                        #[cfg(any(target_os = "linux", target_os = "macos"))]
                        if let Some(browser) = &browser {
                            browser.note_backend_event(&event);
                        }
                        #[cfg(any(target_os = "linux", target_os = "macos"))]
                        if let backend::BackendEvent::GuestOrgRefused(tenant_id) = &event
                            && let Some(browser) = &browser
                            && !state.read_with(cx, |state, _| state.call.is_some())
                            && browser.request_guest_sign_in(tenant_id)
                        {
                            continue;
                        }
                        state.update(cx, |state, cx| state.apply(event, cx));
                        app_base::diagnostics::record_if_slow(&kind, started.elapsed());
                    }
                })
                .detach();
            }

            // The main window decides when to quit (see `main_window`): closing it into
            // the tray leaves the app running without windows.
            cx.set_quit_mode(QuitMode::Explicit);
            // The command line only applies to the first window, not to one reopened from the tray.
            let first_open = std::cell::Cell::new(Some((
                arguments.open_target,
                Startup {
                    switcher_query: arguments.switcher_query,
                    composer_text: arguments.composer_text,
                    reply_to_last: arguments.reply_to_last,
                    launched_by_autostart: arguments.autostart,
                },
            )));
            main_window::install(
                move |cx| {
                    let (open_target, startup) = first_open.take().unwrap_or_default();
                    let state = state.clone();
                    let store = state.read(cx).store.clone();
                    let options = main_window_options(&store, cx);
                    let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                        cx.new(|cx| {
                            window_placement::track_main_window(store, window, cx);
                            AppShell::new(state, open_target, startup, window, cx)
                        })
                    });
                    match opened {
                        Ok((handle, _)) => Some(handle.into()),
                        Err(error) => {
                            log::error!("failed to open the main window: {error}");
                            None
                        }
                    }
                },
                cx,
            )
            .expect("failed to open window");
            cx.on_window_closed(|cx, closed| {
                if main_window::note_closed(closed, cx) {
                    cx.quit();
                }
            })
            .detach();
            #[cfg(target_os = "linux")]
            if !arguments.demo {
                linux_install::start(cx);
            }
            if !arguments.demo {
                linux_update::start(cx);
            }
            if !arguments.autostart {
                cx.activate(true);
            }
            cx.spawn(async move |cx| {
                loop {
                    app_base::native_dumps::heartbeat();
                    cx.background_executor().timer(HEARTBEAT_INTERVAL).await;
                }
            })
            .detach();
        });
    presence.on_exit(ENDPOINT_UNREGISTER_TIMEOUT);
    #[cfg(target_os = "linux")]
    if let Some(browser) = browser_on_exit {
        browser.stop();
    }
    #[cfg(windows)]
    updater::exit_now();
}

#[cfg(test)]
mod tests {
    use super::{
        ADMIT_ALL_FLAG, Arguments, CALL_FLAG, HANG_UP_FLAG, JOIN_FLAG, RemoteCommand, UNMUTE_FLAG,
        autostart, diagnostics, parse_arguments,
    };

    fn parse(input: &[&str]) -> Result<Arguments, String> {
        parse_arguments(input.iter().map(|argument| argument.to_string()))
    }

    #[test]
    fn the_account_is_read_with_a_space_or_an_equals_sign() {
        for input in [["--account", "work"].as_slice(), &["--account=work"]] {
            let arguments = parse(input).expect("parsed");
            assert_eq!(arguments.account.as_deref(), Some("work"), "{input:?}");
        }
        assert_eq!(
            parse(&["--account"]).expect("parsed").account.as_deref(),
            Some("")
        );
    }

    #[test]
    fn unknown_arguments_are_rejected() {
        for (input, rejected) in [
            (["--acount", "work"].as_slice(), "--acount"),
            (&["--demo --account work"], "--demo --account work"),
            (&["--demo", "work"], "work"),
            (&["-d"], "-d"),
            (&["--account-work"], "--account-work"),
            (&["msteams:/l/chat/0/0"], "msteams:/l/chat/0/0"),
        ] {
            assert_eq!(
                parse(input).err(),
                Some(format!("unknown argument {rejected:?}")),
                "{input:?}"
            );
        }
    }

    #[test]
    fn every_flag_the_app_passes_itself_is_accepted() {
        let input = [
            "--demo",
            "--account",
            "work",
            "--read-only",
            "--switcher",
            "--query",
            "text",
            "--type",
            "text",
            "--reply-last",
            "--channels-tab",
            autostart::AUTOSTART_FLAG,
            diagnostics::DEBUG_LOG_FLAG,
            "--demo-sync",
            "2.5",
            JOIN_FLAG,
            "https://teams.microsoft.com/l/meetup-join/x",
            HANG_UP_FLAG,
            ADMIT_ALL_FLAG,
            UNMUTE_FLAG,
            CALL_FLAG,
            "echo",
            "--database",
            "/tmp/cache.db",
            "--endpoint",
            "http://127.0.0.1:9222",
            "--open",
            "1",
            app_base::orgs::OPEN_CONVERSATION_FLAG,
            "19:x@thread.v2",
            "--open-channel",
            "1",
        ];
        let arguments = parse(&input).expect("parsed");
        assert!(arguments.demo && arguments.read_only && arguments.autostart);
        assert_eq!(arguments.remote_command, Some(RemoteCommand::EchoCall));
        assert!(parse(&[]).is_ok());
    }
}
