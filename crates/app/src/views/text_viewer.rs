use std::ops::Range;
use std::rc::Rc;

use app_ui_kit::render::{CODE_ROW_HEIGHT, highlight_styles, render_code_row};
use app_ui_kit::spinner::spinner;
use gpui_kit::base::Scrollbar;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Dialog;
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::*;
use teams_core::{FileCard, FileKind, preview_language};

use super::attachments::file_badge;
use crate::app_state::AppState;
use crate::channel_files::DownloadSource;
use crate::demo::DEMO_FILE_TEXT;
use crate::i18n::tr;
use crate::notice::short_error;
use crate::runtime;
use crate::theme;

// Under the 4 MB download chunk, so a card with no size never fetches more than one chunk.
const PREVIEW_MAX_BYTES: u64 = 3 * 1024 * 1024;
const TAB_WIDTH: &str = "    ";
const DIALOG_WIDTH: f32 = 1100.;

struct Line {
    text: SharedString,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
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
    /// The list width the row height estimate was last set for.
    hinted_width: Rc<std::cell::Cell<Pixels>>,
    abort: Option<tokio::task::AbortHandle>,
    download: Rc<dyn Fn(&mut Window, &mut App)>,
    open_url: String,
    _load: Option<Task<()>>,
}

impl Drop for TextViewer {
    /// Closing the dialog does not run `on_close`, so the download stops here.
    fn drop(&mut self) {
        if let Some(abort) = &self.abort {
            abort.abort();
        }
    }
}

/// The write side of the download: appends to `buffer` until the file would pass the limit.
fn append_capped(buffer: &mut Vec<u8>, chunk: &[u8]) -> std::io::Result<()> {
    if (buffer.len() + chunk.len()) as u64 > PREVIEW_MAX_BYTES {
        return Err(std::io::ErrorKind::FileTooLarge.into());
    }
    buffer.extend_from_slice(chunk);
    Ok(())
}

/// Cuts `text` into lines, with the `highlights` that fall inside each, rebased to the line.
/// Highlights must be in order, as the highlighter returns them.
fn split_lines<T: Clone>(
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
    let text = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', TAB_WIDTH)
        // GPUI reorders text after these (Trojan Source), so show them as U+FFFD.
        .replace(
            |c| {
                matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
            },
            "\u{FFFD}",
        );
    let highlights = highlight_styles(&text, language);
    Phase::Ready(
        split_lines(&text, &highlights)
            .into_iter()
            .map(|(text, highlights)| Line {
                text: text.into(),
                highlights,
            })
            .collect(),
    )
}

pub const TEXT_VIEWER_HEADER_TAG: &str = "text-viewer/header";
pub const TEXT_VIEWER_NAME_TAG: &str = "text-viewer/header/name";
pub const TEXT_VIEWER_CLOSE_TAG: &str = "text-viewer/header/close";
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
    let viewer = cx.new(|cx| TextViewer::new(&app, &card, source, download, cx));
    show(viewer, card.kind, card.name, window, cx);
}

/// A viewer already holding `bytes`, in a dialog; returns its list for the scrollbar test.
#[cfg(test)]
pub fn open_with_text_for_test(bytes: Vec<u8>, window: &mut Window, cx: &mut App) -> ListState {
    let viewer = cx.new(|_| {
        let mut viewer = TextViewer::loading(Rc::new(|_, _| {}), String::new());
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
    window.open_dialog(cx, move |dialog: Dialog, window, _| {
        let viewer = viewer.clone();
        let header = h_flex()
            .debug_selector(|| TEXT_VIEWER_HEADER_TAG.into())
            .w_full()
            .gap(px(10.))
            .items_center()
            .child(file_badge(kind, 24.))
            .child(
                div()
                    .debug_selector(|| TEXT_VIEWER_NAME_TAG.into())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name.clone()),
            )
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
            .close_button(false)
            .w(px(DIALOG_WIDTH))
            .h(window.viewport_size().height)
            .content(move |content, _, _| content.flex_1().min_h_0().child(viewer.clone()))
    });
}

impl TextViewer {
    fn loading(download: Rc<dyn Fn(&mut Window, &mut App)>, open_url: String) -> Self {
        TextViewer {
            phase: Phase::Loading,
            list: ListState::new(0, ListAlignment::Top, px(400.)),
            hinted_width: Rc::default(),
            abort: None,
            download,
            open_url,
            _load: None,
        }
    }

    fn new(
        app: &Entity<AppState>,
        card: &FileCard,
        source: DownloadSource,
        download: Rc<dyn Fn(&mut Window, &mut App)>,
        cx: &mut Context<Self>,
    ) -> Self {
        let language = preview_language(&card.name).unwrap_or(teams_core::PLAIN_LANGUAGE);
        let (demo, engine) = {
            let state = app.read(cx);
            (state.mode.demo, state.engine.clone())
        };
        let mut viewer = TextViewer::loading(download, card.open_url.clone());
        if card.size.is_some_and(|size| size > PREVIEW_MAX_BYTES) {
            viewer.set_phase(Phase::TooLarge);
        } else if demo {
            // shortcut: every demo file shows this Rust text, Dockerfile.dev too;
            // key it by file name if demo screenshots need the right text.
            viewer.set_phase(build(DEMO_FILE_TEXT.as_bytes().to_vec(), language));
        } else if let Some(engine) = engine {
            let url = card.open_url.clone();
            let (fetched, abort) = runtime::spawn_abortable(async move {
                let mut bytes = Vec::new();
                let write = |chunk: &[u8]| append_capped(&mut bytes, chunk);
                match &source {
                    DownloadSource::Share => engine.download_file(&url, write, |_| {}).await,
                    DownloadSource::Library(file) => {
                        engine.download_library_file(file, write, |_| {}).await
                    }
                }
                .map(|_| bytes)
            });
            viewer.abort = Some(abort);
            viewer._load = Some(cx.spawn(async move |this, cx| {
                let phase = match fetched.await {
                    Ok(Ok(bytes)) => {
                        cx.background_spawn(async move { build(bytes, language) })
                            .await
                    }
                    Ok(Err(teams_core::Error::Io(error)))
                        if error.kind() == std::io::ErrorKind::FileTooLarge =>
                    {
                        Phase::TooLarge
                    }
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

    fn set_phase(&mut self, phase: Phase) {
        if let Phase::Ready(lines) = &phase {
            self.list.reset(lines.len());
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
            .text_size(px(13.))
            .text_color(theme::text_muted())
            .child(text)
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.phase {
            Phase::Loading => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .child(spinner(24.))
                .into_any_element(),
            Phase::TooLarge => self.notice(
                app_base::ui_locale::tr_with(
                    "text_viewer.too_large",
                    &[("size", &format!("{} MB", PREVIEW_MAX_BYTES / (1024 * 1024)))],
                ),
                true,
            ),
            Phase::CantPreview => self.notice(tr("text_viewer.cant_preview"), true),
            Phase::Failed(detail) => self.notice(
                app_base::ui_locale::tr_with("text_viewer.failed", &[("detail", detail)]),
                false,
            ),
            Phase::Ready(_) => div()
                .relative()
                .size_full()
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, index: usize, _, cx| match &this.phase {
                            Phase::Ready(lines) if index < lines.len() => render_code_row(
                                format!("text-viewer-line-{index}"),
                                index + 1,
                                lines.len(),
                                &lines[index].text,
                                lines[index].highlights.clone(),
                                cx,
                            ),
                            _ => div().into_any_element(),
                        }),
                    )
                    .size_full()
                    .py(px(8.)),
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
                        |_, _, _, _| {},
                    )
                    .absolute()
                })
                .child(Scrollbar::vertical(&self.list))
                .into_any_element(),
        };
        div()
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
    use super::{PREVIEW_MAX_BYTES, Phase, append_capped, build, split_lines};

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
        assert!(append_capped(&mut buffer, &half).is_ok());
        assert!(append_capped(&mut buffer, &half).is_ok());
        assert!(append_capped(&mut buffer, &[0]).is_err());
        assert_eq!(buffer.len() as u64, PREVIEW_MAX_BYTES);
    }
}
