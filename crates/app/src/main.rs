#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

mod account_session;
#[cfg(target_os = "macos")]
mod app_menu;
mod command_control;
#[cfg(windows)]
mod console_starter;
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
mod mac_open_browser;
#[cfg(any(target_os = "macos", test))]
mod mac_terminate;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod park_landing;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod park_personal;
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
use app_desktop::single_instance::{self, Claim, Launch};
pub use app_notify::notify;
#[cfg(target_os = "linux")]
use app_settings::linux_install;
use app_settings::{linux_update, quit_confirm, reopen_view, settings};
use app_sidebar::chat_filter;
#[cfg(test)]
use app_ui_kit::render;
use app_ui_kit::{appearance, theme, window_corners, zoom};
use app_viewers::{mermaid, video_player};
use app_widgets::{
    active_appearance, active_locale, i18n, keyboard_layout, main_window, nav_history,
};
#[cfg(any(windows, target_os = "macos"))]
use state::webview_sign_in;
use state::{
    app_state, backend, browser_control, browser_sign_in, caldav_credentials, chat_list_width,
    connection_banner, data, demo, directory_stills, external_browser, join_teams, manage_team,
    notice, org_actions, settings_section, sidebar_model,
};
#[cfg(test)]
use state::{channel_files, chat_settings_actions, demo_profiles};

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use store::Store;

use crate::call::remote_command::{
    ADMIT_ALL_FLAG, CALL_FLAG, HANG_UP_FLAG, JOIN_FLAG, RemoteCommand, UNMUTE_FLAG,
};
use account_session::{AccountSession, OnExit};
use app_base::accounts::Accounts;
use loaded_accounts::OpenedAccount;
use views::shell::{OpenTarget, Startup, bind_keys};

const LINUX_APP_ID: &str = "rusty-teams";
const VERSION_MARKER: &str = concat!("teams-build:", env!("TEAMS_BUILD_VERSION"));
const WINDOW_WIDTH: f32 = 1240.;
const WINDOW_HEIGHT: f32 = 820.;
const WINDOW_MIN_WIDTH: f32 = 640.;
const WINDOW_MIN_HEIGHT: f32 = 480.;
const ENDPOINT_UNREGISTER_TIMEOUT: Duration = Duration::from_millis(800);
const SINGLE_INSTANCE_NAME: &str = "rusty-teams";
const NO_WINDOW_MARKER: &str = "no-window.lock";

#[derive(Default)]
struct Arguments {
    demo: bool,
    /// Demo fixtures without work-only Teams/channel chrome (ADR 0031).
    demo_personal: bool,
    /// Live personal Teams Free path (`teams.live.com`).
    personal: bool,
    account: Option<String>,
    read_only: bool,
    no_window: bool,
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
    meeting_shortcut: Option<u64>,
    open_link: Option<String>,
    chrome_approval: bool,
    chrome_user_data: Option<PathBuf>,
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
            "--no-window" => arguments.no_window = true,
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
            app_desktop::notify::platform::MEETING_FLAG => {
                arguments.meeting_shortcut = Some(
                    input
                        .next()
                        .and_then(|s| s.parse().ok())
                        .ok_or("invalid meeting shortcut")?,
                );
            }
            CALL_FLAG => {
                arguments.remote_command =
                    input.next().and_then(|text| RemoteCommand::decode(&text))
            }
            "--database" => arguments.database = input.next().map(PathBuf::from),
            "--endpoint" => arguments.endpoint = input.next(),
            "--chrome-approval" => arguments.chrome_approval = true,
            "--chrome-user-data" => match input.next() {
                Some(dir) if !dir.starts_with("--") => {
                    arguments.chrome_user_data = Some(PathBuf::from(dir));
                }
                _ => return Err("--chrome-user-data requires a directory".into()),
            },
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
            // Opened through the remote command, on a cold start too.
            app_base::orgs::OPEN_LINK_FLAG | app_base::link_handler::HANDLED_LINK_FLAG => {
                arguments.open_link = input.next()
            }
            "--open-channel" => {
                arguments.open_target = input
                    .next()
                    .and_then(|value| value.parse().ok())
                    .map(OpenTarget::Channel)
            }
            // A meeting link as the argument opens like one macOS hands over: a handler on other
            // systems, or the app relaunching itself with a link that waits for calls.
            link if teams_core::opened_meeting_link(link).is_some() => {
                arguments.open_link = Some(link.to_owned())
            }
            _ => return Err(format!("unknown argument {flag:?}")),
        }
    }
    if arguments.chrome_approval {
        if arguments.endpoint.is_some() {
            return Err("--chrome-approval cannot be combined with --endpoint".into());
        }
        if arguments.demo {
            eprintln!("--chrome-approval has no effect with --demo");
        }
    } else if arguments.chrome_user_data.is_some() {
        return Err("--chrome-user-data requires --chrome-approval".into());
    }
    Ok(arguments)
}

impl Arguments {
    /// The app keeps a list of accounts. A cache or browser of the user's own is one account, and
    /// without a window nobody could switch.
    fn keeps_accounts(&self) -> bool {
        self.database.is_none() && !self.external_browser() && !self.no_window
    }

    /// The flags that count for every account beside the first one. The demo's other account is
    /// the personal one.
    fn for_another_account(&self) -> Arguments {
        Arguments {
            demo: self.demo,
            demo_personal: self.demo,
            read_only: self.read_only,
            no_window: self.no_window,
            demo_sync: self.demo_sync,
            ..Arguments::default()
        }
    }

    /// The app signs in through a browser it does not manage: `--endpoint` or
    /// `--chrome-approval`. There is no profile of ours to create, migrate or drop.
    fn external_browser(&self) -> bool {
        self.endpoint.is_some() || self.chrome_approval
    }
}

/// The call command or link of this start, which the app runs once it is ready for it.
fn start_command(arguments: &Arguments) -> Option<RemoteCommand> {
    let link = arguments.open_link.clone().map(RemoteCommand::OpenLink);
    arguments.remote_command.clone().or(link)
}

/// The chat comes first, so a call or a link of the same start ends up in front as on a cold start.
fn launch_for_running_app(arguments: &Arguments) -> Launch {
    let open = arguments.open_target.clone().map(RemoteCommand::Open);
    let command = start_command(arguments);
    let account = arguments.account.clone().map(RemoteCommand::ShowAccount);
    Launch {
        hands_on_token: command.is_none(),
        commands: account
            .into_iter()
            .chain(open)
            .chain(command)
            .map(|command| command.encode())
            .collect(),
    }
}

/// A running app does what this start asks for. Without one, this process queues its command for
/// itself, but not the open target: the first window opens that.
fn claim_or_queue(
    arguments: &Arguments,
    claim: impl FnOnce(&Launch) -> Claim,
    queue: impl FnOnce(&str),
) -> Claim {
    let claimed = claim(&launch_for_running_app(arguments));
    if claimed == Claim::Primary
        && let Some(command) = start_command(arguments)
    {
        queue(&command.encode());
    }
    claimed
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

/// Raises a notice for every file dialog that does not open, whichever part of the app asked for it.
/// Only on Linux: macOS reports no failure, and Windows also reports one when the window behind the
/// dialog closes.
fn tell_file_dialog_failures(cx: &App) {
    if !cfg!(target_os = "linux") {
        return;
    }
    let cx = cx.to_async();
    zoom::on_file_dialog_failure(move |reason| {
        log::warn!("file dialog not opened: {reason}");
        cx.update(|cx| {
            let app = cx.try_global::<app_state::AppHandle>();
            let Some(app) = app.map(|handle| handle.0.clone()) else {
                return;
            };
            let text = i18n::tr_with(
                "notice.generic_detail",
                &[("detail", &notice::short_error(&reason))],
            );
            app.update(cx, |state, cx| state.raise_notice(text, None, cx));
        });
    });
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
    let words: Vec<String> = std::env::args().skip(1).collect();
    if app_base::link_handler::is_tampered(&words) {
        eprintln!("not a Teams link");
        std::process::exit(2);
    }
    if command_line::is_command(&words) {
        app_base::shell_console::attach();
        // Local access belongs to the first account, which is not the default one any more once
        // that one signed out.
        if !words
            .iter()
            .any(|word| word.starts_with(store::account::ACCOUNT_FLAG))
            && let Some(first) = Accounts::path().and_then(|file| Accounts::first(&file))
        {
            let _ = store::account::select(&first);
        }
        std::process::exit(command_line::run(std::env::args_os(), || {
            state::account_context::AccountContext::saved_database(store::account::process())
        }));
    }
    let arguments = match parse_arguments(words) {
        Ok(arguments) => arguments,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let accounts_file = (!arguments.demo && arguments.keeps_accounts())
        .then(Accounts::path)
        .flatten();
    // The app that loads the list has this account already: it shows it instead of a second app.
    let listed = arguments.account.clone().map(Some).filter(|slot| {
        accounts_file.as_deref().is_some_and(|file| {
            let accounts = Accounts::load(file, store::account::Account::data_local_dir);
            accounts.slots().contains(slot)
        })
    });
    if let Some(account) = arguments.account.as_ref().filter(|_| listed.is_none())
        && let Err(error) = store::account::select(account)
    {
        eprintln!("{error}");
        std::process::exit(2);
    }
    if let Some(key) = arguments.meeting_shortcut {
        // The taskbar may still hold an old shortcut after the app exits.
        // Only the instance that published it can resolve the key.
        if !arguments.demo && arguments.database.is_none() {
            single_instance::forward_in_background(
                &store::account::process().scoped(SINGLE_INSTANCE_NAME),
                &format!("meeting-shortcut {key}"),
            );
        }
        return;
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
    gpui_kit::report_frames_to(diagnostics::note_frame);
    #[cfg(target_os = "linux")]
    app_base::linux_certificates::trust_the_host();
    #[cfg(target_os = "linux")]
    app_base::linux_fonts::hide_system_color_emoji();
    #[cfg(target_os = "linux")]
    app_base::linux_gpu::leave_sleeping_chips_alone();
    let account = store::account::process().clone();
    // The data folder may just have got its new name.
    let accounts_file = accounts_file.and_then(|_| Accounts::path());
    let mut list = match &accounts_file {
        Some(file) if store::account::process().name().is_none() => {
            Accounts::load(file, store::account::Account::data_local_dir)
        }
        _ => Accounts::only(account.name().map(str::to_owned)),
    };
    if let Some(slot) = &listed {
        list.show(slot.clone());
    }
    let mut sign_out_notices = std::collections::HashMap::new();
    if !arguments.demo && arguments.database.is_none() {
        let relaunch_value = std::env::var(updater::RELAUNCH_ENV).ok();
        if let Some(value) = &relaunch_value {
            updater::wait_for_previous_exit(value);
        }
        let relaunched = relaunch_value.is_some();
        let name = store::account::process().scoped(SINGLE_INSTANCE_NAME);
        let claimed = claim_or_queue(
            &arguments,
            |launch| single_instance::claim(&name, relaunched, launch),
            single_instance::queue_command,
        );
        let marker = data_path(NO_WINDOW_MARKER);
        if claimed == Claim::Forwarded {
            if arguments.no_window {
                eprintln!(
                    "Rusty Teams is already running for this account; quit it first to start with --no-window"
                );
                std::process::exit(1);
            }
            if marker.is_file() {
                app_desktop::message::show(&app_base::ui_locale::tr(
                    "errors.app.runs_without_window",
                ));
                std::process::exit(1);
            }
            return;
        }
        if arguments.no_window {
            // The first start of an account has no folder yet.
            let written = marker
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&marker, std::process::id().to_string()));
            if let Err(error) = written {
                log::warn!("no note about running without a window: {error}");
            }
        } else {
            let _ = std::fs::remove_file(&marker);
        }
        for slot in list.slots().to_vec() {
            let Ok(account) = app_base::accounts::account(&slot) else {
                continue;
            };
            let signing_out = sign_out::is_pending(&account);
            let mut notice = sign_out::finish_pending(&account);
            // A browser of its own cannot sign in with the email the change is for.
            if notice.is_none() && arguments.endpoint.is_none() {
                notice = sign_out::finish_account_change(&account);
            }
            match notice {
                Some(key) => {
                    sign_out_notices.insert(slot, key);
                }
                None if signing_out => list.remove(&slot),
                None => {}
            }
        }
        if let Some(file) = &accounts_file
            && file.exists()
            && store::account::process().name().is_none()
            && let Err(error) = list.save(file)
        {
            diagnostics::record(format!("accounts: not saved: {error}"));
        }
    } else if let Some(link) = &arguments.open_link {
        // Demo and test databases skip the single-instance claim, which would queue the link.
        single_instance::queue_command(&RemoteCommand::OpenLink(link.clone()).encode());
    }
    if !arguments.demo {
        for slot in list.slots() {
            let Ok(account) = app_base::accounts::account(slot) else {
                continue;
            };
            let database = arguments.database.as_deref();
            views::image_viewer::remove_opened_pictures(&account, database);
            if let Some(folder) = agent_api::files::folder(&account, database) {
                agent_api::files::keep_clean(folder);
            }
        }
    }
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    updater::clean_up_old_binary();
    #[cfg(windows)]
    if !arguments.demo {
        console_starter::keep_beside_app();
        app_base::installed_app::keep_version();
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if arguments.no_window {
        browser::open_no_windows();
    }
    let on_exit = OnExit::default();
    let another = arguments.for_another_account();
    // The start flags count for the account they were given with.
    let flagged = listed.unwrap_or_else(|| list.slots()[0].clone());
    let flags_of = |account: &store::account::Account| match account.name() == flagged.as_deref() {
        true => &arguments,
        false => &another,
    };
    let mut sessions: Vec<AccountSession> = Vec::new();
    let mut unopened = Vec::new();
    for slot in list.slots() {
        let Ok(account) = app_base::accounts::account(slot) else {
            continue;
        };
        let flags = flags_of(&account);
        match AccountSession::open(account, flags, on_exit.clone()) {
            Ok(session) => sessions.push(session),
            Err(error) if sessions.is_empty() => panic!("cache database: {error}"),
            Err(error) => {
                let error = error.without_path().to_string();
                diagnostics::record(format!("accounts: a cache cannot be opened: {error}"));
                unopened.push(error);
            }
        }
    }
    let store = sessions[0].store.clone();
    for session in &sessions[1..] {
        session.share_app_settings(&store);
    }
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
    user_input.set_away_after(user_activity::load_away_after(&store));
    for session in &mut sessions {
        let flags = flags_of(&session.account);
        session.start(flags, &user_input);
    }
    let mode = sessions[0].mode;
    let loaded_on_exit = on_exit.clone();
    let startup_zoom = appearance::load(&store).zoom;
    let platform = zoom::wrap(
        gpui_kit::platform::current_platform(arguments.no_window),
        startup_zoom,
        ::store::account::process()
            .scoped(LINUX_APP_ID)
            .into_owned(),
    );
    let mut application = Application::with_platform(platform);
    let user_agent = http_identity::user_agent(std::env::consts::OS);
    if let Ok(http_client) = reqwest_client::ReqwestClient::user_agent(&user_agent) {
        application = application.with_http_client(Arc::new(http_client));
    }
    // A Dock click with no window open reopens the main window closed into the tray.
    // GPUI runs this callback outside an update, so `show`'s deferred work would wait
    // for the next unrelated update. A spawned task runs it in its own update.
    #[cfg(target_os = "macos")]
    if !arguments.no_window {
        application.on_reopen(|cx| {
            cx.spawn(async |cx| cx.update(main_window::show)).detach();
        });
    }

    // A Teams link opened from another app (an `msteams:` link from Outlook or the Teams web
    // launcher) reaches the running app here, also on the launch it caused. It runs like a
    // forwarded command once the app is ready for it.
    application.on_open_urls(|urls| {
        for url in urls {
            single_instance::deliver(&RemoteCommand::OpenLink(url).encode());
        }
    });

    // The Dock menu's Quit, a `quit` Apple Event and log out ask or hang up like Cmd+Q.
    #[cfg(target_os = "macos")]
    mac_terminate::install();
    #[cfg(target_os = "macos")]
    app_menu::keep_one_full_screen_item();

    application
        .with_assets(app_ui_kit::assets::AppAssets)
        .run(move |cx| {
            #[cfg(windows)]
            cx.set_app_identity(
                &app_desktop::notify::platform::meeting_app_id(),
                &app_base::app_name(),
            );
            gpui_kit::init(cx);
            tell_file_dialog_failures(cx);
            cx.set_global(gpui_kit::base::RichCopyWriter(|copy, cx| {
                app_base::rich_clipboard::write(copy.text, copy.html, cx)
            }));
            #[cfg(target_os = "macos")]
            let on_quit = loaded_on_exit.clone();
            cx.on_app_quit(move |cx| {
                if arguments.no_window {
                    let _ = std::fs::remove_file(data_path(NO_WINDOW_MARKER));
                }
                // The process ends after this: a call report still waiting for its
                // diagnostics or for the writer task is written now, or it is lost.
                for state in loaded_accounts::states(cx) {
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
            let use_settings_file = !mode.demo && arguments.database.is_none();
            active_appearance::install_with_options(
                &store,
                (!mode.demo)
                    .then(|| store::account::process().name())
                    .flatten(),
                use_settings_file,
                cx,
            );
            active_appearance::watch_theme_files(cx);
            if use_settings_file {
                active_appearance::watch_settings_file(store.clone(), cx);
            }
            #[cfg(target_os = "linux")]
            if !mode.demo && !arguments.no_window {
                active_appearance::show_app_icon_on_desktop(cx);
            }
            // Linux desktops round their windows; the frame here is drawn by the app.
            #[cfg(target_os = "linux")]
            cx.set_global(gpui_kit::component::WindowCornerRadius(px(
                window_corners::window_corner_radius(),
            )));
            // Window buttons draw their glyphs at the icon theme's weight, read in the background.
            #[cfg(target_os = "linux")]
            if !arguments.no_window {
                gpui_kit::component::preload_window_controls();
            }
            active_locale::install(&store, cx);
            theme::apply(cx);
            #[cfg(target_os = "macos")]
            app_menu::bind_keys(cx);
            views::custom_keys::load(&store);
            bind_keys(cx);
            keyboard_layout::follow_layout_changes(cx);
            crate::views::shortcuts::follow_layout_changes(cx);
            let mut opened: Vec<_> = sessions
                .into_iter()
                .map(|session| OpenedAccount::new(session, arguments.channels_tab, cx))
                .collect();
            for account in &opened {
                let slot = account.home.read(cx).account.name().map(str::to_owned);
                if let Some(key) = sign_out_notices.get(&slot) {
                    account.home.update(cx, |state, cx| {
                        state.raise_notice(app_base::ui_locale::tr(key), None, cx)
                    });
                }
            }
            let first = opened.remove(0);
            let state = first.home.clone();
            for error in &unopened {
                let text = app_base::ui_locale::tr_with(
                    "notice.generic_detail",
                    &[("detail", error.as_str())],
                );
                state.update(cx, |state, cx| state.raise_notice(text, None, cx));
            }
            // The home org's cache serves every org and window: the Teams stills are public.
            directory_stills::install_still_source(&state, cx);
            cx.set_global(views::app_hooks::UserActive(user_activity::track(
                user_input.clone(),
            )));
            views::shell::install_globals(&state, user_input.clone(), cx);
            #[cfg(target_os = "macos")]
            mac_terminate::attach(&state, cx);
            #[cfg(target_os = "macos")]
            app_menu::install(state.clone(), cx);
            if mode.capabilities().mcp_agents {
                agent_api::install(&state, cx);
                agents::install(state.clone(), cx);
                agent_direct::install(state.clone(), cx);
            }
            let (_, guests) = first.begin(cx);
            let accounts = loaded_accounts::install(state.clone(), guests, cx);
            // An app started for one account alone (`--account`) stays with it.
            if arguments.keeps_accounts() && store::account::process().name().is_none() {
                let opener = loaded_accounts::Opener {
                    list,
                    file: accounts_file,
                    arguments: another,
                    user_input,
                    on_exit: loaded_on_exit,
                };
                accounts.update(cx, |accounts, cx| accounts.load_others(opener, opened, cx));
            }

            // The main window decides when to quit (see `main_window`): closing it into
            // the tray leaves the app running without windows.
            cx.set_quit_mode(QuitMode::Explicit);
            if !arguments.no_window {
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
            }
            #[cfg(target_os = "linux")]
            if !arguments.demo && !arguments.no_window {
                linux_install::start(cx);
            }
            if !arguments.demo && !arguments.no_window {
                linux_update::start(cx);
            }
            if !arguments.autostart && !arguments.no_window {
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
    on_exit.end_presence(ENDPOINT_UNREGISTER_TIMEOUT);
    #[cfg(target_os = "linux")]
    on_exit.stop_browsers();
    #[cfg(windows)]
    updater::exit_now();
}

#[cfg(test)]
mod tests {
    use super::{
        ADMIT_ALL_FLAG, Arguments, CALL_FLAG, Claim, HANG_UP_FLAG, JOIN_FLAG, RemoteCommand,
        UNMUTE_FLAG, autostart, claim_or_queue, diagnostics, launch_for_running_app,
        parse_arguments,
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
    fn chrome_approval_flags_are_checked_together() {
        let arguments =
            parse(&["--chrome-approval", "--chrome-user-data", "profile"]).expect("parsed");
        assert!(arguments.chrome_approval);
        assert!(arguments.external_browser());
        assert_eq!(
            arguments.chrome_user_data.as_deref(),
            Some(std::path::Path::new("profile"))
        );
        for (input, error) in [
            (
                ["--chrome-approval", "--endpoint", "http://127.0.0.1:9222"].as_slice(),
                "--chrome-approval cannot be combined with --endpoint",
            ),
            (
                &["--chrome-user-data", "profile"],
                "--chrome-user-data requires --chrome-approval",
            ),
            (
                &["--chrome-approval", "--chrome-user-data"],
                "--chrome-user-data requires a directory",
            ),
            (
                &["--chrome-approval", "--chrome-user-data", "--read-only"],
                "--chrome-user-data requires a directory",
            ),
        ] {
            assert_eq!(parse(input).err().as_deref(), Some(error), "{input:?}");
        }
        assert!(!parse(&[]).expect("parsed").external_browser());
    }

    #[test]
    fn meeting_shortcut_only_accepts_an_opaque_key() {
        let args = parse(&["--account", "work", "--meeting-shortcut", "123"]).unwrap();
        assert_eq!(args.meeting_shortcut, Some(123));
        assert_eq!(args.account.as_deref(), Some("work"));
        assert!(parse(&["--meeting-shortcut", "https://example.test"]).is_err());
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
    fn a_meeting_link_as_the_argument_opens_it() {
        let link = "msteams:/l/meetup-join/19%3ameeting_a%40thread.v2/0?context=%7b%22Tid%22%3a%22t%22%2c%22Oid%22%3a%22o%22%7d";
        assert_eq!(parse(&[link]).unwrap().open_link.as_deref(), Some(link));
        let handled = [app_base::link_handler::HANDLED_LINK_FLAG, link];
        assert_eq!(parse(&handled).unwrap().open_link.as_deref(), Some(link));
    }

    #[test]
    fn a_running_app_gets_the_chat_and_the_command_of_the_start() {
        let id = "19:a@thread.v2";
        let link = "msteams:/l/message/19%3Aa%40thread.v2/1";
        let nothing: &[&str] = &[];
        for (input, commands) in [
            (nothing, nothing),
            (&["--autostart"], nothing),
            (&["--open-conversation"], nothing),
            (&["--open", "first"], nothing),
            (
                &["--open-conversation", id],
                &["open-conversation 19:a@thread.v2"],
            ),
            (&["--open", "2"], &["open-chat 2"]),
            (&["--open-channel", "0"], &["open-channel 0"]),
            (&["--open-link", link], &[&format!("open-link {link}")]),
            (
                &[HANG_UP_FLAG, "--open-conversation", id],
                &["open-conversation 19:a@thread.v2", "hang-up"],
            ),
        ] {
            let arguments = parse(input).expect("parsed");
            let launch = launch_for_running_app(&arguments);
            assert_eq!(launch.commands, commands, "{input:?}");
        }
    }

    #[test]
    fn a_start_that_only_shows_the_window_or_a_chat_hands_on_its_token() {
        let id = "19:a@thread.v2";
        for (input, hands_on_token) in [
            (&[] as &[&str], true),
            (&["--open-conversation", id], true),
            (&["--open", "2"], true),
            (&["--open-channel", "0"], true),
            (&[HANG_UP_FLAG], false),
            (&["--open-link", "msteams:/l/message/1"], false),
            (&["--open-conversation", id, HANG_UP_FLAG], false),
        ] {
            let launch = launch_for_running_app(&parse(input).expect("parsed"));
            assert_eq!(launch.hands_on_token, hands_on_token, "{input:?}");
        }
    }

    /// What this process queues for itself.
    fn queued(input: &[&str], claimed: Claim) -> Vec<String> {
        let mut queued = Vec::new();
        let arguments = parse(input).expect("parsed");
        claim_or_queue(
            &arguments,
            |_| claimed,
            |command| queued.push(command.to_owned()),
        );
        queued
    }

    #[test]
    fn a_first_start_queues_its_call_command_or_link() {
        let link = "msteams:/l/message/19%3Aa%40thread.v2/1";
        for (input, command) in [
            (&[HANG_UP_FLAG] as &[&str], "hang-up"),
            (&["--open-link", link], format!("open-link {link}").as_str()),
        ] {
            assert_eq!(queued(input, Claim::Primary), [command]);
            assert!(queued(input, Claim::Forwarded).is_empty(), "{input:?}");
        }
    }

    #[test]
    fn a_first_start_leaves_the_chat_to_its_window() {
        for chat in [
            ["--open-conversation", "19:a@thread.v2"],
            ["--open", "2"],
            ["--open-channel", "0"],
        ] {
            assert!(parse(&chat).expect("parsed").open_target.is_some());
            assert!(queued(&chat, Claim::Primary).is_empty(), "{chat:?}");
            let with_call = [&chat[..], &[HANG_UP_FLAG]].concat();
            assert_eq!(queued(&with_call, Claim::Primary), ["hang-up"]);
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

        let headless = parse(&["--no-window"]).unwrap();
        assert!(headless.no_window);
    }
}
