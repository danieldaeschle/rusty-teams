//! SharePoint folder color writes. Graph resolves the selected item; SharePoint documents
//! the generic OAuth REST transport but does not publish a Graph color-write contract.

use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::{Value, json};
use session::{Method, Request, Scope, trusted_url::sharepoint_site_url};

use crate::client::Graph;
use crate::error::Error;
use crate::files::{DriveFolder, FILES_SCOPE};
use crate::library::DriveEntry;
use crate::urls;

const COLORS: [&str; 16] = [
    "yellow",
    "darkRed",
    "darkOrange",
    "darkGreen",
    "darkTeal",
    "darkBlue",
    "darkPurple",
    "darkPink",
    "gray",
    "lightRed",
    "lightOrange",
    "lightGreen",
    "lightTeal",
    "lightBlue",
    "lightPurple",
    "lightPink",
];

pub fn folder_color_name(index: u8) -> Option<&'static str> {
    COLORS.get(usize::from(index)).copied()
}

/// Diagnostic fields are deliberately restricted to fixed categories and numeric HTTP statuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderColorFailure {
    pub phase: &'static str,
    pub reason: &'static str,
    pub status: Option<u16>,
}

impl FolderColorFailure {
    pub fn unsupported() -> Self {
        Self::new("resolve", "unsupported")
    }

    fn new(phase: &'static str, reason: &'static str) -> Self {
        Self {
            phase,
            reason,
            status: None,
        }
    }

    fn session(phase: &'static str, error: session::Error) -> Self {
        match error {
            session::Error::Api { status, .. } => Self {
                phase,
                reason: if matches!(status, 401 | 403) {
                    "authorization"
                } else if status == 0 || status >= 500 {
                    "unconfirmed"
                } else {
                    "http"
                },
                status: Some(status),
            },
            session::Error::NoFreshToken { detail, .. } => {
                let reason = if detail.contains("AADSTS65001")
                    || detail.contains("consent_required")
                {
                    "consent_required"
                } else if detail.contains("interaction_required") || detail.contains("AADSTS50076")
                {
                    "interaction_required"
                } else {
                    "authorization"
                };
                Self::new(phase, reason)
            }
            session::Error::LoginRequired(_) => Self::new(phase, "authorization"),
            session::Error::WriteInterrupted(_) => Self::new(phase, "unconfirmed"),
            _ => Self::new(phase, "transport"),
        }
    }

    fn graph(error: Error) -> Self {
        match error {
            Error::Session(error) => Self::session("resolve", error),
            _ => Self::new("resolve", "invalid_response"),
        }
    }
}

fn decoded_path(path: &str) -> Option<Vec<String>> {
    let path = path.trim_end_matches('/').strip_prefix('/').unwrap_or("");
    if path.is_empty() {
        return Some(Vec::new());
    }
    path.split('/')
        .map(|encoded| {
            let decoded = percent_decode_str(encoded).decode_utf8().ok()?;
            if decoded.is_empty()
                || decoded == "."
                || decoded == ".."
                || decoded
                    .chars()
                    .any(|c| matches!(c, '/' | '\\') || c.is_control())
            {
                return None;
            }
            Some(decoded.into_owned())
        })
        .collect()
}

fn target_failure(reason: &'static str) -> FolderColorFailure {
    FolderColorFailure::new("resolve", reason)
}

fn stamp_request(
    parent: &DriveFolder,
    entry: &DriveEntry,
    fresh: &Value,
    fresh_parent: &Value,
    tenant: Option<&str>,
    color: u8,
) -> std::result::Result<(Request, Scope), FolderColorFailure> {
    if folder_color_name(color).is_none()
        || !entry.is_folder()
        || entry.drive_id != parent.drive_id
        || entry.id == parent.item_id
        || entry.id.is_empty()
        || parent.drive_id.is_empty()
        || parent.item_id.is_empty()
    {
        return Err(target_failure("invalid_target"));
    }
    let field = |key| target_failure(key);
    let id = fresh["id"]
        .as_str()
        .ok_or_else(|| field("missing_item_id"))?;
    let name = fresh["name"]
        .as_str()
        .ok_or_else(|| field("missing_item_name"))?;
    let drive = fresh["parentReference"]["driveId"]
        .as_str()
        .ok_or_else(|| field("missing_drive_id"))?;
    let parent_id = fresh["parentReference"]["id"]
        .as_str()
        .ok_or_else(|| field("missing_parent_id"))?;
    if id != entry.id
        || name != entry.name
        || !fresh["folder"].is_object()
        || fresh["root"].is_object()
        || drive != parent.drive_id
        || parent_id != parent.item_id
        || fresh_parent["id"].as_str() != Some(parent.item_id.as_str())
        || !fresh_parent["folder"].is_object()
    {
        return Err(target_failure("stale_identity"));
    }
    let ids = &fresh["sharepointIds"];
    if let Some(tenant) = tenant {
        let item_tenant = ids["tenantId"]
            .as_str()
            .ok_or_else(|| field("missing_tenant_id"))?;
        if !item_tenant.eq_ignore_ascii_case(tenant) {
            return Err(target_failure("tenant_mismatch"));
        }
    }
    let site_url = ids["siteUrl"]
        .as_str()
        .ok_or_else(|| field("missing_site_url"))?;
    let item_url = fresh["webUrl"]
        .as_str()
        .ok_or_else(|| field("missing_item_url"))?;
    let parent_web_url = fresh_parent["webUrl"]
        .as_str()
        .ok_or_else(|| field("missing_parent_url"))?;
    let mut site = sharepoint_site_url(site_url).ok_or_else(|| field("invalid_site_url"))?;
    let item = sharepoint_site_url(item_url).ok_or_else(|| field("invalid_item_url"))?;
    let parent_url =
        sharepoint_site_url(parent_web_url).ok_or_else(|| field("invalid_parent_url"))?;
    if site.origin() != item.origin() || site.origin() != parent_url.origin() {
        return Err(target_failure("origin_mismatch"));
    }
    let site_path = decoded_path(site.path()).ok_or_else(|| field("invalid_site_path"))?;
    let item_path = decoded_path(item.path()).ok_or_else(|| field("invalid_item_path"))?;
    let parent_path =
        decoded_path(parent_url.path()).ok_or_else(|| field("invalid_parent_path"))?;
    if !parent_path.starts_with(&site_path)
        || item_path.len() != parent_path.len() + 1
        || !item_path.starts_with(&parent_path)
        || item_path.last() != Some(&entry.name)
    {
        return Err(target_failure("path_mismatch"));
    }
    // OData string literal, then URL encoding exactly once; names may contain apostrophes,
    // percent signs, Unicode and #. Never take the target URL from the stale listing.
    let server_path = format!("/{}", item_path.join("/"));
    let alias = format!("'{}'", server_path.replace('\'', "''"));
    let query = format!("@a1={}", utf8_percent_encode(&alias, NON_ALPHANUMERIC));
    let resource = site.origin().ascii_serialization();
    let endpoint = format!(
        "{}/_api/foldercoloring/stampcolor(DecodedUrl=@a1)",
        site.path().trim_end_matches('/')
    );
    site.set_path(&endpoint);
    site.set_query(Some(&query));
    let mut request = Request::with_body(
        Method::Post,
        site.as_str(),
        json!({
            "coloringInformation": {
                "__metadata": {"type": "SP.FolderColoringInformation"},
                "ColorHex": color.to_string()
            }
        }),
    );
    request.no_redirects = true;
    request.no_retries = true;
    request.headers = vec![
        (
            "Content-Type".into(),
            "application/json;odata=verbose".into(),
        ),
        ("Accept".into(), "application/json;odata=verbose".into()),
    ];
    // Existing session only, with the resource's already-consented grant. No separate app,
    // additional consent, Graph token forwarding or browser credential handling.
    Ok((request, Scope::new(resource, ".default")))
}

impl Graph {
    pub async fn set_library_folder_color(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        color: u8,
        phase: &(dyn Fn(&'static str, Option<u16>) + Send + Sync),
    ) -> std::result::Result<(), FolderColorFailure> {
        phase("resolve", None);
        if !entry.is_folder()
            || entry.drive_id != parent.drive_id
            || entry.id == parent.item_id
            || folder_color_name(color).is_none()
        {
            return Err(FolderColorFailure::new("resolve", "invalid_target"));
        }
        let parent_url = format!(
            "{}?$select=id,folder,webUrl",
            urls::drive_item(&parent.drive_id, &parent.item_id)
        );
        let fresh_parent = self
            .get(&parent_url, &Scope::graph(FILES_SCOPE))
            .await
            .map_err(FolderColorFailure::graph)?;
        let url = format!(
            "{}?$select=id,name,folder,root,parentReference,webUrl,sharepointIds",
            urls::drive_item(&parent.drive_id, &entry.id)
        );
        let fresh = self
            .get(&url, &Scope::graph(FILES_SCOPE))
            .await
            .map_err(FolderColorFailure::graph)?;
        let (request, scope) = stamp_request(
            parent,
            entry,
            &fresh,
            &fresh_parent,
            self.session().tenant(),
            color,
        )?;
        phase("stamp", None);
        let answer = self
            .session()
            .send(request, &scope)
            .await
            .map_err(|error| FolderColorFailure::session("stamp", error))?;
        phase("accepted", Some(answer.status));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (DriveFolder, DriveEntry, Value, Value) {
        let parent = DriveFolder {
            drive_id: "drive".into(),
            item_id: "parent".into(),
        };
        let entry: DriveEntry = serde_json::from_value(json!({
            "id": "item", "name": "L'été #100%", "folder": {},
            "parentReference": {"driveId": "drive"}
        }))
        .unwrap();
        let body = json!({
            "id": "item", "name": "L'été #100%", "folder": {},
            "parentReference": {"driveId": "drive", "id": "parent"},
            "webUrl": "https://example.sharepoint.com/sites/demo/Documents/L'%C3%A9t%C3%A9%20%23100%25",
            "sharepointIds": {"tenantId": "tenant", "siteUrl": "https://example.sharepoint.com/sites/demo"}
        });
        let parent_body = json!({"id": "parent", "folder": {}, "webUrl": "https://example.sharepoint.com/sites/demo/Documents"});
        (parent, entry, body, parent_body)
    }

    #[test]
    fn exact_palette_and_odata_alias() {
        let (parent, entry, body, parent_body) = fixture();
        for index in 0..16 {
            let (request, scope) =
                stamp_request(&parent, &entry, &body, &parent_body, Some("tenant"), index).unwrap();
            assert!(request.no_redirects);
            assert!(request.no_retries);
            assert!(!request.anonymous);
            assert_eq!(request.method, Method::Post);
            assert_eq!(scope.resource, "https://example.sharepoint.com");
            assert_eq!(scope.name, ".default");
            let (path, query) = request.url.split_once("?@a1=").unwrap();
            assert_eq!(
                path,
                "https://example.sharepoint.com/sites/demo/_api/foldercoloring/stampcolor(DecodedUrl=@a1)"
            );
            assert_eq!(
                percent_decode_str(query).decode_utf8().unwrap(),
                "'/sites/demo/Documents/L''été #100%'"
            );
            assert_eq!(
                request.body.unwrap()["coloringInformation"]["ColorHex"],
                json!(index.to_string())
            );
        }
        assert_eq!(folder_color_name(10), Some("lightOrange"));
        assert!(stamp_request(&parent, &entry, &body, &parent_body, Some("tenant"), 16).is_err());
    }

    #[test]
    fn rejects_wrong_tenant_parent_host_path_and_root() {
        let (parent, entry, body, parent_body) = fixture();
        assert_eq!(
            stamp_request(&parent, &entry, &body, &parent_body, Some("other"), 0)
                .unwrap_err()
                .reason,
            "tenant_mismatch"
        );
        for (pointer, value) in [
            ("/parentReference/id", json!("other")),
            ("/id", json!("other")),
            ("/name", json!("other")),
            ("/folder", Value::Null),
            (
                "/webUrl",
                json!(
                    "https://other.sharepoint.com/sites/demo/Documents/L'%C3%A9t%C3%A9%20%23100%25"
                ),
            ),
            (
                "/webUrl",
                json!(
                    "https://example.sharepoint.com/sites/demoevil/Documents/L'%C3%A9t%C3%A9%20%23100%25"
                ),
            ),
            (
                "/webUrl",
                json!(
                    "https://example.sharepoint.com/sites/demo/Documents/L'%C3%A9t%C3%A9%20%23100%25?x=y"
                ),
            ),
            (
                "/sharepointIds/siteUrl",
                json!("https://example.invalid/sites/demo"),
            ),
        ] {
            let mut altered = body.clone();
            *altered.pointer_mut(pointer).unwrap() = value;
            assert!(
                stamp_request(&parent, &entry, &altered, &parent_body, Some("tenant"), 0).is_err(),
                "{pointer}"
            );
        }
        let mut missing = body.clone();
        missing["sharepointIds"]["siteUrl"] = Value::Null;
        assert_eq!(
            stamp_request(&parent, &entry, &missing, &parent_body, Some("tenant"), 0)
                .unwrap_err()
                .reason,
            "missing_site_url"
        );
        let mut wrong_parent = parent_body.clone();
        wrong_parent["webUrl"] = json!("https://example.sharepoint.com/sites/demo/Other");
        assert!(stamp_request(&parent, &entry, &body, &wrong_parent, Some("tenant"), 0).is_err());
        let mut root = body.clone();
        root["root"] = json!({});
        assert!(stamp_request(&parent, &entry, &root, &parent_body, Some("tenant"), 0).is_err());
    }

    #[test]
    fn diagnostic_never_carries_response_payload() {
        let failed = FolderColorFailure::session(
            "stamp",
            session::Error::api(
                403,
                "https://example.invalid/private",
                json!({"message": "sensitive"}),
            ),
        );
        assert_eq!(failed.reason, "authorization");
        assert_eq!(failed.status, Some(403));
        assert!(!format!("{failed:?}").contains("sensitive"));
    }
}
