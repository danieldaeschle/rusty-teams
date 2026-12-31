use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use chatsvc::{CalendarEvent, ResponseType};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use gpui_kit::Context;

use super::calendar::GridEvents;
use super::outlook_reminders::{OutlookReminders, ReminderWrite, WATCH_BEFORE_LEAD_MINUTES};
use crate::app_state::{AppEvent, AppState};
use crate::backend::LiveState;
use crate::data::FolderKind;

/// Counts across the accounts: one card belongs to one reminder.
static NEXT_TOAST_ID: AtomicU64 = AtomicU64::new(1);

pub const LEAD_MINUTES: i64 = 5;
pub const GRACE_MINUTES: i64 = 5;
const CHECK_EVERY_SECONDS: i64 = 1;
/// Outside every reminder window; also catches calendar edits that did not call `recheck`.
const IDLE_CHECK_SECONDS: i64 = 60;
const LIVE_POLL_SECONDS: i64 = 30;
const DISCOVERY_BATCH: usize = 6;
// Recover starts missed during a realtime gap, even after an idle read.
const REDISCOVER_AFTER: Duration = Duration::minutes(3);
// While live, Teams pushes a start; every gap starts the discovery over (`rediscover_meetings`).
const REDISCOVER_WHILE_LIVE: Duration = Duration::minutes(30);

fn in_banner_window(event: &CalendarEvent, now: DateTime<Utc>) -> bool {
    is_eligible(event)
        && now >= event.start - Duration::minutes(15)
        && now <= event.end + Duration::minutes(5)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReminderPhase {
    Soon,
    Started,
    Live,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingToast {
    pub id: u64,
    pub event_key: String,
    pub event_id: String,
    pub phase: ReminderPhase,
    /// As in the calendar, so empty for an untitled event. Show `shown_subject` instead.
    pub subject: String,
    pub start: DateTime<Utc>,
    pub join_url: String,
}

impl MeetingToast {
    pub fn shown_subject(&self) -> String {
        if self.subject.trim().is_empty() {
            app_base::ui_locale::tr("calendar.peek.no_title")
        } else {
            self.subject.clone()
        }
    }
}

fn event_key(event: &CalendarEvent) -> String {
    format!("{}@{}", event.object_id, event.start.timestamp())
}

/// Whether the meeting behind an `event_key` can still be in a reminder phase.
fn may_still_remind(key: &str, now: DateTime<Utc>) -> bool {
    key.rsplit_once('@')
        .and_then(|(_, start)| start.parse().ok())
        .and_then(|start| DateTime::from_timestamp(start, 0))
        .is_some_and(|start| now < start + Duration::minutes(GRACE_MINUTES))
}

pub(super) fn is_eligible(event: &CalendarEvent) -> bool {
    event.online
        && !event.cancelled
        && !event.all_day
        && event.join_url.is_some()
        && event.response != ResponseType::Declined
}

pub fn phase_at(event: &CalendarEvent, now: DateTime<Utc>, live: bool) -> Option<ReminderPhase> {
    if !is_eligible(event) {
        return None;
    }
    let opens = event.start - Duration::minutes(LEAD_MINUTES);
    let started_until = event
        .end
        .min(event.start + Duration::minutes(GRACE_MINUTES));
    if live && now >= opens && now < started_until {
        return Some(ReminderPhase::Live);
    }
    if now >= opens && now < event.start {
        return Some(ReminderPhase::Soon);
    }
    (now >= event.start && now < started_until).then_some(ReminderPhase::Started)
}

/// From the Outlook watch (a minute before the toast opens) to the end of the Started phase.
fn reminder_window(event: &CalendarEvent) -> (DateTime<Utc>, DateTime<Utc>) {
    let opens = event.start - Duration::minutes(LEAD_MINUTES + WATCH_BEFORE_LEAD_MINUTES);
    let started_until = event
        .end
        .min(event.start + Duration::minutes(GRACE_MINUTES));
    (opens, started_until.max(event.start))
}

/// Every second while a meeting is inside its reminder window, like before; otherwise
/// when the next window opens, at most [`IDLE_CHECK_SECONDS`] away.
pub fn next_check_after(events: &[&CalendarEvent], now: DateTime<Utc>) -> DateTime<Utc> {
    let mut next = now + Duration::seconds(IDLE_CHECK_SECONDS);
    for event in events.iter().filter(|event| is_eligible(event)) {
        let (opens, closes) = reminder_window(event);
        if now >= opens && now < closes {
            return now + Duration::seconds(CHECK_EVERY_SECONDS);
        }
        if opens > now {
            next = next.min(opens);
        }
    }
    next
}

fn is_live(event: &CalendarEvent, live_threads: &HashSet<String>) -> bool {
    event
        .thread_id
        .as_ref()
        .is_some_and(|thread_id| live_threads.contains(thread_id))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReminderUpdate {
    pub changed: bool,
    pub chime: bool,
}

pub fn subtitle(toast: &MeetingToast, now: DateTime<Utc>, offset: FixedOffset) -> String {
    let clock = app_base::format::clock_label(&toast.start.with_timezone(&offset));
    match toast.phase {
        ReminderPhase::Started => app_base::ui_locale::tr_with(
            "calls.model.reminder_started",
            &[("clock", clock.as_str())],
        ),
        ReminderPhase::Live => {
            app_base::ui_locale::tr_with("calls.model.reminder_live", &[("clock", clock.as_str())])
        }
        ReminderPhase::Soon => {
            let minutes = ((toast.start - now).num_seconds().max(0) + 59) / 60;
            match minutes {
                0 => app_base::ui_locale::tr_with(
                    "calls.model.reminder_now",
                    &[("clock", clock.as_str())],
                ),
                minutes => app_base::ui_locale::tr_with(
                    "calls.model.reminder_soon",
                    &[
                        ("clock", clock.as_str()),
                        ("minutes", minutes.to_string().as_str()),
                    ],
                ),
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct MeetingToasts {
    entries: Vec<MeetingToast>,
    fired: HashSet<(String, ReminderPhase)>,
    snoozed: HashSet<String>,
    dismissed: HashMap<String, ReminderPhase>,
    chimed: HashSet<String>,
    next_check: Option<DateTime<Utc>>,
    last_live_poll: Option<DateTime<Utc>>,
    discovery_due: HashMap<String, DateTime<Utc>>,
    outlook: OutlookReminders,
}

impl MeetingToasts {
    pub fn entries(&self) -> &[MeetingToast] {
        &self.entries
    }

    pub fn get(&self, id: u64) -> Option<&MeetingToast> {
        self.entries.iter().find(|toast| toast.id == id)
    }

    pub fn latest(&self) -> Option<&MeetingToast> {
        self.entries.last()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn outlook_mut(&mut self) -> &mut OutlookReminders {
        &mut self.outlook
    }

    /// Closing a reminder keeps the meeting quiet until someone joins it, then the live toast still comes, like Teams.
    pub fn dismiss(&mut self, id: u64) -> Option<MeetingToast> {
        let index = self.entries.iter().position(|toast| toast.id == id)?;
        let toast = self.entries.remove(index);
        self.dismissed.insert(toast.event_key.clone(), toast.phase);
        Some(toast)
    }

    pub fn dismiss_for_good(&mut self, id: u64) -> Option<MeetingToast> {
        let toast = self.dismiss(id)?;
        self.dismissed
            .insert(toast.event_key.clone(), ReminderPhase::Live);
        Some(toast)
    }

    fn blocked(&self, key: &str, phase: ReminderPhase) -> bool {
        self.dismissed.get(key).is_some_and(|dismissed_at| {
            *dismissed_at == ReminderPhase::Live || phase != ReminderPhase::Live
        })
    }

    pub fn snooze(&mut self, id: u64) -> Option<MeetingToast> {
        let index = self.entries.iter().position(|toast| toast.id == id)?;
        let toast = self.entries.remove(index);
        self.snoozed.insert(toast.event_key.clone());
        Some(toast)
    }

    pub fn clear(&mut self) -> bool {
        let had_any = !self.entries.is_empty();
        self.entries.clear();
        had_any
    }

    pub fn is_due_for_check(&self, now: DateTime<Utc>) -> bool {
        self.next_check.is_none_or(|next| now >= next)
    }

    /// When the next check is due; `None` means now.
    pub fn next_check(&self) -> Option<DateTime<Utc>> {
        self.next_check
    }

    /// The calendar changed: check on the next tick instead of at the planned time.
    pub fn recheck(&mut self) {
        self.next_check = None;
    }

    pub fn live_candidates(
        &mut self,
        events: &[&CalendarEvent],
        now: DateTime<Utc>,
        channels: impl Iterator<Item = String>,
    ) -> Vec<String> {
        let due = self
            .last_live_poll
            .is_none_or(|last| now - last >= Duration::seconds(LIVE_POLL_SECONDS));
        if !due {
            return Vec::new();
        }
        let candidates: Vec<String> = events
            .iter()
            .filter(|event| in_banner_window(event, now))
            .filter_map(|event| event.thread_id.clone())
            .chain(channels)
            .collect();
        self.last_live_poll = Some(now);
        candidates
    }

    pub fn update(
        &mut self,
        events: &[&CalendarEvent],
        live_threads: &HashSet<String>,
        now: DateTime<Utc>,
        show: bool,
    ) -> ReminderUpdate {
        self.next_check = Some(next_check_after(events, now));
        let before = self.entries.clone();
        let outlook = &self.outlook;
        self.entries.retain(|toast| {
            events.iter().any(|event| {
                let phase = phase_at(event, now, is_live(event, live_threads));
                event_key(event) == toast.event_key
                    && phase.is_some()
                    && (phase == Some(ReminderPhase::Live) || outlook.allows(event, now))
            })
        });
        let keys: HashSet<String> = events.iter().map(|event| event_key(event)).collect();
        // A toast gone with its event can come back with it.
        self.fired.retain(|(key, _)| keys.contains(key));
        // A meeting missing from one list (a calendar that did not load) keeps the user's
        // close, snooze and chime until it can no longer remind.
        let kept = |key: &String| keys.contains(key) || may_still_remind(key, now);
        self.snoozed.retain(kept);
        self.dismissed.retain(|key, _| kept(key));
        self.chimed.retain(kept);
        let mut chime = false;
        for &event in events {
            let Some(phase) = phase_at(event, now, is_live(event, live_threads)) else {
                continue;
            };
            let key = event_key(event);
            if self.blocked(&key, phase) {
                continue;
            }
            if phase != ReminderPhase::Live && !self.outlook.allows(event, now) {
                self.fired.retain(|(fired_key, _)| *fired_key != key);
                continue;
            }
            let chime_due = phase != ReminderPhase::Soon && !self.chimed.contains(&key);
            if let Some(existing) = self.entries.iter_mut().find(|toast| toast.event_key == key) {
                existing.phase = phase;
                if chime_due {
                    self.chimed.insert(key);
                    chime |= show;
                }
                continue;
            }
            if self.snoozed.contains(&key) {
                if phase == ReminderPhase::Soon {
                    continue;
                }
                self.snoozed.remove(&key);
            } else if self.fired.contains(&(key.clone(), phase)) {
                continue;
            }
            self.fired.insert((key.clone(), phase));
            if !show {
                self.chimed.insert(key);
                continue;
            }
            let Some(join_url) = event.join_url.clone() else {
                continue;
            };
            if chime_due {
                self.chimed.insert(key.clone());
                chime = true;
            }
            self.entries.push(MeetingToast {
                id: NEXT_TOAST_ID.fetch_add(1, Ordering::Relaxed),
                event_key: key,
                event_id: event.object_id.clone(),
                phase,
                subject: event.subject.clone(),
                start: event.start,
                join_url,
            });
        }
        ReminderUpdate {
            changed: self.entries != before,
            chime,
        }
    }
}

fn reminder_source_events<'a>(
    calendar_events: &'a [CalendarEvent],
    grid: &'a GridEvents,
) -> Vec<&'a CalendarEvent> {
    let mut events: Vec<&CalendarEvent> = calendar_events.iter().collect();
    if grid.from_cache {
        return events;
    }
    let mut known: HashSet<&str> = events
        .iter()
        .map(|event| event.object_id.as_str())
        .collect();
    for event in &grid.events {
        // Group and shared calendars hold other people's meetings: no toast for those.
        if event.source == chatsvc::CalendarSource::OutlookOther {
            continue;
        }
        if known.insert(event.object_id.as_str()) {
            events.push(event);
        }
    }
    events
}

impl AppState {
    pub fn next_live_check(&self) -> Option<DateTime<Utc>> {
        let poll = self.meeting_toasts.last_live_poll? + Duration::seconds(LIVE_POLL_SECONDS);
        Some(
            self.live_meetings
                .values()
                .filter_map(|meeting| DateTime::from_timestamp(meeting.expiration?, 0))
                .fold(poll, std::cmp::min),
        )
    }

    #[cfg(test)]
    pub(super) fn live_channels(&mut self) -> Vec<String> {
        self.live_channels_at(Utc::now())
    }

    pub(super) fn live_channels_at(&mut self, now: DateTime<Utc>) -> Vec<String> {
        let folder_channels: HashSet<_> = self
            .directory
            .folders
            .iter()
            .filter(|folder| matches!(folder.kind, FolderKind::Favorites | FolderKind::UserCreated))
            .flat_map(|folder| &folder.conversation_ids)
            .collect();
        let mut channels = Vec::new();
        let mut eligible = HashSet::new();
        let mut pending = Vec::new();
        let due = &mut self.meeting_toasts.discovery_due;
        for team in &self.sidebar.teams {
            for channel in &team.channels {
                let id = &channel.id;
                if self.live_meetings.contains_key(id)
                    || self.directory.pinned_channels.contains(id)
                {
                    channels.push(id.clone());
                } else if folder_channels.contains(id)
                    || (!team.hidden && crate::sidebar_model::channel_shown(team, id))
                    || (team.hidden && crate::sidebar_model::channel_hoisted(team, id))
                {
                    let deadline = due.get(id).copied();
                    if eligible.insert(id) && deadline.is_none_or(|time| time <= now) {
                        pending.push((deadline, id));
                    }
                }
            }
        }
        // Lost pushes are reported once after a connect, and the connection stays up.
        let again = if matches!(self.live, LiveState::Live | LiveState::MessageLoss) {
            REDISCOVER_WHILE_LIVE
        } else {
            REDISCOVER_AFTER
        };
        due.retain(|id, _| eligible.contains(id));
        // Unseen channels first, then oldest deadline. Repeated failures at
        // the top of the sidebar must not consume every batch.
        pending.sort_by_key(|(deadline, _)| *deadline);
        for (_, id) in pending.into_iter().take(DISCOVERY_BATCH) {
            due.insert(id.clone(), now + again);
            channels.push(id.clone());
        }
        channels
    }

    /// Without live updates nothing tells of a new meeting: channels wait no longer than then.
    pub(crate) fn rediscover_sooner(&mut self, now: DateTime<Utc>) {
        for due in self.meeting_toasts.discovery_due.values_mut() {
            *due = (*due).min(now + REDISCOVER_AFTER);
        }
    }

    /// Pushes may have been missed: every channel is asked again.
    pub(crate) fn rediscover_meetings(&mut self) {
        self.meeting_toasts.discovery_due.clear();
    }

    pub(super) fn retry_live_discovery(&mut self, thread: &str) {
        if let Some(deadline) = self.meeting_toasts.discovery_due.get_mut(thread) {
            let poll = self.meeting_toasts.last_live_poll.unwrap_or_else(Utc::now);
            *deadline = (*deadline).min(poll + Duration::seconds(LIVE_POLL_SECONDS));
        }
    }

    pub fn tick_live_meetings(&mut self, now: DateTime<Utc>, cx: &mut Context<Self>) {
        let before = self.live_meetings.len();
        self.live_meetings
            .retain(|_, meeting| meeting.is_running(now.timestamp()));
        if before != self.live_meetings.len() {
            cx.emit(AppEvent::LiveMeeting);
            cx.notify();
        }
        if self
            .meeting_toasts
            .last_live_poll
            .is_some_and(|last| now - last < Duration::seconds(LIVE_POLL_SECONDS))
        {
            return;
        }
        let channels = if self.shown
            && !self.mode.read_only
            && !self.mode.demo
            && self.call_launcher.is_some()
        {
            self.live_channels_at(now)
        } else {
            Vec::new()
        };
        let events = reminder_source_events(&self.calendar_events, &self.grid_events);
        for thread in self
            .meeting_toasts
            .live_candidates(&events, now, channels.into_iter())
        {
            self.fetch_live_meeting(&thread, cx);
        }
    }

    /// An active call can be restored even when its discovery details expire.
    pub fn meeting_banner(&self) -> Option<(Option<&calling::meeting::LiveMeeting>, String)> {
        if !self.shown || self.call_elsewhere || self.mode.read_only || self.prejoin.is_some() {
            return None;
        }
        if let Some(call) = &self.call {
            if !call.model.is_live() || call.model.lobby {
                return None;
            }
            if call.model.kind != super::CallKind::Meeting {
                return Some((None, call.model.title.clone()));
            }
            let target = call.meeting_target.as_ref()?;
            let meeting = self.running_meeting(&target.thread_id).filter(|meeting| {
                target.message_id.as_deref().unwrap_or("0")
                    == meeting.message_id.as_deref().unwrap_or("0")
            });
            return Some((
                meeting,
                meeting
                    .and_then(|live| live.subject.clone())
                    .unwrap_or_else(|| call.model.title.clone()),
            ));
        }
        if self.live_meetings.is_empty() {
            return None;
        }
        // Meet now in a channel doesn't require a calendar invitation.
        let selected = self
            .selection
            .as_ref()
            .map(|selection| selection.conversation_id());
        let channel = self
            .sidebar
            .teams
            .iter()
            .flat_map(|team| &team.channels)
            .filter_map(|channel| Some((self.running_meeting(&channel.id)?, channel)))
            .max_by_key(|(meeting, _)| {
                (
                    Some(meeting.thread_id.as_str()) == selected,
                    meeting.started_at,
                )
            });
        if let Some((meeting, channel)) = channel {
            return Some((
                Some(meeting),
                meeting
                    .subject
                    .clone()
                    .unwrap_or_else(|| channel.name.clone()),
            ));
        }
        let now = Utc::now();
        reminder_source_events(&self.calendar_events, &self.grid_events)
            .into_iter()
            .filter(|event| in_banner_window(event, now))
            .filter_map(|event| {
                let meeting = self.running_meeting(event.thread_id.as_deref()?)?;
                // Concurrent channel meetings share a thread, but not a post.
                let anchor = match teams_core::parse_meeting_link(event.join_url.as_deref()?) {
                    Some(teams_core::MeetingLink::Thread(target)) => {
                        if target.thread_id != meeting.thread_id {
                            return None;
                        }
                        target.message_id
                    }
                    _ => None,
                };
                (anchor.as_deref().unwrap_or("0") == meeting.message_id.as_deref().unwrap_or("0"))
                    .then_some((meeting, event))
            })
            .max_by_key(|(_, event)| event.start)
            .map(|(meeting, event)| {
                (
                    Some(meeting),
                    if event.subject.trim().is_empty() {
                        app_base::ui_locale::tr("calendar.peek.no_title")
                    } else {
                        event.subject.clone()
                    },
                )
            })
    }

    pub fn tick_meeting_reminders(&mut self, show: bool, cx: &mut Context<Self>) {
        let now = Utc::now();
        self.poll_outlook_reminders(now, cx);
        let in_call = self.call.is_some();
        let show = show && !in_call && !self.mode.read_only;
        let events = reminder_source_events(&self.calendar_events, &self.grid_events);
        let live_threads: HashSet<String> = events
            .iter()
            .filter_map(|event| event.thread_id.clone())
            .filter(|thread_id| self.running_meeting(thread_id).is_some())
            .collect();
        let update = self
            .meeting_toasts
            .update(&events, &live_threads, now, show);
        if (in_call && self.meeting_toasts.clear()) || update.changed {
            cx.emit(AppEvent::MeetingReminder);
            cx.notify();
        }
        if update.chime {
            cx.emit(AppEvent::MeetingChime);
        }
    }

    pub fn join_meeting_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(toast) = self.meeting_toasts.dismiss_for_good(id) else {
            return;
        };
        cx.emit(AppEvent::MeetingReminder);
        self.join_event_meeting(&toast.join_url, &toast.subject, cx);
    }

    pub fn join_latest_meeting_toast(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.meeting_toasts.latest().map(|toast| toast.id) {
            self.join_meeting_toast(id, cx);
        }
    }

    /// The reminder stays, so that the user can still join from it.
    pub fn open_chat_of_latest_reminder(&mut self, cx: &mut Context<Self>) {
        let Some(toast) = self.meeting_toasts.latest() else {
            return;
        };
        let thread_id = self
            .calendar_event(&toast.event_id)
            .and_then(|event| event.thread_id.clone())
            // An unknown chat raises the notice that there is none.
            .unwrap_or_default();
        self.open_meeting_chat(Some(&thread_id), cx);
    }

    pub fn snooze_meeting_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(toast) = self.meeting_toasts.snooze(id) {
            if self.outlook_reminder_event(&toast.event_id) {
                self.write_outlook_reminder(toast.event_id, ReminderWrite::Snooze(toast.start));
            }
            cx.emit(AppEvent::MeetingReminder);
            cx.notify();
        }
    }

    pub fn dismiss_meeting_toast(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(toast) = self.meeting_toasts.dismiss(id) {
            if self.outlook_reminder_event(&toast.event_id) {
                self.write_outlook_reminder(toast.event_id, ReminderWrite::Dismiss);
            }
            cx.emit(AppEvent::MeetingReminder);
            cx.notify();
        }
    }

    fn calendar_event(&self, event_id: &str) -> Option<&CalendarEvent> {
        self.calendar_events
            .iter()
            .chain(self.grid_events.events.iter())
            .find(|event| event.object_id == event_id)
    }

    fn outlook_reminder_event(&self, event_id: &str) -> bool {
        self.calendar_event(event_id)
            .is_some_and(|event| event.source == chatsvc::CalendarSource::Outlook)
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn at(hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 13, hour, minute, second)
            .unwrap()
    }

    fn event(id: &str) -> CalendarEvent {
        CalendarEvent {
            object_id: id.into(),
            subject: format!("Meeting {id}"),
            start: at(9, 0, 0),
            end: at(9, 30, 0),
            all_day: false,
            cancelled: false,
            online: true,
            join_url: Some("https://teams.microsoft.com/l/meetup-join/x".into()),
            thread_id: None,
            organizer_name: Some("Mara".into()),
            organizer_address: None,
            ical_uid: None,
            show_as: Default::default(),
            dial_in: None,
            response: ResponseType::Accepted,
            ..Default::default()
        }
    }

    fn refs(events: &[CalendarEvent]) -> Vec<&CalendarEvent> {
        events.iter().collect()
    }

    fn tick(
        toasts: &mut MeetingToasts,
        events: &[CalendarEvent],
        now: DateTime<Utc>,
        show: bool,
    ) -> ReminderUpdate {
        toasts.update(&refs(events), &HashSet::new(), now, show)
    }

    fn tick_live(
        toasts: &mut MeetingToasts,
        events: &[CalendarEvent],
        now: DateTime<Utc>,
    ) -> ReminderUpdate {
        let live_threads = HashSet::from(["thread".to_owned()]);
        toasts.update(&refs(events), &live_threads, now, true)
    }

    fn live_event(id: &str) -> CalendarEvent {
        CalendarEvent {
            thread_id: Some("thread".into()),
            ..event(id)
        }
    }

    fn with_channels(count: usize) -> AppState {
        let store = store::Store::open_in_memory().unwrap();
        let mut state = AppState::new(store.into(), Default::default());
        state.sidebar.teams.push(store::SidebarTeam {
            access: Default::default(),
            team: store::TeamRecord {
                id: "team".into(),
                name: "Design".into(),
            },
            channels: (0..count)
                .map(|index| store::ChannelRecord {
                    id: format!("c{index}"),
                    team_id: "team".into(),
                    name: format!("Channel {index}"),
                    membership_type: None,
                    last_message_at: None,
                    unread: false,
                })
                .collect(),
            hidden: false,
            rights: Default::default(),
            hidden_channel_ids: vec![],
            threaded_channel_ids: Vec::new(),
            notifications: Default::default(),
            mentions: Default::default(),
        });
        state
    }

    #[gpui_kit::test]
    fn the_chat_opens_from_the_latest_reminder_which_stays(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;

        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let mode = crate::app_state::Mode {
            demo: true,
            ..Default::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        app.update(cx, |state, cx| {
            state.selection = None;
            state.open_chat_of_latest_reminder(cx);
            assert!(state.selection.is_none() && state.notice.is_none());

            let now = Utc::now();
            let event = |id: &str, thread_id: Option<&str>| CalendarEvent {
                object_id: id.into(),
                subject: id.into(),
                start: now + Duration::minutes(2),
                end: now + Duration::minutes(32),
                online: true,
                join_url: Some("https://example.test/join".into()),
                thread_id: thread_id.map(String::from),
                response: ResponseType::Accepted,
                ..Default::default()
            };
            let chat = "demo-chat-meeting-standup";
            for (id, thread_id) in [("with chat", Some(chat)), ("without chat", None)] {
                state.calendar_events = vec![event(id, thread_id)];
                let events = [&state.calendar_events[0]];
                (state.meeting_toasts).update(&events, &Default::default(), now, true);
                state.open_chat_of_latest_reminder(cx);
                let open = state.selection.as_ref().map(|open| open.conversation_id());
                assert_eq!(open, Some(chat), "{id}");
                assert_eq!(state.notice.is_some(), thread_id.is_none(), "{id}");
                assert!(!state.meeting_toasts.is_empty(), "{id}");
            }
        });
    }

    #[test]
    fn failed_reads_cannot_starve_later_channels_or_overdue_rescans() {
        let mut state = with_channels(12);
        let now = at(9, 0, 0);
        let first = state.live_channels_at(now);
        assert_eq!(first, ["c0", "c1", "c2", "c3", "c4", "c5"]);
        state.meeting_toasts.last_live_poll = Some(now);
        for id in &first {
            state.retry_live_discovery(id);
        }
        let second = state.live_channels_at(at(9, 0, 30));
        assert_eq!(second, ["c6", "c7", "c8", "c9", "c10", "c11"]);
        assert_eq!(state.live_channels_at(at(9, 1, 0)), first);
        assert!(state.live_channels_at(at(9, 1, 30)).is_empty());

        // No thread updates during the gap. Both batches are now overdue.
        assert_eq!(state.live_channels_at(at(9, 10, 0)), second);
        assert_eq!(state.live_channels_at(at(9, 10, 30)), first);
    }

    #[test]
    fn channels_wait_no_longer_once_the_live_updates_stop() {
        let mut state = with_channels(2);
        state.live = LiveState::Live;
        let now = at(9, 0, 0);
        assert_eq!(state.live_channels_at(now).len(), 2);
        assert!(state.live_channels_at(now + REDISCOVER_AFTER).is_empty());
        state.live = LiveState::Reconnecting;
        state.rediscover_sooner(now);
        assert_eq!(state.live_channels_at(now + REDISCOVER_AFTER).len(), 2);
    }

    #[test]
    fn hidden_team_channels_in_chat_folders_share_the_discovery_budget() {
        let mut state = with_channels(9);
        state.sidebar.teams[0].hidden = true;
        state.sidebar.teams[0].hidden_channel_ids.push("c0".into());
        for (kind, ids) in [
            (FolderKind::Favorites, vec!["c0"]),
            (
                FolderKind::UserCreated,
                vec!["c1", "c2", "c3", "c4", "c5", "c6"],
            ),
            (FolderKind::Recent, vec!["c7"]),
        ] {
            state.directory.folders.push(crate::data::FolderInfo {
                id: ids[0].into(),
                name: ids[0].into(),
                kind,
                expanded: None,
                sort: teams_core::FolderSort::Custom,
                unread_only: false,
                conversation_ids: ids.into_iter().map(String::from).collect(),
                emoji: None,
            });
        }
        assert_eq!(
            state.live_channels_at(at(9, 0, 0)),
            ["c0", "c1", "c2", "c3", "c4", "c5"]
        );
        assert_eq!(state.live_channels_at(at(9, 0, 30)), ["c6"]);
    }

    #[test]
    fn the_phase_follows_the_clock_around_the_start() {
        let meeting = event("a");
        assert_eq!(phase_at(&meeting, at(8, 54, 59), false), None);
        assert_eq!(
            phase_at(&meeting, at(8, 55, 0), false),
            Some(ReminderPhase::Soon)
        );
        assert_eq!(
            phase_at(&meeting, at(8, 59, 59), false),
            Some(ReminderPhase::Soon)
        );
        assert_eq!(
            phase_at(&meeting, at(9, 0, 0), false),
            Some(ReminderPhase::Started)
        );
        assert_eq!(
            phase_at(&meeting, at(9, 4, 59), false),
            Some(ReminderPhase::Started)
        );
        assert_eq!(phase_at(&meeting, at(9, 5, 0), false), None);
    }

    #[test]
    fn a_short_meeting_stops_reminding_at_its_end() {
        let short = CalendarEvent {
            end: at(9, 3, 0),
            ..event("a")
        };
        assert_eq!(
            phase_at(&short, at(9, 2, 59), false),
            Some(ReminderPhase::Started)
        );
        assert_eq!(phase_at(&short, at(9, 3, 0), false), None);
    }

    #[test]
    fn declined_cancelled_all_day_and_offline_events_stay_quiet() {
        let declined = CalendarEvent {
            response: ResponseType::Declined,
            ..event("a")
        };
        let cancelled = CalendarEvent {
            cancelled: true,
            ..event("a")
        };
        let all_day = CalendarEvent {
            all_day: true,
            ..event("a")
        };
        let offline = CalendarEvent {
            online: false,
            ..event("a")
        };
        for quiet in [declined, cancelled, all_day, offline] {
            assert_eq!(phase_at(&quiet, at(8, 58, 0), false), None);
        }
    }

    #[test]
    fn each_phase_fires_once_per_meeting() {
        let events = [event("a")];
        let mut toasts = MeetingToasts::default();
        assert!(!tick(&mut toasts, &events, at(8, 54, 0), true).changed);
        assert!(tick(&mut toasts, &events, at(8, 55, 0), true).changed);
        assert_eq!(toasts.entries().len(), 1);
        let id = toasts.entries()[0].id;
        toasts.dismiss(id);
        assert!(!tick(&mut toasts, &events, at(8, 56, 0), true).changed);
        assert!(toasts.is_empty());
    }

    #[test]
    fn the_start_moves_an_open_toast_to_started_and_chimes() {
        let events = [event("a")];
        let mut toasts = MeetingToasts::default();
        assert!(!tick(&mut toasts, &events, at(8, 55, 0), true).chime);
        let id = toasts.entries()[0].id;
        let update = tick(&mut toasts, &events, at(9, 0, 0), true);
        assert!(update.changed && update.chime);
        assert_eq!(toasts.entries().len(), 1);
        assert_eq!(toasts.entries()[0].id, id);
        assert_eq!(toasts.entries()[0].phase, ReminderPhase::Started);
        assert!(!tick(&mut toasts, &events, at(9, 1, 0), true).chime);
    }

    #[test]
    fn a_toast_closed_with_the_corner_x_stays_gone_and_silent() {
        let events = [event("a")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 55, 0), true);
        let id = toasts.entries()[0].id;
        toasts.dismiss(id);
        let update = tick(&mut toasts, &events, at(9, 0, 0), true);
        assert!(!update.changed && !update.chime);
        assert!(toasts.is_empty());
    }

    #[test]
    fn a_closed_toast_stays_closed_when_its_meeting_misses_one_calendar_load() {
        let events = [event("a")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 55, 0), true);
        let id = toasts.entries()[0].id;
        toasts.dismiss(id);
        tick(&mut toasts, &[], at(8, 57, 0), true);
        let update = tick(&mut toasts, &events, at(8, 58, 0), true);
        assert!(!update.changed && !update.chime);
        let update = tick(&mut toasts, &events, at(9, 0, 0), true);
        assert!(!update.changed && !update.chime);
        assert!(toasts.is_empty());
    }

    #[test]
    fn a_toast_gone_with_one_calendar_load_comes_back_without_a_second_chime() {
        let events = [event("a")];
        let mut toasts = MeetingToasts::default();
        let started = tick(&mut toasts, &events, at(9, 0, 0), true);
        assert!(started.chime);
        let gap = tick(&mut toasts, &[], at(9, 1, 0), true);
        assert!(gap.changed && toasts.is_empty());
        let back = tick(&mut toasts, &events, at(9, 2, 0), true);
        assert!(back.changed && !back.chime);
        assert_eq!(toasts.entries()[0].phase, ReminderPhase::Started);
    }

    #[test]
    fn a_snoozed_toast_stays_snoozed_when_its_meeting_misses_one_calendar_load() {
        let events = [event("a")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 55, 0), true);
        let id = toasts.entries()[0].id;
        toasts.snooze(id);
        tick(&mut toasts, &[], at(8, 56, 0), true);
        let quiet = tick(&mut toasts, &events, at(8, 58, 0), true);
        assert!(!quiet.changed && !quiet.chime);
    }

    #[test]
    fn the_corner_x_only_closes_its_own_meeting() {
        let events = [event("a"), event("b")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 55, 0), true);
        let first = toasts.entries()[0].id;
        toasts.dismiss(first);
        let update = tick(&mut toasts, &events, at(9, 0, 0), true);
        assert!(update.chime);
        assert_eq!(toasts.entries().len(), 1);
        assert_eq!(toasts.entries()[0].subject, "Meeting b");
        assert_eq!(toasts.entries()[0].phase, ReminderPhase::Started);
    }

    #[test]
    fn a_snoozed_toast_comes_back_at_the_start_with_a_chime() {
        let events = [event("a")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 55, 0), true);
        let id = toasts.entries()[0].id;
        toasts.snooze(id);
        let quiet = tick(&mut toasts, &events, at(8, 58, 0), true);
        assert!(!quiet.changed && !quiet.chime);
        let update = tick(&mut toasts, &events, at(9, 0, 0), true);
        assert!(update.changed && update.chime);
        assert_eq!(toasts.entries()[0].phase, ReminderPhase::Started);
    }

    #[test]
    fn a_snoozed_toast_comes_back_live_before_the_start_with_a_chime() {
        let events = [live_event("a")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 55, 0), true);
        let id = toasts.entries()[0].id;
        toasts.snooze(id);
        let update = tick_live(&mut toasts, &events, at(8, 57, 0));
        assert!(update.changed && update.chime);
        assert_eq!(toasts.entries()[0].phase, ReminderPhase::Live);
    }

    #[test]
    fn started_then_live_chimes_once() {
        let events = [live_event("a")];
        let mut toasts = MeetingToasts::default();
        assert!(tick(&mut toasts, &events, at(9, 0, 0), true).chime);
        let update = tick_live(&mut toasts, &events, at(9, 1, 0));
        assert!(update.changed && !update.chime);
        assert_eq!(toasts.entries()[0].phase, ReminderPhase::Live);
        assert!(!tick(&mut toasts, &events, at(9, 2, 0), true).chime);
    }

    #[test]
    fn live_then_started_chimes_once() {
        let events = [live_event("a")];
        let mut toasts = MeetingToasts::default();
        assert!(tick_live(&mut toasts, &events, at(8, 58, 0)).chime);
        assert!(!tick_live(&mut toasts, &events, at(9, 0, 0)).chime);
        let update = tick(&mut toasts, &events, at(9, 1, 0), true);
        assert!(!update.chime);
        assert_eq!(toasts.entries()[0].phase, ReminderPhase::Started);
    }

    #[test]
    fn the_live_phase_covers_the_window_and_wins_over_soon_and_started() {
        let meeting = event("a");
        assert_eq!(phase_at(&meeting, at(8, 54, 59), true), None);
        assert_eq!(
            phase_at(&meeting, at(8, 55, 0), true),
            Some(ReminderPhase::Live)
        );
        assert_eq!(
            phase_at(&meeting, at(9, 0, 0), true),
            Some(ReminderPhase::Live)
        );
        assert_eq!(
            phase_at(&meeting, at(9, 4, 59), true),
            Some(ReminderPhase::Live)
        );
        assert_eq!(phase_at(&meeting, at(9, 5, 0), true), None);
        let declined = CalendarEvent {
            response: ResponseType::Declined,
            ..event("a")
        };
        assert_eq!(phase_at(&declined, at(9, 0, 0), true), None);
    }

    #[test]
    fn a_hidden_reminder_never_chimes_later() {
        let events = [live_event("a")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 56, 0), false);
        let update = tick_live(&mut toasts, &events, at(8, 58, 0));
        assert!(!update.chime);
        assert!(!tick(&mut toasts, &events, at(9, 0, 0), true).chime);
    }

    #[test]
    fn live_state_polling_covers_the_whole_banner_window() {
        let events = [live_event("a"), event("b")];
        let mut toasts = MeetingToasts::default();
        assert!(
            toasts
                .live_candidates(&refs(&events), at(8, 44, 59), std::iter::empty())
                .is_empty()
        );
        assert_eq!(
            toasts.live_candidates(&refs(&events), at(8, 55, 0), std::iter::empty()),
            vec!["thread".to_owned()]
        );
        assert!(
            toasts
                .live_candidates(&refs(&events), at(8, 55, 29), std::iter::empty())
                .is_empty()
        );
        assert_eq!(
            toasts
                .live_candidates(&refs(&events), at(8, 55, 30), std::iter::empty())
                .len(),
            1
        );
        tick(&mut toasts, &events, at(8, 56, 0), true);
        let id = toasts.entries()[0].id;
        toasts.dismiss(id);
        assert_eq!(
            toasts
                .live_candidates(&refs(&events), at(8, 57, 0), std::iter::empty())
                .len(),
            1
        );
        assert_eq!(
            toasts.live_candidates(&refs(&events), at(9, 28, 0), std::iter::empty()),
            ["thread"]
        );
        assert_eq!(
            toasts.live_candidates(
                &refs(&events),
                at(9, 35, 1),
                std::iter::once("channel".into())
            ),
            ["channel"]
        );
    }

    #[test]
    fn a_hidden_reminder_is_spent_and_does_not_appear_later() {
        let events = [event("a")];
        let mut toasts = MeetingToasts::default();
        assert!(!tick(&mut toasts, &events, at(8, 56, 0), false).changed);
        assert!(!tick(&mut toasts, &events, at(8, 57, 0), true).changed);
        assert!(toasts.is_empty());
    }

    #[test]
    fn toasts_leave_when_the_window_closes_or_the_event_goes() {
        let events = [event("a")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 56, 0), true);
        assert!(tick(&mut toasts, &events, at(9, 5, 0), true).changed);
        assert!(toasts.is_empty());
        let mut removed = MeetingToasts::default();
        tick(&mut removed, &events, at(8, 56, 0), true);
        assert!(tick(&mut removed, &[], at(8, 57, 0), true).changed);
        assert!(removed.is_empty());
    }

    #[test]
    fn the_latest_toast_is_the_one_a_shortcut_joins() {
        let events = [event("a"), event("b")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 56, 0), true);
        assert_eq!(
            toasts.latest().map(|toast| toast.subject.as_str()),
            Some("Meeting b")
        );
    }

    #[test]
    fn only_the_shown_subject_says_that_an_event_has_no_title() {
        for (subject, shown) in [
            ("", "(No title)"),
            ("  ", "(No title)"),
            ("Planning", "Planning"),
        ] {
            let untitled = CalendarEvent {
                subject: subject.into(),
                ..event("a")
            };
            let mut toasts = MeetingToasts::default();
            tick(&mut toasts, &[untitled], at(8, 56, 0), true);
            let toast = toasts.latest().unwrap();
            assert_eq!(toast.subject, subject);
            assert_eq!(toast.shown_subject(), shown);
        }
    }

    #[test]
    fn the_subtitle_counts_down_to_the_start_in_local_time() {
        let toast = |phase| MeetingToast {
            id: 1,
            event_key: "a".into(),
            event_id: "a".into(),
            phase,
            subject: "Planning".into(),
            start: at(9, 0, 0),
            join_url: "https://example.invalid".into(),
        };
        let offset = FixedOffset::east_opt(2 * 3600).unwrap();
        let soon = toast(ReminderPhase::Soon);
        assert_eq!(
            subtitle(&soon, at(8, 55, 0), offset),
            "11:00 - starts in 5 min"
        );
        assert_eq!(
            subtitle(&soon, at(8, 58, 30), offset),
            "11:00 - starts in 2 min"
        );
        assert_eq!(
            subtitle(&soon, at(8, 59, 30), offset),
            "11:00 - starts in 1 min"
        );
        assert_eq!(subtitle(&soon, at(9, 0, 0), offset), "11:00 - starting now");
        assert_eq!(
            subtitle(&toast(ReminderPhase::Started), at(9, 1, 0), offset),
            "11:00 - started"
        );
        assert_eq!(
            subtitle(&toast(ReminderPhase::Live), at(8, 57, 0), offset),
            "11:00 - live now"
        );
    }

    #[test]
    fn clearing_removes_every_open_toast() {
        let events = [event("a"), event("b")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 56, 0), true);
        assert!(toasts.clear());
        assert!(toasts.is_empty());
        assert!(!toasts.clear());
    }

    fn outlook_state(
        toasts: &mut MeetingToasts,
        now: DateTime<Utc>,
        fire_times: &[(&str, DateTime<Utc>)],
    ) {
        let outlook = toasts.outlook_mut();
        let (start, end) = outlook.poll_range(&[event("a")], now).unwrap();
        let reminders = fire_times
            .iter()
            .map(|(event_id, fire_time)| chatsvc::Reminder {
                event_id: (*event_id).into(),
                fire_time: *fire_time,
            })
            .collect();
        outlook.apply(start, end, Ok(reminders));
    }

    #[test]
    fn a_reminder_dismissed_in_outlook_is_not_shown_and_closes_an_open_toast() {
        let events = [event("a"), event("b")];
        let mut toasts = MeetingToasts::default();
        outlook_state(&mut toasts, at(8, 54, 0), &[("b", at(8, 45, 0))]);
        tick(&mut toasts, &events, at(8, 56, 0), true);
        assert_eq!(toasts.entries().len(), 1);
        assert_eq!(toasts.entries()[0].event_id, "b");
        outlook_state(&mut toasts, at(8, 57, 0), &[]);
        assert!(tick(&mut toasts, &events, at(8, 57, 1), true).changed);
        assert!(toasts.is_empty());
    }

    #[test]
    fn a_reminder_snoozed_in_outlook_comes_back_at_its_fire_time() {
        let events = [event("a")];
        let mut toasts = MeetingToasts::default();
        outlook_state(&mut toasts, at(8, 54, 0), &[("a", at(8, 45, 0))]);
        tick(&mut toasts, &events, at(8, 56, 0), true);
        assert_eq!(toasts.entries().len(), 1);
        outlook_state(&mut toasts, at(8, 57, 0), &[("a", at(8, 59, 0))]);
        tick(&mut toasts, &events, at(8, 57, 1), true);
        assert!(toasts.is_empty());
        tick(&mut toasts, &events, at(8, 58, 59), true);
        assert!(toasts.is_empty());
        tick(&mut toasts, &events, at(8, 59, 0), true);
        assert_eq!(toasts.entries().len(), 1);
    }

    #[test]
    fn snooze_and_dismiss_hand_back_the_event_for_the_outlook_write() {
        let events = [event("a"), event("b")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 56, 0), true);
        let snoozed = toasts.snooze(toasts.entries()[0].id).unwrap();
        assert_eq!(
            (snoozed.event_id.as_str(), snoozed.start),
            ("a", at(9, 0, 0))
        );
        let dismissed = toasts.dismiss(toasts.entries()[0].id).unwrap();
        assert_eq!(dismissed.event_id, "b");
    }

    #[test]
    fn a_closed_reminder_still_pops_up_once_someone_joins() {
        let events = [live_event("a")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 55, 0), true);
        toasts.dismiss(toasts.entries()[0].id);
        assert!(!tick(&mut toasts, &events, at(9, 0, 0), true).changed);
        assert!(tick_live(&mut toasts, &events, at(9, 2, 0)).changed);
        assert_eq!(toasts.entries()[0].phase, ReminderPhase::Live);
        toasts.dismiss(toasts.entries()[0].id);
        assert!(!tick_live(&mut toasts, &events, at(9, 3, 0)).changed);
    }

    #[test]
    fn a_reminder_dismissed_in_outlook_does_not_mute_the_live_toast() {
        let events = [live_event("a")];
        let mut toasts = MeetingToasts::default();
        outlook_state(&mut toasts, at(8, 54, 0), &[]);
        assert!(!tick(&mut toasts, &events, at(8, 56, 0), true).changed);
        assert!(tick_live(&mut toasts, &events, at(8, 57, 0)).changed);
    }

    #[test]
    fn joining_from_the_reminder_mutes_the_live_toast() {
        let events = [live_event("a")];
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 55, 0), true);
        toasts.dismiss_for_good(toasts.entries()[0].id);
        assert!(!tick_live(&mut toasts, &events, at(9, 2, 0)).changed);
        // Closing a toast doesn't stop live status updates for the main window.
        assert_eq!(
            toasts.live_candidates(&refs(&events), at(9, 2, 0), std::iter::empty()),
            ["thread"]
        );
    }

    #[test]
    fn checks_run_every_second_inside_a_reminder_window() {
        let events = [event("a")];
        let mut toasts = MeetingToasts::default();
        assert!(toasts.is_due_for_check(at(8, 56, 0)));
        tick(&mut toasts, &events, at(8, 56, 0), true);
        assert!(!toasts.is_due_for_check(at(8, 56, 0)));
        assert!(toasts.is_due_for_check(at(8, 56, 1)));
    }

    #[test]
    fn the_window_starts_with_the_outlook_watch_and_ends_after_the_grace() {
        let events = [event("a")];
        let second = Duration::seconds(1);
        assert_eq!(
            next_check_after(&refs(&events), at(8, 54, 0)),
            at(8, 54, 0) + second
        );
        assert_eq!(
            next_check_after(&refs(&events), at(9, 4, 59)),
            at(9, 4, 59) + second
        );
        assert_eq!(next_check_after(&refs(&events), at(9, 5, 0)), at(9, 6, 0));
    }

    #[test]
    fn outside_every_window_the_check_waits_for_the_next_one() {
        let events = [
            CalendarEvent {
                start: at(10, 0, 0),
                end: at(10, 30, 0),
                ..event("later")
            },
            event("a"),
        ];
        assert_eq!(
            next_check_after(&refs(&events), at(8, 53, 30)),
            at(8, 54, 0)
        );
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &events, at(8, 53, 30), true);
        assert!(!toasts.is_due_for_check(at(8, 53, 59)));
        assert!(toasts.is_due_for_check(at(8, 54, 0)));
        assert_eq!(toasts.next_check(), Some(at(8, 54, 0)));
    }

    #[test]
    fn a_far_or_quiet_calendar_is_still_checked_once_a_minute() {
        let far = [CalendarEvent {
            start: at(15, 0, 0),
            end: at(16, 0, 0),
            ..event("far")
        }];
        assert_eq!(next_check_after(&refs(&far), at(8, 0, 0)), at(8, 1, 0));
        let declined = [CalendarEvent {
            response: ResponseType::Declined,
            ..event("a")
        }];
        assert_eq!(
            next_check_after(&refs(&declined), at(8, 58, 0)),
            at(8, 59, 0)
        );
        assert_eq!(next_check_after(&[], at(8, 0, 0)), at(8, 1, 0));
    }

    #[test]
    fn a_calendar_change_makes_the_check_due_at_once() {
        let mut toasts = MeetingToasts::default();
        tick(&mut toasts, &[], at(8, 0, 0), true);
        assert!(!toasts.is_due_for_check(at(8, 0, 10)));
        toasts.recheck();
        assert!(toasts.is_due_for_check(at(8, 0, 10)));
    }

    #[test]
    fn the_week_view_adds_only_events_the_agenda_lacks() {
        let agenda = [event("a")];
        let mut week = GridEvents::default();
        week.events = vec![event("a"), event("b"), event("b")];
        let ids = |events: Vec<&CalendarEvent>| -> Vec<String> {
            events.iter().map(|event| event.object_id.clone()).collect()
        };
        assert_eq!(ids(reminder_source_events(&agenda, &week)), ["a", "b"]);
        week.from_cache = true;
        assert_eq!(ids(reminder_source_events(&agenda, &week)), ["a"]);
    }
}
