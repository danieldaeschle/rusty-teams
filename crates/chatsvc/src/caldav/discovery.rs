use reqwest::Url;

use crate::error::{Error, Result};

use super::client::CalDavClient;
use super::xml::{parse_multistatus, propfind_body};

#[derive(Debug, Clone)]
pub struct DiscoverResult {
    pub principal: String,
    pub home_set: String,
    pub user_addresses: Vec<String>,
    pub schedule_outbox: Option<String>,
}

pub async fn discover(client: &CalDavClient, start_url: &str) -> Result<DiscoverResult> {
    let well_known = join_well_known(start_url)?;
    let principal_href = match current_user_principal(client, &well_known).await {
        Ok(href) => href,
        Err(_) => current_user_principal(client, start_url).await?,
    };
    let principal = resolve_url(start_url, &principal_href)?;
    let home_href = calendar_home_set(client, &principal).await?;
    let home_set = resolve_url(&principal, &home_href)?;
    let (user_addresses, schedule_outbox) = user_scheduling(client, &principal).await?;
    Ok(DiscoverResult {
        principal,
        home_set,
        user_addresses,
        schedule_outbox,
    })
}

fn join_well_known(url: &str) -> Result<String> {
    let parsed = Url::parse(url).map_err(|e| Error::UnexpectedAnswer(e.to_string()))?;
    let mut base = parsed.clone();
    base.set_path("/.well-known/caldav");
    base.set_query(None);
    base.set_fragment(None);
    Ok(base.to_string())
}

async fn current_user_principal(client: &CalDavClient, url: &str) -> Result<String> {
    let body = propfind_body(&["<d:current-user-principal/>"]);
    let xml = client.propfind(url, "0", &body).await?;
    parse_multistatus(&xml)
        .into_iter()
        .find_map(|r| r.current_user_principal)
        .ok_or_else(|| Error::UnexpectedAnswer("CalDAV current-user-principal missing".into()))
}

async fn calendar_home_set(client: &CalDavClient, principal: &str) -> Result<String> {
    let body = propfind_body(&["<c:calendar-home-set/>"]);
    let xml = client.propfind(principal, "0", &body).await?;
    parse_multistatus(&xml)
        .into_iter()
        .find_map(|r| r.calendar_home_set)
        .ok_or_else(|| Error::UnexpectedAnswer("CalDAV calendar-home-set missing".into()))
}

async fn user_scheduling(
    client: &CalDavClient,
    principal: &str,
) -> Result<(Vec<String>, Option<String>)> {
    let body = propfind_body(&["<c:calendar-user-address-set/>", "<c:schedule-outbox-URL/>"]);
    let xml = client.propfind(principal, "0", &body).await?;
    let mut addresses = Vec::new();
    let mut outbox = None;
    for response in parse_multistatus(&xml) {
        addresses.extend(response.calendar_user_addresses);
        if outbox.is_none() {
            outbox = response.schedule_outbox;
        }
    }
    Ok((addresses, outbox))
}

/// Resolves a server's `<d:href>`. The client sends the password to the result, so it stays on the
/// base's site: the same host, or one of its parent domain (iCloud moves `caldav.icloud.com` to
/// `p52-caldav.icloud.com`), and never from https to http.
pub fn resolve_url(base: &str, href: &str) -> Result<String> {
    let base = Url::parse(base).map_err(|e| Error::UnexpectedAnswer(e.to_string()))?;
    let resolved = base
        .join(href)
        .map_err(|e| Error::UnexpectedAnswer(e.to_string()))?;
    if !same_site(&base, &resolved) {
        return Err(Error::UnexpectedAnswer(format!(
            "CalDAV refused a link to another site: {}",
            resolved.host_str().unwrap_or_default()
        )));
    }
    reject_https_downgrade(base.as_str(), resolved.as_str())?;
    Ok(resolved.to_string())
}

fn same_site(base: &Url, resolved: &Url) -> bool {
    if !matches!(resolved.scheme(), "http" | "https") {
        return false;
    }
    let (Some(base_host), Some(host)) = (base.host_str(), resolved.host_str()) else {
        return false;
    };
    if host == base_host {
        return resolved.port_or_known_default() == base.port_or_known_default()
            || resolved.scheme() != base.scheme();
    }
    // Without a public suffix list a parent such as `co.uk` must not count as a site: its first
    // label has to be longer than any second-level suffix (co, com, org, ac, gov).
    let site = match base_host.split_once('.') {
        Some((_, parent))
            if parent
                .split_once('.')
                .is_some_and(|(label, _)| label.len() > 3) =>
        {
            parent
        }
        _ => base_host,
    };
    resolved.port().is_none() && host.ends_with(&format!(".{site}"))
}

pub fn reject_https_downgrade(from: &str, to: &str) -> Result<()> {
    if from.starts_with("https://") && to.starts_with("http://") {
        return Err(Error::UnexpectedAnswer(
            "CalDAV refused HTTPS to HTTP redirect (credentials would be sent in cleartext)".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod resolve_tests {
    use super::resolve_url;

    #[test]
    fn hrefs_stay_on_the_servers_site() {
        let base = "https://caldav.icloud.com/dav/";
        assert_eq!(
            resolve_url(base, "/123/principal/").unwrap(),
            "https://caldav.icloud.com/123/principal/"
        );
        assert_eq!(
            resolve_url(base, "https://p52-caldav.icloud.com/123/calendars/").unwrap(),
            "https://p52-caldav.icloud.com/123/calendars/"
        );
        for foreign in [
            "http://other.example/steal",
            "//other.example/steal",
            "https://other.example/steal",
            "http://caldav.icloud.com/dav/",
            "https://caldav.icloud.com:8443/dav/",
            "file:///etc/passwd",
        ] {
            assert!(resolve_url(base, foreign).is_err(), "{foreign}");
        }
        assert!(resolve_url("https://dav.example.co.uk/", "https://evil.co.uk/").is_err());
    }
}
