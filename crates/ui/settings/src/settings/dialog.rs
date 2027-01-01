use app_ui_kit::settings_controls::PAGE_PADDING;
use app_ui_kit::settings_search;
use app_ui_kit::spoken::{SpokenControl as _, announcement, read_heading};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::caldav_form::{CalDavForm, IcsForm};
use super::devices::DevicesView;
use super::google_client_form::GoogleClientForm;
use super::help::HelpView;
use super::mcp::McpView;
use super::nav::{NavLayout, NavSearch, first_match, label, matches, render_nav};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::sign_in_browser_form::SignInBrowserForm;
use super::{about, accounts, appearance, calendar, calls, chats, files, general, notifications};
use crate::active_locale::localized_input;
use crate::agents::AgentsSettings;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::notify::NotificationCenter;
use crate::settings_section::SettingsSection;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::scroll_edge::with_top_edge;
use crate::views::settings_rows::ROW_INSET;
use crate::views::widgets::icon;
use crate::window_corners::WindowCorners as _;
use app_calendar_state::CalendarState;

use super::people_list::{PeopleKind, PeopleList};
use super::privacy::PrivacyView;

pub const BODY_SCROLL_DIVIDER: &str = "settings/main/body/divider-scroll";
const BACKDROP_OPACITY: f32 = 0.55;
pub(super) const PANEL_RADIUS: f32 = 10.;
const CONTENT_MAX_WIDTH: f32 = 744.;
const CLOSE_SIZE: f32 = 32.;
const COMPACT_BELOW_WIDTH: f32 = 1100.;
const COMPACT_BELOW_HEIGHT: f32 = 720.;
const NAV_WIDTH: f32 = 280.;
const PADDING: f32 = 24.;
const MAX_WIDTH: f32 = NAV_WIDTH + CONTENT_MAX_WIDTH + 2. * PADDING;
const SEARCH_HEIGHT: f32 = 32.;

pub enum SettingsDialogEvent {
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DialogMetrics {
    pub inset: f32,
    pub width: f32,
    pub nav_width: f32,
    pub padding: f32,
}

pub fn metrics(window_width: f32, window_height: f32) -> DialogMetrics {
    let compact = window_width < COMPACT_BELOW_WIDTH || window_height < COMPACT_BELOW_HEIGHT;
    let inset = if compact { 24. } else { 48. };
    DialogMetrics {
        inset,
        width: (window_width - 2. * inset).min(MAX_WIDTH),
        nav_width: NAV_WIDTH,
        padding: PADDING,
    }
}

pub fn available(section: SettingsSection, agents_available: bool) -> SettingsSection {
    if section == SettingsSection::Agents && !agents_available {
        SettingsSection::General
    } else {
        section
    }
}

/// Room above the first hit of the search.
const HIT_MARGIN: f32 = 48.;

pub struct SettingsDialog {
    app: Entity<AppState>,
    calendar: Entity<CalendarState>,
    center: Entity<NotificationCenter>,
    section: SettingsSection,
    devices: Option<Entity<DevicesView>>,
    help: Option<Entity<HelpView>>,
    privacy: Option<Entity<PrivacyView>>,
    interpreters: Option<Entity<PeopleList>>,
    mcp: Option<Entity<McpView>>,
    agents: Option<Entity<AgentsSettings>>,
    google_client: Option<Entity<GoogleClientForm>>,
    caldav: Option<Entity<CalDavForm>>,
    ics: Option<Entity<IcsForm>>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    sign_in_browser: Option<Entity<SignInBrowserForm>>,
    body_scroll: ScrollHandle,
    focus_handle: FocusHandle,
    search: Entity<InputState>,
    _subscriptions: [Subscription; 4],
}

impl EventEmitter<SettingsDialogEvent> for SettingsDialog {}

impl SettingsDialog {
    pub fn new(
        app: Entity<AppState>,
        center: Entity<NotificationCenter>,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = localized_input(|| tr("settings.search_placeholder"), window, cx);
        let calendar = app_calendar_state::calendar(&app, cx);
        let subscriptions = [
            cx.observe(&calendar, |_, _, cx| cx.notify()),
            cx.observe(&center, |_, _, cx| cx.notify()),
            cx.observe(&app, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &search,
                window,
                |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.follow_search(window, cx);
                    }
                },
            ),
        ];
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let mut dialog = SettingsDialog {
            app,
            calendar,
            center,
            section,
            devices: None,
            help: None,
            privacy: None,
            interpreters: None,
            mcp: None,
            agents: None,
            google_client: None,
            caldav: None,
            ics: None,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            sign_in_browser: None,
            body_scroll: ScrollHandle::new(),
            focus_handle,
            search,
            _subscriptions: subscriptions,
        };
        dialog.show(section, window, cx);
        dialog
    }

    pub fn show(&mut self, section: SettingsSection, window: &mut Window, cx: &mut Context<Self>) {
        let section = available(section, crate::agents::runs_handle(cx).is_some());
        if section != self.section {
            self.body_scroll = ScrollHandle::new();
        }
        self.section = section;
        if section == SettingsSection::Devices {
            if self.devices.is_none() {
                let app = self.app.clone();
                self.devices = Some(cx.new(|cx| DevicesView::new(app, cx)));
            }
        } else {
            self.devices = None;
        }
        if section == SettingsSection::Help {
            if self.help.is_none() {
                let app = self.app.clone();
                self.help = Some(cx.new(|cx| HelpView::new(app, cx)));
            } else if let Some(help) = self.help.as_ref() {
                help.update(cx, |view, cx| {
                    view.reload_bundles(cx);
                    cx.notify();
                });
            }
        } else {
            self.help = None;
        }
        if section == SettingsSection::Appearance {
            if self.interpreters.is_none() {
                let (app, kind) = (self.app.clone(), PeopleKind::SignInterpreters);
                self.interpreters = Some(cx.new(|cx| PeopleList::new(app, kind, window, cx)));
            }
        } else {
            self.interpreters = None;
        }
        if section == SettingsSection::Privacy {
            if self.privacy.is_none() {
                let app = self.app.clone();
                self.privacy = Some(cx.new(|cx| PrivacyView::new(app, window, cx)));
            }
        } else {
            self.privacy = None;
        }
        if section == SettingsSection::Calls {
            self.app.update(cx, |state, cx| {
                state.refresh_caption_attribution(cx);
                state.refresh_second_call(cx);
            });
        }
        if section == SettingsSection::Mcp && self.mcp.is_none() {
            let app = self.app.clone();
            let mcp = cx.new(|cx| McpView::new(app, window, cx));
            cx.observe(&mcp, |dialog, _, cx| {
                if dialog.section == SettingsSection::Mcp {
                    cx.notify();
                }
            })
            .detach();
            self.mcp = Some(mcp);
        }
        if section == SettingsSection::Agents {
            match &self.agents {
                Some(agents) => agents.update(cx, |agents, _| agents.forget_results()),
                None => {
                    self.agents = crate::agents::runs_handle(cx)
                        .map(|runs| cx.new(|cx| AgentsSettings::new(runs, cx)));
                }
            }
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if section == SettingsSection::General {
            match &self.sign_in_browser {
                // A drive can come back or go away while Settings is open.
                Some(form) => form.update(cx, |form, cx| form.refresh_availability(window, cx)),
                None => {
                    let state = self.app.read(cx);
                    let profile = state.mode.context.chrome_profile_name();
                    let profile = state.account.scoped(profile).into_owned();
                    self.sign_in_browser =
                        Some(cx.new(|cx| SignInBrowserForm::new(profile, window, cx)));
                }
            }
        }
        if section == SettingsSection::CalendarAccounts {
            if self.google_client.is_none() {
                let app = self.app.clone();
                self.google_client = Some(cx.new(|cx| GoogleClientForm::new(app, window, cx)));
            }
            if self.caldav.is_none() {
                let calendar = self.calendar.clone();
                self.caldav = Some(cx.new(|cx| CalDavForm::new(calendar, window, cx)));
            }
            if self.ics.is_none() {
                let calendar = self.calendar.clone();
                self.ics = Some(cx.new(|cx| IcsForm::new(calendar, window, cx)));
            }
        }
        cx.notify();
    }

    /// Brings the first setting that matches the search into view, once the page is drawn.
    fn scroll_to_first_hit(&self, window: &mut Window, cx: &mut Context<Self>) {
        settings_search::forget_first_hit();
        cx.on_next_frame(window, |_, window, cx| {
            cx.on_next_frame(window, |dialog, _, cx| {
                let Some(top) = settings_search::first_hit() else {
                    return;
                };
                let page = dialog.body_scroll.bounds();
                let mut offset = dialog.body_scroll.offset();
                let below = top - page.top() - px(HIT_MARGIN);
                offset.y = (offset.y - below)
                    .max(-dialog.body_scroll.max_offset().y)
                    .min(px(0.));
                dialog.body_scroll.set_offset(offset);
                cx.notify();
            });
        });
    }

    fn follow_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_string();
        if !query.trim().is_empty() {
            self.scroll_to_first_hit(window, cx);
        }
        if !matches(self.section, &query) {
            let agents_available = crate::agents::runs_handle(cx).is_some();
            if let Some(section) = first_match(&query, agents_available) {
                self.show(section, window, cx);
            }
        }
        cx.notify();
    }

    fn search_input(&self) -> AnyElement {
        h_flex()
            .h(px(SEARCH_HEIGHT))
            .w_full()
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
            )
            .into_any_element()
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.emit(SettingsDialogEvent::Close);
            cx.stop_propagation();
        }
    }

    fn content(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.section {
            SettingsSection::General => {
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                let sign_in_browser = self
                    .sign_in_browser
                    .as_ref()
                    .map(|form| form.clone().into_any_element());
                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                let sign_in_browser = None;
                general::render(&self.center, &self.app, sign_in_browser, cx).into_any_element()
            }
            SettingsSection::Notifications => {
                notifications::render(&self.center, &self.app, &self.calendar, cx)
                    .into_any_element()
            }
            SettingsSection::Appearance => {
                let sign_language = self.app.read(cx).sign_language().enabled;
                let interpreters = self.interpreters.clone().filter(|_| sign_language);
                appearance::render(&self.app, cx)
                    .children(interpreters)
                    .into_any_element()
            }
            SettingsSection::Chats => chats::render(&self.app, cx).into_any_element(),
            SettingsSection::Privacy => self
                .privacy
                .clone()
                .map_or_else(|| div().into_any_element(), |view| view.into_any_element()),
            SettingsSection::Accounts => accounts::render(&self.app, cx).into_any_element(),
            SettingsSection::Files => files::render(&self.app, cx).into_any_element(),
            SettingsSection::Calls => calls::render(&self.center, &self.app, cx).into_any_element(),
            SettingsSection::Calendar => {
                calendar::render_view(&self.calendar, cx).into_any_element()
            }
            SettingsSection::CalendarAccounts => calendar::render_accounts(
                &self.calendar,
                self.google_client.as_ref(),
                self.caldav.as_ref(),
                self.ics.as_ref(),
                cx,
            )
            .into_any_element(),
            SettingsSection::Devices => self
                .devices
                .clone()
                .map_or_else(|| div().into_any_element(), |view| view.into_any_element()),
            SettingsSection::Agents => self
                .agents
                .clone()
                .map_or_else(|| div().into_any_element(), |view| view.into_any_element()),
            SettingsSection::Mcp => self
                .mcp
                .clone()
                .map_or_else(|| div().into_any_element(), |view| view.into_any_element()),
            SettingsSection::Help => self
                .help
                .clone()
                .map_or_else(|| div().into_any_element(), |view| view.into_any_element()),
            SettingsSection::About => about::render().into_any_element(),
        }
    }

    fn header(&self, metrics: DialogMetrics, cx: &mut Context<Self>) -> Div {
        h_flex()
            .debug_selector(|| "settings/main/header".into())
            .w_full()
            .flex_none()
            .items_center()
            .pt(px(metrics.padding))
            .pr(px(metrics.padding))
            .pb(px(metrics.padding / 2.))
            .pl(px(metrics.padding + ROW_INSET))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_title())
                    .line_height(px(28.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(read_heading("settings-page-title", label(self.section))),
            )
            .child(
                div()
                    .id("settings-close")
                    .button_named(tr("common.close"))
                    .debug_selector(|| "settings/main/header/close".into())
                    .size(px(CLOSE_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .on_press(cx.listener(|_, _, _, cx| cx.emit(SettingsDialogEvent::Close)))
                    .child(icon(IconName::X, 16., theme::text_muted())),
            )
    }
}

impl Drop for SettingsDialog {
    fn drop(&mut self) {
        settings_search::set_query("");
    }
}

impl Render for SettingsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let metrics = metrics(f32::from(viewport.width), f32::from(viewport.height));
        let dialog = cx.entity();
        let query = self.search.read(cx).value().to_string();
        settings_search::set_query(&query);
        let nav = render_nav(
            self.section,
            crate::agents::runs_handle(cx).is_some(),
            NavLayout {
                width: metrics.nav_width,
                padding_y: metrics.padding,
            },
            NavSearch {
                input: self.search_input(),
                query: &query,
            },
            move |section, window, cx| {
                dialog.update(cx, |dialog, cx| dialog.show(section, window, cx))
            },
        );
        let body_inset = if self.section == SettingsSection::Agents {
            metrics.padding + ROW_INSET - PAGE_PADDING
        } else {
            metrics.padding
        };
        let help_preview = self
            .help
            .as_ref()
            .is_some_and(|help| help.read(cx).is_previewing());
        let content = div()
            .debug_selector(|| "settings/main/body/content".into())
            .w_full()
            .max_w(px(CONTENT_MAX_WIDTH))
            .when(help_preview, |content| content.h_full().min_h_0())
            .child(self.content(cx));
        let scroll_area = if help_preview {
            div()
                .id(SharedString::from(format!(
                    "settings-body-{}",
                    label(self.section)
                )))
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .px(px(body_inset.max(0.)))
                .pb(px(metrics.padding))
                .child(content)
                .into_any_element()
        } else {
            div()
                .id(SharedString::from(format!(
                    "settings-body-{}",
                    label(self.section)
                )))
                .w_full()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .track_scroll(&self.body_scroll)
                .px(px(body_inset.max(0.)))
                .pb(px(metrics.padding))
                .child(content)
                .into_any_element()
        };
        let body = div()
            .debug_selector(|| "settings/main/body".into())
            .w_full()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(scroll_area);
        div()
            .id("settings-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(
                div()
                    .id("settings-backdrop")
                    .window_corners(window, cx)
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .bg(black().opacity(BACKDROP_OPACITY))
                    .occlude()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsDialogEvent::Close))),
            )
            .child(
                h_flex()
                    .id("settings-dialog")
                    .role(Role::Dialog)
                    .aria_label(tr("common.settings"))
                    .debug_selector(|| "settings".into())
                    .track_focus(&self.focus_handle)
                    .on_key_down(cx.listener(Self::on_key_down))
                    .absolute()
                    .top(px(metrics.inset))
                    .left((viewport.width - px(metrics.width)) / 2.)
                    .w(px(metrics.width))
                    .bottom(px(metrics.inset))
                    .overflow_hidden()
                    .rounded(px(PANEL_RADIUS))
                    .dialog_surface()
                    .text_color(theme::text())
                    .occlude()
                    .child(nav)
                    .when(
                        !query.trim().is_empty() && matches(self.section, &query),
                        |dialog| {
                            // Typing can show another page.
                            dialog.child(announcement("settings-found-page", label(self.section)))
                        },
                    )
                    .child(
                        v_flex()
                            .debug_selector(|| "settings/main".into())
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(self.header(metrics, cx))
                            .when(self.section == SettingsSection::Mcp, |panel| {
                                panel.children(super::mcp::save_warning(&self.app, cx))
                            })
                            .child(with_top_edge(body, &self.body_scroll, BODY_SCROLL_DIVIDER)),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{available, metrics};
    use crate::settings_section::SettingsSection;

    #[test]
    fn small_windows_get_the_compact_inset() {
        assert_eq!(metrics(1280., 800.).inset, 48.);
        assert_eq!(metrics(960., 640.).inset, 24.);
        assert_eq!(metrics(960., 640.).width, 912.);
        assert_eq!(metrics(2560., 1440.).width, 1072.);
        assert_eq!(metrics(1280., 640.).inset, 24.);
    }

    #[test]
    fn nav_keeps_the_teams_list_pane_minimum_width() {
        for (width, height) in [(640., 480.), (960., 640.), (1280., 800.), (1920., 1080.)] {
            let metrics = metrics(width, height);
            assert_eq!(metrics.nav_width, 280.);
            assert_eq!(metrics.padding, 24.);
        }
    }

    #[test]
    fn agents_falls_back_to_general_without_agent_runs() {
        assert_eq!(
            available(SettingsSection::Agents, false),
            SettingsSection::General
        );
        assert_eq!(
            available(SettingsSection::Agents, true),
            SettingsSection::Agents
        );
        assert_eq!(available(SettingsSection::Mcp, false), SettingsSection::Mcp);
    }
}
