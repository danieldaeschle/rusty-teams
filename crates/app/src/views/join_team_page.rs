//! "Join a team", laid out like in Teams: search and the kind of list on the left, cards on the right.

use app_ui_kit::spoken::{
    SpokenControl as _, announcement, counted, read_heading, read_news, read_text,
};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::JoinableTeam;

use super::avatar::team_avatar;
use super::page_news::page_news;
use super::widgets::icon;
use crate::active_locale::localized_input;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::join_teams::{JoinStep, TeamsLoad, search_query};
use crate::theme;

const JOIN_TEAM_TAG: &str = "shell/islands/main/join-team";
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(200);
const PAGE_PADDING: f32 = 24.;
const CARD_WIDTH: f32 = 220.;
const CARD_HEIGHT: f32 = 252.;
const CARD_GAP: f32 = 16.;
const CARD_IMAGE: f32 = 64.;
const CARD_IMAGE_RADIUS: f32 = 8.;
const DESCRIPTION_LINES: usize = 3;

pub struct JoinTeamList {
    app: Entity<AppState>,
    search: Entity<InputState>,
    pending_search: Option<Task<()>>,
    was_open: bool,
    _subscriptions: [Subscription; 2],
}

impl JoinTeamList {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = localized_input(|| tr("join_team.search"), window, cx);
        let subscriptions = [
            cx.observe_in(&app, window, |this, app, window, cx| {
                let open = app.read(cx).join_teams.is_some();
                if open && !this.was_open {
                    this.search
                        .update(cx, |search, cx| search.set_value("", window, cx));
                }
                this.was_open = open;
                cx.notify();
            }),
            cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.search_soon(cx);
                }
            }),
        ];
        JoinTeamList {
            app,
            search,
            pending_search: None,
            was_open: false,
            _subscriptions: subscriptions,
        }
    }

    fn search_soon(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        self.pending_search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            this.update(cx, |this, cx| {
                let text = this.search.read(cx).value().to_string();
                this.app
                    .update(cx, |state, cx| state.search_joinable_teams(&text, cx));
            })
            .ok();
        }));
    }
}

fn list_row(id: &'static str, label: String, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Tab)
        .aria_label(label.clone())
        .aria_selected(selected)
        .mx(px(6.))
        .px(px(10.))
        .h(px(36.))
        .flex()
        .items_center()
        .rounded(px(8.))
        .cursor_pointer()
        .text_size(theme::text_body())
        .text_color(theme::text())
        .when(selected, |row| {
            row.bg(theme::surface_raised())
                .font_weight(FontWeight::SEMIBOLD)
        })
        .hover(|row| row.bg(theme::row_hover()))
        .child(label)
}

impl Render for JoinTeamList {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let searching = !search_query(&self.search.read(cx).value()).is_empty();
        let app = self.app.clone();
        let back = Button::new("join-team-back")
            .ghost()
            .icon(IconName::ArrowLeft)
            .tooltip(tr("title_bar.back"))
            .on_click(move |_, _, cx| app.update(cx, |state, cx| state.close_join_teams(cx)));
        v_flex()
            .w_full()
            .h_full()
            .rounded(px(10.))
            .bg(theme::surface())
            .overflow_hidden()
            .child(
                h_flex()
                    .flex_none()
                    .h(px(52.))
                    .px(px(8.))
                    .gap(px(4.))
                    .items_center()
                    .child(back)
                    .child(
                        read_heading("join-team-title", tr("join_team.discover"))
                            .min_w_0()
                            .truncate()
                            .text_size(theme::text_heading())
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::text()),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .mx(px(16.))
                    .mb(px(8.))
                    .h(px(32.))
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
                            .child(Input::new(&self.search).appearance(false).bordered(false)),
                    ),
            )
            .child(
                v_flex()
                    .id("join-team-lists")
                    .role(Role::TabList)
                    .when(searching, |lists| {
                        lists.child(list_row(
                            "join-team-results",
                            tr("join_team.search_results"),
                            true,
                        ))
                    })
                    .child(
                        list_row(
                            "join-team-suggested",
                            tr("join_team.teams_for_you"),
                            !searching,
                        )
                        .on_press(cx.listener(|this, _, window, cx| {
                            this.search
                                .update(cx, |search, cx| search.set_value("", window, cx));
                            this.search_soon(cx);
                        })),
                    ),
            )
    }
}

pub struct JoinTeamPage {
    app: Entity<AppState>,
    code: Entity<InputState>,
    scroll: ScrollHandle,
    _subscriptions: [Subscription; 2],
}

impl JoinTeamPage {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let code = localized_input(|| tr("join_team.enter_code"), window, cx);
        let subscriptions = [
            cx.observe(&app, |_, _, cx| cx.notify()),
            cx.subscribe(&code, |this, _, event: &InputEvent, cx| match event {
                InputEvent::PressEnter { .. } => this.join_by_code(cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            }),
        ];
        JoinTeamPage {
            app,
            code,
            scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    fn join_by_code(&mut self, cx: &mut Context<Self>) {
        let code = self.code.read(cx).value().to_string();
        self.app
            .update(cx, |state, cx| state.join_team_with_code(&code, cx));
    }

    fn code_card(&self, step: Option<JoinStep>, cx: &mut Context<Self>) -> Stateful<Div> {
        let empty = self.code.read(cx).value().trim().is_empty();
        let image = div()
            .size(px(CARD_IMAGE))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(CARD_IMAGE_RADIUS))
            .bg(theme::popup())
            .child(icon(IconName::Hash, 32., theme::text_soft()));
        card("join-with-code".into(), image, tr("join_team.with_code"))
            .child(
                div()
                    .w_full()
                    .px(px(8.))
                    .rounded(px(6.))
                    .bg(theme::popup())
                    .child(Input::new(&self.code).appearance(false).bordered(false)),
            )
            .children(
                (step == Some(JoinStep::Failed)).then(|| warning(tr("join_team.code_failed"))),
            )
            .child(div().flex_1())
            .child(
                Button::new("join-team-code")
                    .small()
                    .label(join_label(step))
                    .disabled(empty || step == Some(JoinStep::Joining))
                    .on_click(cx.listener(|this, _, _, cx| this.join_by_code(cx))),
            )
    }

    fn team_card(
        &self,
        team: &JoinableTeam,
        step: Option<JoinStep>,
        window: &Window,
    ) -> Stateful<Div> {
        let (app, group_id) = (self.app.clone(), team.group_id.clone());
        let group = SharedString::from(format!("join-team-{}", team.group_id));
        let image = team_avatar(
            None,
            &team.name,
            &team.group_id,
            CARD_IMAGE,
            CARD_IMAGE_RADIUS,
        );
        let failed = step == Some(JoinStep::Failed);
        let text = if failed {
            warning(tr("join_team.failed"))
        } else {
            read_text("join-team-description", team.description.clone())
                .w_full()
                .text_center()
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .line_clamp(DESCRIPTION_LINES)
        };
        let button = Button::new(SharedString::from(format!("{group}-button")))
            .small()
            .label(join_label(step))
            .accessibility_label(counted(&join_label(step), &team.name))
            .disabled(matches!(step, Some(JoinStep::Joining | JoinStep::Joined)))
            .on_click(move |_, _, cx| {
                app.update(cx, |state, cx| state.join_public_team(&group_id, cx))
            });
        // The button shows on hover, as in Teams, and stays once the user pressed it. A screen
        // reader has no pointer to hover with.
        let on_hover = step.is_none() && !window.is_a11y_active();
        let button = div()
            .when(on_hover, |button| {
                button
                    .invisible()
                    .group_hover(group.clone(), |button| button.visible())
            })
            .child(button);
        card(group.clone(), image, team.name.clone())
            .group(group)
            .child(
                read_text("join-team-public", tr("join_team.public"))
                    .text_size(theme::text_small())
                    .text_color(theme::text_soft()),
            )
            .child(text)
            .child(div().flex_1())
            .child(button)
    }
}

pub(super) fn join_label(step: Option<JoinStep>) -> String {
    tr(match step {
        Some(JoinStep::Joining) => "join_team.joining",
        Some(JoinStep::Joined) => "join_team.joined",
        Some(JoinStep::Failed) | None => "join_team.join",
    })
}

fn warning(text: String) -> Stateful<Div> {
    read_text("join-team-problem", text)
        .w_full()
        .text_center()
        .text_size(theme::text_small())
        .text_color(theme::red())
}

fn card(id: SharedString, image: impl IntoElement, title: String) -> Stateful<Div> {
    v_flex()
        .id(id)
        .w(px(CARD_WIDTH))
        .h(px(CARD_HEIGHT))
        .flex_none()
        .p(px(16.))
        .gap(px(8.))
        .items_center()
        .rounded(px(10.))
        .bg(theme::surface_raised())
        .child(image)
        .child(
            read_heading("join-team-name", title)
                .w_full()
                .text_center()
                .truncate()
                .text_size(theme::text_body())
                .font_weight(FontWeight::BOLD)
                .text_color(theme::text()),
        )
}

fn notice(text: String) -> Stateful<Div> {
    read_news("join-team-notice", text)
        .w_full()
        .py(px(32.))
        .text_center()
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
}

/// How many teams the list shows now.
fn list_news(suggested: bool, teams: &TeamsLoad) -> Option<AnyElement> {
    let TeamsLoad::Loaded(teams) = teams else {
        return None;
    };
    let list = tr(match suggested {
        true => "join_team.teams_for_you",
        false => "join_team.search_results",
    });
    (!teams.is_empty())
        .then(|| announcement("join-team-count", counted(&list, teams.len())).into_any_element())
}

impl Render for JoinTeamPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(open) = self.app.read(cx).join_teams.clone() else {
            return div().into_any_element();
        };
        let suggested = open.query.is_empty();
        let mut cards: Vec<AnyElement> = Vec::new();
        if suggested {
            cards.push(self.code_card(open.code, cx).into_any_element());
        }
        let mut text = None;
        match &open.teams {
            TeamsLoad::Loading => text = Some(tr("join_team.loading")),
            TeamsLoad::Failed => text = Some(tr("join_team.load_failed")),
            TeamsLoad::Loaded(teams) if teams.is_empty() => {
                text = Some(tr(if suggested {
                    "join_team.none_suggested"
                } else {
                    "join_team.no_match"
                }));
            }
            TeamsLoad::Loaded(teams) => cards.extend(teams.iter().map(|team| {
                let step = open.steps.get(&team.group_id).copied();
                self.team_card(team, step, window).into_any_element()
            })),
        }
        v_flex()
            .debug_selector(|| JOIN_TEAM_TAG.into())
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .rounded(px(10.))
            .bg(theme::surface())
            .overflow_hidden()
            .child(
                v_flex()
                    .id("join-team-cards")
                    .flex_1()
                    .min_h_0()
                    .p(px(PAGE_PADDING))
                    .overflow_y_scrollbar()
                    .track_scroll(&self.scroll)
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .items_start()
                            .gap(px(CARD_GAP))
                            .children(cards),
                    )
                    .children(text.map(notice))
                    .children(list_news(suggested, &open.teams))
                    .children(page_news(self.app.read(cx))),
            )
            .into_any_element()
    }
}
