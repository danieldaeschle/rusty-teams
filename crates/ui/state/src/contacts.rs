//! The user's saved contacts and the page that lists them, as Teams' People app does.

use std::collections::{HashMap, HashSet};

use app_base::ui_locale::tr;
use chatsvc::contact_book::{BookContact, Contact, ContactBook, ContactMarks};
use chatsvc::emotions::user_id_from_mri;
use chatsvc::outlook_people_calendars::error_summary;
use gpui_kit::{Context, Task};
use teams_core::PersonProfile;

use crate::account_context::TeamsContext;
use crate::app_state::{AppEvent, AppState};

/// `AppState::contacts`: the list, and whether its page is open.
#[derive(Debug, Clone, Default)]
pub struct Contacts {
    pub open: bool,
    /// Counts how often the page was opened: each time it starts without a search.
    pub visits: usize,
    pub list: Vec<Contact>,
    /// What Teams keeps beside the fields, by the id of the contact.
    pub marks: HashMap<String, ContactMarks>,
    /// User ids of the blocked people.
    pub blocked: HashSet<String>,
    /// The id of the user's organization.
    pub own_tenant: Option<String>,
    pub loaded: bool,
    pub loading: bool,
    /// The last read failed and there is no list to show.
    pub failed: bool,
    /// A read that began before a change would bring back the old list.
    pub(crate) changes: usize,
}

impl Contacts {
    pub fn with_email(&self, email: &str) -> Option<&Contact> {
        self.list.iter().find(|contact| contact.has_email(email))
    }

    pub fn saved_as(&self, user_id: &str, email: &str) -> Option<&Contact> {
        let of_account = (self.list.iter()).find(|contact| contact.user_id == user_id);
        of_account.or_else(|| self.with_email(email))
    }

    fn put(&mut self, BookContact { contact, marks }: BookContact) {
        self.changes += 1;
        self.marks.insert(contact.id.clone(), marks);
        match self.list.iter_mut().find(|known| known.id == contact.id) {
            Some(known) => *known = contact,
            None => self.list.push(contact),
        }
    }

    fn take(&mut self, id: &str) {
        self.changes += 1;
        self.list.retain(|contact| contact.id != id);
        self.marks.remove(id);
    }
}

/// What the list of the page shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ContactFolder {
    #[default]
    All,
    Favorites,
    Category(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ContactSort {
    #[default]
    FirstName,
    LastName,
    Company,
    RecentlyAdded,
}

impl ContactSort {
    pub const ALL: [Self; 4] = [
        Self::FirstName,
        Self::LastName,
        Self::Company,
        Self::RecentlyAdded,
    ];

    fn key(self, contact: &Contact) -> String {
        let named = match self {
            Self::FirstName => &contact.first_name,
            Self::LastName => &contact.last_name,
            Self::Company => &contact.company,
            Self::RecentlyAdded => return contact.created.clone(),
        };
        match (named.is_empty(), self) {
            (true, Self::Company) | (false, _) => named.to_lowercase(),
            (true, _) => contact.title().to_lowercase(),
        }
    }
}

/// The contacts that hold every word of `query`, in the wanted order. `ascending` is A to Z, and
/// old to new for the time they were added.
pub fn listed_contacts(
    contacts: &[Contact],
    query: &str,
    sort: ContactSort,
    ascending: bool,
) -> Vec<Contact> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut listed: Vec<Contact> = contacts
        .iter()
        .filter(|contact| {
            let text = searched_text(contact);
            words.iter().all(|word| text.contains(word.as_str()))
        })
        .cloned()
        .collect();
    listed.sort_by_cached_key(|contact| (sort.key(contact), contact.title().to_lowercase()));
    if !ascending {
        listed.reverse();
    }
    if sort == ContactSort::Company {
        // Without a company there is nothing to sort by, so they stay below in both directions.
        listed.sort_by_key(|contact| contact.company.is_empty());
    }
    listed
}

fn searched_text(contact: &Contact) -> String {
    let single = [
        &contact.display_name,
        &contact.first_name,
        &contact.last_name,
        &contact.nickname,
        &contact.company,
    ];
    let mut text = single.map(String::as_str).join("\n");
    for part in contact.emails.iter().map(String::as_str) {
        text.push('\n');
        text.push_str(part);
    }
    for phone in contact.phones() {
        text.push('\n');
        text.push_str(phone);
    }
    text.to_lowercase()
}

/// The contact "Add to contacts" makes of somebody's profile.
pub fn contact_of_profile(profile: &PersonProfile, name: &str) -> Contact {
    let text = |text: &Option<String>| text.clone().unwrap_or_default();
    let (first_name, last_name) = split_name(name);
    Contact {
        user_id: profile.user_id.clone(),
        display_name: name.to_owned(),
        first_name,
        last_name,
        company: text(&profile.company),
        job_title: text(&profile.job_title),
        department: text(&profile.department),
        office: text(&profile.office_location),
        emails: profile.email.iter().cloned().collect(),
        business_phones: profile.work_phones.clone(),
        mobile_phone: text(&profile.mobile_phone),
        ..Contact::default()
    }
}

/// Reads "Example, Ada" as organizations write it, and "Ada Example".
fn split_name(name: &str) -> (String, String) {
    let (first, last) = match name.split_once(',') {
        Some((last, first)) => (first, last),
        None => name.rsplit_once(' ').unwrap_or((name, "")),
    };
    (first.trim().to_owned(), last.trim().to_owned())
}

impl AppState {
    /// Contacts live in the mailbox of the own organization. Teams hides them for a guest too.
    pub fn supports_contacts(&self) -> bool {
        self.mode.context != TeamsContext::Personal
            && !(self.orgs.active_guest()).is_some_and(|org| !org.member)
    }

    pub fn open_contacts(&mut self, cx: &mut Context<Self>) {
        if !self.supports_contacts() {
            return;
        }
        self.close_pages();
        self.contacts.open = true;
        self.contacts.visits += 1;
        self.load_contacts(cx);
        cx.emit(AppEvent::Contacts);
        cx.notify();
    }

    pub fn close_contacts(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.contacts.open) {
            cx.emit(AppEvent::Contacts);
            cx.notify();
        }
    }

    /// For the profile card, which only needs to know who is saved already.
    pub fn load_contacts_once(&mut self, cx: &mut Context<Self>) {
        if !self.contacts.loaded && !self.contacts.failed {
            self.load_contacts(cx);
        }
    }

    pub fn load_contacts(&mut self, cx: &mut Context<Self>) {
        if self.contacts.loading || !self.supports_contacts() {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            if self.mode.demo && !self.contacts.loaded {
                self.contacts.list = crate::demo::contacts();
                self.contacts.marks = crate::demo::contact_marks();
                self.contacts.own_tenant = Some("contoso".into());
                self.contacts.loaded = true;
                self.contacts_changed(cx);
            }
            return;
        };
        self.contacts.loading = true;
        self.contacts.failed = false;
        let changes = self.contacts.changes;
        let read = crate::runtime::spawn(async move {
            let book = ContactBook::new(engine.remote().session());
            let (list, blocked, own_tenant) =
                tokio::join!(book.list(), engine.blocked_people(), engine.my_tenant_id());
            list.map(|list| (list, blocked.ok(), own_tenant.ok()))
        });
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            this.update(cx, |state, cx| {
                state.contacts.loading = false;
                match answer {
                    Ok(Ok(_)) if state.contacts.changes != changes => state.load_contacts(cx),
                    Ok(Ok((list, blocked, own_tenant))) => {
                        let contacts = &mut state.contacts;
                        contacts.marks = (list.iter())
                            .map(|entry| (entry.contact.id.clone(), entry.marks.clone()))
                            .collect();
                        contacts.list = list.into_iter().map(|entry| entry.contact).collect();
                        if let Some(blocked) = blocked {
                            let people = blocked.iter();
                            contacts.blocked =
                                people.map(|mri| user_id_from_mri(mri).to_owned()).collect();
                        }
                        contacts.own_tenant = own_tenant.or(contacts.own_tenant.take());
                        contacts.loaded = true;
                    }
                    Ok(Err(error)) => {
                        let reason = error_summary(&error);
                        (state.diagnostics).record(format!("contacts: not listed: {reason}"));
                        state.contacts.failed = !state.contacts.loaded;
                    }
                    Err(_) => state.contacts.failed = !state.contacts.loaded,
                }
                state.contacts_changed(cx);
            })
            .ok();
        })
        .detach();
        self.contacts_changed(cx);
    }

    pub(crate) fn contacts_changed(&mut self, cx: &mut Context<Self>) {
        if self.contacts.open {
            cx.emit(AppEvent::Contacts);
        }
        cx.notify();
    }

    /// Saves a new contact, or the changes to `before`. Answers whether that worked.
    pub fn save_contact(
        &mut self,
        before: Option<Contact>,
        changed: Contact,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        if before.as_ref() == Some(&changed) {
            return Task::ready(true);
        }
        let Some(engine) = self.chat_action_engine(cx) else {
            return Task::ready(false);
        };
        let Some(engine) = engine else {
            let mut contact = changed;
            if contact.id.is_empty() {
                contact.id = format!("demo-contact-{}", self.contacts.changes + 100);
            }
            let marks = self.contacts.marks.get(&contact.id).cloned();
            let marks = marks.unwrap_or_default();
            self.contact_saved(BookContact { contact, marks }, cx);
            return Task::ready(true);
        };
        let write = crate::runtime::spawn(async move {
            let book = ContactBook::new(engine.remote().session());
            if let Some(before) = &before {
                return book.update(&before.id, before, &changed).await;
            }
            let mut contact = changed;
            if !contact.user_id.is_empty() && contact.tenant_id.is_empty() {
                match engine.my_tenant_id().await {
                    Ok(tenant) => contact.tenant_id = tenant,
                    // Saved by its fields alone.
                    Err(_) => contact.user_id.clear(),
                }
            }
            book.create(&contact).await
        });
        cx.spawn(async move |this, cx| {
            let answer = write.await;
            let worked = matches!(answer, Ok(Ok(_)));
            this.update(cx, |state, cx| match answer {
                Ok(Ok(contact)) => state.contact_saved(contact, cx),
                Ok(Err(error)) => {
                    state.contact_action_failed("contacts.save_failed", &error_summary(&error), cx)
                }
                Err(_) => state.contact_action_failed("contacts.save_failed", "cancelled", cx),
            })
            .ok();
            worked
        })
    }

    fn contact_saved(&mut self, contact: BookContact, cx: &mut Context<Self>) {
        self.contacts.put(contact);
        self.raise_notice(tr("contacts.saved"), None, cx);
        self.contacts_changed(cx);
    }

    pub fn delete_contact(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let id = id.to_owned();
        let Some(engine) = engine else {
            return self.contact_deleted(&id, cx);
        };
        let removed = id.clone();
        let write = crate::runtime::spawn(async move {
            ContactBook::new(engine.remote().session())
                .delete(&removed)
                .await
        });
        cx.spawn(async move |this, cx| {
            let answer = write.await;
            this.update(cx, |state, cx| match answer {
                Ok(Ok(())) => state.contact_deleted(&id, cx),
                Ok(Err(error)) => {
                    let reason = error_summary(&error);
                    state.contact_action_failed("contacts.delete_failed", &reason, cx)
                }
                Err(_) => state.contact_action_failed("contacts.delete_failed", "cancelled", cx),
            })
            .ok();
        })
        .detach();
    }

    fn contact_deleted(&mut self, id: &str, cx: &mut Context<Self>) {
        self.contacts.take(id);
        self.raise_notice(tr("contacts.deleted"), None, cx);
        self.contacts_changed(cx);
    }

    pub(crate) fn contact_action_failed(
        &mut self,
        notice: &str,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        self.diagnostics.record(format!("{notice}: {reason}"));
        self.raise_notice(tr(notice), None, cx);
        // Somebody may have changed or removed it elsewhere meanwhile.
        self.load_contacts(cx);
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::contact_book::Contact;

    use super::{BookContact, ContactMarks, ContactSort, Contacts, listed_contacts, split_name};

    fn contact(first: &str, last: &str, company: &str, created: &str) -> Contact {
        Contact {
            id: format!("{first}{last}"),
            display_name: format!("{first} {last}"),
            first_name: first.into(),
            last_name: last.into(),
            company: company.into(),
            created: created.into(),
            emails: vec![format!("{}@example.com", first.to_lowercase())],
            ..Contact::default()
        }
    }

    fn sorted(query: &str, sort: ContactSort, ascending: bool) -> Vec<String> {
        let contacts = [
            contact("Cy", "Archer", "", "2026-03-01"),
            contact("Ada", "Example", "Northwind", "2026-02-01"),
            contact("Ben", "Baker", "Contoso", "2026-01-01"),
        ];
        let listed = listed_contacts(&contacts, query, sort, ascending);
        listed
            .into_iter()
            .map(|contact| contact.first_name)
            .collect()
    }

    #[test]
    fn contacts_are_sorted_by_each_field_in_both_directions() {
        assert_eq!(
            sorted("", ContactSort::FirstName, true),
            ["Ada", "Ben", "Cy"]
        );
        assert_eq!(
            sorted("", ContactSort::LastName, true),
            ["Cy", "Ben", "Ada"]
        );
        assert_eq!(sorted("", ContactSort::Company, true), ["Ben", "Ada", "Cy"]);
        assert_eq!(
            sorted("", ContactSort::Company, false),
            ["Ada", "Ben", "Cy"]
        );
        assert_eq!(
            sorted("", ContactSort::RecentlyAdded, false),
            ["Cy", "Ada", "Ben"]
        );
    }

    #[test]
    fn a_search_needs_every_word_in_any_field() {
        assert_eq!(sorted("north ada", ContactSort::FirstName, true), ["Ada"]);
        assert_eq!(sorted("BEN@example", ContactSort::FirstName, true), ["Ben"]);
        assert!(sorted("ada contoso", ContactSort::FirstName, true).is_empty());
    }

    #[test]
    fn names_of_both_orders_are_split() {
        let both = |first: &str, last: &str| (first.to_owned(), last.to_owned());
        assert_eq!(split_name("Ada Example"), both("Ada", "Example"));
        assert_eq!(split_name("Example, Ada"), both("Ada", "Example"));
        assert_eq!(split_name("Ada"), both("Ada", ""));
    }

    #[test]
    fn a_saved_contact_takes_the_place_of_the_old_one() {
        let mut contacts = Contacts::default();
        contacts.put(BookContact {
            contact: contact("Ada", "Example", "", ""),
            marks: ContactMarks::default(),
        });
        let mut changed = contact("Ada", "Example", "", "");
        changed.notes = "New".into();
        contacts.put(BookContact {
            contact: changed,
            marks: ContactMarks::default(),
        });
        assert_eq!(contacts.list.len(), 1);
        assert_eq!(contacts.with_email("ADA@example.com").unwrap().notes, "New");
        contacts.take("AdaExample");
        assert!(contacts.list.is_empty());
    }
}
