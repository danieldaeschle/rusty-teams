use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use libwebrtc::peer_connection_factory::IceServer;
use serde::Deserialize;
use session::{IC3, Request, Scope, Session};
use tokio::net::{TcpSocket, TcpStream, UdpSocket, lookup_host};
use tokio::task::JoinSet;

use crate::error::{Error, Result};
use crate::relay_tunnel::RelayTunnel;

pub const TOKENS_URL: &str = "https://teams.microsoft.com/trap/tokens";
/// Consumer TRAP relay token endpoint used by personal Teams Free (`teams.live.com`)
/// with `X-Skypetoken` and `api-version: 2`.
pub const PERSONAL_TOKENS_URL: &str = "https://edge.skype.com/trap/tokens";
/// Global Traffic Manager endpoint so DNS routes to the nearest Teams media relay pool by default.
pub const DEFAULT_RELAY_HOST: &str = "gateway-world.az.relay.teams.cloud.microsoft";
pub const RELAY_HOST_ENV: &str = "TEAMS_RELAY_HOST";
pub const RELAY_CANDIDATES: &[&str] = &[
    DEFAULT_RELAY_HOST,
    "worldaz.tr.teams.microsoft.com",
    "gateway-in.az.relay.teams.cloud.microsoft",
    "gateway-eu.az.relay.teams.cloud.microsoft",
    "gateway-us.az.relay.teams.cloud.microsoft",
];
/// `1` adds unbound connections without the check.
const UNBOUND_ENV: &str = "TEAMS_UNBOUND_CONNECTIONS";
const RELAY_PROBE_PORT: u16 = 443;
const RELAY_PROBE_TIMEOUT: Duration = Duration::from_millis(800);
const RELAY_PROBE_GRACE: Duration = Duration::from_millis(80);
const RELAY_HOST_CACHE_TTL: Duration = Duration::from_secs(30 * 60);

pub fn ic3_scope() -> Scope {
    Scope::new(IC3, "Teams.AccessAsUser.All")
}

#[derive(Clone, Deserialize)]
pub struct RelayCredentials {
    #[serde(default)]
    pub realm: String,
    pub username: String,
    pub password: String,
}

impl fmt::Debug for RelayCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RelayCredentials")
            .field("realm", &self.realm)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct TokensAnswer {
    tokens: Vec<RelayCredentials>,
    #[serde(default)]
    expires: u64,
}

#[derive(Debug, Clone)]
pub struct RelayGrant {
    pub credentials: RelayCredentials,
    pub expires_in_seconds: u64,
    /// The way through a company proxy, for one call. Never part of the cached grant.
    pub tunnel: Option<Arc<RelayTunnel>>,
}

impl RelayGrant {
    pub fn ice_server(&self, relay_host: &str) -> IceServer {
        let mut urls = vec![
            format!("turn:{relay_host}:3478?transport=udp"),
            format!("turn:{relay_host}:443?transport=tcp"),
            format!("turns:{relay_host}:443"),
        ];
        // WebRTC ranks this like the direct TCP relay, below UDP.
        urls.extend(self.tunnel.as_ref().map(|tunnel| tunnel.url()));
        IceServer {
            urls,
            username: self.credentials.username.clone(),
            password: self.credentials.password.clone(),
        }
    }

    /// Windows does not let a connection bound to the network card reach 127.0.0.1, where the
    /// tunnel is.
    pub fn needs_unbound_ports(&self) -> bool {
        (cfg!(windows) && self.tunnel.is_some()) || binding_is_blocked()
    }
}

pub async fn fetch_relay_grant(session: &Session) -> Result<RelayGrant> {
    let mut request = Request::get(TOKENS_URL);
    request.headers = vec![
        ("api-version".into(), "2".into()),
        ("X-MS-Migration".into(), "True".into()),
        ("Accept".into(), "application/json, text/javascript".into()),
    ];
    let response = session.send(request, &ic3_scope()).await?;
    parse_relay_grant(response.body)
}

/// Fetches consumer TRAP relay credentials from `edge.skype.com/trap/tokens` using
/// `X-Skypetoken` inside the personal tab (`PersonalCookieTransport`, ADR 0031).
pub async fn fetch_personal_relay_grant(session: &Session) -> Result<RelayGrant> {
    use chatsvc::messages::MessageTransport;
    let mut request = Request::get(PERSONAL_TOKENS_URL);
    request.headers = vec![
        ("api-version".into(), "2".into()),
        ("Accept".into(), "application/json, text/javascript".into()),
    ];
    let response = chatsvc::personal::PersonalCookieTransport::new(session)
        .send(request)
        .await
        .map_err(|error| Error::Signaling(format!("personal trap/tokens: {error}")))?;
    if !response.is_success() {
        return Err(Error::Signaling(format!(
            "personal trap/tokens answered HTTP {}",
            response.status
        )));
    }
    parse_relay_grant(response.body)
}

fn parse_relay_grant(body: serde_json::Value) -> Result<RelayGrant> {
    let answer: TokensAnswer = serde_json::from_value(body)
        .map_err(|error| Error::Signaling(format!("trap/tokens answer: {error}")))?;
    let credentials = answer
        .tokens
        .into_iter()
        .next()
        .ok_or_else(|| Error::Signaling("trap/tokens returned no relay token".into()))?;
    Ok(RelayGrant {
        credentials,
        expires_in_seconds: answer.expires,
        tunnel: None,
    })
}

const MAX_REFRESH_MARGIN: Duration = Duration::from_secs(3600);

static BINDING_BLOCKED: AtomicBool = AtomicBool::new(false);

/// Whether this computer refuses connections that are bound to the network card, as WebRTC makes
/// them, while others pass. Security software does that (#1683).
pub fn binding_is_blocked() -> bool {
    BINDING_BLOCKED.load(Ordering::Relaxed)
        || std::env::var(UNBOUND_ENV).is_ok_and(|value| value == "1")
}

/// `None` when the host cannot be reached at all, which says nothing about binding.
async fn probe_binding(host: &str, port: u16, limit: Duration) -> Option<bool> {
    let connected = tokio::time::timeout(limit, TcpStream::connect((host, port)));
    let connected = connected.await.ok()?.ok()?;
    let remote = connected.peer_addr().ok()?;
    let own = network_address_towards(remote)
        .await
        .or_else(|| Some(connected.local_addr().ok()?.ip()))?;
    Some(!connects_from(own, remote, limit).await)
}

/// The address of the network card that leads to `remote`, which WebRTC binds to. Security software
/// that takes a connection over can leave 127.0.0.1 as the address of the connection itself (#1683).
/// Connecting a UDP socket sends nothing.
async fn network_address_towards(remote: SocketAddr) -> Option<IpAddr> {
    let any: SocketAddr = match remote {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let socket = UdpSocket::bind(any).await.ok()?;
    socket.connect(remote).await.ok()?;
    Some(socket.local_addr().ok()?.ip())
}

async fn connects_from(own: IpAddr, remote: SocketAddr, limit: Duration) -> bool {
    let connect = async {
        let socket = match own {
            IpAddr::V4(_) => TcpSocket::new_v4()?,
            IpAddr::V6(_) => TcpSocket::new_v6()?,
        };
        socket.bind(SocketAddr::new(own, 0))?;
        socket.connect(remote).await
    };
    matches!(tokio::time::timeout(limit, connect).await, Ok(Ok(_)))
}

/// How [`RelayCache::resolve_host`] chose the relay host for a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelaySource {
    Environment,
    Configured,
    Cached,
    AutoDetected,
    Fallback,
}

/// Relay host selected for a call together with its measured TCP connect latency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelaySelection {
    pub host: String,
    pub rtt_ms: Option<u64>,
    pub source: RelaySource,
}

impl RelaySelection {
    /// Formats the selection for the call timeline.
    pub fn describe(&self) -> String {
        match (self.source, self.rtt_ms) {
            (RelaySource::AutoDetected, Some(rtt)) => format!("{} ({rtt} ms, auto)", self.host),
            (RelaySource::AutoDetected, None) => format!("{} (auto)", self.host),
            (RelaySource::Cached, Some(rtt)) => format!("{} ({rtt} ms, cached)", self.host),
            (RelaySource::Cached, None) => format!("{} (cached)", self.host),
            (RelaySource::Environment, Some(rtt)) => {
                format!("{} ({rtt} ms, env {RELAY_HOST_ENV})", self.host)
            }
            (RelaySource::Environment, None) => format!("{} (env {RELAY_HOST_ENV})", self.host),
            (RelaySource::Configured, Some(rtt)) => format!("{} ({rtt} ms, configured)", self.host),
            (RelaySource::Configured, None) => format!("{} (configured)", self.host),
            (RelaySource::Fallback, Some(rtt)) => format!("{} ({rtt} ms, fallback)", self.host),
            (RelaySource::Fallback, None) => format!("{} (fallback)", self.host),
        }
    }
}

/// One relay grant and auto-detected lowest-latency relay host per engine.
#[derive(Default)]
pub struct RelayCache {
    cached: tokio::sync::Mutex<Option<(RelayGrant, Instant)>>,
    selected_host: tokio::sync::Mutex<Option<(String, Option<u64>, Instant)>>,
}

impl RelayCache {
    pub async fn grant(&self, session: &Session) -> Result<RelayGrant> {
        self.grant_for(session, false).await
    }

    pub async fn grant_for(&self, session: &Session, personal: bool) -> Result<RelayGrant> {
        let mut cached = self.cached.lock().await;
        if let Some((grant, fetched)) = cached.as_ref()
            && still_fresh(grant.expires_in_seconds, fetched.elapsed())
        {
            return Ok(grant.clone());
        }
        let grant = if personal {
            fetch_personal_relay_grant(session).await?
        } else {
            fetch_relay_grant(session).await?
        };
        *cached = Some((grant.clone(), Instant::now()));
        Ok(grant)
    }

    /// Resolves the relay host: respects a non-default `configured` host or `TEAMS_RELAY_HOST`,
    /// otherwise probes [`RELAY_CANDIDATES`] in parallel and caches the lowest-latency host.
    pub async fn resolve_host(&self, configured: &str) -> RelaySelection {
        let env_value = std::env::var(RELAY_HOST_ENV).ok();
        // A host that is still known was measured together with the binding.
        let known = self
            .selected_host
            .lock()
            .await
            .as_ref()
            .is_some_and(|(_, _, probed_at)| probed_at.elapsed() < RELAY_HOST_CACHE_TTL);
        let selection = self.resolve_host_with(
            configured,
            env_value.as_deref(),
            RELAY_CANDIDATES,
            RELAY_PROBE_PORT,
            RELAY_PROBE_TIMEOUT,
            RELAY_PROBE_GRACE,
            RELAY_HOST_CACHE_TTL,
        );
        let binding = async {
            if known {
                return;
            }
            let limit = RELAY_PROBE_TIMEOUT;
            let blocked = probe_binding(DEFAULT_RELAY_HOST, RELAY_PROBE_PORT, limit).await;
            if let Some(blocked) = blocked {
                BINDING_BLOCKED.store(blocked, Ordering::Relaxed);
            }
        };
        tokio::join!(selection, binding).0
    }

    #[allow(clippy::too_many_arguments)]
    async fn resolve_host_with(
        &self,
        configured: &str,
        env_value: Option<&str>,
        candidates: &[&str],
        port: u16,
        limit: Duration,
        grace: Duration,
        ttl: Duration,
    ) -> RelaySelection {
        if let Some(selection) = override_selection(configured, env_value) {
            return selection;
        }
        let mut cached = self.selected_host.lock().await;
        if let Some((host, rtt_ms, probed_at)) = cached.as_ref()
            && probed_at.elapsed() < ttl
        {
            return RelaySelection {
                host: host.clone(),
                rtt_ms: *rtt_ms,
                source: RelaySource::Cached,
            };
        }
        let selection = probe_candidates(candidates, port, limit, grace).await;
        if selection.source == RelaySource::AutoDetected {
            *cached = Some((selection.host.clone(), selection.rtt_ms, Instant::now()));
        }
        selection
    }
}

fn override_selection(configured: &str, env_value: Option<&str>) -> Option<RelaySelection> {
    let trimmed = configured.trim();
    if !trimmed.is_empty() && trimmed != DEFAULT_RELAY_HOST {
        return Some(RelaySelection {
            host: trimmed.to_owned(),
            rtt_ms: None,
            source: RelaySource::Configured,
        });
    }
    if let Some(env_host) = env_value.map(str::trim).filter(|value| !value.is_empty()) {
        return Some(RelaySelection {
            host: env_host.to_owned(),
            rtt_ms: None,
            source: RelaySource::Environment,
        });
    }
    None
}

async fn probe_candidates(
    candidates: &[&str],
    port: u16,
    limit: Duration,
    grace: Duration,
) -> RelaySelection {
    let mut probes = JoinSet::new();
    for (index, &host) in candidates.iter().enumerate() {
        let host = host.to_owned();
        probes.spawn(async move {
            let rtt = measure_tcp_rtt(&host, port, limit).await;
            (index, host, rtt)
        });
    }
    let mut results = Vec::with_capacity(candidates.len());
    let mut settle_deadline: Option<tokio::time::Instant> = None;
    loop {
        let next = match settle_deadline {
            Some(deadline) => match tokio::time::timeout_at(deadline, probes.join_next()).await {
                Ok(joined) => joined,
                Err(_) => break,
            },
            None => probes.join_next().await,
        };
        let Some(joined) = next else {
            break;
        };
        if let Ok(entry) = joined {
            if entry.2.is_some() && settle_deadline.is_none() {
                settle_deadline = Some(tokio::time::Instant::now() + grace);
            }
            results.push(entry);
        }
    }
    select_fastest(&results).unwrap_or_else(|| RelaySelection {
        host: DEFAULT_RELAY_HOST.to_owned(),
        rtt_ms: None,
        source: RelaySource::Fallback,
    })
}

async fn measure_tcp_rtt(host: &str, port: u16, limit: Duration) -> Option<Duration> {
    let addrs: Vec<SocketAddr> = tokio::time::timeout(limit, lookup_host((host, port)))
        .await
        .ok()?
        .ok()?
        .collect();
    if addrs.is_empty() {
        return None;
    }
    // Race resolved IPv4/IPv6 addresses after DNS finishes so blackholed IPv6 never starves IPv4,
    // and only TCP connect latency is timed.
    let mut connects = JoinSet::new();
    for addr in addrs {
        connects.spawn(async move {
            let started = Instant::now();
            tokio::time::timeout(limit, TcpStream::connect(addr))
                .await
                .ok()?
                .ok()?;
            Some(started.elapsed())
        });
    }
    while let Some(joined) = connects.join_next().await {
        if let Ok(Some(elapsed)) = joined {
            return Some(elapsed);
        }
    }
    None
}

fn select_fastest(results: &[(usize, String, Option<Duration>)]) -> Option<RelaySelection> {
    results
        .iter()
        .filter_map(|(index, host, rtt)| rtt.map(|elapsed| (elapsed, *index, host)))
        .min_by_key(|(elapsed, index, _)| (*elapsed, *index))
        .map(|(elapsed, _, host)| RelaySelection {
            host: host.clone(),
            rtt_ms: Some(elapsed.as_millis() as u64),
            source: RelaySource::AutoDetected,
        })
}

fn still_fresh(expires_in_seconds: u64, age: Duration) -> bool {
    let lifetime = Duration::from_secs(expires_in_seconds);
    age + (lifetime / 2).min(MAX_REFRESH_MARGIN) < lifetime
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grant_is_reused_until_an_hour_before_it_expires() {
        let week = 604_800;
        assert!(still_fresh(week, Duration::from_secs(60)));
        assert!(still_fresh(week, Duration::from_secs(week - 3601)));
        assert!(!still_fresh(week, Duration::from_secs(week - 3600)));
        assert!(still_fresh(600, Duration::from_secs(200)));
        assert!(!still_fresh(600, Duration::from_secs(300)));
        assert!(!still_fresh(0, Duration::ZERO));
    }

    #[tokio::test]
    async fn binding_counts_as_blocked_only_when_a_free_connection_passes() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let remote = listener.local_addr().unwrap();
        let limit = Duration::from_secs(2);
        assert_eq!(
            probe_binding("127.0.0.1", remote.port(), limit).await,
            Some(false)
        );
        // An address this computer does not have: the bind is refused.
        let foreign = "192.0.2.1".parse().unwrap();
        assert!(!connects_from(foreign, remote, limit).await);
        drop(listener);
        assert_eq!(probe_binding("127.0.0.1", remote.port(), limit).await, None);
    }

    #[tokio::test]
    async fn the_network_address_is_the_one_the_route_starts_from() {
        let own = network_address_towards("127.0.0.1:443".parse().unwrap()).await;
        assert_eq!(own, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        // Documentation range: never this computer. `None` on a machine without a network.
        if let Some(own) = network_address_towards("192.0.2.1:443".parse().unwrap()).await {
            assert!(!own.is_loopback() && !own.is_unspecified());
        }
    }

    /// Who connects to a relay on this computer, as WebRTC does it.
    #[cfg(target_os = "linux")]
    async fn relay_callers(unbound_ports: bool) -> Vec<IpAddr> {
        use libwebrtc::peer_connection::OfferOptions;
        use libwebrtc::peer_connection_factory::RtcConfiguration;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut configuration = RtcConfiguration::default();
        configuration.ice_servers = vec![IceServer {
            urls: vec![format!("turn:127.0.0.1:{port}?transport=tcp")],
            username: "user".into(),
            password: "password".into(),
        }];
        configuration.unbound_ports = unbound_ports;
        let factory = crate::devices::shared_factory();
        let peer = factory.create_peer_connection(configuration).unwrap();
        let options = OfferOptions {
            offer_to_receive_audio: true,
            ..Default::default()
        };
        let offer = peer.create_offer(options).await.unwrap();
        peer.set_local_description(offer).await.unwrap();
        let mut callers = Vec::new();
        let accept = async {
            while let Ok((_, caller)) = listener.accept().await {
                callers.push(caller.ip());
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), accept).await;
        peer.close();
        callers
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn unbound_ports_reach_a_relay_beside_the_bound_ones() {
        let loopback = |ip: &IpAddr| ip.is_loopback();
        let bound = relay_callers(false).await;
        if bound.is_empty() || bound.iter().any(loopback) {
            eprintln!("skipped: no network card");
            return;
        }
        let both = relay_callers(true).await;
        assert!(both.iter().any(loopback), "unbound: {both:?}");
        assert!(!both.iter().all(loopback), "still bound too: {both:?}");
    }

    #[test]
    fn debug_never_shows_secrets() {
        let credentials = RelayCredentials {
            realm: "rtcmedia".into(),
            username: "user-secret".into(),
            password: "pass-secret".into(),
        };
        let text = format!("{credentials:?}");
        assert!(text.contains("rtcmedia") && !text.contains("secret"));
    }

    #[test]
    fn ice_server_lists_udp_tcp_and_tls() {
        let grant = RelayGrant {
            credentials: RelayCredentials {
                realm: String::new(),
                username: "u".into(),
                password: "p".into(),
            },
            expires_in_seconds: 604800,
            tunnel: None,
        };
        let server = grant.ice_server(DEFAULT_RELAY_HOST);
        assert_eq!(server.urls.len(), 3);
        assert!(server.urls[2].starts_with("turns:"));
    }

    #[test]
    fn override_selection_respects_env_and_explicit_host() {
        assert_eq!(override_selection(DEFAULT_RELAY_HOST, None), None);
        assert_eq!(override_selection("", Some("   ")), None);
        assert_eq!(override_selection("   ", None), None);

        let from_env =
            override_selection(DEFAULT_RELAY_HOST, Some("  custom.relay.example  ")).unwrap();
        assert_eq!(from_env.host, "custom.relay.example");
        assert_eq!(from_env.source, RelaySource::Environment);

        let configured =
            override_selection("  explicit.relay.example  ", Some("custom.relay.example")).unwrap();
        assert_eq!(configured.host, "explicit.relay.example");
        assert_eq!(configured.source, RelaySource::Configured);
    }

    #[test]
    fn describe_formats_every_source_without_mislabeling() {
        let cases = [
            (RelaySource::AutoDetected, Some(24), "h (24 ms, auto)"),
            (RelaySource::AutoDetected, None, "h (auto)"),
            (RelaySource::Cached, Some(18), "h (18 ms, cached)"),
            (RelaySource::Cached, None, "h (cached)"),
            (RelaySource::Environment, None, "h (env TEAMS_RELAY_HOST)"),
            (RelaySource::Configured, None, "h (configured)"),
            (RelaySource::Fallback, Some(99), "h (99 ms, fallback)"),
            (RelaySource::Fallback, None, "h (fallback)"),
        ];
        for (source, rtt_ms, expected) in cases {
            let selection = RelaySelection {
                host: "h".into(),
                rtt_ms,
                source,
            };
            assert_eq!(selection.describe(), expected);
        }
    }

    #[test]
    fn select_fastest_picks_lowest_rtt_and_preserves_order_on_ties() {
        let results = vec![
            (
                0,
                "gateway-world".to_owned(),
                Some(Duration::from_millis(25)),
            ),
            (1, "worldaz".to_owned(), Some(Duration::from_millis(25))),
            (2, "gateway-eu".to_owned(), Some(Duration::from_millis(190))),
            (3, "gateway-us".to_owned(), None),
        ];
        let picked = select_fastest(&results).unwrap();
        assert_eq!(picked.host, "gateway-world");
        assert_eq!(picked.rtt_ms, Some(25));
        assert_eq!(picked.source, RelaySource::AutoDetected);

        let asia_faster = vec![
            (
                0,
                "gateway-world".to_owned(),
                Some(Duration::from_millis(60)),
            ),
            (1, "worldaz".to_owned(), Some(Duration::from_millis(22))),
        ];
        assert_eq!(select_fastest(&asia_faster).unwrap().host, "worldaz");
        assert_eq!(select_fastest(&[(0, "down".to_owned(), None)]), None);
    }

    #[tokio::test]
    async fn probe_candidates_picks_reachable_local_listener() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let picked = probe_candidates(
            &["127.0.0.1"],
            port,
            Duration::from_millis(500),
            Duration::from_millis(50),
        )
        .await;
        assert_eq!(picked.host, "127.0.0.1");
        assert_eq!(picked.source, RelaySource::AutoDetected);
        assert!(picked.rtt_ms.is_some());
    }

    #[tokio::test]
    async fn resolve_host_with_caches_expires_and_falls_back() {
        let cache = RelayCache::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let first = cache
            .resolve_host_with(
                DEFAULT_RELAY_HOST,
                None,
                &["127.0.0.1"],
                port,
                Duration::from_millis(400),
                Duration::from_millis(40),
                Duration::from_secs(60),
            )
            .await;
        assert_eq!(first.source, RelaySource::AutoDetected);
        assert_eq!(first.host, "127.0.0.1");

        let second = cache
            .resolve_host_with(
                DEFAULT_RELAY_HOST,
                None,
                &[],
                port,
                Duration::from_millis(400),
                Duration::from_millis(40),
                Duration::from_secs(60),
            )
            .await;
        assert_eq!(second.source, RelaySource::Cached);
        assert_eq!(second.host, "127.0.0.1");

        // Zero TTL forces re-probing; an empty candidate list falls back without poisoning cache.
        let fallback = cache
            .resolve_host_with(
                DEFAULT_RELAY_HOST,
                None,
                &[],
                port,
                Duration::from_millis(50),
                Duration::from_millis(10),
                Duration::ZERO,
            )
            .await;
        assert_eq!(fallback.source, RelaySource::Fallback);
        assert_eq!(fallback.host, DEFAULT_RELAY_HOST);
        assert_eq!(fallback.rtt_ms, None);
    }
}
