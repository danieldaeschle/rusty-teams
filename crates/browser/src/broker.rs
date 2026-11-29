//! The Microsoft identity broker on the session bus (`com.microsoft.identity.broker1`), as
//! Microsoft's Intune broker and Himmelblau provide it. Every method takes the protocol version, a
//! correlation id and a JSON request, and answers JSON. Brokers after 2.0.1 dropped introspection,
//! so the methods are called by name.

use std::fmt;
use std::time::Duration;

use serde_json::{Value, json};

const NAME: &str = "com.microsoft.identity.broker1";
const PATH: &str = "/com/microsoft/identity/broker1";
const INTERFACE: &str = "com.microsoft.identity.Broker1";
const PROTOCOL_VERSION: &str = "0.0";
/// Microsoft Edge's client id: the broker issues browser SSO cookies to it.
const EDGE_CLIENT_ID: &str = "d7b530a4-7680-4c23-a8bf-c52c121d2e87";
const AUTHORITY: &str = "https://login.microsoftonline.com/common";
const NATIVE_CLIENT_REDIRECT: &str = "https://login.microsoftonline.com/common/oauth2/nativeclient";
const PRT_SSO_COOKIE: u8 = 8;
const DEFAULT_COOKIE_NAME: &str = "x-ms-RefreshTokenCredential";
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct SsoCookie {
    pub name: String,
    pub content: String,
}

impl fmt::Debug for SsoCookie {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SsoCookie")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub(crate) struct Broker {
    connection: zbus::Connection,
}

impl Broker {
    pub async fn on_session_bus() -> Result<Broker, String> {
        let connection = zbus::Connection::session()
            .await
            .map_err(|error| error.to_string())?;
        Ok(Broker { connection })
    }

    pub async fn accounts(&self) -> Result<Vec<Value>, String> {
        accounts_of(&self.invoke("getAccounts", &accounts_request()).await?)
    }

    pub async fn sso_cookie(&self, account: &Value, sso_url: &str) -> Result<SsoCookie, String> {
        let request = sso_cookie_request(account, sso_url);
        sso_cookie_of(&self.invoke("acquirePrtSsoCookie", &request).await?)
    }

    async fn invoke(&self, method: &str, request: &Value) -> Result<Value, String> {
        let correlation_id = uuid::Uuid::new_v4().to_string();
        let body = (
            PROTOCOL_VERSION,
            correlation_id.as_str(),
            request.to_string(),
        );
        let call = self
            .connection
            .call_method(Some(NAME), PATH, Some(INTERFACE), method, &body);
        let reply = tokio::time::timeout(CALL_TIMEOUT, call)
            .await
            .map_err(|_| format!("{method} timed out"))?
            .map_err(|error| format!("{method}: {error}"))?;
        let text: String = reply
            .body()
            .deserialize()
            .map_err(|error| format!("{method}: {error}"))?;
        serde_json::from_str(&text).map_err(|error| format!("{method}: {error}"))
    }
}

fn accounts_request() -> Value {
    json!({ "clientId": EDGE_CLIENT_ID, "redirectUri": "urn:ietf:oob" })
}

fn sso_cookie_request(account: &Value, sso_url: &str) -> Value {
    json!({
        "account": account,
        "authParameters": {
            "account": account,
            "additionalQueryParametersForAuthorization": {},
            "authority": AUTHORITY,
            "authorizationType": PRT_SSO_COOKIE,
            "clientId": EDGE_CLIENT_ID,
            "redirectUri": NATIVE_CLIENT_REDIRECT,
            "requestedScopes": ["openid", "profile", "offline_access"],
            "username": account["username"],
            "uxContextHandle": -1,
            "ssoUrl": sso_url,
        },
        "mamEnrollment": false,
        "ssoUrl": sso_url,
    })
}

/// The broker's error context can name the account, so only its status codes are reported.
fn broker_error(response: &Value) -> Option<String> {
    let error = response.get("error")?;
    Some(format!(
        "broker error (status {}, sub status {})",
        error["status"], error["subStatus"]
    ))
}

fn accounts_of(response: &Value) -> Result<Vec<Value>, String> {
    if let Some(error) = broker_error(response) {
        return Err(error);
    }
    Ok(response["accounts"].as_array().cloned().unwrap_or_default())
}

/// Brokers up to 2.0.1 answer the cookie at the top level, later ones in `cookieItems`.
fn sso_cookie_of(response: &Value) -> Result<SsoCookie, String> {
    if let Some(error) = broker_error(response) {
        return Err(error);
    }
    let item = response.pointer("/cookieItems/0").unwrap_or(response);
    let content = item["cookieContent"]
        .as_str()
        .filter(|content| !content.is_empty())
        .ok_or("broker answered without a cookie")?;
    let name = item["cookieName"]
        .as_str()
        .filter(|name| !name.is_empty())
        .unwrap_or(DEFAULT_COOKIE_NAME);
    Ok(SsoCookie {
        name: name.to_owned(),
        content: content.to_owned(),
    })
}

/// The broker account signed in as `username`. User names compare case-insensitively, as Entra does.
pub(crate) fn account_for<'a>(accounts: &'a [Value], username: &str) -> Option<&'a Value> {
    let wanted = username.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    accounts.iter().find(|account| {
        account["username"]
            .as_str()
            .is_some_and(|name| name.trim().to_lowercase() == wanted)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(username: &str) -> Value {
        json!({ "username": username, "homeAccountId": "uid.tid", "realm": "tid" })
    }

    #[test]
    fn picks_only_the_account_signing_in() {
        let accounts = [
            account("ada@contoso.example"),
            account("bob@fabrikam.example"),
        ];
        assert_eq!(
            account_for(&accounts, " Bob@Fabrikam.example "),
            Some(&accounts[1])
        );
        assert_eq!(account_for(&accounts, "carol@contoso.example"), None);
        assert_eq!(account_for(&accounts, "ada@fabrikam.example"), None);
        assert_eq!(account_for(&accounts, ""), None);
        assert_eq!(
            account_for(&[json!({ "realm": "tid" })], "ada@contoso.example"),
            None
        );
    }

    #[test]
    fn cookie_request_carries_the_account_and_sign_in_url() {
        let account = account("ada@contoso.example");
        let url = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize?sso_nonce=n";
        let request = sso_cookie_request(&account, url);
        assert_eq!(request["account"], account);
        assert_eq!(request["ssoUrl"], url);
        assert_eq!(request["mamEnrollment"], false);
        let parameters = &request["authParameters"];
        assert_eq!(parameters["account"], account);
        assert_eq!(parameters["authorizationType"], 8);
        assert_eq!(parameters["clientId"], EDGE_CLIENT_ID);
        assert_eq!(parameters["username"], "ada@contoso.example");
        assert_eq!(parameters["ssoUrl"], url);
        assert_eq!(parameters["uxContextHandle"], -1);
    }

    #[test]
    fn reads_the_cookie_of_old_and_new_brokers() {
        let new = json!({ "cookieItems": [
            { "cookieName": "x-ms-RefreshTokenCredential", "cookieContent": "jwt" }
        ]});
        let cookie = sso_cookie_of(&new).unwrap();
        assert_eq!(
            (cookie.name.as_str(), cookie.content.as_str()),
            ("x-ms-RefreshTokenCredential", "jwt")
        );
        let old = json!({ "cookieContent": "jwt" });
        assert_eq!(sso_cookie_of(&old).unwrap().name, DEFAULT_COOKIE_NAME);
        assert!(sso_cookie_of(&json!({ "cookieItems": [] })).is_err());
        assert!(sso_cookie_of(&json!({ "cookieContent": "" })).is_err());
    }

    #[test]
    fn broker_errors_leave_out_the_context() {
        let failed = json!({ "error": {
            "context": "no cookie for ada@contoso.example", "status": 0, "subStatus": 0
        }});
        let error = sso_cookie_of(&failed).unwrap_err();
        assert!(!error.contains("ada"), "{error}");
        assert!(accounts_of(&failed).is_err());
        assert_eq!(
            accounts_of(&json!({ "accounts": [account("ada@contoso.example")] }))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn debug_output_hides_the_cookie() {
        let cookie = SsoCookie {
            name: DEFAULT_COOKIE_NAME.into(),
            content: "secret-jwt".into(),
        };
        assert!(!format!("{cookie:?}").contains("secret-jwt"));
    }
}
