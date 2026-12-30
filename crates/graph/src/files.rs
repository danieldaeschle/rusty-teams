use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use session::{Method, Request, Scope, Session};

use crate::client::Graph;
use crate::error::{Error, Result};
use crate::library::DriveEntry;
use crate::outgoing::FileReference;
use crate::people::decode_binary;
use crate::urls;

pub(crate) const FILES_SCOPE: &str = "Files.ReadWrite";
const CHUNK_UNIT_BYTES: u64 = 327_680;
pub const UPLOAD_CHUNK_BYTES: u64 = 4 * CHUNK_UNIT_BYTES;
pub const DOWNLOAD_CHUNK_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CHUNK_RETRIES: usize = 3;
const MAX_NAME_ATTEMPTS: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveFolder {
    pub drive_id: String,
    pub item_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadDestination {
    ChatFiles,
    Folder(DriveFolder),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedFile {
    pub name: String,
    pub size: u64,
    pub download_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadedFile {
    pub drive_id: String,
    pub item_id: String,
    pub name: String,
    pub web_url: String,
    pub web_dav_url: Option<String>,
    pub etag: String,
    /// Stored in the home tenant's OneDrive while a guest org is open.
    #[serde(default)]
    pub home_drive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShareRole {
    Read,
    Write,
}

/// What a check of a SharePoint link says about the people it is sent to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkAccess {
    pub someone_lacks: bool,
    /// The link opens only for those who have access now, not for whoever joins later.
    pub later_people_lack: bool,
    /// Whether the user may give those access who lack it.
    pub can_invite: bool,
}

/// Who gets access to a shared file. A file in the home drive of a guest org takes emails,
/// because the guest org's user ids do not exist in the home tenant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipient {
    ObjectId(String),
    Email(String),
}

impl UploadedFile {
    pub fn reference(&self) -> Option<FileReference> {
        Some(FileReference {
            attachment_id: etag_guid(&self.etag)?,
            content_url: self
                .web_dav_url
                .clone()
                .unwrap_or_else(|| self.web_url.clone()),
            name: self.name.clone(),
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DriveItem {
    id: String,
    name: String,
    #[serde(default)]
    web_url: String,
    web_dav_url: Option<String>,
    #[serde(default)]
    e_tag: String,
    parent_reference: Option<ParentReference>,
}

#[derive(Debug, Deserialize)]
struct SharedItem {
    name: String,
    size: Option<u64>,
    #[serde(default, rename = "@microsoft.graph.downloadUrl")]
    download_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParentReference {
    drive_id: Option<String>,
}

impl DriveItem {
    fn drive_id(&self) -> Option<String> {
        self.parent_reference.as_ref()?.drive_id.clone()
    }
}

fn shared_file(body: serde_json::Value) -> Result<SharedFile> {
    let item: SharedItem = serde_json::from_value(body)?;
    let download_url = item
        .download_url
        .filter(|url| !url.is_empty())
        .ok_or_else(|| Error::Download("the file has no download link".into()))?;
    let size = item
        .size
        .ok_or_else(|| Error::Download("size unknown".into()))?;
    Ok(SharedFile {
        name: item.name,
        size,
        download_url,
    })
}

/// `"{GUID},3"` becomes `GUID`.
pub fn etag_guid(etag: &str) -> Option<String> {
    let start = etag.find('{')? + 1;
    let length = etag[start..].find('}')?;
    let guid = &etag[start..start + length];
    (!guid.is_empty()).then(|| guid.to_owned())
}

/// Inclusive range of the chunk that starts at `start`; a multiple of 320 KiB long except at the end.
pub fn chunk_range_at(start: u64, total: u64) -> (u64, u64) {
    (start, (start + UPLOAD_CHUNK_BYTES).min(total) - 1)
}

pub fn chunk_ranges(total: u64) -> Vec<(u64, u64)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < total {
        let range = chunk_range_at(start, total);
        start = range.1 + 1;
        ranges.push(range);
    }
    ranges
}

/// The `u!` sharing token for a file URL: base64url without padding.
pub fn share_id(url: &str) -> String {
    format!("u!{}", URL_SAFE_NO_PAD.encode(url))
}

/// A download link opens the file without a sign-in, so an error only names its host.
fn without_download_link(error: session::Error) -> session::Error {
    match error {
        session::Error::Api {
            status,
            url,
            message,
            body,
        } => session::Error::Api {
            status,
            url: url
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .splitn(4, '/')
                .take(3)
                .collect::<Vec<_>>()
                .join("/"),
            message,
            body,
        },
        other => other,
    }
}

/// Inclusive ranges of at most `chunk` bytes that cover `total` bytes.
pub fn download_ranges(total: u64, chunk: u64) -> Vec<(u64, u64)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < total {
        let end = (start + chunk).min(total) - 1;
        ranges.push((start, end));
        start = end + 1;
    }
    ranges
}

fn range_header(start: u64, end: Option<u64>) -> String {
    match end {
        Some(end) => format!("bytes={start}-{end}"),
        None => format!("bytes={start}-"),
    }
}

/// First byte the server still wants, from `nextExpectedRanges` (`["1310720-"]`).
pub fn next_expected_start(body: &Value) -> Option<u64> {
    let range = body
        .get("nextExpectedRanges")?
        .as_array()?
        .first()?
        .as_str()?;
    range.split('-').next()?.parse().ok()
}

struct SessionGuard {
    session: Session,
    url: String,
    armed: bool,
}

impl SessionGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let session = self.session.clone();
        let request = Request {
            method: Method::Delete,
            anonymous: true,
            ..Request::get(std::mem::take(&mut self.url))
        };
        runtime.spawn(async move {
            let _ = session.send(request, &Scope::graph(FILES_SCOPE)).await;
        });
    }
}

pub fn content_range(start: u64, end: u64, total: u64) -> String {
    format!("bytes {start}-{end}/{total}")
}

pub fn percent_done(sent: u64, total: u64) -> u8 {
    if total == 0 {
        return 100;
    }
    (sent.min(total) * 100 / total) as u8
}

pub fn numbered_name(file_name: &str, number: usize) -> String {
    if number == 0 {
        return file_name.to_owned();
    }
    match file_name.rfind('.') {
        Some(dot) if dot > 0 => format!("{} {number}{}", &file_name[..dot], &file_name[dot..]),
        _ => format!("{file_name} {number}"),
    }
}

impl Graph {
    /// How often the name is taken already.
    /// conflictBehavior=rename was not honored on upload sessions: a same-named upload replaced the file.
    async fn free_number(
        &self,
        session: &Session,
        destination: &UploadDestination,
        file_name: &str,
    ) -> Result<usize> {
        for number in 0..MAX_NAME_ATTEMPTS {
            let url = match destination {
                UploadDestination::ChatFiles => urls::chat_files_item(file_name, number),
                UploadDestination::Folder(folder) => urls::folder_item(
                    &folder.drive_id,
                    &folder.item_id,
                    &numbered_name(file_name, number),
                ),
            };
            match session
                .request(Method::Get, &url, &Scope::graph(FILES_SCOPE), None)
                .await
            {
                Ok(_) => continue,
                Err(session::Error::Api { status: 404, .. }) => return Ok(number),
                Err(error) => return Err(error.into()),
            }
        }
        Err(Error::Upload(format!("no free name for {file_name}")))
    }

    pub async fn channel_files_folder(
        &self,
        team_id: &str,
        channel_id: &str,
    ) -> Result<DriveFolder> {
        let answer = self
            .session()
            .request(
                Method::Get,
                &urls::channel_files_folder(team_id, channel_id),
                &Scope::graph(FILES_SCOPE),
                None,
            )
            .await?;
        let item: DriveItem = serde_json::from_value(answer.body)?;
        let drive_id = item
            .drive_id()
            .ok_or_else(|| Error::Upload("the channel folder has no drive".into()))?;
        Ok(DriveFolder {
            drive_id,
            item_id: item.id,
        })
    }

    pub async fn find_folder_item(
        &self,
        folder: &DriveFolder,
        file_name: &str,
    ) -> Result<Option<DriveEntry>> {
        let url = urls::folder_item(&folder.drive_id, &folder.item_id, file_name);
        match self
            .session()
            .request(Method::Get, &url, &Scope::graph(FILES_SCOPE), None)
            .await
        {
            Ok(answer) => Ok(Some(serde_json::from_value(answer.body)?)),
            Err(session::Error::Api { status: 404, .. }) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub async fn upload_file(
        &self,
        destination: &UploadDestination,
        file_name: &str,
        bytes: &[u8],
        progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        self.upload_file_with_rename(destination, file_name, bytes, true, progress)
            .await
    }

    pub async fn upload_library_file(
        &self,
        folder: &DriveFolder,
        file_name: &str,
        bytes: &[u8],
        rename_on_conflict: bool,
        progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        self.upload_file_with_rename(
            &UploadDestination::Folder(folder.clone()),
            file_name,
            bytes,
            rename_on_conflict,
            progress,
        )
        .await
    }

    /// Replaces an existing file in a channel library while preserving its driveItem identity,
    /// links, permissions, and version history. Fails with `LibraryItemChanged` if the item's
    /// eTag changed since it was listed/prompted.
    pub async fn replace_library_file(
        &self,
        folder: &DriveFolder,
        entry: &DriveEntry,
        bytes: &[u8],
        progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        if bytes.is_empty() {
            return Err(Error::EmptyUpload);
        }
        if entry.is_folder() || !entry.can_modify_in(folder) {
            return Err(Error::LibraryItemChanged);
        }
        let etag = entry.e_tag.as_deref().ok_or(Error::LibraryItemChanged)?;
        let scope = Scope::graph(FILES_SCOPE);
        let item_url = urls::drive_item(&folder.drive_id, &entry.id);
        let raw = self.get(&item_url, &scope).await?;
        let current: DriveEntry = serde_json::from_value(raw)?;
        if current.is_folder()
            || !current.can_modify_in(folder)
            || current.id != entry.id
            || current.name != entry.name
            || current.e_tag.as_deref() != Some(etag)
        {
            return Err(Error::LibraryItemChanged);
        }
        let session = self.session();
        let created = session
            .send(
                Request {
                    method: Method::Post,
                    body: Some(json!({"item": {"@microsoft.graph.conflictBehavior": "replace"}})),
                    headers: vec![("If-Match".into(), etag.to_owned())],
                    ..Request::get(urls::drive_item_upload_session(&folder.drive_id, &entry.id))
                },
                &scope,
            )
            .await?;
        let upload_url = created
            .body
            .get("uploadUrl")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Upload("no upload URL in the answer".into()))?
            .to_owned();
        upload_chunks_to_session(
            session,
            &scope,
            upload_url,
            &entry.name,
            false,
            bytes,
            progress,
        )
        .await
    }

    async fn upload_file_with_rename(
        &self,
        destination: &UploadDestination,
        file_name: &str,
        bytes: &[u8],
        rename_on_conflict: bool,
        progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        if bytes.is_empty() {
            return Err(Error::EmptyUpload);
        }
        let scope = Scope::graph(FILES_SCOPE);
        let home_drive =
            matches!(destination, UploadDestination::ChatFiles) && self.has_home_drive();
        let session = self.drive_session(home_drive)?;
        let number = if rename_on_conflict {
            self.free_number(session, destination, file_name).await?
        } else {
            0
        };
        let session_url = match destination {
            UploadDestination::ChatFiles => urls::chat_files_upload_session(file_name, number),
            UploadDestination::Folder(folder) => urls::folder_upload_session(
                &folder.drive_id,
                &folder.item_id,
                &numbered_name(file_name, number),
            ),
        };
        let created = session
            .request(
                Method::Post,
                &session_url,
                &scope,
                Some(json!({"item": {"@microsoft.graph.conflictBehavior": "fail"}})),
            )
            .await?;
        let upload_url = created
            .body
            .get("uploadUrl")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Upload("no upload URL in the answer".into()))?
            .to_owned();
        upload_chunks_to_session(
            session, &scope, upload_url, file_name, home_drive, bytes, progress,
        )
        .await
    }

    pub async fn resolve_share(&self, open_url: &str) -> Result<SharedFile> {
        let url = urls::shared_drive_item(&share_id(open_url));
        self.drive_item_request(&url).await
    }

    /// What the file at `open_url` says, as HTML. Only for the formats Graph converts, such as
    /// Loop components.
    pub async fn shared_file_as_html(&self, open_url: &str) -> Result<String> {
        let url = urls::shared_drive_item_as_html(&share_id(open_url));
        match self.html_request(self.session(), &url).await {
            Err(error) if unauthorized(&error) && self.has_home_drive() => {
                self.html_request(self.drive_session(true)?, &url).await
            }
            other => other,
        }
    }

    async fn html_request(&self, session: &Session, url: &str) -> Result<String> {
        let answer = session
            .request(Method::Get, url, &Scope::graph(FILES_SCOPE), None)
            .await?;
        match answer.body {
            serde_json::Value::String(html) => Ok(html),
            _ => Err(Error::Download("the file did not come as HTML".into())),
        }
    }

    pub async fn resolve_drive_item(&self, drive_id: &str, item_id: &str) -> Result<SharedFile> {
        let url = urls::drive_item(drive_id, item_id);
        self.drive_item_request(&url).await
    }

    /// A guest-org session cannot see a file that lives in the home OneDrive.
    /// A 401 there is retried with the home session.
    async fn drive_item_request(&self, url: &str) -> Result<SharedFile> {
        match self.item_request(self.session(), url).await {
            Err(error) if unauthorized(&error) && self.has_home_drive() => {
                self.item_request(self.drive_session(true)?, url).await
            }
            other => other,
        }
    }

    async fn item_request(&self, session: &Session, url: &str) -> Result<SharedFile> {
        let answer = session
            .request(Method::Get, url, &Scope::graph(FILES_SCOPE), None)
            .await?;
        shared_file(answer.body)
    }

    pub async fn download_range(
        &self,
        download_url: &str,
        start: u64,
        end: Option<u64>,
    ) -> Result<Vec<u8>> {
        let request = Request::anonymous_binary_get(
            download_url,
            vec![("Range".to_owned(), range_header(start, end))],
        );
        let answer = self
            .session()
            .send(request, &Scope::graph(FILES_SCOPE))
            .await
            .map_err(without_download_link)?;
        if start > 0 && answer.status != 206 {
            return Err(Error::Download(format!(
                "range ignored (HTTP {})",
                answer.status
            )));
        }
        Ok(decode_binary(download_url, answer)?.bytes)
    }

    pub async fn delete_uploaded(&self, drive_id: &str, item_id: &str, etag: &str) -> Result<()> {
        self.session()
            .send(
                delete_request(drive_id, item_id, etag),
                &Scope::graph(FILES_SCOPE),
            )
            .await?;
        Ok(())
    }

    /// `Some` is the sharing-link URL when Graph returned one. The chat message should
    /// carry that link: a specific-people grant is redeemed through it, not the item URL.
    pub async fn share_item(
        &self,
        file: &UploadedFile,
        recipients: &[Recipient],
        role: ShareRole,
    ) -> Result<Option<String>> {
        if recipients.is_empty() {
            return Ok(None);
        }
        let (url, body) = share_request(file, recipients, role);
        let answer = self
            .drive_session(file.home_drive)?
            .request(Method::Post, &url, &Scope::graph(FILES_SCOPE), Some(body))
            .await
            .map_err(share_error)?;
        Ok(answer
            .body
            .pointer("/link/webUrl")
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    /// `None` when `url` is no SharePoint link.
    pub async fn link_access(
        &self,
        url: &str,
        recipients: &[Recipient],
    ) -> Result<Option<LinkAccess>> {
        let Some(origin) = sharepoint_origin(url) else {
            return Ok(None);
        };
        if self
            .link_scope(url)
            .await
            .is_some_and(|scope| matches!(scope.as_str(), "anonymous" | "organization"))
        {
            return Ok(Some(LinkAccess::default()));
        }
        let answer = self
            .session()
            .request(
                Method::Post,
                &format!(
                    "{origin}/_api/v2.0/shares/{}/permission/checkAccess",
                    share_id(url)
                ),
                &Scope::new(origin, ".default"),
                Some(json!({"recipients": recipient_list(recipients)})),
            )
            .await?;
        Ok(Some(parse_link_access(&answer.body)))
    }

    /// Whom a sharing link lets in. `None` for a plain address of a file.
    async fn link_scope(&self, url: &str) -> Option<String> {
        let answer = self
            .session()
            .request(
                Method::Get,
                &urls::share_permission(&share_id(url)),
                &Scope::graph(FILES_SCOPE),
                None,
            )
            .await
            .ok()?;
        Some(answer.body.pointer("/link/scope")?.as_str()?.to_owned())
    }

    /// Lets the people in who are not on a link for specific people yet. The access to the file
    /// itself, given before, is not enough to open such a link.
    pub async fn grant_link(
        &self,
        url: &str,
        recipients: &[Recipient],
        role: ShareRole,
    ) -> Result<()> {
        if self.link_scope(url).await.as_deref() != Some("users") {
            return Ok(());
        }
        self.session()
            .request(
                Method::Post,
                &format!("{}/grant", urls::share_permission(&share_id(url))),
                &Scope::graph(FILES_SCOPE),
                Some(json!({
                    "recipients": recipient_list(recipients),
                    "roles": [role.graph_name()],
                })),
            )
            .await
            .map_err(share_error)?;
        Ok(())
    }
}

impl ShareRole {
    fn graph_name(self) -> &'static str {
        match self {
            ShareRole::Read => "read",
            ShareRole::Write => "write",
        }
    }
}

/// The site a SharePoint link is on. Only these hosts may get a token for themselves.
pub fn sharepoint_origin(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?;
    (url.scheme() == "https" && url.port().is_none() && host.ends_with(".sharepoint.com"))
        .then(|| url.origin().ascii_serialization())
}

/// People whom SharePoint cannot tell apart are left out, as in Teams.
fn parse_link_access(body: &Value) -> LinkAccess {
    let lacking: Vec<&Value> = body["value"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|person| person["@canBeInvited.reason"] != "CouldNotResolve")
        .filter(|person| person["hasAccess"] == false)
        .collect();
    LinkAccess {
        someone_lacks: !lacking.is_empty(),
        later_people_lack: true,
        can_invite: !lacking.is_empty()
            && lacking.iter().all(|person| person["canBeInvited"] != false),
    }
}

fn recipient_list(recipients: &[Recipient]) -> Vec<Value> {
    recipients
        .iter()
        .map(|recipient| match recipient {
            Recipient::ObjectId(id) => json!({"objectId": id}),
            Recipient::Email(email) => json!({"email": email}),
        })
        .collect()
}

fn unauthorized(error: &Error) -> bool {
    matches!(
        error,
        Error::Session(session::Error::Api { status: 401, .. })
    )
}

/// Sharing errors carry a generic message; the code and inner error in the body name the cause.
pub(crate) fn share_error(error: session::Error) -> Error {
    match error {
        session::Error::Api { status, body, .. } => {
            let code = body
                .pointer("/error/code")
                .and_then(Value::as_str)
                .unwrap_or("");
            let detail = format!("HTTP {status}: {}", body.pointer("/error").unwrap_or(&body));
            // Only the organization's sharing policy. A 401 or a network error stays a failure
            // the user can retry, instead of the "does not allow sharing" notice.
            if code.eq_ignore_ascii_case("sharingFailed") {
                Error::SharingDenied(detail)
            } else {
                Error::Upload(format!("sharing answered {detail}"))
            }
        }
        other => other.into(),
    }
}

fn delete_request(drive_id: &str, item_id: &str, etag: &str) -> Request {
    let mut request = Request::delete(urls::drive_item(drive_id, item_id));
    if !etag.is_empty() {
        request.headers.push(("If-Match".into(), etag.into()));
    }
    request
}

/// A file in the home drive gets a specific-people link like Teams creates for a guest's chat
/// files: an invite fails there because the other org's people are not guests of the home tenant
/// yet, while a link lets them in when they open it.
fn share_request(
    file: &UploadedFile,
    recipients: &[Recipient],
    role: ShareRole,
) -> (String, Value) {
    let recipients = recipient_list(recipients);
    if file.home_drive {
        return (
            urls::drive_item_create_link(&file.drive_id, &file.item_id),
            json!({
                "type": match role {
                    ShareRole::Read => "view",
                    ShareRole::Write => "edit",
                },
                "scope": "users",
                "recipients": recipients,
            }),
        );
    }
    (
        urls::drive_item_invite(&file.drive_id, &file.item_id),
        json!({
            "recipients": recipients,
            "roles": [role.graph_name()],
            "requireSignIn": true,
            "sendInvitation": false,
        }),
    )
}

async fn upload_chunks_to_session(
    session: &Session,
    scope: &Scope,
    upload_url: String,
    shown_name: &str,
    home_drive: bool,
    bytes: &[u8],
    progress: &(dyn Fn(u8) + Send + Sync),
) -> Result<UploadedFile> {
    let mut guard = SessionGuard {
        session: session.clone(),
        url: upload_url.clone(),
        armed: true,
    };
    let total = bytes.len() as u64;
    progress(0);
    let mut offset = 0;
    let mut failures = 0;
    while offset < total {
        let (start, end) = chunk_range_at(offset, total);
        let request = Request::anonymous_bytes(
            Method::Put,
            upload_url.clone(),
            vec![("Content-Range".to_owned(), content_range(start, end, total))],
            STANDARD.encode(&bytes[start as usize..=end as usize]),
        );
        match session.send(request, scope).await {
            Ok(answer) if matches!(answer.status, 200 | 201) => {
                guard.disarm();
                progress(100);
                let mut uploaded = finished_item(answer.body)?;
                uploaded.name = shown_name.to_owned();
                uploaded.home_drive = home_drive;
                return Ok(uploaded);
            }
            Ok(_) => {
                failures = 0;
                offset = end + 1;
                progress(percent_done(offset, total).min(99));
            }
            Err(error) => {
                failures += 1;
                if failures > MAX_CHUNK_RETRIES {
                    return Err(error.into());
                }
                if let Some(next) = resume_offset(session, &upload_url, scope).await {
                    offset = next.min(total);
                }
            }
        }
    }
    Err(Error::Upload(
        "the last chunk did not finish the upload".into(),
    ))
}

pub(crate) fn finished_item(body: Value) -> Result<UploadedFile> {
    let item: DriveItem = serde_json::from_value(body)?;
    let drive_id = item
        .drive_id()
        .ok_or_else(|| Error::Upload("the uploaded file has no drive".into()))?;
    Ok(UploadedFile {
        drive_id,
        item_id: item.id,
        name: item.name,
        web_url: item.web_url,
        web_dav_url: item.web_dav_url,
        etag: item.e_tag,
        home_drive: false,
    })
}

async fn resume_offset(session: &Session, upload_url: &str, scope: &Scope) -> Option<u64> {
    let request = Request {
        anonymous: true,
        ..Request::get(upload_url)
    };
    let answer = session.send(request, scope).await.ok()?;
    next_expected_start(&answer.body)
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbered_name_goes_before_the_extension() {
        assert_eq!(super::numbered_name("plan.pdf", 0), "plan.pdf");
        assert_eq!(super::numbered_name("plan.pdf", 1), "plan 1.pdf");
        assert_eq!(
            super::numbered_name("archive.tar.gz", 2),
            "archive.tar 2.gz"
        );
        assert_eq!(super::numbered_name("README", 3), "README 3");
        assert_eq!(super::numbered_name(".env", 1), ".env 1");
    }

    use super::*;

    #[test]
    fn discarding_an_upload_only_deletes_the_uploaded_version() {
        let etag = r#""{GUID},2""#;
        let request = delete_request("drive", "item", etag);
        assert_eq!(request.method, Method::Delete);
        assert_eq!(request.url, urls::drive_item("drive", "item"));
        assert_eq!(request.headers, [("If-Match".to_owned(), etag.to_owned())]);
    }

    #[test]
    fn etag_guid_is_the_part_between_braces() {
        assert_eq!(
            etag_guid("\"{4F2A9C1E-0B7D-4C3A-9E55-1A2B3C4D5E6F},3\""),
            Some("4F2A9C1E-0B7D-4C3A-9E55-1A2B3C4D5E6F".to_owned())
        );
        assert_eq!(etag_guid("\"abc,3\""), None);
        assert_eq!(etag_guid("{}"), None);
        assert_eq!(etag_guid(""), None);
    }

    #[test]
    fn share_id_is_base64url_without_padding() {
        assert_eq!(share_id("a"), "u!YQ");
        assert_eq!(share_id("ab"), "u!YWI");
        assert_eq!(share_id("abc"), "u!YWJj");
        assert_eq!(share_id("a?>"), "u!YT8-");
        let id = share_id("https://contoso.sharepoint.com/:w:/r/sites/x/Doc.docx?d=w1&csf=1");
        assert!(id.starts_with("u!") && !id.contains(['=', '+', '/']));
    }

    #[test]
    fn a_failed_download_does_not_show_the_link() {
        let error = session::Error::api(
            403,
            "https://contoso.sharepoint.com/_layouts/15/download.aspx?tempauth=secret",
            json!("expired"),
        );
        assert_eq!(
            without_download_link(error).to_string(),
            "HTTP 403: \"expired\" (https://contoso.sharepoint.com)"
        );
    }

    #[test]
    fn download_ranges_cover_the_file_in_order() {
        assert!(download_ranges(0, 10).is_empty());
        assert_eq!(download_ranges(1, 10), vec![(0, 0)]);
        assert_eq!(download_ranges(10, 10), vec![(0, 9)]);
        assert_eq!(download_ranges(25, 10), vec![(0, 9), (10, 19), (20, 24)]);
        let ranges = download_ranges(2 * DOWNLOAD_CHUNK_BYTES + 5, DOWNLOAD_CHUNK_BYTES);
        assert_eq!(ranges.len(), 3);
        assert_eq!(
            ranges[2],
            (2 * DOWNLOAD_CHUNK_BYTES, 2 * DOWNLOAD_CHUNK_BYTES + 4)
        );
    }

    #[test]
    fn range_header_is_inclusive() {
        assert_eq!(range_header(0, Some(4_194_303)), "bytes=0-4194303");
        assert_eq!(range_header(8_388_608, None), "bytes=8388608-");
    }

    #[test]
    fn share_and_item_lookups_keep_the_download_url_by_not_selecting_fields() {
        assert!(!urls::shared_drive_item("u!abc").contains("$select"));
        assert!(!urls::drive_item("b!d", "01ABC").contains("$select"));
    }

    #[test]
    fn a_file_without_a_download_link_is_an_error() {
        assert!(shared_file(json!({"name": "a", "size": 1})).is_err());
        let shared = shared_file(json!({
            "name": "a", "size": 1, "@microsoft.graph.downloadUrl": "https://dl.example/a"
        }))
        .unwrap();
        assert_eq!(shared.download_url, "https://dl.example/a");
    }

    #[test]
    fn shared_item_reads_the_download_url() {
        let item: SharedItem = serde_json::from_value(json!({
            "id": "1", "name": "plan.pdf", "size": 12,
            "@microsoft.graph.downloadUrl": "https://dl.example/x"
        }))
        .unwrap();
        assert_eq!(item.download_url.as_deref(), Some("https://dl.example/x"));
        assert_eq!(item.size, Some(12));
        let without_size: SharedItem =
            serde_json::from_value(json!({"id": "1", "name": "a"})).unwrap();
        assert_eq!(without_size.size, None);
    }

    #[test]
    fn small_files_are_one_chunk() {
        assert_eq!(chunk_ranges(1), vec![(0, 0)]);
        assert_eq!(
            chunk_ranges(UPLOAD_CHUNK_BYTES),
            vec![(0, UPLOAD_CHUNK_BYTES - 1)]
        );
        assert!(chunk_ranges(0).is_empty());
    }

    #[test]
    fn chunks_are_multiples_of_320_kib_except_the_last() {
        let total = 2 * UPLOAD_CHUNK_BYTES + 12_345;
        let ranges = chunk_ranges(total);
        assert_eq!(ranges.len(), 3);
        for (start, end) in &ranges[..2] {
            assert_eq!((end + 1 - start) % CHUNK_UNIT_BYTES, 0);
            assert_eq!(end + 1 - start, UPLOAD_CHUNK_BYTES);
        }
        let (last_start, last_end) = ranges[2];
        assert_eq!(last_end + 1 - last_start, 12_345);
        assert_eq!(last_end + 1, total);
    }

    #[test]
    fn chunks_are_contiguous_and_cover_the_file() {
        let total = 3 * UPLOAD_CHUNK_BYTES - 7;
        let ranges = chunk_ranges(total);
        assert_eq!(ranges[0].0, 0);
        for pair in ranges.windows(2) {
            assert_eq!(pair[0].1 + 1, pair[1].0);
        }
        assert_eq!(ranges.last().unwrap().1 + 1, total);
    }

    #[test]
    fn resume_offset_comes_from_the_next_expected_range() {
        assert_eq!(
            next_expected_start(&json!({"nextExpectedRanges": ["1310720-"]})),
            Some(1_310_720)
        );
        assert_eq!(
            next_expected_start(&json!({"nextExpectedRanges": ["26-100", "200-"]})),
            Some(26)
        );
        assert_eq!(
            next_expected_start(&json!({"nextExpectedRanges": []})),
            None
        );
        assert_eq!(next_expected_start(&json!({})), None);
    }

    #[test]
    fn chunk_size_stays_well_under_the_evaluate_timeout() {
        assert_eq!(UPLOAD_CHUNK_BYTES, 1_310_720);
        assert_eq!(chunk_range_at(1_310_720, 2_000_000), (1_310_720, 1_999_999));
    }

    #[test]
    fn content_range_header_matches_graph() {
        assert_eq!(
            content_range(0, 5_242_879, 6_000_000),
            "bytes 0-5242879/6000000"
        );
    }

    #[test]
    fn progress_is_a_percentage() {
        assert_eq!(percent_done(0, 200), 0);
        assert_eq!(percent_done(50, 200), 25);
        assert_eq!(percent_done(200, 200), 100);
        assert_eq!(percent_done(5, 0), 100);
    }

    #[test]
    fn only_sharing_failed_is_a_denied_share() {
        let denied = share_error(session::Error::api(
            403,
            "https://graph.microsoft.com/createLink",
            json!({"error": {"code": "sharingFailed", "message": "blocked"}}),
        ));
        assert!(matches!(denied, Error::SharingDenied(_)));
        let unauthorized = share_error(session::Error::api(
            401,
            "https://graph.microsoft.com/createLink",
            json!({"error": {"code": "InvalidAuthenticationToken", "message": "no"}}),
        ));
        assert!(matches!(unauthorized, Error::Upload(_)));
    }

    #[test]
    fn only_sharepoint_hosts_get_a_token_of_their_own() {
        assert_eq!(
            sharepoint_origin("https://contoso-my.sharepoint.com/:w:/g/personal/a/x?e=1")
                .as_deref(),
            Some("https://contoso-my.sharepoint.com")
        );
        for other in [
            "http://contoso.sharepoint.com/x",
            "https://contoso.sharepoint.com:444/x",
            "https://sharepoint.com.example.org/x",
            "https://evilsharepoint.com/x",
            "https://user@example.org/.sharepoint.com",
            "no link",
        ] {
            assert_eq!(sharepoint_origin(other), None, "{other}");
        }
    }

    #[test]
    fn a_link_check_says_who_lacks_access_and_whether_they_can_get_it() {
        let check = |people: Value| {
            let access = parse_link_access(&json!({ "value": people }));
            (access.someone_lacks, access.can_invite)
        };
        let person = |has: bool, invite: bool| json!({"hasAccess": has, "canBeInvited": invite});
        assert_eq!(check(json!([])), (false, false));
        assert_eq!(check(json!([person(true, false)])), (false, false));
        assert_eq!(
            check(json!([person(true, false), person(false, true)])),
            (true, true)
        );
        assert_eq!(
            check(json!([person(false, true), person(false, false)])),
            (true, false)
        );
        assert_eq!(
            check(json!([{"hasAccess": false, "@canBeInvited.reason": "CouldNotResolve"}])),
            (false, false)
        );
    }

    #[test]
    fn a_home_drive_file_is_shared_with_a_specific_people_link() {
        let file = UploadedFile {
            drive_id: "d".into(),
            item_id: "i".into(),
            name: "a.xlsx".into(),
            web_url: "https://x/web".into(),
            web_dav_url: None,
            etag: "\"{AAAA},1\"".into(),
            home_drive: true,
        };
        let (url, body) = share_request(
            &file,
            &[Recipient::Email("ada@example.com".into())],
            ShareRole::Read,
        );
        assert!(url.ends_with("/drives/d/items/i/createLink"));
        assert_eq!(
            body,
            json!({"type": "view", "scope": "users", "recipients": [{"email": "ada@example.com"}]})
        );
        let (url, _) = share_request(
            &UploadedFile {
                home_drive: false,
                ..file
            },
            &[Recipient::ObjectId("u".into())],
            ShareRole::Read,
        );
        assert!(url.ends_with("/drives/d/items/i/invite"));
    }

    #[test]
    fn uploaded_file_reference_prefers_the_webdav_url() {
        let mut file = UploadedFile {
            drive_id: "d".into(),
            item_id: "i".into(),
            name: "a.pdf".into(),
            web_url: "https://x/web".into(),
            web_dav_url: Some("https://x/dav".into()),
            etag: "\"{AAAA},1\"".into(),
            home_drive: false,
        };
        let reference = file.reference().unwrap();
        assert_eq!(reference.attachment_id, "AAAA");
        assert_eq!(reference.content_url, "https://x/dav");
        file.web_dav_url = None;
        assert_eq!(file.reference().unwrap().content_url, "https://x/web");
        file.etag = "nope".into();
        assert!(file.reference().is_none());
    }

    #[test]
    fn drive_item_answer_parses() {
        let item = finished_item(json!({
            "id": "01F", "name": "a.pdf", "webUrl": "https://x/web",
            "webDavUrl": "https://x/dav", "eTag": "\"{AAAA},2\"",
            "parentReference": {"driveId": "b!d"}
        }))
        .unwrap();
        assert_eq!(item.drive_id, "b!d");
        assert_eq!(item.item_id, "01F");
        assert_eq!(item.web_dav_url.as_deref(), Some("https://x/dav"));
    }

    struct FilesTab(session::TabControl);
    impl session::Transport for FilesTab {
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
            panic!("files fixture must not reload the app")
        }

        fn diagnose(
            &self,
            _apps: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            panic!("files fixture must not diagnose a login")
        }
    }

    async fn serve_requests(
        tab: &mut session::TabChannel,
        expected: Vec<(&str, &str, u16, Value)>,
    ) {
        for (method, url_suffix, status, body) in expected {
            let mut command = tab.commands.recv().await.expect("expected request");
            assert_eq!(command.method, "Runtime.evaluate");
            let expression = command.params["expression"].as_str().unwrap();
            let offset = expression.rfind(")({").unwrap() + 2;
            let payload: Value =
                serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
            let requests = payload["requests"].as_array().unwrap();
            assert_eq!(requests.len(), 1);
            let req = &requests[0];
            assert_eq!(req["method"], method);
            assert!(
                req["url"].as_str().unwrap().ends_with(url_suffix),
                "unexpected url: {}",
                req["url"]
            );
            assert!(command.begin_dispatch());
            command.respond(Ok(json!({
                "result": {"value": {"results": [{"status": status, "body": body}]}}
            })));
        }
    }

    #[test]
    fn find_folder_item_returns_none_on_404_and_entry_on_200() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut tab = session::TabChannel::new(false);
            let session = Session::with_transport(
                std::sync::Arc::new(FilesTab(tab.control.clone())),
                session::SessionConfig {
                    native_http: false,
                    apps: &[session::App::Teams],
                    ..session::SessionConfig::default()
                },
            )
            .await
            .unwrap();
            let graph = Graph::new(session);
            let folder = DriveFolder {
                drive_id: "b!d".into(),
                item_id: "01F".into(),
            };

            let serve = serve_requests(
                &mut tab,
                vec![
                    (
                        "GET",
                        "/drives/b%21d/items/01F:/Missing.docx",
                        404,
                        json!({"error": {"code": "itemNotFound"}}),
                    ),
                    (
                        "GET",
                        "/drives/b%21d/items/01F:/Report.docx",
                        200,
                        json!({
                            "id": "item-1",
                            "name": "Report.docx",
                            "eTag": "\"v1\"",
                            "file": {},
                            "parentReference": {"driveId": "b!d", "id": "01F"}
                        }),
                    ),
                ],
            );
            let work = async {
                assert!(
                    graph
                        .find_folder_item(&folder, "Missing.docx")
                        .await
                        .unwrap()
                        .is_none()
                );
                let found = graph
                    .find_folder_item(&folder, "Report.docx")
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(found.id, "item-1");
                assert_eq!(found.e_tag.as_deref(), Some("\"v1\""));
            };
            tokio::join!(serve, work);
        });
    }

    #[test]
    fn replace_library_file_checks_etag_before_creating_session() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut tab = session::TabChannel::new(false);
            let session = Session::with_transport(
                std::sync::Arc::new(FilesTab(tab.control.clone())),
                session::SessionConfig {
                    native_http: false,
                    apps: &[session::App::Teams],
                    ..session::SessionConfig::default()
                },
            )
            .await
            .unwrap();
            let graph = Graph::new(session);
            let folder = DriveFolder {
                drive_id: "b!d".into(),
                item_id: "01F".into(),
            };
            let entry: DriveEntry = serde_json::from_value(json!({
                "id": "item-1",
                "name": "Report.docx",
                "eTag": "\"v1\"",
                "file": {},
                "parentReference": {"driveId": "b!d", "id": "01F"}
            }))
            .unwrap();

            let serve = serve_requests(
                &mut tab,
                vec![
                    // Changed eTag on preflight GET must fail with LibraryItemChanged without creating a session.
                    (
                        "GET",
                        "/drives/b%21d/items/item-1",
                        200,
                        json!({
                            "id": "item-1",
                            "name": "Report.docx",
                            "eTag": "\"v2\"",
                            "file": {},
                            "parentReference": {"driveId": "b!d", "id": "01F"}
                        }),
                    ),
                    // Matching eTag creates an upload session on the item ID and uploads chunks.
                    (
                        "GET",
                        "/drives/b%21d/items/item-1",
                        200,
                        json!({
                            "id": "item-1",
                            "name": "Report.docx",
                            "eTag": "\"v1\"",
                            "file": {},
                            "parentReference": {"driveId": "b!d", "id": "01F"}
                        }),
                    ),
                    (
                        "POST",
                        "/drives/b%21d/items/item-1/createUploadSession",
                        200,
                        json!({"uploadUrl": "https://upload.example/session-1"}),
                    ),
                    (
                        "PUT",
                        "https://upload.example/session-1",
                        200,
                        json!({
                            "id": "item-1",
                            "name": "Report.docx",
                            "webUrl": "https://x/web",
                            "eTag": "\"v2\"",
                            "parentReference": {"driveId": "b!d"}
                        }),
                    ),
                ],
            );
            let work = async {
                let err = graph
                    .replace_library_file(&folder, &entry, b"new content", &|_| {})
                    .await
                    .unwrap_err();
                assert!(matches!(err, Error::LibraryItemChanged));

                let uploaded = graph
                    .replace_library_file(&folder, &entry, b"new content", &|_| {})
                    .await
                    .unwrap();
                assert_eq!(uploaded.item_id, "item-1");
                assert_eq!(uploaded.etag, "\"v2\"");
            };
            tokio::join!(serve, work);
        });
    }
}
