use chatsvc::substrate_search::{
    BestMatch, PEOPLE_GROUP, QueryRequest, QueryResults, SearchIdentity, SearchPerson,
    SearchSession, Suggestions,
};

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::remote::Remote;

impl<R: Remote> SyncEngine<R> {
    pub async fn server_search_init(&self, search_session: &SearchSession) -> Result<()> {
        let identity = self.search_identity().await?;
        self.remote
            .server_search_init(&identity, search_session)
            .await
    }

    /// An empty text returns the zero-query state (top people, recent searches).
    /// A complete email that the people index misses is resolved through `search_people`.
    pub async fn server_suggestions(
        &self,
        search_session: &SearchSession,
        text: &str,
    ) -> Result<Suggestions> {
        self.collect_suggestions(search_session, text, true).await
    }

    /// People-index suggestions without the complete-email directory lookup.
    /// The new-chat field calls `search_people` itself.
    pub async fn server_suggestions_without_email_lookup(
        &self,
        search_session: &SearchSession,
        text: &str,
    ) -> Result<Suggestions> {
        self.collect_suggestions(search_session, text, false).await
    }

    async fn collect_suggestions(
        &self,
        search_session: &SearchSession,
        text: &str,
        resolve_email: bool,
    ) -> Result<Suggestions> {
        let identity = self.search_identity().await?;
        let mut suggestions = self
            .remote
            .server_suggestions(&identity, search_session, text)
            .await?;
        if resolve_email && needs_email_lookup(&suggestions.people, text) {
            // What Teams found is worth showing without the directory too.
            let found = self.people_with_email(text).await.unwrap_or_default();
            put_first(&mut suggestions, found);
        }
        Ok(suggestions)
    }

    /// The directory's answer for a complete email, see [`needs_email_lookup`].
    pub async fn people_with_email(&self, email: &str) -> Result<Vec<SearchPerson>> {
        let external = self.search_people(email).await?;
        Ok(external
            .into_iter()
            .filter_map(|user| {
                let company_name = self.known_organization(&user.id);
                search_person(user, email, company_name)
            })
            .collect())
    }

    pub async fn server_query(
        &self,
        search_session: &SearchSession,
        request: &QueryRequest,
    ) -> Result<QueryResults> {
        let identity = self.search_identity().await?;
        self.remote
            .server_query(&identity, search_session, request)
            .await
    }

    async fn search_identity(&self) -> Result<SearchIdentity> {
        Ok(SearchIdentity {
            user_id: self.my_user_id().await?,
            tenant_id: self.my_tenant_id().await?,
        })
    }
}

fn put_first(suggestions: &mut Suggestions, mut found: Vec<SearchPerson>) {
    for person in &mut found {
        let reference_id = format!(
            "directory:{}",
            person.user_id.as_deref().unwrap_or_default()
        );
        person.reference_id = Some(reference_id.clone());
        // Lists sort Teams' best matches to the top, and nothing matches better than an address.
        suggestions.best_matches.insert(
            0,
            BestMatch {
                group: PEOPLE_GROUP.to_owned(),
                reference_id,
            },
        );
    }
    suggestions.people.splice(0..0, found);
}

/// Whether `text` is a complete email that none of `people` has, so the directory must be asked.
pub fn needs_email_lookup(people: &[SearchPerson], text: &str) -> bool {
    crate::native::is_email_address(text) && !has_person_with_email(people, text)
}

/// Contacts without a user id don't count: nothing can be opened for them, so no list shows them.
fn has_person_with_email(people: &[SearchPerson], email: &str) -> bool {
    let email = email.trim();
    let mut users = people.iter().filter(|person| person.user_id.is_some());
    users.any(|person| {
        person
            .email_addresses
            .iter()
            .any(|address| address.eq_ignore_ascii_case(email))
            || person
                .user_principal_name
                .as_deref()
                .is_some_and(|address| address.eq_ignore_ascii_case(email))
    })
}

fn search_person(
    user: graph::User,
    query: &str,
    company_name: Option<String>,
) -> Option<SearchPerson> {
    if !crate::native::user_has_address(
        user.mail.as_deref(),
        user.user_principal_name.as_deref(),
        query,
    ) {
        return None;
    }
    let email = user
        .mail
        .clone()
        .or_else(|| user.user_principal_name.clone());
    Some(SearchPerson {
        company_name,
        mri: Some(chatsvc::members::user_mri(&user.id)),
        email_addresses: email.into_iter().collect(),
        display_name: user.display_name.unwrap_or_default(),
        user_principal_name: user.user_principal_name,
        user_id: Some(user.id),
        ..SearchPerson::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_person_with_the_typed_address_stays_above_the_best_matches() {
        let person = |id: &str| SearchPerson {
            user_id: Some(id.into()),
            reference_id: Some(id.into()),
            ..SearchPerson::default()
        };
        let mut suggestions = Suggestions {
            people: ["a", "b", "c", "d"].map(person).to_vec(),
            best_matches: ["d", "c", "b", "a"]
                .map(|id| BestMatch {
                    group: PEOPLE_GROUP.to_owned(),
                    reference_id: id.into(),
                })
                .to_vec(),
            ..Suggestions::default()
        };
        put_first(&mut suggestions, vec![person("typed")]);
        suggestions.put_best_matches_first();
        let ids = suggestions
            .people
            .iter()
            .filter_map(|it| it.user_id.as_deref());
        assert_eq!(ids.collect::<Vec<_>>(), ["typed", "d", "c", "b", "a"]);
    }

    #[test]
    fn a_principal_name_still_becomes_a_person_row() {
        let user = graph::User {
            id: "ada".into(),
            display_name: Some("Ada".into()),
            mail: None,
            user_principal_name: Some("ada@other.example".into()),
            job_title: None,
            department: None,
        };
        let person = search_person(user, "Ada@Other.Example", None).unwrap();
        assert_eq!(person.user_id.as_deref(), Some("ada"));
        assert_eq!(person.email_addresses, ["ada@other.example"]);
    }
}
