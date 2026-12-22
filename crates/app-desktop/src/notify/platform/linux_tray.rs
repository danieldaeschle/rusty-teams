//! Tray icon on Linux through the StatusNotifierItem D-Bus protocol (KDE Plasma
//! natively; GNOME with the AppIndicator extension; other hosts such as Quickshell bars).

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::{fs, io};

use chatsvc::ForcedKind;
use ksni::blocking::{Handle, TrayMethods as _};
use ksni::menu::{CheckmarkItem, StandardItem, SubMenu};
use ksni::{Category, Icon, MenuItem, ToolTip};

use super::{TrayCommand, TrayPresence, TrayPresenceKind};
use crate::notify::tray_status;
use crate::notify::wake::Waker;
use app_base::linux_desktop::{
    DESKTOP_ID, Layout, STALE_TRAY_GLYPH_NAMES, TRAY_GLYPH_NAME, refresh_desktop_caches,
};

const TRAY_ICON_SIZES: [u32; 3] = [22, 32, 64];
/// The presence colours of `status_glyph` in `crates/app-widgets/src/views/avatar.rs`, which decides what
/// each one means, in the dark scheme's values. `theme` would answer from the tray's thread, but
/// it answers for the app's window: the panel the icon is drawn into has a shade of its own, and
/// nothing re-renders the icon when the app's changes. Dark, because that is the panel most
/// desktops have.
const AVAILABLE_DOT: [u8; 4] = [0x22, 0xc5, 0x5e, 0xff];
const BUSY_DOT: [u8; 4] = [0xef, 0x44, 0x44, 0xff];
const AWAY_DOT: [u8; 4] = [0xfb, 0xbf, 0x24, 0xff];
const OUT_OF_OFFICE_DOT: [u8; 4] = [0xc2, 0x39, 0xb3, 0xff];
const OFFLINE_DOT: [u8; 4] = [0xa1, 0xa1, 0xa6, 0xff];
/// A one-colour glyph the tray host paints in the panel's text colour: Plasma through the
/// `ColorScheme-Text` class, GTK hosts through the `-symbolic` name. An icon theme without
/// `FollowsColorScheme` shows the colour in the file, which is light for the dark panel most
/// desktops have. It carries no presence, so it only serves a presence nobody knows yet.
const SYMBOLIC_GLYPH: &str = include_str!("tray-symbolic.svg");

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
        let tr = app_base::ui_locale::tr;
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
    presence: TrayPresenceKind,
    /// The app icon at every tray size, before the presence dot goes on.
    base: Vec<image::RgbaImage>,
    /// The host may get the name of the symbolic glyph. False when the glyph could not be
    /// written or the user chose another app icon: the host then shows the coloured pixmap.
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
        app_base::app_name().into_owned()
    }

    fn category(&self) -> Category {
        Category::Communications
    }

    /// Empty for a presence the host must see in colour, and for an icon with no glyph at all.
    /// Either way the host falls back to the pixmap.
    fn icon_name(&self) -> String {
        if !self.symbolic || presence_dot(self.presence).is_some() {
            return String::new();
        }
        TRAY_GLYPH_NAME.to_owned()
    }

    /// The icon itself, and what a host shows when it cannot load the named glyph.
    fn icon_pixmap(&self) -> Vec<Icon> {
        tray_icons(&self.base, presence_dot(self.presence))
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: app_base::app_name().into_owned(),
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
        let base = tray_bases(icon_png)?;
        let (sender, receiver) = channel();
        let item = Item {
            commands: sender,
            waker,
            labels: Labels::current(),
            title: presence.title,
            forced: presence.forced,
            presence: presence.kind,
            base,
            symbolic: install_symbolic_icons(icon_png),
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

    pub fn set_app_icon(&mut self, icon_png: &[u8], _mention: bool) {
        let Some(base) = tray_bases(icon_png) else {
            return;
        };
        let symbolic = install_symbolic_icons(icon_png);
        self.handle.update(move |item| {
            item.base = base;
            item.symbolic = symbolic;
        });
    }

    pub fn sync(&self, presence: TrayPresence) {
        let labels = Labels::current();
        self.handle.update(move |item| {
            item.labels = labels;
            item.title = presence.title;
            item.forced = presence.forced;
            item.presence = presence.kind;
        });
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        let _ = self.handle.shutdown();
    }
}

fn is_default_icon(icon_png: &[u8]) -> bool {
    icon_png == app_base::app_icon::AppIcon::default().png()
}

fn in_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some()
}

/// True when the host can be given the glyph's name. The glyphs of earlier versions go either
/// way, so a name the app no longer serves does not stay in the user's theme.
fn install_symbolic_icons(icon_png: &[u8]) -> bool {
    // The tray host cannot read the sandbox's data folder: it would get a name it cannot load.
    if in_flatpak() {
        return false;
    }
    let Some(layout) = Layout::current() else {
        return false;
    };
    let removed = remove_stale_glyphs(&layout);
    // The app icon chosen in Settings shows as it is; only the default one has a glyph.
    let written = is_default_icon(icon_png).then(|| write_symbolic_icon(&layout));
    // A GTK host trusts the theme's cache file and would miss a name that came or went.
    if removed || matches!(written, Some(Ok(true))) {
        refresh_desktop_caches(&layout);
    }
    match written {
        Some(Err(error)) => {
            log::warn!("tray icon stays coloured: {error}");
            false
        }
        Some(Ok(_)) => true,
        None => false,
    }
}

/// True when one was there to delete.
fn remove_stale_glyphs(layout: &Layout) -> bool {
    STALE_TRAY_GLYPH_NAMES
        .into_iter()
        .filter(|name| fs::remove_file(layout.tray_glyph_file(name)).is_ok())
        .count()
        > 0
}

/// True when the glyph was new or changed.
fn write_symbolic_icon(layout: &Layout) -> io::Result<bool> {
    let file = layout.tray_glyph_file(TRAY_GLYPH_NAME);
    if fs::read(&file).is_ok_and(|current| current == SYMBOLIC_GLYPH.as_bytes()) {
        return Ok(false);
    }
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    // The host may read the file at any moment, and a second account writes the same one.
    let partial = file.with_extension(format!("svg.partial-{}", std::process::id()));
    fs::write(&partial, SYMBOLIC_GLYPH)?;
    fs::rename(partial, file)?;
    Ok(true)
}

/// The colour the presence puts in the corner of the tray icon. `None` leaves it plain.
fn presence_dot(presence: TrayPresenceKind) -> Option<[u8; 4]> {
    Some(match presence {
        TrayPresenceKind::Available => AVAILABLE_DOT,
        TrayPresenceKind::Busy | TrayPresenceKind::DoNotDisturb => BUSY_DOT,
        TrayPresenceKind::Away => AWAY_DOT,
        TrayPresenceKind::OutOfOffice => OUT_OF_OFFICE_DOT,
        TrayPresenceKind::Offline => OFFLINE_DOT,
        TrayPresenceKind::Unknown => return None,
    })
}

/// The app icon in every tray size, which the presence dot then goes on.
fn tray_bases(icon_png: &[u8]) -> Option<Vec<image::RgbaImage>> {
    let decoded = image::load_from_memory(icon_png).ok()?;
    let bases = TRAY_ICON_SIZES
        .into_iter()
        .map(|size| {
            decoded
                .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
                .to_rgba8()
        })
        .collect();
    Some(bases)
}

/// Every tray size with the presence dot in the corner, as ARGB32 big endian.
fn tray_icons(bases: &[image::RgbaImage], dot: Option<[u8; 4]>) -> Vec<Icon> {
    let mut icons = Vec::with_capacity(bases.len());
    for base in bases {
        let size = base.width();
        let Some(color) = dot else {
            icons.push(argb_icon(size, base.as_raw()));
            continue;
        };
        let mut with_dot = base.clone();
        let radius = size as f32 * 0.22;
        let center = size as f32 - radius - 0.5;
        for (column, row, pixel) in with_dot.enumerate_pixels_mut() {
            let distance = ((column as f32 + 0.5 - center).powi(2)
                + (row as f32 + 0.5 - center).powi(2))
            .sqrt();
            // A hard cutoff steps visibly at 22 px, where the radius is under 5 px.
            let coverage = (radius - distance + 0.5).clamp(0.0, 1.0);
            if coverage > 0.0 {
                *pixel = blend_dot(color, *pixel, coverage);
            }
        }
        icons.push(argb_icon(size, with_dot.as_raw()));
    }
    icons
}

/// `coverage` of `dot` over `pixel`, source-over on straight alpha. The dot sits where the
/// icon is transparent, and a per-channel lerp there pulls the edge towards the empty pixel's
/// black, which the panel then composites as a dark fringe. `coverage` is above zero, so the
/// result's alpha is too.
fn blend_dot(dot: [u8; 4], pixel: image::Rgba<u8>, coverage: f32) -> image::Rgba<u8> {
    let under = pixel.0[3] as f32 / 255.0 * (1.0 - coverage);
    let alpha = coverage + under;
    let mix = |channel: usize| {
        let weighted = dot[channel] as f32 * coverage + pixel.0[channel] as f32 * under;
        (weighted / alpha).round() as u8
    };
    image::Rgba([mix(0), mix(1), mix(2), (alpha * 255.0).round() as u8])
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
        assert!(write_symbolic_icon(&layout).unwrap());
        // An unchanged file is left alone, so the host's icon cache stays valid.
        assert!(!write_symbolic_icon(&layout).unwrap());
        // Both kinds of host must be able to recolour the glyph.
        assert!(TRAY_GLYPH_NAME.ends_with("-symbolic"));
        assert!(
            SYMBOLIC_GLYPH.contains("current-color-scheme")
                && SYMBOLIC_GLYPH.contains("ColorScheme-Text")
        );
        let file = layout.tray_glyph_file(TRAY_GLYPH_NAME);
        assert!(file.ends_with(format!("icons/hicolor/symbolic/apps/{TRAY_GLYPH_NAME}.svg")));
        assert_eq!(fs::read_to_string(file).unwrap(), SYMBOLIC_GLYPH);
        fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn the_glyph_of_an_earlier_version_is_taken_out_of_the_icon_theme() {
        let data = std::env::temp_dir().join(format!("tray-stale-test-{}", std::process::id()));
        let layout = Layout::new(&data);
        write_symbolic_icon(&layout).unwrap();
        let stale = layout.tray_glyph_file(STALE_TRAY_GLYPH_NAMES[0]);
        fs::write(&stale, "left over").unwrap();
        assert!(remove_stale_glyphs(&layout));
        assert!(!stale.exists());
        // Nothing left to delete, so the host's icon cache is not refreshed again.
        assert!(!remove_stale_glyphs(&layout));
        fs::remove_dir_all(data).unwrap();
    }

    fn item(symbolic: bool, presence: TrayPresenceKind) -> Item {
        Item {
            commands: channel().0,
            waker: crate::notify::wake::channel().0,
            labels: Labels::current(),
            title: String::new(),
            forced: None,
            presence,
            base: Vec::new(),
            symbolic,
        }
    }

    #[test]
    fn the_host_gets_the_glyph_name_only_where_no_presence_has_to_show() {
        use ksni::Tray as _;

        let unknown = item(true, TrayPresenceKind::Unknown);
        assert_eq!(unknown.icon_name(), "rusty-teams-tray-symbolic");
        // A one-colour glyph takes the panel's colour, so a known presence needs the pixmap.
        let available = item(true, TrayPresenceKind::Available);
        assert!(available.icon_name().is_empty());
        let chosen_icon = item(false, TrayPresenceKind::Unknown);
        assert!(chosen_icon.icon_name().is_empty());
        assert!(is_default_icon(
            app_base::app_icon::AppIcon::RustyTeams.png()
        ));
        assert!(!is_default_icon(b"another icon"));
    }

    #[test]
    fn icons_come_in_every_size_as_argb() {
        let png = app_base::app_icon::AppIcon::RustyTeams.png();
        let bases = tray_bases(png).unwrap();
        let plain = tray_icons(&bases, None);
        assert_eq!(plain.len(), TRAY_ICON_SIZES.len());
        for (icon, size) in plain.iter().zip(TRAY_ICON_SIZES) {
            assert_eq!((icon.width, icon.height), (size as i32, size as i32));
            assert_eq!(icon.data.len(), (size * size * 4) as usize);
        }
        assert!(tray_bases(b"not a png").is_none());
    }

    /// The middle of the dot, which sits a fifth of the icon in from the bottom right corner.
    fn dot_pixel(icon: &Icon) -> &[u8] {
        let inset = (icon.width as f32 * 0.22).round() as usize;
        let offset = icon.data.len() - 4 * (icon.width as usize * inset + inset);
        &icon.data[offset..offset + 4]
    }

    #[test]
    fn the_dot_takes_the_colour_of_the_presence_in_every_size() {
        let bases = tray_bases(app_base::app_icon::AppIcon::RustyTeams.png()).unwrap();
        let colours = [
            (TrayPresenceKind::Available, [0xff, 0x22, 0xc5, 0x5e]),
            (TrayPresenceKind::Busy, [0xff, 0xef, 0x44, 0x44]),
            (TrayPresenceKind::DoNotDisturb, [0xff, 0xef, 0x44, 0x44]),
            (TrayPresenceKind::Away, [0xff, 0xfb, 0xbf, 0x24]),
            (TrayPresenceKind::OutOfOffice, [0xff, 0xc2, 0x39, 0xb3]),
            (TrayPresenceKind::Offline, [0xff, 0xa1, 0xa1, 0xa6]),
        ];
        for (presence, argb) in colours {
            // The panel almost always draws the smallest one, so every size has to carry the dot.
            for icon in tray_icons(&bases, presence_dot(presence)) {
                assert_eq!(dot_pixel(&icon), &argb, "{presence:?} at {}", icon.width);
            }
        }
    }

    #[test]
    fn a_presence_nobody_knows_yet_composites_no_dot() {
        assert!(presence_dot(TrayPresenceKind::Unknown).is_none());
        let bases = tray_bases(app_base::app_icon::AppIcon::RustyTeams.png()).unwrap();
        let unknown = tray_icons(&bases, presence_dot(TrayPresenceKind::Unknown));
        for (icon, base) in unknown.iter().zip(&bases) {
            assert_eq!(icon.data, argb_icon(base.width(), base.as_raw()).data);
        }
    }

    #[test]
    fn the_dot_leaves_the_rest_of_the_icon_alone() {
        let bases = tray_bases(app_base::app_icon::AppIcon::RustyTeams.png()).unwrap();
        let plain = tray_icons(&bases, None);
        let busy = tray_icons(&bases, presence_dot(TrayPresenceKind::Busy));
        for (busy, plain) in busy.iter().zip(&plain) {
            // The dot reaches a little under half the height, so the top half is the glyph alone.
            let top_half = busy.data.len() / 2;
            assert_eq!(busy.data[..top_half], plain.data[..top_half]);
            assert_ne!(dot_pixel(busy), dot_pixel(plain));
        }
    }

    #[test]
    fn the_edge_of_the_dot_blends_into_the_icon() {
        let bases = tray_bases(app_base::app_icon::AppIcon::RustyTeams.png()).unwrap();
        let plain = tray_icons(&bases, None);
        let colour = presence_dot(TrayPresenceKind::Available).unwrap();
        let flat = [colour[3], colour[0], colour[1], colour[2]];
        let available = tray_icons(&bases, Some(colour));
        for (icon, plain) in available.iter().zip(&plain) {
            let mut edges = 0;
            for (pixel, under) in icon.data.chunks_exact(4).zip(plain.data.chunks_exact(4)) {
                // A hard cutoff leaves every pixel either untouched or exactly the dot colour.
                if pixel == under || pixel == flat.as_slice() {
                    continue;
                }
                for channel in 0..4 {
                    let low = under[channel].min(flat[channel]);
                    let high = under[channel].max(flat[channel]);
                    assert!(
                        (low..=high).contains(&pixel[channel]),
                        "{} is outside {low}..={high} at {}",
                        pixel[channel],
                        icon.width
                    );
                }
                edges += 1;
            }
            assert!(edges > 0, "nothing blended at {}", icon.width);
        }
    }

    #[test]
    fn the_dot_keeps_its_colour_where_the_icon_is_empty() {
        // The corner is transparent, where a per-channel lerp would pull the edge towards the
        // empty pixel's black and hand the panel a dark fringe to composite.
        let empty = vec![image::RgbaImage::new(22, 22)];
        let colour = presence_dot(TrayPresenceKind::Available).unwrap();
        let icon = tray_icons(&empty, Some(colour)).remove(0);
        let mut ramp = 0;
        for pixel in icon.data.chunks_exact(4) {
            if pixel[0] == 0 {
                continue;
            }
            assert_eq!(&pixel[1..], &colour[..3], "at alpha {}", pixel[0]);
            ramp += usize::from(pixel[0] < 0xff);
        }
        assert!(ramp > 0, "the edge is not ramped");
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
            presence: TrayPresenceKind::Busy,
            base: Vec::new(),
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
