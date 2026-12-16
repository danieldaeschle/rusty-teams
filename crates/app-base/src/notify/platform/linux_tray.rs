//! Tray icon on Linux through the StatusNotifierItem D-Bus protocol (KDE Plasma
//! natively; GNOME with the AppIndicator extension; other hosts such as Quickshell bars).

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::{fs, io};

use chatsvc::ForcedKind;
use ksni::blocking::{Handle, TrayMethods as _};
use ksni::menu::{CheckmarkItem, StandardItem, SubMenu};
use ksni::{Category, Icon, MenuItem, ToolTip};

use super::{TrayCommand, TrayDot, TrayPresence};
use crate::linux_desktop::{DESKTOP_ID, Layout, TRAY_GLYPH_NAMES, refresh_desktop_caches};
use crate::notify::tray_status;
use crate::notify::wake::Waker;

const TRAY_ICON_SIZES: [u32; 3] = [22, 32, 64];
/// One-colour glyphs the tray host paints in the panel's text colour: Plasma through the
/// `ColorScheme-Text` class, GTK hosts through the `-symbolic` name (the dot keeps its colour
/// through the `warning` and `error` classes). An icon theme without `FollowsColorScheme` shows the colour in
/// the file, which is light for the dark panel most desktops have.
const SYMBOLIC_GLYPHS: [&str; 3] = [
    include_str!("tray-symbolic.svg"),
    include_str!("tray-activity-symbolic.svg"),
    include_str!("tray-unread-symbolic.svg"),
];

#[derive(Clone)]
struct Labels {
    open: String,
    notifications: String,
    quit: String,
    duration: String,
    reset: String,
}

impl Labels {
    fn current() -> Labels {
        let tr = crate::ui_locale::tr;
        Labels {
            open: tr("tray.open"),
            notifications: tr("tray.notifications"),
            quit: tr("tray.quit"),
            duration: tray_status::duration_menu_label(),
            reset: tray_status::reset_label(),
        }
    }
}

struct Item {
    commands: Sender<TrayCommand>,
    /// Wakes the loop that polls `commands`.
    waker: Waker,
    labels: Labels,
    title: String,
    forced: Option<ForcedKind>,
    dot: TrayDot,
    /// Per `TrayDot`, the icon in every tray size.
    icons: [Vec<Icon>; 3],
    /// The host gets the name of a symbolic glyph. False when the glyphs could not be written
    /// or the user chose another app icon: the host then shows the coloured pixmap.
    symbolic: bool,
}

impl Item {
    fn send(&self, command: TrayCommand) {
        let _ = self.commands.send(command);
        self.waker.wake();
    }
}

/// Escapes the mnemonic underscores of a menu label.
fn menu_label(text: &str) -> String {
    text.replace('_', "__")
}

fn status_submenu(item: &Item) -> MenuItem<Item> {
    let mut entries = Vec::new();
    for kind in tray_status::STATUS_CHOICES {
        let label = tray_status::choice_label(kind);
        entries.push(
            CheckmarkItem {
                label: menu_label(&label),
                checked: item.forced == Some(kind),
                activate: Box::new(move |item: &mut Item| item.send(TrayCommand::SetStatus(kind))),
                ..Default::default()
            }
            .into(),
        );
    }
    entries.push(MenuItem::Separator);
    let duration_enabled = tray_status::duration_target(item.forced).is_some();
    let mut duration_items = Vec::new();
    for duration in tray_status::STATUS_DURATIONS {
        duration_items.push(
            StandardItem {
                label: menu_label(&duration.label()),
                enabled: duration_enabled,
                activate: Box::new(move |item: &mut Item| {
                    item.send(TrayCommand::SetStatusDuration(duration))
                }),
                ..Default::default()
            }
            .into(),
        );
    }
    entries.push(
        SubMenu {
            label: menu_label(&item.labels.duration),
            enabled: duration_enabled,
            submenu: duration_items,
            ..Default::default()
        }
        .into(),
    );
    entries.push(
        StandardItem {
            label: menu_label(&item.labels.reset),
            activate: Box::new(|item: &mut Item| item.send(TrayCommand::ResetStatus)),
            ..Default::default()
        }
        .into(),
    );
    SubMenu {
        label: menu_label(&item.title),
        submenu: entries,
        ..Default::default()
    }
    .into()
}

impl ksni::Tray for Item {
    fn id(&self) -> String {
        store::account::process().scoped(DESKTOP_ID).into_owned()
    }

    fn title(&self) -> String {
        crate::app_name().into_owned()
    }

    fn category(&self) -> Category {
        Category::Communications
    }

    fn icon_name(&self) -> String {
        if !self.symbolic {
            return String::new();
        }
        TRAY_GLYPH_NAMES[self.dot as usize].to_owned()
    }

    /// What a host shows when it cannot load the named glyph.
    fn icon_pixmap(&self) -> Vec<Icon> {
        self.icons[self.dot as usize].clone()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: crate::app_name().into_owned(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(TrayCommand::Toggle);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: menu_label(&self.labels.open),
                activate: Box::new(|item: &mut Self| item.send(TrayCommand::Open)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            status_submenu(self),
            StandardItem {
                label: menu_label(&self.labels.notifications),
                activate: Box::new(|item: &mut Self| item.send(TrayCommand::Notifications)),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: menu_label(&self.labels.quit),
                icon_name: "application-exit".into(),
                activate: Box::new(|item: &mut Self| item.send(TrayCommand::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

pub struct Tray {
    handle: Handle<Item>,
    commands: Mutex<Receiver<TrayCommand>>,
}

impl Tray {
    /// `None` when there is no session bus or no tray host (no StatusNotifierWatcher).
    /// Menu clicks wake `waker`'s loop, which then polls them.
    pub fn new(presence: TrayPresence, icon_png: &[u8], waker: Waker) -> Option<Self> {
        let icons = tray_icons(icon_png)?;
        let (sender, receiver) = channel();
        let item = Item {
            commands: sender,
            waker,
            labels: Labels::current(),
            title: presence.title,
            forced: presence.forced,
            dot: presence.dot,
            icons,
            symbolic: is_default_icon(icon_png) && install_symbolic_icons(),
        };
        // Flatpak's bus proxy does not let the app own `org.kde.StatusNotifierItem-*`, so there the
        // item registers with the host by its unique bus name instead.
        let handle = match item.disable_dbus_name(in_flatpak()).spawn() {
            Ok(handle) => handle,
            Err(error) => {
                log::warn!("no tray icon: {error}");
                return None;
            }
        };
        Some(Tray {
            handle,
            commands: Mutex::new(receiver),
        })
    }

    pub fn relocalize(&self) {
        let labels = Labels::current();
        self.handle.update(move |item| item.labels = labels);
    }

    pub fn poll(&self) -> Vec<TrayCommand> {
        let Ok(receiver) = self.commands.lock() else {
            return Vec::new();
        };
        receiver.try_iter().collect()
    }

    pub fn set_app_icon(&mut self, icon_png: &[u8], dot: TrayDot) {
        let Some(icons) = tray_icons(icon_png) else {
            return;
        };
        // The app icon chosen in Settings shows as it is; only the default one has a glyph.
        let symbolic = is_default_icon(icon_png) && install_symbolic_icons();
        self.handle.update(move |item| {
            item.icons = icons;
            item.dot = dot;
            item.symbolic = symbolic;
        });
    }

    pub fn sync(&self, presence: TrayPresence) {
        let labels = Labels::current();
        self.handle.update(move |item| {
            item.labels = labels;
            item.title = presence.title;
            item.forced = presence.forced;
            item.dot = presence.dot;
        });
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.handle.shutdown();
    }
}

fn is_default_icon(icon_png: &[u8]) -> bool {
    icon_png == crate::appearance::AppIcon::default().png()
}

fn in_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some()
}

fn install_symbolic_icons() -> bool {
    // The tray host cannot read the sandbox's data folder: it would get a name it cannot load.
    if in_flatpak() {
        return false;
    }
    let Some(layout) = Layout::current() else {
        return false;
    };
    match write_symbolic_icons(&layout) {
        Ok(written) => {
            // A GTK host trusts the theme's cache file and would miss a new name.
            if written {
                refresh_desktop_caches(&layout);
            }
            true
        }
        Err(error) => {
            log::warn!("tray icon stays coloured: {error}");
            false
        }
    }
}

/// True when a file was new or changed.
fn write_symbolic_icons(layout: &Layout) -> io::Result<bool> {
    let mut written = false;
    for (name, svg) in TRAY_GLYPH_NAMES.into_iter().zip(SYMBOLIC_GLYPHS) {
        let file = layout.tray_glyph_file(name);
        if fs::read(&file).is_ok_and(|current| current == svg.as_bytes()) {
            continue;
        }
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        // The host may read the file at any moment, and a second account writes the same one.
        let partial = file.with_extension(format!("svg.partial-{}", std::process::id()));
        fs::write(&partial, svg)?;
        fs::rename(partial, file)?;
        written = true;
    }
    Ok(written)
}

/// Per `TrayDot`, the icon in every tray size as ARGB32 big endian.
fn tray_icons(icon_png: &[u8]) -> Option<[Vec<Icon>; 3]> {
    let decoded = image::load_from_memory(icon_png).ok()?;
    let resized: Vec<_> = TRAY_ICON_SIZES
        .into_iter()
        .map(|size| {
            decoded
                .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
                .to_rgba8()
        })
        .collect();
    Some(TrayDot::ALL.map(|dot| {
        resized
            .iter()
            .map(|image| {
                let mut image = image.clone();
                dot.paint(&mut image);
                argb_icon(image.width(), image.as_raw())
            })
            .collect()
    }))
}

fn argb_icon(size: u32, rgba: &[u8]) -> Icon {
    let data = rgba
        .chunks_exact(4)
        .flat_map(|pixel| [pixel[3], pixel[0], pixel[1], pixel[2]])
        .collect();
    Icon {
        width: size as i32,
        height: size as i32,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbolic_icons_are_written_once_and_can_be_recoloured() {
        let data = std::env::temp_dir().join(format!("tray-glyph-test-{}", std::process::id()));
        let layout = Layout::new(&data);
        assert!(write_symbolic_icons(&layout).unwrap());
        // Unchanged files are left alone, so the host's icon cache stays valid.
        assert!(!write_symbolic_icons(&layout).unwrap());
        for (name, svg) in TRAY_GLYPH_NAMES.into_iter().zip(SYMBOLIC_GLYPHS) {
            // Both kinds of host must be able to recolour the glyph.
            assert!(name.ends_with("-symbolic"));
            assert!(svg.contains("current-color-scheme") && svg.contains("ColorScheme-Text"));
            let file = layout.tray_glyph_file(name);
            assert!(file.ends_with(format!("icons/hicolor/symbolic/apps/{name}.svg")));
            assert_eq!(fs::read_to_string(file).unwrap(), svg);
        }
        fs::remove_dir_all(data).unwrap();
    }

    fn item(symbolic: bool, dot: TrayDot) -> Item {
        Item {
            commands: channel().0,
            waker: crate::notify::wake::channel().0,
            labels: Labels::current(),
            title: String::new(),
            forced: None,
            dot,
            icons: Default::default(),
            symbolic,
        }
    }

    #[test]
    fn the_host_gets_the_glyph_name_or_none_for_the_pixmap() {
        use ksni::Tray as _;

        assert_eq!(
            item(true, TrayDot::None).icon_name(),
            "rusty-teams-tray-symbolic"
        );
        assert_eq!(
            item(true, TrayDot::Activity).icon_name(),
            "rusty-teams-tray-activity-symbolic"
        );
        assert_eq!(
            item(true, TrayDot::Alert).icon_name(),
            "rusty-teams-tray-unread-symbolic"
        );
        assert!(item(false, TrayDot::Alert).icon_name().is_empty());
        assert!(is_default_icon(
            crate::appearance::AppIcon::RustyTeams.png()
        ));
        assert!(!is_default_icon(b"another icon"));
    }

    #[test]
    fn icons_come_in_every_size_as_argb() {
        let png = crate::appearance::AppIcon::RustyTeams.png();
        let [plain, amber, red] = tray_icons(png).unwrap();
        assert_eq!(plain.len(), TRAY_ICON_SIZES.len());
        for (icon, size) in plain.iter().zip(TRAY_ICON_SIZES) {
            assert_eq!((icon.width, icon.height), (size as i32, size as i32));
            assert_eq!(icon.data.len(), (size * size * 4) as usize);
        }
        let dot_pixel = |icons: &[Icon]| {
            let last = icons.last().unwrap();
            let bottom_right = last.data.len() - 4 * (last.width as usize * 12 + 12);
            last.data[bottom_right..bottom_right + 4].to_vec()
        };
        assert_eq!(dot_pixel(&amber), [0xff, 0xf5, 0x9e, 0x0b]);
        assert_eq!(dot_pixel(&red), [0xff, 0xef, 0x44, 0x44]);
        assert!(
            ![[0xff, 0xf5, 0x9e, 0x0b], [0xff, 0xef, 0x44, 0x44]]
                .contains(&dot_pixel(&plain).try_into().unwrap())
        );
        assert!(tray_icons(b"not a png").is_none());
    }

    #[test]
    fn argb_moves_alpha_first() {
        let icon = argb_icon(1, &[1, 2, 3, 4]);
        assert_eq!(icon.data, vec![4, 1, 2, 3]);
    }

    #[test]
    fn underscores_stay_visible_in_menu_labels() {
        assert_eq!(menu_label("Do_not_disturb"), "Do__not__disturb");
    }

    #[test]
    fn status_submenu_lists_every_choice_and_reset() {
        let (sender, _receiver) = channel();
        let item = Item {
            commands: sender,
            waker: crate::notify::wake::channel().0,
            labels: Labels::current(),
            title: "Available".into(),
            forced: Some(ForcedKind::Busy),
            dot: TrayDot::None,
            icons: Default::default(),
            symbolic: false,
        };
        let MenuItem::SubMenu(menu) = status_submenu(&item) else {
            panic!("expected status submenu");
        };
        assert_eq!(menu.label, "Available");
        let labels: Vec<_> = menu
            .submenu
            .iter()
            .filter_map(|entry| match entry {
                MenuItem::Checkmark(item) => Some(item.label.as_str()),
                MenuItem::Standard(item) => Some(item.label.as_str()),
                MenuItem::SubMenu(item) => Some(item.label.as_str()),
                _ => None,
            })
            .collect();
        for kind in tray_status::STATUS_CHOICES {
            assert!(labels.contains(&tray_status::choice_label(kind).as_str()));
        }
        assert!(labels.contains(&tray_status::reset_label().as_str()));
        assert!(labels.contains(&tray_status::duration_menu_label().as_str()));
    }
}
