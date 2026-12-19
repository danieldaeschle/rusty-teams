use std::collections::{HashMap, HashSet};

use chatsvc::{CalendarEvent, ResponseType};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use gpui_kit::Context;

use super::outlook_reminders::{OutlookReminders, ReminderWrite, WATCH_BEFORE_LEAD_MINUTES};
use super::week::CalendarWeek;
use crate::app_state::{AppEvent, AppState};

pub const LEAD_MINUTES: i64 = 5;
pub const GRACE_MINUTES: i64 = 5;
const CHECK_EVERY_SECONDS: i64 = 1;
/// Outside every reminder window; also catches calendar edits that did not call `recheck`.
const IDLE_CHECK_SECONDS: i64 = 60;
const LIVE_POLL_SECONDS: i64 = 30;
const DISCOVERY_BATCH: usize = 6;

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
    pub subject: String,
    pub start: DateTime<Utc>,
    pub join_url: String,
}

fn event_key(event: &CalendarEvent) -> String {
    format!("{}@{}", event.object_id, event.start.timestamp())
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
    next_id: u64,
    next_check: Option<DateTime<Utc>>,
    last_live_poll: Option<DateTime<Utc>>,
    discovered: HashSet<String>,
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
        self.fired.retain(|(key, _)| keys.contains(key));
        self.snoozed.retain(|key| keys.contains(key));
        self.dismissed.retain(|key, _| keys.contains(key));
        self.chimed.retain(|key| keys.contains(key));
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
            let subject = if event.subject.is_empty() {
                app_base::ui_locale::tr("calendar.peek.no_title")
            } else {
                event.subject.clone()
            };
            if chime_due {
                self.chimed.insert(key.clone());
                chime = true;
            }
            self.next_id += 1;
            self.entries.push(MeetingToast {
                id: self.next_id,
                event_key: key,
                event_id: event.object_id.clone(),
                phase,
                subject,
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
    calendar_week: &'a CalendarWeek,
) -> Vec<&'a CalendarEvent> {
    let mut events: Vec<&CalendarEvent> = calendar_events.iter().collect();
    if calendar_week.from_cache {
        return events;
    }
    let mut known: HashSet<&str> = events
        .iter()
        .map(|event| event.object_id.as_str())
        .collect();
    for event in &calendar_week.events {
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

    pub(super) fn live_channels(&mut self) -> Vec<String> {
        let mut channels = Vec::new();
        let mut remaining = DISCOVERY_BATCH;
        for team in &self.sidebar.teams {
            for channel in &team.channels {
                let id = &channel.id;
                if self.live_meetings.contains_key(id)
                    || self.directory.pinned_channels.contains(id)
                {
                    channels.push(id.clone());
                } else if remaining > 0
                    && !team.hidden
                    && !self.meeting_toasts.discovered.contains(id)
                    && crate::sidebar_model::channel_shown(team, id)
                {
                    // Once discovered, ThreadUpdate and NewMessage take over.
                    self.meeting_toasts.discovered.insert(id.clone());
                    channels.push(id.clone());
                    remaining -= 1;
                }
            }
        }
        channels
    }

    pub(super) fn retry_live_discovery(&mut self, thread: &str) {
        self.meeting_toasts.discovered.remove(thread);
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
            self.live_channels()
        } else {
            Vec::new()
        };
        let events = reminder_source_events(&self.calendar_events, &self.calendar_week);
        for thread in self
            .meeting_toasts
            .live_candidates(&events, now, channels.into_iter())
        {
            self.fetch_live_meeting(&thread, cx);
        }
    }

    pub fn meeting_banner(&self) -> Option<(&calling::meeting::LiveMeeting, String)> {
        if !self.shown
            || self.call_elsewhere
            || self.mode.read_only
            || self.prejoin.is_some()
            || self.live_meetings.is_empty()
        {
            return None;
        }
        if let Some(call) = &self.call {
            if call.model.kind != super::CallKind::Meeting
                || !call.model.is_live()
                || call.model.lobby
            {
                return None;
            }
            let target = call.meeting_target.as_ref()?;
            let meeting = self.running_meeting(&target.thread_id)?;
            if target.message_id.as_deref().unwrap_or("0")
                != meeting.message_id.as_deref().unwrap_or("0")
            {
                return None;
            }
            return Some((
                meeting,
                meeting
                    .subject
                    .clone()
                    .unwrap_or_else(|| call.model.title.clone()),
            ));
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
                meeting,
                meeting
                    .subject
                    .clone()
                    .unwrap_or_else(|| channel.name.clone()),
            ));
        }
        let now = Utc::now();
        reminder_source_events(&self.calendar_events, &self.calendar_week)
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
                    meeting,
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
        let events = reminder_source_events(&self.calendar_events, &self.calendar_week);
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
        self.join_meeting_link(&toast.join_url, cx);
        if let Some(pending) = self.prejoin.as_mut() {
            pending.join.title = toast.subject;
        }
    }

    pub fn join_latest_meeting_toast(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.meeting_toasts.latest().map(|toast| toast.id) {
            self.join_meeting_toast(id, cx);
        }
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

    fn outlook_reminder_event(&self, event_id: &str) -> bool {
        self.calendar_events
            .iter()
            .chain(self.calendar_week.events.iter())
            .find(|event| event.object_id == event_id)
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
        let mut week = CalendarWeek::default();
        week.events = vec![event("a"), event("b"), event("b")];
        let ids = |events: Vec<&CalendarEvent>| -> Vec<String> {
            events.iter().map(|event| event.object_id.clone()).collect()
        };
        assert_eq!(ids(reminder_source_events(&agenda, &week)), ["a", "b"]);
        week.from_cache = true;
        assert_eq!(ids(reminder_source_events(&agenda, &week)), ["a"]);
    }
}
