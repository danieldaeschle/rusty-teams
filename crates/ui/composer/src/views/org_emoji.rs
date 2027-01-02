//! Adding an emoji for everyone in the organization, and deleting one.

use std::io::{Cursor, Read as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use app_ui_kit::form_field::labeled;
use app_ui_kit::spoken::{SpokenControl as _, read_news, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::base::POPUP_PRIORITY;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use image::{AnimationDecoder as _, ImageDecoder as _};
use state::org_emoji::{EmojiRefusal, emoji_name_of, full_text, is_emoji_name};

use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};

const DIALOG_WIDTH: f32 = 480.;
const PREVIEW_EMOJI: f32 = 24.;
const REACTION_EMOJI: f32 = 16.;
/// Teams draws a still picture into a square of this size, with a pixel free on each side.
const SIDE: u32 = 400;
const FITS: u32 = SIDE - 2;
const MAX_FILE: u64 = 10 * 1024 * 1024;
const MAX_SIDE: u32 = 8192;

/// The picture of a new emoji as it goes to Teams.
#[derive(Clone)]
pub struct EmojiPicture {
    bytes: Vec<u8>,
    preview: Arc<Image>,
}

impl EmojiPicture {
    fn new(bytes: Vec<u8>, format: ImageFormat) -> Self {
        EmojiPicture {
            preview: Arc::new(Image::from_bytes(format, bytes.clone())),
            bytes,
        }
    }
}

/// Animated pictures are taken as they are, still ones are drawn into a clear square.
pub fn emoji_picture(bytes: Vec<u8>) -> Option<EmojiPicture> {
    let format = image::guess_format(&bytes).ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    match format {
        image::ImageFormat::Gif => {
            let mut gif = image::codecs::gif::GifDecoder::new(Cursor::new(&bytes)).ok()?;
            gif.set_limits(limits).ok()?;
            gif.into_frames().next()?.ok()?;
            return Some(EmojiPicture::new(bytes, ImageFormat::Gif));
        }
        image::ImageFormat::Png => {
            let png =
                image::codecs::png::PngDecoder::with_limits(Cursor::new(&bytes), limits.clone());
            let png = png.ok()?;
            if png.is_apng().ok()? {
                image::DynamicImage::from_decoder(png).ok()?;
                return Some(EmojiPicture::new(bytes, ImageFormat::Png));
            }
        }
        image::ImageFormat::Jpeg => {}
        _ => return None,
    }
    let mut reader = image::ImageReader::with_format(Cursor::new(&bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok()?;
    let mut picture = image::DynamicImage::from_decoder(decoder).ok()?;
    picture.apply_orientation(orientation);
    let fitted = picture.resize(FITS, FITS, image::imageops::FilterType::Lanczos3);
    let mut square = image::RgbaImage::new(SIDE, SIDE);
    let left = (SIDE - fitted.width()) / 2;
    let top = (SIDE - fitted.height()) / 2;
    image::imageops::overlay(&mut square, &fitted.to_rgba8(), left.into(), top.into());
    let mut png = Cursor::new(Vec::new());
    square.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(EmojiPicture::new(png.into_inner(), ImageFormat::Png))
}

fn read_picture(path: &Path) -> Option<EmojiPicture> {
    let mut bytes = Vec::new();
    let file = std::fs::File::open(path).ok()?;
    file.take(MAX_FILE + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_FILE)
        .then(|| emoji_picture(bytes))
        .flatten()
}

/// Asks for the picture first, like Teams, then for the name.
pub fn choose_org_emoji(app: Entity<AppState>, window: &mut Window, cx: &mut App) {
    let chosen = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: None,
    });
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let file: PathBuf = path.clone();
            let picture = cx
                .background_executor()
                .spawn(async move { read_picture(&file) })
                .await;
            let name = path.file_stem().unwrap_or_default().to_string_lossy();
            cx.update(|window, cx| match picture {
                Some(picture) => open_org_emoji(app, &name, picture, window, cx),
                None => app.update(cx, |state, cx| {
                    state.raise_notice(tr("custom_emoji.failed"), None, cx)
                }),
            })
            .ok();
        })
        .detach();
}

struct OrgEmojiForm {
    app: Entity<AppState>,
    name: Entity<InputState>,
    picture: EmojiPicture,
    /// What Teams answered to the name as it stands.
    refusal: Option<EmojiRefusal>,
    adding: bool,
    _name_changes: Subscription,
}

impl OrgEmojiForm {
    fn new(
        app: Entity<AppState>,
        file_stem: &str,
        picture: EmojiPicture,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("custom_emoji.name_hint"))
                .default_value(emoji_name_of(file_stem))
        });
        let name_changes = cx.subscribe_in(
            &name,
            window,
            |form, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    form.refusal = None;
                    cx.notify();
                    window.refresh();
                }
                InputEvent::PressEnter { .. } => form.add(window, cx),
                _ => {}
            },
        );
        OrgEmojiForm {
            app,
            name,
            picture,
            refusal: None,
            adding: false,
            _name_changes: name_changes,
        }
    }

    fn problem(&self, cx: &App) -> Option<String> {
        let name = self.name.read(cx).value();
        if name.is_empty() {
            None
        } else if !is_emoji_name(&name) {
            Some(tr("custom_emoji.bad_name"))
        } else if self.app.read(cx).emoji_name_taken(&name) {
            Some(tr("custom_emoji.taken"))
        } else {
            self.refusal.map(EmojiRefusal::text)
        }
    }

    fn ready(&self, cx: &App) -> bool {
        // After a failure the same name can be tried again.
        let failed = self.refusal == Some(EmojiRefusal::Failed);
        let name = self.name.read(cx).value();
        !self.adding && !name.is_empty() && (failed || self.problem(cx).is_none())
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ready(cx) {
            return;
        }
        self.adding = true;
        self.refusal = None;
        let (name, bytes) = (
            self.name.read(cx).value().to_string(),
            self.picture.bytes.clone(),
        );
        let adding = self
            .app
            .update(cx, |state, cx| state.add_org_emoji(name, bytes, cx));
        let dialog_id = window.top_dialog(cx);
        cx.spawn_in(window, async move |form, cx| {
            let answer = adding.await;
            form.update_in(cx, |form, window, cx| {
                form.adding = false;
                match answer {
                    Ok(()) => window.close_dialog_id(dialog_id, cx),
                    Err(refusal) => form.refusal = Some(refusal),
                }
                cx.notify();
                window.refresh();
            })
            .ok();
        })
        .detach();
        cx.notify();
        window.refresh();
    }

    fn drawn(&self, id: &'static str, size: f32) -> impl IntoElement + use<> {
        img(self.picture.preview.clone())
            .id(id)
            .size(px(size))
            .flex_none()
            .object_fit(ObjectFit::Contain)
    }

    /// The emoji in a message and as a reaction.
    fn sample(&self) -> Div {
        let bubble = |color: Hsla| {
            h_flex()
                .gap(px(6.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(color)
                .text_size(theme::text_body())
        };
        v_flex()
            .debug_selector(|| "org-emoji-sample".into())
            .w_full()
            .gap(px(12.))
            .p(px(12.))
            .rounded(px(8.))
            .bg(theme::background())
            .child(
                v_flex()
                    .items_start()
                    .gap(px(4.))
                    .child(bubble(theme::bubble_other()).child(tr("custom_emoji.sample")))
                    .child(
                        h_flex()
                            .gap(px(4.))
                            .px(px(8.))
                            .py(px(2.))
                            .rounded_full()
                            .bg(theme::surface_raised())
                            .text_size(theme::text_small())
                            .child(self.drawn("org-emoji-as-reaction", REACTION_EMOJI))
                            .child("3"),
                    ),
            )
            .child(
                h_flex().justify_end().child(
                    bubble(theme::bubble_own())
                        .child(tr("custom_emoji.sample_reply"))
                        .child(self.drawn("org-emoji-in-text", PREVIEW_EMOJI)),
                ),
            )
    }
}

impl Render for OrgEmojiForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .debug_selector(|| "org-emoji-form".into())
            .w_full()
            .gap(px(16.))
            .child(
                read_text("org-emoji-info", tr("custom_emoji.info"))
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted()),
            )
            .child(
                labeled(&tr("custom_emoji.name"), Input::new(&self.name)).when_some(
                    self.problem(cx),
                    |field, problem| {
                        field.child(
                            read_news("org-emoji-problem", problem)
                                .text_size(theme::text_small())
                                .text_color(theme::red_soft()),
                        )
                    },
                ),
            )
            .child(
                v_flex()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(tr("custom_emoji.preview")),
                    )
                    .child(self.sample()),
            )
    }
}

pub fn open_org_emoji(
    app: Entity<AppState>,
    file_stem: &str,
    picture: EmojiPicture,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| OrgEmojiForm::new(app, file_stem, picture, window, cx));
    let name = form.read(cx).name.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let (ready, adding) = (form.read(cx).ready(cx), form.read(cx).adding);
        let confirmed = form.clone();
        let add = Button::new("org-emoji-add")
            .debug_selector(|| "org-emoji-add".into())
            .primary()
            .label(tr("custom_emoji.add"))
            .loading(adding)
            .disabled(!ready)
            .on_click(move |_, window, cx| {
                confirmed.update(cx, |form, cx| form.add(window, cx));
            });
        let cancel = Button::new("org-emoji-cancel")
            .label(tr("common.cancel"))
            .disabled(adding)
            .on_click(|_, window, cx| window.close_dialog(cx));
        dialog
            .title(tr("custom_emoji.add"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            // Closing does not stop what is on its way, and a failure would be lost.
            .on_cancel(move |_, _, _| !adding)
            .footer(DialogFooter::new().child(cancel).child(add))
    });
    window.defer(cx, move |window, cx| {
        name.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    });
}

type Press = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// The plus beside the switch between all emoji and those of the organization.
pub fn add_button(app: &AppState, press: Press) -> Button {
    let full = app.org_emoji_full();
    let label = match full {
        true => full_text(),
        false => tr("custom_emoji.add_own"),
    };
    Button::new("add-org-emoji")
        .debug_selector(|| "add-org-emoji".into())
        .ghost()
        .xsmall()
        .icon(IconName::Plus)
        .accessibility_label(label.clone())
        .tooltip(label)
        .disabled(full)
        .on_click(press)
}

/// In place of the list while the organization has no emoji of its own.
pub fn add_prompt(press: Press) -> Div {
    v_flex()
        .size_full()
        .px(px(24.))
        .gap(px(12.))
        .items_center()
        .justify_center()
        .text_center()
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(tr("custom_emoji.add_help"))
        .child(
            Button::new("add-first-org-emoji")
                .debug_selector(|| "add-first-org-emoji".into())
                .primary()
                .small()
                .label(tr("custom_emoji.add_own"))
                .on_click(press),
        )
}

/// What the right click on an emoji of the organization offers: nothing for an unknown one that
/// must stay.
pub fn has_emoji_menu(key: &str, app: &Entity<AppState>, cx: &mut App) -> bool {
    app.update(cx, |state, cx| state.request_emoji_creator(key, cx));
    let app = app.read(cx);
    app.may_delete_org_emoji() || app.org_emoji_origin(key).is_some()
}

pub fn emoji_menu(
    key: &str,
    position: Point<Pixels>,
    app: &AppState,
    delete: Press,
    dismiss: Rc<dyn Fn(&mut Window, &mut App)>,
) -> AnyElement {
    let label = tr("custom_emoji.delete");
    deferred(
        anchored()
            .position(position)
            .snap_to_window_with_margin(px(8.))
            .child(
                v_flex()
                    .id("org-emoji-menu")
                    .debug_selector(|| "org-emoji-menu".into())
                    .max_w(px(280.))
                    .p(px(4.))
                    .rounded(px(8.))
                    .nested_flyout_surface()
                    .occlude()
                    .on_mouse_down_out(move |_, window, cx| dismiss(window, cx))
                    .when(app.may_delete_org_emoji(), |menu| {
                        menu.child(
                            div()
                                .id("delete-org-emoji")
                                .debug_selector(|| "delete-org-emoji".into())
                                .button_named(label.clone())
                                .px(px(8.))
                                .py(px(6.))
                                .rounded(px(6.))
                                .cursor_pointer()
                                .text_size(theme::text_small())
                                .hover(|row| row.bg(theme::popup_hover()))
                                .child(label)
                                .on_click(delete),
                        )
                    })
                    .when_some(app.org_emoji_origin(key), |menu, origin| {
                        menu.child(
                            read_text("org-emoji-origin", origin)
                                .px(px(8.))
                                .py(px(6.))
                                .text_size(theme::text_caption())
                                .text_color(theme::text_muted()),
                        )
                    }),
            ),
    )
    .with_priority(POPUP_PRIORITY + 1)
    .into_any_element()
}

pub fn confirm_delete(app: Entity<AppState>, key: String, window: &mut Window, cx: &mut App) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (app, key) = (app.clone(), key.clone());
        let cancel = Button::new("keep-org-emoji")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let delete = Button::new("confirm-delete-org-emoji")
            .debug_selector(|| "confirm-delete-org-emoji".into())
            .label(tr("custom_emoji.delete_button"))
            .primary()
            .on_click(move |_, window, cx| {
                app.update(cx, |state, cx| state.delete_org_emoji(key.clone(), cx));
                window.close_dialog(cx);
            });
        alert
            .title(tr("custom_emoji.delete"))
            .description(tr("custom_emoji.delete_check"))
            .footer(DialogFooter::new().child(cancel).child(delete))
            .on_ok(|_, _, _| false)
    });
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use gpui_kit::ImageFormat;

    use super::{SIDE, emoji_picture};

    fn encoded(format: image::ImageFormat) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        let picture = image::RgbImage::from_pixel(100, 50, image::Rgb([200, 0, 0]));
        picture.write_to(&mut bytes, format).unwrap();
        bytes.into_inner()
    }

    #[test]
    fn a_still_picture_is_drawn_into_a_clear_square() {
        for format in [image::ImageFormat::Png, image::ImageFormat::Jpeg] {
            let picture = emoji_picture(encoded(format)).unwrap();
            assert_eq!(picture.preview.format(), ImageFormat::Png);
            let square = image::load_from_memory(&picture.bytes).unwrap().to_rgba8();
            assert_eq!(square.dimensions(), (SIDE, SIDE));
            assert_eq!(square.get_pixel(200, 20)[3], 0);
            assert_eq!(square.get_pixel(200, 200)[3], 255);
        }
    }

    #[test]
    fn a_photo_stands_as_it_was_taken() {
        // Exif with one entry: the orientation is 6, a quarter turn.
        let exif = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let mut photo = encoded(image::ImageFormat::Jpeg);
        photo.splice(2..2, exif.iter().copied());
        let square = image::load_from_memory(&emoji_picture(photo).unwrap().bytes);
        let square = square.unwrap().to_rgba8();
        assert_eq!(square.get_pixel(20, 200)[3], 0);
        assert_eq!(square.get_pixel(200, 20)[3], 255);
    }

    #[test]
    fn a_gif_stays_as_it_is_and_other_files_are_refused() {
        let gif = encoded(image::ImageFormat::Gif);
        assert_eq!(emoji_picture(gif.clone()).unwrap().bytes, gif);
        assert!(emoji_picture(encoded(image::ImageFormat::Bmp)).is_none());
        assert!(emoji_picture(b"GIF89a".to_vec()).is_none());
        let mut huge = gif;
        huge[6..10].fill(0xff);
        assert!(emoji_picture(huge).is_none());
        assert!(emoji_picture(Vec::new()).is_none());
    }
}
