use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use chrono::Offset;
use chrono::{DateTime, Local, Utc};
use gpui_kit::*;
use store::Sidebar;
use teams_core::{ForcedAvailability, ForcedKind};

use super::badge::{Badge, badge_for};
#[cfg(target_os = "linux")]
use super::desktop_payload::{
    self, DesktopKey, DesktopPayload, MeetingLabels, MessageLabels, RingLabels, action,
};
use super::incoming::IncomingTracker;
use super::layout::{self, MEETING_HEIGHT, Slot, ring_height};
use super::meeting_view::MeetingToastView;
use super::platform::{
    self, NativeHandle, Tray, TrayCommand, TrayPresence, TrayPresenceKind, WorkArea,
};
#[cfg(target_os = "linux")]
use super::platform::{
    BusNotification, DesktopNotifications, NotificationEvent, NotificationImage,
};
use super::ring_view::RingView;
use super::rules::{
    ChatKind, Decision, Environment, Incoming, Preview, Settings, SoundThrottle, decide,
    decide_proposal, in_call, meeting_start_sound, ringtone_for, should_flash, should_ringback,
    shows_preview,
};
use super::settings;
use super::sound_cache::{self, SoundHandle};
use super::sounds::{CallTone, Ringtone};
use super::stack::{
    AgentToast, AgentToastKind, FADE_IN, FAST_FADE, ReplyState, SENT_DURATION, SLOW_FADE,
    ToastModel, ToastStack,
};
use super::taskbar::taskbar_badge_count;
use super::text::describe;
use super::tick_report::TickReport;
use super::toast::{PillView, ToastView};
use super::urgent_repeat::UrgentRepeats;
use crate::active_appearance::{self, ActiveAppearance};
use crate::active_locale::ActiveLocale;
use crate::activity::ActivityCenter;
use crate::agent_api::{self, pending::PendingProposal};
use crate::agents::{AgentRun, AgentRunsEvent, RunState};
use crate::app_state::{AppEvent, AppState, Selection, selection_for_or_store};
use crate::appearance::AppIcon;
use crate::autostart::{self, StartupSettings};
use crate::call::DemoScene;
use crate::call::remote_command::RemoteCommand;
use crate::data::{self, Directory, PresenceKind};
use crate::i18n::{tr, tr_with};
use crate::org_watch::OrgMessage;
use crate::own_status;
use crate::runtime;
use crate::settings_section::SettingsSection;
use crate::single_instance;
use app_base::notify::wake::{self, Waker};
use app_base::orgs::Org;

const TICK: Duration = Duration::from_millis(33);
/// Longest sleep with nothing on screen; tray, second instance and new toasts wake it early.
/// A sleep across a suspend can run on after resume, so this bounds how late a meeting
/// reminder can come then.
const IDLE_TICK: Duration = Duration::from_secs(15);
const SLIDE_DURATION: Duration = Duration::from_millis(180);
const SLIDE_DISTANCE: f32 = 48.;
const DEMO_SPEC_DELAY: Duration = Duration::from_secs(3);
const DEMO_RING_ENV: &str = "TEAMS_DEMO_RING";
const DEMO_RING_KIND_ENV: &str = "TEAMS_DEMO_RING_KIND";
const DEMO_CALL_ENV: &str = "TEAMS_DEMO_CALL";
const DEMO_SCENE_DELAY: Duration = Duration::from_millis(1500);
const AGENT_BODY_LINES: usize = 2;
/// Watched-org toasts whose account the center remembers, see `org_message_owners`.
const ORG_MESSAGE_OWNERS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum CallToast {
    Ring(u64),
    Meeting(u64),
}

struct OpenWindow {
    handle: AnyWindowHandle,
    native: Option<NativeHandle>,
    opened: Instant,
    placed: Cell<Option<(i32, i32, i32, i32)>>,
    /// The fallback options opened it, the first ones were refused.
    fallback: bool,
    /// The slot of a card the compositor holds in place (Wayland layer shell).
    anchored: Option<Slot>,
}

/// Set once the compositor refused a layer-shell card (GNOME has no layer shell): every
/// refused try leaves a surface behind, so later cards open as windows right away.
#[cfg(target_os = "linux")]
static LAYER_SHELL_REFUSED: AtomicBool = AtomicBool::new(false);

impl OpenWindow {
    fn place(&self, native: NativeHandle, slot: Slot, x: i32, cx: &mut App) {
        let rect = (x, slot.y, slot.width, slot.height);
        match self.placed.replace(Some(rect)) {
            Some(previous) if previous == rect => return,
            Some(_) => platform::place_rect(native, x, slot.y, slot.width, slot.height),
            None => platform::place(native, x, slot.y, slot.width, slot.height),
        }
        // WM_SIZE arrives while the app is borrowed, so GPUI drops its own resize report.
        self.handle
            .update(cx, |_, window, cx| window.bounds_changed(cx))
            .ok();
    }
}

/// A loaded org whose new chat messages become toasts. The window shows the one in `app`.
struct Source {
    state: Entity<AppState>,
    tracker: IncomingTracker,
    _subscription: Subscription,
}

impl Source {
    fn watch(state: &Entity<AppState>, cx: &mut Context<NotificationCenter>) -> Source {
        Source {
            state: state.clone(),
            tracker: IncomingTracker::new(Utc::now()),
            _subscription: cx.subscribe(state, |this, state, event: &AppEvent, cx| {
                this.on_app_event(&state, event, cx);
            }),
        }
    }
}

pub struct NotificationCenter {
    app: Entity<AppState>,
    /// Every loaded account's home org: rings and meeting reminders come from their
    /// registrations and calendars.
    homes: Vec<Entity<AppState>>,
    /// The org that holds the call, else the shown account's home org.
    calls: Entity<AppState>,
    activity: Entity<ActivityCenter>,
    main_window: AnyWindowHandle,
    main_native: Option<NativeHandle>,
    settings: Settings,
    startup: StartupSettings,
    stack: ToastStack,
    sources: Vec<Source>,
    throttle: SoundThrottle,
    urgent_repeats: UrgentRepeats,
    windows: HashMap<u64, OpenWindow>,
    opening: HashSet<u64>,
    call_windows: HashMap<CallToast, OpenWindow>,
    call_opening: HashSet<CallToast>,
    ring_tone: Option<SoundHandle>,
    ringback: Option<SoundHandle>,
    reconnecting: Option<SoundHandle>,
    preview: Option<SoundHandle>,
    demo_mode: bool,
    pill: Option<OpenWindow>,
    pill_opening: bool,
    hover_hold: bool,
    unread_mentions: HashSet<String>,
    /// The state each watched-org toast came from, by toast id: its account opens it. The
    /// newest [`ORG_MESSAGE_OWNERS`] are kept, enough for the toasts and desktop notifications.
    org_message_owners: BTreeMap<u64, Entity<AppState>>,
    tray: Option<Tray>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    launcher_badge: Option<platform::LauncherBadge>,
    #[cfg(target_os = "linux")]
    desktop: Option<DesktopNotifications>,
    #[cfg(target_os = "linux")]
    desktop_actions: bool,
    #[cfg(target_os = "linux")]
    desktop_close: Vec<String>,
    #[cfg(target_os = "linux")]
    desktop_published: HashSet<String>,
    #[cfg(target_os = "linux")]
    desktop_history: super::desktop_history::DesktopHistory,
    #[cfg(target_os = "linux")]
    desktop_targets: super::desktop_targets::DesktopTargets,
    #[cfg(target_os = "linux")]
    desktop_withdraw: Vec<String>,
    #[cfg(target_os = "linux")]
    desktop_avatar_cache: HashMap<String, (u64, NotificationImage)>,
    last_tray_presence: Option<TrayPresence>,
    app_icon: AppIcon,
    shown_badge: Option<Badge>,
    shown_mention_dot: bool,
    animations: bool,
    _activity_observation: Subscription,
    _appearance_observation: Subscription,
    _locale_observation: Subscription,
    _agent_subscription: Option<Subscription>,
    started_at: DateTime<Utc>,
    known_proposals: HashSet<String>,
    _proposal_observation: Option<Subscription>,
    tick_report: TickReport,
    /// Wakes this center's tick loop and no other: every app has its own.
    waker: Waker,
}

impl NotificationCenter {
    pub fn new(
        app: Entity<AppState>,
        activity: Entity<ActivityCenter>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut settings = settings::load(&app.read(cx).store);
        settings.account = app.read(cx).account_chat_settings().notifications;
        let app_icon = active_appearance::current(cx).app_icon;
        let initial_presence = tray_presence_from(&app.read(cx), false);
        let (waker, mut wakes) = wake::channel();
        single_instance::wake_on_command(waker.clone());
        let tray = if app.read(cx).mode.demo || !settings.show_in_tray {
            None
        } else {
            Tray::new(initial_presence.clone(), app_icon.png(), waker.clone())
        };
        let last_tray_presence = tray.as_ref().map(|_| initial_presence);
        platform::set_window_icon(window, app_icon.png());
        let appearance_observation = cx.observe_global::<ActiveAppearance>(|this, cx| {
            this.apply_app_icon(active_appearance::current(cx).app_icon, cx)
        });
        let locale_observation = cx.observe_global::<ActiveLocale>(|this, cx| {
            // Locale changes the presence title; force a tray sync.
            this.last_tray_presence = None;
            this.relocalize_tray();
            this.sync_tray(cx);
        });
        let loaded = crate::loaded_accounts::all_states(cx);
        let mut homes = crate::loaded_accounts::homes(cx);
        if homes.is_empty() {
            homes.push(app.clone());
        }
        let calls = homes[0].clone();
        let mut sources = vec![Source::watch(&app, cx)];
        for state in loaded.iter().filter(|state| **state != app) {
            sources.push(Source::watch(state, cx));
        }
        let activity_observation = cx.observe(&activity, |this, _, cx| this.refresh_badge(cx));
        let agent_subscription = crate::agents::runs_handle(cx).map(|runs| {
            cx.subscribe(&runs, |this, runs, event: &AgentRunsEvent, cx| {
                if let AgentRunsEvent::Finished(run_id) = event
                    && let Some(run) = runs.read(cx).get(*run_id).cloned()
                {
                    this.present_agent_run(&run, cx);
                }
            })
        });
        let proposal_observation =
            agent_api::handle(cx).map(|api| cx.observe(&api, |this, _, cx| this.on_proposals(cx)));
        let center = NotificationCenter {
            started_at: Utc::now(),
            tick_report: TickReport::new(Instant::now()),
            known_proposals: HashSet::new(),
            _proposal_observation: proposal_observation,
            main_window: window.window_handle(),
            main_native: platform::native_handle(window),
            settings,
            startup: StartupSettings::load(&app.read(cx).store, !app.read(cx).mode.demo),
            stack: ToastStack::waking(waker.clone()),
            sources,
            throttle: SoundThrottle::default(),
            urgent_repeats: UrgentRepeats::default(),
            windows: HashMap::new(),
            opening: HashSet::new(),
            call_windows: HashMap::new(),
            call_opening: HashSet::new(),
            ring_tone: None,
            ringback: None,
            reconnecting: None,
            preview: None,
            demo_mode: app.read(cx).mode.demo,
            pill: None,
            pill_opening: false,
            hover_hold: false,
            unread_mentions: HashSet::new(),
            org_message_owners: BTreeMap::new(),
            tray,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            launcher_badge: (!app.read(cx).mode.demo).then(|| {
                platform::LauncherBadge::start(Self::badge_count(
                    app.read(cx),
                    activity.read(cx),
                    cx,
                ))
            }),
            #[cfg(target_os = "linux")]
            desktop: if app.read(cx).mode.demo {
                None
            } else {
                DesktopNotifications::start(waker.clone())
            },
            #[cfg(target_os = "linux")]
            desktop_actions: false,
            #[cfg(target_os = "linux")]
            desktop_close: Vec::new(),
            #[cfg(target_os = "linux")]
            desktop_published: HashSet::new(),
            #[cfg(target_os = "linux")]
            desktop_history: Default::default(),
            #[cfg(target_os = "linux")]
            desktop_targets: Default::default(),
            #[cfg(target_os = "linux")]
            desktop_withdraw: Vec::new(),
            #[cfg(target_os = "linux")]
            desktop_avatar_cache: HashMap::new(),
            last_tray_presence,
            app_icon,
            shown_badge: None,
            shown_mention_dot: false,
            animations: platform::animations_enabled(),
            calls,
            homes,
            app,
            activity,
            _activity_observation: activity_observation,
            _appearance_observation: appearance_observation,
            _locale_observation: locale_observation,
            _agent_subscription: agent_subscription,
            waker,
        };
        cx.spawn(async move |this, cx| {
            let mut delay = TICK;
            loop {
                let timer = cx.background_executor().timer(delay);
                wakes.sleep_or_wake(timer).await;
                let next = this.update(cx, |center, cx| {
                    center.tick(cx);
                    center.next_tick_delay(cx)
                });
                match next {
                    Ok(next) => delay = next,
                    Err(_) => break,
                }
            }
        })
        .detach();
        if !center.demo_mode {
            center.prefetch_sounds(cx);
        }
        if center.app.read(cx).mode.demo {
            if demo_scene().is_none() {
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(DEMO_SPEC_DELAY).await;
                    this.update(cx, |center, cx| center.show_demo_toasts(cx))
                        .ok();
                })
                .detach();
            }
            if let Some(delay) = demo_ring_delay() {
                let app = center.app.clone();
                let video =
                    std::env::var(DEMO_RING_KIND_ENV).is_ok_and(|kind| kind.trim() == "video");
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(delay).await;
                    app.update(cx, |state, cx| {
                        if video {
                            state.demo_incoming_video_ring(cx)
                        } else {
                            state.demo_incoming_ring(cx)
                        }
                    });
                })
                .detach();
            }
            if let Some(scene) = demo_scene() {
                let app = center.app.clone();
                cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(DEMO_SCENE_DELAY).await;
                    app.update(cx, |state, cx| state.start_demo_scene(scene, cx));
                })
                .detach();
            }
        }
        center
    }

    pub fn app(&self) -> &Entity<AppState> {
        &self.app
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn model(&self, id: u64) -> Option<&ToastModel> {
        self.stack.get(id)
    }

    pub fn queued_count(&self) -> usize {
        self.stack.queued_count()
    }

    pub fn stack_opacity(&self) -> f32 {
        let now = Instant::now();
        self.stack
            .visible()
            .iter()
            .map(|toast| toast.opacity(now))
            .fold(0., f32::max)
    }

    fn animated(&self, duration: Duration) -> Duration {
        if self.animations {
            duration
        } else {
            Duration::ZERO
        }
    }

    pub fn directory<'a>(&self, cx: &'a App) -> &'a Directory {
        &self.app.read(cx).directory
    }

    pub fn reply_text(&self, id: u64) -> Option<String> {
        self.stack.get(id).map(|toast| toast.reply_text.clone())
    }

    pub fn startup(&self) -> StartupSettings {
        self.startup
    }

    pub fn set_auto_start(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if !self.demo_mode
            && let Err(error) = autostart::set_enabled(&crate::app_name(), enabled)
        {
            self.app.update(cx, |state, cx| {
                state.raise_notice(
                    tr_with("notify.auto_start_failed", &[("error", &error.to_string())]),
                    None,
                    cx,
                )
            });
            return;
        }
        self.startup.auto_start = enabled;
        cx.notify();
    }

    pub fn set_open_in_background(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.startup.open_in_background = enabled;
        self.startup.save_background(&self.app.read(cx).store);
        cx.notify();
    }

    /// Points at a main window reopened from the tray.
    pub fn attach_main_window(&mut self, window: &mut Window) {
        self.main_window = window.window_handle();
        self.main_native = platform::native_handle(window);
        platform::set_window_icon(window, self.app_icon.png());
    }

    pub fn start_in_background(&self, window: &mut Window, cx: &mut App) {
        match (&self.tray, self.main_native) {
            (Some(_), Some(native)) => platform::hide_window(native),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            (Some(_), None) => crate::main_window::hide(cx),
            _ => window.minimize_window(),
        }
        let _ = cx;
    }

    /// True when the close is handled here (window hidden natively). On Linux the
    /// window closes for real and the app stays in the tray.
    pub fn intercept_close(&self, cx: &mut App) -> bool {
        match (self.settings.close_to_tray, &self.tray, self.main_native) {
            (true, Some(_), Some(native)) => {
                platform::hide_window(native);
                true
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            (true, Some(_), None) => {
                crate::main_window::mark_hiding(cx);
                false
            }
            _ => {
                let _ = cx;
                false
            }
        }
    }

    pub fn update_settings(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        let previous = self.settings.sounds.clone();
        change(&mut self.settings);
        settings::save(&self.app.read(cx).store, &self.settings);
        self.show_in_tray(self.settings.show_in_tray, cx);
        self.sync_tray(cx);
        if self.settings.sounds != previous {
            let updated = self.settings.sounds.clone();
            self.app.update(cx, |state, cx| {
                state.save_sound_settings(previous, updated, cx)
            });
            self.prefetch_sounds(cx);
        }
        cx.notify();
    }

    /// The notification settings of the account `state` belongs to: what it saved locally, and
    /// the Teams settings of that account.
    fn settings_of(state: &Entity<AppState>, cx: &App) -> Settings {
        let state = state.read(cx);
        let mut settings = settings::load(&state.store);
        settings.account = state.account_chat_settings().notifications;
        if let Some(sounds) = state.account_sounds.clone() {
            settings.sounds = sounds;
        }
        settings
    }

    fn same_account(&self, a: &Entity<AppState>, b: &Entity<AppState>, cx: &App) -> bool {
        a == b || a.read(cx).account == b.read(cx).account
    }

    /// The settings a toast from `source` follows: the shown account's, or its own account's
    /// mute and sound rules when the window shows another account.
    fn settings_for(&self, source: &Entity<AppState>, cx: &App) -> Settings {
        if self.same_account(&self.app, source, cx) {
            return self.settings.clone();
        }
        Self::settings_of(source, cx)
    }

    fn on_account_notifications(&mut self, cx: &mut Context<Self>) {
        self.settings.account = self.app.read(cx).account_chat_settings().notifications;
        cx.notify();
    }

    fn on_account_sounds(&mut self, cx: &mut Context<Self>) {
        let Some(account) = self.app.read(cx).account_sounds.clone() else {
            return;
        };
        if account == self.settings.sounds {
            return;
        }
        self.settings.sounds = account;
        settings::save(&self.app.read(cx).store, &self.settings);
        self.sync_tray(cx);
        if !self.demo_mode {
            self.prefetch_sounds(cx);
        }
        cx.notify();
    }

    fn prefetch_sounds(&self, cx: &App) {
        let sounds = &self.settings.sounds;
        let chosen = [
            sounds.notification_sound_type.file_name(),
            sounds.urgent_sound_type.file_name(),
            sounds.ringtones.regular.file_name(),
            Ringtone::Beep.file_name(),
        ];
        let call_tones = CallTone::ALL.map(CallTone::file_name);
        sound_cache::prefetch(&chosen, cx);
        sound_cache::prefetch(&call_tones, cx);
    }

    pub fn preview_sound(&mut self, file_name: &'static str, cx: &mut Context<Self>) {
        self.preview = Some(sound_cache::start(file_name, false, cx));
    }

    fn play_notification_sound(&self, cx: &App) {
        let file_name = self.settings.sounds.notification_sound_type.file_name();
        sound_cache::play(file_name, cx);
    }

    /// The window shows `state` now: selection, badge and tray follow it.
    pub fn show(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        self.watch_org(state, cx);
        let other_account = !self.same_account(&self.app, state, cx);
        self.app = state.clone();
        if other_account {
            self.settings = Self::settings_of(state, cx);
            self.show_in_tray(self.settings.show_in_tray, cx);
            if !self.demo_mode {
                self.prefetch_sounds(cx);
            }
        }
        if let Some(activity) = crate::views::shell::activity_for(state, cx) {
            self.use_activity(activity, cx);
        }
        self.on_selection(cx);
        self.sync_tray(cx);
    }

    /// Call sounds and the call's tray state follow the org that holds the call.
    pub fn follow_call(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        if self.calls != *state {
            self.calls = state.clone();
            self.sync_call_sounds(cx);
        }
    }

    /// The badge counts the activity feed of the org the window shows.
    pub fn use_activity(&mut self, activity: Entity<ActivityCenter>, cx: &mut Context<Self>) {
        self._activity_observation = cx.observe(&activity, |this, _, cx| this.refresh_badge(cx));
        self.activity = activity;
        self.refresh_badge(cx);
    }

    /// Rings and meeting reminders of another loaded account, beside its new chat messages.
    pub fn watch_account(&mut self, home: &Entity<AppState>, cx: &mut Context<Self>) {
        if !self.homes.contains(home) {
            self.homes.push(home.clone());
        }
        self.watch_org(home, cx);
    }

    /// The home org whose ring `ring_id` is.
    pub fn ring_owner(&self, ring_id: u64, cx: &App) -> Option<Entity<AppState>> {
        self.homes
            .iter()
            .find(|home| home.read(cx).rings.get(ring_id).is_some())
            .cloned()
    }

    /// The home org whose meeting reminder `toast_id` is.
    pub fn meeting_owner(&self, toast_id: u64, cx: &App) -> Option<Entity<AppState>> {
        self.homes
            .iter()
            .find(|home| home.read(cx).meeting_toasts.get(toast_id).is_some())
            .cloned()
    }

    /// Stops watching `state`: a closed guest org, or an org of a closed account, whose rings
    /// and meeting reminders go too when it is the account's home org.
    pub fn forget_org(&mut self, state: &Entity<AppState>) {
        self.sources.retain(|source| source.state != *state);
        self.homes.retain(|home| home != state);
    }

    /// Toasts for the new chat messages of another loaded org, beside the ones of the org the window shows.
    pub fn watch_org(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        if !self.sources.iter().any(|source| source.state == *state) {
            self.sources.push(Source::watch(state, cx));
        }
    }

    fn on_app_event(
        &mut self,
        source: &Entity<AppState>,
        event: &AppEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            AppEvent::Messages(conversation_id) => self.on_messages(source, conversation_id, cx),
            AppEvent::OrgMessage(message) => self.present_org_message(source, message, cx),
            AppEvent::Ring if self.homes.contains(source) => self.on_rings_changed(cx),
            AppEvent::MeetingReminder if self.homes.contains(source) => {
                self.on_meeting_reminder(cx)
            }
            AppEvent::MeetingChime if self.homes.contains(source) => self.on_meeting_chime(cx),
            AppEvent::CallTone(tone) if *source == self.calls => self.on_call_tone(*tone, cx),
            AppEvent::Call if *source == self.calls => self.sync_call_sounds(cx),
            _ if *source != self.app => {}
            AppEvent::Selection => self.on_selection(cx),
            AppEvent::Sidebar => self.refresh_badge(cx),
            AppEvent::Directory | AppEvent::Status => self.sync_tray(cx),
            AppEvent::SoundSettings => self.on_account_sounds(cx),
            AppEvent::ChatSettings => self.on_account_notifications(cx),
            AppEvent::FollowedStatus { user_id, text } => {
                self.present_status_change(user_id, &text, cx)
            }
            _ => {}
        }
        // Rings, reminders, calls and calendar edits need the tick; presence, typing,
        // draft and image events are frequent and never do.
        if !matches!(
            event,
            AppEvent::Directory | AppEvent::Typing | AppEvent::LocalPreviews | AppEvent::Images(_)
        ) {
            self.waker.wake();
        }
    }

    fn on_selection(&mut self, cx: &mut Context<Self>) {
        let selected = self
            .app
            .read(cx)
            .selection
            .as_ref()
            .map(|selection| selection.conversation_id().to_owned());
        if let Some(conversation_id) = selected {
            self.unread_mentions.remove(&conversation_id);
            self.stack.remove_conversation(&conversation_id);
            self.urgent_repeats.stop_conversation(&conversation_id);
        }
        self.refresh_badge(cx);
    }

    fn on_messages(
        &mut self,
        source: &Entity<AppState>,
        conversation_id: &str,
        cx: &mut Context<Self>,
    ) {
        let own_elsewhere = self
            .sources
            .iter()
            .filter(|known| known.state != *source)
            .filter_map(|known| known.state.read(cx).directory.me.as_ref())
            .map(|me| me.user_id.clone())
            .collect();
        let Some(tracker) = self
            .sources
            .iter_mut()
            .find(|known| known.state == *source)
            .map(|known| &mut known.tracker)
        else {
            return;
        };
        tracker.set_own_elsewhere(own_elsewhere);
        let state = source.read(cx);
        let my_user_id = state.directory.me.as_ref().map(|me| me.user_id.clone());
        let found = tracker.collect(
            &state.store,
            &state.sidebar,
            my_user_id.as_deref(),
            &state.late_arrivals,
            conversation_id,
        );
        for incoming in found {
            self.handle_incoming_from(source, incoming, cx);
        }
        self.refresh_badge(cx);
    }

    fn environment(&self, conversation_id: &str, cx: &mut Context<Self>) -> Environment {
        let state = self.app.read(cx);
        let selected = !state.conversation_covered
            && state
                .selection
                .as_ref()
                .is_some_and(|selection| selection.conversation_id() == conversation_id);
        let own_do_not_disturb = own_do_not_disturb(state);
        let own_busy = own_presence(state) == PresenceKind::Busy;
        let server_in_call = match (state.engine.as_ref(), state.directory.me.as_ref()) {
            (Some(engine), Some(me)) => data::in_call(engine, &me.user_id),
            _ => false,
        };
        let call = self.calls.read(cx).call.as_ref();
        let in_call = in_call(server_in_call, call.map(|call| &call.model));
        let paused = state.notifications_paused(chrono::Utc::now());
        Environment {
            chat_in_foreground: selected && self.main_window_active(cx),
            system_quiet: platform::system_quiet(),
            own_do_not_disturb,
            paused,
            own_busy,
            in_call,
        }
    }

    fn main_window_active(&self, cx: &mut Context<Self>) -> bool {
        self.main_window
            .update(cx, |_, window, _| window.is_window_active())
            .unwrap_or(false)
    }

    pub fn handle_incoming(&mut self, incoming: Incoming, cx: &mut Context<Self>) {
        let app = self.app.clone();
        self.handle_incoming_from(&app, incoming, cx);
    }

    fn handle_incoming_from(
        &mut self,
        source: &Entity<AppState>,
        mut incoming: Incoming,
        cx: &mut Context<Self>,
    ) {
        incoming.chat.desktop = source
            .read(cx)
            .chat_desktop_notifications(&incoming.conversation_id);
        let bubble_text = match &incoming.preview {
            Preview::Text(text) => text.replace('\n', " "),
            Preview::Image => tr("notify.sent_picture"),
        };
        source.update(cx, |state, cx| {
            state.note_call_chat_message(
                &incoming.conversation_id,
                &incoming.message_id,
                incoming.sender_id.clone(),
                &incoming.sender_name,
                &bubble_text,
                cx,
            )
        });
        let environment = self.environment(&incoming.conversation_id, cx);
        if !environment.chat_in_foreground && incoming.mentions_me {
            self.unread_mentions
                .insert(incoming.conversation_id.clone());
        }
        let settings = self.settings_for(source, cx);
        // An org turned off still has its call chat and its unread mentions, but no toast,
        // sound or flash.
        let decision = if org_turned_on(source, None, cx) {
            decide(&settings, &incoming, environment)
        } else {
            SILENT
        };
        self.present(source, &incoming, decision, cx);
        if !environment.chat_in_foreground {
            self.urgent_repeats.track(&incoming, Utc::now());
            self.waker.wake();
        }
        if should_flash(&settings, decision.toast, self.main_window_active(cx))
            && let Some(native) = self.main_native
        {
            platform::flash(native);
        }
    }

    fn present(
        &mut self,
        source: &Entity<AppState>,
        incoming: &Incoming,
        decision: Decision,
        cx: &mut Context<Self>,
    ) {
        if !decision.toast {
            return;
        }
        let now = Instant::now();
        let outcome = self.stack.push(incoming, now);
        let org = (*source != self.app)
            .then(|| source.read(cx).orgs.current().cloned())
            .flatten();
        let source = source.clone();
        if let Some(model) = self.stack.get_mut(outcome.id) {
            model.time = crate::format::clock_label(&chrono::Local::now());
            model.org = org;
            model.source = Some(source.clone());
        }
        let throttle_allows = self.throttle.allow(&incoming.conversation_id, now);
        let audible =
            outcome.plays_sound(throttle_allows) || (decision.urgent_sound && throttle_allows);
        if decision.sound && audible && !self.app.read(cx).mode.demo {
            let sounds = self.settings_for(&source, cx).sounds;
            let file_name = if decision.urgent_sound {
                sounds.urgent_sound_type.file_name()
            } else {
                sounds.notification_sound_type.file_name()
            };
            sound_cache::play(file_name, cx);
        }
        if let Some(user_id) = incoming.sender_id.clone() {
            source.update(cx, |state, cx| state.request_avatars(vec![user_id], cx));
        }
        self.sync_windows(cx);
    }

    fn own_feature_decision(&self, cx: &mut Context<Self>) -> Decision {
        let environment = self.environment("", cx);
        decide_proposal(
            &self.settings,
            teams_core::DesktopNotifications::MatchAllChats,
            environment,
        )
    }

    fn present_org_message(
        &mut self,
        source: &Entity<AppState>,
        message: &OrgMessage,
        cx: &mut Context<Self>,
    ) {
        if !org_turned_on(source, Some(&message.org), cx) {
            return;
        }
        let decision = self.own_feature_decision(cx);
        if !decision.toast {
            return;
        }
        let now = Instant::now();
        let id = self.stack.push_org_message(message, now);
        self.org_message_owners.insert(id, source.clone());
        while self.org_message_owners.len() > ORG_MESSAGE_OWNERS {
            self.org_message_owners.pop_first();
        }
        if let Some(model) = self.stack.get_mut(id) {
            model.time = crate::format::clock_label(&chrono::Local::now());
        }
        if decision.sound && self.throttle.allow(&message.conversation_id, now) {
            self.play_notification_sound(cx);
        }
        self.sync_windows(cx);
    }

    fn present_status_change(&mut self, user_id: &str, text: &str, cx: &mut Context<Self>) {
        if !self.own_feature_decision(cx).toast {
            return;
        }
        let (name, conversation_id) = {
            let state = self.app.read(cx);
            let name = state
                .followed_presence
                .iter()
                .find(|person| person.user_id == user_id)
                .map(|person| person.name.clone())
                .unwrap_or_default();
            (
                name,
                state.one_on_one_chat_with(user_id).unwrap_or_default(),
            )
        };
        let id =
            self.stack
                .push_status_change(user_id, &name, text, &conversation_id, Instant::now());
        if let Some(model) = self.stack.get_mut(id) {
            model.time = crate::format::clock_label(&chrono::Local::now());
        }
        let user_id = user_id.to_owned();
        self.app
            .update(cx, |state, cx| state.request_avatars(vec![user_id], cx));
        self.sync_windows(cx);
    }

    pub fn present_agent_run(&mut self, run: &AgentRun, cx: &mut Context<Self>) {
        let decision = self.own_feature_decision(cx);
        if !decision.toast {
            return;
        }
        let failed = matches!(run.state, RunState::Failed { .. });
        let title_key = if failed {
            "notify.agent_failed"
        } else {
            "notify.agent_finished"
        };
        let body = if failed {
            run.shown_step()
        } else {
            first_lines(&run.final_text, AGENT_BODY_LINES)
        };
        let toast = AgentToast {
            kind: AgentToastKind::Run {
                run_id: run.id,
                // Empty when the agent cannot open a session, so the toast offers no "Open session".
                session_id: if crate::agents::can_open_session(&run.session_id, cx) {
                    run.session_id.clone()
                } else {
                    String::new()
                },
                failed,
            },
            header: format!(
                "{} - {} - {}",
                run.action_label,
                run.agent_name,
                run.elapsed_text()
            ),
            title: tr_with(
                title_key,
                &[
                    ("agent", run.agent_name.as_str()),
                    ("action", run.action_label.as_str()),
                    ("sender", run.sender_name.as_str()),
                ],
            ),
            body: if body.is_empty() {
                tr("notify.agent_done")
            } else {
                body
            },
        };
        let now = Instant::now();
        let id = self
            .stack
            .push_agent(toast, &run.conversation_id, &run.message_id, now);
        if let Some(model) = self.stack.get_mut(id) {
            model.time = crate::format::clock_label(&chrono::Local::now());
        }
        if decision.sound && !self.app.read(cx).mode.demo {
            self.play_notification_sound(cx);
        }
        self.sync_windows(cx);
    }

    pub fn agent_toast_follow_up(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(agent) = self.stack.get(id).and_then(|toast| toast.agent.clone()) else {
            return;
        };
        self.drop_toast(id, cx);
        match agent.kind {
            AgentToastKind::Run {
                run_id,
                failed: true,
                ..
            } => crate::agents::retry_run(run_id, cx),
            AgentToastKind::Run { session_id, .. } => crate::agents::open_session(&session_id, cx),
            AgentToastKind::Proposal { .. } => {}
        }
    }

    fn on_proposals(&mut self, cx: &mut Context<Self>) {
        let pending = agent_api::pending_proposals(cx);
        let unseen: HashSet<&str> = pending
            .iter()
            .filter(|proposal| !proposal.seen)
            .map(|proposal| proposal.id.as_str())
            .collect();
        let resolved: Vec<u64> = self
            .stack
            .ids()
            .into_iter()
            .filter(|id| {
                self.stack
                    .get(*id)
                    .and_then(|toast| toast.agent.as_ref()?.proposal_id())
                    .is_some_and(|proposal_id| !unseen.contains(proposal_id))
            })
            .collect();
        for id in resolved {
            self.drop_toast(id, cx);
        }
        let arrived: Vec<PendingProposal> = pending
            .iter()
            .filter(|proposal| {
                !self.known_proposals.contains(&proposal.id)
                    && !proposal.seen
                    && proposal.created_at >= self.started_at
            })
            .cloned()
            .collect();
        self.known_proposals = pending.into_iter().map(|proposal| proposal.id).collect();
        for proposal in arrived {
            self.present_proposal(&proposal, cx);
        }
        self.refresh_badge(cx);
    }

    fn present_proposal(&mut self, proposal: &PendingProposal, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let desktop = state.chat_desktop_notifications(&proposal.conversation_id);
        let conversation =
            agent_api::pending::conversation_label(&state.sidebar, &proposal.conversation_id);
        let environment = self.environment(&proposal.conversation_id, cx);
        let decision = decide_proposal(&self.settings, desktop, environment);
        if !decision.toast {
            return;
        }
        let toast = AgentToast {
            kind: AgentToastKind::Proposal {
                proposal_id: proposal.id.clone(),
            },
            header: conversation.unwrap_or_else(|| proposal.agent.to_owned()),
            title: proposal.title(),
            body: proposal.detail(),
        };
        let id = self.stack.push_agent(
            toast,
            &proposal.conversation_id,
            proposal.jump_message_id(),
            Instant::now(),
        );
        if let Some(model) = self.stack.get_mut(id) {
            model.time = crate::format::clock_label(&chrono::Local::now());
        }
        if decision.sound && !self.demo_mode {
            self.play_notification_sound(cx);
        }
        if should_flash(&self.settings, decision.toast, self.main_window_active(cx))
            && let Some(native) = self.main_native
        {
            platform::flash(native);
        }
        self.sync_windows(cx);
    }

    fn visible_ids(&self) -> Vec<u64> {
        self.stack.visible().iter().map(|toast| toast.id).collect()
    }

    fn work_area(&self, cx: &App) -> WorkArea {
        if let Some(area) = self.main_native.and_then(platform::work_area) {
            return area;
        }
        let bounds = cx
            .primary_display()
            .map(|display| display.bounds())
            .unwrap_or_else(|| Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(720.))));
        WorkArea {
            left: f32::from(bounds.origin.x) as i32,
            top: f32::from(bounds.origin.y) as i32,
            right: f32::from(bounds.origin.x + bounds.size.width) as i32,
            bottom: f32::from(bounds.origin.y + bounds.size.height) as i32,
            scale: 1.,
        }
    }

    fn call_toasts(&self, cx: &App) -> Vec<(CallToast, f32)> {
        let in_call = self.calls.read(cx).call.is_some();
        let homes: Vec<&AppState> = self.homes.iter().map(|home| home.read(cx)).collect();
        let rings = homes.iter().flat_map(|state| {
            state
                .rings
                .ringing()
                .map(|entry| (CallToast::Ring(entry.ring.ring_id), ring_height(in_call)))
        });
        let meetings = homes.iter().flat_map(|state| {
            state
                .meeting_toasts
                .entries()
                .iter()
                .map(|toast| (CallToast::Meeting(toast.id), MEETING_HEIGHT))
        });
        rings.chain(meetings).collect()
    }
}

#[cfg(any(target_os = "linux", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallCardMode {
    /// Try only a Wayland layer-shell card (no plain toplevel fallback). When the compositor
    /// supports layer-shell (KDE, Hyprland, sway), the anchored card is the sole alert; when it
    /// refuses layer-shell (GNOME, Niri), the desktop notification with actions is the sole alert.
    LayerShellOnly,
    /// Do not open unanchored plain-window cards: the desktop notification daemon advertises
    /// `actions` and the compositor cannot anchor cards on top (X11 or layer-shell refused).
    DesktopOnly,
    /// Open in-app call and meeting cards (with plain-window fallback) because no desktop
    /// notification daemon with `actions` is available.
    CardWithFallback,
}

#[cfg(any(target_os = "linux", test))]
fn call_card_mode(
    wayland: bool,
    layer_shell_refused: bool,
    desktop_supports_actions: bool,
) -> CallCardMode {
    if !desktop_supports_actions {
        return CallCardMode::CardWithFallback;
    }
    if wayland && !layer_shell_refused {
        CallCardMode::LayerShellOnly
    } else {
        CallCardMode::DesktopOnly
    }
}

#[cfg(any(target_os = "linux", test))]
fn call_cards_while_desktop_connected(toasts: &[(CallToast, f32)]) -> Vec<(CallToast, f32)> {
    toasts
        .iter()
        .copied()
        .filter(|(key, _)| matches!(key, CallToast::Ring(_) | CallToast::Meeting(_)))
        .collect()
}

impl NotificationCenter {
    #[cfg(target_os = "linux")]
    fn desktop_supports_actions(&self) -> bool {
        self.desktop
            .as_ref()
            .is_some_and(DesktopNotifications::supports_actions)
    }

    #[cfg(target_os = "linux")]
    fn call_card_mode(&self, cx: &App) -> CallCardMode {
        call_card_mode(
            cx.compositor_name() == "Wayland",
            LAYER_SHELL_REFUSED.load(Ordering::Relaxed),
            self.desktop_supports_actions(),
        )
    }

    /// On Linux with a notification service connected, each call or meeting alerts once:
    /// - On layer-shell compositors (KDE, Hyprland, sway), the anchored corner card is the alert
    ///   and its desktop banner is suppressed.
    /// - On GNOME, Niri, and X11 where a card would be an unanchored plain window, the desktop
    ///   notification is the sole alert when the daemon advertises `actions`; the card remains
    ///   the fallback when no daemon with `actions` is connected.
    #[cfg(target_os = "linux")]
    fn card_is_the_alert(&self, key: CallToast) -> bool {
        self.call_opening.contains(&key)
            || self
                .call_windows
                .get(&key)
                .is_some_and(|window| window.anchored.is_some())
    }

    #[cfg(target_os = "linux")]
    fn sync_ring_cards(&mut self, cx: &mut Context<Self>) {
        if self.call_card_mode(cx) == CallCardMode::DesktopOnly {
            let stale: Vec<CallToast> = self.call_windows.keys().copied().collect();
            for key in stale {
                self.close_call_window(key, cx);
            }
            return;
        }
        let rings = call_cards_while_desktop_connected(&self.call_toasts(cx));
        let stale: Vec<CallToast> = self
            .call_windows
            .keys()
            .copied()
            .filter(|key| !rings.iter().any(|(toast, _)| toast == key))
            .collect();
        for key in stale {
            self.close_call_window(key, cx);
        }
        let area = self.work_area(cx);
        let heights: Vec<f32> = rings.iter().map(|(_, height)| *height).collect();
        let slots = layout::stack_slots(area, self.settings.corner, &heights, false);
        for ((key, _), slot) in rings.iter().zip(slots.toasts.iter()) {
            self.place_call_toast(*key, *slot, area, cx);
        }
    }

    fn finish_ring_card(&mut self, ring_id: u64, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        {
            let still_ringing = self.homes.iter().any(|home| {
                home.read(cx)
                    .rings
                    .ringing()
                    .any(|entry| entry.ring.ring_id == ring_id)
            });
            if !still_ringing {
                self.queue_desktop_close(DesktopKey::Ring(ring_id));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = ring_id;
        self.sync_windows(cx);
    }

    fn sync_windows(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        if self.desktop.is_some() {
            // Cards first: a card still opening holds back its banner.
            self.sync_ring_cards(cx);
            self.sync_desktop(cx);
            return;
        }
        let visible = self.visible_ids();
        let stale: Vec<u64> = self
            .windows
            .keys()
            .filter(|id| !visible.contains(id))
            .copied()
            .collect();
        for id in stale {
            self.close_window(id, cx);
        }
        let call_toasts = self.call_toasts(cx);
        let stale_call_toasts: Vec<CallToast> = self
            .call_windows
            .keys()
            .filter(|key| !call_toasts.iter().any(|(toast, _)| toast == *key))
            .copied()
            .collect();
        for key in stale_call_toasts {
            self.close_call_window(key, cx);
        }
        let area = self.work_area(cx);
        let mut heights: Vec<f32> = self
            .stack
            .visible()
            .iter()
            .map(|toast| {
                let lines = match &toast.agent {
                    Some(agent) => wrapped_lines(&agent.body, layout::AGENT_BODY_WIDTH, cx),
                    None => {
                        preview_lines(&describe(toast, shows_preview(&self.settings)).preview, cx)
                    }
                };
                layout::toast_height(toast, lines)
            })
            .collect();
        heights.extend(call_toasts.iter().map(|(_, height)| *height));
        let with_hide_all = visible.len() > 1 || self.stack.queued_count() > 0;
        let slots = layout::stack_slots(area, self.settings.corner, &heights, with_hide_all);
        for (id, slot) in visible.iter().zip(slots.toasts.iter()) {
            self.place_toast(*id, *slot, area, cx);
        }
        for ((key, _), slot) in call_toasts
            .iter()
            .zip(slots.toasts.iter().skip(visible.len()))
        {
            self.place_call_toast(*key, *slot, area, cx);
        }
        self.sync_pill(slots.pill, area, cx);
    }

    fn place_call_toast(
        &mut self,
        key: CallToast,
        slot: Slot,
        area: WorkArea,
        cx: &mut Context<Self>,
    ) {
        let Some(window) = self.call_windows.get(&key) else {
            self.open_call_window(key, slot, area, cx);
            return;
        };
        // The stack moved under a card that cannot move: it opens again in its new slot.
        if window.anchored.is_some_and(|anchored| anchored != slot) {
            self.close_call_window(key, cx);
            if !self.call_windows.contains_key(&key) {
                self.open_call_window(key, slot, area, cx);
            }
            return;
        }
        if let Some(native) = window.native {
            let offset = self.slide_offset(window.opened, area);
            window.place(native, slot, slot.x + offset, cx);
        }
    }

    fn open_call_window(
        &mut self,
        key: CallToast,
        slot: Slot,
        area: WorkArea,
        cx: &mut Context<Self>,
    ) {
        if !self.call_opening.insert(key) {
            return;
        }
        let options = ring_card_options(slot, area);
        // A Wayland client cannot place its own window, so the card goes on the layer shell
        // where the compositor has one (KDE, wlroots). When the desktop notification daemon
        // supports `actions`, do not fall back to an unanchored plain window that duplicates the
        // banner on GNOME/Niri/X11.
        #[cfg(target_os = "linux")]
        let (options, fallback, layered) = match self.call_card_mode(cx) {
            CallCardMode::DesktopOnly => {
                self.call_opening.remove(&key);
                return;
            }
            CallCardMode::LayerShellOnly => {
                let corner = self.settings.corner;
                (corner_card_options(slot, area, corner), None, true)
            }
            CallCardMode::CardWithFallback => {
                if cx.compositor_name() == "Wayland" && !LAYER_SHELL_REFUSED.load(Ordering::Relaxed)
                {
                    let corner = self.settings.corner;
                    (corner_card_options(slot, area, corner), Some(options), true)
                } else {
                    (options, None, false)
                }
            }
        };
        #[cfg(not(target_os = "linux"))]
        let (fallback, layered) = (None, false);
        #[cfg(target_os = "linux")]
        let has_fallback = fallback.is_some();
        open_popup_or(
            options,
            fallback,
            cx,
            move |center, _, cx| match key {
                CallToast::Ring(ring_id) => {
                    AnyView::from(cx.new(|cx| RingView::new(center, ring_id, cx)))
                }
                CallToast::Meeting(toast_id) => {
                    AnyView::from(cx.new(|cx| MeetingToastView::new(center, toast_id, cx)))
                }
            },
            move |this, window, cx| {
                this.call_opening.remove(&key);
                #[cfg(target_os = "linux")]
                if layered
                    && window
                        .as_ref()
                        .map_or(!has_fallback, |opened| opened.fallback)
                {
                    LAYER_SHELL_REFUSED.store(true, Ordering::Relaxed);
                }
                if let Some(mut window) = window {
                    // A layer surface keeps the margins it opened with.
                    if layered && !window.fallback {
                        window.anchored = Some(slot);
                    }
                    #[cfg(target_os = "linux")]
                    if window.anchored.is_none()
                        && this.call_card_mode(cx) == CallCardMode::DesktopOnly
                    {
                        let _ = window
                            .handle
                            .update(cx, |_, window, _| window.remove_window());
                    } else {
                        this.call_windows.insert(key, window);
                    }
                    #[cfg(not(target_os = "linux"))]
                    this.call_windows.insert(key, window);
                }
                // Only an anchored card replaces the banner: publish it for a window or no card.
                #[cfg(target_os = "linux")]
                if this.desktop.is_some() {
                    this.sync_desktop(cx);
                }
                #[cfg(not(target_os = "linux"))]
                let _ = cx;
            },
        );
    }

    fn close_call_window(&mut self, key: CallToast, cx: &mut Context<Self>) {
        let closed = self.call_windows.get(&key).is_some_and(|window| {
            window
                .handle
                .update(cx, |_, window, _| window.remove_window())
                .is_ok()
                || !window_is_open(window.handle.window_id(), cx)
        });
        if closed {
            self.call_windows.remove(&key);
        }
    }

    fn on_meeting_reminder(&mut self, cx: &mut Context<Self>) {
        if self
            .homes
            .iter()
            .any(|home| !home.read(cx).meeting_toasts.is_empty())
            && !self.main_window_active(cx)
            && let Some(native) = self.main_native
        {
            platform::flash(native);
        }
        self.sync_windows(cx);
        cx.notify();
    }

    fn on_meeting_chime(&mut self, cx: &mut Context<Self>) {
        let busy = self.environment("", cx).busy();
        if meeting_start_sound(&self.settings, busy) && !self.reminders_quiet(cx) && !self.demo_mode
        {
            sound_cache::play(CallTone::MeetingReminder.file_name(), cx);
        }
    }

    fn on_call_tone(&mut self, tone: CallTone, cx: &mut Context<Self>) {
        if !self.demo_mode {
            sound_cache::play(tone.file_name(), cx);
        }
    }

    pub fn join_meeting_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        self.raise_main_window(cx);
        if let Some(owner) = self.meeting_owner(id, cx) {
            owner.update(cx, |state, cx| state.join_meeting_toast(id, cx));
        }
    }

    fn reminders_quiet(&self, cx: &App) -> bool {
        platform::system_quiet() || own_do_not_disturb(self.app.read(cx))
    }

    fn on_rings_changed(&mut self, cx: &mut Context<Self>) {
        let ringing = self
            .homes
            .iter()
            .any(|home| home.read(cx).rings.is_ringing());
        if ringing
            && !self.main_window_active(cx)
            && let Some(native) = self.main_native
        {
            platform::flash(native);
        }
        self.sync_windows(cx);
        self.sync_ring_tone(ringing, cx);
        cx.notify();
    }

    fn sync_ring_tone(&mut self, ringing: bool, cx: &mut Context<Self>) {
        if !ringing || self.demo_mode {
            self.ring_tone = None;
            return;
        }
        if self.ring_tone.is_some() {
            return;
        }
        let environment = self.environment("", cx);
        let native_call = self.calls.read(cx).call.is_some();
        if let Some(ringtone) = ringtone_for(&self.settings, native_call, environment.busy()) {
            self.ring_tone = Some(sound_cache::start(ringtone.file_name(), true, cx));
        }
    }

    fn sync_call_sounds(&mut self, cx: &Context<Self>) {
        let model = self.calls.read(cx).call.as_ref().map(|call| &call.model);
        let ringback = should_ringback(model) && !self.demo_mode;
        let reconnecting =
            model.is_some_and(|model| model.is_reconnecting() && !model.lobby) && !self.demo_mode;
        sync_loop(&mut self.ringback, ringback, CallTone::OutgoingRinging, cx);
        sync_loop(
            &mut self.reconnecting,
            reconnecting,
            CallTone::Reconnecting,
            cx,
        );
    }

    fn slide_offset(&self, opened: Instant, area: WorkArea) -> i32 {
        if !self.animations {
            return 0;
        }
        let progress = (opened.elapsed().as_secs_f32() / SLIDE_DURATION.as_secs_f32()).min(1.);
        let eased = 1. - (1. - progress).powi(3);
        let distance = ((1. - eased) * SLIDE_DISTANCE * area.scale) as i32;
        if self.settings.corner.is_right() {
            distance
        } else {
            -distance
        }
    }

    fn place_toast(&mut self, id: u64, slot: Slot, area: WorkArea, cx: &mut Context<Self>) {
        if !self.windows.contains_key(&id) {
            self.open_toast_window(id, slot, area, cx);
            return;
        }
        let offset = self
            .windows
            .get(&id)
            .map(|window| self.slide_offset(window.opened, area))
            .unwrap_or(0);
        if let Some(window) = self.windows.get(&id)
            && let Some(native) = window.native
        {
            window.place(native, slot, slot.x + offset, cx);
        }
    }

    fn open_toast_window(&mut self, id: u64, slot: Slot, area: WorkArea, cx: &mut Context<Self>) {
        if !self.opening.insert(id) {
            return;
        }
        open_popup(
            popup_options(slot, area),
            cx,
            move |center, window, cx| cx.new(|cx| ToastView::new(center, id, window, cx)),
            move |this, window| {
                this.opening.remove(&id);
                if let Some(window) = window {
                    this.windows.insert(id, window);
                }
            },
        );
    }

    fn sync_pill(&mut self, slot: Option<Slot>, area: WorkArea, cx: &mut Context<Self>) {
        let Some(slot) = slot else {
            if let Some(pill) = self.pill.take() {
                pill.handle
                    .update(cx, |_, window, _| window.remove_window())
                    .ok();
            }
            return;
        };
        if self.pill.is_none() && !self.pill_opening {
            self.pill_opening = true;
            open_popup(
                popup_options(slot, area),
                cx,
                |center, _, cx| cx.new(|cx| PillView::new(center, cx)),
                |this, window| {
                    this.pill_opening = false;
                    this.pill = window;
                },
            );
        }
        if let Some(pill) = self.pill.as_ref()
            && let Some(native) = pill.native
        {
            pill.place(native, slot, slot.x, cx);
        }
    }

    fn close_window(&mut self, id: u64, cx: &mut Context<Self>) {
        let closed = self.windows.get(&id).is_some_and(|window| {
            window
                .handle
                .update(cx, |_, window, _| window.remove_window())
                .is_ok()
                || !window_is_open(window.handle.window_id(), cx)
        });
        if closed {
            self.windows.remove(&id);
        }
    }

    fn drop_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        #[cfg(target_os = "linux")]
        self.queue_desktop_close(DesktopKey::Message(id));
        let fast = self.animated(FAST_FADE);
        self.stack.dismiss(id, Instant::now(), fast);
        cx.notify();
    }

    /// Takes away the toasts of orgs turned off in Settings > Accounts and orgs.
    pub fn drop_turned_off(&mut self, cx: &mut Context<Self>) {
        let gone: Vec<u64> = self
            .stack
            .ids()
            .into_iter()
            .filter(|id| {
                self.stack.get(*id).is_some_and(|toast| {
                    let owner = self.org_toast_owner(*id, toast.source.clone());
                    !org_turned_on(&owner, toast.org.as_ref(), cx)
                })
            })
            .collect();
        for id in gone {
            self.drop_toast(id, cx);
        }
    }

    pub fn hide_all(&mut self, cx: &mut Context<Self>) {
        for id in self.stack.ids() {
            self.drop_toast(id, cx);
        }
    }

    fn sync_hover_hold(&mut self, now: Instant) {
        let any_hovered = self.stack.any_hovered();
        if !any_hovered && !self.hover_hold {
            return;
        }
        if any_hovered {
            let fast = self.animated(FAST_FADE);
            self.stack.restore(now, fast);
        }
        for id in self.stack.ids() {
            if let Some(toast) = self.stack.get_mut(id)
                && !toast.queued
            {
                if any_hovered {
                    toast.timer.pause(now);
                } else if !toast.holds_open() {
                    toast.timer.resume(now);
                }
            }
        }
        self.hover_hold = any_hovered;
    }

    fn is_dismissed(&self, id: u64) -> bool {
        self.stack.get(id).is_none_or(|toast| toast.dismissed)
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let (fade_in, slow) = (self.animated(FADE_IN), self.animated(SLOW_FADE));
        for id in self.stack.expired(now) {
            self.stack.fade_out(id, now, slow);
        }
        for id in self.stack.gone(now) {
            self.stack.remove(id);
        }
        self.stack.promote(now, fade_in);
        self.sync_hover_hold(now);
        if !self.urgent_repeats.is_empty() {
            self.repeat_urgent(cx);
        }
        // Reminders belong to each account's home, but the visible Teams list can be a guest org.
        let utc = Utc::now();
        let shown_guest = (!self.homes.contains(&self.app)).then(|| self.app.clone());
        for org in self.homes.clone().into_iter().chain(shown_guest) {
            if org
                .read(cx)
                .next_live_check()
                .is_none_or(|next| utc >= next)
            {
                org.update(cx, |state, cx| state.tick_live_meetings(utc, cx));
            }
        }
        for home in self.homes.clone() {
            if !home.read(cx).rings.is_empty() {
                home.update(cx, |state, cx| state.tick_rings(cx));
            }
            if home.read(cx).meeting_toasts.is_due_for_check(Utc::now()) {
                let show = !self.reminders_quiet(cx);
                home.update(cx, |state, cx| state.tick_meeting_reminders(show, cx));
            }
        }
        #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
        let mut needs_sync = self.needs_sync(cx);
        #[cfg(target_os = "linux")]
        if self
            .desktop
            .as_ref()
            .is_some_and(DesktopNotifications::failed)
        {
            self.desktop = None;
            self.desktop_actions = false;
            self.desktop_published.clear();
            self.desktop_close.clear();
            self.desktop_withdraw.clear();
            self.desktop_history = Default::default();
            self.desktop_targets = Default::default();
            needs_sync = true;
        } else {
            let actions = self.desktop_supports_actions();
            if actions != self.desktop_actions {
                self.desktop_actions = actions;
                needs_sync = true;
            }
        }
        // Poll desktop actions before sync so dismiss/reply land in the same tick.
        #[cfg(target_os = "linux")]
        if self.desktop.is_some() {
            self.poll_desktop(cx);
        }
        if needs_sync {
            self.sync_windows(cx);
            cx.notify();
        }
        self.poll_tray(cx);
        if single_instance::take_activation() {
            let token = single_instance::take_activation_token();
            self.raise_main_window_for_launch(token, cx);
        }
        self.run_remote_commands(single_instance::take_commands(), cx);
    }

    /// Commands a second start forwarded. An account to open waits until this update ends
    /// ([`crate::loaded_accounts::open_account`]), as opening and showing it update the center.
    pub(crate) fn run_remote_commands(&mut self, commands: Vec<String>, cx: &mut Context<Self>) {
        for command in commands {
            if let Some(RemoteCommand::OpenAccount(name)) = RemoteCommand::decode(&command) {
                crate::loaded_accounts::open_account(&name, cx);
                continue;
            }
            self.calls
                .update(cx, |state, cx| state.run_remote_command(&command, cx));
        }
    }

    /// Anything on screen, opening, ringing or repeating needs the fast tick.
    fn busy(&self, cx: &App) -> bool {
        let state = self.app.read(cx);
        self.needs_sync(cx)
            || !self.opening.is_empty()
            || self.pill_opening
            || !self.call_opening.is_empty()
            || !self.urgent_repeats.is_empty()
            || !state.rings.is_empty()
            || self
                .homes
                .iter()
                .any(|home| !home.read(cx).rings.is_empty())
    }

    /// Windows, sounds or desktop notifications to place or update this tick.
    fn needs_sync(&self, cx: &App) -> bool {
        !self.stack.is_empty()
            || !self.windows.is_empty()
            || self.pill.is_some()
            || !self.call_windows.is_empty()
            || self.homes.iter().any(|home| {
                let state = home.read(cx);
                state.rings.is_ringing() || !state.meeting_toasts.is_empty()
            })
            || self.desktop_pending()
    }

    /// `desktop_published` mirrors the toasts, rings and reminders above: the sync after
    /// the last one goes closes their desktop notifications and empties it.
    #[cfg(target_os = "linux")]
    fn desktop_pending(&self) -> bool {
        self.desktop.is_some()
            && (!self.desktop_close.is_empty()
                || !self.desktop_withdraw.is_empty()
                || !self.desktop_published.is_empty())
    }

    #[cfg(not(target_os = "linux"))]
    fn desktop_pending(&self) -> bool {
        false
    }

    /// Idle, the loop sleeps until the next meeting reminder check, at most [`IDLE_TICK`].
    fn next_tick_delay(&mut self, cx: &mut Context<Self>) -> Duration {
        let busy = self.busy(cx);
        if let Some(line) = self.tick_report.note(busy, Instant::now()) {
            app_base::diagnostics::record(line);
        }
        if busy {
            return TICK;
        }
        let until_reminder = self
            .homes
            .iter()
            .filter_map(|home| home.read(cx).meeting_toasts.next_check())
            .min()
            .and_then(|next| (next - Utc::now()).to_std().ok())
            .unwrap_or_default();
        let until_live = self
            .homes
            .iter()
            .chain((!self.homes.contains(&self.app)).then_some(&self.app))
            .filter_map(|org| org.read(cx).next_live_check())
            .min()
            .map(|next| (next - Utc::now()).to_std().unwrap_or_default())
            .unwrap_or(IDLE_TICK);
        until_reminder.min(until_live).clamp(TICK, IDLE_TICK)
    }

    fn repeat_urgent(&mut self, cx: &mut Context<Self>) {
        let sidebars: Vec<&Sidebar> = self
            .sources
            .iter()
            .map(|source| &source.state.read(cx).sidebar)
            .collect();
        self.urgent_repeats.stop_read(|conversation_id| {
            sidebars
                .iter()
                .flat_map(|sidebar| sidebar.chats.iter())
                .find(|chat| chat.id == conversation_id)
                .and_then(|chat| chat.last_read_at.filter(|_| !chat.unread))
        });
        for incoming in self.urgent_repeats.due(Utc::now()) {
            let environment = self.environment(&incoming.conversation_id, cx);
            if environment.chat_in_foreground {
                self.urgent_repeats
                    .stop_conversation(&incoming.conversation_id);
                continue;
            }
            let source = self.org_of_conversation(&incoming.conversation_id, cx);
            if !org_turned_on(&source, None, cx) {
                self.urgent_repeats
                    .stop_conversation(&incoming.conversation_id);
                continue;
            }
            let settings = self.settings_for(&source, cx);
            let decision = decide(&settings, &incoming, environment);
            // Only a repeat that shows replaces the chat's toasts; a held-back one leaves them.
            if decision.toast {
                self.stack.remove_conversation(&incoming.conversation_id);
            }
            self.present(&source, &incoming, decision, cx);
            if should_flash(&settings, decision.toast, self.main_window_active(cx))
                && let Some(native) = self.main_native
            {
                platform::flash(native);
            }
        }
    }

    /// Only a withdrawal wakes the loop: a wake during a tick would start the next one at
    /// once.
    #[cfg(target_os = "linux")]
    fn withdraw_desktop(&mut self, withdraw: Vec<String>) {
        if self.desktop.is_some() && !withdraw.is_empty() {
            self.desktop_withdraw.extend(withdraw);
            self.waker.wake();
        }
    }

    #[cfg(target_os = "linux")]
    fn queue_desktop_close(&mut self, key: DesktopKey) {
        if self.desktop.is_none() {
            return;
        }
        self.desktop_close.push(key.replace_token());
        self.waker.wake();
    }

    #[cfg(target_os = "linux")]
    fn message_labels() -> MessageLabels {
        MessageLabels {
            mark_read: crate::i18n::tr("notify.mark_read"),
            reply: crate::i18n::tr("notify.reply"),
        }
    }

    #[cfg(target_os = "linux")]
    fn ring_labels() -> RingLabels {
        RingLabels {
            decline: crate::i18n::tr("notify.decline"),
            accept: crate::i18n::tr("notify.accept"),
            audio: crate::i18n::tr("notify.audio"),
            video: crate::i18n::tr("notify.video"),
        }
    }

    #[cfg(target_os = "linux")]
    fn meeting_labels() -> MeetingLabels {
        MeetingLabels {
            join: crate::i18n::tr("notify.join"),
            snooze: crate::i18n::tr("notify.snooze"),
        }
    }

    #[cfg(target_os = "linux")]
    fn to_bus(
        payload: DesktopPayload,
        image: Option<NotificationImage>,
        message_count: Option<u32>,
    ) -> BusNotification {
        BusNotification {
            logical_key: payload.key.replace_token(),
            message_count,
            replace_key: payload.replace_key,
            summary: payload.summary,
            body: payload.body,
            actions: payload
                .actions
                .into_iter()
                .map(|action| (action.id.to_owned(), action.label))
                .collect(),
            timeout_ms: payload.timeout_ms,
            urgency: payload.urgency as u8,
            category: payload.category.to_owned(),
            image,
        }
    }

    #[cfg(target_os = "linux")]
    fn avatar_notification_image(
        &mut self,
        state: &AppState,
        user_id: Option<&str>,
    ) -> Option<NotificationImage> {
        use crate::data::AvatarState;
        use image::imageops::FilterType;
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let user_id = user_id?;
        let AvatarState::Ready(photo) = state.directory.avatar(user_id)? else {
            return None;
        };
        let bytes = photo.source_bytes();
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        let fingerprint = hasher.finish();
        if let Some((cached_fp, image)) = self.desktop_avatar_cache.get(user_id)
            && *cached_fp == fingerprint
        {
            return Some(image.clone());
        }
        let decoded = image::load_from_memory(bytes).ok()?;
        let rgba = decoded
            .resize_exact(64, 64, FilterType::Lanczos3)
            .into_rgba8();
        let image = NotificationImage {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        };
        self.desktop_avatar_cache
            .insert(user_id.to_owned(), (fingerprint, image.clone()));
        Some(image)
    }

    #[cfg(target_os = "linux")]
    fn sync_desktop(&mut self, cx: &mut Context<Self>) {
        if self.desktop.is_none() {
            return;
        }
        let preview_on = shows_preview(&self.settings);
        let message_labels = Self::message_labels();
        let ring_labels = Self::ring_labels();
        let meeting_labels = Self::meeting_labels();
        let mut visible = Vec::new();
        let mut visible_logical = HashSet::new();
        let mut used_avatars = HashSet::new();
        let message_toasts: Vec<_> = self.stack.visible().to_vec();
        let (ring_payloads, meeting_payloads) = {
            let mut rings = Vec::new();
            let mut meetings = Vec::new();
            let now = Utc::now();
            let offset = Local::now().offset().fix();
            for home in &self.homes {
                let state = home.read(cx);
                rings.extend(
                    state
                        .rings
                        .ringing()
                        .filter(|entry| {
                            !self.card_is_the_alert(CallToast::Ring(entry.ring.ring_id))
                        })
                        .map(|entry| {
                            (
                                desktop_payload::ring_payload(
                                    entry.ring.ring_id,
                                    entry.caller_name(),
                                    entry.subtitle(),
                                    entry.ring.video,
                                    &ring_labels,
                                ),
                                entry.caller_user_id(),
                                home.clone(),
                            )
                        }),
                );
                meetings.extend(
                    state
                        .meeting_toasts
                        .entries()
                        .iter()
                        .filter(|toast| !self.card_is_the_alert(CallToast::Meeting(toast.id)))
                        .map(|toast| {
                            let body = crate::call::meeting_subtitle(toast, now, offset);
                            desktop_payload::meeting_payload(toast, &body, &meeting_labels)
                        }),
                );
            }
            (rings, meetings)
        };
        if !message_toasts.is_empty() || !self.desktop_history.is_empty() {
            let unread: HashSet<&str> = self
                .sources
                .iter()
                .flat_map(|source| unread_conversation_ids(&source.state.read(cx).sidebar))
                .collect();
            let chat_messages = message_toasts.iter().filter(|toast| {
                toast.agent.is_none() && !toast.status_change && !toast.conversation_id.is_empty()
            });
            for toast in chat_messages {
                self.desktop_history.published(
                    &toast.conversation_id,
                    unread.contains(toast.conversation_id.as_str()),
                );
            }
            // A conversation read while its toast was on screen is withdrawn once the toast goes.
            let showing: HashSet<&str> = message_toasts
                .iter()
                .map(|toast| toast.conversation_id.as_str())
                .collect();
            let withdraw = self.desktop_history.read_since(&unread, &showing);
            self.withdraw_desktop(withdraw);
        }
        for toast in desktop_payload::one_per_replace_key(&message_toasts) {
            if !toast.conversation_id.is_empty() {
                self.desktop_targets.remember(
                    toast.id,
                    super::desktop_targets::DesktopTarget {
                        conversation_id: toast.conversation_id.clone(),
                        message_id: toast.message_id.clone(),
                        org: toast.org.clone(),
                        source: toast.source.clone(),
                        is_channel: matches!(toast.kind, ChatKind::Channel { .. }),
                        proposal_id: toast
                            .agent
                            .as_ref()
                            .and_then(|agent| agent.proposal_id().map(str::to_owned)),
                    },
                );
            }
            if let Some(user_id) = toast.sender_id.as_deref() {
                used_avatars.insert(user_id.to_owned());
            }
            let source = toast.source.clone().unwrap_or_else(|| self.app.clone());
            let image = self.avatar_notification_image(source.read(cx), toast.sender_id.as_deref());
            let payload = desktop_payload::message_payload(toast, preview_on, &message_labels);
            visible_logical.insert(payload.key.replace_token());
            visible.push(Self::to_bus(payload, image, Some(toast.count)));
        }
        for (payload, caller_id, owner) in ring_payloads {
            if let Some(user_id) = caller_id.as_deref() {
                used_avatars.insert(user_id.to_owned());
            }
            let image = self.avatar_notification_image(owner.read(cx), caller_id.as_deref());
            visible_logical.insert(payload.key.replace_token());
            visible.push(Self::to_bus(payload, image, None));
        }
        for payload in meeting_payloads {
            visible_logical.insert(payload.key.replace_token());
            visible.push(Self::to_bus(payload, None, None));
        }
        self.desktop_avatar_cache
            .retain(|user_id, _| used_avatars.contains(user_id));
        let mut close = std::mem::take(&mut self.desktop_close);
        for previous in &self.desktop_published {
            if visible_logical.contains(previous) {
                continue;
            }
            if previous.starts_with("ring:") || previous.starts_with("meeting:") {
                close.push(previous.clone());
            }
        }
        close.sort();
        close.dedup();
        let withdraw = std::mem::take(&mut self.desktop_withdraw);
        if let Some(desktop) = &self.desktop {
            desktop.sync(visible, close, withdraw);
        }
        self.desktop_published = visible_logical;
    }

    #[cfg(target_os = "linux")]
    fn poll_desktop(&mut self, cx: &mut Context<Self>) {
        let Some(desktop) = &self.desktop else {
            return;
        };
        let events = desktop.poll();
        for event in events {
            match event {
                NotificationEvent::Action {
                    logical_key,
                    action_id,
                } => self.handle_desktop_action(&logical_key, &action_id, cx),
                NotificationEvent::Reply { logical_key, text } => {
                    if let Some(DesktopKey::Message(id)) = parse_logical_key(&logical_key) {
                        if self.is_dismissed(id) {
                            self.reply_to_target(id, text, cx);
                        } else {
                            self.submit_reply(id, text, cx);
                        }
                    }
                }
                NotificationEvent::Closed {
                    logical_key,
                    reason,
                } => {
                    if reason == CLOSED_BY_USER
                        && let Some(DesktopKey::Meeting(toast_id)) = parse_logical_key(&logical_key)
                        && let Some(owner) = self.meeting_owner(toast_id, cx)
                    {
                        owner.update(cx, |state, cx| state.dismiss_meeting_toast(toast_id, cx));
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    fn handle_desktop_action(
        &mut self,
        logical_key: &str,
        action_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = parse_logical_key(logical_key) else {
            return;
        };
        match key {
            DesktopKey::Message(id) if self.is_dismissed(id) => {
                self.handle_expired_action(id, action_id, cx);
            }
            DesktopKey::Message(id)
                if action_id == action::DEFAULT
                    || action_id == action::REPLY
                    || action_id == "reply-open" =>
            {
                self.activate(id, cx);
            }
            DesktopKey::Message(id) if action_id == action::MARK_READ => self.mark_read(id, cx),
            DesktopKey::Ring(ring_id) if action_id == action::DECLINE => {
                self.queue_desktop_close(DesktopKey::Ring(ring_id));
                if let Some(owner) = self.ring_owner(ring_id, cx) {
                    owner.update(cx, |state, cx| state.decline_ring(ring_id, cx));
                }
            }
            DesktopKey::Ring(ring_id) if action_id == action::ACCEPT_AUDIO => {
                self.queue_desktop_close(DesktopKey::Ring(ring_id));
                self.accept_ring(ring_id, calling::AcceptMode::Audio, cx);
            }
            DesktopKey::Ring(ring_id) if action_id == action::ACCEPT_VIDEO => {
                self.queue_desktop_close(DesktopKey::Ring(ring_id));
                self.accept_ring(ring_id, calling::AcceptMode::Video, cx);
            }
            DesktopKey::Meeting(toast_id)
                if action_id == action::JOIN || action_id == action::DEFAULT =>
            {
                self.queue_desktop_close(DesktopKey::Meeting(toast_id));
                self.join_meeting_toast(toast_id, cx);
            }
            DesktopKey::Meeting(toast_id) if action_id == action::SNOOZE => {
                self.queue_desktop_close(DesktopKey::Meeting(toast_id));
                if let Some(owner) = self.meeting_owner(toast_id, cx) {
                    owner.update(cx, |state, cx| state.snooze_meeting_toast(toast_id, cx));
                }
            }
            _ => {}
        }
    }

    fn poll_tray(&mut self, cx: &mut Context<Self>) {
        let commands = self.tray.as_ref().map(Tray::poll).unwrap_or_default();
        for command in commands {
            match command {
                TrayCommand::Toggle => self.toggle_main_window(cx),
                TrayCommand::Open => self.raise_main_window(cx),
                TrayCommand::SetStatus(kind) => {
                    let forced = ForcedAvailability {
                        kind,
                        expires_at: None,
                    };
                    self.app
                        .update(cx, |state, cx| state.set_own_availability(Some(forced), cx));
                    self.sync_tray(cx);
                }
                TrayCommand::SetStatusDuration(duration) => {
                    let Some(kind) = self
                        .app
                        .read(cx)
                        .own_status
                        .forced
                        .map(|forced| forced.kind)
                        .filter(|kind| *kind != ForcedKind::Available)
                    else {
                        continue;
                    };
                    let forced = ForcedAvailability {
                        kind,
                        expires_at: Some(duration.expires_at(Local::now())),
                    };
                    self.app
                        .update(cx, |state, cx| state.set_own_availability(Some(forced), cx));
                    self.sync_tray(cx);
                }
                TrayCommand::ResetStatus => {
                    self.app
                        .update(cx, |state, cx| state.set_own_availability(None, cx));
                    self.sync_tray(cx);
                }
                TrayCommand::Notifications => {
                    self.raise_main_window(cx);
                    self.app.update(cx, |state, cx| {
                        state.open_settings(SettingsSection::Notifications, cx)
                    });
                }
                TrayCommand::Quit => {
                    // The app is not in front for a tray click, so the question always
                    // shows in the main window. Raise it here: on Windows it may be
                    // hidden natively, which only this raise undoes.
                    if crate::quit::would_ask(cx) {
                        self.raise_main_window(cx);
                    }
                    crate::quit::request(crate::quit::QuitFrom::MainWindow, cx);
                }
            }
        }
    }

    fn toggle_main_window(&mut self, cx: &mut Context<Self>) {
        if self.main_window_active(cx) {
            if let Some(native) = self.main_native {
                platform::hide_window(native);
            } else {
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                crate::main_window::hide(cx);
            }
        } else {
            self.raise_main_window(cx);
        }
    }

    pub fn accept_ring(&mut self, ring_id: u64, mode: calling::AcceptMode, cx: &mut Context<Self>) {
        self.raise_main_window(cx);
        if let Some(owner) = self.ring_owner(ring_id, cx) {
            owner.update(cx, |state, cx| state.accept_ring(ring_id, mode, cx));
        }
        self.finish_ring_card(ring_id, cx);
    }

    pub fn decline_ring(&mut self, ring_id: u64, cx: &mut Context<Self>) {
        if let Some(owner) = self.ring_owner(ring_id, cx) {
            owner.update(cx, |state, cx| state.decline_ring(ring_id, cx));
        }
        self.finish_ring_card(ring_id, cx);
    }

    fn raise_main_window(&mut self, cx: &mut Context<Self>) {
        self.raise_main_window_for_launch(None, cx);
    }

    /// `activation_token` is the one the desktop gave a second instance whose launch asked
    /// for the window. Showing the window with it ends that launch (on GNOME, its busy cursor).
    fn raise_main_window_for_launch(
        &mut self,
        activation_token: Option<String>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if crate::main_window::is_hidden(cx) {
            crate::main_window::show_for_launch(activation_token, cx);
            return;
        }
        if let Some(native) = self.main_native {
            platform::restore_and_raise(native);
        }
        self.main_window
            .update(cx, |_, window, _| {
                crate::main_window::hand_activation_token(activation_token);
                window.activate_window();
            })
            .ok();
        cx.activate(true);
    }

    fn apply_app_icon(&mut self, icon: AppIcon, cx: &mut Context<Self>) {
        if icon == self.app_icon {
            return;
        }
        self.app_icon = icon;
        let mention = !self.unread_mentions.is_empty();
        if let Some(tray) = &mut self.tray {
            tray.set_app_icon(icon.png(), mention);
        }
        let _ = self.main_window.update(cx, |_, window, _| {
            platform::set_window_icon(window, icon.png())
        });
    }

    fn show_in_tray(&mut self, shown: bool, cx: &mut Context<Self>) {
        if !shown {
            self.tray = None;
            self.last_tray_presence = None;
        } else if self.tray.is_none() && !self.demo_mode {
            let presence = tray_presence_from(self.app.read(cx), !self.unread_mentions.is_empty());
            self.tray = Tray::new(presence, self.app_icon.png(), self.waker.clone());
            self.last_tray_presence = None;
        }
    }

    fn relocalize_tray(&self) {
        if let Some(tray) = &self.tray {
            tray.relocalize();
        }
    }

    fn sync_tray(&mut self, cx: &App) {
        let Some(tray) = &self.tray else {
            return;
        };
        let presence = tray_presence_from(self.app.read(cx), !self.unread_mentions.is_empty());
        if self.last_tray_presence.as_ref() == Some(&presence) {
            return;
        }
        tray.sync(presence.clone());
        self.last_tray_presence = Some(presence);
    }

    fn badge_count(state: &AppState, activity: &ActivityCenter, cx: &App) -> usize {
        taskbar_badge_count(
            &state.sidebar,
            activity.feed(),
            state.directory.section_settings.adaptive_rail(),
        ) + crate::agent_api::unseen_proposal_count(cx)
    }

    fn refresh_badge(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let count = Self::badge_count(state, self.activity.read(cx), cx);
        // The dock needs the full count even when the rendered badge stays at "9+".
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(launcher) = &self.launcher_badge {
            launcher.set_count(count);
        }
        let still_unread: HashSet<&str> = self
            .sources
            .iter()
            .flat_map(|source| unread_conversation_ids(&source.state.read(cx).sidebar))
            .collect();
        self.unread_mentions
            .retain(|conversation_id| still_unread.contains(conversation_id.as_str()));
        #[cfg(target_os = "linux")]
        if self.desktop.is_some() {
            let showing: HashSet<&str> = self
                .stack
                .visible()
                .iter()
                .map(|toast| toast.conversation_id.as_str())
                .collect();
            let withdraw = self.desktop_history.read_since(&still_unread, &showing);
            self.withdraw_desktop(withdraw);
        }
        let badge = badge_for(count);
        let mention_dot = !self.unread_mentions.is_empty();
        if badge == self.shown_badge && mention_dot == self.shown_mention_dot {
            return;
        }
        self.shown_mention_dot = mention_dot;
        if badge != self.shown_badge
            && let Some(native) = self.main_native
        {
            platform::set_badge(native, badge.as_ref());
            if badge.is_none() && self.shown_badge.is_some() {
                platform::stop_flash(native);
            }
        }
        self.shown_badge = badge;
        self.sync_tray(cx);
    }

    pub fn set_hover(&mut self, id: u64, hovered: bool, cx: &mut Context<Self>) {
        let now = Instant::now();
        let Some(toast) = self.stack.get_mut(id) else {
            return;
        };
        if toast.hovered == hovered {
            return;
        }
        toast.hovered = hovered;
        self.sync_hover_hold(now);
        cx.notify();
    }

    pub fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        self.drop_toast(id, cx);
    }

    pub fn open_reply(&mut self, id: u64, cx: &mut Context<Self>) -> Option<String> {
        let now = Instant::now();
        let toast = self.stack.get_mut(id)?;
        toast.reply = ReplyState::Open;
        toast.timer.pause(now);
        let draft = toast.reply_text.clone();
        cx.notify();
        Some(draft)
    }

    pub fn close_reply(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(toast) = self.stack.get_mut(id) {
            toast.reply = ReplyState::Closed;
            toast.reply_text.clear();
            toast.hovered = false;
        }
        cx.notify();
    }

    pub fn submit_reply(&mut self, id: u64, text: String, cx: &mut Context<Self>) {
        let Some(toast) = self.stack.get_mut(id) else {
            return;
        };
        toast.reply_text = text.clone();
        let conversation_id = toast.conversation_id.clone();
        let message_id = toast.message_id.clone();
        let is_channel = matches!(toast.kind, ChatKind::Channel { .. });
        let source = self.toast_state(id);
        let state = source.read(cx);
        let (mode, engine) = (state.mode, state.engine.clone());
        let outcome: Result<(), ()> = if mode.demo {
            Ok(())
        } else if mode.read_only {
            Err(())
        } else if let Some(engine) = engine {
            let receiver = runtime::spawn(async move {
                if is_channel {
                    engine.reply_to(&conversation_id, &message_id, &text).await
                } else {
                    engine.send_message(&conversation_id, &text, None).await
                }
                .map(|_| ())
            });
            cx.spawn(async move |this, cx| {
                let sent = matches!(receiver.await, Ok(Ok(())));
                this.update(cx, |center, cx| center.finish_reply(id, sent, cx))
                    .ok();
            })
            .detach();
            return;
        } else {
            Err(())
        };
        self.finish_reply(id, outcome.is_ok(), cx);
    }

    fn finish_reply(&mut self, id: u64, sent: bool, cx: &mut Context<Self>) {
        let Some(toast) = self.stack.get_mut(id) else {
            return;
        };
        toast.reply = if sent {
            ReplyState::Sent
        } else {
            ReplyState::Failed
        };
        let conversation_id = toast.conversation_id.clone();
        cx.notify();
        if sent {
            let source = self.toast_state(id);
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SENT_DURATION).await;
                this.update(cx, |center, cx| {
                    center.mark_conversation_read(&conversation_id, &source, cx);
                    center.drop_toast(id, cx);
                })
                .ok();
            })
            .detach();
        }
    }

    /// The loaded org whose chat list holds `conversation_id`, else the shown org.
    fn org_of_conversation(&self, conversation_id: &str, cx: &App) -> Entity<AppState> {
        self.sources
            .iter()
            .map(|source| &source.state)
            .find(|state| {
                let sidebar = &state.read(cx).sidebar;
                sidebar.chats.iter().any(|chat| chat.id == conversation_id)
                    || sidebar
                        .teams
                        .iter()
                        .flat_map(|team| team.channels.iter())
                        .any(|channel| channel.id == conversation_id)
            })
            .cloned()
            .unwrap_or_else(|| self.app.clone())
    }

    fn toast_state(&self, id: u64) -> Entity<AppState> {
        self.stack
            .get(id)
            .and_then(|toast| toast.source.clone())
            .unwrap_or_else(|| self.app.clone())
    }

    fn mark_conversation_read(
        &mut self,
        conversation_id: &str,
        source: &Entity<AppState>,
        cx: &mut Context<Self>,
    ) {
        self.unread_mentions.remove(conversation_id);
        let conversation_id = conversation_id.to_owned();
        source.update(cx, |state, cx| state.mark_chat_read(&conversation_id, cx));
        self.refresh_badge(cx);
    }

    pub fn mark_read(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.is_dismissed(id) {
            return;
        }
        let Some(conversation_id) = self
            .stack
            .get(id)
            .map(|toast| toast.conversation_id.clone())
        else {
            return;
        };
        let source = self.toast_state(id);
        self.mark_conversation_read(&conversation_id, &source, cx);
        self.drop_toast(id, cx);
    }

    pub fn activate(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.is_dismissed(id) {
            return;
        }
        if let Some((org, conversation_id, source)) = self.stack.get(id).and_then(|toast| {
            let org = self.toast_org(toast.org.clone(), toast.source.as_ref(), cx)?;
            Some((org, toast.conversation_id.clone(), toast.source.clone()))
        }) {
            let owner = self.org_toast_owner(id, source);
            self.drop_toast(id, cx);
            self.open_in_org(&owner, org, conversation_id, cx);
            return;
        }
        let Some((conversation_id, message_id, proposal_id)) = self.stack.get(id).map(|toast| {
            (
                toast.conversation_id.clone(),
                toast.message_id.clone(),
                toast
                    .agent
                    .as_ref()
                    .and_then(|agent| agent.proposal_id().map(str::to_owned)),
            )
        }) else {
            return;
        };
        let hidden_source = self.hidden_source(id);
        self.drop_toast(id, cx);
        if let Some(proposal_id) = proposal_id {
            agent_api::mark_proposal_seen(&proposal_id, cx);
        }
        match hidden_source {
            Some(source) => self.open_in_hidden_account(&source, conversation_id, message_id, cx),
            None => self.open_conversation(&conversation_id, message_id, cx),
        }
    }

    /// The state of a toast that came from an account the window does not show now: it has no
    /// org to switch to (a personal account, or a work account before its orgs are known).
    fn hidden_source(&self, id: u64) -> Option<Entity<AppState>> {
        let source = self.stack.get(id)?.source.clone()?;
        (source != self.app).then_some(source)
    }

    /// Shows the account of `source`, then opens the chat there: never in the shown account.
    fn open_in_hidden_account(
        &mut self,
        source: &Entity<AppState>,
        conversation_id: String,
        message_id: String,
        cx: &mut Context<Self>,
    ) {
        self.raise_main_window(cx);
        crate::loaded_accounts::show_account(crate::loaded_accounts::slot_of(source, cx), cx);
        let source = source.clone();
        // Deferred after the account is shown: the toast click runs inside the centre's update.
        cx.defer(move |cx| {
            let state = source.read(cx);
            let Some(selection) =
                selection_for_or_store(&state.sidebar, &state.store, &conversation_id)
            else {
                return;
            };
            source.update(cx, |state, cx| {
                open_selection(state, selection, message_id, cx)
            });
        });
    }

    /// The org a toast opens in: the one it names, else its source's when the window shows
    /// another state now (it was shown when the toast came).
    fn toast_org(
        &self,
        org: Option<Org>,
        source: Option<&Entity<AppState>>,
        cx: &App,
    ) -> Option<Org> {
        org.or_else(|| {
            let source = source.filter(|source| **source != self.app)?;
            source.read(cx).orgs.current().cloned()
        })
    }

    /// The state an org's toast came from: its source, else the state that reported the
    /// watched org's message, else the shown one.
    fn org_toast_owner(&self, id: u64, source: Option<Entity<AppState>>) -> Entity<AppState> {
        source
            .or_else(|| self.org_message_owners.get(&id).cloned())
            .unwrap_or_else(|| self.app.clone())
    }

    /// Opens a toast's chat in `org` of the account `owner` belongs to, which the window may not
    /// show: that account's orgs show it, never the shown account's.
    fn open_in_org(
        &mut self,
        owner: &Entity<AppState>,
        org: Org,
        conversation_id: String,
        cx: &mut Context<Self>,
    ) {
        self.raise_main_window(cx);
        if crate::loaded_accounts::handle(cx).is_none() {
            owner.update(cx, |state, cx| {
                state.switch_org(&org, Some(&conversation_id), cx)
            });
            return;
        }
        let slot = crate::loaded_accounts::slot_of(owner, cx);
        crate::loaded_accounts::open_in_org(slot, org, Some(conversation_id), cx);
    }

    fn open_conversation(
        &mut self,
        conversation_id: &str,
        message_id: String,
        cx: &mut Context<Self>,
    ) {
        self.raise_main_window(cx);
        let state = self.app.read(cx);
        let selection = selection_for_or_store(&state.sidebar, &state.store, conversation_id);
        if let Some(selection) = selection {
            self.app.update(cx, |state, cx| {
                open_selection(state, selection, message_id, cx)
            });
        }
    }

    #[cfg(target_os = "linux")]
    fn handle_expired_action(&mut self, id: u64, action_id: &str, cx: &mut Context<Self>) {
        let Some(target) = self.desktop_targets.get(id).cloned() else {
            return;
        };
        if action_id == action::MARK_READ {
            let source = self.target_state(&target);
            self.mark_conversation_read(&target.conversation_id, &source, cx);
            return;
        }
        if action_id != action::DEFAULT && action_id != action::REPLY && action_id != "reply-open" {
            return;
        }
        self.open_target(id, target, cx);
    }

    #[cfg(target_os = "linux")]
    fn open_target(
        &mut self,
        id: u64,
        target: super::desktop_targets::DesktopTarget,
        cx: &mut Context<Self>,
    ) {
        if let Some(proposal_id) = &target.proposal_id {
            agent_api::mark_proposal_seen(proposal_id, cx);
        }
        if let Some(org) = self.toast_org(target.org.clone(), target.source.as_ref(), cx) {
            let owner = self.org_toast_owner(id, target.source.clone());
            self.open_in_org(&owner, org, target.conversation_id, cx);
            return;
        }
        match target.source.clone().filter(|source| *source != self.app) {
            Some(source) => {
                self.open_in_hidden_account(&source, target.conversation_id, target.message_id, cx)
            }
            None => self.open_conversation(&target.conversation_id, target.message_id, cx),
        }
    }

    #[cfg(target_os = "linux")]
    fn target_state(&self, target: &super::desktop_targets::DesktopTarget) -> Entity<AppState> {
        target.source.clone().unwrap_or_else(|| self.app.clone())
    }

    #[cfg(target_os = "linux")]
    fn reply_to_target(&mut self, id: u64, text: String, cx: &mut Context<Self>) {
        let Some(target) = self.desktop_targets.get(id).cloned() else {
            return;
        };
        let source = self.target_state(&target);
        let state = source.read(cx);
        let (mode, engine) = (state.mode, state.engine.clone());
        if mode.demo {
            self.mark_conversation_read(&target.conversation_id, &source, cx);
            return;
        }
        let watched = target.org.is_some() && target.source.is_none();
        let Some(engine) = engine.filter(|_| !mode.read_only && !watched) else {
            self.open_target(id, target, cx);
            return;
        };
        let (conversation_id, message_id) =
            (target.conversation_id.clone(), target.message_id.clone());
        let is_channel = target.is_channel;
        let receiver = runtime::spawn(async move {
            if is_channel {
                engine.reply_to(&conversation_id, &message_id, &text).await
            } else {
                engine.send_message(&conversation_id, &text, None).await
            }
            .map(|_| ())
        });
        cx.spawn(async move |this, cx| {
            let sent = matches!(receiver.await, Ok(Ok(())));
            this.update(cx, |center, cx| {
                if sent {
                    center.mark_conversation_read(&target.conversation_id, &source, cx);
                } else {
                    center.open_target(id, target, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn send_test_notification(&mut self, cx: &mut Context<Self>) {
        let incoming = Incoming {
            conversation_id: "test-notification".to_owned(),
            message_id: "test".to_owned(),
            kind: ChatKind::Direct,
            chat_title: "Mara Lindqvist".to_owned(),
            sender_id: None,
            sender_name: "Mara Lindqvist".to_owned(),
            preview: Preview::Text(tr("notify.test_message")),
            mentions_me: false,
            muted: false,
            signals: Default::default(),
            chat: Default::default(),
            created_at: Utc::now(),
            importance: Default::default(),
        };
        let decision = Decision {
            toast: true,
            sound: self.settings.sounds.notification_sound,
            urgent_sound: false,
        };
        self.throttle = SoundThrottle::default();
        let app = self.app.clone();
        self.present(&app, &incoming, decision, cx);
    }

    /// The org call sounds and forwarded commands go to.
    #[cfg(test)]
    pub(crate) fn calls(&self) -> &Entity<AppState> {
        &self.calls
    }

    /// A message toast from `source`, as a new message there brings one; its id.
    #[cfg(test)]
    pub(crate) fn present_message_from(
        &mut self,
        source: &Entity<AppState>,
        conversation_id: &str,
        cx: &mut Context<Self>,
    ) -> u64 {
        let incoming = Incoming {
            conversation_id: conversation_id.to_owned(),
            message_id: "toast-test".to_owned(),
            kind: ChatKind::Direct,
            chat_title: "Mara Lindqvist".to_owned(),
            sender_id: None,
            sender_name: "Mara Lindqvist".to_owned(),
            preview: Preview::Text("Hello".to_owned()),
            mentions_me: false,
            muted: false,
            signals: Default::default(),
            chat: Default::default(),
            created_at: Utc::now(),
            importance: Default::default(),
        };
        let decision = Decision {
            toast: true,
            sound: false,
            urgent_sound: false,
        };
        self.present(source, &incoming, decision, cx);
        self.stack
            .ids()
            .into_iter()
            .rev()
            .find(|id| {
                self.stack
                    .get(*id)
                    .is_some_and(|toast| toast.conversation_id == conversation_id)
            })
            .expect("the toast is shown")
    }

    fn show_demo_toasts(&mut self, cx: &mut Context<Self>) {
        let channels = self.app.read(cx).mode.capabilities().teams_and_channels;
        for incoming in demo_incoming() {
            if !channels && matches!(incoming.kind, ChatKind::Channel { .. }) {
                continue;
            }
            let decision = Decision {
                toast: true,
                sound: false,
                urgent_sound: false,
            };
            let app = self.app.clone();
            self.present(&app, &incoming, decision, cx);
        }
    }
}

/// Opens a window outside the current update: `open_window` draws right away, and every
/// notification view reads the center while rendering.
fn open_popup<V: Into<AnyView>>(
    options: WindowOptions,
    cx: &mut Context<NotificationCenter>,
    build: impl FnOnce(Entity<NotificationCenter>, &mut Window, &mut App) -> V + 'static,
    opened: impl FnOnce(&mut NotificationCenter, Option<OpenWindow>) + 'static,
) {
    open_popup_or(options, None, cx, build, move |this, window, _| {
        opened(this, window)
    });
}

/// Like [`open_popup`]; when the platform refuses `options`, `fallback` is tried once.
fn open_popup_or<V: Into<AnyView>>(
    options: WindowOptions,
    fallback: Option<WindowOptions>,
    cx: &mut Context<NotificationCenter>,
    build: impl FnOnce(Entity<NotificationCenter>, &mut Window, &mut App) -> V + 'static,
    opened: impl FnOnce(&mut NotificationCenter, Option<OpenWindow>, &mut Context<NotificationCenter>)
    + 'static,
) {
    let center = cx.entity();
    cx.defer(move |cx| {
        // A refused window never runs its builder, so the second try still finds it here.
        let build = Rc::new(RefCell::new(Some(build)));
        let mut handle = None;
        for (attempt, options) in std::iter::once(options).chain(fallback).enumerate() {
            let (build, view_center) = (build.clone(), center.clone());
            let opened_window = cx.open_window(options, move |window, cx| {
                let view: AnyView = match build.borrow_mut().take() {
                    Some(build) => build(view_center, window, cx).into(),
                    None => cx.new(|_| gpui_kit::Empty).into(),
                };
                cx.new(|cx| {
                    base::Root::new(view, window, cx)
                        .content_sized()
                        .bg(transparent_black())
                })
            });
            if let Ok(opened) = opened_window {
                handle = Some((opened, attempt > 0));
                break;
            }
        }
        let Some((handle, fallback)) = handle else {
            center.update(cx, |this, cx| opened(this, None, cx));
            return;
        };
        let handle = AnyWindowHandle::from(handle);
        let native = handle
            .update(cx, |_, window, _| platform::native_handle(window))
            .ok()
            .flatten();
        if let Some(native) = native {
            platform::prepare_toast_window(native);
        }
        let window = OpenWindow {
            handle,
            native,
            opened: Instant::now(),
            placed: Cell::new(None),
            fallback,
            anchored: None,
        };
        center.update(cx, |this, cx| opened(this, Some(window), cx));
    });
}

const SILENT: Decision = Decision {
    toast: false,
    sound: false,
    urgent_sound: false,
};

/// Whether `org`, else the org `source` shows, is on in Settings > Accounts and orgs: an org
/// turned off sends no notifications, as in Teams.
fn org_turned_on(source: &Entity<AppState>, org: Option<&Org>, cx: &App) -> bool {
    let org = match org {
        Some(org) => org.clone(),
        None => match source.read(cx).orgs.active_guest() {
            Some(org) => org.clone(),
            None => return true,
        },
    };
    let slot = crate::loaded_accounts::slot_of(source, cx);
    crate::loaded_accounts::is_org_active(&slot, &org, cx)
}

fn window_is_open(window_id: WindowId, cx: &App) -> bool {
    cx.windows()
        .iter()
        .any(|window| window.window_id() == window_id)
}

fn own_presence(state: &AppState) -> PresenceKind {
    state
        .directory
        .me
        .as_ref()
        .map_or(PresenceKind::Unknown, |me| {
            state.directory.presence_of(&me.user_id).kind()
        })
}

fn own_do_not_disturb(state: &AppState) -> bool {
    own_presence(state) == PresenceKind::DoNotDisturb
}

fn tray_presence_kind(kind: PresenceKind) -> TrayPresenceKind {
    match kind {
        PresenceKind::Available => TrayPresenceKind::Available,
        PresenceKind::Busy => TrayPresenceKind::Busy,
        PresenceKind::DoNotDisturb => TrayPresenceKind::DoNotDisturb,
        PresenceKind::Away => TrayPresenceKind::Away,
        PresenceKind::OutOfOffice => TrayPresenceKind::OutOfOffice,
        PresenceKind::Offline => TrayPresenceKind::Offline,
        PresenceKind::Unknown => TrayPresenceKind::Unknown,
    }
}

fn tray_presence_from(state: &AppState, mention: bool) -> TrayPresence {
    let live = own_presence(state);
    let summary = own_status::state_summary(&state.own_status, live, &Local::now());
    let title = match &summary.until {
        Some(until) => format!("{} {until}", summary.label),
        None => summary.label.to_owned(),
    };
    // `summary.presence` is the forced status where there is one, so the dot and the title agree.
    let kind = tray_presence_kind(summary.presence);
    TrayPresence::new(
        title,
        kind,
        state.own_status.forced.map(|forced| forced.kind),
        mention,
    )
}

fn sync_loop(handle: &mut Option<SoundHandle>, audible: bool, tone: CallTone, cx: &App) {
    match (audible, handle.is_some()) {
        (true, false) => *handle = Some(sound_cache::start(tone.file_name(), true, cx)),
        (false, true) => *handle = None,
        _ => {}
    }
}

fn demo_scene() -> Option<DemoScene> {
    DemoScene::from_name(&std::env::var(DEMO_CALL_ENV).ok()?)
}

/// `TEAMS_DEMO_RING=<seconds>` rings a fake incoming call that long after the demo starts.
fn demo_ring_delay() -> Option<Duration> {
    let seconds: f32 = std::env::var(DEMO_RING_ENV).ok()?.trim().parse().ok()?;
    (seconds >= 0.).then(|| Duration::from_secs_f32(seconds))
}

fn first_lines(text: &str, count: usize) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(count)
        .collect::<Vec<_>>()
        .join("\n")
}

fn preview_lines(text: &str, cx: &App) -> usize {
    wrapped_lines(text, layout::PREVIEW_WIDTH, cx)
}

fn wrapped_lines(text: &str, width: f32, cx: &App) -> usize {
    let mut wrapper = cx
        .text_system()
        .line_wrapper(font(crate::theme::font_family()), px(layout::PREVIEW_SIZE));
    text.split('\n')
        .map(|line| {
            let fragments = [LineFragment::text(line)];
            wrapper
                .wrap_line(&fragments, px(width), IndentAdjustment::NoIndent)
                .count()
                + 1
        })
        .sum()
}

#[cfg(target_os = "linux")]
const CLOSED_BY_USER: u32 = 2;

#[cfg(target_os = "linux")]
fn parse_logical_key(key: &str) -> Option<DesktopKey> {
    let (kind, id) = key.split_once(':')?;
    let id = id.parse().ok()?;
    match kind {
        "message" => Some(DesktopKey::Message(id)),
        "ring" => Some(DesktopKey::Ring(id)),
        "meeting" => Some(DesktopKey::Meeting(id)),
        _ => None,
    }
}

fn ring_card_options(slot: Slot, area: WorkArea) -> WindowOptions {
    // Wayland treats PopUp as a normal toplevel, so Hyprland tiles ring and meeting cards.
    #[cfg(target_os = "linux")]
    {
        let mut options = popup_options(slot, area);
        options.kind = WindowKind::Floating;
        return options;
    }
    #[cfg(not(target_os = "linux"))]
    popup_options(slot, area)
}

/// The card as a layer-shell surface held in the notification corner, at the slot's distance
/// from that corner's edges. The compositor keeps it clear of panels and above windows.
/// `area` need not be the real screen (Wayland does not tell): only the distances are used.
#[cfg(target_os = "linux")]
fn corner_card_options(slot: Slot, area: WorkArea, corner: super::rules::Corner) -> WindowOptions {
    use gpui_kit::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};

    let logical = |physical: i32| px(physical.max(0) as f32 / area.scale);
    let (horizontal, side) = if corner.is_right() {
        (Anchor::RIGHT, area.right - (slot.x + slot.width))
    } else {
        (Anchor::LEFT, slot.x - area.left)
    };
    let (vertical, edge) = if corner.is_bottom() {
        (Anchor::BOTTOM, area.bottom - (slot.y + slot.height))
    } else {
        (Anchor::TOP, slot.y - area.top)
    };
    let (side, edge, none) = (logical(side), logical(edge), px(0.));
    // CSS order: top, right, bottom, left.
    let margin = (
        if vertical == Anchor::TOP { edge } else { none },
        if horizontal == Anchor::RIGHT {
            side
        } else {
            none
        },
        if vertical == Anchor::BOTTOM {
            edge
        } else {
            none
        },
        if horizontal == Anchor::LEFT {
            side
        } else {
            none
        },
    );
    let mut options = popup_options(slot, area);
    options.kind = WindowKind::LayerShell(LayerShellOptions {
        namespace: "rusty-teams-call-card".to_owned(),
        layer: Layer::Overlay,
        anchor: horizontal | vertical,
        margin: Some(margin),
        // The card never takes the keyboard from the window the user is typing in.
        keyboard_interactivity: KeyboardInteractivity::None,
        ..Default::default()
    });
    options
}

fn popup_options(slot: Slot, area: WorkArea) -> WindowOptions {
    let scale = area.scale;
    let bounds = Bounds::new(
        point(px(slot.x as f32 / scale), px(slot.y as f32 / scale)),
        size(
            px(slot.width as f32 / scale),
            px(slot.height as f32 / scale),
        ),
    );
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        // Linux: asked for server decorations (GPUI's default), KWin puts a title bar on the
        // popup. The window grows by the client frame instead (`Root::content_sized`).
        window_decorations: Some(WindowDecorations::Client),
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    }
}

pub fn unread_conversation_ids(sidebar: &Sidebar) -> HashSet<&str> {
    let chats = sidebar.chats.iter().filter(|chat| chat.unread);
    let channels = sidebar
        .teams
        .iter()
        .flat_map(|team| team.channels.iter())
        .filter(|channel| channel.unread);
    chats
        .map(|chat| chat.id.as_str())
        .chain(channels.map(|channel| channel.id.as_str()))
        .collect()
}

fn demo_incoming() -> Vec<Incoming> {
    let item = |conversation: &str,
                kind: ChatKind,
                title: &str,
                sender: &str,
                text: &str,
                mention: bool| Incoming {
        conversation_id: conversation.to_owned(),
        message_id: format!("{conversation}-message"),
        kind,
        chat_title: title.to_owned(),
        sender_id: None,
        sender_name: sender.to_owned(),
        preview: Preview::Text(text.to_owned()),
        mentions_me: mention,
        muted: false,
        signals: Default::default(),
        chat: Default::default(),
        created_at: Utc::now(),
        importance: Default::default(),
    };
    vec![
        item(
            "demo-toast-direct",
            ChatKind::Direct,
            "Tobias Klein",
            "Tobias Klein",
            "Sounds good, I will look at it tomorrow.",
            false,
        ),
        item(
            "demo-toast-group",
            ChatKind::Group { member_count: 5 },
            "Retro-Team",
            "Priya Nair",
            "Please add topics by 5 pm.",
            false,
        ),
        item(
            "demo-toast-mention",
            ChatKind::Channel {
                team: "Platform".to_owned(),
                channel: "Releases".to_owned(),
            },
            "Releases",
            "Mara Lindqvist",
            "@Jonas can you approve the merge? The pipeline is waiting.",
            true,
        ),
        item(
            "demo-toast-lea",
            ChatKind::Direct,
            "Lea Schneider",
            "Lea Schneider",
            "Lunch at 12?",
            false,
        ),
        item(
            "demo-toast-jonas",
            ChatKind::Direct,
            "Jonas Ortega",
            "Jonas Ortega",
            "Deploy window moved to Thursday 6 pm.",
            false,
        ),
    ]
}

fn open_selection(
    state: &mut AppState,
    selection: Selection,
    message_id: String,
    cx: &mut Context<AppState>,
) {
    if !message_id.is_empty() {
        state.jump_to_message(selection, message_id, cx);
    } else if state.selection.as_ref() == Some(&selection) {
        // Conversation already open — still emit so the view scrolls/refreshes.
        cx.emit(crate::app_state::AppEvent::Selection);
        cx.notify();
    } else {
        state.select(selection, cx);
    }
}

#[cfg(test)]
mod tests {
    use store::{ChannelRecord, ChatRecord, SidebarTeam, TeamRecord};

    use std::collections::HashSet;

    use gpui_kit::{WindowBackgroundAppearance, WindowKind};

    use super::{Slot, WorkArea, popup_options, preview_lines, unread_conversation_ids};
    use store::Sidebar;

    #[test]
    fn toast_windows_ask_for_a_transparent_background() {
        let slot = Slot {
            x: 0,
            y: 0,
            width: 360,
            height: 120,
        };
        let area = WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
            scale: 1.,
        };
        let options = popup_options(slot, area);
        assert_eq!(
            options.window_background,
            WindowBackgroundAppearance::Transparent
        );
        assert_eq!(options.kind, WindowKind::PopUp);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_ring_card_is_a_floating_window() {
        use super::ring_card_options;

        let slot = Slot {
            x: 10,
            y: 20,
            width: 360,
            height: 140,
        };
        let area = WorkArea {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
            scale: 1.,
        };
        let options = ring_card_options(slot, area);
        assert_eq!(options.kind, WindowKind::Floating);
        assert!(!options.focus);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_corner_card_keeps_the_slot_distance_from_its_corner() {
        use gpui_kit::layer_shell::Anchor;
        use gpui_kit::px;

        use super::corner_card_options;
        use crate::notify::rules::Corner;

        let area = WorkArea {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 2160,
            scale: 2.,
        };
        let slot = Slot {
            x: 3840 - 32 - 720,
            y: 2160 - 24 - 280,
            width: 720,
            height: 280,
        };
        let options = corner_card_options(slot, area, Corner::BottomRight);
        let WindowKind::LayerShell(layer) = options.kind else {
            panic!("layer shell window");
        };
        assert_eq!(layer.anchor, Anchor::BOTTOM | Anchor::RIGHT);
        assert_eq!(layer.margin, Some((px(0.), px(16.), px(12.), px(0.))));

        let slot = Slot {
            x: 32,
            y: 24,
            ..slot
        };
        let WindowKind::LayerShell(layer) = corner_card_options(slot, area, Corner::TopLeft).kind
        else {
            panic!("layer shell window");
        };
        assert_eq!(layer.anchor, Anchor::TOP | Anchor::LEFT);
        assert_eq!(layer.margin, Some((px(12.), px(0.), px(0.), px(16.))));
    }

    #[test]
    fn call_card_mode_uses_desktop_only_when_unanchored_and_daemon_supports_actions() {
        use super::{CallCardMode, call_card_mode};

        // Wayland with layer-shell still possible and actions-capable daemon: try layer-shell only.
        assert_eq!(
            call_card_mode(true, false, true),
            CallCardMode::LayerShellOnly
        );
        // GNOME / Niri after layer-shell refused, with actions-capable daemon: desktop banner only.
        assert_eq!(call_card_mode(true, true, true), CallCardMode::DesktopOnly);
        // X11 with actions-capable daemon: desktop banner only.
        assert_eq!(
            call_card_mode(false, false, true),
            CallCardMode::DesktopOnly
        );
        assert_eq!(call_card_mode(false, true, true), CallCardMode::DesktopOnly);
        // Daemon missing or lacking `actions`: keep in-app card with plain-window fallback.
        assert_eq!(
            call_card_mode(true, false, false),
            CallCardMode::CardWithFallback
        );
        assert_eq!(
            call_card_mode(true, true, false),
            CallCardMode::CardWithFallback
        );
        assert_eq!(
            call_card_mode(false, false, false),
            CallCardMode::CardWithFallback
        );
    }

    #[test]
    fn call_cards_while_desktop_connected_keep_rings_and_meetings() {
        use super::{CallToast, call_cards_while_desktop_connected};

        let toasts = vec![
            (CallToast::Ring(7), 140.),
            (CallToast::Meeting(3), 96.),
            (CallToast::Ring(9), 140.),
        ];
        let cards = call_cards_while_desktop_connected(&toasts);
        assert_eq!(
            cards,
            vec![
                (CallToast::Ring(7), 140.),
                (CallToast::Meeting(3), 96.),
                (CallToast::Ring(9), 140.)
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ring_card_close_token_matches_the_published_ring() {
        use super::DesktopKey;

        assert_eq!(DesktopKey::Ring(7).replace_token(), "ring:7");
    }

    fn sidebar() -> Sidebar {
        Sidebar {
            chats: vec![
                ChatRecord {
                    id: "a".into(),
                    unread: true,
                    ..Default::default()
                },
                ChatRecord {
                    id: "b".into(),
                    unread: false,
                    ..Default::default()
                },
            ],
            teams: vec![SidebarTeam {
                rights: Default::default(),
                team: TeamRecord {
                    id: "t".into(),
                    name: "Team".into(),
                },
                channels: vec![ChannelRecord {
                    id: "ch".into(),
                    team_id: "t".into(),
                    name: "General".into(),
                    membership_type: None,
                    last_message_at: None,
                    unread: true,
                }],
                hidden: false,
                hidden_channel_ids: Vec::new(),
                notifications: Default::default(),
                mentions: Default::default(),
            }],
        }
    }

    #[test]
    fn unread_conversation_ids_hold_chats_and_channels() {
        let sidebar = sidebar();
        assert_eq!(
            unread_conversation_ids(&sidebar),
            HashSet::from(["a", "ch"])
        );
    }

    #[gpui_kit::test]
    fn preview_lines_follow_the_wrapped_text(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            assert_eq!(preview_lines("ok", cx), 1);
            assert_eq!(preview_lines("a\nb", cx), 2);
            let long = "Cristina: ok, thanks for the info! I think not now ".repeat(3);
            assert!(preview_lines(&long, cx) >= 2);
        });
    }

    mod accounts {
        use gpui_kit::{AppContext as _, Entity, TestAppContext};

        use super::super::{NotificationCenter, settings};
        use crate::app_state::AppState;
        use crate::loaded_accounts::tests::{FIRST, SECOND, slot, two_accounts};
        use crate::notify::rules::Corner;

        /// The main window of `first`, which makes the notification center.
        fn main_window(first: &Entity<AppState>, cx: &mut TestAppContext) {
            cx.update(|cx| {
                crate::theme::apply(cx);
                crate::views::shell::install_globals(
                    first,
                    app_base::user_activity::UserInput::new(),
                    cx,
                );
                crate::agents::install(first.clone(), cx);
                gpui_kit::open_window(gpui_kit::WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        crate::loaded_accounts::MainRoot::new(
                            None,
                            crate::views::shell::Startup::default(),
                            window,
                            cx,
                        )
                    })
                })
                .expect("open the main window");
            });
            cx.run_until_parked();
        }

        fn center(cx: &mut TestAppContext) -> Entity<NotificationCenter> {
            cx.update(|cx| crate::views::shell::notification_center(cx))
                .expect("the main window made the notification center")
        }

        #[gpui_kit::test]
        fn a_toast_of_a_hidden_account_without_orgs_opens_in_that_account(cx: &mut TestAppContext) {
            let (accounts, first, second) = two_accounts(cx);
            main_window(&first, cx);
            let center = center(cx);
            // A personal account has no org to switch to.
            cx.update(|cx| second.update(cx, |state, _| state.orgs.list.clear()));
            let chat = cx.update(|cx| {
                let state = second.read(cx);
                assert!(state.orgs.current().is_none());
                let open = state
                    .selection
                    .as_ref()
                    .map(|selection| selection.conversation_id().to_owned());
                state
                    .sidebar
                    .chats
                    .iter()
                    .map(|chat| chat.id.clone())
                    .find(|id| Some(id) != open.as_ref())
                    .expect("the demo has a chat that is not open")
            });
            let toast = cx.update(|cx| {
                center.update(cx, |center, cx| {
                    center.present_message_from(&second, &chat, cx)
                })
            });
            cx.run_until_parked();
            cx.update(|cx| center.update(cx, |center, cx| center.activate(toast, cx)));
            cx.run_until_parked();
            cx.update(|cx| {
                assert_eq!(accounts.read(cx).shown(cx), Some(second.clone()));
                assert!(second.read(cx).shown && !first.read(cx).shown);
                let selected = second
                    .read(cx)
                    .selection
                    .as_ref()
                    .map(|selection| selection.conversation_id().to_owned());
                assert_eq!(
                    selected,
                    Some(chat.clone()),
                    "the chat opens in its account"
                );
                let in_first = first
                    .read(cx)
                    .selection
                    .as_ref()
                    .map(|selection| selection.conversation_id().to_owned());
                assert_ne!(in_first, Some(chat.clone()), "not in the shown account");
            });
        }

        #[gpui_kit::test]
        fn an_org_turned_off_sends_no_toasts(cx: &mut TestAppContext) {
            let (_accounts, first, second) = two_accounts(cx);
            main_window(&first, cx);
            let center = center(cx);
            let org = crate::loaded_accounts::tests::guest(&second, cx);
            let toasts = |cx: &mut TestAppContext| {
                center.read_with(cx, |center, _| {
                    let stack = &center.stack;
                    stack
                        .ids()
                        .into_iter()
                        .filter(|id| stack.get(*id).is_some_and(|toast| !toast.dismissed))
                        .count()
                })
            };
            let message = |id: &str| crate::org_watch::OrgMessage {
                org: org.clone(),
                conversation_id: format!("19:{id}@thread.v2"),
                message_id: id.to_owned(),
                chat_title: "Fabrikam".to_owned(),
                sender_name: "Mara Lindqvist".to_owned(),
                preview: "Hello".to_owned(),
                direct: true,
            };
            let before = toasts(cx);
            let on = message("on");
            cx.update(|cx| {
                second.update(cx, |_, cx| {
                    cx.emit(crate::app_state::AppEvent::OrgMessage(on))
                })
            });
            cx.run_until_parked();
            assert_eq!(toasts(cx), before + 1, "an org that is on sends its toast");

            // The guest org loaded behind the window, with its own sync.
            cx.update(|cx| crate::loaded_accounts::show_org(slot(SECOND), org.clone(), cx));
            cx.update(|cx| crate::loaded_accounts::show_account(slot(FIRST), cx));
            cx.run_until_parked();
            let guest_state = cx.update(|cx| {
                crate::loaded_accounts::all_states(cx)
                    .into_iter()
                    .find(|state| state.read(cx).orgs.active_guest() == Some(&org))
                    .expect("the guest org is loaded")
            });
            let chat = cx.update(|cx| {
                guest_state
                    .read(cx)
                    .sidebar
                    .chats
                    .first()
                    .map(|chat| chat.id.clone())
                    .expect("the demo guest org has chats")
            });
            let arrive = |id: &str, cx: &mut TestAppContext| {
                let record = store::MessageRecord {
                    subject: None,
                    conversation_id: chat.clone(),
                    message_id: id.to_owned(),
                    reply_to_id: None,
                    sender_id: Some("8:orgid:someone-else".to_owned()),
                    sender_name: Some("Mara Lindqvist".to_owned()),
                    sender_application_id: None,
                    links_json: "[]".to_owned(),
                    created_at: chrono::Utc::now() + chrono::Duration::seconds(1),
                    edited_at: None,
                    deleted: false,
                    body_html: "Hello".to_owned(),
                    attachments_json: "[]".to_owned(),
                    reactions_json: "[]".to_owned(),
                    mentions_json: "[]".to_owned(),
                    call_event_json: None,
                    importance: Default::default(),
                };
                cx.update(|cx| {
                    guest_state.update(cx, |state, cx| {
                        state.store.upsert_messages(&[record]).unwrap();
                        cx.emit(crate::app_state::AppEvent::Messages(chat.clone()));
                    })
                });
                cx.run_until_parked();
            };
            arrive("guest-on", cx);
            assert_eq!(toasts(cx), before + 2, "its sync's message too");

            cx.update(|cx| {
                crate::loaded_accounts::set_org_active(slot(SECOND), org.clone(), false, cx)
            });
            cx.run_until_parked();
            assert_eq!(toasts(cx), before, "its toasts on screen go");
            let off = message("off");
            cx.update(|cx| {
                second.update(cx, |_, cx| {
                    cx.emit(crate::app_state::AppEvent::OrgMessage(off))
                })
            });
            cx.run_until_parked();
            arrive("guest-off", cx);
            assert_eq!(toasts(cx), before, "no toast from an org turned off");
            cx.update(|cx| {
                assert!(!super::super::org_turned_on(&guest_state, None, cx));
                assert!(
                    super::super::org_turned_on(&second, None, cx),
                    "the home org"
                );
            });
        }

        #[gpui_kit::test]
        fn notification_settings_follow_the_shown_account_and_a_toast_its_own(
            cx: &mut TestAppContext,
        ) {
            let (_accounts, first, second) = two_accounts(cx);
            main_window(&first, cx);
            let center = center(cx);
            cx.update(|cx| {
                let store = second.read(cx).store.clone();
                let mut saved = settings::load(&store);
                saved.corner = Corner::TopLeft;
                saved.mute_in_calls = true;
                settings::save(&store, &saved);
            });
            let shown = |cx: &mut TestAppContext| {
                center.read_with(cx, |center, _| {
                    (center.settings().corner, center.settings().mute_in_calls)
                })
            };
            assert_eq!(shown(cx), (Corner::BottomRight, false));

            // A toast of the hidden account follows that account's rules, the window's stay.
            let (own, hidden) = cx.update(|cx| {
                center.read_with(cx, |center, cx| {
                    (
                        center.settings_for(&first, cx).mute_in_calls,
                        center.settings_for(&second, cx).mute_in_calls,
                    )
                })
            });
            assert!(!own && hidden);

            cx.update(|cx| crate::loaded_accounts::show_account(slot(SECOND), cx));
            cx.run_until_parked();
            assert_eq!(shown(cx), (Corner::TopLeft, true));

            cx.update(|cx| crate::loaded_accounts::show_account(slot(FIRST), cx));
            cx.run_until_parked();
            assert_eq!(shown(cx), (Corner::BottomRight, false));
        }
    }
}
