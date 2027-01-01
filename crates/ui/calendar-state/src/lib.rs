//! The calendar of one org: grid, preferences, accounts and changes to events.
//!
//! It sits above `AppState` and updates it through its methods. `AppState` answers only with
//! [`CalendarRequest`] events, so the two never update each other at the same time. Do not call
//! a `CalendarState` from inside an `AppState` update: its methods update `AppState` themselves.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chatsvc::CalendarEvent;
use gpui_kit::*;
use store::Store;
use store::account::Account;

pub mod accounts;
pub mod event_change;
pub mod events;
pub mod ics_sync;
pub mod outlook_calendar_sync;
pub mod people_calendars;
pub mod settings;
#[cfg(test)]
mod test_support;
pub mod week;

use app_base::diagnostics::SessionDiagnostics;
#[cfg(test)]
use app_base::regional;
use app_base::runtime;
use state::{
    app_state, backend, caldav_credentials, caldav_sync, call, demo, external_browser,
    google_calendar_sync, google_oauth_client, notice,
};

use crate::app_state::{AppEvent, AppState, CalendarRequest, Mode};
use crate::backend::Engine;
use crate::call::CallLauncher;
use crate::call::calendar_prefs::{CalendarPrefs, load_calendar_prefs};
use crate::people_calendars::PeopleCalendars;
use crate::week::CalendarWeek;

/// The card of [`CalendarState::take_calendar_event_peek_request`] should open.
pub struct OpenEventCard;

pub struct CalendarState {
    app: WeakEntity<AppState>,
    store: Arc<Store>,
    account: Account,
    diagnostics: SessionDiagnostics,
    mode: Mode,
    calendar_event_peek_request: Option<CalendarEvent>,
    /// Authorize URL while Google OAuth waits on the loopback redirect.
    google_connect_pending: Option<String>,
    /// Bumped on cancel so a late loopback result is discarded.
    google_connect_generation: u64,
    /// Replies and cancellations tell the other people.
    pub rsvp_send_response: bool,
    /// Counts the replies sent; each takes the next number.
    replies_started: u64,
    /// The loaded copies (by `copy_key`) that replies still under way answered.
    pending_replies: HashMap<String, events::PendingCopy>,
    /// Counts the deletes sent; each takes the next number.
    deletes_started: u64,
    /// Meetings that deletes still under way took out, to put back if they fail.
    deletes_under_way: Vec<events::DeleteUnderWay>,
    pub calendar_week: CalendarWeek,
    cache_writer: Arc<week::CacheWriter>,
    pub people_calendars: PeopleCalendars,
    pub calendar_prefs: CalendarPrefs,
    /// Month the mini month shows after the user moved it; `None` follows the grid.
    calendar_mini_month: Option<chrono::NaiveDate>,
    /// Calendar list groups expanded with Show all (this session only).
    pub calendar_expanded_groups: Vec<String>,
    /// Mailbox time zone name, written back unchanged with the work hours.
    mailbox_time_zone: Option<String>,
    /// Outlook's "Shorten duration for all events", applied to meetings made from the grid.
    pub shorten_events: chatsvc::outlook_cloud_settings::ShortenEvents,
    /// Outlook category name to color preset, from the mailbox's master categories.
    pub category_presets: HashMap<String, u8>,
    /// Events with a change of Show as, reminder or categories on its way to Outlook: one at a
    /// time per event, so answers cannot cross.
    pub calendar_changes_in_flight: HashSet<String>,
    /// How many of those changes have ended, per event: details asked for before are older.
    calendar_changes_ended: HashMap<String, u64>,
    /// A mailbox setting (work hours, shorten events, categories) failed to load; read them again once online.
    mailbox_settings_failed: bool,
    /// Bumped when the hour grid should align to local «now» (open / Today / day-week span).
    pub calendar_scroll_to_now: u64,
    _requests: Subscription,
}

impl EventEmitter<OpenEventCard> for CalendarState {}

/// The calendar that belongs to `app`. The first call makes it.
pub fn calendar(app: &Entity<AppState>, cx: &mut App) -> Entity<CalendarState> {
    let existing = app.read(cx).calendar.clone();
    if let Some(calendar) = existing.and_then(|calendar| calendar.downcast().ok()) {
        return calendar;
    }
    let calendar = cx.new(|cx| CalendarState::new(app, cx));
    let slot = calendar.clone().into_any();
    app.update(cx, |state, _| {
        state.calendar = Some(slot);
        if state.mode.demo {
            state.outlook_categories = week::demo_outlook_categories();
        }
    });
    calendar
}

impl CalendarState {
    pub fn app(&self) -> Option<Entity<AppState>> {
        self.app.upgrade()
    }

    pub fn is_read_only(&self) -> bool {
        self.mode.read_only
    }

    fn new(app: &Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let requests = cx.subscribe(app, |this, _, event: &AppEvent, cx| match event {
            AppEvent::EngineReady => this.on_session(cx),
            AppEvent::PersonalSessionChanged => this.run_pending_calendar_load(cx),
            AppEvent::Calendar(request) => this.on_request(*request, cx),
            AppEvent::ShowCalendar { calendar_id, shown } => {
                this.show_other_outlook_calendar(calendar_id, *shown, cx)
            }
            _ => {}
        });
        let state = app.read(cx);
        let (store, account, mode) = (state.store.clone(), state.account.clone(), state.mode);
        let has_session = state.engine.is_some();
        let calendar_prefs = load_calendar_prefs(&store);
        let mut calendar = CalendarState {
            app: app.downgrade(),
            store,
            account,
            diagnostics: state.diagnostics.clone(),
            mode,
            calendar_event_peek_request: None,
            google_connect_pending: None,
            google_connect_generation: 0,
            rsvp_send_response: true,
            replies_started: 0,
            pending_replies: HashMap::new(),
            deletes_started: 0,
            deletes_under_way: Vec::new(),
            calendar_week: CalendarWeek::with_span(calendar_prefs.initial_span()),
            cache_writer: Default::default(),
            people_calendars: PeopleCalendars::default(),
            calendar_prefs,
            calendar_mini_month: None,
            calendar_expanded_groups: Vec::new(),
            mailbox_time_zone: None,
            shorten_events: Default::default(),
            category_presets: if mode.demo {
                crate::week::demo_category_presets()
            } else {
                HashMap::new()
            },
            calendar_changes_in_flight: HashSet::new(),
            calendar_changes_ended: HashMap::new(),
            mailbox_settings_failed: false,
            calendar_scroll_to_now: 0,
            _requests: requests,
        };
        if has_session {
            calendar.on_session(cx);
        }
        calendar
    }

    /// A load may have waited for the session, and the mailbox settings need it.
    fn on_session(&mut self, cx: &mut Context<Self>) {
        self.run_pending_calendar_load(cx);
        self.load_mailbox_settings(cx);
    }

    fn on_request(&mut self, request: CalendarRequest, cx: &mut Context<Self>) {
        match request {
            CalendarRequest::CameOnline => {
                if std::mem::take(&mut self.mailbox_settings_failed) {
                    self.load_mailbox_settings(cx);
                }
            }
            CalendarRequest::AgendaPolled => {
                self.drop_deleted_events(cx);
                self.refresh_visible_calendar(cx);
            }
            CalendarRequest::Refresh => self.reload_opened_range(cx),
            CalendarRequest::WeekStart => self.reanchor_calendar(&self.calendar_dates(), cx),
            CalendarRequest::Open => self.open_calendar(cx),
            CalendarRequest::Close => self.close_calendar(),
            CalendarRequest::DropPeekTarget => self.calendar_week.drop_peek_target(),
        }
    }

    fn load_mailbox_settings(&mut self, cx: &mut Context<Self>) {
        self.load_work_hours(cx);
        self.load_shorten_events(cx);
        self.load_categories(cx);
    }

    /// Reads the agenda and the visible range again.
    pub fn refresh_calendar(&mut self, cx: &mut Context<Self>) {
        self.update_app(cx, |state, cx| state.refresh_agenda(cx));
        self.reload_opened_range(cx);
    }

    pub fn join_calendar_meeting(
        &mut self,
        join_url: Option<&str>,
        subject: &str,
        cx: &mut Context<Self>,
    ) {
        self.update_app(cx, |state, cx| {
            state.join_calendar_meeting(join_url, subject, cx)
        });
    }

    pub fn open_meeting_chat(&mut self, thread_id: Option<&str>, cx: &mut Context<Self>) {
        self.update_app(cx, |state, cx| state.open_meeting_chat(thread_id, cx));
    }

    fn reload_opened_range(&mut self, cx: &mut Context<Self>) {
        if self.calendar_week.start.is_some() {
            self.load_calendar_week(cx);
        }
    }

    fn update_app(
        &self,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut AppState, &mut Context<AppState>),
    ) {
        if let Some(app) = self.app.upgrade() {
            app.update(cx, update);
        }
    }

    fn raise_notice(&self, text: String, cx: &mut Context<Self>) {
        self.update_app(cx, |state, cx| state.raise_notice(text, None, cx));
    }

    fn engine(&self, cx: &App) -> Option<Arc<Engine>> {
        self.app.upgrade()?.read(cx).engine.clone()
    }

    fn personal_session(&self, cx: &App) -> Option<session::Session> {
        self.app.upgrade()?.read(cx).personal_session.clone()
    }

    /// Demo events have no server to write to.
    fn launcher(&self, cx: &App) -> Option<Arc<CallLauncher>> {
        if self.mode.demo {
            return None;
        }
        self.app.upgrade()?.read(cx).call_launcher.clone()
    }

    fn available(&self, cx: &App) -> bool {
        self.app
            .upgrade()
            .is_some_and(|app| app.read(cx).calendar_available())
    }

    /// The event of this id: from the agenda, else from the grid.
    fn event(&self, event_key: &str, cx: &App) -> Option<CalendarEvent> {
        let in_agenda = self.app.upgrade().and_then(|app| {
            app.read(cx)
                .calendar_events
                .iter()
                .find(|event| event.object_id == event_key)
                .cloned()
        });
        in_agenda.or_else(|| {
            self.calendar_week
                .events
                .iter()
                .find(|event| event.object_id == event_key)
                .cloned()
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::TestAppContext;
    use store::Store;

    use crate::app_state::Mode;
    use crate::calendar;
    use crate::test_support::calendar_with;

    fn demo_calendar(
        cx: &mut TestAppContext,
    ) -> (
        gpui_kit::Entity<crate::app_state::AppState>,
        gpui_kit::Entity<crate::CalendarState>,
    ) {
        cx.update(gpui_kit::init);
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        calendar_with(Arc::new(Store::open_in_memory().unwrap()), mode, cx)
    }

    #[gpui_kit::test]
    fn another_preference_does_not_keep_an_unsaved_show_this_only(cx: &mut TestAppContext) {
        use crate::call::calendar_prefs::load_calendar_prefs;
        let (_app, calendar) = demo_calendar(cx);
        calendar.update(cx, |state, cx| {
            state.show_only_person_calendar("demo-mara", cx);
            // The demo has no account that answers, so the choice stays on its way.
            state.update_calendar_behaviour(|prefs| prefs.merge_people = true, cx);
            assert!(state.calendar_prefs.own_hidden);
            let kept = load_calendar_prefs(&state.store);
            assert!(kept.merge_people && !kept.own_hidden);
            // Saved: from now on it counts for the next start too.
            assert!(!state.people_calendars.only_ended(1, false));
            state.save_prefs();
            assert!(load_calendar_prefs(&state.store).own_hidden);
            // The X hides them for good.
            state.show_own_calendars(cx);
            state.hide_own_calendars(cx);
            assert!(load_calendar_prefs(&state.store).own_hidden);
        });
    }

    #[gpui_kit::test]
    fn an_org_keeps_one_calendar(cx: &mut TestAppContext) {
        let (app, first) = demo_calendar(cx);
        let second = cx.update(|cx| calendar(&app, cx));
        assert_eq!(first.entity_id(), second.entity_id());
    }

    #[gpui_kit::test]
    fn a_closed_org_frees_its_calendar(cx: &mut TestAppContext) {
        let (app, calendar) = demo_calendar(cx);
        let (weak_app, weak_calendar) = (app.downgrade(), calendar.downgrade());
        cx.update(|_| drop((app, calendar)));
        cx.run_until_parked();
        assert!(weak_app.upgrade().is_none());
        assert!(weak_calendar.upgrade().is_none());
    }

    #[gpui_kit::test]
    fn the_app_state_opens_refreshes_and_closes_the_calendar(cx: &mut TestAppContext) {
        let (app, calendar) = demo_calendar(cx);
        app.update(cx, |state, cx| state.open_calendar(cx));
        cx.run_until_parked();
        assert!(calendar.read_with(cx, |state, _| state.calendar_week.visible));

        calendar.update(cx, |state, _| state.calendar_week.events.clear());
        app.update(cx, |state, cx| state.refresh_calendar(cx));
        cx.run_until_parked();
        assert!(calendar.read_with(cx, |state, _| !state.calendar_week.events.is_empty()));

        app.update(cx, |state, cx| state.close_calendar(cx));
        cx.run_until_parked();
        assert!(calendar.read_with(cx, |state, _| !state.calendar_week.visible));
    }
}
