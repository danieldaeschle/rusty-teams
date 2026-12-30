use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::v_flex;
use gpui_kit::*;

use crate::i18n::tr;
use crate::views::settings_rows::{caption, control_row, text_button};
use crate::{format, updater};

pub fn render() -> Div {
    let build_id = updater::running_version();
    let copied = build_id.to_owned();
    v_flex()
        .w_full()
        .child(caption("RUSTY TEAMS"))
        .child(control_row(
            tr("settings.help.version"),
            format::short_version(build_id, app_base::version::running_release()),
            div(),
        ))
        .child(control_row(
            tr("settings.about.build"),
            build_id.to_owned(),
            text_button("settings-copy-build", tr("common.copy")).on_press(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
            }),
        ))
}
