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
    div()
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(7.))
        .bg(theme::color(style.color))
        .text_color(gpui_kit::white())
        .text_size(theme::text_caption())
        .font_weight(FontWeight::BOLD)
        .when(style.label.is_empty(), |badge| {
            badge.child(icon(IconName::File, 16., gpui_kit::white()))
        })
        .when(!style.label.is_empty(), |badge| badge.child(style.label))
}
