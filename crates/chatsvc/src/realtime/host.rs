use session::{IC3, Scope, Session};

use super::RealtimeConfig;

pub const DEFAULT_TROUTER_HOST: &str = "go-eu.trouter.teams.microsoft.com";
/// Live-captured Teams Free bootstrap host (2026-12-03).
pub const PERSONAL_TROUTER_HOST: &str = "go.trouter.teams.microsoft.com";
const WORK_TROUTER_DOMAINS: [&str; 2] = [
    ".trouter.teams.microsoft.com",
    ".trouter.teams.microsoft.us",
];
const PERSONAL_TROUTER_DOMAINS: [&str; 3] = [
    ".trouter.teams.microsoft.com",
    ".trouter.teams.microsoft.us",
    ".trouter.skype.com",
];

fn matches_trouter_domains(host: &str, domains: &[&str]) -> bool {
    domains
        .iter()
        .any(|domain| host.len() > domain.len() && host.ends_with(domain))
        && host.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.' || byte == b'-'
        })
        && !host.starts_with('.')
        && !host.contains("..")
}

/// The work IC3 bearer is sent to this host, so only Teams Microsoft Trouter names pass.
pub fn is_trouter_host(host: &str) -> bool {
    matches_trouter_domains(host, &WORK_TROUTER_DOMAINS)
}

/// Consumer Teams Free accepts Microsoft Trouter and `.trouter.skype.com` hosts.
pub fn is_personal_trouter_host(host: &str) -> bool {
    matches_trouter_domains(host, &PERSONAL_TROUTER_DOMAINS)
}

pub(super) fn is_trouter_host_for(host: &str, personal: bool) -> bool {
    if personal {
        is_personal_trouter_host(host)
    } else {
        is_trouter_host(host)
    }
}

pub(super) fn ic3_scope() -> Scope {
    Scope::new(IC3, "Teams.AccessAsUser.All")
}

pub(super) async fn resolve(session: &Session, config: &RealtimeConfig) -> (String, String) {
    let personal = config.app == session::App::Personal;
    let mut registrar = crate::endpoints::ServiceEndpoints::default().registrar;
    if let Some(host) = config
        .host
        .as_deref()
        .filter(|host| is_trouter_host_for(host, personal))
    {
        if config.discover_host {
            registrar = crate::endpoints::resolve(session).await.registrar;
        }
        return (host.to_owned(), registrar);
    }
    if config.discover_host {
        let endpoints = crate::endpoints::resolve(session).await;
        registrar = endpoints.registrar;
        log::info!(
            "realtime: trouter host {}, registrar host {}",
            endpoints
                .trouter_host
                .as_deref()
                .unwrap_or(config.default_host.as_str()),
            crate::endpoints::registrar_host(&registrar)
        );
        if let Some(host) = endpoints.trouter_host {
            return (host, registrar);
        }
    }
    let fallback = if is_trouter_host_for(&config.default_host, personal) {
        config.default_host.clone()
    } else {
        DEFAULT_TROUTER_HOST.to_owned()
    };
    (fallback, registrar)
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
        assert!(!is_trouter_host("go.trouter.skype.com"));
        assert!(is_personal_trouter_host("go.trouter.skype.com"));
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
