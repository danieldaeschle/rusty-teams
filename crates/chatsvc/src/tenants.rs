//! The organizations the signed-in account belongs to, as the Teams org switcher lists them.
use serde_json::Value;
use session::{Method, Session};

use crate::cards::spaces_scope;
use crate::endpoints;
use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tenant {
    pub id: String,
    pub name: String,
    /// The account is a guest here. An account can be a member of more than one tenant, so
    /// `guest == false` does not name the home tenant: `home` does.
    pub guest: bool,
    /// The account's home tenant, the one a session without a tenant signs in to. At most one
    /// tenant of a list carries it once [`settle_home`] ran.
    pub home: bool,
    /// The account's user id in this tenant; a guest has its own id in every tenant.
    pub user_id: Option<String>,
}

/// Every tenant of the account, member tenants first. Several can be marked `home` when the
/// account is a member of more than one: [`settle_home`] picks the real one.
pub async fn list_tenants(session: &Session) -> Result<Vec<Tenant>> {
    let endpoints = endpoints::resolve(session).await;
    let url = format!("{}/beta/users/tenants", endpoints.middle_tier);
    let answer = session
        .request(Method::Get, &url, &spaces_scope(), None)
        .await?;
    parse_tenants(&answer.body)
        .ok_or_else(|| Error::UnexpectedAnswer(format!("{url}: no tenant list")))
}

fn parse_tenants(body: &Value) -> Option<Vec<Tenant>> {
    let mut tenants: Vec<Tenant> = body
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let guest = entry["userType"]
                .as_str()
                .is_some_and(|kind| kind.eq_ignore_ascii_case("guest"));
            Some(Tenant {
                id: entry["tenantId"].as_str()?.to_ascii_lowercase(),
                name: entry["tenantName"].as_str()?.to_owned(),
                guest,
                home: !guest,
                user_id: entry["userId"].as_str().map(str::to_ascii_lowercase),
            })
        })
        .collect();
    tenants.sort_by_key(|tenant| tenant.guest);
    Some(tenants)
}

/// Whether more than one tenant could be the home tenant, so [`settle_home`] needs the
/// account's home user id to tell them apart.
pub fn home_is_ambiguous(tenants: &[Tenant]) -> bool {
    tenants.iter().filter(|tenant| tenant.home).count() > 1
}

/// Lists the home tenant first. A successful account lookup with no matching member
/// keeps the tenant list's fallback order. A failed lookup leaves an ambiguous list unresolved.
pub fn settle_home(mut tenants: Vec<Tenant>, home_user_id: Option<&str>) -> Vec<Tenant> {
    let candidates = || tenants.iter().enumerate().filter(|(_, tenant)| tenant.home);
    let home = if home_is_ambiguous(&tenants) {
        home_user_id.and_then(|home_user_id| {
            let mut matching = candidates().filter(|(_, tenant)| {
                tenant
                    .user_id
                    .as_deref()
                    .is_some_and(|user_id| user_id.eq_ignore_ascii_case(home_user_id))
            });
            match (matching.next(), matching.next()) {
                (Some((index, _)), None) => Some(index),
                (None, _) => {
                    unique_index(candidates().filter(|(_, tenant)| tenant.user_id.is_none()))
                        .or_else(|| candidates().next().map(|(index, _)| index))
                }
                _ => None,
            }
        })
    } else {
        unique_index(candidates())
    };
    for (index, tenant) in tenants.iter_mut().enumerate() {
        tenant.home = Some(index) == home;
    }
    tenants.sort_by_key(|tenant| !tenant.home);
    tenants
}

fn unique_index<T>(mut candidates: impl Iterator<Item = (usize, T)>) -> Option<usize> {
    let (index, _) = candidates.next()?;
    candidates.next().is_none().then_some(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lists_the_home_tenant_first_and_marks_guest_tenants() {
        let body = json!([
            {"tenantId": "BBBB-GUEST", "tenantName": "Guest Org", "userType": "guest", "userId": "AB-12"},
            {"tenantId": "aaaa-home", "tenantName": "Home Org", "userType": "member"},
            {"tenantName": "no id"},
        ]);
        assert_eq!(
            parse_tenants(&body).unwrap(),
            vec![
                Tenant {
                    id: "aaaa-home".into(),
                    name: "Home Org".into(),
                    guest: false,
                    home: true,
                    user_id: None,
                },
                Tenant {
                    id: "bbbb-guest".into(),
                    name: "Guest Org".into(),
                    guest: true,
                    home: false,
                    user_id: Some("ab-12".into()),
                },
            ]
        );
        assert_eq!(parse_tenants(&json!({"error": 1})), None);
    }

    fn member(id: &str, user_id: Option<&str>) -> Value {
        json!({"tenantId": id, "tenantName": id, "userType": "member", "userId": user_id})
    }

    fn homes(tenants: &[Tenant]) -> Vec<(&str, bool)> {
        tenants
            .iter()
            .map(|tenant| (tenant.id.as_str(), tenant.home))
            .collect()
    }

    #[test]
    fn a_member_of_two_tenants_has_one_home_tenant_the_one_with_its_home_user_id() {
        let body = json!([
            member("aaaa-other", Some("11-aa")),
            member("bbbb-home", Some("22-BB")),
            {"tenantId": "cccc-guest", "tenantName": "Guest", "userType": "guest", "userId": "33"},
        ]);
        let tenants = parse_tenants(&body).unwrap();
        assert!(home_is_ambiguous(&tenants));
        let settled = settle_home(tenants.clone(), Some("22-bb"));
        assert!(!home_is_ambiguous(&settled));
        assert_eq!(
            homes(&settled),
            [
                ("bbbb-home", true),
                ("aaaa-other", false),
                ("cccc-guest", false)
            ]
        );
        // The other member tenant is still not a guest tenant.
        assert!(!settled[1].guest);
        assert!(
            settle_home(tenants.clone(), None)
                .iter()
                .all(|tenant| !tenant.home)
        );
        assert_eq!(
            homes(&settle_home(tenants, Some("unmatched")))[0],
            ("aaaa-other", true)
        );
    }

    #[test]
    fn without_a_matching_user_id_the_only_member_tenant_without_one_is_home() {
        let body = json!([
            member("aaaa-other", Some("11-aa")),
            member("bbbb-home", None)
        ]);
        let settled = settle_home(parse_tenants(&body).unwrap(), Some("99"));
        assert_eq!(
            homes(&settled),
            [("bbbb-home", true), ("aaaa-other", false)]
        );
    }

    #[test]
    fn a_single_member_tenant_stays_home_whatever_the_user_id() {
        let body = json!([
            {"tenantId": "bbbb-guest", "tenantName": "Guest", "userType": "guest", "userId": "33"},
            member("aaaa-home", Some("11-aa")),
        ]);
        let tenants = parse_tenants(&body).unwrap();
        assert!(!home_is_ambiguous(&tenants));
        let settled = settle_home(tenants, Some("other"));
        assert_eq!(
            homes(&settled),
            [("aaaa-home", true), ("bbbb-guest", false)]
        );
    }
}
