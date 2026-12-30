//! Per-tenant Teams service endpoint discovery from `POST /api/authsvc/v1.0/authz` (`regionGtms`).
//!
//! Commercial tenants default to `teams.cloud.microsoft` (`emea`), while Microsoft 365 Government
//! (GCC, GCC High, DoD) and non-EMEA commercial tenants receive their cloud- and region-specific
//! service URLs in `regionGtms`.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use session::trusted_url::{HostRule, trusted_https_url};
use session::{App, Method, Request, Scope, Session, SessionLifetime};
use tokio::sync::Mutex;
use url::Url;

use crate::links::{AMS_OBJECT_HOSTS, LINK_PROXY_HOSTS};
use crate::presence::{PresenceEndpoint, endpoint_from_answer};
use crate::realtime::is_trouter_host;

const DISCOVER_BODY: &str = include_str!("../assets/region_gtms.js");
const FALLBACK_AUTHZ_URL: &str = "https://teams.microsoft.com/api/authsvc/v1.0/authz";
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(5 * 60);

const DEFAULT_MIDDLE_TIER: &str = "https://teams.cloud.microsoft/api/mt/emea";
const DEFAULT_MIDDLE_TIER_LEGACY: &str = "https://teams.microsoft.com/api/mt/emea";
const DEFAULT_CSA: &str = "https://teams.cloud.microsoft/api/csa/emea";
const DEFAULT_CHATSVC: &str = "https://teams.cloud.microsoft/api/chatsvc/emea";
const DEFAULT_NSS: &str = "https://teams.cloud.microsoft/api/nss/emea";
const DEFAULT_FABRIC: &str = "https://teams.cloud.microsoft/fabric/emea";
const DEFAULT_AMS: &str = "https://de-prod.asyncgw.teams.microsoft.com";
const DEFAULT_URLP: &str = "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url";
const DEFAULT_REGISTRAR: &str = "https://teams.cloud.microsoft/registrar/prod/V2/registrations";
/// Teams calling default (`defaultConversationServiceUrl` in the web client).
pub const DEFAULT_CONVERSATION_SERVICE: &str =
    "https://api.flightproxy.teams.microsoft.com/api/v2/epconv";

const TEAMS_FRONT_HOSTS: [HostRule; 6] = [
    HostRule::Exact("teams.cloud.microsoft"),
    HostRule::Exact("teams.cloud.microsoft.mcas.ms"),
    HostRule::Exact("teams.microsoft.com"),
    HostRule::Exact("teams.microsoft.com.mcas.ms"),
    HostRule::Exact("gov.teams.microsoft.us"),
    HostRule::Exact("dod.teams.microsoft.us"),
];

const CHATSVC_SERVICE_HOSTS: [HostRule; 8] = [
    HostRule::Exact("teams.cloud.microsoft"),
    HostRule::Exact("teams.cloud.microsoft.mcas.ms"),
    HostRule::Exact("teams.microsoft.com"),
    HostRule::Exact("teams.microsoft.com.mcas.ms"),
    HostRule::Exact("gov.teams.microsoft.us"),
    HostRule::Exact("dod.teams.microsoft.us"),
    HostRule::Domain("ng.msg.teams.microsoft.com"),
    HostRule::Domain("ng.msg.teams.microsoft.us"),
];

/// Registrar URLs come from `calling_registrarUrl` and may sit on a regional Teams host.
const REGISTRAR_HOSTS: [HostRule; 8] = [
    HostRule::Exact("teams.cloud.microsoft"),
    HostRule::Exact("teams.cloud.microsoft.mcas.ms"),
    HostRule::Exact("teams.microsoft.com"),
    HostRule::Exact("teams.microsoft.com.mcas.ms"),
    HostRule::Exact("gov.teams.microsoft.us"),
    HostRule::Exact("dod.teams.microsoft.us"),
    HostRule::Domain("teams.microsoft.com"),
    HostRule::Domain("teams.microsoft.us"),
];

const CONVERSATION_SERVICE_HOSTS: [HostRule; 2] = [
    HostRule::Domain("flightproxy.teams.microsoft.com"),
    HostRule::Domain("flightproxy.teams.microsoft.us"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceEndpoints {
    pub middle_tier: String,
    pub csa: String,
    pub chatsvc: String,
    pub nss: String,
    pub fabric: String,
    pub ams: String,
    pub urlp: String,
    pub registrar: String,
    pub conversation_service_url: String,
    pub presence: PresenceEndpoint,
    /// The service behind the automatic work location.
    pub location: Option<String>,
    pub trouter_host: Option<String>,
    /// Validated origin of the Teams tab (`location.origin`), set once `region_gtms.js` succeeds.
    /// `None` until discovery runs, so native callers never guess a commercial host for sovereign tabs.
    pub authz_origin: Option<String>,
}

impl Default for ServiceEndpoints {
    fn default() -> Self {
        ServiceEndpoints {
            middle_tier: DEFAULT_MIDDLE_TIER.to_owned(),
            csa: DEFAULT_CSA.to_owned(),
            chatsvc: DEFAULT_CHATSVC.to_owned(),
            nss: DEFAULT_NSS.to_owned(),
            fabric: DEFAULT_FABRIC.to_owned(),
            ams: DEFAULT_AMS.to_owned(),
            urlp: DEFAULT_URLP.to_owned(),
            registrar: DEFAULT_REGISTRAR.to_owned(),
            conversation_service_url: DEFAULT_CONVERSATION_SERVICE.to_owned(),
            presence: PresenceEndpoint::default(),
            location: None,
            trouter_host: None,
            authz_origin: None,
        }
    }
}

impl ServiceEndpoints {
    /// AMS base URL with trailing slash, matching `ams_upload.js` / `ams_group_picture.js`.
    pub fn ams_base(&self) -> String {
        format!("{}/", self.ams.trim_end_matches('/'))
    }

    /// Validated `POST /api/authsvc/v1.0/authz` destination(s) within this session's Teams cloud.
    /// Returns `None` if discovery has not yet confirmed the tab's origin. Commercial origins
    /// (`teams.cloud.microsoft` / MCAS) include the legacy `teams.microsoft.com` fallback;
    /// sovereign origins (`gov.teams.microsoft.us`, `dod.teams.microsoft.us`) never fall back to
    /// commercial hosts.
    pub fn authz_urls(&self) -> Option<Vec<String>> {
        let origin = self.authz_origin.as_deref()?;
        let parsed = trusted_https_url(origin, &TEAMS_FRONT_HOSTS)?;
        let host = parsed.host_str()?;
        let primary = format!("https://{host}/api/authsvc/v1.0/authz");
        let commercial_primary = matches!(
            host,
            "teams.cloud.microsoft" | "teams.cloud.microsoft.mcas.ms"
        );
        if commercial_primary {
            Some(vec![primary, FALLBACK_AUTHZ_URL.to_owned()])
        } else {
            Some(vec![primary])
        }
    }

    /// Rewrites a default commercial (`emea`) service URL to this tenant's discovered cloud and
    /// regional service base. Non-default URLs (Graph, SharePoint, explicit custom regions, etc.)
    /// are returned unchanged.
    pub fn rewrite_url(&self, url: &str) -> String {
        let pairs: [(&str, &str); 6] = [
            (DEFAULT_MIDDLE_TIER, &self.middle_tier),
            (DEFAULT_CSA, &self.csa),
            (DEFAULT_CHATSVC, &self.chatsvc),
            (DEFAULT_NSS, &self.nss),
            (DEFAULT_FABRIC, &self.fabric),
            (DEFAULT_URLP, &self.urlp),
        ];
        for (default_prefix, target) in pairs {
            if let Some(rest) = url.strip_prefix(default_prefix)
                && (rest.is_empty() || rest.starts_with(['/', '?']))
            {
                return format!("{target}{rest}");
            }
        }
        // Only rewrite the legacy teams.microsoft.com MT host when discovery moved off the commercial default.
        if self.middle_tier != DEFAULT_MIDDLE_TIER
            && let Some(rest) = url.strip_prefix(DEFAULT_MIDDLE_TIER_LEGACY)
            && (rest.is_empty() || rest.starts_with(['/', '?']))
        {
            return format!("{}{rest}", self.middle_tier);
        }
        url.to_owned()
    }

    pub fn rewrite_request(&self, mut request: Request) -> Request {
        request.url = self.rewrite_url(&request.url);
        request
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DiscoveredUrl {
    url: String,
    explicit: bool,
}

impl DiscoveredUrl {
    fn explicit(url: String) -> Self {
        DiscoveredUrl {
            url,
            explicit: true,
        }
    }

    fn inferred(url: String) -> Self {
        DiscoveredUrl {
            url,
            explicit: false,
        }
    }

    fn merge(new: Option<Self>, previous: Option<&Self>) -> Option<Self> {
        match (new, previous) {
            (Some(new), Some(prev)) if !new.explicit && prev.explicit => Some(prev.clone()),
            (Some(new), _) => Some(new),
            (None, Some(prev)) => Some(prev.clone()),
            (None, None) => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DiscoveredFields {
    middle_tier: Option<String>,
    csa: Option<DiscoveredUrl>,
    chatsvc: Option<String>,
    nss: Option<DiscoveredUrl>,
    fabric: Option<DiscoveredUrl>,
    ams: Option<String>,
    urlp: Option<String>,
    registrar: Option<DiscoveredUrl>,
    conversation_service_url: Option<DiscoveredUrl>,
    presence: Option<PresenceEndpoint>,
    location: Option<String>,
    trouter_host: Option<String>,
    authz_origin: Option<String>,
    copilot_licence: Option<bool>,
}

impl DiscoveredFields {
    fn is_empty(&self) -> bool {
        self.middle_tier.is_none()
            && self.csa.is_none()
            && self.chatsvc.is_none()
            && self.nss.is_none()
            && self.fabric.is_none()
            && self.ams.is_none()
            && self.urlp.is_none()
            && self.registrar.is_none()
            && self.conversation_service_url.is_none()
            && self.presence.is_none()
            && self.trouter_host.is_none()
    }

    fn is_complete(&self) -> bool {
        self.middle_tier.is_some()
            && self.csa.is_some()
            && self.chatsvc.is_some()
            && self.ams.is_some()
            && self.presence.is_some()
            && self.trouter_host.is_some()
    }

    fn merge_over(self, previous: &DiscoveredFields) -> DiscoveredFields {
        // Explicit service bases replace earlier inferred ones, inferred retries never
        // overwrite explicit bases, and active stateful routes (presence, trouter_host) stay pinned.
        DiscoveredFields {
            middle_tier: self.middle_tier.or_else(|| previous.middle_tier.clone()),
            csa: DiscoveredUrl::merge(self.csa, previous.csa.as_ref()),
            chatsvc: self.chatsvc.or_else(|| previous.chatsvc.clone()),
            nss: DiscoveredUrl::merge(self.nss, previous.nss.as_ref()),
            fabric: DiscoveredUrl::merge(self.fabric, previous.fabric.as_ref()),
            ams: self.ams.or_else(|| previous.ams.clone()),
            urlp: self.urlp.or_else(|| previous.urlp.clone()),
            registrar: DiscoveredUrl::merge(self.registrar, previous.registrar.as_ref()),
            conversation_service_url: DiscoveredUrl::merge(
                self.conversation_service_url,
                previous.conversation_service_url.as_ref(),
            ),
            presence: previous.presence.clone().or(self.presence),
            location: self.location.or_else(|| previous.location.clone()),
            trouter_host: previous.trouter_host.clone().or(self.trouter_host),
            authz_origin: previous.authz_origin.clone().or(self.authz_origin),
            copilot_licence: self.copilot_licence.or(previous.copilot_licence),
        }
    }

    fn into_endpoints(self) -> ServiceEndpoints {
        let defaults = ServiceEndpoints::default();
        ServiceEndpoints {
            middle_tier: self.middle_tier.unwrap_or(defaults.middle_tier),
            csa: self.csa.map(|v| v.url).unwrap_or(defaults.csa),
            chatsvc: self.chatsvc.unwrap_or(defaults.chatsvc),
            nss: self.nss.map(|v| v.url).unwrap_or(defaults.nss),
            fabric: self.fabric.map(|v| v.url).unwrap_or(defaults.fabric),
            ams: self.ams.unwrap_or(defaults.ams),
            urlp: self.urlp.unwrap_or(defaults.urlp),
            registrar: self
                .registrar
                .map(|value| value.url)
                .unwrap_or(defaults.registrar),
            conversation_service_url: self
                .conversation_service_url
                .map(|value| value.url)
                .unwrap_or(defaults.conversation_service_url),
            presence: self.presence.unwrap_or(defaults.presence),
            location: self.location,
            trouter_host: self.trouter_host,
            authz_origin: self.authz_origin,
        }
    }
}

struct Known {
    fields: DiscoveredFields,
    endpoints: ServiceEndpoints,
    retry_at: Option<Instant>,
    session: SessionLifetime,
}

/// Discovery is per session and tenant. Home sessions all have `tenant == None`, so a
/// tenant-only key would let a commercial home session hand its `authz_origin` to a
/// government home session in the same process.
type EndpointKey = (u64, Option<String>);

fn endpoint_cache_key(cache_id: u64, tenant: Option<&str>) -> EndpointKey {
    (cache_id, tenant.map(str::to_owned))
}

fn endpoint_key(session: &Session) -> EndpointKey {
    endpoint_cache_key(session.cache_key().0, session.tenant())
}

static ENDPOINTS: LazyLock<Mutex<HashMap<EndpointKey, Known>>> = LazyLock::new(Mutex::default);
static DISCOVER_LOCKS: LazyLock<Mutex<HashMap<EndpointKey, Arc<Mutex<()>>>>> =
    LazyLock::new(Mutex::default);

pub async fn resolve(session: &Session) -> ServiceEndpoints {
    let key = endpoint_key(session);
    if let Some(known) = ENDPOINTS.lock().await.get(&key)
        && known
            .retry_at
            .is_none_or(|retry_at| Instant::now() < retry_at)
    {
        return known.endpoints.clone();
    }
    let lock = {
        let mut locks = DISCOVER_LOCKS.lock().await;
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        locks
            .entry(key.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    };
    let _guard = lock.lock().await;
    if let Some(known) = ENDPOINTS.lock().await.get(&key)
        && known
            .retry_at
            .is_none_or(|retry_at| Instant::now() < retry_at)
    {
        return known.endpoints.clone();
    }
    let discovered = discover(session).await;
    let mut cache = ENDPOINTS.lock().await;
    cache.retain(|_, known| !known.session.ended());
    let merged = match (discovered, cache.get(&key)) {
        (Some(found), Some(existing)) => found.merge_over(&existing.fields),
        (Some(found), None) => found,
        (None, Some(existing)) => existing.fields.clone(),
        (None, None) => DiscoveredFields::default(),
    };
    let retry_at = (!merged.is_complete()).then(|| Instant::now() + RETRY_AFTER_FAILURE);
    let endpoints = merged.clone().into_endpoints();
    cache.insert(
        key,
        Known {
            fields: merged,
            endpoints: endpoints.clone(),
            retry_at,
            session: session.lifetime(),
        },
    );
    endpoints
}

/// Whether the user's licence in this session's tenant includes Copilot, from the answer that
/// also names the endpoints. `None` when Teams did not say.
pub async fn copilot_licence(session: &Session) -> Option<bool> {
    resolve(session).await;
    let known = ENDPOINTS.lock().await;
    known.get(&endpoint_key(session))?.fields.copilot_licence
}

/// Sets the presence route of this session, used when the proxy refuses and presence goes to
/// its host direct. merge_over keeps it pinned, so a later rediscovery dont bring the proxy back
pub async fn pin_presence(session: &Session, presence: PresenceEndpoint) {
    let key = endpoint_key(session);
    if let Some(known) = ENDPOINTS.lock().await.get_mut(&key) {
        known.fields.presence = Some(presence.clone());
        known.endpoints.presence = presence;
    } else {
        log::warn!("presence: no endpoints known yet for this session, route not pinned");
    }
}

async fn discover(session: &Session) -> Option<DiscoveredFields> {
    let scope = Scope::new("https://api.spaces.skype.com", "authorization.readwrite");
    let answer = session
        .run_with_token(App::Teams, &scope, DISCOVER_BODY, &json!({}), false, false)
        .await
        .ok()?;
    let origin = answer
        .get("origin")
        .and_then(Value::as_str)
        .and_then(|raw| clean_origin_url(raw, &TEAMS_FRONT_HOSTS));
    if let Some(discovered) = discover_from_authz(&answer, origin) {
        return Some(discovered);
    }
    // Fallback only for commercial-origin tabs on network/CORS (status 0) or 401
    // (e.g. GCC Moderate tabs on teams.cloud.microsoft): never send sovereign-cloud tokens
    // to commercial hosts, and don't fall back on 5xx server errors.
    let status = answer.get("status").and_then(Value::as_u64).unwrap_or(0);
    if answer.get("commercialOrigin").and_then(Value::as_bool) != Some(true)
        || !matches!(status, 0 | 401)
    {
        return None;
    }
    let fallback = session
        .request(Method::Post, FALLBACK_AUTHZ_URL, &scope, None)
        .await
        .ok()?;
    if !fallback.is_success() {
        return None;
    }
    discover_from_authz(
        &fallback.body,
        Some("https://teams.microsoft.com".to_owned()),
    )
}

fn discover_from_authz(answer: &Value, origin: Option<String>) -> Option<DiscoveredFields> {
    let discovered = discover_from_region_gtms(answer.get("regionGtms")?)?;
    Some(DiscoveredFields {
        authz_origin: origin,
        copilot_licence: licence_includes_copilot(answer),
        ..discovered
    })
}

/// Only a real yes or no counts as an answer.
fn licence_includes_copilot(answer: &Value) -> Option<bool> {
    answer.get("licenseDetails")?.get("isCopilot")?.as_bool()
}

pub fn from_region_gtms(gtms: &Value) -> Option<ServiceEndpoints> {
    discover_from_region_gtms(gtms).map(DiscoveredFields::into_endpoints)
}

fn discover_from_region_gtms(gtms: &Value) -> Option<DiscoveredFields> {
    let object = gtms.as_object()?;
    if object.is_empty() {
        return None;
    }
    let str_field = |key: &str| object.get(key).and_then(Value::as_str);

    let middle_tier = ["middleTierAfd", "middleTier"]
        .into_iter()
        .filter_map(str_field)
        .find_map(|raw| clean_service_url(raw, &TEAMS_FRONT_HOSTS))
        .map(|url| strip_suffix_ci(&url, "/beta"));

    let csa_direct = [
        "chatServiceAggregator",
        "teamsAndChannelsService",
        "csaAfd",
        "csa",
    ]
    .into_iter()
    .filter_map(str_field)
    // Some tenants list a middle-tier URL (`/api/mt/part/<region>-NN/...`) under these keys;
    // CSA requests sent there answer 404, so only a real CSA path counts.
    .find_map(|raw| {
        clean_service_url(raw, &CHATSVC_SERVICE_HOSTS)
            .filter(|url| extract_region_after(url, "/api/csa/").is_some())
    })
    .map(|url| strip_suffix_ci(&url, "/api/v1/teams"))
    .map(|url| strip_suffix_ci(&url, "/api/v1"));

    let chatsvc = ["chatServiceAfd", "chatService"]
        .into_iter()
        .filter_map(str_field)
        .find_map(|raw| clean_service_url(raw, &CHATSVC_SERVICE_HOSTS))
        .map(|url| strip_suffix_ci(&url, "/v1"));

    let presence_answer = json!({
        "afd": object.get("presenceUPS").cloned().unwrap_or(Value::Null),
        "direct": object.get("unifiedPresence").cloned().unwrap_or(Value::Null),
    });
    let presence = endpoint_from_answer(&presence_answer);

    let ams_v2 = str_field("amsV2").and_then(|raw| clean_origin_url(raw, &AMS_OBJECT_HOSTS));
    let ams_v1 = str_field("ams").and_then(|raw| clean_origin_url(raw, &AMS_OBJECT_HOSTS));
    let ams = ams_v2.clone().or(ams_v1);

    let urlp = str_field("urlPreview")
        .and_then(|raw| clean_service_url(raw, &LINK_PROXY_HOSTS))
        .map(|url| strip_suffix_ci(&url, "/info"))
        .and_then(|url| {
            if url.ends_with("/urlp/v1/url") {
                Some(url)
            } else if Url::parse(&url).ok().is_some_and(|u| u.path() == "/") {
                Some(format!("{url}/urlp/v1/url"))
            } else {
                None
            }
        })
        .or_else(|| {
            ams_v2
                .as_deref()
                .filter(|raw| trusted_https_url(raw, &LINK_PROXY_HOSTS).is_some())
                .map(|base| format!("{base}/urlp/v1/url"))
        });

    let trouter_host = str_field("calling_trouterUrl").and_then(trouter_host_from_gtm);

    let front_origin = middle_tier
        .as_deref()
        .and_then(teams_front_origin)
        .or_else(|| csa_direct.as_deref().and_then(teams_front_origin))
        .or_else(|| chatsvc.as_deref().and_then(teams_front_origin))
        .or_else(|| presence.as_ref().and_then(|p| teams_front_origin(&p.base)));

    let region_slug = csa_direct
        .as_deref()
        .and_then(|url| extract_region_after(url, "/api/csa/"))
        .or_else(|| {
            chatsvc
                .as_deref()
                .and_then(|url| extract_region_after(url, "/api/chatsvc/"))
                // Chatsvc also has country regions such as `es`; CSA answered 401 for that one.
                .filter(|region| region.len() != 2)
        })
        .or_else(|| {
            middle_tier
                .as_deref()
                .and_then(|url| extract_region_after(url, "/api/mt/"))
        })
        .or_else(|| {
            presence
                .as_ref()
                .and_then(|p| extract_region_after(&p.base, "/ups/"))
                // Presence calls the Americas `noam`, the other services `amer`.
                .map(|region| match region.as_str() {
                    "noam" => "amer".to_owned(),
                    _ => region,
                })
        });

    let csa = csa_direct.map(DiscoveredUrl::explicit).or_else(|| {
        match (front_origin.as_deref(), region_slug.as_deref()) {
            (Some(origin), Some(region)) => Some(DiscoveredUrl::inferred(format!(
                "{origin}/api/csa/{region}"
            ))),
            _ => None,
        }
    });

    let nss = str_field("notificationSettingsService")
        .and_then(|raw| clean_service_url(raw, &TEAMS_FRONT_HOSTS))
        .map(|url| DiscoveredUrl::explicit(strip_suffix_ci(&url, "/v1")))
        .or_else(|| match (front_origin.as_deref(), region_slug.as_deref()) {
            (Some(origin), Some(region)) => Some(DiscoveredUrl::inferred(format!(
                "{origin}/api/nss/{region}"
            ))),
            _ => None,
        });

    let fabric = match (front_origin.as_deref(), region_slug.as_deref()) {
        (Some(origin), Some(region)) => {
            Some(DiscoveredUrl::inferred(format!("{origin}/fabric/{region}")))
        }
        _ => None,
    };

    let registrar = str_field("calling_registrarUrl")
        .and_then(clean_registrar_url)
        .map(DiscoveredUrl::explicit)
        .or_else(|| {
            front_origin.as_deref().map(|origin| {
                DiscoveredUrl::inferred(format!("{origin}/registrar/prod/V2/registrations"))
            })
        });

    let conversation_service_url = str_field("calling_conversationServiceUrl")
        .and_then(clean_conversation_service_url)
        .map(DiscoveredUrl::explicit);

    let location =
        str_field("iC3LocationService").and_then(|raw| clean_service_url(raw, &TEAMS_FRONT_HOSTS));

    let fields = DiscoveredFields {
        location,
        middle_tier,
        csa,
        chatsvc,
        nss,
        fabric,
        ams,
        urlp,
        registrar,
        conversation_service_url,
        presence,
        trouter_host,
        authz_origin: None,
        copilot_licence: None,
    };
    (!fields.is_empty()).then_some(fields)
}

/// Host of `calling_trouterUrl`. Teams may return `https` or `wss`, and `/v3/c` is rewritten later.
fn trouter_host_from_gtm(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "https" | "wss")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    let host = url.host_str()?;
    is_trouter_host(host).then(|| host.to_owned())
}

fn clean_registrar_url(raw: &str) -> Option<String> {
    let url = clean_service_url(raw, &REGISTRAR_HOSTS)?;
    // Native HTTP sends the bearer only for Teams-origin paths under `/registrar/`.
    // The issue reports URLs that are not `/registrar/prod/`; other `/registrar/…` paths stay valid.
    Url::parse(&url)
        .ok()
        .filter(|parsed| {
            parsed
                .path()
                .to_ascii_lowercase()
                .starts_with("/registrar/")
        })
        .map(|_| url)
}

fn clean_conversation_service_url(raw: &str) -> Option<String> {
    let url = clean_service_url(raw, &CONVERSATION_SERVICE_HOSTS)?;
    url.to_ascii_lowercase().contains("/epconv").then_some(url)
}

/// Host of a registrar URL, for diagnostics. Empty when the URL has no host.
pub fn registrar_host(url: &str) -> String {
    Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_owned))
        .unwrap_or_default()
}

fn clean_origin_url(raw: &str, rules: &[HostRule]) -> Option<String> {
    let url = trusted_https_url(raw, rules)?;
    if url.query().is_some() || url.fragment().is_some() || url.path() != "/" {
        return None;
    }
    Some(format!("https://{}", url.host_str()?))
}

fn clean_service_url(raw: &str, rules: &[HostRule]) -> Option<String> {
    let url = trusted_https_url(raw, rules)?;
    if url.query().is_some() || url.fragment().is_some() {
        return None;
    }
    let host = url.host_str()?;
    let path = url.path().trim_end_matches('/');
    if path.is_empty() {
        Some(format!("https://{host}"))
    } else {
        Some(format!("https://{host}{path}"))
    }
}

fn strip_suffix_ci(value: &str, suffix: &str) -> String {
    let Some(split) = value.len().checked_sub(suffix.len()) else {
        return value.to_owned();
    };
    if value.is_char_boundary(split) && value[split..].eq_ignore_ascii_case(suffix) {
        value[..split].to_owned()
    } else {
        value.to_owned()
    }
}

fn teams_front_origin(raw: &str) -> Option<String> {
    let url = trusted_https_url(raw, &TEAMS_FRONT_HOSTS)?;
    Some(format!("https://{}", url.host_str()?))
}

fn extract_region_after(raw: &str, marker: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let rest = url.path().strip_prefix(marker)?;
    let segment = rest.split('/').next()?;
    // Skip partitioned MT paths like `/api/mt/part/amer-02` where the first segment is `part`.
    if segment.is_empty()
        || segment == "part"
        || !segment
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return None;
    }
    Some(segment.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gcc_moderate_region_gtms_and_rewrites_urls() {
        let gtms = json!({
            "middleTier": "https://teams.microsoft.com/api/mt/gcc/",
            "chatServiceAggregator": "https://teams.microsoft.com/api/csa/gcc/api/v1/",
            "chatServiceAfd": "https://teams.microsoft.com/api/chatsvc/gcc/",
            "chatService": "https://gcc.ng.msg.teams.microsoft.com",
            "presenceUPS": "https://teams.microsoft.com/ups/gcc/",
            "unifiedPresence": "https://presence.gcc.teams.microsoft.com/",
            "ams": "https://gcc-api.asm.skype.com",
            "amsV2": "https://gcc-prod.asyncgw.teams.microsoft.com/",
            "calling_trouterUrl": "https://go-gcc.trouter.teams.microsoft.com/v4/c"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(
            endpoints.middle_tier,
            "https://teams.microsoft.com/api/mt/gcc"
        );
        assert_eq!(endpoints.csa, "https://teams.microsoft.com/api/csa/gcc");
        assert_eq!(
            endpoints.chatsvc,
            "https://teams.microsoft.com/api/chatsvc/gcc"
        );
        assert_eq!(endpoints.nss, "https://teams.microsoft.com/api/nss/gcc");
        assert_eq!(endpoints.fabric, "https://teams.microsoft.com/fabric/gcc");
        assert_eq!(
            endpoints.ams,
            "https://gcc-prod.asyncgw.teams.microsoft.com"
        );
        assert_eq!(
            endpoints.urlp,
            "https://gcc-prod.asyncgw.teams.microsoft.com/urlp/v1/url"
        );
        assert_eq!(
            endpoints.registrar,
            "https://teams.microsoft.com/registrar/prod/V2/registrations"
        );
        assert_eq!(
            endpoints.presence,
            PresenceEndpoint {
                base: "https://teams.microsoft.com/ups/gcc/v1".into(),
                resource: "https://presence.gcc.teams.microsoft.com".into(),
            }
        );
        assert_eq!(
            endpoints.trouter_host.as_deref(),
            Some("go-gcc.trouter.teams.microsoft.com")
        );

        assert_eq!(
            endpoints.rewrite_url("https://teams.cloud.microsoft/api/mt/emea/beta/users/tenants"),
            "https://teams.microsoft.com/api/mt/gcc/beta/users/tenants"
        );
        assert_eq!(
            endpoints.rewrite_url(
                "https://teams.cloud.microsoft/api/csa/emea/api/v1/teams/users/me/conversationFolders"
            ),
            "https://teams.microsoft.com/api/csa/gcc/api/v1/teams/users/me/conversationFolders"
        );
        assert_eq!(
            endpoints.rewrite_url(
                "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME/conversations"
            ),
            "https://teams.microsoft.com/api/chatsvc/gcc/v1/users/ME/conversations"
        );
        assert_eq!(
            endpoints.rewrite_url(
                "https://teams.cloud.microsoft/api/nss/emea/v1/me/notificationSettings/channels/batch"
            ),
            "https://teams.microsoft.com/api/nss/gcc/v1/me/notificationSettings/channels/batch"
        );
        assert_eq!(
            endpoints.rewrite_url(
                "https://teams.cloud.microsoft/fabric/emea/templates/api/teams/g/channels"
            ),
            "https://teams.microsoft.com/fabric/gcc/templates/api/teams/g/channels"
        );
        assert_eq!(
            endpoints.rewrite_url(
                "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url/info?url=https%3A%2F%2Fexample.com"
            ),
            "https://gcc-prod.asyncgw.teams.microsoft.com/urlp/v1/url/info?url=https%3A%2F%2Fexample.com"
        );
        // Unrelated URLs stay untouched.
        assert_eq!(
            endpoints.rewrite_url("https://graph.microsoft.com/v1.0/me"),
            "https://graph.microsoft.com/v1.0/me"
        );
    }

    #[test]
    fn parses_gcc_high_us_gov_region_gtms() {
        let gtms = json!({
            "middleTier": "https://gov.teams.microsoft.us/api/mt/usgov",
            "chatServiceAggregator": "https://gov.teams.microsoft.us/api/csa/usgov",
            "chatService": "https://amer.ng.msg.teams.microsoft.us/v1",
            "unifiedPresence": "https://presence.teams.microsoft.us/",
            "calling_trouterUrl": "https://go.trouter.teams.microsoft.us/v4/c"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(
            endpoints.middle_tier,
            "https://gov.teams.microsoft.us/api/mt/usgov"
        );
        assert_eq!(endpoints.chatsvc, "https://amer.ng.msg.teams.microsoft.us");
        assert_eq!(
            endpoints.presence,
            PresenceEndpoint {
                base: "https://presence.teams.microsoft.us/v1".into(),
                resource: "https://presence.teams.microsoft.us".into(),
            }
        );
        assert_eq!(
            endpoints.registrar,
            "https://gov.teams.microsoft.us/registrar/prod/V2/registrations"
        );
        assert_eq!(
            endpoints.trouter_host.as_deref(),
            Some("go.trouter.teams.microsoft.us")
        );
    }

    #[test]
    fn handles_partitioned_commercial_mt_paths() {
        let gtms = json!({
            "middleTier": "https://teams.cloud.microsoft/api/mt/part/amer-02",
            "chatServiceAggregator": "https://teams.cloud.microsoft/api/csa/amer",
            "chatServiceAfd": "https://teams.cloud.microsoft/api/chatsvc/amer",
            "presenceUPS": "https://teams.cloud.microsoft/ups/noam/",
            "unifiedPresence": "https://noam.presence.teams.microsoft.com/"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(
            endpoints.middle_tier,
            "https://teams.cloud.microsoft/api/mt/part/amer-02"
        );
        assert_eq!(endpoints.nss, "https://teams.cloud.microsoft/api/nss/amer");
        assert_eq!(
            endpoints.fabric,
            "https://teams.cloud.microsoft/fabric/amer"
        );
    }

    #[test]
    fn ignores_a_middle_tier_url_under_a_csa_key() {
        let gtms = json!({
            "teamsAndChannelsService": "https://teams.cloud.microsoft/api/mt/part/apac-02/beta/teams",
            "middleTier": "https://teams.cloud.microsoft/api/mt/part/apac-02",
            "chatService": "https://teams.cloud.microsoft/api/chatsvc/apac/v1",
            "presenceUPS": "https://teams.cloud.microsoft/ups/apac/",
            "unifiedPresence": "https://presence.teams.microsoft.com/"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(endpoints.csa, "https://teams.cloud.microsoft/api/csa/apac");
    }

    #[test]
    fn a_country_chatsvc_region_does_not_become_the_csa_region() {
        let gtms = json!({
            "chatServiceAggregator": "https://teams.cloud.microsoft/api/mt/part/emea-02/beta/teams",
            "middleTier": "https://teams.cloud.microsoft/api/mt/emea",
            "chatServiceAfd": "https://teams.cloud.microsoft/api/chatsvc/es"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(endpoints.csa, "https://teams.cloud.microsoft/api/csa/emea");
        assert_eq!(endpoints.nss, "https://teams.cloud.microsoft/api/nss/emea");
        assert_eq!(
            endpoints.chatsvc,
            "https://teams.cloud.microsoft/api/chatsvc/es"
        );
    }

    #[test]
    fn a_country_chatsvc_region_in_the_americas_infers_amer() {
        let gtms = json!({
            "chatServiceAggregator": "https://teams.cloud.microsoft/api/mt/part/amer-02/beta/teams",
            "middleTier": "https://teams.cloud.microsoft/api/mt/part/amer-02",
            "chatServiceAfd": "https://teams.cloud.microsoft/api/chatsvc/ca",
            "presenceUPS": "https://teams.cloud.microsoft/ups/noam/",
            "unifiedPresence": "https://noam.presence.teams.microsoft.com/"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(endpoints.csa, "https://teams.cloud.microsoft/api/csa/amer");
    }

    #[test]
    fn derives_gcc_csa_from_presence_and_mt_when_csa_key_is_absent() {
        let gtms = json!({
            "middleTier": "https://teams.cloud.microsoft/api/mt/part/usgov-01",
            "presenceUPS": "https://teams.cloud.microsoft/ups/gcc/",
            "unifiedPresence": "https://presence.gcc.teams.microsoft.com/",
            "ams": "https://api.ams.gcc.teams.microsoft.com"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(endpoints.csa, "https://teams.cloud.microsoft/api/csa/gcc");
        assert_eq!(endpoints.ams, "https://api.ams.gcc.teams.microsoft.com");
    }

    #[test]
    fn normalizes_teams_and_channels_service_and_url_preview_paths() {
        let gtms = json!({
            "teamsAndChannelsService": "https://teams.cloud.microsoft/api/csa/emea/api/v1/teams",
            "chatService": "https://amer.ng.msg.teams.microsoft.us",
            "presenceUPS": "https://gov.teams.microsoft.us/ups/usgov/",
            "unifiedPresence": "https://presence.teams.microsoft.us/",
            "urlPreview": "https://us-prod.asyncgw.teams.microsoft.com/urlp/v1/url/info"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(endpoints.csa, "https://teams.cloud.microsoft/api/csa/emea");
        assert_eq!(
            endpoints.urlp,
            "https://us-prod.asyncgw.teams.microsoft.com/urlp/v1/url"
        );
    }

    #[test]
    fn front_origin_does_not_short_circuit_on_direct_chatsvc_host() {
        let gtms = json!({
            "chatService": "https://amer.ng.msg.teams.microsoft.us",
            "presenceUPS": "https://gov.teams.microsoft.us/ups/usgov/",
            "unifiedPresence": "https://presence.teams.microsoft.us/"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(
            endpoints.registrar,
            "https://gov.teams.microsoft.us/registrar/prod/V2/registrations"
        );
        assert_eq!(
            endpoints.csa,
            "https://gov.teams.microsoft.us/api/csa/usgov"
        );
    }

    #[test]
    fn partial_discovery_keeps_retry_eligibility_and_merges_without_losing_fields() {
        let first = discover_from_region_gtms(&json!({
            "middleTier": "https://teams.microsoft.com/api/mt/gcc",
            "chatServiceAggregator": "https://teams.microsoft.com/api/csa/gcc",
            "chatServiceAfd": "https://teams.microsoft.com/api/chatsvc/gcc",
            "ams": "https://api.ams.gcc.teams.microsoft.com/",
            "unifiedPresence": "https://presence.gcc.teams.microsoft.com/"
        }))
        .unwrap();
        // Missing trouter_host keeps retry eligibility.
        assert!(!first.is_complete());

        // A retry that omits earlier fields but adds trouter_host merges over previously discovered fields,
        // and explicit service bases replace earlier inferred ones while active presence stays pinned.
        let second = discover_from_region_gtms(&json!({
            "chatServiceAggregator": "https://teams.microsoft.com/api/csa/amer",
            "unifiedPresence": "https://other.presence.teams.microsoft.com/",
            "calling_trouterUrl": "https://go-gcc.trouter.teams.microsoft.com/v4/c"
        }))
        .unwrap();
        let merged = second.merge_over(&first);
        assert!(merged.is_complete());
        let endpoints = merged.into_endpoints();
        assert_eq!(
            endpoints.middle_tier,
            "https://teams.microsoft.com/api/mt/gcc"
        );
        assert_eq!(endpoints.csa, "https://teams.microsoft.com/api/csa/amer");
        assert_eq!(
            endpoints.presence.resource,
            "https://presence.gcc.teams.microsoft.com"
        );
        assert_eq!(
            endpoints.trouter_host.as_deref(),
            Some("go-gcc.trouter.teams.microsoft.com")
        );

        // Non-root AMS paths are rejected so uploaded object URLs always start with `/v1/objects/`.
        assert_eq!(
            from_region_gtms(&json!({
                "ams": "https://api.ams.gcc.teams.microsoft.com/prefixed"
            })),
            None
        );
    }

    #[test]
    fn the_authz_answer_says_whether_the_licence_includes_copilot() {
        let gtms = json!({ "middleTier": "https://teams.microsoft.com/api/mt/emea" });
        for (licence, expected) in [
            (
                json!({ "isFreemium": false, "isCopilot": true }),
                Some(true),
            ),
            (
                json!({ "isFreemium": false, "isCopilot": false }),
                Some(false),
            ),
            (json!({ "isFreemium": false }), None),
            (json!({ "isCopilot": null }), None),
            (json!({ "isCopilot": "false" }), None),
            (json!({}), None),
            (Value::Null, None),
        ] {
            let answer = json!({ "regionGtms": gtms, "licenseDetails": licence });
            let discovered = discover_from_authz(&answer, None).unwrap();
            assert_eq!(discovered.copilot_licence, expected, "{licence}");
        }
        let without = discover_from_authz(&json!({ "regionGtms": gtms }), None).unwrap();
        assert_eq!(without.copilot_licence, None);
        assert!(DISCOVER_BODY.contains("licenseDetails: answer.licenseDetails"));
    }

    #[test]
    fn a_retry_that_does_not_name_the_licence_keeps_the_known_one() {
        let named = |copilot_licence| DiscoveredFields {
            copilot_licence,
            ..DiscoveredFields::default()
        };
        for (new, previous, expected) in [
            (None, Some(true), Some(true)),
            (None, Some(false), Some(false)),
            (Some(true), Some(false), Some(true)),
            (Some(false), Some(true), Some(false)),
            (None, None, None),
        ] {
            let merged = named(new).merge_over(&named(previous));
            assert_eq!(
                merged.copilot_licence, expected,
                "{new:?} over {previous:?}"
            );
        }
    }

    #[test]
    fn falls_back_to_secondary_keys_when_primary_key_is_empty_or_unrecognized() {
        let gtms = json!({
            "middleTierAfd": "",
            "middleTier": "https://teams.microsoft.com/api/mt/gcc",
            "chatServiceAggregator": "https://chatsvcagg.teams.microsoft.com/api/v1",
            "teamsAndChannelsService": "https://teams.microsoft.com/api/csa/gcc/api/v1/teams",
            "chatServiceAfd": "not a url",
            "chatService": "https://gcc.ng.msg.teams.microsoft.com/v1"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(
            endpoints.middle_tier,
            "https://teams.microsoft.com/api/mt/gcc"
        );
        assert_eq!(endpoints.csa, "https://teams.microsoft.com/api/csa/gcc");
        assert_eq!(endpoints.chatsvc, "https://gcc.ng.msg.teams.microsoft.com");
    }

    #[test]
    fn inferred_retry_never_overwrites_explicit_csa_or_nss_and_default_keeps_legacy_mt_host() {
        let explicit = discover_from_region_gtms(&json!({
            "chatServiceAggregator": "https://teams.cloud.microsoft/api/csa/amer",
            "notificationSettingsService": "https://teams.cloud.microsoft/api/nss/amer"
        }))
        .unwrap();
        let inferred = discover_from_region_gtms(&json!({
            "presenceUPS": "https://teams.cloud.microsoft/ups/noam/",
            "unifiedPresence": "https://noam.presence.teams.microsoft.com/"
        }))
        .unwrap();
        let merged = inferred.merge_over(&explicit).into_endpoints();
        assert_eq!(merged.csa, "https://teams.cloud.microsoft/api/csa/amer");
        assert_eq!(merged.nss, "https://teams.cloud.microsoft/api/nss/amer");

        // Commercial default keeps legacy teams.microsoft.com meeting-options read host intact.
        let legacy = "https://teams.microsoft.com/api/mt/emea//beta/meetings/v1/options/x";
        assert_eq!(ServiceEndpoints::default().rewrite_url(legacy), legacy);
    }

    #[test]
    fn rejects_untrusted_or_empty_region_gtms() {
        assert_eq!(from_region_gtms(&json!({})), None);
        assert_eq!(
            from_region_gtms(&json!({
                "middleTier": "https://evil.example/api/mt/gcc",
                "chatServiceAggregator": "http://teams.microsoft.com/api/csa/gcc",
                "chatService": "https://teams.microsoft.com:8443/api/chatsvc/gcc",
                "ams": "https://evil.example/v1/objects",
                "calling_trouterUrl": "https://evil.example/v4/c"
            })),
            None
        );
    }

    #[test]
    fn endpoint_cache_keys_keep_home_sessions_apart() {
        let commercial_home = endpoint_cache_key(1, None);
        let government_home = endpoint_cache_key(2, None);
        let same_session_guest = endpoint_cache_key(1, Some("tenant-guest"));
        assert_ne!(commercial_home, government_home);
        assert_ne!(commercial_home, same_session_guest);
        assert_eq!(commercial_home, endpoint_cache_key(1, None));
    }

    #[test]
    fn authz_urls_preserve_cloud_isolation() {
        assert_eq!(ServiceEndpoints::default().authz_urls(), None);

        let commercial = ServiceEndpoints {
            authz_origin: Some("https://teams.cloud.microsoft".into()),
            ..ServiceEndpoints::default()
        };
        assert_eq!(
            commercial.authz_urls(),
            Some(vec![
                "https://teams.cloud.microsoft/api/authsvc/v1.0/authz".into(),
                "https://teams.microsoft.com/api/authsvc/v1.0/authz".into(),
            ])
        );

        for sovereign in [
            "https://gov.teams.microsoft.us",
            "https://dod.teams.microsoft.us",
        ] {
            let endpoints = ServiceEndpoints {
                authz_origin: Some(sovereign.into()),
                ..ServiceEndpoints::default()
            };
            assert_eq!(
                endpoints.authz_urls(),
                Some(vec![format!("{sovereign}/api/authsvc/v1.0/authz")])
            );
        }

        let untrusted = ServiceEndpoints {
            authz_origin: Some("https://evil.example".into()),
            ..ServiceEndpoints::default()
        };
        assert_eq!(untrusted.authz_urls(), None);
    }

    #[test]
    fn uses_calling_registrar_and_conversation_urls_from_region_gtms() {
        let gtms = json!({
            "middleTier": "https://teams.cloud.microsoft/api/mt/amer",
            "chatServiceAggregator": "https://teams.cloud.microsoft/api/csa/amer",
            "chatServiceAfd": "https://teams.cloud.microsoft/api/chatsvc/amer",
            "presenceUPS": "https://teams.cloud.microsoft/ups/noam/",
            "unifiedPresence": "https://noam.presence.teams.microsoft.com/",
            "amsV2": "https://us-prod.asyncgw.teams.microsoft.com/",
            "calling_trouterUrl": "wss://go-amer.trouter.teams.microsoft.com/v3/c",
            "calling_registrarUrl": "https://teams.microsoft.com/registrar/noam/registrations",
            "calling_conversationServiceUrl": "https://api-amer.flightproxy.teams.microsoft.com/api/v2/epconv/"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(
            endpoints.trouter_host.as_deref(),
            Some("go-amer.trouter.teams.microsoft.com")
        );
        assert_eq!(
            endpoints.registrar,
            "https://teams.microsoft.com/registrar/noam/registrations"
        );
        assert_eq!(
            endpoints.conversation_service_url,
            "https://api-amer.flightproxy.teams.microsoft.com/api/v2/epconv"
        );
        assert_eq!(registrar_host(&endpoints.registrar), "teams.microsoft.com");
    }

    #[test]
    fn rejects_a_teams_registrar_url_outside_the_registrar_path() {
        let gtms = json!({
            "middleTier": "https://teams.cloud.microsoft/api/mt/amer",
            "calling_trouterUrl": "https://go-amer.trouter.teams.microsoft.com/v4/c",
            "calling_registrarUrl": "https://teams.microsoft.com/api/mt/registrar/registrations"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(
            endpoints.registrar,
            "https://teams.cloud.microsoft/registrar/prod/V2/registrations"
        );
    }

    #[test]
    fn ignores_untrusted_calling_registrar_and_conversation_urls() {
        let gtms = json!({
            "middleTier": "https://teams.cloud.microsoft/api/mt/emea",
            "calling_trouterUrl": "https://go-eu.trouter.teams.microsoft.com/v4/c",
            "calling_registrarUrl": "https://evil.example/registrar/noam/registrations",
            "calling_conversationServiceUrl": "https://evil.example/api/v2/epconv"
        });
        let endpoints = from_region_gtms(&gtms).unwrap();
        assert_eq!(
            endpoints.registrar,
            "https://teams.cloud.microsoft/registrar/prod/V2/registrations"
        );
        assert_eq!(
            endpoints.conversation_service_url,
            DEFAULT_CONVERSATION_SERVICE
        );
    }

    #[test]
    fn explicit_calling_registrar_replaces_an_inferred_front_origin() {
        let inferred = discover_from_region_gtms(&json!({
            "middleTier": "https://teams.cloud.microsoft/api/mt/amer"
        }))
        .unwrap();
        let explicit = discover_from_region_gtms(&json!({
            "calling_registrarUrl": "https://teams.microsoft.com/registrar/amer/registrations",
            "calling_trouterUrl": "https://go-amer.trouter.teams.microsoft.com/v3/c"
        }))
        .unwrap();
        let merged = explicit.merge_over(&inferred).into_endpoints();
        assert_eq!(
            merged.registrar,
            "https://teams.microsoft.com/registrar/amer/registrations"
        );
        assert_eq!(
            merged.trouter_host.as_deref(),
            Some("go-amer.trouter.teams.microsoft.com")
        );
    }
}
