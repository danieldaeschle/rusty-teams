use std::collections::HashSet;
use std::ops::Range;
use std::sync::OnceLock;

use chatsvc::{CalendarEvent, CalendarSource, ResponseType};
use chrono::{DateTime, Utc};
use gpui_kit::Context;

use super::agenda::demo_events;
use super::list::HistoryFilter;
use crate::app_state::{AppEvent, AppState, CalendarRequest, Selection, selection_for};

static DEMO_ANCHOR: OnceLock<DateTime<Utc>> = OnceLock::new();

pub fn demo_anchor() -> DateTime<Utc> {
    *DEMO_ANCHOR.get_or_init(Utc::now)
}

/// The events the calendar grid shows, as the calendar last reported them.
#[derive(Debug, Clone, Default)]
pub struct GridEvents {
    pub events: Vec<CalendarEvent>,
    /// The grid still shows cached events; the server has not answered yet.
    pub from_cache: bool,
    /// The events that the last poll no longer found.
    pub deleted: Vec<CalendarEvent>,
    /// The kinds of calendar that the last poll could read.
    pub polled: Vec<CalendarSource>,
}

/// What a poll of the Outlook and Google calendars read.
pub struct AgendaLoad {
    pub events: Vec<CalendarEvent>,
    pub window: Range<DateTime<Utc>>,
    pub failed_sources: Vec<CalendarSource>,
}

impl AgendaLoad {
    fn read_sources(&self) -> Vec<CalendarSource> {
        [CalendarSource::Outlook, CalendarSource::Google]
            .into_iter()
            .filter(|source| !self.failed_sources.contains(source))
            .collect()
    }

    /// Whether the poll would have read `event` if it still existed.
    fn covers(&self, event: &CalendarEvent) -> bool {
        let read = self.read_sources();
        let polled = |source: &CalendarSource| read.contains(source);
        // A copy in a shared calendar never reminds.
        let without_reminder = |source: &CalendarSource| *source == CalendarSource::OutlookOther;
        // An all-day event never reminds, and its start in UTC says little about the local window.
        !event.all_day
            && self.window.contains(&event.start)
            && polled(&event.source)
            && event
                .sources
                .iter()
                .all(|source| polled(source) || without_reminder(source))
    }
}

/// A provider event occurrence before cross-calendar merging.
pub fn same_source_event(left: &CalendarEvent, right: &CalendarEvent) -> bool {
    left.source == right.source
        && left.account_id == right.account_id
        && left.calendar_id == right.calendar_id
        && left.object_id == right.object_id
        && left.start == right.start
}

/// Demo: the mailbox's other calendars and a few group calendars, for the calendar list.
pub fn seed_demo_outlook_calendars(store: &store::Store) {
    let mut vacation =
        store::OutlookCalendarInfo::new("demo-group-vacation", "Team vacation", true);
    vacation.selected = true;
    // Turned on but refused, to show the "No access" note.
    let mut marketing = store::OutlookCalendarInfo::new("demo-group-marketing", "Marketing", true);
    marketing.selected = true;
    marketing.no_access = true;
    let mut support = store::OutlookCalendarInfo::new("demo-support", "Support desk", false);
    support.selected = false;
    support.shared = true;
    let _ = store::merge_outlook_calendars(
        store,
        Some(vec![
            store::OutlookCalendarInfo::new("demo-holidays", "Holidays", false),
            store::OutlookCalendarInfo::new("demo-birthdays", "Birthdays", false),
            support,
        ]),
        Some(vec![
            store::OutlookCalendarInfo::new("demo-group-design", "Design guild", true),
            marketing,
            vacation,
        ]),
    );
}

impl AppState {
    /// The calendar grid shows these events now.
    pub fn set_grid_events(
        &mut self,
        events: &[CalendarEvent],
        from_cache: bool,
        cx: &mut Context<Self>,
    ) {
        self.meeting_toasts.recheck();
        if self.grid_events.events != events {
            self.grid_events.events = events.to_vec();
            self.refresh_call_meeting_info(cx);
        }
        self.grid_events.from_cache = from_cache;
        self.agenda_changed(cx);
    }

    fn agenda_changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(AppEvent::CallHistory);
        cx.notify();
    }

    /// Sets each event's answer on its agenda copies; with `only_from`, only on the copies that
    /// still show that answer.
    pub fn set_agenda_responses(
        &mut self,
        changes: &[(CalendarEvent, ResponseType)],
        only_from: Option<ResponseType>,
        cx: &mut Context<Self>,
    ) {
        for (selected, response) in changes {
            for event in self.calendar_events.iter_mut().filter(|event| {
                same_source_event(event, selected)
                    && only_from.is_none_or(|from| event.response == from)
            }) {
                event.response = *response;
            }
        }
        self.meeting_toasts.recheck();
        self.calls_list.invalidate();
        self.agenda_changed(cx);
    }

    pub fn edit_agenda_event(
        &mut self,
        event_key: &str,
        edit: impl Fn(&mut CalendarEvent),
        cx: &mut Context<Self>,
    ) {
        self.calendar_events
            .iter_mut()
            .filter(|event| event.object_id == event_key)
            .for_each(edit);
        self.meeting_toasts.recheck();
        self.calls_list.invalidate();
        self.agenda_changed(cx);
    }

    pub fn remove_agenda_event(&mut self, selected: &CalendarEvent, cx: &mut Context<Self>) {
        self.calendar_events
            .retain(|event| !same_source_event(event, selected));
        self.meeting_toasts.recheck();
        self.calls_list.invalidate();
        self.agenda_changed(cx);
    }

    pub fn restore_agenda_event(&mut self, event: CalendarEvent, cx: &mut Context<Self>) {
        if !self
            .calendar_events
            .iter()
            .any(|existing| same_source_event(existing, &event))
        {
            self.calendar_events.push(event);
            self.calendar_events
                .sort_by_key(|item| (item.start, item.end));
        }
        self.meeting_toasts.recheck();
        self.calls_list.invalidate();
        self.agenda_changed(cx);
    }

    /// Applies details Outlook returned for `event_key`: only Outlook copies take them, as
    /// another provider's event can carry the same raw id.
    pub fn apply_agenda_details(
        &mut self,
        event_key: &str,
        details: &serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        for event in self.calendar_events.iter_mut().filter(|event| {
            event.object_id == event_key && event.source == chatsvc::CalendarSource::Outlook
        }) {
            chatsvc::apply_event_details(event, details);
        }
        self.meeting_toasts.recheck();
        self.agenda_changed(cx);
    }

    pub fn open_calendar(&mut self, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Calendar(CalendarRequest::Open));
    }

    /// The user left the calendar section.
    pub fn close_calendar(&mut self, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Calendar(CalendarRequest::Close));
    }

    /// Another dialog opens over the calendar: the card still waiting from Activity must not pop
    /// up over it once the week loads.
    pub fn drop_calendar_event_peek_target(&mut self, cx: &mut Context<Self>) {
        cx.emit(AppEvent::Calendar(CalendarRequest::DropPeekTarget));
    }

    pub fn apply_agenda_load(&mut self, load: AgendaLoad, cx: &mut Context<Self>) {
        self.forget_deleted_grid_events(&load);
        self.apply_calendar(load.events, cx);
    }

    /// The grid reloads only while the calendar is open, so its copy can be older than the poll.
    fn forget_deleted_grid_events(&mut self, load: &AgendaLoad) {
        let listed: HashSet<&str> = load
            .events
            .iter()
            .map(|event| event.object_id.as_str())
            .collect();
        let deleted = |event: &mut CalendarEvent| {
            !listed.contains(event.object_id.as_str()) && load.covers(event)
        };
        self.grid_events.deleted = self.grid_events.events.extract_if(.., deleted).collect();
        self.grid_events.polled = load.read_sources();
        self.meeting_toasts.recheck();
    }

    pub fn apply_calendar(&mut self, events: Vec<CalendarEvent>, cx: &mut Context<Self>) {
        // Agenda / reminders poll — must not replace the grid's events.
        // That window is only ~today+7d; overwriting wiped earlier days in the
        // visible week/month and made entries "vanish" after delete or poll.
        self.calendar_loads += 1;
        if self.calendar_events == events {
            return;
        }
        self.calendar_events = events;
        self.refresh_call_meeting_info(cx);
        self.meeting_toasts.recheck();
        self.calls_list.invalidate();
        cx.emit(AppEvent::CallHistory);
        cx.notify();
    }

    /// Reads the agenda and the calendar again.
    pub fn refresh_calendar(&mut self, cx: &mut Context<Self>) {
        self.refresh_agenda(cx);
        cx.emit(AppEvent::Calendar(CalendarRequest::Refresh));
    }

    pub fn refresh_agenda(&mut self, cx: &mut Context<Self>) {
        if self.mode.demo {
            let mut events = demo_events(demo_anchor());
            events.extend(self.demo_meetings.iter().cloned());
            self.apply_demo_edits(&mut events);
            crate::demo::add_organizer_addresses(&mut events);
            events.sort_by_key(|event| (event.start, event.end));
            self.apply_calendar(events, cx);
            return;
        }
        if let Some(nudge) = &self.calendar_nudge {
            let _ = nudge.send(());
        }
    }

    pub fn rebuild_calls_list(&mut self, cx: &mut Context<Self>) {
        let now = Utc::now();
        self.calls_list.rebuild(
            &self.call_history,
            &self.sidebar.chats,
            now,
            app_base::format::Zone::Local,
        );
        cx.emit(AppEvent::CallHistory);
        cx.notify();
    }

    pub fn set_call_history_filter(&mut self, filter: HistoryFilter, cx: &mut Context<Self>) {
        self.calls_list.set_filter(filter);
        self.rebuild_calls_list(cx);
    }

    pub fn set_call_history_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.calls_list.set_query(query);
        self.rebuild_calls_list(cx);
    }

    pub fn join_calendar_meeting(
        &mut self,
        join_url: Option<&str>,
        subject: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(url) = join_url {
            self.join_event_meeting(url, subject, cx);
        }
    }

    pub fn open_meeting_chat(&mut self, thread_id: Option<&str>, cx: &mut Context<Self>) {
        let Some(thread_id) = thread_id else {
            return;
        };
        match selection_for(&self.sidebar, thread_id) {
            Some(selection @ Selection::Chat(_)) => self.show_conversation(selection, cx),
            _ => self.raise_notice(
                app_base::ui_locale::tr("calls.notice.no_meeting_chat"),
                None,
                cx,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chatsvc::CalendarSource::{CalDav, Google, Ics, Outlook, OutlookOther};
    use chrono::Duration;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};

    use super::*;
    use crate::app_state::Mode;

    fn state(cx: &mut TestAppContext) -> Entity<AppState> {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())))
    }

    /// Starts in two minutes, so its reminder is due.
    fn meeting(source: CalendarSource) -> CalendarEvent {
        let start = Utc::now() + Duration::minutes(2);
        CalendarEvent {
            object_id: "standup".into(),
            start,
            end: start + Duration::minutes(30),
            online: true,
            join_url: Some("https://teams.microsoft.com/l/meetup-join/x".into()),
            response: ResponseType::Accepted,
            source,
            sources: vec![source],
            reminders: vec![10],
            ..Default::default()
        }
    }

    fn poll(events: Vec<CalendarEvent>, failed_sources: &[CalendarSource]) -> AgendaLoad {
        AgendaLoad {
            events,
            window: Utc::now() - Duration::hours(1)..Utc::now() + Duration::days(7),
            failed_sources: failed_sources.to_vec(),
        }
    }

    fn reminds(state: &mut AppState, cx: &mut Context<AppState>) -> bool {
        state.tick_meeting_reminders(true, cx);
        !state.meeting_toasts.is_empty()
    }

    #[gpui_kit::test]
    fn a_meeting_deleted_elsewhere_after_the_calendar_was_closed_does_not_remind(
        cx: &mut TestAppContext,
    ) {
        let copies = |sources: &[CalendarSource]| CalendarEvent {
            sources: sources.to_vec(),
            ..meeting(sources[0])
        };
        let cancelled = CalendarEvent {
            cancelled: true,
            ..meeting(Outlook)
        };
        // The grid's copy, what the next poll lists, which sources failed in it, a reminder comes.
        let cases = [
            (meeting(Outlook), vec![], vec![], false),
            (meeting(Google), vec![], vec![], false),
            (meeting(Outlook), vec![cancelled], vec![], false),
            (meeting(Outlook), vec![meeting(Outlook)], vec![], true),
            (meeting(Outlook), vec![], vec![Outlook], true),
            (meeting(Outlook), vec![], vec![Google], false),
            (meeting(Google), vec![], vec![Google], true),
            (meeting(Google), vec![], vec![Outlook], false),
            // The poll does not read these calendars.
            (meeting(CalDav), vec![], vec![], true),
            (meeting(Ics), vec![], vec![], true),
            (meeting(OutlookOther), vec![], vec![], false),
            // One meeting in two calendars.
            (copies(&[Outlook, Google]), vec![], vec![], false),
            (copies(&[Outlook, OutlookOther]), vec![], vec![], false),
            (copies(&[Outlook, Google]), vec![], vec![Google], true),
            (copies(&[Outlook, CalDav]), vec![], vec![], true),
        ];
        for (in_grid, listed, failed, expected) in cases {
            let case = format!(
                "{:?} {:?}, {} listed, {failed:?} failed",
                in_grid.source,
                in_grid.sources,
                listed.len()
            );
            state(cx).update(cx, |state, cx| {
                state.set_grid_events(&[in_grid], false, cx);
                state.apply_agenda_load(poll(listed, &failed), cx);
                assert_eq!(reminds(state, cx), expected, "{case}");
            });
        }
    }

    #[gpui_kit::test]
    fn a_reminder_on_screen_goes_when_its_meeting_is_deleted(cx: &mut TestAppContext) {
        state(cx).update(cx, |state, cx| {
            state.set_grid_events(&[meeting(Outlook)], false, cx);
            assert!(reminds(state, cx));
            state.apply_agenda_load(poll(Vec::new(), &[]), cx);
            assert!(!reminds(state, cx));
        });
    }

    #[gpui_kit::test]
    fn a_poll_keeps_what_it_cannot_know_of(cx: &mut TestAppContext) {
        state(cx).update(cx, |state, cx| {
            let next_month = CalendarEvent {
                start: Utc::now() + Duration::days(30),
                end: Utc::now() + Duration::days(31),
                ..meeting(Outlook)
            };
            state.set_grid_events(std::slice::from_ref(&next_month), false, cx);
            state.apply_agenda_load(poll(Vec::new(), &[]), cx);
            assert_eq!(state.grid_events.events, [next_month]);

            let all_day = CalendarEvent {
                all_day: true,
                ..meeting(Outlook)
            };
            for kept in [all_day, meeting(OutlookOther), meeting(CalDav)] {
                state.set_grid_events(std::slice::from_ref(&kept), false, cx);
                state.apply_agenda_load(poll(Vec::new(), &[]), cx);
                assert_eq!(state.grid_events.events, [kept]);
            }

            // Created since, and read by the calendar when it was opened.
            state.set_grid_events(&[meeting(Outlook)], false, cx);
            assert!(reminds(state, cx));
        });
    }
}
