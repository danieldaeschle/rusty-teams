use std::time::Duration;
mod folder_manifest;
pub use folder_manifest::{
    FolderDownloadError, FolderDownloadOperation, FolderPublicationGuard, LibraryFolderManifest,
    LibraryManifestError, LibraryManifestItem, LibraryManifestKind,
};

use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use serde_json::json;
use session::{Method, Request, Scope};

use crate::client::Graph;
use crate::error::{Error, Result};
use crate::files::{DriveFolder, FILES_SCOPE};
use crate::urls;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "RawEntry")]
pub struct DriveEntry {
    pub drive_id: String,
    pub id: String,
    pub name: String,
    pub web_url: String,
    pub size: u64,
    pub modified_at: Option<DateTime<Utc>>,
    pub modified_by: Option<String>,
    pub child_count: Option<u64>,
    pub folder_color: Option<u8>,
    pub download_url: Option<String>,
    pub parent_item_id: Option<String>,
    pub e_tag: Option<String>,
}

impl DriveEntry {
    pub fn is_folder(&self) -> bool {
        self.child_count.is_some()
    }

    fn fill_missing_drive_id(&mut self, drive_id: &str) {
        if self.drive_id.is_empty() {
            self.drive_id.push_str(drive_id);
        }
    }

    /// Only actual children with a specific version can be mutated, not linked aliases or the root.
    pub fn can_modify_in(&self, parent: &DriveFolder) -> bool {
        !self.id.is_empty()
            && !parent.item_id.is_empty()
            && !parent.drive_id.is_empty()
            && self.id != parent.item_id
            && self.drive_id == parent.drive_id
            && self.parent_item_id.as_deref() == Some(parent.item_id.as_str())
            && self.e_tag.as_deref().is_some_and(|tag| {
                !tag.trim().is_empty() && tag.trim() != "*" && !tag.contains(['\r', '\n'])
            })
    }

    pub fn folder(&self) -> DriveFolder {
        DriveFolder {
            drive_id: self.drive_id.clone(),
            item_id: self.id.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEntry {
    id: String,
    name: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    size: u64,
    last_modified_date_time: Option<DateTime<Utc>>,
    last_modified_by: Option<RawActor>,
    folder: Option<RawFolder>,
    decorator: Option<serde_json::Value>,
    list_item: Option<serde_json::Value>,
    #[serde(default, rename = "@microsoft.graph.downloadUrl")]
    download_url: Option<String>,
    parent_reference: Option<RawParent>,
    e_tag: Option<String>,
    remote_item: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct RawActor {
    user: Option<RawIdentity>,
    application: Option<RawIdentity>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIdentity {
    display_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFolder {
    #[serde(default)]
    child_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawParent {
    drive_id: Option<String>,
    id: Option<String>,
}

// SharePoint's observed _ColorHex field is a palette index, not an arbitrary RGB value.
const FOLDER_COLOR_NAMES: [&str; 16] = [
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

fn stored_folder_color(list_item: &serde_json::Value) -> Option<u8> {
    let value = list_item.get("fields")?.get("_ColorHex")?;
    let index = match value {
        serde_json::Value::String(value) => value.parse::<u8>().ok()?,
        _ => u8::try_from(value.as_u64()?).ok()?,
    };
    (usize::from(index) < FOLDER_COLOR_NAMES.len()).then_some(index)
}

fn decorated_folder_color(decorator: &serde_json::Value) -> Option<u8> {
    let name = decorator.get("iconColor")?.as_str()?;
    let name = if name.eq_ignore_ascii_case("grey") {
        "gray"
    } else {
        name
    };
    FOLDER_COLOR_NAMES
        .iter()
        .position(|color| color.eq_ignore_ascii_case(name))
        .and_then(|index| u8::try_from(index).ok())
}

// Reuse the unexpanded listing when the optional metadata query is unsupported.
// Do not turn authentication or throttling failures, or a foreign next link, into extra requests.
fn can_retry_plain_listing(error: &Error) -> bool {
    match error {
        Error::Session(session::Error::Api {
            status: 400 | 403 | 404 | 405 | 422 | 500..=599,
            ..
        })
        | Error::Parse(_) => true,
        Error::Session(error) => error.is_native_request_timeout(),
        _ => false,
    }
}

impl From<RawEntry> for DriveEntry {
    fn from(raw: RawEntry) -> Self {
        let modified_by = raw.last_modified_by.and_then(|actor| {
            actor
                .user
                .or(actor.application)
                .and_then(|identity| identity.display_name)
        });
        let parent_item_id = raw
            .parent_reference
            .as_ref()
            .and_then(|parent| parent.id.clone());
        let e_tag = if raw.remote_item.is_none() {
            raw.e_tag
        } else {
            None
        };
        let folder_color = if raw.folder.is_some() {
            raw.list_item
                .as_ref()
                .and_then(stored_folder_color)
                .or_else(|| raw.decorator.as_ref().and_then(decorated_folder_color))
        } else {
            None
        };
        DriveEntry {
            drive_id: raw
                .parent_reference
                .and_then(|parent| parent.drive_id)
                .unwrap_or_default(),
            id: raw.id,
            name: raw.name,
            web_url: raw.web_url,
            size: raw.size,
            modified_at: raw.last_modified_date_time,
            modified_by,
            child_count: raw.folder.map(|folder| folder.child_count),
            folder_color,
            download_url: raw.download_url.filter(|url| !url.is_empty()),
            parent_item_id,
            e_tag,
        }
    }
}

fn mutation_request(
    parent: &DriveFolder,
    entry: &DriveEntry,
    name: Option<&str>,
) -> Result<Request> {
    if !entry.can_modify_in(parent) {
        return Err(Error::LibraryItemChanged);
    }
    let body = name.map(|name| json!({"name": name}));
    Ok(Request {
        method: if body.is_some() {
            Method::Patch
        } else {
            Method::Delete
        },
        body,
        headers: vec![(
            "If-Match".into(),
            entry.e_tag.clone().ok_or(Error::LibraryItemChanged)?,
        )],
        ..Request::get(urls::drive_item(&parent.drive_id, &entry.id))
    })
}

fn same_library_version(parent: &DriveFolder, listed: &DriveEntry, current: &DriveEntry) -> bool {
    listed.can_modify_in(parent)
        && current.can_modify_in(parent)
        && current.id == listed.id
        && current.name == listed.name
        && current.e_tag == listed.e_tag
}

/// SharePoint's own page sends this request; Graph has none. The body and headers are its older
/// verbose JSON.
fn folder_color_request(item: &serde_json::Value, color: u8) -> Option<(Request, Scope)> {
    let site = item.pointer("/sharepointIds/siteUrl")?.as_str()?;
    let site = url::Url::parse(site).ok()?;
    let folder = url::Url::parse(item.get("webUrl")?.as_str()?).ok()?;
    if site.scheme() != "https" || site.origin() != folder.origin() {
        return None;
    }
    let path = percent_encoding::percent_decode_str(folder.path())
        .decode_utf8()
        .ok()?;
    let origin = site.origin().ascii_serialization();
    let mut request = Request::with_body(
        Method::Post,
        format!(
            "{origin}{}/_api/foldercoloring/stampcolor(DecodedUrl=@a1)?@a1=%27{}%27",
            site.path().trim_end_matches('/'),
            utf8_percent_encode(&path.replace('\'', "''"), NON_ALPHANUMERIC)
        ),
        json!({"coloringInformation": {
            "__metadata": {"type": "SP.FolderColoringInformation"},
            "ColorHex": color.to_string(),
        }}),
    );
    request.headers = ["Content-Type", "Accept"]
        .map(|name| (name.to_owned(), "application/json;odata=verbose".to_owned()))
        .into();
    Some((request, Scope::new(origin, ".default")))
}

/// Seconds between the looks for a finished copy, two minutes in all.
const COPY_CHECKS: [u64; 12] = [0, 1, 2, 3, 5, 8, 11, 15, 15, 20, 20, 20];

impl Graph {
    /// Graph DELETE of a driveItem sends it to the SharePoint recycle bin.
    /// PATCH updates only the name. Never use a path or a wildcard version for a mutation.
    pub async fn change_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        name: Option<&str>,
    ) -> Result<()> {
        self.change_library_item_inner(parent, entry, name, None)
            .await
            .map(|_| ())
    }

    /// `color` is an index of SharePoint's palette, as in `DriveEntry::folder_color`.
    pub async fn set_library_folder_color(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        color: u8,
    ) -> Result<()> {
        if !entry.is_folder() || !entry.can_modify_in(parent) {
            return Err(Error::LibraryItemChanged);
        }
        let url = urls::drive_item_for_color(&parent.drive_id, &entry.id);
        let raw = self.get(&url, &Scope::graph(FILES_SCOPE)).await?;
        let current: DriveEntry = serde_json::from_value(raw.clone())?;
        if !same_library_version(parent, entry, &current) {
            return Err(Error::LibraryItemChanged);
        }
        let (request, scope) =
            folder_color_request(&raw, color).ok_or(Error::LibraryItemChanged)?;
        self.session().send(request, &scope).await?;
        Ok(())
    }

    /// Move an item within the same drive to `destination`, verifying its version first.
    pub async fn move_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        destination: &DriveFolder,
    ) -> Result<()> {
        if !entry.can_modify_in(parent)
            || destination.item_id.is_empty()
            || destination.item_id == parent.item_id
            || destination.item_id == entry.id
        {
            return Err(Error::LibraryItemChanged);
        }
        if destination.drive_id != parent.drive_id {
            return Err(Error::Upload(
                "moving across different libraries is not supported".into(),
            ));
        }
        let e_tag = entry.e_tag.clone().ok_or(Error::LibraryItemChanged)?;
        let url = urls::drive_item(&parent.drive_id, &entry.id);
        let scope = Scope::graph(FILES_SCOPE);
        let raw = self.get(&url, &scope).await?;
        let current: DriveEntry = serde_json::from_value(raw)?;
        if !same_library_version(parent, entry, &current) {
            return Err(Error::LibraryItemChanged);
        }
        let request = Request {
            method: Method::Patch,
            body: Some(json!({
                "parentReference": {
                    "driveId": destination.drive_id,
                    "id": destination.item_id,
                }
            })),
            headers: vec![("If-Match".into(), e_tag)],
            ..Request::get(url)
        };
        self.session().send(request, &scope).await?;
        Ok(())
    }

    /// Copy an item to `destination` (same drive or cross-drive). Graph only takes the order and
    /// copies later, so this waits until the copy is there.
    pub async fn copy_library_item(
        &self,
        entry: &DriveEntry,
        destination: &DriveFolder,
    ) -> Result<()> {
        if entry.drive_id.is_empty()
            || entry.id.is_empty()
            || destination.drive_id.is_empty()
            || destination.item_id.is_empty()
            || destination.item_id == entry.id
        {
            return Err(Error::LibraryItemChanged);
        }
        // The order itself is taken either way, and fails later without telling.
        if (self.find_folder_item(destination, &entry.name).await?).is_some() {
            return Err(Error::LibraryNameTaken);
        }
        let request = Request::with_body(
            Method::Post,
            urls::drive_item_copy(&entry.drive_id, &entry.id),
            json!({
                "parentReference": {
                    "driveId": destination.drive_id,
                    "id": destination.item_id,
                }
            }),
        );
        self.session()
            .send(request, &Scope::graph(FILES_SCOPE))
            .await?;
        for wait in COPY_CHECKS {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            // A failed look says nothing about the copy.
            if let Ok(Some(_)) = self.find_folder_item(destination, &entry.name).await {
                return Ok(());
            }
        }
        Err(Error::LibraryMutationUnconfirmed)
    }

    /// Batch deletion is for files only. A cancellation observed before
    /// submission returns false without sending a DELETE. Once submitted,
    /// await the actual result instead of claiming the operation was undone.
    pub async fn delete_library_file_guarded(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        cancelled: &AtomicBool,
    ) -> Result<bool> {
        if entry.is_folder() {
            return Err(Error::LibraryItemChanged);
        }
        self.change_library_item_inner(parent, entry, None, Some(cancelled))
            .await
    }

    async fn change_library_item_inner(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        name: Option<&str>,
        cancelled: Option<&AtomicBool>,
    ) -> Result<bool> {
        let request = mutation_request(parent, entry, name)?;
        let is_cancelled = || cancelled.is_some_and(|flag| flag.load(Ordering::Acquire));
        if is_cancelled() {
            return Ok(false);
        }
        let scope = Scope::graph(FILES_SCOPE);
        let raw = self.get(&request.url, &scope).await?;
        // A missing folder facet on the cached row is not proof of a file.
        // For guarded batch deletion require the fresh Graph response to be a
        // real file, not a folder, package, link, or unknown item type.
        if cancelled.is_some()
            && (!raw.get("file").is_some_and(serde_json::Value::is_object)
                || raw.get("folder").is_some_and(|facet| !facet.is_null())
                || raw.get("package").is_some_and(|facet| !facet.is_null()))
        {
            return Err(Error::LibraryItemChanged);
        }
        let current: DriveEntry = serde_json::from_value(raw)?;
        if !same_library_version(parent, entry, &current) {
            return Err(Error::LibraryItemChanged);
        }
        // Navigation can occur while the preflight GET is in flight.
        // This is a submission checkpoint, not an atomic transport guarantee.
        if is_cancelled() {
            return Ok(false);
        }
        let response = self.session().send(request, &scope).await?;
        // DELETE is documented as returning 204. Do not count an unexpected
        // 2xx (especially 202 Accepted) as a confirmed removed file.
        if cancelled.is_some() && response.status != 204 {
            return Err(Error::LibraryMutationUnconfirmed);
        }
        Ok(true)
    }

    pub async fn channel_files_root(&self, team_id: &str, channel_id: &str) -> Result<DriveEntry> {
        let body = self
            .get(
                &urls::channel_files_folder(team_id, channel_id),
                &Scope::graph(FILES_SCOPE),
            )
            .await?;
        let entry: DriveEntry = serde_json::from_value(body)?;
        if entry.drive_id.is_empty() {
            return Err(Error::Upload("the channel folder has no drive".into()));
        }
        Ok(entry)
    }

    pub async fn list_children(&self, folder: &DriveFolder) -> Result<Vec<DriveEntry>> {
        let mut entries: Vec<DriveEntry> = self
            .get_all(
                &urls::folder_children(&folder.drive_id, &folder.item_id),
                Scope::graph(FILES_SCOPE),
            )
            .await?;
        for entry in &mut entries {
            entry.fill_missing_drive_id(&folder.drive_id);
        }
        Ok(entries)
    }

    /// Channel library display only: the general cloud picker keeps its existing query.
    pub async fn list_library_children(&self, folder: &DriveFolder) -> Result<Vec<DriveEntry>> {
        let mut entries: Vec<DriveEntry> = match self
            .get_all(
                &urls::folder_children_with_colors(&folder.drive_id, &folder.item_id),
                Scope::graph(FILES_SCOPE),
            )
            .await
        {
            Ok(entries) => entries,
            Err(error) if can_retry_plain_listing(&error) => {
                return self.list_children(folder).await;
            }
            Err(error) => return Err(error),
        };
        for entry in &mut entries {
            entry.fill_missing_drive_id(&folder.drive_id);
        }
        Ok(entries)
    }

    pub async fn create_folder(
        &self,
        parent: &DriveFolder,
        name: &str,
        rename_on_conflict: bool,
    ) -> Result<DriveEntry> {
        let answer = self
            .session()
            .request(
                Method::Post,
                &urls::folder_create(&parent.drive_id, &parent.item_id),
                &Scope::graph(FILES_SCOPE),
                Some(new_folder(name, rename_on_conflict)),
            )
            .await?;
        let mut entry: DriveEntry = serde_json::from_value(answer.body)?;
        entry.fill_missing_drive_id(&parent.drive_id);
        Ok(entry)
    }

    /// <https://learn.microsoft.com/graph/api/driveitem-list-versions>, newest first.
    pub async fn list_library_item_versions(
        &self,
        entry: &DriveEntry,
    ) -> Result<Vec<DriveItemVersion>> {
        if entry.is_folder() || entry.drive_id.is_empty() || entry.id.is_empty() {
            return Err(Error::LibraryItemChanged);
        }
        let url = urls::drive_item_versions(&entry.drive_id, &entry.id);
        let versions: Vec<RawDriveItemVersion> =
            self.get_all(&url, Scope::graph(FILES_SCOPE)).await?;
        Ok(versions.into_iter().map(DriveItemVersion::from).collect())
    }

    /// <https://learn.microsoft.com/graph/api/driveitemversion-get>
    pub async fn library_item_version(
        &self,
        drive_id: &str,
        item_id: &str,
        version_id: &str,
    ) -> Result<DriveItemVersion> {
        let url = urls::drive_item_version(drive_id, item_id, version_id);
        let raw = self.get(&url, &Scope::graph(FILES_SCOPE)).await?;
        Ok(serde_json::from_value::<RawDriveItemVersion>(raw)?.into())
    }

    /// <https://learn.microsoft.com/graph/api/driveitemversion-restoreversion>: the old content
    /// becomes a new version, and all others stay.
    pub async fn restore_library_item_version(
        &self,
        folder: &DriveFolder,
        entry: &DriveEntry,
        version_id: &str,
    ) -> Result<()> {
        if entry.is_folder() || !entry.can_modify_in(folder) || version_id.trim().is_empty() {
            return Err(Error::LibraryItemChanged);
        }
        let scope = Scope::graph(FILES_SCOPE);
        let item_url = urls::drive_item(&folder.drive_id, &entry.id);
        let raw = self.get(&item_url, &scope).await?;
        let current: DriveEntry = serde_json::from_value(raw)?;
        if !same_library_version(folder, entry, &current) {
            return Err(Error::LibraryItemChanged);
        }
        let url = urls::drive_item_version_restore(&folder.drive_id, &entry.id, version_id);
        self.session()
            .send(Request::with_body(Method::Post, url, json!({})), &scope)
            .await?;
        Ok(())
    }

    /// <https://learn.microsoft.com/graph/api/driveitem-createlink>
    pub async fn create_library_sharing_link(
        &self,
        folder: &DriveFolder,
        entry: &DriveEntry,
        link_type: ShareLinkType,
        scope_kind: ShareLinkScope,
    ) -> Result<DrivePermission> {
        if !entry.can_modify_in(folder) {
            return Err(Error::LibraryItemChanged);
        }
        let scope = Scope::graph(FILES_SCOPE);
        let item_url = urls::drive_item(&folder.drive_id, &entry.id);
        let raw = self.get(&item_url, &scope).await?;
        let current: DriveEntry = serde_json::from_value(raw)?;
        if !same_library_version(folder, entry, &current) {
            return Err(Error::LibraryItemChanged);
        }
        let url = urls::drive_item_create_link(&folder.drive_id, &entry.id);
        let body = json!({
            "type": link_type.as_str(),
            "scope": scope_kind.as_str(),
        });
        let created = self
            .session()
            .send(Request::with_body(Method::Post, url, body), &scope)
            .await?;
        Ok(serde_json::from_value::<RawDrivePermission>(created.body)?.into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareLinkType {
    View,
    Edit,
}

impl ShareLinkType {
    pub fn as_str(self) -> &'static str {
        match self {
            ShareLinkType::View => "view",
            ShareLinkType::Edit => "edit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareLinkScope {
    Organization,
    Anonymous,
}

impl ShareLinkScope {
    pub fn as_str(self) -> &'static str {
        match self {
            ShareLinkScope::Organization => "organization",
            ShareLinkScope::Anonymous => "anonymous",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrivePermission {
    pub id: String,
    pub roles: Vec<String>,
    pub link_type: Option<String>,
    pub link_scope: Option<String>,
    pub link_url: Option<String>,
    pub granted_to: Vec<String>,
    pub inherited: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDrivePermission {
    id: String,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    link: Option<RawSharingLink>,
    #[serde(default)]
    granted_to_v2: Option<RawSharePointIdentitySet>,
    #[serde(default)]
    granted_to_identities_v2: Vec<RawSharePointIdentitySet>,
    #[serde(default)]
    inherited_from: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSharingLink {
    #[serde(rename = "type", default)]
    link_type: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    web_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSharePointIdentitySet {
    #[serde(default)]
    user: Option<RawSharePointIdentity>,
    #[serde(default)]
    site_user: Option<RawSharePointIdentity>,
    #[serde(default)]
    group: Option<RawSharePointIdentity>,
    #[serde(default)]
    site_group: Option<RawSharePointIdentity>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSharePointIdentity {
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    email: Option<String>,
}

fn identity_label(set: RawSharePointIdentitySet) -> Option<String> {
    let id = set
        .user
        .or(set.site_user)
        .or(set.group)
        .or(set.site_group)?;
    id.display_name
        .filter(|s| !s.trim().is_empty())
        .or_else(|| id.email.filter(|s| !s.trim().is_empty()))
}

impl From<RawDrivePermission> for DrivePermission {
    fn from(raw: RawDrivePermission) -> Self {
        let mut granted_to = Vec::new();
        if let Some(single) = raw.granted_to_v2
            && let Some(label) = identity_label(single)
        {
            granted_to.push(label);
        }
        for identity in raw.granted_to_identities_v2 {
            if let Some(label) = identity_label(identity)
                && !granted_to.contains(&label)
            {
                granted_to.push(label);
            }
        }
        let (link_type, link_scope, link_url) = match raw.link {
            Some(link) => (link.link_type, link.scope, link.web_url),
            None => (None, None, None),
        };
        DrivePermission {
            id: raw.id,
            roles: raw.roles,
            link_type,
            link_scope,
            link_url,
            granted_to,
            inherited: raw.inherited_from.is_some(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveItemVersion {
    pub id: String,
    pub modified_at: Option<DateTime<Utc>>,
    pub modified_by: Option<String>,
    pub size: Option<u64>,
    pub download_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDriveItemVersion {
    id: String,
    #[serde(default)]
    last_modified_date_time: Option<DateTime<Utc>>,
    #[serde(default)]
    last_modified_by: Option<RawActor>,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default, rename = "@microsoft.graph.downloadUrl")]
    download_url: Option<String>,
}

impl From<RawDriveItemVersion> for DriveItemVersion {
    fn from(raw: RawDriveItemVersion) -> Self {
        DriveItemVersion {
            id: raw.id,
            modified_at: raw.last_modified_date_time,
            modified_by: raw
                .last_modified_by
                .and_then(|actor| actor.user.or(actor.application))
                .and_then(|u| u.display_name),
            size: raw.size,
            download_url: raw.download_url,
        }
    }
}

/// <https://learn.microsoft.com/graph/api/driveitem-post-children>
fn new_folder(name: &str, rename_on_conflict: bool) -> serde_json::Value {
    json!({
        "name": name,
        "folder": {},
        "@microsoft.graph.conflictBehavior": if rename_on_conflict { "rename" } else { "fail" },
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use session::Scope;

    use super::*;
    use crate::page::Page;

    fn page(body: serde_json::Value) -> Page<DriveEntry> {
        Page::parse(body, Scope::graph(FILES_SCOPE)).unwrap()
    }

    fn listed_item() -> (DriveFolder, DriveEntry) {
        let parent = DriveFolder {
            drive_id: "drive".into(),
            item_id: "parent".into(),
        };
        let entry = serde_json::from_value(json!({
            "id": "item", "name": "Report.docx", "eTag": "\"version\"",
            "parentReference": { "driveId": "drive", "id": "parent" }
        }))
        .unwrap();
        (parent, entry)
    }

    #[test]
    fn a_new_folder_never_replaces_one_of_the_same_name() {
        for (rename, behavior) in [(true, "rename"), (false, "fail")] {
            assert_eq!(
                new_folder("Specs", rename),
                json!({
                    "name": "Specs",
                    "folder": {},
                    "@microsoft.graph.conflictBehavior": behavior
                })
            );
        }
    }

    struct MutationTab(session::TabControl);
    impl session::Transport for MutationTab {
        fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
            Box::pin(async { Ok(()) })
        }

        fn open(
            &self,
            app: session::App,
            with_events: bool,
        ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
            assert_eq!(app, session::App::Teams);
            assert!(!with_events);
            Box::pin(async { Ok(Some((self.0.clone(), None))) })
        }

        fn wake(&self, _app: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            panic!("mutation fixture must not reload the app")
        }

        fn diagnose(
            &self,
            _apps: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            panic!("mutation fixture must not diagnose a login")
        }
    }

    #[test]
    fn folder_color_metadata_prefers_known_stored_palette_index() {
        for (index, name) in FOLDER_COLOR_NAMES.iter().enumerate() {
            let item = json!({"fields": {"_ColorHex": index.to_string()}});
            assert_eq!(stored_folder_color(&item), Some(index as u8));
            assert_eq!(
                decorated_folder_color(&json!({"iconColor": name})),
                Some(index as u8)
            );
        }
        assert_eq!(
            stored_folder_color(&json!({"fields":{"_ColorHex":""}})),
            None
        );
        assert_eq!(
            stored_folder_color(&json!({"fields":{"_ColorHex":5}})),
            Some(5)
        );
        for value in [
            json!(-1),
            json!(16),
            json!("unknown"),
            json!("#ff0000"),
            json!(null),
            json!({}),
        ] {
            assert_eq!(
                stored_folder_color(&json!({"fields":{"_ColorHex":value}})),
                None
            );
        }
        assert_eq!(
            decorated_folder_color(&json!({"iconColor":"grey"})),
            Some(8)
        );
        assert_eq!(
            decorated_folder_color(&json!({"iconColor":"futureColor"})),
            None
        );
        let entries = page(json!({"value": [
            {"id":"a","name":"Folder","folder":{},"listItem":{"fields":{"_ColorHex":"5"}},"decorator":{"iconColor":"darkRed"}},
            {"id":"b","name":"Other","folder":{},"listItem":{"fields":{"_ColorHex":"invalid"}},"decorator":{"iconColor":"darkRed"}},
            {"id":"c","name":"File.pdf","listItem":{"fields":{"_ColorHex":"5"}},"decorator":{"iconColor":"darkRed"}},
            {"id":"d","name":"Uncolored","folder":{},"listItem":{"fields":{"_ColorHex":""}}},
            {"id":"e","name":"Decorated","folder":{},"listItem":{"fields":{"_ColorHex":""}},"decorator":{"iconColor":"darkRed"}},
            {"id":"f","name":"Plain","folder":{}}
        ]})).items;
        assert_eq!(entries[0].folder_color, Some(5));
        assert_eq!(entries[1].folder_color, Some(1));
        assert_eq!(entries[2].folder_color, None);
        assert_eq!(entries[3].folder_color, None);
        assert_eq!(entries[4].folder_color, Some(1));
        assert_eq!(entries[5].folder_color, None);
    }

    #[test]
    fn folder_color_fallback_does_not_retry_authentication_throttling_or_foreign_links() {
        for status in [400, 403, 404, 405, 422, 500, 503] {
            assert!(can_retry_plain_listing(
                &session::Error::api(status, "url", json!({})).into()
            ));
        }
        for status in [401, 429] {
            assert!(!can_retry_plain_listing(
                &session::Error::api(status, "url", json!({})).into()
            ));
        }
        for timeout in [
            "request timed out: error sending request: operation timed out",
            "no answer within 20 s",
        ] {
            assert!(can_retry_plain_listing(
                &session::Error::api(0, "url", json!(timeout)).into()
            ));
        }
        for unrelated in [
            "operation timed out",
            "not connected: operation timed out",
            "error sending request: connection reset",
            "no answer within nonsense s",
        ] {
            assert!(!can_retry_plain_listing(
                &session::Error::api(0, "url", json!(unrelated)).into()
            ));
        }
        assert!(!can_retry_plain_listing(
            &session::Error::api(
                0,
                "url",
                json!("refused: credentials only go to Microsoft hosts over https")
            )
            .into()
        ));
        assert!(!can_retry_plain_listing(&Error::ForeignNextLink));
    }

    async fn color_listing_fixture(
        responses: Vec<(bool, u16, serde_json::Value)>,
    ) -> Result<Vec<DriveEntry>> {
        let (parent, _) = listed_item();
        let mut tab = session::TabChannel::new(false);
        let session = session::Session::with_transport(
            std::sync::Arc::new(MutationTab(tab.control.clone())),
            session::SessionConfig {
                native_http: false,
                apps: &[session::App::Teams],
                ..session::SessionConfig::default()
            },
        )
        .await
        .unwrap();
        let graph = Graph::new(session);
        let serve = async {
            for (expanded, status, body) in responses {
                let mut command = tab
                    .commands
                    .recv()
                    .await
                    .expect("expected color listing request");
                assert_eq!(command.method, "Runtime.evaluate");
                let expression = command.params["expression"].as_str().unwrap();
                let offset = expression.rfind(")({").unwrap() + 2;
                let payload: serde_json::Value =
                    serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
                let requests = payload["requests"].as_array().unwrap();
                assert_eq!(requests.len(), 1);
                let request = &requests[0];
                assert_eq!(request["method"], "GET");
                assert_eq!(request["anonymous"], false);
                assert!(request["body"].is_null());
                let expected = if expanded {
                    urls::folder_children_with_colors("drive", "parent")
                } else {
                    urls::folder_children("drive", "parent")
                };
                assert_eq!(request["url"], expected);
                assert!(command.begin_dispatch());
                command.respond(Ok(json!({
                    "result": {"value": {"results": [{"status": status, "body": body}]}}
                })));
            }
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(graph.list_library_children(&parent), serve)
        })
        .await
        .expect("scripted color listing did not finish");
        assert!(matches!(
            tab.commands.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        result
    }

    #[tokio::test]
    async fn folder_color_listing_is_read_only_and_preserves_wire_identity_and_version() {
        let entries = color_listing_fixture(vec![(
            true,
            200,
            json!({"value":[{
                "id": "item", "name": "Specs", "folder": {}, "eTag": "\"version\"",
                "parentReference": {"driveId":"drive", "id":"parent"},
                "listItem": {"fields":{"_ColorHex":"5"}}
            }]}),
        )])
        .await
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].folder_color, Some(5));
        assert_eq!(entries[0].parent_item_id.as_deref(), Some("parent"));
        assert_eq!(entries[0].e_tag.as_deref(), Some("\"version\""));
    }

    #[tokio::test]
    async fn folder_color_listing_falls_back_to_plain_graph_on_optional_rejection() {
        let entries = color_listing_fixture(vec![
            (true, 403, json!({"error":{"code":"accessDenied"}})),
            (
                false,
                200,
                json!({"value":[{"id":"item","name":"Specs","folder":{}}]}),
            ),
        ])
        .await
        .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].folder_color, None);
        assert_eq!(entries[0].drive_id, "drive");
    }

    async fn mutation_fixture(
        name: Option<&str>,
        current_version: &str,
        write_status: Option<u16>,
    ) -> Result<()> {
        let (parent, entry) = listed_item();
        let mut tab = session::TabChannel::new(false);
        let session = session::Session::with_transport(
            std::sync::Arc::new(MutationTab(tab.control.clone())),
            session::SessionConfig {
                native_http: false,
                apps: &[session::App::Teams],
                ..session::SessionConfig::default()
            },
        )
        .await
        .unwrap();
        let graph = Graph::new(session);
        let serve = async {
            let current = json!({
                "id": entry.id, "name": entry.name, "eTag": current_version,
                "parentReference": { "driveId": "drive", "id": "parent" }
            });
            let expected = vec![("GET", 200, current)]
                .into_iter()
                .chain(write_status.map(|status| {
                    (
                        if name.is_some() { "PATCH" } else { "DELETE" },
                        status,
                        if status == 204 {
                            serde_json::Value::Null
                        } else {
                            json!({})
                        },
                    )
                }));
            for (method, status, response) in expected {
                let mut command = tab.commands.recv().await.expect("expected Graph request");
                assert_eq!(command.method, "Runtime.evaluate");
                let expression = command.params["expression"].as_str().unwrap();
                let offset = expression.rfind(")({").unwrap() + 2;
                let payload: serde_json::Value =
                    serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
                let requests = payload["requests"].as_array().unwrap();
                assert_eq!(requests.len(), 1);
                let request = &requests[0];
                assert_eq!(request["url"], urls::drive_item("drive", "item"));
                assert_eq!(request["method"], method);
                assert_eq!(request["anonymous"], false);
                if method != "GET" {
                    assert_eq!(
                        request["headers"]["If-Match"],
                        entry.e_tag.as_deref().unwrap()
                    );
                    if method == "PATCH" {
                        assert_eq!(
                            serde_json::from_str::<serde_json::Value>(
                                request["body"].as_str().unwrap()
                            )
                            .unwrap(),
                            json!({"name": name.unwrap()})
                        );
                    }
                }
                assert!(command.begin_dispatch());
                command.respond(Ok(json!({
                    "result": {"value": {"results": [{"status": status, "body": response}]}}
                })));
            }
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(graph.change_library_item(&parent, &entry, name), serve)
        })
        .await
        .expect("scripted mutation did not finish");
        assert!(matches!(
            tab.commands.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        result
    }

    #[tokio::test]
    async fn bulk_delete_cancellation_after_preflight_sends_no_delete() {
        let (parent, entry) = listed_item();
        let cancelled = AtomicBool::new(false);
        let mut tab = session::TabChannel::new(false);
        let session = session::Session::with_transport(
            std::sync::Arc::new(MutationTab(tab.control.clone())),
            session::SessionConfig {
                native_http: false,
                apps: &[session::App::Teams],
                ..session::SessionConfig::default()
            },
        )
        .await
        .unwrap();
        let graph = Graph::new(session);
        let serve = async {
            let mut command = tab.commands.recv().await.expect("expected preflight GET");
            assert_eq!(command.method, "Runtime.evaluate");
            let expression = command.params["expression"].as_str().unwrap();
            let offset = expression.rfind(")({").unwrap() + 2;
            let payload: serde_json::Value =
                serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
            assert_eq!(payload["requests"][0]["method"], "GET");
            assert_eq!(
                payload["requests"][0]["url"],
                urls::drive_item("drive", "item")
            );
            assert!(command.begin_dispatch());
            // Simulate leaving the folder during the in-flight preflight.
            cancelled.store(true, Ordering::Release);
            command.respond(Ok(json!({
                "result": {"value": {"results": [{"status": 200, "body": {
                    "id": entry.id, "name": entry.name, "eTag": entry.e_tag, "file": {},
                    "parentReference": {"driveId": "drive", "id": "parent"}
                }}]}}
            })));
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(
                graph.delete_library_file_guarded(&parent, &entry, &cancelled),
                serve
            )
        })
        .await
        .expect("scripted cancellation did not finish");
        assert!(!result.unwrap());
        assert!(matches!(
            tab.commands.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        // A pre-cancelled next file does not even issue a GET.
        assert!(
            !graph
                .delete_library_file_guarded(&parent, &entry, &cancelled)
                .await
                .unwrap()
        );
        assert!(matches!(
            tab.commands.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn bulk_delete_cancellation_after_submission_keeps_actual_result() {
        let (parent, entry) = listed_item();
        let cancelled = AtomicBool::new(false);
        let mut tab = session::TabChannel::new(false);
        let session = session::Session::with_transport(
            std::sync::Arc::new(MutationTab(tab.control.clone())),
            session::SessionConfig {
                native_http: false,
                apps: &[session::App::Teams],
                ..session::SessionConfig::default()
            },
        )
        .await
        .unwrap();
        let graph = Graph::new(session);
        let serve = async {
            for method in ["GET", "DELETE"] {
                let mut command = tab.commands.recv().await.expect("expected Graph request");
                let expression = command.params["expression"].as_str().unwrap();
                let offset = expression.rfind(")({").unwrap() + 2;
                let payload: serde_json::Value =
                    serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
                let request = &payload["requests"][0];
                assert_eq!(request["method"], method);
                assert_eq!(request["url"], urls::drive_item("drive", "item"));
                assert!(command.begin_dispatch());
                if method == "DELETE" {
                    assert_eq!(
                        request["headers"]["If-Match"],
                        entry.e_tag.as_deref().unwrap()
                    );
                    cancelled.store(true, Ordering::Release);
                    command.respond(Ok(json!({
                        "result": {"value": {"results": [{"status": 204, "body": null}]}}
                    })));
                } else {
                    command.respond(Ok(json!({
                        "result": {"value": {"results": [{"status": 200, "body": {
                            "id": entry.id, "name": entry.name, "eTag": entry.e_tag, "file": {},
                            "parentReference": {"driveId": "drive", "id": "parent"}
                        }}]}}
                    })));
                }
            }
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(
                graph.delete_library_file_guarded(&parent, &entry, &cancelled),
                serve
            )
        })
        .await
        .expect("scripted mutation did not finish");
        assert!(result.unwrap());
        assert!(
            !graph
                .delete_library_file_guarded(&parent, &entry, &cancelled)
                .await
                .unwrap()
        );
        assert!(matches!(
            tab.commands.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    async fn guarded_delete_result_fixture(
        facets: serde_json::Value,
        write_status: Option<u16>,
    ) -> Result<bool> {
        let (parent, entry) = listed_item();
        let cancelled = AtomicBool::new(false);
        let mut tab = session::TabChannel::new(false);
        let session = session::Session::with_transport(
            std::sync::Arc::new(MutationTab(tab.control.clone())),
            session::SessionConfig {
                native_http: false,
                apps: &[session::App::Teams],
                ..session::SessionConfig::default()
            },
        )
        .await
        .unwrap();
        let graph = Graph::new(session);
        let serve = async {
            let mut current = json!({
                "id": entry.id, "name": entry.name, "eTag": entry.e_tag,
                "parentReference": {"driveId": "drive", "id": "parent"}
            });
            current
                .as_object_mut()
                .unwrap()
                .extend(facets.as_object().unwrap().clone());
            let expected = vec![("GET", 200, current)]
                .into_iter()
                .chain(write_status.map(|status| ("DELETE", status, serde_json::Value::Null)));
            for (method, status, response) in expected {
                let mut command = tab.commands.recv().await.expect("expected Graph request");
                let expression = command.params["expression"].as_str().unwrap();
                let offset = expression.rfind(")({").unwrap() + 2;
                let payload: serde_json::Value =
                    serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
                let request = &payload["requests"][0];
                assert_eq!(request["method"], method);
                assert_eq!(request["url"], urls::drive_item("drive", "item"));
                if method == "DELETE" {
                    assert_eq!(
                        request["headers"]["If-Match"],
                        entry.e_tag.as_deref().unwrap()
                    );
                }
                assert!(command.begin_dispatch());
                command.respond(Ok(json!({
                    "result": {"value": {"results": [{"status": status, "body": response}]}}
                })));
            }
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(
                graph.delete_library_file_guarded(&parent, &entry, &cancelled),
                serve
            )
        })
        .await
        .expect("scripted guarded delete did not finish");
        assert!(matches!(
            tab.commands.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        result
    }

    #[tokio::test]
    async fn bulk_delete_rejects_nonfile_facets_even_if_identity_and_version_match() {
        for facets in [
            json!({"folder": {}}),
            json!({}),
            json!({"file": {}, "package": {}}),
            json!({"file": {}, "folder": {}}),
        ] {
            assert!(matches!(
                guarded_delete_result_fixture(facets, None).await,
                Err(Error::LibraryItemChanged)
            ));
        }
    }

    #[tokio::test]
    async fn bulk_delete_requires_confirmed_204_not_other_success_status() {
        assert!(
            guarded_delete_result_fixture(json!({"file": {}}), Some(204))
                .await
                .unwrap()
        );
        for status in [200, 202] {
            assert!(matches!(
                guarded_delete_result_fixture(json!({"file": {}}), Some(status)).await,
                Err(Error::LibraryMutationUnconfirmed)
            ));
        }
    }

    #[tokio::test]
    async fn library_mutation_transport_uses_preflight_and_conditional_write() {
        mutation_fixture(Some("Revised.docx"), "\"version\"", Some(200))
            .await
            .unwrap();
        mutation_fixture(None, "\"version\"", Some(204))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn library_mutation_transport_stops_on_stale_version_and_propagates_refusals() {
        assert!(matches!(
            mutation_fixture(None, "\"new\"", None).await,
            Err(Error::LibraryItemChanged)
        ));
        for status in [403, 412, 423] {
            let result = mutation_fixture(None, "\"version\"", Some(status)).await;
            assert!(
                matches!(result, Err(Error::Session(session::Error::Api { status: actual, .. })) if actual == status)
            );
        }
    }

    #[test]
    fn a_folder_color_goes_to_the_site_that_holds_the_folder() {
        let item = |web_url: &str| {
            json!({
                "webUrl": web_url,
                "sharepointIds": {"siteUrl": "https://contoso.sharepoint.com/sites/Dev"},
            })
        };
        let folder =
            item("https://contoso.sharepoint.com/sites/Dev/Shared%20Documents/General/Ada's%20%23");
        let (request, scope) = folder_color_request(&folder, 10).unwrap();
        assert_eq!(request.method, Method::Post);
        assert_eq!(
            request.url,
            "https://contoso.sharepoint.com/sites/Dev/_api/foldercoloring/stampcolor(DecodedUrl=@a1)\
             ?@a1=%27%2Fsites%2FDev%2FShared%20Documents%2FGeneral%2FAda%27%27s%20%23%27"
        );
        assert_eq!(
            request.body.unwrap()["coloringInformation"]["ColorHex"],
            "10"
        );
        assert_eq!(
            scope,
            Scope::new("https://contoso.sharepoint.com", ".default")
        );
        assert!(folder_color_request(&item("https://evil.example/sites/Dev/x"), 1).is_none());
    }

    #[test]
    fn library_rename_and_delete_use_the_exact_item_and_listed_version() {
        let (parent, entry) = listed_item();
        let rename = mutation_request(&parent, &entry, Some("Revised.docx")).unwrap();
        let delete = mutation_request(&parent, &entry, None).unwrap();
        assert_eq!(rename.method, Method::Patch);
        assert_eq!(delete.method, Method::Delete);
        assert_eq!(rename.body, Some(json!({"name": "Revised.docx"})));
        assert!(delete.body.is_none());
        for request in [rename, delete] {
            assert_eq!(request.url, urls::drive_item("drive", "item"));
            assert_eq!(
                request.headers,
                vec![("If-Match".into(), "\"version\"".into())]
            );
            assert!(!request.anonymous);
        }
    }

    #[test]
    fn library_mutation_rejects_root_links_foreign_parents_and_missing_versions() {
        let (parent, entry) = listed_item();
        for (field, value) in [
            ("id", json!("parent")),
            (
                "parentReference",
                json!({"driveId": "other", "id": "parent"}),
            ),
            (
                "parentReference",
                json!({"driveId": "drive", "id": "other"}),
            ),
            ("parentReference", json!({"driveId": "drive"})),
            ("eTag", json!(null)),
            ("eTag", json!("*")),
            ("remoteItem", json!({"id": "linked"})),
        ] {
            let mut raw = json!({
                "id": entry.id, "name": entry.name, "eTag": entry.e_tag,
                "parentReference": {"driveId": "drive", "id": "parent"}
            });
            raw[field] = value;
            let unsafe_entry: DriveEntry = serde_json::from_value(raw).unwrap();
            assert!(
                mutation_request(&parent, &unsafe_entry, None).is_err(),
                "{field}"
            );
            assert!(
                mutation_request(&parent, &unsafe_entry, Some("Name")).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn library_mutation_does_not_use_a_new_or_moved_version_after_confirmation() {
        let (parent, entry) = listed_item();
        assert!(same_library_version(&parent, &entry, &entry));
        for current in [
            DriveEntry {
                e_tag: Some("new".into()),
                ..entry.clone()
            },
            DriveEntry {
                name: "Other.docx".into(),
                ..entry.clone()
            },
            DriveEntry {
                parent_item_id: Some("elsewhere".into()),
                ..entry.clone()
            },
            DriveEntry {
                id: "replacement".into(),
                ..entry.clone()
            },
        ] {
            assert!(!same_library_version(&parent, &entry, &current));
        }
    }

    #[test]
    fn children_parse_files_and_folders() {
        let parsed = page(json!({"value": [
            {
                "id": "f1", "name": "Plans", "webUrl": "https://x/Plans", "size": 0,
                "folder": {"childCount": 3},
                "lastModifiedDateTime": "2026-10-01T08:30:00Z",
                "lastModifiedBy": {"user": {"displayName": "Mara Lindqvist"}},
                "parentReference": {"driveId": "b!d"}
            },
            {
                "id": "i1", "name": "Plan.pdf", "webUrl": "https://x/Plan.pdf", "size": 2048,
                "file": {"mimeType": "application/pdf"},
                "@microsoft.graph.downloadUrl": "https://dl.example/plan",
                "lastModifiedBy": {"application": {"displayName": "Flow"}},
                "parentReference": {"driveId": "b!d"}
            }
        ]}));
        let [folder, file] = parsed.items.as_slice() else {
            panic!("two entries");
        };
        assert!(folder.is_folder());
        assert_eq!(folder.child_count, Some(3));
        assert_eq!(folder.modified_by.as_deref(), Some("Mara Lindqvist"));
        assert_eq!(folder.folder().drive_id, "b!d");
        assert!(!file.is_folder());
        assert_eq!(file.size, 2048);
        assert_eq!(file.modified_by.as_deref(), Some("Flow"));
        assert_eq!(
            file.download_url.as_deref(),
            Some("https://dl.example/plan")
        );
        assert_eq!(file.modified_at, None);
    }

    #[test]
    fn listing_fills_missing_drive_ids_and_keeps_explicit_ones() {
        let mut entries = page(json!({"value": [
            {"id": "subfolder", "name": "Subfolder", "folder": {}},
            {"id": "other", "name": "Other", "folder": {}, "parentReference": {"driveId": "other-drive"}}
        ]})).items;
        for entry in &mut entries {
            entry.fill_missing_drive_id("parent-drive");
        }
        assert_eq!(entries[0].folder().drive_id, "parent-drive");
        assert_eq!(entries[1].folder().drive_id, "other-drive");
    }

    #[test]
    fn a_next_link_continues_the_listing() {
        let first = page(json!({
            "value": [{"id": "1", "name": "a"}],
            "@odata.nextLink": "https://graph.microsoft.com/v1.0/drives/d/items/i/children?$skiptoken=x"
        }));
        let last = page(json!({"value": [{"id": "2", "name": "b"}]}));
        assert!(first.next_link.is_some());
        assert!(last.next_link.is_none());
    }

    #[test]
    fn listing_keeps_the_download_url_by_not_selecting_fields() {
        let url = urls::folder_children("b!d", "01ABC");
        assert!(url.ends_with("/children?$top=200"));
        assert!(!url.contains("$select"));
    }

    async fn test_graph() -> (Graph, session::TabChannel) {
        let tab = session::TabChannel::new(false);
        let session = session::Session::with_transport(
            std::sync::Arc::new(MutationTab(tab.control.clone())),
            session::SessionConfig {
                native_http: false,
                apps: &[session::App::Teams],
                ..session::SessionConfig::default()
            },
        )
        .await
        .unwrap();
        (Graph::new(session), tab)
    }

    #[tokio::test]
    async fn move_library_item_checks_version_and_patches_parent_reference() {
        let (parent, entry) = listed_item();
        let destination = DriveFolder {
            drive_id: "drive".into(),
            item_id: "dest".into(),
        };
        let (graph, mut tab) = test_graph().await;
        let current = json!({
            "id": entry.id,
            "name": entry.name,
            "eTag": entry.e_tag,
            "parentReference": { "driveId": "drive", "id": "parent" }
        });
        let serve = async {
            for (method, status, response) in [("GET", 200, current), ("PATCH", 200, json!({}))] {
                let mut command = tab.commands.recv().await.expect("expected Graph request");
                let expression = command.params["expression"].as_str().unwrap();
                let offset = expression.rfind(")({").unwrap() + 2;
                let payload: serde_json::Value =
                    serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
                let request = &payload["requests"][0];
                assert_eq!(request["method"], method);
                assert_eq!(request["url"], urls::drive_item("drive", "item"));
                if method == "PATCH" {
                    assert_eq!(
                        request["headers"]["If-Match"],
                        entry.e_tag.as_deref().unwrap()
                    );
                    assert_eq!(
                        serde_json::from_str::<serde_json::Value>(
                            request["body"].as_str().unwrap()
                        )
                        .unwrap(),
                        json!({"parentReference": {"driveId": "drive", "id": "dest"}})
                    );
                }
                assert!(command.begin_dispatch());
                command.respond(Ok(json!({
                    "result": {"value": {"results": [{"status": status, "body": response}]}}
                })));
            }
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(
                graph.move_library_item(&parent, &entry, &destination),
                serve
            )
        })
        .await
        .expect("scripted move did not finish");
        result.unwrap();
    }

    #[tokio::test]
    async fn move_library_item_rejects_cross_drive_or_self_destination() {
        let (parent, entry) = listed_item();
        let (graph, mut tab) = test_graph().await;
        let cross_drive = DriveFolder {
            drive_id: "d2".into(),
            item_id: "dest".into(),
        };
        assert!(matches!(
            graph.move_library_item(&parent, &entry, &cross_drive).await,
            Err(Error::Upload(_))
        ));
        let into_self = DriveFolder {
            drive_id: "drive".into(),
            item_id: "item".into(),
        };
        assert!(matches!(
            graph.move_library_item(&parent, &entry, &into_self).await,
            Err(Error::LibraryItemChanged)
        ));
        assert!(matches!(
            tab.commands.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    #[tokio::test]
    async fn copy_library_item_posts_to_copy_endpoint_across_drives() {
        let (_, entry) = listed_item();
        let destination = DriveFolder {
            drive_id: "d2".into(),
            item_id: "dest".into(),
        };
        let (graph, mut tab) = test_graph().await;
        let taken = json!({"id": "x", "name": "report.docx", "file": {}, "parentReference": {"driveId": "d2", "id": "dest"}});
        let looked = urls::folder_item("d2", "dest", &entry.name);
        let serve = async {
            for (method, url, status, body) in [
                (
                    "GET",
                    looked.clone(),
                    404,
                    json!({"error": {"code": "itemNotFound"}}),
                ),
                (
                    "POST",
                    urls::drive_item_copy("drive", "item"),
                    202,
                    json!({}),
                ),
                ("GET", looked.clone(), 200, taken.clone()),
                // The second copy finds the first one.
                ("GET", looked.clone(), 200, taken.clone()),
            ] {
                let mut command = tab.commands.recv().await.expect("expected Graph request");
                let expression = command.params["expression"].as_str().unwrap();
                let offset = expression.rfind(")({").unwrap() + 2;
                let payload: serde_json::Value =
                    serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
                let request = &payload["requests"][0];
                assert_eq!(
                    (&request["method"], &request["url"]),
                    (&json!(method), &json!(url))
                );
                if method == "POST" {
                    let sent = request["body"].as_str().unwrap();
                    assert_eq!(
                        serde_json::from_str::<serde_json::Value>(sent).unwrap(),
                        json!({"parentReference": {"driveId": "d2", "id": "dest"}})
                    );
                }
                assert!(command.begin_dispatch());
                command.respond(Ok(json!({
                    "result": {"value": {"results": [{"status": status, "body": body}]}}
                })));
            }
        };
        let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            let copies = async {
                let first = graph.copy_library_item(&entry, &destination).await;
                let second = graph.copy_library_item(&entry, &destination).await;
                assert!(matches!(second, Err(Error::LibraryNameTaken)));
                first
            };
            tokio::join!(copies, serve)
        })
        .await
        .expect("scripted copy did not finish");
        result.unwrap();
    }

    #[tokio::test]
    async fn list_and_restore_library_item_versions_check_etag() {
        let (parent, entry) = listed_item();
        let (graph, mut tab) = test_graph().await;
        let serve = async {
            for (url, id, author, next) in [
                (
                    urls::drive_item_versions("drive", "item"),
                    "2.0",
                    "Ada",
                    Some("https://graph.microsoft.com/v1.0/older"),
                ),
                (
                    "https://graph.microsoft.com/v1.0/older".into(),
                    "1.0",
                    "Bob",
                    None,
                ),
            ] {
                let mut listing = tab.commands.recv().await.expect("expected a versions GET");
                let expression = listing.params["expression"].as_str().unwrap();
                assert!(expression.contains(&url), "{url}");
                assert!(listing.begin_dispatch());
                let mut body = json!({"value": [{
                    "id": id,
                    "lastModifiedDateTime": "2026-12-28T10:00:00Z",
                    "lastModifiedBy": {"user": {"displayName": author}},
                    "size": 2048
                }]});
                if let Some(next) = next {
                    body["@odata.nextLink"] = json!(next);
                }
                listing.respond(Ok(json!({
                    "result": {"value": {"results": [{"status": 200, "body": body}]}}
                })));
            }

            let mut cmd2 = tab.commands.recv().await.expect("expected preflight GET");
            assert!(cmd2.begin_dispatch());
            cmd2.respond(Ok(json!({
                "result": {"value": {"results": [{
                    "status": 200,
                    "body": {
                        "id": "item",
                        "name": "Report.docx",
                        "eTag": "\"version\"",
                        "parentReference": { "driveId": "drive", "id": "parent" }
                    }
                }]}}
            })));
            let mut cmd3 = tab.commands.recv().await.expect("expected restore POST");
            let expression = cmd3.params["expression"].as_str().unwrap();
            let offset = expression.rfind(")({").unwrap() + 2;
            let payload: serde_json::Value =
                serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
            let req = &payload["requests"][0];
            assert_eq!(req["method"], "POST");
            assert_eq!(
                req["url"],
                urls::drive_item_version_restore("drive", "item", "1.0")
            );
            assert!(cmd3.begin_dispatch());
            cmd3.respond(Ok(json!({
                "result": {"value": {"results": [{"status": 204, "body": null}]}}
            })));
        };
        let work = async {
            let versions = graph.list_library_item_versions(&entry).await.unwrap();
            assert_eq!(versions.len(), 2);
            assert_eq!(versions[0].id, "2.0");
            assert_eq!(versions[1].modified_by.as_deref(), Some("Bob"));
            graph
                .restore_library_item_version(&parent, &entry, "1.0")
                .await
                .unwrap();
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(work, serve)
        })
        .await
        .expect("scripted versions did not finish");
    }

    #[tokio::test]
    async fn create_library_sharing_link_checks_item_version() {
        let (parent, entry) = listed_item();
        let (graph, mut tab) = test_graph().await;
        let serve = async {
            let mut preflight = tab.commands.recv().await.expect("expected preflight GET");
            assert!(preflight.begin_dispatch());
            preflight.respond(Ok(json!({
                "result": {"value": {"results": [{
                    "status": 200,
                    "body": {
                        "id": "item",
                        "name": "Report.docx",
                        "eTag": "\"version\"",
                        "parentReference": { "driveId": "drive", "id": "parent" }
                    }
                }]}}
            })));

            let mut create_cmd = tab.commands.recv().await.expect("expected createLink POST");
            let expression = create_cmd.params["expression"].as_str().unwrap();
            let offset = expression.rfind(")({").unwrap() + 2;
            let payload: serde_json::Value =
                serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
            let request = &payload["requests"][0];
            assert_eq!(request["method"], "POST");
            assert_eq!(
                request["url"],
                urls::drive_item_create_link("drive", "item")
            );
            let sent: serde_json::Value =
                serde_json::from_str(request["body"].as_str().unwrap()).unwrap();
            assert_eq!(sent, json!({"type": "view", "scope": "organization"}));
            assert!(create_cmd.begin_dispatch());
            create_cmd.respond(Ok(json!({
                "result": {"value": {"results": [{
                    "status": 200,
                    "body": {
                        "id": "perm-new",
                        "roles": ["read"],
                        "link": {
                            "type": "view",
                            "scope": "organization",
                            "webUrl": "https://contoso.sharepoint.com/:w:/s/eng/new"
                        }
                    }
                }]}}
            })));
        };
        let work = async {
            let created = graph
                .create_library_sharing_link(
                    &parent,
                    &entry,
                    ShareLinkType::View,
                    ShareLinkScope::Organization,
                )
                .await
                .unwrap();
            assert_eq!(created.id, "perm-new");
            assert_eq!(
                created.link_url.as_deref(),
                Some("https://contoso.sharepoint.com/:w:/s/eng/new")
            );
        };
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(work, serve)
        })
        .await
        .expect("scripted createLink did not finish");
    }
}
