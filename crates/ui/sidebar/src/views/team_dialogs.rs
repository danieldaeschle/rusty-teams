use app_ui_kit::form_field::{labeled, labeled_group};
use app_ui_kit::spoken::read_text;
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{MAX_TEAM_NAME_LENGTH, TeamChange, TeamPrivacy};

use super::create_team_dialog::privacy_options;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};

const DIALOG_WIDTH: f32 = 480.;

struct EditTeamForm {
    state: Entity<AppState>,
    team_id: String,
    name: Entity<InputState>,
    description: Entity<InputState>,
    old_name: String,
    /// None until it is loaded.
    old_description: Option<String>,
    /// None until it is loaded, and for a team that is neither public nor private.
    old_privacy: Option<TeamPrivacy>,
    privacy: Option<TeamPrivacy>,
    _subscriptions: Vec<Subscription>,
}

impl EditTeamForm {
    fn new(
        state: Entity<AppState>,
        team_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let old_name = state.read(cx).team_name(team_id).unwrap_or_default();
        let name = cx.new(|cx| InputState::new(window, cx).default_value(old_name.clone()));
        let description = cx.new(|cx| InputState::new(window, cx));
        let subscriptions = [&name, &description]
            .map(|input| {
                cx.subscribe_in(input, window, |form, _, event, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) && form.submit(cx) {
                        window.close_dialog(cx);
                    }
                    window.refresh();
                })
            })
            .into();
        let loading = state.update(cx, |app, cx| app.load_team_description(team_id, cx));
        cx.spawn_in(window, async move |form, cx| {
            let Some(text) = loading.await else {
                return;
            };
            form.update_in(cx, |form, window, cx| form.fill(text, window, cx))
                .ok();
        })
        .detach();
        let loading = state.update(cx, |app, cx| app.load_team_privacy(team_id, cx));
        cx.spawn_in(window, async move |form, cx| {
            let privacy = loading.await;
            form.update_in(cx, |form, window, _| {
                form.old_privacy = privacy;
                form.privacy = privacy;
                window.refresh();
            })
            .ok();
        })
        .detach();
        EditTeamForm {
            state,
            team_id: team_id.to_owned(),
            name,
            description,
            old_name,
            old_description: None,
            old_privacy: None,
            privacy: None,
            _subscriptions: subscriptions,
        }
    }

    fn fill(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.description.read(cx).value().is_empty() {
            self.description
                .update(cx, |input, cx| input.set_value(text, window, cx));
            // The input shows line breaks as spaces: compare with what it shows.
            self.old_description = Some(self.description.read(cx).value().to_string());
        } else {
            self.old_description = Some(text);
        }
        window.refresh();
    }

    fn change(&self, cx: &App) -> Option<TeamChange> {
        let name = self.name.read(cx).value().trim().to_owned();
        let description = self.description.read(cx).value().trim().to_owned();
        if name.is_empty() || name.chars().count() > MAX_TEAM_NAME_LENGTH {
            return None;
        }
        let name = (name != self.old_name).then_some(name);
        let old = self.old_description.as_deref().unwrap_or_default().trim();
        let description = (description != old).then_some(description);
        let privacy = self
            .privacy
            .filter(|privacy| Some(*privacy) != self.old_privacy);
        let changed = name.is_some() || description.is_some() || privacy.is_some();
        changed.then_some(TeamChange::Edit {
            name,
            description,
            privacy,
            check_name: false,
        })
    }

    fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(change) = self.change(cx) else {
            return false;
        };
        let team_id = self.team_id.clone();
        self.state
            .update(cx, |state, cx| state.change_team(&team_id, change, cx));
        true
    }
}

impl Render for EditTeamForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let privacy = self.privacy.map(|privacy| {
            privacy_options("edit-team", privacy, cx, |form: &mut Self, privacy| {
                form.privacy = Some(privacy);
            })
        });
        v_flex()
            .gap_4()
            .child(labeled(&tr("team_dialog.name"), Input::new(&self.name)))
            .child(labeled(
                &tr("team_dialog.description"),
                Input::new(&self.description),
            ))
            .children(privacy.map(|options| labeled_group(&tr("team_dialog.privacy"), options)))
    }
}

pub fn open_edit_team_dialog(
    state: Entity<AppState>,
    team_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let form = cx.new(|cx| EditTeamForm::new(state, team_id, window, cx));
    let field = form.read(cx).name.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit = form.clone();
        let unchanged = form.read(cx).change(cx).is_none();
        let cancel = Button::new("edit-team-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let save = Button::new("edit-team-save")
            .primary()
            .label(tr("common.save"))
            .disabled(unchanged)
            .on_click(move |_, window, cx| {
                if submit.update(cx, |form, cx| form.submit(cx)) {
                    window.close_dialog(cx);
                }
            });
        dialog
            .title(tr("state.channel.edit_team"))
            .w(px(DIALOG_WIDTH))
            .child(form.clone())
            .on_ok(|_, _, _| false)
            .footer(DialogFooter::new().child(cancel).child(save))
    });
    window.defer(cx, move |window, cx| {
        field.update(cx, |input, cx| input.focus(window, cx));
    });
}

/// Archives or deletes a team. Deleting needs the check mark, as in Teams.
pub(super) fn confirm_end_team(
    state: Entity<AppState>,
    team_id: &str,
    delete: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let team_name = state.read(cx).team_name(team_id).unwrap_or_default();
    let (title, text, check, confirm) = if delete {
        (
            "delete_title",
            None,
            "delete_check",
            "state.channel.delete_team",
        )
    } else {
        (
            "archive_title",
            Some(tr("team_dialog.archive_text")),
            "archive_check",
            "team_dialog.archive",
        )
    };
    let title = tr_with(&format!("team_dialog.{title}"), &[("team", &team_name)]);
    let team_id = team_id.to_owned();
    let checked = cx.new(|_| false);
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let (state, team_id, checked) = (state.clone(), team_id.clone(), checked.clone());
        let is_checked = *checked.read(cx);
        let cancel = Button::new("end-team-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let button = Button::new("end-team-confirm").label(tr(confirm));
        let button = if delete {
            button.danger().disabled(!is_checked)
        } else {
            button.primary()
        };
        let button = button.on_click(move |_, window, cx| {
            let change = if delete {
                TeamChange::Delete
            } else {
                TeamChange::Archive {
                    read_only_site: is_checked,
                }
            };
            state.update(cx, |state, cx| state.change_team(&team_id, change, cx));
            window.close_dialog(cx);
        });
        let check = Checkbox::new("end-team-check")
            .label(tr(&format!("team_dialog.{check}")))
            .checked(is_checked)
            .on_click(move |now, window, cx| {
                checked.update(cx, |checked, _| *checked = *now);
                window.refresh();
            });
        dialog
            .title(title.clone())
            .when_some(text.clone(), Dialog::accessibility_description)
            .w(px(DIALOG_WIDTH))
            .child(
                v_flex()
                    .gap_4()
                    .children(text.clone().map(|text| read_text("end-team-text", text)))
                    .child(check),
            )
            .on_ok(|_, _, _| false)
            .footer(DialogFooter::new().child(cancel).child(button))
    });
}
