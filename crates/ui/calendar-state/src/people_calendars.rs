//! "People's calendars": colleagues from the Outlook calendar list, each drawn in its own
//! block of days beside the user's calendar. The list and the ticks live in the account.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::time::{Duration, Instant};

use chatsvc::outlook_people_calendars::{
    PeopleGroup, PeopleList, PersonCalendar, add_people_calendars, arrange_people_by_name,
    color_person_calendar, create_people_group, delete_people_group, error_summary,
    move_person_calendar, move_ticks_to_new_ids, read_people_calendars, remove_person_calendar,
    rename_people_group, restore_replaced_ids, select_only_person, select_people_calendars,
    select_people_group, step_people_group, step_person_calendar,
};
use chatsvc::{
    Calendar, CalendarEvent, CalendarSource, PersonSchedule, ScheduleItem, ShowAs,
    missing_permission,
};
use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};
use gpui_kit::{App, Context};
use tokio::sync::oneshot;

use crate::CalendarState;
use crate::backend::ConnectionState;
use crate::call::schedule::{Invitee, attendee_for};
use crate::call::week_grid::local_midnight;
use app_base::diagnostics::SessionDiagnostics;

/// The list changes rarely: ask again at most this often.
const LIST_REFRESH: Duration = Duration::from_secs(10 * 60);
/// Graph's limit for one `getSchedule` request.
const SCHEDULES_PER_REQUEST: usize = 20;
/// Below Graph's limit of 62 days for one `getSchedule` request; the agenda shows more.
const DAYS_PER_REQUEST: i64 = 56;
const CACHE_KEY: &str = "people_calendars";
/// Ids a colour change replaced whose tick has not moved to the new one yet.
const REPLACED_KEY: &str = "people_calendars_replaced";
/// Waits before the list is read again when that failed after a change that was not saved: until
/// then the list shows a tick the account does not have.
const LIST_RETRIES: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(20),
    Duration::from_secs(60),
];
/// `account_id` of a colleague's entries.
const PERSON_ACCOUNT: &str = "person";

/// The colours Teams offers for a calendar.
pub const PERSON_COLORS: [u32; 15] = [
    0x0000_78d4,
    0x0000_cc6a,
    0x00f7_630c,
    0x00b1_46c2,
    0x00fd_e300,
    0x0003_8387,
    0x00d1_3438,
    0x0000_99bc,
    0x00bf_0077,
    0x0010_7c10,
    0x008e_562e,
    0x005c_2e91,
    0x0069_797e,
    0x00a4_262c,
    0x0000_27b4,
];

type Range = (DateTime<Utc>, DateTime<Utc>);

#[derive(Debug, Clone, Default)]
pub struct PersonWeek {
    pub events: Vec<CalendarEvent>,
    /// The person's calendar did not load. The earlier events stay when only the request failed.
    pub failed: bool,
    /// The days the entries were asked for.
    range: Option<Range>,
}

impl PersonWeek {
    fn covers(&self, (from, to): Range) -> bool {
        self.range
            .is_some_and(|(first, last)| first <= from && last >= to)
    }
}

#[derive(Debug, Default)]
pub struct PeopleCalendars {
    pub list: PeopleList,
    /// The last read of the list failed; an earlier list stays.
    pub list_failed: bool,
    weeks: HashMap<String, PersonWeek>,
    /// The days the grid shows.
    wanted: Option<Range>,
    /// How many of `LIST_RETRIES` were used; `None` when no change failed.
    list_retries: Option<usize>,
    listed: Option<Instant>,
    /// Counts the user's ticks: a list asked for before the last one is out of date.
    changes: u64,
    /// Ticks on their way to the account, which still answers with the old ones.
    saving: usize,
    /// Closes when the newest change is saved or has failed.
    last_save: Option<oneshot::Receiver<()>>,
    request: u64,
    /// Counts "Show this only": only the end of the newest one may show the own calendars again.
    only_request: u64,
    /// Number of the "Show this only" that hid the own calendars, until it or a later one is
    /// saved.
    pub(crate) hidden_by_only: Option<u64>,
}

impl PeopleCalendars {
    /// Call it after the own calendars are hidden; `own_shown` is how they were before. When an
    /// earlier choice had hidden them, that one stays named.
    fn only_started(&mut self, own_shown: bool) -> u64 {
        self.only_request += 1;
        if own_shown {
            self.hidden_by_only = Some(self.only_request);
        }
        self.only_request
    }

    /// True when the own calendars must show again: the newest choice failed.
    pub(crate) fn only_ended(&mut self, request: u64, failed: bool) -> bool {
        if !failed {
            // Saved, so a later choice that fails leaves them hidden. An older choice says
            // nothing about a hiding that came after it.
            self.hidden_by_only = self.hidden_by_only.filter(|&hidden_by| request < hidden_by);
            return false;
        }
        request == self.only_request && self.hidden_by_only.take().is_some()
    }

    pub fn selected(&self) -> impl Iterator<Item = &PersonCalendar> {
        self.list.people.iter().filter(|person| person.selected)
    }

    pub fn week(&self, id: &str) -> Option<&PersonWeek> {
        self.weeks.get(id)
    }

    /// True while the shown days of a person are still being asked for: they would look free.
    pub fn loading(&self, id: &str) -> bool {
        self.week(id).is_none_or(|week| {
            self.wanted
                .is_some_and(|wanted| !week.failed && !week.covers(wanted))
        })
    }

    /// True for a colleague's entry that is gone or reads differently now, or whose calendar is
    /// no longer shared. Entries have no id of their own, so the content tells them apart.
    pub fn outdated(&self, event: &CalendarEvent) -> bool {
        if event.account_id.as_deref() != Some(PERSON_ACCOUNT) {
            return false;
        }
        let Some(id) = event.calendar_id.as_deref() else {
            return false;
        };
        // Removed, or listed under a new id after a colour change.
        if !self.list.people.iter().any(|person| person.id == id) {
            return true;
        }
        let Some(week) = self.week(id) else {
            return false;
        };
        if week.failed && week.events.is_empty() {
            return true;
        }
        // Other days than the entry's say nothing about it.
        let asked = week
            .range
            .is_some_and(|(from, to)| event.start < to && event.end > from);
        asked
            && !week.events.iter().any(|known| {
                known.start == event.start
                    && known.end == event.end
                    && known.show_as == event.show_as
                    && known.subject == event.subject
                    && known.location == event.location
            })
    }

    /// One colour per person, in list order. "Automatic" takes the colours nobody picked, so
    /// people stay apart where their calendars share a grid. It goes by address, so a person
    /// keeps the colour when the list is sorted. The teams of the org chart come last, and somebody
    /// who is in the own list too has the colour from there.
    pub fn colors(&self) -> Vec<u32> {
        let people = &self.list.people;
        let picked: Vec<u32> = people.iter().filter_map(|person| person.color).collect();
        let mut free: Vec<u32> = PERSON_COLORS
            .into_iter()
            .filter(|color| !picked.contains(color))
            .collect();
        if free.is_empty() {
            free = PERSON_COLORS.to_vec();
        }
        let mut automatic: Vec<usize> = (0..people.len())
            .filter(|&index| people[index].color.is_none())
            .collect();
        let in_team = |index: usize| self.list.in_org_team(&people[index].group);
        automatic.sort_by_key(|&index| (in_team(index), &people[index].email));
        let mut colors: Vec<u32> = people
            .iter()
            .map(|person| person.color.unwrap_or_default())
            .collect();
        let mut taken = 0;
        for index in automatic {
            let in_own_list = in_team(index)
                .then(|| {
                    (0..people.len()).find(|&other| {
                        !in_team(other)
                            && people[other]
                                .email
                                .eq_ignore_ascii_case(&people[index].email)
                    })
                })
                .flatten();
            colors[index] = in_own_list.map_or(free[taken % free.len()], |other| colors[other]);
            taken += usize::from(in_own_list.is_none());
        }
        colors
    }

    fn add_demo(&mut self, added: &[Invitee]) {
        for new in added {
            let known = self
                .list
                .people
                .iter_mut()
                .find(|person| person.name == new.name);
            if let Some(person) = known {
                person.selected = true;
                continue;
            }
            self.list.add_person(PersonCalendar {
                id: format!("demo-{}", new.user_id),
                name: new.name.clone(),
                email: new.mail.clone().unwrap_or_default(),
                color: None,
                selected: true,
                group: DEMO_PEOPLE.to_owned(),
                order: String::new(),
            });
        }
    }

    fn list_due(&self) -> bool {
        self.saving == 0
            && self
                .listed
                .is_none_or(|listed| listed.elapsed() >= LIST_REFRESH)
    }

    /// Puts a change behind the ones before it, so the account gets them in the order of the
    /// clicks. Call it before the change is spawned: tasks do not start in order. The next one
    /// starts when the sender is dropped, after the outcome shows: outcomes keep the order too.
    fn in_order<T, F>(
        &mut self,
        save: F,
    ) -> impl Future<Output = (T, oneshot::Sender<()>)> + Send + use<T, F>
    where
        F: Future<Output = T> + Send + 'static,
    {
        let (done, saved) = oneshot::channel::<()>();
        let before = self.last_save.replace(saved);
        async move {
            if let Some(before) = before {
                // Answers with an error once the sender is dropped, also after a panic.
                let _ = before.await;
            }
            (save.await, done)
        }
    }

    /// Ends the saving of a change. True when the list must be read again to show what the
    /// account has; while another change is saving, that one's end asks for it.
    fn saved(&mut self, list_again: bool) -> bool {
        self.saving -= 1;
        if list_again {
            self.listed = None;
        }
        self.saving == 0 && self.listed.is_none()
    }

    /// The wait before a list that did not load is read again; `None` when no change failed or
    /// after the last try.
    fn list_retry(&mut self) -> Option<Duration> {
        let used = self.list_retries.as_mut()?;
        let wait = LIST_RETRIES.get(*used).copied();
        *used += 1;
        wait
    }

    /// Sets the ticks and returns what changed, for the account.
    fn select(&mut self, on: impl Fn(&PersonCalendar) -> bool) -> Vec<(String, bool)> {
        let mut changed = Vec::new();
        for person in &mut self.list.people {
            let wanted = on(person);
            if person.selected != wanted {
                person.selected = wanted;
                changed.push((person.id.clone(), wanted));
            }
        }
        changed
    }
}

/// A change of the list on its way to the account.
enum PeopleChange {
    Ticks(Vec<(String, bool)>),
    GroupTick {
        group: String,
        on: bool,
    },
    /// "Show this only", with its number.
    Only {
        id: String,
        request: u64,
    },
    Color(String, Option<u32>),
    Remove(String),
    Step {
        id: String,
        up: bool,
    },
    Move {
        id: String,
        group: String,
    },
    Arrange(String),
    NewGroup(String),
    RenameGroup {
        group: String,
        name: String,
    },
    DeleteGroup(String),
    StepGroup {
        group: String,
        up: bool,
    },
}

impl PeopleChange {
    async fn save(self, session: &session::Session, store: &store::Store) -> chatsvc::Result<()> {
        match self {
            PeopleChange::Ticks(changed) => select_people_calendars(session, &changed).await,
            PeopleChange::GroupTick { group, on } => select_people_group(session, &group, on).await,
            PeopleChange::Only { id, .. } => select_only_person(session, &id).await,
            PeopleChange::Color(id, color) => {
                let remember = |ids: &BTreeMap<String, String>| save_replaced(store, ids);
                color_person_calendar(session, &id, color, remember).await
            }
            PeopleChange::Remove(id) => remove_person_calendar(session, &id).await,
            PeopleChange::Step { id, up } => step_person_calendar(session, &id, up).await,
            PeopleChange::Move { id, group } => move_person_calendar(session, &id, &group).await,
            PeopleChange::Arrange(group) => arrange_people_by_name(session, &group).await,
            PeopleChange::NewGroup(name) => create_people_group(session, &name).await,
            PeopleChange::RenameGroup { group, name } => {
                rename_people_group(session, &group, &name).await
            }
            PeopleChange::DeleteGroup(group) => delete_people_group(session, &group).await,
            PeopleChange::StepGroup { group, up } => step_people_group(session, &group, up).await,
        }
    }
}

/// The session outlives a lost connection. `Connecting` is the time before the first sync, when
/// requests already work.
fn takes_changes(connection: &ConnectionState) -> bool {
    matches!(
        connection,
        ConnectionState::Online | ConnectionState::Connecting
    )
}

/// A person's entries as read-only calendar events.
fn person_events(person: &PersonCalendar, items: &[ScheduleItem]) -> Vec<CalendarEvent> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| CalendarEvent {
            object_id: format!("person-{}-{index}", person.id),
            subject: item
                .subject
                .clone()
                .unwrap_or_else(|| status_text(item.show_as)),
            start: item.start,
            end: item.end,
            show_as: item.show_as,
            location: item.location.clone(),
            source: CalendarSource::OutlookOther,
            sources: vec![CalendarSource::OutlookOther],
            account_id: Some(PERSON_ACCOUNT.to_owned()),
            calendar_id: Some(person.id.clone()),
            ..CalendarEvent::default()
        })
        .collect()
}

fn status_text(show_as: ShowAs) -> String {
    app_base::ui_locale::tr(match show_as {
        ShowAs::Free => "calls.meeting.show_as_free",
        ShowAs::Tentative => "calls.meeting.show_as_tentative",
        ShowAs::OutOfOffice => "calls.meeting.show_as_out_of_office",
        ShowAs::WorkingElsewhere => "calls.meeting.show_as_working_elsewhere",
        ShowAs::Busy => "calls.meeting.show_as_busy",
    })
}

/// The person's entries. An answer without them clears the earlier ones: the person may have
/// stopped sharing.
fn person_week(person: &PersonCalendar, schedules: &[PersonSchedule]) -> PersonWeek {
    let schedule = schedules.iter().find(|schedule| {
        schedule.error.is_none() && schedule.email.eq_ignore_ascii_case(&person.email)
    });
    PersonWeek {
        events: schedule.map_or_else(Vec::new, |schedule| person_events(person, &schedule.items)),
        failed: schedule.is_none(),
        range: None,
    }
}

fn request_ranges((from, to): Range) -> Vec<Range> {
    let step = chrono::Duration::days(DAYS_PER_REQUEST);
    let mut ranges = Vec::new();
    let mut start = from;
    while start < to {
        let end = to.min(start + step);
        ranges.push((start, end));
        start = end;
    }
    ranges
}

async fn read_schedules(
    calendar: &Calendar,
    emails: &[String],
    range: Range,
) -> chatsvc::Result<Vec<PersonSchedule>> {
    let mut joined: Vec<PersonSchedule> = Vec::new();
    for (from, to) in request_ranges(range) {
        for part in calendar.schedules(emails, from, to).await? {
            add_part(&mut joined, part);
        }
    }
    Ok(joined)
}

/// An entry over the border of two requests is in both answers.
fn add_part(joined: &mut Vec<PersonSchedule>, part: PersonSchedule) {
    let Some(known) = joined.iter_mut().find(|known| known.email == part.email) else {
        joined.push(part);
        return;
    };
    for item in part.items {
        if !known.items.contains(&item) {
            known.items.push(item);
        }
    }
    known.error = known.error.take().or(part.error);
}

/// One result per person; `None` when the request failed, which says nothing about the person.
async fn fetch_weeks(
    calendar: &Calendar,
    people: &[PersonCalendar],
    range: Range,
    log: &SessionDiagnostics,
) -> Vec<(String, Option<PersonWeek>)> {
    let mut weeks = Vec::with_capacity(people.len());
    for chunk in people.chunks(SCHEDULES_PER_REQUEST) {
        let emails: Vec<String> = chunk.iter().map(|person| person.email.clone()).collect();
        let schedules = match read_schedules(calendar, &emails, range).await {
            Ok(schedules) => Some(schedules),
            Err(error) => {
                log.record(format!(
                    "calendar: people not loaded: {}",
                    error_summary(&error)
                ));
                // Refused, not failed: the earlier entries go, as for a single person.
                missing_permission(&error).then(Vec::new)
            }
        };
        weeks.extend(chunk.iter().map(|person| {
            let week = schedules
                .as_ref()
                .map(|schedules| person_week(person, schedules));
            (person.id.clone(), week)
        }));
    }
    weeks
}

impl CalendarState {
    /// Reads the list when it is due and the ticked people's days of the visible range.
    pub(crate) fn load_people_calendars(&mut self, range: Range, cx: &mut Context<Self>) {
        self.people_calendars.wanted = Some(range);
        let Some(engine) = self.engine(cx) else {
            return;
        };
        let replaced = match self.people_calendars.listed {
            None => cached_replaced(&self.store),
            Some(_) => BTreeMap::new(),
        };
        if self.people_calendars.listed.is_none() && self.people_calendars.list.people.is_empty() {
            self.people_calendars.list = cached_people(&self.store);
        }
        let known = self.people_calendars.list.people.clone();
        let list_due = self.people_calendars.list_due();
        self.people_calendars.request += 1;
        let (request, changes) = (self.people_calendars.request, self.people_calendars.changes);
        let (store, read_only) = (self.store.clone(), self.mode.read_only);
        let log = self.diagnostics.clone();
        let receiver = crate::runtime::spawn(async move {
            let session = engine.remote().session();
            if !replaced.is_empty() {
                restore_replaced_ids(replaced).await;
                let remember = |ids: &BTreeMap<String, String>| save_replaced(&store, ids);
                if !read_only && let Err(error) = move_ticks_to_new_ids(session, remember).await {
                    // Kept for the next start; any change of a tick repairs it too.
                    log.record(format!(
                        "calendar: ticks not moved to new ids: {}",
                        error_summary(&error)
                    ));
                }
            }
            let listed = if list_due {
                match read_people_calendars(session).await {
                    Ok(people) => Some(people),
                    Err(error) => {
                        log.record(format!(
                            "calendar: people's calendars not listed: {}",
                            error_summary(&error)
                        ));
                        None
                    }
                }
            } else {
                None
            };
            let ticked: Vec<PersonCalendar> = listed
                .as_ref()
                .map_or(&known, |list| &list.people)
                .iter()
                .filter(|person| person.selected)
                .cloned()
                .collect();
            let weeks = fetch_weeks(&Calendar::new(session), &ticked, range, &log).await;
            (listed, weeks)
        });
        cx.spawn(async move |this, cx| {
            let Ok((listed, weeks)) = receiver.await else {
                return;
            };
            this.update(cx, |state, cx| {
                let calendars = &mut state.people_calendars;
                // A tick made meanwhile started its own load.
                if calendars.request != request {
                    return;
                }
                let mut retry = None;
                if list_due {
                    calendars.list_failed = listed.is_none();
                    if calendars.list_failed {
                        retry = calendars.list_retry();
                    } else {
                        calendars.list_retries = None;
                    }
                }
                if let Some(people) = listed.filter(|_| calendars.changes == changes) {
                    calendars.list = people;
                    let people = &calendars.list.people;
                    calendars
                        .weeks
                        .retain(|id, _| people.iter().any(|person| person.id == *id));
                    calendars.listed = Some(Instant::now());
                    save_people(&state.store, &calendars.list);
                }
                for (id, week) in weeks {
                    let known = calendars.weeks.entry(id).or_default();
                    match week {
                        Some(week) => *known = week,
                        None => known.failed = true,
                    }
                    known.range = Some(range);
                }
                cx.notify();
                if let Some(wait) = retry {
                    state.list_people_again(wait, request, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Reads the list again after `wait`, unless another load was started meanwhile.
    fn list_people_again(&mut self, wait: Duration, request: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |state, cx| {
                let calendars = &state.people_calendars;
                if calendars.request == request
                    && let Some(range) = calendars.wanted
                {
                    state.load_people_calendars(range, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn toggle_person_calendar(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.can_change_people(cx) {
            return;
        }
        let ticks = self
            .people_calendars
            .select(|person| person.selected != (person.id == id));
        self.save_ticks(PeopleChange::Ticks(ticks), cx);
    }

    /// Group check box: everyone in the group on or off.
    pub fn select_people_group(&mut self, group: &str, on: bool, cx: &mut Context<Self>) {
        if !self.can_change_people(cx) {
            return;
        }
        self.people_calendars.select(|person| {
            if person.group == group {
                on
            } else {
                person.selected
            }
        });
        // Not the people themselves, and also when the group looks empty: a tick or a move made
        // just before may still fail.
        let group = group.to_owned();
        self.save_ticks(PeopleChange::GroupTick { group, on }, cx);
    }

    /// "Show this only": this person stays, every other calendar goes off.
    pub fn show_only_person_calendar(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.can_change_people(cx) {
            return;
        }
        let own_shown = self.own_calendars_shown();
        // `save_prefs` keeps it only once the account has the tick: after a quit in between,
        // nobody would show.
        self.calendar_prefs.own_hidden |= own_shown;
        let request = self.people_calendars.only_started(own_shown);
        self.people_calendars.select(|person| person.id == id);
        self.people_calendars.changes += 1;
        cx.notify();
        let id = id.to_owned();
        self.save_people_change(PeopleChange::Only { id, request }, cx);
        self.load_calendar_week(cx);
    }

    /// Asked before a change shows, so the list never has one the account cannot get.
    fn can_change_people(&mut self, cx: &mut Context<Self>) -> bool {
        let refusal = self.people_refusal(cx);
        if let Some(key) = refusal {
            self.raise_notice(app_base::ui_locale::tr(key), cx);
        }
        refusal.is_none()
    }

    /// The text that says why the account cannot take a change now.
    fn people_refusal(&self, cx: &App) -> Option<&'static str> {
        if self.mode.demo {
            return None;
        }
        if self.mode.read_only {
            return Some("calls.notice.read_only");
        }
        let connected = self.app.upgrade().is_some_and(|app| {
            let app = app.read(cx);
            app.engine.is_some() && takes_changes(&app.connection)
        });
        (!connected).then_some("calls.notice.not_connected")
    }

    /// Saves ticks the list already shows and loads the days of who is new.
    fn save_ticks(&mut self, change: PeopleChange, cx: &mut Context<Self>) {
        self.people_calendars.changes += 1;
        cx.notify();
        if self.mode.demo {
            self.load_calendar_week(cx);
            return;
        }
        self.save_people_change(change, cx);
        self.load_calendar_week(cx);
    }

    /// `None` is "Automatic".
    pub fn color_person_calendar(&mut self, id: &str, color: Option<u32>, cx: &mut Context<Self>) {
        if !self.can_change_people(cx) {
            return;
        }
        let people = &mut self.people_calendars.list.people;
        let Some(person) = people
            .iter_mut()
            .find(|person| person.id == id && person.color != color)
        else {
            return;
        };
        person.color = color;
        self.people_calendars.changes += 1;
        cx.notify();
        self.save_people_change(PeopleChange::Color(id.to_owned(), color), cx);
    }

    pub fn remove_person_calendar(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.can_change_people(cx) {
            return;
        }
        self.people_calendars.list.remove_person(id);
        self.people_calendars.weeks.remove(id);
        self.people_calendars.changes += 1;
        cx.notify();
        self.save_people_change(PeopleChange::Remove(id.to_owned()), cx);
    }

    pub fn step_person_calendar(&mut self, id: &str, up: bool, cx: &mut Context<Self>) {
        let id = id.to_owned();
        self.change_people(
            |list| list.step_person(&id, up),
            PeopleChange::Step { id: id.clone(), up },
            cx,
        );
    }

    pub fn move_person_calendar(&mut self, id: &str, group: &str, cx: &mut Context<Self>) {
        let change = PeopleChange::Move {
            id: id.to_owned(),
            group: group.to_owned(),
        };
        self.change_people(|list| list.move_person(id, group), change, cx);
    }

    pub fn arrange_people_by_name(&mut self, group: &str, cx: &mut Context<Self>) {
        let change = PeopleChange::Arrange(group.to_owned());
        self.change_people(|list| list.arrange_by_name(group), change, cx);
    }

    pub fn step_people_group(&mut self, group: &str, up: bool, cx: &mut Context<Self>) {
        let change = PeopleChange::StepGroup {
            group: group.to_owned(),
            up,
        };
        self.change_people(|list| list.step_group(group, up), change, cx);
    }

    /// The account gives a new group its id, so it shows once it is saved.
    pub fn create_people_group(&mut self, name: &str, cx: &mut Context<Self>) {
        let demo = self.mode.demo;
        let change = PeopleChange::NewGroup(name.to_owned());
        self.change_people(
            |list| {
                if demo {
                    list.groups.push(PeopleGroup {
                        guid: format!("demo-group-{}", list.groups.len()),
                        name: name.to_owned(),
                        custom: true,
                        ..PeopleGroup::default()
                    });
                }
            },
            change,
            cx,
        );
    }

    pub fn rename_people_group(&mut self, group: &str, name: &str, cx: &mut Context<Self>) {
        let change = PeopleChange::RenameGroup {
            group: group.to_owned(),
            name: name.to_owned(),
        };
        self.change_people(
            |list| {
                if let Some(known) = list.groups.iter_mut().find(|known| known.guid == group) {
                    name.clone_into(&mut known.name);
                }
            },
            change,
            cx,
        );
    }

    pub fn delete_people_group(&mut self, group: &str, cx: &mut Context<Self>) {
        let change = PeopleChange::DeleteGroup(group.to_owned());
        self.change_people(
            |list| list.groups.retain(|known| known.guid != group),
            change,
            cx,
        );
    }

    /// Shows a change of the list at once and saves it.
    fn change_people(
        &mut self,
        show: impl FnOnce(&mut PeopleList),
        change: PeopleChange,
        cx: &mut Context<Self>,
    ) {
        if !self.can_change_people(cx) {
            return;
        }
        show(&mut self.people_calendars.list);
        self.people_calendars.changes += 1;
        cx.notify();
        self.save_people_change(change, cx);
    }

    /// Saves a change the list already shows.
    fn save_people_change(&mut self, change: PeopleChange, cx: &mut Context<Self>) {
        if self.mode.demo {
            return;
        }
        save_people(&self.store, &self.people_calendars.list);
        let Some(engine) = self.engine(cx).filter(|_| !self.mode.read_only) else {
            return;
        };
        // Everything but a tick can give an entry a new id, change key or order.
        let list_again = !matches!(change, PeopleChange::Ticks(_));
        let only = match &change {
            PeopleChange::Only { request, .. } => Some(*request),
            _ => None,
        };
        self.people_calendars.saving += 1;
        let store = self.store.clone();
        let save = self
            .people_calendars
            .in_order(async move { change.save(engine.remote().session(), &store).await });
        let saving = crate::runtime::spawn(save);
        cx.spawn(async move |this, cx| {
            let saved = saving.await;
            this.update(cx, |state, cx| {
                let failed = match &saved {
                    Ok((Err(error), _)) => {
                        state.diagnostics.record(format!(
                            "calendar: people's calendars not saved: {}",
                            error_summary(error)
                        ));
                        state.people_calendars.list_retries = Some(0);
                        state.raise_notice(
                            app_base::ui_locale::tr("calendar.view.people_not_saved"),
                            cx,
                        );
                        true
                    }
                    _ => false,
                };
                if let Some(only) = only {
                    if state.people_calendars.only_ended(only, failed) {
                        state.show_own_calendars(cx);
                    } else if !failed {
                        state.save_prefs();
                    }
                }
                if state.people_calendars.saved(failed || list_again) {
                    state.load_calendar_week(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// "Add from directory": puts people on the list, ticked. Answers once the account has them.
    pub fn add_people_calendars(
        &mut self,
        people: Vec<Invitee>,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Result<(), String>> {
        let (sender, receiver) = oneshot::channel();
        if self.mode.demo {
            self.people_calendars.add_demo(&people);
            self.load_calendar_week(cx);
            let _ = sender.send(Ok(()));
            return receiver;
        }
        let refusal = self.people_refusal(cx);
        let Some(engine) = self.engine(cx).filter(|_| refusal.is_none()) else {
            let key = refusal.unwrap_or("calls.notice.not_connected");
            let _ = sender.send(Err(app_base::ui_locale::tr(key)));
            return receiver;
        };
        self.people_calendars.saving += 1;
        let log = self.diagnostics.clone();
        let save = self.people_calendars.in_order(async move {
            let session = engine.remote().session();
            let graph = graph::Graph::new(session.clone());
            let mut added = Vec::with_capacity(people.len());
            for person in &people {
                let looked_up = match person.mail {
                    Some(_) => None,
                    None => graph.user_mail(&person.user_id).await.ok().flatten(),
                };
                let found = attendee_for(person, looked_up)?;
                added.push((found.name, found.address));
            }
            add_people_calendars(session, &added)
                .await
                .map_err(|error| {
                    log.record(format!(
                        "calendar: people not added: {}",
                        error_summary(&error)
                    ));
                    app_base::ui_locale::tr("calendar.view.people_not_saved")
                })
        });
        let saving = crate::runtime::spawn(save);
        cx.spawn(async move |this, cx| {
            let saved = saving.await;
            this.update(cx, |state, cx| {
                state.people_calendars.saving -= 1;
                // Some can be added although another one failed.
                state.people_calendars.changes += 1;
                state.people_calendars.listed = None;
                if matches!(&saved, Ok((Err(_), _))) {
                    state.people_calendars.list_retries = Some(0);
                }
                state.load_calendar_week(cx);
            })
            .ok();
            if let Ok((outcome, _done)) = saved {
                let _ = sender.send(outcome);
            }
        })
        .detach();
        receiver
    }

    pub(crate) fn load_demo_people(&mut self, monday: NaiveDate) {
        let calendars = &mut self.people_calendars;
        if calendars.list.people.is_empty() {
            calendars.list = demo_list();
        }
        for person in calendars.list.people.clone() {
            let events = person_events(&person, &demo_items(&person.id, monday, Local));
            calendars.weeks.insert(
                person.id,
                PersonWeek {
                    events,
                    ..PersonWeek::default()
                },
            );
        }
    }
}

fn cached_people(store: &store::Store) -> PeopleList {
    store
        .meta(CACHE_KEY)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn cached_replaced(store: &store::Store) -> BTreeMap<String, String> {
    store
        .meta(REPLACED_KEY)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_replaced(store: &store::Store, ids: &BTreeMap<String, String>) {
    let text = serde_json::to_string(ids).unwrap_or_default();
    if let Err(error) = store.set_meta(REPLACED_KEY, &text) {
        log::warn!("replaced ids of people's calendars not kept: {error}");
    }
}

fn save_people(store: &store::Store, people: &PeopleList) {
    let saved = serde_json::to_string(people)
        .map_err(|error| error.to_string())
        .and_then(|text| {
            store
                .set_meta(CACHE_KEY, &text)
                .map_err(|error| error.to_string())
        });
    if let Err(error) = saved {
        log::warn!("people's calendars not cached: {error}");
    }
}

const DEMO_PEOPLE: &str = "demo-people";
const DEMO_OTHER: &str = "demo-other";
const DEMO_TEAM: &str = "demo-team";

fn demo_list() -> PeopleList {
    PeopleList {
        groups: vec![
            PeopleGroup {
                guid: DEMO_PEOPLE.to_owned(),
                ..PeopleGroup::default()
            },
            PeopleGroup {
                guid: DEMO_OTHER.to_owned(),
                outlook_other: true,
                ..PeopleGroup::default()
            },
            PeopleGroup {
                guid: DEMO_TEAM.to_owned(),
                name: "Team: Lea Schneider".to_owned(),
                org_team: true,
                ..PeopleGroup::default()
            },
        ],
        people: demo_people(),
        on_premises: false,
    }
}

fn demo_people() -> Vec<PersonCalendar> {
    [
        ("mara", "Mara Lindqvist", Some(0x0000_78d4), DEMO_PEOPLE),
        ("jonas", "Jonas Ortega", Some(0x0000_cc6a), DEMO_PEOPLE),
        ("priya", "Priya Nair", None, DEMO_PEOPLE),
        ("lena", "Lena Brandt", None, DEMO_PEOPLE),
        ("sofia", "Sofia Marin", None, DEMO_OTHER),
        ("lea", "Lea Schneider", None, DEMO_TEAM),
        ("tobias", "Tobias Klein", None, DEMO_TEAM),
    ]
    .into_iter()
    .map(|(id, name, color, group)| PersonCalendar {
        id: format!("demo-{id}"),
        name: name.to_owned(),
        email: format!("{}@example.com", name.to_lowercase().replace(' ', ".")),
        color,
        selected: false,
        group: group.to_owned(),
        order: String::new(),
    })
    .collect()
}

fn demo_items<Tz: TimeZone + Copy>(id: &str, monday: NaiveDate, zone: Tz) -> Vec<ScheduleItem> {
    // Day, start minute, length, look, shared subject.
    let slots: &[(i64, i64, i64, ShowAs, Option<&str>)] = match id {
        "demo-mara" => &[
            (0, 9 * 60, 90, ShowAs::Busy, None),
            (1, 13 * 60, 60, ShowAs::Tentative, None),
            (2, 10 * 60, 60, ShowAs::Busy, None),
            (2, 10 * 60 + 30, 60, ShowAs::Tentative, None),
            (3, 14 * 60, 30, ShowAs::Free, None),
            (4, 9 * 60, 8 * 60, ShowAs::OutOfOffice, None),
        ],
        "demo-jonas" => &[
            (0, 11 * 60, 60, ShowAs::Busy, Some("Release review")),
            (1, 9 * 60, 120, ShowAs::WorkingElsewhere, None),
            (3, 13 * 60, 120, ShowAs::Busy, Some("Vendor workshop")),
        ],
        _ => &[(1, 10 * 60, 60, ShowAs::Busy, None)],
    };
    slots
        .iter()
        .map(|&(day, minute, length, show_as, subject)| {
            let start = local_midnight(monday + chrono::Duration::days(day), zone)
                + chrono::Duration::minutes(minute);
            ScheduleItem {
                start,
                end: start + chrono::Duration::minutes(length),
                show_as,
                subject: subject.map(str::to_owned),
                location: None,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    fn calendars() -> PeopleCalendars {
        PeopleCalendars {
            list: demo_list(),
            ..PeopleCalendars::default()
        }
    }

    /// The seven days from a day in November 2026.
    fn days(first: u32) -> Range {
        let from = Utc.with_ymd_and_hms(2026, 11, first, 0, 0, 0).unwrap();
        (from, from + chrono::Duration::days(7))
    }

    #[test]
    fn a_long_range_is_asked_for_in_parts_and_joined_without_doubles() {
        let (from, _) = days(1);
        let to = from + chrono::Duration::days(130);
        let parts = request_ranges((from, to));
        assert_eq!(parts.len(), 3);
        assert_eq!((parts[0].0, parts[2].1), (from, to));
        assert!(parts.windows(2).all(|pair| pair[0].1 == pair[1].0));

        let item = |day| ScheduleItem {
            start: from + chrono::Duration::days(day),
            end: from + chrono::Duration::days(day + 1),
            show_as: ShowAs::Busy,
            subject: None,
            location: None,
        };
        let part = |items| PersonSchedule {
            email: "mara@example.com".to_owned(),
            busy: Vec::new(),
            items,
            error: None,
        };
        let mut joined = Vec::new();
        add_part(&mut joined, part(vec![item(1), item(56)]));
        add_part(&mut joined, part(vec![item(56), item(60)]));
        assert_eq!(joined, [part(vec![item(1), item(56), item(60)])]);
    }

    #[test]
    fn a_person_loads_until_the_shown_days_are_there() {
        let mut people = calendars();
        assert!(people.loading("demo-mara"));
        let week = PersonWeek {
            range: Some(days(16)),
            ..PersonWeek::default()
        };
        people.weeks.insert("demo-mara".to_owned(), week);
        people.wanted = Some(days(16));
        assert!(!people.loading("demo-mara"));
        // One day of the loaded week, then the next week.
        let (monday, _) = days(16);
        people.wanted = Some((monday, monday + chrono::Duration::days(1)));
        assert!(!people.loading("demo-mara"));
        people.wanted = Some(days(23));
        assert!(people.loading("demo-mara"));
        // A failure has its own mark.
        people.weeks.get_mut("demo-mara").unwrap().failed = true;
        assert!(!people.loading("demo-mara"));
    }

    #[test]
    fn a_list_that_does_not_load_is_read_again_only_after_a_failed_change() {
        let mut people = calendars();
        assert_eq!(people.list_retry(), None);
        people.list_retries = Some(0);
        let waits: Vec<_> = std::iter::from_fn(|| people.list_retry()).collect();
        assert_eq!(waits, LIST_RETRIES);
    }

    #[test]
    fn ids_a_colour_change_replaced_survive_a_restart() {
        let store = store::Store::open_in_memory().unwrap();
        let ids = BTreeMap::from([("old".to_owned(), "new".to_owned())]);
        save_replaced(&store, &ids);
        assert_eq!(cached_replaced(&store), ids);
        save_replaced(&store, &BTreeMap::new());
        assert!(cached_replaced(&store).is_empty());
    }

    #[test]
    fn only_real_changes_go_to_the_account() {
        let mut people = calendars();
        people.select(|person| person.id == "demo-mara" || person.id == "demo-jonas");
        let changed = people.select(|person| person.id == "demo-priya");
        assert_eq!(
            changed,
            [
                ("demo-mara".to_owned(), false),
                ("demo-jonas".to_owned(), false),
                ("demo-priya".to_owned(), true)
            ]
        );
        assert!(people.select(|person| person.id == "demo-priya").is_empty());
        assert_eq!(people.selected().count(), 1);
    }

    #[test]
    fn a_persons_entries_are_read_only_and_show_the_status_without_a_subject() {
        let person = &demo_people()[1];
        let monday = NaiveDate::from_ymd_opt(2026, 11, 16).unwrap();
        let offset = FixedOffset::east_opt(3600).unwrap();
        let events = person_events(person, &demo_items(&person.id, monday, offset));
        assert_eq!(events[0].subject, "Release review");
        assert_eq!(events[1].subject, status_text(ShowAs::WorkingElsewhere));
        assert!(events.iter().all(|event| event.source.is_read_only()));
        assert_ne!(events[0].object_id, events[1].object_id);
    }

    #[test]
    fn a_missing_or_refused_schedule_is_a_failure_not_an_empty_week() {
        let person = &demo_people()[0];
        let schedule = |error: Option<&str>| PersonSchedule {
            email: person.email.to_uppercase(),
            busy: Vec::new(),
            items: Vec::new(),
            error: error.map(str::to_owned),
        };
        assert!(!person_week(person, &[schedule(None)]).failed);
        let refused = PersonSchedule {
            items: demo_items(
                &person.id,
                NaiveDate::from_ymd_opt(2026, 11, 16).unwrap(),
                FixedOffset::east_opt(0).unwrap(),
            ),
            ..schedule(Some("not found"))
        };
        for schedules in [vec![refused], Vec::new()] {
            let week = person_week(person, &schedules);
            assert!(week.failed && week.events.is_empty());
        }
    }

    #[test]
    fn an_open_card_closes_when_its_entry_changed_or_is_no_longer_shared() {
        let person = &demo_people()[1];
        let monday = NaiveDate::from_ymd_opt(2026, 11, 16).unwrap();
        let offset = FixedOffset::east_opt(0).unwrap();
        let events = person_events(person, &demo_items(&person.id, monday, offset));
        let own = CalendarEvent::default();
        let mut people = calendars();
        let mut outdated = |events: Vec<CalendarEvent>, failed, week, event: &CalendarEvent| {
            let range = Some(days(week));
            let week = PersonWeek {
                events,
                failed,
                range,
            };
            people.weeks.insert(person.id.clone(), week);
            people.outdated(event)
        };
        assert!(outdated(Vec::new(), true, 16, &events[0]));
        assert!(!outdated(Vec::new(), true, 16, &own));
        // A request that failed keeps the entries.
        assert!(!outdated(events.clone(), true, 16, &events[0]));
        // Deleted, moved, or shared with less detail; the place in the list does not matter.
        assert!(outdated(events[1..].to_vec(), false, 16, &events[0]));
        assert!(!outdated(events[1..].to_vec(), false, 16, &events[1]));
        let mut changed = events.clone();
        changed[0].start += chrono::Duration::minutes(30);
        assert!(outdated(changed, false, 16, &events[0]));
        let mut private = events.clone();
        private[0].subject = status_text(ShowAs::Busy);
        assert!(outdated(private, false, 16, &events[0]));
        // Another week says nothing about it.
        assert!(!outdated(Vec::new(), false, 23, &events[0]));
        // A colour change can list the person under a new id.
        people.list.people[1].id = "new-id".to_owned();
        assert!(people.outdated(&events[0]));
        assert!(!people.outdated(&own));
    }

    #[test]
    fn a_lost_connection_takes_no_changes() {
        assert!(takes_changes(&ConnectionState::Online));
        assert!(takes_changes(&ConnectionState::Connecting));
        assert!(!takes_changes(&ConnectionState::LoginRequired));
        assert!(!takes_changes(&ConnectionState::Failed("offline".into())));
    }

    #[test]
    fn the_list_survives_a_restart() {
        let store = store::Store::open_in_memory().unwrap();
        assert_eq!(cached_people(&store), PeopleList::default());
        save_people(&store, &demo_list());
        assert_eq!(cached_people(&store), demo_list());
    }

    #[test]
    fn the_list_is_not_read_while_a_tick_is_being_saved() {
        let mut people = PeopleCalendars::default();
        assert!(people.list_due());
        people.saving = 1;
        assert!(!people.list_due());
    }

    #[test]
    fn changes_reach_the_account_in_the_order_of_the_clicks() {
        let mut people = PeopleCalendars::default();
        let (sender, arrived) = std::sync::mpsc::channel();
        let saves: Vec<_> = (0..5)
            .map(|click| {
                let sender = sender.clone();
                people.in_order(async move { sender.send(click).unwrap() })
            })
            .collect();
        // The worst case: the last click's task starts first.
        let saving: Vec<_> = saves.into_iter().rev().map(crate::runtime::spawn).collect();
        for (click, saved) in saving.into_iter().rev().enumerate() {
            let ((), done) = saved.blocking_recv().unwrap();
            // The next change waits until this outcome shows.
            assert_eq!(arrived.try_iter().collect::<Vec<_>>(), [click]);
            drop(done);
        }
    }

    #[test]
    fn an_earlier_failure_does_not_undo_the_newest_show_this_only() {
        let mut people = PeopleCalendars::default();
        let first = people.only_started(true);
        let second = people.only_started(false);
        assert!(!people.only_ended(first, true));
        assert!(!people.only_ended(second, false));
        // Both failed: the own calendars were on before the first one.
        let first = people.only_started(true);
        let second = people.only_started(false);
        assert!(!people.only_ended(first, true));
        assert!(people.only_ended(second, true));
        // Only the second failed: the first one is what the account has.
        let first = people.only_started(true);
        let second = people.only_started(false);
        assert!(!people.only_ended(first, false));
        assert!(!people.only_ended(second, true));
        // The own calendars were shown again in between, so only the second one hid them.
        let first = people.only_started(true);
        people.hidden_by_only = None;
        let second = people.only_started(true);
        assert!(!people.only_ended(first, false));
        assert!(people.only_ended(second, true));
        // They were hidden before.
        let only = people.only_started(false);
        assert!(!people.only_ended(only, true));
    }

    #[test]
    fn a_failed_change_is_read_again_after_the_last_one_is_saved() {
        let mut people = PeopleCalendars {
            listed: Some(Instant::now()),
            saving: 2,
            ..PeopleCalendars::default()
        };
        assert!(!people.saved(true));
        assert!(people.saved(false));
        people.listed = Some(Instant::now());
        people.saving = 1;
        assert!(!people.saved(false));
    }

    #[test]
    fn automatic_colours_stay_apart_from_picked_ones_and_with_their_person() {
        let mut people = calendars();
        for person in &mut people.list.people {
            person.color = None;
        }
        people.list.people[1].color = Some(PERSON_COLORS[0]);
        let mut before = people.colors();
        assert_eq!(before[1], PERSON_COLORS[0]);
        // Lena moves up past Priya and takes the colour along.
        people.list.step_person("demo-lena", true);
        let after = people.colors();
        assert_eq!((after[2], after[3]), (before[3], before[2]));
        before.sort_unstable();
        before.dedup();
        assert_eq!(before.len(), people.list.people.len());
        // A team of the org chart changes no colour, and repeats the one of somebody known.
        let own = people.colors();
        let team = people
            .list
            .people
            .iter()
            .position(|person| person.group == DEMO_TEAM);
        let team = team.unwrap();
        people.list.people[team].email = people.list.people[2].email.clone();
        let colors = people.colors();
        assert_eq!(colors[..team], own[..team]);
        assert_eq!(colors[team], colors[2]);
        // More people than colours.
        people.list.people = vec![people.list.people[0].clone(); 20];
        assert_eq!(people.colors().len(), 20);
    }
}
