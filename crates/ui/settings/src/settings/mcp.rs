use app_ui_kit::spoken::{
    SpokenControl as _, announcement, joined, open_words, read_news, read_text,
};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{
    ActiveTheme as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use mcp::install::{InstallReport, InstallState, Location, Target};
use mcp::{Access, AgentPolicy};
use state::account_context::TeamsContext;
use store::Store;

use crate::active_locale::localized_input;
use crate::agent_api::{self, ServerStatus};
use crate::app_state::AppState;
use crate::data::is_one_on_one;
use crate::fuzzy;
use crate::i18n::{tr, tr_with};
use crate::theme;
use crate::views::app_hooks;
use crate::views::settings_rows::{ROW_INSET, caption, control_row, locked_toggle_row, toggle_row};
use crate::views::switcher::{Candidate, candidate_avatar, candidates_from};
use crate::views::widgets::icon;

const COPIED_SHOWN: Duration = Duration::from_millis(1500);
const PORT_WIDTH: f32 = 72.;
const FIELD_HEIGHT: f32 = 28.;
const FIELD_LABEL_WIDTH: f32 = 60.;
const SMALL_BUTTON_HEIGHT: f32 = 28.;
const PICKER_ROW_HEIGHT: f32 = 30.;
const PICKER_MAX_ROWS: usize = 6;
const PICKER_RESULTS: usize = 40;
const TOKEN_TAIL: usize = 4;
const CHIP_MAX_WIDTH: f32 = 180.;
const DISABLED_OPACITY: f32 = 0.4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Chats,
    Channels,
}

impl Scope {
    fn access(self, policy: &AgentPolicy) -> &Access {
        match self {
            Scope::Chats => &policy.chats,
            Scope::Channels => &policy.channels,
        }
    }

    fn access_mut(self, policy: &mut AgentPolicy) -> &mut Access {
        match self {
            Scope::Chats => &mut policy.chats,
            Scope::Channels => &mut policy.channels,
        }
    }

    fn title(self) -> String {
        tr(match self {
            Scope::Chats => "settings.mcp.chats",
            Scope::Channels => "settings.mcp.channels",
        })
    }

    fn add_label(self) -> String {
        tr(match self {
            Scope::Chats => "settings.mcp.add_chat",
            Scope::Channels => "settings.mcp.add_channel",
        })
    }

    fn contains(self, candidate: &Candidate) -> bool {
        use crate::app_state::Selection;
        matches!(
            (self, &candidate.selection),
            (Scope::Chats, Selection::Chat(_)) | (Scope::Channels, Selection::Channel(_))
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Copied {
    Url,
    Command,
    Token,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InstallAction {
    Install,
    Update,
    Remove,
}

impl InstallAction {
    fn label(self) -> String {
        tr(match self {
            InstallAction::Install => "settings.mcp.install",
            InstallAction::Update => "settings.mcp.update",
            InstallAction::Remove => "common.remove",
        })
    }

    fn busy_label(self) -> String {
        tr(match self {
            InstallAction::Install => "settings.mcp.installing",
            InstallAction::Update => "settings.mcp.updating",
            InstallAction::Remove => "settings.mcp.removing",
        })
    }
}

fn target_logo(target: Target) -> &'static str {
    match target {
        Target::ClaudeCode => "CC",
        Target::Codex => "CX",
        Target::CopilotCli => "GH",
        Target::VsCode => "VS",
        Target::Cursor => "CU",
    }
}

fn target_action(state: &InstallState) -> Option<InstallAction> {
    if state.stale {
        Some(InstallAction::Update)
    } else if !state.installed_at.is_empty() {
        Some(InstallAction::Remove)
    } else if state.available {
        Some(InstallAction::Install)
    } else {
        None
    }
}

fn locations_label(locations: &[Location]) -> String {
    let windows = locations.contains(&Location::Windows);
    let wsl = locations
        .iter()
        .any(|location| matches!(location, Location::Wsl { .. }));
    match (windows, wsl) {
        (true, true) => "Windows + WSL".to_owned(),
        (true, false) => "Windows".to_owned(),
        (false, true) => "WSL".to_owned(),
        (false, false) => tr("settings.mcp.installed"),
    }
}

fn install_detail(target: Target, state: Option<&InstallState>) -> AnyElement {
    let muted = |text: SharedString| {
        div()
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .child(read_text("detail", text))
            .into_any_element()
    };
    let Some(state) = state else {
        return muted(target.config_hint().into());
    };
    if state.stale {
        return div()
            .text_size(theme::text_small())
            .text_color(theme::amber())
            .child(read_text("detail", tr("settings.mcp.out_of_date")))
            .into_any_element();
    }
    if !state.installed_at.is_empty() {
        return h_flex()
            .gap(px(6.))
            .items_center()
            .text_size(theme::text_small())
            .text_color(theme::green())
            .child(div().size(px(6.)).rounded_full().bg(theme::green()))
            .child(read_text("detail", locations_label(&state.installed_at)))
            .into_any_element();
    }
    if state.available {
        muted(target.config_hint().into())
    } else {
        muted(tr("settings.mcp.not_installed").into())
    }
}

fn wsl_warning() -> Div {
    note_box(
        h_flex()
            .gap(px(8.))
            .items_start()
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_color(theme::amber())
                    .child("!"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(read_news("mcp-wsl", tr("settings.mcp.wsl_warning"))),
            ),
        4.,
    )
}

/// Whether an entry was refused. Each try has its number, so that the text is said again.
#[derive(Default)]
struct Refusal {
    shown: bool,
    tries: usize,
}

impl Refusal {
    fn check(&mut self, refused: bool, new_try: bool) {
        self.shown = refused;
        self.tries += usize::from(refused && new_try);
    }
}

pub struct McpView {
    app: Entity<AppState>,
    picker: Option<Scope>,
    port_input: Entity<InputState>,
    port_refusal: Refusal,
    folder_refusal: Refusal,
    proxy_host_input: Entity<InputState>,
    proxy_host_refusal: Refusal,
    search_input: Entity<InputState>,
    copied: Option<Copied>,
    copies: usize,
    install_states: Option<Vec<InstallState>>,
    install_busy: Option<(Target, InstallAction)>,
    install_done: Option<Target>,
    install_errors: HashMap<Target, String>,
    wsl_unreachable: bool,
    _subscriptions: Vec<Subscription>,
}

impl McpView {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let store = agent_api::account_store(app.read(cx), cx);
        let policy = agent_api::policy(&store, cx);
        let port = policy.port;
        let port_input = cx.new(|cx| InputState::new(window, cx));
        port_input.update(cx, |input, cx| {
            input.set_value(port.to_string(), window, cx)
        });
        let proxy_host = policy.allowed_host.unwrap_or_default();
        let proxy_host_input = cx.new(|cx| InputState::new(window, cx));
        if !proxy_host.is_empty() {
            proxy_host_input.update(cx, |input, cx| input.set_value(proxy_host, window, cx));
        }
        let search_input = localized_input(|| tr("common.search"), window, cx);
        let mut subscriptions = vec![
            cx.subscribe_in(&port_input, window, Self::on_port_event),
            cx.subscribe_in(&proxy_host_input, window, Self::on_proxy_host_event),
            cx.subscribe_in(&search_input, window, |_, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        if let Some(api) = agent_api::of(&store, cx) {
            subscriptions.push(cx.observe(&api, |_, _, cx| cx.notify()));
        }
        let mut view = McpView {
            app,
            picker: None,
            port_input,
            port_refusal: Refusal::default(),
            folder_refusal: Refusal::default(),
            proxy_host_input,
            proxy_host_refusal: Refusal::default(),
            search_input,
            copied: None,
            copies: 0,
            install_states: None,
            install_busy: None,
            install_done: None,
            install_errors: HashMap::new(),
            wsl_unreachable: false,
            _subscriptions: subscriptions,
        };
        view.refresh_wsl(cx);
        view.refresh_installs(cx);
        view
    }

    /// The page is about the account in the window, also while that shows a guest org.
    fn store(&self, cx: &App) -> Arc<Store> {
        agent_api::account_store(self.app.read(cx), cx)
    }

    fn on_proxy_host_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entered = matches!(event, InputEvent::PressEnter { .. });
        if !entered && !matches!(event, InputEvent::Blur) {
            return;
        }
        let raw = input.read(cx).value();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            self.proxy_host_refusal.check(false, entered);
            if agent_api::policy(&self.store(cx), cx)
                .allowed_host
                .is_some()
            {
                agent_api::update_policy(&self.store(cx), cx, |policy| policy.allowed_host = None);
            }
        } else if let Some(normalized) = agent_api::normalize_allowed_host(trimmed) {
            self.proxy_host_refusal.check(false, entered);
            if trimmed != normalized {
                let value = normalized.clone();
                input.update(cx, |input, cx| input.set_value(value, window, cx));
            }
            if agent_api::policy(&self.store(cx), cx)
                .allowed_host
                .as_deref()
                != Some(normalized.as_str())
            {
                agent_api::update_policy(&self.store(cx), cx, |policy| {
                    policy.allowed_host = Some(normalized)
                });
            }
        } else {
            self.proxy_host_refusal.check(true, entered);
        }
        cx.notify();
    }

    fn port_refusal_text(&self, cx: &App) -> String {
        let typed = self.port_input.read(cx).value().trim().parse::<u16>().ok();
        match typed.filter(|port| agent_api::port_is_taken(&self.store(cx), *port, cx)) {
            Some(port) => tr_with("settings.mcp.port_taken", &[("port", &port.to_string())]),
            None => tr("settings.mcp.port_invalid"),
        }
    }

    fn on_port_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entered = matches!(event, InputEvent::PressEnter { .. });
        if !entered && !matches!(event, InputEvent::Blur) {
            return;
        }
        let current = agent_api::policy(&self.store(cx), cx).port;
        let typed = input
            .read(cx)
            .value()
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .filter(|port| !agent_api::port_is_taken(&self.store(cx), *port, cx));
        self.port_refusal.check(typed.is_none(), entered);
        if let Some(port) = typed
            && port != current
        {
            agent_api::update_policy(&self.store(cx), cx, |policy| policy.port = port);
            self.refresh_installs(cx);
        }
        self.refresh_wsl(cx);
        cx.notify();
    }

    fn refresh_wsl(&mut self, cx: &mut Context<Self>) {
        let port = agent_api::policy(&self.store(cx), cx).port;
        let task = cx.background_spawn(async move { mcp::install::wsl_reachable(port) });
        cx.spawn(async move |this, cx| {
            let reachable = task.await;
            this.update(cx, |this, cx| {
                this.wsl_unreachable = reachable == Some(false);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn refresh_installs(&mut self, cx: &mut Context<Self>) {
        let Some(endpoint) = agent_api::configured_endpoint(&self.store(cx), cx) else {
            return;
        };
        let demo = agent_api::is_demo(cx);
        let name = agent_api::server_name(&self.store(cx), cx);
        let task = cx.background_spawn(async move {
            let homes = agent_api::agent_homes(demo);
            Target::ALL
                .map(|target| mcp::install::status(target, &name, &endpoint, &homes))
                .to_vec()
        });
        cx.spawn(async move |this, cx| {
            let states = task.await;
            this.update(cx, |this, cx| {
                this.install_states = Some(states);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Said while the action runs and after it. An error is said by the row itself.
    fn install_news(&self, target: Target) -> Option<String> {
        if let Some((busy, action)) = self.install_busy {
            return (busy == target).then(|| action.busy_label());
        }
        (self.install_done == Some(target)).then(|| tr("common.done"))
    }

    /// Only for a moment: a page that opens later must not say it.
    fn say_done(&mut self, target: Target, cx: &mut Context<Self>) {
        self.install_done = Some(target);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_SHOWN).await;
            this.update(cx, |this, cx| {
                this.install_done = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn run_install_action(
        &mut self,
        target: Target,
        action: InstallAction,
        cx: &mut Context<Self>,
    ) {
        let Some(endpoint) = agent_api::configured_endpoint(&self.store(cx), cx) else {
            return;
        };
        self.install_busy = Some((target, action));
        self.install_done = None;
        self.install_errors.remove(&target);
        let demo = agent_api::is_demo(cx);
        let name = agent_api::server_name(&self.store(cx), cx);
        let task = cx.background_spawn(async move {
            let homes = agent_api::agent_homes(demo);
            match action {
                InstallAction::Remove => {
                    mcp::install::uninstall(target, &name, &homes).map(|_| None)
                }
                _ => mcp::install::install(target, &name, &endpoint, &homes).map(Some),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.install_busy = None;
                match result {
                    Ok(Some(InstallReport::OpenUrl(url))) => {
                        app_base::open_link::open_url(cx, &url)
                    }
                    Ok(_) => this.say_done(target, cx),
                    Err(error) => {
                        this.install_errors
                            .insert(target, agent_api::describe_install_error(&error));
                    }
                }
                this.refresh_installs(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn copy(&mut self, target: Copied, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(target);
        self.copies += 1;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COPIED_SHOWN).await;
            this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn open_picker(&mut self, scope: Scope, window: &mut Window, cx: &mut Context<Self>) {
        self.picker = if self.picker == Some(scope) {
            None
        } else {
            Some(scope)
        };
        self.search_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        if self.picker.is_some() {
            self.search_input
                .update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }
}

fn small_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    plain_button(id, label)
        .cursor_pointer()
        .text_color(theme::text())
        .hover(|button| button.bg(theme::popup_hover()))
}

fn inert_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    plain_button(id, label).aria_disabled(true)
}

fn plain_button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .button_named(label.clone())
        .h(px(SMALL_BUTTON_HEIGHT))
        .px(px(12.))
        .flex_none()
        .flex()
        .items_center()
        .rounded(px(7.))
        .bg(theme::surface_raised())
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_faint())
        .child(label)
}

fn note_box(content: impl IntoElement, margin_top: f32) -> Div {
    h_flex()
        .mx(px(ROW_INSET))
        .mt(px(margin_top))
        .mb(px(12.))
        .px(px(12.))
        .py(px(10.))
        .gap(px(8.))
        .rounded(px(8.))
        .bg(theme::surface_raised())
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(div().flex_1().min_w_0().child(content))
}

/// Keep the warning in sight even when the user removes a folder far down the list.
pub(super) fn save_warning(app: &Entity<AppState>, cx: &App) -> Option<Div> {
    let store = agent_api::account_store(app.read(cx), cx);
    agent_api::policy_save_failed(&store, cx).then(|| {
        note_box(
            read_news("mcp-policy-not-saved", tr("settings.mcp.policy_not_saved")),
            0.,
        )
        .flex_none()
        .text_color(theme::red_soft())
        .child(
            small_button("mcp-retry-save", tr("common.retry")).on_press(move |_, _, cx| {
                if let Some(api) = agent_api::of(&store, cx) {
                    api.update(cx, |api, cx| api.save_policy(cx));
                }
            }),
        )
    })
}

fn masked_token(token: &str) -> String {
    let tail: String = token
        .chars()
        .rev()
        .take(TOKEN_TAIL)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("****...{tail}")
}

fn chat_kind_label(state: &AppState, conversation_id: &str) -> Option<String> {
    let chat = state
        .sidebar
        .chats
        .iter()
        .find(|chat| chat.id == conversation_id)?;
    Some(if chat.kind.eq_ignore_ascii_case("meeting") {
        tr("settings.mcp.kind_meeting")
    } else if is_one_on_one(chat) {
        tr("common.chat")
    } else {
        tr("settings.mcp.kind_group")
    })
}

impl Render for McpView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w_full()
            .child(caption(self.server_caption(cx)))
            .child(self.server_tab(cx))
            .child(caption(tr("settings.caption.access")))
            .child(self.access_tab(cx))
            .child(caption(tr("settings.caption.install")))
            .child(self.install_tab(cx))
            .children(
                self.copied
                    .map(|_| announcement(("mcp-copied", self.copies), tr("common.copied"))),
            )
    }
}

impl McpView {
    fn field_row(
        &self,
        label: String,
        value: String,
        buttons: Vec<AnyElement>,
        cx: &App,
    ) -> Stateful<Div> {
        h_flex()
            .id(SharedString::from(label.clone()))
            .group_named(label.clone())
            .w_full()
            .px(px(ROW_INSET))
            .py(px(6.))
            .gap(px(8.))
            .items_center()
            .child(
                div()
                    .w(px(FIELD_LABEL_WIDTH))
                    .flex_none()
                    .text_size(theme::text_small())
                    .text_color(theme::text_faint())
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(px(FIELD_HEIGHT))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(7.))
                    .bg(theme::surface_raised())
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(theme::text_small())
                    .text_color(theme::text_soft())
                    .child(div().truncate().child(read_text("value", value))),
            )
            .children(buttons)
    }

    fn copy_button(
        &self,
        id: &'static str,
        target: Copied,
        text: String,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = if self.copied == Some(target) {
            tr("common.copied")
        } else {
            tr("common.copy")
        };
        let field = match target {
            Copied::Url => "URL".to_owned(),
            Copied::Command => "CLI".to_owned(),
            Copied::Token => tr("settings.mcp.token"),
        };
        small_button(id, label.clone())
            .aria_label(joined([label, field]))
            .on_press(cx.listener(move |this, _, _, cx| this.copy(target, text.clone(), cx)))
            .into_any_element()
    }

    /// Names the account as soon as there is more than one.
    fn server_caption(&self, cx: &App) -> String {
        let title = tr("settings.caption.server");
        let account = &self.app.read(cx).own_email;
        if app_hooks::accounts(cx).len() < 2 || account.is_empty() {
            return title;
        }
        format!("{title} - {account}")
    }

    fn server_tab(&self, cx: &mut Context<Self>) -> Div {
        let policy = agent_api::policy(&self.store(cx), cx);
        let (status, token) = match agent_api::of(&self.store(cx), cx) {
            Some(api) => {
                let api = api.read(cx);
                (api.status().clone(), api.token().to_owned())
            }
            None => (ServerStatus::Off, String::new()),
        };
        let failed = matches!(status, ServerStatus::PortInUse(_) | ServerStatus::Failed(_));
        let (detail, detail_color) = match (policy.enabled, failed) {
            (false, _) => (tr("settings.mcp.off"), theme::text_muted()),
            (true, true) => (tr("settings.mcp.could_not_start"), theme::red_soft()),
            (true, false) => (tr("settings.mcp.running"), theme::text_muted()),
        };
        let enabled = policy.enabled;
        let running = matches!(status, ServerStatus::Running(_));
        let reinstall_note = agent_api::of(&self.store(cx), cx)
            .and_then(|api| api.read(cx).reinstall_note().map(str::to_owned));
        let warning = match &status {
            ServerStatus::PortInUse(port) => Some(tr_with(
                "settings.mcp.port_in_use",
                &[("port", &port.to_string())],
            )),
            ServerStatus::Failed(reason) => Some(reason.clone()),
            _ => None,
        }
        .or(reinstall_note);
        let url = agent_api::endpoint_url(policy.port);
        let regenerate = small_button("mcp-token-new", tr("settings.mcp.new_token"))
            .on_press(cx.listener(|this, _, _, cx| {
                if let Some(api) = agent_api::of(&this.store(cx), cx) {
                    api.update(cx, |api, cx| api.regenerate_token(cx));
                    this.refresh_installs(cx);
                }
            }))
            .into_any_element();
        v_flex()
            .w_full()
            .child(
                toggle_row(
                    "mcp-enabled",
                    tr("settings.mcp.server"),
                    detail,
                    detail_color,
                    enabled,
                )
                .on_press(cx.listener(move |this, _, _, cx| {
                    agent_api::update_policy(&this.store(cx), cx, |policy| {
                        policy.enabled = !enabled
                    })
                })),
            )
            .children(warning.map(|text| {
                note_box(
                    h_flex()
                        .gap(px(8.))
                        .items_start()
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme::red_soft())
                                .child("!"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(read_news("mcp-warning", text)),
                        ),
                    4.,
                )
            }))
            .child(control_row(
                tr("settings.mcp.port"),
                tr(if policy.allowed_host.is_some() {
                    "settings.mcp.port_detail_proxy"
                } else {
                    "settings.mcp.port_detail"
                }),
                div()
                    .w(px(PORT_WIDTH))
                    .debug_selector(|| "settings/mcp-port".into())
                    .flex_none()
                    .child(Input::new(&self.port_input).aria_label(tr("settings.mcp.port"))),
            ))
            .when(self.port_refusal.shown, |tab| {
                tab.child(
                    div()
                        .px(px(ROW_INSET))
                        .pb(px(4.))
                        .text_size(theme::text_small())
                        .text_color(theme::red_soft())
                        .child(read_news(
                            ("mcp-port-invalid", self.port_refusal.tries),
                            self.port_refusal_text(cx),
                        )),
                )
            })
            .child(control_row(
                tr("settings.mcp.proxy_host"),
                tr("settings.mcp.proxy_host_detail"),
                div().w(px(220.)).flex_none().child(
                    Input::new(&self.proxy_host_input).aria_label(tr("settings.mcp.proxy_host")),
                ),
            ))
            .when(self.proxy_host_refusal.shown, |tab| {
                tab.child(
                    div()
                        .px(px(ROW_INSET))
                        .pb(px(4.))
                        .text_size(theme::text_small())
                        .text_color(theme::red_soft())
                        .child(read_news(
                            ("mcp-proxy-host-invalid", self.proxy_host_refusal.tries),
                            tr("settings.mcp.proxy_host_invalid"),
                        )),
                )
            })
            .when(running && self.wsl_unreachable, |tab| {
                tab.child(wsl_warning())
            })
            .child(self.field_row(
                "URL".to_owned(),
                url.clone(),
                vec![self.copy_button("mcp-url-copy", Copied::Url, url, cx)],
                cx,
            ))
            .children(
                agent_api::command_account(&self.store(cx), cx).map(|command| {
                    self.field_row(
                        "CLI".to_owned(),
                        command.clone(),
                        vec![self.copy_button("mcp-cli-copy", Copied::Command, command, cx)],
                        cx,
                    )
                }),
            )
            .child(self.field_row(
                tr("settings.mcp.token"),
                masked_token(&token),
                vec![
                    self.copy_button("mcp-token-copy", Copied::Token, token, cx),
                    regenerate,
                ],
                cx,
            ))
    }

    fn segmented(&self, scope: Scope, access: &Access, cx: &mut Context<Self>) -> Div {
        let options: [(&'static str, &'static str, bool, fn() -> Access); 3] = [
            (
                "All",
                "settings.mcp.all",
                matches!(access, Access::All),
                || Access::All,
            ),
            (
                "Selected",
                "settings.mcp.selected",
                matches!(access, Access::Selected(_)),
                || Access::Selected(BTreeSet::new()),
            ),
            (
                "None",
                "settings.mcp.none",
                matches!(access, Access::None),
                || Access::None,
            ),
        ];
        h_flex()
            .flex_none()
            .p(px(2.))
            .rounded(px(8.))
            .bg(theme::surface_raised())
            .children(options.map(|(label, label_key, active, make)| {
                div()
                    .id(SharedString::from(format!("{}-{label}", scope.title())))
                    .h(px(24.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(theme::text_small())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if active {
                        theme::text()
                    } else {
                        theme::text_muted()
                    })
                    .when(active, |item| item.bg(theme::popup_hover()))
                    .button_named(tr(label_key))
                    .aria_toggled(active.into())
                    .child(tr(label_key))
                    .on_press(cx.listener(move |this, _, _, cx| {
                        if !active {
                            this.picker = None;
                            agent_api::update_policy(&this.store(cx), cx, |policy| {
                                *scope.access_mut(policy) = make()
                            });
                        }
                    }))
            }))
    }

    fn scope_detail(scope: Scope, access: &Access) -> String {
        match (scope, access) {
            (Scope::Chats, Access::All) => tr("settings.mcp.all_chats"),
            (Scope::Channels, Access::All) => tr("settings.mcp.all_channels"),
            (Scope::Chats, Access::None) => tr("settings.mcp.no_chat"),
            (Scope::Channels, Access::None) => tr("settings.mcp.no_channel"),
            (Scope::Chats, Access::Selected(ids)) => tr_with(
                "settings.mcp.chats_selected",
                &[("count", &ids.len().to_string())],
            ),
            (Scope::Channels, Access::Selected(ids)) => tr_with(
                "settings.mcp.channels_selected",
                &[("count", &ids.len().to_string())],
            ),
        }
    }

    fn scope_block(
        &self,
        scope: Scope,
        policy: &AgentPolicy,
        titles: &HashMap<String, String>,
        cx: &mut Context<Self>,
    ) -> Div {
        let access = scope.access(policy);
        let header = control_row(
            scope.title(),
            Self::scope_detail(scope, access),
            self.segmented(scope, access, cx),
        );
        let Access::Selected(ids) = access else {
            return v_flex().w_full().child(header);
        };
        let chips = ids.iter().map(|conversation_id| {
            let title = titles
                .get(conversation_id)
                .cloned()
                .unwrap_or_else(|| tr("common.unknown"));
            let conversation_id = conversation_id.clone();
            let chip_id = SharedString::from(format!("allowed-{conversation_id}"));
            let remove_label = joined([tr("common.remove"), title.clone()]);
            h_flex()
                .h(px(24.))
                .pl(px(8.))
                .gap(px(4.))
                .items_center()
                .rounded(px(6.))
                .bg(theme::surface_raised())
                .text_size(theme::text_small())
                .text_color(theme::text_strong())
                .child(
                    div()
                        .max_w(px(CHIP_MAX_WIDTH))
                        .truncate()
                        .child(read_text(chip_id, title)),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("remove-{conversation_id}")))
                        .button_named(remove_label)
                        .w(px(16.))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .child(icon(IconName::X, 10., theme::text_faint()))
                        .on_press(cx.listener(move |this, _, _, cx| {
                            let conversation_id = conversation_id.clone();
                            agent_api::update_policy(&this.store(cx), cx, |policy| {
                                if let Access::Selected(ids) = scope.access_mut(policy) {
                                    ids.remove(&conversation_id);
                                }
                            })
                        })),
                )
        });
        let (picks, view) = (self.picker == Some(scope), cx.entity());
        let add = div()
            .id(SharedString::from(format!("add-{}", scope.title())))
            .h(px(24.))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(theme::border_strong())
            .cursor_pointer()
            .text_size(theme::text_small())
            .text_color(theme::accent_text())
            .button_named(joined([
                scope.add_label().trim_start_matches("+ ").to_owned(),
                open_words(picks),
            ]))
            .child(scope.add_label())
            .on_fold(
                picks,
                move |cx| view.read(cx).picker == Some(scope),
                cx.listener(move |this, _, window, cx| this.open_picker(scope, window, cx)),
            );
        v_flex()
            .w_full()
            .child(header)
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap(px(6.))
                    .px(px(ROW_INSET))
                    .pb(px(8.))
                    .children(chips)
                    .child(add),
            )
            .children(
                self.picker
                    .filter(|open| *open == scope)
                    .map(|_| self.picker_panel(scope, ids, cx)),
            )
    }

    fn picker_panel(
        &self,
        scope: Scope,
        selected: &BTreeSet<String>,
        cx: &mut Context<Self>,
    ) -> Div {
        let query = self.search_input.read(cx).value().to_string();
        let state = self.app.read(cx);
        let candidates: Vec<(String, Candidate)> = candidates_from(state)
            .into_iter()
            .filter(|(_, candidate)| scope.contains(candidate))
            .collect();
        let results = fuzzy::rank(&query, &candidates, PICKER_RESULTS);
        let rows: Vec<AnyElement> = results
            .into_iter()
            .map(|candidate| {
                let conversation_id = candidate.selection.conversation_id().to_owned();
                let added = selected.contains(&conversation_id);
                let kind = match scope {
                    Scope::Chats => chat_kind_label(state, &conversation_id)
                        .unwrap_or_else(|| tr("common.chat")),
                    Scope::Channels => candidate.subtitle.clone(),
                };
                let note = if added {
                    tr("settings.mcp.added")
                } else {
                    kind
                };
                h_flex()
                    .id(SharedString::from(format!("pick-{conversation_id}")))
                    .button_named(joined([candidate.title.clone(), note.clone()]))
                    .h(px(PICKER_ROW_HEIGHT))
                    .flex_none()
                    .px(px(6.))
                    .gap(px(8.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|row| row.bg(theme::popup_hover()))
                    .child(candidate_avatar(
                        &state.directory,
                        &candidate.avatar,
                        20.,
                        theme::popup(),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::text_label())
                            .text_color(theme::text())
                            .child(candidate.title.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(theme::text_caption())
                            .text_color(if added {
                                theme::accent_text()
                            } else {
                                theme::text_faint()
                            })
                            .child(note),
                    )
                    .on_press(cx.listener(move |this, _, _, cx| {
                        let conversation_id = conversation_id.clone();
                        this.picker = None;
                        agent_api::update_policy(&this.store(cx), cx, |policy| {
                            if let Access::Selected(ids) = scope.access_mut(policy) {
                                ids.insert(conversation_id);
                            }
                        });
                    }))
                    .into_any_element()
            })
            .collect();
        v_flex()
            .mx(px(ROW_INSET))
            .mb(px(8.))
            .p(px(6.))
            .gap(px(4.))
            .rounded(px(8.))
            .bg(theme::surface_raised())
            .child(
                h_flex()
                    .h(px(30.))
                    .px(px(6.))
                    .gap(px(6.))
                    .items_center()
                    .child(icon(IconName::Search, 14., theme::text_muted()))
                    .child(
                        div().flex_1().child(
                            Input::new(&self.search_input)
                                .appearance(false)
                                .bordered(false),
                        ),
                    ),
            )
            .child(
                v_flex()
                    .id("mcp-picker-list")
                    .w_full()
                    .max_h(px(PICKER_ROW_HEIGHT * PICKER_MAX_ROWS as f32))
                    .overflow_y_scrollbar()
                    .children(rows),
            )
    }

    fn add_attachment_folder(&mut self, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        });
        let owner = agent_api::of(&self.store(cx), cx);
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let folder = cx
                .background_executor()
                .spawn(async move { AgentPolicy::attachment_folder(&path) })
                .await;
            this.update(cx, |this, cx| {
                if agent_api::of(&this.store(cx), cx) != owner {
                    return;
                }
                this.folder_refusal.check(folder.is_none(), true);
                if let Some(folder) = folder {
                    agent_api::update_policy(&this.store(cx), cx, |policy| {
                        policy.attachment_folders.insert(folder);
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn attachment_access(&self, policy: &AgentPolicy, cx: &mut Context<Self>) -> Div {
        let recent = agent_api::recent_attachment_sends(&self.store(cx), cx);
        v_flex()
            .w_full()
            .child(
                toggle_row(
                    "mcp-local-attachments",
                    tr("settings.mcp.local_attachments"),
                    tr("settings.mcp.local_warning"),
                    theme::amber(),
                    policy.send_local_attachments,
                )
                .on_press(cx.listener(|this, _, _, cx| {
                    agent_api::update_policy(&this.store(cx), cx, |p| {
                        p.send_local_attachments = !p.send_local_attachments
                    });
                })),
            )
            .when(
                policy.send_local_attachments || !policy.attachment_folders.is_empty(),
                |column| {
                    column
                        .child(control_row(
                            tr("settings.mcp.allowed_folders"),
                            tr("settings.mcp.folder_rules"),
                            small_button("mcp-add-folder", tr("settings.mcp.add_folder")).on_press(
                                cx.listener(|this, _, _, cx| this.add_attachment_folder(cx)),
                            ),
                        ))
                        .when(self.folder_refusal.shown, |column| {
                            column.child(note_box(
                                read_news(
                                    ("mcp-invalid-folder", self.folder_refusal.tries),
                                    tr("settings.mcp.invalid_folder"),
                                ),
                                0.,
                            ))
                        })
                        .children(policy.attachment_folders.iter().enumerate().map(
                            |(index, path)| {
                                let folder = path.clone();
                                control_row(
                                    path.clone(),
                                    "",
                                    small_button(("mcp-remove-folder", index), tr("common.remove"))
                                        .on_press(cx.listener(move |this, _, _, cx| {
                                            agent_api::update_policy(&this.store(cx), cx, |p| {
                                                p.attachment_folders.remove(&folder);
                                            });
                                        })),
                                )
                            },
                        ))
                },
            )
            .when(!recent.is_empty(), |column| {
                column
                    .child(caption(tr("settings.mcp.recent_sends")))
                    .children(
                        recent
                            .into_iter()
                            .enumerate()
                            .map(|(index, (writer, paths))| {
                                // The number of a connection tells the user nothing.
                                let session =
                                    (!writer.starts_with("connection:")).then_some(writer);
                                let sent = joined(session.clone().into_iter().chain(paths.clone()));
                                note_box(
                                    v_flex()
                                        .id(("mcp-recent-send", index))
                                        .text_reading(sent)
                                        .children(session)
                                        .children(paths),
                                    0.,
                                )
                            }),
                    )
            })
    }

    fn access_tab(&self, cx: &mut Context<Self>) -> Div {
        let policy = agent_api::policy(&self.store(cx), cx);
        let titles: HashMap<String, String> = candidates_from(self.app.read(cx))
            .into_iter()
            .map(|(label, candidate)| (candidate.selection.conversation_id().to_owned(), label))
            .collect();
        let personal = self.app.read(cx).mode.context == TeamsContext::Personal;
        let toggles: [(
            &'static str,
            String,
            String,
            Hsla,
            bool,
            fn(&mut AgentPolicy),
        ); 12] = [
            (
                "mcp-write",
                tr("settings.mcp.write"),
                tr("settings.mcp.write_detail"),
                theme::text_muted(),
                policy.write,
                |policy| policy.write = !policy.write,
            ),
            (
                "mcp-review",
                tr("settings.mcp.review"),
                if policy.review {
                    tr("settings.mcp.review_on")
                } else {
                    tr("settings.mcp.review_off")
                },
                if policy.review {
                    theme::text_muted()
                } else {
                    theme::amber()
                },
                policy.review,
                |policy| policy.review = !policy.review,
            ),
            (
                "mcp-organize",
                tr("settings.mcp.organize"),
                tr("settings.mcp.organize_detail"),
                theme::text_muted(),
                policy.organize,
                |policy| policy.organize = !policy.organize,
            ),
            (
                "mcp-manage",
                tr("settings.mcp.manage"),
                tr("settings.mcp.manage_detail"),
                theme::text_muted(),
                policy.manage,
                |policy| policy.manage = !policy.manage,
            ),
            (
                "mcp-status",
                tr("settings.mcp.status"),
                tr("settings.mcp.status_detail"),
                theme::text_muted(),
                policy.status,
                |policy| policy.status = !policy.status,
            ),
            (
                "mcp-calls",
                tr("settings.mcp.calls"),
                tr("settings.mcp.calls_detail"),
                theme::text_muted(),
                policy.calls,
                |policy| policy.calls = !policy.calls,
            ),
            (
                "mcp-runs",
                tr("settings.mcp.runs"),
                tr("settings.mcp.runs_detail"),
                theme::text_muted(),
                policy.runs,
                |policy| policy.runs = !policy.runs,
            ),
            (
                "mcp-app-settings",
                tr("settings.mcp.app_settings"),
                tr("settings.mcp.app_settings_detail"),
                theme::text_muted(),
                policy.settings,
                |policy| policy.settings = !policy.settings,
            ),
            (
                "mcp-calendar",
                tr("settings.mcp.calendar"),
                tr("settings.mcp.calendar_detail"),
                theme::text_muted(),
                policy.calendar,
                |policy| {
                    policy.calendar = !policy.calendar;
                    if !policy.calendar {
                        policy.calendar_details = false;
                    }
                },
            ),
            (
                "mcp-calendar-details",
                tr("settings.mcp.calendar_details"),
                tr("settings.mcp.calendar_details_detail"),
                theme::amber(),
                policy.calendar_details,
                |policy| policy.calendar_details = !policy.calendar_details,
            ),
            (
                "mcp-meetings",
                tr("settings.mcp.meetings"),
                if policy.review {
                    tr("settings.mcp.meetings_on")
                } else {
                    tr("settings.mcp.meetings_off")
                },
                if policy.review {
                    theme::text_muted()
                } else {
                    theme::amber()
                },
                policy.meetings,
                |policy| policy.meetings = !policy.meetings,
            ),
            (
                "mcp-transcripts",
                tr("settings.mcp.transcripts"),
                tr("settings.mcp.transcripts_detail"),
                theme::amber(),
                policy.transcripts,
                |policy| policy.transcripts = !policy.transcripts,
            ),
        ];
        v_flex()
            .w_full()
            .child(self.scope_block(Scope::Chats, &policy, &titles, cx))
            .when(!personal, |page| {
                page.child(self.scope_block(Scope::Channels, &policy, &titles, cx))
            })
            .children(
                toggles
                    .into_iter()
                    .filter_map(|(id, title, detail, color, on, flip)| {
                        // A personal account has only its chats here.
                        if personal && !matches!(id, "mcp-write" | "mcp-review") {
                            return None;
                        }
                        let row = if id == "mcp-calendar-details" && !policy.calendar {
                            locked_toggle_row(
                                id,
                                title,
                                tr("settings.mcp.calendar_details_needs_calendar"),
                                color,
                                false,
                            )
                            .opacity(DISABLED_OPACITY)
                            .into_any_element()
                        } else {
                            toggle_row(id, title, detail, color, on)
                                .on_press(cx.listener(move |this, _, _, cx| {
                                    agent_api::update_policy(&this.store(cx), cx, flip)
                                }))
                                .into_any_element()
                        };
                        if id == "mcp-review" {
                            return Some(
                                v_flex()
                                    .w_full()
                                    .child(row)
                                    .child(self.attachment_access(&policy, cx))
                                    .into_any_element(),
                            );
                        }
                        Some(row)
                    }),
            )
            .child(note_box(
                read_text(
                    "mcp-note",
                    tr(if policy.review {
                        "settings.mcp.note_review"
                    } else {
                        "settings.mcp.note_direct"
                    }),
                ),
                4.,
            ))
    }

    fn install_row(&self, index: usize, target: Target, cx: &mut Context<Self>) -> Stateful<Div> {
        let state = self
            .install_states
            .as_ref()
            .and_then(|states| states.get(index));
        let busy = self.install_busy;
        let action = state.and_then(target_action);
        let button = match (busy, action) {
            (Some((busy_target, busy_action)), _) if busy_target == target => {
                inert_button(target.label(), busy_action.busy_label()).into_any_element()
            }
            (None, Some(action)) => small_button(target.label(), action.label())
                .on_press(
                    cx.listener(move |this, _, _, cx| this.run_install_action(target, action, cx)),
                )
                .into_any_element(),
            _ => inert_button(target.label(), InstallAction::Install.label()).into_any_element(),
        };
        v_flex()
            .id(("mcp-install", index))
            .group_named(target.label())
            .w_full()
            .child(
                h_flex()
                    .w_full()
                    .px(px(ROW_INSET))
                    .py(px(8.))
                    .gap(px(12.))
                    .items_center()
                    .child(
                        div()
                            .size(px(28.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(7.))
                            .bg(theme::surface_raised())
                            .text_size(theme::text_caption())
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::text_soft())
                            .child(target_logo(target)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(theme::text_body())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(target.label()),
                            )
                            .child(install_detail(target, state)),
                    )
                    .child(button),
            )
            .children(
                self.install_news(target)
                    .map(|news| announcement("news", news)),
            )
            .children(self.install_errors.get(&target).map(|message| {
                div()
                    .px(px(ROW_INSET))
                    .pb(px(4.))
                    .pl(px(60.))
                    .text_size(theme::text_small())
                    .text_color(theme::red_soft())
                    .child(read_news("error", message.clone()))
            }))
    }

    fn install_tab(&self, cx: &mut Context<Self>) -> Div {
        let rows: Vec<Stateful<Div>> = Target::ALL
            .into_iter()
            .enumerate()
            .map(|(index, target)| self.install_row(index, target, cx))
            .collect();
        v_flex().w_full().children(rows)
    }
}
