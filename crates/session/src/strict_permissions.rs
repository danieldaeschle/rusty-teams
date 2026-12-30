//! Caller-visible sharing permission metadata. Raw permission
//! payloads may contain bearer-like sharing URLs; the projection never
//! exposes a permission ID, link URL, shareId, invitation or raw JSON/error.

use std::{collections::HashSet, sync::atomic::AtomicBool, time::Duration};

use reqwest::header::{ACCEPT, ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH};
use serde_json::Value;
use tokio::time::{Instant, timeout_at};
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::{Session, scope::GRAPH, strict_content};

mod sharepoint_provenance;
pub use sharepoint_provenance::{
    PermissionChange, PermissionMutationProof, PermissionMutationRefusal, PermissionMutationResult,
};

const ITEM_SELECT: &str =
    "id,name,file,folder,package,remoteItem,root,deleted,parentReference,eTag,webUrl,sharepointIds";
const PERMISSION_SELECT: &str = "id,roles,grantedToV2,grantedToIdentitiesV2,grantedTo,grantedToIdentities,link,inheritedFrom,invitation";
const MAX_RESPONSE: usize = 1024 * 1024;
const MAX_PAGES: usize = 10;
const MAX_PERMISSIONS: usize = 500;
const MAX_PRINCIPALS: usize = 500;
const MAX_LINK_BYTES: usize = 8192;
const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessOverviewError {
    Unsupported,
    Stopped,
    Changed,
    Unauthorized,
    Denied,
    InvalidResponse,
    Limit,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessRole {
    Read,
    Write,
    Owner,
    Unknown,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessPrincipalKind {
    Person,
    Group,
    Application,
    Unknown,
}
#[derive(Clone, Eq, PartialEq)]
pub struct AccessPrincipal {
    pub kind: AccessPrincipalKind,
    pub display_name: Option<String>,
}

impl std::fmt::Debug for AccessPrincipal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AccessPrincipal")
            .field("kind", &self.kind)
            .field(
                "display_name",
                &self.display_name.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessLinkScope {
    Anyone,
    Organization,
    SpecificPeople,
    ExistingAccess,
    Unknown,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessLinkType {
    View,
    Edit,
    Embed,
    Unknown,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccessLink {
    pub scope: AccessLinkScope,
    pub kind: AccessLinkType,
    pub prevents_download: Option<bool>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessOrigin {
    Inherited,
    Unknown,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccessPermission {
    pub roles: Vec<AccessRole>,
    pub principals: Vec<AccessPrincipal>,
    pub link: Option<AccessLink>,
    pub origin: AccessOrigin,
    pub mutation: Option<PermissionMutationProof>,
}

/// A caller-visible list, never a complete effective ACL. Graph may return
/// only the permissions applicable to a non-owner; inheritedFrom is not
/// returned for SharePoint and OneDrive for Business. An empty list does not
/// mean nobody has access.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryAccessOverview {
    pub permissions: Vec<AccessPermission>,
}

type Result<T> = std::result::Result<T, AccessOverviewError>;

fn absent(raw: &Value, field: &str) -> bool {
    raw.get(field).is_none_or(Value::is_null)
}

fn verified_file(raw: &Value, drive: &str, parent: &str, item: &str, name: &str) -> bool {
    raw.get("id").and_then(Value::as_str) == Some(item)
        && raw.get("name").and_then(Value::as_str) == Some(name)
        && raw
            .pointer("/parentReference/driveId")
            .and_then(Value::as_str)
            == Some(drive)
        && raw.pointer("/parentReference/id").and_then(Value::as_str) == Some(parent)
        && raw.get("file").is_some_and(Value::is_object)
        && ["folder", "package", "remoteItem", "root", "deleted"]
            .iter()
            .all(|field| absent(raw, field))
}

// Reject control/bidi formatting, but preserve legitimate script and emoji
// joiners. Rendering is plain non-clickable text, no lookup, copy-link
// action, or persistence.
fn display_name(raw: &Value) -> Option<String> {
    let name = raw.get("displayName")?.as_str()?;
    let sanitized: String = name
        .chars()
        .filter(|c| {
            !c.is_control()
                && (matches!(*c, '\u{200c}' | '\u{200d}')
                    || get_general_category(*c) != GeneralCategory::Format)
        })
        .take(128)
        .collect();
    let name = sanitized.trim();
    // Joining controls must not disguise a URL or turn an empty label into
    // an apparently populated one.
    let visible: String = name
        .chars()
        .filter(|c| !matches!(*c, '\u{200c}' | '\u{200d}'))
        .collect();
    let lower = visible.trim().to_ascii_lowercase();
    (!lower.is_empty()
        && !lower.contains("://")
        && !lower.starts_with("https:")
        && !lower.starts_with("http:")
        && !lower.starts_with("www."))
    .then(|| name.to_owned())
}

fn principal(raw: &Value) -> AccessPrincipal {
    // Collapse user+siteUser or group+siteGroup facets of a single identity
    // set. Contradictory semantic categories are not a known principal.
    let mut selected = None;
    for (fields, kind) in [
        (["user", "siteUser"], AccessPrincipalKind::Person),
        (["group", "siteGroup"], AccessPrincipalKind::Group),
        (
            ["application", "application"],
            AccessPrincipalKind::Application,
        ),
    ] {
        if fields
            .iter()
            .any(|f| raw.get(f).is_some_and(Value::is_object))
        {
            if selected.is_some() {
                return AccessPrincipal {
                    kind: AccessPrincipalKind::Unknown,
                    display_name: None,
                };
            }
            selected = Some(AccessPrincipal {
                kind,
                display_name: fields
                    .iter()
                    .find_map(|f| raw.get(f).and_then(display_name)),
            });
        }
    }
    selected.unwrap_or(AccessPrincipal {
        kind: AccessPrincipalKind::Unknown,
        display_name: None,
    })
}

fn project_permission(raw: &Value, drive: &str) -> Result<AccessPermission> {
    if !raw.is_object() {
        return Err(AccessOverviewError::InvalidResponse);
    }
    let mut roles = Vec::new();
    if let Some(values) = raw.get("roles").and_then(Value::as_array) {
        if values.len() > 16 {
            return Err(AccessOverviewError::Limit);
        }
        for value in values {
            let role = match value.as_str() {
                Some("read") => AccessRole::Read,
                Some("write") => AccessRole::Write,
                Some("owner") => AccessRole::Owner,
                _ => AccessRole::Unknown,
            };
            if !roles.contains(&role) {
                roles.push(role);
            }
        }
    }
    if roles.is_empty() {
        roles.push(AccessRole::Unknown);
    }
    let mut principals = Vec::new();
    if let Some(one) = raw
        .get("grantedToV2")
        .or_else(|| raw.get("grantedTo"))
        .filter(|v| !v.is_null())
    {
        principals.push(principal(one));
    }
    if let Some(many) = raw
        .get("grantedToIdentitiesV2")
        .or_else(|| raw.get("grantedToIdentities"))
        .filter(|v| !v.is_null())
    {
        let values = many
            .as_array()
            .ok_or(AccessOverviewError::InvalidResponse)?;
        if values.len() > MAX_PRINCIPALS {
            return Err(AccessOverviewError::Limit);
        }
        principals.extend(values.iter().map(principal));
    }
    let link = raw
        .get("link")
        .filter(|v| !v.is_null())
        .map(|v| AccessLink {
            scope: match v.get("scope").and_then(Value::as_str) {
                Some("anonymous") => AccessLinkScope::Anyone,
                Some("organization") => AccessLinkScope::Organization,
                Some("users") => AccessLinkScope::SpecificPeople,
                Some("existingAccess") => AccessLinkScope::ExistingAccess,
                _ => AccessLinkScope::Unknown,
            },
            kind: match v.get("type").and_then(Value::as_str) {
                Some("view") => AccessLinkType::View,
                Some("edit") => AccessLinkType::Edit,
                Some("embed") => AccessLinkType::Embed,
                _ => AccessLinkType::Unknown,
            },
            prevents_download: v.get("preventsDownload").and_then(Value::as_bool),
        });
    let origin = if raw.get("inheritedFrom").is_some_and(|item| {
        item.get("id")
            .and_then(Value::as_str)
            .is_some_and(strict_content::path_id)
            && item
                .get("driveId")
                .is_none_or(|value| value.as_str() == Some(drive))
    }) {
        AccessOrigin::Inherited
    } else {
        AccessOrigin::Unknown
    };
    Ok(AccessPermission {
        roles,
        principals,
        link,
        origin,
        mutation: None,
    })
}

// Decode only fixed path/query names, reject malformed escaping before using
// the untouched server continuation. Never follow a different collection.
pub(crate) fn decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn same_permissions_collection(drive: &str, item: &str, link: &str) -> bool {
    if link.len() > MAX_LINK_BYTES
        || link.contains(['#', '\\'])
        || link.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let Some((path, query)) = link
        .strip_prefix(GRAPH)
        .and_then(|s| s.strip_prefix("/v1.0/"))
        .and_then(|s| s.split_once('?'))
    else {
        return false;
    };
    let actual = path.split('/').map(decode).collect::<Option<Vec<_>>>();
    if !matches!(actual.as_deref(),Some([a,b,c,d,e]) if a=="drives"&&b==drive&&c=="items"&&d==item&&e=="permissions")
    {
        return false;
    }
    let mut keys = HashSet::new();
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return false;
        };
        let Some(key) = decode(key) else {
            return false;
        };
        if value.is_empty() || !keys.insert(key.clone()) {
            return false;
        }
        match key.as_str() {
            "$skiptoken" => {
                let Some(value) = decode(value) else {
                    return false;
                };
                if value.chars().any(|c| c.is_control()) {
                    return false;
                }
            }
            "$select" => {
                let Some(value) = decode(value) else {
                    return false;
                };
                let expected: HashSet<_> = PERMISSION_SELECT.split(',').collect();
                let fields: Vec<_> = value.split(',').collect();
                if fields.len() != expected.len()
                    || fields.iter().copied().collect::<HashSet<_>>() != expected
                {
                    return false;
                }
            }
            "$top" => {
                if !decode(value)
                    .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|v| v.parse::<usize>().ok())
                    .is_some_and(|v| (1..=MAX_PERMISSIONS).contains(&v))
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
    keys.contains("$skiptoken")
}

fn check(
    session: &Session,
    key: (u64, u64),
    cancelled: &AtomicBool,
    deadline: Instant,
) -> Result<()> {
    if !strict_content::current(session, key, cancelled) {
        return Err(AccessOverviewError::Stopped);
    }
    if Instant::now() >= deadline {
        return Err(AccessOverviewError::Limit);
    }
    Ok(())
}

pub(crate) async fn get_json(
    client: &reqwest::Client,
    session: &Session,
    key: (u64, u64),
    cancelled: &AtomicBool,
    deadline: Instant,
    url: &str,
    token: &str,
) -> Result<Value> {
    get_json_profile(
        client,
        session,
        key,
        cancelled,
        deadline,
        url,
        token,
        "application/json",
    )
    .await
}

async fn get_json_profile(
    client: &reqwest::Client,
    session: &Session,
    key: (u64, u64),
    cancelled: &AtomicBool,
    deadline: Instant,
    url: &str,
    token: &str,
    accept: &str,
) -> Result<Value> {
    check(session, key, cancelled, deadline)?;
    let mut response = timeout_at(
        deadline,
        client
            .get(url)
            .bearer_auth(token)
            .header(ACCEPT, accept)
            .header(ACCEPT_ENCODING, "identity")
            .header(CACHE_CONTROL, "no-store")
            .send(),
    )
    .await
    .map_err(|_| AccessOverviewError::Limit)?
    .map_err(|_| AccessOverviewError::Unavailable)?;
    check(session, key, cancelled, deadline)?;
    match response.status().as_u16() {
        200 => {}
        401 => return Err(AccessOverviewError::Unauthorized),
        403 => return Err(AccessOverviewError::Denied),
        404 => return Err(AccessOverviewError::Changed),
        _ => return Err(AccessOverviewError::Unavailable),
    }
    let enc = response.headers().get_all(CONTENT_ENCODING);
    let mut values = enc.iter();
    if values.next().is_some_and(|v| {
        v.to_str()
            .ok()
            .is_none_or(|s| !s.eq_ignore_ascii_case("identity"))
    }) || values.next().is_some()
    {
        return Err(AccessOverviewError::InvalidResponse);
    }
    let length = response.headers().get_all(CONTENT_LENGTH);
    let mut values = length.iter();
    if let Some(value) = values.next() {
        let digits = value
            .to_str()
            .ok()
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .ok_or(AccessOverviewError::InvalidResponse)?;
        if values.next().is_some() {
            return Err(AccessOverviewError::InvalidResponse);
        }
        // A syntactically valid decimal above usize::MAX is also oversized.
        if digits
            .parse::<usize>()
            .ok()
            .is_none_or(|n| n > MAX_RESPONSE)
        {
            return Err(AccessOverviewError::Limit);
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = timeout_at(deadline, response.chunk())
        .await
        .map_err(|_| AccessOverviewError::Limit)?
        .map_err(|_| AccessOverviewError::Unavailable)?
    {
        check(session, key, cancelled, deadline)?;
        if chunk.len() > MAX_RESPONSE.saturating_sub(bytes.len()) {
            return Err(AccessOverviewError::Limit);
        }
        bytes.extend_from_slice(&chunk);
    }
    check(session, key, cancelled, deadline)?;
    serde_json::from_slice(&bytes).map_err(|_| AccessOverviewError::InvalidResponse)
}

pub(crate) async fn read(
    client: reqwest::Client,
    session: &Session,
    key: (u64, u64),
    drive: &str,
    parent: &str,
    item: &str,
    name: &str,
    cancelled: &AtomicBool,
    token: &str,
    deadline: Instant,
) -> Result<LibraryAccessOverview> {
    check(session, key, cancelled, deadline)?;
    if ![drive, parent, item]
        .into_iter()
        .all(strict_content::path_id)
        || parent == item
        || name.trim().is_empty()
        || name.len() > 1024
        || name.chars().any(char::is_control)
    {
        return Err(AccessOverviewError::Changed);
    }
    let base = format!("{GRAPH}/v1.0/drives/{drive}/items/{item}");
    read_from_inner(
        client, session, key, drive, parent, item, name, cancelled, token, deadline, &base, true,
    )
    .await
}

#[cfg(test)]
async fn read_from(
    client: reqwest::Client,
    session: &Session,
    key: (u64, u64),
    drive: &str,
    parent: &str,
    item: &str,
    name: &str,
    cancelled: &AtomicBool,
    token: &str,
    deadline: Instant,
    base: &str,
) -> Result<LibraryAccessOverview> {
    read_from_inner(
        client, session, key, drive, parent, item, name, cancelled, token, deadline, base, false,
    )
    .await
}

async fn read_from_inner(
    client: reqwest::Client,
    session: &Session,
    key: (u64, u64),
    drive: &str,
    parent: &str,
    item: &str,
    name: &str,
    cancelled: &AtomicBool,
    token: &str,
    deadline: Instant,
    base: &str,
    enrich: bool,
) -> Result<LibraryAccessOverview> {
    let metadata = get_json(
        &client,
        session,
        key,
        cancelled,
        deadline,
        &format!("{base}?$select={ITEM_SELECT}"),
        token,
    )
    .await?;
    if !verified_file(&metadata, drive, parent, item, name) {
        return Err(AccessOverviewError::Changed);
    }
    let mut url = format!("{base}/permissions?$select={PERMISSION_SELECT}");
    let mut overview = LibraryAccessOverview {
        permissions: Vec::new(),
    };
    let mut seen_pages = HashSet::new();
    let mut seen_ids = HashSet::new();
    let mut principal_count = 0usize;
    let mut raw_values = Vec::new();
    for _ in 0..MAX_PAGES {
        if !seen_pages.insert(url.clone()) {
            return Err(AccessOverviewError::InvalidResponse);
        }
        let page = get_json(&client, session, key, cancelled, deadline, &url, token).await?;
        let values = page
            .get("value")
            .and_then(Value::as_array)
            .ok_or(AccessOverviewError::InvalidResponse)?;
        for raw in values {
            if overview.permissions.len() >= MAX_PERMISSIONS {
                return Err(AccessOverviewError::Limit);
            }
            let id = raw
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| {
                    !s.trim().is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control)
                })
                .ok_or(AccessOverviewError::InvalidResponse)?;
            if !seen_ids.insert(id.to_owned()) {
                return Err(AccessOverviewError::InvalidResponse);
            }
            let permission = project_permission(raw, drive)?;
            principal_count = principal_count
                .checked_add(permission.principals.len())
                .filter(|n| *n <= MAX_PRINCIPALS)
                .ok_or(AccessOverviewError::Limit)?;
            overview.permissions.push(permission);
            if enrich {
                raw_values.push(raw.clone());
            }
        }
        match page.get("@odata.nextLink") {
            None | Some(Value::Null) => {
                check(session, key, cancelled, deadline)?;
                // Check the same file identity again, not a path or a cached
                // link. Permission data itself is an observation, not atomic.
                let final_item = get_json(
                    &client,
                    session,
                    key,
                    cancelled,
                    deadline,
                    &format!("{base}?$select={ITEM_SELECT}"),
                    token,
                )
                .await?;
                if !verified_file(&final_item, drive, parent, item, name) {
                    return Err(AccessOverviewError::Changed);
                }
                if enrich
                    && metadata.get("eTag") == final_item.get("eTag")
                    && metadata.get("sharepointIds") == final_item.get("sharepointIds")
                    && metadata.get("webUrl") == final_item.get("webUrl")
                {
                    sharepoint_provenance::decorate(
                        &client,
                        session,
                        key,
                        drive,
                        parent,
                        item,
                        name,
                        cancelled,
                        token,
                        deadline,
                        &final_item,
                        &raw_values,
                        &mut overview.permissions,
                    )
                    .await;
                    if !strict_content::current(session, key, cancelled) {
                        return Err(AccessOverviewError::Stopped);
                    }
                }
                return Ok(overview);
            }
            Some(Value::String(next)) if same_permissions_collection(drive, item, next) => {
                url = next.clone()
            }
            _ => return Err(AccessOverviewError::InvalidResponse),
        }
    }
    Err(AccessOverviewError::Limit)
}

pub(crate) use sharepoint_provenance::mutate as mutate_permission;

pub(crate) fn deadline() -> Instant {
    Instant::now() + DEADLINE
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn fixture(responses: Vec<String>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for response in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut buf = [0; 4096];
                loop {
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if bytes.windows(4).any(|p| p == b"\r\n\r\n") {
                        break;
                    }
                }
                requests.push(String::from_utf8(bytes).unwrap());
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(150), listener.accept())
                    .await
                    .is_err()
            );
            requests
        });
        (
            format!("http://{addr}/v1.0/drives/b!drive/items/file"),
            task,
        )
    }

    fn response(status: &str, headers: &str, body: &Value) -> String {
        let body = body.to_string();
        format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn file() -> Value {
        json!({"id":"file","name":"Report.docx","file":{},"parentReference":{"driveId":"b!drive","id":"parent"}})
    }

    async fn session() -> Session {
        Session::with_transport(
            crate::test_tab::ScriptedTab::answering(vec![]),
            crate::SessionConfig::default(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn access_overview_native_exact_reads_project_without_secret() {
        let (base,requests)=fixture(vec![
            response("200 OK","",&file()),
            response("200 OK","",&json!({"value":[{"id":"secret-id","roles":["read"],"link":{"scope":"users","type":"view","webUrl":"https://fake.invalid/signed-secret"},"shareId":"secret-share"}]})),
            response("200 OK","",&file()),
        ]).await;
        let session = session().await;
        let cancelled = AtomicBool::new(false);
        let result = read_from(
            strict_content::client().unwrap(),
            &session,
            session.cache_key(),
            "b!drive",
            "parent",
            "file",
            "Report.docx",
            &cancelled,
            "synthetic-token",
            deadline(),
            &base,
        )
        .await
        .unwrap();
        assert_eq!(result.permissions.len(), 1);
        assert_eq!(
            result.permissions[0].link.unwrap().scope,
            AccessLinkScope::SpecificPeople
        );
        assert!(!format!("{result:?}").contains("secret"));
        let requests = requests.await.unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[0].starts_with(&format!(
            "GET /v1.0/drives/b!drive/items/file?$select={ITEM_SELECT} "
        )));
        assert!(requests[1].starts_with(&format!(
            "GET /v1.0/drives/b!drive/items/file/permissions?$select={PERMISSION_SELECT} "
        )));
        assert_eq!(requests[0].lines().next(), requests[2].lines().next());
        for req in requests {
            let req = req.to_ascii_lowercase();
            assert!(req.contains("authorization: bearer synthetic-token"));
            assert!(!req.contains("cookie:") && !req.contains("referer:"));
        }
    }

    #[tokio::test]
    async fn access_overview_native_denied_and_redirect_never_follow_or_log() {
        let session = session().await;
        let cancelled = AtomicBool::new(false);
        for (status, error) in [
            ("403 Forbidden", AccessOverviewError::Denied),
            ("401 Unauthorized", AccessOverviewError::Unauthorized),
            ("302 Found", AccessOverviewError::Unavailable),
        ] {
            let (base, requests) = fixture(vec![
                response("200 OK", "", &file()),
                response(
                    status,
                    "Location: /wrong\r\n",
                    &json!({"error":{"message":"secret signed url"}}),
                ),
            ])
            .await;
            assert_eq!(
                read_from(
                    strict_content::client().unwrap(),
                    &session,
                    session.cache_key(),
                    "b!drive",
                    "parent",
                    "file",
                    "Report.docx",
                    &cancelled,
                    "synthetic-token",
                    deadline(),
                    &base
                )
                .await,
                Err(error)
            );
            assert_eq!(requests.await.unwrap().len(), 2);
        }
    }

    #[tokio::test]
    async fn access_overview_native_oversize_content_length_is_limit() {
        let session = session().await;
        let cancelled = AtomicBool::new(false);
        let declared = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            MAX_RESPONSE + 1
        );
        let (base, requests) = fixture(vec![declared]).await;
        assert_eq!(
            read_from(
                strict_content::client().unwrap(),
                &session,
                session.cache_key(),
                "b!drive",
                "parent",
                "file",
                "Report.docx",
                &cancelled,
                "synthetic-token",
                deadline(),
                &base,
            )
            .await,
            Err(AccessOverviewError::Limit)
        );
        assert_eq!(requests.await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn access_overview_native_changed_item_or_foreign_continuation_fails() {
        let session = session().await;
        let cancelled = AtomicBool::new(false);
        let mut changed = file();
        changed["parentReference"]["id"] = json!("foreign");
        let (base, req) = fixture(vec![response("200 OK", "", &changed)]).await;
        assert_eq!(
            read_from(
                strict_content::client().unwrap(),
                &session,
                session.cache_key(),
                "b!drive",
                "parent",
                "file",
                "Report.docx",
                &cancelled,
                "synthetic-token",
                deadline(),
                &base
            )
            .await,
            Err(AccessOverviewError::Changed)
        );
        assert_eq!(req.await.unwrap().len(), 1);
        let (base, req) = fixture(vec![
            response("200 OK", "", &file()),
            response(
                "200 OK",
                "",
                &json!({"value":[],"@odata.nextLink":"https://evil.invalid/secret"}),
            ),
        ])
        .await;
        assert_eq!(
            read_from(
                strict_content::client().unwrap(),
                &session,
                session.cache_key(),
                "b!drive",
                "parent",
                "file",
                "Report.docx",
                &cancelled,
                "synthetic-token",
                deadline(),
                &base
            )
            .await,
            Err(AccessOverviewError::InvalidResponse)
        );
        assert_eq!(req.await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn access_overview_duplicate_ids_and_limit_fail_closed() {
        let session = session().await;
        let cancelled = AtomicBool::new(false);
        for (values, error) in [
            (
                vec![json!({"id":"same"}), json!({"id":"same"})],
                AccessOverviewError::InvalidResponse,
            ),
            (
                (0..=MAX_PERMISSIONS)
                    .map(|id| json!({"id":id.to_string()}))
                    .collect(),
                AccessOverviewError::Limit,
            ),
        ] {
            let (base, req) = fixture(vec![
                response("200 OK", "", &file()),
                response("200 OK", "", &json!({"value":values})),
            ])
            .await;
            assert_eq!(
                read_from(
                    strict_content::client().unwrap(),
                    &session,
                    session.cache_key(),
                    "b!drive",
                    "parent",
                    "file",
                    "Report.docx",
                    &cancelled,
                    "synthetic-token",
                    deadline(),
                    &base
                )
                .await,
                Err(error)
            );
            assert_eq!(req.await.unwrap().len(), 2);
        }
    }

    #[test]
    fn access_overview_projection_drops_every_secret_and_marks_unknown() {
        let raw = json!({
            "id":"secret-permission-id","shareId":"secret-share-id","roles":["read","write","weird-secret-role"],
            "grantedToV2":{"user":{"id":"secret-user-id","displayName":"Alex\u{202e} Demo"},"siteUser":{"displayName":"Duplicate","loginName":"secret-login"}},
            "grantedTo":{"user":{"displayName":"legacy-must-not-leak"}},
            "grantedToIdentitiesV2":[{"siteGroup":{"displayName":"Project Demo","id":"secret-group-id"}},{"device":{"displayName":"secret-device"}}],
            "link":{"type":"view","scope":"organization","preventsDownload":true,"webUrl":"https://fake.invalid/secret","webHtml":"secret-html","application":{"displayName":"secret-app"}},
            "invitation":{"email":"secret-invite@example.invalid"},"unknown":"secret-unknown"
        });
        let result = project_permission(&raw, "b!drive").unwrap();
        assert_eq!(
            result.roles,
            [AccessRole::Read, AccessRole::Write, AccessRole::Unknown]
        );
        assert_eq!(result.principals.len(), 3);
        assert_eq!(
            result.principals[0].display_name.as_deref(),
            Some("Alex Demo")
        );
        assert_eq!(result.principals[1].kind, AccessPrincipalKind::Group);
        assert_eq!(result.principals[2].kind, AccessPrincipalKind::Unknown);
        assert_eq!(result.origin, AccessOrigin::Unknown);
        assert_eq!(
            result.link,
            Some(AccessLink {
                scope: AccessLinkScope::Organization,
                kind: AccessLinkType::View,
                prevents_download: Some(true)
            })
        );
        let debug = format!("{result:?}");
        for forbidden in [
            "secret",
            "legacy-must-not-leak",
            "Duplicate",
            "fake.invalid",
        ] {
            assert!(!debug.contains(forbidden));
        }
        let unknown = project_permission(
            &json!({"roles":[],"link":{"type":"future","scope":"future"},"inheritedFrom":{}}),
            "b!drive",
        )
        .unwrap();
        assert_eq!(unknown.roles, [AccessRole::Unknown]);
        assert_eq!(unknown.origin, AccessOrigin::Unknown);
        assert_eq!(unknown.link.unwrap().scope, AccessLinkScope::Unknown);
    }

    #[test]
    fn access_overview_name_preserves_joiners_but_rejects_disguised_links() {
        for name in ["علی\u{200c}رضا", "क्\u{200d}ष", "Alex 👩\u{200d}💻"] {
            assert_eq!(
                display_name(&json!({"displayName":name})).as_deref(),
                Some(name)
            );
        }
        assert_eq!(
            display_name(&json!({"displayName":"Al\u{202e}ex\u{2066} Demo\u{2069}\n"})).as_deref(),
            Some("Alex Demo")
        );
        for name in [
            "\u{200c} \u{200d}",
            "\u{200d} https\u{200c}://example.invalid",
            "h\u{200d}ttp:example.invalid",
            "w\u{200c}ww.example.invalid",
        ] {
            assert!(display_name(&json!({"displayName":name})).is_none());
        }
    }

    #[test]
    fn access_overview_legacy_only_if_v2_absent() {
        let raw = json!({"grantedTo":{"user":{"displayName":"Legacy"}},"grantedToIdentities":[{"group":{"displayName":"Group"}}]});
        let p = project_permission(&raw, "b!drive").unwrap();
        assert_eq!(p.principals.len(), 2);
        let empty = project_permission(
            &json!({"grantedToV2":null,"grantedTo":{"user":{"displayName":"Ignored"}}}),
            "b!drive",
        )
        .unwrap();
        assert!(empty.principals.is_empty());
    }

    #[test]
    fn access_overview_redacted_debug_and_meaningful_inheritance() {
        let p = project_permission(
            &json!({
                "grantedToV2":{"user":{"displayName":"Human Demo"}},
                "inheritedFrom":{"id":"ancestor","driveId":"b!drive"}
            }),
            "b!drive",
        )
        .unwrap();
        assert_eq!(p.origin, AccessOrigin::Inherited);
        assert_eq!(p.principals[0].display_name.as_deref(), Some("Human Demo"));
        assert!(!format!("{p:?}").contains("Human Demo"));
        let mixed=project_permission(&json!({"grantedToV2":{"user":{"displayName":"A"},"group":{"displayName":"B"}},"inheritedFrom":{"id":"ancestor","driveId":"foreign"}}),"b!drive").unwrap();
        assert_eq!(mixed.principals[0].kind, AccessPrincipalKind::Unknown);
        assert_eq!(mixed.origin, AccessOrigin::Unknown);
        let url = principal(&json!({"user":{"displayName":"https://fake.invalid/signed-secret"}}));
        assert!(url.display_name.is_none());
    }

    #[tokio::test]
    async fn access_overview_empty_and_postread_change() {
        let session = session().await;
        let cancelled = AtomicBool::new(false);
        for changed in [false, true] {
            let mut final_item = file();
            if changed {
                final_item["name"] = json!("Renamed.docx");
            }
            let (base, req) = fixture(vec![
                response("200 OK", "", &file()),
                response("200 OK", "", &json!({"value":[]})),
                response("200 OK", "", &final_item),
            ])
            .await;
            let result = read_from(
                strict_content::client().unwrap(),
                &session,
                session.cache_key(),
                "b!drive",
                "parent",
                "file",
                "Report.docx",
                &cancelled,
                "synthetic-token",
                deadline(),
                &base,
            )
            .await;
            assert_eq!(
                result,
                if changed {
                    Err(AccessOverviewError::Changed)
                } else {
                    Ok(LibraryAccessOverview {
                        permissions: vec![],
                    })
                }
            );
            assert_eq!(req.await.unwrap().len(), 3);
        }
    }

    #[tokio::test]
    async fn access_overview_cancel_during_inflight_read_stops_followups() {
        use std::sync::atomic::Ordering;
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
            sync::oneshot,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!(
            "http://{}/v1.0/drives/b!drive/items/file",
            listener.local_addr().unwrap()
        );
        let (seen_tx, seen_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0; 4096];
            loop {
                let n = stream.read(&mut buf).await.unwrap();
                assert!(n > 0);
                request.extend_from_slice(&buf[..n]);
                if request.windows(4).any(|p| p == b"\r\n\r\n") {
                    break;
                }
            }
            seen_tx.send(()).unwrap();
            release_rx.await.unwrap();
            let reply = response("200 OK", "", &file());
            let _ = stream.write_all(reply.as_bytes()).await;
            let _ = stream.shutdown().await;
            assert!(
                tokio::time::timeout(Duration::from_millis(150), listener.accept())
                    .await
                    .is_err()
            );
        });
        let session = session().await;
        let cancelled = AtomicBool::new(false);
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                read_from(
                    strict_content::client().unwrap(),
                    &session,
                    session.cache_key(),
                    "b!drive",
                    "parent",
                    "file",
                    "Report.docx",
                    &cancelled,
                    "synthetic-token",
                    deadline(),
                    &base
                ),
                async {
                    seen_rx.await.unwrap();
                    cancelled.store(true, Ordering::Release);
                    release_tx.send(()).unwrap();
                }
            )
        })
        .await
        .unwrap();
        assert_eq!(result, Err(AccessOverviewError::Stopped));
        server.await.unwrap();
    }

    #[test]
    fn access_overview_requires_exact_ordinary_file() {
        let raw = json!({"id":"file","name":"Report.docx","file":{},"parentReference":{"driveId":"b!drive","id":"parent"}});
        assert!(verified_file(
            &raw,
            "b!drive",
            "parent",
            "file",
            "Report.docx"
        ));
        for field in ["folder", "root", "deleted", "package", "remoteItem"] {
            let mut changed = raw.clone();
            changed[field] = json!({});
            assert!(!verified_file(
                &changed,
                "b!drive",
                "parent",
                "file",
                "Report.docx"
            ));
        }
        assert!(!verified_file(
            &raw,
            "other",
            "parent",
            "file",
            "Report.docx"
        ));
        assert!(!verified_file(
            &raw,
            "b!drive",
            "other",
            "file",
            "Report.docx"
        ));
    }

    #[test]
    fn access_overview_next_link_is_fixed_collection() {
        let base = format!("{GRAPH}/v1.0/drives/b%21drive/items/file/permissions");
        assert!(same_permissions_collection(
            "b!drive",
            "file",
            &format!("{base}?%24skiptoken=opaque%2Fvalue")
        ));
        assert!(same_permissions_collection(
            "b!drive",
            "file",
            &format!("{base}?$skiptoken=x&$select={PERMISSION_SELECT}&$top=100")
        ));
        for link in [
            format!("{base}?$skiptoken=%zz"),
            format!("{base}?$skiptoken=x&$expand=link"),
            format!("{base}?$skiptoken=x&$skiptoken=y"),
            format!("{base}?$skiptoken=x&$select=id"),
            format!("{base}?$top=10"),
            format!("{base}?$skiptoken=x#secret"),
            format!("{GRAPH}/v1.0/drives/b!drive/items/other/permissions?$skiptoken=x"),
            format!("{GRAPH}/v1.0/drives/b!drive/items/file%2Fother/permissions?$skiptoken=x"),
            "https://evil.invalid/v1.0/drives/b!drive/items/file/permissions?$skiptoken=x".into(),
        ] {
            assert!(!same_permissions_collection("b!drive", "file", &link));
        }
    }
}
