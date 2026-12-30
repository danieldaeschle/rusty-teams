//! "Remind me" on a message, kept in the Teams account like the web client does (MC1470887).
//!
//! Teams writes a reminder as reply chain metadata and lists it in the private feed
//! `48:reminders` (see `chatsvc::message_reminders`). The local table is a cache: it keeps the
//! list across restarts, lets the due toast fire offline and remembers which toasts were shown.

use std::time::Duration;

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveTime, TimeZone, Timelike, Utc};
use gpui_kit::Context;
use store::{ReminderRecord, Store};
use teams_core::{MessageReminder, ReminderChange};

use crate::app_state::{AppEvent, AppState, Selection, selection_for};
use crate::rows::reply_excerpt;
use crate::runtime;

/// Teams: "Later today" is an hour out, rounded to the nearest half hour.
const LATER_TODAY: chrono::Duration = chrono::Duration::hours(1);
/// Teams: "Tomorrow" and "Next week" land at 9 AM, without looking at working hours.
const MORNING_HOUR: u32 = 9;
/// A wake-up a little after the due time, so a timer that fires early never misses it.
const WAKE_SLACK: Duration = Duration::from_millis(500);
/// Sleeps are capped so a changed clock (suspend, time zone) is noticed within this time.
const MAX_SLEEP: Duration = Duration::from_secs(60);
/// How long after a local change Teams' list may still miss it: the `48:reminders` feed
/// follows the reply chain write with a delay.
const FEED_SETTLE: Duration = Duration::from_secs(30);

/// The choices of Teams' Remind me menu, in its order. Custom, a date and time picker,
/// comes after them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderChoice {
    Now,
    LaterToday,
    Tomorrow,
    NextWeek,
}

impl ReminderChoice {
    pub const ALL: [ReminderChoice; 4] = [
        ReminderChoice::Now,
        ReminderChoice::LaterToday,
        ReminderChoice::Tomorrow,
        ReminderChoice::NextWeek,
    ];

    pub fn label(self) -> String {
        app_base::ui_locale::tr(match self {
            ReminderChoice::Now => "state.reminder.now",
            ReminderChoice::LaterToday => "state.reminder.later_today",
            ReminderChoice::Tomorrow => "state.reminder.tomorrow",
            ReminderChoice::NextWeek => "state.reminder.next_week",
        })
    }

    /// The time Teams shows beside the choice: none for Now, the clock for Later today, the
    /// weekday and clock otherwise.
    pub fn hint(self, now: DateTime<Local>) -> Option<String> {
        let at = self.at(now).with_timezone(&Local);
        match self {
            ReminderChoice::Now => None,
            ReminderChoice::LaterToday => Some(app_base::format::clock_label(&at)),
            ReminderChoice::Tomorrow | ReminderChoice::NextWeek => {
                Some(due_label(at.with_timezone(&Utc), now))
            }
        }
    }

    /// When the reminder comes due if picked at `now`, as Teams web computes it.
    pub fn at(self, now: DateTime<Local>) -> DateTime<Utc> {
        let today = now.date_naive();
        let local = match self {
            ReminderChoice::Now => Some(now),
            ReminderChoice::LaterToday => later_today(now).or(Some(now + LATER_TODAY)),
            ReminderChoice::Tomorrow => morning(today.succ_opt().unwrap_or(today)),
            ReminderChoice::NextWeek => morning(monday_next_week(today)),
        };
        local
            .unwrap_or(now + chrono::Duration::days(1))
            .with_timezone(&Utc)
    }
}

/// An hour from now; minutes under 15 round down to the hour, under 45 to the half hour, the
/// rest up to the next hour.
fn later_today(now: DateTime<Local>) -> Option<DateTime<Local>> {
    let target = now + LATER_TODAY;
    let hour = target.with_minute(0)?.with_second(0)?.with_nanosecond(0)?;
    let minutes = match target.minute() {
        0..15 => 0,
        15..45 => 30,
        _ => 60,
    };
    Some(hour + chrono::Duration::minutes(minutes))
}

fn morning(date: NaiveDate) -> Option<DateTime<Local>> {
    let time = NaiveTime::from_hms_opt(MORNING_HOUR, 0, 0)?;
    Local.from_local_datetime(&date.and_time(time)).earliest()
}

/// Teams: the Monday of the week a week from today, so the next Monday (tomorrow on a Sunday).
fn monday_next_week(today: NaiveDate) -> NaiveDate {
    let week_later = today + chrono::Duration::days(7);
    week_later - chrono::Duration::days(i64::from(week_later.weekday().num_days_from_monday()))
}

/// The due time as the message tooltip and the Reminders list show it.
pub fn due_label(at: DateTime<Utc>, now: DateTime<Local>) -> String {
    app_base::schedule_time::describe(at.with_timezone(&Local), now)
}

#[derive(Default)]
pub struct ReminderSet {
    items: Vec<ReminderRecord>,
    /// Only since the last look at Teams' list, last completed first. Not cached.
    completed: Vec<ReminderRecord>,
}

impl ReminderSet {
    pub fn load(store: &Store) -> Self {
        let mut set = ReminderSet::default();
        match store.reminders() {
            Ok(items) => set.replace(items),
            Err(error) => log::warn!("reminders not loaded: {error}"),
        }
        set
    }

    /// Soonest first.
    pub fn items(&self) -> &[ReminderRecord] {
        &self.items
    }

    pub fn completed(&self) -> &[ReminderRecord] {
        &self.completed
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, conversation_id: &str, message_id: &str) -> Option<&ReminderRecord> {
        self.items
            .iter()
            .find(|item| same_message(item, conversation_id, message_id))
    }

    pub fn replace(&mut self, mut items: Vec<ReminderRecord>) {
        items.sort_by(|left, right| left.remind_at.cmp(&right.remind_at));
        self.items = items;
    }

    pub fn upsert(&mut self, record: ReminderRecord) {
        self.remove(&record.conversation_id, &record.message_id);
        self.completed
            .retain(|item| !same_message(item, &record.conversation_id, &record.message_id));
        let position = self
            .items
            .iter()
            .position(|item| item.remind_at > record.remind_at)
            .unwrap_or(self.items.len());
        self.items.insert(position, record);
    }

    pub fn remove(&mut self, conversation_id: &str, message_id: &str) -> Option<ReminderRecord> {
        let position = self
            .items
            .iter()
            .position(|item| same_message(item, conversation_id, message_id))?;
        Some(self.items.remove(position))
    }

    /// Reminders that came due and have not been shown yet, marked as shown.
    pub fn take_due(&mut self, now: DateTime<Utc>) -> Vec<ReminderRecord> {
        self.items
            .iter_mut()
            .filter(|item| !item.notified && item.remind_at <= now)
            .map(|item| {
                item.notified = true;
                item.clone()
            })
            .collect()
    }

    /// How many reminders are due, as the badge on the Reminders view counts them.
    pub fn due_count(&self, now: DateTime<Utc>) -> usize {
        self.items
            .iter()
            .filter(|item| item.remind_at <= now)
            .count()
    }

    pub fn next_pending(&self) -> Option<DateTime<Utc>> {
        self.items
            .iter()
            .filter(|item| !item.notified)
            .map(|item| item.remind_at)
            .min()
    }

    /// Teams' list: open reminders and completed ones. A reminder keeps its shown mark while its
    /// due time is unchanged; one first seen when already due counts as shown, so a restart or
    /// another device does not raise old toasts.
    pub fn synced(&self, listed: Vec<MessageReminder>, now: DateTime<Utc>) -> ReminderSet {
        let mut set = ReminderSet::default();
        for reminder in listed {
            let known = self.get(&reminder.conversation_id, &reminder.message_id);
            let notified = match known {
                Some(known) if known.remind_at == reminder.due_at => known.notified,
                _ => reminder.due_at <= now,
            };
            let record = ReminderRecord {
                root_id: (reminder.root_id != reminder.message_id).then_some(reminder.root_id),
                created_at: known.map_or(now, |known| known.created_at),
                conversation_id: reminder.conversation_id,
                message_id: reminder.message_id,
                author_id: reminder.author_id,
                author_name: reminder.author_name,
                preview: reminder.preview,
                remind_at: reminder.due_at,
                notified,
            };
            match reminder.completed_at {
                Some(_) => set.completed.push(record),
                None => set.items.push(record),
            }
        }
        set.items.sort_by_key(|item| item.remind_at);
        set
    }
}

fn same_message(item: &ReminderRecord, conversation_id: &str, message_id: &str) -> bool {
    item.conversation_id == conversation_id && item.message_id == message_id
}

fn sleep_until(at: DateTime<Utc>, now: DateTime<Utc>) -> Duration {
    (at - now)
        .to_std()
        .unwrap_or_default()
        .saturating_add(WAKE_SLACK)
        .min(MAX_SLEEP)
}

/// The reminder a message gets: its author and a preview, so the toast and the list work
/// even when the message has left the cache.
fn reminder_entry(
    record: &store::MessageRecord,
    is_channel: bool,
    remind_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> ReminderRecord {
    ReminderRecord {
        conversation_id: record.conversation_id.clone(),
        message_id: record.message_id.clone(),
        root_id: record.reply_to_id.clone().filter(|_| is_channel),
        author_id: record.sender_id.clone(),
        author_name: record.sender_name.clone(),
        preview: reply_excerpt(record),
        remind_at,
        created_at: now,
        notified: false,
    }
}

impl AppState {
    pub fn reminder(&self, conversation_id: &str, message_id: &str) -> Option<&ReminderRecord> {
        self.reminders.get(conversation_id, message_id)
    }

    /// Reads Teams' reminder list. Runs after the first sync and when the Reminders view opens.
    pub fn refresh_reminders(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let asked = std::time::Instant::now();
        let receiver = runtime::spawn(async move { engine.list_message_reminders().await });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| match receiver.await {
            Ok(Ok(listed)) => {
                this.update(cx, |state, cx| {
                    let stale = state
                        .reminder_written_at
                        .is_some_and(|at| at >= asked || at.elapsed() < FEED_SETTLE);
                    if stale {
                        return;
                    }
                    let synced = state.reminders.synced(listed, Utc::now());
                    if let Err(error) = state.store.replace_reminders(synced.items()) {
                        state
                            .diagnostics
                            .record_debug(format!("reminders not cached: {error}"));
                    }
                    state.reminders = synced;
                    state.reminders_changed(cx);
                })
                .ok();
            }
            Ok(Err(error)) => log.record_debug(format!("reminders not listed: {error}")),
            Err(_) => {}
        })
        .detach();
    }

    pub fn set_reminder(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        remind_at: DateTime<Utc>,
        cx: &mut Context<Self>,
    ) {
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(record) = self.message_record(conversation_id, message_id) else {
            return;
        };
        let is_channel = matches!(
            selection_for(&self.sidebar, conversation_id),
            Some(Selection::Channel(_))
        );
        let entry = reminder_entry(&record, is_channel, remind_at, Utc::now());
        let previous = self.reminders.get(conversation_id, message_id).cloned();
        self.keep_reminder(entry.clone(), cx);
        let Some(engine) = engine_or_demo else {
            return;
        };
        let change = ReminderChange::Due(entry.remind_at);
        let key = (entry.conversation_id.clone(), entry.message_id.clone());
        self.write_reminder(
            &entry,
            change,
            move |state, cx| {
                // A later edit owns the reminder now; leave it alone.
                let current = state
                    .reminders
                    .get(&key.0, &key.1)
                    .map(|item| item.remind_at);
                if current != Some(remind_at) {
                    return;
                }
                match previous {
                    Some(previous) => state.keep_reminder(previous, cx),
                    None => {
                        state.drop_reminder(&key.0, &key.1, cx);
                    }
                }
            },
            engine,
            cx,
        );
    }

    /// Teams' Remove reminder.
    pub fn remove_reminder(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.end_reminder(conversation_id, message_id, ReminderChange::Delete, cx);
    }

    /// Teams' Complete in the Reminders view: it moves to Completed.
    pub fn complete_reminder(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) {
        self.end_reminder(conversation_id, message_id, ReminderChange::Complete, cx);
    }

    fn end_reminder(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        change: ReminderChange,
        cx: &mut Context<Self>,
    ) {
        let Some(engine_or_demo) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(entry) = self.drop_reminder(conversation_id, message_id, cx) else {
            return;
        };
        if change == ReminderChange::Complete {
            self.reminders.completed.insert(0, entry.clone());
        }
        let Some(engine) = engine_or_demo else {
            return;
        };
        let restore = entry.clone();
        self.write_reminder(
            &entry,
            change,
            move |state, cx| {
                // A reminder set again meanwhile wins over the one that failed to end.
                if state
                    .reminders
                    .get(&restore.conversation_id, &restore.message_id)
                    .is_none()
                {
                    state.keep_reminder(restore, cx);
                }
            },
            engine,
            cx,
        );
    }

    fn write_reminder(
        &mut self,
        entry: &ReminderRecord,
        change: ReminderChange,
        revert: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        engine: std::sync::Arc<crate::backend::Engine>,
        cx: &mut Context<Self>,
    ) {
        let label = app_base::ui_locale::tr(match change {
            ReminderChange::Due(_) => "message_menu.remind_me",
            ReminderChange::Complete => "quick_view.complete",
            ReminderChange::Delete => "message_menu.remove_reminder",
        });
        let (conversation_id, message_id, root_id) = (
            entry.conversation_id.clone(),
            entry.message_id.clone(),
            entry.root_id.clone(),
        );
        self.run_chat_action(
            label,
            async move {
                engine
                    .write_message_reminder(
                        &conversation_id,
                        &message_id,
                        root_id.as_deref(),
                        change,
                    )
                    .await
            },
            revert,
            |_, _| {},
            cx,
        );
    }

    fn keep_reminder(&mut self, entry: ReminderRecord, cx: &mut Context<Self>) {
        self.reminder_written_at = Some(std::time::Instant::now());
        if let Err(error) = self.store.save_reminder(&entry) {
            self.diagnostics
                .record_debug(format!("reminder not cached: {error}"));
        }
        self.reminders.upsert(entry);
        self.reminders_changed(cx);
    }

    fn drop_reminder(
        &mut self,
        conversation_id: &str,
        message_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<ReminderRecord> {
        self.reminder_written_at = Some(std::time::Instant::now());
        if let Err(error) = self.store.delete_reminder(conversation_id, message_id) {
            self.diagnostics
                .record_debug(format!("reminder not removed from the cache: {error}"));
        }
        let removed = self.reminders.remove(conversation_id, message_id)?;
        self.reminders_changed(cx);
        Some(removed)
    }

    fn reminders_changed(&mut self, cx: &mut Context<Self>) {
        self.arm_reminders(cx);
        cx.emit(AppEvent::Reminders);
        cx.notify();
    }

    /// Shows reminders that came due and sleeps until the next one. Safe to call again: the
    /// previous timer is replaced.
    pub fn arm_reminders(&mut self, cx: &mut Context<Self>) {
        self.fire_due_reminders(cx);
        let Some(next) = self.reminders.next_pending() else {
            self.reminder_timer = None;
            return;
        };
        let sleep = sleep_until(next, Utc::now());
        self.reminder_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(sleep).await;
            this.update(cx, |state, cx| state.arm_reminders(cx)).ok();
        }));
    }

    fn fire_due_reminders(&mut self, cx: &mut Context<Self>) {
        let due = self.reminders.take_due(Utc::now());
        if due.is_empty() {
            return;
        }
        for reminder in due {
            if let Err(error) = self.store.save_reminder(&reminder) {
                self.diagnostics
                    .record_debug(format!("reminder state not saved: {error}"));
            }
            cx.emit(AppEvent::ReminderDue(reminder));
        }
        cx.emit(AppEvent::Reminders);
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Timelike, Weekday};

    use super::*;

    fn record(message_id: &str, minute: u32) -> ReminderRecord {
        ReminderRecord {
            conversation_id: "19:chat".to_owned(),
            message_id: message_id.to_owned(),
            root_id: None,
            author_id: None,
            author_name: Some("Ada".to_owned()),
            preview: "Numbers?".to_owned(),
            remind_at: Utc.with_ymd_and_hms(2026, 12, 19, 10, minute, 0).unwrap(),
            created_at: Utc.with_ymd_and_hms(2026, 12, 19, 9, 0, 0).unwrap(),
            notified: false,
        }
    }

    fn local(day: u32, hour: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 12, day, hour, 15, 0)
            .earliest()
            .unwrap()
    }

    fn local_at(day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 12, day, hour, minute, 0)
            .earliest()
            .unwrap()
    }

    #[test]
    fn later_today_is_an_hour_out_rounded_to_the_nearest_half_hour() {
        // Teams web at 1:09 PM offers 2:00 PM.
        for (minute, hour, expected) in [(9, 14, 0), (14, 14, 0), (15, 14, 30), (44, 14, 30)] {
            let at = ReminderChoice::LaterToday.at(local_at(16, 13, minute));
            assert_eq!(
                at,
                local_at(16, hour, expected).with_timezone(&Utc),
                "at 13:{minute}"
            );
        }
        let late = ReminderChoice::LaterToday.at(local_at(16, 13, 45));
        assert_eq!(late, local_at(16, 15, 0).with_timezone(&Utc));
    }

    #[test]
    fn now_is_now_and_shows_no_time() {
        let now = local_at(16, 13, 9);
        assert_eq!(ReminderChoice::Now.at(now), now.with_timezone(&Utc));
        assert_eq!(ReminderChoice::Now.hint(now), None);
        assert!(ReminderChoice::LaterToday.hint(now).is_some());
    }

    #[test]
    fn tomorrow_is_nine_in_the_morning_of_the_next_day() {
        let at = ReminderChoice::Tomorrow
            .at(local(16, 23))
            .with_timezone(&Local);
        assert_eq!(at.date_naive(), local(17, 0).date_naive());
        assert_eq!((at.hour(), at.minute()), (9, 0));
    }

    #[test]
    fn next_week_is_the_monday_of_the_week_a_week_out() {
        // 2026-12-16 is a Wednesday, 2026-12-21 and 2026-12-28 are Mondays.
        for (day, monday) in [(16, 21), (19, 21), (20, 21), (21, 28)] {
            let at = ReminderChoice::NextWeek
                .at(local(day, 10))
                .with_timezone(&Local);
            assert_eq!(at.weekday(), Weekday::Mon);
            assert_eq!(at.day(), monday, "from the {day}th");
            assert_eq!((at.hour(), at.minute()), (9, 0));
        }
    }

    #[test]
    fn the_set_stays_soonest_first_and_holds_one_reminder_per_message() {
        let mut set = ReminderSet::default();
        set.upsert(record("late", 30));
        set.upsert(record("soon", 10));
        set.upsert(record("late", 5));
        let ids: Vec<_> = set
            .items()
            .iter()
            .map(|item| item.message_id.as_str())
            .collect();
        assert_eq!(ids, ["late", "soon"]);
        assert!(set.remove("19:chat", "late").is_some());
        assert!(set.get("19:chat", "late").is_none());
    }

    #[test]
    fn a_due_reminder_is_taken_once_and_stays_listed_as_due() {
        let mut set = ReminderSet::default();
        set.replace(vec![record("due", 0), record("later", 45)]);
        let now = Utc.with_ymd_and_hms(2026, 12, 19, 10, 20, 0).unwrap();
        let taken: Vec<_> = set
            .take_due(now)
            .into_iter()
            .map(|item| item.message_id)
            .collect();
        assert_eq!(taken, ["due"]);
        assert!(set.take_due(now).is_empty());
        assert_eq!(set.due_count(now), 1);
        assert_eq!(set.next_pending(), Some(record("later", 45).remind_at));
    }

    #[test]
    fn the_timer_wakes_just_after_the_due_time_and_at_least_every_minute() {
        let now = Utc.with_ymd_and_hms(2026, 12, 19, 10, 0, 0).unwrap();
        assert_eq!(
            sleep_until(now - chrono::Duration::seconds(5), now),
            WAKE_SLACK
        );
        assert_eq!(
            sleep_until(now + chrono::Duration::seconds(10), now),
            Duration::from_secs(10) + WAKE_SLACK
        );
        assert_eq!(
            sleep_until(now + chrono::Duration::hours(3), now),
            MAX_SLEEP
        );
    }

    fn listed(message_id: &str, minute: u32, completed: bool) -> MessageReminder {
        let at = record(message_id, minute).remind_at;
        MessageReminder {
            conversation_id: "19:chat".to_owned(),
            message_id: message_id.to_owned(),
            root_id: message_id.to_owned(),
            author_id: None,
            author_name: Some("Ada".to_owned()),
            preview: "Numbers?".to_owned(),
            due_at: at,
            completed_at: completed.then_some(at),
        }
    }

    #[test]
    fn a_synced_list_keeps_shown_marks_and_does_not_toast_old_reminders() {
        let mut set = ReminderSet::default();
        let mut shown = record("shown", 0);
        shown.notified = true;
        let mut moved = record("moved", 5);
        moved.notified = true;
        set.replace(vec![shown, moved]);
        let now = Utc.with_ymd_and_hms(2026, 12, 19, 10, 20, 0).unwrap();
        let synced = set.synced(
            vec![
                listed("shown", 0, false),
                listed("moved", 50, false),
                listed("elsewhere", 10, false),
                listed("upcoming", 40, false),
                listed("done", 1, true),
            ],
            now,
        );
        let marks: Vec<_> = synced
            .items()
            .iter()
            .map(|item| (item.message_id.as_str(), item.notified))
            .collect();
        assert_eq!(
            marks,
            [
                ("shown", true),
                ("elsewhere", true),
                ("upcoming", false),
                ("moved", false),
            ]
        );
        assert!(synced.items().iter().all(|item| item.root_id.is_none()));
        assert_eq!(synced.completed().len(), 1);
        assert_eq!(synced.completed()[0].message_id, "done");
    }
}
