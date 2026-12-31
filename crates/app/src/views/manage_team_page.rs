use crate::active_locale::localized_input;
use crate::i18n::{tr, tr_with};
use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{TeamMemberChange, team_avatar_key};

use super::add_team_members_dialog::open_add_team_members;
use super::avatar::{person_avatar, team_avatar};
use super::manage_team_channels::channels_body;
use super::manage_team_requests::{answer_all_buttons, requests_body};
use super::manage_team_settings::settings_body;
use super::manage_team_tags::tags_body;
use super::page_news::page_news;
use super::tag_dialog::open_create_tag;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::data::Directory;
use crate::manage_team::{MembersLoad, TeamMember, can_change_team_members, member_groups};
use crate::theme;
use app_ui_kit::scroll_edge::with_top_edge;
use app_ui_kit::spoken::{
    SpokenControl as _, counted, joined, open_words, read_heading, read_news,
};
use state::manage_team_tags::TeamPageTab;

const MANAGE_TEAM_TAG: &str = "shell/islands/main/manage-team";
const MANAGE_TEAM_SCROLL_DIVIDER: &str = "shell/islands/main/manage-team-divider-scroll";
const HEADER_HEIGHT: f32 = 60.;
const PAGE_PADDING: f32 = 20.;
const TEAM_AVATAR_SIZE: f32 = 32.;
const TEAM_AVATAR_RADIUS: f32 = 8.;
const MEMBER_AVATAR_SIZE: f32 = 32.;
const ROW_HEIGHT: f32 = 52.;
const SEARCH_WIDTH: f32 = 260.;
const SEARCH_HEIGHT: f32 = 32.;
const ROLE_WIDTH: f32 = 128.;
const REMOVE_WIDTH: f32 = 28.;
const LIST_MAX_WIDTH: f32 = 960.;
const OWNERS: &str = "manage-team-owners";
const OTHERS: &str = "manage-team-others";

pub struct ManageTeamPage {
    app: Entity<AppState>,
    search: Entity<InputState>,
    tag_search: Entity<InputState>,
    request_search: Entity<InputState>,
    channel_search: Entity<InputState>,
    /// The team the search for tags is about.
    searched_team: Option<String>,
    owners_open: bool,
    others_open: bool,
    scroll: ScrollHandle,
    _subscriptions: [Subscription; 5],
}

impl ManageTeamPage {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = localized_input(|| tr("team_page.search_placeholder"), window, cx);
        let tag_search = localized_input(|| tr("team_page.search_tags"), window, cx);
        let request_search = localized_input(|| tr("common.search"), window, cx);
        let channel_search = localized_input(|| tr("team_page.find_channel"), window, cx);
        let on_search =
            |_: &mut Self, _: Entity<InputState>, event: &InputEvent, cx: &mut Context<Self>| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            };
        let subscriptions = [
            cx.observe_in(&app, window, Self::on_state),
            cx.subscribe(&search, on_search),
            cx.subscribe(&tag_search, on_search),
            cx.subscribe(&request_search, on_search),
            cx.subscribe(&channel_search, on_search),
        ];
        ManageTeamPage {
            app,
            search,
            tag_search,
            request_search,
            channel_search,
            searched_team: None,
            owners_open: true,
            others_open: true,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn on_state(&mut self, app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) {
        let open = app.read(cx).manage_team.as_ref();
        let team = open.map(|open| open.team_id.clone());
        if team != self.searched_team {
            self.searched_team = team;
            for search in [&self.tag_search, &self.request_search, &self.channel_search] {
                search.update(cx, |search, cx| search.set_value("", window, cx));
            }
        }
        cx.notify();
    }

    fn section_open(&self, id: &str) -> bool {
        if id == OWNERS {
            self.owners_open
        } else {
            self.others_open
        }
    }

    fn toggle_section(&mut self, id: &str, cx: &mut Context<Self>) {
        let open = if id == OWNERS {
            &mut self.owners_open
        } else {
            &mut self.others_open
        };
        *open = !*open;
        cx.notify();
    }

    fn header(
        &self,
        team_id: &str,
        team_name: &str,
        shown: TeamPageTab,
        with_requests: bool,
        with_settings: bool,
        directory: &Directory,
        cx: &Context<Self>,
    ) -> Div {
        let tab = |id: &'static str, label: &str, tab: TeamPageTab| {
            let current = shown == tab;
            div()
                .id(id)
                .debug_selector(move || id.into())
                .role(Role::Tab)
                .aria_label(tr(label))
                .aria_selected(current)
                .h_full()
                .flex_none()
                .flex()
                .items_center()
                .border_b_2()
                .border_color(if current {
                    theme::accent()
                } else {
                    gpui_kit::transparent_black()
                })
                .cursor_pointer()
                .text_size(theme::text_body())
                .when(current, |tab| tab.font_weight(FontWeight::SEMIBOLD))
                .text_color(if current {
                    theme::text()
                } else {
                    theme::text_soft()
                })
                .child(tr(label))
                .on_press(cx.listener(move |this, _, _, cx| {
                    this.app
                        .update(cx, |state, cx| state.show_team_tab(tab, cx));
                }))
        };
        let photo = directory.avatar(&team_avatar_key(team_id));
        h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px(px(PAGE_PADDING))
            .gap(px(12.))
            .items_center()
            .child(
                div()
                    .id("manage-team-back")
                    .icon_button_named(tr("title_bar.back"))
                    .size(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::row_hover()))
                    .child(icon(IconName::ArrowLeft, 16., theme::text_muted()))
                    .on_press(cx.listener(|this, _, _, cx| {
                        this.app.update(cx, |state, cx| state.close_manage_team(cx));
                    })),
            )
            .child(team_avatar(
                photo,
                team_name,
                team_id,
                TEAM_AVATAR_SIZE,
                TEAM_AVATAR_RADIUS,
            ))
            .child(
                read_heading("manage-team-name", team_name.to_owned())
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_heading())
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme::text()),
            )
            .child(
                h_flex()
                    .id("manage-team-tabs")
                    .role(Role::TabList)
                    .ml(px(12.))
                    .h_full()
                    .flex_none()
                    .gap(px(20.))
                    .child(tab(
                        "manage-team/tab/members",
                        "team_page.members",
                        TeamPageTab::Members,
                    ))
                    .child(tab(
                        "manage-team/tab/channels",
                        "team_page.channels",
                        TeamPageTab::Channels,
                    ))
                    .when(with_settings, |tabs| {
                        tabs.child(tab(
                            "manage-team/tab/settings",
                            "team_page.settings",
                            TeamPageTab::Settings,
                        ))
                    })
                    .child(tab(
                        "manage-team/tab/tags",
                        "team_page.tags",
                        TeamPageTab::Tags,
                    ))
                    .when(with_requests, |tabs| {
                        tabs.child(tab(
                            "manage-team/tab/requests",
                            "team_page.pending_requests",
                            TeamPageTab::PendingRequests,
                        ))
                    }),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .id("manage-team-in-browser")
                    .button_named(tr("team_page.open_in_browser"))
                    .h(px(28.))
                    .px(px(10.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(theme::text_label())
                    .text_color(theme::text_soft())
                    .hover(|button| button.bg(theme::row_hover()))
                    .child(icon(IconName::ExternalLink, 14., theme::text_muted()))
                    .child(tr("team_page.open_in_browser"))
                    .on_press(cx.listener(|this, _, _, cx| {
                        this.app.update(cx, |state, cx| {
                            if let Some(team_id) =
                                state.manage_team.as_ref().map(|open| open.team_id.clone())
                            {
                                state.manage_team_in_browser(&team_id, cx);
                            }
                        });
                    })),
            )
    }

    fn search_box(&self, search: &Entity<InputState>) -> Div {
        h_flex()
            .w(px(SEARCH_WIDTH))
            .max_w_full()
            .h(px(SEARCH_HEIGHT))
            .px(px(10.))
            .gap(px(8.))
            .items_center()
            .rounded(px(6.))
            .bg(theme::popup())
            .child(icon(IconName::Search, 14., theme::text_muted()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(search).appearance(false).bordered(false)),
            )
    }

    fn section(
        &self,
        id: &'static str,
        title: &str,
        members: &[&TeamMember],
        open: bool,
        can_change: bool,
        directory: &Directory,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let page = cx.entity();
        let toggle = h_flex()
            .id(id)
            .button_named(joined([counted(title, members.len()), open_words(open)]))
            .h(px(32.))
            .flex_none()
            .gap(px(6.))
            .items_center()
            .cursor_pointer()
            .text_size(theme::text_body())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .child(icon(
                if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                14.,
                theme::text_muted(),
            ))
            .child(format!("{title} ({})", members.len()))
            .on_fold(
                open,
                move |cx| page.read(cx).section_open(id),
                cx.listener(move |this, _, _, cx| this.toggle_section(id, cx)),
            );
        let section = v_flex().id(SharedString::from(format!("{id}-section")));
        section.w_full().child(toggle).when(open, |section| {
            section.children(members.iter().enumerate().map(|(index, member)| {
                let changes = can_change.then_some(&self.app);
                member_row(index, member, changes, directory)
            }))
        })
    }
}

fn role_label(owner: bool) -> String {
    tr(if owner {
        "team_page.owner"
    } else {
        "team_page.member"
    })
}

/// Teams lets an owner pick the role of everyone but guests.
fn role_picker(
    app: &Entity<AppState>,
    user_id: &str,
    name: &str,
    owner: bool,
) -> impl IntoElement + use<> {
    let (app, picked_user) = (app.clone(), user_id.to_owned());
    Button::new(SharedString::from(format!("team-role-{user_id}")))
        .ghost()
        .small()
        .dropdown_caret(true)
        .label(role_label(owner))
        .accessibility_label(counted(name, role_label(owner)))
        .dropdown_menu(move |menu, _, _| {
            [true, false].into_iter().fold(menu, |menu, wanted| {
                let (app, user_id) = (app.clone(), picked_user.clone());
                menu.item(
                    PopupMenuItem::new(role_label(wanted))
                        .checked(wanted == owner)
                        .on_click(move |_, _, cx| {
                            if wanted == owner {
                                return;
                            }
                            let change = if wanted {
                                TeamMemberChange::MakeOwner
                            } else {
                                TeamMemberChange::MakeMember
                            };
                            app.update(cx, |state, cx| {
                                state.change_team_member(&user_id, change, cx)
                            });
                        }),
                )
            })
        })
}

fn remove_button(app: &Entity<AppState>, user_id: &str, name: &str) -> Button {
    let (app, removed_user) = (app.clone(), user_id.to_owned());
    Button::new(SharedString::from(format!("team-remove-{user_id}")))
        .ghost()
        .small()
        .icon(IconName::Close)
        .tooltip(tr_with("team_page.remove", &[("name", name)]))
        .on_click(move |_, _, cx| {
            app.update(cx, |state, cx| {
                state.change_team_member(&removed_user, TeamMemberChange::Remove, cx)
            });
        })
}

/// Starts where the label of `role_picker` starts.
fn fixed_role(label: String) -> AnyElement {
    div().px(px(7.)).child(label).into_any_element()
}

/// `changes` is set for an owner of the team.
fn member_row(
    index: usize,
    member: &TeamMember,
    changes: Option<&Entity<AppState>>,
    directory: &Directory,
) -> Div {
    let changes = changes.zip(member.user_id.as_deref());
    let role = match changes {
        _ if member.guest => Err(tr("team_page.guest")),
        None => Err(role_label(member.owner)),
        Some(picked) => Ok(picked),
    };
    let spoken = joined([
        member.name.clone(),
        role.as_ref().err().cloned().unwrap_or_default(),
        member.email.clone().unwrap_or_default(),
    ]);
    let role = match role {
        Ok((app, user_id)) => {
            role_picker(app, user_id, &member.name, member.owner).into_any_element()
        }
        Err(label) => fixed_role(label),
    };
    let key = member.user_id.clone().unwrap_or_else(|| index.to_string());
    // An owner has to become a member first, as in Teams.
    let remove = changes
        .filter(|_| !member.owner)
        .map(|(app, user_id)| remove_button(app, user_id, &member.name));
    h_flex()
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex_none()
        .px(px(8.))
        .gap(px(12.))
        .items_center()
        .rounded(px(8.))
        .hover(|row| row.bg(theme::row_hover()))
        .child(
            div()
                .flex_none()
                .size(px(MEMBER_AVATAR_SIZE))
                .child(person_avatar(
                    directory,
                    member.user_id.as_deref(),
                    &member.name,
                    MEMBER_AVATAR_SIZE,
                )),
        )
        .child(
            v_flex()
                .id(SharedString::from(format!("team-member-{key}")))
                .text_reading(spoken)
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .truncate()
                        .text_size(theme::text_body())
                        .text_color(theme::text())
                        .child(member.name.clone()),
                )
                .children(member.email.clone().map(|email| {
                    div()
                        .truncate()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(email)
                })),
        )
        .child(
            div()
                .flex_none()
                .w(px(ROLE_WIDTH))
                .text_size(theme::text_label())
                .text_color(theme::text_soft())
                .child(role),
        )
        .when(changes.is_some(), |row| {
            row.child(div().flex_none().w(px(REMOVE_WIDTH)).children(remove))
        })
}

/// A loading text or a reason, said when it appears.
pub(super) fn notice(text: String) -> Stateful<Div> {
    centered(read_news("team-page-notice", text))
}

/// The drawn text repeats the search text, which would be said again at each letter.
pub(super) fn no_match(text: String) -> Stateful<Div> {
    let found_nothing = div()
        .id("team-page-no-match")
        .text_reading(tr("team_page.no_channel_match"))
        .aria_live_polite();
    centered(found_nothing.child(text))
}

fn centered(text: Stateful<Div>) -> Stateful<Div> {
    text.py(px(32.))
        .text_center()
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
}

impl Render for ManageTeamPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.search.read(cx).value().to_string();
        let state = self.app.read(cx);
        let Some(manage_team) = state.manage_team.as_ref() else {
            return div().into_any_element();
        };
        let directory = &state.directory;
        let my_user_id = directory.me.as_ref().map(|me| me.user_id.as_str());
        let on_tags = manage_team.tab == TeamPageTab::Tags;
        let on_requests = manage_team.tab == TeamPageTab::PendingRequests;
        let on_channels = manage_team.tab == TeamPageTab::Channels;
        let on_settings = manage_team.tab == TeamPageTab::Settings;
        let picture_in_flight = state.team_picture_in_flight(&manage_team.team_id);
        let can_add = matches!(
            &manage_team.members,
            MembersLoad::Loaded(members) if can_change_team_members(members, my_user_id)
        );
        let toolbar = h_flex()
            .w_full()
            .px(px(8.))
            .justify_between()
            .gap(px(12.))
            .child(self.search_box(match manage_team.tab {
                TeamPageTab::Members | TeamPageTab::Settings => &self.search,
                TeamPageTab::Tags => &self.tag_search,
                TeamPageTab::Channels => &self.channel_search,
                TeamPageTab::PendingRequests => &self.request_search,
            }))
            .when(on_requests, |toolbar| {
                toolbar.child(answer_all_buttons(&self.app, manage_team))
            })
            .when(
                can_add && manage_team.tab == TeamPageTab::Members,
                |toolbar| {
                    let app = self.app.clone();
                    toolbar.child(
                        Button::new("team-add-member")
                            .outline()
                            .icon(IconName::UserPlus)
                            .label(tr("team_page.add_member"))
                            .on_click(move |_, window, cx| open_add_team_members(&app, window, cx)),
                    )
                },
            )
            .when(
                on_tags && manage_team.may_change_tags(my_user_id),
                |toolbar| {
                    let app = self.app.clone();
                    toolbar.child(
                        Button::new("team-create-tag")
                            .debug_selector(|| "manage-team/create-tag".into())
                            .outline()
                            .icon(IconName::Plus)
                            .label(tr("team_page.create_tag"))
                            .on_click(move |_, window, cx| open_create_tag(&app, window, cx)),
                    )
                },
            );
        let body: Vec<AnyElement> = match &manage_team.members {
            _ if on_tags => {
                let query = self.tag_search.read(cx).value().to_string();
                tags_body(&self.app, manage_team, &query, cx)
            }
            _ if on_channels => {
                let query = self.channel_search.read(cx).value().to_string();
                channels_body(&self.app, state, manage_team, &query)
            }
            _ if on_settings => vec![settings_body(
                &self.app,
                manage_team,
                picture_in_flight,
                state.changing_tag_settings(),
            )],
            _ if on_requests => {
                let query = self.request_search.read(cx).value().to_string();
                requests_body(&self.app, manage_team, &query, directory)
            }
            MembersLoad::Loading => {
                vec![notice(tr("team_page.loading")).into_any_element()]
            }
            MembersLoad::Failed(message) => vec![notice(message.clone()).into_any_element()],
            MembersLoad::Loaded(members) => {
                let groups = member_groups(members, &query);
                let can_change = can_change_team_members(members, my_user_id);
                if groups.owners.is_empty() && groups.others.is_empty() {
                    vec![
                        no_match(tr_with("team_page.no_match", &[("query", query.trim())]))
                            .into_any_element(),
                    ]
                } else {
                    vec![
                        self.section(
                            OWNERS,
                            &tr("team_page.owners"),
                            &groups.owners,
                            self.owners_open,
                            can_change,
                            directory,
                            cx,
                        )
                        .into_any_element(),
                        self.section(
                            OTHERS,
                            &tr("team_page.members_and_guests"),
                            &groups.others,
                            self.others_open,
                            can_change,
                            directory,
                            cx,
                        )
                        .into_any_element(),
                    ]
                }
            }
        };
        v_flex()
            .debug_selector(|| MANAGE_TEAM_TAG.into())
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .rounded(px(10.))
            .bg(theme::surface())
            .overflow_hidden()
            .child(self.header(
                &manage_team.team_id,
                &manage_team.team_name,
                manage_team.tab,
                on_requests || manage_team.shows_requests(my_user_id),
                on_settings || manage_team.shows_settings(my_user_id),
                directory,
                cx,
            ))
            .children(page_news(state))
            .child(div().w_full().h(px(1.)).flex_none().bg(theme::border()))
            .child(with_top_edge(
                v_flex()
                    .id("manage-team-list")
                    .flex_1()
                    .min_h_0()
                    .px(px(PAGE_PADDING - 8.))
                    .py(px(12.))
                    .overflow_y_scrollbar()
                    .track_scroll(&self.scroll)
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(LIST_MAX_WIDTH))
                            .gap(px(12.))
                            .when(!on_settings, |page| page.child(toolbar))
                            .children(body),
                    ),
                &self.scroll,
                MANAGE_TEAM_SCROLL_DIVIDER,
            ))
            .into_any_element()
    }
}
