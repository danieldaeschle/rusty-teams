//! The Organization view: a person in the reporting hierarchy of the org, laid out like the
//! Organization tab of the Teams profile card. Managers sit above the person in focus, direct
//! reports below in a two-column card grid.

use std::collections::HashSet;
use std::time::Duration;

use app_ui_kit::spoken::{SpokenControl as _, read_heading, read_news};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::{person_avatar, with_presence};
use super::new_chat::{Pick, find_people, search_failed_note};
use super::widgets::icon;
use crate::active_locale::ActiveLocale;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::organization::{FocusState, OrgCard, OrgChart, org_chart};
use crate::theme;

pub const ORGANIZATION_VIEW_TAG: &str = "shell/islands/main/organization-view";
pub const ORGANIZATION_TREE_TAG: &str = "organization-tree";
const HEADER_HEIGHT: f32 = 48.;
const PAGE_PADDING: f32 = 24.;
const CONTENT_MAX_WIDTH: f32 = 980.;
const STACK_CARD_WIDTH: f32 = 560.;
const CARD_RADIUS: f32 = 12.;
const MANAGER_AVATAR: f32 = 48.;
const FOCUS_AVATAR: f32 = 56.;
const REPORT_AVATAR: f32 = 40.;
const SMALL_AVATAR: f32 = 22.;
const REPORTS_PER_PAGE: usize = 10;
const SEARCH_WIDTH: f32 = 260.;
const SEARCH_AVATAR_SIZE: f32 = 28.;
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(200);
const SEARCH_RESULTS_MAX: usize = 8;
const CONNECTOR_HEIGHT: f32 = 18.;

fn direct_reports_label(count: usize) -> String {
    match count {
        1 => tr("profile_card.one_direct_report"),
        count => tr_with(
            "profile_card.direct_reports",
            &[("count", &count.to_string())],
        ),
    }
}

pub struct OrganizationView {
    app: Entity<AppState>,
    search: Entity<InputState>,
    results: Vec<Pick>,
    searching: bool,
    search_failed: bool,
    query_generation: u64,
    search_task: Option<Task<()>>,
    focus_user_id: Option<String>,
    /// Previously viewed people, newest at the end, and the people behind the current one.
    history: Vec<String>,
    forward: Vec<String>,
    /// The person the profile card opened on; the Home button returns there.
    home_user_id: Option<String>,
    /// A card click or history step is changing the focus, so the history stays as it is.
    navigating: bool,
    /// The next draw clears the search box after the focus changed or the view closed.
    pending_clear: bool,
    managers_expanded: bool,
    reports_shown: usize,
    auto_ancestors: bool,
    scroll: ScrollHandle,
    focus_handle: FocusHandle,
    _app_subscription: Subscription,
    _search_subscription: Subscription,
    _locale_subscription: Subscription,
}

impl OrganizationView {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search =
            crate::active_locale::localized_input(|| tr("org_view.search_placeholder"), window, cx);
        let search_subscription = cx.subscribe_in(&search, window, Self::on_input_event);
        let app_subscription = cx.observe(&app, |this, _, cx| this.follow_app(cx));
        let locale_subscription = cx.observe_global::<ActiveLocale>(|_, cx| cx.notify());
        let mut view = OrganizationView {
            app,
            search,
            results: Vec::new(),
            searching: false,
            search_failed: false,
            query_generation: 0,
            search_task: None,
            focus_user_id: None,
            history: Vec::new(),
            forward: Vec::new(),
            home_user_id: None,
            navigating: false,
            pending_clear: false,
            managers_expanded: false,
            reports_shown: REPORTS_PER_PAGE,
            auto_ancestors: false,
            scroll: ScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _app_subscription: app_subscription,
            _search_subscription: search_subscription,
            _locale_subscription: locale_subscription,
        };
        view.follow_app(cx);
        view
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
            || self
                .search
                .read(cx)
                .focus_handle(cx)
                .contains_focused(window, cx)
    }

    fn follow_app(&mut self, cx: &mut Context<Self>) {
        let focus = self
            .app
            .read(cx)
            .organization
            .as_ref()
            .map(|view| view.focus_user_id.clone());
        if self.focus_user_id != focus {
            let internal = std::mem::take(&mut self.navigating);
            let was_open = self.focus_user_id.is_some();
            self.focus_user_id = focus.clone();
            self.managers_expanded = false;
            self.reports_shown = REPORTS_PER_PAGE;
            self.results.clear();
            self.searching = false;
            self.query_generation += 1;
            self.search_task = None;
            self.auto_ancestors = false;
            self.scroll = ScrollHandle::new();
            self.pending_clear = true;
            if !internal || !was_open {
                self.history.clear();
                self.forward.clear();
                self.home_user_id = focus.clone();
            }
            if self.focus_user_id.is_some() {
                self.auto_ancestors = true;
            }
        }
        if self.focus_user_id.is_some() {
            self.sync_requests(cx);
        }
        cx.notify();
    }

    /// Asks for the focus profile and the manager chain above it until its top. A failed load is
    /// not retried on its own.
    fn sync_requests(&mut self, cx: &mut Context<Self>) {
        let Some(focus) = self.focus_user_id.clone() else {
            return;
        };
        let mut ask = Vec::new();
        let mut stop_auto = false;
        let mut presence_ids = Vec::new();
        {
            let state = self.app.read(cx);
            let profiles = &state.profiles;
            let entry = profiles.get(&focus);
            if entry.is_none_or(|entry| entry.profile.is_none())
                && !entry.is_some_and(|entry| entry.fetching || entry.failed)
            {
                ask.push(focus.clone());
            }
            if let Some(profile) = entry.and_then(|entry| entry.profile.as_deref()) {
                presence_ids.extend(
                    profile
                        .direct_reports
                        .iter()
                        .map(|person| person.id.clone()),
                );
            }
            if self.auto_ancestors {
                let mut current = focus.clone();
                let mut seen = HashSet::new();
                loop {
                    if !seen.insert(current.clone()) {
                        stop_auto = true;
                        break;
                    }
                    let Some(profile) = profiles
                        .get(&current)
                        .and_then(|entry| entry.profile.as_deref())
                    else {
                        break;
                    };
                    let Some(manager) = profile.manager.as_ref() else {
                        stop_auto = true;
                        break;
                    };
                    let manager_id = manager.id.clone();
                    if manager_id == current {
                        stop_auto = true;
                        break;
                    }
                    let entry = profiles.get(&manager_id);
                    let loaded = entry.and_then(|entry| entry.profile.as_ref()).is_some();
                    if loaded {
                        current = manager_id;
                        continue;
                    }
                    if !entry.is_some_and(|entry| entry.fetching || entry.failed) {
                        ask.push(manager_id);
                    }
                    break;
                }
            }
        }
        if stop_auto {
            self.auto_ancestors = false;
        }
        ask.sort();
        ask.dedup();
        if presence_ids.is_empty() && ask.is_empty() {
            return;
        }
        self.app.update(cx, |state, cx| {
            if !presence_ids.is_empty() {
                state.request_presence(presence_ids.clone(), cx);
                state.request_avatars(presence_ids, cx);
            }
            for id in ask {
                state.request_profile(&id, false, cx);
                state.request_avatars(vec![id.clone()], cx);
            }
        });
    }

    fn focus_person(&mut self, user_id: String, cx: &mut Context<Self>) {
        if self.focus_user_id.as_deref() == Some(user_id.as_str()) {
            return;
        }
        if let Some(current) = self.focus_user_id.clone() {
            self.history.push(current);
            self.forward.clear();
        }
        self.show_focus(user_id, cx);
    }

    fn show_focus(&mut self, user_id: String, cx: &mut Context<Self>) {
        self.navigating = true;
        self.app
            .update(cx, |state, cx| state.open_organization(&user_id, cx));
    }

    fn history_back(&mut self, cx: &mut Context<Self>) {
        let Some(previous) = self.history.pop() else {
            return;
        };
        if let Some(current) = self.focus_user_id.clone() {
            self.forward.push(current);
        }
        self.show_focus(previous, cx);
    }

    fn history_forward(&mut self, cx: &mut Context<Self>) {
        let Some(next) = self.forward.pop() else {
            return;
        };
        if let Some(current) = self.focus_user_id.clone() {
            self.history.push(current);
        }
        self.show_focus(next, cx);
    }

    fn go_home(&mut self, cx: &mut Context<Self>) {
        let Some(home) = self.home_user_id.clone() else {
            return;
        };
        if self.focus_user_id.as_deref() == Some(home.as_str()) {
            return;
        }
        if let Some(current) = self.focus_user_id.clone() {
            self.history.push(current);
            self.forward.clear();
        }
        self.show_focus(home, cx);
    }

    fn retry_profile(&mut self, user_id: String, cx: &mut Context<Self>) {
        self.app.update(cx, |state, cx| {
            state.request_profile(&user_id, true, cx);
            state.request_avatars(vec![user_id.clone()], cx);
        });
        self.sync_requests(cx);
        cx.notify();
    }

    fn on_input_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => self.on_query_changed(cx),
            InputEvent::PressEnter { .. } => {
                let query = self.search.read(cx).value().trim().to_owned();
                if !query.is_empty()
                    && !self.searching
                    && let Some(pick) = self.results.first().cloned()
                {
                    self.pick_result(pick.user_id, window, cx);
                }
            }
            _ => {}
        }
    }

    fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_owned();
        self.query_generation += 1;
        let generation = self.query_generation;
        self.results.clear();
        self.search_failed = false;
        if query.is_empty() {
            self.searching = false;
            self.search_task = None;
            cx.notify();
            return;
        }
        self.searching = true;
        let app = self.app.clone();
        self.search_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            let Ok(task) = this.update(cx, |_, cx| find_people(&app, &query, cx)) else {
                return;
            };
            let found = task.await;
            this.update(cx, |this, cx| {
                if this.query_generation != generation {
                    return;
                }
                this.searching = false;
                this.search_failed = found.is_err();
                let found = found.unwrap_or_default();
                let ids: Vec<String> = found.iter().map(|pick| pick.user_id.clone()).collect();
                this.results = found;
                this.results.truncate(SEARCH_RESULTS_MAX);
                let app = this.app.clone();
                app.update(cx, |state, cx| {
                    state.request_avatars(ids.clone(), cx);
                    state.request_presence(ids, cx);
                });
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn pick_result(&mut self, user_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.query_generation += 1;
        self.results.clear();
        self.searching = false;
        self.search_task = None;
        self.focus_person(user_id, cx);
        cx.notify();
    }

    fn nav_button(
        &self,
        id: &'static str,
        glyph: IconName,
        enabled: bool,
        label: String,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let color = if enabled {
            theme::text_soft()
        } else {
            theme::text_muted().opacity(0.4)
        };
        let button = div()
            .id(id)
            .debug_selector(move || id.into())
            .size(px(28.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .child(icon(glyph, 16., color))
            .icon_button_named(label);
        if enabled {
            button
                .cursor_pointer()
                .hover(|button| button.bg(theme::row_hover()))
                .on_press(cx.listener(move |this, _, _, cx| action(this, cx)))
        } else {
            button.aria_disabled(true)
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let back_enabled = !self.history.is_empty();
        let forward_enabled = !self.forward.is_empty();
        let home_enabled = self
            .home_user_id
            .as_deref()
            .is_some_and(|home| self.focus_user_id.as_deref() != Some(home));
        let title = tr("profile_card.organization");
        h_flex()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px(px(PAGE_PADDING))
            .gap(px(6.))
            .items_center()
            .child(
                read_heading("organization-title", title)
                    .text_size(px(16.))
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(div().w(px(4.)))
            .child(self.nav_button(
                "organization-history-back",
                IconName::ChevronLeft,
                back_enabled,
                tr("title_bar.back"),
                Self::history_back,
                cx,
            ))
            .child(self.nav_button(
                "organization-history-forward",
                IconName::ChevronRight,
                forward_enabled,
                tr("title_bar.forward"),
                Self::history_forward,
                cx,
            ))
            .child(self.nav_button(
                "organization-home",
                IconName::House,
                home_enabled,
                tr("org_view.home"),
                Self::go_home,
                cx,
            ))
            .child(div().flex_1())
            .child(
                h_flex()
                    .w(px(SEARCH_WIDTH))
                    .h(px(32.))
                    .px(px(8.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(8.))
                    .bg(theme::surface_raised())
                    .child(icon(IconName::Search, 14., theme::text_muted()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.search).appearance(false).bordered(false)),
                    ),
            )
            .child(
                div()
                    .id("organization-close")
                    .debug_selector(|| "organization-close".into())
                    .size(px(28.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::row_hover()))
                    .child(icon(IconName::Close, 16., theme::text_soft()))
                    .icon_button_named(tr("common.close"))
                    .on_press(cx.listener(|this, _, _, cx| {
                        this.app
                            .update(cx, |state, cx| state.close_organization(cx));
                    })),
            )
    }

    fn results_panel(&self, query: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        if query.is_empty() {
            return None;
        }
        let mut panel = v_flex()
            .id("organization-search-results")
            .w_full()
            .max_w(px(CONTENT_MAX_WIDTH))
            .mx_auto()
            .px(px(PAGE_PADDING))
            .py(px(8.))
            .gap(px(2.));
        if self.results.is_empty() {
            if self.searching {
                panel = panel.child(self.loading_report_card());
            } else if self.search_failed {
                panel = panel.child(search_failed_note());
            } else {
                panel = panel.child(
                    div()
                        .px(px(8.))
                        .py(px(8.))
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(tr_with("search_page.no_results", &[("term", query)])),
                );
            }
            return Some(panel.into_any_element());
        }
        for (index, pick) in self.results.iter().enumerate() {
            panel = panel.child(self.result_row(index, pick, cx));
        }
        Some(panel.into_any_element())
    }

    fn result_row(&self, index: usize, pick: &Pick, cx: &mut Context<Self>) -> Stateful<Div> {
        let directory = &self.app.read(cx).directory;
        let subtitle = match (&pick.mail, pick.organization.as_deref()) {
            (Some(mail), Some(organization)) if !organization.is_empty() => {
                format!("{mail} · {organization}")
            }
            (Some(mail), _) => mail.clone(),
            (None, Some(organization)) if !organization.is_empty() => organization.to_owned(),
            _ => String::new(),
        };
        let avatar = person_avatar(
            directory,
            Some(&pick.user_id),
            &pick.name,
            SEARCH_AVATAR_SIZE,
        );
        let target = pick.user_id.clone();
        h_flex()
            .id(ElementId::Name(
                format!("organization-result-{index}").into(),
            ))
            .debug_selector(move || format!("organization-result/{index}"))
            .w_full()
            .px(px(8.))
            .py(px(6.))
            .gap(px(10.))
            .items_center()
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|row| row.bg(theme::row_hover()))
            .button_named(format!("{} {}", tr("common.open"), pick.name))
            .child(avatar)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_body())
                            .text_color(theme::text())
                            .child(pick.name.clone()),
                    )
                    .when(!subtitle.is_empty(), |column| {
                        column.child(
                            div()
                                .truncate()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(subtitle),
                        )
                    }),
            )
            .on_press(
                cx.listener(move |this, _, window, cx| {
                    this.pick_result(target.clone(), window, cx)
                }),
            )
    }

    fn avatar(&self, card: &OrgCard, size: f32, cx: &App) -> AnyElement {
        let directory = &self.app.read(cx).directory;
        with_presence(
            person_avatar(directory, Some(&card.user_id), &card.name, size),
            card.presence,
            size,
            theme::surface_raised(),
        )
        .into_any_element()
    }

    fn count_badge(&self, count: usize) -> Div {
        h_flex()
            .flex_none()
            .gap(px(4.))
            .items_center()
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .child(icon(IconName::Users, 14., theme::text_muted()))
            .child(count.to_string())
    }

    fn card_texts(&self, card: &OrgCard, show_office: bool) -> Div {
        let show_office_line = show_office || card.department.is_none();
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(1.))
            .child(
                h_flex()
                    .gap(px(6.))
                    .items_center()
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_body())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(card.name.clone()),
                    )
                    .when(card.is_you, |line| {
                        line.child(
                            div()
                                .flex_none()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(tr("common.you")),
                        )
                    }),
            )
            .children(card.job_title.clone().map(|title| {
                div()
                    .truncate()
                    .text_size(theme::text_small())
                    .text_color(theme::text_soft())
                    .child(title)
            }))
            .children(card.department.clone().map(|department| {
                div()
                    .truncate()
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(department)
            }))
            .when(show_office_line, |texts| {
                texts.children(card.office_location.clone().map(|office| {
                    div()
                        .truncate()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(office)
                }))
            })
    }

    fn manager_card(&self, card: &OrgCard, cx: &mut Context<Self>) -> Stateful<Div> {
        let avatar = self.avatar(card, MANAGER_AVATAR, cx);
        let target = card.user_id.clone();
        let mut row = h_flex()
            .id(ElementId::Name(
                format!("organization-card-{}", card.user_id).into(),
            ))
            .debug_selector({
                let selector = format!("organization-card/{}", card.user_id);
                move || selector.clone()
            })
            .w(px(STACK_CARD_WIDTH))
            .max_w_full()
            .p(px(14.))
            .gap(px(12.))
            .items_center()
            .rounded(px(CARD_RADIUS))
            .bg(theme::surface_raised())
            .cursor_pointer()
            .hover(|row| row.bg(theme::popup_hover()))
            .button_named(if card.failed {
                format!("{}, {}", card.name, tr("profile_card.load_failed"))
            } else {
                card.name.clone()
            })
            .child(avatar)
            .child(self.card_texts(card, false));
        if let Some(count) = card.direct_reports.filter(|count| *count > 0) {
            row = row.child(self.count_badge(count));
        } else if card.failed {
            row = row.child(div().flex_none().child(icon(
                IconName::TriangleAlert,
                16.,
                theme::red_soft(),
            )));
        }
        row.on_press(cx.listener(move |this, _, _, cx| this.focus_person(target.clone(), cx)))
    }

    fn focus_card(&self, card: &OrgCard, cx: &mut Context<Self>) -> Stateful<Div> {
        let avatar = self.avatar(card, FOCUS_AVATAR, cx);
        let profile_id = card.user_id.clone();
        let view_label = tr("org_view.view_profile");
        let view_profile = h_flex()
            .id("organization-view-profile")
            .debug_selector(|| "organization-view-profile".into())
            .gap(px(6.))
            .items_center()
            .px(px(10.))
            .py(px(5.))
            .rounded(px(8.))
            .bg(theme::surface())
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .text_size(theme::text_small())
            .text_color(theme::text())
            .button_named(view_label.clone())
            .child(icon(IconName::SquareUserRound, 14., theme::text_soft()))
            .child(view_label)
            .on_press(cx.listener(move |this, event: &ClickEvent, window, cx| {
                let profile_id = profile_id.clone();
                let position = event.position();
                let anchor = if position.x == px(0.) && position.y == px(0.) {
                    let width = f32::from(window.viewport_size().width);
                    point(px(width * 0.5 - 170.), px(140.))
                } else {
                    position
                };
                this.app.update(cx, |state, cx| {
                    state.open_profile_card(&profile_id, anchor, cx)
                });
            }));
        let reports = card.direct_reports.filter(|count| *count > 0).map(|count| {
            div()
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .child(direct_reports_label(count))
        });
        v_flex()
            .id("organization-focus-card")
            .debug_selector(|| "organization-focus-card".into())
            .w(px(STACK_CARD_WIDTH))
            .max_w_full()
            .p(px(16.))
            .gap(px(12.))
            .rounded(px(CARD_RADIUS))
            .bg(theme::surface_raised())
            .child(
                h_flex()
                    .gap(px(12.))
                    .items_center()
                    .child(avatar)
                    .child(self.card_texts(card, true)),
            )
            .child(div().w_full().h(px(1.)).flex_none().bg(theme::border()))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(view_profile)
                    .children(reports),
            )
    }

    fn report_card(&self, card: &OrgCard, cx: &mut Context<Self>) -> Stateful<Div> {
        let avatar = self.avatar(card, REPORT_AVATAR, cx);
        let target = card.user_id.clone();
        let mut row = h_flex()
            .id(ElementId::Name(
                format!("organization-card-{}", card.user_id).into(),
            ))
            .debug_selector({
                let selector = format!("organization-card/{}", card.user_id);
                move || selector.clone()
            })
            .min_w_0()
            .p(px(12.))
            .gap(px(10.))
            .items_center()
            .rounded(px(CARD_RADIUS))
            .bg(theme::surface_raised())
            .cursor_pointer()
            .hover(|row| row.bg(theme::popup_hover()))
            .button_named(card.name.clone())
            .child(avatar)
            .child(self.card_texts(card, false));
        if let Some(count) = card.direct_reports.filter(|count| *count > 0) {
            row = row.child(self.count_badge(count));
        }
        row.on_press(cx.listener(move |this, _, _, cx| this.focus_person(target.clone(), cx)))
    }

    fn show_more_managers(&self, hidden: &[OrgCard], cx: &mut Context<Self>) -> Stateful<Div> {
        let directory = &self.app.read(cx).directory;
        let mut avatars = h_flex().gap(px(2.)).items_center();
        for person in hidden.iter().take(2) {
            avatars = avatars.child(person_avatar(
                directory,
                Some(&person.user_id),
                &person.name,
                SMALL_AVATAR,
            ));
        }
        let label = tr_with(
            "org_view.show_more_managers",
            &[("count", &hidden.len().to_string())],
        );
        h_flex()
            .id("organization-show-more-managers")
            .debug_selector(|| "organization-show-more-managers".into())
            .gap(px(8.))
            .items_center()
            .px(px(12.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(theme::surface_raised())
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .text_size(theme::text_small())
            .text_color(theme::text_soft())
            .button_named(label.clone())
            .child(avatars)
            .child(label)
            .on_press(cx.listener(|this, _, _, cx| {
                this.managers_expanded = true;
                cx.notify();
            }))
    }

    fn show_less_managers(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = tr("org_view.show_less");
        h_flex()
            .id("organization-show-less-managers")
            .debug_selector(|| "organization-show-less-managers".into())
            .px(px(12.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(theme::surface_raised())
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .text_size(theme::text_small())
            .text_color(theme::text_soft())
            .button_named(label.clone())
            .child(label)
            .on_press(cx.listener(|this, _, _, cx| {
                this.managers_expanded = false;
                cx.notify();
            }))
    }

    fn show_more_reports(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = tr("org_view.show_more_reports");
        h_flex()
            .id("organization-show-more-reports")
            .debug_selector(|| "organization-show-more-reports".into())
            .px(px(14.))
            .py(px(6.))
            .rounded(px(8.))
            .bg(theme::surface_raised())
            .cursor_pointer()
            .hover(|button| button.bg(theme::popup_hover()))
            .text_size(theme::text_small())
            .text_color(theme::text_soft())
            .button_named(label.clone())
            .child(label)
            .on_press(cx.listener(|this, _, _, cx| {
                this.reports_shown += REPORTS_PER_PAGE;
                cx.notify();
            }))
    }

    fn connector(&self) -> Div {
        div()
            .w(px(1.5))
            .h(px(CONNECTOR_HEIGHT))
            .flex_none()
            .bg(theme::border_strong())
    }

    fn divider_label(&self, label: String) -> Div {
        h_flex()
            .w_full()
            .gap(px(12.))
            .items_center()
            .child(div().flex_1().min_w(px(12.)).h(px(1.)).bg(theme::border()))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(label),
            )
            .child(div().flex_1().min_w(px(12.)).h(px(1.)).bg(theme::border()))
    }

    fn skeleton_card(&self, height: f32) -> Div {
        v_flex()
            .w(px(STACK_CARD_WIDTH))
            .max_w_full()
            .p(px(16.))
            .gap(px(10.))
            .rounded(px(CARD_RADIUS))
            .bg(theme::surface_raised())
            .child(
                h_flex()
                    .gap(px(12.))
                    .items_center()
                    .child(
                        div()
                            .size(px(MANAGER_AVATAR))
                            .flex_none()
                            .rounded_full()
                            .bg(theme::popup_hover()),
                    )
                    .child(
                        v_flex()
                            .gap(px(5.))
                            .child(
                                div()
                                    .w(px(180.))
                                    .h(px(12.))
                                    .rounded(px(4.))
                                    .bg(theme::popup_hover()),
                            )
                            .child(
                                div()
                                    .w(px(120.))
                                    .h(px(10.))
                                    .rounded(px(4.))
                                    .bg(theme::popup_hover()),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(height))
                    .rounded(px(4.))
                    .bg(theme::popup_hover()),
            )
    }

    fn loading_report_card(&self) -> Div {
        h_flex()
            .w_full()
            .p(px(12.))
            .gap(px(10.))
            .items_center()
            .rounded(px(CARD_RADIUS))
            .bg(theme::surface_raised())
            .child(
                div()
                    .size(px(REPORT_AVATAR))
                    .flex_none()
                    .rounded_full()
                    .bg(theme::popup_hover()),
            )
            .child(
                v_flex()
                    .gap(px(5.))
                    .child(
                        div()
                            .w(px(160.))
                            .h(px(10.))
                            .rounded(px(4.))
                            .bg(theme::popup_hover()),
                    )
                    .child(
                        div()
                            .w(px(100.))
                            .h(px(8.))
                            .rounded(px(4.))
                            .bg(theme::popup_hover()),
                    ),
            )
    }

    fn focus_failed(&self, user_id: &str, cx: &mut Context<Self>) -> Div {
        let target = user_id.to_owned();
        let label = tr("profile_card.load_failed");
        v_flex()
            .gap(px(6.))
            .p(px(16.))
            .items_center()
            .text_size(theme::text_small())
            .text_color(theme::red_soft())
            .child(read_news("organization-focus-error", label))
            .child(
                div()
                    .id("organization-focus-retry")
                    .debug_selector(|| "organization-focus-retry".into())
                    .cursor_pointer()
                    .underline()
                    .text_color(theme::red_tint())
                    .button_named(tr("common.retry"))
                    .child(tr("common.retry"))
                    .on_press(cx.listener(move |this, _, _, cx| {
                        this.retry_profile(target.clone(), cx);
                    })),
            )
    }

    fn chart_content(&self, chart: &OrgChart, cx: &mut Context<Self>) -> AnyElement {
        let mut column = v_flex()
            .w_full()
            .max_w(px(CONTENT_MAX_WIDTH))
            .mx_auto()
            .px(px(PAGE_PADDING))
            .py(px(20.))
            .items_center();
        match &chart.focus {
            FocusState::Loading => {
                column = column
                    .child(self.skeleton_card(10.))
                    .child(self.connector())
                    .child(self.skeleton_card(10.))
                    .child(self.connector())
                    .child(self.skeleton_card(24.));
            }
            FocusState::Failed { user_id } => {
                column = column.child(self.focus_failed(user_id, cx));
            }
            FocusState::Ready(focus) => {
                let managers = &chart.managers;
                let hidden = if !self.managers_expanded && managers.len() > 2 {
                    managers.len() - 2
                } else {
                    0
                };
                if hidden > 0 {
                    column = column
                        .child(self.show_more_managers(&managers[..hidden], cx))
                        .child(self.connector());
                } else if self.managers_expanded && managers.len() > 2 {
                    column = column
                        .child(self.show_less_managers(cx))
                        .child(self.connector());
                }
                for manager in &managers[hidden..] {
                    column = column
                        .child(self.manager_card(manager, cx))
                        .child(self.connector());
                }
                column = column.child(self.focus_card(focus, cx));
                if !chart.reports.is_empty() {
                    column = column
                        .child(self.connector())
                        .child(self.divider_label(tr_with(
                            "org_view.people_reporting_to",
                            &[("name", &focus.name)],
                        )));
                    let shown = self.reports_shown.min(chart.reports.len());
                    let mut grid = div().grid().grid_cols(2).w_full().gap(px(12.));
                    for report in &chart.reports[..shown] {
                        grid = grid.child(self.report_card(report, cx));
                    }
                    column = column.child(grid.pt(px(12.)).pb(px(4.)));
                    if shown < chart.reports.len() {
                        column = column.child(self.show_more_reports(cx).mt(px(4.)));
                    }
                }
            }
        }
        column.into_any_element()
    }
}

impl Render for OrganizationView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_clear {
            self.pending_clear = false;
            let search = self.search.clone();
            cx.defer_in(window, move |_, window, cx| {
                search.update(cx, |input, cx| input.set_value("", window, cx));
            });
        }
        let chart = {
            let state = self.app.read(cx);
            org_chart(state)
        };
        let Some(chart) = chart else {
            return div().into_any_element();
        };
        let query = self.search.read(cx).value().trim().to_owned();
        let mut page = v_flex()
            .debug_selector(|| ORGANIZATION_VIEW_TAG.into())
            .key_context("OrganizationView")
            .track_focus(&self.focus_handle)
            .flex_1()
            .w_full()
            .min_w_0()
            .h_full()
            .rounded(px(10.))
            .bg(theme::surface())
            .overflow_hidden()
            .child(self.header(cx))
            .child(div().w_full().h(px(1.)).flex_none().bg(theme::border()));
        if let Some(results) = self.results_panel(&query, cx) {
            page = page.child(results);
        }
        page.child(
            v_flex()
                .id(ORGANIZATION_TREE_TAG)
                .debug_selector(|| ORGANIZATION_TREE_TAG.into())
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .track_scroll(&self.scroll)
                .child(self.chart_content(&chart, cx)),
        )
        .into_any_element()
    }
}
