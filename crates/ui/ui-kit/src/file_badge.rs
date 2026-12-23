use gpui_kit::assets::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::FileKind;

use super::widgets::icon;
use crate::theme;
use app_base::ui_locale::tr;

struct KindStyle {
    label: &'static str,
    description: String,
    color: u32,
}

fn kind_style(kind: FileKind) -> KindStyle {
    let (label, description, color) = match kind {
        FileKind::Word => ("DOC", tr("attachments.kind_word"), 0x2563EB),
        FileKind::Excel => ("XLS", tr("attachments.kind_excel"), 0x15803D),
        FileKind::PowerPoint => ("PPT", tr("attachments.kind_powerpoint"), 0xC2410C),
        FileKind::Pdf => ("PDF", tr("attachments.kind_pdf"), 0xB91C1C),
        FileKind::Image => ("IMG", tr("attachments.kind_image"), 0x7C3AED),
        FileKind::Video => ("VID", tr("attachments.kind_video"), 0xBE185D),
        FileKind::Archive => ("ZIP", tr("attachments.kind_archive"), 0xB45309),
        FileKind::Loop => ("", tr("attachments.kind_loop"), 0x7C3AED),
        FileKind::Other => ("", tr("attachments.kind_file"), 0x525252),
    };
    KindStyle {
        label,
        description,
        color,
    }
}

pub fn kind_description(kind: FileKind) -> String {
    kind_style(kind).description
}

pub fn file_badge(kind: FileKind, size: f32) -> Div {
    let style = kind_style(kind);
    render_badge(style.label, style.color, size)
}

/// Like [`file_badge`], but shows a colored extension badge for common text/web/code files when
/// `kind` is [`FileKind::Other`] (e.g. `HTML`, `TXT`, `MD`, `JSON`).
pub fn file_badge_for_name(kind: FileKind, name: &str, size: f32) -> Div {
    if kind == FileKind::Other
        && let Some((_, ext)) = name.rsplit_once('.')
        && let Some((label, color)) = match ext.to_ascii_lowercase().as_str() {
            "html" | "htm" => Some(("HTM", 0xEA580C)),
            "txt" | "log" => Some(("TXT", 0x475569)),
            "md" | "markdown" => Some(("MD", 0x0284C7)),
            "json" | "toml" | "yaml" | "yml" | "xml" => Some(("CFG", 0x0D9488)),
            "css" | "scss" => Some(("CSS", 0x2563EB)),
            "js" | "ts" | "mjs" | "jsx" | "tsx" => Some(("JS", 0xCA8A04)),
            "py" => Some(("PY", 0x0369A1)),
            "rs" => Some(("RS", 0xC2410C)),
            "sh" => Some(("SH", 0x15803D)),
            _ => None,
        }
    {
        return render_badge(label, color, size);
    }
    file_badge(kind, size)
}

fn render_badge(label: &'static str, color: u32, size: f32) -> Div {
    div()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(7.))
        .bg(theme::color(color))
        .text_color(gpui_kit::white())
        .text_size(px(10.5))
        .font_weight(FontWeight::BOLD)
        .when(label.is_empty(), |badge| {
            badge.child(icon(IconName::File, 16., gpui_kit::white()))
        })
        .when(!label.is_empty(), |badge| badge.child(label))
}
