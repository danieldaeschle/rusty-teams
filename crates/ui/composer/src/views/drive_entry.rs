use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::*;
use teams_core::{DriveEntry, FileKind};

use super::file_badge::file_badge;
use super::widgets::icon;
use crate::channel_files::{folder_badge_ink, sharepoint_folder_color};
use crate::{format, theme};

pub const BADGE_SIZE: f32 = 26.;

pub fn entry_badge(entry: &DriveEntry, use_sharepoint_colors: bool) -> Div {
    if entry.is_folder() {
        let badge = div()
            .size(px(BADGE_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center();
        return match sharepoint_folder_color(entry, use_sharepoint_colors, theme::shade()) {
            Some(color) => badge.rounded(px(7.)).bg(theme::color(color)).child(icon(
                IconName::Folder,
                18.,
                theme::color(folder_badge_ink(color)),
            )),
            None => badge.child(icon(IconName::Folder, 22., theme::accent_text())),
        };
    }
    file_badge(FileKind::from_name(&entry.name), BADGE_SIZE)
}

pub fn modified_text(entry: &DriveEntry) -> String {
    entry.modified_at.map_or_else(String::new, |time| {
        let now = Local::now();
        format::list_time_label(time, now.date_naive(), app_base::format::Zone::Local)
    })
}
