//! The background picker and the demo devices, shown in calls and in the settings.

use app_ui_kit::spoken::SpokenControl as _;
use std::path::PathBuf;

use calling::{AudioDevice, DeviceLists};
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::*;

use super::image_memory::bounded;
use crate::app_state::AppState;
use crate::call::BackgroundPick;
use crate::i18n::tr;
use crate::main_window;
use crate::settings_section::SettingsSection;
use crate::theme;

pub const MENU_WIDTH: f32 = 280.;

/// Four in a row.
const THUMBNAIL_WIDTH: f32 = 59.;

const THUMBNAIL_HEIGHT: f32 = 33.;

const THUMBNAIL_GAP: f32 = 6.;

const MENU_PADDING: f32 = 24.;

#[derive(Clone)]
pub struct CameraMenu {
    pub preview_id: Option<u64>,
    pub pick: BackgroundPick,
    pub images: Vec<(String, String, Option<PathBuf>)>,
    pub customs: Vec<PathBuf>,
    pub quality: calling::VideoQuality,
    /// The way to the settings of the green screen. In a call its colour cannot be picked: the
    /// call has the camera.
    pub links_green_screen: bool,
}

impl CameraMenu {
    /// The chosen background's name, in the words the menu uses.
    pub fn label(&self) -> String {
        match &self.pick {
            BackgroundPick::None => tr("calls.chrome.background_none"),
            BackgroundPick::Blur => tr("calls.chrome.background_standard_blur"),
            BackgroundPick::PortraitBlur => tr("calls.chrome.background_portrait_blur"),
            BackgroundPick::Default(id) => self
                .images
                .iter()
                .find(|(known, _, _)| known == id)
                .map_or_else(
                    || tr("calls.chrome.background"),
                    |(_, name, _)| name.clone(),
                ),
            BackgroundPick::Custom(path) => path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
        }
    }

    pub fn of(state: &AppState) -> Self {
        let library = &state.call_backgrounds;
        CameraMenu {
            preview_id: None,
            pick: state.call_background.clone(),
            images: library
                .shown()
                .iter()
                .map(|image| {
                    (
                        image.id.clone(),
                        image.name.clone(),
                        library.thumbnail(image),
                    )
                })
                .collect(),
            // A picture deleted since it was added would be an empty tile.
            customs: library
                .customs
                .iter()
                .filter(|path| path.exists())
                .cloned()
                .collect(),
            quality: state.call_video_quality,
            links_green_screen: state.call.is_none() || state.call_effects.screen_color.is_some(),
        }
    }
}

fn thumbnail(
    app: &Entity<AppState>,
    preview_id: Option<u64>,
    index: usize,
    label: String,
    path: Option<PathBuf>,
    selected: bool,
    pick: BackgroundPick,
) -> AnyElement {
    let app = app.clone();
    let tooltip = label.clone();
    div()
        .id(("call-background", index))
        .w(px(THUMBNAIL_WIDTH))
        .h(px(THUMBNAIL_HEIGHT))
        .flex_none()
        .overflow_hidden()
        .rounded(px(6.))
        .border_2()
        .border_color(if selected {
            theme::accent()
        } else {
            transparent_black()
        })
        .bg(theme::surface())
        .cursor_pointer()
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(match path {
            Some(path) => img(bounded(path))
                .size_full()
                .object_fit(ObjectFit::Cover)
                .into_any_element(),
            None => div().size_full().into_any_element(),
        })
        .button_named(label)
        .aria_toggled(selected.into())
        .on_press_in_menu(move |_, cx| {
            app.update(cx, |state, cx| {
                state.pick_camera_background(preview_id, pick.clone(), cx)
            })
        })
        .into_any_element()
}

pub fn background_items(popup: PopupMenu, app: &Entity<AppState>, menu: &CameraMenu) -> PopupMenu {
    let preview_id = menu.preview_id;
    let (none_app, blur_app, portrait_app) = (app.clone(), app.clone(), app.clone());
    let (add_app, grid_app) = (app.clone(), app.clone());
    let grid_menu = menu.clone();
    let mut popup = popup
        .separator()
        .item(PopupMenuItem::label(tr("calls.chrome.background")))
        .item(
            PopupMenuItem::new(tr("calls.chrome.background_none"))
                .checked(menu.pick == BackgroundPick::None)
                .on_click(move |_, _, cx| {
                    none_app.update(cx, |state, cx| {
                        state.pick_camera_background(preview_id, BackgroundPick::None, cx)
                    })
                }),
        )
        .item(
            PopupMenuItem::new(tr("calls.chrome.background_standard_blur"))
                .checked(menu.pick == BackgroundPick::Blur)
                .on_click(move |_, _, cx| {
                    blur_app.update(cx, |state, cx| {
                        state.pick_camera_background(preview_id, BackgroundPick::Blur, cx)
                    })
                }),
        )
        .item(
            PopupMenuItem::new(tr("calls.chrome.background_portrait_blur"))
                .checked(menu.pick == BackgroundPick::PortraitBlur)
                .on_click(move |_, _, cx| {
                    portrait_app.update(cx, |state, cx| {
                        state.pick_camera_background(preview_id, BackgroundPick::PortraitBlur, cx)
                    })
                }),
        );
    if !menu.images.is_empty() || !menu.customs.is_empty() {
        popup = popup.item(
            PopupMenuItem::element(move |_, _| {
                let defaults =
                    grid_menu
                        .images
                        .iter()
                        .enumerate()
                        .map(|(index, (id, name, path))| {
                            let pick = BackgroundPick::Default(id.clone());
                            thumbnail(
                                &grid_app,
                                preview_id,
                                index,
                                name.clone(),
                                path.clone(),
                                grid_menu.pick == pick,
                                pick,
                            )
                        });
                let customs = grid_menu.customs.iter().enumerate().map(|(index, path)| {
                    let pick = BackgroundPick::Custom(path.clone());
                    let name = path
                        .file_name()
                        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
                    thumbnail(
                        &grid_app,
                        preview_id,
                        grid_menu.images.len() + index,
                        name,
                        Some(path.clone()),
                        grid_menu.pick == pick,
                        pick,
                    )
                });
                h_flex()
                    .w(px(MENU_WIDTH - MENU_PADDING))
                    .flex_wrap()
                    .gap(px(THUMBNAIL_GAP))
                    .children(defaults.chain(customs))
            })
            .aria_label(tr("calls.chrome.background")),
        );
    }
    let popup = popup.item(
        PopupMenuItem::new(tr("calls.chrome.add_image"))
            .icon(IconName::Plus)
            .on_click(move |_, _, cx| {
                add_app.update(cx, |state, cx| state.add_call_background(preview_id, cx))
            }),
    );
    if !menu.links_green_screen {
        return popup;
    }
    let settings_app = app.clone();
    popup.item(
        PopupMenuItem::new(tr("calls.chrome.green_screen_settings"))
            .icon(IconName::Settings)
            .on_click(move |_, _, cx| {
                main_window::show(cx);
                // A main window that comes back from the tray has to listen first.
                let app = settings_app.clone();
                cx.defer(move |cx| {
                    app.update(cx, |state, cx| {
                        state.open_settings(SettingsSection::Devices, cx)
                    })
                });
            }),
    )
}

const DEMO_MICROPHONES: [&str; 2] = ["Headset microphone", "Laptop microphone"];

const DEMO_SPEAKERS: [&str; 2] = ["Headset earphones", "Laptop speakers"];

pub fn demo_devices() -> DeviceLists {
    let device = |index: u16, name: &str| AudioDevice {
        index,
        guid: format!("demo-{name}"),
        name: name.to_owned(),
    };
    DeviceLists {
        inputs: DEMO_MICROPHONES
            .iter()
            .enumerate()
            .map(|(index, name)| device(index as u16, name))
            .collect(),
        outputs: DEMO_SPEAKERS
            .iter()
            .enumerate()
            .map(|(index, name)| device(index as u16, name))
            .collect(),
    }
}
