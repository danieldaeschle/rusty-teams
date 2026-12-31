//! What the owners of a team allow its members and guests, as the settings of a team in Teams.

use app_ui_kit::copied::CopyButton;
use app_ui_kit::spoken::{counted, read_heading, read_text};
use gpui_kit::component::button::Button;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::manage_team::MembersLoad;
use state::manage_team_settings::{JoinCodeLoad, SettingsLoad, TeamSettingKey};
use state::manage_team_tags::{TagSetting, TagsLoad};
use teams_core::{GiphyRating, JoinCodeRequest, TeamPermission, TeamSettingChange, TeamSettings};

use super::group_picture::{PictureOf, open_group_picture_dialog};
use super::manage_team_page::notice;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::manage_team::ManageTeam;
use crate::theme;

const CONTENT_WIDTH: f32 = 640.;
const INDENT: f32 = 24.;
/// `automaticTagsTeamSizeLimit` of Teams web.
const AUTOMATIC_TAGS_TEAM_SIZE: usize = 100;

const FOR_MEMBERS: [(TeamPermission, &str); 10] = [
    (TeamPermission::CreateChannels, "team_page.create_channels"),
    (
        TeamPermission::CreatePrivateChannels,
        "team_page.create_private_channels",
    ),
    (TeamPermission::DeleteChannels, "team_page.delete_channels"),
    (TeamPermission::AddApps, "team_page.add_apps"),
    (TeamPermission::UploadApps, "team_page.upload_apps"),
    (TeamPermission::ChangeTabs, "team_page.change_tabs"),
    (
        TeamPermission::OwnersDeleteMessages,
        "team_page.owners_delete_messages",
    ),
    (
        TeamPermission::ChangeConnectors,
        "team_page.change_connectors",
    ),
    (TeamPermission::DeleteMessages, "team_page.delete_messages"),
    (TeamPermission::EditMessages, "team_page.edit_messages"),
];

struct Controls<'a> {
    app: &'a Entity<AppState>,
    team: &'a ManageTeam,
    settings: &'a TeamSettings,
    changing_tag_settings: bool,
}

impl Controls<'_> {
    fn locked(&self, key: TeamSettingKey) -> bool {
        self.team.archived || self.team.settings.on_the_way.contains(&key)
    }

    fn checkbox(
        &self,
        label: &str,
        on: bool,
        allowed: bool,
        change: impl Fn(bool) -> TeamSettingChange + 'static,
    ) -> Div {
        let selector = format!("manage-team/{label}");
        let app = self.app.clone();
        let id = SharedString::from(selector.clone());
        let control = Checkbox::new(id)
            .label(tr(label))
            .checked(on)
            .disabled(!allowed || self.locked(change(on).into()))
            .on_click(move |on, _, cx| {
                let change = change(*on);
                app.update(cx, |state, cx| state.change_team_setting(change, cx));
            });
        v_flex()
            .items_start()
            .child(div().debug_selector(move || selector).child(control))
    }

    fn members(&self, permission: TeamPermission, label: &str) -> Div {
        let needed = permission.needs();
        let allowed = needed.is_none_or(|needed| self.settings.members_may(needed));
        let on = self.settings.members_may(permission);
        self.checkbox(label, on, allowed, move |on| {
            TeamSettingChange::Members(permission, on)
        })
    }

    fn guests(&self, permission: TeamPermission, label: &str, needs: &str) -> Div {
        let allowed = self.settings.members_may(permission);
        let on = self.settings.guests.contains(&permission);
        self.checkbox(label, on, allowed, move |on| {
            TeamSettingChange::Guests(permission, on)
        })
        .when(!allowed, |control| control.child(hint(needs)))
    }

    fn tags(&self, setting: TagSetting, label: &str, allowed: bool) -> Div {
        let selector = format!("manage-team/{label}");
        let (app, id) = (self.app.clone(), SharedString::from(selector.clone()));
        let shown = self.team.tag_settings();
        let free = !self.team.archived && !self.changing_tag_settings;
        let control = Checkbox::new(id)
            .label(tr(label))
            .checked(shown.is_some_and(|settings| setting.read(settings)))
            .disabled(shown.is_none() || !allowed || !free)
            .on_click(move |on, _, cx| {
                app.update(cx, |state, cx| state.change_tag_setting(setting, *on, cx));
            });
        v_flex()
            .items_start()
            .child(div().debug_selector(move || selector).child(control))
    }

    fn members_manage_tags(&self) -> Div {
        let control = self.tags(TagSetting::MembersManage, "team_page.manage_tags", true);
        match self.team.tags {
            TagsLoad::Off => control.child(hint("team_page.tags_off")),
            TagsLoad::Failed => control.child(hint("team_page.tags_failed")),
            _ => control,
        }
    }

    fn automatic_tags(&self) -> Option<Div> {
        self.team.tag_settings()?.enable_automatic_tags?;
        let small = !matches!(&self.team.members,
            MembersLoad::Loaded(members) if members.len() > AUTOMATIC_TAGS_TEAM_SIZE);
        Some(self.tags(TagSetting::Automatic, "team_page.automatic_tags", small))
    }

    fn rating(&self) -> Div {
        let app = self.app.clone();
        let shown = self.settings.giphy_rating;
        let allowed = self.settings.members_may(TeamPermission::Giphy)
            && !self.locked(TeamSettingKey::GiphyRating);
        v_flex()
            .pl(px(INDENT))
            .gap(px(6.))
            .items_start()
            .child(muted("team_page.giphy_rating"))
            .child(
                Button::new("team-giphy-rating")
                    .debug_selector(|| "manage-team/giphy-rating".into())
                    .outline()
                    .dropdown_caret(true)
                    .label(rating_label(shown))
                    .disabled(!allowed)
                    .dropdown_menu(move |menu, _, _| {
                        GiphyRating::ALL.into_iter().fold(menu, |menu, rating| {
                            let app = app.clone();
                            menu.item(
                                PopupMenuItem::new(rating_label(rating))
                                    .checked(rating == shown)
                                    .on_click(move |_, _, cx| {
                                        let change = TeamSettingChange::GiphyRating(rating);
                                        app.update(cx, |state, cx| {
                                            state.change_team_setting(change, cx)
                                        });
                                    }),
                            )
                        })
                    }),
            )
    }
}

fn rating_label(rating: GiphyRating) -> String {
    tr(match rating {
        GiphyRating::Strict => "team_page.giphy_rating_g",
        GiphyRating::Moderate => "team_page.giphy_rating_pg",
        GiphyRating::NoRestriction => "team_page.giphy_rating_pg13",
    })
}

fn muted(text: &str) -> Stateful<Div> {
    read_text(SharedString::from(text.to_owned()), tr(text))
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
}

fn hint(text: &str) -> Stateful<Div> {
    muted(text).pl(px(INDENT)).pt(px(2.))
}

fn heading(text: &str) -> Stateful<Div> {
    read_heading(SharedString::from(text.to_owned()), tr(text))
        .text_size(theme::text_body())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
}

fn section(title: &str, about: &str) -> Div {
    let head = v_flex()
        .gap(px(2.))
        .child(heading(title))
        .child(muted(about));
    v_flex().w_full().gap(px(10.)).child(head)
}

fn copy_code_button(copy: CopyButton) -> Button {
    Button::new("code-copy")
        .outline()
        .label(copy.label(tr("common.copy")))
        .accessibility_label(counted(&tr("team_page.team_code"), tr("common.copy")))
        .on_click(move |_, _, cx| copy.copy(cx))
}

fn join_code(app: &Entity<AppState>, team: &ManageTeam) -> Div {
    let action = |id: &'static str, label: &str, request: JoinCodeRequest| {
        let app = app.clone();
        Button::new(id)
            .debug_selector(move || format!("manage-team/{id}"))
            .label(tr(label))
            .accessibility_label(counted(&tr("team_page.team_code"), tr(label)))
            .disabled(team.archived)
            .on_click(move |_, _, cx| {
                app.update(cx, |state, cx| state.change_join_code(request, cx));
            })
    };
    let buttons = || h_flex().flex_wrap().gap(px(8.));
    let part = section("team_page.team_code", "team_page.team_code_about");
    let part =
        match &team.settings.code {
            JoinCodeLoad::Loading => part.child(muted("team_page.loading_settings")),
            JoinCodeLoad::Failed => part.child(muted("state.team.change_failed")),
            JoinCodeLoad::Loaded(None) => part.child(buttons().child(
                action("code-new", "team_page.generate_code", JoinCodeRequest::New).outline(),
            )),
            JoinCodeLoad::Loaded(Some(code)) => {
                let copy = CopyButton::new("code-copy", code.clone());
                part.child(
                    read_text("team-code", code.clone())
                        .debug_selector(|| "manage-team/code".into())
                        .text_size(theme::text_heading())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text()),
                )
                .child(
                    buttons()
                        .children(copy.news())
                        .child(copy_code_button(copy))
                        .child(
                            action("code-reset", "team_page.reset_code", JoinCodeRequest::New)
                                .outline()
                                .tooltip(tr("team_page.reset_code_about")),
                        )
                        .child(
                            action(
                                "code-remove",
                                "team_page.remove_code",
                                JoinCodeRequest::Remove,
                            )
                            .outline()
                            .tooltip(tr("team_page.remove_code_about")),
                        ),
                )
            }
        };
    part.child(muted("team_page.team_code_guests"))
}

pub(super) fn settings_body(
    app: &Entity<AppState>,
    team: &ManageTeam,
    picture_in_flight: bool,
    changing_tag_settings: bool,
) -> AnyElement {
    let settings = match &team.settings.load {
        SettingsLoad::Loading => {
            return notice(tr("team_page.loading_settings")).into_any_element();
        }
        SettingsLoad::Failed => {
            return notice(tr("state.team.change_failed")).into_any_element();
        }
        SettingsLoad::Loaded(settings) => settings,
    };
    let controls = Controls {
        app,
        team,
        settings,
        changing_tag_settings,
    };
    let members = FOR_MEMBERS.iter().map(|(permission, label)| {
        let control = controls.members(*permission, label);
        let Some(needed) = permission.needs() else {
            return control;
        };
        control
            .pl(px(INDENT))
            .when(!settings.members_may(needed), |control| {
                control.child(hint("team_page.private_channels_need"))
            })
    });
    let picture = {
        let (app, team_id) = (app.clone(), team.team_id.clone());
        Button::new("team-picture")
            .debug_selector(|| "manage-team/picture".into())
            .outline()
            .label(tr("team_page.change_picture"))
            .disabled(team.archived || picture_in_flight)
            .on_click(move |_, window, cx| {
                let of = PictureOf::Team(team_id.clone());
                open_group_picture_dialog(app.clone(), of, window, cx);
            })
    };
    v_flex()
        .debug_selector(|| "manage-team/settings".into())
        .w_full()
        .max_w(px(CONTENT_WIDTH))
        .px(px(8.))
        .pb(px(12.))
        .gap(px(28.))
        .child(
            v_flex()
                .gap(px(10.))
                .items_start()
                .child(heading("team_page.picture"))
                .child(picture),
        )
        .child(
            section(
                "team_page.member_permissions",
                "team_page.permissions_about",
            )
            .child(heading("team_page.members_can"))
            .children(members)
            .child(controls.members_manage_tags()),
        )
        .child(
            section("team_page.guest_permissions", "team_page.guests_about")
                .child(controls.guests(
                    TeamPermission::CreateChannels,
                    "team_page.guests_create_channels",
                    "team_page.guests_create_need",
                ))
                .child(controls.guests(
                    TeamPermission::DeleteChannels,
                    "team_page.guests_delete_channels",
                    "team_page.guests_delete_need",
                )),
        )
        .child(
            section("team_page.mentions", "team_page.mentions_about")
                .child(controls.members(TeamPermission::MentionTeam, "team_page.mention_team"))
                .child(
                    controls.members(TeamPermission::MentionChannels, "team_page.mention_channel"),
                )
                .children(controls.automatic_tags()),
        )
        .child(join_code(app, team))
        .child(
            section("team_page.fun_stuff", "team_page.fun_stuff_about")
                .child(controls.members(TeamPermission::Giphy, "team_page.giphy"))
                .child(controls.rating())
                .child(controls.members(TeamPermission::Stickers, "team_page.stickers"))
                .child(controls.members(TeamPermission::Memes, "team_page.memes")),
        )
        .into_any_element()
}
