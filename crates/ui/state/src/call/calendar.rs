use std::sync::OnceLock;

use chatsvc::{CalendarEvent, ResponseType};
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
    let _ = store::merge_outlook_calendars(
        store,
        Some(vec![
            store::OutlookCalendarInfo::new("demo-holidays", "Holidays", false),
            store::OutlookCalendarInfo::new("demo-birthdays", "Birthdays", false),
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

    pub fn apply_calendar(&mut self, events: Vec<CalendarEvent>, cx: &mut Context<Self>) {
        // Agenda / reminders poll — must not replace the grid's events.
        // That window is only ~today+7d; overwriting wiped earlier days in the
        // visible week/month and made entries "vanish" after delete or poll.
        self.calendar_loads += 1;
        if self.calendar_events == events {
            return;
        }
        self.calendar_events = events;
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

    pub fn join_calendar_meeting(
        &mut self,
        join_url: Option<&str>,
        subject: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(url) = join_url {
            self.join_meeting_link(url, cx);
            if let Some(pending) = self.prejoin.as_mut() {
                pending.join.title = subject.to_owned();
            }
        }
    }

    pub fn open_meeting_chat(&mut self, thread_id: Option<&str>, cx: &mut Context<Self>) {
        let Some(thread_id) = thread_id else {
            return;
        };
        match selection_for(&self.sidebar, thread_id) {
            Some(selection @ Selection::Chat(_)) => self.select(selection, cx),
            _ => self.raise_notice(
                app_base::ui_locale::tr("calls.notice.no_meeting_chat"),
                None,
                cx,
            ),
        }
    }
}
