use super::file_badge::{file_badge_for_name, kind_description};
use crate::i18n::tr;
use crate::views::image_memory::{bounded, preview};
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{FileCard, FileKind, ImageRef, external_image_url};

use super::image_menu::{ImageShare, with_image_menu};
use super::widgets::{icon, symbol};
use crate::data::Directory;
use crate::downloads::{self, DownloadState};
use crate::format;
use crate::inline_video;
use crate::remote_image;
use crate::render::{Block, render_blocks_with_images, render_table, table_images};
use crate::rows::LocalImage;
use crate::theme;

pub const IMAGE_MAX_WIDTH: f32 = 360.;
const IMAGE_MAX_HEIGHT: f32 = 300.;
const IMAGE_MIN_SIDE: f32 = 48.;
const IMAGE_FALLBACK: (f32, f32) = (240., 160.);
const IMAGE_RADIUS: f32 = 10.;
const FILE_CARD_WIDTH: f32 = 300.;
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
    pub message_id: String,
    pub states: Vec<Option<DownloadState>>,
    pub activate: FileActivate,
    pub preview: FilePreview,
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
                    frame.on_click(move |_, _, cx| (actions.open)(&image, cx))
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
                    .text_size(px(11.))
                    .text_color(theme::text_muted())
                    .child(tr("attachments.loading_image")),
            )
            .into_any_element();
    };
    let path = entry.path.clone();
    let share = open_image.and_then(|actions| actions.share.clone());
    let (image, open_image) = (image.clone(), open_image.cloned());
    let frame = frame
        .cursor_pointer()
        .when_some(sent_preview, |frame, sent| {
            frame.child(
                div()
                    .absolute()
                    .inset_0()
                    .child(local_image(sent, format!("{image_id}-sent").into())),
            )
        })
        .child(
            img(preview(entry.path.clone()))
                .id(image_id)
                .size_full()
                .rounded(px(IMAGE_RADIUS))
                .object_fit(ObjectFit::Cover),
        )
        .when(clip, |frame| frame.child(play_badge()))
        .on_click({
            let path = path.clone();
            move |_, _, cx| match &open_image {
                Some(actions) => (actions.open)(&image, cx),
                None => cx.open_with_system(&path),
            }
        });
    with_image_menu(frame, path, share).into_any_element()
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
    let clickable = look.clickable;
    let button = div()
        .id(ElementId::Name(id.into()))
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
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            if clickable {
                activate(index, cx);
            }
        });
    match look.percent {
        Some(percent) => button.child(
            div()
                .text_size(px(11.))
                .text_color(theme::text_muted())
                .child(downloads::percent_label(percent)),
        ),
        None => button.child(symbol(look.symbol, 16., theme::text_muted())),
    }
}

fn file_preview(card: &FileCard, id: &str, directory: &Directory) -> Option<Stateful<Div>> {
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
                if inline_video::play(play_key.clone(), &content_url, window, cx) {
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

struct VoicePlayback {
    generation: u64,
    key: String,
    card_id: String,
    url: String,
    child: std::process::Child,
    started_at: std::time::Instant,
    offset_secs: f32,
    /// `0.0` when duration is unknown so elapsed time still ticks upward.
    total_secs: f32,
}

static NEXT_VOICE_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn voice_playback_slot() -> &'static std::sync::Mutex<Option<VoicePlayback>> {
    static PLAYING: std::sync::OnceLock<std::sync::Mutex<Option<VoicePlayback>>> =
        std::sync::OnceLock::new();
    PLAYING.get_or_init(|| std::sync::Mutex::new(None))
}

/// Returns `(elapsed_secs, total_secs)` if this card is currently playing, clearing finished processes.
/// Matches `saved_key` when download history still has the path, otherwise falls back to `(card_id, url)`.
fn voice_playback_progress(
    saved_key: Option<&str>,
    card_id: &str,
    url: &str,
) -> Option<(u64, f32, f32)> {
    let mut current = voice_playback_slot().lock().ok()?;
    if let Some(active) = current.as_mut() {
        if let Ok(Some(_)) = active.child.try_wait() {
            current.take();
            return None;
        }
        let matches = match saved_key {
            Some(key) => active.key == key && active.card_id == card_id,
            None => active.card_id == card_id && active.url == url,
        };
        if matches {
            let raw_elapsed = active.offset_secs + active.started_at.elapsed().as_secs_f32();
            let elapsed = if active.total_secs > 0.0 {
                raw_elapsed.min(active.total_secs)
            } else {
                raw_elapsed
            };
            return Some((active.generation, elapsed, active.total_secs));
        }
    }
    None
}

pub fn stop_voice_playback() {
    if let Ok(mut current) = voice_playback_slot().lock()
        && let Some(mut active) = current.take()
    {
        let _ = active.child.kill();
        let _ = active.child.wait();
    }
}

fn start_voice_playback(
    path: &std::path::Path,
    key: &str,
    card_id: &str,
    url: &str,
    offset_secs: f32,
    total_secs: f32,
) -> Option<u64> {
    let Ok(mut current) = voice_playback_slot().lock() else {
        return None;
    };
    if let Some(mut active) = current.take() {
        let _ = active.child.kill();
        let _ = active.child.wait();
    }
    let mut cmd = std::process::Command::new("ffplay");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.args([
        "-nodisp",
        "-autoexit",
        "-loglevel",
        "quiet",
        "-protocol_whitelist",
        "file",
        "-f",
        "mov",
    ]);
    if offset_secs > 0.05 {
        cmd.args(["-ss", &format!("{offset_secs:.2}")]);
    }
    cmd.arg("-i")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    match cmd.spawn() {
        Ok(child) => {
            let generation = NEXT_VOICE_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            *current = Some(VoicePlayback {
                generation,
                key: key.to_owned(),
                card_id: card_id.to_owned(),
                url: url.to_owned(),
                child,
                started_at: std::time::Instant::now(),
                offset_secs,
                total_secs,
            });
            Some(generation)
        }
        Err(error) => {
            app_base::diagnostics::record(&format!("voice playback unavailable (ffplay): {error}"));
            None
        }
    }
}

fn parse_voice_duration_secs(name: &str) -> Option<f32> {
    // Matches "Voice message (M:SS).m4a"
    if let Some(start) = name.rfind('(')
        && let Some(end) = name[start + 1..].find(')')
        && let Some((m, s)) = name[start + 1..start + 1 + end].split_once(':')
        && let (Ok(mins), Ok(secs)) = (m.parse::<u32>(), s.parse::<u32>())
    {
        return mins
            .checked_mul(60)
            .and_then(|total| total.checked_add(secs))
            .map(|total| total.max(1) as f32);
    }
    None
}

fn format_voice_time(secs: f32) -> String {
    let total = secs.round().max(0.0) as u32;
    format!("{}:{:02}", total / 60, total % 60)
}

fn spawn_voice_ticker(
    generation: u64,
    saved_key: Option<String>,
    card_id: String,
    url: String,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, async move |cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let active = voice_playback_progress(saved_key.as_deref(), &card_id, &url)
                    .is_some_and(|(active_gen, _, _)| active_gen == generation);
                let _ = cx.update(|window, _| window.refresh());
                if !active {
                    break;
                }
            }
        })
        .detach();
}

const VOICE_BAR_WIDTH: f32 = 160.;

fn file_view(
    card: &FileCard,
    id: String,
    index: usize,
    actions: Option<&FileActions>,
    directory: &Directory,
) -> AnyElement {
    let is_voice = card.content_type.as_deref() == Some(teams_core::AUDIO_CARD_TYPE);
    let state = actions
        .and_then(|actions| actions.states.get(index))
        .and_then(Option::as_ref);
    let saved_path = match state {
        Some(DownloadState::Saved(path)) => Some(path.clone()),
        _ => None,
    };
    let voice_saved_key = saved_path
        .as_ref()
        .map(|path| format!("{}|{}", path.display(), card.open_url));
    let voice_card_id = actions
        .map(|actions| format!("{}|{index}", actions.message_id))
        .unwrap_or_else(|| id.clone());
    let voice_progress = is_voice
        .then(|| voice_playback_progress(voice_saved_key.as_deref(), &voice_card_id, &card.open_url))
        .flatten()
        .map(|(_, elapsed, total)| (elapsed, total));
    let is_playing = voice_progress.is_some();
    let known_duration = parse_voice_duration_secs(&card.name);
    let total_secs = known_duration.unwrap_or(0.0);
    let badge: AnyElement = if is_voice {
        let play_key = voice_saved_key.clone();
        let play_card_id = voice_card_id.clone();
        let play_url = card.open_url.clone();
        let play_path = saved_path.clone();
        let activate = actions.map(|actions| actions.activate.clone());
        h_flex()
            .id(ElementId::Name(format!("{id}-voice-play").into()))
            .size(px(FILE_BADGE_SIZE))
            .flex_none()
            .rounded_full()
            .items_center()
            .justify_center()
            .bg(if is_playing {
                theme::red()
            } else {
                theme::accent()
            })
            .cursor_pointer()
            .hover(|b| b.opacity(0.85))
            .child(if is_playing {
                symbol("stop_circle", 18., theme::white()).into_any_element()
            } else {
                icon(IconName::Play, 16., theme::white()).into_any_element()
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                if voice_playback_progress(play_key.as_deref(), &play_card_id, &play_url).is_some()
                {
                    stop_voice_playback();
                    window.refresh();
                } else if let Some(path) = play_path.as_ref().filter(|path| path.exists()) {
                    let key = play_key
                        .clone()
                        .unwrap_or_else(|| format!("{}|{}", path.display(), play_url));
                    if let Some(generation) = start_voice_playback(
                        path,
                        &key,
                        &play_card_id,
                        &play_url,
                        0.0,
                        total_secs,
                    ) {
                        spawn_voice_ticker(
                            generation,
                            play_key.clone(),
                            play_card_id.clone(),
                            play_url.clone(),
                            window,
                            cx,
                        );
                    }
                    window.refresh();
                } else if let Some(activate) = &activate {
                    activate(index, cx);
                }
            })
            .into_any_element()
    } else {
        file_badge_for_name(card.kind, &card.name, FILE_BADGE_SIZE).into_any_element()
    };
    let content_col: AnyElement = if is_voice {
        let (elapsed, total) = voice_progress.unwrap_or((0.0, total_secs));
        let frac = if known_duration.is_some() {
            (elapsed / total.max(1.0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let time_text = if is_playing {
            if total > 0.0 {
                format!(
                    "{} / {}",
                    format_voice_time(elapsed),
                    format_voice_time(total)
                )
            } else {
                format_voice_time(elapsed)
            }
        } else if saved_path.is_some() {
            app_base::ui_locale::tr_with(
                "attachments.voice_seek_hint",
                &[("time", &format_voice_time(total))],
            )
        } else {
            app_base::ui_locale::tr_with(
                "attachments.voice_download_hint",
                &[("time", &format_voice_time(total))],
            )
        };
        let segments = 10usize;
        let bar = h_flex()
            .id(ElementId::Name(format!("{id}-voice-seek").into()))
            .w(px(VOICE_BAR_WIDTH))
            .h(px(16.))
            .gap(px(2.))
            .items_center()
            .children((0..segments).map(|seg| {
                let seg_frac = (seg as f32 + 0.5) / segments as f32;
                let filled = is_playing && frac >= seg_frac;
                let seek_secs = total_secs * (seg as f32 / segments as f32);
                let seek_path = saved_path.clone();
                let seek_key = voice_saved_key.clone();
                let seek_card_id = voice_card_id.clone();
                let seek_url = card.open_url.clone();
                div()
                    .id(ElementId::Name(format!("{id}-voice-seg-{seg}").into()))
                    .flex_1()
                    .h(px(14.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(div().w_full().h(px(4.)).rounded_full().bg(if filled {
                        theme::red()
                    } else {
                        theme::text_muted().opacity(0.32)
                    }))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        let Some(path) = seek_path.as_ref().filter(|path| path.exists()) else {
                            return;
                        };
                        if total_secs <= 0.0 {
                            return;
                        }
                        let key = seek_key
                            .clone()
                            .unwrap_or_else(|| format!("{}|{}", path.display(), seek_url));
                        if let Some(generation) = start_voice_playback(
                            path,
                            &key,
                            &seek_card_id,
                            &seek_url,
                            seek_secs,
                            total_secs,
                        ) {
                            spawn_voice_ticker(
                                generation,
                                seek_key.clone(),
                                seek_card_id.clone(),
                                seek_url.clone(),
                                window,
                                cx,
                            );
                        }
                        window.refresh();
                    })
            }));
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.))
            .child(bar)
            .child(
                div()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(theme::text_muted())
                    .child(time_text),
            )
            .into_any_element()
    } else {
        v_flex()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .truncate()
                    .text_size(px(13.))
                    .text_color(theme::text())
                    .child(card.name.clone()),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(theme::text_muted())
                    .child(file_subtitle(card)),
            )
            .into_any_element()
    };
    let url = card.open_url.clone();
    let preview_file = actions.map(|actions| actions.preview.clone());
    let progress = downloads::progress_fraction(state);
    let button = actions
        .filter(|_| !card.open_url.is_empty() && card.kind != FileKind::Loop)
        .map(|actions| save_button(state, format!("{id}-save"), index, actions.activate.clone()));
    let preview = file_preview(card, &id, directory);
    let row = h_flex()
        .w_full()
        .gap(px(12.))
        .px(px(8.))
        .py(px(8.))
        .items_center()
        .child(badge)
        .child(content_col)
        .when(!is_voice, |row| {
            row.child(icon(IconName::ExternalLink, 14., theme::text_muted()))
        })
        .children(button);
    v_flex()
        .id(ElementId::Name(id.into()))
        .relative()
        .overflow_hidden()
        .w_full()
        .max_w(px(FILE_CARD_WIDTH))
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
        .on_click(move |_, window, cx| {
            if is_voice {
                return;
            }
            if !preview_file
                .as_ref()
                .is_some_and(|preview| preview(index, window, cx))
            {
                app_base::open_link::open_url(cx, &url)
            }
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
    let placed_view = |url: &str, key: &str| -> Option<AnyElement> {
        match placement(url, images, local_images.len())? {
            Placement::Remote(position) => Some(image_view(
                &images[position],
                format!("{key}-image-{position}"),
                directory,
                open_image,
                sent_preview(images, position, sent_previews),
            )),
            Placement::Local(position) => Some(local_image_view(
                &local_images[position],
                format!("{key}-local-image-{position}"),
            )),
        }
    };
    if !blocks.iter().any(draws_images) {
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
        if !draws_images(block) {
            continue;
        }
        render_run(run_start, index, None, &mut elements);
        run_start = index + 1;
        match block {
            Block::Image { url } => elements.extend(placed_view(url, id)),
            Block::Table { header, rows } => {
                let table_id = format!("{id}-table-{index}");
                elements.push(render_table(
                    *header,
                    rows,
                    &table_id,
                    own,
                    false,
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
}
