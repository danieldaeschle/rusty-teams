use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use app_ui_kit::spoken::{SpokenControl as _, read_news};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{GroupPicture, MAX_GROUP_PICTURE_BYTES, team_avatar_key};

use super::avatar::{photo_avatar, spec_avatar, team_avatar};
use crate::app_state::AppState;
use crate::avatar_image::AvatarPhoto;
use crate::i18n::tr;
use crate::sidebar_model::avatar_for;
use crate::theme;

pub const GROUP_PICTURE_BUTTON: &str = "shell/islands/main/group-picture-button";
pub const GROUP_PICTURE_DIALOG: &str = "shell/islands/main/group-picture-dialog";
pub const GROUP_PICTURE_PREVIEW: &str = "shell/islands/main/group-picture-preview";
pub const GROUP_PICTURE_UPLOAD: &str = "shell/islands/main/group-picture-upload";
pub const GROUP_PICTURE_SAVE: &str = "shell/islands/main/group-picture-save";
pub const GROUP_PICTURE_REMOVE: &str = "shell/islands/main/group-picture-remove";
/// Locale key of the remove button.
pub const REMOVE_PICTURE: &str = "group_picture.remove_picture";
/// Locale key of the header button's tooltip.
pub const BUTTON_TOOLTIP: &str = "group_picture.change_picture";
const PICTURE_EXTENSIONS: [&str; 3] = ["png", "jpg", "jpeg"];
// Locale keys of the dialog's messages.
const WRONG_TYPE: &str = "group_picture.wrong_type";
const TOO_LARGE: &str = "group_picture.too_large";
const UNREADABLE: &str = "group_picture.unreadable";
const DIALOG_WIDTH: f32 = 420.;
const PREVIEW_SIZE: f32 = 160.;
const PREVIEW_TOP: f32 = 28.;
const TEAM_RADIUS: f32 = 24.;
const BODY_GAP: f32 = 24.;
const MESSAGE_SIZE: f32 = 12.;
const PRESET_SIZE: f32 = 48.;
/// The ready-made pictures Teams web offers for a group chat, by file name. The pictures
/// themselves are Microsoft's and are loaded from Teams' own address, never shipped here.
const PRESETS: [&str; 35] = [
    "Balloon",
    "Beetle",
    "Bonding",
    "Boombox",
    "BuoyTheBeachGuard",
    "Calendar",
    "Camera",
    "Celebration",
    "Cup",
    "DogFace",
    "FosteringInnovation",
    "GlobeShowingEuropeAfrica",
    "Growth",
    "HandsFormingHeartShape",
    "Health",
    "Heart",
    "HoldingMagic",
    "Instrument",
    "MagicBunny",
    "MultitaskingOctopus",
    "Notification",
    "NurtureGrowth",
    "Partnership",
    "Reel",
    "Rejuvenation",
    "Research",
    "Rocket",
    "ScreamingMegaphone",
    "Solidarity",
    "Teamwork",
    "ThingsGoneWrong",
    "ThinkingFace",
    "Unicorn",
    "Video",
    "WebBrowser",
];

fn preset_url(name: &str) -> String {
    format!(
        "{}/{name}.png",
        chatsvc::teams_cdn::GROUP_PICTURE_PRESET_BASE_URL
    )
}

/// A plain picture of our own for the demo, which must not load Microsoft's.
fn demo_preset(index: usize) -> Vec<u8> {
    const COLORS: [[u8; 3]; 6] = [
        [0x4f, 0x83, 0xcc],
        [0xe0, 0x7a, 0x5f],
        [0x81, 0xb2, 0x9a],
        [0xf2, 0xcc, 0x8f],
        [0x9b, 0x5d, 0xe5],
        [0x00, 0xbb, 0xf9],
    ];
    plain_png(COLORS[index % COLORS.len()])
}

/// A 120x120 solid PNG, written by hand so the demo needs no picture files.
fn plain_png([red, green, blue]: [u8; 3]) -> Vec<u8> {
    fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        png.extend_from_slice(&(data.len() as u32).to_be_bytes());
        png.extend_from_slice(kind);
        png.extend_from_slice(data);
        let mut crc = 0xffff_ffffu32;
        for byte in kind.iter().chain(data) {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        png.extend_from_slice(&(!crc).to_be_bytes());
    }
    let mut raw = Vec::new();
    for _ in 0..120 {
        raw.push(0);
        for _ in 0..120 {
            raw.extend_from_slice(&[red, green, blue]);
        }
    }
    // Stored (uncompressed) deflate blocks inside a zlib stream.
    let mut idat = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65_535).peekable();
    while let Some(block) = blocks.next() {
        idat.push(u8::from(blocks.peek().is_none()));
        idat.extend_from_slice(&(block.len() as u16).to_le_bytes());
        idat.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        idat.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &raw {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    idat.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&120u32.to_be_bytes());
    ihdr.extend_from_slice(&120u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &idat);
    chunk(&mut png, b"IEND", &[]);
    png
}

async fn download_preset(
    client: Arc<dyn gpui_kit::http_client::HttpClient>,
    name: &'static str,
) -> Option<Vec<u8>> {
    use futures_util::AsyncReadExt as _;
    let mut response = client.get(&preset_url(name), ().into(), true).await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    response
        .body_mut()
        .take(MAX_GROUP_PICTURE_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .await
        .ok()?;
    (body.len() <= MAX_GROUP_PICTURE_BYTES).then_some(body)
}

/// Why a chosen file is not taken: the locale key of what the dialog shows.
fn refusal(path: &Path, size: u64) -> Option<&'static str> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    if !extension.is_some_and(|extension| PICTURE_EXTENSIONS.contains(&extension.as_str())) {
        Some(WRONG_TYPE)
    } else if size > MAX_GROUP_PICTURE_BYTES as u64 {
        Some(TOO_LARGE)
    } else {
        None
    }
}

/// The picture as it will be sent, and its preview.
fn read_picture(path: &Path) -> Result<(GroupPicture, AvatarPhoto), &'static str> {
    let size = std::fs::metadata(path).map_err(|_| UNREADABLE)?.len();
    if let Some(reason) = refusal(path, size) {
        return Err(reason);
    }
    // Read at most one byte past the limit: the size above is not to be trusted for a pipe or device.
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_GROUP_PICTURE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| UNREADABLE)?;
    if bytes.len() > MAX_GROUP_PICTURE_BYTES {
        return Err(TOO_LARGE);
    }
    let picture = teams_core::prepare_group_picture(&bytes).map_err(|_| UNREADABLE)?;
    let preview = AvatarPhoto::from_bytes(picture.jpeg.clone()).ok_or(UNREADABLE)?;
    Ok((picture, preview))
}

struct Chosen {
    picture: GroupPicture,
    preview: Arc<AvatarPhoto>,
}

/// Whose picture is changed.
#[derive(Debug, Clone)]
pub enum PictureOf {
    Chat(String),
    Team(String),
}

struct GroupPictureForm {
    app: Entity<AppState>,
    of: PictureOf,
    chosen: Option<Chosen>,
    problem: Option<&'static str>,
    /// Counts the files chosen; only the last one read is kept, and Save waits for it.
    reads: u64,
    reading: bool,
    /// The ready-made pictures, once they are all there; empty while loading or if none came.
    presets: Vec<(&'static str, Vec<u8>, Arc<AvatarPhoto>)>,
    selected_preset: Option<&'static str>,
    _app_changes: Subscription,
}

impl GroupPictureForm {
    fn new(app: Entity<AppState>, of: PictureOf, cx: &mut Context<Self>) -> Self {
        let app_changes = cx.observe(&app, |_, _, cx| cx.notify());
        let demo = app.read(cx).mode.demo;
        let mut form = GroupPictureForm {
            app,
            of,
            chosen: None,
            problem: None,
            reads: 0,
            reading: false,
            presets: Vec::new(),
            selected_preset: None,
            _app_changes: app_changes,
        };
        // Teams offers the ready-made pictures for a group chat.
        if matches!(form.of, PictureOf::Chat(_)) {
            if demo {
                form.presets = PRESETS
                    .iter()
                    .enumerate()
                    .filter_map(|(index, name)| {
                        let bytes = demo_preset(index);
                        let preview = AvatarPhoto::from_bytes(bytes.clone())?;
                        Some((*name, bytes, Arc::new(preview)))
                    })
                    .collect();
            } else {
                let client = cx.http_client();
                cx.spawn(async move |this, cx| {
                    let mut loaded = Vec::new();
                    for name in PRESETS {
                        if let Some(bytes) = cx
                            .background_spawn(download_preset(client.clone(), name))
                            .await
                            && let Some(preview) = AvatarPhoto::from_bytes(bytes.clone())
                        {
                            loaded.push((name, bytes, Arc::new(preview)));
                        }
                    }
                    this.update(cx, |this, cx| {
                        this.presets = loaded;
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
        }
        form
    }

    fn choose_preset(&mut self, index: usize, cx: &mut Context<Self>) {
        // The last choice wins: a file still being read must not overwrite this.
        self.reads += 1;
        self.reading = false;
        let Some((name, bytes, _)) = self.presets.get(index) else {
            return;
        };
        match teams_core::prepare_group_picture(bytes) {
            Ok(picture) => match AvatarPhoto::from_bytes(picture.jpeg.clone()) {
                Some(preview) => {
                    self.chosen = Some(Chosen {
                        picture,
                        preview: Arc::new(preview),
                    });
                    self.problem = None;
                    self.selected_preset = Some(name);
                }
                None => self.problem = Some(UNREADABLE),
            },
            Err(_) => self.problem = Some(UNREADABLE),
        }
        cx.notify();
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| this.load(path, window, cx))
                .ok();
        })
        .detach();
    }

    fn load(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.reads += 1;
        let read_number = self.reads;
        self.reading = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let read = cx
                .background_executor()
                .spawn(async move { read_picture(&path) })
                .await;
            this.update(cx, |this, cx| {
                if read_number != this.reads {
                    return;
                }
                this.reading = false;
                match read {
                    Ok((picture, preview)) => {
                        this.chosen = Some(Chosen {
                            picture,
                            preview: Arc::new(preview),
                        });
                        this.problem = None;
                    }
                    Err(problem) => {
                        this.chosen = None;
                        this.problem = Some(problem);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.reading {
            return;
        }
        let Some(chosen) = self.chosen.take() else {
            return;
        };
        self.app.update(cx, |state, cx| match &self.of {
            PictureOf::Chat(chat_id) => state.set_chat_picture(chat_id, chosen.picture, cx),
            PictureOf::Team(team_id) => state.set_team_picture(team_id, chosen.picture, cx),
        });
        window.close_dialog(cx);
    }

    /// Teams offers "Remove picture" only for a group chat that has one.
    fn can_remove(&self, cx: &App) -> bool {
        let PictureOf::Chat(chat_id) = &self.of else {
            return false;
        };
        self.chosen.is_none()
            && !self.reading
            && self
                .app
                .read(cx)
                .sidebar
                .chats
                .iter()
                .any(|chat| chat.id == *chat_id && chat.picture_url.is_some())
    }

    fn remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.reading {
            return;
        }
        let PictureOf::Chat(chat_id) = &self.of else {
            return;
        };
        let chat_id = chat_id.clone();
        self.app
            .update(cx, |state, cx| state.remove_chat_picture(&chat_id, cx));
        window.close_dialog(cx);
    }

    fn current_picture(&self, cx: &App) -> AnyElement {
        let app = self.app.read(cx);
        let directory = &app.directory;
        let chat_id = match &self.of {
            PictureOf::Chat(chat_id) => chat_id,
            PictureOf::Team(team_id) => {
                let photo = directory.avatar(&team_avatar_key(team_id));
                let name = app.team_name(team_id).unwrap_or_default();
                return team_avatar(photo, &name, team_id, PREVIEW_SIZE, TEAM_RADIUS);
            }
        };
        let chat = app.sidebar.chats.iter().find(|chat| chat.id == *chat_id);
        let spec = chat.map(|chat| avatar_for(chat, directory.me.as_ref()));
        match spec {
            Some(spec) => spec_avatar(directory, &spec, PREVIEW_SIZE, theme::popup()),
            None => div().size(px(PREVIEW_SIZE)).into_any_element(),
        }
    }
}

impl Render for GroupPictureForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = match &self.chosen {
            Some(chosen) => photo_avatar(&chosen.preview, PREVIEW_SIZE),
            None => self.current_picture(cx),
        };
        v_flex()
            .debug_selector(|| GROUP_PICTURE_DIALOG.into())
            .w_full()
            .gap(px(BODY_GAP))
            .child(
                v_flex()
                    .w_full()
                    .pt(px(PREVIEW_TOP))
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .debug_selector(|| GROUP_PICTURE_PREVIEW.into())
                            .size(px(PREVIEW_SIZE))
                            .flex_none()
                            .child(preview),
                    )
                    .when_some(self.problem, |column, problem| {
                        column.child(
                            read_news("group-picture-problem", tr(problem))
                                .text_size(px(MESSAGE_SIZE))
                                .text_color(theme::red_soft()),
                        )
                    }),
            )
            .when(!self.presets.is_empty(), |column| {
                column.child(
                    h_flex().w_full().flex_wrap().gap(px(8.)).children(
                        self.presets
                            .iter()
                            .enumerate()
                            .map(|(index, (name, _, preview))| {
                                let selected = self.selected_preset == Some(*name);
                                div()
                                    .id(("group-picture-preset", index))
                                    .size(px(PRESET_SIZE))
                                    .flex_none()
                                    .cursor_pointer()
                                    .button_named(*name)
                                    .aria_toggled(selected.into())
                                    .when(selected, |choice| {
                                        choice.bg(theme::accent_soft()).rounded_full()
                                    })
                                    .on_click(cx.listener(move |form, _, _, cx| {
                                        form.choose_preset(index, cx)
                                    }))
                                    .child(photo_avatar(preview, PRESET_SIZE))
                            }),
                    ),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(
                        Button::new("group-picture-upload")
                            .icon(IconName::Upload)
                            .label(tr("common.upload"))
                            .debug_selector(|| GROUP_PICTURE_UPLOAD.into())
                            .on_click(cx.listener(|form, _, window, cx| form.choose(window, cx))),
                    )
                    .when(self.can_remove(cx), |row| {
                        row.child(
                            Button::new("group-picture-remove")
                                .icon(IconName::Trash)
                                .label(tr(REMOVE_PICTURE))
                                .debug_selector(|| GROUP_PICTURE_REMOVE.into())
                                .on_click(
                                    cx.listener(|form, _, window, cx| form.remove(window, cx)),
                                ),
                        )
                    })
                    .child(
                        Button::new("group-picture-save")
                            .primary()
                            .label(tr("common.save"))
                            .disabled(self.chosen.is_none() || self.reading)
                            .debug_selector(|| GROUP_PICTURE_SAVE.into())
                            .on_click(cx.listener(|form, _, window, cx| form.save(window, cx))),
                    ),
            )
    }
}

/// Teams' group picture dialog: the picture as it is, Upload to choose another, Save to set it.
pub fn open_group_picture_dialog(
    app: Entity<AppState>,
    of: PictureOf,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| GroupPictureForm::new(app, of, cx));
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        dialog
            .accessibility_label(tr(BUTTON_TOOLTIP))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
    });
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        BUTTON_TOOLTIP, PRESETS, REMOVE_PICTURE, TOO_LARGE, UNREADABLE, WRONG_TYPE, demo_preset,
        preset_url, refusal,
    };
    use app_base::ui_locale::{apply_locale, tr};

    #[test]
    fn every_message_has_english_and_german_text() {
        let _guard = crate::i18n::locale_test_lock();
        let keys = [
            BUTTON_TOOLTIP,
            REMOVE_PICTURE,
            WRONG_TYPE,
            TOO_LARGE,
            UNREADABLE,
            state::chat_actions::PICTURE_IN_FLIGHT,
        ];
        apply_locale("en");
        let english: Vec<String> = keys.iter().map(|key| tr(key).to_string()).collect();
        apply_locale("de");
        for (key, english) in keys.iter().zip(&english) {
            assert_ne!(english, key, "{key} has no English text");
            // A missing German text falls back to the English one.
            assert_ne!(&tr(key).to_string(), english, "{key} has no German text");
        }
        assert_eq!(tr(BUTTON_TOOLTIP), "Bild ändern");
        apply_locale("en");
    }

    #[test]
    fn the_presets_are_loaded_from_teams_and_the_demo_makes_its_own() {
        assert_eq!(PRESETS.len(), 35);
        let mut names = PRESETS.to_vec();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), PRESETS.len());
        assert_eq!(
            preset_url("Calendar"),
            "https://teams.public.onecdn.static.microsoft/evergreen-assets/illustrations/tfw/groupchatavatar/120/Calendar.png"
        );
        for index in 0..PRESETS.len() {
            let bytes = demo_preset(index);
            assert!(teams_core::prepare_group_picture(&bytes).is_ok());
        }
    }

    #[test]
    fn only_png_and_jpeg_files_up_to_four_megabytes_are_taken() {
        assert_eq!(refusal(Path::new("team.png"), 10), None);
        assert_eq!(refusal(Path::new("team.JPG"), 10), None);
        assert_eq!(refusal(Path::new("team.jpeg"), 4 * 1024 * 1024), None);
        assert_eq!(refusal(Path::new("team.gif"), 10), Some(WRONG_TYPE));
        assert_eq!(refusal(Path::new("team"), 10), Some(WRONG_TYPE));
        assert_eq!(
            refusal(Path::new("team.png"), 4 * 1024 * 1024 + 1),
            Some(TOO_LARGE)
        );
    }
}
