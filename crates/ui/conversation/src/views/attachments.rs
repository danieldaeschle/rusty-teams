use super::file_badge::{file_badge, kind_description};
use super::spoken::{file_label, image_label};
use crate::i18n::tr;
use crate::views::image_memory::bounded;
use std::cell::Cell;
use std::rc::Rc;

use app_ui_kit::key_stops::{key_stops_wanted, passed_by_tab, with_key_stops};
use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl as _, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{WindowExt as _, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{FileCard, FileKind, ImageRef, external_image_url};

use super::image_menu::{ImageShare, with_image_menu};
use super::message_picture::MessagePicture;
use super::widgets::{icon, menu_icon, symbol};
use crate::app_state::WebViewProfile;
use crate::data::Directory;
use crate::documents::open_file;
use crate::downloads::{self, DownloadState};
use crate::format;
use crate::inline_video;
use crate::remote_image;
use crate::render::link_menu::fill_link_menu;
use crate::render::{
    Block, TableLayout, has_links, render_blocks_in_full, render_blocks_with_images,
    render_table_with_layout, table_images,
};
use crate::rows::LocalImage;
use crate::theme;

pub const IMAGE_MAX_WIDTH: f32 = 360.;
const IMAGE_MAX_HEIGHT: f32 = 300.;
const IMAGE_MIN_SIDE: f32 = 48.;
const IMAGE_FALLBACK: (f32, f32) = (240., 160.);
const IMAGE_RADIUS: f32 = 10.;
const FILE_CARD_WIDTH: f32 = 300.;
/// Tables and lists need more room than a file name.
const LOOP_CARD_WIDTH: f32 = 480.;
const LOOP_BLOCK_GAP: f32 = 6.;
const LOOP_MAX_HEIGHT: f32 = 480.;
pub const LOOP_BODY_TAG: &str = "loop-body";
const FILE_CARD_TAG: &str = "file-card";
const EXTERNAL_FILE_OPEN_TAG: &str = "external-file-open";
const FILE_BADGE_SIZE: f32 = 34.;
const SAVE_BUTTON_SIZE: f32 = 28.;
const SAVE_BUTTON_RADIUS: f32 = 6.;
const SAVE_PROGRESS_HEIGHT: f32 = 2.;
const FILE_PREVIEW_HEIGHT: f32 = FILE_CARD_WIDTH * 9. / 16.;
const PORTRAIT_PAGE_RATIO: f32 = 1.414;
const PLAY_BUTTON_SIZE: f32 = 40.;
const LOCAL_IMAGE_PREFIX: &str = "../hostedContents/";
const LOCAL_IMAGE_SUFFIX: &str = "/$value";

pub type FileActivate = Rc<dyn Fn(usize, &mut App)>;
/// Opens the file in the image or text viewer; false when the app has no viewer for it.
pub type FilePreview = Rc<dyn Fn(usize, &mut Window, &mut App) -> bool>;
/// Opens the image viewer, or plays the clip for a video thumbnail.
pub type ImageOpen = Rc<dyn Fn(&ImageRef, &mut App)>;
#[derive(Clone)]
pub struct ImageActions {
    pub open: ImageOpen,
    pub share: Option<ImageShare>,
}

#[derive(Clone)]
pub struct FileActions {
    pub states: Vec<Option<DownloadState>>,
    pub activate: FileActivate,
    /// Puts the file at the top of the chat.
    pub add_tab: Option<FileActivate>,
    pub preview: FilePreview,
    /// The account's profile for the video player, Windows only.
    pub video: Option<WebViewProfile>,
    /// Somebody outside the organization sent the files.
    pub external: bool,
}

/// Teams asks before it opens a file of somebody outside the organization, and names its host.
fn ask_before_opening(
    url: &str,
    open: Rc<dyn Fn(&mut Window, &mut App)>,
    window: &mut Window,
    cx: &mut App,
) {
    let host = url::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned));
    window.open_alert_dialog(cx, move |alert, _, _| {
        let open = open.clone();
        let text = tr("conversation.external_file.text");
        let host = host.clone();
        alert
            .title(tr("conversation.external_file.title"))
            .accessibility_description(format!("{text} {}", host.as_deref().unwrap_or_default()))
            .description(
                v_flex()
                    .gap(px(4.))
                    .child(read_text("external-file-text", text))
                    .children(host.map(|host| {
                        read_text("external-file-host", host)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                    })),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("external-file-cancel")
                            .label(tr("common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("external-file-open")
                            .debug_selector(|| EXTERNAL_FILE_OPEN_TAG.into())
                            .label(tr("common.open"))
                            .primary()
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                open(window, cx);
                            }),
                    ),
            )
            .on_ok(|_, _, _| false)
    });
}

pub fn fit_image(size: Option<(u32, u32)>) -> (f32, f32) {
    fit_image_within(size, IMAGE_MAX_HEIGHT)
}

fn fit_image_within(size: Option<(u32, u32)>, max_height: f32) -> (f32, f32) {
    let Some((width, height)) = size.filter(|(width, height)| *width > 0 && *height > 0) else {
        return IMAGE_FALLBACK;
    };
    let (width, height) = (width as f32, height as f32);
    let scale = (IMAGE_MAX_WIDTH / width).min(max_height / height).min(1.);
    (
        (width * scale).max(IMAGE_MIN_SIDE).round(),
        (height * scale).max(IMAGE_MIN_SIDE).round(),
    )
}

fn declared_size(image: &ImageRef) -> Option<(u32, u32)> {
    image.width.zip(image.height)
}

fn image_size(
    image: &ImageRef,
    directory: &Directory,
    sent_preview: Option<&LocalImage>,
) -> (f32, f32) {
    let loaded = directory
        .image(&image.url)
        .and_then(|entry| entry.size)
        .or_else(|| sent_preview.and_then(|preview| preview.size));
    let max_height = if external_image_url(&image.url).is_some() {
        remote_image::MAX_HEIGHT as f32
    } else {
        IMAGE_MAX_HEIGHT
    };
    fit_image_within(declared_size(image).or(loaded), max_height)
}

fn sent_preview<'a>(
    images: &[ImageRef],
    position: usize,
    sent_previews: &'a [LocalImage],
) -> Option<&'a LocalImage> {
    if external_image_url(&images[position].url).is_some() {
        return None;
    }
    let uploaded_before = images[..position]
        .iter()
        .filter(|image| external_image_url(&image.url).is_none())
        .count();
    sent_previews.get(uploaded_before)
}

fn local_image(image: &LocalImage, id: ElementId) -> Stateful<Img> {
    img(bounded(image.image.clone()))
        .id(id)
        .size_full()
        .rounded(px(IMAGE_RADIUS))
        .object_fit(ObjectFit::Cover)
}

fn image_view(
    image: &ImageRef,
    id: String,
    directory: &Directory,
    open_image: Option<&ImageActions>,
    sent_preview: Option<&LocalImage>,
) -> AnyElement {
    let (width, height) = image_size(image, directory, sent_preview);
    let image_id = ElementId::Name(format!("{id}-image").into());
    let clip = image.video_url().is_some();
    let frame = div()
        .id(ElementId::Name(id.into()))
        .role(Role::Image)
        .aria_label(image_label(image))
        .relative()
        .w(px(width))
        .h(px(height))
        .max_w(relative(1.))
        .flex_none()
        .rounded(px(IMAGE_RADIUS))
        .overflow_hidden();
    let Some(entry) = directory.image(&image.url) else {
        if let Some(sent) = sent_preview {
            return frame.child(local_image(sent, image_id)).into_any_element();
        }
        if clip {
            let (image, open_image) = (image.clone(), open_image.cloned());
            return frame
                .bg(theme::code_surface())
                .cursor_pointer()
                .child(play_badge())
                .when_some(open_image, |frame, actions| {
                    frame
                        .role(Role::Button)
                        .on_press(move |_, _, cx| (actions.open)(&image, cx))
                })
                .into_any_element();
        }
        return frame
            .flex()
            .flex_col()
            .gap(px(6.))
            .items_center()
            .justify_center()
            .bg(theme::background())
            .child(icon(IconName::Image, 24., theme::text_muted()))
            .child(
                div()
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(tr(if directory.image_failed(&image.url) {
                        "image_viewer.unavailable"
                    } else {
                        "attachments.loading_image"
                    })),
            )
            .into_any_element();
    };
    let path = entry.path.clone();
    let share = open_image.and_then(|actions| actions.share.clone());
    let (image, open_image) = (image.clone(), open_image.cloned());
    let frame = frame.when_some(sent_preview, |frame, sent| {
        frame.child(
            div()
                .absolute()
                .inset_0()
                .child(local_image(sent, format!("{image_id}-sent").into())),
        )
    });
    let open_path = path.clone();
    MessagePicture {
        is_key_stop: key_stops_wanted(),
        frame,
        id: image_id,
        path,
        radius: IMAGE_RADIUS,
        badge: clip.then(play_badge),
        open: Rc::new(move |cx| match &open_image {
            Some(actions) => (actions.open)(&image, cx),
            None => cx.open_with_system(&open_path),
        }),
        share,
    }
    .into_any_element()
}

pub fn file_subtitle(card: &FileCard) -> String {
    let description = kind_description(card.kind);
    match card.size {
        Some(size) => format!("{description} \u{b7} {}", format::file_size_label(size)),
        None => description,
    }
}

fn local_image_view(image: &LocalImage, id: String) -> AnyElement {
    let (width, height) = fit_image(image.size);
    let image_id = ElementId::Name(format!("{id}-image").into());
    div()
        .id(ElementId::Name(id.into()))
        .w(px(width))
        .h(px(height))
        .max_w(relative(1.))
        .flex_none()
        .rounded(px(IMAGE_RADIUS))
        .overflow_hidden()
        .child(local_image(image, image_id))
        .into_any_element()
}

fn save_button(
    state: Option<&DownloadState>,
    id: String,
    index: usize,
    activate: FileActivate,
) -> Stateful<Div> {
    let look = downloads::button_look(state);
    let tooltip = look.tooltip.clone();
    let label = look.tooltip.clone();
    let clickable = look.clickable;
    let button = div()
        .id(ElementId::Name(id.into()))
        .button_named(label)
        .aria_disabled(!clickable)
        .size(px(SAVE_BUTTON_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(SAVE_BUTTON_RADIUS))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .when(look.clickable, |button| {
            button
                .cursor_pointer()
                .hover(|button| button.bg(theme::row_hover()))
        })
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            if clickable {
                activate(index, cx);
            }
        });
    let button = passed_by_tab(button, !clickable);
    match look.percent {
        Some(percent) => button.child(
            div()
                .text_size(theme::text_caption())
                .text_color(theme::text_muted())
                .child(downloads::percent_label(percent)),
        ),
        None => button.child(symbol(look.symbol, 16., theme::text_muted())),
    }
}

fn file_preview(
    card: &FileCard,
    id: &str,
    directory: &Directory,
    video: Option<WebViewProfile>,
) -> Option<Stateful<Div>> {
    let image = card.preview().and_then(|preview| {
        directory
            .image(&preview.url)
            .map(|entry| entry.path.clone())
    });
    if image.is_none() && card.kind != FileKind::Video {
        return None;
    }
    let frame = div()
        .id(SharedString::from(format!("{id}-preview")))
        .relative()
        .w_full()
        .h(px(FILE_PREVIEW_HEIGHT))
        .overflow_hidden()
        .bg(theme::code_surface());
    let frame = match image {
        Some(path) if card.kind.is_document() && card.kind != FileKind::PowerPoint => {
            frame.bg(theme::white()).child(
                img(bounded(path))
                    .w_full()
                    .h(px(FILE_CARD_WIDTH * PORTRAIT_PAGE_RATIO))
                    .object_fit(ObjectFit::Cover),
            )
        }
        Some(path) => frame.child(img(bounded(path)).size_full().object_fit(match card.kind {
            FileKind::Video | FileKind::PowerPoint => ObjectFit::Cover,
            _ => ObjectFit::Contain,
        })),
        None => frame,
    };
    let player_key = SharedString::from(format!("{id}-player"));
    let content_url = card.open_url.clone();
    Some(frame.when(card.kind == FileKind::Video, |frame| {
        let play_key = player_key.clone();
        frame
            .child(inline_video::slot(player_key))
            .on_click(move |_, window, cx| {
                if let Some(profile) = &video
                    && inline_video::play(profile, play_key.clone(), &content_url, window, cx)
                {
                    cx.stop_propagation();
                }
            })
            .child(play_badge())
    }))
}

/// A round play button centered over a video preview.
fn play_badge() -> Div {
    h_flex()
        .absolute()
        .inset_0()
        .items_center()
        .justify_center()
        .child(
            h_flex()
                .size(px(PLAY_BUTTON_SIZE))
                .rounded_full()
                .items_center()
                .justify_center()
                .bg(black().opacity(0.5))
                .child(icon(IconName::Play, 18., theme::white())),
        )
}

/// What a Loop component says, under its name. It is read-only: a click opens the component in the
/// browser, where it can be edited.
#[derive(IntoElement)]
struct LoopBody {
    id: String,
    blocks: Rc<Vec<Block>>,
    /// Asked while the message is built, as this is drawn after it.
    has_key_stops: bool,
}

impl RenderOnce for LoopBody {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let in_view = window.use_keyed_state(format!("{}-in-view", self.id), cx, |_, _| usize::MAX);
        let count = *in_view.read(cx);
        let blocks = self.blocks.chunks(1).enumerate().map(|(index, block)| {
            // The keyboard must not go to a link that is cut off.
            with_key_stops(self.has_key_stops && index < count, || {
                render_blocks_in_full(block, &format!("{}-{index}", self.id), cx)
            })
        });
        let blocks: Vec<AnyElement> = blocks.collect();
        div()
            .debug_selector(|| LOOP_BODY_TAG.into())
            .w_full()
            .max_h(px(LOOP_MAX_HEIGHT))
            .overflow_hidden()
            .px(px(12.))
            .pb(px(10.))
            .child(
                v_flex()
                    .gap(px(LOOP_BLOCK_GAP))
                    .on_children_prepainted(move |places, _, cx| {
                        count_in_view(&places, &in_view, cx)
                    })
                    .children(blocks),
            )
    }
}

/// How many blocks of a Loop component can be seen whole.
fn count_in_view(places: &[Bounds<Pixels>], in_view: &Entity<usize>, cx: &mut App) {
    let Some(first) = places.first() else { return };
    let cut = first.top() + px(LOOP_MAX_HEIGHT);
    let count = places.iter().filter(|place| place.bottom() <= cut).count();
    if *in_view.read(cx) != count {
        let in_view = in_view.clone();
        cx.defer(move |cx| {
            in_view.update(cx, |in_view, cx| {
                *in_view = count;
                cx.notify();
            })
        });
    }
}

fn file_view(
    card: &FileCard,
    id: String,
    index: usize,
    actions: Option<&FileActions>,
    directory: &Directory,
) -> AnyElement {
    let badge = file_badge(card.kind, FILE_BADGE_SIZE);
    let url = card.open_url.clone();
    let name = card.name.clone();
    let preview_file = actions.map(|actions| actions.preview.clone());
    let external = actions.is_some_and(|actions| actions.external);
    let open: Rc<dyn Fn(&mut Window, &mut App)> = Rc::new({
        let url = url.clone();
        move |window, cx| {
            if !preview_file
                .as_ref()
                .is_some_and(|preview| preview(index, window, cx))
            {
                open_file(&url, &name, cx)
            }
        }
    });
    let state = actions
        .and_then(|actions| actions.states.get(index))
        .and_then(Option::as_ref);
    let progress = downloads::progress_fraction(state);
    let button = actions
        .filter(|_| !card.open_url.is_empty() && card.kind != FileKind::Loop)
        .map(|actions| save_button(state, format!("{id}-save"), index, actions.activate.clone()));
    let menu_url = card.open_url.clone();
    let download = actions
        .filter(|_| card.kind != FileKind::Loop)
        .map(|actions| actions.activate.clone());
    let add_tab = actions
        .filter(|_| !card.open_url.is_empty())
        .and_then(|actions| actions.add_tab.clone());
    let video = actions.and_then(|actions| actions.video.clone());
    let preview = file_preview(card, &id, directory, video);
    let loop_body = directory
        .loops
        .get(&card.open_url)
        .filter(|_| card.kind == FileKind::Loop)
        .map(|blocks| LoopBody {
            id: format!("{id}-loop"),
            blocks,
            has_key_stops: key_stops_wanted(),
        });
    let row = h_flex()
        .w_full()
        .gap(px(12.))
        .px(px(8.))
        .py(px(8.))
        .items_center()
        .child(badge)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(theme::text_label())
                        .text_color(theme::text())
                        .child(card.name.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                        .child(file_subtitle(card)),
                ),
        )
        .child(icon(IconName::ExternalLink, 14., theme::text_muted()))
        .children(button);
    v_flex()
        .id(ElementId::Name(id.into()))
        .debug_selector(|| FILE_CARD_TAG.into())
        .aria_label(file_label(card))
        // macOS leaves out what is inside a button.
        .role(
            match loop_body
                .as_ref()
                .is_some_and(|body| has_links(&body.blocks))
            {
                true => Role::Group,
                false => Role::Button,
            },
        )
        .relative()
        .overflow_hidden()
        .w_full()
        .max_w(px(if loop_body.is_some() {
            LOOP_CARD_WIDTH
        } else {
            FILE_CARD_WIDTH
        }))
        .rounded(px(10.))
        .bg(theme::surface())
        .cursor_pointer()
        .hover(|card| card.bg(theme::row_hover()))
        .map(|card_view| {
            if card.kind.is_document() {
                card_view.child(row).children(preview)
            } else {
                card_view.children(preview).child(row)
            }
        })
        .children(loop_body)
        .when_some(progress, |card, fraction| {
            card.child(
                div()
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .h(px(SAVE_PROGRESS_HEIGHT))
                    .w(relative(fraction))
                    .bg(theme::accent()),
            )
        })
        .on_press(move |_, window, cx| {
            if external {
                ask_before_opening(&url, open.clone(), window, cx);
            } else {
                open(window, cx);
            }
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .menu_key_as_right_click()
        .context_menu(move |popup, window, cx| {
            let popup = fill_link_menu(popup, menu_url.clone(), window, cx).when_some(
                add_tab.clone(),
                |popup, add_tab| {
                    popup.item(
                        PopupMenuItem::new(tr("chat_tabs.add"))
                            .icon(menu_icon(IconName::Plus))
                            .on_click(move |_, _, cx| add_tab(index, cx)),
                    )
                },
            );
            let Some(download) = download.clone() else {
                return popup;
            };
            popup.item(
                PopupMenuItem::new(tr("image_menu.download"))
                    .icon(menu_icon(IconName::Download))
                    .on_click(move |_, _, cx| download(index, cx)),
            )
        })
        .into_any_element()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Placement {
    Remote(usize),
    Local(usize),
}

fn local_image_index(url: &str) -> Option<usize> {
    url.strip_prefix(LOCAL_IMAGE_PREFIX)?
        .strip_suffix(LOCAL_IMAGE_SUFFIX)?
        .parse::<usize>()
        .ok()?
        .checked_sub(1)
}

fn placement(url: &str, images: &[ImageRef], local_count: usize) -> Option<Placement> {
    if let Some(index) = images.iter().position(|image| image.url == url) {
        return Some(Placement::Remote(index));
    }
    local_image_index(url)
        .filter(|index| *index < local_count)
        .map(Placement::Local)
}

fn placements(blocks: &[Block], images: &[ImageRef], local_count: usize) -> Vec<Placement> {
    fn visit(block: &Block, place: &mut impl FnMut(&str)) {
        match block {
            Block::Image { url } => place(url),
            Block::List { items, .. } => {
                items.iter().flatten().for_each(|child| visit(child, place))
            }
            Block::Indent { children, .. } => children.iter().for_each(|child| visit(child, place)),
            _ => {}
        }
    }

    let mut placed = Vec::new();
    let mut place = |url: &str| placed.extend(placement(url, images, local_count));
    for block in blocks {
        visit(block, &mut place);
        // Only top-level tables use the cell image renderer in message_body.
        for url in table_images(block) {
            place(url);
        }
    }
    placed
}

/// The width an image in a table cell is drawn at, as `message_body` places it.
pub fn table_image_width(
    url: &str,
    images: &[ImageRef],
    local_images: &[LocalImage],
    sent_previews: &[LocalImage],
    directory: &Directory,
) -> Option<f32> {
    Some(match placement(url, images, local_images.len())? {
        Placement::Remote(position) => {
            let preview = sent_preview(images, position, sent_previews);
            image_size(&images[position], directory, preview).0
        }
        Placement::Local(position) => fit_image(local_images[position].size).0,
    })
}

fn draws_images(block: &Block) -> bool {
    matches!(block, Block::Image { .. }) || !table_images(block).is_empty()
}

pub fn message_body(
    blocks: &[Block],
    images: &[ImageRef],
    local_images: &[LocalImage],
    sent_previews: &[LocalImage],
    id: &str,
    own: bool,
    directory: &Directory,
    open_image: Option<&ImageActions>,
    cx: &App,
) -> Vec<AnyElement> {
    message_body_with_trailing_room(
        blocks,
        images,
        local_images,
        sent_previews,
        id,
        own,
        None,
        directory,
        open_image,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn message_body_with_trailing_room(
    blocks: &[Block],
    images: &[ImageRef],
    local_images: &[LocalImage],
    sent_previews: &[LocalImage],
    id: &str,
    own: bool,
    trailing_room: Option<usize>,
    directory: &Directory,
    open_image: Option<&ImageActions>,
    cx: &App,
) -> Vec<AnyElement> {
    message_body_with_table_layouts(
        blocks,
        images,
        local_images,
        sent_previews,
        id,
        own,
        trailing_room,
        &[],
        directory,
        open_image,
        cx,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn message_body_with_table_layouts(
    blocks: &[Block],
    images: &[ImageRef],
    local_images: &[LocalImage],
    sent_previews: &[LocalImage],
    id: &str,
    own: bool,
    trailing_room: Option<usize>,
    table_layouts: &[Option<TableLayout>],
    directory: &Directory,
    open_image: Option<&ImageActions>,
    cx: &App,
) -> Vec<AnyElement> {
    // The same picture can stand in a message twice.
    let placed = Cell::new(0);
    let placed_view = |url: &str, key: &str| -> Option<AnyElement> {
        let nth = placed.replace(placed.get() + 1);
        match placement(url, images, local_images.len())? {
            Placement::Remote(position) => Some(image_view(
                &images[position],
                format!("{key}-image-{position}-{nth}"),
                directory,
                open_image,
                sent_preview(images, position, sent_previews),
            )),
            Placement::Local(position) => Some(local_image_view(
                &local_images[position],
                format!("{key}-local-image-{position}-{nth}"),
            )),
        }
    };
    let needs_split = |index: usize, block: &Block| {
        draws_images(block)
            || (matches!(block, Block::Table { .. })
                && table_layouts.get(index).and_then(Option::as_ref).is_some())
    };
    if !blocks
        .iter()
        .enumerate()
        .any(|(index, block)| needs_split(index, block))
    {
        return vec![render_blocks_with_images(
            blocks,
            id,
            own,
            trailing_room,
            cx,
            &placed_view,
        )];
    }
    let mut elements = Vec::new();
    let mut run_start = 0;
    let render_run = |start: usize, end: usize, room: Option<usize>, elements: &mut Vec<_>| {
        if end > start {
            let part_id = format!("{id}-part-{start}");
            elements.push(render_blocks_with_images(
                &blocks[start..end],
                &part_id,
                own,
                room,
                cx,
                &placed_view,
            ));
        }
    };
    for (index, block) in blocks.iter().enumerate() {
        if !needs_split(index, block) {
            continue;
        }
        render_run(run_start, index, None, &mut elements);
        run_start = index + 1;
        match block {
            Block::Image { url } => elements.extend(placed_view(url, id)),
            Block::Table { header, rows } => {
                let table_id = format!("{id}-table-{index}");
                elements.push(render_table_with_layout(
                    *header,
                    rows,
                    &table_id,
                    own,
                    false,
                    table_layouts.get(index).and_then(Option::as_ref),
                    cx,
                    &|url| {
                        let width =
                            table_image_width(url, images, local_images, sent_previews, directory)?;
                        Some((placed_view(url, &table_id)?, width))
                    },
                ));
            }
            _ => {}
        }
    }
    render_run(run_start, blocks.len(), trailing_room, &mut elements);
    elements
}

pub fn attachments_view(
    blocks: &[Block],
    images: &[ImageRef],
    local_images: &[LocalImage],
    sent_previews: &[LocalImage],
    files: &[FileCard],
    id: &str,
    directory: &Directory,
    file_actions: Option<&FileActions>,
    open_image: Option<&ImageActions>,
) -> Option<Div> {
    let placed = placements(blocks, images, local_images.len());
    let unplaced_images: Vec<(usize, &ImageRef)> = images
        .iter()
        .enumerate()
        .filter(|(index, _)| !placed.contains(&Placement::Remote(*index)))
        .collect();
    let unplaced_local: Vec<(usize, &LocalImage)> = local_images
        .iter()
        .enumerate()
        .filter(|(index, _)| !placed.contains(&Placement::Local(*index)))
        .collect();
    if unplaced_images.is_empty() && unplaced_local.is_empty() && files.is_empty() {
        return None;
    }
    Some(
        v_flex()
            .gap(px(6.))
            .items_start()
            .children(unplaced_images.into_iter().map(|(index, image)| {
                image_view(
                    image,
                    format!("{id}-image-{index}"),
                    directory,
                    open_image,
                    sent_preview(images, index, sent_previews),
                )
            }))
            .children(
                unplaced_local.into_iter().map(|(index, image)| {
                    local_image_view(image, format!("{id}-local-image-{index}"))
                }),
            )
            .children(files.iter().enumerate().map(|(index, card)| {
                file_view(
                    card,
                    format!("{id}-file-{index}"),
                    index,
                    file_actions,
                    directory,
                )
            })),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        IMAGE_FALLBACK, Placement, file_subtitle, fit_image, fit_image_within, local_image_index,
        placement, placements, sent_preview,
    };
    use crate::render::{Block, TableCell};
    use crate::rows::LocalImage;
    use teams_core::{FileCard, FileKind, ImageRef};

    fn image_ref(url: &str) -> ImageRef {
        ImageRef {
            id: url.into(),
            url: url.into(),
            width: None,
            height: None,
            alt: None,
        }
    }

    fn image_block(url: &str) -> Block {
        Block::Image { url: url.into() }
    }

    #[test]
    fn sent_previews_follow_the_uploaded_images_and_skip_gifs() {
        let gif = "https://media.giphy.com/media/x/giphy.gif";
        let images = [image_ref("hosted-a"), image_ref(gif), image_ref("hosted-b")];
        let previews: Vec<LocalImage> = [(1, 1), (2, 2)]
            .into_iter()
            .map(|size| LocalImage {
                image: std::sync::Arc::new(gpui_kit::Image::empty()),
                size: Some(size),
            })
            .collect();
        let size_at =
            |position| sent_preview(&images, position, &previews).and_then(|preview| preview.size);
        assert_eq!(size_at(0), Some((1, 1)));
        assert_eq!(size_at(1), None);
        assert_eq!(size_at(2), Some((2, 2)));
    }

    #[test]
    fn hosted_content_urls_map_to_zero_based_local_indices() {
        assert_eq!(local_image_index("../hostedContents/2/$value"), Some(1));
        assert_eq!(local_image_index("../hostedContents/0/$value"), None);
        assert_eq!(local_image_index("https://x/y"), None);
    }

    #[test]
    fn placed_images_are_found_by_url_before_local_indices() {
        let images = [image_ref("a"), image_ref("b")];
        let blocks = [
            image_block("b"),
            image_block("../hostedContents/2/$value"),
            image_block("../hostedContents/9/$value"),
            image_block("missing"),
        ];
        assert_eq!(
            placements(&blocks, &images, 2),
            vec![Placement::Remote(1), Placement::Local(1)]
        );
        assert_eq!(placement("a", &images, 0), Some(Placement::Remote(0)));
    }

    #[test]
    fn nested_list_pictures_do_not_repeat_as_loose_attachments() {
        let images = [image_ref("loose"), image_ref("listed")];
        let list = Block::List {
            ordered: false,
            start: 1,
            items: vec![
                vec![image_block("listed")],
                vec![Block::List {
                    ordered: true,
                    start: 1,
                    items: vec![vec![image_block("../hostedContents/1/$value")]],
                }],
            ],
        };
        assert_eq!(
            placements(&[list], &images, 1),
            vec![Placement::Remote(1), Placement::Local(0)]
        );
    }

    #[test]
    fn an_image_in_a_table_cell_counts_as_placed() {
        let images = [image_ref("a"), image_ref("b")];
        let table = Block::Table {
            header: false,
            rows: vec![vec![TableCell {
                place: Default::default(),
                inline: Default::default(),
                images: vec!["b".into()],
                align: Default::default(),
            }]],
        };
        assert_eq!(placements(&[table], &images, 0), vec![Placement::Remote(1)]);
    }

    #[test]
    fn wide_images_shrink_to_the_max_width_keeping_aspect() {
        assert_eq!(fit_image(Some((720, 360))), (360., 180.));
    }

    #[test]
    fn gifs_and_stickers_are_capped_at_250_high() {
        assert_eq!(fit_image_within(Some((300, 500)), 250.), (150., 250.));
    }

    #[test]
    fn tall_images_shrink_to_the_max_height() {
        assert_eq!(fit_image(Some((300, 600))), (150., 300.));
    }

    #[test]
    fn small_images_keep_their_size() {
        assert_eq!(fit_image(Some((200, 100))), (200., 100.));
    }

    #[test]
    fn unknown_or_empty_sizes_use_the_fallback() {
        assert_eq!(fit_image(None), IMAGE_FALLBACK);
        assert_eq!(fit_image(Some((0, 10))), IMAGE_FALLBACK);
    }

    #[test]
    fn thin_images_keep_a_clickable_side() {
        assert_eq!(fit_image(Some((3000, 10))), (360., 48.));
    }

    #[test]
    fn subtitle_adds_the_size_when_known() {
        let card = FileCard {
            name: "a.pdf".into(),
            kind: FileKind::Pdf,
            content_type: None,
            size: Some(2048),
            open_url: String::new(),
        };
        assert_eq!(file_subtitle(&card), "PDF document \u{b7} 2 KB");
        let unknown = FileCard { size: None, ..card };
        assert_eq!(file_subtitle(&unknown), "PDF document");
    }

    struct OneFile {
        external: bool,
        opened: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl gpui_kit::Render for OneFile {
        fn render(
            &mut self,
            _: &mut gpui_kit::Window,
            _: &mut gpui_kit::Context<Self>,
        ) -> impl gpui_kit::IntoElement {
            let card = FileCard {
                name: "photo.png".into(),
                kind: FileKind::Image,
                content_type: None,
                size: None,
                open_url: "https://fabrikam.example/photo.png".into(),
            };
            let opened = self.opened.clone();
            let actions = super::FileActions {
                states: vec![None],
                activate: std::rc::Rc::new(|_, _| {}),
                add_tab: None,
                preview: std::rc::Rc::new(move |_, _, _| {
                    opened.set(opened.get() + 1);
                    true
                }),
                video: None,
                external: self.external,
            };
            super::file_view(&card, "one".into(), 0, Some(&actions), &Default::default())
        }
    }

    #[gpui_kit::test]
    fn a_file_from_outside_opens_only_after_a_question(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{AppContext as _, VisualTestContext, WindowOptions};
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        for external in [false, true] {
            let opened = std::rc::Rc::new(std::cell::Cell::new(0));
            let (handle, _) = cx
                .update(|cx| {
                    let opened = opened.clone();
                    gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                        cx.new(|_| OneFile { external, opened })
                    })
                })
                .unwrap();
            let mut visual = VisualTestContext::from_window(handle, cx);
            let click = |visual: &mut VisualTestContext, tag: &'static str| {
                visual.run_until_parked();
                visual.update(|window, cx| window.render_frame(cx));
                let bounds = visual.debug_bounds(tag).unwrap();
                visual.simulate_click(bounds.center(), Default::default());
                visual.run_until_parked();
            };
            click(&mut visual, super::FILE_CARD_TAG);
            assert_eq!(opened.get(), usize::from(!external));
            if external {
                click(&mut visual, super::EXTERNAL_FILE_OPEN_TAG);
                assert_eq!(opened.get(), 1);
            }
        }
    }
}
