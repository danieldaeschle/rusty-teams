//! "People's calendars": colleagues from the Outlook calendar list, each drawn in its own
//! block of days beside the user's calendar. The list and the ticks live in the account.

use std::collections::HashMap;
use std::future::Future;
use std::time::{Duration, Instant};

use chatsvc::outlook_people_calendars::{
    PeopleGroup, PeopleList, PersonCalendar, add_people_calendars, arrange_people_by_name,
    color_person_calendar, create_people_group, delete_people_group, error_summary,
    move_person_calendar, read_people_calendars, remove_person_calendar, rename_people_group,
    select_only_person, select_people_calendars, step_people_group, step_person_calendar,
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

/// The list changes rarely: ask again at most this often.
const LIST_REFRESH: Duration = Duration::from_secs(10 * 60);
/// Graph's limit for one `getSchedule` request.
const SCHEDULES_PER_REQUEST: usize = 20;
const CACHE_KEY: &str = "people_calendars";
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
}

#[derive(Debug, Default)]
pub struct PeopleCalendars {
    pub list: PeopleList,
    /// The last read of the list failed; an earlier list stays.
    pub list_failed: bool,
    weeks: HashMap<String, PersonWeek>,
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
    fn only_ended(&mut self, request: u64, failed: bool) -> bool {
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

    /// True for a colleague's entry whose calendar is no longer shared with the user.
    pub fn withdrawn(&self, event: &CalendarEvent) -> bool {
        event.account_id.as_deref() == Some(PERSON_ACCOUNT)
            && event
                .calendar_id
                .as_deref()
                .and_then(|id| self.week(id))
                .is_some_and(|week| week.failed && week.events.is_empty())
    }

    /// One colour per person, in list order. "Automatic" takes the colours nobody picked, so
    /// people stay apart where their calendars share a grid. It goes by address, so a person
    /// keeps the colour when the list is sorted.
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
        automatic.sort_by(|&left, &right| people[left].email.cmp(&people[right].email));
        let mut colors: Vec<u32> = people
            .iter()
            .map(|person| person.color.unwrap_or_default())
            .collect();
        for (place, index) in automatic.into_iter().enumerate() {
            colors[index] = free[place % free.len()];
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
            self.list.people.push(PersonCalendar {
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
    /// clicks. Call it before the change is spawned: tasks do not start in order.
    fn in_order<T, F>(&mut self, save: F) -> impl Future<Output = T> + Send + use<T, F>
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
            let _done = done;
            save.await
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
    async fn save(self, session: &session::Session) -> chatsvc::Result<()> {
        match self {
            PeopleChange::Ticks(changed) => select_people_calendars(session, &changed).await,
            PeopleChange::Only { id, .. } => select_only_person(session, &id).await,
            PeopleChange::Color(id, color) => color_person_calendar(session, &id, color).await,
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
    }
}

/// One result per person; `None` when the request failed, which says nothing about the person.
async fn fetch_weeks(
    calendar: &Calendar,
    people: &[PersonCalendar],
    (from, to): Range,
) -> Vec<(String, Option<PersonWeek>)> {
    let mut weeks = Vec::with_capacity(people.len());
    for chunk in people.chunks(SCHEDULES_PER_REQUEST) {
        let emails: Vec<String> = chunk.iter().map(|person| person.email.clone()).collect();
        let schedules = match calendar.schedules(&emails, from, to).await {
            Ok(schedules) => Some(schedules),
            Err(error) => {
                crate::diagnostics::record(format!(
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
        let Some(engine) = self.engine(cx) else {
            return;
        };
        if self.people_calendars.listed.is_none() && self.people_calendars.list.people.is_empty() {
            self.people_calendars.list = cached_people(&self.store);
        }
        let known = self.people_calendars.list.people.clone();
        let list_due = self.people_calendars.list_due();
        self.people_calendars.request += 1;
        let (request, changes) = (self.people_calendars.request, self.people_calendars.changes);
        let receiver = crate::runtime::spawn(async move {
            let session = engine.remote().session();
            let listed = if list_due {
                match read_people_calendars(session).await {
                    Ok(people) => Some(people),
                    Err(error) => {
                        crate::diagnostics::record(format!(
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
            let weeks = fetch_weeks(&Calendar::new(session), &ticked, range).await;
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
                if list_due {
                    calendars.list_failed = listed.is_none();
                }
                if let Some(people) = listed.filter(|_| calendars.changes == changes) {
                    calendars.list = people;
                    calendars.listed = Some(Instant::now());
                    save_people(&state.store, &calendars.list);
                }
                for (id, week) in weeks {
                    match week {
                        Some(week) => {
                            calendars.weeks.insert(id, week);
                        }
                        None => calendars.weeks.entry(id).or_default().failed = true,
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn toggle_person_calendar(&mut self, id: &str, cx: &mut Context<Self>) {
        self.select_people(|person| person.selected != (person.id == id), cx);
    }

    /// Group check box: everyone in the group on or off.
    pub fn select_people_group(&mut self, group: &str, on: bool, cx: &mut Context<Self>) {
        self.select_people(
            |person| {
                if person.group == group {
                    on
                } else {
                    person.selected
                }
            },
            cx,
        );
    }

    /// "Show this only": this person stays, every other calendar goes off.
    pub fn show_only_person_calendar(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.can_change_people(cx) {
            return;
        }
        let own_shown = self.own_calendars_shown();
        self.hide_own_calendars(cx);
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

    fn select_people(&mut self, on: impl Fn(&PersonCalendar) -> bool, cx: &mut Context<Self>) {
        if !self.can_change_people(cx) {
            return;
        }
        let changed = self.people_calendars.select(on);
        if changed.is_empty() {
            return;
        }
        self.people_calendars.changes += 1;
        cx.notify();
        if self.mode.demo {
            self.load_calendar_week(cx);
            return;
        }
        self.save_people_change(PeopleChange::Ticks(changed), cx);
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
        self.people_calendars
            .list
            .people
            .retain(|person| person.id != id);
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
        let save = self
            .people_calendars
            .in_order(async move { change.save(engine.remote().session()).await });
        let saving = crate::runtime::spawn(save);
        cx.spawn(async move |this, cx| {
            let saved = saving.await;
            this.update(cx, |state, cx| {
                let failed = match saved {
                    Ok(Err(error)) => {
                        crate::diagnostics::record(format!(
                            "calendar: people's calendars not saved: {}",
                            error_summary(&error)
                        ));
                        state.raise_notice(
                            app_base::ui_locale::tr("calendar.view.people_not_saved"),
                            cx,
                        );
                        true
                    }
                    _ => false,
                };
                if only.is_some_and(|only| state.people_calendars.only_ended(only, failed)) {
                    state.show_own_calendars(cx);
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
                    crate::diagnostics::record(format!(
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
                state.load_calendar_week(cx);
            })
            .ok();
            if let Ok(outcome) = saved {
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
                    failed: false,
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

fn demo_list() -> PeopleList {
    PeopleList {
        groups: vec![PeopleGroup {
            guid: DEMO_PEOPLE.to_owned(),
            ..PeopleGroup::default()
        }],
        people: demo_people(),
    }
}

fn demo_people() -> Vec<PersonCalendar> {
    [
        ("mara", "Mara Lindqvist", Some(0x0000_78d4)),
        ("jonas", "Jonas Ortega", Some(0x0000_cc6a)),
        ("priya", "Priya Nair", None),
        ("lena", "Lena Brandt", None),
    ]
    .into_iter()
    .map(|(id, name, color)| PersonCalendar {
        id: format!("demo-{id}"),
        name: name.to_owned(),
        email: format!("{}@example.com", name.to_lowercase().replace(' ', ".")),
        color,
        selected: false,
        group: DEMO_PEOPLE.to_owned(),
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
    fn an_open_card_closes_only_when_the_calendar_is_withdrawn() {
        let person = &demo_people()[1];
        let monday = NaiveDate::from_ymd_opt(2026, 11, 16).unwrap();
        let offset = FixedOffset::east_opt(0).unwrap();
        let events = person_events(person, &demo_items(&person.id, monday, offset));
        let own = CalendarEvent::default();
        let mut people = calendars();
        let mut withdrawn = |events: Vec<CalendarEvent>, failed, event: &CalendarEvent| {
            let week = PersonWeek { events, failed };
            people.weeks.insert(person.id.clone(), week);
            people.withdrawn(event)
        };
        assert!(withdrawn(Vec::new(), true, &events[0]));
        assert!(!withdrawn(Vec::new(), true, &own));
        // A request that failed keeps the entries, and an empty week is no refusal.
        assert!(!withdrawn(events.clone(), true, &events[0]));
        assert!(!withdrawn(Vec::new(), false, &events[0]));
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
        for saved in saving {
            saved.blocking_recv().unwrap();
        }
        drop(sender);
        assert_eq!(arrived.iter().collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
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
        assert_eq!(before.len(), 4);
        // More people than colours.
        people.list.people = vec![people.list.people[0].clone(); 20];
        assert_eq!(people.colors().len(), 20);
    }
}
