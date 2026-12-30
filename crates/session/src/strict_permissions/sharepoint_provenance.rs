//! Narrow SharePoint provenance profile used before documented Graph permission changes.
//! The cross-service mapping requires validation in a disposable library;
//! any unknown or ambiguous shape stays read-only.
use serde_json::Value;
use url::Url;

use super::{absent, verified_file};

fn guid(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.len() != 36
        || !bytes.iter().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
        || bytes.iter().all(|b| matches!(b, b'0' | b'-'))
    {
        return None;
    }
    Some(raw.to_ascii_lowercase())
}

fn decimal(raw: &str) -> Option<u32> {
    let number: u32 = raw.parse().ok()?;
    (number.to_string() == raw).then_some(number)
}

fn positive_decimal(raw: &str) -> Option<u32> {
    decimal(raw).filter(|n| (1..=i32::MAX as u32).contains(n))
}

fn positive_number(raw: &Value) -> Option<u32> {
    raw.as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| (1..=i32::MAX as u32).contains(n))
}

/// A conservative literal business URL profile. Do not normalize
/// attacker-controlled authority, dot segments, or escape path separators.
fn business_url(raw: &str) -> Option<Url> {
    if raw.len() > 8192
        || !raw.starts_with("https://")
        || raw.contains(['\\', '?', '#'])
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let rest = raw.strip_prefix("https://")?;
    let (authority, path) = rest.split_once('/')?;
    let parsed = Url::parse(raw).ok()?;
    let host = parsed.host_str()?;
    if authority != host || parsed.path() != format!("/{path}") || path.contains("//") {
        return None;
    }
    let tenant = host
        .strip_suffix(".sharepoint.com")
        .or_else(|| host.strip_suffix(".sharepoint.us"))?;
    if tenant.is_empty()
        || tenant.starts_with('-')
        || tenant.ends_with('-')
        || tenant.ends_with("-my")
        || !tenant
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    // Decode every segment once; no decoded separators, dot segment, control,
    // percent (double escape), or URL delimiters. Spaces in ordinary names
    // are allowed only as valid percent-escaped bytes.
    for segment in path.trim_end_matches('/').split('/') {
        if segment.is_empty() {
            return None;
        }
        let decoded = super::decode(segment)?;
        if matches!(decoded.as_str(), "." | "..")
            || decoded.contains(['/', '\\', '%', '?', '#'])
            || decoded.chars().any(char::is_control)
        {
            return None;
        }
    }
    Some(parsed)
}

/// The caller must derive the original site/tenant identity from the admitted
/// channel library root, not from a permission response, a link, or a cache
/// from another session. For now support literal /sites or /teams site roots.
fn site_root(raw: &str) -> Option<String> {
    let raw = raw.strip_suffix('/').unwrap_or(raw);
    let parsed = business_url(raw)?;
    let mut parts = parsed.path().strip_prefix('/')?.split('/');
    let collection = parts.next()?;
    let name = parts.next()?;
    if !matches!(collection, "sites" | "teams")
        || parts.next().is_some()
        || name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(raw.to_owned())
}

/// Private pure read plan; not an HTTP client and never exposed to the UI.
#[derive(Clone, PartialEq, Eq)]
struct ReadPlan {
    origin: String,
    site: String,
    base: String,
    list_item_id: u32,
    unique_id: String,
}

impl ReadPlan {
    fn from_fresh_graph(
        raw: &Value,
        drive: &str,
        parent: &str,
        item: &str,
        name: &str,
        original_site: &str,
        original_site_id: &str,
        original_web_id: &str,
        original_tenant_id: &str,
    ) -> Option<Self> {
        if ![drive, parent, item]
            .into_iter()
            .all(crate::strict_content::path_id)
            || item == parent
            || !verified_file(raw, drive, parent, item, name)
        {
            return None;
        }
        let ids = raw.get("sharepointIds")?;
        let site = site_root(ids.get("siteUrl")?.as_str()?)?;
        if site_root(original_site)? != site
            || guid(ids.get("siteId")?.as_str()?)? != guid(original_site_id)?
            || guid(ids.get("webId")?.as_str()?)? != guid(original_web_id)?
            || guid(ids.get("tenantId")?.as_str()?)? != guid(original_tenant_id)?
        {
            return None;
        }
        let file = business_url(raw.get("webUrl")?.as_str()?)?;
        let site_url = business_url(&site)?;
        if file.origin() != site_url.origin()
            || !file
                .path()
                .strip_prefix(site_url.path())
                .is_some_and(|tail| tail.starts_with('/') && tail.len() > 1)
        {
            return None;
        }
        let list = guid(ids.get("listId")?.as_str()?)?;
        let list_item_id = positive_decimal(ids.get("listItemId")?.as_str()?)?;
        let unique_id = guid(ids.get("listItemUniqueId")?.as_str()?)?;
        Some(Self {
            origin: site_url.origin().ascii_serialization(),
            base: format!("{site}/_api/web/lists(guid'{list}')/items({list_item_id})"),
            site,
            list_item_id,
            unique_id,
        })
    }

    /// The same resource scope used by folder colouring. No token acquisition
    /// occurs here; a future isolated read must fail closed on token refusal.
    fn existing_scope(&self) -> crate::Scope {
        crate::Scope::new(self.origin.clone(), ".default")
    }

    fn current_user_get(&self) -> String {
        format!(
            "{}/_api/web/currentuser?$select=Id,LoginName,PrincipalType",
            self.site
        )
    }

    fn item_get(&self) -> String {
        format!(
            "{}?$select=Id,UniqueId,HasUniqueRoleAssignments,EffectiveBasePermissions",
            self.base
        )
    }

    fn assignment_get(&self, principal: &SinglePerson) -> String {
        format!(
            "{}/RoleAssignments/GetByPrincipalId({})?$select=PrincipalId,Member/Id,Member/LoginName,Member/PrincipalType,RoleDefinitionBindings/Id,RoleDefinitionBindings/RoleTypeKind,RoleDefinitionBindings/Hidden,RoleDefinitionBindings/BasePermissions&$expand=Member,RoleDefinitionBindings",
            self.base, principal.site_id,
        )
    }

    /// Strict verbose profile expected from application/json;odata=verbose.
    /// Positive item-local provenance AND caller ManagePermissions bit.
    fn caller_and_unique_item(&self, response: &Value) -> bool {
        let Some(item) = response.get("d") else {
            return false;
        };
        let Some(mask) = item.get("EffectiveBasePermissions") else {
            return false;
        };
        let (Some(high), Some(low)) = (
            mask.get("High").and_then(Value::as_str).and_then(decimal),
            mask.get("Low").and_then(Value::as_str).and_then(decimal),
        ) else {
            return false;
        };
        let _ = high; // both halves must parse; ManagePermissions is Low bit 26 (1-based).
        item.get("Id").and_then(positive_number) == Some(self.list_item_id)
            && item
                .get("UniqueId")
                .and_then(Value::as_str)
                .and_then(guid)
                .as_deref()
                == Some(self.unique_id.as_str())
            && item
                .get("HasUniqueRoleAssignments")
                .and_then(Value::as_bool)
                == Some(true)
            && low & 0x0200_0000 != 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ObservedRole {
    Read,
    Write,
}

/// A candidate identity is transient and intentionally has no Debug or public
/// accessors for the server identity, permission ID, or login name.
#[derive(Clone, PartialEq, Eq)]
struct SinglePerson {
    permission_id: String,
    user_id: String,
    site_id: u32,
    login: String,
    role: ObservedRole,
}

fn acceptable_login(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value.trim() == value
        && !value.chars().any(char::is_control)
        && !value.contains("://")
}

impl SinglePerson {
    /// This is a conservative Graph shape, not proof of a direct ACL.
    /// An actual full bounded collection is required to reject duplicate
    /// or competing grants to the same person; no link/group/owner writes.
    fn from_complete_graph(values: &[Value], index: usize, caller_id: &str) -> Option<Self> {
        if values.len() > 500 {
            return None;
        }
        let raw = values.get(index)?;
        let caller = guid(caller_id)?;
        if ![
            "link",
            "inheritedFrom",
            "grantedToIdentitiesV2",
            "grantedToIdentities",
            "invitation",
        ]
        .iter()
        .all(|field| absent(raw, field))
        {
            return None;
        }
        let one = raw.get("grantedToV2")?.as_object()?;
        if one
            .keys()
            .any(|key| !matches!(key.as_str(), "user" | "siteUser" | "@odata.type"))
        {
            return None;
        }
        let user_id = guid(one.get("user")?.get("id")?.as_str()?)?;
        if user_id == caller {
            return None;
        }
        let site = one.get("siteUser")?;
        let site_id = positive_decimal(site.get("id")?.as_str()?)?;
        let login = site.get("loginName")?.as_str()?;
        if !acceptable_login(login) {
            return None;
        }
        if let Some(legacy) = raw.get("grantedTo").filter(|value| !value.is_null()) {
            if legacy
                .as_object()?
                .keys()
                .any(|key| !matches!(key.as_str(), "user" | "@odata.type"))
                || legacy
                    .pointer("/user/id")
                    .and_then(Value::as_str)
                    .and_then(guid)
                    .as_deref()
                    != Some(user_id.as_str())
            {
                return None;
            }
        }
        let role = match raw.get("roles")?.as_array()?.as_slice() {
            [role] if role.as_str() == Some("read") => ObservedRole::Read,
            [role] if role.as_str() == Some("write") => ObservedRole::Write,
            _ => return None,
        };
        let permission_id = raw.get("id")?.as_str()?;
        if !crate::strict_content::path_id(permission_id) {
            return None;
        }
        // The entire collection must have distinct valid item-local IDs.
        // Match every identity occurrence, even a link's grantee list.
        let mut ids = std::collections::HashSet::new();
        for (i, other) in values.iter().enumerate() {
            let id = other.get("id")?.as_str()?;
            if !crate::strict_content::path_id(id) || !ids.insert(id) {
                return None;
            }
            if i == index {
                continue;
            }
            let matches = |identity: &Value| {
                identity
                    .pointer("/user/id")
                    .and_then(Value::as_str)
                    .and_then(guid)
                    .as_deref()
                    == Some(user_id.as_str())
                    || identity
                        .pointer("/siteUser/id")
                        .and_then(Value::as_str)
                        .and_then(positive_decimal)
                        == Some(site_id)
                    || identity
                        .pointer("/siteUser/loginName")
                        .and_then(Value::as_str)
                        .is_some_and(|other| other.eq_ignore_ascii_case(login))
            };
            for field in ["grantedToV2", "grantedTo"] {
                if let Some(identity) = other.get(field).filter(|v| !v.is_null()) {
                    if !identity.is_object() || matches(identity) {
                        return None;
                    }
                }
            }
            for field in ["grantedToIdentitiesV2", "grantedToIdentities"] {
                if let Some(identities) = other.get(field).filter(|v| !v.is_null()) {
                    if identities
                        .as_array()?
                        .iter()
                        .any(|identity| !identity.is_object() || matches(identity))
                    {
                        return None;
                    }
                }
            }
        }
        Some(Self {
            permission_id: permission_id.to_owned(),
            user_id,
            site_id,
            login: login.to_owned(),
            role,
        })
    }

    /// Same person, same single conventional role category in the exact
    /// item-local SharePoint role assignment. Do not trust role names or
    /// hardcoded assignment IDs. The role-type correlation is still unproven
    /// as a Graph permission-ID mapping; this returns observation only.
    fn correlates(&self, response: &Value) -> bool {
        let Some(assignment) = response.get("d") else {
            return false;
        };
        let Some(bindings) = assignment
            .pointer("/RoleDefinitionBindings/results")
            .and_then(Value::as_array)
        else {
            return false;
        };
        let [binding] = bindings.as_slice() else {
            return false;
        };
        if assignment
            .pointer("/RoleDefinitionBindings/__next")
            .is_some()
            || assignment.get("PrincipalId").and_then(positive_number) != Some(self.site_id)
            || assignment.pointer("/Member/Id").and_then(positive_number) != Some(self.site_id)
            || assignment
                .pointer("/Member/PrincipalType")
                .and_then(Value::as_u64)
                != Some(1)
            || assignment
                .pointer("/Member/LoginName")
                .and_then(Value::as_str)
                != Some(self.login.as_str())
            || binding.get("Id").and_then(positive_number).is_none()
            || binding
                .pointer("/BasePermissions/High")
                .and_then(Value::as_str)
                .and_then(decimal)
                .is_none()
            || !binding
                .pointer("/BasePermissions/Low")
                .and_then(Value::as_str)
                .and_then(decimal)
                .is_some_and(|low| low & 0x0200_0000 == 0)
            || binding.get("Hidden").and_then(Value::as_bool) != Some(false)
        {
            return false;
        }
        match self.role {
            ObservedRole::Read => binding.get("RoleTypeKind").and_then(Value::as_u64) == Some(2),
            ObservedRole::Write => matches!(
                binding.get("RoleTypeKind").and_then(Value::as_u64),
                Some(3 | 6)
            ),
        }
    }
}

use super::{
    AccessOverviewError, AccessPermission, AccessRole, ITEM_SELECT, MAX_PAGES, MAX_PERMISSIONS,
    PERMISSION_SELECT, check, same_permissions_collection,
};
use crate::{Scope, Session, scope::GRAPH};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{
    Client, Method,
    header::{ACCEPT, CACHE_CONTROL, IF_MATCH},
};
use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::time::Instant;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionChange {
    Read,
    Write,
    Remove,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionMutationRefusal {
    Forbidden,
    Changed,
    Unproven,
    Stopped,
    Unsupported,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PermissionMutationResult {
    Applied,
    Refused(PermissionMutationRefusal),
    /// A mutation may have reached Graph. Never replay or report success.
    Unconfirmed,
}

/// An ephemeral, one-shot handle. Cloning a UI snapshot does not duplicate
/// authority. No credential, recipient identifier or raw service response is exposed.
#[derive(Clone)]
pub struct PermissionMutationProof(Arc<Proof>);

impl PartialEq for PermissionMutationProof {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for PermissionMutationProof {}
impl std::fmt::Debug for PermissionMutationProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PermissionMutationProof(<redacted>)")
    }
}
impl PermissionMutationProof {
    pub fn role(&self) -> AccessRole {
        match self.0.evidence.person.role {
            ObservedRole::Read => AccessRole::Read,
            ObservedRole::Write => AccessRole::Write,
        }
    }
    // Own access stays read-only until its exact last-owner semantics can be
    // established. Do not equate an owner display label with authority.
    pub fn is_self(&self) -> bool {
        false
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Target {
    drive: String,
    parent: String,
    item: String,
    name: String,
}
impl Target {
    fn new(drive: &str, parent: &str, item: &str, name: &str) -> Option<Self> {
        ([drive, parent, item]
            .into_iter()
            .all(crate::strict_content::path_id)
            && parent != item
            && !name.trim().is_empty()
            && name.len() <= 1024
            && !name.chars().any(char::is_control))
        .then(|| Self {
            drive: drive.into(),
            parent: parent.into(),
            item: item.into(),
            name: name.into(),
        })
    }
    fn base(&self) -> String {
        format!("{GRAPH}/v1.0/drives/{}/items/{}", self.drive, self.item)
    }
}
#[derive(Clone, PartialEq, Eq)]
struct Evidence {
    plan: ReadPlan,
    tag: String,
    caller: Actor,
    spo_caller: SiteCaller,
    person: SinglePerson,
    mask: (u32, u32),
    binding: Binding,
}
struct Proof {
    key: (u64, u64),
    target: Target,
    evidence: Evidence,
    claimed: AtomicBool,
}

#[derive(Clone, PartialEq, Eq)]
struct Actor {
    tenant: String,
    user: String,
}

#[derive(Clone, PartialEq, Eq)]
struct SiteCaller {
    id: u32,
    login: String,
}
impl SiteCaller {
    fn from_response(raw: &Value) -> Option<Self> {
        let current = raw.get("d")?;
        let login = current.get("LoginName")?.as_str()?;
        if current.get("PrincipalType")?.as_u64()? != 1 || !acceptable_login(login) {
            return None;
        }
        Some(Self {
            id: positive_number(current.get("Id")?)?,
            login: login.to_owned(),
        })
    }
    fn is_target(&self, person: &SinglePerson) -> bool {
        self.id == person.site_id || self.login.eq_ignore_ascii_case(&person.login)
    }
}

#[derive(Clone, Copy)]
enum TokenAudience<'a> {
    Graph(&'a str),
    SharePoint(&'a str),
}

/// JWT claims are only a *consistency* check, never authority: successful
/// exact Graph/SPO GETs still establish the actor and effective permissions.
/// Opaque or unusual tokens stay read-only; never log the token or claims.
fn token_actor(token: &str, audience: TokenAudience<'_>) -> Option<Actor> {
    if token.len() > 128 * 1024 {
        return None;
    }
    let mut parts = token.split('.');
    parts.next()?;
    let payload = parts.next()?;
    parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(payload).ok()?;
    let value: Value = serde_json::from_slice(&decoded).ok()?;
    let aud = value.get("aud")?.as_str()?;
    let scopes = value.get("scp")?.as_str()?;
    // Check audience before using a new bearer with a resource. This is a
    // containment check on tokens from the existing trusted acquisition
    // path, never a substitute for server-side authorization.
    let allowed = match audience {
        TokenAudience::Graph(required) => {
            matches!(
                aud,
                "00000003-0000-0000-c000-000000000000"
                    | "https://graph.microsoft.com"
                    | "https://graph.microsoft.com/"
            ) && scopes
                .split_ascii_whitespace()
                .any(|scope| scope == required || scope.strip_suffix(".All") == Some(required))
        }
        TokenAudience::SharePoint(origin) => {
            (aud == "00000003-0000-0ff1-ce00-000000000000"
                || aud == origin
                || aud.strip_suffix('/') == Some(origin))
                && scopes.split_ascii_whitespace().next().is_some()
        }
    };
    if !allowed {
        return None;
    }
    Some(Actor {
        tenant: guid(value.get("tid")?.as_str()?)?,
        user: guid(value.get("oid")?.as_str()?)?,
    })
}
fn tag(raw: &Value) -> Option<String> {
    let v = raw.get("eTag")?.as_str()?;
    // One strong quoted tag, not a wildcard, list of tags or header injection.
    let inside = v.strip_prefix('"')?.strip_suffix('"')?;
    (!inside.is_empty()
        && v.len() <= 1024
        && inside
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b) && b != b'"' && b != b'*'))
    .then(|| v.to_owned())
}
fn root_plan(root: &Value, raw: &Value, target: &Target, actor: &Actor) -> Option<ReadPlan> {
    if !root
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(crate::strict_content::path_id)
        || !root.get("folder").is_some_and(Value::is_object)
        || !root.get("root").is_some_and(Value::is_object)
        || ["file", "remoteItem", "deleted", "package"]
            .iter()
            .any(|key| !absent(root, key))
    {
        return None;
    }
    let root_ids = root.get("sharepointIds")?;
    let item_ids = raw.get("sharepointIds")?;
    for field in ["tenantId", "siteId", "webId", "listId"] {
        if guid(root_ids.get(field)?.as_str()?)? != guid(item_ids.get(field)?.as_str()?)? {
            return None;
        }
    }
    let site = root_ids.get("siteUrl")?.as_str()?;
    let root_url = business_url(root.get("webUrl")?.as_str()?)?;
    let site_url = business_url(&site_root(site)?)?;
    if root_url.origin() != site_url.origin()
        || !root_url
            .path()
            .strip_prefix(site_url.path())
            .is_some_and(|tail| tail.starts_with('/') && tail.len() > 1)
    {
        return None;
    }
    if guid(root_ids.get("tenantId")?.as_str()?)? != actor.tenant {
        return None;
    }
    ReadPlan::from_fresh_graph(
        raw,
        &target.drive,
        &target.parent,
        &target.item,
        &target.name,
        site,
        root_ids.get("siteId")?.as_str()?,
        root_ids.get("webId")?.as_str()?,
        &actor.tenant,
    )
}

fn permission_mask(plan: &ReadPlan, raw: &Value) -> Option<(u32, u32)> {
    if !plan.caller_and_unique_item(raw) {
        return None;
    }
    let mask = raw.pointer("/d/EffectiveBasePermissions")?;
    Some((
        decimal(mask.get("High")?.as_str()?)?,
        decimal(mask.get("Low")?.as_str()?)?,
    ))
}
#[derive(Clone, PartialEq, Eq)]
struct Binding {
    id: u32,
    high: u32,
    low: u32,
}
fn binding_id(person: &SinglePerson, raw: &Value) -> Option<Binding> {
    person.correlates(raw).then_some(())?;
    let role = raw.pointer("/d/RoleDefinitionBindings/results/0")?;
    Some(Binding {
        id: positive_number(role.get("Id")?)?,
        high: decimal(role.pointer("/BasePermissions/High")?.as_str()?)?,
        low: decimal(role.pointer("/BasePermissions/Low")?.as_str()?)?,
    })
}

fn refusal(error: AccessOverviewError) -> PermissionMutationRefusal {
    match error {
        AccessOverviewError::Denied | AccessOverviewError::Unauthorized => {
            PermissionMutationRefusal::Forbidden
        }
        AccessOverviewError::Changed => PermissionMutationRefusal::Changed,
        AccessOverviewError::Stopped => PermissionMutationRefusal::Stopped,
        AccessOverviewError::Unsupported => PermissionMutationRefusal::Unsupported,
        AccessOverviewError::InvalidResponse | AccessOverviewError::Limit => {
            PermissionMutationRefusal::Unproven
        }
        AccessOverviewError::Unavailable => PermissionMutationRefusal::Unavailable,
    }
}
type R<T> = std::result::Result<T, AccessOverviewError>;

/// Cancellation/deadline includes token retrieval, headers, body reads.
async fn active<T>(
    session: &Session,
    key: (u64, u64),
    cancelled: &AtomicBool,
    deadline: Instant,
    future: impl Future<Output = R<T>>,
) -> R<T> {
    tokio::pin!(future);
    loop {
        check(session, key, cancelled, deadline)?;
        tokio::select! {
            biased;
            result = &mut future => {
                check(session,key,cancelled,deadline)?;
                return result;
            },
            _ = tokio::time::sleep(std::time::Duration::from_millis(25)) => {},
        }
    }
}

struct ReadContext<'a> {
    session: &'a Session,
    key: (u64, u64),
    cancelled: &'a AtomicBool,
    deadline: Instant,
    client: &'a Client,
    graph_token: &'a str,
}
impl ReadContext<'_> {
    /// A rejected credential is forgotten only for its exact lookup scope.
    /// No refresh or request replay is performed here.
    async fn scoped_get(&self, url: &str, scope: &Scope, token: &str, accept: &str) -> R<Value> {
        let result = active(
            self.session,
            self.key,
            self.cancelled,
            self.deadline,
            super::get_json_profile(
                self.client,
                self.session,
                self.key,
                self.cancelled,
                self.deadline,
                url,
                token,
                accept,
            ),
        )
        .await;
        if matches!(result, Err(AccessOverviewError::Unauthorized)) {
            self.session.reject_strict_permission_token_if_current(
                self.key,
                self.cancelled,
                scope,
                token,
            );
        }
        result
    }
    async fn graph(&self, url: &str) -> R<Value> {
        self.scoped_get(
            url,
            &Scope::graph("Files.ReadWrite"),
            self.graph_token,
            "application/json",
        )
        .await
    }
    async fn spo(&self, plan: &ReadPlan, url: &str, token: &str) -> R<Value> {
        self.scoped_get(
            url,
            &plan.existing_scope(),
            token,
            "application/json;odata=verbose",
        )
        .await
    }
    async fn token(&self, scope: &Scope) -> R<String> {
        active(
            self.session,
            self.key,
            self.cancelled,
            self.deadline,
            self.session.strict_permission_token(scope),
        )
        .await
    }
    async fn actor(&self) -> R<Actor> {
        let actor = token_actor(self.graph_token, TokenAudience::Graph("Files.ReadWrite"))
            .ok_or(AccessOverviewError::Unsupported)?;
        if self
            .session
            .tenant()
            .is_some_and(|tenant| guid(tenant).as_deref() != Some(actor.tenant.as_str()))
        {
            return Err(AccessOverviewError::Changed);
        }
        let profile_scope = Scope::graph("User.ReadBasic.All");
        let profile_token = self.token(&profile_scope).await?;
        if token_actor(&profile_token, TokenAudience::Graph("User.ReadBasic.All")).as_ref()
            != Some(&actor)
        {
            return Err(AccessOverviewError::Changed);
        }
        let profile = self
            .scoped_get(
                &format!("{GRAPH}/v1.0/me?$select=id"),
                &profile_scope,
                &profile_token,
                "application/json",
            )
            .await?;
        if profile
            .get("id")
            .and_then(Value::as_str)
            .and_then(guid)
            .as_deref()
            != Some(actor.user.as_str())
        {
            return Err(AccessOverviewError::Changed);
        }
        Ok(actor)
    }
    async fn collection(&self, target: &Target) -> R<Vec<Value>> {
        let mut values = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut seen_ids = std::collections::HashSet::new();
        let mut url = format!("{}/permissions?$select={PERMISSION_SELECT}", target.base());
        for _ in 0..MAX_PAGES {
            if !seen.insert(url.clone()) {
                return Err(AccessOverviewError::InvalidResponse);
            }
            let page = self.graph(&url).await?;
            for raw in page
                .get("value")
                .and_then(Value::as_array)
                .ok_or(AccessOverviewError::InvalidResponse)?
            {
                if values.len() == MAX_PERMISSIONS {
                    return Err(AccessOverviewError::Limit);
                }
                let id = raw
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| crate::strict_content::path_id(id))
                    .ok_or(AccessOverviewError::InvalidResponse)?;
                if !seen_ids.insert(id.to_owned()) {
                    return Err(AccessOverviewError::InvalidResponse);
                }
                values.push(raw.clone());
            }
            match page.get("@odata.nextLink") {
                None | Some(Value::Null) => return Ok(values),
                Some(Value::String(next))
                    if same_permissions_collection(&target.drive, &target.item, next) =>
                {
                    url = next.clone()
                }
                _ => return Err(AccessOverviewError::InvalidResponse),
            }
        }
        Err(AccessOverviewError::Limit)
    }
    async fn item(&self, target: &Target) -> R<Value> {
        let raw = self
            .graph(&format!("{}?$select={ITEM_SELECT}", target.base()))
            .await?;
        if !verified_file(
            &raw,
            &target.drive,
            &target.parent,
            &target.item,
            &target.name,
        ) {
            return Err(AccessOverviewError::Changed);
        }
        Ok(raw)
    }
    async fn site(&self, target: &Target, item: &Value, actor: &Actor) -> R<ReadPlan> {
        let root=self.graph(&format!("{GRAPH}/v1.0/drives/{}/root?$select=id,folder,root,webUrl,sharepointIds,remoteItem,deleted,file,package",target.drive)).await?;
        root_plan(&root, item, target, actor).ok_or(AccessOverviewError::Unsupported)
    }
    async fn spo_token(&self, plan: &ReadPlan, actor: &Actor) -> R<String> {
        let token = self.token(&plan.existing_scope()).await?;
        if token_actor(&token, TokenAudience::SharePoint(&plan.origin)).as_ref() != Some(actor) {
            return Err(AccessOverviewError::Changed);
        }
        Ok(token)
    }
    async fn spo_caller(&self, plan: &ReadPlan, token: &str) -> R<SiteCaller> {
        SiteCaller::from_response(&self.spo(plan, &plan.current_user_get(), token).await?)
            .ok_or(AccessOverviewError::Unsupported)
    }
    async fn evidence(&self, target: &Target, person_id: &str) -> R<Evidence> {
        let actor = self.actor().await?;
        let item = self.item(target).await?;
        let tag = tag(&item).ok_or(AccessOverviewError::Unsupported)?;
        let plan = self.site(target, &item, &actor).await?;
        let values = self.collection(target).await?;
        let index = values
            .iter()
            .position(|v| v.get("id").and_then(Value::as_str) == Some(person_id))
            .ok_or(AccessOverviewError::Changed)?;
        let person = SinglePerson::from_complete_graph(&values, index, &actor.user)
            .ok_or(AccessOverviewError::Changed)?;
        let token = self.spo_token(&plan, &actor).await?;
        let spo_caller = self.spo_caller(&plan, &token).await?;
        if spo_caller.is_target(&person) {
            return Err(AccessOverviewError::Unsupported);
        }
        let mask = permission_mask(&plan, &self.spo(&plan, &plan.item_get(), &token).await?)
            .ok_or(AccessOverviewError::Denied)?;
        let binding = binding_id(
            &person,
            &self
                .spo(&plan, &plan.assignment_get(&person), &token)
                .await?,
        )
        .ok_or(AccessOverviewError::Changed)?;
        let final_item = self.item(target).await?;
        if self::tag(&final_item).as_ref() != Some(&tag)
            || final_item.get("sharepointIds") != item.get("sharepointIds")
            || final_item.get("webUrl") != item.get("webUrl")
        {
            return Err(AccessOverviewError::Changed);
        }
        // ACL changes do not necessarily change the driveItem eTag. Re-read
        // the selected Graph grant after SharePoint's authority observation.
        let latest = self.collection(target).await?;
        let i = latest
            .iter()
            .position(|v| v.get("id").and_then(Value::as_str) == Some(person_id))
            .ok_or(AccessOverviewError::Changed)?;
        if SinglePerson::from_complete_graph(&latest, i, &actor.user).as_ref() != Some(&person) {
            return Err(AccessOverviewError::Changed);
        }
        // Reobserve the exact site caller and ACL after the last Graph read;
        // an ACL-only change may leave the item eTag and Graph role intact.
        let last_caller = self.spo_caller(&plan, &token).await?;
        let last_mask = permission_mask(&plan, &self.spo(&plan, &plan.item_get(), &token).await?)
            .ok_or(AccessOverviewError::Denied)?;
        let last_binding = binding_id(
            &person,
            &self
                .spo(&plan, &plan.assignment_get(&person), &token)
                .await?,
        )
        .ok_or(AccessOverviewError::Changed)?;
        if last_caller != spo_caller
            || last_caller.is_target(&person)
            || last_mask != mask
            || last_binding != binding
        {
            return Err(AccessOverviewError::Changed);
        }
        Ok(Evidence {
            plan,
            tag,
            caller: actor,
            spo_caller,
            person,
            mask,
            binding,
        })
    }
}

/// Best-effort proof enrichment for exactly the original projected row
/// order. A failure never removes the read-only overview or grants a write.
pub(super) async fn decorate(
    client: &Client,
    session: &Session,
    key: (u64, u64),
    drive: &str,
    parent: &str,
    item: &str,
    name: &str,
    cancelled: &AtomicBool,
    graph_token: &str,
    deadline: Instant,
    metadata: &Value,
    values: &[Value],
    rows: &mut [AccessPermission],
) {
    let Some(target) = Target::new(drive, parent, item, name) else {
        return;
    };
    if values.len() != rows.len() || !session.strict_permission_work() {
        return;
    }
    let ctx = ReadContext {
        session,
        key,
        cancelled,
        deadline,
        client,
        graph_token,
    };
    let Ok(actor) = ctx.actor().await else { return };
    let Some(expected_tag) = tag(metadata) else {
        return;
    };
    let Ok(plan) = ctx.site(&target, metadata, &actor).await else {
        return;
    };
    let Ok(token) = ctx.spo_token(&plan, &actor).await else {
        return;
    };
    let Ok(spo_caller) = ctx.spo_caller(&plan, &token).await else {
        return;
    };
    let Ok(spot) = ctx.spo(&plan, &plan.item_get(), &token).await else {
        return;
    };
    let Some(mask) = permission_mask(&plan, &spot) else {
        return;
    };
    // Keep bounded work even for large ACLs. Unsupported rows remain read-only.
    let mut candidates = 0;
    let mut rejected = false;
    for (index, row) in rows.iter_mut().enumerate() {
        let Some(person) = SinglePerson::from_complete_graph(values, index, &actor.user) else {
            continue;
        };
        if spo_caller.is_target(&person) {
            continue;
        }
        if candidates == 12 {
            break;
        }
        candidates += 1;
        let raw = match ctx.spo(&plan, &plan.assignment_get(&person), &token).await {
            Ok(raw) => raw,
            Err(AccessOverviewError::Unauthorized) => {
                rejected = true;
                break;
            }
            Err(_) => continue,
        };
        let Some(binding) = binding_id(&person, &raw) else {
            continue;
        };
        row.mutation = Some(PermissionMutationProof(Arc::new(Proof {
            key,
            target: target.clone(),
            claimed: AtomicBool::new(false),
            evidence: Evidence {
                plan: plan.clone(),
                tag: expected_tag.clone(),
                caller: actor.clone(),
                spo_caller: spo_caller.clone(),
                person,
                mask,
                binding,
            },
        })));
    }
    let valid = !rejected
        && ctx.item(&target).await.is_ok_and(|fresh| {
            tag(&fresh).as_ref() == Some(&expected_tag)
                && fresh.get("sharepointIds") == metadata.get("sharepointIds")
                && fresh.get("webUrl") == metadata.get("webUrl")
        });
    if !valid {
        for row in rows {
            row.mutation = None
        }
    }
}

fn mutation_request(
    client: &Client,
    url: &str,
    token: &str,
    tag: &str,
    change: PermissionChange,
) -> reqwest::RequestBuilder {
    let mut request = client
        .request(
            if change == PermissionChange::Remove {
                Method::DELETE
            } else {
                Method::PATCH
            },
            url,
        )
        .bearer_auth(token)
        .header(ACCEPT, "application/json")
        .header(CACHE_CONTROL, "no-store")
        .header(IF_MATCH, tag);
    if change != PermissionChange::Remove {
        request = request.json(
            &serde_json::json!({"roles":[if change==PermissionChange::Read {"read"}else{"write"}]}),
        );
    }
    request
}

/// Applied here means accepted status only; the public result additionally
/// requires independent read-back in mutate. Not a public write transport.
async fn dispatch_once(
    ctx: &ReadContext<'_>,
    request: reqwest::RequestBuilder,
    change: PermissionChange,
) -> PermissionMutationResult {
    use PermissionMutationRefusal::{Changed, Forbidden};
    use PermissionMutationResult::{Applied, Refused, Unconfirmed};
    if let Err(e) = check(ctx.session, ctx.key, ctx.cancelled, ctx.deadline) {
        return Refused(refusal(e));
    }
    // Once polled, loss of a response/cancellation is uncertain. No retry.
    let response = match active(ctx.session, ctx.key, ctx.cancelled, ctx.deadline, async {
        request
            .send()
            .await
            .map_err(|_| AccessOverviewError::Unavailable)
    })
    .await
    {
        Ok(v) => v,
        Err(_) => return Unconfirmed,
    };
    match response.status().as_u16() {
        401 => {
            ctx.session.reject_strict_permission_token_if_current(
                ctx.key,
                ctx.cancelled,
                &Scope::graph("Files.ReadWrite"),
                ctx.graph_token,
            );
            Refused(Forbidden)
        }
        403 => Refused(Forbidden),
        404 | 409 | 412 => Refused(Changed),
        204 if change == PermissionChange::Remove => Applied,
        200 if change != PermissionChange::Remove => Applied,
        _ => Unconfirmed,
    }
}

fn admit_fresh_permission(
    expected: &Evidence,
    fresh: &Evidence,
    change: PermissionChange,
) -> std::result::Result<(), PermissionMutationRefusal> {
    if fresh != expected {
        return Err(PermissionMutationRefusal::Changed);
    }
    if matches!(
        (fresh.person.role, change),
        (ObservedRole::Read, PermissionChange::Read)
            | (ObservedRole::Write, PermissionChange::Write)
    ) {
        return Err(PermissionMutationRefusal::Unproven);
    }
    Ok(())
}

pub(crate) async fn mutate(
    session: &Session,
    key: (u64, u64),
    drive: &str,
    parent: &str,
    item: &str,
    name: &str,
    proof: PermissionMutationProof,
    change: PermissionChange,
    _confirm_self: bool,
    cancelled: &AtomicBool,
) -> PermissionMutationResult {
    use PermissionMutationRefusal::{Changed, Unavailable, Unsupported};
    use PermissionMutationResult::{Applied, Refused, Unconfirmed};
    let proof = &proof.0;
    if proof.claimed.swap(true, Ordering::AcqRel) {
        return Refused(Changed);
    }
    if proof.key != key || Target::new(drive, parent, item, name).as_ref() != Some(&proof.target) {
        return Refused(Changed);
    }
    if !session.strict_permission_work() {
        return Refused(Unsupported);
    }
    let Some(client) = crate::strict_content::client() else {
        return Refused(Unavailable);
    };
    let deadline = super::deadline();
    let graph_scope = Scope::graph("Files.ReadWrite");
    let graph_token = match active(
        session,
        key,
        cancelled,
        deadline,
        session.strict_permission_token(&graph_scope),
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return Refused(refusal(e)),
    };
    let ctx = ReadContext {
        session,
        key,
        cancelled,
        deadline,
        client: &client,
        graph_token: &graph_token,
    };
    let fresh = match ctx
        .evidence(&proof.target, &proof.evidence.person.permission_id)
        .await
    {
        Ok(v) => v,
        Err(e) => return Refused(refusal(e)),
    };
    if let Err(reason) = admit_fresh_permission(&proof.evidence, &fresh, change) {
        return Refused(reason);
    }
    if let Err(e) = check(session, key, cancelled, deadline) {
        return Refused(refusal(e));
    }
    let url = format!(
        "{}/permissions/{}",
        proof.target.base(),
        fresh.person.permission_id
    );
    let request = mutation_request(&client, &url, &graph_token, &fresh.tag, change);
    match dispatch_once(&ctx, request, change).await {
        PermissionMutationResult::Applied => {}
        other => return other,
    }
    // Verify a fresh item and caller-visible collection after the accepted
    // write, and exact SPO role binding. Other group/link grants are not
    // removed by this operation; do not describe it as loss of effective access.
    let Ok(item) = ctx.item(&proof.target).await else {
        return Unconfirmed;
    };
    let Ok(plan) = ctx.site(&proof.target, &item, &fresh.caller).await else {
        return Unconfirmed;
    };
    if plan != fresh.plan {
        return Unconfirmed;
    }
    let Ok(values) = ctx.collection(&proof.target).await else {
        return Unconfirmed;
    };
    let Ok(token) = ctx.spo_token(&plan, &fresh.caller).await else {
        return Unconfirmed;
    };
    if ctx.spo_caller(&plan, &token).await.as_ref() != Ok(&fresh.spo_caller) {
        return Unconfirmed;
    }
    let Ok(spot) = ctx.spo(&plan, &plan.item_get(), &token).await else {
        return Unconfirmed;
    };
    if permission_mask(&plan, &spot).is_none() {
        return Unconfirmed;
    }
    let found = values.iter().position(|v| {
        v.get("id").and_then(Value::as_str) == Some(fresh.person.permission_id.as_str())
    });
    let observed = match change {
        PermissionChange::Remove => {
            found.is_none()
                && matches!(
                    ctx.spo(&plan, &plan.assignment_get(&fresh.person), &token)
                        .await,
                    Err(AccessOverviewError::Changed)
                )
        }
        desired => {
            let Some(index) = found else {
                return Unconfirmed;
            };
            let Some(person) =
                SinglePerson::from_complete_graph(&values, index, &fresh.caller.user)
            else {
                return Unconfirmed;
            };
            let mut expected = fresh.person.clone();
            expected.role = if desired == PermissionChange::Read {
                ObservedRole::Read
            } else {
                ObservedRole::Write
            };
            person == expected
                && ctx
                    .spo(&plan, &plan.assignment_get(&person), &token)
                    .await
                    .is_ok_and(|raw| person.correlates(&raw))
        }
    };
    if !observed || check(session, key, cancelled, deadline).is_err() {
        return Unconfirmed;
    }
    // Last independent item read detects an alias/move during post-check.
    let Ok(final_item) = ctx.item(&proof.target).await else {
        return Unconfirmed;
    };
    if item.get("sharepointIds") != final_item.get("sharepointIds")
        || item.get("webUrl") != final_item.get("webUrl")
    {
        return Unconfirmed;
    }
    Applied
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SITE: &str = "https://contoso.sharepoint.com/sites/demo";
    const SITE_ID: &str = "11111111-1111-1111-1111-111111111111";
    const WEB: &str = "22222222-2222-2222-2222-222222222222";
    const TENANT: &str = "33333333-3333-3333-3333-333333333333";
    const LIST: &str = "44444444-4444-4444-4444-444444444444";
    const UNIQUE: &str = "55555555-5555-5555-5555-555555555555";
    const USER: &str = "66666666-6666-6666-6666-666666666666";
    const CALLER: &str = "77777777-7777-7777-7777-777777777777";
    const LOGIN: &str = "i:0#.f|membership|demo@example.test";

    fn metadata() -> Value {
        json!({
            "id":"item","name":"file.txt","file":{}, "parentReference":{"driveId":"drive","id":"parent"},
            "webUrl":format!("{SITE}/Shared%20Documents/file.txt"),
            "sharepointIds":{"siteUrl":SITE,"siteId":SITE_ID,"webId":WEB,"tenantId":TENANT,
                "listId":LIST,"listItemId":"42","listItemUniqueId":UNIQUE}
        })
    }
    fn plan(raw: &Value) -> Option<ReadPlan> {
        ReadPlan::from_fresh_graph(
            raw, "drive", "parent", "item", "file.txt", SITE, SITE_ID, WEB, TENANT,
        )
    }
    fn permissions() -> Vec<Value> {
        vec![json!({"id":"permission-1","roles":["read"],
            "grantedToV2":{"user":{"id":USER},"siteUser":{"id":"8","loginName":LOGIN}}})]
    }
    fn item_observation() -> Value {
        json!({"d":{"Id":42,"UniqueId":UNIQUE,"HasUniqueRoleAssignments":true,
            "EffectiveBasePermissions":{"High":"0","Low":"33554432"}}})
    }
    fn assignment_observation() -> Value {
        json!({"d":{"PrincipalId":8,"Member":{"Id":8,"PrincipalType":1,"LoginName":LOGIN},
            "RoleDefinitionBindings":{"results":[{"Id":1073741826,"RoleTypeKind":2,"Hidden":false,"BasePermissions":{"High":"0","Low":"1"}}]}}})
    }

    #[test]
    fn exact_read_plan_and_candidate_correlation_are_pure_observations() {
        let plan = plan(&metadata()).unwrap();
        assert_eq!(
            plan.existing_scope().to_string(),
            "https://contoso.sharepoint.com/.default"
        );
        assert_eq!(
            plan.item_get(),
            format!(
                "{SITE}/_api/web/lists(guid'{LIST}')/items(42)?$select=Id,UniqueId,HasUniqueRoleAssignments,EffectiveBasePermissions"
            )
        );
        let person = SinglePerson::from_complete_graph(&permissions(), 0, CALLER).unwrap();
        assert_eq!(person.permission_id, "permission-1");
        assert_eq!(person.user_id, USER);
        assert!(plan.assignment_get(&person).starts_with(&format!(
            "{SITE}/_api/web/lists(guid'{LIST}')/items(42)/RoleAssignments/GetByPrincipalId(8)?"
        )));
        assert!(plan.caller_and_unique_item(&item_observation()));
        assert!(person.correlates(&assignment_observation()));
    }

    #[test]
    fn mismatched_item_site_tenant_and_unsafe_urls_fail_closed() {
        for (field, value) in [
            ("siteId", WEB),
            ("webId", SITE_ID),
            ("tenantId", SITE_ID),
            ("listId", "bad"),
            ("listItemId", "042"),
            ("listItemId", "42)/RoleAssignments"),
            ("siteUrl", "https://other.sharepoint.com/sites/demo"),
            ("siteUrl", "https://contoso.sharepoint.com:443/sites/demo"),
            (
                "siteUrl",
                "https://contoso.sharepoint.com/sites/demo/../demo",
            ),
        ] {
            let mut raw = metadata();
            raw["sharepointIds"][field] = json!(value);
            assert!(plan(&raw).is_none(), "{field}");
        }
        for web in [
            "https://other.sharepoint.com/sites/demo/file.txt",
            "https://contoso.sharepoint.com/sites/demo2/file.txt",
            "https://contoso.sharepoint.com/sites/demo/%2e%2e/file.txt",
            "https://contoso.sharepoint.com/sites/demo/%252f/file.txt",
            "https://contoso.sharepoint.com/sites/demo/file.txt?secret=x",
            "https://user@contoso.sharepoint.com/sites/demo/file.txt",
        ] {
            let mut raw = metadata();
            raw["webUrl"] = json!(web);
            assert!(plan(&raw).is_none());
        }
        for (field, value) in [("id", "other"), ("name", "other.txt")] {
            let mut raw = metadata();
            raw[field] = json!(value);
            assert!(plan(&raw).is_none());
        }
    }

    #[test]
    fn caller_manage_bit_and_unique_item_are_both_required() {
        let plan = plan(&metadata()).unwrap();
        for (field, value) in [
            ("Id", json!(43)),
            ("UniqueId", json!(LIST)),
            ("HasUniqueRoleAssignments", json!(false)),
            (
                "EffectiveBasePermissions",
                json!({"High":"4294967295","Low":"33554431"}),
            ),
            (
                "EffectiveBasePermissions",
                json!({"High":"0","Low":"33554432x"}),
            ),
            ("EffectiveBasePermissions", json!({"Low":"33554432"})),
        ] {
            let mut raw = item_observation();
            raw["d"][field] = value;
            assert!(!plan.caller_and_unique_item(&raw), "{field}");
        }
    }

    #[test]
    fn no_self_owner_links_multiple_grants_or_ambiguous_role_assignments() {
        assert!(SinglePerson::from_complete_graph(&permissions(), 0, USER).is_none());
        for (field, value) in [
            ("roles", json!(["owner"])),
            ("roles", json!(["read", "write"])),
            ("link", json!({"scope":"users"})),
            ("inheritedFrom", json!({"id":"parent"})),
            ("grantedToIdentitiesV2", json!([])),
            (
                "grantedToV2",
                json!({"user":{"id":USER},"siteUser":{"id":"8","loginName":LOGIN},"group":{}}),
            ),
        ] {
            let mut values = permissions();
            values[0][field] = value;
            assert!(
                SinglePerson::from_complete_graph(&values, 0, CALLER).is_none(),
                "{field}"
            );
        }
        let mut duplicate = permissions();
        duplicate.push(
            json!({"id":"permission-2","roles":["write"],"link":{"scope":"users"},
            "grantedToIdentitiesV2":[{"siteUser":{"id":"8"}}]}),
        );
        assert!(SinglePerson::from_complete_graph(&duplicate, 0, CALLER).is_none());
        let person = SinglePerson::from_complete_graph(&permissions(), 0, CALLER).unwrap();
        for (path, value) in [
            ("/d/PrincipalId", json!(9)),
            ("/d/Member/PrincipalType", json!(8)),
            ("/d/Member/LoginName", json!("other@example.test")),
            ("/d/RoleDefinitionBindings/results/0/RoleTypeKind", json!(3)),
            ("/d/RoleDefinitionBindings/results/0/Hidden", json!(true)),
            (
                "/d/RoleDefinitionBindings/results/0/BasePermissions/Low",
                json!("33554432"),
            ),
            ("/d/RoleDefinitionBindings/results", json!([{}, {}])),
        ] {
            let mut response = assignment_observation();
            *response.pointer_mut(path).unwrap() = value;
            assert!(!person.correlates(&response), "{path}");
        }
    }
    fn sample_evidence() -> Evidence {
        let plan = plan(&metadata()).unwrap();
        let person = SinglePerson::from_complete_graph(&permissions(), 0, CALLER).unwrap();
        Evidence {
            mask: permission_mask(&plan, &item_observation()).unwrap(),
            binding: binding_id(&person, &assignment_observation()).unwrap(),
            plan,
            person,
            caller: Actor {
                tenant: TENANT.into(),
                user: CALLER.into(),
            },
            spo_caller: SiteCaller {
                id: 9,
                login: "i:0#.f|membership|caller@example.test".into(),
            },
            tag: "\"{synthetic-guid},1\"".into(),
        }
    }

    #[test]
    fn permission_tokens_are_contained_by_audience_and_delegated_scope() {
        let synthetic = |aud: &str, scp: &str| {
            format!(
                "eyJhbGciOiJSUzI1NiJ9.{}.synthetic",
                URL_SAFE_NO_PAD
                    .encode(json!({"aud":aud,"scp":scp,"tid":TENANT,"oid":CALLER}).to_string())
            )
        };
        let graph = synthetic(
            "00000003-0000-0000-c000-000000000000",
            "Files.ReadWrite User.ReadBasic.All",
        );
        let spo = synthetic("00000003-0000-0ff1-ce00-000000000000", "AllSites.Write");
        let origin = "https://contoso.sharepoint.com";
        assert!(token_actor(&graph, TokenAudience::Graph("Files.ReadWrite")).is_some());
        assert!(token_actor(&graph, TokenAudience::Graph("User.ReadBasic.All")).is_some());
        let teams = synthetic(
            "https://graph.microsoft.com",
            "Files.ReadWrite.All Sites.ReadWrite.All",
        );
        assert!(token_actor(&teams, TokenAudience::Graph("Files.ReadWrite")).is_some());
        assert!(token_actor(&graph, TokenAudience::SharePoint(origin)).is_none());
        assert!(token_actor(&spo, TokenAudience::SharePoint(origin)).is_some());
        assert!(token_actor(&spo, TokenAudience::Graph("Files.ReadWrite")).is_none());
        assert!(
            token_actor(
                &synthetic("https://other.sharepoint.com", "AllSites.Write"),
                TokenAudience::SharePoint(origin)
            )
            .is_none()
        );
        assert!(
            token_actor(
                &synthetic("https://graph.microsoft.com", "Files.Read"),
                TokenAudience::Graph("Files.ReadWrite")
            )
            .is_none()
        );
        assert!(token_actor(&synthetic(origin, ""), TokenAudience::SharePoint(origin)).is_none());
    }

    #[test]
    fn permission_own_spo_principal_is_read_only_even_if_graph_id_differs() {
        let person = SinglePerson::from_complete_graph(&permissions(), 0, CALLER).unwrap();
        let current = SiteCaller::from_response(
            &json!({"d":{"Id":8,"LoginName":"another-identity@example.test","PrincipalType":1}}),
        )
        .unwrap();
        assert!(current.is_target(&person));
        let current = SiteCaller::from_response(
            &json!({"d":{"Id":9,"LoginName":LOGIN.to_ascii_uppercase(),"PrincipalType":1}}),
        )
        .unwrap();
        assert!(current.is_target(&person));
        let current = SiteCaller::from_response(
            &json!({"d":{"Id":9,"LoginName":"caller@example.test","PrincipalType":1}}),
        )
        .unwrap();
        assert!(!current.is_target(&person));
        assert!(
            SiteCaller::from_response(
                &json!({"d":{"Id":9,"LoginName":"caller@example.test","PrincipalType":8}})
            )
            .is_none()
        );
    }

    #[test]
    fn permission_proof_clones_share_one_shot_and_acl_only_change_is_not_equal() {
        let old = sample_evidence();
        let mut changed = old.clone();
        changed.binding.id += 1;
        assert!(old != changed && old.tag == changed.tag);
        changed = old.clone();
        changed.person.role = ObservedRole::Write;
        assert!(old != changed && old.tag == changed.tag);
        changed = old.clone();
        changed.mask.0 += 1;
        assert!(old != changed && old.tag == changed.tag);
        assert_eq!(
            admit_fresh_permission(&old, &changed, PermissionChange::Remove),
            Err(PermissionMutationRefusal::Changed)
        );
        assert_eq!(
            admit_fresh_permission(&old, &old, PermissionChange::Read),
            Err(PermissionMutationRefusal::Unproven)
        );
        assert!(admit_fresh_permission(&old, &old, PermissionChange::Write).is_ok());
        let proof = PermissionMutationProof(Arc::new(Proof {
            key: (1, 0),
            target: Target::new("drive", "parent", "item", "file.txt").unwrap(),
            evidence: old,
            claimed: AtomicBool::new(false),
        }));
        let copy = proof.clone();
        assert_eq!(copy, proof);
        assert_eq!(proof.role(), AccessRole::Read);
        assert!(!proof.is_self());
        assert!(!proof.0.claimed.swap(true, Ordering::AcqRel));
        assert!(copy.0.claimed.swap(true, Ordering::AcqRel));
        assert!(!format!("{copy:?}").contains("permission-1"));
    }

    #[test]
    fn permission_independent_group_access_not_selected_for_removal() {
        let mut grants = permissions();
        grants.push(json!({"id":"group-grant","roles":["owner"],"grantedToV2":{"siteGroup":{"id":"99"},"group":{"id":SITE_ID}}}));
        let person = SinglePerson::from_complete_graph(&grants, 0, CALLER).unwrap();
        assert_eq!(person.permission_id, "permission-1");
        assert!(SinglePerson::from_complete_graph(&grants, 1, CALLER).is_none());
        let target = Target::new("drive", "parent", "item", "file.txt").unwrap();
        let url = format!("{}/permissions/{}", target.base(), person.permission_id);
        let client = crate::strict_content::client().unwrap();
        let request = mutation_request(
            &client,
            &url,
            "synthetic-token",
            "\"{synthetic-guid},1\"",
            PermissionChange::Remove,
        )
        .build()
        .unwrap();
        assert_eq!(request.method(), Method::DELETE);
        assert!(request.url().path().ends_with("/permissions/permission-1"));
        assert!(!request.url().as_str().contains("group-grant"));
        assert!(request.body().is_none());
    }

    #[tokio::test]
    async fn permission_mutation_http_refusal_redirect_and_accept_never_replay() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        for (status, change, expected) in [
            (
                "401 Unauthorized",
                PermissionChange::Write,
                PermissionMutationResult::Refused(PermissionMutationRefusal::Forbidden),
            ),
            (
                "403 Forbidden",
                PermissionChange::Write,
                PermissionMutationResult::Refused(PermissionMutationRefusal::Forbidden),
            ),
            (
                "412 Precondition Failed",
                PermissionChange::Remove,
                PermissionMutationResult::Refused(PermissionMutationRefusal::Changed),
            ),
            (
                "307 Temporary Redirect",
                PermissionChange::Write,
                PermissionMutationResult::Unconfirmed,
            ),
            (
                "429 Too Many Requests",
                PermissionChange::Remove,
                PermissionMutationResult::Unconfirmed,
            ),
            (
                "200 OK",
                PermissionChange::Write,
                PermissionMutationResult::Applied,
            ),
            (
                "204 No Content",
                PermissionChange::Remove,
                PermissionMutationResult::Applied,
            ),
        ] {
            let session = Session::with_transport(
                crate::test_tab::ScriptedTab::answering(vec![]),
                crate::SessionConfig::default(),
            )
            .await
            .unwrap();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!(
                "http://{}/v1.0/drives/drive/items/item/permissions/permission-1",
                listener.local_addr().unwrap()
            );
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut buf = [0; 4096];
                loop {
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(head) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&bytes[..head]).to_ascii_lowercase();
                        let content_length = headers
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("content-length: ")
                                    .and_then(|v| v.parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= head + 4 + content_length {
                            break;
                        }
                    }
                }
                let req = String::from_utf8(bytes).unwrap();
                assert!(req.starts_with(if change == PermissionChange::Remove {
                    "DELETE "
                } else {
                    "PATCH "
                }));
                assert!(req.contains("/permissions/permission-1 HTTP/"));
                let low = req.to_ascii_lowercase();
                assert!(low.contains("authorization: bearer synthetic-token"));
                assert!(low.contains("if-match: \"{synthetic-guid},1\""));
                assert!(!low.contains("cookie:") && !low.contains("referer:"));
                if change == PermissionChange::Write {
                    assert!(req.ends_with("{\"roles\":[\"write\"]}"));
                }
                let response=format!("HTTP/1.1 {status}\\r\\nLocation: /wrong\\r\\nRetry-After: 0\\r\\nContent-Length: 0\\r\\nConnection: close\\r\\n\\r\\n").replace("\\r", "\r").replace("\\n", "\n");
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(150), listener.accept())
                        .await
                        .is_err()
                );
            });
            let client = crate::strict_content::client().unwrap();
            let cancel = AtomicBool::new(false);
            let ctx = ReadContext {
                session: &session,
                key: session.cache_key(),
                cancelled: &cancel,
                deadline: super::super::deadline(),
                client: &client,
                graph_token: "synthetic-token",
            };
            let request = mutation_request(
                &client,
                &url,
                "synthetic-token",
                "\"{synthetic-guid},1\"",
                change,
            );
            assert_eq!(dispatch_once(&ctx, request, change).await, expected);
            server.await.unwrap();
        }
    }
    #[tokio::test]
    async fn permission_scoped_401_defers_only_exact_lookup_without_replay() {
        use crate::{SessionConfig, test_tab::ScriptedTab};
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let token = |seconds: u64| {
            format!(
                "e30.{}.x",
                URL_SAFE_NO_PAD.encode(json!({"exp":now+seconds}).to_string())
            )
        };
        for (scope, other_scope, accept, status) in [
            (
                Scope::graph("User.ReadBasic.All"),
                Scope::graph("Files.ReadWrite"),
                "application/json",
                "401 Unauthorized",
            ),
            (
                Scope::new("https://contoso.sharepoint.com", ".default"),
                Scope::new("https://other.sharepoint.com", ".default"),
                "application/json;odata=verbose",
                "401 Unauthorized",
            ),
            (
                Scope::graph("Files.ReadWrite"),
                Scope::graph("User.ReadBasic.All"),
                "application/json",
                "401 Unauthorized",
            ),
            (
                Scope::graph("User.ReadBasic.All"),
                Scope::graph("Files.ReadWrite"),
                "application/json",
                "403 Forbidden",
            ),
        ] {
            let old = token(3600);
            let other = token(5400);
            let fresh = token(7200);
            let tab = ScriptedTab::answering(vec![json!(old), json!(other), json!(fresh)]);
            let session = Session::with_transport(
                tab.clone(),
                SessionConfig {
                    native_http: true,
                    ..SessionConfig::default()
                },
            )
            .await
            .unwrap();
            assert_eq!(session.strict_permission_token(&scope).await.unwrap(), old);
            assert_eq!(
                session.strict_permission_token(&other_scope).await.unwrap(),
                other
            );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/synthetic", listener.local_addr().unwrap());
            let expected_token = old.clone();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                let mut buf = [0; 4096];
                loop {
                    let n = stream.read(&mut buf).await.unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let req = String::from_utf8(bytes).unwrap();
                assert!(req.starts_with("GET /synthetic "));
                assert!(
                    req.lines()
                        .any(|line| line.strip_prefix("authorization: bearer ")
                            == Some(expected_token.as_str())
                            || line.strip_prefix("authorization: Bearer ")
                                == Some(expected_token.as_str()))
                );
                let response =
                    format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
                assert!(
                    tokio::time::timeout(Duration::from_millis(150), listener.accept())
                        .await
                        .is_err()
                );
            });
            let cancel = AtomicBool::new(false);
            let client = crate::strict_content::client().unwrap();
            let ctx = ReadContext {
                session: &session,
                key: session.cache_key(),
                cancelled: &cancel,
                deadline: super::super::deadline(),
                client: &client,
                graph_token: &old,
            };
            assert_eq!(
                ctx.scoped_get(&url, &scope, &old, accept).await,
                Err(if status.starts_with("401") {
                    AccessOverviewError::Unauthorized
                } else {
                    AccessOverviewError::Denied
                })
            );
            server.await.unwrap();
            assert_eq!(tab.expressions().len(), 2);
            assert_eq!(
                session.strict_permission_token(&other_scope).await.unwrap(),
                other
            );
            assert_eq!(tab.expressions().len(), 2);
            if status.starts_with("401") {
                assert_eq!(
                    session.strict_permission_token(&scope).await.unwrap(),
                    fresh
                );
                let calls = tab.expressions();
                assert_eq!(calls.len(), 3);
                assert!(calls[2].contains("\"forceRefresh\":true"));
            } else {
                assert_eq!(session.strict_permission_token(&scope).await.unwrap(), old);
                assert_eq!(tab.expressions().len(), 2);
            }
        }
    }
}
