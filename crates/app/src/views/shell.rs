pub(crate) mod chat_list_resize;
mod meeting_banner;
mod navigation;
pub(crate) mod rail_flyout;
mod team_keys;

use crate::i18n::{tr, tr_with};
use std::sync::Arc;

use gpui_kit::component::{WindowExt as _, elevation, h_flex, v_flex};
use gpui_kit::*;

use super::actions::{NewChat, OpenSearch, OpenSwitcher, ReplyToHovered, ToggleCallMute};
use super::activity_panel::{ActivityPanel, ActivityPanelEvent};
use super::all_teams_view::AllTeamsView;
use super::app_hooks::{AppHooks, UserInputHandle, pop_out_conversation};
use super::app_page::AppPageView;
use super::calendar_event_dialog::{EventPeek, EventPeekEvent};
use super::calendar_view::CalendarView;
use super::call_breakout::open_planned_rooms;
use super::call_controls::ring_chat;
use super::call_pop_out::on_share_view_keys;
use super::calls_page::CallsPage;
use super::chat_pop_out;
use super::citation_card::{CitationCard, CitationClosed};
use super::cold_start_email::ColdStartEmailPrompt;
use super::connection_banner::{render_connection_banner, render_pending_call_banner};
use super::contacts_view::ContactsView;
use super::conversation::{ConversationView, any_unsent_message, hosted_conversation};
use super::dialog_overlay::{render_task_dialog, render_url_dialog};
use super::document_page::DocumentPage;
use super::downloads_dialog::downloads_button;
use super::forward_dialog::{ForwardDialog, ForwardDialogEvent};
use super::join_team_page::{JoinTeamList, JoinTeamPage};
use super::lightbox::Lightbox;
use super::manage_channel_page::ManageChannelPage;
use super::manage_team_page::ManageTeamPage;
use super::meet_page::MeetPage;
use super::notice_toast::NoticeToasts;
use super::organization_view::OrganizationView;
use super::page_news::PageNewsView;
use super::profile_card::{ProfileCard, ProfileCardEvent};
use super::quick_view_pane::{QuickViewEvent, QuickViewPane};
use super::rail::{EntryPicked, RailView};
use super::search_page::SearchPageView;
use super::shortcuts::{
    ClearChatFilters, CollapseAllSections, DeclineCall, FilterMeetingChats, FilterMutedChats,
    FilterNonMeetingChats, FilterUnreadChats, FindInChat, GoBack, GoForward, GoToShareBar,
    HangUpCall, JoinMeetingFromToast, JumpToLastReadOrNewest, MarkAllRead, NextConversation,
    OpenActivity, OpenAgents, OpenAppAt, OpenCalendar, OpenCallsTab, OpenChannelsTab,
    OpenChatFilter, OpenChatFromReminder, OpenChatsTab, OpenLobbyList, OpenSaved, OpenSettings,
    PopOutNewChat, PopOutSelectedChat, PreviousConversation, PushToTalk, Scope, ShowShortcuts,
    StartAudioCall, StartVideoCall, ToggleCallCamera, ToggleCallHand, ToggleCallShare, ZoomIn,
    ZoomOut, ZoomReset, ends_push_to_talk, push_to_talk_modifier_held,
};
use super::shortcuts_dialog::{ShortcutsDialog, ShortcutsDialogEvent};
use super::sidebar::{SidebarEvent, SidebarTab, SidebarView};
use super::splash::{self, Phase, Splash, StartupFacts};
use super::status_menu::{own_status_button, settings_more_button};
use super::status_message_dialog::{StatusMessageDialog, StatusMessageDialogEvent};
use super::switcher::{Goal, Switcher, SwitcherEvent, candidates_from};
use super::title_bar::{TitleSearch, mode_label, render_title_bar, update_button};
use super::window_zoom::{WindowZoom, change_zoom};
use crate::activity_center::ActivityCenter;
use crate::agents::{AgentRunsEvent, StartDialog, StartDialogEvent, StartRequest};
use crate::app_state::{
    AppEvent, AppState, CalendarRequest, QuickView, Selection, selection_for_or_store,
};
use crate::call::remote_command::LINK_WAIT;
use crate::call::{CallMedia, CallWindows};
use crate::chat_filter::ChatFilterPill;
use crate::nav_history::{Direction, NavHistory};
use crate::notice::NoticeAction;
use crate::notify::{InAppNotifications, NotificationCenter};
use crate::reopen_view::{self, LastView};
use crate::settings::{SettingsDialog, SettingsDialogEvent};
use crate::settings_section::SettingsSection;
use crate::sidebar_model::Step;
use crate::theme;
use crate::updater::{self, IdleInputs, UpdateStatus};
use crate::user_activity::{self, UserInput};
use crate::window_corners::WindowCorners as _;
use app_ui_kit::layout::{ISLAND_GAP, rail_collapsed, rail_space};
use app_ui_kit::render::hooks::RenderHooks;
use app_ui_kit::render::link_menu::DocumentOpener;
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::prelude::FluentBuilder as _;
use state::app_page::RecapLink;
use state::documents;

/// Closing the main window quits the app unless it goes to the tray. During a call
/// that quit asks first: the window stays and the quit question takes over.
fn quit_instead_of_close(cx: &mut App) -> bool {
    if crate::main_window::closes_into_tray(cx) || !crate::quit::would_ask(cx) {
        return false;
    }
    crate::quit::request(crate::quit::QuitFrom::ActiveWindow, cx);
    true
}

pub fn bind_keys(cx: &mut App) {
    super::composer::bind_keys(cx);
    super::text_viewer::bind_keys(cx);
    app_conversation::views::message_keys::bind_keys(cx);
    super::shortcuts::bind_scopes(
        cx,
        &[
            Scope::Global,
            Scope::OutsideComposer,
            Scope::GlobalOverTextFields,
            Scope::OutsideTextFields,
            Scope::OutsideMacTextFields,
            Scope::MeetingForm,
        ],
    );
    super::shortcuts::bind_scopes(cx, &[Scope::EventDialog]);
    super::calendar_view::bind_keys(cx);
    // After the shortcuts, which would take Home and End.
    app_conversation::views::voice_note::bind_keys(cx);
}

pub use crate::org_actions::OpenTarget;

#[derive(Default)]
pub struct Startup {
    pub switcher_query: Option<String>,
    pub composer_text: Option<String>,
    pub reply_to_last: bool,
    pub launched_by_autostart: bool,
}

pub fn install_globals(state: &Entity<AppState>, user_input: Arc<UserInput>, cx: &mut App) {
    cx.set_global(crate::app_state::AppHandle(state.clone()));
    cx.set_global(UserInputHandle(user_input));
    crate::command_control::install(cx);
    cx.set_global(AppHooks {
        raise_meeting: |state, cx| {
            if let Some(windows) = call_windows(cx)
                && windows.read(cx).app() == state
            {
                windows.update(cx, |windows, cx| windows.return_to_call(cx));
            }
        },
        pop_out: chat_pop_out::pop_out,
        active_pop_out: chat_pop_out::active_target,
        loaded_orgs: crate::loaded_accounts::states,
        accounts: crate::loaded_accounts::homes,
        show_account: crate::loaded_accounts::show_account,
        set_org_on: crate::loaded_accounts::set_org_on,
        can_add_account: crate::loaded_accounts::can_add_account,
        add_account: crate::loaded_accounts::add_account,
        activity_for,
        open_activity,
        confirm_sign_out: crate::sign_out::confirm,
        quit_would_ask: crate::quit::would_ask,
        request_quit: |cx| crate::quit::request(crate::quit::QuitFrom::MainWindow, cx),
        main_window: |cx| {
            cx.windows().into_iter().find(|handle| {
                handle
                    .downcast::<crate::loaded_accounts::MainRoot>()
                    .is_some()
            })
        },
    });
    cx.set_global(app_base::open_link::WebLinks(|url, cx| {
        let url = url.to_owned();
        // The state may be updating right now.
        cx.defer(move |cx| {
            let handle = &cx.global::<crate::app_state::AppHandle>().0;
            let store = handle.read(cx).store.clone();
            crate::external_browser::open_url(cx, &store, &url);
        });
    }));
    cx.set_global(RenderHooks {
        open_profile_link: |url, position, cx| {
            super::profile_card::open_profile_link(url, position, cx)
                || super::citation_card::open_citation_link(url, position, cx)
        },
        jump_to_quoted,
        inline_image,
        open_link,
        copy_link,
    });
}

fn copy_link(url: &str, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(url.to_owned()));
    if let Some(handle) = cx.try_global::<crate::app_state::AppHandle>() {
        handle.0.clone().update(cx, |state, cx| {
            state.raise_notice(tr("shell.link_copied"), None, cx)
        });
    }
}

fn open_link(url: &str, cx: &mut App) {
    if let Some(handle) = cx.try_global::<crate::app_state::AppHandle>() {
        let app = handle.0.clone();
        if app.update(cx, |state, cx| state.open_clicked_link(url, cx)) {
            return;
        }
    }
    if let Some(handle) = cx.try_global::<crate::app_state::AppHandle>() {
        let text = opening_link_text(url);
        handle.0.clone().update(cx, |state, cx| {
            state.raise_notice(text, None, cx);
            state.open_checked_link(url, cx);
        });
        return;
    }
    app_base::open_link::open_url(cx, url);
}

fn opening_link_text(url: &str) -> String {
    let host = url
        .split_once("://")
        .map_or(url, |(_, rest)| rest)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    if host.is_empty() {
        tr("shell.opening_link")
    } else {
        tr_with("shell.opening_host", &[("host", host)])
    }
}

fn inline_image(url: &str, cx: &App) -> Option<std::path::PathBuf> {
    let handle = cx.try_global::<crate::app_state::AppHandle>()?;
    let entry = handle.0.read(cx).directory.image(url)?;
    Some(entry.path.clone())
}

fn jump_to_quoted(message_id: String, cx: &mut App) {
    let Some(handle) = cx.try_global::<crate::app_state::AppHandle>() else {
        return;
    };
    handle.0.clone().update(cx, |state, cx| {
        if let Some(selection) = state.selection.clone() {
            state.jump_to_message(selection, message_id, cx);
        }
    });
}

#[cfg(windows)]
fn watch_releases(running_tag: &'static str, cx: &mut App) {
    use app_base::release_feed;
    if !app_base::release_signature::required() {
        return;
    }
    if !crate::linux_update::nightly(cx) {
        crate::linux_update::clear_staged_prerelease();
    }
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(release_feed::FIRST_CHECK_DELAY)
            .await;
        loop {
            let allowed = cx.update(|cx| crate::linux_update::enabled(cx));
            if !allowed {
                cx.background_executor()
                    .timer(release_feed::CHECK_INTERVAL)
                    .await;
                continue;
            }
            let Some(paths) = updater::current_paths() else {
                return;
            };
            let include_prereleases = cx.update(|cx| crate::linux_update::nightly(cx));
            let fetch = cx.update(|cx| {
                release_feed::fetch_update(running_tag, include_prereleases, paths, cx)
            });
            match fetch.await {
                Ok(Some(_))
                    if cx.update(|cx| crate::linux_update::discard_unallowed_staged(cx)) => {}
                Ok(Some(tag)) => {
                    log::info!("release {tag} downloaded, installs once the app is idle")
                }
                Ok(None) => {}
                Err(error) => log::warn!("release check failed: {error}"),
            }
            cx.background_executor()
                .timer(release_feed::CHECK_INTERVAL)
                .await;
        }
    })
    .detach();
}

const DEMO_UPDATE_VARIABLE: &str = "TEAMS_DEMO_UPDATE";

/// Entities created with the first main window that a reopened one takes over.
#[derive(Clone)]
struct KeptParts {
    /// One activity feed per loaded org.
    activities: Vec<(Entity<AppState>, Entity<ActivityCenter>)>,
    notifications: Entity<NotificationCenter>,
    call_windows: Entity<CallWindows>,
}

impl Global for KeptParts {}

/// Drops what the views of a stopped guest org left behind.
pub fn forget_org_parts(state: &Entity<AppState>, cx: &mut App) {
    if cx.has_global::<KeptParts>() {
        cx.global_mut::<KeptParts>()
            .activities
            .retain(|(owner, _)| owner != state);
    }
}

/// The activity feed of `state`, once its views exist.
pub fn activity_for(state: &Entity<AppState>, cx: &App) -> Option<Entity<ActivityCenter>> {
    cx.try_global::<KeptParts>()?
        .activities
        .iter()
        .find(|(owner, _)| owner == state)
        .map(|(_, activity)| activity.clone())
}

/// The activity feed of a loaded org, also of one that never showed.
fn open_activity(
    state: &Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<ActivityCenter>> {
    if let Some(activity) = activity_for(state, cx) {
        return Some(activity);
    }
    if !cx.has_global::<KeptParts>() {
        return None;
    }
    let activity = cx.new(|cx| ActivityCenter::new(state.clone(), window, cx));
    cx.global_mut::<KeptParts>()
        .activities
        .push((state.clone(), activity.clone()));
    Some(activity)
}

/// The call windows, once the first main window made them.
pub fn call_windows(cx: &App) -> Option<Entity<CallWindows>> {
    cx.try_global::<KeptParts>()
        .map(|kept| kept.call_windows.clone())
}

/// The notification center, once the first main window made it.
pub fn notification_center(cx: &App) -> Option<Entity<NotificationCenter>> {
    cx.try_global::<KeptParts>()
        .map(|kept| kept.notifications.clone())
}

/// Set while a start hidden in the tray has not reopened the last view yet. The user may first
/// see another window than the one the app started with.
pub(crate) struct LastViewWaits;

/// Clicking through chats saves once, at the end.
const SAVE_VIEW_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

impl Global for LastViewWaits {}

/// What the main window shows next to the list.
#[derive(PartialEq, Eq)]
struct ShownView {
    selection: Option<Selection>,
    covered: bool,
}

/// A wait for a chat that is not synced yet. It must not pull the user away from what they
/// opened since.
struct OpenRequest {
    asked_from: ShownView,
    _limit: Task<()>,
}

pub struct AppShell {
    state: Entity<AppState>,
    meeting_banner: Entity<meeting_banner::MeetingBanner>,
    rail: Entity<RailView>,
    /// The rail opened from the menu button while a narrow window has folded it away.
    rail_flyout: bool,
    rail_flyout_focus: FocusHandle,
    /// Gets the keyboard back when the flyout closes.
    focus_before_rail: Option<FocusHandle>,
    /// Whether the flyout was open when the menu button was pressed, so the click closes it
    /// rather than opening it again after the press outside the flyout has closed it.
    rail_flyout_at_press: bool,
    sidebar: Entity<SidebarView>,
    calendar: Entity<CalendarView>,
    quick_pane: Entity<QuickViewPane>,
    document_page: Entity<DocumentPage>,
    app_page: Entity<AppPageView>,
    manage_team_page: Entity<ManageTeamPage>,
    manage_channel_page: Entity<ManageChannelPage>,
    join_team_list: Entity<JoinTeamList>,
    join_team_page: Entity<JoinTeamPage>,
    search_page: Entity<SearchPageView>,
    organization_view: Entity<OrganizationView>,
    contacts_view: Entity<ContactsView>,
    all_teams_view: Entity<AllTeamsView>,
    calls_page: Entity<CallsPage>,
    meet_page: Entity<MeetPage>,
    calendar_shown: bool,
    list_shown: bool,
    document_shown: bool,
    app_page_shown: bool,
    calls_shown: bool,
    meet_shown: bool,
    organization_shown: bool,
    contacts_shown: bool,
    all_teams_shown: bool,
    shown_quick_view: Option<QuickView>,
    conversation: Entity<ConversationView>,
    switcher: Option<Entity<Switcher>>,
    notifications: Entity<NotificationCenter>,
    in_app_notifications: Entity<InAppNotifications>,
    page_news: Entity<PageNewsView>,
    _call_windows: Entity<CallWindows>,
    forward_dialog: Option<Entity<ForwardDialog>>,
    lightbox: Option<Lightbox>,
    focus_before_overlay: Option<WeakFocusHandle>,
    focus_before_click: Option<WeakFocusHandle>,
    status_dialog: Option<Entity<StatusMessageDialog>>,
    calendar_event_peek: Option<Entity<EventPeek>>,
    shortcuts_dialog: Option<Entity<ShortcutsDialog>>,
    agent_dialog: Option<Entity<StartDialog>>,
    settings_dialog: Option<Entity<SettingsDialog>>,
    profile_card: Option<Entity<ProfileCard>>,
    citation_card: Option<Entity<CitationCard>>,
    focus_handle: FocusHandle,
    open_target: Option<OpenTarget>,
    message_to_open: Option<(Selection, String)>,
    /// Set while `open_target` is one a second process asked for.
    open_request: Option<OpenRequest>,
    /// The view of the last run this window opened with.
    restored_view: Option<LastView>,
    /// The list width while the user drags its edge: written to the app state on release, so
    /// the views that watch the app state do not render on every mouse move.
    list_drag: Option<chat_list_resize::ListDrag>,
    /// The view the running save will store, or the last save stored.
    noted_view: Option<LastView>,
    _save_view: Option<Task<()>>,
    /// The places this window showed, for Back and Forward.
    history: NavHistory<navigation::Place>,
    /// A Back or Forward step is opening its place; the changes it makes are not new places.
    stepping: bool,
    nav_menu: Option<navigation::NavMenu>,
    /// A check for a new place waits until the current changes have settled.
    place_queued: bool,
    /// The selection Activity was entered with: until an item there opens another conversation,
    /// Activity is no place, as in the Teams web client.
    activity_entered_with: Option<Option<Selection>>,
    /// This window is about to hide: the app was started into the tray.
    starting_hidden: bool,
    /// The restored tab is on screen, but the user has not seen it yet.
    restored_tab_unseen: bool,
    update: UpdateStatus,
    splash: Splash,
    /// Cold-start email prompt (ADR 0031); `Some` only while [`Mode::needs_email_prompt`] holds.
    email_prompt: Option<Entity<ColdStartEmailPrompt>>,
    toasts: NoticeToasts,
    user_input: Arc<UserInput>,
    _subscription: Subscription,
    _panel_subscriptions: [Subscription; 2],
    _sidebar_subscription: Subscription,
    _agents_subscription: Option<Subscription>,
    _agent_subscription: Option<Subscription>,
    _escape_observation: Subscription,
    _activation_observation: Subscription,
    _appearance_observation: Subscription,
}

fn covers_conversation(tab: SidebarTab) -> bool {
    matches!(
        tab,
        SidebarTab::Calendar | SidebarTab::Calls | SidebarTab::Meet
    )
}

fn shell_event(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::Status
            | AppEvent::Sidebar
            | AppEvent::Selection
            | AppEvent::ShowConversation
            | AppEvent::Document
            | AppEvent::Organization
            | AppEvent::Contacts
            | AppEvent::Directory
            | AppEvent::TaskDialog
            | AppEvent::Forward
            | AppEvent::MediaViewer { .. }
            | AppEvent::StatusMessage
            | AppEvent::Calendar(_)
            | AppEvent::Settings(_)
            | AppEvent::Profile
            | AppEvent::Citation
            | AppEvent::Ring
            | AppEvent::MissedCall(_)
            | AppEvent::MeetingReminder
            | AppEvent::LiveMeeting
            | AppEvent::OrgMessage(_)
            | AppEvent::CallHistory
            | AppEvent::Refresh
    )
}

impl AppShell {
    #[cfg(test)]
    pub(crate) fn switcher_open(&self) -> bool {
        self.switcher.is_some()
    }

    #[cfg(test)]
    pub(crate) fn settings_open(&self) -> bool {
        self.settings_dialog.is_some()
    }

    #[cfg(test)]
    pub(crate) fn sidebar(&self) -> &Entity<SidebarView> {
        &self.sidebar
    }

    #[cfg(test)]
    pub(crate) fn conversation(&self) -> &Entity<ConversationView> {
        &self.conversation
    }

    #[cfg(test)]
    pub(crate) fn set_update_status(&mut self, update: UpdateStatus, cx: &mut Context<Self>) {
        self.update = update;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn set_dial_people(
        &mut self,
        people: Vec<super::new_chat::Pick>,
        cx: &mut Context<Self>,
    ) {
        self.calls_page
            .update(cx, |page, cx| page.set_dial_people(people, cx));
    }

    fn focus_opened_quick_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let quick_view = self.state.read(cx).quick_view;
        if std::mem::replace(&mut self.shown_quick_view, quick_view) != quick_view
            && quick_view.is_some()
        {
            self.restore_focus(window, cx);
        }
    }

    fn leave_covering_page(&mut self, cx: &mut Context<Self>) {
        if covers_conversation(self.sidebar.read(cx).tab()) {
            self.show_selected_conversation(cx);
        }
    }

    /// Leaves a page that covers the conversation, such as Calendar.
    fn show_selected_conversation(&mut self, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let (selection, new_chat) = (state.selection.clone(), state.new_chat);
        let sidebar = self.sidebar.clone();
        cx.defer(move |cx| {
            sidebar.update(cx, |sidebar, cx| match selection {
                Some(Selection::Channel(_)) => sidebar.show_channels(cx),
                Some(Selection::Chat(_)) => sidebar.show_chats(cx),
                None if new_chat => sidebar.show_chats(cx),
                None => {}
            })
        });
    }

    pub fn new(
        state: Entity<AppState>,
        open_target: Option<OpenTarget>,
        startup: Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let shell_window = window.window_handle();
        state.update(cx, |state, _| state.url_dialog_window = Some(shell_window));
        let kept = cx.try_global::<KeptParts>().cloned();
        let reopened = kept.is_some();
        let kept_activity = kept.as_ref().and_then(|kept| {
            kept.activities
                .iter()
                .find(|(owner, _)| *owner == state)
                .map(|(_, activity)| activity.clone())
        });
        // A guest org shown for the first time in this run.
        let first_views = state.read(cx).call_media.is_none();
        let new_org = reopened && first_views;
        if first_views {
            let call_media = cx.new(|_| CallMedia);
            state.update(cx, |state, _| state.call_media = Some(call_media));
        }
        let activity = match kept_activity {
            Some(activity) => {
                activity.update(cx, |activity, _| activity.attach_main_window(window));
                activity
            }
            None => {
                let activity = cx.new(|cx| ActivityCenter::new(state.clone(), window, cx));
                if reopened {
                    cx.global_mut::<KeptParts>()
                        .activities
                        .push((state.clone(), activity.clone()));
                }
                activity
            }
        };
        if let Some(kept) = kept.as_ref().filter(|_| new_org && state.read(cx).shown) {
            kept.notifications.update(cx, |notifications, cx| {
                notifications.use_activity(activity.clone(), cx)
            });
        }
        let activity_panel = cx.new(|cx| ActivityPanel::new(state.clone(), activity.clone(), cx));
        let quick_pane = cx.new(|cx| QuickViewPane::new(state.clone(), activity.clone(), cx));
        let document_page = cx.new(|cx| DocumentPage::new(state.clone(), cx));
        let app_page = cx.new(|cx| AppPageView::new(state.clone(), cx));
        if state.read(cx).web_pages.is_some() || state.read(cx).mode.demo {
            state.update(cx, |state, _| state.shows_documents = true);
            cx.set_global(DocumentOpener(documents::open_link_in_app));
        }
        let manage_team_page = cx.new(|cx| ManageTeamPage::new(state.clone(), window, cx));
        let manage_channel_page = cx.new(|cx| ManageChannelPage::new(state.clone(), window, cx));
        let join_team_list = cx.new(|cx| JoinTeamList::new(state.clone(), window, cx));
        let join_team_page = cx.new(|cx| JoinTeamPage::new(state.clone(), window, cx));
        let search_page = cx.new(|cx| SearchPageView::new(state.clone(), cx));
        let organization_view = cx.new(|cx| OrganizationView::new(state.clone(), window, cx));
        let contacts_view = cx.new(|cx| ContactsView::new(state.clone(), window, cx));
        let all_teams_view = cx.new(|cx| AllTeamsView::new(state.clone(), window, cx));
        cx.subscribe_in(
            &search_page,
            window,
            |this, _, event: &SwitcherEvent, window, cx| this.on_search_event(event, window, cx),
        )
        .detach();
        let calls_page = cx.new(|cx| CallsPage::new(state.clone(), window, cx));
        let meet_page = cx.new(|cx| MeetPage::new(state.clone(), cx));
        let agents_panel = crate::agents::runs_handle(cx)
            .map(|runs| cx.new(|cx| crate::agents::AgentsPanel::new(runs, cx)));
        let agents_subscription = agents_panel.as_ref().map(|panel| {
            cx.subscribe(
                panel,
                |this, _, event: &crate::agents::AgentsPanelEvent, cx| {
                    let crate::agents::AgentsPanelEvent::Open {
                        conversation_id,
                        message_id,
                    } = event;
                    if !crate::agent_api::open_in_home_org(
                        &this.state,
                        conversation_id,
                        message_id,
                        cx,
                    ) {
                        this.open_message(conversation_id, message_id, cx);
                    }
                },
            )
        });
        let panel_subscriptions = [
            cx.subscribe_in(
                &activity_panel,
                window,
                |this, _, event: &ActivityPanelEvent, window, cx| match event {
                    ActivityPanelEvent::OpenSettings => this.state.update(cx, |state, cx| {
                        state.open_settings(SettingsSection::Notifications, cx)
                    }),
                    ActivityPanelEvent::OpenEvent { start, subjects } => {
                        app_calendar_state::calendar(&this.state, cx).update(cx, |calendar, cx| {
                            calendar.show_calendar_event(*start, subjects.clone(), cx)
                        });
                        this.sidebar
                            .update(cx, |sidebar, cx| sidebar.show_calendar(cx));
                    }
                    ActivityPanelEvent::Open {
                        conversation_id,
                        message_id,
                        link,
                    } => {
                        let recap = link.as_deref().and_then(RecapLink::parse);
                        if let Some(recap) = recap
                            && this.open_message(&recap.chat_id, "", cx)
                        {
                            this.state
                                .update(cx, |_, cx| cx.emit(AppEvent::OpenRecap(recap)));
                        } else if this.open_message(conversation_id, message_id, cx) {
                            this.conversation.update(cx, |conversation, cx| {
                                conversation.take_focus_for_message(
                                    conversation_id,
                                    message_id,
                                    window,
                                    cx,
                                )
                            });
                        } else if let Some(link) = link {
                            this.state
                                .update(cx, |state, cx| state.open_app_link(link, cx));
                        }
                    }
                },
            ),
            cx.subscribe_in(
                &quick_pane,
                window,
                |this, _, event: &QuickViewEvent, window, cx| {
                    let QuickViewEvent::Open {
                        conversation_id,
                        message_id,
                    } = event;
                    this.state
                        .update(cx, |state, cx| state.close_quick_view(cx));
                    let opened = this.open_message(
                        conversation_id,
                        message_id.as_deref().unwrap_or_default(),
                        cx,
                    );
                    // The chat can be open already, below the quick view.
                    if opened {
                        (this.conversation)
                            .update(cx, |conversation, cx| conversation.take_focus(window, cx));
                    }
                },
            ),
        ];
        let agent_subscription = crate::agents::runs_handle(cx).map(|runs| {
            cx.subscribe_in(
                &runs,
                window,
                |this, _, event: &AgentRunsEvent, window, cx| match event {
                    _ if !this.state.read(cx).shown => {}
                    AgentRunsEvent::StartRequested(request) => {
                        this.open_agent_dialog(request.clone(), window, cx)
                    }
                    AgentRunsEvent::OpenSettings => {
                        this.open_settings(SettingsSection::Agents, window, cx)
                    }
                    AgentRunsEvent::Finished(_) => {}
                },
            )
        });
        let sidebar =
            cx.new(|cx| SidebarView::new(state.clone(), activity_panel, agents_panel, cx));
        let sidebar_subscription = cx.subscribe_in(
            &sidebar,
            window,
            |this, _, event: &SidebarEvent, window, cx| match event {
                SidebarEvent::RestoreFocus => this.restore_focus(window, cx),
                SidebarEvent::FocusConversation => this
                    .conversation
                    .update(cx, |conversation, cx| conversation.take_focus(window, cx)),
                SidebarEvent::TabChanged => {
                    this.note_activity_entry(cx);
                    this.close_rail_flyout(window, cx);
                    this.save_view_soon(cx);
                    this.note_place_soon(cx);
                    this.restored_tab_unseen = false;
                    // A restored calendar gets the keys while the start screen still covers it.
                    if this.sidebar.read(cx).tab() == SidebarTab::Calendar
                        && (this.splash.covers_window()
                            || !(in_open_popover(window) || this.covers_calendar(window, cx)))
                    {
                        this.restore_focus(window, cx);
                    }
                    cx.notify();
                }
                SidebarEvent::NewChannelPost => {
                    this.state
                        .update(cx, |state, cx| state.close_manage_channel(cx));
                    this.conversation.update(cx, |conversation, cx| {
                        conversation.start_channel_post(window, cx)
                    })
                }
            },
        );
        let calendar = cx.new(|cx| CalendarView::new(state.clone(), cx));
        let calendar_state = app_calendar_state::calendar(&state, cx);
        cx.subscribe_in(
            &calendar_state,
            window,
            |this, _, _: &app_calendar_state::OpenEventCard, window, cx| {
                this.open_calendar_event_peek(window, cx)
            },
        )
        .detach();
        let rail = cx.new(|cx| RailView::new(state.clone(), activity.clone(), sidebar.clone(), cx));
        cx.subscribe_in(&rail, window, |this, _, _: &EntryPicked, window, cx| {
            this.close_rail_flyout(window, cx)
        })
        .detach();
        let rail_flyout_focus = cx.focus_handle();
        cx.on_focus_out(&rail_flyout_focus, window, |_, _, window, cx| {
            // After the frame that is being drawn, which would ignore the change.
            cx.defer_in(window, Self::close_rail_flyout_without_keyboard)
        })
        .detach();
        let conversation = cx.new(|cx| ConversationView::new(state.clone(), window, cx));
        let subscription =
            cx.subscribe_in(&state, window, |this, _, event: &AppEvent, window, cx| {
                if matches!(event, AppEvent::Sidebar | AppEvent::Status) {
                    this.apply_open_target(cx);
                }
                if matches!(event, AppEvent::Status) {
                    this.enter_restored_tab(window, cx);
                }
                if matches!(event, AppEvent::Sidebar) {
                    this.focus_opened_quick_view(window, cx);
                }
                if matches!(event, AppEvent::Selection) {
                    this.drop_outdated_open_request(cx);
                    this.drop_message_of_left_chat(cx);
                    this.save_view_soon(cx);
                    this.reopen_restored_thread(window, cx);
                    // After the thread of the last run is queued to reopen: one place, with it.
                    this.note_place_soon(cx);
                }
                if matches!(event, AppEvent::ShowConversation) {
                    this.leave_covering_page(cx);
                }
                if matches!(event, AppEvent::Calendar(CalendarRequest::Open)) {
                    this.sidebar.update(cx, |sidebar, cx| {
                        // Opening the tab asks for this again.
                        if sidebar.tab() == SidebarTab::Calendar {
                            sidebar.close_covering_pages(cx);
                        } else {
                            sidebar.show_calendar(cx);
                        }
                    });
                }
                if matches!(event, AppEvent::Forward) {
                    this.open_forward_dialog(window, cx);
                }
                if let AppEvent::MediaViewer {
                    window: target,
                    video,
                } = event
                {
                    this.open_lightbox(*target, *video, window, cx);
                }
                if matches!(event, AppEvent::StatusMessage) {
                    this.open_status_dialog(window, cx);
                }
                if let AppEvent::Settings(section) = event {
                    this.open_settings(*section, window, cx);
                }
                if matches!(event, AppEvent::Profile) {
                    this.open_profile_card(window, cx);
                }
                if matches!(event, AppEvent::Citation) {
                    this.open_citation_card(window, cx);
                }
                if shell_event(event) {
                    cx.notify();
                }
            });
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        // The tray, notifications and calls outlive a main window closed into the tray.
        let (notifications, call_windows) = match kept {
            Some(kept) => {
                kept.notifications.update(cx, |notifications, _| {
                    notifications.attach_main_window(window)
                });
                kept.call_windows.update(cx, |call_windows, _| {
                    call_windows.attach_main_window(window)
                });
                (kept.notifications, kept.call_windows)
            }
            None => {
                let notifications = cx
                    .new(|cx| NotificationCenter::new(state.clone(), activity.clone(), window, cx));
                let call_windows = cx.new(|cx| CallWindows::new(state.clone(), window, cx));
                // Once the notification center listens: reminders that came due while the app
                // was closed show now, the others wait for their time.
                state.update(cx, |state, cx| state.arm_reminders(cx));
                cx.set_global(KeptParts {
                    activities: vec![(state.clone(), activity.clone())],
                    notifications: notifications.clone(),
                    call_windows: call_windows.clone(),
                });
                (notifications, call_windows)
            }
        };
        let in_app_notifications = {
            let center = notifications.clone();
            cx.new(|cx| InAppNotifications::new(center, cx))
        };
        let page_news = cx.new(|cx| PageNewsView::new(state.clone(), cx));
        let user_input = cx.global::<UserInputHandle>().0.clone();
        let escape_observation = cx.observe_keystrokes(|this, event, window, cx| {
            this.user_input.touch();
            if event.keystroke.key == "escape" && event.action.is_none() {
                // The page takes Escape itself while it has the keyboard; this covers the frame.
                this.state
                    .update(cx, |state, cx| state.close_url_dialog(cx));
                let covered_by_apps = this.rail_flyout;
                this.close_rail_flyout(window, cx);
                this.state
                    .update(cx, |state, cx| state.escape_call_fullscreen(cx));
                if !covered_by_apps && !this.covers_calendar(window, cx) {
                    this.state.update(cx, |state, cx| {
                        state.close_organization(cx);
                        state.close_contacts(cx);
                        state.close_all_teams(cx);
                    });
                }
            }
        });
        let appearance_observation = cx.observe_window_appearance(window, |_, window, cx| {
            crate::active_appearance::system_appearance_changed(window.appearance(), cx);
        });
        let activation_observation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.state.update(cx, |state, cx| {
                    state.refresh_calendar(cx);
                    state.refresh_requested_presence(cx);
                });
                this.restore_waiting_view(window, cx);
                this.enter_restored_tab(window, cx);
            } else {
                this.state
                    .update(cx, |state, cx| state.release_push_to_talk(cx));
            }
        });
        // Start one background presence timer owned by AppState so polling continues while
        // minimized or closed to the tray on Linux/macOS without accumulating timers on reopen.
        state.update(cx, |state, cx| state.ensure_presence_refresh_timer(cx));
        let shell_for_close = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            shell_for_close
                .update(cx, |shell, cx| shell.may_close(window, cx))
                .unwrap_or(true)
        });
        // Cold start (ADR 0031): no account context and no existing Work browser profile yet,
        // so ask for an email before any browser/backend starts.
        let email_prompt = state
            .read(cx)
            .mode
            .needs_email_prompt
            .then(|| cx.new(|cx| ColdStartEmailPrompt::new(state.clone(), window, cx)));
        let mut shell = AppShell {
            meeting_banner: cx.new(|cx| meeting_banner::MeetingBanner::new(state.clone(), cx)),
            state,
            rail,
            rail_flyout: false,
            rail_flyout_focus,
            focus_before_rail: None,
            rail_flyout_at_press: false,
            sidebar,
            calendar,
            quick_pane,
            document_page,
            app_page,
            manage_team_page,
            manage_channel_page,
            join_team_list,
            join_team_page,
            search_page,
            organization_view,
            contacts_view,
            all_teams_view,
            calls_page,
            meet_page,
            calendar_shown: false,
            list_shown: false,
            document_shown: false,
            app_page_shown: false,
            calls_shown: false,
            meet_shown: false,
            organization_shown: false,
            contacts_shown: false,
            all_teams_shown: false,
            shown_quick_view: None,
            conversation,
            switcher: None,
            notifications,
            in_app_notifications,
            page_news,
            _call_windows: call_windows,
            forward_dialog: None,
            lightbox: None,
            focus_before_overlay: None,
            focus_before_click: None,
            status_dialog: None,
            calendar_event_peek: None,
            shortcuts_dialog: None,
            agent_dialog: None,
            settings_dialog: None,
            profile_card: None,
            citation_card: None,
            focus_handle,
            open_target,
            message_to_open: None,
            open_request: None,
            restored_view: None,
            list_drag: None,
            noted_view: None,
            _save_view: None,
            history: NavHistory::default(),
            stepping: false,
            nav_menu: None,
            place_queued: false,
            activity_entered_with: None,
            starting_hidden: false,
            restored_tab_unseen: false,
            update: UpdateStatus::UpToDate,
            splash: Splash::default(),
            email_prompt,
            toasts: NoticeToasts::default(),
            user_input,
            _subscription: subscription,
            _panel_subscriptions: panel_subscriptions,
            _sidebar_subscription: sidebar_subscription,
            _agents_subscription: agents_subscription,
            _agent_subscription: agent_subscription,
            _escape_observation: escape_observation,
            _activation_observation: activation_observation,
            _appearance_observation: appearance_observation,
        };
        shell.starting_hidden = !reopened
            && shell
                .notifications
                .read(cx)
                .startup()
                .starts_hidden(startup.launched_by_autostart);
        if !reopened && shell.open_target.is_none() && !shell.state.read(cx).start_on_channels {
            cx.set_global(LastViewWaits);
        }
        shell.restore_waiting_view(window, cx);
        if new_org && shell.open_target.is_none() && shell.state.read(cx).selection.is_none() {
            shell.restore_last_view(window, cx);
        }
        shell.apply_open_target(cx);
        // A shutdown or log-off may end the app without a quit, so a change is saved soon after it.
        // The conversation tells when a thread opens, the sidebar when the tab changes.
        let (conversation, sidebar) = (shell.conversation.clone(), shell.sidebar.clone());
        cx.observe(&conversation, |this, _, cx| {
            this.save_view_soon(cx);
            this.note_place_soon(cx);
        })
        .detach();
        cx.observe(&sidebar, |this, _, cx| {
            this.drop_outdated_open_request(cx);
            this.save_view_soon(cx);
            this.note_place_soon(cx);
        })
        .detach();
        // Calls ring on the home org: a shell of another org shows them too. The banner changes
        // with the pending calls and with whether a call is in progress (answering ends it).
        let quiet_calls = |center: &NotificationCenter, cx: &App| {
            let rings: Vec<u64> = center
                .quiet_rings(cx)
                .iter()
                .map(|entry| entry.ring.ring_id)
                .collect();
            (rings, center.answering_ends_call(cx))
        };
        let mut shown_calls = quiet_calls(shell.notifications.read(cx), cx);
        cx.observe(&shell.notifications, move |_, center, cx| {
            let now = quiet_calls(center.read(cx), cx);
            if now != shown_calls {
                shown_calls = now;
                cx.notify();
            }
        })
        .detach();
        // The window can close into the tray long before the app quits.
        cx.on_app_quit(|this, cx| {
            this.save_last_view(cx);
            async {}
        })
        .detach();
        cx.on_release(|this, cx| this.save_last_view(cx)).detach();
        shell
            .state
            .update(cx, |state, cx| state.refresh_connection_banner(cx));
        if shell.state.read(cx).mode.demo && std::env::var_os(DEMO_UPDATE_VARIABLE).is_some() {
            shell.update = UpdateStatus::Ready;
        }
        let Startup {
            switcher_query,
            composer_text,
            reply_to_last,
            launched_by_autostart: _,
        } = startup;
        if shell.starting_hidden {
            cx.defer_in(window, |this, window, cx| {
                this.notifications.update(cx, |notifications, cx| {
                    notifications.start_in_background(window, cx)
                });
                this.starting_hidden = false;
            });
        }
        if let Some(query) = switcher_query {
            shell.toggle_switcher(&query, Goal::AllResults, window, cx);
        }
        if composer_text.is_some() || reply_to_last {
            cx.defer_in(window, move |this, window, cx| {
                this.conversation.update(cx, |conversation, cx| {
                    if reply_to_last {
                        conversation.reply_to_latest_from_others(window, cx);
                    }
                    if let Some(text) = composer_text {
                        conversation.set_composer_text(&text, window, cx);
                    }
                });
            });
        }
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(updater::POLL_INTERVAL).await;
                if this
                    .update_in(cx, |this, window, cx| this.poll_update(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        // Linux asks before downloading (`linux_update`); Windows downloads quietly.
        #[cfg(windows)]
        if let Some(running_tag) = app_base::version::release_tag()
            && !updater::updates_disabled()
            && !new_org
        {
            watch_releases(running_tag, cx);
        }
        shell
    }

    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "macos")),
        allow(dead_code)
    )]
    fn poll_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state.read(cx).shown {
            return;
        }
        cx.set_global(crate::command_control::ShownShell(cx.weak_entity()));
        if matches!(
            self.update,
            UpdateStatus::Failed(_) | UpdateStatus::Installing
        ) {
            return;
        }
        if updater::swap_forbidden() {
            return;
        }
        let include_prereleases = crate::linux_update::nightly(cx);
        let running_tag = app_base::version::release_tag();
        if !include_prereleases {
            crate::linux_update::clear_staged_prerelease();
        }
        let Some(paths) = updater::current_paths() else {
            return;
        };
        if self.update == UpdateStatus::UpToDate {
            if !updater::check(&paths)
                || crate::linux_update::discard_unallowed_staged(cx)
                || running_tag.is_some_and(|tag| {
                    app_base::release_feed::staged_update(&paths, tag, include_prereleases)
                        .is_none()
                })
            {
                return;
            }
            self.update = UpdateStatus::Ready;
            let update_exe = paths.update_exe.clone();
            cx.background_spawn(async move { updater::prescan(&update_exe) })
                .detach();
            cx.notify();
            return;
        }
        if self.update != UpdateStatus::Ready {
            return;
        }
        let demo_ready =
            self.state.read(cx).mode.demo && std::env::var_os(DEMO_UPDATE_VARIABLE).is_some();
        if !demo_ready
            && (!paths.update_exe.exists()
                || !paths.version_file.exists()
                || crate::linux_update::discard_unallowed_staged(cx)
                || running_tag.is_some_and(|tag| {
                    app_base::release_feed::staged_update(&paths, tag, include_prereleases)
                        .is_none()
                }))
        {
            self.update = UpdateStatus::UpToDate;
            cx.notify();
            return;
        }
        let idle = updater::is_idle(IdleInputs {
            window_active: window.is_window_active() || cx.active_window().is_some(),
            unsent_message: any_unsent_message(cx)
                || self.state.read(cx).document.is_some()
                || self.state.read(cx).app_page.is_some(),
            in_call: crate::loaded_accounts::call_holder(cx).is_some(),
        });
        // On Linux and macOS only the user restarts: the update dialog or the title bar button.
        if idle && cfg!(windows) {
            self.restart_into_update(cx);
        }
    }

    fn sync_shown(
        &mut self,
        calendar_open: bool,
        calls_open: bool,
        conversation_covered: bool,
        quick_view_covered: bool,
        calendar_covered: bool,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |state, _| {
            state.conversation_covered = conversation_covered
        });
        self.conversation.update(cx, |conversation, cx| {
            conversation.set_covered(conversation_covered, cx)
        });
        self.quick_pane.update(cx, |pane, cx| {
            pane.set_covered(quick_view_covered, cx);
        });
        self.calendar.update(cx, |calendar, cx| {
            calendar.set_covered(calendar_covered, cx);
        });
        if self.calendar_shown != calendar_open {
            self.calendar_shown = calendar_open;
            self.calendar
                .update(cx, |calendar, cx| calendar.set_shown(calendar_open, cx));
        }
        if self.calls_shown != calls_open {
            self.calls_shown = calls_open;
            self.calls_page
                .update(cx, |page, cx| page.set_shown(calls_open, cx));
        }
    }

    pub(crate) fn update_status(&self) -> &UpdateStatus {
        &self.update
    }

    pub(crate) fn restart_into_update(&mut self, cx: &mut Context<Self>) {
        if self.update == UpdateStatus::Installing
            || crate::loaded_accounts::call_holder(cx).is_some()
        {
            return;
        }
        let Some(paths) = updater::current_paths() else {
            return;
        };
        let demo_ready =
            self.state.read(cx).mode.demo && std::env::var_os(DEMO_UPDATE_VARIABLE).is_some();
        let include_prereleases = crate::linux_update::nightly(cx);
        let running_tag = app_base::version::release_tag();
        if !demo_ready
            && (updater::swap_forbidden()
                || !paths.update_exe.exists()
                || !paths.version_file.exists()
                || crate::linux_update::discard_unallowed_staged(cx)
                || running_tag.is_some_and(|tag| {
                    app_base::release_feed::staged_update(&paths, tag, include_prereleases)
                        .is_none()
                }))
        {
            self.update = UpdateStatus::UpToDate;
            cx.notify();
            return;
        }
        self.update = UpdateStatus::Installing;
        cx.notify();
        let open_link = self
            .state
            .read(cx)
            .pending_link_to_keep()
            .map(str::to_owned);
        let may_restart = crate::linux_update::ask_before_restart(cx);
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    if demo_ready {
                        updater::install_and_relaunch(&paths, open_link.as_deref(), || {
                            may_restart().then_some(())
                        })
                    } else {
                        app_base::release_feed::install_allowed_staged(
                            &paths,
                            running_tag,
                            include_prereleases,
                            open_link.as_deref(),
                            may_restart,
                        )
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(true) => cx.quit(),
                    Ok(false) => this.update = UpdateStatus::UpToDate,
                    Err(message) => this.update = UpdateStatus::Failed(message),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_last_view(&self, cx: &App) {
        if let Some(view) = self.current_view(cx) {
            reopen_view::save(&self.state.read(cx).store, &view);
        }
    }

    fn save_view_soon(&mut self, cx: &mut Context<Self>) {
        let view = self.current_view(cx);
        if view.is_none() || view == self.noted_view {
            return;
        }
        self.noted_view = view;
        self._save_view = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_VIEW_DELAY).await;
            this.update(cx, |this, cx| this.save_last_view(cx)).ok();
        }));
    }

    fn current_view(&self, cx: &App) -> Option<LastView> {
        // The user never saw this window; the view of the last run still counts.
        if cx.has_global::<LastViewWaits>() {
            return None;
        }
        let state = self.state.read(cx);
        let tab = self.sidebar.read(cx).tab();
        let view = match (&state.selection, &self.restored_view) {
            // Nothing was opened behind a restored calendar or calls page. Other tabs show the
            // conversation, so there the chat the user did not open must not come back.
            (None, Some(restored)) if covers_conversation(tab) => LastView {
                tab: tab.key().to_owned(),
                ..restored.clone()
            },
            (selection, _) => LastView::new(
                tab.key(),
                selection.as_ref(),
                self.conversation.read(cx).open_thread_root(),
            ),
        };
        Some(view)
    }

    /// A start hidden in the tray waits until the user opens the window: a restored chat or the
    /// activity list would count as seen before that.
    fn restore_waiting_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.starting_hidden || !cx.has_global::<LastViewWaits>() {
            return;
        }
        cx.remove_global::<LastViewWaits>();
        // A notification may have opened a conversation meanwhile.
        if self.state.read(cx).selection.is_none() {
            self.restore_last_view(window, cx);
            let restored = self.shown_view(cx);
            if let Some(request) = &mut self.open_request {
                request.asked_from = restored;
            }
        }
    }

    /// The first conversation opened after the start: the one of the last run gets its thread
    /// back, also when the user returns to it from a restored calendar or calls page.
    fn reopen_restored_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(opened) = self.state.read(cx).selection.clone() else {
            return;
        };
        let Some(view) = self.restored_view.take() else {
            return;
        };
        let Some(root_id) = view.thread_root_id else {
            return;
        };
        if view.conversation_id.as_deref() != Some(opened.conversation_id()) {
            return;
        }
        // The conversation opens the channel when the selection event reaches it.
        cx.defer_in(window, move |this, window, cx| {
            this.conversation.update(cx, |conversation, cx| {
                conversation.restore_thread(opened.conversation_id(), &root_id, window, cx)
            })
        });
    }

    /// Opens what the last run showed. A chat or channel that is gone leaves the default start.
    fn restore_last_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let Some(view) = reopen_view::load(&state.store) else {
            return;
        };
        let selection = view
            .conversation_id
            .as_deref()
            .and_then(|id| crate::app_state::selection_for(&state.sidebar, id));
        let Some(tab) = SidebarTab::from_key(&view.tab)
            .filter(|tab| self.sidebar.read(cx).tab_available(*tab, cx))
        else {
            return;
        };
        if selection.is_none() && matches!(tab, SidebarTab::Chats | SidebarTab::Channels) {
            return;
        }
        // These pages cover the conversation: opening it behind them would mark it read unseen.
        let covered = covers_conversation(tab);
        let hidden = selection.as_ref().filter(|_| covered);
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.restore_tab(tab, hidden, cx));
        self.restored_tab_unseen = true;
        self.restored_view = selection.is_some().then_some(view);
        if let Some(selection) = selection.filter(|_| !covered) {
            self.state
                .update(cx, |state, cx| state.select(selection, cx));
        }
        self.enter_restored_tab(window, cx);
    }

    /// Marking activity seen and reading the call list wait until the user sees the tab, so a
    /// start hidden in the tray leaves new activity unseen.
    fn enter_restored_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.restored_tab_unseen {
            return;
        }
        let state = self.state.read(cx);
        let ready = match self.sidebar.read(cx).tab() {
            // Loads its range once the session is up.
            SidebarTab::Calendar => true,
            SidebarTab::Calls => {
                window.is_window_active() && (state.engine.is_some() || state.mode.demo)
            }
            _ => window.is_window_active(),
        };
        if ready {
            self.restored_tab_unseen = false;
            self.sidebar.update(cx, |sidebar, cx| sidebar.enter_tab(cx));
        }
    }

    /// Opens `target` once this org's chat list knows it.
    pub(crate) fn open_later(&mut self, target: OpenTarget, cx: &mut Context<Self>) {
        self.open_request = None;
        self.message_to_open = None;
        self.open_target = Some(target);
        self.apply_open_target(cx);
    }

    /// Opens what a second process asked for, also a cached chat missing from the list. One that is not synced yet gets
    /// `LINK_WAIT`.
    pub(crate) fn open_requested(&mut self, target: OpenTarget, cx: &mut Context<Self>) {
        // An older link that still waits for its chat must not replace this one later.
        self.state
            .update(cx, |state, _| state.forget_pending_link());
        if let OpenTarget::Conversation(id) = &target {
            let state = self.state.read(cx);
            if let Some(selection) = selection_for_or_store(&state.sidebar, &state.store, id) {
                self.show_open_target(selection, cx);
                return;
            }
        }
        self.open_later(target, cx);
        if self.open_target.is_some() {
            self.open_request = Some(OpenRequest {
                asked_from: self.shown_view(cx),
                _limit: cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(LINK_WAIT).await;
                    this.update(cx, |this, cx| this.give_up_open_request(cx))
                        .ok();
                }),
            });
        }
    }

    fn give_up_open_request(&mut self, cx: &mut Context<Self>) {
        if self.drop_open_request() {
            self.state.update(cx, |state, cx| {
                state.raise_notice(
                    tr("conversation.notice.chat_or_channel_not_found"),
                    None,
                    cx,
                )
            });
        }
    }

    /// Stops waiting for what a second process asked for. The target of the start keeps waiting.
    pub(crate) fn drop_open_request(&mut self) -> bool {
        let waited = self.open_request.take().is_some();
        if waited {
            self.open_target = None;
        }
        waited
    }

    fn shown_view(&self, cx: &App) -> ShownView {
        ShownView {
            selection: self.state.read(cx).selection.clone(),
            covered: self.conversation_covered(cx),
        }
    }

    /// The user opened something else since the second process asked, or is about to join a meeting.
    fn open_request_is_outdated(&self, cx: &App) -> bool {
        self.open_request.as_ref().is_some_and(|request| {
            self.state.read(cx).prejoin.is_some() || self.shown_view(cx) != request.asked_from
        })
    }

    /// At once, so the way back to the first view does not make the request count again.
    fn drop_outdated_open_request(&mut self, cx: &App) {
        if self.open_request_is_outdated(cx) {
            self.drop_open_request();
        }
    }

    fn show_open_target(&mut self, selection: Selection, cx: &mut Context<Self>) {
        self.open_target = None;
        self.open_request = None;
        self.state
            .update(cx, |state, cx| state.select(selection, cx));
        if covers_conversation(self.sidebar.read(cx).tab()) {
            self.show_selected_conversation(cx);
        }
    }

    /// Opens the message a notification stands for, also in a chat that is missing from the list.
    fn show_requested_message(
        &mut self,
        conversation_id: &str,
        message_id: String,
        cx: &mut Context<Self>,
    ) {
        let state = self.state.read(cx);
        let Some(selection) = selection_for_or_store(&state.sidebar, &state.store, conversation_id)
        else {
            return;
        };
        let connected = state.engine.is_some() || state.mode.demo;
        self.show_open_target(selection.clone(), cx);
        if connected {
            self.state.update(cx, |state, cx| {
                state.open_message(selection, message_id, cx)
            });
        } else if !message_id.is_empty() {
            self.message_to_open = Some((selection, message_id));
        }
    }

    /// An org that is only just being opened cannot load the message yet: its chat shows meanwhile.
    fn open_waiting_message(&mut self, cx: &mut Context<Self>) {
        if self.message_to_open.is_none() || self.state.read(cx).engine.is_none() {
            return;
        }
        let Some((selection, message_id)) = self.message_to_open.take() else {
            return;
        };
        // The user may have opened something else since.
        if self.searchable_conversation(cx).as_ref() == Some(&selection) {
            self.state.update(cx, |state, cx| {
                state.open_message(selection, message_id, cx)
            });
        }
    }

    /// The user opened another chat or New chat: coming back to this one later is no wish for the
    /// message.
    fn drop_message_of_left_chat(&mut self, cx: &App) {
        let state = self.state.read(cx);
        self.message_to_open
            .take_if(|(waiting, _)| state.new_chat || state.selection.as_ref() != Some(waiting));
    }

    /// The user left this org: opening the message now would bring its window back.
    pub(crate) fn drop_message_to_open(&mut self) {
        self.message_to_open = None;
        self.open_target
            .take_if(|target| matches!(target, OpenTarget::Message { .. }));
    }

    pub(crate) fn take_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    fn apply_open_target(&mut self, cx: &mut Context<Self>) {
        self.state
            .update(cx, |state, cx| state.open_pending_link(cx));
        self.open_waiting_message(cx);
        let Some(target) = &self.open_target else {
            return;
        };
        if let OpenTarget::Message {
            conversation_id,
            message_id,
        } = target
        {
            let (conversation_id, message_id) = (conversation_id.clone(), message_id.clone());
            self.show_requested_message(&conversation_id, message_id, cx);
            return;
        }
        if *target == OpenTarget::Activity {
            self.drop_open_request();
            self.open_target = None;
            self.sidebar
                .update(cx, |sidebar, cx| sidebar.show_activity(cx));
            return;
        }
        let sidebar = &self.state.read(cx).sidebar;
        let selection = match target {
            OpenTarget::Activity => None,
            OpenTarget::Chat(index) => sidebar
                .chats
                .get(*index)
                .map(|chat| Selection::Chat(chat.id.clone())),
            OpenTarget::Channel(index) => sidebar
                .teams
                .iter()
                .flat_map(|team| team.channels.iter())
                .nth(*index)
                .map(|channel| Selection::Channel(channel.id.clone())),
            OpenTarget::Conversation(id)
            | OpenTarget::Message {
                conversation_id: id,
                ..
            } => crate::app_state::selection_for(sidebar, id),
        };
        let Some(selection) = selection else {
            return;
        };
        if self.open_request_is_outdated(cx) {
            self.drop_open_request();
        } else {
            self.show_open_target(selection, cx);
        }
    }

    /// A page or a new chat is open in place of the selected conversation.
    fn conversation_covered(&self, cx: &App) -> bool {
        covers_conversation(self.sidebar.read(cx).tab()) || self.transient_open(cx)
    }

    /// The conversation on screen that "Find in this chat" can search.
    fn searchable_conversation(&self, cx: &App) -> Option<Selection> {
        let selection = self.state.read(cx).selection.clone();
        selection.filter(|_| !self.conversation_covered(cx))
    }

    /// The search field of the title bar, with the text of the results on screen.
    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.state.read(cx).search_page.as_ref();
        let query = page.map_or_else(String::new, |page| page.query.clone());
        self.toggle_switcher(&query, Goal::AllResults, window, cx);
    }

    fn toggle_switcher(
        &mut self,
        initial_query: &str,
        goal: Goal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.switcher.take().is_some() {
            self.give_back_focus(window, cx);
            cx.notify();
            return;
        }
        self.remember_focus(window, cx);
        self.close_lightbox(window, cx);
        let candidates = candidates_from(self.state.read(cx));
        let open_conversation = self.searchable_conversation(cx);
        let app = self.state.clone();
        let switcher = cx.new(|cx| {
            Switcher::new(
                app,
                candidates,
                initial_query,
                open_conversation,
                goal,
                window,
                cx,
            )
        });
        cx.subscribe_in(
            &switcher,
            window,
            |this, _, event: &SwitcherEvent, window, cx| this.on_search_event(event, window, cx),
        )
        .detach();
        self.switcher = Some(switcher);
        cx.notify();
    }

    /// What a pick in the search field or on the results page opens.
    fn on_search_event(
        &mut self,
        event: &SwitcherEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SwitcherEvent::Pick(selection) => {
                let selection = selection.clone();
                self.state
                    .update(cx, |state, cx| state.select(selection, cx));
            }
            SwitcherEvent::PickMessage(jump) => {
                self.state
                    .update(cx, |state, cx| state.jump_to(jump.clone(), cx));
            }
            SwitcherEvent::PickPerson { user_id } => {
                let user_id = user_id.clone();
                self.state
                    .update(cx, |state, cx| state.open_chat_with(&user_id, cx));
            }
            SwitcherEvent::ShowResults { query, tab } => {
                self.state
                    .update(cx, |state, cx| state.open_search_page(query, *tab, cx));
            }
            SwitcherEvent::ShowMessagesFrom { user_id, name } => {
                self.state
                    .update(cx, |state, cx| state.open_messages_from(user_id, name, cx));
            }
            SwitcherEvent::OpenLink(link) => {
                let browser = crate::external_browser::load(&self.state.read(cx).store);
                crate::external_browser::open_url_for_browser(cx, &browser, link);
            }
            SwitcherEvent::OpenMeeting { start, subject } => {
                let subjects = vec![subject.clone()];
                app_calendar_state::calendar(&self.state, cx).update(cx, |calendar, cx| {
                    calendar.show_calendar_event(*start, subjects, cx)
                });
                self.state
                    .update(cx, |state, cx| state.close_search_page(cx));
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.show_calendar(cx));
            }
            SwitcherEvent::FindInConversation | SwitcherEvent::Close => {}
        }
        let opens_conversation = matches!(
            event,
            SwitcherEvent::Pick(_)
                | SwitcherEvent::PickMessage(_)
                | SwitcherEvent::PickPerson { .. }
        );
        // Picking the conversation that is selected already changes nothing that would do it.
        if opens_conversation && covers_conversation(self.sidebar.read(cx).tab()) {
            self.show_selected_conversation(cx);
        }
        self.switcher = None;
        match event {
            SwitcherEvent::Close => self.give_back_focus(window, cx),
            _ => self.restore_focus(window, cx),
        }
        if matches!(event, SwitcherEvent::FindInConversation) {
            self.conversation
                .update(cx, |conversation, cx| conversation.open_find(window, cx));
        }
        cx.notify();
    }

    fn open_message(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let state = self.state.read(cx);
        let selection = selection_for_or_store(&state.sidebar, &state.store, conversation_id);
        let Some(selection) = selection else {
            return false;
        };
        let message_id = message_id.to_owned();
        self.state.update(cx, |state, cx| {
            state.open_message(selection, message_id, cx)
        });
        true
    }

    fn open_status_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self
            .state
            .update(cx, |state, _| state.take_status_message_request())
        {
            return;
        }
        self.remember_focus(window, cx);
        self.close_lightbox(window, cx);
        self.switcher = None;
        let app = self.state.clone();
        let dialog = cx.new(|cx| StatusMessageDialog::new(app, window, cx));
        cx.subscribe_in(
            &dialog,
            window,
            |this, _, _: &StatusMessageDialogEvent, window, cx| {
                this.status_dialog = None;
                this.give_back_focus(window, cx);
                cx.notify();
            },
        )
        .detach();
        self.status_dialog = Some(dialog);
        cx.notify();
    }

    fn open_calendar_event_peek(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(event) = app_calendar_state::calendar(&self.state, cx)
            .update(cx, |calendar, _| {
                calendar.take_calendar_event_peek_request()
            })
        else {
            return;
        };
        self.remember_focus(window, cx);
        self.switcher = None;
        let app = self.state.clone();
        let peek = cx.new(|cx| EventPeek::new(app, event, window, cx));
        cx.subscribe_in(
            &peek,
            window,
            |this, peek, event: &EventPeekEvent, window, cx| {
                this.calendar_event_peek = None;
                this.leave_overlay(&peek.focus_handle(cx), window, cx);
                if matches!(event, EventPeekEvent::BreakoutRooms) {
                    let meeting = peek.read(cx).event().clone();
                    open_planned_rooms(&this.state, meeting, window, cx);
                }
                cx.notify();
            },
        )
        .detach();
        self.calendar_event_peek = Some(peek);
        cx.notify();
    }

    fn open_agent_dialog(
        &mut self,
        request: StartRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(runs) = crate::agents::runs_handle(cx) else {
            return;
        };
        let settings = runs.read(cx).settings();
        let Some(action) = settings
            .actions
            .iter()
            .find(|action| action.id == request.action_id)
            .cloned()
        else {
            return;
        };
        let agent_name = settings
            .agents
            .iter()
            .find(|agent| agent.id == action.agent_id)
            .map(|agent| agent.name.clone())
            .unwrap_or_default();
        self.remember_focus(window, cx);
        self.switcher = None;
        // The `teams` command can ask while the settings are open; they would cover the dialog.
        self.settings_dialog = None;
        let app = self.state.clone();
        let dialog = cx.new(|cx| StartDialog::new(app, request, action, &agent_name, window, cx));
        cx.subscribe_in(
            &dialog,
            window,
            |this, _, _: &StartDialogEvent, window, cx| {
                this.agent_dialog = None;
                this.give_back_focus(window, cx);
                cx.notify();
            },
        )
        .detach();
        self.agent_dialog = Some(dialog);
        cx.notify();
    }

    fn open_settings(
        &mut self,
        section: SettingsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = &self.settings_dialog {
            dialog.update(cx, |dialog, cx| dialog.show(section, window, cx));
            return;
        }
        self.remember_focus(window, cx);
        self.close_lightbox(window, cx);
        self.switcher = None;
        let (app, center) = (self.state.clone(), self.notifications.clone());
        let dialog = cx.new(|cx| SettingsDialog::new(app, center, section, window, cx));
        cx.subscribe_in(
            &dialog,
            window,
            |this, _, _: &SettingsDialogEvent, window, cx| {
                this.settings_dialog = None;
                this.give_back_focus(window, cx);
                cx.notify();
            },
        )
        .detach();
        self.settings_dialog = Some(dialog);
        cx.notify();
    }

    fn close_shortcuts_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.shortcuts_dialog.take() else {
            return;
        };
        // They can open over another dialog, which keeps the keyboard then.
        let previous = dialog.read(cx).previous_focus();
        match previous.filter(|_| self.has_overlay(cx)) {
            Some(previous) => window.focus(&previous, cx),
            None => self.give_back_focus(window, cx),
        }
        cx.notify();
    }

    fn toggle_shortcuts_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shortcuts_dialog.is_some() {
            self.close_shortcuts_dialog(window, cx);
            return;
        }
        self.remember_focus(window, cx);
        self.close_lightbox(window, cx);
        self.switcher = None;
        let dialog = cx.new(|cx| ShortcutsDialog::new(window, cx));
        cx.subscribe_in(
            &dialog,
            window,
            |this, _, _: &ShortcutsDialogEvent, window, cx| {
                this.close_shortcuts_dialog(window, cx);
            },
        )
        .detach();
        self.shortcuts_dialog = Some(dialog);
        cx.notify();
    }

    fn open_profile_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self
            .state
            .update(cx, |state, _| state.take_profile_request())
        else {
            return;
        };
        self.remember_focus(window, cx);
        self.close_lightbox(window, cx);
        self.citation_card = None;
        if let Some(card) = &self.profile_card {
            card.update(cx, |card, cx| {
                card.move_to(request.user_id, request.anchor, window, cx)
            });
            return;
        }
        let app = self.state.clone();
        let card = cx.new(|cx| ProfileCard::new(app, request.user_id, request.anchor, window, cx));
        cx.subscribe_in(
            &card,
            window,
            |this, card, _: &ProfileCardEvent, window, cx| {
                this.drop_profile_card(window, cx);
                let card = card.read(cx).focus_handle();
                this.leave_overlay(&card, window, cx);
                cx.notify();
            },
        )
        .detach();
        self.profile_card = Some(card);
        cx.notify();
    }

    fn drop_profile_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.profile_card.take().is_some() {
            gpui_kit::component::set_overlay_text_selection_scope(None, window, cx);
        }
    }

    fn open_citation_card(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let request = self
            .state
            .update(cx, |state, _| state.citation_request.take());
        let Some((citation, anchor)) = request else {
            return;
        };
        self.remember_focus(window, cx);
        self.drop_profile_card(window, cx);
        let card = cx.new(|cx| CitationCard::new(citation, anchor, window, cx));
        cx.subscribe_in(&card, window, |this, _, _: &CitationClosed, window, cx| {
            this.citation_card = None;
            this.give_back_focus(window, cx);
            cx.notify();
        })
        .detach();
        self.citation_card = Some(card);
        cx.notify();
    }

    fn open_lightbox(
        &mut self,
        target: WindowId,
        video: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let here = window.window_handle().window_id();
        if target != here {
            if video && self.lightbox.as_ref().is_some_and(Lightbox::is_video) {
                self.leave_lightbox(window, cx);
            }
            return;
        }
        let Some(request) = self
            .state
            .update(cx, |state, _| state.take_media_viewer_request(here))
        else {
            return;
        };
        self.remember_focus(window, cx);
        self.switcher = None;
        if let Some(previous) = &self.lightbox {
            previous.disarm_fullscreen(cx);
        }
        self.lightbox = Some(Lightbox::open(
            self.state.clone(),
            request,
            true,
            window,
            cx,
            Self::leave_lightbox,
        ));
        cx.notify();
    }

    fn start_call_in_open_chat(
        &mut self,
        with_video: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Selection::Chat(chat_id)) = self.state.read(cx).selection.clone() else {
            return;
        };
        if with_video {
            self.state
                .update(cx, |state, cx| state.start_chat_video_call(&chat_id, cx));
        } else {
            ring_chat(&self.state, &chat_id, false, window, cx);
        }
    }

    pub(crate) fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let hidden = self
            .notifications
            .update(cx, |notifications, cx| notifications.intercept_close(cx));
        if hidden {
            if self.lightbox.as_ref().is_some_and(Lightbox::is_video) {
                self.leave_lightbox(window, cx);
            }
            return false;
        }
        !quit_instead_of_close(cx)
    }

    fn open_dialogs(&self, cx: &App) -> usize {
        [
            self.state.read(cx).task_dialog.is_some(),
            self.state.read(cx).url_dialog.is_some(),
            self.forward_dialog.is_some(),
            self.status_dialog.is_some(),
            self.shortcuts_dialog.is_some(),
            self.agent_dialog.is_some(),
            self.settings_dialog.is_some(),
        ]
        .into_iter()
        .filter(|open| *open)
        .count()
    }

    /// A quick view or a team page hides the conversation and a file picker left open in it.
    fn shows_cloud_picker(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        let hides_conversation = state.quick_view.is_some()
            || state.manage_team.is_some()
            || state.manage_channel.is_some()
            || state.join_teams.is_some()
            || state.all_teams.is_some()
            || state.search_page.is_some()
            || state.organization.is_some()
            || state.contacts.open
            || state.app_page.is_some()
            || state.document.is_some();
        !hides_conversation && self.conversation.read(cx).picks_cloud_files(cx)
    }

    fn covers_list(&self, window: &mut Window, cx: &mut App) -> bool {
        in_open_menu(window) || self.covers_calendar(window, cx)
    }

    /// Usable while the window draws, unlike a look at the open menus.
    fn covers_calendar(&self, window: &mut Window, cx: &mut App) -> bool {
        self.open_dialogs(cx) > 0
            || self.rail_flyout
            || self.splash.covers_window()
            || self.email_prompt.is_some()
            || self.lightbox.is_some()
            || self.switcher.is_some()
            || self.profile_card.is_some()
            || self.citation_card.is_some()
            || self.calendar_event_peek.is_some()
            || self.shows_cloud_picker(cx)
            || window.has_active_dialog(cx)
    }

    /// Runs a shortcut of the chat list, or passes the key on while the list is covered or closed.
    fn act_on_list(
        &mut self,
        action: impl FnOnce(&mut SidebarView, &mut Window, &mut Context<SidebarView>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.covers_list(window, cx) || !self.list_shown {
            cx.propagate();
            return;
        }
        self.sidebar
            .update(cx, |sidebar, cx| action(sidebar, window, cx));
    }

    fn close_lightbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lightbox.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        }
    }

    /// Closed by the user, and not because something else opens.
    fn leave_lightbox(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(lightbox) = self.lightbox.take() {
            self.leave_overlay(&lightbox.focus_handle(cx), window, cx);
            cx.notify();
        }
    }

    fn has_overlay(&self, cx: &App) -> bool {
        self.open_dialogs(cx) > 0
            || self.lightbox.is_some()
            || self.switcher.is_some()
            || self.profile_card.is_some()
            || self.citation_card.is_some()
            || self.calendar_event_peek.is_some()
    }

    /// A click on a picture or a name moves the keyboard before the card or the picture opens.
    fn remember_focus_before_click(&mut self, window: &Window, cx: &App) {
        self.focus_before_click = window.focused(cx).map(|focus| focus.downgrade());
    }

    /// Call it before a card or dialog opens. One that replaces another keeps the place.
    fn remember_focus(&mut self, window: &Window, cx: &App) {
        if !self.has_overlay(cx) {
            let now = || window.focused(cx).map(|focus| focus.downgrade());
            self.focus_before_overlay = self.focus_before_click.take().or_else(now);
        }
    }

    /// For a card that was closed. What the user picked in it can have the keyboard already.
    fn leave_overlay(
        &mut self,
        overlay: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_elsewhere = window.focused(cx).is_some_and(|focused| {
            focused != self.focus_handle
                && focused != *overlay
                && !overlay.contains(&focused, window)
        });
        if !is_elsewhere {
            self.give_back_focus(window, cx);
        }
    }

    /// For a dialog that was closed: the keyboard goes back to where it was, for example to the
    /// message box, if that is still on the screen.
    fn give_back_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_overlay(cx) {
            self.restore_focus(window, cx);
            return;
        }
        let before = self.focus_before_overlay.take();
        let is_shown = |before: &FocusHandle| self.focus_handle.contains(before, window);
        match before.and_then(|before| before.upgrade()).filter(is_shown) {
            Some(before) => window.focus(&before, cx),
            None => self.restore_focus(window, cx),
        }
    }

    /// The card of a meeting, unless one of the windows drawn over it is open.
    fn uncovered_meeting(&self) -> Option<&Entity<EventPeek>> {
        let covered = self.shortcuts_dialog.is_some()
            || self.agent_dialog.is_some()
            || self.settings_dialog.is_some()
            || self.profile_card.is_some()
            || self.citation_card.is_some();
        self.calendar_event_peek.as_ref().filter(|_| !covered)
    }

    pub(crate) fn restore_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.lightbox {
            Some(lightbox) => {
                let handle = lightbox.focus_handle(cx);
                window.focus(&handle, cx)
            }
            // Its buttons wait for the answer to a change, and a button that waits has no focus.
            None if let Some(meeting) = self.uncovered_meeting() => {
                window.focus(&meeting.focus_handle(cx), cx)
            }
            None if self.state.read(cx).organization.is_some() => {
                let handle = self.organization_view.read(cx).focus_handle();
                handle.focus(window, cx);
            }
            None if self.state.read(cx).contacts.open => {
                self.contacts_view
                    .update(cx, |contacts, cx| contacts.focus(window, cx));
            }
            None if self.all_teams_shown => {
                let handle = self.all_teams_view.read(cx).focus_handle();
                handle.focus(window, cx);
            }
            // The search page can cover it while its tab stays chosen.
            None if self.sidebar.read(cx).tab() == SidebarTab::Calendar
                && self.state.read(cx).search_page.is_none() =>
            {
                self.calendar
                    .update(cx, |calendar, cx| calendar.focus(window, cx));
            }
            None => window.focus(&self.focus_handle, cx),
        }
    }

    fn open_forward_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self
            .state
            .update(cx, |state, _| state.take_forward_request())
        else {
            return;
        };
        self.remember_focus(window, cx);
        self.switcher = None;
        let candidates = candidates_from(self.state.read(cx));
        let app = self.state.clone();
        let dialog = cx.new(|cx| ForwardDialog::new(app, source, candidates, window, cx));
        cx.subscribe_in(
            &dialog,
            window,
            |this, _, event: &ForwardDialogEvent, window, cx| {
                this.forward_dialog = None;
                this.give_back_focus(window, cx);
                if let ForwardDialogEvent::Sent { target, notice } = event {
                    let target = target.clone();
                    let open = NoticeAction::new(&tr("common.open"), move |state, cx| {
                        state.show_conversation(target.clone(), cx)
                    });
                    this.state.update(cx, |state, cx| {
                        state.cancel_forward_selection(cx);
                        state.raise_notice(notice.clone(), Some(open), cx)
                    });
                }
                cx.notify();
            },
        )
        .detach();
        self.forward_dialog = Some(dialog);
        cx.notify();
    }
}

impl AppShell {
    fn render_splash(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.state.read(cx).mode.needs_email_prompt {
            // The cold-start email prompt (ADR 0031) owns the screen instead; there is no
            // backend/browser running yet for the splash's connection/browser-sign-in facts.
            return None;
        }
        let phase = if self.splash.is_up() {
            let opening = self.conversation.read(cx).opening_title();
            let state = self.state.read(cx);
            let phase = splash::phase(&StartupFacts {
                elapsed: self.splash.elapsed(),
                connection: &state.connection,
                browser_sign_in: &state.browser_sign_in,
                has_chats: !state.sidebar.chats.is_empty() || !state.sidebar.teams.is_empty(),
                synced: state.last_sync.is_some(),
                demo: state.mode.demo,
                opening,
                sign_in_host: state.sign_in_host.as_deref(),
            });
            // Poll only when the progress bar is not already driving repaints
            // (idle/stopped bar or reduced motion); otherwise the sweep animation
            // wakes the splash often enough for BrowserSignIn status updates.
            let needs_poll = match &phase {
                Phase::Loading { running, .. } => !*running || cx.reduce_motion(),
                Phase::Ready => false,
            };
            if needs_poll && !self.splash.recheck_scheduled {
                self.splash.recheck_scheduled = true;
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(splash::STILL_RECHECK).await;
                    this.update(cx, |this, cx| {
                        this.splash.recheck_scheduled = false;
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            if phase == Phase::Ready {
                self.splash.hide();
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(splash::CONTENT_RISE).await;
                    this.update(cx, |this, cx| {
                        this.splash.free_logo(None, cx);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            phase
        } else {
            Phase::Ready
        };
        // A stalled sign-in (window closed, MFA not possible) must not trap a guest org behind the splash.
        let stalled = matches!(phase, Phase::Loading { running: false, .. });
        let way_home = stalled
            .then(|| self.state.read(cx).splash_way_home())
            .flatten()
            .map(|label| {
                super::connection_banner::banner_button("splash-way-home", label)
                    .debug_selector(|| "shell/splash-way-home".into())
                    .on_press(cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |state, cx| state.leave_guest_org(cx))
                    }))
                    .into_any_element()
            });
        let corners = gpui_kit::component::window_corner_radii(window, cx);
        self.splash.render(&phase, way_home, corners, window, cx)
    }

    fn islands(
        &self,
        show_sidebar: bool,
        calendar_open: bool,
        quick_view_open: bool,
        calls_open: bool,
        meet_open: bool,
        manage_team_open: bool,
        all_teams_open: bool,
        manage_channel_open: bool,
        join_team_open: bool,
        search_open: bool,
        organization_open: bool,
        contacts_open: bool,
        document_open: bool,
        app_page_open: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let window_width = f32::from(window.viewport_size().width);
        let collapsed = rail_collapsed(window_width);
        let rail = rail_space(window_width);
        let list_width = self
            .list_drag
            .map_or(self.state.read(cx).chat_list_width, |drag| drag.width)
            .shown(window_width);
        let islands = h_flex()
            .debug_selector(|| "shell/islands".into())
            .flex_1()
            .min_h_0()
            .w_full()
            .when(show_sidebar, |islands| islands.gap(px(ISLAND_GAP)))
            .pr(px(ISLAND_GAP))
            .pb(px(ISLAND_GAP))
            // A folded rail leaves only the outer gap on the left, as on the right.
            .when(collapsed, |islands| islands.pl(px(ISLAND_GAP)))
            .child(
                h_flex()
                    .h_full()
                    .flex_none()
                    .when(!collapsed, |group| group.child(self.rail.clone()))
                    .when(show_sidebar, |group| {
                        let list = if join_team_open {
                            AnyView::from(self.join_team_list.clone())
                        } else {
                            AnyView::from(self.sidebar.clone())
                        };
                        group.child(
                            list.cached(
                                StyleRefinement::default()
                                    .w(px(list_width))
                                    .h_full()
                                    .flex_none(),
                            ),
                        )
                    }),
            )
            .child(match () {
                _ if document_open => self.document_page.clone().into_any_element(),
                _ if search_open => self
                    .search_page
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_w_0().h_full())
                    .into_any_element(),
                _ if organization_open => self
                    .organization_view
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_w_0().h_full())
                    .into_any_element(),
                _ if contacts_open => self
                    .contacts_view
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_w_0().h_full())
                    .into_any_element(),
                _ if calls_open => self
                    .calls_page
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_w_0().h_full())
                    .into_any_element(),
                _ if meet_open => self.meet_page.clone().into_any_element(),
                _ if join_team_open => self
                    .join_team_page
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_w_0().h_full())
                    .into_any_element(),
                _ if manage_team_open => self
                    .manage_team_page
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_w_0().h_full())
                    .into_any_element(),
                _ if all_teams_open => self
                    .all_teams_view
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_w_0().h_full())
                    .into_any_element(),
                _ if manage_channel_open => self
                    .manage_channel_page
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_w_0().h_full())
                    .into_any_element(),
                _ if app_page_open => self.app_page.clone().into_any_element(),
                _ if quick_view_open => self
                    .quick_pane
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_w_0().h_full())
                    .into_any_element(),
                _ if calendar_open => self
                    .calendar
                    .clone()
                    .cached(StyleRefinement::default().flex_1().min_w_0().h_full())
                    .into_any_element(),
                _ => hosted_conversation(self.conversation.clone(), cx).into_any_element(),
            });
        let islands = if show_sidebar {
            self.resizable_list(islands, rail, list_width, cx)
        } else {
            // The list went away during a drag, so no release will reach the handle.
            if self.list_drag.is_some() {
                cx.defer_in(window, |this, _, cx| this.end_list_drag(cx));
            }
            islands
        };
        islands.relative().children(self.rail_flyout_overlay(cx))
    }
}

/// What opens after the next frame wasn't opened by the click. This sees a release over a menu or
/// outside of the window too.
fn forget_focus_before_click(shell: WeakEntity<AppShell>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            window.on_mouse_event(move |_: &MouseUpEvent, phase, window, _| {
                if phase.capture() {
                    let shell = shell.clone();
                    window.on_next_frame(move |_, cx| {
                        shell
                            .update(cx, |shell, _| shell.focus_before_click = None)
                            .ok();
                    });
                }
            });
        },
    )
}

/// The keys were in a web view, which is gone.
fn take_keys_from_web_view(window: &mut Window, cx: &mut Context<AppShell>) {
    cx.defer_in(window, |this, window, cx| {
        if !in_open_popover(window) && !this.covers_calendar(window, cx) {
            this.restore_focus(window, cx);
        }
    });
}

fn in_open_popover(window: &Window) -> bool {
    window
        .context_stack()
        .iter()
        .any(|context| context.contains("Popover"))
}

fn in_open_menu(window: &Window) -> bool {
    window
        .context_stack()
        .iter()
        .any(|context| context.contains("PopupMenu"))
}

impl Render for AppShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let open_dialogs = self.open_dialogs(cx);
        elevation::set_app_modal_layers(window, open_dialogs, cx);
        if open_dialogs > 0 {
            crate::inline_video::stop(cx);
        }
        if let Some(dialog) = self
            .state
            .read(cx)
            .task_dialog
            .as_ref()
            .map(|dialog| (dialog.scope.clone(), dialog.card.clone()))
        {
            self.state.update(cx, |state, cx| {
                state.ensure_card_inputs(&dialog.0, &dialog.1, window, cx)
            });
        }
        let me_fetch = {
            let state = self.state.read(cx);
            state.directory.me.as_ref().and_then(|me| {
                let needs_avatar = state.directory.needs_avatar(&me.user_id);
                let needs_presence = state.directory.needs_presence(
                    &me.user_id,
                    std::time::Instant::now(),
                    state.presence_pushed(),
                );
                (needs_avatar || needs_presence)
                    .then(|| (me.user_id.clone(), needs_avatar, needs_presence))
            })
        };
        if let Some((user_id, needs_avatar, needs_presence)) = me_fetch {
            let app = self.state.clone();
            cx.defer(move |cx| {
                app.update(cx, |state, cx| {
                    if needs_avatar {
                        state.request_avatars(vec![user_id.clone()], cx);
                    }
                    if needs_presence {
                        state.request_presence(vec![user_id], cx);
                    }
                });
            });
        }
        let window_width = f32::from(window.viewport_size().width);
        let rail_folded = rail_collapsed(window_width);
        if !rail_folded {
            self.rail_flyout = false;
        }
        let notice = self.state.read(cx).notice.clone();
        self.toasts.sync(&self.state, notice.as_ref(), window, cx);
        let update_failure = match &self.update {
            UpdateStatus::Failed(message) => Some(message.clone()),
            _ => None,
        };
        self.toasts
            .update_failed(update_failure.as_deref(), window, cx);
        let calendar_tab = self.sidebar.read(cx).tab() == SidebarTab::Calendar;
        let chats_tab = self.sidebar.read(cx).tab() == SidebarTab::Chats;
        let calls_tab = self.sidebar.read(cx).tab() == SidebarTab::Calls;
        let meet_tab = self.sidebar.read(cx).tab() == SidebarTab::Meet;
        let splash = self.render_splash(window, cx);
        self.document_page
            .update(cx, |page, cx| page.sync(window, cx));
        let document_open = self.state.read(cx).document.is_some();
        if self.document_shown && !document_open {
            take_keys_from_web_view(window, cx);
        }
        self.document_shown = document_open;
        let search_open = !document_open && self.state.read(cx).search_page.is_some();
        let organization_open = self.state.read(cx).organization.is_some();
        let contacts_open = self.state.read(cx).contacts.open;
        let page_open = search_open || document_open || organization_open || contacts_open;
        // An app of the app bar takes the place of the list too.
        let bar_app_open = !page_open && self.state.read(cx).open_bar_app().is_some();
        let calendar_open = calendar_tab && !page_open && !bar_app_open;
        let calls_open = calls_tab && !page_open && !bar_app_open;
        let meet_open = meet_tab && !page_open && !bar_app_open;
        let show_sidebar =
            !calendar_open && !calls_open && !meet_open && !page_open && !bar_app_open;
        let quick_view_open = chats_tab
            && self.state.read(cx).quick_view.is_some()
            && !organization_open
            && !contacts_open;
        let manage_team_open =
            !calendar_tab && !calls_tab && !meet_tab && self.state.read(cx).manage_team.is_some();
        let manage_channel_open = !calendar_tab
            && !calls_tab
            && !meet_tab
            && self.state.read(cx).manage_channel.is_some();
        let join_team_open = self.sidebar.read(cx).tab() == SidebarTab::Channels
            && !search_open
            && self.state.read(cx).join_teams.is_some();
        let all_teams_open = self.sidebar.read(cx).shows_list()
            && !page_open
            && !manage_team_open
            && !manage_channel_open
            && !join_team_open
            && self.state.read(cx).all_teams.is_some();
        let team_page_open =
            manage_team_open || manage_channel_open || join_team_open || all_teams_open;
        let activity_tab = self.sidebar.read(cx).tab() == SidebarTab::Activity;
        let app_page_open = bar_app_open
            || activity_tab
                && !page_open
                && !team_page_open
                && self.state.read(cx).app_page.is_some();
        if !app_page_open {
            self.app_page.update(cx, |page, _| page.leave());
            if self.app_page_shown {
                take_keys_from_web_view(window, cx);
            }
        }
        self.app_page_shown = app_page_open;
        let calendar_covered = !calendar_open || self.covers_calendar(window, cx);
        // Focus on a view that is no longer drawn would leave the keys without the shell.
        if self.calendar_shown && !calendar_open && self.calendar.read(cx).has_focus(window) {
            window.focus(&self.focus_handle, cx);
        }
        if self.meet_shown && !meet_open && self.meet_page.read(cx).has_focus(window, cx) {
            window.focus(&self.focus_handle, cx);
        }
        self.meet_shown = meet_open;
        if self.organization_shown
            && !organization_open
            && self.organization_view.read(cx).has_focus(window, cx)
        {
            window.focus(&self.focus_handle, cx);
        }
        self.organization_shown = organization_open;
        if self.contacts_shown
            && !contacts_open
            && self.contacts_view.read(cx).has_focus(window, cx)
        {
            window.focus(&self.focus_handle, cx);
        }
        self.contacts_shown = contacts_open;
        if self.all_teams_shown
            && !all_teams_open
            && self.all_teams_view.read(cx).has_focus(window, cx)
        {
            window.focus(&self.focus_handle, cx);
        }
        self.all_teams_shown = all_teams_open;
        self.list_shown = show_sidebar && !join_team_open && self.sidebar.read(cx).shows_list();
        if !self.list_shown && self.sidebar.read(cx).has_focus(window) {
            window.focus(&self.focus_handle, cx);
        }
        self.sync_shown(
            calendar_open,
            calls_open,
            calendar_open
                || calls_open
                || meet_open
                || quick_view_open
                || app_page_open
                || team_page_open
                || search_open
                || organization_open
                || contacts_open
                || document_open,
            calendar_open
                || calls_open
                || meet_open
                || team_page_open
                || search_open
                || organization_open
                || contacts_open
                || document_open
                || !quick_view_open,
            calendar_covered,
            cx,
        );
        let show_apps = rail_folded.then(|| self.show_apps_button(cx));
        let downloads = downloads_button(&self.state, window, cx);
        let settings_more = settings_more_button(&self.state, window, cx);
        let navigation = self.title_nav(cx);
        let state = self.state.read(cx);
        let banner = state
            .connection_banner_text()
            .filter(|_| !self.splash.is_up())
            .map(|banner| {
                render_connection_banner(
                    banner,
                    state.connection_news(),
                    rail_space(window_width),
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |state, cx| {
                            if state.sign_in_again(cx) {
                                return;
                            }
                            if state.banner_action_signs_in()
                                && let Some(browser) = &state.browser
                            {
                                browser.open_login_window(true);
                                // there the live retry sends a dead login to the
                                // sign-in page, the window shows itself after it
                                if cfg!(windows) || browser.shows_itself() {
                                    state.retry_live(cx);
                                }
                                return;
                            }
                            state.retry_live(cx);
                        })
                    }),
                    cx.listener(|this, _, _, cx| {
                        this.state.update(cx, |state, cx| state.leave_guest_org(cx))
                    }),
                )
            });
        // With all notifications off the call card and the ringtone are gone, so the call is
        // still shown here, quietly: every ringing call, each with its own buttons.
        let ends_current_call = self.notifications.read(cx).answering_ends_call(cx);
        let pending_calls: Vec<_> = self
            .notifications
            .read(cx)
            .quiet_rings(cx)
            .into_iter()
            .map(|entry| {
                let ring_id = entry.ring.ring_id;
                render_pending_call_banner(
                    ring_id,
                    rail_space(window_width),
                    entry.caller_name().to_owned(),
                    entry.subtitle(),
                    ends_current_call.then(|| tr("notify.ends_current_call")),
                    tr("notify.decline"),
                    entry.accept_label(),
                    cx.listener(move |this, _, _, cx| {
                        this.notifications
                            .update(cx, |center, cx| center.decline_ring(ring_id, cx));
                    }),
                    cx.listener(move |this, _, _, cx| {
                        this.notifications.update(cx, |center, cx| {
                            center.accept_ring(ring_id, calling::AcceptMode::Audio, cx)
                        });
                    }),
                )
            })
            .collect();
        let search_query = state.search_page.as_ref().and_then(|page| page.label());
        let title_bar = render_title_bar(
            show_apps,
            crate::active_appearance::current(cx).app_icon,
            // Only an app of its own (`--account`) carries the name it was started with.
            (state.account.name())
                .filter(|_| !crate::loaded_accounts::can_add_account(cx))
                .map(|name| SharedString::from(name.to_owned())),
            mode_label(state.mode),
            navigation,
            [
                update_button(
                    &self.update,
                    cx.listener(|this, _, _, cx| this.restart_into_update(cx)),
                ),
                downloads,
                Some(settings_more),
                own_status_button(&self.state, state, cx),
            ]
            .into_iter()
            .flatten(),
            TitleSearch {
                query: search_query,
                on_open: Box::new(cx.listener(|this, _, window, cx| this.open_search(window, cx))),
            },
            cx.listener(|this, _, window, cx| {
                if this.may_close(window, cx) {
                    window.remove_window();
                }
            }),
        );
        let shell = div()
            .id("app-shell")
            .key_context("AppShell")
            .track_focus(&self.focus_handle)
            .capture_any_mouse_down(
                cx.listener(|this, _, window, cx| this.remember_focus_before_click(window, cx)),
            );
        // Close (cmd-w) in the macOS Window menu takes the path of the close button:
        // into the tray when the setting says so, otherwise the app quits.
        #[cfg(target_os = "macos")]
        let shell = shell.on_action(cx.listener(
            |this, _: &crate::app_menu::CloseWindow, window, cx| {
                if this.may_close(window, cx) {
                    window.remove_window();
                }
            },
        ));
        let shell = on_share_view_keys(shell, &self.state);
        self.team_keys(shell, cx)
            .on_action(cx.listener(|this, _: &OpenSearch, window, cx| this.open_search(window, cx)))
            .on_action(cx.listener(|this, _: &OpenSwitcher, window, cx| {
                this.toggle_switcher("", Goal::FirstResult, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewChat, window, cx| {
                this.close_lightbox(window, cx);
                this.state.update(cx, |state, cx| state.start_new_chat(cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleCallMute, _, cx| {
                this.state
                    .update(cx, |state, cx| state.toggle_call_mute(cx));
            }))
            .on_action(cx.listener(|this, _: &PushToTalk, _, cx| {
                this.state
                    .update(cx, |state, cx| state.press_push_to_talk(cx));
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
                if ends_push_to_talk(&event.keystroke.key) {
                    this.state
                        .update(cx, |state, cx| state.release_push_to_talk(cx));
                }
            }))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                if !push_to_talk_modifier_held(&event.modifiers) {
                    this.state
                        .update(cx, |state, cx| state.release_push_to_talk(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings(SettingsSection::General, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowShortcuts, window, cx| {
                this.toggle_shortcuts_dialog(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenActivity, window, cx| {
                this.close_lightbox(window, cx);
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.show_activity(cx));
            }))
            .on_action(cx.listener(|this, _: &OpenSaved, window, cx| {
                this.close_lightbox(window, cx);
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.open_quick_view(QuickView::Saved, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &OpenCalendar, window, cx| {
                this.close_lightbox(window, cx);
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.show_calendar(cx));
                if !in_open_popover(window) && !this.covers_calendar(window, cx) {
                    this.calendar
                        .update(cx, |calendar, cx| calendar.focus(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &OpenAgents, window, cx| {
                this.close_lightbox(window, cx);
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.show_agents(cx));
            }))
            .on_action(cx.listener(|this, _: &OpenChatsTab, window, cx| {
                this.close_lightbox(window, cx);
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.show_chats(cx));
            }))
            .on_action(cx.listener(|this, _: &FindInChat, window, cx| {
                if this.switcher.is_some() {
                    if this.searchable_conversation(cx).is_none() {
                        return;
                    }
                    this.switcher = None;
                    cx.notify();
                }
                this.close_lightbox(window, cx);
                this.state.update(cx, |state, cx| {
                    state.close_quick_view(cx);
                    state.close_search_page(cx);
                    state.close_organization(cx);
                    state.close_contacts(cx);
                    state.close_all_teams(cx);
                    state.close_document(cx);
                    state.close_app_page(cx);
                });
                this.conversation
                    .update(cx, |conversation, cx| conversation.open_find(window, cx));
            }))
            .on_action(cx.listener(|this, _: &PopOutNewChat, _, cx| {
                chat_pop_out::pop_out_new_chat(&this.state, cx);
            }))
            .on_action(cx.listener(|this, _: &PopOutSelectedChat, _, cx| {
                let selected = this.state.read(cx).selection.clone();
                if let Some(selected) = selected {
                    pop_out_conversation(&this.state, selected.conversation_id(), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenChatFilter, window, cx| {
                this.close_lightbox(window, cx);
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.toggle_filter_box(window, cx));
            }))
            .on_action(cx.listener(|this, _: &FilterUnreadChats, _, cx| {
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.toggle_pill(ChatFilterPill::Unread, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &FilterNonMeetingChats, _, cx| {
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.toggle_pill(ChatFilterPill::Chats, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &FilterMeetingChats, _, cx| {
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.toggle_pill(ChatFilterPill::Meetings, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &FilterMutedChats, _, cx| {
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.toggle_pill(ChatFilterPill::Muted, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &ClearChatFilters, window, cx| {
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.clear_filters(window, cx));
            }))
            .on_action(cx.listener(|this, _: &MarkAllRead, window, cx| {
                if this.covers_list(window, cx) || !this.sidebar.read(cx).shows_list() {
                    cx.propagate();
                    return;
                }
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.ask_mark_list_read(window, cx))
            }))
            .on_action(cx.listener(|this, _: &CollapseAllSections, window, cx| {
                this.act_on_list(|list, _, cx| list.collapse_list(cx), window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenChannelsTab, window, cx| {
                this.close_lightbox(window, cx);
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.show_channels(cx));
            }))
            .on_action(cx.listener(|this, open: &OpenAppAt, window, cx| {
                this.close_lightbox(window, cx);
                this.rail
                    .update(cx, |rail, cx| rail.open_app_at(open.0, cx));
            }))
            .on_action(cx.listener(|this, _: &OpenCallsTab, window, cx| {
                this.close_lightbox(window, cx);
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.show_calls(cx));
            }))
            .on_action(cx.listener(|this, _: &PreviousConversation, window, cx| {
                this.close_lightbox(window, cx);
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.select_adjacent(Step::Previous, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &NextConversation, window, cx| {
                this.close_lightbox(window, cx);
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.select_adjacent(Step::Next, cx));
            }))
            .on_action(cx.listener(|this, _: &GoBack, window, cx| {
                this.go(Direction::Back, window, cx);
            }))
            .on_action(cx.listener(|this, _: &GoForward, window, cx| {
                this.go(Direction::Forward, window, cx);
            }))
            .on_action(cx.listener(|this, _: &DeclineCall, _, cx| {
                this.state
                    .update(cx, |state, cx| state.decline_ringing_call(cx));
            }))
            .on_action(cx.listener(|this, _: &JoinMeetingFromToast, _, cx| {
                this.state
                    .update(cx, |state, cx| state.join_latest_meeting_toast(cx));
            }))
            .on_action(cx.listener(|this, _: &OpenChatFromReminder, window, cx| {
                if this.state.read(cx).meeting_toasts.is_empty() {
                    return;
                }
                this.close_lightbox(window, cx);
                this.state
                    .update(cx, |state, cx| state.open_chat_of_latest_reminder(cx));
            }))
            .on_action(cx.listener(|this, _: &HangUpCall, _, cx| {
                this.state.update(cx, |state, cx| state.leave_call(cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleCallCamera, _, cx| {
                this.state
                    .update(cx, |state, cx| state.toggle_call_camera(cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleCallShare, _, cx| {
                this.state
                    .update(cx, |state, cx| state.toggle_call_share(cx));
            }))
            .on_action(cx.listener(|this, _: &GoToShareBar, _, cx| {
                this.state.update(cx, |state, cx| state.go_to_share_bar(cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleCallHand, _, cx| {
                this.state
                    .update(cx, |state, cx| state.toggle_call_hand(cx));
            }))
            .on_action(cx.listener(|this, _: &OpenLobbyList, _, cx| {
                this.state
                    .update(cx, |state, cx| state.open_call_lobby_list(cx));
            }))
            .on_action(cx.listener(|this, _: &StartAudioCall, window, cx| {
                this.start_call_in_open_chat(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &StartVideoCall, window, cx| {
                this.start_call_in_open_chat(true, window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &ZoomIn, _, cx| change_zoom(&this.state, WindowZoom::In, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ZoomOut, _, cx| {
                    change_zoom(&this.state, WindowZoom::Out, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ZoomReset, _, cx| {
                change_zoom(&this.state, WindowZoom::Reset, cx)
            }))
            .on_action(cx.listener(|this, _: &JumpToLastReadOrNewest, _, cx| {
                if this.lightbox.is_some() {
                    cx.propagate();
                    return;
                }
                if let Some(event) = &this.calendar_event_peek {
                    event.update(cx, |event, cx| event.join(cx));
                    return;
                }
                this.conversation.update(cx, |conversation, cx| {
                    conversation.jump_to_last_read_or_newest(cx)
                });
            }))
            .on_action(cx.listener(|this, _: &ReplyToHovered, window, cx| {
                this.close_lightbox(window, cx);
                this.conversation.update(cx, |conversation, cx| {
                    conversation.reply_to_hovered(window, cx)
                });
            }))
            .relative()
            .size_full()
            .bg(theme::background())
            .window_corners(window, cx)
            .text_color(theme::text())
            .text_size(theme::text_body())
            .child(crate::frame_log::probe("first"))
            .child(user_activity::input_probe(self.user_input.clone()))
            .child(navigation::side_button_probe(cx.weak_entity()))
            .child(forget_focus_before_click(cx.weak_entity()))
            .child(app_ui_kit::long_press::long_press_right_click())
            .child(
                v_flex()
                    .debug_selector(|| "shell".into())
                    .size_full()
                    .child(title_bar)
                    .children(banner)
                    .when(!self.splash.is_up(), |column| {
                        column.child(self.meeting_banner.clone())
                    })
                    .children(pending_calls)
                    .child(rising_in(
                        self.islands(
                            show_sidebar,
                            calendar_open,
                            quick_view_open,
                            calls_open,
                            meet_open,
                            manage_team_open,
                            all_teams_open,
                            manage_channel_open,
                            join_team_open,
                            search_open,
                            organization_open,
                            contacts_open,
                            document_open,
                            app_page_open,
                            window,
                            cx,
                        ),
                        &self.splash,
                        window,
                        cx,
                    )),
            )
            .children(splash)
            .children(self.email_prompt.clone())
            .children(self.lightbox.clone())
            .children(self.switcher.clone())
            .children(render_task_dialog(self.state.read(cx), window, cx))
            .children(render_url_dialog(self.state.read(cx), window, cx))
            .children(self.forward_dialog.clone())
            .children(self.status_dialog.clone())
            .children(self.calendar_event_peek.clone())
            .children(self.shortcuts_dialog.clone())
            .children(self.agent_dialog.clone())
            .children(self.settings_dialog.clone())
            .children(self.profile_card.clone())
            .children(self.citation_card.clone())
            .child(self.in_app_notifications.clone())
            .child(self.page_news.clone())
            .child(crate::frame_log::probe("last"))
    }
}

/// The content rises into place after the splash fades. The offset and the opacity are set on
/// the islands themselves, so their element tree stays the same: an animation wrapper would give
/// every child a new element id when the rise ends, and drop scroll offsets, open popups and
/// selections made during it.
fn rising_in(islands: Div, splash: &Splash, window: &mut Window, cx: &App) -> AnyElement {
    let Some(since) = splash.content_rising().filter(|_| !cx.reduce_motion()) else {
        return islands.into_any_element();
    };
    window.request_animation_frame();
    let delta = ease_out_quint()(since.as_secs_f32() / splash::CONTENT_RISE.as_secs_f32());
    islands
        .relative()
        .top(px(splash::CONTENT_RISE_OFFSET * (1. - delta)))
        .opacity(delta)
        .into_any_element()
}

#[cfg(test)]
mod opening_link_tests {
    use super::opening_link_text;

    #[test]
    fn the_notice_names_the_host() {
        assert_eq!(
            opening_link_text("https://example.com/a?b#c"),
            "Opening example.com..."
        );
        assert_eq!(opening_link_text("mailto:"), "Opening mailto:...");
        assert_eq!(opening_link_text(""), "Opening link...");
    }
}
