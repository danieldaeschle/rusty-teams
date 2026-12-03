//! Microsoft user-realm answer used to pick Work vs Personal before opening a browser profile.

use serde::Deserialize;

const USER_REALM_ENDPOINT: &str = "https://login.microsoftonline.com/GetUserRealm.srf";
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// How Microsoft classifies an email for sign-in routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealmKind {
    /// Entra work or school domain.
    Work,
    /// Consumer Microsoft account domain (outlook.com, hotmail.com, live.com, …).
    Personal,
    /// Unknown or custom domain: need a bootstrap login and claims.
    Unknown,
}

#[derive(Debug, Deserialize)]
struct UserRealmResponse {
    #[serde(rename = "NameSpaceType")]
    name_space_type: Option<String>,
    #[serde(rename = "ConsumerDomain")]
    consumer_domain: Option<bool>,
}

/// Builds the `GetUserRealm.srf` URL for an email, so the request and its tests agree on the
/// exact query string without a live call.
pub(crate) fn user_realm_url(email: &str) -> String {
    let login = url::form_urlencoded::byte_serialize(email.as_bytes()).collect::<String>();
    format!("{USER_REALM_ENDPOINT}?login={login}&json=1")
}

/// Asks Microsoft whether `email` is a work/school or a consumer account, before any browser
/// profile opens (ADR 0027). Network and parse failures both come back as [`RealmKind::Unknown`]
/// so a custom domain still falls back to starting on the Work path.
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
        .map_err(|error| error.to_string())?;
    let body = response.text().await.map_err(|error| error.to_string())?;
    Ok(classify_realm_json(&body))
}

/// Classifies a `userrealm` response body.
pub fn classify_realm_json(body: &str) -> RealmKind {
    let Ok(parsed) = serde_json::from_str::<UserRealmResponse>(body) else {
        return RealmKind::Unknown;
    };
    if parsed.consumer_domain == Some(true) {
        return RealmKind::Personal;
    }
    match parsed.name_space_type.as_deref() {
        Some("Managed" | "Federated") => RealmKind::Work,
        _ => RealmKind::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outlook_is_personal() {
        let body = r#"{"NameSpaceType":"Federated","ConsumerDomain":true,"Login":"a@outlook.com"}"#;
        assert_eq!(classify_realm_json(body), RealmKind::Personal);
    }

    #[test]
    fn managed_tenant_is_work() {
        let body =
            r#"{"NameSpaceType":"Managed","Login":"a@contoso.com","DomainName":"contoso.com"}"#;
        assert_eq!(classify_realm_json(body), RealmKind::Work);
    }

    #[test]
    fn unknown_custom_domain_needs_bootstrap() {
        let body = r#"{"NameSpaceType":"Unknown","Login":"a@example.com"}"#;
        assert_eq!(classify_realm_json(body), RealmKind::Unknown);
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
