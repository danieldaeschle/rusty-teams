use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use app_ui_kit::spoken::read_news;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{GroupPicture, MAX_GROUP_PICTURE_BYTES, team_avatar_key};

mod emoji_gallery;
mod grid;
mod presets;

use self::emoji_gallery::EmojiGallery;
pub use self::emoji_gallery::GROUP_PICTURE_EMOJI;
use self::presets::{GRID_HEIGHT, Presets};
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
pub const GROUP_PICTURE_EMOJI_BUTTON: &str = "shell/islands/main/group-picture-emoji-button";
pub const GROUP_PICTURE_BACK: &str = "shell/islands/main/group-picture-back";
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
const NOT_LOADED: &str = "state.team.change_failed";
const DIALOG_WIDTH: f32 = 480.;
const DIALOG_PADDING: f32 = 16.;
/// What the dialog and its margins need beside the pictures.
const ROOM_FOR_THE_REST: f32 = 360.;
const LOWEST_GRID: f32 = 80.;
const PREVIEW_SIZE: f32 = 160.;
const PREVIEW_TOP: f32 = 28.;
const TEAM_RADIUS: f32 = 24.;
const BODY_GAP: f32 = 24.;
const BUTTON_GAP: f32 = 8.;
const MESSAGE_SIZE: f32 = 12.;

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
    presets: Presets,
    chosen_preset: Option<usize>,
    preset_scroll: ScrollHandle,
    emoji: Option<EmojiGallery>,
    focus: FocusHandle,
    shows_emoji: bool,
    _app_changes: Subscription,
}

impl GroupPictureForm {
    fn new(app: Entity<AppState>, of: PictureOf, cx: &mut Context<Self>) -> Self {
        let app_changes = cx.observe(&app, |_, _, cx| cx.notify());
        // Teams offers its pictures to work accounts.
        let has_presets = matches!(of, PictureOf::Chat(_))
            && app.read(cx).mode.context != state::account_context::TeamsContext::Personal;
        let mut form = GroupPictureForm {
            app,
            of,
            chosen: None,
            problem: None,
            reads: 0,
            reading: false,
            presets: Presets::None,
            chosen_preset: None,
            preset_scroll: ScrollHandle::new(),
            emoji: None,
            focus: cx.focus_handle(),
            shows_emoji: false,
            _app_changes: app_changes,
        };
        if has_presets {
            form.load_presets(cx);
        }
        form
    }

    fn choose_preset(&mut self, index: usize, cx: &mut Context<Self>) {
        let Presets::Ready(presets) = &self.presets else {
            return;
        };
        let Some(preset) = presets.get(index) else {
            return;
        };
        let bytes = preset.bytes().to_vec();
        self.start_reading();
        self.reading = false;
        self.show_offered(&bytes, cx);
        self.chosen_preset = self.chosen.is_some().then_some(index);
    }

    /// Nothing that is still being read may replace what is chosen now.
    fn start_reading(&mut self) -> u64 {
        self.reads += 1;
        self.reading = true;
        self.chosen_preset = None;
        if let Some(emoji) = &mut self.emoji {
            emoji.forget_choice();
        }
        self.reads
    }

    /// A picture that Teams offers.
    fn show_offered(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let prepared = teams_core::prepare_preset_picture(bytes).ok();
        self.chosen = prepared.and_then(|picture| {
            let preview = Arc::new(AvatarPhoto::from_bytes(picture.jpeg.clone())?);
            Some(Chosen { picture, preview })
        });
        self.problem = self.chosen.is_none().then_some(UNREADABLE);
        cx.notify();
    }

    fn has_offers(&self) -> bool {
        !matches!(self.presets, Presets::None)
    }

    fn back_from_emoji(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shows_emoji = false;
        let focus = self.preset_stop().unwrap_or(&self.focus).clone();
        window.focus(&focus, cx);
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
        let read_number = self.start_reading();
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let preview = match &self.chosen {
            Some(chosen) => photo_avatar(&chosen.preview, PREVIEW_SIZE),
            None => self.current_picture(cx),
        };
        let room = f32::from(window.viewport_size().height) - ROOM_FOR_THE_REST;
        let room = room.clamp(LOWEST_GRID, GRID_HEIGHT);
        let pictures = match self.shows_emoji {
            true => self.emoji_grid(room, cx),
            false => self.preset_grid(room, cx),
        };
        v_flex()
            .relative()
            .track_focus(&self.focus)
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
            .children(pictures)
            .when(self.shows_emoji, |body| {
                body.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .text_size(theme::text_heading())
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr("fun_picker.tab_emoji")),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(match self.shows_emoji {
                        true => h_flex().child(
                            Button::new("group-picture-back")
                                .label(tr("title_bar.back"))
                                .debug_selector(|| GROUP_PICTURE_BACK.into())
                                .on_click(cx.listener(|form, _, window, cx| {
                                    form.back_from_emoji(window, cx)
                                })),
                        ),
                        false => h_flex()
                            .gap(px(BUTTON_GAP))
                            .child(
                                Button::new("group-picture-upload")
                                    .icon(IconName::Upload)
                                    .label(tr("common.upload"))
                                    .debug_selector(|| GROUP_PICTURE_UPLOAD.into())
                                    .on_click(
                                        cx.listener(|form, _, window, cx| form.choose(window, cx)),
                                    ),
                            )
                            .when(self.has_offers(), |row| {
                                row.child(
                                    Button::new("group-picture-emoji-button")
                                        .icon(IconName::FaceSlightlySmiling)
                                        .label(tr("fun_picker.tab_emoji"))
                                        .tooltip(tr("group_picture.select_emoji"))
                                        .debug_selector(|| GROUP_PICTURE_EMOJI_BUTTON.into())
                                        .on_click(cx.listener(|form, _, window, cx| {
                                            form.show_emoji(window, cx)
                                        })),
                                )
                            }),
                    })
                    .child(
                        h_flex()
                            .gap(px(BUTTON_GAP))
                            .when(!self.shows_emoji && self.can_remove(cx), |row| {
                                row.child(
                                    Button::new("group-picture-remove")
                                        .icon(IconName::Trash)
                                        .label(tr(REMOVE_PICTURE))
                                        .debug_selector(|| GROUP_PICTURE_REMOVE.into())
                                        .on_click(cx.listener(|form, _, window, cx| {
                                            form.remove(window, cx)
                                        })),
                                )
                            })
                            .child(
                                Button::new("group-picture-save")
                                    .primary()
                                    .label(tr("common.save"))
                                    .disabled(self.chosen.is_none() || self.reading)
                                    .debug_selector(|| GROUP_PICTURE_SAVE.into())
                                    .on_click(
                                        cx.listener(|form, _, window, cx| form.save(window, cx)),
                                    ),
                            ),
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

    use super::{BUTTON_TOOLTIP, REMOVE_PICTURE, TOO_LARGE, UNREADABLE, WRONG_TYPE, refusal};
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
