//! The pictures that Teams offers for a group chat. They belong to Microsoft, so they are loaded
//! from the address of Teams web and are not part of this repository.

use std::sync::Arc;

use app_ui_kit::list_cursor::RING_WIDTH;
use app_ui_kit::scroll_edge::{EdgeTags, edge_lines};
use app_ui_kit::spoken::SpokenControl as _;
use chatsvc::teams_cdn::GROUP_PICTURE_PRESET_BASE_URL;
use futures_util::AsyncReadExt as _;
use futures_util::future::join_all;
use gpui_kit::component::h_flex;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::http_client::HttpClient;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{GROUP_PICTURE_BACKDROP, MAX_GROUP_PICTURE_BYTES};

use super::super::avatar::photo_avatar;
use super::{BUTTON_TOOLTIP, GroupPictureForm};
use crate::avatar_image::AvatarPhoto;
use crate::i18n::tr;
use crate::theme;

pub const GROUP_PICTURE_PRESET: &str = "shell/islands/main/group-picture-preset";
pub(super) const COLUMNS: usize = 7;
const TILE_SIZE: f32 = 48.;
const TILE_GAP: f32 = 8.;
const PICTURE_SIZE: f32 = 40.;
const DIALOG_PADDING: f32 = 16.;
/// What the dialog and its margins need beside the pictures.
const ROOM_FOR_THE_REST: f32 = 360.;
const LOWEST_GRID: f32 = 80.;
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

async fn download(client: Arc<dyn HttpClient>, file: &str) -> Option<Vec<u8>> {
    let url = format!("{GROUP_PICTURE_PRESET_BASE_URL}/{file}.png");
    let mut response = client.get(&url, ().into(), true).await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    let mut limited = response.body_mut().take(MAX_GROUP_PICTURE_BYTES as u64 + 1);
    limited.read_to_end(&mut body).await.ok()?;
    (body.len() <= MAX_GROUP_PICTURE_BYTES).then_some(body)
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
        let loading = cx.background_spawn(join_all(
            PRESETS.map(|(file, _)| download(client.clone(), file)),
        ));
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

    pub(super) fn preset_grid(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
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
        let room = f32::from(window.viewport_size().height) - ROOM_FOR_THE_REST;
        let grid = h_flex()
            .id("group-picture-presets")
            .role(Role::RadioGroup)
            .aria_label(tr(BUTTON_TOOLTIP))
            .max_h(px(room.max(LOWEST_GRID)))
            .overflow_y_scroll()
            .track_scroll(&self.preset_scroll)
            .px(px(DIALOG_PADDING))
            .justify_center()
            .flex_wrap()
            .gap(px(TILE_GAP))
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

    fn preset_tile(
        &self,
        index: usize,
        preset: &Preset,
        is_stop: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chosen = self.chosen_preset == Some(index);
        let name = tr(&format!("group_picture.presets.{}", preset.name));
        let tag = format!("{GROUP_PICTURE_PRESET}/{}", preset.name);
        tile()
            .id(("group-picture-preset", index))
            .debug_selector(move || tag)
            .track_focus(&preset.focus.clone().tab_index(0).tab_stop(is_stop))
            .border(px(RING_WIDTH))
            .focus_visible(|tile| tile.border_color(theme::text()))
            .cursor_pointer()
            .role(Role::RadioButton)
            .aria_label(name)
            .aria_toggled(chosen.into())
            .aria_selected(chosen)
            .map(|tile| match chosen {
                true => tile.bg(theme::accent()),
                false => tile.hover(|tile| tile.bg(theme::popup_hover())),
            })
            .child(
                div()
                    .rounded_full()
                    .bg(rgb(GROUP_PICTURE_BACKDROP))
                    .child(photo_avatar(&preset.photo, PICTURE_SIZE)),
            )
            .on_press(cx.listener(move |form, _, _, cx| form.choose_preset(index, cx)))
            .into_any_element()
    }

    fn go_to_preset(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Presets::Ready(ready) = &self.presets else {
            return;
        };
        let Some(here) = (ready.iter()).position(|preset| preset.focus.is_focused(window)) else {
            return;
        };
        if event.keystroke.modifiers.modified() {
            return;
        }
        let next = match reading_key(&event.keystroke.key) {
            "right" => Some(here + 1),
            "left" => here.checked_sub(1),
            "down" => Some(here + COLUMNS),
            "up" => here.checked_sub(COLUMNS),
            "home" => Some(0),
            "end" => Some(ready.len() - 1),
            _ => return,
        };
        cx.stop_propagation();
        if let Some((next, preset)) = next.and_then(|next| Some((next, ready.get(next)?))) {
            window.focus(&preset.focus, cx);
            self.preset_scroll.scroll_to_item(next);
            cx.notify();
        }
    }
}

fn tile() -> Div {
    h_flex()
        .size(px(TILE_SIZE))
        .flex_none()
        .justify_center()
        .rounded_full()
}
