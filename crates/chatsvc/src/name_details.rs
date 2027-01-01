//! Pronouns and the recorded name of a person, from the service behind Teams' profile card
//! ("Loki"). Graph has neither: only whether an organization allows them.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::Value;
use session::trusted_url::{HostRule, trusted_https_url};
use session::{ApiResponse, App, Request, Scope, Session};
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NameDetails {
    pub pronouns: Option<String>,
    /// The person saying their name, a whole WAV file.
    pub recording: Option<Arc<[u8]>>,
}

/// What the service said to each question. One that fails leaves the other.
pub struct NameAnswers {
    pub pronouns: Result<Option<String>>,
    pub recording: Result<Option<Arc<[u8]>>>,
}

/// Where the service of this account is and what the organization allows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CardService {
    host: Url,
    pronouns: bool,
    recording: bool,
}

/// The service of this account, or when it failed.
type Known = Option<std::result::Result<CardService, Instant>>;

pub async fn name_details(session: &Session, user_id: &str) -> Result<NameAnswers> {
    let transport = LokiTransport(session);
    let service = {
        let known = session.extension::<Mutex<Known>>();
        let mut known = known.lock().await;
        match &*known {
            Some(Ok(service)) => service.clone(),
            Some(Err(failed)) if failed.elapsed() < RETRY_WAIT => {
                return Err(Error::UnexpectedAnswer(
                    "profile card service: failed a moment ago".to_owned(),
                ));
            }
            _ => {
                let asked = card_service(&transport).await;
                *known = Some(asked.as_ref().cloned().map_err(|_| Instant::now()));
                asked?
            }
        }
    };
    Ok(load(&transport, &service, user_id).await)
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
    let mut request = Request::get(url);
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
        pronouns: allows(PRONOUNS_FLIGHT),
        recording: allows(RECORDING_FLIGHT),
    })
}

async fn load(transport: &impl CardTransport, service: &CardService, user_id: &str) -> NameAnswers {
    let pronouns = async {
        if !service.pronouns {
            return Ok(None);
        }
        let url = address(
            service,
            "/api/v2/extendeduserinfo/pronouns",
            &[("aadObjectId", user_id), ("personaType", "User")],
        );
        let answer = get(transport, url, "PronounsGet").await?;
        found(&answer, parse_pronouns)
    };
    let recording = async {
        if !service.recording {
            return Ok(None);
        }
        let url = address(
            service,
            "/api/v1/namepronunciation",
            &[("AadObjectId", user_id)],
        );
        let answer = get(transport, url, "NamePronunciation").await?;
        found(&answer, parse_recording)
    };
    let (pronouns, recording) = tokio::join!(pronouns, recording);
    NameAnswers {
        pronouns,
        recording,
    }
}

fn address(service: &CardService, path: &str, query: &[(&str, &str)]) -> String {
    let mut url = service.host.clone();
    url.set_path(path);
    url.query_pairs_mut().clear().extend_pairs(query);
    url.into()
}

fn found<T>(answer: &ApiResponse, parse: impl Fn(&Value) -> Option<T>) -> Result<Option<T>> {
    if answer.status == 404 {
        return Ok(None);
    }
    ensure_success(answer)?;
    Ok(parse(&answer.body))
}

fn parse_pronouns(body: &Value) -> Option<String> {
    let shown = (body.as_array()?.iter())
        .find(|entry| entry.get("allowedAudiences").and_then(Value::as_str) == Some(AUDIENCE))?;
    let text = shown.get("displayName")?.as_str()?.trim();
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
            let path = Url::parse(&request.url).unwrap().path().to_owned();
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
