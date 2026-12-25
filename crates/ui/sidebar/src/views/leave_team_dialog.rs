use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};

pub(super) fn confirm_leave_team(
    state: Entity<AppState>,
    team_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let team_name = state.read(cx).team_name(team_id).unwrap_or_default();
    let title = tr_with("channel_dialog.leave_title", &[("team", &team_name)]);
    let team_id = team_id.to_owned();
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (state, team_id) = (state.clone(), team_id.clone());
        let no = Button::new("leave-team-no")
            .label(tr("channel_dialog.leave_no"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let yes = Button::new("leave-team-yes")
            .label(tr("channel_dialog.leave_yes"))
            .primary()
            .on_click(move |_, window, cx| {
                state.update(cx, |state, cx| state.leave_team(&team_id, cx));
                window.close_dialog(cx);
            });
        alert
            .title(title.clone())
            .footer(DialogFooter::new().child(no).child(yes))
            .on_ok(|_, _, _| false)
    });
}
