//! The page with all teams, laid out like Teams' "Your teams and channels".

use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl as _, announcement, joined, read_heading, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::all_teams::AllTeamsTab;
use teams_core::{TeamRole, team_avatar_key};

use super::avatar::team_avatar;
use super::sidebar::{menu_state_of_team, team_menu};
use super::widgets::icon;
use crate::active_locale::{ActiveLocale, localized_input};
use crate::all_teams::{ListedTeam, TeamFilter, TeamSort, listed_teams};
use crate::app_state::{AppEvent, AppState};
use crate::i18n::{tr, tr_with};
use crate::theme;

pub const ALL_TEAMS_TAG: &str = "shell/islands/main/all-teams";
const HEADER_HEIGHT: f32 = 48.;
pub(super) const PAGE_PADDING: f32 = 24.;
/// Rows reach into the page's padding, so that their text lines up with the title.
pub(super) const ROW_INSET: f32 = 10.;
const ROW_HEIGHT: f32 = 60.;
const AVATAR_SIZE: f32 = 36.;
const AVATAR_RADIUS: f32 = 8.;
const CHIP_HEIGHT: f32 = 28.;
const SEARCH_WIDTH: f32 = 220.;
const SEARCH_MIN_WIDTH: f32 = 140.;

fn filter_label(filter: TeamFilter) -> String {
    tr(match filter {
        TeamFilter::All => "all_teams.all",
        TeamFilter::Owned => "all_teams.owned",
        TeamFilter::ChannelsHidden => "all_teams.channels_hidden",
        TeamFilter::ChannelsShown => "all_teams.channels_shown",
        TeamFilter::Archived => "all_teams.archived",
    })
}

fn sort_label(sort: TeamSort) -> String {
    tr(match sort {
        TeamSort::AToZ => "all_teams.a_to_z",
        TeamSort::ZToA => "all_teams.z_to_a",
        TeamSort::TeamType => "all_teams.team_type",
        TeamSort::MembershipType => "all_teams.membership_type",
        TeamSort::VisibilityType => "all_teams.visibility_type",
    })
}

pub struct AllTeamsView {
    pub(super) app: Entity<AppState>,
    search: Entity<InputState>,
    filter: TeamFilter,
    sort: TeamSort,
    listed: Vec<ListedTeam>,
    was_open: bool,
    scroll: UniformListScrollHandle,
    pub(super) activity_scroll: UniformListScrollHandle,
    /// Of the analytics, which are wider than a narrow window.
    pub(super) sideways_scroll: ScrollHandle,
    pub(super) invites_scroll: ScrollHandle,
    focus_handle: FocusHandle,
    _subscriptions: [Subscription; 3],
}

impl AllTeamsView {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = localized_input(|| tr("all_teams.search"), window, cx);
        let subscriptions = [
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.start_over(cx);
                }
            }),
            cx.subscribe_in(
                &app,
                window,
                |this, _, event: &AppEvent, window, cx| match event {
                    AppEvent::Sidebar => this.on_teams(window, cx),
                    AppEvent::Refresh | AppEvent::Directory => cx.notify(),
                    _ => {}
                },
            ),
            cx.observe_global::<ActiveLocale>(|_, cx| cx.notify()),
        ];
        AllTeamsView {
            app,
            search,
            filter: TeamFilter::default(),
            sort: TeamSort::default(),
            listed: Vec::new(),
            was_open: false,
            scroll: UniformListScrollHandle::new(),
            activity_scroll: UniformListScrollHandle::new(),
            sideways_scroll: ScrollHandle::new(),
            invites_scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    fn on_teams(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self.app.read(cx).all_teams.is_some();
        let was_open = std::mem::replace(&mut self.was_open, open);
        let opened = open && !was_open;
        if opened {
            (self.filter, self.sort) = Default::default();
            self.search
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            (self.activity_scroll).scroll_to_item(0, ScrollStrategy::Top);
            self.sideways_scroll.set_offset(Point::default());
            self.invites_scroll.set_offset(Point::default());
        }
        if open {
            self.list_again(cx);
        }
        if opened {
            let teams = self.listed.iter().map(|team| team_avatar_key(&team.id));
            let teams = teams.collect();
            self.app
                .update(cx, |state, cx| state.request_avatars(teams, cx));
        }
    }

    fn start_over(&mut self, cx: &mut Context<Self>) {
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.list_again(cx);
    }

    fn list_again(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value();
        let state = self.app.read(cx);
        self.listed = match &state.all_teams {
            Some(open) => listed_teams(
                &state.sidebar.teams,
                &open.about,
                &query,
                self.filter,
                self.sort,
            ),
            None => Vec::new(),
        };
        cx.notify();
    }

    fn filter_by(&mut self, filter: TeamFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.start_over(cx);
    }

    fn tabs(&self, shown: AllTeamsTab, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let with_invites = self.app.read(cx).shows_channel_invites();
        let tabs = [
            ("all-teams/tab/teams", "rail.teams", AllTeamsTab::Teams),
            (
                "all-teams/tab/invites",
                "all_teams.invites",
                AllTeamsTab::Invites,
            ),
            (
                "all-teams/tab/analytics",
                "all_teams.analytics",
                AllTeamsTab::Analytics,
            ),
        ];
        let tabs = (tabs.into_iter())
            .filter(|(_, _, tab)| with_invites || *tab != AllTeamsTab::Invites)
            .map(|(id, label, tab)| {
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
                    .relative()
                    .border_color(transparent_black())
                    .tab_stop_with_ring()
                    .when(current, |tab| {
                        let line = div().absolute().left_0().right_0().bottom_0();
                        tab.child(line.h(px(2.)).bg(theme::accent()))
                    })
                    .cursor_pointer()
                    .text_size(theme::text_body())
                    .when(current, |tab| tab.font_weight(FontWeight::SEMIBOLD))
                    .text_color(match current {
                        true => theme::text(),
                        false => theme::text_soft(),
                    })
                    .child(tr(label))
                    .on_press(cx.listener(move |this, _, _, cx| {
                        (this.app).update(cx, |state, cx| state.show_all_teams_tab(tab, cx));
                    }))
            })
            .collect::<Vec<_>>();
        h_flex()
            .id("all-teams-tabs")
            .role(Role::TabList)
            .ml(px(12.))
            .h_full()
            .min_w_0()
            .overflow_x_scroll()
            .gap(px(20.))
            .children(tabs)
    }

    fn header(&self, shown: AllTeamsTab, cx: &mut Context<Self>) -> Div {
        let mut title = read_heading("all-teams-title", tr("all_teams.title"))
            .min_w_0()
            .truncate()
            .text_size(px(16.))
            .font_weight(FontWeight::SEMIBOLD);
        // The title gives way before the tabs do.
        title.style().flex_shrink = Some(1000.);
        h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px(px(PAGE_PADDING))
            .gap(px(8.))
            .items_center()
            .child(title)
            .child(self.tabs(shown, cx))
            .child(div().flex_1())
            .child(
                div()
                    .id("all-teams-close")
                    .debug_selector(|| "all-teams-close".into())
                    .size(px(28.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .icon_button_named(tr("common.close"))
                    .child(icon(IconName::Close, 16., theme::text_soft()))
                    .on_press(cx.listener(|this, _, _, cx| {
                        this.app.update(cx, |state, cx| state.close_all_teams(cx));
                    })),
            )
    }

    fn chip(&self, filter: TeamFilter, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.filter == filter;
        let id = match filter {
            TeamFilter::All => "all-teams-filter-all",
            _ => "all-teams-filter",
        };
        div()
            .id(id)
            .debug_selector(move || id.into())
            .h(px(CHIP_HEIGHT))
            .px(px(12.))
            .flex()
            .flex_none()
            .items_center()
            .rounded_full()
            .text_size(theme::text_small())
            .cursor_pointer()
            .button_named(filter_label(filter))
            .aria_toggled(Toggled::from(selected))
            .when(selected, |chip| {
                chip.bg(theme::accent()).text_color(theme::on_accent())
            })
            .when(!selected, |chip| {
                chip.bg(theme::surface_raised())
                    .text_color(theme::text_soft())
                    .hover(|chip| chip.bg(theme::border_strong()))
            })
            .child(filter_label(filter))
            .on_press(cx.listener(move |this, _, _, cx| this.filter_by(filter, cx)))
    }

    fn more_filters(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (view, chosen) = (cx.weak_entity(), self.filter);
        div().debug_selector(|| "all-teams-more".into()).child(
            Button::new("all-teams-more")
                .ghost()
                .small()
                .label(tr("all_teams.more_filters"))
                .dropdown_caret(true)
                .dropdown_menu(move |menu, _, _| {
                    [
                        TeamFilter::Owned,
                        TeamFilter::ChannelsHidden,
                        TeamFilter::ChannelsShown,
                        TeamFilter::Archived,
                    ]
                    .into_iter()
                    .filter(|filter| *filter != chosen)
                    .fold(menu, |menu, filter| {
                        let view = view.clone();
                        menu.item(PopupMenuItem::new(filter_label(filter)).on_click(
                            move |_, _, cx| {
                                view.update(cx, |view, cx| view.filter_by(filter, cx)).ok();
                            },
                        ))
                    })
                }),
        )
    }

    fn sort_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (view, chosen) = (cx.weak_entity(), self.sort);
        let label = tr_with("all_teams.sort", &[("sort", &sort_label(chosen))]);
        div().debug_selector(|| "all-teams-sort".into()).child(
            Button::new("all-teams-sort")
                .ghost()
                .small()
                .label(label)
                .dropdown_caret(true)
                .dropdown_menu(move |menu, _, _| {
                    TeamSort::ALL.into_iter().fold(menu, |menu, sort| {
                        let view = view.clone();
                        let item = PopupMenuItem::new(sort_label(sort)).checked(sort == chosen);
                        menu.item(item.on_click(move |_, _, cx| {
                            view.update(cx, |view, cx| {
                                view.sort = sort;
                                view.start_over(cx);
                            })
                            .ok();
                        }))
                    })
                }),
        )
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        // As in Teams: "Teams you own" beside "All" only until another filter is chosen.
        let second = match self.filter {
            TeamFilter::All => TeamFilter::Owned,
            chosen => chosen,
        };
        h_flex()
            .flex_none()
            .flex_wrap()
            .px(px(PAGE_PADDING))
            .py(px(8.))
            .gap(px(8.))
            .items_center()
            .child(self.chip(TeamFilter::All, cx))
            .child(self.chip(second, cx))
            .child(self.more_filters(cx))
            .child(div().flex_1())
            .child(self.sort_button(cx))
            .child(
                h_flex()
                    .debug_selector(|| "all-teams-search".into())
                    .w(px(SEARCH_WIDTH))
                    .min_w(px(SEARCH_MIN_WIDTH))
                    .h(px(32.))
                    .px(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(8.))
                    .bg(theme::surface_raised())
                    .child(icon(IconName::Search, 14., theme::text_muted()))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search)
                                .appearance(false)
                                .bordered(false)
                                .aria_label(tr("all_teams.search")),
                        ),
                    ),
            )
    }

    fn body(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.listed.is_empty() {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .px(px(PAGE_PADDING))
                .child(
                    read_text("all-teams-none", tr("all_teams.no_results"))
                        .text_center()
                        .text_size(theme::text_body())
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .into_any_element();
        }
        let rows = cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
            let teams = this.listed.get(range).unwrap_or_default();
            let rows = teams.iter().map(|team| team_row(&this.app, team, cx));
            rows.collect::<Vec<_>>()
        });
        uniform_list("all-teams-list", self.listed.len(), rows)
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0()
            .w_full()
            .px(px(PAGE_PADDING - ROW_INSET))
            .pb(px(PAGE_PADDING - ROW_INSET))
            .into_any_element()
    }
}

impl Render for AllTeamsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.app.read(cx).all_teams.as_ref();
        let shown = open.map(|open| open.tab).unwrap_or_default();
        let count = self.listed.len().to_string();
        let news = match self.listed.is_empty() {
            true => tr("all_teams.no_results"),
            false => tr_with("all_teams.displaying", &[("count", &count)]),
        };
        v_flex()
            .id("all-teams-view")
            .debug_selector(|| ALL_TEAMS_TAG.into())
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .rounded(px(10.))
            .overflow_hidden()
            .bg(theme::surface())
            .text_color(theme::text())
            .child(self.header(shown, cx))
            .child(div().w_full().h(px(1.)).flex_none().bg(theme::border()))
            .map(|page| match shown {
                AllTeamsTab::Teams => page
                    .child(announcement("all-teams-news", news))
                    .child(self.toolbar(cx))
                    .child(self.body(cx)),
                AllTeamsTab::Invites => page.child(self.invites(cx)),
                AllTeamsTab::Analytics => page.child(self.activity(cx)),
            })
    }
}

fn role_label(role: TeamRole) -> String {
    tr(match role {
        TeamRole::Owner => "all_teams.owner",
        TeamRole::Member => "all_teams.member",
        TeamRole::Guest => "all_teams.guest",
    })
}

/// What stands below the name: who can join, how many people and channels.
fn facts(team: &ListedTeam) -> Vec<String> {
    let people = (team.about.people > 0).then(|| {
        let count = team.about.people.to_string();
        tr_with("all_teams.people", &[("count", &count)])
    });
    let channels = team.channels.to_string();
    let privacy = team.about.private.map(|private| {
        tr(match private {
            true => "all_teams.private",
            false => "all_teams.public",
        })
    });
    (privacy.into_iter())
        .chain(people)
        .chain([tr_with("all_teams.channels", &[("count", &channels)])])
        .collect()
}

fn divider() -> Div {
    div()
        .w(px(1.))
        .h(px(12.))
        .flex_none()
        .bg(theme::border_strong())
}

fn team_row(app: &Entity<AppState>, team: &ListedTeam, cx: &App) -> AnyElement {
    let state = app.read(cx);
    let menu_state = (state.sidebar.teams.iter())
        .find(|entry| entry.team.id == team.id)
        .map(|entry| menu_state_of_team(state, entry))
        .unwrap_or_default();
    let facts = facts(team);
    let role = role_label(team.about.role);
    let hidden = (!team.shows_channels).then(|| tr("all_teams.all_channels_hidden"));
    let mut words = vec![team.name.clone()];
    if team.about.archived {
        words.push(tr("all_teams.archived_team"));
    }
    words.extend(facts.iter().cloned());
    words.push(team.about.description.clone());
    words.extend(hidden.clone());
    words.push(role.clone());
    let photo = state.directory.avatar(&team_avatar_key(&team.id));
    let selector = format!("all-teams/{}", team.name);
    let id = SharedString::from(format!("all-teams-{}", team.id));
    let more_id = SharedString::from(format!("{id}-more"));
    let (open_app, open_id) = (app.clone(), team.id.clone());
    let (menu_app, menu_id) = (app.clone(), team.id.clone());
    let (context_app, context_id) = (app.clone(), team.id.clone());
    let mut below = h_flex()
        .min_w_0()
        .gap(px(8.))
        .items_center()
        .text_size(theme::text_small())
        .text_color(theme::text_muted());
    for (at, fact) in facts.into_iter().enumerate() {
        below = below
            .when(at > 0, |row| row.child(divider()))
            .child(div().flex_none().child(fact));
    }
    if !team.about.description.is_empty() {
        // A description can have several lines, the row has room for one.
        let line = team.about.description.split_whitespace();
        let line = line.collect::<Vec<_>>().join(" ");
        below = below
            .child(divider())
            .child(div().flex_1().min_w_0().truncate().child(line));
    }
    h_flex()
        .id(id)
        .debug_selector(move || selector)
        .button_named(joined(words))
        .h(px(ROW_HEIGHT))
        .flex_none()
        .w_full()
        .px(px(ROW_INSET))
        .gap(px(12.))
        .items_center()
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|row| row.bg(theme::row_hover()))
        .child(team_avatar(
            photo,
            &team.name,
            &team.id,
            AVATAR_SIZE,
            AVATAR_RADIUS,
        ))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    h_flex()
                        .min_w_0()
                        .gap(px(6.))
                        .items_center()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(theme::text_body())
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(team.name.clone()),
                        )
                        .when(team.about.archived, |row| {
                            row.child(icon(IconName::Archive, 14., theme::text_muted()))
                        }),
                )
                .child(below),
        )
        .when(hidden.is_some(), |row| {
            row.child(icon(IconName::EyeOff, 16., theme::text_muted()))
                .child(divider())
        })
        .child(
            div()
                .flex_none()
                .text_size(theme::text_small())
                .text_color(theme::text_soft())
                .child(role),
        )
        .child(
            div()
                .debug_selector(|| "all-teams-row-more".into())
                // A press on the button must not open the team under it.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    Button::new(more_id)
                        .ghost()
                        .small()
                        .icon(IconName::Ellipsis)
                        .accessibility_label(tr("sidebar.more_options"))
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                            team_menu(menu, menu_app.clone(), &menu_id, menu_state)
                        }),
                ),
        )
        .on_press(move |_: &ClickEvent, _, cx| {
            open_app.update(cx, |state, cx| state.open_team_channels(&open_id, cx))
        })
        .context_menu(move |menu, _, _| {
            team_menu(menu, context_app.clone(), &context_id, menu_state)
        })
        .into_any_element()
}
