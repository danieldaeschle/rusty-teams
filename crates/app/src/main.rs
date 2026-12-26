#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

mod account_session;
#[cfg(target_os = "macos")]
mod app_menu;
#[cfg(test)]
mod crate_layers;
mod http_identity;
#[cfg(test)]
mod keyboard_layout_tests;
#[cfg(test)]
mod layout_guard;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux_browser;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod linux_park;
mod loaded_accounts;
mod loaded_orgs;
#[cfg(any(target_os = "macos", test))]
mod mac_terminate;
mod quit;
mod sign_out;
mod views;
mod window_placement;

pub use app_agents::agents;
use app_agents_state::{activity_center, agent_api};
use app_base::{autostart, crash_log, diagnostics, frame_log, updater, user_activity};
#[cfg(test)]
use app_base::{downloads, format};
pub use app_call::call;
use app_conversation::{agent_direct, inline_video};
use app_desktop::single_instance;
pub use app_notify::notify;
#[cfg(target_os = "linux")]
use app_settings::linux_install;
use app_settings::{linux_update, quit_confirm, reopen_view, settings};
use app_sidebar::chat_filter;
#[cfg(test)]
use app_ui_kit::render;
use app_ui_kit::{appearance, theme, window_corners, zoom};
use app_viewers::{mermaid, video_player};
use app_widgets::{active_appearance, active_locale, i18n, keyboard_layout, main_window};
#[cfg(windows)]
use state::webview_sign_in;
use state::{
    app_state, backend, browser_control, browser_sign_in, caldav_credentials, chat_list_width,
    connection_banner, data, demo, external_browser, manage_team, notice, org_actions,
    settings_section, sidebar_model,
};
#[cfg(test)]
use state::{channel_files, chat_settings_actions, demo_profiles, org_watch};

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use store::Store;

use crate::call::remote_command::{
    ADMIT_ALL_FLAG, CALL_FLAG, HANG_UP_FLAG, JOIN_FLAG, RemoteCommand, UNMUTE_FLAG,
};
use account_session::AccountSession;
use app_base::accounts::Accounts;
use views::shell::{OpenTarget, Startup, bind_keys};

const LINUX_APP_ID: &str = "rusty-teams";
const VERSION_MARKER: &str = concat!("teams-build:", env!("TEAMS_BUILD_VERSION"));
const WINDOW_WIDTH: f32 = 1240.;
const WINDOW_HEIGHT: f32 = 820.;
const WINDOW_MIN_WIDTH: f32 = 640.;
const WINDOW_MIN_HEIGHT: f32 = 480.;
const ENDPOINT_UNREGISTER_TIMEOUT: Duration = Duration::from_millis(800);
const SINGLE_INSTANCE_NAME: &str = "rusty-teams";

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
    open_link: Option<String>,
    /// The experimental account group in the rail, off unless asked for.
    account_rail: bool,
    /// The experimental account tab bar in the title bar, off unless asked for.
    account_tabs: bool,
    /// The expanded account tabs with their per-module counts, off unless asked for.
    expanded_tabs: bool,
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
            views::rail::ACCOUNT_RAIL_FLAG => arguments.account_rail = true,
            views::ACCOUNT_TABS_FLAG => arguments.account_tabs = true,
            views::EXPANDED_TABS_FLAG => arguments.expanded_tabs = true,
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
            app_base::orgs::REFUSED_ORG_FLAG => {
                input.next();
            }
            // Opened through the remote command: on a cold start `claim` queues it for this process too.
            app_base::orgs::OPEN_LINK_FLAG => arguments.open_link = input.next(),
            "--open-channel" => {
                arguments.open_target = input
                    .next()
                    .and_then(|value| value.parse().ok())
                    .map(OpenTarget::Channel)
            }
            _ => return Err(format!("unknown argument {flag:?}")),
        }
    }
    if arguments.remote_command.is_none()
        && let Some(name) = &arguments.account
    {
        arguments.remote_command = Some(RemoteCommand::OpenAccount(name.clone()));
    }
    Ok(arguments)
}

impl Arguments {
    /// The flags that apply to every account: the demo ones and `--read-only`, the safety net of
    /// a real-account test, which must hold for each account of the process, whether loaded at
    /// start, added later or opened by a forwarded `--account`. The cache, endpoint and personal
    /// path of the command line belong to the first account.
    fn for_another_account(&self) -> Arguments {
        Arguments {
            demo: self.demo,
            demo_personal: self.demo_personal,
            demo_sync: self.demo_sync,
            read_only: self.read_only,
            ..Arguments::default()
        }
    }
}

/// The accounts to load: the saved list with an asked account added, or with `--database` or
/// `--endpoint` the one account they apply to.
fn start_list(arguments: &Arguments, path: Option<&Path>) -> Accounts {
    if arguments.database.is_some() || arguments.endpoint.is_some() {
        return Accounts {
            slots: vec![arguments.account.clone()],
            shown: arguments.account.clone(),
            ..Accounts::default()
        };
    }
    let saved = path.and_then(Accounts::load);
    let default_used = arguments.demo || saved.is_some() || default_account_used();
    let mut list =
        app_base::accounts::start_list(saved, arguments.account.as_deref(), default_used);
    // `--demo --account multiple` tries several accounts: the demo's extra ones come too.
    if arguments.demo && arguments.account.as_deref() == Some(crate::demo::MULTIPLE_ACCOUNTS) {
        for account in &crate::demo::EXTRA_ACCOUNTS {
            list.add(&Some(account.name.to_owned()));
        }
    }
    list
}

/// Whether the default account's folder holds an account: a saved context or a signed-in cache.
fn default_account_used() -> bool {
    let account = store::account::process();
    state::account_context::AccountContext::path(account).is_some_and(|path| path.is_file())
        || store::default_database_path(account)
            .ok()
            .filter(|path| path.is_file())
            .and_then(|path| Store::open(&path).ok())
            .is_some_and(|store| crate::data::me(&store).is_some())
}

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);

fn data_path(name: &str) -> PathBuf {
    store::account::process()
        .data_local_dir()
        .map(|folder| folder.join(name))
        .unwrap_or_else(|| PathBuf::from(name))
}

fn main_window_options(store: &Store, cx: &App) -> WindowOptions {
    let min_size = size(px(WINDOW_MIN_WIDTH), px(WINDOW_MIN_HEIGHT));
    let mut options = views::title_bar::window_options(views::title_bar::title_bar_height(cx));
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

fn main() {
    video_player::prepare_locale();
    // Hidden helper modes that run and exit before any app setup or threads start.
    let mut raw = std::env::args().skip(1);
    match raw.next().as_deref() {
        Some(mermaid::RENDER_FLAG) => {
            mermaid::run_child(raw.next().as_deref() == Some(mermaid::DARK_ARGUMENT));
        }
        #[cfg(target_os = "linux")]
        Some(calling::vaapi_probe::PROBE_FLAG) => {
            calling::vaapi_probe::run_child(raw.next().as_deref());
        }
        _ => {}
    }
    let arguments = match parse_arguments(std::env::args().skip(1)) {
        Ok(arguments) => arguments,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    if let Some(account) = &arguments.account
        && let Err(error) = store::account::Account::named(account)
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
    #[cfg(target_os = "linux")]
    calling::vaapi_probe::install_subprocess_probe();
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
            .unwrap_or_else(|| data_path(diagnostics::PROCESS_FILE)),
    );
    let _ = diagnostics::enable_from_override();
    if let Some(Err(error)) = folder_move {
        diagnostics::record(format!("data folder: {error}"));
    }
    store::report_slow_locks_to(|message| diagnostics::record(message));
    #[cfg(target_os = "linux")]
    app_base::linux_fonts::hide_system_color_emoji();
    #[cfg(target_os = "linux")]
    app_base::linux_gpu::leave_sleeping_chips_alone();
    if !arguments.demo && arguments.database.is_none() {
        let relaunch_value = std::env::var(updater::RELAUNCH_ENV).ok();
        if let Some(value) = &relaunch_value {
            updater::wait_for_previous_exit(value);
        }
        let relaunched = relaunch_value.is_some();
        // A running instance opens the link itself; this process then only forwards it and exits.
        let command = arguments
            .remote_command
            .as_ref()
            .map(RemoteCommand::encode)
            .or_else(|| {
                arguments
                    .open_link
                    .clone()
                    .map(|link| RemoteCommand::OpenLink(link).encode())
            })
            .unwrap_or_default();
        if single_instance::claim(
            &store::account::process().scoped(SINGLE_INSTANCE_NAME),
            relaunched,
            &command,
        ) == single_instance::Claim::Forwarded
        {
            return;
        }
    } else if let Some(link) = &arguments.open_link {
        // Demo and test databases skip the single-instance claim, which would queue the link.
        single_instance::queue_command(&RemoteCommand::OpenLink(link.clone()).encode());
    }
    #[cfg(any(windows, target_os = "linux"))]
    updater::clean_up_old_binary();
    let list_path =
        (!arguments.demo && arguments.database.is_none() && arguments.endpoint.is_none())
            .then(Accounts::path)
            .flatten();
    let mut list = start_list(&arguments, list_path.as_deref());
    let another = arguments.for_another_account();
    // A pending sign-out finishes first: only then may an account signed out from among several
    // leave the list, before anything of it opens or shows.
    let mut prepared: Vec<_> = list
        .slots
        .iter()
        .filter_map(|slot| Some((slot.clone(), app_base::accounts::account(slot).ok()?)))
        .enumerate()
        .map(|(index, (slot, account))| {
            let flags = if index == 0 { &arguments } else { &another };
            let notice = account_session::prepare_folder(&account, flags);
            (slot, account, notice)
        })
        .collect();
    if let Some(path) = &list_path {
        let gone = sign_out::drop_signed_out(&mut list, |slot| {
            app_base::accounts::account(slot).ok()?.data_local_dir()
        });
        prepared.retain(|(slot, _, _)| !gone.contains(slot));
        if let Err(error) = list.save(path) {
            diagnostics::record(format!("accounts: not saved: {error}"));
        }
        let named = list.slots.iter().filter_map(|slot| slot.as_deref());
        if let Err(error) = autostart::move_account_entries(named) {
            diagnostics::record(format!("autostart: {error}"));
        }
    }
    let on_exit = loaded_accounts::OnExit::default();
    let mut sessions: Vec<(AccountSession, Option<&'static str>)> = prepared
        .into_iter()
        .enumerate()
        .map(|(index, (_, account, notice))| {
            let flags = if index == 0 { &arguments } else { &another };
            if !flags.demo {
                views::image_viewer::remove_opened_pictures(&account, flags.database.as_deref());
            }
            let session = AccountSession::open(account, flags, on_exit.presence.clone());
            (session, notice)
        })
        .collect();
    let shown_index = list.shown_index().min(sessions.len().saturating_sub(1));
    let store = sessions[0].0.store.clone();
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
    let user_input = user_activity::UserInput::new();
    for (index, (session, _)) in sessions.iter_mut().enumerate() {
        let flags = if index == 0 { &arguments } else { &another };
        session.start(flags, &user_input);
    }
    let mode = sessions[0].0.mode;
    let startup_zoom = appearance::load(&store).zoom;
    let platform = zoom::wrap(
        gpui_kit::platform::current_platform(false),
        startup_zoom,
        ::store::account::process()
            .scoped(LINUX_APP_ID)
            .into_owned(),
    );
    let loaded_on_exit = on_exit.clone();
    let mut application = Application::with_platform(platform);
    let user_agent = http_identity::user_agent(std::env::consts::OS);
    if let Ok(http_client) = reqwest_client::ReqwestClient::user_agent(&user_agent) {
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
        .with_assets(app_ui_kit::assets::AppAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            #[cfg(target_os = "macos")]
            let on_quit = loaded_on_exit.clone();
            cx.on_app_quit(move |cx| {
                // The process ends after this: a call report still waiting for its
                // diagnostics or for the writer task is written now, or it is lost.
                for state in loaded_accounts::all_states(cx) {
                    state.update(cx, |state, _| state.write_call_reports_on_quit());
                }
                // On macOS `run` never returns (NSApp terminates the process), so the
                // cleanup after it never runs. Stop the managed Chrome here instead.
                #[cfg(target_os = "macos")]
                on_quit.stop_browsers();
                updater::exit_after_grace();
                async {}
            })
            .detach();
            theme::load_fonts(cx);
            active_appearance::install(&store, cx);
            active_appearance::watch_theme_files(cx);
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
            keyboard_layout::follow_layout_changes(cx);
            if arguments.account_rail {
                views::rail::enable_account_rail(cx);
            }
            if arguments.account_tabs {
                views::enable_account_tabs(cx);
            }
            if arguments.expanded_tabs {
                views::enable_expanded_tabs(cx);
            }
            let accounts = loaded_accounts::install(loaded_on_exit.clone(), cx);
            let channels_tab = arguments.channels_tab;
            let homes: Vec<_> = sessions
                .into_iter()
                .map(|(session, notice)| {
                    let home = accounts.update(cx, |accounts, cx| {
                        accounts.open(session, |state| state.start_on_channels = channels_tab, cx)
                    });
                    if let Some(key) = notice {
                        home.update(cx, |state, cx| {
                            state.raise_notice(app_base::ui_locale::tr(key), None, cx)
                        });
                    }
                    home
                })
                .collect();
            let state = homes[0].clone();
            let opener = loaded_accounts::Opener {
                arguments: another,
                user_input: user_input.clone(),
            };
            accounts.update(cx, |accounts, cx| {
                accounts.keep_list(list, list_path, opener);
                accounts.show(shown_index, cx);
            });
            cx.set_global(views::app_hooks::UserActive(user_activity::track(
                user_input.clone(),
            )));
            let shown = accounts.read(cx).shown(cx).unwrap_or_else(|| state.clone());
            views::shell::install_globals(&shown, user_input, cx);
            #[cfg(target_os = "macos")]
            mac_terminate::attach(&state, cx);
            #[cfg(target_os = "macos")]
            app_menu::install(state.clone(), cx);
            if mode.capabilities().mcp_agents {
                agent_api::init(state.read(cx).store.clone(), arguments.demo, cx);
                agents::install(state.clone(), cx);
                agent_direct::install(state.clone(), cx);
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
                            loaded_accounts::MainRoot::new(open_target, startup, window, cx)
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
    on_exit.presence.on_exit(ENDPOINT_UNREGISTER_TIMEOUT);
    #[cfg(target_os = "linux")]
    on_exit.stop_browsers();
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
            assert_eq!(
                arguments.remote_command,
                Some(RemoteCommand::OpenAccount("work".to_owned())),
                "{input:?}"
            );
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

    #[test]
    fn another_account_keeps_read_only_and_drops_the_first_accounts_paths() {
        let first = parse(&[
            "--demo",
            "--demo-personal",
            "--read-only",
            "--personal",
            "--database",
            "/tmp/cache.db",
            "--endpoint",
            "http://127.0.0.1:9222",
            "--account",
            "work",
        ])
        .expect("parsed");
        let another = first.for_another_account();
        assert!(another.read_only && another.demo && another.demo_personal);
        assert!(!another.personal);
        assert!(another.database.is_none() && another.endpoint.is_none());
        assert!(another.account.is_none() && another.remote_command.is_none());
        assert!(!parse(&["--demo"]).unwrap().for_another_account().read_only);
    }

    #[test]
    fn a_demo_with_a_named_account_loads_the_default_one_and_that_one() {
        let demo = parse(&["--demo"]).expect("parsed");
        let alone = super::start_list(&demo, None);
        assert_eq!(alone.slots, [None]);
        let named = parse(&["--demo", "--account", "second"]).expect("parsed");
        let list = super::start_list(&named, None);
        assert_eq!(list.slots, [None, Some("second".to_owned())]);
        assert_eq!(list.shown, Some("second".to_owned()));
    }

    #[test]
    fn a_demo_with_multiple_accounts_loads_the_demo_extra_accounts_too() {
        let multiple = crate::demo::MULTIPLE_ACCOUNTS;
        let arguments = parse(&["--demo", "--account", multiple]).expect("parsed");
        let list = super::start_list(&arguments, None);
        assert_eq!(
            list.slots,
            [
                None,
                Some(multiple.to_owned()),
                Some("demo-woodgrove".to_owned()),
                Some("demo-adatum".to_owned()),
            ]
        );
        assert_eq!(list.shown, Some(multiple.to_owned()));
        // Without the demo the name is just an account.
        let real = parse(&["--account", multiple]).expect("parsed");
        assert!(!real.demo);
    }

    #[test]
    fn the_account_rail_is_off_unless_asked_for() {
        assert!(!parse(&["--demo"]).expect("parsed").account_rail);
        let arguments = parse(&["--demo", crate::views::rail::ACCOUNT_RAIL_FLAG]).expect("parsed");
        assert!(arguments.account_rail);
    }

    #[test]
    fn the_account_tabs_are_off_unless_asked_for() {
        assert!(!parse(&["--demo"]).expect("parsed").account_tabs);
        let arguments = parse(&["--demo", crate::views::ACCOUNT_TABS_FLAG]).expect("parsed");
        assert!(arguments.account_tabs);
    }

    #[test]
    fn the_expanded_tabs_are_off_unless_asked_for() {
        assert!(!parse(&["--demo"]).expect("parsed").expanded_tabs);
        let arguments = parse(&["--demo", crate::views::EXPANDED_TABS_FLAG]).expect("parsed");
        assert!(arguments.expanded_tabs);
    }
}
