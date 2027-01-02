//! The pictures that Teams offers for a group chat. They belong to Microsoft, so they are loaded
//! from the address of Teams web and are not part of this repository.

use std::sync::Arc;

use app_ui_kit::scroll_edge::{EdgeTags, edge_lines};
use chatsvc::teams_cdn::GROUP_PICTURE_PRESET_BASE_URL;
use futures_util::future::join_all;
use gpui_kit::component::h_flex;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::*;
use teams_core::GROUP_PICTURE_BACKDROP;

use super::super::avatar::photo_avatar;
use super::grid::{TILE_SIZE, TileState, choice, download, step, tile};
use super::{BUTTON_TOOLTIP, DIALOG_PADDING, GroupPictureForm};
use crate::avatar_image::AvatarPhoto;
use crate::i18n::tr;
use crate::theme;

pub const GROUP_PICTURE_PRESET: &str = "shell/islands/main/group-picture-preset";
const COLUMNS: usize = 7;
const COLUMN_GAP: f32 = 16.;
const ROW_GAP: f32 = 8.;
/// Without scrolling.
pub(super) const GRID_HEIGHT: f32 = 5. * TILE_SIZE + 4. * ROW_GAP;
const PICTURE_SIZE: f32 = 40.;
const EDGES: EdgeTags = EdgeTags {
    start: "group-picture-presets/line-top",
    end: "group-picture-presets/line-bottom",
};

/// The file of each picture and the key of its name, in the order of Teams web.
const PRESETS: [(&str, &str); 35] = [
    ("Beetle", "beetle"),
    ("Unicorn", "unicorn"),
    ("DogFace", "dog_face"),
    ("ThinkingFace", "thinking_face"),
    ("GlobeShowingEuropeAfrica", "globe"),
    ("Teamwork", "teamwork"),
    ("NurtureGrowth", "nurture_growth"),
    ("FosteringInnovation", "fostering_innovation"),
    ("HoldingMagic", "holding_magic"),
    ("Partnership", "partnership"),
    ("HandsFormingHeartShape", "hands_heart"),
    ("ScreamingMegaphone", "megaphone"),
    ("MultitaskingOctopus", "octopus"),
    ("BuoyTheBeachGuard", "buoy"),
    ("MagicBunny", "magic_bunny"),
    ("Research", "research"),
    ("ThingsGoneWrong", "gone_wrong"),
    ("Camera", "camera"),
    ("Calendar", "calendar"),
    ("Rocket", "rocket"),
    ("Cup", "cup"),
    ("Notification", "notification"),
    ("Boombox", "boombox"),
    ("Heart", "heart"),
    ("Reel", "reel"),
    ("Balloon", "balloon"),
    ("WebBrowser", "web_browser"),
    ("Instrument", "instrument"),
    ("Video", "video"),
    ("Bonding", "bonding"),
    ("Solidarity", "solidarity"),
    ("Health", "health"),
    ("Growth", "growth"),
    ("Rejuvenation", "rejuvenation"),
    ("Celebration", "celebration"),
];

pub(super) struct Preset {
    name: &'static str,
    photo: Arc<AvatarPhoto>,
    focus: FocusHandle,
}

impl Preset {
    fn new(name: &'static str, bytes: Vec<u8>, cx: &App) -> Option<Self> {
        Some(Preset {
            name,
            photo: Arc::new(AvatarPhoto::from_bytes(bytes)?),
            focus: cx.focus_handle(),
        })
    }

    pub(super) fn bytes(&self) -> &[u8] {
        self.photo.source_bytes()
    }
}

pub(super) enum Presets {
    /// A team has none, as in Teams.
    None,
    Loading,
    /// Without those that did not come.
    Ready(Vec<Preset>),
}

impl GroupPictureForm {
    pub(super) fn load_presets(&mut self, cx: &mut Context<Self>) {
        if self.app.read(cx).mode.demo {
            let found = PRESETS.iter().enumerate();
            let ready = found.filter_map(|(index, (_, name))| {
                Preset::new(name, app_demo::demo_group_pictures::picture(index)?, cx)
            });
            self.presets = Presets::Ready(ready.collect());
            return;
        }
        self.presets = Presets::Loading;
        let client = cx.http_client();
        let loading = cx.background_spawn(join_all(PRESETS.map(|(file, _)| {
            download(
                client.clone(),
                format!("{GROUP_PICTURE_PRESET_BASE_URL}/{file}.png"),
            )
        })));
        cx.spawn(async move |this, cx| {
            let pictures = loading.await;
            this.update(cx, |this, cx| {
                let named = PRESETS.iter().zip(pictures);
                let ready = named.filter_map(|((_, name), bytes)| Preset::new(name, bytes?, cx));
                this.presets = Presets::Ready(ready.collect());
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn preset_grid(&self, room: f32, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tiles: Vec<AnyElement> = match &self.presets {
            Presets::None => return None,
            Presets::Ready(ready) if ready.is_empty() => return None,
            Presets::Loading => PRESETS
                .iter()
                .map(|_| {
                    let picture = div().size(px(PICTURE_SIZE)).rounded_full();
                    tile().child(picture.bg(theme::popup_hover())).into_any()
                })
                .collect(),
            Presets::Ready(ready) => {
                // One Tab stop for all of them: the chosen one, or the first.
                let stop = self.chosen_preset.unwrap_or_default();
                let tiles = ready.iter().enumerate();
                tiles
                    .map(|(index, preset)| self.preset_tile(index, preset, index == stop, cx))
                    .collect()
            }
        };
        let grid = h_flex()
            .id("group-picture-presets")
            .role(Role::RadioGroup)
            .aria_label(tr(BUTTON_TOOLTIP))
            .max_h(px(room))
            .overflow_y_scroll()
            .track_scroll(&self.preset_scroll)
            .px(px(DIALOG_PADDING))
            .justify_center()
            .flex_wrap()
            .gap_x(px(COLUMN_GAP))
            .gap_y(px(ROW_GAP))
            .on_key_down(cx.listener(|form, event: &KeyDownEvent, window, cx| {
                form.go_to_preset(event, window, cx)
            }))
            .children(tiles);
        let area = div()
            .id("group-picture-presets-area")
            .relative()
            .mx(px(-DIALOG_PADDING))
            .child(grid)
            .vertical_scrollbar(&self.preset_scroll)
            .child(edge_lines(&self.preset_scroll, Axis::Vertical, EDGES));
        Some(area.into_any_element())
    }

    /// Where the Tab key goes.
    pub(super) fn preset_stop(&self) -> Option<&FocusHandle> {
        let Presets::Ready(ready) = &self.presets else {
            return None;
        };
        let stop = ready.get(self.chosen_preset.unwrap_or_default())?;
        Some(&stop.focus)
    }

    fn preset_tile(
        &self,
        index: usize,
        preset: &Preset,
        is_stop: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = TileState {
            name: tr(&format!("group_picture.presets.{}", preset.name)),
            chosen: self.chosen_preset == Some(index),
            focus: preset.focus.clone(),
            is_stop,
        };
        let tag = format!("{GROUP_PICTURE_PRESET}/{}", preset.name);
        let act = cx.listener(move |form, _: &ClickEvent, _, cx| form.choose_preset(index, cx));
        choice(("group-picture-preset", index).into(), state, act)
            .debug_selector(move || tag)
            .child(
                div()
                    .rounded_full()
                    .bg(rgb(GROUP_PICTURE_BACKDROP))
                    .child(photo_avatar(&preset.photo, PICTURE_SIZE)),
            )
            .into_any_element()
    }

    fn go_to_preset(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Presets::Ready(ready) = &self.presets else {
            return;
        };
        let Some(here) = (ready.iter()).position(|preset| preset.focus.is_focused(window)) else {
            return;
        };
        let count = ready.len();
        let rows = (0..count).step_by(COLUMNS);
        let rows: Vec<_> = rows.map(|at| at..(at + COLUMNS).min(count)).collect();
        let Some(next) = step(&rows, here, &event.keystroke) else {
            return;
        };
        cx.stop_propagation();
        window.focus(&ready[next].focus, cx);
        self.preset_scroll.scroll_to_item(next);
        cx.notify();
    }
}
