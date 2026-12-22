use std::sync::atomic::{AtomicBool, Ordering};

use chrono::{DateTime, Utc};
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
    pub download_url: Option<String>,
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
    #[serde(default, rename = "@microsoft.graph.downloadUrl")]
    download_url: Option<String>,
    parent_reference: Option<RawParent>,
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
}

impl From<RawEntry> for DriveEntry {
    fn from(raw: RawEntry) -> Self {
        let modified_by = raw.last_modified_by.and_then(|actor| {
            actor
                .user
                .or(actor.application)
                .and_then(|identity| identity.display_name)
        });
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
            download_url: raw.download_url.filter(|url| !url.is_empty()),
        }
    }
}

/// Identity and version shown to the user before replacing a library file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryConflict {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub e_tag: String,
    #[serde(default)]
    file: Option<serde_json::Value>,
}

impl LibraryConflict {
    pub fn can_replace(&self) -> bool {
        self.file.as_ref().is_some_and(serde_json::Value::is_object)
            && !self.id.is_empty()
            && !self.e_tag.is_empty()
            && self.e_tag != "*"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryUpload {
    Create,
    KeepBoth,
    Replace(LibraryConflict),
}

/// Safe operational events for the UI and local diagnostics, never names, URLs or IDs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryUploadEvent {
    Phase(&'static str),
    Progress {
        sent: u64,
        total: u64,
        percent: u8,
    },
    Fragment {
        start: u64,
        bytes: u64,
        status: Option<u16>,
        elapsed_ms: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryTransfer {
    Move,
    Copy,
}

fn transfer_destination(
    parent: &DriveFolder,
    item: &LibraryConflict,
    target: &DriveFolder,
    action: LibraryTransfer,
) -> Result<()> {
    if target.item_id.is_empty()
        || target.drive_id.is_empty()
        || target == parent
        || (target.drive_id == parent.drive_id && target.item_id == item.id)
        || (action == LibraryTransfer::Move && target.drive_id != parent.drive_id)
    {
        return Err(Error::LibraryOperation(
            "invalid transfer destination".into(),
        ));
    }
    Ok(())
}

fn checked_folder(body: serde_json::Value, drive_id: &str) -> Result<DriveFolder> {
    let root = body["root"].is_object();
    let entry: DriveEntry = serde_json::from_value(body)?;
    if !entry.is_folder()
        || entry.id.is_empty()
        || (entry.drive_id != drive_id && !(root && entry.drive_id.is_empty()))
    {
        return Err(Error::LibraryOperation(
            "destination is not a folder in the selected drive".into(),
        ));
    }
    Ok(DriveFolder {
        drive_id: drive_id.to_owned(),
        item_id: entry.id,
    })
}

/// A queued response is not a successful copy. Require the monitor's new item ID and
/// independently verify it at the chosen destination before claiming success.
fn copy_state(body: &serde_json::Value, destination: &DriveFolder) -> Result<Option<String>> {
    match body["status"].as_str() {
        Some("completed") => body["resourceId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(|id| Some(id.to_owned()))
            .ok_or_else(|| {
                Error::LibraryOperation("copy completed without a verifiable item identity".into())
            }),
        Some("notStarted" | "inProgress" | "updating" | "waiting") => Ok(None),
        Some("failed" | "deletePending" | "deleteFailed") => {
            Err(Error::LibraryOperation("server-side copy failed".into()))
        }
        None if body["id"].as_str().is_some() && body["parentReference"].is_object() => {
            Ok(Some(child_version(body.clone(), destination)?.id))
        }
        _ => Err(Error::LibraryOperation(
            "copy completion could not be verified".into(),
        )),
    }
}

fn child_version(body: serde_json::Value, parent: &DriveFolder) -> Result<LibraryConflict> {
    let identity = &body["parentReference"];
    if identity["id"].as_str() != Some(parent.item_id.as_str())
        || identity["driveId"].as_str() != Some(parent.drive_id.as_str())
    {
        return Err(Error::LibraryOperation(
            "the item is not in this folder".into(),
        ));
    }
    let item: LibraryConflict = serde_json::from_value(body)?;
    if item.id.is_empty() || item.id == parent.item_id {
        return Err(Error::LibraryOperation("invalid library item".into()));
    }
    Ok(item)
}

fn guarded_item_request(
    parent: &DriveFolder,
    item: &LibraryConflict,
    method: Method,
    body: Option<serde_json::Value>,
) -> Result<Request> {
    if item.id.is_empty() || item.id == parent.item_id || item.e_tag.is_empty() || item.e_tag == "*"
    {
        return Err(Error::LibraryOperation(
            "the item has no safe version to change".into(),
        ));
    }
    Ok(Request {
        method,
        body,
        headers: vec![("If-Match".into(), item.e_tag.clone())],
        ..Request::get(urls::drive_item(&parent.drive_id, &item.id))
    })
}

// Even empty pages consume a request budget; malformed/cyclic pagination must
// not keep an unattended directory traversal alive indefinitely.
const MAX_DOWNLOAD_LIST_PAGES: usize = 128;

struct DownloadListingBudget {
    entries_left: usize,
    pages_left: usize,
}

impl DownloadListingBudget {
    fn new(max_entries: usize) -> Self {
        Self {
            entries_left: max_entries,
            pages_left: MAX_DOWNLOAD_LIST_PAGES,
        }
    }

    fn begin_page(&mut self, cancelled: &AtomicBool) -> Result<()> {
        self.check_cancelled(cancelled)?;
        self.pages_left = self
            .pages_left
            .checked_sub(1)
            .ok_or_else(|| Error::Download("folder listing exceeds the page limit".into()))?;
        Ok(())
    }

    fn accept_page(&mut self, count: usize, cancelled: &AtomicBool) -> Result<()> {
        self.check_cancelled(cancelled)?;
        self.entries_left = self.entries_left.checked_sub(count).ok_or_else(|| {
            Error::Download("folder listing exceeds the remaining entry limit".into())
        })?;
        Ok(())
    }

    fn check_cancelled(&self, cancelled: &AtomicBool) -> Result<()> {
        if cancelled.load(Ordering::Relaxed) {
            return Err(Error::Download("folder listing cancelled".into()));
        }
        Ok(())
    }
}

impl Graph {
    pub async fn channel_files_root(&self, team_id: &str, channel_id: &str) -> Result<DriveEntry> {
        let body = self
            .get(
                &urls::channel_files_folder(team_id, channel_id),
                &Scope::graph(FILES_SCOPE),
            )
            .await?;
        let entry: DriveEntry = serde_json::from_value(body)?;
        if entry.drive_id.is_empty() {
            return Err(Error::LibraryOperation(
                "the channel folder has no drive".into(),
            ));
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

    /// Download planning cannot collect an unrestricted multi-page listing.
    /// The normal library browser continues to use list_children.
    pub async fn list_children_for_download(
        &self,
        folder: &DriveFolder,
        max_entries: usize,
        cancelled: &AtomicBool,
    ) -> Result<Vec<DriveEntry>> {
        let scope = Scope::graph(FILES_SCOPE);
        let mut budget = DownloadListingBudget::new(max_entries);
        let mut entries = Vec::new();
        budget.begin_page(cancelled)?;
        let body = self
            .get(
                &urls::folder_children(&folder.drive_id, &folder.item_id),
                &scope,
            )
            .await?;
        let mut page: crate::page::Page<DriveEntry> = crate::page::Page::parse(body, scope)?;
        loop {
            budget.accept_page(page.items.len(), cancelled)?;
            for mut entry in std::mem::take(&mut page.items) {
                entry.fill_missing_drive_id(&folder.drive_id);
                entries.push(entry);
            }
            if page.next_link.is_none() {
                return Ok(entries);
            }
            budget.begin_page(cancelled)?;
            let Some(next) = self.next_page(&page).await? else {
                return Ok(entries);
            };
            page = next;
        }
    }

    pub async fn library_conflict(
        &self,
        parent: &DriveFolder,
        name: &str,
    ) -> Result<Option<LibraryConflict>> {
        match self
            .session()
            .request(
                Method::Get,
                &urls::folder_item(&parent.drive_id, &parent.item_id, name),
                &Scope::graph(FILES_SCOPE),
                None,
            )
            .await
        {
            Ok(answer) => Ok(Some(child_version(answer.body, parent)?)),
            Err(session::Error::Api { status: 404, .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    async fn checked_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
    ) -> Result<LibraryConflict> {
        if entry.drive_id != parent.drive_id || entry.id == parent.item_id {
            return Err(Error::LibraryOperation("invalid library item".into()));
        }
        let item = self
            .library_conflict(parent, &entry.name)
            .await?
            .filter(|item| item.id == entry.id && item.name == entry.name)
            .ok_or_else(|| {
                Error::LibraryOperation("the selected item changed; refresh the folder".into())
            })?;
        Ok(item)
    }

    pub async fn rename_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        name: &str,
    ) -> Result<()> {
        let item = self.checked_library_item(parent, entry).await?;
        let request =
            guarded_item_request(parent, &item, Method::Patch, Some(json!({"name": name})))?;
        self.session()
            .send(request, &Scope::graph(FILES_SCOPE))
            .await?;
        Ok(())
    }

    /// Returns false if cancelled before handing the mutation to Session.
    pub async fn delete_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        cancelled: &AtomicBool,
    ) -> Result<bool> {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let item = self.checked_library_item(parent, entry).await?;
        let request = guarded_item_request(parent, &item, Method::Delete, None)?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(false);
        }
        self.session()
            .send(request, &Scope::graph(FILES_SCOPE))
            .await?;
        Ok(true)
    }

    pub async fn library_destination(&self, folder: &DriveFolder) -> Result<DriveFolder> {
        let url = if folder.item_id == "root" {
            urls::drive_root_item(&folder.drive_id)
        } else {
            urls::drive_item(&folder.drive_id, &folder.item_id)
        };
        let body = self.get(&url, &Scope::graph(FILES_SCOPE)).await?;
        if folder.item_id == "root" && !body["root"].is_object() {
            return Err(Error::LibraryOperation(
                "drive root could not be verified".into(),
            ));
        }
        let resolved = checked_folder(body, &folder.drive_id)?;
        if folder.item_id != "root" && folder.item_id != resolved.item_id {
            return Err(Error::LibraryOperation(
                "destination folder identity changed".into(),
            ));
        }
        Ok(resolved)
    }

    /// Existing folders may be reused, but a file or a concurrent conflicting creation is
    /// never replaced or silently renamed while importing a folder tree.
    pub async fn ensure_library_folder(
        &self,
        parent: &DriveFolder,
        name: &str,
    ) -> Result<DriveFolder> {
        let scope = Scope::graph(FILES_SCOPE);
        let url = urls::folder_item(&parent.drive_id, &parent.item_id, name);
        let session = self.session();
        match session.request(Method::Get, &url, &scope, None).await {
            Ok(answer) => {
                let version = child_version(answer.body.clone(), parent)?;
                if !version.name.eq_ignore_ascii_case(name) {
                    return Err(Error::LibraryOperation(
                        "existing folder name changed".into(),
                    ));
                }
                return checked_folder(answer.body, &parent.drive_id);
            }
            Err(session::Error::Api { status: 404, .. }) => {}
            Err(error) => return Err(error.into()),
        }
        let answer = match session
            .request(
                Method::Post,
                &urls::folder_create(&parent.drive_id, &parent.item_id),
                &scope,
                Some(json!({
                    "name": name, "folder": {}, "@microsoft.graph.conflictBehavior": "fail",
                })),
            )
            .await
        {
            Ok(answer) => answer,
            Err(session::Error::Api { status: 409, .. }) => {
                session.request(Method::Get, &url, &scope, None).await?
            }
            Err(error) => return Err(error.into()),
        };
        let version = child_version(answer.body.clone(), parent)?;
        if !version.name.eq_ignore_ascii_case(name) {
            return Err(Error::LibraryOperation(
                "created folder name changed".into(),
            ));
        }
        checked_folder(answer.body, &parent.drive_id)
    }

    /// Server-side move in one drive or copy to another accessible drive. No copy-then-delete.
    /// A collision fails closed. Copy completion requires a monitor identity and destination readback.
    /// Returns false if cancelled before handing the mutation to Session. After handoff,
    /// allow the operation and its confirmation to finish, including an already queued copy.
    pub async fn transfer_library_item(
        &self,
        parent: &DriveFolder,
        entry: &DriveEntry,
        destination: &DriveFolder,
        action: LibraryTransfer,
        cancelled: &AtomicBool,
    ) -> Result<bool> {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let item = self.checked_library_item(parent, entry).await?;
        let target = self.library_destination(destination).await?;
        transfer_destination(parent, &item, &target, action)?;
        // Refuse the selected folder and its descendants, even when a caller bypasses the picker.
        if entry.is_folder() && target.drive_id == parent.drive_id {
            let mut ancestor = target.item_id.clone();
            for _ in 0..128 {
                if ancestor == item.id {
                    return Err(Error::LibraryOperation(
                        "a folder cannot be transferred into itself".into(),
                    ));
                }
                let body = self
                    .get(
                        &urls::drive_item(&target.drive_id, &ancestor),
                        &Scope::graph(FILES_SCOPE),
                    )
                    .await?;
                if body["root"].is_object() {
                    break;
                }
                let next = body["parentReference"]["id"].as_str().ok_or_else(|| {
                    Error::LibraryOperation("cannot verify the destination ancestry".into())
                })?;
                if next == ancestor {
                    return Err(Error::LibraryOperation(
                        "invalid destination ancestry".into(),
                    ));
                }
                // Refuse unbounded or cyclic ancestry if the drive root was not reached.
                ancestor = next.to_owned();
            }
            let body = self
                .get(
                    &urls::drive_item(&target.drive_id, &ancestor),
                    &Scope::graph(FILES_SCOPE),
                )
                .await?;
            if !body["root"].is_object() {
                return Err(Error::LibraryOperation(
                    "cannot verify the destination ancestry".into(),
                ));
            }
        }
        if self.library_conflict(&target, &item.name).await?.is_some() {
            return Err(Error::LibraryConflictChanged);
        }
        let scope = Scope::graph(FILES_SCOPE);
        let session = self.session();
        let parent_ref = json!({"driveId": target.drive_id, "id": target.item_id});
        match action {
            LibraryTransfer::Move => {
                let request = guarded_item_request(
                    parent,
                    &item,
                    Method::Patch,
                    Some(json!({
                        "parentReference": parent_ref,
                    })),
                )?;
                if cancelled.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                let answer = session.send(request, &scope).await?;
                if child_version(answer.body, &target)?.id != item.id {
                    return Err(Error::LibraryOperation(
                        "move identity could not be verified".into(),
                    ));
                }
            }
            LibraryTransfer::Copy => {
                if self.checked_library_item(parent, entry).await? != item {
                    return Err(Error::LibraryConflictChanged);
                }
                if cancelled.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                let answer = session
                    .request(
                        Method::Post,
                        &format!(
                            "{}/copy?%40microsoft.graph.conflictBehavior=fail",
                            urls::drive_item(&parent.drive_id, &item.id)
                        ),
                        &scope,
                        Some(json!({"parentReference": parent_ref})),
                    )
                    .await?;
                let monitor = answer.body["location"]
                    .as_str()
                    .and_then(session::trusted_url::copy_monitor_url)
                    .ok_or_else(|| {
                        Error::LibraryOperation(
                            "copy was submitted but its completion cannot be verified; refresh the destination"
                                .into(),
                        )
                    })?;
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
                // The submitted copy may outlive this client. Bound both polling and
                // destination verification, including HTTP waits and retry delays.
                tokio::time::timeout_at(deadline, async {
                    let copied_id = loop {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        // OneDrive may return the completed monitor body with HTTP 303.
                        // Read the response without following any redirect. A browser may
                        // refuse the redirect without exposing its body; keep that unconfirmed.
                        let response = session
                            .batch(
                                &[Request {
                                    anonymous: true,
                                    no_redirects: true,
                                    ..Request::get(monitor.as_str())
                                }],
                                &scope,
                            )
                            .await?
                            .into_iter()
                            .next()
                            .ok_or_else(|| {
                                Error::LibraryOperation(
                                    "copy completion could not be verified; refresh the destination before retrying".into(),
                                )
                            })?;
                        if response.status == 303 {
                            if response.body["status"].as_str() != Some("completed")
                                || response.body["resourceId"]
                                    .as_str()
                                    .is_none_or(|id| id.trim().is_empty())
                            {
                                return Err(Error::LibraryOperation(
                                    "copy completion could not be verified; refresh the destination before retrying".into(),
                                ));
                            }
                        } else if response.status == 0 || (300..400).contains(&response.status) {
                            return Err(Error::LibraryOperation(
                                "copy completion could not be verified; refresh the destination before retrying".into(),
                            ));
                        } else if !response.is_success() {
                            return Err(session::Error::api(
                                response.status,
                                monitor.as_str(),
                                response.body,
                            )
                            .into());
                        }
                        if response.status == 202 && response.body.is_null() {
                            continue;
                        }
                        if let Some(id) = copy_state(&response.body, &target)? {
                            break id;
                        }
                    };
                    if (target.drive_id == parent.drive_id && copied_id == item.id)
                        || self
                            .library_conflict(&target, &item.name)
                            .await?
                            .is_none_or(|copy| copy.id != copied_id)
                    {
                        return Err(Error::LibraryOperation(
                            "copy completion could not be verified at the destination".into(),
                        ));
                    }
                    Ok(())
                })
                .await
                .map_err(|_| {
                    Error::LibraryOperation(
                        "copy may still be running; refresh the destination before retrying".into(),
                    )
                })??;
            }
        }
        Ok(true)
    }

    pub async fn create_folder(&self, parent: &DriveFolder, name: &str) -> Result<DriveEntry> {
        let answer = self
            .session()
            .request(
                Method::Post,
                &urls::folder_create(&parent.drive_id, &parent.item_id),
                &Scope::graph(FILES_SCOPE),
                Some(json!({
                    "name": name,
                    "folder": {},
                    "@microsoft.graph.conflictBehavior": "rename",
                })),
            )
            .await?;
        let mut entry: DriveEntry = serde_json::from_value(answer.body)?;
        entry.fill_missing_drive_id(&parent.drive_id);
        Ok(entry)
    }
}

#[cfg(test)]
mod copy_tests;

#[cfg(test)]
mod tests {
    use serde_json::json;
    use session::Scope;

    use super::*;
    use crate::page::Page;

    fn page(body: serde_json::Value) -> Page<DriveEntry> {
        Page::parse(body, Scope::graph(FILES_SCOPE)).unwrap()
    }

    #[test]
    fn transfer_rejects_source_folder_same_destination_and_cross_drive_move() {
        let parent = DriveFolder {
            drive_id: "drive".into(),
            item_id: "parent".into(),
        };
        let item = child_version(
            json!({
                "id": "item", "name": "folder", "folder": {}, "eTag": "v1",
                "parentReference": {"driveId": "drive", "id": "parent"}
            }),
            &parent,
        )
        .unwrap();
        let same = DriveFolder {
            drive_id: "drive".into(),
            item_id: "item".into(),
        };
        let other = DriveFolder {
            drive_id: "other".into(),
            item_id: "target".into(),
        };
        assert!(transfer_destination(&parent, &item, &parent, LibraryTransfer::Copy).is_err());
        assert!(transfer_destination(&parent, &item, &same, LibraryTransfer::Move).is_err());
        assert!(transfer_destination(&parent, &item, &other, LibraryTransfer::Move).is_err());
        assert!(transfer_destination(&parent, &item, &other, LibraryTransfer::Copy).is_ok());
    }

    #[test]
    fn root_lookup_allows_omitted_parent_but_refuses_a_conflicting_drive() {
        let body = json!({"id":"actual-root", "name":"Root", "root":{}, "folder":{}});
        assert_eq!(
            checked_folder(body.clone(), "drive").unwrap().item_id,
            "actual-root"
        );
        let mut wrong = body;
        wrong["parentReference"] = json!({"driveId":"other"});
        assert!(checked_folder(wrong, "drive").is_err());
        assert!(checked_folder(json!({"id":"x","name":"Folder","folder":{}}), "drive").is_err());
    }

    #[test]
    fn copy_monitor_does_not_claim_queued_or_failed_copies_are_complete() {
        let target = DriveFolder {
            drive_id: "drive".into(),
            item_id: "parent".into(),
        };
        assert_eq!(
            copy_state(&json!({"status":"inProgress"}), &target).unwrap(),
            None
        );
        assert_eq!(
            copy_state(&json!({"status":"completed","resourceId":"new"}), &target).unwrap(),
            Some("new".to_owned())
        );
        assert!(matches!(
            copy_state(&json!({"status":"completed"}), &target),
            Err(Error::LibraryOperation(_))
        ));
        assert!(copy_state(&json!({"status":"failed"}), &target).is_err());
        assert!(copy_state(&json!({}), &target).is_err());
        assert!(
            copy_state(
                &json!({"id":"x","name":"X","parentReference":{"driveId":"other","id":"parent"}}),
                &target
            )
            .is_err()
        );
    }

    #[test]
    fn library_writes_are_bound_to_the_parent_identity_and_version() {
        let parent = DriveFolder {
            drive_id: "drive".into(),
            item_id: "parent".into(),
        };
        let mut body = json!({
            "id": "item", "name": "a.docx", "eTag": "version",
            "file": {}, "parentReference": {"id": "parent", "driveId": "drive"}
        });
        let item = child_version(body.clone(), &parent).unwrap();
        assert!(item.can_replace());
        let request = guarded_item_request(&parent, &item, Method::Delete, None).unwrap();
        assert_eq!(
            request.headers,
            vec![("If-Match".to_owned(), "version".to_owned())]
        );
        assert!(request.url.ends_with("/drives/drive/items/item"));
        body["parentReference"]["id"] = json!("elsewhere");
        assert!(child_version(body.clone(), &parent).is_err());
        body["parentReference"]["id"] = json!("parent");
        body["id"] = json!("parent");
        assert!(child_version(body.clone(), &parent).is_err());
        body["id"] = json!("item");
        body["eTag"] = json!("");
        let item = child_version(body.clone(), &parent).unwrap();
        assert!(!item.can_replace());
        assert!(guarded_item_request(&parent, &item, Method::Delete, None).is_err());
        body["eTag"] = json!("version");
        body["file"] = serde_json::Value::Null;
        assert!(!child_version(body, &parent).unwrap().can_replace());
    }

    #[test]
    fn download_listing_budget_counts_entries_and_pages_and_observes_cancellation() {
        let cancelled = AtomicBool::new(false);
        let mut budget = DownloadListingBudget::new(3);
        assert!(budget.begin_page(&cancelled).is_ok());
        assert!(budget.accept_page(2, &cancelled).is_ok());
        assert!(budget.begin_page(&cancelled).is_ok());
        assert!(budget.accept_page(1, &cancelled).is_ok());
        assert!(budget.accept_page(1, &cancelled).is_err());
        assert!(budget.accept_page(0, &cancelled).is_ok());

        let mut empty = DownloadListingBudget::new(0);
        for _ in 0..MAX_DOWNLOAD_LIST_PAGES {
            assert!(empty.begin_page(&cancelled).is_ok());
            assert!(empty.accept_page(0, &cancelled).is_ok());
        }
        assert!(empty.begin_page(&cancelled).is_err());

        let mut cancelled_budget = DownloadListingBudget::new(1);
        assert!(cancelled_budget.begin_page(&cancelled).is_ok());
        cancelled.store(true, Ordering::Relaxed);
        assert!(cancelled_budget.accept_page(1, &cancelled).is_err());
        assert!(cancelled_budget.begin_page(&cancelled).is_err());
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
}
