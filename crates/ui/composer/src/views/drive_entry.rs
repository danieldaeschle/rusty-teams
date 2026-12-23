use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::*;
use teams_core::{DriveEntry, FileKind};

use super::file_badge::file_badge;
use super::widgets::icon;
use crate::{format, theme};

pub const BADGE_SIZE: f32 = 26.;

pub fn entry_badge(entry: &DriveEntry) -> Div {
    if entry.is_folder() {
        return div()
            .size(px(BADGE_SIZE))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(icon(IconName::Folder, 22., theme::accent_text()));
    }
    file_badge(FileKind::from_name(&entry.name), BADGE_SIZE)
}

pub fn modified_text(entry: &DriveEntry) -> String {
    entry.modified_at.map_or_else(String::new, |time| {
        let now = Local::now();
        format::list_time_label(time, now.date_naive(), app_base::format::Zone::Local)
    })
}
