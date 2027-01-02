//! "Notify when available": Teams keeps the followed people as tagged contacts in the address book
//! of the account.

use serde_json::{Value, json};
use session::Session;

use crate::contact_book::{ContactBook, TagList, has_tag, one_change};
use crate::error::Result;
use crate::pins::{CsaTransport, SessionTransport};

const FOLLOWED_TAG: &str = "Tagged";
const ORGID_PREFIX: &str = "8:orgid:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowedContact {
    pub user_id: String,
    pub name: String,
}

pub struct FollowedPeople<T: CsaTransport = SessionTransport> {
    book: ContactBook<T>,
}

impl FollowedPeople<SessionTransport> {
    pub fn new(session: &Session) -> Self {
        let book = ContactBook::new(session);
        FollowedPeople { book }
    }
}

impl<T: CsaTransport> FollowedPeople<T> {
    pub fn with_transport(transport: T, region: &str) -> Self {
        let book = ContactBook::with_transport(transport, region);
        FollowedPeople { book }
    }

    pub async fn list(&self) -> Result<Vec<FollowedContact>> {
        let contacts = self.book.contacts().await?;
        Ok(contacts
            .iter()
            .filter(|contact| is_followed(contact))
            .filter_map(|contact| {
                Some(FollowedContact {
                    user_id: user_id(contact)?,
                    name: contact
                        .pointer("/name/displayName")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                })
            })
            .collect())
    }

    /// Somebody who is no contact yet becomes one, as in Teams. `tenant_id` is their organization.
    pub async fn follow(&self, followed_id: &str, tenant_id: &str) -> Result<()> {
        let _alone = one_change().await;
        match self.contact_of(followed_id).await? {
            Some(contact) if is_followed(&contact) => Ok(()),
            Some(contact) => self.change_tag(&contact, "Post").await,
            None => {
                let body = json!({
                    "webAccounts": [{
                        "userId": format!("OID:{followed_id}@{tenant_id}"),
                        "service": {"name": "Profile"},
                        "source": {"type": "Profile"},
                    }],
                    "systemTags": [{"displayName": FOLLOWED_TAG}],
                });
                self.book.add(body).await
            }
        }
    }

    pub async fn unfollow(&self, followed_id: &str) -> Result<()> {
        let _alone = one_change().await;
        match self.contact_of(followed_id).await? {
            Some(contact) if is_followed(&contact) => self.change_tag(&contact, "Delete").await,
            _ => Ok(()),
        }
    }

    async fn contact_of(&self, followed_id: &str) -> Result<Option<Value>> {
        let contacts = self.book.contacts().await?;
        Ok(contacts
            .into_iter()
            .find(|contact| user_id(contact).as_deref() == Some(followed_id)))
    }

    async fn change_tag(&self, contact: &Value, action: &str) -> Result<()> {
        let tag = json!({"displayName": FOLLOWED_TAG, "action": action});
        self.book.change_tag(contact, TagList::System, tag).await
    }
}

fn is_followed(contact: &Value) -> bool {
    has_tag(contact, TagList::System, FOLLOWED_TAG)
}

fn user_id(contact: &Value) -> Option<String> {
    let mri = contact["mri"].as_str()?;
    Some(mri.strip_prefix(ORGID_PREFIX).unwrap_or(mri).to_owned())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use session::{ApiResponse, Method, Request};

    use super::*;

    struct Book {
        requests: Mutex<Vec<Request>>,
    }

    impl CsaTransport for &Book {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            let second = request.url.contains("skipToken");
            self.requests.lock().unwrap().push(request);
            let body = if second {
                json!({"value": [
                    {"id": "c2", "mri": "8:orgid:bob", "defaultEmail": "bob@example.com",
                     "name": {"displayName": "Bob"}, "systemTags": [{"displayName": "SfbFavorites"}]},
                ]})
            } else {
                json!({"skipToken": "a+b", "value": [
                    {"id": "c/1", "mri": "8:orgid:ann", "defaultEmail": "ann@example.com",
                     "name": {"displayName": "Ann"}, "systemTags": [{"displayName": "Tagged"}]},
                ]})
            };
            Ok(ApiResponse {
                status: 200,
                body,
                retry_after: None,
            })
        }
    }

    fn book() -> Book {
        Book {
            requests: Mutex::default(),
        }
    }

    fn last(book: &Book) -> (Method, String, Value) {
        let requests = book.requests.lock().unwrap();
        let request = requests.last().unwrap();
        (
            request.method,
            request.url.clone(),
            request.body.clone().unwrap_or_default(),
        )
    }

    #[tokio::test]
    async fn the_tagged_contacts_of_every_page_are_followed() {
        let book = book();
        let people = FollowedPeople::with_transport(&book, "emea");
        let ann = FollowedContact {
            user_id: "ann".into(),
            name: "Ann".into(),
        };
        assert_eq!(people.list().await.unwrap(), [ann]);
        assert!(last(&book).1.ends_with("&skipToken=a%2Bb"));
    }

    #[tokio::test]
    async fn a_contact_keeps_its_other_tags() {
        let book = book();
        let people = FollowedPeople::with_transport(&book, "emea");
        people.follow("bob", "tenant").await.unwrap();
        let (method, url, body) = last(&book);
        assert!(method == Method::Patch && url.ends_with("/c2?isConcatenatedId=false"));
        assert_eq!(
            body["systemTags"],
            json!([{"displayName": "SfbFavorites"}, {"displayName": "Tagged", "action": "Post"}])
        );

        people.unfollow("ann").await.unwrap();
        let (_, url, body) = last(&book);
        assert!(url.contains("/c-1?"), "{url}");
        assert_eq!(
            body["systemTags"],
            json!([{"displayName": "Tagged", "action": "Delete"}])
        );
    }

    #[tokio::test]
    async fn somebody_new_becomes_a_contact_and_a_stranger_is_not_unfollowed() {
        let book = book();
        let people = FollowedPeople::with_transport(&book, "emea");
        people.follow("cy", "tenant").await.unwrap();
        let (method, _, body) = last(&book);
        assert!(method == Method::Post);
        assert_eq!(body["webAccounts"][0]["userId"], "OID:cy@tenant");

        people.unfollow("cy").await.unwrap();
        assert!(last(&book).0 == Method::Get);
    }
}
