//! Favorites, categories and blocked people on the page of the contacts.

use std::collections::BTreeMap;
use std::future::Future;

use app_base::ui_locale::tr;
use chatsvc::contact_book::{Contact, ContactBook, ContactCategory, ContactMarks};
use chatsvc::outlook_people_calendars::error_summary;
use gpui_kit::Context;

use crate::app_state::AppState;
use crate::contacts::{ContactFolder, Contacts};

impl Contacts {
    pub fn is_favorite(&self, id: &str) -> bool {
        self.marks.get(id).is_some_and(|marks| marks.favorite)
    }

    pub fn categories_of(&self, id: &str) -> &[ContactCategory] {
        self.marks.get(id).map_or(&[], |marks| &marks.categories)
    }

    pub fn is_blocked(&self, contact: &Contact) -> bool {
        self.blocked.contains(&contact.user_id)
    }

    /// Teams blocks people of other organizations, colleagues only where the organization allows it.
    pub fn can_block(&self, contact: &Contact, colleagues_too: bool) -> bool {
        let tenant = &contact.tenant_id;
        let is_outside = (self.own_tenant.as_ref())
            .is_some_and(|own| !tenant.is_empty() && !own.eq_ignore_ascii_case(tenant));
        !contact.user_id.is_empty() && (is_outside || colleagues_too)
    }

    /// Teams has no list of categories of its own: one exists while a contact has it.
    pub fn categories(&self) -> Vec<ContactCategory> {
        let mut named = BTreeMap::new();
        for category in self.marks.values().flat_map(|marks| &marks.categories) {
            let key = (category.name.to_lowercase(), category.name.clone());
            named.entry(key).or_insert_with(|| category.clone());
        }
        named.into_values().collect()
    }

    pub fn is_in(&self, folder: &ContactFolder, contact: &Contact) -> bool {
        match folder {
            ContactFolder::All => true,
            ContactFolder::Favorites => self.is_favorite(&contact.id),
            ContactFolder::Category(name) => {
                (self.categories_of(&contact.id).iter()).any(|category| category.name == *name)
            }
        }
    }
}

fn with_category(marks: &mut ContactMarks, category: &ContactCategory, on: bool) {
    (marks.categories).retain(|known| known.name != category.name);
    if on {
        marks.categories.push(category.clone());
    }
}

impl AppState {
    pub fn set_contact_favorite(&mut self, id: &str, favorite: bool, cx: &mut Context<Self>) {
        let (done, failed) = match favorite {
            true => ("favorite_added", "favorite_add_failed"),
            false => ("favorite_removed", "favorite_remove_failed"),
        };
        self.change_marks(
            id,
            (done, failed),
            move |marks| marks.favorite = favorite,
            move |book, id| async move { book.set_favorite(&id, favorite).await },
            cx,
        );
    }

    pub fn set_contact_category(
        &mut self,
        id: &str,
        category: ContactCategory,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        let (done, failed) = match on {
            true => ("category_added", "category_add_failed"),
            false => ("category_removed", "category_remove_failed"),
        };
        let shown = category.clone();
        self.change_marks(
            id,
            (done, failed),
            move |marks| with_category(marks, &shown, on),
            move |book, id| async move { book.set_category(&id, &category, on).await },
            cx,
        );
    }

    pub fn clear_contact_categories(&mut self, id: &str, cx: &mut Context<Self>) {
        let categories = self.contacts.categories_of(id).to_vec();
        self.change_marks(
            id,
            ("category_removed", "category_remove_failed"),
            |marks| marks.categories.clear(),
            move |book, id| async move {
                for category in &categories {
                    book.set_category(&id, category, false).await?;
                }
                Ok(())
            },
            cx,
        );
    }

    /// Shows the change at once and takes it back when Teams does not accept it.
    fn change_marks<Sent>(
        &mut self,
        id: &str,
        (done, failed): (&'static str, &'static str),
        change: impl FnOnce(&mut ContactMarks),
        send: impl FnOnce(ContactBook, String) -> Sent,
        cx: &mut Context<Self>,
    ) where
        Sent: Future<Output = chatsvc::Result<()>> + Send + 'static,
    {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let Some(marks) = self.contacts.marks.get_mut(id) else {
            return;
        };
        let before = marks.clone();
        change(marks);
        let (shown, id) = (marks.clone(), id.to_owned());
        self.contacts.changes += 1;
        self.contacts_changed(cx);
        let done = tr(&format!("contact_tags.{done}"));
        let Some(engine) = engine else {
            return self.raise_notice(done, None, cx);
        };
        let sent = crate::runtime::spawn(send(
            ContactBook::new(engine.remote().session()),
            id.clone(),
        ));
        cx.spawn(async move |this, cx| {
            let answer = sent.await;
            this.update(cx, |state, cx| {
                let reason = match answer {
                    Ok(Ok(())) => {
                        // A list that was read meanwhile may not have the change yet.
                        state.contacts.changes += 1;
                        return state.raise_notice(done, None, cx);
                    }
                    Ok(Err(error)) => error_summary(&error),
                    Err(_) => "cancelled".to_owned(),
                };
                if let Some(marks) = state.contacts.marks.get_mut(&id)
                    && *marks == shown
                {
                    *marks = before;
                }
                state.contacts.changes += 1;
                state.contacts_changed(cx);
                state.contact_action_failed(&format!("contact_tags.{failed}"), &reason, cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn set_contact_blocked(&mut self, user_id: &str, blocked: bool, cx: &mut Context<Self>) {
        let Some(engine) = self.chat_action_engine(cx) else {
            return;
        };
        let (done, failed) = match blocked {
            true => ("person_blocked", "block_failed"),
            false => ("person_unblocked", "unblock_failed"),
        };
        let (done, failed) = (
            format!("contact_tags.{done}"),
            format!("contact_tags.{failed}"),
        );
        let user_id = user_id.to_owned();
        let Some(engine) = engine else {
            return self.contact_blocked(user_id, blocked, &done, cx);
        };
        let person = user_id.clone();
        let sent = crate::runtime::spawn(async move {
            match blocked {
                true => engine.block_person(&person).await,
                false => engine.unblock_person(&person).await,
            }
        });
        cx.spawn(async move |this, cx| {
            let answer = sent.await;
            this.update(cx, |state, cx| match answer {
                Ok(Ok(())) => state.contact_blocked(user_id, blocked, &done, cx),
                // The answer names the person, so it stays out of the diagnostics.
                Ok(Err(_)) => state.contact_action_failed(&failed, "refused", cx),
                Err(_) => state.contact_action_failed(&failed, "cancelled", cx),
            })
            .ok();
        })
        .detach();
    }

    fn contact_blocked(
        &mut self,
        user_id: String,
        blocked: bool,
        notice: &str,
        cx: &mut Context<Self>,
    ) {
        match blocked {
            true => self.contacts.blocked.insert(user_id),
            false => self.contacts.blocked.remove(&user_id),
        };
        self.contacts.changes += 1;
        self.raise_notice(tr(notice), None, cx);
        self.contacts_changed(cx);
    }
}
