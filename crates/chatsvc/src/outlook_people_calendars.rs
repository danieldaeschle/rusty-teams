//! "People's calendars": the colleagues in the Outlook calendar list and which of them are
//! ticked. Read from `outlook.office.com/owa/service.svc`, the service the Outlook calendar
//! inside Teams web uses. Graph lists the "People's Calendars" group without its people.

use std::collections::{BTreeMap, HashMap};

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Value, json};
use session::{Method, Request, Scope, Session};

use crate::calendar::Calendar;
use crate::error::{Error, Result};

pub(crate) const OUTLOOK: &str = "https://outlook.office.com";
/// The service answers 500 to a request without a browser's User-Agent.
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/155.0.0.0 Safari/537.36";
const LIST: &str = "GetCalendarFoldersV2";
const READ_VIEW_STATE: &str = "GetUserConfiguration";
const WRITE_VIEW_STATE: &str = "UpdateUserConfiguration";
const CREATE: &str = "CreateCalendar";
const DELETE: &str = "DeleteCalendar";
const CREATE_GROUP: &str = "CreateCalendarGroup";
const RENAME_GROUP: &str = "RenameCalendarGroup";
const DELETE_GROUP: &str = "DeleteCalendarGroup";
const SET_COLOR: &str = "SetCalendarHexColor";
const CLEAR_COLOR: &str = "SetCalendarColor";
/// `CalendarColor` of an entry without a colour of its own.
const AUTOMATIC: i64 = -1;
const VIEW_STATE: &str = "OWA.ViewStateConfiguration";
const SELECTED_CALENDARS: &str = "SelectedCalendarsDesktop";
/// `GroupType` of "Other calendars"; 0 is "My calendars".
const OTHER_GROUP: i64 = 1;
/// `GroupType` of "People's calendars".
const PEOPLE_GROUP: i64 = 2;
/// `GroupType` of a group the user made.
const CUSTOM_GROUP: i64 = 3;
/// `GroupType` of the team of the own manager. Teams web has a second one, for the own reports,
/// whose number was not seen: every higher one counts.
const ORG_TEAM_GROUP: i64 = 4;

/// The ticked list is one value: two changes at once would drop one of them.
/// Holds the new id of every entry a colour change replaced: a change made meanwhile still
/// names the old one.
static WRITING: tokio::sync::Mutex<BTreeMap<String, String>> =
    tokio::sync::Mutex::const_new(BTreeMap::new());

/// An id that comes back into use has no newer one: `current_id` would go round for ever.
fn replace_id(replaced: &mut BTreeMap<String, String>, old: &str, new: String) {
    replaced.remove(&new);
    replaced.insert(old.to_owned(), new);
}

fn current_id<'a>(replaced: &'a BTreeMap<String, String>, mut id: &'a str) -> &'a str {
    while let Some(new) = replaced.get(id) {
        id = new;
    }
    id
}

/// Brings back the ids an earlier run could not move the ticks to, see `color_person_calendar`.
pub async fn restore_replaced_ids(saved: BTreeMap<String, String>) {
    add_saved_ids(&mut *WRITING.lock().await, saved);
}

/// What this run knows is newer: a saved id must not lead back to itself through it.
fn add_saved_ids(replaced: &mut BTreeMap<String, String>, saved: BTreeMap<String, String>) {
    for (old, new) in saved {
        if !replaced.contains_key(&old) && current_id(replaced, &new) != old {
            replaced.insert(old, new);
        }
    }
}

/// Moves the ticks an earlier run left on replaced ids; `remember` gets none once that is done.
pub async fn move_ticks_to_new_ids(
    session: &Session,
    remember: impl Fn(&BTreeMap<String, String>) + Send,
) -> Result<()> {
    let replaced = WRITING.lock().await;
    write_selected(session, &replaced, &[]).await?;
    remember(&BTreeMap::new());
    Ok(())
}

/// The ticked list with the newest id of every entry. The account keeps an old id when moving a
/// tick to the new one failed.
fn with_current_ids(replaced: &BTreeMap<String, String>, selected: &[String]) -> Vec<String> {
    let mut current: Vec<String> = Vec::with_capacity(selected.len());
    for id in selected {
        let id = current_id(replaced, id);
        if !current.iter().any(|known| known == id) {
            current.push(id.to_owned());
        }
    }
    current
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PersonCalendar {
    /// Id of the entry in the calendar list, which the ticked list names.
    pub id: String,
    pub name: String,
    pub email: String,
    /// RGB colour picked in Outlook; `None` is "Automatic".
    pub color: Option<u32>,
    pub selected: bool,
    /// `PeopleGroup::guid` of the group the person is in.
    #[serde(default)]
    pub group: String,
    /// Hex text that sorts as text ("7F", "BF", "DF", "EF").
    #[serde(default)]
    pub order: String,
}

/// "People's calendars", "Other calendars" or a group the user made.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PeopleGroup {
    pub id: String,
    /// The id a person's entry names as its parent.
    pub guid: String,
    pub name: String,
    /// Made by the user, so it can be renamed.
    pub custom: bool,
    /// Outlook's "Other calendars". The app adds and moves nobody there, and leaves the group out
    /// when nobody is in it.
    #[serde(default)]
    pub outlook_other: bool,
    /// "Team: ..." from the org chart: a manager with their reports. Outlook fills it, so people
    /// are only ticked there.
    #[serde(default)]
    pub org_team: bool,
    /// Calendars in the group which are not a person's, and which this list leaves out.
    pub others: usize,
    pub order: String,
}

/// Groups in their order, and the people of the first group, then of the second, and so on.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PeopleList {
    pub groups: Vec<PeopleGroup>,
    pub people: Vec<PersonCalendar>,
    /// The mailbox is on a server of the organization, where Outlook keeps no such list.
    #[serde(default)]
    pub on_premises: bool,
}

/// Places before and after a row that moves one step, `None` at the end of the list.
fn step(len: usize, index: usize, up: bool) -> Option<(Option<usize>, Option<usize>)> {
    if up {
        (index > 0).then(|| (index.checked_sub(2), Some(index - 1)))
    } else {
        (index + 1 < len).then(|| (Some(index + 1), Some(index + 2).filter(|next| *next < len)))
    }
}

impl PeopleList {
    pub fn members<'a>(&'a self, group: &'a str) -> impl Iterator<Item = &'a PersonCalendar> {
        self.people
            .iter()
            .filter(move |person| person.group == group)
    }

    pub fn in_org_team(&self, guid: &str) -> bool {
        self.groups
            .iter()
            .any(|group| group.org_team && group.guid == guid)
    }

    /// Whether a person can move one step inside the group.
    pub fn can_step_person(&self, id: &str, up: bool) -> bool {
        self.person_step(id, up).is_some()
    }

    pub fn can_step_group(&self, guid: &str, up: bool) -> bool {
        self.group_step(guid, up).is_some()
    }

    fn person_step(
        &self,
        id: &str,
        up: bool,
    ) -> Option<(Option<&PersonCalendar>, Option<&PersonCalendar>)> {
        let group = &self.people.iter().find(|person| person.id == id)?.group;
        if self.in_org_team(group) {
            return None;
        }
        let members: Vec<&PersonCalendar> = self.members(group).collect();
        let index = members.iter().position(|person| person.id == id)?;
        let (previous, next) = step(members.len(), index, up)?;
        Some((previous.map(|at| members[at]), next.map(|at| members[at])))
    }

    fn group_step(
        &self,
        guid: &str,
        up: bool,
    ) -> Option<(Option<&PeopleGroup>, Option<&PeopleGroup>)> {
        let index = self.groups.iter().position(|group| group.guid == guid)?;
        if self.groups[index].org_team {
            return None;
        }
        let (previous, next) = step(self.groups.len(), index, up)?;
        Some((
            previous.map(|at| &self.groups[at]),
            next.map(|at| &self.groups[at]),
        ))
    }

    /// Moves a person one step inside the group.
    pub fn step_person(&mut self, id: &str, up: bool) {
        let Some((previous, next)) = self.person_step(id, up) else {
            return;
        };
        let Some(other) = (if up { next } else { previous }).map(|person| person.id.clone()) else {
            return;
        };
        let place = |id: &str| self.people.iter().position(|person| person.id == id);
        if let (Some(from), Some(to)) = (place(id), place(&other)) {
            self.people.swap(from, to);
        }
    }

    pub fn step_group(&mut self, guid: &str, up: bool) {
        let index = self.groups.iter().position(|group| group.guid == guid);
        let Some(index) = index.filter(|_| self.can_step_group(guid, up)) else {
            return;
        };
        self.groups
            .swap(index, if up { index - 1 } else { index + 1 });
        self.sort_by_group();
    }

    /// Puts a person at the end of another group.
    pub fn move_person(&mut self, id: &str, guid: &str) {
        let Some(index) = self.people.iter().position(|person| person.id == id) else {
            return;
        };
        let mut person = self.people.remove(index);
        guid.clone_into(&mut person.group);
        self.add_person(person);
        self.drop_empty_other();
    }

    /// Puts a person at the end of their group.
    pub fn add_person(&mut self, person: PersonCalendar) {
        self.people.push(person);
        self.sort_by_group();
    }

    pub fn remove_person(&mut self, id: &str) {
        self.people.retain(|person| person.id != id);
        self.drop_empty_other();
    }

    fn drop_empty_other(&mut self) {
        let people = &self.people;
        self.groups.retain(|group| {
            let kept_empty = !group.outlook_other && !group.org_team;
            kept_empty || people.iter().any(|person| person.group == group.guid)
        });
    }

    pub fn arrange_by_name(&mut self, guid: &str) {
        let wanted = self.by_name(guid);
        let place = |id: &str| wanted.iter().position(|known| known == id);
        // People outside the group have no place and keep theirs.
        self.people.sort_by_key(|person| place(&person.id));
        self.sort_by_group();
    }

    fn by_name(&self, guid: &str) -> Vec<String> {
        let mut members: Vec<&PersonCalendar> = self.members(guid).collect();
        members.sort_by_key(|person| person.name.to_lowercase());
        members.iter().map(|person| person.id.clone()).collect()
    }

    fn sort_by_group(&mut self) {
        let groups = &self.groups;
        self.people.sort_by_key(|person| {
            groups
                .iter()
                .position(|group| group.guid == person.group)
                .unwrap_or(groups.len())
        });
    }
}

/// One entry's new place: its id, the entry before it and the one after it.
type Move = (String, Option<String>, Option<String>);

/// The fewest moves from `now` to `wanted`, worked out from either end as Teams does.
fn moves(now: &[String], wanted: &[String]) -> Vec<Move> {
    let run = |places: &mut dyn Iterator<Item = usize>| {
        let mut rows = now.to_vec();
        let mut moves = Vec::new();
        for place in places {
            let id = &wanted[place];
            let Some(from) = rows.iter().position(|row| row == id) else {
                continue;
            };
            if from == place {
                continue;
            }
            let row = rows.remove(from);
            rows.insert(place, row);
            let previous = place.checked_sub(1).map(|at| rows[at].clone());
            moves.push((id.clone(), previous, rows.get(place + 1).cloned()));
        }
        moves
    };
    let front = run(&mut (0..wanted.len()));
    let back = run(&mut (0..wanted.len()).rev());
    if front.len() <= back.len() {
        front
    } else {
        back
    }
}

/// "People's calendars", the user's own groups, the teams of the org chart and "Other calendars"
/// with their people, in the
/// list's order. An entry whose owner no longer exists is left out. The calendars in "Other
/// calendars" that are not a person's are read through Graph, with the user's own.
pub fn parse_people(body: &Value) -> Option<PeopleList> {
    let mut list = PeopleList::default();
    for group in body.get("CalendarGroups")?.as_array()? {
        let kind = group.get("GroupType").and_then(Value::as_i64);
        if !matches!(
            kind,
            Some(PEOPLE_GROUP | CUSTOM_GROUP | OTHER_GROUP | ORG_TEAM_GROUP..)
        ) {
            continue;
        }
        let org_team = kind >= Some(ORG_TEAM_GROUP);
        let guid = text(group, "GroupId").unwrap_or_default();
        let entries = group.get("Calendars").and_then(Value::as_array);
        let entries = entries.map(Vec::as_slice).unwrap_or_default();
        let people: Vec<PersonCalendar> = entries
            .iter()
            .filter_map(|entry| parse_person(entry, &guid))
            .collect();
        list.groups.push(PeopleGroup {
            id: group
                .pointer("/ItemId/Id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            name: text(group, "GroupName").unwrap_or_default(),
            custom: kind == Some(CUSTOM_GROUP),
            outlook_other: kind == Some(OTHER_GROUP),
            org_team,
            others: entries.len() - people.len(),
            order: text(group, "DisplayOrder").unwrap_or_default(),
            guid,
        });
        list.people.extend(people);
    }
    list.drop_empty_other();
    list.groups
        .sort_by(|left, right| left.order.cmp(&right.order));
    list.people
        .sort_by(|left, right| left.order.cmp(&right.order));
    list.sort_by_group();
    Some(list)
}

fn text(entry: &Value, name: &str) -> Option<String> {
    entry
        .get(name)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn parse_person(entry: &Value, group: &str) -> Option<PersonCalendar> {
    // A calendar of the user's own can sit in a group too, and removing that would delete it.
    if !text(entry, "__type")?.starts_with("LinkedCalendarEntry:") {
        return None;
    }
    if entry.get("IsOwnerEmailAddressInvalid") == Some(&Value::Bool(true))
        || entry.get("IsGroupMailboxCalendar") == Some(&Value::Bool(true))
    {
        return None;
    }
    let email = text(entry, "OwnerEmailAddress")?;
    Some(PersonCalendar {
        id: entry.pointer("/ItemId/Id")?.as_str()?.to_owned(),
        name: text(entry, "CalendarName")
            .or_else(|| text(entry, "OwnerName"))
            .unwrap_or_else(|| email.clone()),
        email,
        color: picked_color(entry),
        selected: false,
        group: group.to_owned(),
        order: text(entry, "DisplayOrder").unwrap_or_default(),
    })
}

/// `HexColor` is a signed ARGB number; 0 stands for "Automatic".
fn picked_color(entry: &Value) -> Option<u32> {
    let color = entry.get("HexColor")?.as_i64()?;
    (color != 0).then_some((color & 0x00ff_ffff) as u32)
}

/// Ids of every ticked calendar, the user's own ones included. `None` when the answer has no
/// such list: writing one then could untick calendars it does not name.
pub fn parse_selected(body: &Value) -> Option<Vec<String>> {
    let entries = body
        .pointer("/Body/ResponseMessages/Items/0/UserConfiguration/Dictionary")?
        .as_array()?;
    let entry = entries.iter().find(|entry| {
        entry
            .pointer("/DictionaryKey/Value/0")
            .and_then(Value::as_str)
            == Some(SELECTED_CALENDARS)
    })?;
    Some(
        entry
            .pointer("/DictionaryValue/Value")?
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

/// The ticked list after `changes`; every other id keeps its place.
pub fn with_changes(mut selected: Vec<String>, changes: &[(String, bool)]) -> Vec<String> {
    for (id, on) in changes {
        if !on {
            selected.retain(|known| known != id);
        } else if !selected.contains(id) {
            selected.push(id.clone());
        }
    }
    selected
}

fn request_header() -> Value {
    json!({
        "__type": "JsonRequestHeaders:#Exchange",
        "RequestServerVersion": "V2018_01_08",
        "TimeZoneContext": {
            "__type": "TimeZoneContext:#Exchange",
            "TimeZoneDefinition": {"__type": "TimeZoneDefinitionType:#Exchange", "Id": "UTC"},
        },
    })
}

fn view_state_name() -> Value {
    json!({
        "__type": "UserConfigurationNameType:#Exchange",
        "BaseFolderId": {"__type": "DistinguishedFolderId:#Exchange", "Id": "root"},
        "Name": VIEW_STATE,
    })
}

fn list_payload() -> Value {
    json!({
        "__type": "GetCalendarFoldersRequestV2:#Exchange",
        "ShouldReturnLinkedCalendarEntryV2": false,
        "IncludeOrganizationCalendars": true,
        "Header": request_header(),
    })
}

fn read_payload() -> Value {
    json!({
        "__type": "GetUserConfigurationJsonRequest:#Exchange",
        "Header": request_header(),
        "Body": {
            "__type": "GetUserConfigurationRequest:#Exchange",
            "UserConfigurationName": view_state_name(),
            "UserConfigurationProperties": "Dictionary",
        },
    })
}

fn write_payload(selected: &[String]) -> Value {
    let typed = |kind: &str, value: Value| {
        json!({
            "__type": "UserConfigurationDictionaryObject:#Exchange",
            "Type": kind,
            "Value": value,
        })
    };
    json!({
        "__type": "UpdateUserConfigurationJsonRequest:#Exchange",
        "Header": request_header(),
        "Body": {
            "__type": "UpdateUserConfigurationOwaRequest:#Exchange",
            "UserConfiguration": {
                "__type": "ServiceUserConfiguration:#Exchange",
                "UserConfigurationName": view_state_name(),
                "Dictionary": [{
                    "__type": "UserConfigurationDictionaryEntry:#Exchange",
                    "DictionaryKey": typed("String", json!([SELECTED_CALENDARS])),
                    "DictionaryValue": typed("StringArray", json!(selected)),
                }],
            },
        },
    })
}

/// The entry's id with its current change key.
fn item_id(body: &Value, id: &str) -> Option<Value> {
    body.get("CalendarGroups")?
        .as_array()?
        .iter()
        .filter_map(|group| group.get("Calendars")?.as_array())
        .flatten()
        .filter_map(|entry| entry.get("ItemId"))
        .find(|item| item.get("Id").and_then(Value::as_str) == Some(id))
        .map(|item| {
            json!({
                "__type": "ItemId:#Exchange",
                "Id": id,
                "ChangeKey": item.get("ChangeKey"),
            })
        })
}

fn create_payload(name: &str, email: &str, group: &str) -> Value {
    json!({"newCalendarName": name, "parentGroupGuid": group, "emailAddress": email})
}

/// Action and payload for a colour; `None` is "Automatic".
fn color_change(item: Value, color: Option<u32>) -> (&'static str, Value) {
    match color {
        Some(rgb) => {
            // Outlook sends the colour as a signed 32-bit ARGB number.
            let argb = (0xff00_0000 | (rgb & 0x00ff_ffff)).cast_signed();
            (SET_COLOR, json!({"itemId": item, "hexColor": argb}))
        }
        None => (
            CLEAR_COLOR,
            json!({"itemId": item, "calendarColor": AUTOMATIC}),
        ),
    }
}

/// Id of the entry in the answer to a change.
fn new_entry_id(body: &Value) -> Option<String> {
    body.pointer("/NewCalendarEntryId/Id")?
        .as_str()
        .map(str::to_owned)
}

/// The payload travels in a header, as Outlook sends it; the body stays empty.
fn service_request(action: &str, payload: &Value) -> Request {
    let mut request = Request::with_body(
        Method::Post,
        format!("{OUTLOOK}/owa/service.svc?action={action}&app=Calendar"),
        Value::Null,
    );
    request.body = None;
    let encoded = utf8_percent_encode(&payload.to_string(), NON_ALPHANUMERIC).to_string();
    for (name, value) in [
        ("Action", action),
        ("X-OWA-ActionSource", action),
        ("X-Req-Source", "Calendar"),
        ("X-OWA-Hosted-UX", "true"),
        ("X-OWA-Host-App", "teams_desktop"),
        ("Prefer", "IdType=\"ImmutableId\""),
        ("Content-Type", "application/json; charset=utf-8"),
        ("User-Agent", USER_AGENT),
        ("X-OWA-UrlPostData", encoded.as_str()),
    ] {
        request.headers.push((name.to_owned(), value.to_owned()));
    }
    request
}

/// What the diagnostics may hold of an error: a service's answer can name people.
pub fn error_summary(error: &Error) -> String {
    match error {
        Error::Session(session::Error::Api { status, .. }) => format!("HTTP {status}"),
        Error::Session(session::Error::Cdp(_)) => "browser protocol error".to_owned(),
        Error::Decode(_) => "unreadable answer".to_owned(),
        other => other.to_string(),
    }
}

/// `Session::send` puts the answer into its error; only the status goes on.
pub(crate) fn status_only(what: &str, error: session::Error) -> Error {
    match error {
        session::Error::Api { status, .. } => {
            Error::UnexpectedAnswer(format!("Outlook {what}: HTTP {status}"))
        }
        other => other.into(),
    }
}

async fn call(session: &Session, action: &str, payload: &Value) -> Result<Value> {
    let answer = session
        .send(
            service_request(action, payload),
            &Scope::new(OUTLOOK, ".default"),
        )
        .await
        .map_err(|error| status_only(action, error))?;
    // A refused change answers 200 with an error in the body.
    let refused = answer
        .body
        .pointer("/Body/ResponseMessages/Items/0/ResponseClass")
        .and_then(Value::as_str)
        .is_some_and(|class| class == "Error")
        || answer.body.get("WasSuccessful") == Some(&Value::Bool(false));
    if refused {
        return Err(Error::UnexpectedAnswer(format!(
            "Outlook {action}: refused"
        )));
    }
    Ok(answer.body)
}

async fn read_selected(session: &Session) -> Result<Vec<String>> {
    let body = call(session, READ_VIEW_STATE, &read_payload()).await?;
    parse_selected(&body).ok_or_else(|| {
        Error::UnexpectedAnswer("Outlook view state: no list of ticked calendars".to_owned())
    })
}

/// `GroupId` of "People's calendars", where a new entry goes.
fn people_group_id(list: &PeopleList) -> Option<&str> {
    let mut groups = list.groups.iter();
    let group = groups.find(|group| !group.custom && !group.outlook_other && !group.org_team)?;
    Some(&group.guid)
}

/// Outlook's own API writes ids for an address this way.
pub(crate) fn address_id(id: &str) -> String {
    id.replace('+', "_").replace('/', "-")
}

/// Gives an entry (`calendars`) or a group (`calendarGroups`) a new place between two others,
/// or in another group, and returns its new order.
async fn reorder(session: &Session, kind: &str, id: &str, place: Value) -> Result<String> {
    let request = reorder_request(kind, id, place);
    let answer = session
        .send(request, &Scope::new(OUTLOOK, ".default"))
        .await
        .map_err(|error| status_only(&format!("reorder {kind}"), error))?;
    text(&answer.body, "DisplayOrder").ok_or_else(|| {
        Error::UnexpectedAnswer(format!("Outlook reorder {kind}: no order in the answer"))
    })
}

fn reorder_request(kind: &str, id: &str, place: Value) -> Request {
    let url = format!("{OUTLOOK}/api/v2.0/me/{kind}/{}/reorder", address_id(id));
    let mut request = Request::with_body(Method::Post, url, place);
    for (name, value) in [
        ("Prefer", "exchange.behavior=\"ReorderCalendars\""),
        ("User-Agent", USER_AGENT),
    ] {
        request.headers.push((name.to_owned(), value.to_owned()));
    }
    request
}

fn between(previous: Option<&str>, next: Option<&str>) -> Value {
    let mut place = serde_json::Map::new();
    if let Some(previous) = previous {
        place.insert("PreviousDisplayOrder".to_owned(), previous.into());
    }
    if let Some(next) = next {
        place.insert("NextDisplayOrder".to_owned(), next.into());
    }
    Value::Object(place)
}

fn listed(body: &Value) -> Result<PeopleList> {
    parse_people(body).ok_or_else(|| {
        Error::UnexpectedAnswer("Outlook calendar list: no calendar groups".to_owned())
    })
}

/// Moves a person one step. The neighbours come from the list as it is now, so quick clicks add
/// up; at the end of the list nothing happens.
pub async fn step_person_calendar(session: &Session, id: &str, up: bool) -> Result<()> {
    let replaced = WRITING.lock().await;
    let id = current_id(&replaced, id);
    let list = listed(&call(session, LIST, &list_payload()).await?)?;
    let Some((previous, next)) = list.person_step(id, up) else {
        return Ok(());
    };
    let place = between(
        previous.map(|person| person.order.as_str()),
        next.map(|person| person.order.as_str()),
    );
    reorder(session, "calendars", id, place).await.map(drop)
}

pub async fn step_people_group(session: &Session, guid: &str, up: bool) -> Result<()> {
    let _turn = WRITING.lock().await;
    let list = listed(&call(session, LIST, &list_payload()).await?)?;
    let (Some(group), Some((previous, next))) = (
        list.groups.iter().find(|group| group.guid == guid),
        list.group_step(guid, up),
    ) else {
        return Ok(());
    };
    let place = between(
        previous.map(|group| group.order.as_str()),
        next.map(|group| group.order.as_str()),
    );
    reorder(session, "calendarGroups", &group.id, place)
        .await
        .map(drop)
}

/// "Move to": puts a person into another group.
pub async fn move_person_calendar(session: &Session, id: &str, guid: &str) -> Result<()> {
    let replaced = WRITING.lock().await;
    let id = current_id(&replaced, id);
    let list = listed(&call(session, LIST, &list_payload()).await?)?;
    let person = list.people.iter().find(|person| person.id == id);
    let group = list.groups.iter().find(|group| group.guid == guid);
    let (Some(person), Some(group)) = (person, group) else {
        return Err(Error::UnexpectedAnswer(
            "Outlook calendar list: the person or the group is gone".to_owned(),
        ));
    };
    if person.group == guid {
        return Ok(());
    }
    let place = json!({"CalendarGroupId": address_id(&group.id)});
    reorder(session, "calendars", id, place).await.map(drop)
}

pub async fn arrange_people_by_name(session: &Session, guid: &str) -> Result<()> {
    let _turn = WRITING.lock().await;
    let list = listed(&call(session, LIST, &list_payload()).await?)?;
    let now: Vec<String> = list.members(guid).map(|person| person.id.clone()).collect();
    let mut orders: HashMap<String, String> = list
        .members(guid)
        .map(|person| (person.id.clone(), person.order.clone()))
        .collect();
    for (id, previous, next) in moves(&now, &list.by_name(guid)) {
        let order = |id: Option<String>| id.and_then(|id| orders.get(&id)).map(String::as_str);
        let place = between(order(previous), order(next));
        let order = reorder(session, "calendars", &id, place).await?;
        orders.insert(id, order);
    }
    Ok(())
}

pub async fn create_people_group(session: &Session, name: &str) -> Result<()> {
    let _turn = WRITING.lock().await;
    call(session, CREATE_GROUP, &json!({"newGroupName": name}))
        .await
        .map(drop)
}

/// The user's own group as it is now, with its raw id. Outlook's groups are never changed.
fn custom_group<'a>(body: &'a Value, guid: &str) -> Option<&'a Value> {
    body.get("CalendarGroups")?
        .as_array()?
        .iter()
        .find(|group| {
            group.get("GroupId").and_then(Value::as_str) == Some(guid)
                && group.get("GroupType").and_then(Value::as_i64) == Some(CUSTOM_GROUP)
        })
}

fn group_gone() -> Error {
    Error::UnexpectedAnswer("Outlook calendar list: the group is gone".to_owned())
}

pub async fn rename_people_group(session: &Session, guid: &str, name: &str) -> Result<()> {
    let _turn = WRITING.lock().await;
    let body = call(session, LIST, &list_payload()).await?;
    let group = custom_group(&body, guid).ok_or_else(group_gone)?;
    let payload = json!({
        "groupId": {
            "__type": "ItemId:#Exchange",
            "Id": group.pointer("/ItemId/Id"),
            "ChangeKey": group.pointer("/ItemId/ChangeKey"),
        },
        "newGroupName": name,
    });
    call(session, RENAME_GROUP, &payload).await.map(drop)
}

/// Deletes an empty group. One that got a calendar meanwhile stays.
pub async fn delete_people_group(session: &Session, guid: &str) -> Result<()> {
    let _turn = WRITING.lock().await;
    let body = call(session, LIST, &list_payload()).await?;
    let group = custom_group(&body, guid).ok_or_else(group_gone)?;
    if !group_is_empty(group) {
        return Err(Error::UnexpectedAnswer(
            "Outlook calendar list: the group is not empty".to_owned(),
        ));
    }
    let payload = json!({"groupId": group.pointer("/ItemId/Id")});
    call(session, DELETE_GROUP, &payload).await.map(drop)
}

fn group_is_empty(group: &Value) -> bool {
    group
        .get("Calendars")
        .is_some_and(|calendars| calendars.as_array().is_some_and(Vec::is_empty))
}

pub async fn read_people_calendars(session: &Session) -> Result<PeopleList> {
    let replaced = WRITING.lock().await.clone();
    let list = list_payload();
    let view_state = read_payload();
    let (list, view_state) = tokio::join!(
        call(session, LIST, &list),
        call(session, READ_VIEW_STATE, &view_state)
    );
    let mut list = match list.and_then(|body| listed(&body)) {
        Ok(list) => list,
        // For an on-premises mailbox, Outlook answers with a general 500.
        Err(_) if Calendar::new(session).mailbox_is_refused().await => {
            return Ok(PeopleList {
                on_premises: true,
                ..PeopleList::default()
            });
        }
        Err(error) => return Err(error),
    };
    // An account without a ticked list still has its people.
    let selected = parse_selected(&view_state?).unwrap_or_default();
    let selected = with_current_ids(&replaced, &selected);
    for person in &mut list.people {
        person.selected = selected.contains(&person.id);
    }
    Ok(list)
}

/// Ticks or unticks people in the account. The list is read again first, so a change made in
/// Teams web meanwhile, and the user's own calendars in it, stay.
pub async fn select_people_calendars(session: &Session, changes: &[(String, bool)]) -> Result<()> {
    let replaced = WRITING.lock().await;
    let changes: Vec<(String, bool)> = changes
        .iter()
        .map(|(id, on)| (current_id(&replaced, id).to_owned(), *on))
        .collect();
    write_selected(session, &replaced, &changes).await
}

/// Group check box: ticks or unticks who is in the group in the account, whatever the app shows.
pub async fn select_people_group(session: &Session, guid: &str, on: bool) -> Result<()> {
    let replaced = WRITING.lock().await;
    let list = listed(&call(session, LIST, &list_payload()).await?)?;
    write_selected(session, &replaced, &group_choice(&list, guid, on)).await
}

fn group_choice(list: &PeopleList, guid: &str, on: bool) -> Vec<(String, bool)> {
    list.members(guid)
        .map(|person| (person.id.clone(), on))
        .collect()
}

/// "Show this only": ticks this person and unticks everyone else on the list, also someone
/// ticked in Teams web meanwhile. The user's own calendars keep their ticks.
pub async fn select_only_person(session: &Session, id: &str) -> Result<()> {
    let replaced = WRITING.lock().await;
    let id = current_id(&replaced, id);
    let list = listed(&call(session, LIST, &list_payload()).await?)?;
    let changes = only(&list, id).ok_or_else(|| {
        Error::UnexpectedAnswer("Outlook calendar list: the person is gone".to_owned())
    })?;
    write_selected(session, &replaced, &changes).await
}

/// `None` when the person is no longer on the list: nobody would stay ticked.
fn only(list: &PeopleList, id: &str) -> Option<Vec<(String, bool)>> {
    let changes: Vec<(String, bool)> = list
        .people
        .iter()
        .map(|person| (person.id.clone(), person.id == id))
        .collect();
    changes.iter().any(|(_, on)| *on).then_some(changes)
}

/// Every write also brings the ids of the list up to date.
async fn write_selected(
    session: &Session,
    replaced: &BTreeMap<String, String>,
    changes: &[(String, bool)],
) -> Result<()> {
    let before = read_selected(session).await?;
    let after = with_changes(with_current_ids(replaced, &before), changes);
    if after != before {
        call(session, WRITE_VIEW_STATE, &write_payload(&after)).await?;
    }
    Ok(())
}

/// For a tick that belongs to a change the account already has: without it, that is half done.
async fn write_selected_or_retry(
    session: &Session,
    replaced: &BTreeMap<String, String>,
    changes: &[(String, bool)],
) -> Result<()> {
    if write_selected(session, replaced, changes).await.is_ok() {
        return Ok(());
    }
    write_selected(session, replaced, changes).await
}

/// Adds people (name, address) to "People's calendars" and ticks them, as Teams does. Someone
/// already in the list is only ticked.
pub async fn add_people_calendars(session: &Session, people: &[(String, String)]) -> Result<()> {
    let replaced = WRITING.lock().await;
    let list = listed(&call(session, LIST, &list_payload()).await?)?;
    let group = people_group_id(&list).ok_or_else(|| {
        Error::UnexpectedAnswer("Outlook calendar list: no people's calendars group".to_owned())
    })?;
    // Nobody is added when they could not be ticked afterwards.
    read_selected(session).await?;
    let mut ticked = Vec::with_capacity(people.len());
    let mut failed = None;
    let mut unnamed = Vec::new();
    for (name, email) in people {
        if let Some(id) = entry_of(&list, email) {
            ticked.push((id, true));
            continue;
        }
        match call(session, CREATE, &create_payload(name, email, group)).await {
            Ok(answer) => match new_entry_id(&answer) {
                Some(id) => ticked.push((id, true)),
                None => unnamed.push(email),
            },
            // The others are still added.
            Err(error) => failed = Some(error),
        }
    }
    // An answer without the new id: the list has it, or the person was not added.
    if !unnamed.is_empty() {
        let answer = call(session, LIST, &list_payload()).await;
        match answer.and_then(|body| listed(&body)) {
            Ok(list) => {
                for email in unnamed {
                    match entry_of(&list, email) {
                        Some(id) => ticked.push((id, true)),
                        None => {
                            failed = Some(Error::UnexpectedAnswer(
                                "Outlook calendar list: a new entry is missing".to_owned(),
                            ));
                        }
                    }
                }
            }
            // The people whose ids are known are still ticked.
            Err(error) => failed = Some(error),
        }
    }
    write_selected_or_retry(session, &replaced, &ticked).await?;
    failed.map_or(Ok(()), Err)
}

/// Somebody can be in "Other calendars" or an org team too: the entry elsewhere wins.
fn entry_of(list: &PeopleList, email: &str) -> Option<String> {
    let in_other = |person: &&PersonCalendar| {
        let mut groups = list.groups.iter();
        groups.any(|group| (group.outlook_other || group.org_team) && group.guid == person.group)
    };
    let people = list.people.iter();
    people
        .filter(|person| person.email.eq_ignore_ascii_case(email))
        .min_by_key(in_other)
        .map(|person| person.id.clone())
}

/// Takes a person off the list. Only the user's own list changes, not the person's calendar.
pub async fn remove_person_calendar(session: &Session, id: &str) -> Result<()> {
    let replaced = WRITING.lock().await;
    let id = current_id(&replaced, id);
    let list = call(session, LIST, &list_payload()).await?;
    // Already removed in Teams web.
    if !is_person(&list, id) {
        return Ok(());
    }
    let Some(item) = item_id(&list, id) else {
        return Ok(());
    };
    call(session, DELETE, &json!({"itemId": item})).await?;
    write_selected(session, &replaced, &[(id.to_owned(), false)]).await
}

/// `remember` gets the replaced ids to keep for the next run while a tick still has to move to a
/// new one, and none once it has moved.
pub async fn color_person_calendar(
    session: &Session,
    id: &str,
    color: Option<u32>,
    remember: impl Fn(&BTreeMap<String, String>) + Send,
) -> Result<()> {
    let mut replaced = WRITING.lock().await;
    let id = current_id(&replaced, id).to_owned();
    let id = id.as_str();
    let list = call(session, LIST, &list_payload()).await?;
    let item = item_id(&list, id).filter(|_| is_person(&list, id));
    let item = item.ok_or_else(|| {
        Error::UnexpectedAnswer("Outlook calendar list: the person is gone".to_owned())
    })?;
    let (action, payload) = color_change(item, color);
    let answer = call(session, action, &payload).await?;
    // The entry can come back under a new id, which the ticked list has to name.
    if let Some(new) = new_entry_id(&answer).filter(|new| new != id) {
        replace_id(&mut replaced, id, new);
        remember(&replaced);
        write_selected_or_retry(session, &replaced, &[]).await?;
        remember(&BTreeMap::new());
    }
    Ok(())
}

/// Guards the changes: an id outside the people's groups is one of the user's own calendars.
fn is_person(list: &Value, id: &str) -> bool {
    parse_people(list).is_some_and(|list| list.people.iter().any(|person| person.id == id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, order: &str, color: i64) -> Value {
        json!({
            "__type": "LinkedCalendarEntry:#Exchange",
            "ItemId": {"Id": id, "ChangeKey": "key"},
            "OwnerEmailAddress": format!("{id}@example.com"),
            "OwnerName": id,
            "CalendarName": id,
            "IsOwnerEmailAddressInvalid": false,
            "HexColor": color,
            "DisplayOrder": order,
        })
    }

    fn view_state(ids: &[&str]) -> Value {
        json!({"Body": {"ResponseMessages": {"Items": [{
            "ResponseClass": "Success",
            "UserConfiguration": {"Dictionary": [
                {"DictionaryKey": {"Type": "String", "Value": ["CalendarSidePanelWidth"]},
                 "DictionaryValue": {"Type": "Integer32", "Value": ["230"]}},
                {"DictionaryKey": {"Type": "String", "Value": ["SelectedCalendarsDesktop"]},
                 "DictionaryValue": {"Type": "StringArray", "Value": ids}},
            ]},
        }]}}})
    }

    #[test]
    fn the_people_group_is_read_in_its_order_without_the_users_own_calendars() {
        let mut gone = entry("gone", "10", 0);
        gone["IsOwnerEmailAddressInvalid"] = json!(true);
        let body = json!({"CalendarGroups": [
            {"GroupType": 0, "Calendars": [entry("own", "7F", 0)]},
            {"GroupType": 2, "Calendars": [entry("jonas", "BF", 0), entry("mara", "7F", -138_496), gone]},
        ]});
        let people = parse_people(&body).unwrap().people;
        let ids: Vec<&str> = people.iter().map(|person| person.id.as_str()).collect();
        assert_eq!(ids, ["mara", "jonas"]);
        assert_eq!(people[0].email, "mara@example.com");
        assert_eq!(people[0].color, Some(0xfde300));
        assert_eq!(people[1].color, None);
        assert_eq!(parse_people(&json!({"error": "x"})), None);
    }

    #[test]
    fn the_teams_of_the_org_chart_are_listed_with_the_name_outlook_gives_them() {
        let mut mailbox = entry("mailbox", "20", 0);
        mailbox["IsGroupMailboxCalendar"] = json!(true);
        let body = json!({"CalendarGroups": [
            {"GroupType": 0, "GroupId": "mine", "DisplayOrder": "3F", "Calendars": [entry("own", "7F", 0)]},
            {"GroupType": 4, "GroupId": "org", "GroupName": "Team: Lea", "DisplayOrder": "5F",
             "Calendars": [entry("lea", "10", 0), entry("mara", "30", 0), mailbox]},
            {"GroupType": 5, "GroupId": "empty", "GroupName": "Team: Me", "DisplayOrder": "6F", "Calendars": []},
            {"GroupType": 2, "GroupId": "people", "DisplayOrder": "BF",
             "Calendars": [entry("jonas", "10", 0), entry("priya", "20", 0)]},
        ]});
        let mut list = parse_people(&body).unwrap();
        assert_eq!(ids(&list), ["lea", "mara", "jonas", "priya"]);
        assert_eq!(list.groups.len(), 2, "a team without people has no heading");
        assert!(list.groups[0].org_team && !list.groups[0].custom);
        assert_eq!(list.groups[0].name, "Team: Lea");
        assert_eq!(people_group_id(&list), Some("people"));
        assert!(!list.can_step_person("lea", false));
        assert!(!list.can_step_group("org", false));
        assert!(list.can_step_person("jonas", false));
        list.people[3].email = list.people[1].email.clone();
        let email = list.people[1].email.clone();
        assert_eq!(entry_of(&list, &email).as_deref(), Some("priya"));
    }

    #[test]
    fn people_in_other_calendars_are_listed_under_that_heading() {
        let mut internet = entry("internet", "10", 0);
        internet["__type"] = json!("LocalCalendarEntry:#Exchange");
        let mut body = json!({"CalendarGroups": [
            {"GroupType": 0, "GroupId": "mine", "DisplayOrder": "3F", "Calendars": [entry("own", "7F", 0)]},
            {"GroupType": 1, "GroupId": "other", "DisplayOrder": "7F",
             "Calendars": [entry("sofia", "7F", 0), internet]},
            {"GroupType": 2, "GroupId": "people", "DisplayOrder": "BF", "Calendars": [entry("mara", "7F", 0)]},
        ]});
        let list = parse_people(&body).unwrap();
        assert_eq!(ids(&list), ["sofia", "mara"]);
        assert_eq!(list.people[0].group, "other");
        assert!(list.groups[0].outlook_other && !list.groups[0].custom);
        assert!(!list.groups[1].outlook_other);
        assert!(is_person(&body, "sofia"));
        assert_eq!(
            people_group_id(&list),
            Some("people"),
            "a new person never goes to Other calendars"
        );

        // The heading would stand there empty.
        let mut emptied = list;
        emptied.move_person("sofia", "people");
        assert_eq!(
            (emptied.groups.len(), ids(&emptied)),
            (1, vec!["mara", "sofia"])
        );
        body["CalendarGroups"][1]["Calendars"]
            .as_array_mut()
            .unwrap()
            .remove(0);
        let list = parse_people(&body).unwrap();
        assert_eq!((list.groups.len(), ids(&list)), (1, vec!["mara"]));
    }

    #[test]
    fn the_ticked_list_is_found_among_the_other_settings() {
        assert_eq!(
            parse_selected(&view_state(&["own", "mara"])),
            Some(vec!["own".to_owned(), "mara".to_owned()])
        );
        let mut missing = view_state(&[]);
        missing["Body"]["ResponseMessages"]["Items"][0]["UserConfiguration"]["Dictionary"] =
            json!([]);
        assert_eq!(parse_selected(&missing), None);
    }

    #[test]
    fn a_change_keeps_every_other_ticked_calendar() {
        let before = vec!["own".to_owned(), "mara".to_owned()];
        let changes = [
            ("mara".to_owned(), false),
            ("jonas".to_owned(), true),
            ("own".to_owned(), true),
        ];
        assert_eq!(with_changes(before, &changes), ["own", "jonas"]);
    }

    #[test]
    fn an_id_that_comes_back_is_the_newest_again() {
        let mut replaced = BTreeMap::new();
        replace_id(&mut replaced, "a", "b".to_owned());
        assert_eq!(current_id(&replaced, "a"), "b");
        replace_id(&mut replaced, "b", "a".to_owned());
        assert_eq!(current_id(&replaced, "a"), "a");
        assert_eq!(current_id(&replaced, "b"), "a");
        // The first load can still hold what was saved before that.
        let saved = [("a", "b"), ("c", "b")].map(|(old, new)| (old.to_owned(), new.to_owned()));
        add_saved_ids(&mut replaced, BTreeMap::from(saved));
        assert_eq!(current_id(&replaced, "a"), "a");
        assert_eq!(current_id(&replaced, "c"), "a");
    }

    #[test]
    fn a_group_tick_is_for_who_is_in_the_group_in_the_account() {
        let body = json!({"CalendarGroups": [
            {"GroupType": 2, "GroupId": "people", "Calendars": [entry("mara", "7F", 0), entry("jonas", "BF", 0)]},
            {"GroupType": 3, "GroupId": "team", "GroupName": "Team", "Calendars": [entry("priya", "7F", 0)]},
        ]});
        let list = parse_people(&body).unwrap();
        assert_eq!(
            group_choice(&list, "team", true),
            [("priya".to_owned(), true)]
        );
        assert_eq!(
            group_choice(&list, "people", false),
            [("mara".to_owned(), false), ("jonas".to_owned(), false)]
        );
    }

    #[test]
    fn the_payload_goes_in_the_header_with_a_browser_name() {
        let request = service_request(WRITE_VIEW_STATE, &write_payload(&["own".to_owned()]));
        assert!(request.body.is_none());
        let header = |name: &str| {
            let found = request.headers.iter().find(|(known, _)| known == name);
            found.map(|(_, value)| value.clone()).unwrap()
        };
        assert!(header("User-Agent").starts_with("Mozilla/5.0"));
        let payload = percent_encoding::percent_decode_str(&header("X-OWA-UrlPostData"))
            .decode_utf8()
            .unwrap()
            .into_owned();
        let payload: Value = serde_json::from_str(&payload).unwrap();
        let entry = &payload["Body"]["UserConfiguration"]["Dictionary"][0];
        assert_eq!(entry["DictionaryKey"]["Value"][0], SELECTED_CALENDARS);
        assert_eq!(entry["DictionaryValue"]["Value"], json!(["own"]));
    }

    #[test]
    fn a_change_names_the_entry_and_the_group_as_outlook_does() {
        let body = json!({"CalendarGroups": [
            {"GroupType": 0, "GroupId": "mine", "Calendars": [entry("own", "7F", 0)]},
            {"GroupType": 2, "GroupId": "people", "Calendars": [entry("mara", "7F", 0)]},
        ]});
        assert_eq!(
            people_group_id(&parse_people(&body).unwrap()),
            Some("people")
        );
        let item = item_id(&body, "mara").expect("entry");
        assert_eq!(item["ChangeKey"], "key");
        assert_eq!(item_id(&body, "gone"), None);
        // Yellow in the Teams web client.
        let (action, payload) = color_change(item.clone(), Some(0x00fd_e300));
        assert_eq!(
            (action, &payload["hexColor"]),
            (SET_COLOR, &json!(-138_496))
        );
        let (action, payload) = color_change(item, None);
        assert_eq!(
            (action, &payload["calendarColor"]),
            (CLEAR_COLOR, &json!(-1))
        );
    }

    #[test]
    fn the_users_own_calendar_is_never_taken_for_a_person() {
        let body = json!({"CalendarGroups": [
            {"GroupType": 0, "Calendars": [entry("own", "7F", 0)]},
            {"GroupType": 2, "Calendars": [entry("mara", "7F", 0)]},
        ]});
        assert!(is_person(&body, "mara"));
        assert!(!is_person(&body, "own"));
    }

    #[test]
    fn an_own_calendar_in_a_group_is_not_a_person_even_with_an_owner() {
        let mut own = entry("own", "7F", 0);
        own["__type"] = json!("LocalCalendarEntry:#Exchange");
        let body = json!({"CalendarGroups": [
            {"GroupType": 3, "GroupId": "team", "Calendars": [entry("lena", "BF", 0), own]},
        ]});
        assert!(is_person(&body, "lena"));
        assert!(!is_person(&body, "own"));
        assert_eq!(parse_people(&body).unwrap().groups[0].others, 1);
    }

    #[test]
    fn a_change_follows_an_entry_to_its_newest_id() {
        let ids = [("first", "second"), ("second", "third")];
        let replaced = ids.map(|(old, new)| (old.to_owned(), new.to_owned()));
        let replaced = BTreeMap::from(replaced);
        assert_eq!(current_id(&replaced, "first"), "third");
        assert_eq!(current_id(&replaced, "other"), "other");
        // The tick of the first id was never moved.
        let ticked = ["own", "first", "third"].map(str::to_owned);
        assert_eq!(with_current_ids(&replaced, &ticked), ["own", "third"]);
    }

    #[test]
    fn show_this_only_unticks_everybody_else_and_no_own_calendar() {
        assert_eq!(only(&two_groups(), "gone"), None);
        let changes = only(&two_groups(), "mara").unwrap();
        let before = ["own", "priya", "lena"].map(str::to_owned).to_vec();
        assert_eq!(with_changes(before, &changes), ["own", "mara"]);
    }

    #[test]
    fn a_new_entry_is_found_by_its_address() {
        let list = two_groups();
        assert_eq!(entry_of(&list, "Mara@Example.com").as_deref(), Some("mara"));
        assert_eq!(entry_of(&list, "nobody@example.com"), None);

        let body = json!({"CalendarGroups": [
            {"GroupType": 1, "GroupId": "other", "DisplayOrder": "7F", "Calendars": [entry("mara", "7F", 0)]},
            {"GroupType": 2, "GroupId": "people", "DisplayOrder": "BF", "Calendars": [entry("again", "7F", 0)]},
        ]});
        let mut list = parse_people(&body).unwrap();
        list.people[1].email = "mara@example.com".to_owned();
        assert_eq!(
            entry_of(&list, "mara@example.com").as_deref(),
            Some("again")
        );
    }

    #[test]
    fn an_error_keeps_the_status_and_not_the_answer() {
        let refused = || {
            let body = json!({"error": {"message": "mara@example.com is unknown"}});
            session::Error::api(403, "https://example.com", body)
        };
        let error = status_only(LIST, refused());
        assert_eq!(
            error_summary(&error),
            "unexpected service answer: Outlook GetCalendarFoldersV2: HTTP 403"
        );
        assert_eq!(error_summary(&refused().into()), "HTTP 403");
    }

    fn two_groups() -> PeopleList {
        let mut own = entry("own", "7F", 0);
        own["OwnerEmailAddress"] = Value::Null;
        parse_people(&json!({"CalendarGroups": [
            {"GroupType": 3, "GroupId": "team", "GroupName": "Team", "DisplayOrder": "BF",
             "ItemId": {"Id": "team-id"}, "Calendars": [entry("lena", "7F", 0), own]},
            {"GroupType": 2, "GroupId": "people", "DisplayOrder": "7F", "Calendars":
             [entry("priya", "7F", 0), entry("mara", "BF", 0), entry("jonas", "DF", 0)]},
        ]}))
        .unwrap()
    }

    fn ids(list: &PeopleList) -> Vec<&str> {
        list.people
            .iter()
            .map(|person| person.id.as_str())
            .collect()
    }

    #[test]
    fn a_group_the_user_made_follows_with_its_people() {
        let list = two_groups();
        assert_eq!(ids(&list), ["priya", "mara", "jonas", "lena"]);
        let team = &list.groups[1];
        assert!(team.custom && !list.groups[0].custom);
        assert_eq!((team.id.as_str(), team.others), ("team-id", 1));
    }

    #[test]
    fn a_step_names_the_neighbours_of_the_new_place() {
        let list = two_groups();
        let orders = |id: &str, up| {
            list.person_step(id, up).map(|(previous, next)| {
                between(
                    previous.map(|person| person.order.as_str()),
                    next.map(|person| person.order.as_str()),
                )
            })
        };
        assert_eq!(
            orders("mara", true),
            Some(json!({"NextDisplayOrder": "7F"}))
        );
        assert_eq!(
            orders("jonas", true),
            Some(json!({"PreviousDisplayOrder": "7F", "NextDisplayOrder": "BF"}))
        );
        assert_eq!(
            orders("mara", false),
            Some(json!({"PreviousDisplayOrder": "DF"}))
        );
        // The ends of a group, even with another group beside it.
        assert_eq!(orders("priya", true), None);
        assert_eq!(orders("jonas", false), None);
    }

    #[test]
    fn people_move_inside_and_between_groups() {
        let mut list = two_groups();
        list.step_person("jonas", true);
        assert_eq!(ids(&list), ["priya", "jonas", "mara", "lena"]);
        list.step_person("priya", true);
        list.move_person("jonas", "team");
        assert_eq!(ids(&list), ["priya", "mara", "lena", "jonas"]);
        list.step_group("team", true);
        assert_eq!(ids(&list), ["lena", "jonas", "priya", "mara"]);
        list.arrange_by_name("people");
        assert_eq!(ids(&list), ["lena", "jonas", "mara", "priya"]);
    }

    #[test]
    fn sorting_takes_the_fewest_moves() {
        let rows = |text: &str| text.chars().map(String::from).collect::<Vec<_>>();
        assert!(moves(&rows("abc"), &rows("abc")).is_empty());
        // From the front every row but one would move.
        assert_eq!(
            moves(&rows("dabc"), &rows("abcd")),
            [("d".to_owned(), Some("c".to_owned()), None)]
        );
        assert_eq!(
            moves(&rows("bcda"), &rows("abcd")),
            [("a".to_owned(), None, Some("b".to_owned()))]
        );
    }

    #[test]
    fn only_an_empty_group_of_the_user_can_go() {
        let body = json!({"CalendarGroups": [
            {"GroupType": 2, "GroupId": "people", "Calendars": []},
            {"GroupType": 3, "GroupId": "team", "Calendars": [entry("lena", "7F", 0)]},
            {"GroupType": 3, "GroupId": "old", "Calendars": []},
        ]});
        assert!(custom_group(&body, "people").is_none());
        assert!(!group_is_empty(custom_group(&body, "team").unwrap()));
        assert!(group_is_empty(custom_group(&body, "old").unwrap()));
        assert!(!group_is_empty(&json!({})));
    }

    #[test]
    fn a_new_place_goes_to_the_entry_by_its_address_id() {
        let request = reorder_request("calendars", "a+b/c=", json!({}));
        assert_eq!(
            request.url,
            "https://outlook.office.com/api/v2.0/me/calendars/a_b-c=/reorder"
        );
    }
}
