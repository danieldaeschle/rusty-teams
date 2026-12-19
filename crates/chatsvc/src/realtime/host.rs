use session::{IC3, Scope, Session};

use super::RealtimeConfig;

pub const DEFAULT_TROUTER_HOST: &str = "go-eu.trouter.teams.microsoft.com";
/// Live-captured Teams Free bootstrap host (2026-12-03).
pub const PERSONAL_TROUTER_HOST: &str = "go.trouter.teams.microsoft.com";
const TROUTER_DOMAINS: [&str; 2] = [
    ".trouter.teams.microsoft.com",
    ".trouter.teams.microsoft.us",
];

/// The bearer is sent to this host, so only Microsoft Trouter names pass.
pub fn is_trouter_host(host: &str) -> bool {
    TROUTER_DOMAINS
        .iter()
        .any(|domain| host.len() > domain.len() && host.ends_with(domain))
        && host.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.' || byte == b'-'
        })
        && !host.starts_with('.')
        && !host.contains("..")
}

pub(super) fn ic3_scope() -> Scope {
    Scope::new(IC3, "Teams.AccessAsUser.All")
}

pub(super) async fn resolve(session: &Session, config: &RealtimeConfig) -> String {
    if let Some(host) = config.host.as_deref().filter(|host| is_trouter_host(host)) {
        return host.to_owned();
    }
    if config.discover_host
        && let Some(host) = crate::endpoints::resolve(session).await.trouter_host
    {
        return host;
    }
    if is_trouter_host(&config.default_host) {
        config.default_host.clone()
    } else {
        DEFAULT_TROUTER_HOST.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_trouter_hosts() {
        assert!(is_trouter_host("go-eu.trouter.teams.microsoft.com"));
        assert!(is_trouter_host("go-eu2.trouter.teams.microsoft.com"));
        assert!(is_trouter_host("go-gcc.trouter.teams.microsoft.com"));
        assert!(is_trouter_host("go.trouter.teams.microsoft.us"));
    }

    #[test]
    fn rejects_foreign_hosts() {
        for host in [
            "trouter.teams.microsoft.com",
            "trouter.teams.microsoft.us",
            ".trouter.teams.microsoft.com",
            "evil.com",
            "go-eu.trouter.teams.microsoft.com.evil.com",
            "go-eu.trouter.teams.microsoft.com:8443",
            "a@go-eu.trouter.teams.microsoft.com",
            "x/..trouter.teams.microsoft.com",
            "Go-EU.trouter.teams.microsoft.com",
            "",
        ] {
            assert!(!is_trouter_host(host), "{host}");
        }
    }
}
