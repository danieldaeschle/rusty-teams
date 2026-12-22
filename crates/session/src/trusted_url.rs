use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostRule {
    Exact(&'static str),
    Domain(&'static str),
}

impl HostRule {
    fn allows(self, host: &str) -> bool {
        match self {
            HostRule::Exact(name) => host == name,
            HostRule::Domain(domain) => {
                host == domain
                    || host
                        .strip_suffix(domain)
                        .is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with('.'))
            }
        }
    }
}

pub const MICROSOFT_HOSTS: [HostRule; 17] = [
    HostRule::Domain("microsoft.com"),
    HostRule::Domain("microsoft.us"),
    HostRule::Domain("cloud.microsoft"),
    HostRule::Domain("microsoft365.com"),
    HostRule::Domain("microsoftonline.com"),
    HostRule::Domain("microsoftonline.us"),
    HostRule::Domain("office.com"),
    HostRule::Domain("office.net"),
    HostRule::Domain("office365.com"),
    HostRule::Domain("office365.us"),
    HostRule::Domain("skype.com"),
    HostRule::Domain("skype.us"),
    HostRule::Domain("sharepoint.com"),
    HostRule::Domain("sharepoint.us"),
    HostRule::Domain("onedrive.com"),
    HostRule::Domain("live.com"),
    HostRule::Domain("mcas.ms"),
];

/// The parsed URL when `raw` is plain HTTPS to a host one of `rules` allows: no user info, no explicit port.
/// Callers send the returned URL, never `raw`, so the host that was checked is the host that is contacted.
pub fn trusted_https_url(raw: &str, rules: &[HostRule]) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let host = url.host_str()?;
    let plain = url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none();
    (plain && rules.iter().any(|rule| rule.allows(host))).then_some(url)
}

pub fn is_trusted_https_url(raw: &str, rules: &[HostRule]) -> bool {
    trusted_https_url(raw, rules).is_some()
}

/// Graph's async driveItem copy returns a service-issued monitor URL. Poll it anonymously;
/// keep this allowlist separate from the hosts permitted to carry credentials.
pub fn copy_monitor_url(raw: &str) -> Option<Url> {
    const COPY_MONITOR_HOSTS: [HostRule; 4] = [
        HostRule::Domain("sharepoint.com"),
        HostRule::Domain("onedrive.com"),
        HostRule::Domain("microsoft.com"),
        HostRule::Domain("1drv.com"),
    ];
    trusted_https_url(raw, &COPY_MONITOR_HOSTS)
}

pub fn may_carry_credentials(raw: &str) -> bool {
    is_trusted_https_url(raw, &MICROSOFT_HOSTS) || is_websocket_to(raw, &MICROSOFT_HOSTS)
}

/// Hosts that serve chatsvc and its regional redirects. Tenant-controlled Microsoft domains
/// (sharepoint.com, live.com, onedrive.com) are not in this family.
const CHATSVC_HOSTS: [HostRule; 9] = [
    HostRule::Exact("teams.cloud.microsoft"),
    HostRule::Exact("teams.cloud.microsoft.mcas.ms"),
    HostRule::Exact("teams.microsoft.com"),
    HostRule::Exact("teams.microsoft.com.mcas.ms"),
    HostRule::Exact("gov.teams.microsoft.us"),
    HostRule::Exact("dod.teams.microsoft.us"),
    HostRule::Exact("teams.live.com"),
    HostRule::Domain("ng.msg.teams.microsoft.com"),
    HostRule::Domain("ng.msg.teams.microsoft.us"),
];

/// A redirect may keep the bearer token and credential headers only on the same origin or
/// when it stays in the chatsvc host family.
pub fn redirect_may_carry_credentials(raw: &str) -> bool {
    is_trusted_https_url(raw, &CHATSVC_HOSTS) || is_trusted_https_url(raw, &PRESENCE_HOSTS)
}

/// presence sends a account to its region host (noam.presence.teams.microsoft.com) with a 301,
/// without the token that gave 401 and a reload of the teams page every time
/// The same five clouds as DIRECT_DOMAINS in chatsvc presence/base.rs, gcc and .us included
const PRESENCE_HOSTS: [HostRule; 5] = [
    HostRule::Domain("presence.teams.microsoft.com"),
    HostRule::Domain("presence.gcc.teams.microsoft.com"),
    HostRule::Domain("presence.teams.microsoft.us"),
    HostRule::Domain("presence.gov.teams.microsoft.us"),
    HostRule::Domain("presence.dod.teams.microsoft.us"),
];

/// The presence service or one of its region hosts.
pub fn is_presence_host(raw: &str) -> bool {
    is_trusted_https_url(raw, &PRESENCE_HOSTS)
}

fn is_websocket_to(raw: &str, rules: &[HostRule]) -> bool {
    Url::parse(raw).ok().is_some_and(|url| {
        url.scheme() == "wss"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url
                .host_str()
                .is_some_and(|host| rules.iter().any(|rule| rule.allows(host)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const AMS: [HostRule; 1] = [HostRule::Domain("asm.skype.com")];

    #[test]
    fn plain_https_to_an_allowed_host_passes() {
        let url = trusted_https_url("https://eu-api.asm.skype.com/v1/objects/a", &AMS).unwrap();
        assert_eq!(url.host_str(), Some("eu-api.asm.skype.com"));
        assert!(is_trusted_https_url("https://asm.skype.com/x", &AMS));
        assert!(is_trusted_https_url("https://EU.ASM.Skype.com/x", &AMS));
    }

    #[test]
    fn separator_tricks_do_not_pass() {
        for raw in [
            "https://evil.example\\.asm.skype.com/v1/objects/a",
            "https://evil.example#.asm.skype.com/v1/objects/a",
            "https://evil.example?.asm.skype.com/v1/objects/a",
            "https://evil.example/.asm.skype.com/v1/objects/a",
            "https://a.asm.skype.com:x@evil.example/",
            "https://a.asm.skype.com@evil.example/",
            "https://user@a.asm.skype.com/",
            "https://a.asm.skype.com:8443/",
            "https://evilasm.skype.com/",
            "https://asm.skype.com.evil.example/",
            "https://.asm.skype.com/",
            "http://a.asm.skype.com/",
            "//a.asm.skype.com/",
            "javascript:alert(1)//a.asm.skype.com",
            "not a url",
        ] {
            assert!(!is_trusted_https_url(raw, &AMS), "{raw}");
        }
    }

    #[test]
    fn the_checked_host_is_the_host_that_gets_contacted() {
        let url = trusted_https_url("https://a.asm.skype.com/x?y#z", &AMS).unwrap();
        assert_eq!(url.as_str(), "https://a.asm.skype.com/x?y#z");
    }

    #[test]
    fn exact_rules_match_only_that_host() {
        let rules = [HostRule::Exact("teams.microsoft.com")];
        assert!(is_trusted_https_url(
            "https://teams.microsoft.com/x",
            &rules
        ));
        assert!(!is_trusted_https_url(
            "https://a.teams.microsoft.com/x",
            &rules
        ));
    }

    #[test]
    fn redirects_keep_credentials_only_on_the_chatsvc_host_family() {
        for allowed in [
            "https://teams.cloud.microsoft/api/chatsvc/amer/v1/x",
            "https://teams.microsoft.com/api/chatsvc/x",
            "https://emea.ng.msg.teams.microsoft.com/v1/x",
            "https://teams.live.com/api/chatsvc/consumer/v1/x",
            "https://teams.cloud.microsoft.mcas.ms/api/chatsvc/x",
            "https://teams.microsoft.com.mcas.ms/api/chatsvc/x",
            "https://gov.teams.microsoft.us/api/chatsvc/usgov/v1/x",
            "https://dod.teams.microsoft.us/api/chatsvc/dod/v1/x",
            "https://gcc.ng.msg.teams.microsoft.com/v1/x",
            "https://amer.ng.msg.teams.microsoft.us/v1/x",
        ] {
            assert!(redirect_may_carry_credentials(allowed), "{allowed}");
        }
        for refused in [
            "https://contoso.sharepoint.com/x",
            "https://evil.live.com/x",
            "https://contoso.onedrive.com/x",
            "https://teams.cloud.microsoft.evil.example/x",
            "http://teams.cloud.microsoft/x",
            "https://graph.microsoft.com/v1.0/me",
        ] {
            assert!(!redirect_may_carry_credentials(refused), "{refused}");
        }
    }

    #[test]
    fn copy_monitor_requires_an_allowed_https_host() {
        for raw in [
            "https://contoso.sharepoint.com/_api/v2.0/monitor/demo",
            "https://api.onedrive.com/monitor/demo",
            "https://graph.microsoft.com/v1.0/monitor/demo",
            "https://example.1drv.com/monitor/demo",
        ] {
            assert_eq!(copy_monitor_url(raw).unwrap().as_str(), raw);
        }
        for raw in [
            "https://sharepoint.com.evil.example/monitor/demo",
            "https://evilsharepoint.com/monitor/demo",
            "https://user@contoso.sharepoint.com/monitor/demo",
            "https://contoso.sharepoint.com:8443/monitor/demo",
            "http://contoso.sharepoint.com/monitor/demo",
            "https://teams.cloud.microsoft/monitor/demo",
            "https://evil.example/monitor/demo",
        ] {
            assert!(copy_monitor_url(raw).is_none(), "{raw}");
        }
    }

    #[test]
    fn credentials_go_only_to_microsoft_hosts() {
        assert!(may_carry_credentials("https://graph.microsoft.com/v1.0/me"));
        assert!(may_carry_credentials(
            "https://teams.cloud.microsoft/api/mt/emea/beta/users"
        ));
        assert!(may_carry_credentials("https://contoso.sharepoint.com/x"));
        assert!(may_carry_credentials(
            "wss://go.trouter.teams.microsoft.com/v4"
        ));
        assert!(may_carry_credentials(
            "https://teams.cloud.microsoft.mcas.ms/api/mt/emea/beta/users"
        ));
        assert!(may_carry_credentials(
            "https://gov.teams.microsoft.us/api/mt/usgov/beta/users"
        ));
        assert!(may_carry_credentials(
            "https://presence.teams.microsoft.us/v1/me/endpoints/"
        ));
        assert!(may_carry_credentials(
            "wss://go.trouter.teams.microsoft.us/v4"
        ));
        assert!(!may_carry_credentials("https://evil.com\\.microsoft.com/"));
        assert!(!may_carry_credentials("https://microsoft.com.evil.com/"));
        assert!(!may_carry_credentials("https://evil.com/"));
        assert!(!may_carry_credentials("http://graph.microsoft.com/v1.0/me"));
        assert!(!may_carry_credentials("wss://evil.com/"));
    }
}
