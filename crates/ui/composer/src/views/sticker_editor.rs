//! Changes the text of a sticker or a meme before it goes into the message.

use std::io::Cursor;
use std::sync::Arc;

use gpui_kit::base::actions::Cancel;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{Disableable as _, h_flex, spinner::Spinner, v_flex};
use gpui_kit::*;
use image::{Frame, RgbaImage};

use crate::i18n::tr;
use crate::sticker_picture::with_caption;
use crate::stickers::{Caption, Sticker, StickerEdit};
use crate::theme;

const GAP: f32 = 12.;
const PICTURE_HEIGHT: f32 = 180.;
const CAPTION_ROWS: usize = 3;
const CAPTION_LENGTH: usize = 150;
const MEME_LINE_LENGTH: usize = 25;

pub enum StickerEditorEvent {
    /// The finished picture as PNG.
    Done(Vec<u8>),
    Cancel,
}

enum Template {
    Loading,
    Ready(Arc<RgbaImage>),
    Failed,
}

enum Fields {
    Caption(Entity<TextareaState>),
    TopAndBottom([Entity<InputState>; 2]),
}

pub struct StickerEditor {
    caption: Caption,
    template: Template,
    fields: Fields,
    preview: Option<(RgbaImage, Arc<RenderImage>)>,
    drawing: Option<Task<()>>,
    _loading: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<StickerEditorEvent> for StickerEditor {}

async fn download(
    client: Arc<dyn gpui_kit::http_client::HttpClient>,
    url: String,
) -> Option<RgbaImage> {
    use futures_util::AsyncReadExt as _;
    let mut response = client.get(&url, ().into(), true).await.ok()?;
    let mut body = Vec::new();
    response.body_mut().read_to_end(&mut body).await.ok()?;
    let picture = image::load_from_memory(&body).ok()?;
    response.status().is_success().then(|| picture.into_rgba8())
}

fn render_image(picture: &RgbaImage) -> Arc<RenderImage> {
    let mut picture = picture.clone();
    for pixel in picture.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![Frame::new(picture)]))
}

/// Without any text the picture shows what could stand there.
fn shown_texts(typed: Vec<String>, examples: Vec<String>) -> Vec<String> {
    match typed.iter().all(String::is_empty) {
        true => examples,
        false => typed,
    }
}

impl StickerEditor {
    pub fn new(
        sticker: &'static Sticker,
        edit: &'static StickerEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (caption, url) = (edit.caption, sticker.template_url(edit));
        let mut subscriptions = Vec::new();
        let fields = match caption {
            Caption::Region { text, .. } => {
                let field = cx.new(|cx| {
                    let mut field = TextareaState::new(window, cx)
                        .rows(CAPTION_ROWS)
                        .placeholder(tr("fun_picker.caption"));
                    field.set_value(text, window, cx);
                    field.select_all(window, cx);
                    field.focus(window, cx);
                    field
                });
                subscriptions.push(cx.subscribe(&field, Self::on_input));
                Fields::Caption(field)
            }
            Caption::TopAndBottom => {
                let names = [
                    tr("fun_picker.caption_top"),
                    tr("fun_picker.caption_bottom"),
                ];
                let lines = names.map(|name| {
                    cx.new(|cx| {
                        InputState::new(window, cx)
                            .placeholder(name)
                            .validate(|text, _| text.chars().count() <= MEME_LINE_LENGTH)
                    })
                });
                lines[0].update(cx, |line, cx| line.focus(window, cx));
                for line in &lines {
                    subscriptions.push(cx.subscribe(line, Self::on_input));
                }
                Fields::TopAndBottom(lines)
            }
        };
        let client = cx.http_client();
        let loading = cx.spawn(async move |this, cx| {
            let template = cx.background_spawn(download(client, url)).await;
            this.update(cx, |this, cx| {
                this.template = match template {
                    Some(template) => Template::Ready(Arc::new(template)),
                    None => Template::Failed,
                };
                this.draw(cx);
                cx.notify();
            })
            .ok();
        });
        cx.on_release(|this, cx| {
            if let Some((_, preview)) = this.preview.take() {
                cx.drop_image(preview, None);
            }
        })
        .detach();
        StickerEditor {
            caption,
            template: Template::Loading,
            fields,
            preview: None,
            drawing: None,
            _loading: loading,
            _subscriptions: subscriptions,
        }
    }

    fn on_input<T: 'static>(&mut self, _: Entity<T>, event: &InputEvent, cx: &mut Context<Self>) {
        match event {
            InputEvent::Change => self.draw(cx),
            // A caption takes Enter as a line break.
            InputEvent::PressEnter { .. } if matches!(self.fields, Fields::TopAndBottom(_)) => {
                self.finish(cx)
            }
            _ => {}
        }
    }

    fn typed(&self, cx: &App) -> Vec<String> {
        match &self.fields {
            // The picture shows where a longer text is cut.
            Fields::Caption(field) => {
                let text = field.read(cx).value();
                let text: String = text.trim().chars().take(CAPTION_LENGTH).collect();
                vec![text]
            }
            Fields::TopAndBottom(lines) => lines
                .iter()
                .map(|line| line.read(cx).value().trim().to_owned())
                .collect(),
        }
    }

    fn examples(&self) -> Vec<String> {
        match self.caption {
            Caption::Region { text, .. } => vec![text.to_owned()],
            Caption::TopAndBottom => {
                vec![
                    tr("fun_picker.caption_top"),
                    tr("fun_picker.caption_bottom"),
                ]
            }
        }
    }

    fn draw(&mut self, cx: &mut Context<Self>) {
        let Template::Ready(template) = &self.template else {
            return;
        };
        let (template, caption) = (template.clone(), self.caption);
        let texts = shown_texts(self.typed(cx), self.examples());
        self.drawing = Some(cx.spawn(async move |this, cx| {
            let (picture, preview) = cx
                .background_spawn(async move {
                    let picture = with_caption(&template, caption, &texts);
                    let preview = render_image(&picture);
                    (picture, preview)
                })
                .await;
            this.update(cx, |this, cx| {
                this.drawing = None;
                if let Some((_, old)) = this.preview.replace((picture, preview)) {
                    cx.drop_image(old, None);
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// The picture shows the typed text by now.
    fn is_ready(&self, cx: &App) -> bool {
        self.preview.is_some()
            && self.drawing.is_none()
            && self.typed(cx).iter().any(|text| !text.is_empty())
    }

    fn cancel(cx: &mut Context<Self>) {
        cx.stop_propagation();
        cx.emit(StickerEditorEvent::Cancel);
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        let Some((picture, _)) = self.preview.as_ref().filter(|_| self.is_ready(cx)) else {
            return;
        };
        let mut png = Vec::new();
        if picture
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .is_ok()
        {
            cx.emit(StickerEditorEvent::Done(png));
        }
    }

    fn picture(&self) -> AnyElement {
        let place = div()
            .w_full()
            .h(px(PICTURE_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .justify_center();
        match (&self.template, &self.preview) {
            (Template::Failed, _) => place
                .text_size(theme::text_label())
                .text_color(theme::text_muted())
                .child(tr("fun_picker.sticker_failed")),
            (_, Some((_, preview))) => place.child(
                img(preview.clone())
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            ),
            _ => place.child(Spinner::new()),
        }
        .into_any_element()
    }
}

impl Render for StickerEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fields = v_flex().gap(px(GAP / 2.));
        let fields = match &self.fields {
            Fields::Caption(field) => fields.child(Textarea::new(field)),
            Fields::TopAndBottom(lines) => fields.children(lines.iter().map(Input::new)),
        };
        v_flex()
            .size_full()
            .gap(px(GAP))
            // Before the popup around it, which would close: with the focus in a field, and on a button.
            .capture_action(cx.listener(|_, _: &Escape, _, cx| Self::cancel(cx)))
            .capture_action(cx.listener(|_, _: &Cancel, _, cx| Self::cancel(cx)))
            .child(
                div()
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_strong())
                    .child(tr("fun_picker.edit_sticker")),
            )
            .child(self.picture())
            .child(fields)
            .child(div().flex_1())
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(GAP))
                    .child(
                        Button::new("sticker-editor-done")
                            .debug_selector(|| "fun-picker/sticker-done".into())
                            .primary()
                            .flex_1()
                            .label(tr("common.done"))
                            .disabled(!self.is_ready(cx))
                            .on_click(cx.listener(|this, _, _, cx| this.finish(cx))),
                    )
                    .child(
                        Button::new("sticker-editor-cancel")
                            .flex_1()
                            .label(tr("common.cancel"))
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(StickerEditorEvent::Cancel)),
                            ),
                    ),
            )
    }
}
