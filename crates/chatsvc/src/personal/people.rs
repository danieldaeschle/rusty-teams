//! Personal New-chat people search (ADR 0031 capture: `POST …/mt/beta/users/searchUsers`).

use serde_json::{Value, json};
use session::{Method, Request, Session};

use super::cookie_fetch::PersonalCookieTransport;
use super::hosts::PEOPLE_SEARCH_USERS;
use super::protocol::{PersonalOperation, PersonalProtocol};
use crate::error::{Error, Result as ChatResult};
use crate::graph_events::user_id;
use crate::messages::{MessageTransport, ensure_success};

/// One directory hit suitable for New chat picks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalPerson {
    pub user_id: String,
    pub display_name: String,
    pub email: Option<String>,
    pub aliases: Vec<String>,
    pub organization: Option<String>,
}

/// Resolve people by email and/or free-text keyword on the personal middle tier.
pub async fn search_people(session: &Session, query: &str) -> ChatResult<Vec<PersonalPerson>> {
    PersonalProtocol::new()
        .ensure_researched(PersonalOperation::SearchPeople)
        .map_err(Error::from)?;
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let body = if query.contains('@') {
        json!({ "emails": [query], "phones": [] })
    } else {
        json!({ "searchKeyword": query })
    };
    let transport = PersonalCookieTransport::new(session);
    let answer = transport
        .send(Request::with_body(
            Method::Post,
            PEOPLE_SEARCH_USERS.to_owned(),
            body,
        ))
        .await?;
    ensure_success(&answer)?;
    Ok(people_from_search_body(&answer.body))
}

fn people_from_search_body(body: &Value) -> Vec<PersonalPerson> {
    let mut people = Vec::new();
    let Some(map) = body.as_object() else {
        return people;
    };
    for (key, entry) in map {
        let profiles = entry
            .get("userProfiles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        for profile in profiles {
            if let Some(person) = person_from_profile(profile) {
                people.push(person);
            }
        }
        if people.is_empty()
            && entry.get("status").and_then(Value::as_str) == Some("Success")
            && key.contains('@')
        {
            // Rare: status Success with empty profiles — keep the email as a last-resort pick.
            people.push(PersonalPerson {
                user_id: key.to_owned(),
                display_name: key.to_owned(),
                email: Some(key.to_owned()),
                aliases: Vec::new(),
                organization: None,
            });
        }
    }
    people
}

fn person_from_profile(profile: &Value) -> Option<PersonalPerson> {
    let mri = profile.get("mri").and_then(Value::as_str)?;
    let id = user_id(mri);
    if id.is_empty() {
        return None;
    }
    let display_name = profile
        .get("displayName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| {
            profile
                .get("email")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|email| !email.is_empty())
        })
        .or_else(|| {
            profile
                .get("userPrincipalName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|upn| !upn.is_empty())
        })?
        .to_owned();
    let email = profile
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|email| !email.is_empty())
        .map(str::to_owned);
    let upn = profile
        .get("userPrincipalName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|upn| !upn.is_empty())
        .map(str::to_owned);
    let mail = email.clone().or(upn.clone());
    let aliases = upn
        .into_iter()
        .filter(|address| {
            mail.as_ref()
                .is_none_or(|primary| !primary.eq_ignore_ascii_case(address))
        })
        .collect();
    Some(PersonalPerson {
        user_id: id.to_owned(),
        display_name,
        email: mail,
        aliases,
        organization: profile
            .get("tenantName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_body_maps_federated_email_hit() {
        let body = json!({
            "jm@example.test": {
                "status": "Success",
                "userProfiles": [{
                    "mri": "8:orgid:peer-1",
                    "displayName": "Peer One",
                    "email": "jm@example.test",
                    "tenantName": "Example GmbH",
                    "type": "Federated"
                }]
            }
        });
        let people = people_from_search_body(&body);
        assert_eq!(people.len(), 1);
        assert_eq!(people[0].user_id, "peer-1");
        assert_eq!(people[0].display_name, "Peer One");
        assert_eq!(people[0].email.as_deref(), Some("jm@example.test"));
        assert_eq!(people[0].organization.as_deref(), Some("Example GmbH"));
    }

    #[test]
    fn search_body_keeps_a_upn_that_differs_from_mail() {
        let body = json!({
            "ada@upn.example": {
                "status": "Success",
                "userProfiles": [{
                    "mri": "8:orgid:ada-1",
                    "displayName": "Ada",
                    "email": "ada@mail.example",
                    "userPrincipalName": "ada@upn.example"
                }]
            }
        });
        let people = people_from_search_body(&body);
        assert_eq!(people[0].email.as_deref(), Some("ada@mail.example"));
        assert_eq!(people[0].aliases, ["ada@upn.example"]);
    }
}
