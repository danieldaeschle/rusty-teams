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
const ABSENT_ERRORS: [&str; 2] = [
    "org.freedesktop.DBus.Error.ServiceUnknown",
    "org.freedesktop.DBus.Error.NameHasNoOwner",
];

#[derive(Clone, Copy, Debug)]
pub(crate) struct Timeouts {
    /// libdbus's default reply timeout, which also bounds the bus starting an activatable broker.
    pub accounts: Duration,
    /// Himmelblau asks for the PIN in a dialog when the PRT cannot mint a cookie silently, and
    /// answers once the user is done with it.
    pub cookie: Duration,
}

impl Default for Timeouts {
    fn default() -> Timeouts {
        Timeouts {
            accounts: Duration::from_secs(25),
            cookie: Duration::from_secs(120),
        }
    }
}

/// D-Bus and broker error messages can quote the request, so a failure keeps only its kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BrokerError {
    Absent,
    TimedOut,
    Failed(String),
}

impl fmt::Display for BrokerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BrokerError::Absent => formatter.write_str("no identity broker on the session bus"),
            BrokerError::TimedOut => {
                formatter.write_str("the identity broker did not answer in time")
            }
            BrokerError::Failed(kind) => write!(formatter, "identity broker failed: {kind}"),
        }
    }
}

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
    timeouts: Timeouts,
}

impl Broker {
    pub async fn on_session_bus() -> Result<Broker, String> {
        let connection = zbus::Connection::session()
            .await
            .map_err(|error| error.to_string())?;
        Ok(Broker::over(connection, Timeouts::default()))
    }

    pub fn over(connection: zbus::Connection, timeouts: Timeouts) -> Broker {
        Broker {
            connection,
            timeouts,
        }
    }

    pub fn timeouts(&self) -> Timeouts {
        self.timeouts
    }

    pub async fn accounts(&self) -> Result<Vec<Value>, BrokerError> {
        let response = self
            .invoke("getAccounts", &accounts_request(), self.timeouts.accounts)
            .await?;
        accounts_of(&response)
    }

    pub async fn sso_cookie(
        &self,
        account: &Value,
        sso_url: &str,
    ) -> Result<SsoCookie, BrokerError> {
        let request = sso_cookie_request(account, sso_url);
        let response = self
            .invoke("acquirePrtSsoCookie", &request, self.timeouts.cookie)
            .await?;
        sso_cookie_of(&response)
    }

    async fn invoke(
        &self,
        method: &str,
        request: &Value,
        timeout: Duration,
    ) -> Result<Value, BrokerError> {
        let correlation_id = uuid::Uuid::new_v4().to_string();
        let body = (
            PROTOCOL_VERSION,
            correlation_id.as_str(),
            request.to_string(),
        );
        let call = self
            .connection
            .call_method(Some(NAME), PATH, Some(INTERFACE), method, &body);
        let reply = tokio::time::timeout(timeout, call)
            .await
            .map_err(|_| BrokerError::TimedOut)?
            .map_err(|error| call_failure(&error))?;
        let text: String = reply
            .body()
            .deserialize()
            .map_err(|_| BrokerError::Failed(format!("{method} answered an unexpected type")))?;
        serde_json::from_str(&text)
            .map_err(|_| BrokerError::Failed(format!("{method} answered invalid JSON")))
    }
}

fn call_failure(error: &zbus::Error) -> BrokerError {
    match error {
        zbus::Error::MethodError(name, _, _) if ABSENT_ERRORS.contains(&name.as_str()) => {
            BrokerError::Absent
        }
        zbus::Error::MethodError(name, _, _) => BrokerError::Failed(name.as_str().to_owned()),
        _ => BrokerError::Failed("D-Bus transport error".to_owned()),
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
fn broker_error(response: &Value) -> Option<BrokerError> {
    let error = response.get("error")?;
    let code = |field: &str| {
        error[field]
            .as_i64()
            .map_or("?".to_owned(), |code| code.to_string())
    };
    Some(BrokerError::Failed(format!(
        "status {}, sub status {}",
        code("status"),
        code("subStatus")
    )))
}

fn accounts_of(response: &Value) -> Result<Vec<Value>, BrokerError> {
    if let Some(error) = broker_error(response) {
        return Err(error);
    }
    Ok(response["accounts"].as_array().cloned().unwrap_or_default())
}

/// Brokers up to 2.0.1 answer the cookie at the top level, later ones in `cookieItems`.
fn sso_cookie_of(response: &Value) -> Result<SsoCookie, BrokerError> {
    if let Some(error) = broker_error(response) {
        return Err(error);
    }
    let item = response.pointer("/cookieItems/0").unwrap_or(response);
    let content = item["cookieContent"]
        .as_str()
        .filter(|content| !content.is_empty())
        .ok_or_else(|| BrokerError::Failed("answered without a cookie".to_owned()))?;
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
/// The broker account of the user with object id `id`: its `localAccountId`, or the first part
/// of its `homeAccountId` (`<object id>.<tenant id>`).
pub(crate) fn account_with_id<'a>(accounts: &'a [Value], id: &str) -> Option<&'a Value> {
    let wanted = id.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    accounts.iter().find(|account| {
        let local = account["localAccountId"].as_str();
        let home = account["homeAccountId"]
            .as_str()
            .and_then(|home| home.split('.').next());
        [local, home]
            .into_iter()
            .flatten()
            .any(|candidate| candidate.trim().to_lowercase() == wanted)
    })
}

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
pub(crate) mod fake {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use futures_util::StreamExt;
    use serde_json::Value;

    use super::{Broker, Timeouts};

    #[derive(Clone)]
    pub(crate) enum Answer {
        Json(Value),
        After(Duration, Value),
        Error(&'static str),
        Silent,
    }

    #[derive(Clone, Debug)]
    pub(crate) struct Call {
        pub destination: Option<String>,
        pub path: String,
        pub interface: String,
        pub method: String,
        pub signature: String,
        pub version: String,
        pub correlation_id: String,
        pub request: Value,
    }

    /// A broker on a peer-to-peer connection. It answers one call at a time, as Himmelblau does.
    pub(crate) struct FakeBroker {
        calls: Arc<Mutex<Vec<Call>>>,
    }

    impl FakeBroker {
        pub fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap().clone()
        }

        pub fn count(&self, method: &str) -> usize {
            self.calls()
                .iter()
                .filter(|call| call.method == method)
                .count()
        }
    }

    pub(crate) async fn start(
        timeouts: Timeouts,
        answer: impl Fn(&Call) -> Answer + Send + 'static,
    ) -> (Broker, FakeBroker) {
        let (client_end, server_end) = tokio::net::UnixStream::pair().unwrap();
        let guid = zbus::Guid::generate();
        let server = zbus::connection::Builder::unix_stream(server_end)
            .server(guid)
            .unwrap()
            .p2p()
            .build();
        let client = zbus::connection::Builder::unix_stream(client_end)
            .p2p()
            .build();
        let (server, client) = tokio::join!(server, client);
        let (server, client) = (server.unwrap(), client.unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let mut messages = zbus::MessageStream::from(&server);
        tokio::spawn(async move {
            while let Some(Ok(message)) = messages.next().await {
                if message.message_type() != zbus::message::Type::MethodCall {
                    continue;
                }
                let header = message.header();
                let body = message.body();
                let (version, correlation_id, request) = body
                    .deserialize::<(String, String, String)>()
                    .unwrap_or_default();
                let call = Call {
                    destination: header.destination().map(|name| name.to_string()),
                    path: header
                        .path()
                        .map(|path| path.to_string())
                        .unwrap_or_default(),
                    interface: header
                        .interface()
                        .map(|name| name.to_string())
                        .unwrap_or_default(),
                    method: header
                        .member()
                        .map(|name| name.to_string())
                        .unwrap_or_default(),
                    signature: body.signature().to_string_no_parens(),
                    version,
                    correlation_id,
                    request: serde_json::from_str(&request).unwrap_or(Value::Null),
                };
                recorded.lock().unwrap().push(call.clone());
                match answer(&call) {
                    Answer::Json(value) => {
                        let _ = server.reply(&header, &value.to_string()).await;
                    }
                    Answer::After(delay, value) => {
                        tokio::time::sleep(delay).await;
                        let _ = server.reply(&header, &value.to_string()).await;
                    }
                    Answer::Error(name) => {
                        let _ = server
                            .reply_error(&header, name, &"error naming ada@contoso.example")
                            .await;
                    }
                    Answer::Silent => {}
                }
            }
        });
        (Broker::over(client, timeouts), FakeBroker { calls })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::fake::{Answer, start};

    const QUICK: Timeouts = Timeouts {
        accounts: Duration::from_millis(300),
        cookie: Duration::from_millis(300),
    };

    fn account(username: &str) -> Value {
        json!({ "username": username, "homeAccountId": "uid.tid", "realm": "tid" })
    }

    #[test]
    fn finds_an_account_by_its_object_id() {
        let accounts = [
            json!({ "username": "ada@contoso.example", "localAccountId": "Ada-Oid", "homeAccountId": "ada-oid.tid" }),
            json!({ "username": "bob@fabrikam.example", "homeAccountId": "bob-oid.tid2" }),
        ];
        let username =
            |id: &str| account_with_id(&accounts, id).map(|account| account["username"].clone());
        assert_eq!(username("ada-oid"), Some(json!("ada@contoso.example")));
        assert_eq!(username(" BOB-OID "), Some(json!("bob@fabrikam.example")));
        assert_eq!(username("tid"), None);
        assert_eq!(username("ada"), None);
        assert_eq!(username(""), None);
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
        let error = sso_cookie_of(&failed).unwrap_err().to_string();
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

    #[tokio::test(flavor = "multi_thread")]
    async fn calls_the_broker_by_name_with_three_strings() {
        let (broker, fake) = start(QUICK, |call| match call.method.as_str() {
            "getAccounts" => Answer::Json(json!({ "accounts": [account("ada@contoso.example")] })),
            _ => Answer::Json(json!({ "cookieItems": [{ "cookieContent": "jwt" }] })),
        })
        .await;
        let accounts = broker.accounts().await.unwrap();
        broker
            .sso_cookie(&accounts[0], "https://login.microsoftonline.com/")
            .await
            .unwrap();
        let calls = fake.calls();
        assert_eq!(calls.len(), 2);
        for call in &calls {
            assert_eq!(call.destination.as_deref(), Some(NAME));
            assert_eq!(call.path, PATH);
            assert_eq!(call.interface, INTERFACE);
            assert_eq!(call.signature, "sss");
            assert_eq!(call.version, PROTOCOL_VERSION);
            assert!(uuid::Uuid::parse_str(&call.correlation_id).is_ok());
        }
        assert_eq!(calls[0].method, "getAccounts");
        assert_eq!(calls[0].request, accounts_request());
        assert_eq!(calls[1].method, "acquirePrtSsoCookie");
        assert_eq!(
            calls[1].request,
            sso_cookie_request(&accounts[0], "https://login.microsoftonline.com/")
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bus_errors_keep_only_their_kind() {
        let (broker, _fake) = start(QUICK, |call| match call.method.as_str() {
            "getAccounts" => Answer::Error("org.freedesktop.DBus.Error.ServiceUnknown"),
            _ => Answer::Error("org.example.Broker.Failed"),
        })
        .await;
        assert_eq!(broker.accounts().await.unwrap_err(), BrokerError::Absent);
        let error = broker
            .sso_cookie(
                &account("ada@contoso.example"),
                "https://login.microsoftonline.com/",
            )
            .await
            .unwrap_err();
        assert_eq!(
            error,
            BrokerError::Failed("org.example.Broker.Failed".into())
        );
        assert!(!error.to_string().contains("ada"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_silent_broker_times_out() {
        let (broker, _fake) = start(QUICK, |_| Answer::Silent).await;
        assert_eq!(broker.accounts().await.unwrap_err(), BrokerError::TimedOut);
    }
}
