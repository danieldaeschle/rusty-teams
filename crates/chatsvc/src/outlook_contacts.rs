//! The user's saved contacts, the ones Teams' People app and Outlook show. Graph refuses them
//! to the Teams token (403), Outlook's own API takes the token the calendar list uses.

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde_json::{Map, Value, json};
use session::{Method, Request, Scope, Session};

use crate::error::{Error, Result};
use crate::outlook_people_calendars::{OUTLOOK, USER_AGENT, address_id, status_only};

const PAGE_SIZE: usize = 200;
/// Stops a listing whose next page never ends.
const MAX_PAGES: usize = 50;
const FIELDS: &str = "Id,DisplayName,GivenName,Surname,NickName,CompanyName,JobTitle,Department,OfficeLocation,EmailAddresses,BusinessPhones,HomePhones,MobilePhone1,PersonalNotes,CreatedDateTime";

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Contact {
    /// Empty before the contact is saved.
    pub id: String,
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

fn text(value: &Value, field: &str) -> String {
    value[field].as_str().unwrap_or_default().trim().to_owned()
}

fn texts(value: &Value, field: &str) -> Vec<String> {
    let entries = value[field].as_array().into_iter().flatten();
    let texts = entries.filter_map(Value::as_str).map(str::trim);
    texts
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_contact(value: &Value) -> Option<Contact> {
    let id = text(value, "Id");
    let addresses = value["EmailAddresses"].as_array().into_iter().flatten();
    (!id.is_empty()).then(|| Contact {
        id,
        display_name: text(value, "DisplayName"),
        first_name: text(value, "GivenName"),
        last_name: text(value, "Surname"),
        nickname: text(value, "NickName"),
        company: text(value, "CompanyName"),
        job_title: text(value, "JobTitle"),
        department: text(value, "Department"),
        office: text(value, "OfficeLocation"),
        emails: addresses
            .map(|address| text(address, "Address"))
            .filter(|address| !address.is_empty())
            .collect(),
        business_phones: texts(value, "BusinessPhones"),
        home_phones: texts(value, "HomePhones"),
        mobile_phone: text(value, "MobilePhone1"),
        notes: text(value, "PersonalNotes"),
        created: text(value, "CreatedDateTime"),
    })
}

fn fields(contact: &Contact) -> Map<String, Value> {
    let emails: Vec<Value> = contact
        .emails
        .iter()
        .map(|address| json!({"Name": contact.title(), "Address": address}))
        .collect();
    let fields = json!({
        "DisplayName": contact.display_name,
        "GivenName": contact.first_name,
        "Surname": contact.last_name,
        "NickName": contact.nickname,
        "CompanyName": contact.company,
        "JobTitle": contact.job_title,
        "Department": contact.department,
        "OfficeLocation": contact.office,
        "EmailAddresses": emails,
        "BusinessPhones": contact.business_phones,
        "HomePhones": contact.home_phones,
        "MobilePhone1": contact.mobile_phone,
        "PersonalNotes": contact.notes,
    });
    match fields {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}

/// The fields that `changed` has other values for. The rest stays as it is, also what the
/// editor does not show, such as addresses and birthdays.
fn changed_fields(before: &Contact, changed: &Contact) -> Value {
    let old = fields(before);
    let new = fields(changed).into_iter();
    Value::Object(new.filter(|(name, value)| old[name] != *value).collect())
}

fn list_request(skip: usize) -> Request {
    Request::get(format!(
        "{OUTLOOK}/api/v2.0/me/contacts?$top={PAGE_SIZE}&$skip={skip}&$select={FIELDS}&$orderby=DisplayName"
    ))
}

fn contact_url(id: &str) -> String {
    let id = utf8_percent_encode(&address_id(id), NON_ALPHANUMERIC).to_string();
    format!("{OUTLOOK}/api/v2.0/me/contacts/{id}")
}

async fn send(session: &Session, what: &str, mut request: Request) -> Result<Value> {
    let header = ("User-Agent".to_owned(), USER_AGENT.to_owned());
    request.headers.push(header);
    let answer = session
        .send(request, &Scope::new(OUTLOOK, ".default"))
        .await
        .map_err(|error| status_only(what, error))?;
    Ok(answer.body)
}

fn saved(what: &str, answer: &Value) -> Result<Contact> {
    parse_contact(answer)
        .ok_or_else(|| Error::UnexpectedAnswer(format!("Outlook {what}: no contact in the answer")))
}

pub async fn list_contacts(session: &Session) -> Result<Vec<Contact>> {
    let mut contacts: Vec<Contact> = Vec::new();
    for page in 0..MAX_PAGES {
        let body = send(session, "contacts", list_request(page * PAGE_SIZE)).await?;
        let Some(entries) = body["value"].as_array() else {
            return Err(Error::UnexpectedAnswer("Outlook contacts: no list".into()));
        };
        contacts.extend(entries.iter().filter_map(parse_contact));
        if entries.len() < PAGE_SIZE {
            break;
        }
    }
    Ok(contacts)
}

pub async fn create_contact(session: &Session, contact: &Contact) -> Result<Contact> {
    let filled = changed_fields(&Contact::default(), contact);
    let url = format!("{OUTLOOK}/api/v2.0/me/contacts");
    let request = Request::with_body(Method::Post, url, filled);
    saved("new contact", &send(session, "new contact", request).await?)
}

pub async fn update_contact(
    session: &Session,
    before: &Contact,
    changed: &Contact,
) -> Result<Contact> {
    let request = Request::with_body(
        Method::Patch,
        contact_url(&before.id),
        changed_fields(before, changed),
    );
    saved(
        "contact change",
        &send(session, "contact change", request).await?,
    )
}

pub async fn delete_contact(session: &Session, id: &str) -> Result<()> {
    let request = Request::delete(contact_url(id));
    send(session, "contact removal", request).await.map(drop)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Contact, changed_fields, contact_url, parse_contact};

    fn ada() -> Contact {
        Contact {
            id: "AAMk+a/b=".into(),
            display_name: "Ada Example".into(),
            first_name: "Ada".into(),
            last_name: "Example".into(),
            emails: vec!["ada@example.com".into()],
            mobile_phone: "+1 555 0100".into(),
            ..Contact::default()
        }
    }

    #[test]
    fn a_contact_is_read_without_empty_entries() {
        let contact = parse_contact(&json!({
            "Id": "AAMk+a/b=",
            "DisplayName": "Ada Example",
            "GivenName": "Ada",
            "Surname": "Example",
            "NickName": null,
            "EmailAddresses": [{"Name": "Ada", "Address": "ada@example.com"}, {"Name": "", "Address": ""}],
            "BusinessPhones": [""],
            "HomePhones": [],
            "MobilePhone1": "+1 555 0100",
        }));
        assert_eq!(contact, Some(ada()));
        assert_eq!(parse_contact(&json!({"DisplayName": "Without id"})), None);
    }

    #[test]
    fn a_change_sends_only_what_is_different() {
        let mut changed = ada();
        changed.notes = "Met in Zurich".into();
        changed.mobile_phone.clear();
        assert_eq!(
            changed_fields(&ada(), &changed),
            json!({"MobilePhone1": "", "PersonalNotes": "Met in Zurich"})
        );
    }

    #[test]
    fn the_id_is_one_part_of_the_address() {
        assert_eq!(
            contact_url("AAMk+a/b="),
            "https://outlook.office.com/api/v2.0/me/contacts/AAMk%5Fa%2Db%3D"
        );
    }

    #[test]
    fn a_contact_without_a_name_is_shown_by_what_it_has() {
        let phone_only = Contact {
            home_phones: vec!["+1 555 0101".into()],
            ..Contact::default()
        };
        assert_eq!(phone_only.title(), "+1 555 0101");
        assert!(phone_only.can_be_saved());
        assert!(!Contact::default().can_be_saved());
        assert!(ada().has_email(" ADA@example.com"));
    }

    #[test]
    fn business_numbers_come_before_mobile_and_home() {
        let contact = Contact {
            business_phones: vec!["1".into()],
            home_phones: vec!["3".into()],
            mobile_phone: "2".into(),
            ..Contact::default()
        };
        assert_eq!(contact.phones().collect::<Vec<_>>(), ["1", "2", "3"]);
    }
}
