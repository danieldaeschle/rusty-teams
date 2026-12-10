//! The rendered view of a Markdown file in the text viewer.

use std::collections::HashMap;
use std::sync::Arc;

use app_ui_kit::render::{Block, layout_blocks, render_blocks};
use app_ui_kit::spinner::spinner;
use gpui_kit::base::Scrollbar;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Selectable as _, v_flex};
use gpui_kit::*;
use teams_core::{ImageRef, PreviewPart, markdown_preview, preview_image_url};

use super::{DIALOG_WIDTH, LIST_PAD_Y, Line, Phase, TEXT_VIEWER_PREVIEW_TAG, TextViewer};
use crate::backend::Engine;
use crate::demo::demo_markdown_image;
use crate::i18n::tr;
use crate::mermaid::{self, DiagramError, Picture};
use crate::runtime;
use crate::theme;

const PREVIEW_PADDING: f32 = 24.;
/// Rough width taken off a picture's room for the scrollbar and spacing; the width is estimated, not measured.
const PREVIEW_SCROLLBAR_ALLOWANCE: f32 = 24.;
const PREVIEW_ROW_GAP: f32 = 8.;
const PICTURE_MAX_SIDE: u32 = 4096;
const PICTURE_MAX_ALLOC: u64 = 64 * 1024 * 1024;
/// A picture another fetch is still downloading is read again this often, this many times.
const PICTURE_WAIT_TRIES: usize = 5;
const PICTURE_WAIT: std::time::Duration = std::time::Duration::from_millis(200);
const PICTURE_RADIUS: f32 = 6.;
const MAX_PICTURES: usize = 10;
const MAX_DIAGRAMS: usize = 8;

/// Where a Markdown file's pictures come from.
#[derive(Clone)]
pub(super) enum Source {
    /// Demo mode: the one demo picture stands in for every relative `src`.
    Demo,
    Live {
        file_url: String,
        engine: Option<Arc<Engine>>,
    },
}

impl Source {
    /// The URL to fetch for a picture `src`, `None` when this file cannot show it.
    fn image_url(&self, src: &str) -> Option<String> {
        match self {
            Source::Demo => (!src.contains("://")).then(|| src.to_owned()),
            Source::Live { file_url, .. } => preview_image_url(file_url, src),
        }
    }

    async fn fetch(&self, url: &str) -> Option<Vec<u8>> {
        match self {
            Source::Demo => Some(demo_markdown_image()),
            Source::Live { engine, .. } => fetch_picture(engine.as_deref()?, url).await,
        }
    }
}

/// Source of the Markdown file as the preview reads it.
struct PreviewInput {
    text: String,
    source: Source,
    dark: bool,
}

impl PreviewInput {
    fn picture_urls(&self) -> Vec<String> {
        let urls = std::cell::RefCell::new(Vec::<String>::new());
        markdown_preview(&self.text, &|src| {
            let url = self.source.image_url(src)?;
            let mut urls = urls.borrow_mut();
            if !urls.contains(&url) {
                urls.push(url.clone());
            }
            Some(url)
        });
        let mut urls = urls.into_inner();
        urls.truncate(MAX_PICTURES);
        urls
    }

    /// Lays the file out as rows; a picture or diagram that cannot be shown becomes its alt text or an error row.
    fn items(&self, pictures: &HashMap<String, Picture>) -> Vec<Item> {
        let mut items = Vec::new();
        let mut diagrams = 0;
        let parts = markdown_preview(&self.text, &|src| {
            self.source
                .image_url(src)
                .filter(|url| pictures.contains_key(url))
        });
        for part in parts {
            match part {
                PreviewPart::Spans(spans) => {
                    for block in layout_blocks(&spans) {
                        match block {
                            Block::Image { url } => {
                                items.extend(pictures.get(&url).cloned().map(Item::Picture))
                            }
                            block => items.push(Item::Block(block)),
                        }
                    }
                }
                PreviewPart::Mermaid(source) => {
                    diagrams += 1;
                    items.push(Item::Diagram(if diagrams > MAX_DIAGRAMS {
                        Err(DiagramError::Failed)
                    } else {
                        mermaid::render(&source, self.dark)
                    }));
                }
            }
        }
        items
    }
}

/// `None` when the bytes are not an image or exceed the limits, so a crafted file cannot take the memory.
fn decode_picture(bytes: &[u8]) -> Option<Picture> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(PICTURE_MAX_SIDE);
    limits.max_image_height = Some(PICTURE_MAX_SIDE);
    limits.max_alloc = Some(PICTURE_MAX_ALLOC);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let mut decoded = reader.decode().ok()?;
    // Same size limits as diagrams, never enlarged.
    let scale = mermaid::raster_scale(decoded.width() as f32, decoded.height() as f32, 1.);
    if scale < 1. {
        decoded = decoded.resize(
            (decoded.width() as f32 * scale) as u32,
            u32::MAX,
            image::imageops::FilterType::Triangle,
        );
    }
    let mut pixels = decoded.into_rgba8();
    let (width, height) = pixels.dimensions();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(Picture {
        image: Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])),
        width: width as f32,
        height: height as f32,
    })
}

async fn fetch_picture(engine: &Engine, url: &str) -> Option<Vec<u8>> {
    let image = ImageRef {
        id: url.to_owned(),
        url: url.to_owned(),
        width: None,
        height: None,
        alt: None,
    };
    engine.fetch_image(&image).await.ok()?;
    // shortcut: waits ~1 s for a download another view started, then gives up; upgrade to an event wait if it matters.
    for _ in 0..PICTURE_WAIT_TRIES {
        if let Some(stored) = engine.image(url) {
            return Some(stored.bytes);
        }
        tokio::time::sleep(PICTURE_WAIT).await;
    }
    None
}

enum Item {
    Block(Block),
    Picture(Picture),
    Diagram(Result<Picture, DiagramError>),
}

enum Content {
    Off,
    Loading,
    Ready(Vec<Item>),
}

/// The viewer's Markdown state: whether it applies, whether it shows, and the rendered rows.
pub(super) struct MarkdownPreview {
    /// A Markdown file, which can also be shown rendered.
    pub(super) enabled: bool,
    pub(super) showing: bool,
    pub(super) source: Source,
    /// Kept when the source is shown again, so switching back does not rebuild it.
    content: Content,
    /// The theme the diagrams were drawn for.
    dark: bool,
    list: ListState,
    abort: Option<tokio::task::AbortHandle>,
    task: Option<Task<()>>,
}

impl MarkdownPreview {
    pub(super) fn new() -> Self {
        MarkdownPreview {
            enabled: false,
            showing: false,
            source: Source::Live {
                file_url: String::new(),
                engine: None,
            },
            content: Content::Off,
            dark: false,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            abort: None,
            task: None,
        }
    }

    pub(super) fn abort(&self) -> Option<&tokio::task::AbortHandle> {
        self.abort.as_ref()
    }

    /// Shows the rendered file; the render starts on the first call, and again only when the
    /// theme changed since.
    pub(super) fn show(
        &mut self,
        file_text: impl FnOnce() -> String,
        cx: &mut Context<TextViewer>,
    ) {
        self.showing = true;
        let dark = app_base::theme::palette().shade.is_dark();
        if matches!(self.content, Content::Off) || dark != self.dark {
            if let Some(abort) = self.abort.take() {
                abort.abort();
            }
            let input = PreviewInput {
                text: file_text(),
                source: self.source.clone(),
                dark,
            };
            self.start(input, cx);
        }
    }

    fn start(&mut self, input: PreviewInput, cx: &mut Context<TextViewer>) {
        self.content = Content::Loading;
        self.dark = input.dark;
        let input = Arc::new(input);
        let wanted = input.clone();
        let (fetched, abort) = runtime::spawn_abortable(async move {
            let mut pictures = HashMap::new();
            for url in wanted.picture_urls() {
                let bytes = wanted.source.fetch(&url).await;
                if let Some(picture) = bytes.as_deref().and_then(decode_picture) {
                    pictures.insert(url, picture);
                }
            }
            pictures
        });
        self.abort = Some(abort);
        self.task = Some(cx.spawn(async move |this, cx| {
            let pictures = fetched.await.unwrap_or_default();
            let items = cx
                .background_spawn(async move { input.items(&pictures) })
                .await;
            this.update(cx, |this, cx| {
                this.preview.list.reset(items.len());
                this.preview.content = Content::Ready(items);
                cx.notify();
            })
            .ok();
        }));
    }

    /// The body while the preview shows.
    pub(super) fn body(&self, window: &Window, cx: &mut Context<TextViewer>) -> AnyElement {
        if matches!(self.content, Content::Loading) {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(spinner(24.))
                .into_any_element();
        }
        let available = (f32::from(window.viewport_size().width).min(DIALOG_WIDTH)
            - 2. * PREVIEW_PADDING
            - PREVIEW_SCROLLBAR_ALLOWANCE)
            .max(0.);
        div()
            .relative()
            .size_full()
            .child(
                list(
                    self.list.clone(),
                    cx.processor(
                        move |this, index: usize, _, cx| match &this.preview.content {
                            Content::Ready(items) if index < items.len() => {
                                preview_row(&items[index], index, available, cx)
                            }
                            _ => div().into_any_element(),
                        },
                    ),
                )
                .size_full()
                .py(px(LIST_PAD_Y)),
            )
            .child(Scrollbar::vertical(&self.list))
            .into_any_element()
    }
}

impl Line {
    /// The file as it was, joined from its lines. Uses `raw` when present: `text` has tabs
    /// expanded and bidi controls replaced.
    pub(super) fn file_text(lines: &[Line]) -> String {
        lines
            .iter()
            .map(|line| line.raw.as_ref().unwrap_or(&line.text).as_ref())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// The header button that switches a Markdown file between source and preview.
pub(super) struct PreviewToggle {
    pub(super) viewer: Entity<TextViewer>,
}

impl Render for PreviewToggle {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewer = self.viewer.clone();
        let (ready, active) = {
            let state = viewer.read(cx);
            (
                matches!(state.phase, Phase::Ready(_)),
                state.preview.showing,
            )
        };
        div().children(ready.then(|| {
            Button::new("text-viewer-preview")
                .debug_selector(|| TEXT_VIEWER_PREVIEW_TAG.into())
                .ghost()
                .selected(active)
                .label(tr("text_viewer.preview"))
                .on_click(move |_, _, cx| viewer.update(cx, |viewer, cx| viewer.toggle_preview(cx)))
        }))
    }
}

/// `shown` at its natural size, shrunk to `available` wide when it is wider; never enlarged.
fn draw_picture(shown: &Picture, available: f32, id: String) -> AnyElement {
    let scale = (available / shown.width).min(1.);
    img(ImageSource::Render(shown.image.clone()))
        .id(ElementId::Name(id.into()))
        .flex_none()
        .w(px(shown.width * scale))
        .h(px(shown.height * scale))
        .rounded(px(PICTURE_RADIUS))
        .into_any_element()
}

fn diagram_failure(error: &DiagramError) -> AnyElement {
    let detail = match error {
        DiagramError::Refused(detail) if !detail.is_empty() => Some(detail),
        _ => None,
    };
    v_flex()
        .w_full()
        .gap(px(4.))
        .p(px(12.))
        .rounded(px(6.))
        .bg(theme::surface_raised())
        .child(
            div()
                .text_size(px(13.))
                .text_color(theme::text_soft())
                .child(tr("text_viewer.diagram_failed")),
        )
        .children(detail.map(|detail| {
            div()
                .text_size(px(12.))
                .text_color(theme::text_muted())
                .child(detail.clone())
        }))
        .into_any_element()
}

fn preview_row(item: &Item, index: usize, available: f32, cx: &App) -> AnyElement {
    let id = format!("text-viewer-preview-{index}");
    let content = match item {
        Item::Block(block) => render_blocks(std::slice::from_ref(block), &id, false, cx),
        Item::Picture(shown) | Item::Diagram(Ok(shown)) => draw_picture(shown, available, id),
        Item::Diagram(Err(error)) => diagram_failure(error),
    };
    div()
        .w_full()
        .px(px(PREVIEW_PADDING))
        .pb(px(PREVIEW_ROW_GAP))
        .text_size(px(14.))
        .text_color(theme::text())
        .child(content)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{Item, MAX_PICTURES, PICTURE_MAX_SIDE, PreviewInput, Source, decode_picture};

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut png = Vec::new();
        image::RgbaImage::new(width, height)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        png
    }

    #[test]
    fn pictures_are_refused_over_the_limit_and_shrunk_to_the_shared_limits() {
        assert!(decode_picture(b"not an image").is_none());
        assert!(decode_picture(&png(PICTURE_MAX_SIDE + 1, 1)).is_none());
        let size = |w, h| {
            let picture = decode_picture(&png(w, h)).unwrap();
            (picture.width, picture.height)
        };
        assert_eq!(size(3000, 300), (2200., 220.));
        assert_eq!(size(50, 20), (50., 20.));
        assert_eq!(size(500, 3000), (500., 3000.));
        let (w, h) = size(2200, 3000);
        assert!(w < 2200. && w * h <= 4e6, "{w} x {h}");
    }

    #[test]
    fn only_the_first_pictures_are_listed() {
        let text = (0..MAX_PICTURES + 5)
            .map(|n| format!("![a](p{n}.png)\n\n"))
            .collect::<String>();
        let input = PreviewInput {
            text,
            source: Source::Demo,
            dark: false,
        };
        assert_eq!(input.picture_urls().len(), MAX_PICTURES);
    }

    #[test]
    fn the_preview_lists_the_demo_picture_and_keeps_alt_text_for_a_missing_one() {
        let input = PreviewInput {
            text: "# T\n\n![alt one](a.png)\n\n![alt two](https://x.example/b.png)\n".to_owned(),
            source: Source::Demo,
            dark: false,
        };
        assert_eq!(input.picture_urls(), ["a.png"]);
        // Nothing fetched: both pictures turn into their alt text.
        let items = input.items(&Default::default());
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|item| matches!(item, Item::Block(_))));
    }
}
