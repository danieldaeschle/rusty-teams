use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::sidebar_model::unread_conversation_ids;
use app_ui_kit::spoken::joined;
#[cfg(target_os = "linux")]
use chrono::Offset;
use chrono::{DateTime, Local, Utc};
use gpui_kit::*;
use store::Sidebar;
use teams_core::{ForcedAvailability, ForcedKind};

use super::badge::{Badge, badge_for};
use super::calendar_alerts::{CalendarAlert, CalendarAlerts, EventTarget};
#[cfg(target_os = "linux")]
use super::desktop_payload::{
    self, DesktopKey, DesktopPayload, MeetingLabels, MessageLabels, RingLabels, action,
};
use super::incoming::{IncomingTracker, after_waiting};
use super::layout::{self, MEETING_HEIGHT, Slot, ring_height};
use super::meeting_view::MeetingToastView;
use super::platform::{
    self, NativeHandle, Tray, TrayCommand, TrayPresence, TrayPresenceKind, WorkArea,
};
#[cfg(target_os = "linux")]
use super::platform::{
    BusNotification, DesktopNotifications, NotificationEvent, NotificationImage,
};
use super::redraw::{Redraw, Shown, ShownToast};
use super::ring_view::RingView;
use super::rules::{
    ChatKind, Decision, Environment, Incoming, Preview, Settings, SoundThrottle, decide,
    decide_proposal, in_call, meeting_start_sound, ringtone_for, should_flash, should_ringback,
    shows_preview, waits_for_tag, with_my_tag,
};
use super::settings;
use super::sound_cache::{self, SoundHandle};
use super::sounds::{CallTone, Ringtone};
use super::stack::{
    AgentToast, AgentToastKind, FADE_IN, FAST_FADE, ReplyState, SENT_DURATION, SLOW_FADE,
    ToastModel, ToastReaction, ToastStack,
};
use super::taskbar::taskbar_badge_count;
use super::text::{DrawnPreview, ToastText, describe};
use super::tick_report::TickReport;
use super::toast::{PillView, ToastView};
use super::urgent_repeat::UrgentRepeats;
use crate::active_appearance::{self, ActiveAppearance};
use crate::active_locale::ActiveLocale;
use crate::activity_center::ActivityCenter;
use crate::agent_api::{self, pending::PendingProposal};
use crate::agents::{AgentRun, AgentRunsEvent, RunState};
use crate::app_state::{AppEvent, AppState, MessagesInFront, selection_for_or_store};
use crate::appearance::AppIcon;
use crate::autostart::{self, StartupSettings};
use crate::call::DemoScene;
use crate::call::second_ringer::load_second_ringer;
use crate::data::{self, Directory, PresenceKind};
use crate::emoji::Recent;
use crate::emoticons;
use crate::i18n::{tr, tr_with};
use crate::org_watch::OrgMessage;
use crate::outbox::deliver_personal;
use crate::outgoing::Outgoing;
use crate::own_status;
use crate::rows::{api_reaction, reaction_text};
use crate::runtime;
use crate::settings_section::SettingsSection;
use crate::single_instance;
use crate::views::app_hooks;
use crate::views::shortcuts::OpenCalendar;
use app_desktop::{notify::wake, notify::wake::Waker};
use chatsvc::sounds::RingtoneCallType;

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
const DEMO_INVITE_ENV: &str = "TEAMS_DEMO_INVITE";
const DEMO_CALL_ENV: &str = "TEAMS_DEMO_CALL";
const DEMO_SCENE_DELAY: Duration = Duration::from_millis(1500);
const AGENT_BODY_LINES: usize = 2;

/// The cards the main window shows itself, in the order they stack.
pub(super) struct InAppCards {
    pub corner: super::rules::Corner,
    pub toasts: Vec<(u64, f32)>,
    pub calls: Vec<(CallToast, f32)>,
    pub hide_all: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum CallToast {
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
    fn place(&self, slot: Slot, x: i32, scale: f32, cx: &mut App) {
        let rect = (x, slot.y, slot.width, slot.height);
        let previous = self.placed.get();
        if previous == Some(rect) {
            return;
        }
        if let Some(native) = self.native {
            match previous {
                Some(_) => platform::place_rect(native, x, slot.y, slot.width, slot.height),
                None => platform::place(native, x, slot.y, slot.width, slot.height),
            }
            self.placed.set(Some(rect));
            // WM_SIZE arrives while the app is borrowed, so GPUI drops its own resize report.
            self.handle
                .update(cx, |_, window, cx| window.bounds_changed(cx))
                .ok();
            return;
        }
        let moved = self
            .handle
            .update(cx, |_, window, cx| {
                window.move_to(point(px(x as f32 / scale), px(slot.y as f32 / scale)));
                // Only what the slot gained or lost: with client decorations the window is
                // larger than its slot.
                let grown = previous.map_or(0, |(_, _, _, height)| slot.height - height);
                if grown != 0 {
                    let content = window.viewport_size();
                    let zoom = window.bounds().size.height / content.height;
                    let height = content.height + px(grown as f32 / scale / zoom);
                    window.resize(size(content.width, height));
                }
                window.bounds_changed(cx);
            })
            .is_ok();
        if moved {
            self.placed.set(Some(rect));
        }
    }
}

/// A loaded org whose new chat messages become toasts. The window shows the one in `app`.
struct Source {
    state: Entity<AppState>,
    tracker: IncomingTracker,
    calendar_alerts: CalendarAlerts,
    _subscription: Subscription,
}

impl Source {
    fn watch(state: &Entity<AppState>, cx: &mut Context<NotificationCenter>) -> Source {
        Source {
            state: state.clone(),
            tracker: IncomingTracker::new(Utc::now()),
            calendar_alerts: CalendarAlerts::new(Utc::now()),
            _subscription: cx.subscribe(state, |this, state, event: &AppEvent, cx| {
                this.on_app_event(&state, event, cx);
            }),
        }
    }
}

const PREVIEW_CHECK: Duration = Duration::from_millis(200);

pub struct NotificationCenter {
    app: Entity<AppState>,
    /// The home org of every account: rings and meeting reminders come from its registration and
    /// calendar. Agents work with the first one.
    homes: Vec<Entity<AppState>>,
    /// The org that holds the call, else the home org.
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
    /// Org, conversation and message of each tag mention waiting for whether I am in the tag.
    tag_lookups: HashSet<(EntityId, String, String)>,
    windows: HashMap<u64, OpenWindow>,
    /// A card with an open reply field has it.
    #[cfg(target_os = "linux")]
    pub(super) keyboard: platform::BorrowedKeyboard,
    opening: HashSet<u64>,
    call_windows: HashMap<CallToast, OpenWindow>,
    call_opening: HashSet<CallToast>,
    ring_tone: Option<(RingtoneCallType, SoundHandle)>,
    ringback: Option<SoundHandle>,
    reconnecting: Option<SoundHandle>,
    /// The sound that plays from Settings, and the button that shows it.
    preview: Option<(&'static str, SoundHandle)>,
    preview_ended: Task<()>,
    demo_mode: bool,
    pill: Option<OpenWindow>,
    pill_opening: bool,
    hover_hold: bool,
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
    desktop_targets: super::desktop_targets::DesktopTargets,
    #[cfg(target_os = "linux")]
    desktop_withdraw: Vec<String>,
    /// Withdraw every retained desktop notification on the next sync (the switch was turned on).
    #[cfg(target_os = "linux")]
    desktop_clear_history: bool,
    #[cfg(target_os = "linux")]
    desktop_avatar_cache: HashMap<String, (u64, NotificationImage)>,
    last_tray_presence: Option<TrayPresence>,
    meeting_menu: Option<(String, Vec<platform::MeetingShortcut>)>,
    meeting_check: Instant,
    active_meeting: Option<u64>,
    #[cfg(windows)]
    jump_list: Option<platform::JumpList>,
    app_icon: AppIcon,
    badge_test: Option<Instant>,
    native_status: Option<&'static str>,
    shown_badge: Option<Badge>,
    animations: bool,
    _activity_observation: Subscription,
    _appearance_observation: Subscription,
    _locale_observation: Subscription,
    _agent_subscription: Option<Subscription>,
    started_at: DateTime<Utc>,
    known_proposals: HashSet<String>,
    /// One for the agents of every account.
    _proposal_observations: Vec<Subscription>,
    tick_report: TickReport,
    redraw: Redraw,
    /// Wakes this center's tick loop and no other: every app has its own.
    waker: Arc<Waker>,
}

// A response can outlive the app that posted it. Never apply an old
// notification action to a recycled toast ID in a new process.
fn native_prefix() -> &'static str {
    static PREFIX: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PREFIX.get_or_init(|| {
        format!(
            "rusty-message-{}-{}-",
            std::process::id(),
            chrono::Utc::now().timestamp_micros()
        )
    })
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
        let initial_presence = tray_presence_from(app.read(cx));
        let (waker, mut wakes) = wake::channel();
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
            this.meeting_check = Instant::now();
            this.relocalize_tray();
            this.sync_tray(cx);
        });
        let loaded = app_hooks::loaded_orgs(cx);
        let mut homes = app_hooks::accounts(cx);
        if homes.is_empty() {
            homes.push(loaded.first().cloned().unwrap_or_else(|| app.clone()));
        }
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
        let proposal_observations = homes
            .iter()
            .filter_map(|home| Self::observe_proposals(home, cx))
            .collect();

        let this = cx.weak_entity();
        cx.on_system_notification_response(move |response, cx| {
            let Some(id) = response
                .tag
                .strip_prefix(native_prefix())
                .and_then(|s| s.parse::<u64>().ok())
            else {
                // The alert of an earlier start: nothing tells which chat it was for.
                #[cfg(target_os = "macos")]
                if let Some(text) = typed_reply(response.action_id.as_deref()) {
                    let _ = this.update(cx, |center, cx| center.show_unsent_text(&text, cx));
                }
                return;
            };
            let _ = this.update(cx, |center, cx| {
                if let Some(status) = match response.action_id.as_deref() {
                    Some("rusty:denied") => Some("notify.delivery_denied"),
                    Some("rusty:error") => Some("notify.delivery_error"),
                    Some("rusty:accepted") => Some("notify.delivery_accepted"),
                    _ => None,
                } {
                    if let Some(card) = center.desktop_targets.take_card(id) {
                        center.native_status = Some(status);
                        if status != "notify.delivery_accepted" {
                            center.desktop_targets.remove(id);
                            center.stack.put_back(*card, Instant::now());
                            center.sync_windows(cx);
                        }
                        cx.notify();
                        return;
                    }
                    let Some(incoming) = center.desktop_targets.take_pending(id) else {
                        return;
                    };
                    center.native_status = Some(status);
                    if status != "notify.delivery_accepted" {
                        let Some(source) = center
                            .desktop_targets
                            .get(id)
                            .and_then(|t| t.source.clone())
                        else {
                            return;
                        };
                        center.withdraw_native_messages(&incoming.conversation_id, &source, cx);
                        // Preserve the message without playing its sound twice.
                        let now = Instant::now();
                        let outcome = center.stack.push_from(Some(&source), &incoming, now);
                        if let Some(model) = center.stack.get_mut(outcome.id) {
                            model.time = crate::format::clock_label(&chrono::Local::now());
                            if source != center.app {
                                model.org = source.read(cx).orgs.current().cloned();
                            }
                        }
                        center.sync_windows(cx);
                    }
                    cx.notify();
                    return;
                }
                if let Some(target) = center.desktop_targets.get(id).cloned()
                    && target.conversation_id != "test-notification"
                {
                    #[cfg(target_os = "macos")]
                    if let Some(text) = typed_reply(response.action_id.as_deref()) {
                        let source = center.target_state(&target);
                        center.reply_to_target(id, text, cx);
                        center.withdraw_native_messages(&target.conversation_id, &source, cx);
                        return;
                    }
                    if response.action_id.as_deref() == Some("mark-read") {
                        let source = target.source.as_ref().unwrap_or(&center.app).clone();
                        if target.is_channel {
                            source.update(cx, |state, cx| {
                                state.mark_channel_read(&target.conversation_id, cx)
                            });
                        } else {
                            center.mark_conversation_read(&target.conversation_id, &source, cx);
                        }
                        center.withdraw_native_messages(&target.conversation_id, &source, cx);
                    } else {
                        center.open_target(target, cx);
                    }
                } else {
                    #[cfg(target_os = "macos")]
                    if let Some(text) = typed_reply(response.action_id.as_deref()) {
                        center.show_unsent_text(&text, cx);
                        return;
                    }
                    center.raise_main_window(cx);
                }
            });
        });
        let mut center = NotificationCenter {
            started_at: Utc::now(),
            tick_report: TickReport::new(Instant::now()),
            redraw: Redraw::default(),
            known_proposals: HashSet::new(),
            _proposal_observations: proposal_observations,
            main_window: window.window_handle(),
            main_native: platform::native_handle(window),
            settings,
            startup: StartupSettings::load(&app.read(cx).store, !app.read(cx).mode.demo),
            stack: ToastStack::waking(waker.clone()),
            sources,
            throttle: SoundThrottle::default(),
            urgent_repeats: UrgentRepeats::default(),
            tag_lookups: HashSet::new(),
            windows: HashMap::new(),
            #[cfg(target_os = "linux")]
            keyboard: Default::default(),
            opening: HashSet::new(),
            call_windows: HashMap::new(),
            call_opening: HashSet::new(),
            ring_tone: None,
            ringback: None,
            reconnecting: None,
            preview: None,
            preview_ended: Task::ready(()),
            demo_mode: app.read(cx).mode.demo,
            pill: None,
            pill_opening: false,
            hover_hold: false,
            tray,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            launcher_badge: (!app.read(cx).mode.demo).then(|| platform::LauncherBadge::start(0)),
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
            desktop_targets: Default::default(),
            #[cfg(target_os = "linux")]
            desktop_withdraw: Vec::new(),
            #[cfg(target_os = "linux")]
            desktop_clear_history: false,
            #[cfg(target_os = "linux")]
            desktop_avatar_cache: HashMap::new(),
            last_tray_presence,
            meeting_menu: None,
            meeting_check: Instant::now(),
            active_meeting: None,
            #[cfg(windows)]
            jump_list: None,
            app_icon,
            badge_test: None,
            native_status: None,
            shown_badge: None,
            animations: platform::animations_enabled(),
            calls: homes[0].clone(),
            homes,
            app,
            activity,
            _activity_observation: activity_observation,
            _appearance_observation: appearance_observation,
            _locale_observation: locale_observation,
            _agent_subscription: agent_subscription,
            waker: Arc::new(waker),
        };
        center.stack.stay = center.settings.stay;
        center.refresh_badge(cx);
        single_instance::wake_on_command(&center.waker);
        #[cfg(windows)]
        cx.on_app_quit(|this, _| {
            this.jump_list.take();
            async {}
        })
        .detach();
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

    /// The account that the app's own agents work with.
    fn agent_home(&self) -> &Entity<AppState> {
        &self.homes[0]
    }

    /// The home org of the account in the window, whose calendar the menus show.
    fn shown_home(&self, cx: &App) -> Entity<AppState> {
        self.home_of(&self.app, cx)
    }

    fn home_of(&self, state: &Entity<AppState>, cx: &App) -> Entity<AppState> {
        let own = (self.homes.iter()).find(|home| Self::same_account(home, state, cx));
        own.unwrap_or(&self.homes[0]).clone()
    }

    fn same_account(a: &Entity<AppState>, b: &Entity<AppState>, cx: &App) -> bool {
        a == b || a.read(cx).account == b.read(cx).account
    }

    /// The account that rings, else the first one.
    pub(super) fn ring_owner(&self, ring_id: u64, cx: &App) -> Entity<AppState> {
        let owner = (self.homes.iter()).find(|home| home.read(cx).rings.get(ring_id).is_some());
        owner.unwrap_or(&self.homes[0]).clone()
    }

    pub(super) fn meeting_owner(&self, toast_id: u64, cx: &App) -> Entity<AppState> {
        let owner =
            (self.homes.iter()).find(|home| home.read(cx).meeting_toasts.get(toast_id).is_some());
        owner.unwrap_or(&self.homes[0]).clone()
    }

    fn observe_proposals(home: &Entity<AppState>, cx: &mut Context<Self>) -> Option<Subscription> {
        let api = agent_api::of_account(home.read(cx), cx)?;
        Some(cx.observe(&api, |this, _, cx| this.on_proposals(cx)))
    }

    fn is_ringing(&self, cx: &App) -> bool {
        self.homes
            .iter()
            .any(|home| home.read(cx).rings.is_ringing())
    }

    /// `AppState::call_coming` in any account.
    pub fn call_coming(&self, cx: &App) -> bool {
        self.homes.iter().any(|home| home.read(cx).call_coming())
    }

    /// The settings a toast of `source` follows: the ones of this device, with the mutes and
    /// the preview of its own org and the sounds of its own account.
    fn settings_for(&self, source: &Entity<AppState>, cx: &App) -> Settings {
        let mut settings = self.settings.clone();
        let state = source.read(cx);
        if *source != self.app {
            settings.account = state.account_chat_settings().notifications;
        }
        if !Self::same_account(&self.app, source, cx)
            && let Some(sounds) = state.account_sounds.clone()
        {
            settings.sounds = sounds;
        }
        settings
    }

    /// "Show message preview" is a setting of the account the toast is for.
    pub(super) fn previews(&self, toast: &ToastModel, cx: &App) -> bool {
        shows_preview(&self.settings_for(&self.owner_of(toast), cx))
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

    /// The preview with the org emoji pictures of the toast's own org. Only a decoded picture
    /// replaces its name; while a toast is up it is drawn again twice a second, so it appears once ready.
    pub fn drawn_preview(
        &self,
        toast: &ToastModel,
        text: &ToastText,
        cx: &mut App,
    ) -> DrawnPreview {
        text.drawn_preview(|url| {
            let org = toast.source.as_ref().unwrap_or(&self.app);
            let directory = &org.read(cx).directory;
            let image = directory.image(url).or_else(|| {
                let arrival_url = chatsvc::org_emoji_arrival_url(url)?;
                directory.image(&arrival_url)
            })?;
            let path = image.path.clone();
            cx.fetch_asset::<ImgResourceLoader>(&Resource::Path(path.clone().into()))?
                .ok()?;
            Some(path)
        })
    }

    pub fn reply_text(&self, id: u64) -> Option<String> {
        self.stack.get(id).map(|toast| toast.reply_text.clone())
    }

    pub fn startup(&self) -> StartupSettings {
        self.startup
    }

    /// After something else changed the entry of the system.
    pub fn read_auto_start(&mut self, cx: &mut Context<Self>) {
        self.startup.auto_start = autostart::is_enabled(&crate::app_name());
        cx.notify();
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

    /// Windows shows its own page then: only the user can pick the app for a kind of link.
    pub fn set_teams_links(&mut self, on: bool, cx: &mut Context<Self>) {
        if !self.demo_mode {
            if let Err(error) = app_base::link_handler::offer(on) {
                self.app.update(cx, |state, cx| {
                    state.raise_notice(
                        tr_with(
                            "notify.teams_links_failed",
                            &[("error", &error.to_string())],
                        ),
                        None,
                        cx,
                    )
                });
                return;
            }
            if on {
                app_base::open_link::open_default_apps_settings(cx);
            }
        }
        self.startup.teams_links = on;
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
        let was_off = self.settings.all_off;
        let was_in_app = self.settings.in_app_only;
        let used_system = self.settings.use_system_notifications();
        change(&mut self.settings);
        self.stack.stay = self.settings.stay;
        settings::save(&self.app.read(cx).store, &self.settings);
        if used_system != self.settings.use_system_notifications() {
            self.native_status = None;
        }
        if (used_system && !self.settings.use_system_notifications())
            || (!was_off && self.settings.all_off)
        {
            self.withdraw_native(None, cx);
        }
        if self.settings.in_app_only != was_in_app {
            self.sync_windows(cx);
        }
        if self.settings.all_off != was_off {
            if self.settings.all_off
                && let Some(native) = self.main_native
            {
                platform::stop_flash(native);
            }
            self.hide_all(cx);
            #[cfg(target_os = "linux")]
            if self.settings.all_off && self.desktop.is_some() {
                // Messages that already left the stack are still in the desktop's history.
                // `desktop_history` stays: an entry the desktop refuses to close is still
                // withdrawn once its conversation is read.
                self.desktop_clear_history = true;
            }
            self.sync_windows(cx);
            let ringing = self.is_ringing(cx);
            self.ring_tone = None;
            self.sync_ring_tone(ringing, cx);
        }
        self.show_in_tray(self.settings.show_in_tray, cx);
        self.refresh_badge(cx);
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
            Ringtone::Beep.file_name(),
        ];
        let ringtones: BTreeSet<&'static str> = RingtoneCallType::ALL
            .into_iter()
            .map(|call_type| sounds.ringtones.get(call_type).file_name())
            .collect();
        let ringtones: Vec<&'static str> = ringtones.into_iter().collect();
        let call_tones = CallTone::ALL.map(CallTone::file_name);
        sound_cache::prefetch(&chosen, cx);
        sound_cache::prefetch(&ringtones, cx);
        sound_cache::prefetch(&call_tones, cx);
    }

    /// Plays a sound for Settings. `button` shows «Stop preview» until it ends.
    pub fn preview_sound(
        &mut self,
        button: &'static str,
        file_name: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.preview = Some((button, sound_cache::start(file_name, false, cx)));
        cx.notify();
        self.preview_ended = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PREVIEW_CHECK).await;
                let ended = this.update(cx, |center, cx| {
                    let ended = center
                        .preview
                        .as_ref()
                        .is_none_or(|(_, sound)| !sound.is_playing());
                    if ended {
                        center.stop_preview(cx);
                    }
                    ended
                });
                if ended.unwrap_or(true) {
                    return;
                }
            }
        });
    }

    pub fn stop_preview(&mut self, cx: &mut Context<Self>) {
        if self.preview.take().is_some() {
            cx.notify();
        }
    }

    pub fn is_previewing(&self, button: &str) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|(playing, _)| *playing == button)
    }

    /// Whether this instance currently has a Linux desktop notification daemon able to play
    /// the OS alert sound.
    pub fn desktop_sound_available(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.desktop
                .as_ref()
                .is_some_and(DesktopNotifications::connected)
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Plays the Teams notification sound when active, or marks the visible toast so the Linux
    /// desktop notification daemon plays its alert sound instead. Queued toasts play Teams' sound
    /// immediately rather than delaying sound until promotion.
    fn trigger_toast_sound(&mut self, id: u64, urgent: bool, cx: &App) {
        let settings = self.settings_for(&self.toast_state(id), cx);
        let os_allowed = self
            .stack
            .get(id)
            .is_some_and(|toast| !toast.queued && !toast.dismissed)
            && !settings.plays_teams_notification_sound()
            && self.desktop_sound_available();
        if os_allowed {
            if let Some(model) = self.stack.get_mut(id) {
                model.os_sound = true;
            }
        } else if urgent {
            sound_cache::play(settings.sounds.urgent_sound_type.file_name(), cx);
        } else {
            sound_cache::play(settings.sounds.notification_sound_type.file_name(), cx);
        }
    }

    /// The window shows `state` now: selection, badge and tray follow it.
    pub fn show(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        self.watch_org(state, cx);
        let other_account = !Self::same_account(&self.app, state, cx);
        self.app = state.clone();
        self.settings.account = state.read(cx).account_chat_settings().notifications;
        if other_account {
            self.on_account_sounds(cx);
            self.meeting_check = Instant::now();
        }
        if let Some(activity) = app_hooks::activity_for(state, cx) {
            self.use_activity(activity, cx);
        }
        self.on_selection(cx);
        self.sync_tray(cx);
    }

    /// Call sounds and the call's tray state follow the org that holds the call.
    pub fn follow_call(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        if self.calls != *state {
            self.calls = state.clone();
            self.meeting_check = Instant::now();
            self.sync_call_sounds(cx);
            // The quiet call banner warns while a call is in progress.
            cx.notify();
        }
    }

    /// The badge counts the activity feed of the org the window shows.
    pub fn use_activity(&mut self, activity: Entity<ActivityCenter>, cx: &mut Context<Self>) {
        self._activity_observation = cx.observe(&activity, |this, _, cx| this.refresh_badge(cx));
        self.activity = activity;
        self.refresh_badge(cx);
    }

    pub fn forget_org(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        for id in self.desktop_targets.forget(state) {
            if !cfg!(target_os = "linux") {
                cx.dismiss_system_notification(&format!("{}{id}", native_prefix()));
            }
        }
        self.sources.retain(|source| source.state != *state);
        self.refresh_badge(cx);
    }

    /// Toasts for the new chat messages of another loaded org, beside the ones of the org the window shows.
    pub fn watch_org(&mut self, state: &Entity<AppState>, cx: &mut Context<Self>) {
        if !self.sources.iter().any(|source| source.state == *state) {
            self.sources.push(Source::watch(state, cx));
        }
    }

    /// Rings and meeting reminders of an account that was added.
    pub fn watch_account(&mut self, home: &Entity<AppState>, cx: &mut Context<Self>) {
        if !self.homes.contains(home) {
            self.homes.push(home.clone());
            self._proposal_observations
                .extend(Self::observe_proposals(home, cx));
        }
        self.watch_org(home, cx);
        self.waker.wake();
    }

    fn on_app_event(
        &mut self,
        source: &Entity<AppState>,
        event: &AppEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            AppEvent::CallHistory | AppEvent::Calendar(_) if self.homes.contains(source) => {
                self.meeting_check = Instant::now();
                if cfg!(target_os = "macos") {
                    self.sync_tray(cx);
                }
            }
            AppEvent::Messages(conversation_id) => self.on_messages(source, conversation_id, cx),
            AppEvent::MissedUpdates { .. } if agent_api::catches_up(source, cx) => {
                let known = self.sources.iter_mut().find(|known| known.state == *source);
                if let Some(known) = known {
                    known.tracker.catches_up(Utc::now());
                }
            }
            AppEvent::Activity if self.homes.contains(source) => self.on_calendar_news(source, cx),
            AppEvent::OrgMessage(message) => self.present_org_message(source, message, cx),
            AppEvent::Ring if self.homes.contains(source) => self.on_rings_changed(cx),
            AppEvent::MeetingReminder if self.homes.contains(source) => {
                self.on_meeting_reminder(cx)
            }
            AppEvent::MeetingChime if self.homes.contains(source) => {
                self.on_meeting_chime(source, cx)
            }
            AppEvent::CallTone(tone) if *source == self.calls => self.on_call_tone(*tone, cx),
            // Every loaded org keeps its own reminders; a due one is shown once, from any org.
            AppEvent::ReminderDue(reminder) => self.present_reminder(source, reminder, cx),
            AppEvent::Call if *source == self.calls => {
                // Media updates are frequent. Rebuild immediately only when
                // the active meeting changes, including entry from the lobby.
                let key = super::up_next::current_key(self.calls.read(cx), self.calls.entity_id());
                if key != self.active_meeting {
                    self.active_meeting = key;
                    self.meeting_check = Instant::now();
                }
                self.sync_call_sounds(cx);
                // The quiet call banner warns while a call is in progress.
                cx.notify();
            }
            AppEvent::Sidebar => {
                self.on_listed_chats(source, cx);
                self.refresh_badge(cx);
            }
            AppEvent::DeviceSettings(settings) if self.homes.contains(source) => {
                let settings = (**settings).clone();
                self.update_settings(cx, |current| *current = settings);
            }
            // Also from a chat window of another org, which the main window then shows.
            AppEvent::ShowConversation | AppEvent::Document if !self.main_window_active(cx) => {
                self.raise_main_window(cx)
            }
            _ if *source != self.app => {}
            AppEvent::Selection => self.on_selection(cx),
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
            AppEvent::Directory
                | AppEvent::Typing
                | AppEvent::LocalPreviews
                | AppEvent::StoredDrafts
                | AppEvent::Images(_)
                | AppEvent::Caption(_)
        ) {
            self.waker.wake();
        }
    }

    /// `false` while the Linux desktop shows the notifications, which takes text only.
    fn draws_own_cards(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.desktop.is_none() || self.settings.in_app_only;
        #[cfg(not(target_os = "linux"))]
        true
    }

    fn withdraw_native(&mut self, conversation: Option<(&str, &Entity<AppState>)>, cx: &App) {
        // The Linux daemon tracks its own history and action targets.
        if cfg!(target_os = "linux") && !self.demo_mode {
            return;
        }
        for id in self.desktop_targets.withdraw(conversation) {
            cx.dismiss_system_notification(&format!("{}{id}", native_prefix()));
        }
    }

    /// The messages of the chat are read or replaced. Its reminders stay.
    fn withdraw_native_messages(
        &mut self,
        conversation_id: &str,
        source: &Entity<AppState>,
        cx: &App,
    ) {
        // One of them can be from before the org was loaded.
        self.withdraw_native_watched(conversation_id, cx);
        for id in self
            .desktop_targets
            .withdraw_messages(conversation_id, source)
        {
            cx.dismiss_system_notification(&format!("{}{id}", native_prefix()));
        }
    }

    /// The chat of an org that is not loaded got a newer message, or is open now.
    fn withdraw_native_watched(&mut self, conversation_id: &str, cx: &App) {
        // As in `withdraw_native`.
        if cfg!(target_os = "linux") && !self.demo_mode {
            return;
        }
        for id in self.desktop_targets.withdraw_watched(conversation_id) {
            cx.dismiss_system_notification(&format!("{}{id}", native_prefix()));
        }
    }

    /// Whether alerts go to Notification Center or Windows. Linux has its own D-Bus backend with
    /// inline replies. Demo messages stay local except when the user explicitly sends a test.
    fn alerts_in_system(&self, test: bool) -> bool {
        let native = if self.demo_mode {
            test
        } else {
            cfg!(any(windows, target_os = "macos"))
        };
        #[cfg(target_os = "macos")]
        let native = native && platform::is_bundled();
        native && self.settings.use_system_notifications()
    }

    /// Shows an alert `present` does not handle: in the system when that is chosen, else as a card.
    fn show_alert(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.alerts_in_system(false) {
            self.hand_to_system(id, cx);
        }
        self.sync_windows(cx);
    }

    fn hand_to_system(&mut self, id: u64, cx: &App) {
        let Some(card) = self.stack.remove(id) else {
            return;
        };
        let text = describe(&card, self.previews(&card, cx));
        let title = if card.reminder {
            format!("{} - {}", text.title, tr("state.reminder.toast_subtitle"))
        } else if card.watched() {
            self.withdraw_native_watched(&card.conversation_id, cx);
            format!("{} - {}", text.title, text.subtitle)
        } else {
            text.title
        };
        // The window can show another org by the time the alert is clicked.
        let source = card.source.clone().or_else(|| {
            (!card.watched() && !card.conversation_id.is_empty()).then(|| self.app.clone())
        });
        let evicted = self.desktop_targets.remember(
            id,
            super::desktop_targets::DesktopTarget {
                pending: None,
                message: None,
                stands_alone: true,
                mention: false,
                seen_unread: false,
                conversation_id: card.conversation_id.clone(),
                message_id: card.message_id.clone(),
                org: card.org.clone(),
                source,
                watched_by: card.watched_by.clone(),
                is_channel: matches!(card.kind, ChatKind::Channel { .. }),
                proposal_id: None,
                from_agent: false,
                event: card.event.clone(),
                card: Some(Box::new(card)),
            },
        );
        if let Some(evicted) = evicted {
            cx.dismiss_system_notification(&format!("{}{evicted}", native_prefix()));
        }
        cx.show_system_notification(SystemNotification {
            tag: format!("{}{id}", native_prefix()).into(),
            title: title.into(),
            body: text.preview.into(),
            actions: Vec::new(),
        });
    }

    fn on_selection(&mut self, cx: &mut Context<Self>) {
        let selected = self
            .app
            .read(cx)
            .selection
            .as_ref()
            .map(|selection| selection.conversation_id().to_owned());
        if let Some(conversation_id) = selected {
            self.withdraw_native(Some((&conversation_id, &self.app.clone())), cx);
            self.withdraw_native_watched(&conversation_id, cx);
            self.stack.remove_conversation(&conversation_id);
            self.urgent_repeats.stop_conversation(&conversation_id);
            self.tag_lookups
                .retain(|(_, waiting, _)| *waiting != conversation_id);
        }
        self.refresh_badge(cx);
    }

    /// My user ids in the other loaded orgs, read again on every look: an org can load meanwhile.
    fn own_elsewhere(&self, source: &Entity<AppState>, cx: &App) -> Vec<String> {
        self.sources
            .iter()
            .filter(|known| known.state != *source)
            .filter_map(|known| known.state.read(cx).directory.me.as_ref())
            .map(|me| me.user_id.clone())
            .collect()
    }

    fn on_messages(
        &mut self,
        source: &Entity<AppState>,
        conversation_id: &str,
        cx: &mut Context<Self>,
    ) {
        let own_elsewhere = self.own_elsewhere(source, cx);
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
        let arrived = tracker.take_just_arrived();
        for incoming in found {
            self.handle_incoming_from(source, incoming, cx);
        }
        self.tell_what_is_in_front(source, arrived, cx);
        self.refresh_badge(cx);
    }

    /// Messages that came before their chat was in the chat list, the first messages of a new
    /// chat, count once the reloaded list has it.
    fn on_listed_chats(&mut self, source: &Entity<AppState>, cx: &mut Context<Self>) {
        let own_elsewhere = self.own_elsewhere(source, cx);
        let Some(tracker) = self
            .sources
            .iter_mut()
            .find(|known| known.state == *source)
            .map(|known| &mut known.tracker)
            .filter(|tracker| tracker.has_unlisted())
        else {
            return;
        };
        tracker.set_own_elsewhere(own_elsewhere);
        let state = source.read(cx);
        let my_user_id = state.directory.me.as_ref().map(|me| me.user_id.clone());
        let found = tracker.collect_unlisted(
            &state.store,
            &state.sidebar,
            my_user_id.as_deref(),
            &state.late_arrivals,
        );
        let arrived = tracker.take_just_arrived();
        for incoming in found {
            self.handle_incoming_from(source, incoming, cx);
        }
        self.tell_what_is_in_front(source, arrived, cx);
    }

    fn environment(&self, conversation_id: &str, cx: &mut Context<Self>) -> Environment {
        self.environment_of(&self.app, conversation_id, cx)
    }

    /// Presence is the one in the org that gets the notification. A pause counts for all
    /// accounts, and only the state in the window is sure to know the current one.
    fn environment_of(
        &self,
        source: &Entity<AppState>,
        conversation_id: &str,
        cx: &mut Context<Self>,
    ) -> Environment {
        let state = source.read(cx);
        let shown = self.app.read(cx);
        let selected = Self::same_account(&self.app, source, cx)
            && !shown.conversation_covered
            && shown
                .selection
                .as_ref()
                .is_some_and(|selection| selection.conversation_id() == conversation_id);
        let own_do_not_disturb = own_do_not_disturb(state);
        let own_busy = matches!(
            own_presence(state),
            PresenceKind::Busy | PresenceKind::BusyOutOfOffice
        );
        let server_in_call = match (state.engine.as_ref(), state.directory.me.as_ref()) {
            (Some(engine), Some(me)) => data::in_call(engine, &me.user_id),
            _ => false,
        };
        let call = self.calls.read(cx).call.as_ref();
        let in_call = in_call(server_in_call, call.map(|call| &call.model));
        let muted_for_meeting = call
            .filter(|call| call.model.is_active())
            .and_then(|call| call.notifications_muted);
        let paused = shown.notifications_paused(chrono::Utc::now());
        Environment {
            chat_in_foreground: selected && self.main_window_active(cx),
            system_quiet: platform::system_quiet(),
            own_do_not_disturb,
            paused,
            own_busy,
            in_call,
            muted_for_meeting,
        }
    }

    fn message_environment(
        &self,
        source: &Entity<AppState>,
        incoming: &Incoming,
        cx: &mut Context<Self>,
    ) -> Environment {
        let (conversation_id, message_id) = (&incoming.conversation_id, &incoming.message_id);
        let mut environment = self.environment_of(source, conversation_id, cx);
        environment.chat_in_foreground |=
            active_pop_out_shows(source, conversation_id, message_id, cx);
        environment
    }

    fn main_window_active(&self, cx: &mut Context<Self>) -> bool {
        self.main_window
            .update(cx, |_, window, _| window.is_window_active())
            .unwrap_or(false)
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
        incoming.chat.from_priority_contact = incoming
            .sender_id
            .as_ref()
            .is_some_and(|sender| source.read(cx).priority_contacts.contains(sender));
        hide_request_text(source, &mut incoming, cx);
        let bubble_text = one_line(&incoming.preview);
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
        let environment = self.message_environment(source, &incoming, cx);
        self.show_incoming(source, &incoming, environment, cx);
        if !environment.chat_in_foreground {
            self.urgent_repeats.track(&incoming, Utc::now());
            self.waker.wake();
        }
        if waits_for_tag(&self.settings_for(source, cx), &incoming, environment) {
            self.show_if_in_tag(source, with_my_tag(incoming), cx);
        }
    }

    /// Messages of the conversation in front have no toast: a screen reader says them there.
    /// Together, because it says things that appear at the same time in any order.
    fn tell_what_is_in_front(
        &mut self,
        source: &Entity<AppState>,
        mut arrived: Vec<Incoming>,
        cx: &mut Context<Self>,
    ) {
        arrived
            .retain(|incoming| (self.message_environment(source, incoming, cx)).chat_in_foreground);
        let Some(newest) = arrived.last() else {
            return;
        };
        let (conversation_id, newest_id) =
            (newest.conversation_id.clone(), newest.message_id.clone());
        let lines = arrived.into_iter().map(|mut incoming| {
            hide_request_text(source, &mut incoming, cx);
            joined([incoming.sender_name, one_line(&incoming.preview)])
        });
        let messages = MessagesInFront {
            conversation_id,
            newest_id,
            words: lines.collect::<Vec<_>>().join("\n"),
        };
        source.update(cx, |_, cx| cx.emit(AppEvent::MessagesInFront(messages)));
    }

    fn show_incoming(
        &mut self,
        source: &Entity<AppState>,
        incoming: &Incoming,
        environment: Environment,
        cx: &mut Context<Self>,
    ) {
        let decision = decide(&self.settings_for(source, cx), incoming, environment);
        self.present(source, incoming, decision, cx);
        if should_flash(&self.settings, decision.toast, self.main_window_active(cx))
            && let Some(native) = self.main_native
        {
            platform::flash(native);
        }
    }

    /// Shows a message with a tag mention once Teams counts me in the tag. When that cannot be
    /// found out it shows too: a toast too many is better than a missed call for help.
    fn show_if_in_tag(
        &mut self,
        source: &Entity<AppState>,
        incoming: Incoming,
        cx: &mut Context<Self>,
    ) {
        let key = (
            source.entity_id(),
            incoming.conversation_id.clone(),
            incoming.message_id.clone(),
        );
        self.tag_lookups.insert(key.clone());
        let engine = source.read(cx).engine.clone();
        let lookup = engine.map(|engine| {
            let (conversation_id, message_id) = (
                incoming.conversation_id.clone(),
                incoming.message_id.clone(),
            );
            runtime::spawn(async move {
                engine
                    .tag_mention_reaches_me(&conversation_id, &message_id)
                    .await
            })
        });
        let source = source.clone();
        cx.spawn(async move |this, cx| {
            let in_tag = match lookup {
                Some(lookup) => !matches!(lookup.await, Ok(Some(false))),
                None => true,
            };
            this.update(cx, |center, cx| {
                // Gone once the channel was opened meanwhile.
                let waiting = center.tag_lookups.remove(&key);
                if !in_tag || !waiting || !center.sources.iter().any(|known| known.state == source)
                {
                    return;
                }
                let state = source.read(cx);
                if state.engine.as_ref().is_some_and(|engine| {
                    engine.channel_message_was_read(&incoming.conversation_id, incoming.created_at)
                }) {
                    return;
                }
                let Some(incoming) = after_waiting(incoming, &state.store, &state.sidebar) else {
                    return;
                };
                let environment = center.message_environment(&source, &incoming, cx);
                center.show_incoming(&source, &incoming, environment, cx);
                center.waker.wake();
            })
            .ok();
        })
        .detach();
    }

    fn present(
        &mut self,
        source: &Entity<AppState>,
        incoming: &Incoming,
        decision: Decision,
        cx: &mut Context<Self>,
    ) {
        if !decision.toast {
            self.stack.note_newer_post(Some(source), incoming);
            return;
        }
        let now = Instant::now();
        let outcome = self.stack.push_from(Some(source), incoming, now);
        let org = (*source != self.app)
            .then(|| source.read(cx).orgs.current().cloned())
            .flatten();
        let source = source.clone();
        if let Some(model) = self.stack.get_mut(outcome.id) {
            model.time = crate::format::clock_label(&chrono::Local::now());
            model.org = org;
        }
        let throttle_allows = self.throttle.allow(&incoming.conversation_id, now);
        // A system alert leaves the stack at once, so the next message there is always a new toast.
        let first_mention = !cfg!(target_os = "linux")
            && incoming.mentions_me
            && self
                .desktop_targets
                .has_plain_message(&incoming.conversation_id, &source);
        let audible = outcome.plays_sound(throttle_allows)
            || first_mention
            || (decision.urgent_sound && throttle_allows);
        if decision.sound && audible && !self.app.read(cx).mode.demo {
            self.trigger_toast_sound(outcome.id, decision.urgent_sound, cx);
        }
        let test = incoming.conversation_id == "test-notification";
        if self.alerts_in_system(test)
            && let Some(model) = self.stack.remove(outcome.id)
        {
            self.withdraw_native_messages(&model.conversation_id, &source, cx);
            let text = describe(&model, self.previews(&model, cx));
            let model_kind = model.kind.clone();
            // The message the alert shows and answers, which a late older one does not replace.
            let shown = cfg!(target_os = "macos").then(|| {
                Box::new(Incoming {
                    message_id: model.message_id.clone(),
                    sender_id: model.sender_id.clone(),
                    sender_name: model.sender_name.clone(),
                    preview: model.preview.clone(),
                    created_at: model.message_at.unwrap_or(incoming.created_at),
                    ..incoming.clone()
                })
            });
            if let Some(evicted) = self.desktop_targets.remember(
                model.id,
                super::desktop_targets::DesktopTarget {
                    pending: cfg!(any(target_os = "macos", windows))
                        .then(|| Box::new(incoming.clone())),
                    message: shown,
                    card: None,
                    stands_alone: false,
                    mention: model.mentions_me,
                    seen_unread: sidebar_unread(&source.read(cx).sidebar, &model.conversation_id)
                        == Some(true),
                    conversation_id: model.conversation_id,
                    message_id: model.message_id,
                    org: model.org,
                    source: model.source,
                    watched_by: None,
                    is_channel: matches!(model.kind, ChatKind::Channel { .. }),
                    proposal_id: None,
                    from_agent: false,
                    event: None,
                },
            ) {
                cx.dismiss_system_notification(&format!("{}{evicted}", native_prefix()));
            }
            cx.show_system_notification(SystemNotification {
                tag: format!("{}{}", native_prefix(), model.id).into(),
                title: match &model_kind {
                    ChatKind::Channel { .. } => format!("{} - {}", text.title, text.subtitle),
                    _ => text.title,
                }
                .into(),
                body: text.preview.into(),
                actions: if test {
                    Vec::new()
                } else {
                    let action = |id: &'static str, key| SystemNotificationAction {
                        id: id.into(),
                        label: tr(key).into(),
                    };
                    let reply =
                        cfg!(target_os = "macos").then(|| action(REPLY_ACTION, "notify.reply"));
                    reply
                        .into_iter()
                        .chain([action("mark-read", "notify.mark_read")])
                        .collect()
                },
            });
            return;
        }
        if let Some(user_id) = incoming.sender_id.clone() {
            source.update(cx, |state, cx| state.request_avatars(vec![user_id], cx));
        }
        if shows_preview(&self.settings_for(&source, cx)) && self.draws_own_cards() {
            let pictures = incoming.preview.arrival_pictures();
            if !pictures.is_empty() {
                source.update(cx, |state, cx| state.prefetch_images_quietly(pictures, cx));
            }
        }
        self.sync_windows(cx);
    }

    fn own_feature_decision(&self, source: &Entity<AppState>, cx: &mut Context<Self>) -> Decision {
        let environment = self.environment_of(source, "", cx);
        decide_proposal(
            &self.settings_for(source, cx),
            teams_core::DesktopNotifications::MatchAllChats,
            environment,
        )
    }

    fn present_org_message(
        &mut self,
        home: &Entity<AppState>,
        message: &OrgMessage,
        cx: &mut Context<Self>,
    ) {
        let decision = self.own_feature_decision(home, cx);
        if !decision.toast {
            return;
        }
        let now = Instant::now();
        let id = self.stack.push_org_message(message, now);
        if let Some(model) = self.stack.get_mut(id) {
            model.watched_by = Some(home.clone());
            model.time = crate::format::clock_label(&chrono::Local::now());
        }
        if decision.sound && self.throttle.allow(&message.conversation_id, now) {
            self.trigger_toast_sound(id, false, cx);
        }
        self.show_alert(id, cx);
    }

    /// Teams takes these from the mailbox, which the home org has.
    fn on_calendar_news(&mut self, home: &Entity<AppState>, cx: &mut Context<Self>) {
        let state = home.read(cx);
        if !state.calendar_available() {
            return;
        }
        let Some(feed) = teams_core::stored_activity_feed(&state.store) else {
            return;
        };
        let settings = state.chat_settings.settings().notifications;
        let Some(source) = self.sources.iter_mut().find(|source| source.state == *home) else {
            return;
        };
        for alert in source.calendar_alerts.collect(&feed, &settings) {
            self.present_calendar_alert(home, &alert, cx);
        }
    }

    fn present_calendar_alert(
        &mut self,
        home: &Entity<AppState>,
        alert: &CalendarAlert,
        cx: &mut Context<Self>,
    ) {
        let decision = self.own_feature_decision(home, cx);
        if !decision.toast {
            return;
        }
        let now = Instant::now();
        let id = self.stack.push_calendar_alert(alert, now);
        if let Some(model) = self.stack.get_mut(id) {
            model.source = Some(home.clone());
            model.time = crate::format::clock_label(&chrono::Local::now());
        }
        if let Some(sender_id) = alert.sender_id.clone() {
            home.update(cx, |state, cx| state.request_avatars(vec![sender_id], cx));
        }
        if decision.sound && self.throttle.allow("calendar", now) {
            self.trigger_toast_sound(id, false, cx);
        }
        self.show_alert(id, cx);
    }

    fn open_event(&mut self, home: &Entity<AppState>, target: EventTarget, cx: &mut Context<Self>) {
        if let Some(entry_id) = target.entry_id {
            // The Activity list is the one of the org in the window.
            if self.app == *home {
                self.activity
                    .update(cx, |activity, cx| activity.mark_read(&entry_id, cx));
            } else {
                home.update(cx, |state, cx| state.mark_activity_read(vec![entry_id], cx));
            }
        }
        app_calendar_state::calendar(home, cx).update(cx, |calendar, cx| {
            calendar.show_calendar_event(target.start, target.subjects, cx);
        });
        self.show_calendar_page(home, cx);
    }

    fn present_status_change(&mut self, user_id: &str, text: &str, cx: &mut Context<Self>) {
        if !self.own_feature_decision(&self.app.clone(), cx).toast {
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
            // The window can show another account by the time it is clicked.
            model.source = (!conversation_id.is_empty()).then(|| self.app.clone());
            model.time = crate::format::clock_label(&chrono::Local::now());
        }
        let user_id = user_id.to_owned();
        self.app
            .update(cx, |state, cx| state.request_avatars(vec![user_id], cx));
        self.show_alert(id, cx);
    }

    /// A message reminder came due: a toast like the message's own, with Teams' sound
    /// and quiet rules for own features. Clicking it opens the message.
    fn present_reminder(
        &mut self,
        source: &Entity<AppState>,
        reminder: &store::ReminderRecord,
        cx: &mut Context<Self>,
    ) {
        let decision = self.own_feature_decision(source, cx);
        if !decision.toast {
            return;
        }
        let incoming = {
            let state = source.read(cx);
            let me = state.directory.me.as_ref().map(|me| me.user_id.as_str());
            state
                .message_record(&reminder.conversation_id, &reminder.message_id)
                .and_then(|record| {
                    super::incoming::build_incoming(&record, &state.store, &state.sidebar, me)
                })
                .unwrap_or_else(|| reminder_incoming(reminder))
        };
        let org = (*source != self.app)
            .then(|| source.read(cx).orgs.current().cloned())
            .flatten();
        let id = self.stack.push_reminder(&incoming, Instant::now());
        if let Some(model) = self.stack.get_mut(id) {
            model.time = crate::format::clock_label(&chrono::Local::now());
            model.org = org;
            model.source = Some(source.clone());
        }
        if decision.sound {
            self.trigger_toast_sound(id, false, cx);
        }
        self.show_alert(id, cx);
    }

    pub fn present_agent_run(&mut self, run: &AgentRun, cx: &mut Context<Self>) {
        let decision = self.own_feature_decision(&self.agent_home().clone(), cx);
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
        let source = self.agent_home().clone();
        if let Some(model) = self.stack.get_mut(id) {
            model.time = crate::format::clock_label(&chrono::Local::now());
            model.source = Some(source);
        }
        if decision.sound && !self.app.read(cx).mode.demo {
            self.trigger_toast_sound(id, false, cx);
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
        let pending: Vec<(Entity<AppState>, PendingProposal)> = (self.homes.iter())
            .flat_map(|home| {
                let of_home = agent_api::pending_proposals(&home.read(cx).store, cx);
                of_home.into_iter().map(|proposal| (home.clone(), proposal))
            })
            .collect();
        let unseen: HashSet<&str> = pending
            .iter()
            .filter(|(_, proposal)| !proposal.seen)
            .map(|(_, proposal)| proposal.id.as_str())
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
        let arrived: Vec<(Entity<AppState>, PendingProposal)> = pending
            .iter()
            .filter(|(_, proposal)| {
                !self.known_proposals.contains(&proposal.id)
                    && !proposal.seen
                    && proposal.created_at >= self.started_at
            })
            .cloned()
            .collect();
        self.known_proposals = (pending.into_iter())
            .map(|(_, proposal)| proposal.id)
            .collect();
        for (home, proposal) in arrived {
            self.present_proposal(&home, &proposal, cx);
        }
        self.refresh_badge(cx);
    }

    fn present_proposal(
        &mut self,
        agent_home: &Entity<AppState>,
        proposal: &PendingProposal,
        cx: &mut Context<Self>,
    ) {
        // The home org's own settings for the chat, also while another org is shown.
        let state = agent_home.read(cx);
        let desktop = state.chat_desktop_notifications(&proposal.conversation_id);
        let conversation =
            agent_api::pending::conversation_label(&state.sidebar, &proposal.conversation_id);
        let home = self.app == *agent_home;
        let mut environment = self.environment_of(agent_home, &proposal.conversation_id, cx);
        // The notes of a guest org have the same id, but do not show the draft.
        environment.chat_in_foreground &= home;
        environment.chat_in_foreground |= active_pop_out_shows(
            agent_home,
            &proposal.conversation_id,
            proposal.jump_message_id(),
            cx,
        );
        let decision = decide_proposal(&self.settings_for(agent_home, cx), desktop, environment);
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
            model.source = Some(agent_home.clone());
        }
        if decision.sound && !self.demo_mode {
            self.trigger_toast_sound(id, false, cx);
        }
        if should_flash(&self.settings, decision.toast, self.main_window_active(cx))
            && let Some(native) = self.main_native
        {
            platform::flash(native);
        }
        self.sync_windows(cx);
    }

    fn visible_ids(&self) -> Vec<u64> {
        if self.settings.in_app_only {
            return Vec::new();
        }
        self.stack.visible().iter().map(|toast| toast.id).collect()
    }

    /// The visible toasts and their heights, top to bottom.
    fn toast_heights(&self, cx: &mut App) -> Vec<(u64, f32)> {
        self.stack
            .visible()
            .iter()
            .map(|toast| {
                let lines = match &toast.agent {
                    Some(agent) => wrapped_lines(&agent.body, layout::AGENT_BODY_WIDTH, cx),
                    None => {
                        let text = describe(toast, self.previews(toast, cx));
                        preview_lines(&self.drawn_preview(toast, &text, cx).text, cx)
                    }
                };
                (
                    toast.id,
                    layout::toast_height(toast, lines, self.settings.size),
                )
            })
            .collect()
    }

    pub(super) fn draws_in_app(&self) -> bool {
        self.settings.in_app_only && !self.settings.all_off
    }

    /// What the main window draws when notifications stay inside the app.
    pub(super) fn in_app_cards(&self, cx: &mut App) -> Option<InAppCards> {
        if !self.draws_in_app() {
            return None;
        }
        Some(InAppCards {
            corner: self.settings.corner,
            toasts: self.toast_heights(cx),
            calls: self.call_cards(cx),
            hide_all: self.stack.visible().len() > 1 || self.stack.queued_count() > 0,
        })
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

    /// The calls ringing while all notifications are off, for the window to show quietly. Rings
    /// reach the home org, whichever org the window shows.
    pub fn quiet_rings(&self, cx: &App) -> Vec<crate::call::RingEntry> {
        if !self.settings.all_off {
            return Vec::new();
        }
        (self.homes.iter())
            .flat_map(|home| home.read(cx).rings.ringing().cloned())
            .collect()
    }

    /// Whether answering a ring ends the call in progress, whichever org holds it.
    pub fn answering_ends_call(&self, cx: &App) -> bool {
        self.calls.read(cx).call.is_some()
    }

    /// Ring and meeting cards that get a window of their own.
    fn call_toasts(&self, cx: &App) -> Vec<(CallToast, f32)> {
        if self.settings.in_app_only {
            return Vec::new();
        }
        self.call_cards(cx)
    }

    fn call_cards(&self, cx: &App) -> Vec<(CallToast, f32)> {
        if self.settings.all_off {
            return Vec::new();
        }
        let in_call = self.calls.read(cx).call.is_some();
        let homes = || self.homes.iter().map(|home| home.read(cx));
        let rings = homes()
            .flat_map(|state| state.rings.ringing())
            .map(|entry| (CallToast::Ring(entry.ring.ring_id), ring_height(in_call)));
        let meetings = homes()
            .flat_map(|state| state.meeting_toasts.entries())
            .map(|toast| (CallToast::Meeting(toast.id), MEETING_HEIGHT));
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
            let still_ringing = (self.homes.iter())
                .flat_map(|home| home.read(cx).rings.ringing())
                .any(|entry| entry.ring.ring_id == ring_id);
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
            .toast_heights(cx)
            .into_iter()
            .map(|(_, height)| height)
            .collect();
        heights.extend(call_toasts.iter().map(|(_, height)| *height));
        let with_hide_all =
            !self.settings.in_app_only && (visible.len() > 1 || self.stack.queued_count() > 0);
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
        if window.anchored.is_none() {
            let offset = self.slide_offset(window.opened, area);
            window.place(slot, slot.x + offset, area.scale, cx);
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
                    // The switch can have been turned on while the card was opening.
                    if !this.call_toasts(cx).iter().any(|(toast, _)| *toast == key) {
                        this.close_call_window(key, cx);
                    }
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
        if !self.settings.all_off
            && (self.homes.iter()).any(|home| !home.read(cx).meeting_toasts.is_empty())
            && !self.main_window_active(cx)
            && let Some(native) = self.main_native
        {
            platform::flash(native);
        }
        self.sync_windows(cx);
        cx.notify();
    }

    fn on_meeting_chime(&mut self, home: &Entity<AppState>, cx: &mut Context<Self>) {
        let busy = self.environment_of(home, "", cx).busy();
        let settings = self.settings_for(home, cx);
        if meeting_start_sound(&settings, busy)
            && !self.reminders_quiet(home, cx)
            && !self.demo_mode
        {
            sound_cache::play(CallTone::MeetingReminder.file_name(), cx);
        }
    }

    fn on_call_tone(&mut self, tone: CallTone, cx: &mut Context<Self>) {
        let silenced = self.settings.all_off && tone == CallTone::MeetingReminder;
        if !self.demo_mode && !silenced {
            sound_cache::play(tone.file_name(), cx);
        }
    }

    pub fn join_meeting_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        self.raise_main_window(cx);
        self.meeting_owner(id, cx)
            .update(cx, |state, cx| state.join_meeting_toast(id, cx));
    }

    fn reminders_quiet(&self, home: &Entity<AppState>, cx: &App) -> bool {
        self.settings.all_off || platform::system_quiet() || own_do_not_disturb(home.read(cx))
    }

    fn on_rings_changed(&mut self, cx: &mut Context<Self>) {
        let ringing = self.is_ringing(cx);
        if ringing
            && !self.settings.all_off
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
        let ringing = (self.homes.iter()).find_map(|home| {
            let call_type = home.read(cx).rings.ringing().next()?.ring.call_type;
            Some((home.clone(), call_type))
        });
        let (home, call_type) =
            ringing.unwrap_or_else(|| (self.shown_home(cx), Default::default()));
        if (self.ring_tone.as_ref()).is_some_and(|(playing, _)| *playing == call_type) {
            return;
        }
        self.ring_tone = None;
        let environment = self.environment_of(&home, "", cx);
        let settings = self.settings_for(&home, cx);
        let native_call = self.calls.read(cx).call.is_some();
        let ringtone = ringtone_for(&settings, call_type, native_call, environment.busy());
        if let Some(ringtone) = ringtone {
            let second_ringer = load_second_ringer(&home.read(cx).store);
            let sound = sound_cache::start_ring(ringtone.file_name(), second_ringer, cx);
            self.ring_tone = Some((call_type, sound));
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
            // A dismissed toast is only fading out: with no window to fade, there is nothing to open.
            if self.stack.get(id).is_some_and(|toast| !toast.dismissed) {
                self.open_toast_window(id, slot, area, cx);
            }
            return;
        }
        let offset = self
            .windows
            .get(&id)
            .map(|window| self.slide_offset(window.opened, area))
            .unwrap_or(0);
        if let Some(window) = self.windows.get(&id)
            && window.anchored.is_none()
        {
            window.place(slot, slot.x + offset, area.scale, cx);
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
            move |this, window, cx| {
                this.opening.remove(&id);
                if let Some(window) = window {
                    this.windows.insert(id, window);
                    // The toast can have been dismissed (the switch turned on) while it was opening.
                    if this.stack.get(id).is_none_or(|toast| toast.dismissed) {
                        this.close_window(id, cx);
                    }
                }
            },
        );
    }

    fn sync_pill(&mut self, slot: Option<Slot>, area: WorkArea, cx: &mut Context<Self>) {
        // While everything is off only exempt test toasts are left, and "hide all" has nothing to hide.
        let Some(slot) = slot.filter(|_| !self.settings.all_off) else {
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
                |this, window, cx| {
                    this.pill_opening = false;
                    // The switch can have been turned on while the pill was opening.
                    if this.settings.all_off {
                        if let Some(pill) = window {
                            pill.handle
                                .update(cx, |_, window, _| window.remove_window())
                                .ok();
                        }
                    } else {
                        this.pill = window;
                    }
                },
            );
        }
        if let Some(pill) = self.pill.as_ref()
            && pill.anchored.is_none()
        {
            pill.place(slot, slot.x, area.scale, cx);
        }
    }

    fn close_window(&mut self, id: u64, cx: &mut Context<Self>) {
        let closed = self.windows.get(&id).is_some_and(|card| {
            card.handle
                .update(cx, |_, window, _| {
                    #[cfg(target_os = "linux")]
                    self.keyboard.give_back(window);
                    window.remove_window()
                })
                .is_ok()
                || !window_is_open(card.handle.window_id(), cx)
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
        if now >= self.meeting_check && !self.demo_mode && self.homes[0].read(cx).database.is_none()
        {
            if cfg!(any(windows, target_os = "linux")) {
                self.meeting_check = now + Duration::from_secs(10);
                self.sync_meetings(cx);
            } else if cfg!(target_os = "macos") {
                self.meeting_check = now + Duration::from_secs(10);
                self.sync_tray(cx);
            }
        }
        let (fade_in, slow) = (self.animated(FADE_IN), self.animated(SLOW_FADE));
        for id in self.stack.expired(now) {
            self.stack.fade_out(id, now, slow);
        }
        let gone = self.stack.gone(now);
        for id in &gone {
            self.stack.remove(*id);
        }
        // The in-app overlay draws from the stack, and nothing else may wake it once it empties.
        if !gone.is_empty() {
            cx.notify();
        }
        self.stack.promote(now, fade_in);
        self.sync_hover_hold(now);
        if !self.urgent_repeats.is_empty() {
            self.repeat_urgent(cx);
        }
        for home in &self.homes {
            if !home.read(cx).rings.is_empty() {
                home.update(cx, |state, cx| state.tick_rings(cx));
            }
        }
        // Reminders belong to home, but the visible Teams list can be a guest org.
        let utc = Utc::now();
        for org in self.live_orgs() {
            if org
                .read(cx)
                .next_live_check()
                .is_none_or(|next| utc >= next)
            {
                org.update(cx, |state, cx| state.tick_live_meetings(utc, cx));
            }
        }
        for home in self.homes.clone() {
            if home.read(cx).meeting_toasts.is_due_for_check(Utc::now()) {
                let show = !self.reminders_quiet(&home, cx);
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
            self.desktop_clear_history = false;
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
            let shown = self.shown(cx);
            if self.redraw.due(shown, now) {
                cx.notify();
            }
        }
        self.poll_tray(cx);
        // Before the activation, so a command never runs without the window it came with.
        let commands = single_instance::take_commands();
        if single_instance::take_activation() {
            let token = single_instance::take_activation_token();
            self.raise_main_window_for_launch(token, cx);
        }
        self.run_commands(commands, cx);
    }

    /// One after the other: what a command asks other views for happens before the next one runs.
    pub fn run_commands(&mut self, commands: Vec<String>, cx: &mut Context<Self>) {
        if commands.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            for command in commands {
                this.update(cx, |this, cx| {
                    if let Some(key) = command
                        .strip_prefix("meeting-shortcut ")
                        .and_then(|s| s.parse().ok())
                    {
                        this.open_meeting(key, cx);
                        return;
                    }
                    this.calls
                        .update(cx, |state, cx| state.run_remote_command(&command, cx))
                })
                .ok();
            }
        })
        .detach();
    }

    /// Anything on screen, opening, ringing or repeating needs the fast tick.
    fn busy(&self, cx: &App) -> bool {
        self.needs_sync(cx)
            || !self.opening.is_empty()
            || self.pill_opening
            || !self.call_opening.is_empty()
            || !self.urgent_repeats.is_empty()
            || (self.homes.iter()).any(|home| !home.read(cx).rings.is_empty())
    }

    fn shown(&self, cx: &App) -> Shown {
        let now = Instant::now();
        Shown {
            toasts: self
                .stack
                .visible()
                .iter()
                .map(|toast| ShownToast {
                    id: toast.id,
                    count: toast.count,
                    opacity: toast.opacity(now),
                })
                .collect(),
            queued: self.stack.queued_count(),
            calls: self.call_cards(cx),
        }
    }

    /// The orgs whose running meetings are looked up: every home org and the shown guest org.
    fn live_orgs(&self) -> impl Iterator<Item = &Entity<AppState>> {
        let shown_guest = (!self.homes.contains(&self.app)).then_some(&self.app);
        self.homes.iter().chain(shown_guest)
    }

    /// Windows, sounds or desktop notifications to place or update this tick.
    fn needs_sync(&self, cx: &App) -> bool {
        !self.stack.is_empty()
            || !self.windows.is_empty()
            || self.pill.is_some()
            || !self.call_windows.is_empty()
            || self.is_ringing(cx)
            || (self.homes.iter()).any(|home| !home.read(cx).meeting_toasts.is_empty())
            || self.desktop_pending()
    }

    /// `desktop_published` mirrors the toasts, rings and reminders above: the sync after
    /// the last one goes closes their desktop notifications and empties it.
    #[cfg(target_os = "linux")]
    fn desktop_pending(&self) -> bool {
        self.desktop.is_some()
            && (!self.desktop_close.is_empty()
                || !self.desktop_withdraw.is_empty()
                || self.desktop_clear_history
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
        let until_reminder = (self.homes.iter())
            .map(|home| home.read(cx).meeting_toasts.next_check())
            .min()
            .flatten()
            .and_then(|next| (next - Utc::now()).to_std().ok())
            .unwrap_or_default();
        let until_live = self
            .live_orgs()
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
            let source = self.org_of_conversation(&incoming.conversation_id, cx);
            let environment = self.message_environment(&source, &incoming, cx);
            if environment.chat_in_foreground {
                self.urgent_repeats
                    .stop_conversation(&incoming.conversation_id);
                continue;
            }
            let decision = decide(&self.settings_for(&source, cx), &incoming, environment);
            // Only a repeat that shows replaces the chat's toasts; a held-back one leaves them.
            if decision.toast {
                self.stack.remove_conversation(&incoming.conversation_id);
            }
            self.present(&source, &incoming, decision, cx);
            if should_flash(&self.settings, decision.toast, self.main_window_active(cx))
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
        suppress_sound: bool,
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
            suppress_sound,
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
        let message_labels = Self::message_labels();
        let ring_labels = Self::ring_labels();
        let meeting_labels = Self::meeting_labels();
        let mut visible = Vec::new();
        let mut visible_logical = HashSet::new();
        let mut used_avatars = HashSet::new();
        // A dismissed toast is only fading out: it must not be published again.
        let message_toasts: Vec<_> = self
            .stack
            .visible()
            .iter()
            .filter(|toast| !toast.dismissed && !self.settings.in_app_only)
            .cloned()
            .collect();
        let (ring_payloads, meeting_payloads) = {
            let homes = || self.homes.iter().map(|home| (home, home.read(cx)));
            let rings: Vec<_> = homes()
                .flat_map(|(home, state)| state.rings.ringing().map(move |entry| (home, entry)))
                .filter(|_| !self.settings.all_off && !self.settings.in_app_only)
                .filter(|(_, entry)| !self.card_is_the_alert(CallToast::Ring(entry.ring.ring_id)))
                .map(|(home, entry)| {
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
                })
                .collect();
            let now = Utc::now();
            let offset = Local::now().offset().fix();
            let meetings: Vec<_> = homes()
                .flat_map(|(_, state)| state.meeting_toasts.entries())
                .filter(|_| !self.settings.all_off && !self.settings.in_app_only)
                .filter(|toast| !self.card_is_the_alert(CallToast::Meeting(toast.id)))
                .map(|toast| {
                    let body = crate::call::meeting_subtitle(toast, now, offset);
                    desktop_payload::meeting_payload(toast, &body, &meeting_labels)
                })
                .collect();
            (rings, meetings)
        };
        if !message_toasts.is_empty() || !self.desktop_history.is_empty() {
            let unread: HashSet<&str> = self
                .sources
                .iter()
                .flat_map(|source| unread_conversation_ids(&source.state.read(cx).sidebar))
                .collect();
            let chat_messages = message_toasts.iter().filter(|toast| {
                toast.agent.is_none()
                    && !toast.status_change
                    && !toast.reminder
                    && !toast.conversation_id.is_empty()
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
            if !toast.conversation_id.is_empty() || toast.event.is_some() {
                self.desktop_targets.remember(
                    toast.id,
                    super::desktop_targets::DesktopTarget {
                        pending: None,
                        message: None,
                        card: None,
                        stands_alone: false,
                        mention: false,
                        seen_unread: false,
                        conversation_id: toast.conversation_id.clone(),
                        message_id: toast.message_id.clone(),
                        org: toast.org.clone(),
                        source: toast.source.clone(),
                        watched_by: toast.watched_by.clone(),
                        is_channel: matches!(toast.kind, ChatKind::Channel { .. }),
                        proposal_id: toast
                            .agent
                            .as_ref()
                            .and_then(|agent| agent.proposal_id().map(str::to_owned)),
                        from_agent: toast.agent.is_some(),
                        event: toast.event.clone(),
                    },
                );
            }
            if let Some(user_id) = toast.sender_id.as_deref() {
                used_avatars.insert(user_id.to_owned());
            }
            let source = toast.source.clone().unwrap_or_else(|| self.app.clone());
            let image = self.avatar_notification_image(source.read(cx), toast.sender_id.as_deref());
            let preview_on = self.previews(toast, cx);
            let payload = desktop_payload::message_payload(toast, preview_on, &message_labels);
            visible_logical.insert(payload.key.replace_token());
            let suppress_sound =
                !(toast.os_sound && !self.settings.plays_teams_notification_sound());
            if toast.os_sound
                && let Some(model) = self.stack.get_mut(toast.id)
            {
                model.os_sound = false;
            }
            visible.push(Self::to_bus(
                payload,
                image,
                Some(toast.count),
                suppress_sound,
            ));
        }
        for (payload, caller_id, home) in ring_payloads {
            if let Some(user_id) = caller_id.as_deref() {
                used_avatars.insert(user_id.to_owned());
            }
            let image = self.avatar_notification_image(home.read(cx), caller_id.as_deref());
            visible_logical.insert(payload.key.replace_token());
            visible.push(Self::to_bus(payload, image, None, true));
        }
        for payload in meeting_payloads {
            visible_logical.insert(payload.key.replace_token());
            visible.push(Self::to_bus(payload, None, None, true));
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
        let clear_history = std::mem::take(&mut self.desktop_clear_history);
        if let Some(desktop) = &self.desktop {
            desktop.sync(visible, close, withdraw, clear_history);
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
                    {
                        self.meeting_owner(toast_id, cx)
                            .update(cx, |state, cx| state.dismiss_meeting_toast(toast_id, cx));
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
                self.ring_owner(ring_id, cx)
                    .update(cx, |state, cx| state.decline_ring(ring_id, cx));
            }
            DesktopKey::Ring(ring_id) if action_id == action::ACCEPT_AUDIO => {
                self.accept_ring(ring_id, calling::AcceptMode::Audio, cx);
            }
            DesktopKey::Ring(ring_id) if action_id == action::ACCEPT_VIDEO => {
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
                self.meeting_owner(toast_id, cx)
                    .update(cx, |state, cx| state.snooze_meeting_toast(toast_id, cx));
            }
            _ => {}
        }
    }

    fn meeting_choices(&self, cx: &App) -> Vec<super::up_next::Choice> {
        super::up_next::choices(
            self.shown_home(cx).read(cx),
            self.calls.read(cx),
            self.calls.entity_id(),
        )
    }

    fn sync_meetings(&mut self, cx: &App) {
        self.active_meeting =
            super::up_next::current_key(self.calls.read(cx), self.calls.entity_id());
        let choices = self.meeting_choices(cx);
        let menu = (
            tr("tray.up_next"),
            choices.into_iter().map(|c| c.shortcut).collect::<Vec<_>>(),
        );
        if self.meeting_menu.as_ref() == Some(&menu) {
            return;
        }
        #[cfg(target_os = "linux")]
        if let Some(launcher) = &self.launcher_badge {
            launcher.set_meetings(menu.clone());
        }
        #[cfg(windows)]
        self.jump_list
            .get_or_insert_with(platform::JumpList::new)
            .update(menu.clone());
        self.meeting_menu = Some(menu);
    }

    fn open_meeting(&mut self, key: u64, cx: &mut Context<Self>) {
        // A menu can stay open while the call ends or an event changes.
        let Some(choice) = self
            .meeting_choices(cx)
            .into_iter()
            .find(|c| c.shortcut.key == key)
        else {
            return;
        };
        match choice.action {
            super::up_next::Action::Return => app_hooks::raise_meeting(&self.calls, cx),
            super::up_next::Action::Join(url, subject) => {
                self.raise_main_window(cx);
                self.shown_home(cx).update(cx, |state, cx| {
                    state.join_calendar_meeting(Some(&url), &subject, cx)
                });
            }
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
                    self.show_settings(SettingsSection::Notifications, cx)
                }
                TrayCommand::AllEvents => self.show_calendar_page(&self.shown_home(cx), cx),
                TrayCommand::Meeting(key) => {
                    let home = self.shown_home(cx);
                    let choices = super::up_next::tray_choices(home.read(cx));
                    let Some(choice) = choices.into_iter().find(|c| c.shortcut.key == key) else {
                        continue;
                    };
                    match choice.action {
                        super::up_next::TrayAction::Join(url, subject) => {
                            self.raise_main_window(cx);
                            home.update(cx, |state, cx| {
                                state.join_calendar_meeting(Some(&url), &subject, cx);
                            });
                        }
                        super::up_next::TrayAction::Open(event) => {
                            let target = EventTarget {
                                start: event.start,
                                subjects: vec![event.subject],
                                entry_id: None,
                            };
                            self.open_event(&home, target, cx);
                        }
                    }
                }
                TrayCommand::Quit => {
                    // The app is not in front for a tray click, so the question always
                    // shows in the main window. Raise it here: on Windows it may be
                    // hidden natively, which only this raise undoes.
                    if app_hooks::quit_would_ask(cx) {
                        self.raise_main_window(cx);
                    }
                    app_hooks::request_quit(cx);
                }
            }
        }
    }

    pub fn show_settings(&mut self, section: SettingsSection, cx: &mut Context<Self>) {
        self.raise_main_window(cx);
        // A window that was closed into the tray only opens now and has to listen before the event comes.
        let app = self.app.clone();
        cx.defer(move |cx| app.update(cx, |state, cx| state.open_settings(section, cx)));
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
        self.ring_owner(ring_id, cx)
            .update(cx, |state, cx| state.accept_ring(ring_id, mode, cx));
        self.finish_ring_card(ring_id, cx);
    }

    pub fn decline_ring(&mut self, ring_id: u64, cx: &mut Context<Self>) {
        self.ring_owner(ring_id, cx)
            .update(cx, |state, cx| state.decline_ring(ring_id, cx));
        self.finish_ring_card(ring_id, cx);
    }

    /// The events are the ones of a home org, so its calendar opens, also from another org.
    fn show_calendar_page(&mut self, home: &Entity<AppState>, cx: &mut Context<Self>) {
        self.raise_main_window(cx);
        if self.app != *home {
            home.update(cx, |_, cx| cx.emit(AppEvent::ShowConversation));
        }
        // The window may only open now, and the org changes with the event above.
        cx.defer(|cx| {
            cx.defer(|cx| {
                if let Some(window) = app_hooks::main_window(cx) {
                    let _ = window.update(cx, |_, window, cx| {
                        window.dispatch_action(Box::new(OpenCalendar), cx)
                    });
                }
            })
        });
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
        if let Some(tray) = &mut self.tray {
            tray.set_app_icon(icon.png());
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
            let presence = tray_presence_from(self.app.read(cx));
            self.tray = Tray::new(presence, self.app_icon.png(), (*self.waker).clone());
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
        if cfg!(target_os = "macos") {
            let shortcuts: Vec<platform::MeetingShortcut> =
                super::up_next::tray_choices(self.shown_home(cx).read(cx))
                    .into_iter()
                    .map(|choice| choice.shortcut)
                    .collect();
            tray.sync_meetings(&shortcuts);
        }
        let presence = tray_presence_from(self.app.read(cx));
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
        ) + agent_api::unseen_in_every_account(cx)
    }

    fn reconcile_native(&mut self, cx: &App) {
        if cfg!(target_os = "linux") {
            return;
        }
        for id in self.desktop_targets.read_since(|target| {
            let state = target.source.as_ref()?.read(cx);
            sidebar_unread(&state.sidebar, &target.conversation_id)
        }) {
            cx.dismiss_system_notification(&format!("{}{id}", native_prefix()));
        }
    }

    pub fn delivery_status(&self) -> String {
        if self.settings.all_off {
            return tr("notify.delivery_off");
        }
        if !self.settings.use_system_notifications() {
            return tr("notify.delivery_app");
        }
        #[cfg(target_os = "macos")]
        if !platform::is_bundled() {
            return tr("notify.delivery_bundle");
        }
        if let Some(key) = self.native_status {
            return tr(key);
        }
        #[cfg(target_os = "linux")]
        if !self.demo_mode && self.desktop.is_none() {
            return tr("notify.delivery_app");
        }
        tr("notify.delivery_system")
    }

    pub fn test_badge(&mut self, cx: &mut Context<Self>) {
        let started = Instant::now();
        self.badge_test = Some(started);
        self.refresh_badge(cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            this.update(cx, |center, cx| {
                if center.badge_test == Some(started) {
                    center.badge_test = None;
                    center.refresh_badge(cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub fn testing_badge(&self) -> bool {
        self.badge_test.is_some()
    }

    fn refresh_badge(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        self.reconcile_native(cx);
        let count = if self.testing_badge() {
            1
        } else if self.settings.unread_badge {
            Self::badge_count(state, self.activity.read(cx), cx)
        } else {
            0
        };
        #[cfg(target_os = "macos")]
        if let Some(tray) = &self.tray {
            tray.set_unread_count(count);
        }
        // The dock needs the full count even when the rendered badge stays at "9+".
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(launcher) = &self.launcher_badge {
            launcher.set_count(count);
        }
        #[cfg(target_os = "linux")]
        if self.desktop.is_some() {
            let still_unread: HashSet<&str> = self
                .sources
                .iter()
                .flat_map(|source| unread_conversation_ids(&source.state.read(cx).sidebar))
                .collect();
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
        if badge == self.shown_badge {
            return;
        }
        if let Some(native) = self.main_native {
            platform::set_badge(native, badge.as_ref());
            if badge.is_none() && self.shown_badge.is_some() {
                platform::stop_flash(native);
            }
        }
        self.shown_badge = badge;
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
        let fade_in = self.animated(FAST_FADE);
        let toast = self.stack.get_mut(id)?;
        // A press comes without the mouse, which would have brought a fading card back.
        if toast.is_leaving() && !toast.dismissed {
            toast.fade_back_in(now, fade_in);
        }
        toast.open_reply(now);
        let draft = toast.reply_text.clone();
        cx.notify();
        Some(draft)
    }

    pub fn close_reply(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(toast) = self.stack.get_mut(id) {
            toast.close_reply();
            // A reaction that is still being sent keeps the card too.
            if !toast.holds_open() && !self.hover_hold {
                toast.timer.resume(Instant::now());
            }
        }
        cx.notify();
    }

    pub fn submit_reply(&mut self, id: u64, text: String, cx: &mut Context<Self>) {
        let Some(toast) = self.stack.get_mut(id) else {
            return;
        };
        toast.reply_attempt += 1;
        toast.reply_text = text.clone();
        let attempt = toast.reply_attempt;
        let origin_id = toast.reply_origin.unwrap_or(toast.id);
        let conversation_id = toast.conversation_id.clone();
        let message_id = toast.message_id.clone();
        let answered_message_id = message_id.clone();
        let sent_text = text.clone();
        let is_channel = matches!(toast.kind, ChatKind::Channel { .. });
        let submitted = toast.clone();
        let source = self.toast_state(id);
        let draft_source = source.clone();
        self.send_reply(
            &source,
            (conversation_id, message_id, is_channel),
            text,
            move |center, sent, cx| {
                if sent {
                    center.finish_reply_for(
                        id,
                        origin_id,
                        attempt,
                        answered_message_id,
                        is_channel,
                        sent_text,
                        cx,
                    );
                } else if center.draws_own_cards() {
                    center.stack.keep_unsent_reply(submitted, Instant::now());
                    center.sync_windows(cx);
                    cx.notify();
                } else {
                    center.save_unsent_reply_as_draft(
                        &draft_source,
                        &submitted.conversation_id,
                        is_channel.then_some(submitted.message_id.as_str()),
                        &submitted.reply_text,
                        cx,
                    );
                    let target = super::desktop_targets::DesktopTarget {
                        pending: None,
                        message: None,
                        card: None,
                        stands_alone: false,
                        conversation_id: submitted.conversation_id,
                        message_id: submitted.message_id,
                        org: submitted.org,
                        source: Some(draft_source),
                        watched_by: None,
                        is_channel,
                        mention: submitted.mentions_me,
                        seen_unread: false,
                        proposal_id: None,
                        from_agent: false,
                        event: None,
                    };
                    center.open_target(target, cx);
                    center.show_unsent_text(&submitted.reply_text, cx);
                }
            },
            cx,
        );
    }

    /// Sends `text` to the conversation, for a channel as a reply to the message, and tells
    /// `done` whether it went out.
    fn send_reply(
        &mut self,
        source: &Entity<AppState>,
        (conversation_id, message_id, is_channel): (String, String, bool),
        text: String,
        done: impl FnOnce(&mut Self, bool, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let state = source.read(cx);
        if state.mode.demo || state.mode.read_only {
            let sent = state.mode.demo;
            done(self, sent, cx);
            return;
        }
        // The text is kept, and the chat asks to accept it first.
        if state.is_chat_request(&conversation_id) {
            done(self, false, cx);
            return;
        }
        let receiver = if let Some(engine) = state.engine.clone() {
            runtime::spawn(async move {
                if is_channel {
                    engine.reply_to(&conversation_id, &message_id, &text).await
                } else {
                    engine.send_message(&conversation_id, &text, None).await
                }
                .is_ok()
            })
        } else if let Some(session) = state.personal_session.clone().filter(|_| !is_channel) {
            // A personal account has no engine.
            let store = state.store.clone();
            let source = source.downgrade();
            let sent_to = conversation_id.clone();
            let receiver = runtime::spawn(async move {
                let outgoing = Outgoing::from_markdown(&text);
                let target = store::OutboxTarget::Flat;
                deliver_personal(&session, &store, &conversation_id, target, &outgoing)
                    .await
                    .is_ok()
            });
            cx.spawn(async move |this, cx| {
                let sent = matches!(receiver.await, Ok(true));
                if sent {
                    // The page only stored the message: an open chat shows it now.
                    source
                        .update(cx, |_, cx| cx.emit(AppEvent::Messages(sent_to)))
                        .ok();
                }
                this.update(cx, |center, cx| done(center, sent, cx)).ok();
            })
            .detach();
            return;
        } else {
            done(self, false, cx);
            return;
        };
        cx.spawn(async move |this, cx| {
            let sent = matches!(receiver.await, Ok(true));
            this.update(cx, |center, cx| done(center, sent, cx)).ok();
        })
        .detach();
    }

    #[cfg(test)]
    fn finish_reply(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(toast) = self.stack.get(id) else {
            return;
        };
        let (origin_id, attempt, message_id, is_channel, text) = (
            toast.reply_origin.unwrap_or(toast.id),
            toast.reply_attempt,
            toast.message_id.clone(),
            matches!(toast.kind, ChatKind::Channel { .. }),
            toast.reply_text.clone(),
        );
        self.finish_reply_for(id, origin_id, attempt, message_id, is_channel, text, cx);
    }

    /// Where a reaction to the message of this toast goes, `None` when it offers none: as in Teams
    /// only a message that can be answered there.
    pub(super) fn reaction_source(&self, toast: &ToastModel, cx: &App) -> Option<Entity<AppState>> {
        if toast.agent.is_some()
            || toast.status_change
            || toast.reminder
            || toast.watched()
            || toast.message_id.is_empty()
        {
            return None;
        }
        let source = self.toast_state(toast.id);
        let state = source.read(cx);
        let can_react = state.mode.demo
            || (!state.mode.read_only
                && (state.engine.is_some() || state.personal_session.is_some()));
        can_react.then_some(source)
    }

    pub(super) fn react(&mut self, id: u64, glyph: String, cx: &mut Context<Self>) {
        let Some(toast) = self.stack.get(id) else {
            return;
        };
        if matches!(
            toast.reaction,
            ToastReaction::Sending | ToastReaction::Sent(_)
        ) {
            return;
        }
        let Some(source) = self.reaction_source(toast, cx) else {
            return;
        };
        let (conversation_id, message_id) =
            (toast.conversation_id.clone(), toast.message_id.clone());
        // A newer message can take the card before the reaction is sent.
        let target = toast.sender_name.clone();
        let state = source.read(cx);
        let store = state.store.clone();
        let (engine, session) = (state.engine.clone(), state.personal_session.clone());
        let receiver = (!state.mode.demo).then(|| {
            let reaction = api_reaction(&glyph);
            let message_id = message_id.clone();
            runtime::spawn(async move {
                if let Some(engine) = engine {
                    return engine
                        .set_reaction(&conversation_id, &message_id, &reaction)
                        .await
                        .is_ok();
                }
                let Some(session) = session else {
                    return false;
                };
                let messages = chatsvc::personal::messages(&session);
                chatsvc::personal::set_reaction(&messages, &conversation_id, &message_id, &reaction)
                    .await
                    .is_ok()
            })
        });
        if let Some(toast) = self.stack.get_mut(id) {
            toast.reaction = ToastReaction::Sending;
            toast.timer.pause(Instant::now());
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let sent = match receiver {
                Some(receiver) => receiver.await.unwrap_or(false),
                None => true,
            };
            if sent {
                let mut recent = Recent::load(&store);
                recent.record_use(&emoticons::without_tone(&glyph));
                recent.save(&store);
            }
            let leaves = this
                .update(cx, |center, cx| {
                    if sent {
                        center.say_reaction(id, &glyph, target);
                    }
                    center.finish_reaction(id, &message_id, glyph, sent, cx)
                })
                .unwrap_or(false);
            if leaves {
                cx.background_executor().timer(SENT_DURATION).await;
                this.update(cx, |center, cx| center.drop_toast(id, cx)).ok();
            }
        })
        .detach();
    }

    fn say_reaction(&mut self, id: u64, glyph: &str, target: String) {
        if let Some(toast) = self.stack.get_mut(id) {
            toast.sent_reactions.count += 1;
            toast.sent_reactions.words = joined([reaction_text(glyph), target]);
        }
    }

    /// Whether the card goes now: not with a reply being written, or when it shows a newer message.
    fn finish_reaction(
        &mut self,
        id: u64,
        message_id: &str,
        glyph: String,
        sent: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(toast) = self.stack.get_mut(id) else {
            return false;
        };
        let leaves = sent && toast.message_id == message_id && toast.reply == ReplyState::Closed;
        toast.reaction = if leaves {
            ToastReaction::Sent(glyph)
        } else if sent || toast.message_id != message_id {
            ToastReaction::None
        } else {
            ToastReaction::Failed
        };
        if !toast.holds_open() && !self.hover_hold {
            toast.timer.resume(Instant::now());
        }
        cx.notify();
        leaves
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_reply_for(
        &mut self,
        id: u64,
        origin_id: u64,
        attempt: u64,
        answered_message_id: String,
        is_channel: bool,
        sent_text: String,
        cx: &mut Context<Self>,
    ) {
        let cleared = self.stack.clear_failed_replies_matching(
            id,
            origin_id,
            is_channel.then_some(answered_message_id.as_str()),
            &sent_text,
        );
        for cleared_id in &cleared {
            self.close_window(*cleared_id, cx);
        }
        if !cleared.is_empty() {
            self.sync_windows(cx);
        }
        let Some(toast) = self.stack.get_mut(id) else {
            if !cleared.is_empty() {
                cx.notify();
            }
            return;
        };
        if toast.reply_attempt != attempt || (is_channel && toast.message_id != answered_message_id)
        {
            if !cleared.is_empty() {
                cx.notify();
            }
            return;
        }
        toast.reply = ReplyState::Sent;
        let conversation_id = toast.conversation_id.clone();
        cx.notify();
        let source = self.toast_state(id);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SENT_DURATION).await;
            this.update(cx, |center, cx| {
                if let Some(card) = center.stack.get(id)
                    && (card.reply_attempt != attempt
                        || (is_channel && card.message_id != answered_message_id))
                {
                    return;
                }
                // Without its card or answering state, nothing tells whether newer posts came to the channel.
                let newer_posts = center
                    .newer_posts_came(id, is_channel)
                    .unwrap_or(is_channel);
                if !newer_posts {
                    center.mark_conversation_read(&conversation_id, &source, cx);
                }
                center.drop_toast(id, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Newer posts than the answered one came: the channel stays unread. `None` when the card is gone.
    fn newer_posts_came(&self, id: u64, is_channel: bool) -> Option<bool> {
        let answering = self.stack.get(id)?.answering.as_ref();
        Some(answering.map_or(is_channel, |answering| answering.newer_posts))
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
        let toast = self.stack.get(id);
        toast.map_or_else(|| self.app.clone(), |toast| self.owner_of(toast))
    }

    fn owner_of(&self, toast: &ToastModel) -> Entity<AppState> {
        let owner = toast.source.as_ref().or(toast.watched_by.as_ref());
        let of_agent = toast.agent.as_ref().map(|_| self.agent_home());
        owner.or(of_agent).unwrap_or(&self.app).clone()
    }

    fn mark_conversation_read(
        &mut self,
        conversation_id: &str,
        source: &Entity<AppState>,
        cx: &mut Context<Self>,
    ) {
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
        let source = self.stack.get(id).and_then(|toast| toast.source.clone());
        if let Some(event) = self.stack.get(id).and_then(|toast| toast.event.clone()) {
            let home = self.home_of(source.as_ref().unwrap_or(&self.app), cx);
            self.drop_toast(id, cx);
            self.open_event(&home, event, cx);
            return;
        }
        let of_agent = (self.stack.get(id)).is_some_and(|toast| toast.agent.is_some());
        if let Some(source) = source.filter(|source| !Self::same_account(&self.app, source, cx))
            && let Some(toast) = self.stack.get(id)
            && !of_agent
        {
            let (conversation_id, message_id) =
                (toast.conversation_id.clone(), toast.message_id.clone());
            self.drop_toast(id, cx);
            self.show_in_account(&source, conversation_id, message_id, cx);
            return;
        }
        let of_message = self.stack.get(id).filter(|_| !of_agent);
        if let Some((account, org, conversation_id, message_id)) = of_message.and_then(|toast| {
            // The window may show another org by now than when the toast came up.
            let org = match &toast.source {
                Some(source) if *source != self.app => source.read(cx).orgs.current().cloned(),
                _ => toast.org.clone(),
            };
            Some((
                toast.watched_by.as_ref().unwrap_or(&self.app).clone(),
                org?,
                toast.conversation_id.clone(),
                toast.message_id.clone(),
            ))
        }) {
            self.drop_toast(id, cx);
            self.raise_main_window(cx);
            account.update(cx, |state, cx| {
                state.switch_org_to_message(&org, conversation_id, message_id, cx)
            });
            return;
        }
        let Some((conversation_id, message_id, from_agent, proposal_id)) =
            self.stack.get(id).map(|toast| {
                (
                    toast.conversation_id.clone(),
                    toast.message_id.clone(),
                    toast.agent.is_some(),
                    toast
                        .agent
                        .as_ref()
                        .and_then(|agent| agent.proposal_id().map(str::to_owned)),
                )
            })
        else {
            return;
        };
        let home = self.toast_state(id);
        self.drop_toast(id, cx);
        if let Some(proposal_id) = proposal_id {
            agent_api::mark_proposal_seen(&home.read(cx).store.clone(), &proposal_id, cx);
        }
        if from_agent && self.open_at_home(&home, &conversation_id, &message_id, cx) {
            return;
        }
        self.open_conversation(&conversation_id, message_id, cx);
    }

    fn show_in_account(
        &mut self,
        source: &Entity<AppState>,
        conversation_id: String,
        message_id: String,
        cx: &mut Context<Self>,
    ) {
        self.raise_main_window(cx);
        source.update(cx, |state, cx| {
            state.show_message_here(conversation_id, message_id, cx)
        });
    }

    /// Opens what an agent did in the account it did it in.
    fn open_at_home(
        &mut self,
        home: &Entity<AppState>,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !Self::same_account(&self.app, home, cx) {
            self.show_in_account(home, conversation_id.into(), message_id.into(), cx);
            return true;
        }
        let opened = agent_api::open_in_home_org(&self.app, conversation_id, message_id, cx);
        if opened {
            self.raise_main_window(cx);
        }
        opened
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
                state.open_message(selection, message_id, cx)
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
        self.open_target(target, cx);
    }

    fn open_target(
        &mut self,
        target: super::desktop_targets::DesktopTarget,
        cx: &mut Context<Self>,
    ) {
        if let Some(event) = target.event {
            let home = self.home_of(target.source.as_ref().unwrap_or(&self.app), cx);
            self.open_event(&home, event, cx);
            return;
        }
        let home = (target.source.clone()).unwrap_or_else(|| self.agent_home().clone());
        if let Some(proposal_id) = &target.proposal_id {
            agent_api::mark_proposal_seen(&home.read(cx).store.clone(), proposal_id, cx);
        }
        if target.from_agent
            && self.open_at_home(&home, &target.conversation_id, &target.message_id, cx)
        {
            return;
        }
        if let Some(source) = &target.source
            && !Self::same_account(&self.app, source, cx)
        {
            let source = source.clone();
            self.show_in_account(&source, target.conversation_id, target.message_id, cx);
            return;
        }
        let org = match &target.source {
            Some(source) if *source != self.app => {
                let Some(org) = source.read(cx).orgs.current().cloned() else {
                    return;
                };
                Some(org)
            }
            Some(_) => None,
            None => target.org,
        };
        if let Some(org) = org {
            let account = target.watched_by.unwrap_or_else(|| self.app.clone());
            self.raise_main_window(cx);
            account.update(cx, |state, cx| {
                state.switch_org_to_message(&org, target.conversation_id, target.message_id, cx)
            });
            return;
        }
        self.open_conversation(&target.conversation_id, target.message_id, cx);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn target_state(&self, target: &super::desktop_targets::DesktopTarget) -> Entity<AppState> {
        target.source.clone().unwrap_or_else(|| {
            let of_agent = target.from_agent.then(|| self.agent_home());
            of_agent.unwrap_or(&self.app).clone()
        })
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn reply_to_target(&mut self, id: u64, text: String, cx: &mut Context<Self>) {
        let Some(target) = self.desktop_targets.get(id).cloned() else {
            return;
        };
        let source = self.target_state(&target);
        if target.org.is_some() && target.source.is_none() {
            self.keep_unsent_reply(target, text, cx);
            return;
        }
        let is_channel = target.is_channel;
        let message = (
            target.conversation_id.clone(),
            target.message_id.clone(),
            is_channel,
        );
        let (typed, answered) = (text.clone(), source.clone());
        self.send_reply(
            &source,
            message,
            text,
            move |center, sent, cx| {
                if !sent {
                    center.keep_unsent_reply(target, typed, cx);
                } else if !is_channel {
                    // Without a card nothing tells whether newer posts came to a channel.
                    center.mark_conversation_read(&target.conversation_id, &answered, cx);
                }
            },
            cx,
        );
    }

    /// Shows the message as the app's own card, with the text ready to send again. Without the
    /// message the text is saved as a draft, the chat opens, and a notice is shown.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn keep_unsent_reply(
        &mut self,
        target: super::desktop_targets::DesktopTarget,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let Some(message) = &target.message else {
            if !(target.org.is_some() && target.source.is_none()) {
                let source = self.target_state(&target);
                self.save_unsent_reply_as_draft(
                    &source,
                    &target.conversation_id,
                    target.is_channel.then_some(target.message_id.as_str()),
                    &text,
                    cx,
                );
            }
            self.open_target(target, cx);
            self.show_unsent_text(&text, cx);
            return;
        };
        let id = self.stack.push_unsent_reply(message, text, Instant::now());
        if let Some(card) = self.stack.get_mut(id) {
            card.time = crate::format::clock_label(&chrono::Local::now());
            card.org = target.org;
            card.source = target.source;
        }
        self.sync_windows(cx);
    }

    /// Saves an unsent reply as a conversation or thread draft so it survives after the notice fades.
    fn save_unsent_reply_as_draft(
        &self,
        source: &Entity<AppState>,
        conversation_id: &str,
        channel_message_id: Option<&str>,
        text: &str,
        cx: &mut Context<Self>,
    ) {
        if conversation_id.is_empty() || text.trim().is_empty() {
            return;
        }
        let key = match channel_message_id.filter(|id| !id.is_empty()) {
            Some(message_id) => {
                let root_id = source
                    .read(cx)
                    .store
                    .messages_by_id(conversation_id, &[message_id.to_owned()])
                    .ok()
                    .and_then(|found| {
                        found
                            .get(message_id)
                            .and_then(|msg| msg.reply_to_id.clone())
                    })
                    .filter(|id| !id.is_empty())
                    .unwrap_or_else(|| message_id.to_owned());
                format!("{conversation_id};messageid={root_id}")
            }
            None => conversation_id.to_owned(),
        };
        source.update(cx, |state, cx| {
            let existing = state
                .store
                .draft(&key)
                .ok()
                .flatten()
                .and_then(|record| crate::stored_outgoing::decode(&record.payload, &record.images))
                .filter(|existing| {
                    !existing.draft.is_blank()
                        || !existing.images.is_empty()
                        || !existing.files.is_empty()
                        || !existing.replies.is_empty()
                        || existing.subject.is_some()
                        || existing.banner.is_some()
                        || existing.link_preview.is_some()
                });
            let outgoing = match existing {
                Some(mut existing) => {
                    let appended = Outgoing::from_markdown(text);
                    if existing.draft.text().is_empty() {
                        existing
                            .draft
                            .insert_lines(0..0, &appended.draft.to_lines());
                    } else {
                        let end = existing.draft.text().len();
                        existing.draft.replace(end..end, "\n");
                        let end = existing.draft.text().len();
                        existing
                            .draft
                            .insert_lines(end..end, &appended.draft.to_lines());
                    }
                    existing
                }
                None => Outgoing::from_markdown(text),
            };
            let Some(stored) = crate::stored_outgoing::encode(&outgoing) else {
                return;
            };
            let record = store::DraftRecord {
                conversation_id: key.clone(),
                payload: stored.payload,
                preview: crate::local_previews::draft_preview(&outgoing),
                images: stored.images,
                updated_at: Utc::now(),
            };
            if state.store.save_draft(&record).is_ok() {
                state.refresh_local_previews(cx);
                cx.emit(AppEvent::StoredDrafts);
                cx.emit(AppEvent::UnsentReplySaved {
                    draft_key: key,
                    text: text.to_owned(),
                });
            }
        });
    }

    /// The alert's message is gone, so the text can only be shown.
    fn show_unsent_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.raise_main_window(cx);
        let notice = format!("{} {text}", tr("conversation.notice.send_failed"));
        self.app
            .update(cx, |state, cx| state.raise_notice(notice, None, cx));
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
            everyone_only: false,
            mentions_everyone: false,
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

    fn show_demo_toasts(&mut self, cx: &mut Context<Self>) {
        if std::env::var_os(DEMO_INVITE_ENV).is_some() {
            let home = self.homes[0].clone();
            self.present_calendar_alert(&home, &CalendarAlert::demo(Utc::now()), cx);
            return;
        }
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
    opened: impl FnOnce(&mut NotificationCenter, Option<OpenWindow>, &mut Context<NotificationCenter>)
    + 'static,
) {
    open_popup_or(options, None, cx, build, opened);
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
    matches!(
        own_presence(state),
        PresenceKind::DoNotDisturb | PresenceKind::DoNotDisturbOutOfOffice
    )
}

fn tray_presence_kind(kind: PresenceKind) -> TrayPresenceKind {
    match kind {
        PresenceKind::Available | PresenceKind::AvailableOutOfOffice => TrayPresenceKind::Available,
        PresenceKind::Busy | PresenceKind::BusyOutOfOffice => TrayPresenceKind::Busy,
        PresenceKind::DoNotDisturb | PresenceKind::DoNotDisturbOutOfOffice => {
            TrayPresenceKind::DoNotDisturb
        }
        PresenceKind::Away => TrayPresenceKind::Away,
        PresenceKind::OutOfOffice => TrayPresenceKind::OutOfOffice,
        PresenceKind::Offline => TrayPresenceKind::Offline,
        PresenceKind::Unknown => TrayPresenceKind::Unknown,
    }
}

fn tray_presence_from(state: &AppState) -> TrayPresence {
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

/// The action with a text field, see `vendor/gpui-pre-macos/src/system_notifications.rs`.
const REPLY_ACTION: &str = "rusty-reply";

/// What the user typed into the alert. An empty reply opens the chat like a click.
#[cfg(any(target_os = "macos", test))]
fn typed_reply(action_id: Option<&str>) -> Option<String> {
    let text = action_id?.strip_prefix(REPLY_ACTION)?.strip_prefix(':')?;
    (!text.trim().is_empty()).then(|| text.to_owned())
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

fn sidebar_unread(sidebar: &Sidebar, id: &str) -> Option<bool> {
    sidebar
        .chats
        .iter()
        .find(|chat| chat.id == id)
        .map(|chat| chat.unread)
        .or_else(|| {
            sidebar
                .teams
                .iter()
                .flat_map(|team| &team.channels)
                .find(|channel| channel.id == id)
                .map(|channel| channel.unread)
        })
}

fn hide_request_text(source: &Entity<AppState>, incoming: &mut Incoming, cx: &App) {
    if source.read(cx).is_chat_request(&incoming.conversation_id) {
        incoming.preview = Preview::Text(tr("conversation.request.toast"));
    }
}

fn one_line(preview: &Preview) -> String {
    match preview.text() {
        Some(text) => text.replace('\n', " "),
        None => tr("notify.sent_picture"),
    }
}

/// Whether a window of its own that is in front holds the conversation of the message. One of a
/// thread holds only that thread.
fn active_pop_out_shows(
    org: &Entity<AppState>,
    conversation_id: &str,
    message_id: &str,
    cx: &mut App,
) -> bool {
    let Some(target) = app_hooks::active_pop_out(org, cx)
        .filter(|target| target.conversation_id == conversation_id)
    else {
        return false;
    };
    target.thread_root.is_none_or(|root| {
        let store = &org.read(cx).store;
        store
            .message_in_thread(conversation_id, &root, message_id)
            .unwrap_or(false)
    })
}

fn demo_incoming() -> Vec<Incoming> {
    const PARTY: &str = r#"<img itemtype="http://schema.skype.com/CustomEmoji" itemid="team-party;demo-party" alt="team-party">"#;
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
        preview: teams_core::preview_with_emoji(text).map_or(Preview::Image, Preview::EmojiText),
        mentions_me: mention,
        everyone_only: false,
        mentions_everyone: false,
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
            &format!("Sounds good {PARTY} I will look at it tomorrow."),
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
            &format!("@Jonas can you approve the merge? The pipeline is waiting {PARTY}"),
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

/// The toast of a reminder whose message has left the cache: what the reminder kept of it.
fn reminder_incoming(reminder: &store::ReminderRecord) -> Incoming {
    Incoming {
        conversation_id: reminder.conversation_id.clone(),
        message_id: reminder.message_id.clone(),
        kind: ChatKind::Direct,
        chat_title: String::new(),
        sender_id: reminder.author_id.clone(),
        sender_name: reminder.author_name.clone().unwrap_or_default(),
        preview: Preview::Text(reminder.preview.clone()),
        mentions_me: false,
        mentions_everyone: false,
        everyone_only: false,
        muted: false,
        signals: Default::default(),
        chat: Default::default(),
        created_at: reminder.created_at,
        importance: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use store::{ChannelRecord, ChatRecord, SidebarTeam, TeamRecord};

    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::rc::Rc;
    use std::sync::Arc;

    use app_base::orgs::Org;
    use gpui_kit::{
        App, AppContext as _, Entity, Global, TestAppContext, Window, WindowBackgroundAppearance,
        WindowKind,
    };

    use super::{
        ActivityCenter, AppState, ChatKind, Decision, Duration, Incoming, Instant,
        NotificationCenter, PendingProposal, PresenceKind, Preview, ReplyState, SLOW_FADE, Slot,
        Utc, WorkArea, demo_incoming, platform, popup_options, preview_lines,
        unread_conversation_ids,
    };
    use crate::agent_api::pending::PendingKind;
    use crate::app_state::{AppEvent, Mode, Selection};
    use crate::notify::desktop_targets::DesktopTarget;
    use crate::views::app_hooks::{AppHooks, PopOutTarget};
    use state::org_actions::{OpenTarget, OrgRequest};
    use store::{Sidebar, Store};

    #[test]
    fn a_reply_typed_into_the_alert_keeps_its_text() {
        let typed = |action| super::typed_reply(Some(action));
        assert_eq!(
            typed("rusty-reply:On my way: 5 min").as_deref(),
            Some("On my way: 5 min")
        );
        assert_eq!(typed("rusty-reply:  "), None);
        assert_eq!(typed("rusty-reply"), None);
        assert_eq!(typed("mark-read"), None);
        assert_eq!(super::typed_reply(None), None);
    }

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
                access: Default::default(),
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
                threaded_channel_ids: Vec::new(),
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

    /// Without an engine nobody can say who is in the tag, so the post shows, unless it was opened.
    /// A quiet system, such as the session of a Windows CI runner, shows no toast at all.
    #[gpui_kit::test]
    fn a_tag_mention_shows_unless_its_channel_was_opened_meanwhile(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (app, center) = window.update(|window, cx| {
            let store = Arc::new(Store::open_in_memory().unwrap());
            let mode = Mode {
                demo: true,
                ..Default::default()
            };
            let app = cx.new(|_| AppState::new(store, mode));
            let activity = cx.new(|cx| ActivityCenter::new(app.clone(), window, cx));
            let center = cx.new(|cx| NotificationCenter::new(app.clone(), activity, window, cx));
            (app, center)
        });
        let post = || {
            let kind = ChatKind::Channel {
                team: "Team".into(),
                channel: "General".into(),
            };
            let mut post = Incoming {
                conversation_id: "ch".into(),
                kind,
                mentions_me: false,
                ..demo_incoming().remove(0)
            };
            post.signals.mentions_tag = true;
            post
        };
        let shown = |center: &mut NotificationCenter| {
            let found = center
                .stack
                .visible()
                .iter()
                .any(|toast| toast.conversation_id == "ch");
            center.stack.remove_conversation("ch");
            found
        };
        window.update(|_, cx| {
            center.update(cx, |center, cx| {
                center.handle_incoming_from(&app, post(), cx);
                assert!(!shown(center), "not known yet");
            })
        });
        window.run_until_parked();
        window.update(|_, cx| {
            center.update(cx, |center, _| {
                assert_eq!(shown(center), !platform::system_quiet())
            })
        });

        window.update(|_, cx| {
            center.update(cx, |center, cx| {
                center.handle_incoming_from(&app, post(), cx);
            });
            app.update(cx, |state, _| {
                state.selection = Some(Selection::Channel("ch".into()));
            });
            center.update(cx, |center, cx| center.on_selection(cx));
        });
        window.run_until_parked();
        window.update(|_, cx| center.update(cx, |center, _| assert!(!shown(center))));
    }

    /// The active chat window of its own: its org and what it shows.
    struct ActivePopOut(Entity<AppState>, PopOutTarget);

    impl Global for ActivePopOut {}

    fn install_hooks_with_pop_outs(cx: &mut App) {
        cx.set_global(AppHooks {
            raise_meeting: |_, _| {},
            pop_out: |_, _, _| {},
            active_pop_out: |org, cx| {
                let ActivePopOut(owner, target) = cx.try_global::<ActivePopOut>()?;
                (owner == org).then(|| target.clone())
            },
            main_window: |_| None,
            loaded_orgs: |_| Vec::new(),
            accounts: |_| Vec::new(),
            show_account: |_, _| {},
            set_org_on: |_, _, _, _| {},
            can_add_account: |_| false,
            add_account: |_| {},
            activity_for: |_, _| None,
            open_activity: |_, _, _| None,
            confirm_sign_out: |_, _, _| {},
            quit_would_ask: |_| false,
            request_quit: |_| {},
        });
    }

    fn stored_post(message_id: &str, reply_to_id: Option<&str>) -> store::MessageRecord {
        store::MessageRecord {
            conversation_id: "ch".into(),
            message_id: message_id.into(),
            reply_to_id: reply_to_id.map(str::to_owned),
            created_at: chrono::Utc::now(),
            attachments_json: "[]".into(),
            ..Default::default()
        }
    }

    /// An urgent post with a mention, old enough for its first repeat.
    fn urgent_post(message_id: &str) -> Incoming {
        Incoming {
            conversation_id: "ch".into(),
            message_id: message_id.into(),
            kind: ChatKind::Channel {
                team: "Team".into(),
                channel: "General".into(),
            },
            mentions_me: true,
            created_at: chrono::Utc::now() - chrono::Duration::minutes(3),
            importance: store::MessageImportance::Urgent,
            ..demo_incoming().remove(0)
        }
    }

    fn reaction_proposal(message_id: &str) -> PendingProposal {
        PendingProposal {
            id: "proposal".into(),
            conversation_id: "ch".into(),
            agent: "Agent",
            kind: PendingKind::Reaction {
                glyph: "like".into(),
                message_id: message_id.into(),
                excerpt: None,
            },
            created_at: chrono::Utc::now(),
            seen: false,
        }
    }

    #[gpui_kit::test]
    fn a_message_on_screen_in_its_own_active_window_shows_no_toast(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (app, center) = window.update(read_only_center);
        // In the demo no sound plays.
        let store = app.update(window, |state, _| {
            state.mode.demo = true;
            state.store.clone()
        });
        let posts = [
            stored_post("root", None),
            stored_post("reply", Some("root")),
            stored_post("other", None),
        ];
        store.upsert_messages(&posts).unwrap();
        let other_org = window.update(|_, cx| {
            install_hooks_with_pop_outs(cx);
            let store = Arc::new(Store::open_in_memory().unwrap());
            cx.new(|_| AppState::new(store, Mode::default()))
        });
        let shows = |conversation_id: &str, thread_root: Option<&str>| PopOutTarget {
            conversation_id: conversation_id.into(),
            thread_root: thread_root.map(str::to_owned),
        };
        // The active chat window, the message that comes, a toast shows.
        let cases = [
            (None, "root", true),
            (Some((&app, shows("ch", None))), "root", false),
            (Some((&app, shows("ch", None))), "reply", false),
            (Some((&app, shows("ch", Some("root")))), "root", false),
            (Some((&app, shows("ch", Some("root")))), "reply", false),
            (Some((&app, shows("ch", Some("root")))), "other", true),
            (Some((&app, shows("elsewhere", None))), "root", true),
            // Notes chats have the same id in every org.
            (Some((&other_org, shows("ch", None))), "root", true),
        ];
        for (active, message_id, expected) in cases {
            let case = format!(
                "{message_id} with {:?}",
                active.as_ref().map(|(_, target)| target)
            );
            window.update(|_, cx| match active {
                Some((org, target)) => cx.set_global(ActivePopOut(org.clone(), target)),
                None => assert!(!cx.has_global::<ActivePopOut>()),
            });
            center.update(window, |center, cx| {
                let check = |center: &mut NotificationCenter, way: &str| {
                    let visible = center.stack.visible();
                    let shown: Vec<u64> = visible.iter().map(|toast| toast.id).collect();
                    // A quiet system shows no toast at all.
                    let toast_expected = expected && !platform::system_quiet();
                    assert_eq!(!shown.is_empty(), toast_expected, "{way}, {case}");
                    for id in shown {
                        center.stack.remove(id);
                    }
                };
                center.handle_incoming_from(&app, urgent_post(message_id), cx);
                check(center, "a message");
                assert_eq!(center.urgent_repeats.is_empty(), !expected, "{case}");
                center.urgent_repeats.stop_conversation("ch");

                center
                    .urgent_repeats
                    .track(&urgent_post(message_id), chrono::Utc::now());
                center.repeat_urgent(cx);
                check(center, "its repeat");
                center.urgent_repeats.stop_conversation("ch");

                let home = center.app.clone();
                center.present_proposal(&home, &reaction_proposal(message_id), cx);
                check(center, "a proposal");
            });
        }
    }

    /// Read only, so every submitted reply fails at once.
    fn read_only_center(
        window: &mut Window,
        cx: &mut App,
    ) -> (Entity<AppState>, Entity<NotificationCenter>) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let app = cx.new(|_| AppState::new(store, mode));
        let activity = cx.new(|cx| ActivityCenter::new(app.clone(), window, cx));
        let center = cx.new(|cx| NotificationCenter::new(app.clone(), activity, window, cx));
        app.update(cx, |state, _| {
            state.mode.demo = false;
            state.mode.read_only = true;
        });
        (app, center)
    }

    #[gpui_kit::test]
    fn an_account_behind_the_window_rings_and_opens_its_own_chats(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (center, second) = window.update(|window, cx| {
            let (_, center) = read_only_center(window, cx);
            let store = Arc::new(Store::open_in_memory().unwrap());
            let second = cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.account = store::account::Account::named("second-account").unwrap();
                state
            });
            center.update(cx, |center, cx| center.watch_account(&second, cx));
            (center, second)
        });
        let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = opened.clone();
        window.update(|_, cx| {
            cx.subscribe(&second, move |_, event: &AppEvent, _| {
                if let AppEvent::Org(OrgRequest::OpenHere(target)) = event {
                    seen.borrow_mut().push(target.clone());
                }
            })
            .detach();
            second.update(cx, |state, _| {
                let ring = crate::call::demo::demo_ring();
                state.rings.push(ring, false, Instant::now());
            });
            center.update(cx, |center, cx| {
                let ring_id = crate::call::demo::demo_ring().ring_id;
                assert_eq!(center.ring_owner(ring_id, cx), second);
                assert_eq!(center.quiet_rings(cx).len(), 0);
                assert_eq!(center.call_cards(cx).len(), 1);
                let id = push_post(center, "m1");
                center.stack.get_mut(id).unwrap().source = Some(second.clone());
                center.activate(id, cx);
            });
        });
        window.run_until_parked();
        let opened = opened.borrow();
        assert!(
            matches!(&opened[..], [OpenTarget::Message { message_id, .. }] if message_id == "m1"),
            "{opened:?}"
        );
    }

    /// The account in the window and one behind it that shares the settings of the app.
    fn two_accounts(
        window: &mut Window,
        cx: &mut App,
    ) -> (
        Entity<AppState>,
        Entity<AppState>,
        Entity<NotificationCenter>,
    ) {
        let (first, center) = read_only_center(window, cx);
        let store = Arc::new(Store::open_in_memory().unwrap());
        store.share_app_settings_with(first.read(cx).store.clone());
        let second = cx.new(|_| {
            let mut state = AppState::new(store, Mode::default());
            state.account = store::account::Account::named("second-account").unwrap();
            state
        });
        center.update(cx, |center, cx| center.watch_account(&second, cx));
        (first, second, center)
    }

    #[gpui_kit::test]
    fn a_pause_counts_for_an_account_behind_the_window(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let (first, second, center) = two_accounts(window, cx);
            let paused = |cx: &mut App| {
                center.update(cx, |center, cx| {
                    center.environment_of(&second, "", cx).paused
                })
            };
            assert!(!paused(cx));
            let until = Utc::now() + chrono::Duration::hours(1);
            first.update(cx, |state, cx| state.pause_notifications(until, cx));
            assert!(paused(cx));
            // The second account was in the window during the pause, then the first one resumed.
            second.update(cx, |state, _| {
                state.notifications_paused_until = Some(until)
            });
            first.update(cx, |state, cx| state.resume_notifications(cx));
            assert!(!paused(cx));
            let now = chrono::Local::now().naive_local();
            let hour = |ahead: i64| {
                use chrono::Timelike as _;
                let time = (now + chrono::Duration::hours(ahead)).time();
                chrono::NaiveTime::from_hms_opt(time.hour(), 0, 0).unwrap()
            };
            let weekly = crate::notify::pause::WeeklyPause {
                enabled: true,
                days: 127,
                start: hour(-1),
                end: hour(2),
            };
            first.update(cx, |state, cx| state.set_weekly_pause(weekly, cx));
            assert!(paused(cx));
        });
    }

    #[gpui_kit::test]
    fn the_message_preview_follows_the_account_of_the_message(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_app_identity("test.teams", "Teams"));
        let window = cx.add_empty_window();
        let (first, second, center) = window.update(two_accounts);
        window.update(|_, cx| {
            second.update(cx, |state, _| {
                let hide = chatsvc::ChatSettingChange::ShowPreview(false);
                state.chat_settings.apply(hide);
            });
            center.update(cx, |center, cx| {
                for (account, text) in [(&first, "First text"), (&second, "Second text")] {
                    let message = Incoming {
                        preview: Preview::Text(text.into()),
                        ..demo_incoming().remove(0)
                    };
                    let id = center.stack.push_reminder(&message, Instant::now());
                    let card = center.stack.get_mut(id).unwrap();
                    card.source = Some(account.clone());
                    let card = card.clone();
                    assert_eq!(center.previews(&card, cx), *account == first);
                    center.hand_to_system(id, cx);
                }
            });
        });
        let shown = window.shown_system_notifications();
        let texts: Vec<&str> = shown.iter().map(|alert| alert.body.as_ref()).collect();
        assert_eq!(texts.len(), 2);
        assert!(texts[0].contains("First text"), "{texts:?}");
        assert!(!texts[1].contains("Second text"), "{texts:?}");
    }

    /// A guest org of the account in the window.
    fn guest_org(
        home: &Entity<AppState>,
        center: &Entity<NotificationCenter>,
        cx: &mut App,
    ) -> Entity<AppState> {
        let store = Arc::new(Store::open_in_memory().unwrap());
        store.take_app_settings_from(home.read(cx).store.clone());
        let guest = cx.new(|_| AppState::new(store, Mode::default()));
        center.update(cx, |center, cx| center.watch_org(&guest, cx));
        guest
    }

    fn set_do_not_disturb(state: &mut AppState, on: bool) {
        state.directory.me = Some(crate::data::Person {
            user_id: "me".into(),
            display_name: "Me".into(),
        });
        let kind = if on {
            PresenceKind::DoNotDisturb
        } else {
            PresenceKind::Available
        };
        let since = std::time::Instant::now();
        (state.directory.presence).insert("me".into(), (kind, since));
    }

    #[gpui_kit::test]
    fn every_org_of_an_account_keeps_its_own_preview_and_status(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let (home, center) = read_only_center(window, cx);
            let guest = guest_org(&home, &center, cx);
            home.update(cx, |state, _| {
                let hide = chatsvc::ChatSettingChange::ShowPreview(false);
                state.chat_settings.apply(hide);
                set_do_not_disturb(state, true);
            });
            guest.update(cx, |state, _| set_do_not_disturb(state, false));
            center.update(cx, |center, cx| {
                let id = push_post(center, "m1");
                let mut card = center.stack.get(id).unwrap().clone();
                for shown in [&guest, &home] {
                    center.show(shown, cx);
                    for org in [&guest, &home] {
                        card.source = Some(org.clone());
                        assert_eq!(center.previews(&card, cx), *org == guest);
                        let quiet = center.environment_of(org, "", cx).own_do_not_disturb;
                        assert_eq!(quiet, *org == home);
                    }
                    assert!(center.reminders_quiet(&home, cx));
                }
            });
        });
    }

    #[gpui_kit::test]
    fn two_accounts_in_one_chat_have_a_card_each(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let (first, second, center) = two_accounts(window, cx);
            center.update(cx, |center, cx| {
                let post = Incoming {
                    conversation_id: "ch".into(),
                    kind: ChatKind::Channel {
                        team: "Team".into(),
                        channel: "General".into(),
                    },
                    ..demo_incoming().remove(0)
                };
                let decision = |toast| Decision {
                    toast,
                    sound: false,
                    urgent_sound: false,
                };
                center.present(&first, &post, decision(true), cx);
                let card = center.stack.ids()[0];
                center.present(&second, &post, decision(true), cx);
                // The desktop shows one alert for a chat.
                let sent =
                    crate::notify::desktop_payload::one_per_replace_key(center.stack.visible());
                assert_eq!(sent.len(), 1);
                assert_eq!(sent[0].source.as_ref(), Some(&second));
                // A newer message goes into the card that is already there.
                let shown = center.stack.get(card).unwrap().message_at;
                let mut stack = center.stack.visible().to_vec();
                stack[0].message_at = shown.map(|at| at + chrono::Duration::seconds(1));
                let sent = crate::notify::desktop_payload::one_per_replace_key(&stack);
                assert_eq!(sent[0].id, card);
                center.open_reply(card, cx);
                // Its account shows none, so the one that is answered stays the newest there.
                center.present(&second, &post, decision(false), cx);
                let cards = center.stack.visible();
                let of: Vec<_> = (cards.iter())
                    .map(|card| (card.source.clone().unwrap(), card.count))
                    .collect();
                assert_eq!(of, [(first.clone(), 1), (second.clone(), 1)]);
                assert_eq!(center.toast_state(card), first);
                assert!(!cards[0].answering.as_ref().unwrap().newer_posts);
            });
        });
    }

    #[gpui_kit::test]
    fn a_followed_status_opens_in_its_account(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // A quiet system shows no toast at all.
        if platform::system_quiet() {
            return;
        }
        let window = cx.add_empty_window();
        let (first, second, center) = window.update(two_accounts);
        let opened = Rc::new(RefCell::new(Vec::new()));
        window.update(|_, cx| {
            let seen = opened.clone();
            cx.subscribe(&first, move |_, event: &AppEvent, _| {
                if let AppEvent::Org(OrgRequest::OpenHere(target)) = event {
                    seen.borrow_mut().push(target.clone());
                }
            })
            .detach();
            first.update(cx, |state, _| {
                state.sidebar.chats = vec![ChatRecord {
                    id: "19:ann".into(),
                    kind: "oneOnOne".into(),
                    members: vec![store::MemberRecord {
                        user_id: Some("ann".into()),
                        display_name: "Ann".into(),
                    }],
                    ..Default::default()
                }];
            });
            center.update(cx, |center, cx| {
                center.present_status_change("ann", "Available", cx);
                center.show(&second, cx);
                let id = center.stack.ids()[0];
                center.activate(id, cx);
            });
        });
        window.run_until_parked();
        let opened = opened.borrow();
        assert!(
            matches!(&opened[..], [OpenTarget::Message { conversation_id, .. }] if conversation_id == "19:ann"),
            "{opened:?}"
        );
    }

    fn unopened_org_message() -> AppEvent {
        AppEvent::OrgMessage(crate::org_watch::OrgMessage {
            org: Org {
                id: "guest".into(),
                name: "Guest".into(),
                guest: true,
                member: false,
            },
            conversation_id: "19:a@thread.v2".into(),
            message_id: "m1".into(),
            chat_title: "Chat".into(),
            sender_name: "Mara".into(),
            preview: "Hello".into(),
            direct: false,
        })
    }

    #[gpui_kit::test]
    fn a_message_of_an_unopened_org_follows_the_status_of_its_account(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (first, second, center) = window.update(two_accounts);
        for quiet in [&second, &first] {
            window.update(|_, cx| {
                for account in [&first, &second] {
                    account.update(cx, |state, _| set_do_not_disturb(state, account == quiet));
                }
                second.update(cx, |_, cx| cx.emit(unopened_org_message()));
            });
            // A quiet system shows no toast at all.
            let shows = *quiet == first && !platform::system_quiet();
            window.update(|_, cx| assert_eq!(center.read(cx).stack.is_empty(), !shows));
        }
    }

    #[gpui_kit::test]
    fn a_message_of_an_unopened_org_opens_in_its_account(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (first, second, center) = window.update(two_accounts);
        let asked = Rc::new(RefCell::new(Vec::new()));
        window.update(|_, cx| {
            for (name, account) in [("first", &first), ("second", &second)] {
                let asked = asked.clone();
                cx.subscribe(account, move |_, event: &AppEvent, _| {
                    if let AppEvent::Org(OrgRequest::Show { org, .. }) = event {
                        asked.borrow_mut().push((name, org.id.clone()));
                    }
                })
                .detach();
            }
            second.update(cx, |_, cx| cx.emit(unopened_org_message()));
        });
        // A quiet system shows no toast at all.
        if platform::system_quiet() {
            return;
        }
        window.update(|_, cx| {
            center.update(cx, |center, cx| {
                let ids = center.stack.ids();
                assert_eq!(ids.len(), 1);
                let card = center.stack.get(ids[0]).unwrap().clone();
                assert!(card.watched() && !card.has_message_buttons());
                center.activate(ids[0], cx);
                let target = DesktopTarget {
                    pending: None,
                    message: None,
                    card: None,
                    stands_alone: false,
                    conversation_id: card.conversation_id,
                    message_id: card.message_id,
                    org: card.org,
                    source: card.source,
                    watched_by: card.watched_by,
                    is_channel: false,
                    mention: false,
                    seen_unread: false,
                    proposal_id: None,
                    from_agent: false,
                    event: None,
                };
                center.open_target(target, cx);
            });
        });
        window.run_until_parked();
        let guest = || ("second", "guest".to_owned());
        assert_eq!(*asked.borrow(), [guest(), guest()]);
    }

    #[gpui_kit::test]
    fn a_draft_of_an_account_behind_the_window_opens_there(cx: &mut TestAppContext) {
        const NOTES: &str = "48:notes";
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (center, first, second) = window.update(|window, cx| {
            let (first, center) = read_only_center(window, cx);
            let store = Arc::new(Store::open_in_memory().unwrap());
            let second = cx.new(|_| {
                let mut state = AppState::new(store, Mode::default());
                state.account = store::account::Account::named("second-account").unwrap();
                state
            });
            for home in [&first, &second] {
                crate::agent_api::install(home, cx);
            }
            center.update(cx, |center, cx| center.watch_account(&second, cx));
            (center, first, second)
        });
        let asked = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        window.update(|_, cx| {
            for (name, home) in [("first", &first), ("second", &second)] {
                let seen = asked.clone();
                cx.subscribe(home, move |_, event: &AppEvent, _| {
                    if let AppEvent::Org(_) = event {
                        seen.borrow_mut().push(name);
                    }
                })
                .detach();
            }
            let api = crate::agent_api::of(&second.read(cx).store, cx).unwrap();
            let draft = mcp::NewProposal {
                conversation_id: NOTES.into(),
                text: "The report".into(),
                ..Default::default()
            };
            api.read(cx).hub().add_proposal(draft).unwrap();
        });
        window.run_until_parked();
        window.update(|_, cx| {
            let unseen = |home: &Entity<AppState>, cx: &App| {
                crate::agent_api::unseen_proposal_count(&home.read(cx).store, cx)
            };
            assert_eq!((unseen(&first, cx), unseen(&second, cx)), (0, 1));
            // A quiet system shows no toast at all.
            if platform::system_quiet() {
                return;
            }
            center.update(cx, |center, cx| {
                let ids = center.stack.ids();
                assert_eq!(ids.len(), 1);
                assert_eq!(center.toast_state(ids[0]), second);
                center.activate(ids[0], cx);
            });
            assert_eq!(unseen(&second, cx), 0);
        });
        window.run_until_parked();
        if !platform::system_quiet() {
            assert_eq!(*asked.borrow(), ["second"]);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[gpui_kit::test]
    fn a_reply_from_an_alert_that_cannot_be_sent_stays_on_a_card(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let (app, center) = read_only_center(window, cx);
            center.update(cx, |center, cx| {
                let id = push_post(center, "m1");
                let card = center.stack.remove(id).unwrap();
                let message = Incoming {
                    conversation_id: card.conversation_id.clone(),
                    message_id: card.message_id.clone(),
                    kind: card.kind.clone(),
                    ..demo_incoming().remove(0)
                };
                center.desktop_targets.remember(
                    id,
                    crate::notify::desktop_targets::DesktopTarget {
                        pending: None,
                        message: Some(Box::new(message)),
                        card: None,
                        stands_alone: false,
                        conversation_id: card.conversation_id,
                        message_id: card.message_id,
                        org: None,
                        source: Some(app),
                        watched_by: None,
                        is_channel: true,
                        mention: false,
                        seen_unread: false,
                        proposal_id: None,
                        from_agent: false,
                        event: None,
                    },
                );
                center.reply_to_target(id, "On my way".into(), cx);
                let kept = center.stack.visible();
                let kept = kept.first().expect("a card with the reply");
                assert_eq!(kept.reply, ReplyState::Failed);
                assert_eq!(kept.reply_text, "On my way");
            });
        });
    }

    /// What the platform reports about an alert, or a click on it.
    fn respond(cx: &mut gpui_kit::VisualTestContext, tag: &str, action_id: Option<&'static str>) {
        cx.simulate_system_notification_response(gpui_kit::SystemNotificationResponse {
            tag: tag.to_owned().into(),
            action_id: action_id.map(Into::into),
        });
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn a_reminder_in_the_system_stays_until_its_chat_is_opened(cx: &mut TestAppContext) {
        let _locale = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_app_identity("test.teams", "Teams"));
        let window = cx.add_empty_window();
        let (app, center) = window.update(read_only_center);
        let id = window.update(|_, cx| {
            center.update(cx, |center, cx| {
                let post = demo_incoming().remove(0);
                let id = center.stack.push_reminder(&post, Instant::now());
                center.hand_to_system(id, cx);
                assert!(center.stack.is_empty());
                assert!(
                    !center
                        .desktop_targets
                        .has_plain_message(&post.conversation_id, &app)
                );
                // A new message and reading the chat elsewhere are about its messages.
                center.withdraw_native_messages(&post.conversation_id, &app, cx);
                assert!(center.desktop_targets.read_since(|_| Some(true)).is_empty());
                assert!(
                    center
                        .desktop_targets
                        .read_since(|_| Some(false))
                        .is_empty()
                );
                id
            })
        });
        let shown = window.shown_system_notifications();
        assert_eq!(shown.len(), 1);
        assert!(
            shown[0].title.ends_with(" - Reminder"),
            "{}",
            shown[0].title
        );
        assert!(shown[0].actions.is_empty());
        assert!(window.dismissed_system_notifications().is_empty());
        window.update(|_, cx| {
            center.update(cx, |center, cx| {
                let chat = center
                    .desktop_targets
                    .get(id)
                    .unwrap()
                    .conversation_id
                    .clone();
                center.withdraw_native(Some((&chat, &app)), cx);
                assert!(center.desktop_targets.get(id).is_none());
            });
        });
    }

    #[gpui_kit::test]
    fn a_message_of_an_unopened_org_goes_to_the_system(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_app_identity("test.teams", "Teams"));
        let window = cx.add_empty_window();
        let (first, second, center) = window.update(two_accounts);
        let asked = Rc::new(RefCell::new(Vec::new()));
        let AppEvent::OrgMessage(message) = unopened_org_message() else {
            unreachable!()
        };
        let hand = |window: &mut gpui_kit::VisualTestContext| {
            window.update(|_, cx| {
                center.update(cx, |center, cx| {
                    let id = center.stack.push_org_message(&message, Instant::now());
                    center.stack.get_mut(id).unwrap().watched_by = Some(second.clone());
                    center.hand_to_system(id, cx);
                    assert!(center.stack.is_empty());
                    id
                })
            })
        };
        window.update(|_, cx| {
            let asked = asked.clone();
            cx.subscribe(&second, move |_, event: &AppEvent, _| {
                if let AppEvent::Org(OrgRequest::Show { org, .. }) = event {
                    asked.borrow_mut().push(org.id.clone());
                }
            })
            .detach();
        });
        let tag = |id: u64| format!("{}{id}", super::native_prefix());
        let older = hand(window);
        let newer = hand(window);
        let shown = window.shown_system_notifications();
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[1].title, "Chat - Guest");
        assert!(shown[1].actions.is_empty());
        // The Linux desktop keeps its alerts, and a click on one needs its target.
        let replaced = window.update(|_, cx| center.read(cx).desktop_targets.get(older).is_none());
        assert_eq!(replaced, !cfg!(target_os = "linux"));
        if replaced {
            assert_eq!(window.dismissed_system_notifications(), [tag(older)]);
        }
        respond(window, &tag(newer), Some("rusty:accepted"));
        respond(window, &tag(newer), None);
        assert_eq!(*asked.borrow(), ["guest"]);
        // The org is loaded now and its chat gets a newer message.
        let before = hand(window);
        window.update(|_, cx| {
            center.update(cx, |center, cx| {
                center.withdraw_native_messages(&message.conversation_id, &first, cx);
                let kept = center.desktop_targets.get(before).is_some();
                assert_eq!(kept, cfg!(target_os = "linux"));
            });
        });
        let opened = hand(window);
        window.update(|_, cx| {
            let chat = Selection::Chat(message.conversation_id.clone());
            first.update(cx, |state, _| state.selection = Some(chat));
            center.update(cx, |center, cx| center.on_selection(cx));
            let kept = center.read(cx).desktop_targets.get(opened).is_some();
            assert_eq!(kept, cfg!(target_os = "linux"));
        });
        let refused = hand(window);
        respond(window, &tag(refused), Some("rusty:denied"));
        window.update(|_, cx| {
            assert!(center.read(cx).stack.get(refused).unwrap().watched());
        });
    }

    #[gpui_kit::test]
    fn an_alert_the_system_refuses_comes_back_as_a_card(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_app_identity("test.teams", "Teams"));
        let window = cx.add_empty_window();
        let (_app, center) = window.update(read_only_center);
        let hand = |window: &mut gpui_kit::VisualTestContext| {
            window.update(|_, cx| {
                center.update(cx, |center, cx| {
                    let alert = super::CalendarAlert::demo(chrono::Utc::now());
                    let id = center.stack.push_calendar_alert(&alert, Instant::now());
                    center.hand_to_system(id, cx);
                    id
                })
            })
        };
        let taken = hand(window);
        let tag = |id: u64| format!("{}{id}", super::native_prefix());
        respond(window, &tag(taken), Some("rusty:accepted"));
        window.update(|_, cx| {
            let center = center.read(cx);
            assert!(center.stack.is_empty());
            let target = center.desktop_targets.get(taken).unwrap();
            assert!(target.card.is_none() && target.event.is_some());
        });
        let refused = hand(window);
        respond(window, &tag(refused), Some("rusty:denied"));
        window.update(|_, cx| {
            let center = center.read(cx);
            assert!(center.stack.get(refused).unwrap().event.is_some());
            assert!(center.desktop_targets.get(refused).is_none());
        });
    }

    #[gpui_kit::test]
    fn a_refused_message_leaves_the_reminder_of_its_chat(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(|cx| cx.set_app_identity("test.teams", "Teams"));
        let window = cx.add_empty_window();
        let (app, center) = window.update(read_only_center);
        let post = demo_incoming().remove(0);
        let reminder = window.update(|_, cx| {
            center.update(cx, |center, cx| {
                let reminder = center.stack.push_reminder(&post, Instant::now());
                center.hand_to_system(reminder, cx);
                center.desktop_targets.remember(
                    900,
                    DesktopTarget {
                        pending: Some(Box::new(post.clone())),
                        message: None,
                        card: None,
                        stands_alone: false,
                        conversation_id: post.conversation_id.clone(),
                        message_id: post.message_id.clone(),
                        org: None,
                        source: Some(app.clone()),
                        watched_by: None,
                        is_channel: false,
                        mention: false,
                        seen_unread: false,
                        proposal_id: None,
                        from_agent: false,
                        event: None,
                    },
                );
                reminder
            })
        });
        respond(
            window,
            &format!("{}900", super::native_prefix()),
            Some("rusty:denied"),
        );
        window.update(|_, cx| {
            let center = center.read(cx);
            assert!(center.desktop_targets.get(900).is_none());
            assert!(center.desktop_targets.get(reminder).is_some());
            assert_eq!(center.stack.ids().len(), 1);
        });
    }

    fn push_post(center: &mut NotificationCenter, message_id: &str) -> u64 {
        push_post_in(center, "ch", message_id)
    }

    fn push_post_in(
        center: &mut NotificationCenter,
        conversation_id: &str,
        message_id: &str,
    ) -> u64 {
        let post = Incoming {
            conversation_id: conversation_id.into(),
            message_id: message_id.into(),
            kind: ChatKind::Channel {
                team: "Team".into(),
                channel: "General".into(),
            },
            ..demo_incoming().remove(0)
        };
        let source = center.app.clone();
        let now = Instant::now();
        center.stack.push_from(Some(&source), &post, now).id
    }

    /// The test page answers nothing, so the send itself fails.
    #[gpui_kit::test]
    fn a_reply_of_a_personal_account_goes_to_its_page_and_keeps_its_text(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let window = cx.add_empty_window();
        let (app, center) = window.update(read_only_center);
        let id = center.update(window, |center, cx| {
            app.update(cx, |state, _| {
                state.mode.read_only = false;
                let engine = crate::app_state::test_engine(state.store.clone());
                state.personal_session = Some(engine.remote().session().clone());
            });
            let post = push_post(center, "m1");
            center.submit_reply(post, "Yes".into(), cx);
            assert_eq!(center.stack.get(post).unwrap().reply, ReplyState::Failed);

            let chat = &demo_incoming()[0];
            let now = Instant::now();
            let id = center.stack.push_from(None, chat, now).id;
            center.open_reply(id, cx);
            center.submit_reply(id, "Yes".into(), cx);
            assert_eq!(center.stack.get(id).unwrap().reply, ReplyState::Open);
            center.close_reply(id, cx);
            id
        });
        let deadline = Instant::now() + std::time::Duration::from_secs(20);
        loop {
            window.run_until_parked();
            let card = center.read_with(window, |center, _| {
                let card = center.stack.get(id).unwrap();
                (card.reply.clone(), card.reply_text.clone())
            });
            if card.0 == ReplyState::Failed {
                assert_eq!(card.1, "Yes", "ready for a retry");
                break;
            }
            assert!(Instant::now() < deadline, "the send never ended");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[gpui_kit::test]
    fn a_chosen_sound_stays_while_nobody_is_signed_in(cx: &mut TestAppContext) {
        use crate::notify::sounds::AlertSound;
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (app, center) = window.update(read_only_center);
        app.update(window, |state, _| state.mode.read_only = false);
        center.update(window, |center, cx| {
            center.update_settings(cx, |settings| {
                settings.sounds.notification_sound_type = AlertSound::Tap;
            });
        });
        window.run_until_parked();
        let store = app.read_with(window, |state, _| state.store.clone());
        let shown = center.read_with(window, |center, _| center.settings().sounds.clone());
        assert_eq!(shown.notification_sound_type, AlertSound::Tap);
        assert_eq!(crate::notify::settings::load(&store).sounds, shown);
    }

    #[gpui_kit::test]
    fn a_sound_preview_belongs_to_one_button_until_it_ends(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let center = window.update(|window, cx| {
            let (_, center) = read_only_center(window, cx);
            center.update(cx, |center, cx| {
                center.preview_sound("first", "no-such-sound.mp3", cx);
                assert!(center.is_previewing("first"));
                center.preview_sound("second", "no-such-sound.mp3", cx);
                assert!(!center.is_previewing("first") && center.is_previewing("second"));
                center.stop_preview(cx);
                assert!(!center.is_previewing("second"));
                center.preview_sound("first", "no-such-sound.mp3", cx);
            });
            center
        });
        window.run_until_parked();
        window.executor().advance_clock(super::PREVIEW_CHECK * 2);
        window.run_until_parked();
        window.update(|_, cx| assert!(!center.read(cx).is_previewing("first")));
    }

    #[gpui_kit::test]
    fn a_channel_reply_answers_the_post_its_field_was_opened_on(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let (_, center) = read_only_center(window, cx);
            let target = |center: &NotificationCenter, id: u64| {
                center.stack.get(id).unwrap().message_id.clone()
            };
            center.update(cx, |center, cx| {
                let id = push_post(center, "first");
                center.open_reply(id, cx);
                assert_ne!(push_post(center, "second"), id);
                assert_eq!(target(center, id), "first");

                center.submit_reply(id, "Yes".into(), cx);
                assert_eq!(center.stack.get(id).unwrap().reply, ReplyState::Failed);
                push_post(center, "third");
                assert_eq!(target(center, id), "first", "for a retry");
                assert_eq!(center.reply_text(id).as_deref(), Some("Yes"));

                center.stack.remove_conversation("ch");
                let id = push_post(center, "fourth");
                center.open_reply(id, cx);
                center.close_reply(id, cx);
                assert_eq!(push_post(center, "fifth"), id);
                center.open_reply(id, cx);
                assert_eq!(target(center, id), "fifth", "opened again on the newest");
            });
        });
    }

    #[gpui_kit::test]
    fn a_reaction_is_given_from_the_bar_below_its_button(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, VisualTestContext, point, px, size};

        use super::{ReplyState, ToastReaction};
        use crate::notify::toast::{
            REACTION_BAR_TAG, REACTION_BUTTON_TAG, TOAST_CLOSE_TAG, ToastView,
        };

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let made = std::rc::Rc::new(RefCell::new(None));
        let (_, visual): (_, &mut VisualTestContext) = cx.add_window_view({
            let made = made.clone();
            move |window, cx| {
                let (app, center) = read_only_center(window, cx);
                app.update(cx, |state, _| state.mode.demo = true);
                let id = center.update(cx, |center, _| push_post_in(center, "a", "first"));
                made.replace(Some((app, center.clone(), id)));
                ToastView::new(center, id, window, cx)
            }
        });
        let (app, center, id) = made.take().unwrap();
        visual.simulate_resize(size(px(360.), px(140.)));
        center.update(visual, |center, cx| center.set_hover(id, true, cx));
        visual.run_until_parked();
        let button = visual.debug_bounds(REACTION_BUTTON_TAG).expect("button");
        let close = visual.debug_bounds(TOAST_CLOSE_TAG).expect("close");
        assert!(button.right() <= close.left(), "between the text and the x");
        assert!(visual.debug_bounds(REACTION_BAR_TAG).is_none());

        visual.simulate_mouse_move(button.center(), None, Modifiers::default());
        visual.run_until_parked();
        let bar = visual
            .debug_bounds(REACTION_BAR_TAG)
            .expect("the bar opens");
        assert!(bar.bottom() <= px(140.) && bar.left() >= px(0.));
        let first = point(bar.left() + px(20.), bar.center().y);
        // The way from the button to the bar does not close it.
        visual.simulate_mouse_move(
            point(button.center().x, bar.top()),
            None,
            Modifiers::default(),
        );
        visual.simulate_mouse_move(first, None, Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(REACTION_BAR_TAG).is_some());

        let selected = app.read_with(visual, |state, _| state.selection.clone());
        visual.simulate_click(first, Modifiers::default());
        visual.run_until_parked();
        let toast = |visual: &mut VisualTestContext| {
            center.read_with(visual, |center, _| center.model(id).cloned())
        };
        let shown = toast(visual).expect("it shows the reaction first");
        assert!(matches!(shown.reaction, ToastReaction::Sent(_)));
        app.read_with(visual, |state, _| {
            assert_eq!(state.selection, selected, "the chat does not open")
        });

        // With a reply being written the card stays.
        center.update(visual, |center, cx| {
            center.open_reply(id, cx);
            let message_id = center.model(id).unwrap().message_id.clone();
            assert!(!center.finish_reaction(id, &message_id, "x".into(), true, cx));
            assert_eq!(center.model(id).unwrap().reply, ReplyState::Open);
            assert!(!center.finish_reaction(id, &message_id, "x".into(), false, cx));
            assert_eq!(center.model(id).unwrap().reaction, ToastReaction::Failed);
        });
        // A reply closed meanwhile leaves the card there until the reaction is sent.
        center.update(visual, |center, cx| {
            center.stack.get_mut(id).unwrap().reaction = ToastReaction::Sending;
            center.close_reply(id, cx);
            let later = Instant::now() + crate::notify::stack::MAX_TOTAL;
            assert!(!center.model(id).unwrap().timer.expired(later));
        });
    }

    #[gpui_kit::test]
    fn a_reaction_is_said_with_the_name_of_who_gets_it(cx: &mut TestAppContext) {
        let _english = crate::i18n::locale_test_lock();
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (app, center) = window.update(read_only_center);
        app.update(window, |state, _| state.mode.demo = true);
        for newer_post in [false, true] {
            let id = center.update(window, |center, cx| {
                let id = push_post_in(center, &format!("chat {newer_post}"), "first");
                // A group has a name of its own.
                center.stack.get_mut(id).unwrap().kind = ChatKind::Group { member_count: 3 };
                center.react(id, "👍".into(), cx);
                if newer_post {
                    let toast = center.stack.get_mut(id).unwrap();
                    toast.message_id = "second".into();
                    toast.sender_name = "Priya Nair".into();
                }
                id
            });
            window.run_until_parked();
            center.read_with(window, |center, _| {
                let sent = &center.model(id).unwrap().sent_reactions;
                assert_eq!((sent.count, sent.words.as_str()), (1, "👍, Tobias Klein"));
            });
        }
    }

    #[gpui_kit::test]
    fn a_compact_card_has_room_for_the_reply_button_and_the_reactions(cx: &mut TestAppContext) {
        use gpui_kit::{Modifiers, VisualTestContext, px, size};

        use super::ReplyState;
        use crate::notify::rules::ToastSize;
        use crate::notify::toast::{
            REACTION_BAR_TAG, REACTION_BUTTON_TAG, REPLY_BUTTON_TAG, ToastView,
        };

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(cx);
        });
        let made = std::rc::Rc::new(RefCell::new(None));
        let (_, visual): (_, &mut VisualTestContext) = cx.add_window_view({
            let made = made.clone();
            move |window, cx| {
                let (app, center) = read_only_center(window, cx);
                app.update(cx, |state, _| state.mode.demo = true);
                let id = center.update(cx, |center, _| {
                    center.settings.size = ToastSize::Compact;
                    push_post_in(center, "a", "first")
                });
                made.replace(Some((center.clone(), id)));
                ToastView::new(center, id, window, cx)
            }
        });
        let (center, id) = made.take().unwrap();
        let height = px(center.update(visual, |center, cx| center.toast_heights(cx)[0].1));
        assert_eq!(height, px(76.));
        visual.simulate_resize(size(px(360.), height));
        center.update(visual, |center, cx| center.set_hover(id, true, cx));
        visual.run_until_parked();
        let reactions = visual.debug_bounds(REACTION_BUTTON_TAG).expect("reactions");
        visual.simulate_mouse_move(reactions.center(), None, Modifiers::default());
        visual.run_until_parked();
        let bar = visual
            .debug_bounds(REACTION_BAR_TAG)
            .expect("the bar opens");
        assert!(bar.bottom() <= height, "{bar:?}");

        visual.simulate_mouse_move(gpui_kit::point(px(5.), px(5.)), None, Modifiers::default());
        visual.run_until_parked();
        let reply = visual.debug_bounds(REPLY_BUTTON_TAG).expect("reply");
        assert!(reply.bottom() <= height && reply.right() <= px(360.));
        visual.simulate_click(reply.center(), Modifiers::default());
        visual.run_until_parked();
        center.update(visual, |center, cx| {
            assert_eq!(center.model(id).unwrap().reply, ReplyState::Open);
            assert!(center.toast_heights(cx)[0].1 > 76., "room to write");
        });
    }

    #[gpui_kit::test]
    fn a_sent_reply_leaves_the_channel_unread_when_newer_posts_came(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (app, center) = window.update(read_only_center);
        for (newer_post, stays_unread) in [
            ("none", false),
            ("with a card", true),
            ("without a card", true),
            ("cards hidden", true),
        ] {
            center.update(window, |center, cx| {
                app.update(cx, |state, _| {
                    state.mode.demo = true;
                    state.sidebar = sidebar();
                });
                let id = push_post_in(center, "a", "first");
                center.open_reply(id, cx);
                match newer_post {
                    "without a card" => {
                        let mut post = demo_incoming().remove(0);
                        post.conversation_id = "a".into();
                        let silent = Decision {
                            toast: false,
                            sound: false,
                            urgent_sound: false,
                        };
                        center.present(&app, &post, silent, cx);
                    }
                    "none" => {}
                    _ => {
                        let newer = push_post_in(center, "a", "second");
                        center.dismiss(newer, cx);
                    }
                }
                center.finish_reply(id, cx);
                if newer_post == "cards hidden" {
                    center.drop_toast(id, cx);
                }
            });
            window.executor().advance_clock(super::SENT_DURATION);
            window.run_until_parked();
            app.read_with(window, |state, _| {
                let unread = unread_conversation_ids(&state.sidebar).contains("a");
                assert_eq!(unread, stays_unread, "{newer_post}");
            });
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[gpui_kit::test]
    fn a_failed_alert_reply_without_a_stored_message_shows_its_text_in_a_notice(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let (app, center) = read_only_center(window, cx);
            center.update(cx, |center, cx| {
                let id = 42;
                center.desktop_targets.remember(
                    id,
                    crate::notify::desktop_targets::DesktopTarget {
                        pending: None,
                        message: None,
                        card: None,
                        stands_alone: false,
                        conversation_id: "chat-1".into(),
                        message_id: "m1".into(),
                        org: None,
                        source: Some(app.clone()),
                        watched_by: None,
                        is_channel: false,
                        mention: false,
                        seen_unread: false,
                        proposal_id: None,
                        from_agent: false,
                        event: None,
                    },
                );
                center.reply_to_target(id, "Keep this reply".into(), cx);
            });
            let notice = app
                .read(cx)
                .notice
                .as_ref()
                .map(|notice| notice.text.as_str());
            assert!(
                notice.is_some_and(|text| text.contains("Keep this reply")),
                "notice should preserve unsent reply text, got {notice:?}"
            );
            // Even after the notice expires or is cleared, the draft keeps the reply text.
            app.update(cx, |state, _| state.notice = None);
            let saved = app
                .read(cx)
                .store
                .draft("chat-1")
                .unwrap()
                .expect("unsent reply should be saved as a draft");
            let decoded = crate::stored_outgoing::decode(&saved.payload, &saved.images)
                .expect("saved draft should decode");
            assert_eq!(decoded.draft.text(), "Keep this reply");
        });
    }

    #[gpui_kit::test]
    fn saving_an_unsent_reply_preserves_existing_draft_formatting_and_quotes(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let (app, center) = read_only_center(window, cx);
            let mut existing = crate::outgoing::Outgoing::from_markdown("**Important**");
            existing.replies.push(crate::outgoing::ReplyPreview {
                message_id: "q1".into(),
                author: "Mara".into(),
                excerpt: "Original".into(),
            });
            let stored = crate::stored_outgoing::encode(&existing).unwrap();
            app.read(cx)
                .store
                .save_draft(&store::DraftRecord {
                    conversation_id: "chat-1".into(),
                    payload: stored.payload,
                    preview: crate::local_previews::draft_preview(&existing),
                    images: stored.images,
                    updated_at: chrono::Utc::now(),
                })
                .unwrap();

            center.update(cx, |center, cx| {
                center.save_unsent_reply_as_draft(&app, "chat-1", None, "Follow-up", cx);
            });

            let saved = app.read(cx).store.draft("chat-1").unwrap().unwrap();
            let decoded = crate::stored_outgoing::decode(&saved.payload, &saved.images).unwrap();
            assert_eq!(decoded.draft.text(), "Important\nFollow-up");
            assert!(
                !decoded.draft.marks().is_empty(),
                "existing formatting kept"
            );
            assert_eq!(decoded.replies.len(), 1, "existing quoted reply kept");
            assert_eq!(decoded.replies[0].message_id, "q1");

            // A channel thread reply is keyed by its thread root ID (`reply_to_id`), not its own ID.
            let reply_msg = store::MessageRecord {
                conversation_id: "ch-1".into(),
                message_id: "reply-2".into(),
                reply_to_id: Some("root-1".into()),
                sender_id: Some("u1".into()),
                sender_name: Some("Mara".into()),
                sender_application_id: None,
                body_html: "hi".into(),
                created_at: chrono::Utc::now(),
                edited_at: None,
                deleted: false,
                reactions_json: "[]".into(),
                attachments_json: "[]".into(),
                mentions_json: "[]".into(),
                subject: None,
                importance: store::MessageImportance::Normal,
                links_json: "[]".into(),
                call_event_json: None,
                shared_in_main: false,
            };
            app.read(cx).store.upsert_messages(&[reply_msg]).unwrap();
            center.update(cx, |center, cx| {
                center.save_unsent_reply_as_draft(&app, "ch-1", Some("reply-2"), "Thread note", cx);
            });
            assert!(
                app.read(cx)
                    .store
                    .draft("ch-1;messageid=reply-2")
                    .unwrap()
                    .is_none(),
                "must not orphan draft under the reply's own ID"
            );
            let thread_saved = app
                .read(cx)
                .store
                .draft("ch-1;messageid=root-1")
                .unwrap()
                .expect("thread draft must be keyed by the thread root ID");
            let thread_decoded =
                crate::stored_outgoing::decode(&thread_saved.payload, &thread_saved.images)
                    .unwrap();
            assert_eq!(thread_decoded.draft.text(), "Thread note");
        });
    }

    #[gpui_kit::test]
    fn a_later_retry_success_clears_matching_failed_recovery_card_but_keeps_other_text(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            let (_, center) = read_only_center(window, cx);
            center.update(cx, |center, cx| {
                let now = Instant::now();
                let id = push_post_in(center, "ch", "m1");
                let card = center.stack.get_mut(id).unwrap();
                card.open_reply(now);
                card.reply_attempt = 1;
                card.reply_text = "Same".into();
                let attempt_one = card.clone();

                card.reply_attempt = 2;
                card.reply_text = "Other".into();
                let other_attempt = card.clone();

                card.reply_attempt = 3;
                card.reply_text = "Same".into();

                // Both earlier attempts fail while attempt 3 is still pending.
                center.stack.keep_unsent_reply(attempt_one, now);
                center.stack.keep_unsent_reply(other_attempt, now);
                assert_eq!(center.stack.visible().len(), 3);

                // Attempt 3 succeeds: clears the matching "Same" recovery card, keeps "Other".
                center.finish_reply_for(id, id, 3, "m1".into(), true, "Same".into(), cx);
                assert_eq!(center.stack.get(id).unwrap().reply, ReplyState::Sent);
                let failed: Vec<_> = center
                    .stack
                    .visible()
                    .iter()
                    .filter(|card| card.reply == ReplyState::Failed)
                    .map(|card| card.reply_text.as_str())
                    .collect();
                assert_eq!(failed, ["Other"]);

                // A failed channel reply to post "m1" with the same origin and text is NOT cleared
                // when "Same" succeeds for a different post "m2" on the reused card.
                let mut same_origin = center.stack.get(id).unwrap().clone();
                same_origin.reply_attempt = 4;
                same_origin.reply_text = "Same".into();
                center.stack.remove(id);
                center.stack.keep_unsent_reply(same_origin, now);
                center.finish_reply_for(id, id, 4, "m2".into(), true, "Same".into(), cx);
                assert!(
                    center
                        .stack
                        .visible()
                        .iter()
                        .any(|card| card.reply == ReplyState::Failed
                            && card.message_id == "m1"
                            && card.reply_text == "Same"),
                    "failed reply to post m1 must not be cleared by success on post m2"
                );

                // An independent recovery card with the same text (different origin) is preserved,
                // while the matching m1 recovery card from the same origin IS cleared even after
                // the original card was removed.
                let mut other_alert = demo_incoming().remove(0);
                other_alert.conversation_id = "ch".into();
                let independent = center
                    .stack
                    .push_unsent_reply(&other_alert, "Same".into(), now);
                center.finish_reply_for(id, id, 4, "m1".into(), true, "Same".into(), cx);
                let remaining: Vec<_> = center
                    .stack
                    .visible()
                    .iter()
                    .filter(|card| card.reply == ReplyState::Failed)
                    .map(|card| card.id)
                    .collect();
                assert!(
                    remaining.contains(&independent),
                    "independent recovery card must not be cleared"
                );
                assert_eq!(
                    remaining.len(),
                    2,
                    "only the original 'Other' and the independent 'Same' recovery cards remain"
                );
            });
        });
    }

    #[gpui_kit::test]
    fn a_reply_opened_without_the_mouse_keeps_the_card_until_it_closes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (_, center) = window.update(read_only_center);
        center.update(window, |center, cx| {
            let id = push_post_in(center, "a", "first");
            let other = push_post_in(center, "b", "second");
            for fading in [id, other] {
                center.stack.fade_out(fading, Instant::now(), SLOW_FADE);
            }
            center.open_reply(id, cx);
            assert!(center.stack.get(other).unwrap().is_leaving());
            let card = center.stack.get(id).unwrap();
            assert!(!card.is_leaving());
            let long_after = Instant::now() + Duration::from_secs(60);
            assert!(!card.timer.expired(long_after));

            center.close_reply(id, cx);
            let card = center.stack.get(id).unwrap();
            assert!(card.timer.expired(long_after));
        });
    }

    #[gpui_kit::test]
    fn closing_a_channel_reply_field_before_a_newer_post_keeps_unread_and_card(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (app, center) = window.update(read_only_center);
        let id = center.update(window, |center, cx| {
            app.update(cx, |state, _| {
                state.mode.demo = true;
                state.sidebar = sidebar();
            });
            let id = push_post_in(center, "a", "first");
            center.open_reply(id, cx);
            let card = center.stack.get_mut(id).unwrap();
            card.reply_attempt += 1;
            let attempt = card.reply_attempt;
            center.close_reply(id, cx);
            assert_eq!(push_post_in(center, "a", "second"), id);
            center.finish_reply_for(id, id, attempt, "first".into(), true, "Yes".into(), cx);
            id
        });
        window.executor().advance_clock(super::SENT_DURATION);
        window.run_until_parked();
        center.read_with(window, |center, _| {
            let card = center
                .stack
                .get(id)
                .expect("newer post card must stay on screen");
            assert_eq!(card.message_id, "second");
            assert_eq!(card.reply, ReplyState::Closed);
        });
        app.read_with(window, |state, _| {
            assert!(
                unread_conversation_ids(&state.sidebar).contains("a"),
                "channel must stay unread when a newer post bundled into the card"
            );
        });
    }

    #[gpui_kit::test]
    fn an_old_notification_of_a_finished_run_opens_the_home_org(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = cx.add_empty_window();
        let (app, center) = window.update(read_only_center);
        let org = |id: &str, guest| Org {
            id: id.into(),
            name: id.into(),
            guest,
            member: false,
        };
        app.update(window, |state, _| {
            state.orgs.list = vec![org("home", false), org("guest", true)];
        });
        let asked = Rc::new(RefCell::new(Vec::new()));
        let _subscription = window.update(|_, cx| {
            let asked = asked.clone();
            cx.subscribe(&app, move |_, event, _| {
                if let AppEvent::Org(OrgRequest::Show { org, open }) = event {
                    asked.borrow_mut().push((org.id.clone(), open.clone()));
                }
            })
        });
        for from_agent in [false, true] {
            center.update(window, |center, cx| {
                let target = DesktopTarget {
                    pending: None,
                    message: None,
                    card: None,
                    stands_alone: false,
                    conversation_id: "48:notes".into(),
                    message_id: "asked".into(),
                    org: None,
                    source: None,
                    watched_by: None,
                    is_channel: false,
                    mention: false,
                    seen_unread: false,
                    proposal_id: None,
                    from_agent,
                    event: None,
                };
                center.open_target(target, cx);
            });
        }
        window.run_until_parked();
        let message = OpenTarget::Message {
            conversation_id: "48:notes".into(),
            message_id: "asked".into(),
        };
        assert_eq!(*asked.borrow(), [("home".to_owned(), Some(message))]);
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

    #[gpui_kit::test]
    fn unanchored_window_without_native_handle_moves_when_placed(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let any_handle = cx
            .add_empty_window()
            .update(|window, _| window.window_handle());
        let open_window = super::OpenWindow {
            handle: any_handle,
            native: None,
            opened: super::Instant::now(),
            placed: super::Cell::new(None),
            fallback: false,
            anchored: None,
        };
        let first = super::Slot {
            x: 900,
            y: 500,
            width: 340,
            height: 110,
        };
        let second = super::Slot {
            x: 900,
            y: 620,
            width: 340,
            height: 110,
        };
        cx.update(|cx| {
            open_window.place(first, first.x, 1.0, cx);
            assert_eq!(
                any_handle
                    .update(cx, |_, window, _| window.bounds().origin)
                    .unwrap(),
                super::point(super::px(900.), super::px(500.))
            );
            let height = |cx: &mut gpui_kit::App| {
                let bounds = any_handle.update(cx, |_, window, _| window.bounds());
                bounds.unwrap().size.height
            };
            let before = height(cx);
            let shorter = super::Slot {
                height: first.height - 18,
                ..first
            };
            open_window.place(shorter, shorter.x, 1.0, cx);
            assert_eq!(height(cx), before - super::px(18.), "as much as its slot");
            open_window.place(second, second.x, 1.0, cx);
            assert_eq!(
                any_handle
                    .update(cx, |_, window, _| window.bounds().origin)
                    .unwrap(),
                super::point(super::px(900.), super::px(620.))
            );
        });
    }
}
