use crate::i18n::{tr, tr_shortcut, tr_with};
use crate::views::image_memory::{bounded, cached_image, preview, trim_later};
use app_ui_kit::spoken::{read_news, read_text};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::base::POPUP_PRIORITY;
use gpui_kit::component::button::Button;
use gpui_kit::component::{h_flex, menu::PopupMenu, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use image::{Frame, ImageReader};
use teams_core::ImageRef;

mod picture_file;

use self::picture_file::OpenFile;
pub use self::picture_file::{PERSONAL_PICTURE_FOLDER, PICTURE_FOLDER, remove_opened_pictures};
use super::avatar::person_avatar;
use super::image_menu::{ImageMenuActions, fill_image_menu, tell};
use super::shortcuts::{ZoomIn, ZoomOut, ZoomReset};
use super::widgets::symbol;
use super::window_drag::moves_window;
use crate::app_state::AppState;
use crate::data::{Directory, ImageEntry};
use crate::downloads;
use crate::image_clipboard::ClipboardImage;
use crate::image_view_gallery::{GalleryItem, ViewerRequest};
use crate::image_view_math::{
    MAX_ZOOM, Pair, View, clamp_pan, clamp_scale, counter_label, display_size, fit_scale,
    image_origin, next_rotation, percent_label, pinch_scale, rotated_size, step_index, step_scale,
    thumbnail_window, toggle_target, wheel_scale, zoom_at,
};
use crate::theme;
use crate::views::title_bar::TRAFFIC_LIGHTS_INSET;
use crate::window_corners::WindowCorners as _;

pub(super) const HEADER_HEIGHT: f32 = 52.;
const IMAGE_VIEWER_BUTTONS_TAG: &str = "image-viewer/buttons";
const FOOTER_HEIGHT: f32 = 120.;
pub(super) const BUTTON_SIZE: f32 = 36.;
pub(super) const BUTTON_RADIUS: f32 = 8.;
const BUTTON_ICON_SIZE: f32 = 20.;
const NAV_ICON_SIZE: f32 = 24.;
const ZOOM_LABEL_WIDTH: f32 = 52.;
const NAV_SIZE: f32 = 44.;
const NAV_MARGIN: f32 = 16.;
const AVATAR_SIZE: f32 = 32.;
pub(super) const SIDE_PADDING: f32 = 16.;
const THUMBNAIL_SIZE: f32 = 48.;
const THUMBNAIL_GAP: f32 = 8.;
const THUMBNAIL_RADIUS: f32 = 6.;
const THUMBNAIL_BORDER: f32 = 2.;
const CAPTION_MAX_WIDTH: f32 = 720.;
const CAPTION_HEIGHT: f32 = 22.;
const STATUS_HEIGHT: f32 = 18.;
const STRIP_HEIGHT: f32 = THUMBNAIL_SIZE + 2. * THUMBNAIL_BORDER;
const WHEEL_LINE_HEIGHT: f32 = 20.;
pub(super) const BACKDROP: u32 = 0x080809fc;
pub(super) const DISABLED_OPACITY: f32 = 0.35;
const NOTICE_DURATION: Duration = Duration::from_secs(2);

const IMAGE_VIEWER_BROWSER_TAG: &str = "image-viewer/refusal/open";
const IMAGE_VIEWER_DOWNLOAD_TAG: &str = "image-viewer/refusal/download";

pub enum ImageViewerEvent {
    Close,
}

struct RotatedImage {
    url: String,
    quarter_turns: u8,
    render: Arc<RenderImage>,
}

/// The file last drawn for the picture at `index`, to notice when its full-size view replaces the inline one.
struct Shown {
    index: usize,
    key: String,
    size: Option<(u32, u32)>,
}

#[derive(Clone, Copy)]
struct Layout {
    stage: Pair,
    source: Pair,
    fit: f32,
    scale: f32,
    pan: Pair,
}

struct ViewerContextMenu {
    popup: Entity<PopupMenu>,
    position: Point<Pixels>,
    _dismissed: Subscription,
}

pub struct ImageViewer {
    app: Entity<AppState>,
    conversation_id: String,
    conversation_title: String,
    items: Vec<GalleryItem>,
    /// Per item, the full-resolution view fetched when it is opened; messages carry a compressed one.
    full_sizes: Vec<Option<ImageRef>>,
    /// Set when the only item is a picture file, whose full size does not come from the image cache.
    file: Option<OpenFile>,
    index: usize,
    scale: Option<f32>,
    pan: Pair,
    quarter_turns: u8,
    rotated: Option<RotatedImage>,
    shown: Option<Shown>,
    entered_fullscreen: bool,
    /// The window draws its content under the macOS traffic lights (a transparent title bar).
    under_traffic_lights: bool,
    drag_from: Option<Point<Pixels>>,
    context_menu: Option<ViewerContextMenu>,
    notice: Option<String>,
    notice_serial: u64,
    focus_handle: FocusHandle,
    _observation: Subscription,
}

impl EventEmitter<ImageViewerEvent> for ImageViewer {}

fn decode(path: &Path) -> Option<image::DynamicImage> {
    ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()
}

fn rotate_decoded(decoded: image::DynamicImage, quarter_turns: u8) -> image::DynamicImage {
    match quarter_turns {
        1 => decoded.rotate90(),
        2 => decoded.rotate180(),
        3 => decoded.rotate270(),
        _ => decoded,
    }
}

fn rotated_render(path: &Path, quarter_turns: u8) -> Option<RenderImage> {
    let mut pixels = rotate_decoded(decode(path)?, quarter_turns).to_rgba8();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(RenderImage::new(vec![Frame::new(pixels)]))
}

fn rotated_png(path: &Path, quarter_turns: u8) -> Option<Vec<u8>> {
    let rotated = rotate_decoded(decode(path)?, quarter_turns);
    let mut bytes = Vec::new();
    rotated
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .ok()?;
    Some(bytes)
}

fn clipboard_image(path: &Path, quarter_turns: u8) -> Option<ClipboardImage> {
    let bytes = if quarter_turns != 0 {
        rotated_png(path, quarter_turns)?
    } else {
        std::fs::read(path).ok()?
    };
    ClipboardImage::from_bytes(&bytes)
}

pub(super) fn suggested_name(path: &Path, rotated: bool) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".to_owned());
    if rotated {
        return Path::new(&name)
            .with_extension("png")
            .to_string_lossy()
            .into_owned();
    }
    if path.extension().is_some() {
        return name;
    }
    let extension = std::fs::read(path)
        .ok()
        .and_then(|bytes| image::guess_format(&bytes).ok())
        .and_then(|format| format.extensions_str().first().copied())
        .unwrap_or("png");
    format!("{name}.{extension}")
}

pub(super) fn write_image(source: &Path, target: &Path, quarter_turns: u8) -> std::io::Result<()> {
    if quarter_turns == 0 {
        std::fs::copy(source, target)?;
    } else {
        let bytes = rotated_png(source, quarter_turns)
            .ok_or_else(|| std::io::Error::other("rotation failed"))?;
        std::fs::write(target, bytes)?;
    }
    downloads::mark_download(target, None);
    Ok(())
}

/// Left padding of the header: on macOS it clears the traffic lights, which go away in full screen.
pub(super) fn header_left_padding(under_traffic_lights: bool, fullscreen: bool) -> f32 {
    if under_traffic_lights && !fullscreen {
        TRAFFIC_LIGHTS_INSET
    } else {
        SIDE_PADDING
    }
}

pub(super) fn control_button(
    id: &'static str,
    glyph: &'static str,
    tooltip: impl Into<SharedString>,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let tooltip: SharedString = tooltip.into();
    div()
        .id(id)
        .size(px(BUTTON_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(BUTTON_RADIUS))
        .text_color(white())
        .when(enabled, |button| {
            button
                .cursor_pointer()
                .hover(|button| button.bg(white().opacity(0.12)))
        })
        .when(!enabled, |button| button.opacity(DISABLED_OPACITY))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .child(symbol(glyph, BUTTON_ICON_SIZE, white()))
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            if enabled {
                on_click(event, window, cx);
            }
        })
}

pub(super) fn sender_heading(
    directory: &Directory,
    sender_id: Option<&str>,
    author: String,
    subtitle: String,
) -> Div {
    h_flex()
        .flex_1()
        .min_w_0()
        .gap(px(10.))
        .items_center()
        .child(div().size(px(AVATAR_SIZE)).flex_none().child(person_avatar(
            directory,
            sender_id,
            &author,
            AVATAR_SIZE,
        )))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(theme::text_body())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(white())
                        .child(author),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(theme::text_small())
                        .text_color(white().opacity(0.6))
                        .child(subtitle),
                ),
        )
}

impl ImageViewer {
    /// `under_traffic_lights`: the window has a transparent title bar, so on macOS its
    /// traffic lights sit on top of the viewer's top left corner.
    pub fn new(
        app: Entity<AppState>,
        request: ViewerRequest,
        under_traffic_lights: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let observation = cx.observe(&app, |_, _, cx| cx.notify());
        let file = request.file.map(|file| OpenFile::open(file, &app, cx));
        let mut viewer = ImageViewer {
            file,
            app,
            conversation_id: request.conversation_id,
            conversation_title: request.conversation_title,
            index: request.index.min(request.items.len().saturating_sub(1)),
            full_sizes: request
                .items
                .iter()
                .map(|item| item.image.full_size())
                .collect(),
            items: request.items,
            scale: None,
            pan: (0., 0.),
            quarter_turns: 0,
            rotated: None,
            shown: None,
            entered_fullscreen: false,
            under_traffic_lights: cfg!(target_os = "macos") && under_traffic_lights,
            drag_from: None,
            context_menu: None,
            notice: None,
            notice_serial: 0,
            focus_handle,
            _observation: observation,
        };
        // Also runs when the whole window closes, unlike `on_release_in`.
        cx.on_release(|_, cx| trim_later(cx)).detach();
        cx.on_release_in(window, |this, window, _| {
            this.release_rotated(window);
            if this.entered_fullscreen && window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        })
        .detach();
        viewer.preload(window, cx);
        viewer
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn disarm_fullscreen(&mut self) {
        self.entered_fullscreen = false;
    }

    fn preload(&mut self, window: &Window, cx: &mut Context<Self>) {
        let last_index = self.items.len().saturating_sub(1);
        let visible = thumbnail_window(
            self.index,
            self.items.len(),
            Self::thumbnail_capacity(window),
        );
        let first = visible.start.min(self.index.saturating_sub(1));
        let last = visible
            .end
            .saturating_sub(1)
            .max((self.index + 1).min(last_index));
        let directory = &self.app.read(cx).directory;
        let full_size = self.full_sizes.get(self.index).cloned().flatten();
        let missing: Vec<_> = self
            .items
            .get(first..=last)
            .unwrap_or_default()
            .iter()
            .map(|item| item.image.clone())
            .chain(full_size)
            // A file without a thumbnail has no url here.
            .filter(|image| !image.url.is_empty() && directory.image(&image.url).is_none())
            .collect();
        if !missing.is_empty() {
            self.app
                .update(cx, |state, cx| state.request_images(missing, cx));
        }
    }

    fn thumbnail_capacity(window: &Window) -> usize {
        let width = f32::from(window.viewport_size().width);
        ((width - 2. * SIDE_PADDING) / (THUMBNAIL_SIZE + 2. * THUMBNAIL_BORDER + THUMBNAIL_GAP))
            .floor()
            .max(1.) as usize
    }

    fn release_rotated(&mut self, window: &mut Window) {
        if let Some(rotated) = self.rotated.take() {
            window.drop_image(rotated.render).ok();
        }
    }

    fn toggle_fullscreen(&mut self, window: &mut Window) {
        self.entered_fullscreen = !window.is_fullscreen();
        window.toggle_fullscreen();
    }

    fn current(&self) -> Option<&GalleryItem> {
        self.items.get(self.index)
    }

    fn current_failed(&self, cx: &App) -> bool {
        self.current()
            .is_some_and(|item| self.app.read(cx).directory.image_failed(&item.image.url))
    }

    /// What is drawn for the current picture, with its key: the full-size view once downloaded, until then the inline one.
    fn shown_entry<'a>(&'a self, cx: &'a App) -> Option<(&'a str, &'a ImageEntry)> {
        let item = self.current()?;
        if let Some(file) = &self.file {
            if file.refusal().is_some() {
                return None;
            }
            if let Some(shown) = file.shown() {
                return Some(shown);
            }
        }
        let directory = &self.app.read(cx).directory;
        let cached = |image: &'a ImageRef| Some((image.url.as_str(), directory.image(&image.url)?));
        self.full_sizes
            .get(self.index)
            .and_then(Option::as_ref)
            .and_then(cached)
            .or_else(|| cached(&item.image))
    }

    fn current_path(&self, cx: &App) -> Option<PathBuf> {
        Some(self.shown_entry(cx)?.1.path.clone())
    }

    /// The file to hand out: a picture file as it was downloaded, not the copy turned upright.
    fn original_path(&self, cx: &App) -> Option<PathBuf> {
        let original = self.file.as_ref().and_then(OpenFile::original);
        original.map_or_else(|| self.current_path(cx), |path| Some(path.to_path_buf()))
    }

    /// Only the thumbnail of the picture file is there yet.
    fn file_loading(&self) -> bool {
        self.file.as_ref().is_some_and(OpenFile::loading)
    }

    /// Why the picture can't be copied or saved right now.
    fn not_ready(&self) -> Option<String> {
        if self.file_loading() {
            Some(tr("image_viewer.loading"))
        } else if self.rotation_pending() {
            Some(tr("image_viewer.rotating"))
        } else {
            None
        }
    }

    /// Keeps the zoom and rotation when the full-size view replaces the inline one under them.
    fn follow_full_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((key, size)) = self
            .shown_entry(cx)
            .map(|(key, entry)| (key.to_owned(), entry.size))
        else {
            self.shown = None;
            return;
        };
        let previous = self.shown.replace(Shown {
            index: self.index,
            key: key.clone(),
            size,
        });
        let Some(previous) = previous.filter(|shown| shown.index == self.index && shown.key != key)
        else {
            return;
        };
        let widths = previous
            .size
            .zip(size)
            .map(|(before, after)| (before.0, after.0));
        if let (Some(scale), Some((before, after))) = (self.scale, widths)
            && after > 0
        {
            self.scale = Some(scale * before as f32 / after as f32);
        }
        if self.quarter_turns != 0
            && let Some(path) = self.current_path(cx)
        {
            self.start_rotation(path, window, cx);
        }
    }

    fn stage_size(window: &Window) -> Pair {
        let viewport = window.viewport_size();
        (
            f32::from(viewport.width).max(1.),
            (f32::from(viewport.height) - HEADER_HEIGHT - FOOTER_HEIGHT).max(1.),
        )
    }

    fn layout(&self, window: &Window, cx: &App) -> Option<Layout> {
        let item = self.current()?;
        let (_, entry) = self.shown_entry(cx)?;
        let stage = Self::stage_size(window);
        let declared = item.image.width.zip(item.image.height);
        let source = entry
            .size
            .or(declared)
            .map_or(stage, |(width, height)| (width as f32, height as f32));
        let source = rotated_size(source, self.quarter_turns);
        let fit = fit_scale(source, stage);
        let scale = self.scale.map_or(fit, |scale| clamp_scale(scale, fit));
        let pan = clamp_pan(self.pan, display_size(source, scale), stage);
        Some(Layout {
            stage,
            source,
            fit,
            scale,
            pan,
        })
    }

    fn anchor_of(position: Point<Pixels>, window: &Window) -> Pair {
        let stage = Self::stage_size(window);
        (
            f32::from(position.x) - stage.0 / 2.,
            f32::from(position.y) - HEADER_HEIGHT - stage.1 / 2.,
        )
    }

    fn zoom_to(&mut self, wanted: f32, anchor: Pair, window: &Window, cx: &mut Context<Self>) {
        let Some(layout) = self.layout(window, cx) else {
            return;
        };
        let view = zoom_at(
            View {
                scale: layout.scale,
                pan: layout.pan,
            },
            wanted,
            anchor,
            layout.source,
            layout.stage,
        );
        self.scale = (view.scale > layout.fit).then_some(view.scale);
        self.pan = view.pan;
        cx.notify();
    }

    fn zoom_step(&mut self, direction: i32, window: &Window, cx: &mut Context<Self>) {
        let Some(layout) = self.layout(window, cx) else {
            return;
        };
        self.zoom_to(step_scale(layout.scale, direction), (0., 0.), window, cx);
    }

    fn zoom_fit(&mut self, cx: &mut Context<Self>) {
        self.scale = None;
        self.pan = (0., 0.);
        cx.notify();
    }

    fn toggle_zoom(&mut self, position: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let Some(layout) = self.layout(window, cx) else {
            return;
        };
        let target = toggle_target(layout.scale, layout.fit);
        self.zoom_to(target, Self::anchor_of(position, window), window, cx);
    }

    fn on_wheel(&mut self, event: &ScrollWheelEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = self.layout(window, cx) else {
            return;
        };
        let top = f32::from(event.position.y);
        if top < HEADER_HEIGHT || top > HEADER_HEIGHT + layout.stage.1 {
            return;
        }
        let delta = event.delta.pixel_delta(px(WHEEL_LINE_HEIGHT)).y.into();
        let anchor = Self::anchor_of(event.position, window);
        self.zoom_to(wheel_scale(layout.scale, delta), anchor, window, cx);
        cx.stop_propagation();
    }

    fn on_pinch(&mut self, event: &PinchEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if self.context_menu.is_some() || event.delta == 0. {
            return;
        }
        let Some(layout) = self.layout(window, cx) else {
            return;
        };
        let anchor = Self::anchor_of(event.position, window);
        self.zoom_to(pinch_scale(layout.scale, event.delta), anchor, window, cx);
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(last) = self.drag_from else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag_from = None;
            return;
        }
        let Some(layout) = self.layout(window, cx) else {
            return;
        };
        let moved = (
            layout.pan.0 + f32::from(event.position.x - last.x),
            layout.pan.1 + f32::from(event.position.y - last.y),
        );
        self.pan = clamp_pan(
            moved,
            display_size(layout.source, layout.scale),
            layout.stage,
        );
        self.drag_from = Some(event.position);
        cx.notify();
    }

    fn end_drag(&mut self, cx: &mut Context<Self>) {
        if self.drag_from.take().is_some() {
            cx.notify();
        }
    }

    fn jump(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index == self.index || index >= self.items.len() {
            return;
        }
        self.index = index;
        self.scale = None;
        self.pan = (0., 0.);
        self.quarter_turns = 0;
        self.release_rotated(window);
        self.drag_from = None;
        self.preload(window, cx);
        cx.notify();
    }

    fn go(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.jump(step_index(self.index, self.items.len(), delta), window, cx);
    }

    fn rotate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.current_path(cx) else {
            return;
        };
        self.quarter_turns = next_rotation(self.quarter_turns);
        self.scale = None;
        self.pan = (0., 0.);
        self.release_rotated(window);
        if self.quarter_turns != 0 {
            self.start_rotation(path, window, cx);
        }
        cx.notify();
    }

    /// Turns the file at `path` by the current rotation; the previous rotated picture stays until this one is ready.
    fn start_rotation(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.current() else {
            return;
        };
        let url = item.image.url.clone();
        let quarter_turns = self.quarter_turns;
        cx.spawn_in(window, async move |this, cx| {
            let source = path.clone();
            let rotated = cx
                .background_spawn(async move { rotated_render(&source, quarter_turns) })
                .await;
            this.update_in(cx, |this, window, cx| {
                let still_current = this.quarter_turns == quarter_turns
                    && this.current().is_some_and(|item| item.image.url == url)
                    && this.current_path(cx).as_ref() == Some(&path);
                if !still_current {
                    return;
                }
                match rotated {
                    Some(render) => {
                        this.release_rotated(window);
                        this.rotated = Some(RotatedImage {
                            url,
                            quarter_turns,
                            render: Arc::new(render),
                        });
                    }
                    None => {
                        this.quarter_turns = 0;
                        this.show_notice(tr("image_viewer.rotate_failed"), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn show_notice(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        self.notice_serial += 1;
        let serial = self.notice_serial;
        self.notice = Some(text.into());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_DURATION).await;
            this.update(cx, |this, cx| {
                if this.notice_serial == serial {
                    this.notice = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn rotated_render(&self) -> Option<&Arc<RenderImage>> {
        let url = &self.current()?.image.url;
        self.rotated
            .as_ref()
            .filter(|rotated| rotated.url == *url && rotated.quarter_turns == self.quarter_turns)
            .map(|rotated| &rotated.render)
    }

    fn rotation_pending(&self) -> bool {
        self.quarter_turns != 0 && self.rotated_render().is_none()
    }

    fn copy_image(&mut self, cx: &mut Context<Self>) {
        if app_ui_kit::copy_guard::refused(cx) {
            return;
        }
        let Some(path) = self.current_path(cx) else {
            return;
        };
        if let Some(reason) = self.not_ready() {
            self.show_notice(reason, cx);
            return;
        }
        let quarter_turns = self.quarter_turns;
        cx.spawn(async move |this, cx| {
            let fallback = path.clone();
            let item = cx
                .background_spawn(async move { clipboard_image(&path, quarter_turns) })
                .await;
            this.update(cx, |this, cx| match item {
                Some(image) => {
                    image.write(cx);
                    this.show_notice(tr("image_viewer.image_copied"), cx);
                }
                None => {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        fallback.display().to_string(),
                    ));
                    this.show_notice(tr("image_viewer.path_copied"), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn save_as(&mut self, cx: &mut Context<Self>) {
        let quarter_turns = self.quarter_turns;
        let source = if quarter_turns == 0 {
            self.original_path(cx)
        } else {
            self.current_path(cx)
        };
        let Some(source) = source else {
            return;
        };
        if let Some(reason) = self.not_ready() {
            self.show_notice(reason, cx);
            return;
        }
        // The viewer may be closed while the save dialog is still open.
        let folder = self.file.as_ref().and_then(OpenFile::folder);
        cx.spawn(async move |this, cx| {
            let name_source = source.clone();
            let name = cx
                .background_spawn(async move { suggested_name(&name_source, quarter_turns != 0) })
                .await;
            let Ok(receiver) = this.update(cx, |_, cx| {
                cx.prompt_for_new_path(&downloads::downloads_directory(), Some(&name))
            }) else {
                return;
            };
            let Ok(Ok(Some(target))) = receiver.await else {
                return;
            };
            let written = cx
                .background_spawn(async move {
                    write_image(&source, &target, quarter_turns).map(|_| target)
                })
                .await;
            drop(folder);
            if written.is_err() && this.upgrade().is_none() {
                cx.update(|cx| tell(tr("image_viewer.save_failed"), cx));
                return;
            }
            this.update(cx, |this, cx| match written {
                Ok(target) => {
                    let name = target
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    this.show_notice(tr_with("image_viewer.saved", &[("name", &name)]), cx)
                }
                Err(_) => this.show_notice(tr("image_viewer.save_failed"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn forward(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.current() else {
            return;
        };
        let message_key = item.message_key.clone();
        if self.app.read(cx).mode.read_only {
            self.show_notice(tr("image_viewer.forward_read_only"), cx);
            return;
        }
        let conversation_id = self.conversation_id.clone();
        self.app.update(cx, |state, cx| {
            state.request_forward(&conversation_id, &message_key, cx)
        });
    }

    fn open_externally(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.original_path(cx) else {
            return;
        };
        if self.file_loading() {
            self.show_notice(tr("image_viewer.loading"), cx);
            return;
        }
        if let Some(file) = &self.file {
            file.keep_on_disk();
        }
        cx.open_with_system(&path);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.context_menu.is_some() {
            cx.stop_propagation();
            return;
        }
        let command = event.keystroke.modifiers.secondary();
        match (reading_key(&event.keystroke.key), command) {
            ("escape", _) => {
                // the call window also listens to escape, it must only close the viewer
                cx.stop_propagation();
                cx.emit(ImageViewerEvent::Close);
            }
            ("left", false) => self.go(-1, window, cx),
            ("right", false) => self.go(1, window, cx),
            ("r", false) => self.rotate(window, cx),
            ("f11", _) => self.toggle_fullscreen(window),
            ("=" | "+", true) => self.zoom_step(1, window, cx),
            ("-", true) => self.zoom_step(-1, window, cx),
            ("0", true) => self.zoom_fit(cx),
            ("c", true) => self.copy_image(cx),
            ("s", true) => self.save_as(cx),
            _ => {}
        }
        cx.stop_propagation();
    }

    fn header(
        &self,
        layout: Option<Layout>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let item = self.current();
        let author = item.map(|item| item.author.clone()).unwrap_or_default();
        let subtitle = item
            .map(|item| match item.time.as_str() {
                "" => self.conversation_title.clone(),
                time => format!("{time} \u{b7} {}", self.conversation_title),
            })
            .unwrap_or_default();
        let sender_id = item.and_then(|item| item.sender_id.clone());
        let can_zoom_out = layout.is_some_and(|layout| layout.scale > layout.fit);
        let can_zoom_in = layout.is_some_and(|layout| layout.scale < MAX_ZOOM);
        let zoom_label = layout
            .map(|layout| percent_label(layout.scale))
            .unwrap_or_default();
        let loaded = layout.is_some();
        let complete = loaded && !self.file_loading();
        let has_message = item.is_some_and(|item| !item.message_key.is_empty());
        h_flex()
            .id("viewer-header")
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(HEADER_HEIGHT))
            .map(|header| {
                let lights = header_left_padding(self.under_traffic_lights, window.is_fullscreen());
                // The traffic lights stay on the left in every language.
                if mirrored() {
                    header.pr(px(lights)).pl(px(SIDE_PADDING))
                } else {
                    header.pl(px(lights)).pr(px(SIDE_PADDING))
                }
            })
            .gap(px(12.))
            .items_center()
            .child(sender_heading(
                &self.app.read(cx).directory,
                sender_id.as_deref(),
                author,
                subtitle,
            ))
            .child(
                h_flex()
                    .debug_selector(|| IMAGE_VIEWER_BUTTONS_TAG.into())
                    .flex_none()
                    .occlude()
                    .gap(px(2.))
                    .items_center()
                    .child(control_button(
                        "viewer-zoom-out",
                        "zoom_out",
                        tr_shortcut("image_viewer.zoom_out"),
                        can_zoom_out,
                        cx.listener(|this, _, window, cx| this.zoom_step(-1, window, cx)),
                    ))
                    .child(
                        div()
                            .w(px(ZOOM_LABEL_WIDTH))
                            .flex_none()
                            .text_center()
                            .text_size(theme::text_small())
                            .text_color(white().opacity(0.8))
                            .child(zoom_label),
                    )
                    .child(control_button(
                        "viewer-zoom-in",
                        "zoom_in",
                        tr_shortcut("image_viewer.zoom_in"),
                        can_zoom_in,
                        cx.listener(|this, _, window, cx| this.zoom_step(1, window, cx)),
                    ))
                    .child(control_button(
                        "viewer-rotate",
                        "rotate_right",
                        tr("image_viewer.rotate"),
                        loaded,
                        cx.listener(|this, _, window, cx| this.rotate(window, cx)),
                    ))
                    .child(control_button(
                        "viewer-copy",
                        "content_copy",
                        tr_shortcut("image_viewer.copy_image"),
                        complete,
                        cx.listener(|this, _, _, cx| this.copy_image(cx)),
                    ))
                    .child(control_button(
                        "viewer-save",
                        "download",
                        tr_shortcut("image_viewer.save_as"),
                        complete,
                        cx.listener(|this, _, _, cx| this.save_as(cx)),
                    ))
                    .when(has_message, |buttons| {
                        buttons.child(control_button(
                            "viewer-forward",
                            "forward",
                            tr("image_viewer.forward"),
                            true,
                            cx.listener(|this, _, _, cx| this.forward(cx)),
                        ))
                    })
                    .child(control_button(
                        "viewer-fullscreen",
                        "fullscreen",
                        tr("video_viewer.full_screen"),
                        true,
                        cx.listener(|this, _, window, _| this.toggle_fullscreen(window)),
                    ))
                    .child(control_button(
                        "viewer-open",
                        "open_in_new",
                        tr("image_viewer.open_photos"),
                        complete,
                        cx.listener(|this, _, _, cx| this.open_externally(cx)),
                    ))
                    .child(control_button(
                        "viewer-close",
                        "close",
                        tr("video_viewer.close"),
                        true,
                        cx.listener(|_, _, _, cx| cx.emit(ImageViewerEvent::Close)),
                    )),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
    }

    fn nav_button(
        &self,
        id: &'static str,
        glyph: &'static str,
        left: bool,
        stage: Pair,
        cx: &mut Context<Self>,
        delta: isize,
    ) -> Stateful<Div> {
        let top = ((stage.1 - NAV_SIZE) / 2.).max(0.);
        div()
            .id(id)
            .absolute()
            .top(px(top))
            .when(left, |button| button.left(px(NAV_MARGIN)))
            .when(!left, |button| button.right(px(NAV_MARGIN)))
            .size(px(NAV_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(white().opacity(0.1))
            .cursor_pointer()
            .hover(|button| button.bg(white().opacity(0.2)))
            .child(symbol(glyph, NAV_ICON_SIZE, white()))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.go(delta, window, cx);
            }))
    }

    /// The inline picture, as long as the full-size view over it is still being decoded.
    fn underlay(&self, full_size: &ImageSource, cx: &App) -> Option<PathBuf> {
        if self.quarter_turns != 0 || cached_image(full_size, cx).is_some() {
            return None;
        }
        let url = &self.current()?.image.url;
        let inline = self.app.read(cx).directory.image(url)?.path.clone();
        (self.current_path(cx).as_ref() != Some(&inline)).then_some(inline)
    }

    fn picture(&self, layout: Layout, cx: &mut Context<Self>) -> AnyElement {
        let display = display_size(layout.source, layout.scale);
        let origin = image_origin(display, layout.stage, layout.pan);
        let Some(key) = self.shown_entry(cx).map(|(key, _)| key.to_owned()) else {
            return div().into_any_element();
        };
        let source: Option<ImageSource> = if self.quarter_turns == 0 {
            self.current_path(cx).map(Into::into)
        } else {
            self.rotated_render()
                .map(|render| ImageSource::Render(render.clone()))
        };
        let Some(source) = source else {
            return loading_placeholder();
        };
        let underlay = self.underlay(&source, cx);
        div()
            .id("viewer-picture")
            .absolute()
            .left(px(origin.0))
            .top(px(origin.1))
            .w(px(display.0))
            .h(px(display.1))
            .when_some(underlay, |picture, path| {
                picture.child(
                    img(bounded(path))
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Fill),
                )
            })
            .child(
                img(bounded(source))
                    // GPUI plays an animation only with an id.
                    .id(ElementId::Name(key.into()))
                    .size_full()
                    .object_fit(ObjectFit::Fill),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.drag_from = Some(event.position);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_context_menu(event.position, window, cx);
                }),
            )
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                if event.click_count() == 2 {
                    this.toggle_zoom(event.position(), window, cx);
                }
            }))
            .into_any_element()
    }

    /// Why a picture file can't be shown, with the other ways to get at it. Both close the viewer.
    fn refusal_view(reason: String, file: &OpenFile, cx: &Context<Self>) -> AnyElement {
        let (url, download) = (file.card_url.clone(), file.download.clone());
        status_placeholder(read_news("viewer-problem", reason))
            .child(
                h_flex()
                    .pt(px(6.))
                    .gap(px(8.))
                    .child(
                        Button::new("viewer-open-in-browser")
                            .debug_selector(|| IMAGE_VIEWER_BROWSER_TAG.into())
                            .label(tr("text_viewer.open_in_browser"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.stop_propagation();
                                cx.emit(ImageViewerEvent::Close);
                                app_base::open_link::open_url(cx, &url);
                            })),
                    )
                    .child(
                        Button::new("viewer-download")
                            .debug_selector(|| IMAGE_VIEWER_DOWNLOAD_TAG.into())
                            .label(tr("text_viewer.download"))
                            .on_click(cx.listener(move |_, _, window, cx| {
                                cx.stop_propagation();
                                cx.emit(ImageViewerEvent::Close);
                                download(window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn open_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let actions = self.menu_actions(cx);
        let viewer_focus = self.focus_handle.clone();
        let popup = PopupMenu::build(window, cx, move |popup, _, _| {
            fill_image_menu(popup, &actions).action_context(viewer_focus)
        });
        popup.focus_handle(cx).focus(window, cx);
        let _dismissed = cx.subscribe(&popup, |this, _, _: &DismissEvent, cx| {
            this.context_menu = None;
            cx.notify();
        });
        self.context_menu = Some(ViewerContextMenu {
            popup,
            position,
            _dismissed,
        });
        cx.notify();
    }

    fn context_menu_overlay(&self, window: &Window) -> Option<AnyElement> {
        let menu = self.context_menu.as_ref()?;
        let size = window.bounds().size;
        Some(
            deferred(
                anchored().child(
                    div()
                        .w(size.width)
                        .h(size.height)
                        .occlude()
                        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .child(
                            anchored()
                                .position(menu.position)
                                .snap_to_window_with_margin(px(8.))
                                .anchor(Anchor::TopLeft)
                                .child(menu.popup.clone()),
                        ),
                ),
            )
            .with_priority(POPUP_PRIORITY)
            .into_any_element(),
        )
    }

    fn menu_actions(&self, cx: &mut Context<Self>) -> ImageMenuActions {
        let viewer = cx.entity().downgrade();
        let act = |action: fn(&mut Self, &mut Context<Self>)| -> Rc<dyn Fn(&mut App)> {
            let viewer = viewer.clone();
            Rc::new(move |cx| {
                viewer.update(cx, action).ok();
            })
        };
        let can_share = self
            .current()
            .is_some_and(|item| !item.message_key.is_empty())
            && !self.app.read(cx).mode.read_only;
        ImageMenuActions {
            copy: act(Self::copy_image),
            download: act(Self::save_as),
            share: can_share.then(|| act(Self::forward)),
        }
    }

    fn thumbnail(&self, index: usize, cx: &mut Context<Self>) -> Stateful<Div> {
        let item = &self.items[index];
        let current = index == self.index;
        let path = self
            .app
            .read(cx)
            .directory
            .image(&item.image.url)
            .or_else(|| Some(self.file.as_ref()?.shown()?.1))
            .map(|entry| entry.path.clone());
        div()
            .id(ElementId::Name(format!("viewer-thumbnail-{index}").into()))
            .size(px(THUMBNAIL_SIZE + 2. * THUMBNAIL_BORDER))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(THUMBNAIL_RADIUS + THUMBNAIL_BORDER))
            .border_2()
            .border_color(if current {
                theme::accent()
            } else {
                transparent_black()
            })
            .cursor_pointer()
            .child(
                div()
                    .size(px(THUMBNAIL_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .rounded(px(THUMBNAIL_RADIUS))
                    .bg(white().opacity(0.08))
                    .when(!current, |frame| frame.opacity(0.7))
                    .map(|frame| match path {
                        Some(path) => {
                            frame.child(img(preview(path)).size_full().object_fit(ObjectFit::Cover))
                        }
                        None => frame.child(symbol("image", 18., white().opacity(0.5))),
                    }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.jump(index, window, cx);
            }))
    }

    fn footer(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let width = f32::from(window.viewport_size().width);
        let range = thumbnail_window(
            self.index,
            self.items.len(),
            Self::thumbnail_capacity(window),
        );
        let caption = self
            .current()
            .map(|item| item.caption.clone())
            .unwrap_or_default();
        let status = match self.notice.clone() {
            Some(notice) => read_news("viewer-notice", notice),
            None if self.file_loading() => read_text("viewer-loading", tr("image_viewer.loading")),
            None => read_text("viewer-count", counter_label(self.index, self.items.len())),
        };
        v_flex()
            .id("viewer-footer")
            .absolute()
            .bottom_0()
            .left_0()
            .w_full()
            .h(px(FOOTER_HEIGHT))
            .pb(px(12.))
            .gap(px(4.))
            .items_center()
            .justify_end()
            .child(
                div()
                    .w(px((width - 2. * SIDE_PADDING).clamp(0., CAPTION_MAX_WIDTH)))
                    .h(px(CAPTION_HEIGHT))
                    .flex_none()
                    .truncate()
                    .text_center()
                    .text_size(theme::text_label())
                    .text_color(white().opacity(0.9))
                    .child(read_text("viewer-caption", caption).truncate()),
            )
            .child(
                div()
                    .h(px(STATUS_HEIGHT))
                    .flex_none()
                    .text_size(theme::text_small())
                    .text_color(white().opacity(0.6))
                    .child(status),
            )
            .child(
                h_flex()
                    .h(px(STRIP_HEIGHT))
                    .flex_none()
                    .gap(px(THUMBNAIL_GAP))
                    .items_center()
                    .children(range.map(|index| self.thumbnail(index, cx))),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
    }
}

fn status_placeholder(words: Stateful<Div>) -> Div {
    v_flex()
        .size_full()
        .gap(px(6.))
        .items_center()
        .justify_center()
        .child(symbol("image", 28., white().opacity(0.5)))
        .child(
            words
                .text_size(theme::text_small())
                .text_color(white().opacity(0.6)),
        )
}

fn loading_placeholder() -> AnyElement {
    status_placeholder(div().id("viewer-wait").child(tr("image_viewer.loading"))).into_any_element()
}

impl Render for ImageViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_full_size(window, cx);
        let layout = self.layout(window, cx);
        let stage = Self::stage_size(window);
        let has_previous = self.index > 0;
        let has_next = self.index + 1 < self.items.len();
        let picture = match (layout, &self.file) {
            (Some(layout), _) => {
                left_to_right(div().absolute().size_full().child(self.picture(layout, cx)))
                    .into_any_element()
            }
            (None, Some(file)) => match file.refusal() {
                Some(reason) => Self::refusal_view(reason.to_owned(), file, cx),
                None => loading_placeholder(),
            },
            (None, None) if self.current_failed(cx) => {
                status_placeholder(read_news("viewer-problem", tr("image_viewer.unavailable")))
                    .into_any_element()
            }
            (None, None) => loading_placeholder(),
        };
        let header = moves_window(self.header(layout, window, cx), window, cx);
        let footer = self.footer(window, cx);
        div()
            .id("image-viewer")
            .key_context("ImageViewer")
            .track_focus(&self.focus_handle)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(rgba(BACKDROP))
            .window_corners(window, cx)
            .occlude()
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(|this, _: &ZoomIn, window, cx| {
                if this.context_menu.is_none() {
                    this.zoom_step(1, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, window, cx| {
                if this.context_menu.is_none() {
                    this.zoom_step(-1, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| {
                if this.context_menu.is_none() {
                    this.zoom_fit(cx);
                }
            }))
            .on_scroll_wheel(cx.listener(Self::on_wheel))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.end_drag(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.end_drag(cx)),
            )
            .on_click(cx.listener(|_, _, _, cx| cx.emit(ImageViewerEvent::Close)))
            .child(
                div()
                    .absolute()
                    .top(px(HEADER_HEIGHT))
                    .left_0()
                    .w(px(stage.0))
                    .h(px(stage.1))
                    .overflow_hidden()
                    .on_pinch(cx.listener(Self::on_pinch))
                    .child(picture)
                    .when(has_previous, |stage_element| {
                        stage_element.child(self.nav_button(
                            "viewer-previous",
                            "chevron_left",
                            true,
                            stage,
                            cx,
                            -1,
                        ))
                    })
                    .when(has_next, |stage_element| {
                        stage_element.child(self.nav_button(
                            "viewer-next",
                            "chevron_right",
                            false,
                            stage,
                            cx,
                            1,
                        ))
                    }),
            )
            .child(header)
            .child(footer)
            .children(self.context_menu_overlay(window))
    }
}

#[cfg(test)]
mod tests {
    use super::{SIDE_PADDING, TRAFFIC_LIGHTS_INSET, header_left_padding};

    #[test]
    fn header_clears_the_traffic_lights_only_where_they_are() {
        assert_eq!(header_left_padding(true, false), TRAFFIC_LIGHTS_INSET);
        assert_eq!(header_left_padding(true, true), SIDE_PADDING);
        assert_eq!(header_left_padding(false, false), SIDE_PADDING);
    }

    mod picture_menu {
        use std::cell::Cell;
        use std::rc::Rc;
        use std::sync::Arc;

        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{
            AnyWindowHandle, AppContext as _, Bounds, ClipboardEntry, Entity, InputEvent as _,
            Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Point,
            TestAppContext, VisualTestContext, WindowBounds, WindowOptions, point, px, size,
        };
        use store::Store;
        use teams_core::{FileCard, FileKind, ImageRef};

        use super::super::{
            FOOTER_HEIGHT, HEADER_HEIGHT, IMAGE_VIEWER_BROWSER_TAG, IMAGE_VIEWER_BUTTONS_TAG,
            IMAGE_VIEWER_DOWNLOAD_TAG, ImageViewer, ImageViewerEvent,
        };
        use crate::app_state::{AppState, Mode};
        use crate::channel_files::DownloadSource;
        use crate::data::ImageEntry;
        use crate::i18n::tr;
        use crate::image_view_gallery::{GalleryItem, PictureFile, ViewerRequest};

        const URL: &str = "https://example.test/wide.png";
        const WINDOW: f32 = 400.;
        const MENU: &str = "popup-menu";

        struct Opened {
            handle: AnyWindowHandle,
            closes: Rc<Cell<usize>>,
            viewer: Entity<ImageViewer>,
            _dir: tempfile::TempDir,
        }

        fn open(cx: &mut TestAppContext, read_only: bool) -> Opened {
            cx.update(gpui_kit::init);
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("wide.png");
            image::RgbaImage::new(60, 30).save(&path).unwrap();
            let store = Arc::new(Store::open_in_memory().unwrap());
            let mode = Mode {
                read_only,
                ..Default::default()
            };
            let request = ViewerRequest {
                conversation_id: "chat".into(),
                conversation_title: "Chat".into(),
                items: vec![GalleryItem {
                    message_key: "message".into(),
                    image: ImageRef {
                        id: "wide".into(),
                        url: URL.into(),
                        width: Some(60),
                        height: Some(30),
                        alt: None,
                    },
                    sender_id: None,
                    author: "Ada".into(),
                    time: "10:00".into(),
                    caption: String::new(),
                }],
                index: 0,
                file: None,
            };
            let closes = Rc::new(Cell::new(0));
            let (handle, viewer) = cx.update(|cx| {
                let app = cx.new(|_| AppState::new(store, mode));
                app.update(cx, |state, _| {
                    state.directory.images.insert(
                        URL.into(),
                        ImageEntry {
                            path,
                            size: Some((60, 30)),
                        },
                    );
                });
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Point::default(),
                        size: size(px(WINDOW), px(WINDOW)),
                    })),
                    ..Default::default()
                };
                let (handle, viewer) = gpui_kit::open_window(options, cx, |window, cx| {
                    cx.new(|cx| ImageViewer::new(app, request, false, window, cx))
                })
                .unwrap();
                let counted = closes.clone();
                cx.subscribe(&viewer, move |_, ImageViewerEvent::Close, _| {
                    counted.set(counted.get() + 1)
                })
                .detach();
                (handle, viewer)
            });
            Opened {
                handle,
                closes,
                viewer,
                _dir: dir,
            }
        }

        fn right_click_picture(cx: &mut TestAppContext, handle: AnyWindowHandle) {
            let center = point(
                px(WINDOW / 2.),
                px(HEADER_HEIGHT + (WINDOW - HEADER_HEIGHT - FOOTER_HEIGHT) / 2.),
            );
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                for event in [
                    MouseDownEvent {
                        button: MouseButton::Right,
                        position: center,
                        modifiers: Modifiers::none(),
                        click_count: 1,
                        first_mouse: false,
                    }
                    .to_platform_input(),
                    MouseUpEvent {
                        button: MouseButton::Right,
                        position: center,
                        modifiers: Modifiers::none(),
                        click_count: 1,
                    }
                    .to_platform_input(),
                ] {
                    window.dispatch_event(event, cx);
                    window.render_frame(cx);
                }
            })
            .unwrap();
        }

        fn menu_labels(cx: &mut TestAppContext, handle: AnyWindowHandle) -> Vec<String> {
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                if window.try_find(MENU).is_none() {
                    return Vec::new();
                }
                let menu = window.within(MENU);
                (0..4usize)
                    .map_while(|index| menu.try_find(index))
                    .filter_map(|item| item.label().map(str::to_owned))
                    .collect()
            })
            .unwrap()
        }

        struct OpenedFile {
            handle: AnyWindowHandle,
            closes: Rc<Cell<usize>>,
            downloads: Rc<Cell<usize>>,
            viewer: Entity<ImageViewer>,
        }

        /// The viewer on a demo picture file whose thumbnail is 60x30. The file is not loaded yet.
        fn open_file(cx: &mut TestAppContext, name: &str, size: Option<u64>) -> OpenedFile {
            cx.update(gpui_kit::init);
            let store = Arc::new(Store::open_in_memory().unwrap());
            let mode = Mode {
                demo: true,
                ..Default::default()
            };
            let (closes, downloads) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
            let downloaded = downloads.clone();
            let request = ViewerRequest {
                conversation_id: "channel".into(),
                conversation_title: "Channel".into(),
                items: vec![GalleryItem {
                    message_key: String::new(),
                    image: ImageRef {
                        id: "thumbnail".into(),
                        url: URL.into(),
                        width: None,
                        height: None,
                        alt: None,
                    },
                    sender_id: None,
                    author: "Ada".into(),
                    time: "10:00".into(),
                    caption: name.into(),
                }],
                index: 0,
                file: Some(PictureFile {
                    card: FileCard {
                        name: name.into(),
                        kind: FileKind::Image,
                        content_type: None,
                        size,
                        open_url: format!("https://example.test/{name}"),
                    },
                    source: DownloadSource::Share,
                    download: Rc::new(move |_, _| downloaded.set(downloaded.get() + 1)),
                }),
            };
            let (handle, viewer) = cx.update(|cx| {
                let app = cx.new(|_| AppState::new(store, mode));
                app.update(cx, |state, _| {
                    state.directory.images.insert(
                        URL.into(),
                        ImageEntry {
                            path: "thumbnail.png".into(),
                            size: Some((60, 30)),
                        },
                    );
                });
                let (handle, viewer) =
                    gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                        cx.new(|cx| ImageViewer::new(app, request, false, window, cx))
                    })
                    .unwrap();
                let counted = closes.clone();
                cx.subscribe(&viewer, move |_, ImageViewerEvent::Close, _| {
                    counted.set(counted.get() + 1)
                })
                .detach();
                (handle, viewer)
            });
            OpenedFile {
                handle,
                closes,
                downloads,
                viewer,
            }
        }

        fn shown_size(cx: &mut TestAppContext, viewer: &Entity<ImageViewer>) -> Option<(u32, u32)> {
            cx.update(|cx| viewer.read(cx).shown_entry(cx)?.1.size)
        }

        #[gpui_kit::test]
        fn a_picture_file_shows_its_thumbnail_until_the_file_is_in(cx: &mut TestAppContext) {
            let opened = open_file(cx, "staging.png", None);
            assert_eq!(shown_size(cx, &opened.viewer), Some((60, 30)));
            opened.viewer.update(cx, |viewer, cx| viewer.copy_image(cx));
            let notice = cx.update(|cx| opened.viewer.read(cx).notice.clone());
            assert_eq!(notice, Some(tr("image_viewer.loading")));
            assert!(cx.read_from_clipboard().is_none(), "never the thumbnail");

            cx.run_until_parked();
            let size = shown_size(cx, &opened.viewer).unwrap();
            assert!(size.0 > 60, "still the thumbnail: {size:?}");
            let original = cx.update(|cx| opened.viewer.read(cx).original_path(cx).unwrap());
            assert_eq!(original.file_name().unwrap(), "staging.png");
        }

        #[gpui_kit::test]
        fn a_picture_file_is_saved_even_if_the_viewer_closes_before_the_dialog(
            cx: &mut TestAppContext,
        ) {
            let opened = open_file(cx, "staging.png", None);
            cx.run_until_parked();
            let original = cx.update(|cx| opened.viewer.read(cx).original_path(cx).unwrap());
            let bytes = std::fs::read(&original).unwrap();
            opened.viewer.update(cx, |viewer, cx| viewer.save_as(cx));
            cx.run_until_parked();

            let viewer = opened.viewer.downgrade();
            drop(opened.viewer);
            cx.update_window(opened.handle, |_, window, _| window.remove_window())
                .unwrap();
            cx.run_until_parked();
            assert!(viewer.upgrade().is_none(), "the viewer is still open");

            let folder = tempfile::tempdir().unwrap();
            let target = folder.path().join("saved.png");
            cx.simulate_new_path_selection(|_| Some(target.clone()));
            cx.run_until_parked();
            assert_eq!(std::fs::read(&target).unwrap(), bytes);
            assert!(!original.exists(), "the downloaded copy stayed on disk");
        }

        #[gpui_kit::test]
        fn a_failed_save_is_told_even_if_the_viewer_is_closed(cx: &mut TestAppContext) {
            let opened = open_file(cx, "staging.png", None);
            cx.run_until_parked();
            let app = cx.update(|cx| {
                let app = opened.viewer.read(cx).app.clone();
                cx.set_global(crate::app_state::AppHandle(app.clone()));
                app
            });
            opened.viewer.update(cx, |viewer, cx| viewer.save_as(cx));
            cx.run_until_parked();
            drop(opened.viewer);
            cx.update_window(opened.handle, |_, window, _| window.remove_window())
                .unwrap();
            cx.run_until_parked();

            let folder = tempfile::tempdir().unwrap();
            let target = folder.path().join("gone").join("saved.png");
            cx.simulate_new_path_selection(|_| Some(target));
            cx.run_until_parked();
            let notice = app.read_with(cx, |state, _| {
                state.notice.as_ref().map(|notice| notice.text.clone())
            });
            assert_eq!(notice, Some(tr("image_viewer.save_failed")));
        }

        #[gpui_kit::test]
        fn a_picture_file_stays_on_disk_for_the_app_it_was_opened_in(cx: &mut TestAppContext) {
            let opened = open_file(cx, "staging.png", None);
            cx.run_until_parked();
            let original = cx.update(|cx| {
                let viewer = opened.viewer.read(cx);
                viewer.file.as_ref().unwrap().keep_on_disk();
                viewer.original_path(cx).unwrap()
            });
            drop(opened.viewer);
            cx.update_window(opened.handle, |_, window, _| window.remove_window())
                .unwrap();
            cx.run_until_parked();
            assert!(original.exists());
            std::fs::remove_dir_all(original.parent().unwrap()).unwrap();
        }

        #[gpui_kit::test]
        fn a_file_we_cannot_show_offers_the_browser_and_the_download(cx: &mut TestAppContext) {
            for (name, size) in [("scan.heic", None), ("huge.png", Some(u64::MAX))] {
                let opened = open_file(cx, name, size);
                cx.run_until_parked();
                assert_eq!(shown_size(cx, &opened.viewer), None, "{name}");
                let mut visual = VisualTestContext::from_window(opened.handle, cx);
                let browser = visual.debug_bounds(IMAGE_VIEWER_BROWSER_TAG).unwrap();
                visual.simulate_click(browser.center(), Modifiers::none());
                let url = format!("https://example.test/{name}");
                assert_eq!(visual.cx.opened_url(), Some(url));
                let download = visual.debug_bounds(IMAGE_VIEWER_DOWNLOAD_TAG).unwrap();
                visual.simulate_click(download.center(), Modifiers::none());
                assert_eq!(
                    (opened.downloads.get(), opened.closes.get()),
                    (1, 2),
                    "{name}: both buttons close the viewer"
                );
            }
        }

        #[gpui_kit::test]
        fn right_clicking_the_picture_offers_the_chat_image_actions(cx: &mut TestAppContext) {
            let viewer = open(cx, false);
            right_click_picture(cx, viewer.handle);
            assert_eq!(
                menu_labels(cx, viewer.handle),
                ["Copy image", "Download", "Share"]
            );
            assert_eq!(viewer.closes.get(), 0);
        }

        #[gpui_kit::test]
        fn read_only_mode_offers_no_share(cx: &mut TestAppContext) {
            let viewer = open(cx, true);
            right_click_picture(cx, viewer.handle);
            assert_eq!(menu_labels(cx, viewer.handle), ["Copy image", "Download"]);
        }

        #[gpui_kit::test]
        fn copy_image_from_the_menu_copies_the_rotated_picture_and_keeps_the_viewer(
            cx: &mut TestAppContext,
        ) {
            let viewer = open(cx, false);
            cx.update_window(viewer.handle, |_, window, cx| window.press("r", cx))
                .unwrap();
            cx.run_until_parked();
            right_click_picture(cx, viewer.handle);
            cx.update_window(viewer.handle, |_, window, cx| {
                window.within(MENU).click(0usize, cx)
            })
            .unwrap();
            cx.run_until_parked();
            let copied = cx
                .read_from_clipboard()
                .and_then(|item| {
                    item.into_entries().find_map(|entry| match entry {
                        ClipboardEntry::Image(image) => Some(image),
                        _ => None,
                    })
                })
                .expect("an image on the clipboard");
            let decoded = image::load_from_memory(copied.bytes()).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (30, 60));
            assert!(menu_labels(cx, viewer.handle).is_empty());
            assert_eq!(viewer.closes.get(), 0);
        }

        fn press_escape_and_settle(cx: &mut TestAppContext, handle: AnyWindowHandle) {
            cx.update_window(handle, |_, window, cx| {
                window.dispatch_keystroke(Keystroke::parse("escape").unwrap(), cx)
            })
            .unwrap();
            cx.run_until_parked();
        }

        #[gpui_kit::test]
        fn escape_closes_the_menu_first_then_the_viewer(cx: &mut TestAppContext) {
            let viewer = open(cx, false);
            right_click_picture(cx, viewer.handle);
            assert!(!menu_labels(cx, viewer.handle).is_empty());
            press_escape_and_settle(cx, viewer.handle);
            assert!(menu_labels(cx, viewer.handle).is_empty());
            assert_eq!(viewer.closes.get(), 0);
            press_escape_and_settle(cx, viewer.handle);
            assert_eq!(viewer.closes.get(), 1);
        }

        #[gpui_kit::test]
        fn clicking_the_backdrop_closes_only_the_menu_not_the_viewer(cx: &mut TestAppContext) {
            let viewer = open(cx, false);
            right_click_picture(cx, viewer.handle);
            assert!(!menu_labels(cx, viewer.handle).is_empty());
            let backdrop = point(px(10.), px(10.));
            cx.update_window(viewer.handle, |_, window, cx| {
                window.dispatch_event(
                    MouseDownEvent {
                        button: MouseButton::Left,
                        position: backdrop,
                        modifiers: Modifiers::none(),
                        click_count: 1,
                        first_mouse: false,
                    }
                    .to_platform_input(),
                    cx,
                );
                window.render_frame(cx);
                window.dispatch_event(
                    MouseUpEvent {
                        button: MouseButton::Left,
                        position: backdrop,
                        modifiers: Modifiers::none(),
                        click_count: 1,
                    }
                    .to_platform_input(),
                    cx,
                );
                window.render_frame(cx);
            })
            .unwrap();
            cx.run_until_parked();
            assert!(menu_labels(cx, viewer.handle).is_empty());
            assert_eq!(viewer.closes.get(), 0);
        }

        #[gpui_kit::test]
        fn zoom_shortcuts_pause_while_the_picture_menu_is_open(cx: &mut TestAppContext) {
            use crate::views::shortcuts::{Scope, bind_scopes};

            let opened = open(cx, false);
            cx.update(|cx| bind_scopes(cx, &[Scope::OutsideComposer, Scope::GlobalOverTextFields]));
            let press = |cx: &mut TestAppContext, key: &str| {
                cx.update_window(opened.handle, |_, window, cx| {
                    window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
                    window.render_frame(cx);
                    opened.viewer.read(cx).scale
                })
                .unwrap()
            };
            let zoomed = press(cx, "ctrl-=").expect("zoom in before opening the menu");
            right_click_picture(cx, opened.handle);
            assert!(!menu_labels(cx, opened.handle).is_empty());
            for key in ["ctrl-=", "ctrl--", "ctrl-0"] {
                assert_eq!(press(cx, key), Some(zoomed), "{key}");
            }
            press_escape_and_settle(cx, opened.handle);
            assert_eq!(press(cx, "ctrl-0"), None);
        }

        #[gpui_kit::test]
        fn viewer_keys_do_not_act_while_the_menu_is_open(cx: &mut TestAppContext) {
            let viewer = open(cx, false);
            right_click_picture(cx, viewer.handle);
            cx.update_window(viewer.handle, |_, window, cx| window.press("r", cx))
                .unwrap();
            cx.run_until_parked();
            assert_eq!(
                menu_labels(cx, viewer.handle),
                ["Copy image", "Download", "Share"]
            );
            cx.update_window(viewer.handle, |_, window, cx| {
                window.within(MENU).click(0usize, cx)
            })
            .unwrap();
            cx.run_until_parked();
            let copied = cx
                .read_from_clipboard()
                .and_then(|item| {
                    item.into_entries().find_map(|entry| match entry {
                        ClipboardEntry::Image(image) => Some(image),
                        _ => None,
                    })
                })
                .expect("an image on the clipboard");
            let decoded = image::load_from_memory(copied.bytes()).unwrap();
            assert_eq!((decoded.width(), decoded.height()), (60, 30));
        }

        #[gpui_kit::test]
        fn the_header_moves_the_window_and_its_buttons_do_not(cx: &mut TestAppContext) {
            use crate::views::window_drag::MOVES;
            let opened = open(cx, false);
            let mut visual = VisualTestContext::from_window(opened.handle, cx);
            visual.simulate_resize(size(px(1000.), px(700.)));
            visual.run_until_parked();
            let drag = |visual: &mut VisualTestContext, from: Point<Pixels>| {
                MOVES.with(|moves| moves.set(0));
                visual.simulate_mouse_down(from, MouseButton::Left, Default::default());
                let to = from + point(px(6.), px(0.));
                visual.simulate_mouse_move(to, Some(MouseButton::Left), Default::default());
                visual.simulate_mouse_up(to, MouseButton::Left, Default::default());
                MOVES.with(|moves| moves.get())
            };
            let middle = px(HEADER_HEIGHT / 2.);
            assert_eq!(drag(&mut visual, point(px(30.), middle)), 1);
            let buttons = visual
                .debug_bounds(IMAGE_VIEWER_BUTTONS_TAG)
                .expect("buttons");
            assert_eq!(drag(&mut visual, buttons.center()), 0);
            assert_eq!(opened.closes.get(), 0);
            assert_eq!(
                drag(&mut visual, point(px(30.), px(HEADER_HEIGHT + 40.))),
                0,
                "the picture is dragged there"
            );
        }
    }
}
