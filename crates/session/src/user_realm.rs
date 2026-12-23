//! Microsoft user-realm answer used to pick Work vs Personal before opening a browser profile.

use serde::Deserialize;

const USER_REALM_ENDPOINT: &str = "https://login.microsoftonline.com/GetUserRealm.srf";
/// The domain Microsoft names for outlook.com, hotmail.com, gmail.com and other emails it sends to
/// `login.live.com`. A personal account can also have a domain that it answers `Unknown` for.
const CONSUMER_DOMAIN_NAME: &str = "live.com";
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// How Microsoft classifies an email for sign-in routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealmKind {
    /// Entra work or school domain.
    Work,
    /// Consumer Microsoft account domain (outlook.com, hotmail.com, live.com, …).
    Personal,
    /// Microsoft knows no organization with this domain: need a bootstrap login and claims.
    Unknown,
}

#[derive(Debug, Deserialize)]
struct UserRealmResponse {
    #[serde(rename = "NameSpaceType")]
    name_space_type: Option<String>,
    #[serde(rename = "DomainName")]
    domain_name: Option<String>,
}

/// Builds the `GetUserRealm.srf` URL for an email, so the request and its tests agree on the
/// exact query string without a live call.
pub(crate) fn user_realm_url(email: &str) -> String {
    let login = url::form_urlencoded::byte_serialize(email.as_bytes()).collect::<String>();
    format!("{USER_REALM_ENDPOINT}?login={login}&json=1")
}

/// Asks Microsoft whether `email` is a work/school or a consumer account, before any browser
/// profile opens (ADR 0031). An error means that nobody answered; it says nothing about the email.
pub async fn lookup_realm(email: &str) -> Result<RealmKind, String> {
    crate::ensure_crypto_provider();
    let client = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())?;
    let response = client
        .get(user_realm_url(email))
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|error| error.to_string())?;
    let body = response.text().await.map_err(|error| error.to_string())?;
    classify_realm_json(&body)
}

/// Classifies a `userrealm` response body.
pub fn classify_realm_json(body: &str) -> Result<RealmKind, String> {
    let parsed: UserRealmResponse =
        serde_json::from_str(body).map_err(|error| error.to_string())?;
    if parsed
        .domain_name
        .is_some_and(|domain| domain.eq_ignore_ascii_case(CONSUMER_DOMAIN_NAME))
    {
        return Ok(RealmKind::Personal);
    }
    Ok(match parsed.name_space_type.as_deref() {
        Some("Managed" | "Federated") => RealmKind::Work,
        _ => RealmKind::Unknown,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_email_that_signs_in_at_live_com_is_personal() {
        // As the endpoint answers: it has no field that says "consumer".
        let body = r#"{"State":3,"UserState":2,"Login":"a@outlook.com","NameSpaceType":"Federated","DomainName":"live.com","FederationBrandName":"Windows Live"}"#;
        assert_eq!(classify_realm_json(body), Ok(RealmKind::Personal));
    }

    #[test]
    fn managed_and_federated_tenants_are_work() {
        for kind in ["Managed", "Federated"] {
            let body = format!(
                r#"{{"NameSpaceType":"{kind}","Login":"a@contoso.com","DomainName":"contoso.com"}}"#
            );
            assert_eq!(classify_realm_json(&body), Ok(RealmKind::Work));
        }
    }

    #[test]
    fn unknown_custom_domain_needs_bootstrap() {
        let body = r#"{"NameSpaceType":"Unknown","Login":"a@example.com"}"#;
        assert_eq!(classify_realm_json(body), Ok(RealmKind::Unknown));
    }

    #[test]
    fn a_page_in_place_of_the_answer_is_no_answer() {
        for body in ["", "<html>Sign in to this Wi-Fi</html>"] {
            assert!(classify_realm_json(body).is_err());
        }
    }

    #[test]
    fn user_realm_url_encodes_the_login_and_asks_for_json() {
        let url = user_realm_url("a user+tag@contoso.com");
        assert_eq!(
            url,
            "https://login.microsoftonline.com/GetUserRealm.srf?login=a+user%2Btag%40contoso.com&json=1"
        );
    }
}
