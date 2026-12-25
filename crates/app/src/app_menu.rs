//! The macOS menu bar. Mirrors the menus of the Teams desktop client on macOS (app
//! menu, Edit, View, Window, Help) with the app's own name in place of "Microsoft Teams".
//!
//! Menu items are enabled when their action is available: the app-menu, View zoom and
//! Window actions have global or main-window handlers, the Edit actions only while a
//! text field has focus.
//!
//! The menu titles follow the UI language. The Window menu is registered here as the
//! macOS windows menu (window list, tiling items). The items macOS adds itself (Dictation,
//! Emoji, Help search) do not follow the UI language: the bundle has no localizations.

use std::ptr::NonNull;

use app_base::APP_NAME;
use app_base::ui_locale::{tr, tr_with};
use block2::RcBlock;
use gpui_kit::component::input::{Copy, Cut, Delete, Paste, Redo, SelectAll, Undo};
use gpui_kit::*;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSApplication, NSMenu, NSMenuDidBeginTrackingNotification, NSWindowStyleMask};
use objc2_foundation::{
    NSDictionary, NSNotification, NSNotificationCenter, NSNumber, NSString, NSUserDefaults,
    ns_string,
};

use crate::active_locale::ActiveLocale;
use crate::app_state::AppState;
use crate::settings_section::SettingsSection;
use crate::views::actions::{COMPOSER_KEY_CONTEXT, PastePlainText};
use crate::views::shortcuts::{OpenSettings, ZoomIn, ZoomOut, ZoomReset};

/// "Rusty Teams Help" opens the project README.
const HELP_URL: &str = "https://github.com/danieldaeschle/rusty-teams#readme";

actions!(
    app_menu,
    [
        AboutApp,
        HideApp,
        HideOtherApps,
        ShowAllApps,
        ShowMainWindow,
        QuitApp,
        ToggleFullScreen,
        CloseWindow,
        MinimizeWindow,
        ZoomWindow,
        BringAllToFront,
        OpenHelp,
        CollectSupportFiles,
        CheckForUpdates
    ]
);

/// Binds the menu shortcuts. Call before the other key bindings: the menu shows the
/// first binding of an action, and the shared shortcuts list `ctrl-…` before `cmd-…`.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-h", HideApp, None),
        KeyBinding::new("alt-cmd-h", HideOtherApps, None),
        KeyBinding::new("cmd-q", QuitApp, None),
        KeyBinding::new(
            "alt-cmd-shift-v",
            PastePlainText,
            Some(COMPOSER_KEY_CONTEXT),
        ),
        KeyBinding::new("cmd-0", ZoomReset, None),
        KeyBinding::new("cmd-+", ZoomIn, Some("!Composer")),
        KeyBinding::new("cmd--", ZoomOut, None),
        KeyBinding::new("ctrl-cmd-f", ToggleFullScreen, None),
        KeyBinding::new("fn-f", ToggleFullScreen, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-m", MinimizeWindow, None),
    ]);
}

/// Registers the menu actions and sets the menu bar. Call after all key bindings,
/// the menu reads its shortcuts from the keymap.
pub fn install(state: Entity<AppState>, cx: &mut App) {
    cx.on_action(|_: &AboutApp, cx| open_settings(SettingsSection::About, cx));
    // The main window handles `OpenSettings` itself; this runs when another window
    // (a call) is in front or the main window is closed into the tray.
    cx.on_action(|_: &OpenSettings, cx| open_settings(SettingsSection::General, cx));
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOtherApps, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAllApps, cx| cx.unhide_other_apps());
    cx.on_action(|_: &ShowMainWindow, cx| crate::main_window::show(cx));
    cx.on_action(|_: &QuitApp, cx| crate::quit::request(crate::quit::QuitFrom::ActiveWindow, cx));
    register_window_actions(cx);
    cx.on_action(|_: &OpenHelp, cx| open_help(cx));
    cx.on_action(|_: &CollectSupportFiles, cx| collect_support_files(cx));
    // The update notices show in the main window, so bring it up first.
    cx.on_action(|_: &CheckForUpdates, cx| {
        crate::main_window::show(cx);
        cx.defer(|cx| crate::linux_update::check(true, cx));
    });
    cx.set_global(MenuState(state));
    set_menus(cx);
    cx.observe_global::<ActiveLocale>(set_menus).detach();
    name_full_screen_item_when_menus_open();
}

/// Full screen, Minimize, Zoom and Bring All to Front act on the windows themselves.
fn register_window_actions(cx: &mut App) {
    cx.on_action(|_: &ToggleFullScreen, cx| {
        with_active_window(cx, |window| window.toggle_fullscreen())
    });
    cx.on_action(|_: &MinimizeWindow, cx| {
        with_active_window(cx, |window| window.minimize_window())
    });
    cx.on_action(|_: &ZoomWindow, cx| with_active_window(cx, |window| window.zoom_window()));
    cx.on_action(|_: &BringAllToFront, cx| bring_all_to_front(cx));
}

/// macOS adds its own "Enter Full Screen" to the View menu because it does not recognize ours.
/// It reads this setting while the app starts.
pub fn keep_one_full_screen_item() {
    let key = ns_string!("NSFullScreenMenuItemEverywhere");
    let off = NSNumber::new_bool(false);
    let defaults = NSDictionary::from_slices(&[key], &[off.as_ref()]);
    // SAFETY: the value is a number, which this key expects.
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };
}

fn name_full_screen_item_when_menus_open() {
    let on_open = RcBlock::new(|_: NonNull<NSNotification>| name_full_screen_item());
    // SAFETY: AppKit posts this on the main thread, where the block runs right away.
    unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSMenuDidBeginTrackingNotification),
            None,
            None,
            &on_open,
        );
    }
}

/// "Exit Full Screen" while the window in front is in full screen, as in other Mac apps.
fn name_full_screen_item() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let enter = NSString::from_str(&tr("app_menu.full_screen"));
    let exit = NSString::from_str(&tr("app_menu.exit_full_screen"));
    let item = submenu(&app, &tr("app_menu.menu_view")).and_then(|menu| {
        menu.itemWithTitle(&enter)
            .or_else(|| menu.itemWithTitle(&exit))
    });
    if let Some(item) = item {
        item.setTitle(if is_front_window_full_screen(&app) {
            &exit
        } else {
            &enter
        });
    }
}

fn is_front_window_full_screen(app: &NSApplication) -> bool {
    app.mainWindow()
        .is_some_and(|window| window.styleMask().contains(NSWindowStyleMask::FullScreen))
}

fn set_menus(cx: &mut App) {
    cx.set_menus(menus(crate::linux_update::checks_releases()));
    register_window_menu(&tr("app_menu.menu_window"));
}

/// GPUI registers only a menu named exactly "Window" as the macOS windows menu, and every
/// `set_menus` builds a new menu bar, so the translated one is registered after each call.
fn register_window_menu(name: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let menu = submenu(&app, name);
    // An untranslated "Window" is registered already; macOS can add its items twice when
    // the same menu is set again.
    if let Some(menu) = menu
        && app
            .windowsMenu()
            .is_none_or(|current| !std::ptr::eq(&*current, &*menu))
    {
        app.setWindowsMenu(Some(&menu));
    }
}

fn submenu(app: &NSApplication, name: &str) -> Option<Retained<NSMenu>> {
    app.mainMenu()?
        .itemWithTitle(&NSString::from_str(name))?
        .submenu()
}

struct MenuState(Entity<AppState>);

impl Global for MenuState {}

fn app_state(cx: &App) -> Option<Entity<AppState>> {
    cx.try_global::<MenuState>().map(|menu| menu.0.clone())
}

/// Brings the main window up, then opens settings in it. The second step is deferred
/// so a main window reopened from the tray exists and listens before the event fires.
fn open_settings(section: SettingsSection, cx: &mut App) {
    let Some(state) = app_state(cx) else {
        return;
    };
    crate::main_window::show(cx);
    cx.defer(move |cx| state.update(cx, |state, cx| state.open_settings(section, cx)));
}

/// Opens the README in the browser chosen in Settings, like other links in the app.
fn open_help(cx: &mut App) {
    let Some(state) = app_state(cx) else {
        return;
    };
    let store = state.read(cx).store.clone();
    crate::external_browser::open_url(cx, &store, HELP_URL);
}

/// Same as "Create support bundle" in Settings > Help: write it and show it in Finder.
fn collect_support_files(cx: &mut App) {
    let Some(state) = app_state(cx) else {
        return;
    };
    match state.read(cx).create_support_bundle() {
        Ok(bundle) => AppState::reveal_support_bundle(&bundle),
        Err(error) => app_base::diagnostics::record(format!("support bundle: {error}")),
    }
}

/// Menu and shortcut actions run inside the update of the window in front, and GPUI
/// cannot update a window from within its own update. Deferred, the call runs after it.
fn with_active_window(cx: &mut App, act: impl FnOnce(&mut Window) + 'static) {
    let Some(handle) = cx.active_window() else {
        return;
    };
    cx.defer(move |cx| {
        handle.update(cx, |_, window, _| act(window)).ok();
    });
}

/// Raises every window, then the one in front again so it stays on top. Toasts and
/// call overlays cannot be minimized; they are left alone so they never take focus.
fn bring_all_to_front(cx: &mut App) {
    let active = cx.active_window();
    cx.defer(move |cx| {
        let others = cx
            .windows()
            .into_iter()
            .filter(|window| Some(*window) != active);
        for window in others.chain(active).collect::<Vec<_>>() {
            window
                .update(cx, |_, window, _| {
                    if window.is_minimizable() {
                        window.activate_window();
                    }
                })
                .ok();
        }
        cx.activate(true);
    });
}

/// The menu bar in the current UI language. `updates` adds "Check for Updates…",
/// shown only where Settings offers the same check.
pub fn menus(updates: bool) -> Vec<Menu> {
    let app = [("app", APP_NAME)];
    let mut help = vec![
        MenuItem::action(tr_with("app_menu.help", &app), OpenHelp),
        MenuItem::action(tr("app_menu.collect_support_files"), CollectSupportFiles),
    ];
    if updates {
        help.push(MenuItem::action(
            tr("app_menu.check_for_updates"),
            CheckForUpdates,
        ));
    }
    vec![
        Menu::new(APP_NAME).items([
            MenuItem::action(tr_with("app_menu.about", &app), AboutApp),
            MenuItem::separator(),
            MenuItem::action(tr("app_menu.settings"), OpenSettings),
            MenuItem::separator(),
            MenuItem::os_submenu(tr("app_menu.services"), SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action(tr_with("app_menu.hide", &app), HideApp),
            MenuItem::action(tr("app_menu.hide_others"), HideOtherApps),
            MenuItem::action(tr("app_menu.show_main_window"), ShowMainWindow),
            MenuItem::action(tr("app_menu.show_all"), ShowAllApps),
            MenuItem::separator(),
            MenuItem::action(tr_with("app_menu.quit", &app), QuitApp),
        ]),
        // The OS actions also reach native dialogs (file picker); in our windows macOS
        // hands them back to GPUI as the text field actions.
        Menu::new(tr("app_menu.menu_edit")).items([
            MenuItem::os_action(tr("app_menu.undo"), Undo, OsAction::Undo),
            MenuItem::os_action(tr("app_menu.redo"), Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action(tr("app_menu.cut"), Cut, OsAction::Cut),
            MenuItem::os_action(tr("app_menu.copy"), Copy, OsAction::Copy),
            MenuItem::os_action(tr("app_menu.paste"), Paste, OsAction::Paste),
            MenuItem::action(tr("app_menu.paste_and_match_style"), PastePlainText),
            MenuItem::action(tr("app_menu.delete"), Delete),
            MenuItem::os_action(tr("app_menu.select_all"), SelectAll, OsAction::SelectAll),
        ]),
        Menu::new(tr("app_menu.menu_view")).items([
            MenuItem::action(tr("app_menu.actual_size"), ZoomReset),
            MenuItem::action(tr("app_menu.zoom_in"), ZoomIn),
            MenuItem::action(tr("app_menu.zoom_out"), ZoomOut),
            MenuItem::separator(),
            MenuItem::action(tr("app_menu.full_screen"), ToggleFullScreen),
        ]),
        Menu::new(tr("app_menu.menu_window")).items([
            MenuItem::action(tr("app_menu.close"), CloseWindow),
            MenuItem::action(tr("app_menu.minimize"), MinimizeWindow),
            MenuItem::action(tr("app_menu.zoom"), ZoomWindow),
            MenuItem::separator(),
            MenuItem::action(tr("app_menu.bring_all_to_front"), BringAllToFront),
        ]),
        Menu::new(tr("app_menu.menu_help")).items(help),
    ]
}

#[cfg(test)]
mod tests {
    use app_base::APP_NAME;
    use gpui_kit::component::input::{Copy, Cut, Delete, Paste, Redo, SelectAll, Undo};
    use gpui_kit::{
        Action, AnyWindowHandle, App, AppContext as _, Bounds, Empty, MenuItem, TestAppContext,
        WindowBounds, WindowOptions, point, px, size,
    };

    use super::{
        AboutApp, BringAllToFront, CheckForUpdates, CloseWindow, CollectSupportFiles, HideApp,
        HideOtherApps, MinimizeWindow, OpenHelp, OpenSettings, PastePlainText, QuitApp,
        ShowAllApps, ShowMainWindow, ToggleFullScreen, ZoomIn, ZoomOut, ZoomReset, ZoomWindow,
        bind_keys, menus, register_window_actions,
    };

    fn open(cx: &mut TestAppContext, is_minimizable: bool) -> AnyWindowHandle {
        cx.update(|cx: &mut App| {
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(400.), px(300.)));
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    is_minimizable,
                    ..Default::default()
                },
                |_, cx| cx.new(|_| Empty),
            )
            .unwrap()
            .into()
        })
    }

    fn activate(cx: &mut TestAppContext, window: AnyWindowHandle) {
        window
            .update(cx, |_, window, _| window.activate_window())
            .unwrap();
    }

    #[gpui_kit::test]
    fn full_screen_reaches_the_window_it_was_chosen_in(cx: &mut TestAppContext) {
        cx.update(register_window_actions);
        let window = open(cx, true);
        activate(cx, window);
        cx.dispatch_action(window, ToggleFullScreen);
        cx.run_until_parked();
        let full = window
            .update(cx, |_, window, _| window.is_fullscreen())
            .unwrap();
        assert!(full);
    }

    #[gpui_kit::test]
    fn both_full_screen_shortcuts_of_macos_work(cx: &mut TestAppContext) {
        cx.update(|cx| {
            register_window_actions(cx);
            bind_keys(cx);
        });
        let window = open(cx, true);
        activate(cx, window);
        for (keys, expected) in [("fn-f", true), ("ctrl-cmd-f", false)] {
            cx.simulate_keystrokes(window, keys);
            let full = window
                .update(cx, |_, window, _| window.is_fullscreen())
                .unwrap();
            assert_eq!(full, expected, "{keys}");
        }
    }

    #[gpui_kit::test]
    fn bring_all_to_front_keeps_the_front_window_on_top(cx: &mut TestAppContext) {
        cx.update(register_window_actions);
        let front = open(cx, true);
        let _other = open(cx, true);
        let toast = open(cx, false);
        activate(cx, toast);
        activate(cx, front);
        cx.dispatch_action(front, BringAllToFront);
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.active_window()), Some(front));
    }

    /// One entry per item: the action name, "-" for a separator, "services" for the OS submenu.
    fn outline(items: &[MenuItem]) -> Vec<&'static str> {
        items
            .iter()
            .map(|item| match item {
                MenuItem::Separator => "-",
                MenuItem::SystemMenu(_) => "services",
                MenuItem::Action { action, .. } => action.name(),
                MenuItem::Submenu(_) => "submenu",
            })
            .collect()
    }

    #[test]
    fn menu_bar_follows_the_teams_menus() {
        let menus = menus(true);
        let titles: Vec<&str> = menus.iter().map(|menu| menu.name.as_ref()).collect();
        assert_eq!(titles, [APP_NAME, "Edit", "View", "Window", "Help"]);
        assert_eq!(
            outline(&menus[0].items),
            [
                AboutApp.name(),
                "-",
                OpenSettings.name(),
                "-",
                "services",
                "-",
                HideApp.name(),
                HideOtherApps.name(),
                ShowMainWindow.name(),
                ShowAllApps.name(),
                "-",
                QuitApp.name(),
            ]
        );
        assert_eq!(
            outline(&menus[1].items),
            [
                Undo.name(),
                Redo.name(),
                "-",
                Cut.name(),
                Copy.name(),
                Paste.name(),
                PastePlainText.name(),
                Delete.name(),
                SelectAll.name(),
            ]
        );
        assert_eq!(
            outline(&menus[2].items),
            [
                ZoomReset.name(),
                ZoomIn.name(),
                ZoomOut.name(),
                "-",
                ToggleFullScreen.name(),
            ]
        );
        assert_eq!(
            outline(&menus[3].items),
            [
                CloseWindow.name(),
                MinimizeWindow.name(),
                ZoomWindow.name(),
                "-",
                BringAllToFront.name(),
            ]
        );
        assert_eq!(
            outline(&menus[4].items),
            [
                OpenHelp.name(),
                CollectSupportFiles.name(),
                CheckForUpdates.name()
            ]
        );
    }

    #[test]
    fn update_check_is_left_out_where_settings_has_none() {
        let menus = menus(false);
        assert_eq!(
            outline(&menus[4].items),
            [OpenHelp.name(), CollectSupportFiles.name()]
        );
    }

    #[gpui_kit::test]
    fn menu_shows_command_shortcuts(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            bind_keys(cx);
            crate::views::shell::bind_keys(cx);
            let first = |action: &dyn Action| {
                cx.key_bindings()
                    .borrow()
                    .bindings_for_action(action)
                    .next()
                    .map(|binding| {
                        binding
                            .keystrokes()
                            .iter()
                            .map(|keystroke| keystroke.unparse())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
            };
            let expected: [(&dyn Action, &str); 12] = [
                (&OpenSettings, "cmd-,"),
                (&HideApp, "cmd-h"),
                (&HideOtherApps, "alt-cmd-h"),
                (&QuitApp, "cmd-q"),
                (&PastePlainText, "alt-cmd-shift-v"),
                (&ZoomReset, "cmd-0"),
                (&ZoomIn, "cmd-+"),
                (&ZoomOut, "cmd--"),
                (&ToggleFullScreen, "ctrl-cmd-f"),
                (&CloseWindow, "cmd-w"),
                (&MinimizeWindow, "cmd-m"),
                (&Undo, "cmd-z"),
            ];
            for (action, keys) in expected {
                assert_eq!(first(action).as_deref(), Some(keys), "{}", action.name());
            }
        });
    }
}
