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

pub(crate) fn is_microsoft_host(host: &str) -> bool {
    MICROSOFT_HOSTS.iter().any(|rule| rule.allows(host))
}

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

fn library_sharepoint_url(raw: &str) -> Option<Url> {
    if raw.len() > 16 * 1024
        || raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
        || !raw.starts_with("https://")
    {
        return None;
    }
    let rules = [
        HostRule::Domain("sharepoint.com"),
        HostRule::Domain("sharepoint.us"),
    ];
    let url = trusted_https_url(raw, &rules)?;
    let host = url.host_str()?;
    // The URL parser normalizes the default HTTPS port. Validate the literal
    // authority as well, so explicit ports, escaped hosts and userinfo fail.
    let authority = raw
        .strip_prefix("https://")?
        .split(['/', '?', '#'])
        .next()?;
    if !authority.eq_ignore_ascii_case(host) || url.fragment().is_some() {
        return None;
    }
    let tenant = host
        .strip_suffix(".sharepoint.com")
        .or_else(|| host.strip_suffix(".sharepoint.us"))?;
    if tenant.is_empty()
        || tenant.starts_with('-')
        || tenant.ends_with('-')
        || !tenant
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    {
        return None;
    }
    Some(url)
}

/// Original file web URL for a user-initiated browser fallback. This does
/// not resolve sharing links, send credentials or open a URL itself.
pub fn library_sharepoint_browser_url(raw: &str) -> Option<String> {
    let url = library_sharepoint_url(raw)?;
    (url.path() != "/").then(|| url.into())
}

fn safe_library_site_segment(raw: &str) -> bool {
    let source = raw.as_bytes();
    let mut decoded = Vec::with_capacity(source.len());
    let mut i = 0;
    while i < source.len() {
        if source[i] == b'%' {
            let Some(pair) = source.get(i + 1..i + 3) else {
                return false;
            };
            if !pair.iter().all(u8::is_ascii_hexdigit) {
                return false;
            }
            let Some(value) = std::str::from_utf8(pair)
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            else {
                return false;
            };
            decoded.push(value);
            i += 3;
        } else {
            decoded.push(source[i]);
            i += 1;
        }
    }
    std::str::from_utf8(&decoded).ok().is_some_and(|site| {
        !site.is_empty()
            && !matches!(site, "." | "..")
            && !site.chars().any(|c| {
                c.is_control() || c.is_whitespace() || matches!(c, '/' | '\\' | '%' | '?' | '#')
            })
    })
}

/// Accept a short-lived URL returned by Graph for the freshly observed file
/// only on the exact same SharePoint origin as its own fresh webUrl. This
/// is an anonymous GET target, never a destination for a Graph bearer.
pub(crate) fn same_library_download_url(web_url: &str, download_url: &str) -> Option<Url> {
    let source = library_sharepoint_url(web_url)?;
    let target = library_sharepoint_url(download_url)?;
    let path = target.path();
    let raw_path = download_url
        .strip_prefix("https://")?
        .split_once('/')?
        .1
        .split('?')
        .next()?;
    if path.strip_prefix('/')? != raw_path {
        return None;
    }
    let download_endpoint = path == "/_layouts/15/download.aspx"
        || path
            .strip_suffix("/_layouts/15/download.aspx")
            .is_some_and(|root| {
                ["/sites/", "/teams/"].into_iter().any(|prefix| {
                    root.strip_prefix(prefix)
                        .is_some_and(safe_library_site_segment)
                })
            });
    // Keep signed query bytes opaque, but reject malformed percent escapes,
    // percent-encoded control characters and any parser normalization.
    let raw_query = download_url.split_once('?')?.1;
    let query = target.query()?;
    if raw_query != query || query.is_empty() {
        return None;
    }
    let bytes = query.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let pair = bytes.get(i + 1..i + 3)?;
            if !pair.iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let decoded = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
            if decoded.is_ascii_control() {
                return None;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    (source.origin() == target.origin() && download_endpoint).then_some(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AMS: [HostRule; 1] = [HostRule::Domain("asm.skype.com")];

    #[test]
    fn library_download_requires_same_literal_sharepoint_origin() {
        let web = "https://contoso.sharepoint.com/sites/demo/Shared%20Documents/file.txt";
        let signed = "https://contoso.sharepoint.com/sites/demo/_layouts/15/download.aspx?token=opaque%2Babc&x=1";
        let checked = same_library_download_url(web, signed).unwrap();
        assert_eq!(checked.as_str(), signed);
        for bad in [
            "http://contoso.sharepoint.com/_layouts/15/download.aspx?x=1",
            "https://other.sharepoint.com/_layouts/15/download.aspx?x=1",
            "https://contoso.sharepoint.com.evil.invalid/_layouts/15/download.aspx?x=1",
            "https://contoso.sharepoint.com:443/_layouts/15/download.aspx?x=1",
            "https://contoso.sharepoint.com:8443/_layouts/15/download.aspx?x=1",
            "https://user@contoso.sharepoint.com/_layouts/15/download.aspx?x=1",
            "https://contoso.sharepoint.com@evil.invalid/_layouts/15/download.aspx?x=1",
            "https://contoso.sharepoint.com/_layouts/15/download.aspx?x=1#fragment",
            "https://contoso.sharepoint.com\\evil.invalid/_layouts/15/download.aspx?x=1",
            "https://%63ontoso.sharepoint.com/_layouts/15/download.aspx?x=1",
            "https://contoso.sharepoint.com/_layouts/15/download.aspx?raw space",
            "https://graph.microsoft.com/v1.0/me",
            "https://contoso.sharepoint.com/sites/demo/_layouts/15/download.aspx",
            "https://contoso.sharepoint.com/sites/demo/other.aspx?x=1",
            "https://contoso.sharepoint.com/sites/demo%2Fother/_layouts/15/download.aspx?x=1",
            "https://contoso.sharepoint.com/sites/demo%252Fother/_layouts/15/download.aspx?x=1",
            "https://contoso.sharepoint.com/sites/demo%00/_layouts/15/download.aspx?x=1",
            "https://contoso.sharepoint.com/sites/demo%zz/_layouts/15/download.aspx?x=1",
            "https://contoso.sharepoint.com/sites/../_layouts/15/download.aspx?x=1",
            "https://contoso.sharepoint.com/_layouts/15/download.aspx?token=%00",
            "https://contoso.sharepoint.com/_layouts/15/download.aspx?token=%0a",
            "https://contoso.sharepoint.com/_layouts/15/download.aspx?token=%xy",
            "https://contoso.sharepoint.com/_layouts/15/download.aspx?token=%2",
        ] {
            assert!(same_library_download_url(web, bad).is_none());
        }
        assert!(same_library_download_url("https://sharepoint.com/x", signed).is_none());
        assert!(same_library_download_url("https://evil.invalid/x", signed).is_none());
        assert!(
            same_library_download_url("https://contoso.sharepoint.com:443/x", signed).is_none()
        );
    }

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
