use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

macro_rules! symbols {
    ($($name:literal),* $(,)?) => {
        [$((concat!("symbols/", $name, ".svg"), include_bytes!(concat!("../../../app/assets/symbols/", $name, ".svg")) as &[u8])),*]
    };
}

const SYMBOLS: [(&str, &[u8]); 222] = symbols![
    "account_circle",
    "add",
    "alarm",
    "alternate_email",
    "apartment",
    "external_channel",
    "shared_channel",
    "arrow_back",
    "arrow_downward",
    "arrow_forward",
    "arrow_upward",
    "assignment_turned_in",
    "asterisk",
    "attach_file",
    "attach_money",
    "auto_fix_high",
    "back_hand",
    "backspace",
    "bar_chart",
    "block",
    "bolt",
    "bookmark",
    "bookmark_remove",
    "bot",
    "bottom_panel_open",
    "build",
    "calendar_add_on",
    "calendar_clock",
    "calendar_month",
    "calendar_month_fill",
    "call",
    "call_end",
    "call_fill",
    "call_missed",
    "campaign",
    "cancel",
    "cancel_presentation",
    "chat_bubble",
    "chat_bubble_fill",
    "check",
    "check_circle",
    "chevron_left",
    "chevron_right",
    "close",
    "close_fullscreen",
    "closed_caption",
    "closed_caption_disabled",
    "cloud",
    "cloud_upload",
    "code",
    "code_blocks",
    "content_copy",
    "content_paste",
    "copilot_color",
    "crop_free",
    "crop_square",
    "database",
    "delete",
    "description",
    "desktop_windows",
    "domain",
    "done",
    "done_all",
    "download",
    "draft",
    "drafts",
    "edit",
    "edit_note",
    "error",
    "event",
    "eyeglasses",
    "favorite",
    "filter_alt",
    "filter_none",
    "find_replace",
    "flag",
    "folder",
    "folder_delete",
    "folder_open",
    "follow_thread",
    "format_clear",
    "format_color_text",
    "format_h1",
    "format_indent_decrease",
    "format_indent_increase",
    "format_ink_highlighter",
    "format_list_bulleted",
    "format_list_numbered",
    "format_quote",
    "format_size",
    "forward",
    "fullscreen",
    "grid_off",
    "grid_view",
    "group",
    "group_fill",
    "headphones",
    "help",
    "home",
    "horizontal_rule",
    "image",
    "inbox",
    "info",
    "ios_share",
    "keep",
    "keep_off",
    "key",
    "keyboard_arrow_down",
    "keyboard_arrow_left",
    "keyboard_arrow_right",
    "keyboard_arrow_up",
    "keyboard_return",
    "language",
    "left_panel_close",
    "left_panel_open",
    "link",
    "list",
    "location_on",
    "lock",
    "lock_open",
    "logout",
    "mail",
    "markdown",
    "match_case",
    "meeting_live",
    "menu_book",
    "mic",
    "mic_off",
    "minimize",
    "mobile",
    "mode_comment",
    "mood",
    "more_horiz",
    "notification_important",
    "notification_important_fill",
    "notifications",
    "notifications_active",
    "notifications_fill",
    "notifications_off",
    "open_in_full",
    "open_in_new",
    "palette",
    "pause",
    "person",
    "person_add",
    "photo_camera",
    "picture_in_picture_alt",
    "play_arrow",
    "power",
    "present_to_all",
    "print",
    "priority_high",
    "progress_activity",
    "radio_button_checked",
    "recap",
    "redeem",
    "redo",
    "refresh",
    "remove",
    "reply",
    "right_panel_close",
    "right_panel_open",
    "rocket_launch",
    "rotate_left",
    "rotate_right",
    "schedule",
    "schedule_send",
    "search",
    "sell",
    "send",
    "settings",
    "share",
    "shield",
    "smart_toy",
    "smart_toy_fill",
    "spellcheck",
    "spinner_arc",
    "spinner_track",
    "star",
    "star_fill",
    "status_available",
    "status_available_oof",
    "status_away",
    "status_dnd",
    "status_dnd_oof",
    "status_dot",
    "status_offline",
    "status_ring",
    "stop_circle",
    "table",
    "table_chart",
    "tag",
    "target",
    "text_format",
    "text_format_fill",
    "thumb_down",
    "thumb_up",
    "timer",
    "translate",
    "trophy",
    "tune",
    "undo",
    "unfold_less",
    "unfold_more",
    "unfollow_thread",
    "upload",
    "verified_user",
    "videocam",
    "videocam_off",
    "view_list",
    "visibility",
    "visibility_off",
    "volume_down",
    "volume_mute",
    "volume_off",
    "volume_up",
    "warning",
    "wb_sunny",
    "web_asset",
    "work",
    "zoom_in",
    "zoom_out",
];

const LUCIDE_AS_MATERIAL: [(&str, &str); 163] = [
    ("icons/alarm-clock.svg", "symbols/alarm.svg"),
    ("icons/app-window.svg", "symbols/web_asset.svg"),
    ("icons/arrow-down.svg", "symbols/arrow_downward.svg"),
    ("icons/arrow-left.svg", "symbols/arrow_back.svg"),
    ("icons/arrow-right.svg", "symbols/arrow_forward.svg"),
    ("icons/arrow-up.svg", "symbols/arrow_upward.svg"),
    ("icons/asterisk.svg", "symbols/asterisk.svg"),
    ("icons/ban.svg", "symbols/block.svg"),
    ("icons/bell.svg", "symbols/notifications.svg"),
    ("icons/bell-off.svg", "symbols/notifications_off.svg"),
    ("icons/bell-ring.svg", "symbols/notifications_active.svg"),
    ("icons/book-open.svg", "symbols/menu_book.svg"),
    ("icons/bookmark.svg", "symbols/bookmark.svg"),
    ("icons/bookmark-off.svg", "symbols/bookmark_remove.svg"),
    ("icons/bot.svg", "symbols/smart_toy.svg"),
    ("icons/briefcase.svg", "symbols/work.svg"),
    ("icons/building.svg", "symbols/apartment.svg"),
    ("icons/building-2.svg", "symbols/domain.svg"),
    ("icons/calendar.svg", "symbols/calendar_month.svg"),
    ("icons/calendar-clock.svg", "symbols/calendar_clock.svg"),
    ("icons/camera.svg", "symbols/photo_camera.svg"),
    ("icons/captions.svg", "symbols/closed_caption.svg"),
    (
        "icons/captions-off.svg",
        "symbols/closed_caption_disabled.svg",
    ),
    ("icons/case-sensitive.svg", "symbols/match_case.svg"),
    ("icons/chart-bar.svg", "symbols/bar_chart.svg"),
    ("icons/check.svg", "symbols/check.svg"),
    ("icons/check-check.svg", "symbols/done_all.svg"),
    ("icons/chevron-down.svg", "symbols/keyboard_arrow_down.svg"),
    ("icons/chevron-left.svg", "symbols/keyboard_arrow_left.svg"),
    (
        "icons/chevron-right.svg",
        "symbols/keyboard_arrow_right.svg",
    ),
    ("icons/chevron-up.svg", "symbols/keyboard_arrow_up.svg"),
    ("icons/chevrons-down-up.svg", "symbols/unfold_less.svg"),
    ("icons/chevrons-up-down.svg", "symbols/unfold_more.svg"),
    ("icons/circle-alert.svg", "symbols/error.svg"),
    ("icons/circle-check.svg", "symbols/check_circle.svg"),
    ("icons/circle-question-mark.svg", "symbols/help.svg"),
    ("icons/circle-user.svg", "symbols/account_circle.svg"),
    ("icons/circle-x.svg", "symbols/cancel.svg"),
    ("icons/clipboard.svg", "symbols/content_paste.svg"),
    (
        "icons/clipboard-check.svg",
        "symbols/assignment_turned_in.svg",
    ),
    ("icons/clock.svg", "symbols/schedule.svg"),
    ("icons/close.svg", "symbols/close.svg"),
    ("icons/cloud.svg", "symbols/cloud.svg"),
    ("icons/code.svg", "symbols/code.svg"),
    ("icons/copy.svg", "symbols/content_copy.svg"),
    ("icons/database.svg", "symbols/database.svg"),
    ("icons/delete.svg", "symbols/backspace.svg"),
    ("icons/dollar-sign.svg", "symbols/attach_money.svg"),
    ("icons/download.svg", "symbols/download.svg"),
    ("icons/ellipsis.svg", "symbols/more_horiz.svg"),
    ("icons/expand.svg", "symbols/open_in_full.svg"),
    ("icons/external-link.svg", "symbols/open_in_new.svg"),
    ("icons/eye.svg", "symbols/visibility.svg"),
    ("icons/eye-off.svg", "symbols/visibility_off.svg"),
    ("icons/face-slightly-smiling.svg", "symbols/mood.svg"),
    ("icons/file.svg", "symbols/draft.svg"),
    ("icons/file-text.svg", "symbols/description.svg"),
    ("icons/flag.svg", "symbols/flag.svg"),
    ("icons/folder.svg", "symbols/folder.svg"),
    ("icons/folder-minus.svg", "symbols/folder_delete.svg"),
    ("icons/forward.svg", "symbols/forward.svg"),
    ("icons/frame.svg", "symbols/crop_free.svg"),
    ("icons/funnel.svg", "symbols/filter_alt.svg"),
    ("icons/gift.svg", "symbols/redeem.svg"),
    ("icons/glasses.svg", "symbols/eyeglasses.svg"),
    ("icons/globe.svg", "symbols/language.svg"),
    ("icons/hand.svg", "symbols/back_hand.svg"),
    ("icons/hash.svg", "symbols/tag.svg"),
    ("icons/headphones.svg", "symbols/headphones.svg"),
    ("icons/heart.svg", "symbols/favorite.svg"),
    ("icons/house.svg", "symbols/home.svg"),
    ("icons/image.svg", "symbols/image.svg"),
    ("icons/inbox.svg", "symbols/inbox.svg"),
    ("icons/info.svg", "symbols/info.svg"),
    ("icons/key.svg", "symbols/key.svg"),
    ("icons/languages.svg", "symbols/translate.svg"),
    ("icons/layout-grid.svg", "symbols/grid_view.svg"),
    ("icons/layout-list.svg", "symbols/view_list.svg"),
    ("icons/link.svg", "symbols/link.svg"),
    ("icons/list.svg", "symbols/list.svg"),
    ("icons/loader.svg", "symbols/progress_activity.svg"),
    ("icons/lock.svg", "symbols/lock.svg"),
    ("icons/lock-open.svg", "symbols/lock_open.svg"),
    ("icons/log-out.svg", "symbols/logout.svg"),
    ("icons/mail.svg", "symbols/mail.svg"),
    ("icons/mail-open.svg", "symbols/drafts.svg"),
    ("icons/map-pin.svg", "symbols/location_on.svg"),
    ("icons/maximize.svg", "symbols/fullscreen.svg"),
    ("icons/maximize-2.svg", "symbols/open_in_full.svg"),
    ("icons/megaphone.svg", "symbols/campaign.svg"),
    ("icons/message-circle.svg", "symbols/mode_comment.svg"),
    ("icons/message-square.svg", "symbols/chat_bubble.svg"),
    ("icons/mic.svg", "symbols/mic.svg"),
    ("icons/mic-off.svg", "symbols/mic_off.svg"),
    ("icons/minimize.svg", "symbols/close_fullscreen.svg"),
    ("icons/minus.svg", "symbols/remove.svg"),
    ("icons/monitor.svg", "symbols/desktop_windows.svg"),
    ("icons/palette.svg", "symbols/palette.svg"),
    ("icons/panel-bottom.svg", "symbols/bottom_panel_open.svg"),
    (
        "icons/panel-bottom-open.svg",
        "symbols/bottom_panel_open.svg",
    ),
    ("icons/panel-left.svg", "symbols/left_panel_open.svg"),
    ("icons/panel-left-close.svg", "symbols/left_panel_close.svg"),
    ("icons/panel-left-open.svg", "symbols/left_panel_open.svg"),
    ("icons/panel-right.svg", "symbols/right_panel_open.svg"),
    (
        "icons/panel-right-close.svg",
        "symbols/right_panel_close.svg",
    ),
    ("icons/panel-right-open.svg", "symbols/right_panel_open.svg"),
    ("icons/paperclip.svg", "symbols/attach_file.svg"),
    ("icons/pencil.svg", "symbols/edit.svg"),
    ("icons/phone.svg", "symbols/call.svg"),
    ("icons/phone-off.svg", "symbols/call_end.svg"),
    ("icons/pin.svg", "symbols/keep.svg"),
    ("icons/pin-off.svg", "symbols/keep_off.svg"),
    ("icons/play.svg", "symbols/play_arrow.svg"),
    ("icons/plug.svg", "symbols/power.svg"),
    ("icons/plus.svg", "symbols/add.svg"),
    ("icons/printer.svg", "symbols/print.svg"),
    ("icons/refresh-cw.svg", "symbols/refresh.svg"),
    ("icons/replace.svg", "symbols/find_replace.svg"),
    ("icons/reply.svg", "symbols/reply.svg"),
    ("icons/rocket.svg", "symbols/rocket_launch.svg"),
    ("icons/rotate-ccw.svg", "symbols/rotate_left.svg"),
    ("icons/rotate-cw.svg", "symbols/rotate_right.svg"),
    ("icons/screen-share.svg", "symbols/present_to_all.svg"),
    (
        "icons/screen-share-off.svg",
        "symbols/cancel_presentation.svg",
    ),
    ("icons/search.svg", "symbols/search.svg"),
    ("icons/send.svg", "symbols/send.svg"),
    ("icons/send-horizontal.svg", "symbols/send.svg"),
    ("icons/settings.svg", "symbols/settings.svg"),
    ("icons/share.svg", "symbols/share.svg"),
    ("icons/shield.svg", "symbols/shield.svg"),
    ("icons/shield-check.svg", "symbols/verified_user.svg"),
    ("icons/shrink.svg", "symbols/close_fullscreen.svg"),
    ("icons/sliders-horizontal.svg", "symbols/tune.svg"),
    ("icons/smartphone.svg", "symbols/mobile.svg"),
    ("icons/sort-ascending.svg", "symbols/arrow_upward.svg"),
    ("icons/sort-descending.svg", "symbols/arrow_downward.svg"),
    ("icons/square.svg", "symbols/crop_square.svg"),
    (
        "icons/square-arrow-down-left.svg",
        "symbols/picture_in_picture_alt.svg",
    ),
    ("icons/star.svg", "symbols/star.svg"),
    ("icons/star-fill.svg", "symbols/star_fill.svg"),
    ("icons/table.svg", "symbols/table.svg"),
    ("icons/tag.svg", "symbols/sell.svg"),
    ("icons/target.svg", "symbols/target.svg"),
    ("icons/thumbs-down.svg", "symbols/thumb_down.svg"),
    ("icons/thumbs-up.svg", "symbols/thumb_up.svg"),
    ("icons/timer.svg", "symbols/timer.svg"),
    ("icons/trash.svg", "symbols/delete.svg"),
    ("icons/triangle-alert.svg", "symbols/warning.svg"),
    ("icons/trophy.svg", "symbols/trophy.svg"),
    ("icons/undo-2.svg", "symbols/undo.svg"),
    ("icons/upload.svg", "symbols/upload.svg"),
    ("icons/user.svg", "symbols/person.svg"),
    ("icons/user-plus.svg", "symbols/person_add.svg"),
    ("icons/users.svg", "symbols/group.svg"),
    ("icons/video.svg", "symbols/videocam.svg"),
    ("icons/video-off.svg", "symbols/videocam_off.svg"),
    ("icons/volume.svg", "symbols/volume_mute.svg"),
    ("icons/volume-1.svg", "symbols/volume_down.svg"),
    ("icons/volume-2.svg", "symbols/volume_up.svg"),
    ("icons/volume-off.svg", "symbols/volume_off.svg"),
    ("icons/wrench.svg", "symbols/build.svg"),
    ("icons/x.svg", "symbols/close.svg"),
    ("icons/zap.svg", "symbols/bolt.svg"),
];

const VIEW_BOX_START: &[u8] = b"viewBox=\"";
const LUCIDE_SIZED_VIEW_BOX: &[u8] = b"viewBox=\"80 -880 800 800\"";

fn symbol_bytes(path: &str) -> Option<&'static [u8]> {
    SYMBOLS
        .iter()
        .find(|(name, _)| *name == path)
        .map(|(_, bytes)| *bytes)
}

fn at_lucide_size(svg: &[u8]) -> Vec<u8> {
    let Some(start) = svg
        .windows(VIEW_BOX_START.len())
        .position(|window| window == VIEW_BOX_START)
    else {
        return svg.to_vec();
    };
    let values_start = start + VIEW_BOX_START.len();
    let Some(values_length) = svg[values_start..].iter().position(|&byte| byte == b'"') else {
        return svg.to_vec();
    };
    [
        &svg[..start],
        LUCIDE_SIZED_VIEW_BOX,
        &svg[values_start + values_length + 1..],
    ]
    .concat()
}

pub const FILLED_PREFIX: &str = "filled/";

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(stem) = path.strip_prefix(FILLED_PREFIX)
            && let Some((_, material)) = LUCIDE_AS_MATERIAL
                .iter()
                .find(|(lucide, _)| lucide.strip_prefix("icons/") == Some(stem))
        {
            let filled = material.replace(".svg", "_fill.svg");
            return Ok(symbol_bytes(&filled)
                .or_else(|| symbol_bytes(material))
                .map(|bytes| Cow::Owned(at_lucide_size(bytes))));
        }
        if let Some((_, material)) = LUCIDE_AS_MATERIAL
            .iter()
            .find(|(lucide, _)| *lucide == path)
        {
            return Ok(symbol_bytes(material).map(|bytes| Cow::Owned(at_lucide_size(bytes))));
        }
        if let Some(bytes) = crate::emoji::fluent::picture_bytes(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if let Some((_, bytes)) = SYMBOLS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit::assets::AllAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut names = gpui_kit::assets::AllAssets.list(path)?;
        names.extend(
            SYMBOLS
                .iter()
                .filter(|(name, _)| name.starts_with(path))
                .map(|(name, _)| SharedString::from(*name)),
        );
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_app_serves_the_fluent_emoji_pictures() {
        let path = crate::emoji::fluent::picture_path("\u{1f600}").unwrap();
        let bytes = AppAssets.load(&path).unwrap().unwrap();
        assert!(bytes.starts_with(b"\x89PNG"));
    }

    #[test]
    fn filled_icons_use_the_fill_variant_and_fall_back_to_the_outline() {
        let filled = AppAssets.load("filled/bell.svg").unwrap().unwrap();
        let outline = AppAssets.load("icons/bell.svg").unwrap().unwrap();
        assert_ne!(filled, outline);
        assert_eq!(
            AppAssets.load("filled/search.svg").unwrap().unwrap(),
            AppAssets.load("icons/search.svg").unwrap().unwrap()
        );
    }

    #[test]
    fn every_lucide_icon_we_replace_loads_a_bundled_material_symbol() {
        for (lucide, material) in LUCIDE_AS_MATERIAL {
            assert!(
                SYMBOLS.iter().any(|(name, _)| *name == material),
                "{lucide} -> {material}"
            );
            let bytes = AppAssets.load(lucide).unwrap().unwrap();
            assert!(bytes.starts_with(b"<svg"), "{lucide}");
            assert!(
                bytes
                    .windows(LUCIDE_SIZED_VIEW_BOX.len())
                    .any(|window| window == LUCIDE_SIZED_VIEW_BOX),
                "{lucide}"
            );
        }
    }
}
