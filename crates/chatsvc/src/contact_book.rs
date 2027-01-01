//! The contacts as Teams keeps them, with the tags that Outlook does not show: favorites, speed
//! dial, followed people and the user's own categories.

use serde_json::{Value, json};
use session::{Method, Request, SPACES, Scope, Session};
use tokio::sync::{Mutex, MutexGuard};

use crate::error::{Error, Result};
use crate::language_settings::with_headers;
use crate::messages::{encode, ensure_success};
use crate::pins::{CsaTransport, DEFAULT_REGION, SessionTransport};

const SKYPE_SCOPE: &str = "user_impersonation";
const ORGID_PREFIX: &str = "8:orgid:";
const USER_PROVIDED: &str = "UserProvided";
const FAVORITE_TAG: &str = "SfbFavorites";
const MOST_PAGES: usize = 20;
/// A change sends the whole list of tags again, so two at once would undo each other.
static ONE_CHANGE: Mutex<()> = Mutex::const_new(());
/// The colors of `preset0` to `preset24`, as Teams names them.
const COLORS: [&str; 25] = [
    "RED",
    "ORANGE",
    "PEACH",
    "YELLOW_LIGHT",
    "GREEN_LIGHT",
    "TEAL_LIGHT",
    "OLIVE",
    "BLUE_SKY",
    "PURPLE_LIGHT",
    "PINK",
    "STEEL_LIGHT",
    "STEEL_GREY",
    "GREY_LIGHT",
    "GREY_DARK",
    "BLACK",
    "RED_DARK",
    "ORANGE_DARK",
    "BROWN_MEDIUM",
    "YELLOW_DARK",
    "GREEN_DARK",
    "TEAL_DARK",
    "OLIVE_DARK",
    "BLUE_DARK",
    "PURPLE_DARK",
    "MAGENTA_DARK",
];
pub const CATEGORY_COLORS: u8 = COLORS.len() as u8;

/// Teams keeps system tags and the user's categories in lists of their own.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TagList {
    System,
    Category,
}

impl TagList {
    fn field(self) -> &'static str {
        match self {
            TagList::System => "systemTags",
            TagList::Category => "tags",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContactCategory {
    pub name: String,
    /// One of the `CATEGORY_COLORS` colors, `None` for the default one.
    pub color: Option<u8>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Contact {
    /// Empty before the contact is saved.
    pub id: String,
    /// The Teams account behind the contact, empty without one.
    pub user_id: String,
    /// The organization of that account, empty when unknown.
    pub tenant_id: String,
    pub display_name: String,
    pub first_name: String,
    pub last_name: String,
    pub nickname: String,
    pub company: String,
    pub job_title: String,
    pub department: String,
    pub office: String,
    pub emails: Vec<String>,
    pub business_phones: Vec<String>,
    pub home_phones: Vec<String>,
    pub mobile_phone: String,
    pub notes: String,
    /// ISO time, sorts as text.
    pub created: String,
}

impl Contact {
    /// What a list shows: the name, or the first thing that tells who it is.
    pub fn title(&self) -> &str {
        let email = self.emails.first().map_or("", String::as_str);
        [
            self.display_name.as_str(),
            self.first_name.as_str(),
            self.last_name.as_str(),
            self.nickname.as_str(),
            self.company.as_str(),
            email,
            self.phones().next().unwrap_or_default(),
        ]
        .into_iter()
        .find(|text| !text.trim().is_empty())
        .unwrap_or_default()
    }

    /// Business numbers first, then mobile and home, as Teams lists them.
    pub fn phones(&self) -> impl Iterator<Item = &str> {
        let mobile = std::iter::once(&self.mobile_phone);
        (self.business_phones.iter())
            .chain(mobile)
            .chain(&self.home_phones)
            .map(String::as_str)
            .filter(|phone| !phone.trim().is_empty())
    }

    pub fn has_email(&self, address: &str) -> bool {
        self.emails
            .iter()
            .any(|email| email.eq_ignore_ascii_case(address.trim()))
    }

    /// Teams saves a contact as soon as one of these is filled in.
    pub fn can_be_saved(&self) -> bool {
        !self.title().is_empty()
    }
}

/// What Teams keeps of a contact beside its fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContactMarks {
    pub favorite: bool,
    pub categories: Vec<ContactCategory>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BookContact {
    pub contact: Contact,
    pub marks: ContactMarks,
}

/// Held from reading a contact until its change is sent.
pub(crate) async fn one_change() -> MutexGuard<'static, ()> {
    ONE_CHANGE.lock().await
}

pub struct ContactBook<T: CsaTransport = SessionTransport> {
    transport: T,
    url: String,
}

impl ContactBook<SessionTransport> {
    pub fn new(session: &Session) -> Self {
        let transport = SessionTransport::with_scope(session, Scope::new(SPACES, SKYPE_SCOPE));
        ContactBook::with_transport(transport, DEFAULT_REGION)
    }
}

impl<T: CsaTransport> ContactBook<T> {
    pub fn with_transport(transport: T, region: &str) -> Self {
        ContactBook {
            transport,
            url: format!("https://teams.cloud.microsoft/api/mt/{region}/beta/contactsv3/"),
        }
    }

    pub(crate) async fn contacts(&self) -> Result<Vec<Value>> {
        let mut contacts = Vec::new();
        let mut url = format!("{}?pageSize=1000", self.url);
        for _ in 0..MOST_PAGES {
            let answer = self.transport.send(with_headers(Request::get(url))).await?;
            ensure_success(&answer)?;
            let page = answer.body.get("value").and_then(Value::as_array);
            contacts.extend(
                page.ok_or_else(|| Error::UnexpectedAnswer("no contacts list".into()))?
                    .iter()
                    .cloned(),
            );
            let next = answer.body.get("skipToken").and_then(Value::as_str);
            match next.filter(|token| !token.is_empty()) {
                Some(token) => {
                    url = format!("{}?pageSize=1000&skipToken={}", self.url, encode(token));
                }
                None => return Ok(contacts),
            }
        }
        // A cut list would read as contacts that lost their tags.
        Err(Error::UnexpectedAnswer("too many pages of contacts".into()))
    }

    /// The contacts with what Teams knows of them: a saved colleague has no fields of their own in
    /// Outlook, only the profile tells who it is.
    pub async fn list(&self) -> Result<Vec<BookContact>> {
        let contacts = self.contacts().await?;
        Ok(contacts.iter().filter_map(parse_contact).collect())
    }

    pub(crate) async fn add(&self, contact: Value) -> Result<()> {
        let sent = self.send(Method::Post, self.url.clone(), contact).await;
        sent.map(drop)
    }

    /// The other tags of the list go along, otherwise the contact loses them.
    pub(crate) async fn change_tag(
        &self,
        contact: &Value,
        list: TagList,
        changed: Value,
    ) -> Result<()> {
        let id = contact["id"]
            .as_str()
            .ok_or_else(|| Error::UnexpectedAnswer("a contact without an id".into()))?;
        let mut tags: Vec<Value> = tags(contact, list)
            .filter(|tag| tag["displayName"] != changed["displayName"])
            .cloned()
            .collect();
        tags.push(changed);
        let mut body = json!({"id": id});
        body[list.field()] = tags.into();
        // Teams names the address only together with the account.
        if contact["mri"].as_str().is_some_and(|mri| !mri.is_empty()) {
            body["mri"] = contact["mri"].clone();
            body["defaultEmail"] = contact["defaultEmail"].clone();
        }
        let sent = self.send(Method::Patch, self.change_url(id), body).await;
        sent.map(drop)
    }

    async fn contact(&self, id: &str) -> Result<Value> {
        let contacts = self.contacts().await?;
        contacts
            .into_iter()
            .find(|contact| contact["id"] == id)
            .ok_or_else(|| Error::UnexpectedAnswer("the contact is gone".into()))
    }

    pub async fn create(&self, contact: &Contact) -> Result<BookContact> {
        let sent = self.send(Method::Post, self.url.clone(), new_contact(contact));
        let answer = match sent.await {
            // Somebody of another organization is saved by the fields alone.
            Err(error) if is_refused(&error) && !contact.user_id.is_empty() => {
                let fields = Contact {
                    user_id: String::new(),
                    ..contact.clone()
                };
                let body = new_contact(&fields);
                self.send(Method::Post, self.url.clone(), body).await?
            }
            sent => sent?,
        };
        parse_contact(&answer)
            .ok_or_else(|| Error::UnexpectedAnswer("no contact in the answer".into()))
    }

    pub async fn update(
        &self,
        id: &str,
        before: &Contact,
        changed: &Contact,
    ) -> Result<BookContact> {
        let _alone = one_change().await;
        let body = edited(self.contact(id).await?, before, changed);
        let answer = self.send(Method::Patch, self.change_url(id), body).await?;
        match parse_contact(&answer) {
            Some(contact) => Ok(contact),
            None => parse_contact(&self.contact(id).await?)
                .ok_or_else(|| Error::UnexpectedAnswer("the contact is gone".into())),
        }
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        let request = with_headers(Request::delete(format!("{}{}", self.url, encode(id))));
        let answer = self.transport.send(request).await?;
        // Teams takes both as done: somebody else removed it meanwhile.
        if matches!(answer.status, 404 | 422) {
            return Ok(());
        }
        ensure_success(&answer)
    }

    fn change_url(&self, id: &str) -> String {
        let id = encode(&id.replace('/', "-"));
        format!("{}{id}?isConcatenatedId=false", self.url)
    }

    pub async fn set_favorite(&self, id: &str, favorite: bool) -> Result<()> {
        let _alone = one_change().await;
        let contact = self.contact(id).await?;
        let has = has_tag(&contact, TagList::System, FAVORITE_TAG);
        if has == favorite {
            return Ok(());
        }
        let action = if favorite { "Post" } else { "Delete" };
        let tag = json!({"displayName": FAVORITE_TAG, "action": action});
        self.change_tag(&contact, TagList::System, tag).await
    }

    pub async fn set_category(&self, id: &str, category: &ContactCategory, on: bool) -> Result<()> {
        let _alone = one_change().await;
        let contact = self.contact(id).await?;
        let known =
            tags(&contact, TagList::Category).find(|tag| tag["displayName"] == category.name);
        let tag = match (known, on) {
            (Some(_), true) | (None, false) => return Ok(()),
            (Some(known), false) => {
                let mut tag = known.clone();
                tag["action"] = "Delete".into();
                tag
            }
            (None, true) => {
                let color = color_name(category.color);
                json!({
                    "displayName": category.name,
                    "color": {"backgroundColor": in_camel_case(color), "textColor": color},
                    "action": "Post",
                })
            }
        };
        self.change_tag(&contact, TagList::Category, tag).await
    }

    async fn send(&self, method: Method, url: String, body: Value) -> Result<Value> {
        let request = with_headers(Request::with_body(method, url, body));
        let answer = self.transport.send(request).await?;
        ensure_success(&answer)?;
        Ok(answer.body)
    }
}

pub(crate) fn tags(contact: &Value, list: TagList) -> impl Iterator<Item = &Value> {
    contact[list.field()].as_array().into_iter().flatten()
}

pub(crate) fn has_tag(contact: &Value, list: TagList, name: &str) -> bool {
    tags(contact, list).any(|tag| tag["displayName"] == name)
}

fn color_name(color: Option<u8>) -> &'static str {
    let color = color.and_then(|color| COLORS.get(usize::from(color)));
    color.copied().unwrap_or("DEFAULT")
}

/// `RED_DARK` is `RedDark` in the address book.
fn in_camel_case(name: &str) -> String {
    name.split('_')
        .map(|word| format!("{}{}", &word[..1], word[1..].to_lowercase()))
        .collect()
}

/// Reads `RedDark` and Outlook's `preset15`.
fn color_of(name: &str) -> Option<u8> {
    let preset = name.to_lowercase();
    if let Some(number) = preset.strip_prefix("preset") {
        return number.parse().ok().filter(|color| *color < CATEGORY_COLORS);
    }
    let found = COLORS
        .iter()
        .position(|color| color.replace('_', "").eq_ignore_ascii_case(name));
    found.map(|color| color as u8)
}

fn text(value: &Value, path: &str) -> String {
    let text = value.pointer(path).and_then(Value::as_str);
    text.unwrap_or_default().trim().to_owned()
}

fn entries<'a>(value: &'a Value, field: &str) -> impl Iterator<Item = &'a Value> {
    value[field].as_array().into_iter().flatten()
}

fn is_refused(error: &Error) -> bool {
    matches!(
        error,
        Error::Session(session::Error::Api {
            status: 400 | 403 | 404 | 422,
            ..
        })
    )
}

/// The user's own entries go before those of the profile.
fn own_first<'a>(value: &'a Value, field: &str) -> Vec<&'a Value> {
    let mut entries: Vec<&Value> = entries(value, field).collect();
    entries.sort_by_key(|entry| entry["source"]["type"] != USER_PROVIDED);
    entries
}

fn parse_contact(value: &Value) -> Option<BookContact> {
    let id = Some(text(value, "/id")).filter(|id| !id.is_empty())?;
    let phones = |kind: &str| -> Vec<String> {
        let of_kind = own_first(value, "phones").into_iter().filter(|phone| {
            let own = text(phone, "/type").to_lowercase();
            own == kind && !text(phone, "/number").is_empty()
        });
        of_kind.map(|phone| text(phone, "/number")).collect()
    };
    let mut emails: Vec<String> = Vec::new();
    for email in entries(value, "emails").map(|email| text(email, "/address")) {
        if !email.is_empty()
            && !emails
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&email))
        {
            emails.push(email);
        }
    }
    let user_id = account_of(value).unwrap_or_default();
    let positions = own_first(value, "positions");
    let position = positions
        .first()
        .map_or(&Value::Null, |position| &position["detail"]);
    let contact = Contact {
        id,
        tenant_id: tenant_of(value, &user_id).unwrap_or_default(),
        user_id,
        display_name: text(value, "/name/displayName"),
        first_name: text(value, "/name/first"),
        last_name: text(value, "/name/last"),
        nickname: (entries(value, "names").map(|name| text(name, "/nickname")))
            .find(|nickname| !nickname.is_empty())
            .unwrap_or_default(),
        company: text(position, "/company/displayName"),
        job_title: text(position, "/jobTitle"),
        department: text(position, "/company/department"),
        office: text(position, "/company/officeLocation"),
        notes: own_note(value).unwrap_or_default(),
        emails,
        business_phones: phones("business"),
        home_phones: phones("home"),
        mobile_phone: phones("mobile").into_iter().next().unwrap_or_default(),
        created: text(value, "/createdDateTime"),
        ..Contact::default()
    };
    let categories = tags(value, TagList::Category)
        .map(|tag| ContactCategory {
            name: text(tag, "/displayName"),
            color: color_of(&text(tag, "/color/backgroundColor")),
        })
        .filter(|category| !category.name.is_empty())
        .collect();
    let marks = ContactMarks {
        favorite: has_tag(value, TagList::System, FAVORITE_TAG),
        categories,
    };
    Some(BookContact { contact, marks })
}

/// The Teams account of a contact of an organization.
fn account_of(contact: &Value) -> Option<String> {
    let id = contact["mri"].as_str()?.strip_prefix(ORGID_PREFIX)?;
    Some(id.to_owned())
}

/// Teams names the account and its organization together, `OID:<one>@<other>`, among other ids.
fn tenant_of(contact: &Value, user_id: &str) -> Option<String> {
    let is_user = |id: &str| id.eq_ignore_ascii_case(user_id);
    entries(contact, "alternateIds")
        .filter_map(|id| id.as_str()?.strip_prefix("OID:")?.split_once('@'))
        .find_map(|(one, other)| match (is_user(one), is_user(other)) {
            (true, _) => Some(other.to_owned()),
            (_, true) => Some(one.to_owned()),
            _ => None,
        })
}

fn is_plain_note(note: &Value) -> bool {
    text(note, "/detail/contentType").eq_ignore_ascii_case(NOTE_TYPE)
}

fn own_note(contact: &Value) -> Option<String> {
    let note = own_first(contact, "notes")
        .into_iter()
        .find(|note| is_plain_note(note))?;
    Some(text(note, "/detail/content"))
}

const PHONE_KINDS: [&str; 3] = ["Business", "Mobile", "Home"];
const NOTE_TYPE: &str = "text";

fn phones_of(contact: &Contact, kind: &str) -> Vec<String> {
    match kind {
        "Business" => contact.business_phones.clone(),
        "Home" => contact.home_phones.clone(),
        _ => Some(contact.mobile_phone.clone())
            .filter(|phone| !phone.is_empty())
            .into_iter()
            .collect(),
    }
}

fn position_of(contact: &Contact) -> Value {
    json!({"detail": {
        "jobTitle": contact.job_title,
        "company": {
            "displayName": contact.company,
            "department": contact.department,
            "officeLocation": contact.office,
        },
    }})
}

fn has_position(contact: &Contact) -> bool {
    [
        &contact.job_title,
        &contact.company,
        &contact.department,
        &contact.office,
    ]
    .iter()
    .any(|text| !text.is_empty())
}

fn note_of(contact: &Contact) -> Value {
    json!({"detail": {"content": contact.notes, "contentType": NOTE_TYPE}})
}

fn email_kind(is_first: bool) -> &'static str {
    if is_first { "Main" } else { "Other" }
}

fn new_contact(contact: &Contact) -> Value {
    let emails = contact.emails.iter().enumerate();
    let emails: Vec<Value> = emails
        .map(|(index, address)| json!({"address": address, "type": email_kind(index == 0)}))
        .collect();
    let phones = PHONE_KINDS.iter().flat_map(|kind| {
        let numbers = phones_of(contact, kind).into_iter();
        numbers.map(move |number| json!({"number": number, "type": kind}))
    });
    let phones: Vec<Value> = phones.collect();
    let mut body = json!({
        "names": [{
            "displayName": contact.display_name,
            "first": contact.first_name,
            "last": contact.last_name,
        }],
        "emails": emails,
        "phones": phones,
    });
    if !contact.user_id.is_empty() {
        body["mri"] = format!("{ORGID_PREFIX}{}", contact.user_id).into();
        body["defaultEmail"] = json!(contact.emails.first());
        body["webAccounts"] = json!([{
            "userId": format!("OID:{}@{}", contact.user_id, contact.tenant_id),
            "service": {"name": "Profile"},
            "source": {"type": "Profile"},
        }]);
    }
    if has_position(contact) {
        body["positions"] = json!([position_of(contact)]);
    }
    if !contact.notes.is_empty() {
        body["notes"] = json!([note_of(contact)]);
    }
    body
}

/// The contact as it goes back: each changed entry says what happens to it. What comes from the
/// profile of the person stays, the user's own value is added to it.
fn edited(mut contact: Value, before: &Contact, changed: &Contact) -> Value {
    let names = |contact: &Contact| (contact.first_name.clone(), contact.last_name.clone());
    if names(before) != names(changed) {
        // With a display name Teams keeps the old one.
        let name = json!({"first": changed.first_name, "last": changed.last_name});
        change_entry(&mut contact, "names", |_| true, Some(name));
        if let Some(names) = contact["names"].as_array_mut() {
            for name in names.iter_mut().filter(|name| name["action"] == "Patch") {
                name.as_object_mut().map(|name| name.remove("displayName"));
            }
        }
    }
    let emails = (before.emails.clone(), changed.emails.clone());
    change_list(
        &mut contact,
        "emails",
        "address",
        emails,
        |index| json!({"type": email_kind(index == 0)}),
    );
    for kind in PHONE_KINDS {
        let phones = (phones_of(before, kind), phones_of(changed, kind));
        change_list(
            &mut contact,
            "phones",
            "number",
            phones,
            |_| json!({"type": kind}),
        );
    }
    if position_of(before) != position_of(changed) {
        let position = Some(position_of(changed)).filter(|_| has_position(changed));
        change_entry(&mut contact, "positions", |_| true, position);
    }
    if before.notes != changed.notes {
        let note = Some(note_of(changed)).filter(|_| !changed.notes.is_empty());
        change_entry(&mut contact, "notes", is_plain_note, note);
    }
    contact
}

/// Changes, adds or removes the user's own entry that `is_meant` finds.
fn change_entry(
    contact: &mut Value,
    field: &str,
    is_meant: impl Fn(&Value) -> bool,
    to: Option<Value>,
) {
    if !contact[field].is_array() {
        contact[field] = json!([]);
    }
    let Some(entries) = contact[field].as_array_mut() else {
        return;
    };
    let own = entries.iter_mut().find(|entry| {
        entry["source"]["type"] == USER_PROVIDED && entry["action"].is_null() && is_meant(entry)
    });
    match (own, to) {
        (Some(own), Some(to)) => {
            merge(own, to);
            own["action"] = "Patch".into();
        }
        (Some(own), None) => own["action"] = "Delete".into(),
        (None, Some(mut to)) => {
            to["source"] = json!({"type": USER_PROVIDED});
            to["action"] = "Post".into();
            entries.push(to);
        }
        (None, None) => {}
    }
}

fn change_list(
    contact: &mut Value,
    field: &str,
    key: &str,
    (before, after): (Vec<String>, Vec<String>),
    extra: impl Fn(usize) -> Value,
) {
    let removed: Vec<&String> = before.iter().filter(|old| !after.contains(old)).collect();
    let added: Vec<(usize, &String)> = (after.iter().enumerate())
        .filter(|(_, new)| !before.contains(new))
        .collect();
    for at in 0..removed.len().max(added.len()) {
        let old = removed.get(at).map(|old| old.as_str());
        let to = added.get(at).map(|(index, new)| {
            let mut entry = extra(*index);
            entry[key] = new.as_str().into();
            entry
        });
        let is_old = |entry: &Value| old.is_some_and(|old| entry[key] == old);
        change_entry(contact, field, is_old, to);
    }
}

fn merge(into: &mut Value, from: Value) {
    match from {
        Value::Object(fields) if into.is_object() => {
            for (name, value) in fields {
                merge(&mut into[name], value);
            }
        }
        value => *into = value,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{
        COLORS, Contact, ContactCategory, color_of, edited, in_camel_case, new_contact,
        parse_contact,
    };

    fn saved() -> Value {
        json!({
            "id": "book-1",
            "mri": "8:orgid:ada",
            "alternateIds": ["V2ID:other", "OID:ADA@contoso"],
            "name": {"displayName": "Ada Example", "first": "Ada", "last": "Example"},
            "names": [
                {"id": "1", "first": "Ada", "last": "Example", "nickname": "Addie", "source": {"type": "Profile"}},
                {"id": "2", "displayName": "Ada Example", "first": "Ada", "last": "Example",
                 "source": {"type": "UserProvided"}},
            ],
            "emails": [
                {"address": "ada@example.com", "source": {"type": "Profile"}},
                {"address": "ADA@example.com", "source": {"type": "UserProvided"}},
                {"address": "home@example.com", "type": "Other", "source": {"type": "UserProvided"}},
            ],
            "phones": [
                {"number": "+1 555 0100", "type": "Mobile", "source": {"type": "UserProvided"}},
                {"number": "+1 555 0101", "type": "HomeFax", "source": {"type": "UserProvided"}},
            ],
            "positions": [{"detail": {"jobTitle": "Engineer", "company": {"displayName": "Example"}},
                           "source": {"type": "Profile"}}],
            "notes": [{"detail": {"content": "Met in Zurich", "contentType": "Text"},
                       "source": {"type": "UserProvided"}}],
            "systemTags": [{"displayName": "SfbFavorites"}],
            "tags": [{"displayName": "Team", "color": {"backgroundColor": "RedDark"}}],
            "createdDateTime": "2026-01-01T08:00:00Z",
        })
    }

    fn actions<'a>(contact: &'a Value, field: &str) -> Vec<&'a Value> {
        let entries = contact[field].as_array().unwrap().iter();
        entries.filter(|entry| !entry["action"].is_null()).collect()
    }

    #[test]
    fn a_contact_is_read_with_its_account_and_marks() {
        let read = parse_contact(&saved()).unwrap();
        let contact = read.contact;
        assert_eq!(contact.title(), "Ada Example");
        assert_eq!(
            (contact.user_id.as_str(), contact.tenant_id.as_str()),
            ("ada", "contoso")
        );
        assert_eq!(contact.emails, ["ada@example.com", "home@example.com"]);
        assert_eq!(contact.phones().collect::<Vec<_>>(), ["+1 555 0100"]);
        assert_eq!(
            (contact.company.as_str(), contact.notes.as_str()),
            ("Example", "Met in Zurich")
        );
        assert_eq!(contact.nickname, "Addie");
        assert!(read.marks.favorite);
        let team = ContactCategory {
            name: "Team".into(),
            color: Some(15),
        };
        assert_eq!(read.marks.categories, [team]);
        assert_eq!(
            parse_contact(&json!({"name": {"displayName": "Without id"}})),
            None
        );
    }

    #[test]
    fn a_contact_of_outlook_alone_has_no_account() {
        let read = parse_contact(&json!({"id": "book-2", "mri": "", "alternateIds": ["x", "y"]}));
        let contact = read.unwrap().contact;
        assert!(contact.user_id.is_empty() && contact.tenant_id.is_empty());
    }

    #[test]
    fn a_change_names_only_what_is_different() {
        let before = parse_contact(&saved()).unwrap().contact;
        let mut changed = before.clone();
        changed.emails = vec!["ada@example.com".into(), "new@example.com".into()];
        changed.mobile_phone.clear();
        let sent = edited(saved(), &before, &changed);
        let emails = actions(&sent, "emails");
        assert_eq!(emails.len(), 1);
        assert_eq!(
            (&emails[0]["address"], &emails[0]["action"]),
            (&json!("new@example.com"), &json!("Patch"))
        );
        let phones = actions(&sent, "phones");
        assert_eq!(phones.len(), 1);
        assert_eq!(
            (&phones[0]["number"], &phones[0]["action"]),
            (&json!("+1 555 0100"), &json!("Delete"))
        );
        for field in ["names", "positions", "notes"] {
            assert!(actions(&sent, field).is_empty(), "{field}");
        }
    }

    #[test]
    fn what_comes_from_the_profile_stays_and_gets_an_own_value_beside_it() {
        let before = parse_contact(&saved()).unwrap().contact;
        let mut changed = before.clone();
        changed.job_title = "Lead".into();
        changed.last_name = "Sample".into();
        let sent = edited(saved(), &before, &changed);
        assert_eq!(sent["positions"][0], saved()["positions"][0]);
        let added = &sent["positions"][1];
        assert_eq!(
            (&added["action"], &added["detail"]["jobTitle"]),
            (&json!("Post"), &json!("Lead"))
        );
        assert_eq!(parse_contact(&sent).unwrap().contact.job_title, "Lead");
        assert_eq!(sent["names"][0], saved()["names"][0]);
        let name = &sent["names"][1];
        assert_eq!(
            (&name["action"], &name["last"]),
            (&json!("Patch"), &json!("Sample"))
        );
        assert!(
            name.get("displayName").is_none(),
            "Teams would keep the old name"
        );
    }

    #[test]
    fn a_new_contact_sends_only_what_is_filled_in() {
        let contact = Contact {
            first_name: "Ada".into(),
            emails: vec!["a@example.com".into(), "b@example.com".into()],
            ..Contact::default()
        };
        let sent = new_contact(&contact);
        let kinds = [&sent["emails"][0]["type"], &sent["emails"][1]["type"]];
        assert_eq!(kinds, ["Main", "Other"]);
        assert!(
            ["mri", "positions", "notes"]
                .iter()
                .all(|field| sent.get(field).is_none())
        );
    }

    #[test]
    fn colors_are_read_in_every_way_they_are_written() {
        for (index, name) in COLORS.iter().enumerate() {
            let color = Some(index as u8);
            assert_eq!(color_of(&in_camel_case(name)), color);
            assert_eq!(color_of(&format!("preset{index}")), color);
        }
        assert_eq!((color_of("Default"), color_of("preset25")), (None, None));
    }
}
