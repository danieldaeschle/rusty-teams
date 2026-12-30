use app_people::views::new_chat::NewChatDraft;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::{Disableable as _, WindowExt as _};
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::manage_team::{MembersLoad, TeamMember};
use crate::theme;

const DIALOG_WIDTH: f32 = 480.;
const FIELD_RADIUS: f32 = 6.;

pub fn open_add_team_members(app: &Entity<AppState>, window: &mut Window, cx: &mut App) {
    let Some((team_name, members)) = app.read(cx).manage_team.as_ref().map(|open| {
        let members: Vec<String> = match &open.members {
            MembersLoad::Loaded(members) => members
                .iter()
                .filter_map(|member| member.user_id.clone())
                .collect(),
            _ => Vec::new(),
        };
        (open.team_name.clone(), members)
    }) else {
        return;
    };
    let draft_app = app.clone();
    let people = cx.new(|cx| {
        NewChatDraft::new(draft_app, window, cx)
            .compact()
            .people_only()
            .excluding(members)
    });
    let (app, dialog_people) = (app.clone(), people.clone());
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let (app, picked) = (app.clone(), dialog_people.clone());
        let empty = dialog_people.read(cx).chips().is_empty();
        let footer = DialogFooter::new()
            .child(
                Button::new("add-team-members-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("add-team-members-confirm")
                    .primary()
                    .label(tr("common.add"))
                    .disabled(empty)
                    .on_click(move |_, window, cx| {
                        let added = picked
                            .read(cx)
                            .chips()
                            .iter()
                            .map(|pick| TeamMember {
                                user_id: Some(pick.user_id.clone()),
                                name: pick.name.clone(),
                                email: pick.mail.clone(),
                                owner: false,
                                guest: false,
                            })
                            .collect();
                        app.update(cx, |state, cx| state.add_team_members(added, cx));
                        window.close_dialog(cx);
                    }),
            );
        dialog
            .title(tr_with("team_page.add_to_team", &[("team", &team_name)]))
            .w(px(DIALOG_WIDTH))
            .child(
                div()
                    .rounded(px(FIELD_RADIUS))
                    .bg(theme::surface_raised())
                    .child(dialog_people.clone()),
            )
            .on_ok(|_, _, _| false)
            .footer(footer)
    });
    window.defer(cx, move |window, cx| {
        people.update(cx, |draft, cx| draft.focus_query(window, cx));
    });
}
