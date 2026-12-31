//! Menu-bar / system-tray icon via `tray-icon` (Windows and macOS).

use std::cell::Cell;
#[cfg(target_os = "macos")]
use std::cell::RefCell;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Mutex, OnceLock};

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use super::tray_dot::{presence_dot, with_dot};
use super::{MeetingShortcut, TrayCommand, TrayPresence, TrayPresenceKind};
use crate::notify::tray_status;
use crate::notify::wake::Waker;

const TRAY_ICON_SIZE: u32 = 32;

const ID_OPEN: &str = "open";
#[cfg(target_os = "macos")]
const ID_ALL_EVENTS: &str = "calendar:all";
#[cfg(target_os = "macos")]
const ID_MEETING_PREFIX: &str = "meeting:";
const ID_NOTIFICATIONS: &str = "notifications";
const ID_HIDE_ICON: &str = "hide_icon";
const ID_QUIT: &str = "quit";
const ID_RESET_STATUS: &str = "status:reset";

#[cfg(target_os = "macos")]
#[derive(Default)]
struct UpcomingSection {
    header: Option<MenuItem>,
    items: Vec<MenuItem>,
    all_events: Option<MenuItem>,
    separator: Option<PredefinedMenuItem>,
    last: Vec<MeetingShortcut>,
}

pub struct Tray {
    icon: TrayIcon,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    menu: Menu,
    open: MenuItem,
    status: Submenu,
    status_items: Vec<CheckMenuItem>,
    duration_items: Vec<MenuItem>,
    duration_menu: Submenu,
    reset: MenuItem,
    notifications: MenuItem,
    hide_icon: MenuItem,
    quit: MenuItem,
    /// The app icon before the presence dot goes on.
    base: image::RgbaImage,
    presence: Cell<TrayPresenceKind>,
    /// The count beside the icon in the menu bar.
    #[cfg(target_os = "macos")]
    title: RefCell<String>,
    #[cfg(target_os = "macos")]
    upcoming: RefCell<UpcomingSection>,
}

enum TrayEvent {
    Menu(MenuEvent),
    LeftClick,
}

struct Events {
    receiver: Mutex<Receiver<TrayEvent>>,
    /// The waker of the loop that polls the channel above, set by the newest tray icon.
    /// A process has one center, so one icon at a time.
    waker: Mutex<Option<Waker>>,
}

static EVENTS: OnceLock<Events> = OnceLock::new();

/// Event handlers instead of the crates' polled channels, so a click wakes the
/// notification center's sleeping tick loop. The crates take a handler only once per
/// process, so one channel serves every tray icon created later.
fn events() -> &'static Events {
    EVENTS.get_or_init(|| {
        let (sender, receiver) = channel();
        let menu_sender = sender.clone();
        MenuEvent::set_event_handler(Some(move |event| {
            let _ = menu_sender.send(TrayEvent::Menu(event));
            wake_poller();
        }));
        TrayIconEvent::set_event_handler(Some(move |event| {
            // Hover moves arrive constantly and are not used.
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = sender.send(TrayEvent::LeftClick);
                wake_poller();
            }
        }));
        Events {
            receiver: Mutex::new(receiver),
            waker: Mutex::new(None),
        }
    })
}

fn waker_slot() -> std::sync::MutexGuard<'static, Option<Waker>> {
    events()
        .waker
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

fn wake_poller() {
    if let Some(waker) = waker_slot().as_ref() {
        waker.wake();
    }
}

fn tray_menu_label(key: &str) -> String {
    app_base::ui_locale::tr(key)
}

impl Tray {
    /// Clicks on the icon wake `waker`'s loop, which then polls them.
    pub fn new(presence: TrayPresence, icon_png: &[u8], waker: Waker) -> Option<Self> {
        let base = tray_base(icon_png)?;
        *waker_slot() = Some(waker);
        let open = MenuItem::with_id(ID_OPEN, tray_menu_label("tray.open"), true, None);
        let status_items: Vec<CheckMenuItem> = tray_status::STATUS_CHOICES
            .into_iter()
            .map(|kind| {
                CheckMenuItem::with_id(
                    tray_status::kind_id(kind),
                    tray_status::choice_label(kind),
                    true,
                    presence.forced == Some(kind),
                    None,
                )
            })
            .collect();
        let duration_enabled = tray_status::duration_target(presence.forced).is_some();
        let duration_items: Vec<MenuItem> = tray_status::STATUS_DURATIONS
            .into_iter()
            .map(|duration| {
                MenuItem::with_id(
                    tray_status::duration_id(duration),
                    duration.label(),
                    duration_enabled,
                    None,
                )
            })
            .collect();
        let duration_refs: Vec<&dyn tray_icon::menu::IsMenuItem> = duration_items
            .iter()
            .map(|item| item as &dyn tray_icon::menu::IsMenuItem)
            .collect();
        let duration_menu = Submenu::with_items(
            tray_status::duration_menu_label(),
            duration_enabled,
            &duration_refs,
        )
        .ok()?;
        let reset = MenuItem::with_id(ID_RESET_STATUS, tray_status::reset_label(), true, None);
        let mut status_entry_refs: Vec<&dyn tray_icon::menu::IsMenuItem> = status_items
            .iter()
            .map(|item| item as &dyn tray_icon::menu::IsMenuItem)
            .collect();
        let separator = PredefinedMenuItem::separator();
        status_entry_refs.push(&separator);
        status_entry_refs.push(&duration_menu);
        status_entry_refs.push(&reset);
        let status = Submenu::with_items(&presence.title, true, &status_entry_refs).ok()?;
        let notifications = MenuItem::with_id(
            ID_NOTIFICATIONS,
            tray_menu_label("tray.notifications"),
            true,
            None,
        );
        let hide_icon =
            MenuItem::with_id(ID_HIDE_ICON, tray_menu_label("tray.hide_icon"), true, None);
        let quit = MenuItem::with_id(ID_QUIT, tray_menu_label("tray.quit"), true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &open,
            &PredefinedMenuItem::separator(),
            &status,
            &notifications,
            &PredefinedMenuItem::separator(),
            &hide_icon,
            &quit,
        ])
        .ok()?;
        let icon = TrayIconBuilder::new()
            .with_icon(icon_with_presence(&base, presence.kind)?)
            .with_tooltip(app_base::app_name())
            .with_menu(Box::new(menu.clone()))
            .with_menu_on_left_click(false)
            .build()
            .ok()?;
        Some(Tray {
            icon,
            menu,
            open,
            status,
            status_items,
            duration_items,
            duration_menu,
            reset,
            notifications,
            hide_icon,
            quit,
            base,
            presence: Cell::new(presence.kind),
            #[cfg(target_os = "macos")]
            title: RefCell::default(),
            #[cfg(target_os = "macos")]
            upcoming: RefCell::new(UpcomingSection::default()),
        })
    }

    pub fn relocalize(&self) {
        #[cfg(target_os = "macos")]
        {
            let upcoming = self.upcoming.borrow();
            if let Some(header) = &upcoming.header {
                let _ = header.set_text(tray_menu_label("tray.upcoming_events"));
            }
            if let Some(all_events) = &upcoming.all_events {
                let _ = all_events.set_text(tray_menu_label("tray.all_events"));
            }
        }
        let _ = self.open.set_text(tray_menu_label("tray.open"));
        let _ = self
            .notifications
            .set_text(tray_menu_label("tray.notifications"));
        let _ = self.hide_icon.set_text(tray_menu_label("tray.hide_icon"));
        let _ = self.quit.set_text(tray_menu_label("tray.quit"));
        let _ = self.reset.set_text(tray_status::reset_label());
        let _ = self
            .duration_menu
            .set_text(tray_status::duration_menu_label());
        for (item, kind) in self
            .status_items
            .iter()
            .zip(tray_status::STATUS_CHOICES.into_iter())
        {
            let _ = item.set_text(tray_status::choice_label(kind));
        }
        for (item, duration) in self
            .duration_items
            .iter()
            .zip(tray_status::STATUS_DURATIONS.into_iter())
        {
            let _ = item.set_text(duration.label());
        }
    }

    pub fn poll(&self) -> Vec<TrayCommand> {
        let mut commands = Vec::new();
        let Ok(events) = events().receiver.lock() else {
            return commands;
        };
        for event in events.try_iter() {
            let event = match event {
                TrayEvent::Menu(event) => event,
                TrayEvent::LeftClick => {
                    commands.push(TrayCommand::Toggle);
                    continue;
                }
            };
            let id = event.id.0.as_str();
            let command = match id {
                ID_OPEN => TrayCommand::Open,
                #[cfg(target_os = "macos")]
                ID_ALL_EVENTS => TrayCommand::AllEvents,
                ID_NOTIFICATIONS => TrayCommand::Notifications,
                ID_HIDE_ICON => TrayCommand::HideIcon,
                ID_QUIT => TrayCommand::Quit,
                ID_RESET_STATUS => TrayCommand::ResetStatus,
                other => {
                    #[cfg(target_os = "macos")]
                    if let Some(key) = other
                        .strip_prefix(ID_MEETING_PREFIX)
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        commands.push(TrayCommand::Meeting(key));
                        continue;
                    }
                    if let Some(kind) = tray_status::parse_kind_id(other) {
                        TrayCommand::SetStatus(kind)
                    } else if let Some(duration) = tray_status::parse_duration_id(other) {
                        TrayCommand::SetStatusDuration(duration)
                    } else {
                        continue;
                    }
                }
            };
            commands.push(command);
        }
        commands
    }

    pub fn set_app_icon(&mut self, icon_png: &[u8]) {
        let Some(base) = tray_base(icon_png) else {
            return;
        };
        self.base = base;
        self.draw_icon();
    }

    fn draw_icon(&self) {
        if let Some(icon) = icon_with_presence(&self.base, self.presence.get()) {
            let _ = self.icon.set_icon(Some(icon));
        }
    }

    #[cfg(target_os = "macos")]
    pub fn set_unread_count(&self, count: usize) {
        // tray-icon leaves the old title intact on macOS when passed None.
        let title = match count {
            0 => String::new(),
            1..=99 => count.to_string(),
            _ => "99+".to_owned(),
        };
        // Called after every change of the chat list, mostly with the same count.
        if *self.title.borrow() != title {
            self.icon.set_title(Some(&title));
            self.title.replace(title);
        }
    }

    pub fn sync_meetings(&self, meetings: &[MeetingShortcut]) {
        #[cfg(target_os = "macos")]
        {
            let mut upcoming = self.upcoming.borrow_mut();
            if upcoming.last == meetings {
                return;
            }
            if let Some(header) = upcoming.header.take() {
                let _ = self.menu.remove(&header);
            }
            for item in upcoming.items.drain(..) {
                let _ = self.menu.remove(&item);
            }
            if let Some(all_events) = upcoming.all_events.take() {
                let _ = self.menu.remove(&all_events);
            }
            if let Some(sep) = upcoming.separator.take() {
                let _ = self.menu.remove(&sep);
            }
            upcoming.last = meetings.to_vec();
            if meetings.is_empty() {
                return;
            }
            let header = MenuItem::new(tray_menu_label("tray.upcoming_events"), false, None);
            let all_events = MenuItem::with_id(
                ID_ALL_EVENTS,
                tray_menu_label("tray.all_events"),
                true,
                None,
            );
            let sep = PredefinedMenuItem::separator();
            let mut pos = 0;
            let _ = self.menu.insert(&header, pos);
            pos += 1;
            for meeting in meetings.iter().take(3) {
                let item = MenuItem::with_id(
                    format!("{ID_MEETING_PREFIX}{}", meeting.key),
                    &meeting.label,
                    true,
                    None,
                );
                let _ = self.menu.insert(&item, pos);
                pos += 1;
                upcoming.items.push(item);
            }
            let _ = self.menu.insert(&all_events, pos);
            pos += 1;
            let _ = self.menu.insert(&sep, pos);
            upcoming.header = Some(header);
            upcoming.all_events = Some(all_events);
            upcoming.separator = Some(sep);
        }
        #[cfg(not(target_os = "macos"))]
        let _ = meetings;
    }

    pub fn sync(&self, presence: TrayPresence) {
        self.relocalize();
        let _ = self.status.set_text(&presence.title);
        for (item, kind) in self
            .status_items
            .iter()
            .zip(tray_status::STATUS_CHOICES.into_iter())
        {
            item.set_checked(presence.forced == Some(kind));
        }
        let duration_enabled = tray_status::duration_target(presence.forced).is_some();
        let _ = self.duration_menu.set_enabled(duration_enabled);
        for item in &self.duration_items {
            let _ = item.set_enabled(duration_enabled);
        }
        if self.presence.replace(presence.kind) != presence.kind {
            self.draw_icon();
        }
    }
}

fn tray_base(icon_png: &[u8]) -> Option<image::RgbaImage> {
    let decoded = image::load_from_memory(icon_png).ok()?;
    let filter = image::imageops::FilterType::Lanczos3;
    Some(
        decoded
            .resize_exact(TRAY_ICON_SIZE, TRAY_ICON_SIZE, filter)
            .to_rgba8(),
    )
}

fn icon_with_presence(base: &image::RgbaImage, presence: TrayPresenceKind) -> Option<Icon> {
    let icon = match presence_dot(presence) {
        Some(color) => with_dot(base, color),
        None => base.clone(),
    };
    Icon::from_rgba(icon.into_raw(), TRAY_ICON_SIZE, TRAY_ICON_SIZE).ok()
}
