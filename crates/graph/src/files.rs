use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use session::{Method, Request, Scope, Session};

use crate::client::Graph;
use crate::error::{Error, Result};
use crate::library::{LibraryUpload, LibraryUploadEvent};
use crate::outgoing::FileReference;
use crate::people::decode_binary;
use crate::urls;

pub(crate) const FILES_SCOPE: &str = "Files.ReadWrite";
const CHUNK_UNIT_BYTES: u64 = 327_680;
pub const UPLOAD_CHUNK_BYTES: u64 = 4 * CHUNK_UNIT_BYTES;
const LIBRARY_CHUNK_BYTES: u64 = 16 * CHUNK_UNIT_BYTES;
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
    range_for_chunk(start, total, UPLOAD_CHUNK_BYTES)
}

fn range_for_chunk(start: u64, total: u64, chunk: u64) -> (u64, u64) {
    (start, (start + chunk).min(total) - 1)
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
    /// conflictBehavior=rename was not honored on upload sessions: a same-named upload replaced the file.
    async fn free_name(
        &self,
        session: &Session,
        destination: &UploadDestination,
        file_name: &str,
    ) -> Result<String> {
        for number in 0..MAX_NAME_ATTEMPTS {
            let candidate = numbered_name(file_name, number);
            let url = match destination {
                UploadDestination::ChatFiles => urls::chat_files_item(&candidate),
                UploadDestination::Folder(folder) => {
                    urls::folder_item(&folder.drive_id, &folder.item_id, &candidate)
                }
            };
            match session
                .request(Method::Get, &url, &Scope::graph(FILES_SCOPE), None)
                .await
            {
                Ok(_) => continue,
                Err(session::Error::Api { status: 404, .. }) => return Ok(candidate),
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

    pub async fn upload_file(
        &self,
        destination: &UploadDestination,
        file_name: &str,
        bytes: &[u8],
        progress: &(dyn Fn(u8) + Send + Sync),
    ) -> Result<UploadedFile> {
        if bytes.is_empty() {
            return Err(Error::EmptyUpload);
        }
        let scope = Scope::graph(FILES_SCOPE);
        let home_drive =
            matches!(destination, UploadDestination::ChatFiles) && self.has_home_drive();
        let session = self.drive_session(home_drive)?;
        let shown_name = file_name;
        let file_name = self.free_name(session, destination, file_name).await?;
        let file_name = file_name.as_str();
        let session_url = match destination {
            UploadDestination::ChatFiles => urls::chat_files_upload_session(file_name),
            UploadDestination::Folder(folder) => {
                urls::folder_upload_session(&folder.drive_id, &folder.item_id, file_name)
            }
        };
        let created = session
            .request(
                Method::Post,
                &session_url,
                &scope,
                Some(json!({"item": {"@microsoft.graph.conflictBehavior": "fail"}})),
            )
            .await?;
        let mut uploaded =
            transfer_upload(session, &scope, created.body, bytes, progress, None, None).await?;
        uploaded.name = shown_name.to_owned();
        uploaded.home_drive = home_drive;
        Ok(uploaded)
    }

    /// Channel library uploads never silently choose another name or replace an existing item.
    pub async fn upload_library_file(
        &self,
        folder: &DriveFolder,
        name: &str,
        bytes: &[u8],
        decision: &LibraryUpload,
        events: &(dyn Fn(LibraryUploadEvent) + Send + Sync),
    ) -> Result<UploadedFile> {
        if bytes.is_empty() {
            return Err(Error::EmptyUpload);
        }
        let scope = Scope::graph(FILES_SCOPE);
        let session = self.session();
        events(LibraryUploadEvent::Phase("prepare"));
        let request = match decision {
            LibraryUpload::KeepBoth => {
                let name = self
                    .free_name(session, &UploadDestination::Folder(folder.clone()), name)
                    .await?;
                library_create_request(folder, &name)
            }
            LibraryUpload::Create => library_create_request(folder, name),
            LibraryUpload::Replace(item) => {
                // Re-read the same name and identity immediately before the conditional session.
                events(LibraryUploadEvent::Phase("revalidate-target"));
                let current = self.library_conflict(folder, name).await?;
                if current.as_ref() != Some(item) || !item.can_replace() {
                    return Err(Error::LibraryConflictChanged);
                }
                library_replace_request(folder, item)?
            }
        };
        events(LibraryUploadEvent::Phase("create-session"));
        let created = session.send(request, &scope).await?;
        let replace_guard = match decision {
            LibraryUpload::Replace(item) => Some((self, folder, name, item)),
            _ => None,
        };
        let uploaded = transfer_upload(
            session,
            &scope,
            created.body,
            bytes,
            &|_| {},
            Some(events),
            replace_guard,
        )
        .await?;
        verify_library_completion(&uploaded, folder, decision, bytes.len() as u64, events)?;
        Ok(uploaded)
    }

    pub async fn resolve_share(&self, open_url: &str) -> Result<SharedFile> {
        let url = urls::shared_drive_item(&share_id(open_url));
        self.drive_item_request(&url).await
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
            .await?;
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
    ) -> Result<Option<String>> {
        if recipients.is_empty() {
            return Ok(None);
        }
        let (url, body) = share_request(file, recipients);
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
}

fn unauthorized(error: &Error) -> bool {
    matches!(
        error,
        Error::Session(session::Error::Api { status: 401, .. })
    )
}

/// Sharing errors carry a generic message; the code and inner error in the body name the cause.
fn share_error(error: session::Error) -> Error {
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
fn share_request(file: &UploadedFile, recipients: &[Recipient]) -> (String, Value) {
    let recipients: Vec<Value> = recipients
        .iter()
        .map(|recipient| match recipient {
            Recipient::ObjectId(id) => json!({"objectId": id}),
            Recipient::Email(email) => json!({"email": email}),
        })
        .collect();
    if file.home_drive {
        return (
            urls::drive_item_create_link(&file.drive_id, &file.item_id),
            json!({"type": "view", "scope": "users", "recipients": recipients}),
        );
    }
    (
        urls::drive_item_invite(&file.drive_id, &file.item_id),
        json!({
            "recipients": recipients,
            "roles": ["read"],
            "requireSignIn": true,
            "sendInvitation": false,
        }),
    )
}

fn library_create_request(folder: &DriveFolder, name: &str) -> Request {
    Request::with_body(
        Method::Post,
        urls::folder_upload_session(&folder.drive_id, &folder.item_id, name),
        json!({"item": {"@microsoft.graph.conflictBehavior": "fail"}}),
    )
}

fn library_replace_request(folder: &DriveFolder, item: &crate::LibraryConflict) -> Result<Request> {
    if !item.can_replace() || item.id == folder.item_id {
        return Err(Error::LibraryConflictChanged);
    }
    let mut request = Request::with_body(
        Method::Post,
        format!(
            "{}/createUploadSession",
            urls::drive_item(&folder.drive_id, &item.id)
        ),
        json!({"item": {"@microsoft.graph.conflictBehavior": "replace"}}),
    );
    request
        .headers
        .push(("If-Match".into(), item.e_tag.clone()));
    Ok(request)
}

fn valid_library_ack(next: Option<u64>, end: u64, total: u64) -> bool {
    next.is_some_and(|next| next == end + 1 && next < total && next % CHUNK_UNIT_BYTES == 0)
}

fn valid_library_resume(next: u64, end: u64, total: u64) -> bool {
    next <= end + 1 && next < total && next % CHUNK_UNIT_BYTES == 0
}

fn verify_library_completion(
    uploaded: &UploadedFile,
    folder: &DriveFolder,
    decision: &LibraryUpload,
    total: u64,
    events: &(dyn Fn(LibraryUploadEvent) + Send + Sync),
) -> Result<()> {
    events(LibraryUploadEvent::Phase("verify-identity"));
    if uploaded.drive_id != folder.drive_id
        || matches!(decision, LibraryUpload::Replace(item) if uploaded.item_id != item.id)
    {
        return Err(Error::Upload(
            "unexpected uploaded item identity; verify the library".into(),
        ));
    }
    events(LibraryUploadEvent::Progress {
        sent: total,
        total,
        percent: 100,
    });
    Ok(())
}

fn confirmed_library_resume(
    lookup: session::Result<Option<u64>>,
    end: u64,
    total: u64,
) -> Result<Option<u64>> {
    match lookup {
        Ok(Some(next)) if valid_library_resume(next, end, total) => Ok(Some(next)),
        Ok(Some(_)) => Err(Error::Upload(
            "invalid resume range; verify the library".into(),
        )),
        // Missing or inconclusive final-session status may mean the PUT committed.
        _ if end + 1 == total => Err(Error::Upload(
            "final upload result cannot be verified; refresh the library".into(),
        )),
        Err(
            error @ session::Error::Api {
                status: 404 | 409 | 412,
                ..
            },
        ) => Err(error.into()),
        _ => Ok(None),
    }
}

fn library_fragment_retryable(status: Option<u16>) -> bool {
    matches!(status, None | Some(0 | 408 | 416 | 429 | 500..=599))
}

fn upload_fragment_request(
    upload_url: &str,
    bytes: &[u8],
    start: u64,
    end: u64,
    total: u64,
    library: bool,
) -> Request {
    let mut request = Request::anonymous_bytes(
        Method::Put,
        upload_url,
        vec![("Content-Range".to_owned(), content_range(start, end, total))],
        STANDARD.encode(bytes),
    );
    // Library final fragments may be retried only by our confirmed-range logic.
    request.no_retries = library && end + 1 == total;
    request
}

async fn transfer_upload(
    session: &Session,
    scope: &Scope,
    created: Value,
    bytes: &[u8],
    progress: &(dyn Fn(u8) + Send + Sync),
    library_events: Option<&(dyn Fn(LibraryUploadEvent) + Send + Sync)>,
    replace_guard: Option<(&Graph, &DriveFolder, &str, &crate::LibraryConflict)>,
) -> Result<UploadedFile> {
    let upload_url = created
        .get("uploadUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Upload("no upload URL in the answer".into()))?
        .to_owned();
    let mut guard = SessionGuard {
        session: session.clone(),
        url: upload_url.clone(),
        armed: true,
    };
    let total = bytes.len() as u64;
    let emit = |event| {
        if let Some(events) = library_events {
            events(event);
        }
    };
    let mut chunk = if library_events.is_some() {
        LIBRARY_CHUNK_BYTES
    } else {
        UPLOAD_CHUNK_BYTES
    };
    let report = |sent: u64, percent: u8| {
        progress(percent);
        emit(LibraryUploadEvent::Progress {
            sent,
            total,
            percent,
        });
    };
    report(0, 0);
    let mut offset = 0;
    let mut failures = 0;
    while offset < total {
        let (start, end) = range_for_chunk(offset, total, chunk);
        // The session creation is conditional. Recheck before the final PUT as well;
        // the service does not document an atomic eTag precondition on that PUT.
        if end + 1 == total
            && let Some((graph, folder, name, item)) = replace_guard
        {
            emit(LibraryUploadEvent::Phase("revalidate-final"));
            if graph.library_conflict(folder, name).await?.as_ref() != Some(item) {
                return Err(Error::LibraryConflictChanged);
            }
        }
        let request = upload_fragment_request(
            &upload_url,
            &bytes[start as usize..=end as usize],
            start,
            end,
            total,
            library_events.is_some(),
        );
        let started = std::time::Instant::now();
        let response = session.send(request, scope).await;
        let status = match &response {
            Ok(answer) => Some(answer.status),
            Err(session::Error::Api { status, .. }) => Some(*status),
            Err(_) => None,
        };
        emit(LibraryUploadEvent::Fragment {
            start,
            bytes: end - start + 1,
            status,
            elapsed_ms: started.elapsed().as_millis() as u64,
        });
        match response {
            Ok(answer) if matches!(answer.status, 200 | 201) => {
                guard.disarm();
                if library_events.is_some() && end + 1 != total {
                    return Err(Error::Upload(
                        "upload finished before the final fragment".into(),
                    ));
                }
                if library_events.is_none() {
                    report(total, 100);
                }
                let uploaded = finished_item(answer.body)?;
                return Ok(uploaded);
            }
            Ok(answer) => {
                if library_events.is_some() {
                    if answer.status != 202 {
                        return Err(Error::Upload("unexpected upload fragment response".into()));
                    }
                    // A library session must not silently skip an unacknowledged range.
                    if !valid_library_ack(next_expected_start(&answer.body), end, total) {
                        return Err(Error::Upload(
                            "unexpected next upload range; verify the library".into(),
                        ));
                    }
                }
                failures = 0;
                offset = end + 1;
                report(offset, percent_done(offset, total).min(99));
            }
            Err(
                error @ session::Error::Api {
                    status: 404 | 409 | 412,
                    ..
                },
            ) if library_events.is_some() => {
                return Err(error.into());
            }
            Err(error) => {
                if library_events.is_some() && !library_fragment_retryable(status) {
                    return Err(error.into());
                }
                failures += 1;
                if failures > MAX_CHUNK_RETRIES {
                    return Err(error.into());
                }
                emit(LibraryUploadEvent::Phase("retry-fragment"));
                if library_events.is_some() {
                    if chunk > UPLOAD_CHUNK_BYTES {
                        chunk = UPLOAD_CHUNK_BYTES;
                        emit(LibraryUploadEvent::Phase("smaller-fragment"));
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(1 << (failures - 1))).await;
                }
                let lookup = resume_offset(session, &upload_url, scope).await;
                if library_events.is_some() {
                    if let Some(next) = confirmed_library_resume(lookup, end, total)? {
                        offset = next;
                    }
                } else if let Ok(Some(next)) = lookup {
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

async fn resume_offset(
    session: &Session,
    upload_url: &str,
    scope: &Scope,
) -> session::Result<Option<u64>> {
    let request = Request {
        anonymous: true,
        ..Request::get(upload_url)
    };
    let answer = session.send(request, scope).await?;
    Ok(next_expected_start(&answer.body))
}

#[cfg(test)]
mod tests {
    #[test]
    fn library_upload_requests_do_not_replace_by_path() {
        let folder = super::DriveFolder {
            drive_id: "drive".into(),
            item_id: "parent".into(),
        };
        let request = super::library_create_request(&folder, "a b.docx");
        assert!(
            request
                .url
                .ends_with("/items/parent:/a%20b.docx:/createUploadSession")
        );
        assert_eq!(
            request.body.unwrap()["item"]["@microsoft.graph.conflictBehavior"],
            "fail"
        );
        let mut body = serde_json::json!({"id": "existing", "name": "a b.docx", "file": {}, "eTag": "version"});
        let item: crate::LibraryConflict = serde_json::from_value(body.clone()).unwrap();
        let request = super::library_replace_request(&folder, &item).unwrap();
        assert!(request.url.ends_with("/items/existing/createUploadSession"));
        assert_eq!(
            request.headers,
            vec![("If-Match".to_owned(), "version".to_owned())]
        );
        assert_eq!(
            request.body.unwrap()["item"]["@microsoft.graph.conflictBehavior"],
            "replace"
        );
        body["id"] = serde_json::json!("parent");
        assert!(
            super::library_replace_request(&folder, &serde_json::from_value(body.clone()).unwrap())
                .is_err()
        );
        body["id"] = serde_json::json!("existing");
        body["eTag"] = serde_json::json!("*");
        assert!(
            super::library_replace_request(&folder, &serde_json::from_value(body.clone()).unwrap())
                .is_err()
        );
        body["eTag"] = serde_json::json!("version");
        body["file"] = serde_json::Value::Null;
        assert!(
            super::library_replace_request(&folder, &serde_json::from_value(body).unwrap())
                .is_err()
        );
    }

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
    fn library_ack_resume_and_permanent_errors_fail_closed() {
        let end = LIBRARY_CHUNK_BYTES - 1;
        let total = LIBRARY_CHUNK_BYTES + 19;
        assert!(valid_library_ack(Some(end + 1), end, total));
        assert!(!valid_library_ack(None, end, total));
        assert!(!valid_library_ack(Some(end), end, total));
        assert!(!valid_library_ack(Some(total), end, total));
        assert!(valid_library_resume(0, end, total));
        assert!(valid_library_resume(UPLOAD_CHUNK_BYTES, end, total));
        assert!(!valid_library_resume(1, end, total));
        assert!(!valid_library_resume(total, end, total));
        assert!(library_fragment_retryable(Some(503)));
        assert!(library_fragment_retryable(Some(416)));
        assert!(!library_fragment_retryable(Some(403)));
        assert!(!library_fragment_retryable(Some(404)));
        assert!(!library_fragment_retryable(Some(409)));
    }

    #[test]
    fn only_the_final_library_fragment_disables_transport_retries() {
        let url = "https://upload.example/session";
        for (library, end, expected_range, expected_no_retries) in [
            (true, 2, "bytes 0-2/3", true),
            (true, 1, "bytes 0-1/3", false),
            (false, 2, "bytes 0-2/3", false),
            (false, 1, "bytes 0-1/3", false),
        ] {
            let bytes = &b"abc"[..=end as usize];
            let request = upload_fragment_request(url, bytes, 0, end, 3, library);
            assert_eq!(request.method, Method::Put);
            assert!(request.anonymous);
            assert_eq!(request.url, url);
            assert_eq!(
                request.headers,
                vec![("Content-Range".to_owned(), expected_range.to_owned())]
            );
            assert_eq!(request.body_base64, Some(STANDARD.encode(bytes)));
            assert_eq!(request.no_retries, expected_no_retries);
        }
    }

    #[test]
    fn final_fragment_requires_a_confirmed_missing_range_before_retry() {
        let total = LIBRARY_CHUNK_BYTES + 19;
        let end = total - 1;
        assert_eq!(
            confirmed_library_resume(Ok(Some(LIBRARY_CHUNK_BYTES)), end, total).unwrap(),
            Some(LIBRARY_CHUNK_BYTES)
        );
        assert!(confirmed_library_resume(Ok(None), end, total).is_err());
        assert!(confirmed_library_resume(Ok(Some(total)), end, total).is_err());
        for status in [404, 409, 412, 503] {
            let response = Err(session::Error::api(status, "fixture", json!({})));
            assert!(matches!(
                confirmed_library_resume(response, end, total),
                Err(Error::Upload(_))
            ));
        }
        assert_eq!(
            confirmed_library_resume(Ok(None), LIBRARY_CHUNK_BYTES - 1, total).unwrap(),
            None
        );
    }

    #[test]
    fn library_completion_emits_full_progress_only_after_identity_verification() {
        let folder = DriveFolder {
            drive_id: "drive".into(),
            item_id: "folder".into(),
        };
        let mut item = finished_item(
            json!({"id":"file", "name":"file.txt", "parentReference":{"driveId":"wrong"}}),
        )
        .unwrap();
        let received = std::sync::Mutex::new(Vec::new());
        let emit = |event| received.lock().unwrap().push(event);
        assert!(
            verify_library_completion(&item, &folder, &LibraryUpload::Create, 10, &emit).is_err()
        );
        assert_eq!(
            *received.lock().unwrap(),
            vec![LibraryUploadEvent::Phase("verify-identity")]
        );
        item.drive_id = folder.drive_id.clone();
        verify_library_completion(&item, &folder, &LibraryUpload::Create, 10, &emit).unwrap();
        assert_eq!(
            received.lock().unwrap().last().copied(),
            Some(LibraryUploadEvent::Progress {
                sent: 10,
                total: 10,
                percent: 100
            })
        );
    }

    #[test]
    fn library_replace_requires_the_confirmed_item_id_before_full_progress() {
        let folder = DriveFolder {
            drive_id: "drive".into(),
            item_id: "folder".into(),
        };
        let confirmed = serde_json::from_value(json!({
            "id": "original", "name": "file.txt", "eTag": "v1", "file": {}
        }))
        .unwrap();
        let decision = LibraryUpload::Replace(confirmed);
        let mut uploaded = finished_item(
            json!({"id":"different", "name":"file.txt", "parentReference":{"driveId":"drive"}}),
        )
        .unwrap();
        let received = std::sync::Mutex::new(Vec::new());
        let emit = |event| received.lock().unwrap().push(event);
        assert!(verify_library_completion(&uploaded, &folder, &decision, 10, &emit).is_err());
        assert_eq!(
            *received.lock().unwrap(),
            vec![LibraryUploadEvent::Phase("verify-identity")]
        );
        uploaded.item_id = "original".into();
        verify_library_completion(&uploaded, &folder, &decision, 10, &emit).unwrap();
        assert_eq!(
            *received.lock().unwrap(),
            vec![
                LibraryUploadEvent::Phase("verify-identity"),
                LibraryUploadEvent::Phase("verify-identity"),
                LibraryUploadEvent::Progress {
                    sent: 10,
                    total: 10,
                    percent: 100,
                },
            ]
        );
    }

    #[test]
    fn library_fragments_are_five_mib_and_aligned_without_changing_chat() {
        assert_eq!(LIBRARY_CHUNK_BYTES, 5 * 1024 * 1024);
        assert_eq!(LIBRARY_CHUNK_BYTES % CHUNK_UNIT_BYTES, 0);
        let total = LIBRARY_CHUNK_BYTES + 19;
        assert_eq!(
            range_for_chunk(0, total, LIBRARY_CHUNK_BYTES),
            (0, LIBRARY_CHUNK_BYTES - 1)
        );
        assert_eq!(
            range_for_chunk(LIBRARY_CHUNK_BYTES, total, LIBRARY_CHUNK_BYTES),
            (LIBRARY_CHUNK_BYTES, total - 1)
        );
        assert_eq!(UPLOAD_CHUNK_BYTES, 1_310_720);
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
        let (url, body) = share_request(&file, &[Recipient::Email("ada@example.com".into())]);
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
}
