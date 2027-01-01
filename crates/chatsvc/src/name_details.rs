//! Pronouns and the recorded name of a person, from the service behind Teams' profile card
//! ("Loki"). Graph has neither: only whether an organization allows them.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};
use session::trusted_url::{HostRule, trusted_https_url};
use session::{ApiResponse, App, Method, Request, Scope, Session};
use tokio::sync::Mutex;
use tokio::time::Instant;
use url::Url;

use crate::cards::CardTransport;
use crate::error::{Error, Result};
use crate::messages::ensure_success;

// shortcut: no government clouds, their card service has other hosts.
const RESOURCE: &str = "https://loki.delve.office.com";
const HOSTS: [HostRule; 1] = [HostRule::Domain("loki.delve.office.com")];
const PRONOUNS_FLIGHT: &str = "editpronounsviewenabled";
const RECORDING_FLIGHT: &str = "enablenamepronunciation";
/// Everybody else sees only what the person shows to the organization.
const AUDIENCE: &str = "organization";
/// Every card under the mouse asks, so a service that refuses gets some rest.
const RETRY_WAIT: Duration = Duration::from_secs(60);
const PRONOUNS_PATH: &str = "/api/v2/extendeduserinfo/pronouns";
const RECORDING_PATH: &str = "/api/v1/namepronunciation";
/// Teams takes no longer pronouns.
pub const PRONOUNS_LENGTH: usize = 60;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NameDetails {
    pub pronouns: Option<String>,
    /// The person saying their name, a whole WAV file.
    pub recording: Option<Arc<[u8]>>,
    pub allowed: NameRules,
}

/// What the organization lets its people set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NameRules {
    pub pronouns: bool,
    pub recording: bool,
}

/// What the service said to each question. One that fails leaves the other.
pub struct NameAnswers {
    pub pronouns: Result<Option<String>>,
    pub recording: Result<Option<Arc<[u8]>>>,
    pub allowed: NameRules,
}

/// Where the service of this account is and what the organization allows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CardService {
    host: Url,
    allowed: NameRules,
}

/// The service of this account, or when it failed.
type Known = Option<std::result::Result<CardService, Instant>>;

pub async fn name_details(session: &Session, user_id: &str) -> Result<NameAnswers> {
    let service = known_service(session).await?;
    Ok(load(&LokiTransport(session), &service, user_id).await)
}

/// Saves the pronouns of the signed in person; empty ones are removed.
pub async fn save_pronouns(session: &Session, my_id: &str, pronouns: &str) -> Result<()> {
    let service = known_service(session).await?;
    write_pronouns(&LokiTransport(session), &service, my_id, pronouns).await
}

/// Saves how the signed in person says their name, a WAV file. Without one it is removed.
pub async fn save_recording(session: &Session, recording: Option<&[u8]>) -> Result<()> {
    let service = known_service(session).await?;
    write_recording(&LokiTransport(session), &service, recording).await
}

async fn known_service(session: &Session) -> Result<CardService> {
    let known = session.extension::<Mutex<Known>>();
    let mut known = known.lock().await;
    match &*known {
        Some(Ok(service)) => Ok(service.clone()),
        Some(Err(failed)) if failed.elapsed() < RETRY_WAIT => Err(Error::UnexpectedAnswer(
            "profile card service: failed a moment ago".to_owned(),
        )),
        _ => {
            let asked = card_service(&LokiTransport(session)).await;
            *known = Some(asked.as_ref().cloned().map_err(|_| Instant::now()));
            asked
        }
    }
}

/// Brings its own token. Session reloads the Teams page when it finds none or the service refuses
/// it, which would disturb everything else for two details of a card.
struct LokiTransport<'a>(&'a Session);

impl CardTransport for LokiTransport<'_> {
    async fn send(&self, mut request: Request, scope: Scope) -> Result<ApiResponse> {
        request.anonymous = true;
        let mut renew = false;
        loop {
            let token = self.0.access_token(App::Teams, &scope, renew).await?;
            let mut signed = request.clone();
            signed
                .headers
                .push(("Authorization".to_owned(), format!("Bearer {token}")));
            let answer = self.0.batch(&[signed], &scope).await?.remove(0);
            if answer.status != 401 || renew {
                return Ok(answer);
            }
            renew = true;
        }
    }
}

fn card_scope() -> Scope {
    Scope::new(RESOURCE, ".default")
}

async fn get(transport: &impl CardTransport, url: String, scenario: &str) -> Result<ApiResponse> {
    ask(transport, Request::get(url), scenario).await
}

async fn ask(
    transport: &impl CardTransport,
    mut request: Request,
    scenario: &str,
) -> Result<ApiResponse> {
    request.headers = [
        ("Accept", "application/json"),
        ("X-ClientType", "MicrosoftTeams"),
        ("X-ClientFeature", "LivePersonaCard"),
        ("X-ClientArchitectureVersion", "v2"),
        ("X-ClientScenario", scenario),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .into();
    transport.send(request, card_scope()).await
}

async fn card_service(transport: &impl CardTransport) -> Result<CardService> {
    let url = format!("{RESOURCE}/api/v1/livepersonacard/configuration?cultureName=en-us");
    let answer = get(transport, url, "GetConfiguration").await?;
    ensure_success(&answer)?;
    parse_service(&answer.body).ok_or_else(|| {
        Error::UnexpectedAnswer("profile card service: no address in the configuration".to_owned())
    })
}

fn parse_service(body: &Value) -> Option<CardService> {
    let host = trusted_https_url(body.get("LokiUrl")?.as_str()?, &HOSTS)?;
    let flights = body.get("Flights").and_then(Value::as_array);
    let allows = |name: &str| {
        flights.is_some_and(|flights| {
            (flights.iter().filter_map(Value::as_str)).any(|flight| flight == name)
        })
    };
    Some(CardService {
        host,
        allowed: NameRules {
            pronouns: allows(PRONOUNS_FLIGHT),
            recording: allows(RECORDING_FLIGHT),
        },
    })
}

async fn load(transport: &impl CardTransport, service: &CardService, user_id: &str) -> NameAnswers {
    let pronouns = async {
        if !service.allowed.pronouns {
            return Ok(None);
        }
        found(
            &pronouns_of(transport, service, user_id).await?,
            parse_pronouns,
        )
    };
    let recording = async {
        if !service.allowed.recording {
            return Ok(None);
        }
        let url = address(service, RECORDING_PATH, &[("AadObjectId", user_id)]);
        let answer = get(transport, url, "NamePronunciation").await?;
        found(&answer, parse_recording)
    };
    let (pronouns, recording) = tokio::join!(pronouns, recording);
    NameAnswers {
        pronouns,
        recording,
        allowed: service.allowed,
    }
}

async fn pronouns_of(
    transport: &impl CardTransport,
    service: &CardService,
    user_id: &str,
) -> Result<ApiResponse> {
    let query = [("aadObjectId", user_id), ("personaType", "User")];
    get(
        transport,
        address(service, PRONOUNS_PATH, &query),
        "PronounsGet",
    )
    .await
}

async fn write_pronouns(
    transport: &impl CardTransport,
    service: &CardService,
    my_id: &str,
    pronouns: &str,
) -> Result<()> {
    let known = pronouns_of(transport, service, my_id).await?;
    let id = found(&known, |body| {
        shown_pronouns(body)?.get("id").and_then(Value::as_str)
    })?;
    let text = pronouns.split_whitespace().collect::<Vec<_>>().join(" ");
    let (body, answered) = match (id, text.is_empty()) {
        (None, true) => return Ok(()),
        (Some(id), true) => (json!({"entitiesToDelete": [{"id": id}]}), "deletedEntities"),
        (id, false) => {
            let mut entry = json!({"displayName": text, "allowedAudiences": AUDIENCE});
            if let Some(id) = id {
                entry["id"] = id.into();
            }
            (json!({"entitiesToAdd": [entry]}), "addedEntities")
        }
    };
    let mut request = Request::get(address(service, PRONOUNS_PATH, &[]));
    request.method = Method::Post;
    request.body = Some(body);
    let answer = ask(transport, request, "PronounsPost").await?;
    ensure_success(&answer)?;
    // A refusal can come with a 200.
    match answer.body[answered][0]["succeeded"].as_bool() {
        Some(true) => Ok(()),
        _ => Err(Error::UnexpectedAnswer(
            "profile card service: the pronouns were not saved".to_owned(),
        )),
    }
}

async fn write_recording(
    transport: &impl CardTransport,
    service: &CardService,
    recording: Option<&[u8]>,
) -> Result<()> {
    let mut request = Request::get(address(service, RECORDING_PATH, &[]));
    request.method = Method::Delete;
    if let Some(recording) = recording {
        request.method = Method::Post;
        request.body = Some(json!({
            "AudioBlob": base64::engine::general_purpose::STANDARD.encode(recording),
            "Id": "AadSource",
            "AllowedAudiences": AUDIENCE,
        }));
    }
    let answer = ask(transport, request, "NamePronunciation").await?;
    // Removed already, on another device.
    if recording.is_none() && answer.status == 404 {
        return Ok(());
    }
    ensure_success(&answer)
}

fn address(service: &CardService, path: &str, query: &[(&str, &str)]) -> String {
    let mut url = service.host.clone();
    url.set_path(path);
    if !query.is_empty() {
        url.query_pairs_mut().clear().extend_pairs(query);
    }
    url.into()
}

fn found<'a, T>(
    answer: &'a ApiResponse,
    parse: impl Fn(&'a Value) -> Option<T>,
) -> Result<Option<T>> {
    if answer.status == 404 {
        return Ok(None);
    }
    ensure_success(answer)?;
    Ok(parse(&answer.body))
}

fn shown_pronouns(body: &Value) -> Option<&Value> {
    (body.as_array()?.iter())
        .find(|entry| entry.get("allowedAudiences").and_then(Value::as_str) == Some(AUDIENCE))
}

fn parse_pronouns(body: &Value) -> Option<String> {
    let text = shown_pronouns(body)?.get("displayName")?.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Teams' card reads the keys of this answer in either case.
fn parse_recording(body: &Value) -> Option<Arc<[u8]>> {
    let text = (body.get("AudioBlob").or_else(|| body.get("audioBlob")))?.as_str()?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text)
        .ok()?;
    (!bytes.is_empty()).then(|| bytes.into())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::json;
    use session::{BoxFuture, Diagnosis, OpenedTab, SessionConfig, TabChannel, Transport};

    use super::*;

    const PERSON: &str = "00000000-0000-0000-0000-0000000000aa";

    /// Answers by the end of the path, 500 for the rest.
    struct Canned {
        answers: Vec<(&'static str, u16, Value)>,
        asked: StdMutex<Vec<Request>>,
    }

    impl CardTransport for Canned {
        async fn send(&self, request: Request, scope: Scope) -> Result<ApiResponse> {
            assert_eq!(scope, card_scope());
            let url = Url::parse(&request.url).unwrap();
            let path = format!("{} {}", request.method.as_str(), url.path());
            self.asked.lock().unwrap().push(request);
            let found = self.answers.iter().find(|(end, ..)| path.ends_with(end));
            let (status, body) =
                found.map_or((500, Value::Null), |(_, code, body)| (*code, body.clone()));
            Ok(ApiResponse {
                status,
                body,
                retry_after: None,
            })
        }
    }

    fn canned(answers: Vec<(&'static str, u16, Value)>) -> Canned {
        Canned {
            answers,
            asked: StdMutex::default(),
        }
    }

    fn service(flights: &[&str]) -> CardService {
        parse_service(&json!({
            "LokiUrl": "https://nam.loki.delve.office.com/",
            "Flights": flights,
        }))
        .unwrap()
    }

    fn pronouns() -> Value {
        json!([
            {"id": "1", "displayName": "private", "allowedAudiences": "me"},
            {"id": "2", "displayName": " She/Her ", "allowedAudiences": "organization"},
        ])
    }

    #[tokio::test]
    async fn both_are_asked_at_the_address_of_the_account() {
        let transport = canned(vec![
            ("/pronouns", 200, pronouns()),
            ("/namepronunciation", 200, json!({"audioBlob": "UklGRg=="})),
        ]);
        let all = service(&[PRONOUNS_FLIGHT, RECORDING_FLIGHT]);
        let answers = load(&transport, &all, PERSON).await;
        assert_eq!(answers.pronouns.unwrap().as_deref(), Some("She/Her"));
        assert_eq!(
            answers.recording.unwrap().as_deref(),
            Some(b"RIFF".as_slice())
        );
        let asked = transport.asked.lock().unwrap();
        let urls: Vec<_> = asked.iter().map(|request| request.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                format!(
                    "https://nam.loki.delve.office.com/api/v2/extendeduserinfo/pronouns?aadObjectId={PERSON}&personaType=User"
                ),
                format!(
                    "https://nam.loki.delve.office.com/api/v1/namepronunciation?AadObjectId={PERSON}"
                ),
            ]
        );
    }

    #[tokio::test]
    async fn what_the_organization_does_not_allow_is_not_asked() {
        let transport = canned(vec![("/pronouns", 200, pronouns())]);
        let details = load(&transport, &service(&[]), PERSON).await;
        assert!(matches!(details.pronouns, Ok(None)));
        assert!(matches!(details.recording, Ok(None)));
        assert!(transport.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn one_failure_leaves_the_other() {
        let all = service(&[PRONOUNS_FLIGHT, RECORDING_FLIGHT]);
        let one = canned(vec![("/pronouns", 200, pronouns())]);
        let answers = load(&one, &all, PERSON).await;
        assert_eq!(answers.pronouns.unwrap().as_deref(), Some("She/Her"));
        assert!(answers.recording.is_err());
    }

    #[tokio::test]
    async fn a_person_without_either_has_nothing_to_show() {
        let transport = canned(vec![
            ("/pronouns", 200, json!([])),
            ("/namepronunciation", 404, Value::Null),
        ]);
        let all = service(&[PRONOUNS_FLIGHT, RECORDING_FLIGHT]);
        let answers = load(&transport, &all, PERSON).await;
        assert!(matches!(answers.pronouns, Ok(None)));
        assert!(matches!(answers.recording, Ok(None)));
    }

    #[tokio::test]
    async fn pronouns_that_are_not_taken_are_an_error() {
        let refused = json!({"addedEntities": [{"succeeded": false}]});
        let transport = canned(vec![
            ("POST /api/v2/extendeduserinfo/pronouns", 200, refused),
            ("/pronouns", 200, json!([])),
        ]);
        let all = service(&[PRONOUNS_FLIGHT]);
        assert!(
            write_pronouns(&transport, &all, PERSON, "She/Her")
                .await
                .is_err()
        );
        let sent = transport.asked.lock().unwrap().len();
        // Nothing to remove, nothing sent.
        write_pronouns(&transport, &all, PERSON, " ").await.unwrap();
        assert_eq!(transport.asked.lock().unwrap().len(), sent + 1);
    }

    #[tokio::test]
    async fn own_pronouns_and_recording_are_saved_as_teams_does() {
        let all = service(&[PRONOUNS_FLIGHT, RECORDING_FLIGHT]);
        let answer =
            json!([{"id": "2", "displayName": "She/Her", "allowedAudiences": "organization"}]);
        let done = json!({
            "addedEntities": [{"succeeded": true}],
            "deletedEntities": [{"succeeded": true}],
        });
        let added = done.clone();
        let transport = canned(vec![
            ("POST /api/v2/extendeduserinfo/pronouns", 200, done),
            ("/pronouns", 200, answer),
            ("/namepronunciation", 200, Value::Null),
        ]);
        for text in [" they /  them ", ""] {
            write_pronouns(&transport, &all, PERSON, text)
                .await
                .unwrap();
        }
        let none_yet = canned(vec![
            ("POST /api/v2/extendeduserinfo/pronouns", 200, added),
            ("/pronouns", 200, json!([])),
        ]);
        write_pronouns(&none_yet, &all, PERSON, "She/Her")
            .await
            .unwrap();
        let first = none_yet.asked.lock().unwrap().pop().unwrap();
        transport.asked.lock().unwrap().push(first);
        write_recording(&transport, &all, Some(b"RIFF"))
            .await
            .unwrap();
        write_recording(&transport, &all, None).await.unwrap();
        let asked = transport.asked.lock().unwrap();
        let writes: Vec<_> = (asked.iter())
            .filter(|request| request.method != Method::Get)
            .collect();
        assert_eq!(writes.len(), 5);
        let host = "https://nam.loki.delve.office.com/";
        for (name, request) in [
            "change my pronouns",
            "remove my pronouns",
            "add my pronouns",
            "record my name",
            "remove my recorded name",
        ]
        .into_iter()
        .zip(writes)
        {
            let fixtures: Value =
                serde_json::from_str(include_str!("../tests/fixtures/teams_requests.json"))
                    .unwrap();
            let expected = &fixtures["requests"][name];
            assert_eq!(expected["method"], request.method.as_str(), "{name}");
            let path = request.url.strip_prefix(host).unwrap();
            assert_eq!(expected["path"], path, "{name}");
            let body = request.body.clone().unwrap_or_default();
            assert_eq!(expected["body"], body, "{name}");
        }
    }

    #[test]
    fn the_sign_in_goes_to_the_card_service_only() {
        for host in [
            "https://loki.delve.office.com.example.com",
            "https://example.com",
            "http://nam.loki.delve.office.com",
        ] {
            assert_eq!(
                parse_service(&json!({"LokiUrl": host, "Flights": []})),
                None
            );
        }
    }

    /// The Teams page: has a token, and the card service refuses it.
    #[derive(Clone, Default)]
    struct RefusedTab {
        requests: Arc<AtomicUsize>,
        reloads: Arc<AtomicUsize>,
    }

    impl Transport for RefusedTab {
        fn check(&self) -> BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(&self, _: App, events: bool) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
            let requests = self.requests.clone();
            Box::pin(async move {
                let mut tab = TabChannel::new(events);
                tokio::spawn(async move {
                    while let Some(call) = tab.commands.recv().await {
                        let script = call.params["expression"].as_str().unwrap_or_default();
                        let value = if script.contains("/livepersonacard/configuration") {
                            requests.fetch_add(1, Ordering::SeqCst);
                            json!({"results": [{"status": 401, "body": null, "retryAfter": null}]})
                        } else {
                            json!("token")
                        };
                        call.respond(Ok(json!({"result": {"value": value}})));
                    }
                });
                Ok(Some((tab.control, tab.events)))
            })
        }

        fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
            self.reloads.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }

        fn diagnose(&self, _: &'static [App]) -> BoxFuture<'_, session::Result<Diagnosis>> {
            Box::pin(async { Ok(Diagnosis::default()) })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_token_leaves_the_teams_page_alone() {
        let tab = RefusedTab::default();
        let session = Session::with_transport(Arc::new(tab.clone()), SessionConfig::default())
            .await
            .unwrap();
        for _ in 0..3 {
            assert!(name_details(&session, PERSON).await.is_err());
        }
        assert_eq!(tab.requests.load(Ordering::SeqCst), 2, "one new token");
        assert_eq!(tab.reloads.load(Ordering::SeqCst), 0);
        tokio::time::advance(RETRY_WAIT).await;
        assert!(name_details(&session, PERSON).await.is_err());
        assert_eq!(tab.requests.load(Ordering::SeqCst), 4);
    }
}
