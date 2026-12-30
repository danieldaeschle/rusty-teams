use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use app_ui_kit::render::{CODE_ROW_HEIGHT, highlight_styles, render_code_row};
use app_ui_kit::spinner::spinner;
use app_ui_kit::spoken::{read_heading, read_news};
use gpui_kit::base::{AutoScroll, Scrollbar};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::input::{Copy, SelectAll};
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::*;
use teams_core::{FileCard, FileKind, preview_language};

mod markdown_preview;

use self::markdown_preview::{MarkdownPreview, PreviewToggle, Source};
use super::file_badge::file_badge;
use crate::app_state::AppState;
use crate::backend::Engine;
use crate::channel_files::DownloadSource;
use crate::demo::{DEMO_FILE_TEXT, DEMO_MARKDOWN_TEXT};
use crate::i18n::{tr, tr_with};
use crate::notice::short_error;
use crate::runtime;
use crate::theme;

// Under the 4 MB download chunk, so a card with no size never fetches more than one chunk.
const PREVIEW_MAX_BYTES: u64 = 3 * 1024 * 1024;
const TAB_WIDTH: &str = "    ";
const DIALOG_WIDTH: f32 = 1100.;
const LIST_PAD_Y: f32 = 8.;
const BIDI_SHOWN_AS: char = '\u{FFFD}';

/// GPUI reorders text after these (Trojan Source), so they are shown as U+FFFD.
fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// The byte offset in `raw` (the original line) of byte `column` in the line as shown.
fn raw_column(raw: &str, column: usize) -> usize {
    let mut shown = 0;
    for (at, c) in raw.char_indices() {
        let width = match c {
            '\t' => TAB_WIDTH.len(),
            c if is_bidi_control(c) => BIDI_SHOWN_AS.len_utf8(),
            c => c.len_utf8(),
        };
        if column < shown + width {
            // Inside an expanded tab: past its middle counts as including it.
            return if (column - shown) * 2 > width {
                at + c.len_utf8()
            } else {
                at
            };
        }
        shown += width;
    }
    raw.len()
}

struct Line {
    text: SharedString,
    /// The line as in the file, when showing it changed it (tab, bidi control).
    raw: Option<SharedString>,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
}

/// A spot in the file: line index, byte offset in that line.
type Pos = (usize, usize);
/// Where a drag began and where it is now; not in order.
type Selection = (Pos, Pos);

/// Double click: the word at `position` (chat's word rule); more clicks: the whole line.
fn multi_click_selection(text: &str, (line, column): Pos, click_count: usize) -> Selection {
    let (start, end) = if click_count == 2 {
        gpui_kit::base::word_range_at(text, column)
            .map_or((column, column), |word| (word.start, word.end))
    } else {
        (0, text.len())
    };
    ((line, start), (line, end))
}

fn ordered((anchor, focus): Selection) -> Selection {
    if anchor <= focus {
        (anchor, focus)
    } else {
        (focus, anchor)
    }
}

/// The bytes of line `line`, of `len` bytes, that the ordered selection `(start, end)` covers.
fn line_span((start, end): Selection, line: usize, len: usize) -> Range<usize> {
    let from = if line == start.0 { start.1 } else { 0 };
    let to = if line == end.0 { end.1 } else { len };
    from.min(to)..to
}

fn select_all(lines: &[Line]) -> Selection {
    let last = lines.len().saturating_sub(1);
    (
        (0, 0),
        (last, lines.get(last).map_or(0, |line| line.text.len())),
    )
}

fn selected_text(lines: &[Line], selection: Selection) -> String {
    let (start, end) = ordered(selection);
    (start.0..=end.0.min(lines.len().saturating_sub(1)))
        .map(|index| {
            let line = &lines[index];
            let span = line_span((start, end), index, line.text.len());
            match &line.raw {
                Some(raw) => &raw[raw_column(raw, span.start)..raw_column(raw, span.end)],
                None => &line.text[span],
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

enum Phase {
    Loading,
    Ready(Vec<Line>),
    TooLarge,
    CantPreview,
    Failed(String),
}

struct TextViewer {
    phase: Phase,
    list: ListState,
    /// The viewer's own selection: the rows are virtualized, so the window's text selection
    /// would only reach the rows that are built.
    selection: Option<Selection>,
    dragging: bool,
    pointer: Point<Pixels>,
    auto_scroll: AutoScroll,
    /// The laid out text of the rows painted lately, by line.
    layouts: Rc<RefCell<HashMap<usize, TextLayout>>>,
    /// The list width the row height estimate was last set for.
    hinted_width: Rc<std::cell::Cell<Pixels>>,
    abort: Option<tokio::task::AbortHandle>,
    download: Rc<dyn Fn(&mut Window, &mut App)>,
    open_url: String,
    focus: FocusHandle,
    _load: Option<Task<()>>,
    preview: MarkdownPreview,
}

impl Drop for TextViewer {
    /// Closing the dialog does not run `on_close`, so the download stops here.
    fn drop(&mut self) {
        for abort in self.abort.iter().chain(self.preview.abort()) {
            abort.abort();
        }
        self.preview.cancel();
    }
}

/// The write side of the download: appends to `buffer` until the file would pass the limit.
fn append_capped(buffer: &mut Vec<u8>, chunk: &[u8], max_bytes: u64) -> std::io::Result<()> {
    if (buffer.len() + chunk.len()) as u64 > max_bytes {
        return Err(std::io::ErrorKind::FileTooLarge.into());
    }
    buffer.extend_from_slice(chunk);
    Ok(())
}

/// Downloads a file into memory. One over `max_bytes` fails with [`is_too_large`].
pub(super) async fn download_capped(
    engine: &Engine,
    open_url: &str,
    source: &DownloadSource,
    max_bytes: u64,
) -> teams_core::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let write = |chunk: &[u8]| append_capped(&mut bytes, chunk, max_bytes);
    match source {
        DownloadSource::Share => engine.download_file(open_url, write, |_| {}).await,
        DownloadSource::Library(file) => engine.download_library_file(file, write, |_| {}).await,
    }
    .map(|_| bytes)
}

pub(super) fn is_too_large(error: &teams_core::Error) -> bool {
    matches!(error, teams_core::Error::Io(error) if error.kind() == std::io::ErrorKind::FileTooLarge)
}

pub(super) fn too_large_text(max_bytes: u64) -> String {
    let size = format!("{} MB", max_bytes / (1024 * 1024));
    tr_with("text_viewer.too_large", &[("size", &size)])
}

/// Cuts `text` into lines, with the `highlights` that fall inside each, rebased to the line.
/// Highlights must be in order, as the highlighter returns them.
pub fn split_lines<T: Clone>(
    text: &str,
    highlights: &[(Range<usize>, T)],
) -> Vec<(String, Vec<(Range<usize>, T)>)> {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let (mut start, mut cursor) = (0, 0);
    text.split('\n')
        .map(|line| {
            let (first, end) = (start, start + line.len());
            while cursor < highlights.len() && highlights[cursor].0.end <= first {
                cursor += 1;
            }
            let inside = highlights[cursor..]
                .iter()
                .take_while(|(range, _)| range.start < end)
                .map(|(range, value)| {
                    (
                        range.start.max(first) - first..range.end.min(end) - first,
                        value.clone(),
                    )
                })
                .filter(|(range, _)| !range.is_empty())
                .collect();
            start += line.len() + 1;
            (line.to_owned(), inside)
        })
        .collect()
}

/// Decodes and colours the downloaded file.
fn build(bytes: Vec<u8>, language: &str) -> Phase {
    let Some(text) = String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
    else {
        return Phase::CantPreview;
    };
    let original = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let shown = original
        .replace('\t', TAB_WIDTH)
        .replace(is_bidi_control, BIDI_SHOWN_AS.encode_utf8(&mut [0; 4]));
    let highlights = highlight_styles(&shown, language);
    // Same line breaks as `shown`, so line N is line N.
    let originals = original.strip_suffix('\n').unwrap_or(&original).split('\n');
    Phase::Ready(
        split_lines(&shown, &highlights)
            .into_iter()
            .zip(originals)
            .map(|((text, highlights), original)| Line {
                raw: (text != original).then(|| original.to_owned().into()),
                text: text.into(),
                highlights,
            })
            .collect(),
    )
}

const KEY_CONTEXT: &str = "TextViewer";

pub fn bind_keys(cx: &mut App) {
    let (select_all, copy) = if cfg!(target_os = "macos") {
        ("cmd-a", "cmd-c")
    } else {
        ("ctrl-a", "ctrl-c")
    };
    cx.bind_keys([
        KeyBinding::new(select_all, SelectAll, Some(KEY_CONTEXT)),
        KeyBinding::new(copy, Copy, Some(KEY_CONTEXT)),
    ]);
}

pub const TEXT_VIEWER_HEADER_TAG: &str = "text-viewer/header";
pub const TEXT_VIEWER_NAME_TAG: &str = "text-viewer/header/name";
pub const TEXT_VIEWER_CLOSE_TAG: &str = "text-viewer/header/close";
pub const TEXT_VIEWER_PREVIEW_TAG: &str = "text-viewer/header/preview";
pub const TEXT_VIEWER_BODY_TAG: &str = "text-viewer/body";
pub const TEXT_VIEWER_OPEN_TAG: &str = "text-viewer/body/open";
pub const TEXT_VIEWER_DOWNLOAD_TAG: &str = "text-viewer/body/download";

/// Opens the viewer for a text or code file in a dialog.
pub fn open_text_viewer(
    app: Entity<AppState>,
    card: FileCard,
    source: DownloadSource,
    download: Rc<dyn Fn(&mut Window, &mut App)>,
    window: &mut Window,
    cx: &mut App,
) {
    let viewer = cx.new(|cx| TextViewer::new(&app, &card, source, download, window, cx));
    show(viewer, card.kind, card.name, window, cx);
}

/// A viewer already holding `bytes`, in a dialog; returns its list for the scrollbar test.
#[cfg(any(test, feature = "test-support"))]
pub fn open_with_text_for_test(bytes: Vec<u8>, window: &mut Window, cx: &mut App) -> ListState {
    let viewer = cx.new(|cx| {
        let mut viewer = TextViewer::loading(Rc::new(|_, _| {}), String::new(), cx.focus_handle());
        viewer.set_phase(build(bytes, "plaintext"));
        viewer
    });
    let list = viewer.read(cx).list.clone();
    show(viewer, FileKind::Other, "x.txt".to_owned(), window, cx);
    list
}

fn show(
    viewer: Entity<TextViewer>,
    kind: FileKind,
    name: String,
    window: &mut Window,
    cx: &mut App,
) {
    let focus = viewer.read(cx).focus.clone();
    let toggle = viewer.read(cx).preview.enabled.then(|| {
        cx.new(|cx| {
            cx.observe(&viewer, |_, _, cx| cx.notify()).detach();
            PreviewToggle {
                viewer: viewer.clone(),
            }
        })
    });
    window.open_dialog(cx, move |dialog: Dialog, window, _| {
        let viewer = viewer.clone();
        let header = h_flex()
            .debug_selector(|| TEXT_VIEWER_HEADER_TAG.into())
            .w_full()
            .gap(px(10.))
            .items_center()
            .child(file_badge(kind, 24.))
            .child(
                read_heading("text-viewer-name", name.clone())
                    .debug_selector(|| TEXT_VIEWER_NAME_TAG.into())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .children(toggle.clone())
            .child(
                Button::new("text-viewer-close")
                    .debug_selector(|| TEXT_VIEWER_CLOSE_TAG.into())
                    .ghost()
                    .label(tr("common.close"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            );
        // The dialog caps its height to the window, minus its own margin.
        dialog
            .title(header)
            .accessibility_label(name.clone())
            .close_button(false)
            .w(px(DIALOG_WIDTH))
            .h(window.viewport_size().height)
            .content(move |content, _, _| content.flex_1().min_h_0().child(viewer.clone()))
    });
    // After the dialog took focus, which it remembers to give back on close. Keys go to the
    // focused element: left elsewhere they reach the composer behind the dialog.
    window.focus(&focus, cx);
}

impl TextViewer {
    fn loading(
        download: Rc<dyn Fn(&mut Window, &mut App)>,
        open_url: String,
        focus: FocusHandle,
    ) -> Self {
        TextViewer {
            phase: Phase::Loading,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            selection: None,
            dragging: false,
            pointer: Point::default(),
            auto_scroll: AutoScroll::default(),
            layouts: Rc::default(),
            hinted_width: Rc::default(),
            abort: None,
            download,
            open_url,
            focus,
            _load: None,
            preview: MarkdownPreview::new(),
        }
    }

    /// Switches between the source and the rendered Markdown.
    fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview.showing {
            self.preview.showing = false;
        } else if let Phase::Ready(lines) = &self.phase {
            self.preview.show(|| Line::file_text(lines), window, cx);
        }
        cx.notify();
    }

    fn new(
        app: &Entity<AppState>,
        card: &FileCard,
        source: DownloadSource,
        download: Rc<dyn Fn(&mut Window, &mut App)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.on_release_in(window, |this, window, cx| {
            this.preview.drop_images(Some(window), cx);
        })
        .detach();
        let language = preview_language(&card.name).unwrap_or(teams_core::PLAIN_LANGUAGE);
        let (demo, engine) = {
            let state = app.read(cx);
            (state.mode.demo, state.engine.clone())
        };
        let mut viewer = TextViewer::loading(download, card.open_url.clone(), cx.focus_handle());
        viewer.preview.enabled = language == "markdown";
        viewer.preview.source = if demo {
            Source::Demo
        } else {
            Source::Live {
                file_url: card.open_url.clone(),
                engine: engine.clone(),
            }
        };
        if card.size.is_some_and(|size| size > PREVIEW_MAX_BYTES) {
            viewer.set_phase(Phase::TooLarge);
        } else if demo {
            // shortcut: every demo file shows this Rust text, Dockerfile.dev too, only the
            // Markdown file has its own; key it by file name if demo screenshots need more.
            let text = if viewer.preview.enabled {
                DEMO_MARKDOWN_TEXT
            } else {
                DEMO_FILE_TEXT
            };
            viewer.set_phase(build(text.as_bytes().to_vec(), language));
        } else if let Some(engine) = engine {
            let url = card.open_url.clone();
            let (fetched, abort) = runtime::spawn_abortable(async move {
                download_capped(&engine, &url, &source, PREVIEW_MAX_BYTES).await
            });
            viewer.abort = Some(abort);
            viewer._load = Some(cx.spawn(async move |this, cx| {
                let phase = match fetched.await {
                    Ok(Ok(bytes)) => {
                        cx.background_spawn(async move { build(bytes, language) })
                            .await
                    }
                    Ok(Err(error)) if is_too_large(&error) => Phase::TooLarge,
                    Ok(Err(error)) => Phase::Failed(short_error(&error)),
                    Err(error) => Phase::Failed(short_error(&error)),
                };
                this.update(cx, |this, cx| {
                    this.set_phase(phase);
                    cx.notify();
                })
                .ok();
            }));
        } else {
            viewer.set_phase(Phase::CantPreview);
        }
        viewer
    }

    /// The spot in the file under `point`; above or below the built rows it is the first
    /// or last spot of the nearest one.
    fn position_at(&self, point: Point<Pixels>) -> Option<Pos> {
        let Phase::Ready(lines) = &self.phase else {
            return None;
        };
        let mut found = None;
        for index in self.list.logical_scroll_top().item_ix..lines.len() {
            let Some(mut bounds) = self.list.bounds_for_item(index) else {
                break;
            };
            // GPUI paints the rows below the list's top padding but reports them without it.
            bounds.origin.y += px(LIST_PAD_Y);
            found = Some((index, bounds));
            if point.y < bounds.bottom() {
                break;
            }
        }
        let (index, bounds) = found?;
        let text = &lines[index].text;
        if point.y < bounds.top() {
            return Some((index, 0));
        }
        if point.y >= bounds.bottom() {
            return Some((index, text.len()));
        }
        // A row not drawn since the last scroll has no usable layout: no spot until it is.
        let mut column = self
            .layouts
            .borrow()
            .get(&index)
            .filter(|layout| (layout.bounds().top() - bounds.top()).abs() < px(1.))?
            .index_for_position(point)
            .unwrap_or_else(|nearest| nearest)
            .min(text.len());
        while !text.is_char_boundary(column) {
            column -= 1;
        }
        Some((index, column))
    }

    fn start_drag(&mut self, point: Point<Pixels>, click_count: usize, cx: &mut Context<Self>) {
        if let Some(position) = self.position_at(point) {
            if let (Phase::Ready(lines), true) = (&self.phase, click_count > 1) {
                // A multi-click selects at once; no drag, so a move cannot overwrite it.
                self.selection = Some(multi_click_selection(
                    &lines[position.0].text,
                    position,
                    click_count,
                ));
                self.dragging = false;
                cx.notify();
                return;
            }
            self.selection = Some((position, position));
            self.dragging = true;
            self.pointer = point;
            cx.notify();
        }
    }

    fn extend(&mut self, cx: &mut Context<Self>) {
        if let Some(position) = self.position_at(self.pointer)
            && let Some(selection) = &mut self.selection
        {
            selection.1 = position;
        }
        cx.notify();
    }

    fn drag(&mut self, point: Point<Pixels>, pressed: bool, cx: &mut Context<Self>) {
        if !self.dragging {
            return;
        }
        if !pressed {
            return self.end_drag();
        }
        self.pointer = point;
        self.extend(cx);
        let delta = AutoScroll::compute_delta(point.y, self.list.viewport_bounds());
        self.auto_scroll.set(delta, cx, |delta, this, cx| {
            this.list.scroll_by(delta);
            this.extend(cx);
        });
    }

    fn end_drag(&mut self) {
        self.dragging = false;
        self.auto_scroll.stop();
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        if self.preview.showing {
            return;
        }
        if let Phase::Ready(lines) = &self.phase {
            self.selection = Some(select_all(lines));
            cx.notify();
        }
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if !self.preview.showing
            && let Phase::Ready(lines) = &self.phase
            && let Some(selection) = self.selection.filter(|(anchor, focus)| anchor != focus)
        {
            cx.write_to_clipboard(ClipboardItem::new_string(selected_text(lines, selection)));
        }
    }

    fn set_phase(&mut self, phase: Phase) {
        if let Phase::Ready(lines) = &phase {
            self.list.reset(lines.len());
            self.selection = None;
        }
        self.phase = phase;
    }

    /// A centred notice; with `buttons`, buttons that open the file's URL in the browser or download it.
    fn notice(&self, text: String, buttons: bool) -> AnyElement {
        let (download, url) = (self.download.clone(), self.open_url.clone());
        v_flex()
            .debug_selector(|| TEXT_VIEWER_BODY_TAG.into())
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .text_size(theme::text_label())
            .text_color(theme::text_muted())
            .child(read_news("text-viewer-notice", text))
            .children(buttons.then(|| {
                h_flex()
                    .gap(px(8.))
                    .child(
                        Button::new("text-viewer-open")
                            .debug_selector(|| TEXT_VIEWER_OPEN_TAG.into())
                            .label(tr("text_viewer.open_in_browser"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                app_base::open_link::open_url(cx, &url);
                            }),
                    )
                    .child(
                        Button::new("text-viewer-download")
                            .debug_selector(|| TEXT_VIEWER_DOWNLOAD_TAG.into())
                            .primary()
                            .label(tr("text_viewer.download"))
                            .on_click(move |_, window, cx| {
                                window.close_dialog(cx);
                                download(window, cx);
                            }),
                    )
            }))
            .into_any_element()
    }
}

impl Render for TextViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewer = cx.entity();
        {
            // Only rows painted lately are kept, so this stays small while scrolling a long file.
            let mut layouts = self.layouts.borrow_mut();
            if layouts.len() > 512 {
                layouts.clear();
            }
        }
        let body = match &self.phase {
            Phase::Ready(_) if self.preview.showing => self.preview.body(window, cx),
            Phase::Loading => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(spinner(24.))
                .into_any_element(),
            Phase::TooLarge => self.notice(too_large_text(PREVIEW_MAX_BYTES), true),
            Phase::CantPreview => self.notice(tr("text_viewer.cant_preview"), true),
            Phase::Failed(detail) => {
                self.notice(tr_with("text_viewer.failed", &[("detail", detail)]), false)
            }
            Phase::Ready(_) => div()
                .relative()
                .size_full()
                .child(
                    div()
                        .size_full()
                        .cursor(CursorStyle::IBeam)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                this.start_drag(event.position, event.click_count, cx)
                            }),
                        )
                        .child(
                            list(
                                self.list.clone(),
                                cx.processor(|this, index: usize, _, cx| match &this.phase {
                                    Phase::Ready(lines) if index < lines.len() => {
                                        let line = &lines[index];
                                        let selected =
                                            this.selection.map(ordered).and_then(|selection| {
                                                (selection.0.0..=selection.1.0)
                                                    .contains(&index)
                                                    .then(|| {
                                                        line_span(selection, index, line.text.len())
                                                    })
                                            });
                                        let layouts = this.layouts.clone();
                                        render_code_row(
                                            index + 1,
                                            lines.len(),
                                            &line.text,
                                            line.highlights.clone(),
                                            selected,
                                            move |layout| {
                                                layouts.borrow_mut().insert(index, layout);
                                            },
                                            cx,
                                        )
                                    }
                                    _ => div().into_any_element(),
                                }),
                            )
                            .size_full()
                            .py(px(LIST_PAD_Y)),
                        ),
                )
                .child({
                    // GPUI's list drops every row height, estimates too, when its width changes
                    // (the first frame included). Runs after the list's layout: put the estimate back.
                    // shortcut: on a resize this rebuilds every row's height a second time, so a
                    // file of ~1M short lines may stutter while resizing; fix in vendor's list if seen.
                    let (list, hinted) = (self.list.clone(), self.hinted_width.clone());
                    canvas(
                        move |_, _, _| {
                            let width = list.viewport_bounds().size.width;
                            if hinted.replace(width) != width {
                                list.with_uniform_item_height(px(CODE_ROW_HEIGHT));
                            }
                        },
                        move |_, _, window, _| {
                            let entity = viewer.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase.bubble() {
                                    let pressed = event.pressed_button == Some(MouseButton::Left);
                                    entity.update(cx, |this, cx| {
                                        this.drag(event.position, pressed, cx)
                                    });
                                }
                            });
                            let entity = viewer.clone();
                            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                                if phase.bubble() && event.button == MouseButton::Left {
                                    entity.update(cx, |this, _| this.end_drag());
                                }
                            });
                        },
                    )
                    .absolute()
                })
                .child(Scrollbar::vertical(&self.list))
                .into_any_element(),
        };
        div()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::copy))
            .size_full()
            .rounded(px(8.))
            .overflow_hidden()
            .bg(theme::code_surface())
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the gpui glob there carries gpui's `test` attribute.
    use super::{
        Line, PREVIEW_MAX_BYTES, Phase, append_capped, build, multi_click_selection, select_all,
        selected_text, split_lines,
    };

    #[test]
    fn double_click_picks_a_word_and_triple_click_the_line() {
        let text = "héllo, wörld!";
        // "é" takes two bytes: "héllo" is 0..6, "wörld" is 8..14.
        assert_eq!(multi_click_selection(text, (4, 3), 2), ((4, 0), (4, 6)));
        assert_eq!(multi_click_selection(text, (4, 10), 2), ((4, 8), (4, 14)));
        assert_eq!(
            multi_click_selection(text, (4, 10), 3),
            ((4, 0), (4, text.len()))
        );
        // Past the end or on an empty line: nothing to pick, no panic.
        assert_eq!(
            multi_click_selection(text, (4, text.len()), 2),
            ((4, 15), (4, 15))
        );
        assert_eq!(multi_click_selection("", (0, 0), 2), ((0, 0), (0, 0)));
        assert_eq!(multi_click_selection("", (0, 0), 3), ((0, 0), (0, 0)));
    }

    fn lines(texts: &[&str]) -> Vec<Line> {
        texts
            .iter()
            .map(|text| Line {
                text: (*text).to_owned().into(),
                raw: None,
                highlights: vec![],
            })
            .collect()
    }

    #[test]
    fn selected_text_cuts_the_first_and_last_line() {
        let lines = lines(&["héllo", "mid", "wörld"]);
        // "é" and "ö" take two bytes each.
        assert_eq!(selected_text(&lines, ((0, 3), (2, 3))), "llo\nmid\nwö");
        assert_eq!(selected_text(&lines, ((2, 3), (0, 3))), "llo\nmid\nwö");
        assert_eq!(selected_text(&lines, ((1, 2), (1, 2))), "");
        assert_eq!(selected_text(&lines, ((1, 1), (1, 3))), "id");
    }

    #[test]
    fn select_all_copies_the_file_as_it_is() {
        let file = lines(&["a", "", "b"]);
        assert_eq!(selected_text(&file, select_all(&file)), "a\n\nb");
        // A trailing newline is dropped on load; the file ends on an empty line otherwise.
        let empty = lines(&[""]);
        assert_eq!(select_all(&empty), ((0, 0), (0, 0)));
        assert_eq!(selected_text(&empty, select_all(&empty)), "");
    }

    #[test]
    fn each_line_gets_its_own_rebased_highlights() {
        let text = "aa\nbb\ncc\n";
        // "bb\ncc" is one highlight over two lines.
        let highlights = vec![(0..2, 'a'), (4..8, 'b')];
        assert_eq!(
            split_lines(text, &highlights),
            vec![
                ("aa".to_owned(), vec![(0..2, 'a')]),
                ("bb".to_owned(), vec![(1..2, 'b')]),
                ("cc".to_owned(), vec![(0..2, 'b')]),
            ]
        );
    }

    #[test]
    fn an_empty_file_is_one_empty_line() {
        assert_eq!(split_lines::<()>("", &[]), vec![(String::new(), vec![])]);
    }

    #[test]
    fn line_breaks_and_tabs_are_normalised() {
        let Phase::Ready(lines) =
            build("\u{feff}a\r\nb\tc\u{202E}".as_bytes().to_vec(), "plaintext")
        else {
            panic!("not ready");
        };
        let texts: Vec<&str> = lines.iter().map(|line| line.text.as_ref()).collect();
        assert_eq!(texts, ["a", "b    c\u{FFFD}"]);
    }

    #[test]
    fn copy_gives_the_original_text_of_rewritten_lines() {
        let Phase::Ready(lines) = build(
            "x\ty\r\na\tb\u{202E}c\r\nplain\n".as_bytes().to_vec(),
            "plaintext",
        ) else {
            panic!("not ready");
        };
        assert!(lines[0].raw.is_some() && lines[2].raw.is_none());
        // Shown "a    b\u{FFFD}c": 'b' is at byte 5, 'c' at 5 + 1 + 3 = 9.
        assert_eq!(selected_text(&lines, ((1, 5), (1, 9))), "b\u{202E}");
        assert_eq!(selected_text(&lines, ((1, 0), (1, 9))), "a\tb\u{202E}");
        // Past the middle of the tab includes it.
        assert_eq!(selected_text(&lines, ((1, 0), (1, 4))), "a\t");
        assert_eq!(selected_text(&lines, ((1, 0), (1, 3))), "a");
        // Several lines: from the middle of a tab line, through whole ones.
        assert_eq!(
            selected_text(&lines, ((0, 5), (2, 2))),
            "y\na\tb\u{202E}c\npl"
        );
        assert_eq!(
            selected_text(&lines, select_all(&lines)),
            "x\ty\na\tb\u{202E}c\nplain"
        );
    }

    #[test]
    fn bytes_that_are_not_utf8_cannot_be_previewed() {
        assert!(matches!(
            build(vec![0xff, 0xfe], "rust"),
            Phase::CantPreview
        ));
    }

    #[test]
    fn a_nul_byte_means_binary_and_plain_text_is_ready() {
        assert!(matches!(
            build(b"fn main() {}\0".to_vec(), "rust"),
            Phase::CantPreview
        ));
        assert!(matches!(
            build(b"fn main() {}".to_vec(), "plaintext"),
            Phase::Ready(_)
        ));
    }

    #[test]
    fn the_download_stops_past_the_limit() {
        let mut buffer = Vec::new();
        let half = vec![0; PREVIEW_MAX_BYTES as usize / 2];
        assert!(append_capped(&mut buffer, &half, PREVIEW_MAX_BYTES).is_ok());
        assert!(append_capped(&mut buffer, &half, PREVIEW_MAX_BYTES).is_ok());
        assert!(append_capped(&mut buffer, &[0], PREVIEW_MAX_BYTES).is_err());
        assert_eq!(buffer.len() as u64, PREVIEW_MAX_BYTES);
    }
}
