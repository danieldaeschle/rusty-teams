use std::collections::{HashSet, VecDeque};
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use serde_json::Value;
use session::{
    ArchiveMetadataEntry, ArchiveMetadataError, ArchiveMetadataKind, ArchiveMetadataReply,
    ArchiveMetadataRequest, GRAPH, GraphContentError, GraphContentRead, Method, Scope, Session,
    SessionEpochGuard, VerifiedLibraryFile,
};
use tokio::time::{Instant, timeout_at};

use super::DriveEntry;
use crate::client::Graph;
use crate::files::{DriveFolder, FILES_SCOPE};
use crate::urls;

// A bounded read-only preparation, deliberately smaller than SharePoint's
// browser ZIP limits. No file content, signed URLs, or local filesystem paths.
const MAX_NODES: usize = 500;
const MAX_SELECTED_ROOTS: usize = 50;
const MAX_PAGES: usize = 100;
const MAX_FOLDER_PAGES: usize = 10;
const MAX_DEPTH: usize = 16;
const MAX_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const MAX_LINK_BYTES: usize = 8192;
const DEADLINE: Duration = Duration::from_secs(60);
const OPERATION_DEADLINE: Duration = Duration::from_secs(15 * 60);
const MAX_OPERATION_READS: usize = 2_500;
const SELECT: &str =
    "id,name,size,folder,file,package,remoteItem,root,deleted,parentReference,eTag";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryManifestKind {
    Folder,
    File { size: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryManifestItem {
    pub id: String,
    pub parent_id: String,
    pub e_tag: String,
    // These are original Graph name components, not filesystem paths. The
    // eventual archive writer must still validate platform collisions and
    // create its destination without clobbering any existing object.
    pub components: Vec<String>,
    pub kind: LibraryManifestKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryFolderManifest {
    drive_id: String,
    entries: Vec<LibraryManifestItem>,
    total_file_bytes: u64,
    session_key: (u64, u64),
    parent_id: String,
    roots: HashSet<String>,
    strict_metadata: bool,
}

impl LibraryFolderManifest {
    pub fn drive_id(&self) -> &str {
        &self.drive_id
    }

    pub fn entries(&self) -> &[LibraryManifestItem] {
        &self.entries
    }

    pub fn total_file_bytes(&self) -> u64 {
        self.total_file_bytes
    }

    // Only the immutable manifest can supply the requested identity. Walk
    // to its explicitly approved root, not an arbitrary path.
    fn chain(&self, id: &str) -> Result<Vec<&LibraryManifestItem>> {
        let mut current = id;
        let mut chain: Vec<&LibraryManifestItem> = Vec::new();
        loop {
            let item = self
                .entries
                .iter()
                .find(|item| item.id == current)
                .ok_or(LibraryManifestError::InvalidEntry)?;
            if chain.len() >= MAX_DEPTH || chain.contains(&item) {
                return Err(LibraryManifestError::InvalidEntry);
            }
            if let Some(child) = chain.last() {
                if item.kind != LibraryManifestKind::Folder
                    || child.components.len() != item.components.len() + 1
                    || !child.components.starts_with(&item.components)
                {
                    return Err(LibraryManifestError::InvalidEntry);
                }
            }
            chain.push(item);
            if self.roots.contains(&item.id) {
                if item.parent_id != self.parent_id
                    || item.components.len() != 1
                    || (chain.len() > 1 && item.kind != LibraryManifestKind::Folder)
                {
                    return Err(LibraryManifestError::InvalidEntry);
                }
                break;
            }
            if item.parent_id == self.parent_id {
                return Err(LibraryManifestError::InvalidEntry);
            }
            current = &item.parent_id;
        }
        chain.reverse();
        Ok(chain)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryManifestError {
    Changed,
    InvalidEntry,
    InvalidPage,
    ForeignContinuation,
    Limit,
    Unavailable,
}

type Result<T> = std::result::Result<T, LibraryManifestError>;

/// An archive must not publish until this operation has verified every file
/// and re-observed all entries. No path, URL, token or response body in errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderDownloadError {
    Manifest(LibraryManifestError),
    Content(GraphContentError),
    Stopped,
    Limit,
    InvalidSequence,
}

type DownloadResult<T> = std::result::Result<T, FolderDownloadError>;

/// Count in advance: each ordinary file needs two complete root-to-leaf
/// observations and up to three requests (Graph body, fresh metadata and
/// anonymous body after a 302), then every manifest entry one final observation. Bound expensive nested manifests before opening a stream.
fn operation_request_budget(manifest: &LibraryFolderManifest) -> DownloadResult<usize> {
    if manifest.roots.is_empty() {
        return Err(FolderDownloadError::Manifest(
            LibraryManifestError::InvalidEntry,
        ));
    }
    let mut budget = manifest.entries.len();
    for entry in &manifest.entries {
        // Empty directories are still archive entries. Require every one
        // to terminate at an explicitly approved root before any stream.
        let chain = manifest
            .chain(&entry.id)
            .map_err(FolderDownloadError::Manifest)?;
        if matches!(entry.kind, LibraryManifestKind::File { .. }) {
            budget = budget
                .checked_add(2 * chain.len() + 3)
                .filter(|n| *n <= MAX_OPERATION_READS)
                .ok_or(FolderDownloadError::Limit)?;
        }
    }
    Ok(budget)
}

struct FolderDownloadProgress {
    files: HashSet<String>,
    active: Option<String>,
    done: HashSet<String>,
}

impl FolderDownloadProgress {
    fn new(manifest: &LibraryFolderManifest) -> Self {
        Self {
            files: manifest
                .entries
                .iter()
                .filter(|e| matches!(e.kind, LibraryManifestKind::File { .. }))
                .map(|e| e.id.clone())
                .collect(),
            active: None,
            done: HashSet::new(),
        }
    }

    fn begin(&mut self, id: &str) -> DownloadResult<()> {
        if self.active.is_some() || !self.files.contains(id) || self.done.contains(id) {
            return Err(FolderDownloadError::InvalidSequence);
        }
        self.active = Some(id.to_owned());
        Ok(())
    }

    fn complete(&mut self, id: &str) -> DownloadResult<()> {
        if self.active.as_deref() != Some(id) || !self.done.insert(id.to_owned()) {
            return Err(FolderDownloadError::InvalidSequence);
        }
        self.active = None;
        Ok(())
    }

    fn complete_all(&self) -> bool {
        self.active.is_none() && self.done == self.files
    }
}

/// A local publication receipt. It cannot keep the account or original
/// operation alive. The caller still checks its org/window cancellation token
/// and local destination identity immediately before publication.
pub struct FolderPublicationGuard {
    session: SessionEpochGuard,
    deadline: Instant,
    verified: Weak<AtomicBool>,
}

impl FolderPublicationGuard {
    pub fn is_current(&self) -> bool {
        Instant::now() < self.deadline
            && self.session.is_current()
            && self
                .verified
                .upgrade()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
    }
}

/// Single-use sequential operation with the immutable manifest, original
/// Graph session and cancellation flag. Async failures or dropped futures
/// poison it, so a failed read cannot be converted into a successful ZIP.
pub struct FolderDownloadOperation<'a> {
    graph: &'a Graph,
    manifest: &'a LibraryFolderManifest,
    cancelled: &'a AtomicBool,
    deadline: Instant,
    progress: FolderDownloadProgress,
    stream: Option<GraphContentRead>,
    poisoned: bool,
    finished: bool,
    publication_verified: Arc<AtomicBool>,
}

impl FolderDownloadOperation<'_> {
    /// Source currentness remains true through the successful final gate,
    /// but becomes false on error, expiry, cancellation or session change.
    pub fn is_current(&self) -> bool {
        !self.poisoned
            && Instant::now() < self.deadline
            && !self.cancelled.load(Ordering::Acquire)
            && !self.graph.session().is_revoked()
            && self.graph.session().cache_key() == self.manifest.session_key
    }

    /// Only after successful final verification. The weak flag also ensures
    /// a receipt stops being valid if the operation is dropped or poisoned.
    pub fn publication_guard(&self) -> Option<FolderPublicationGuard> {
        if !self.finished || !self.is_current() {
            return None;
        }
        Some(FolderPublicationGuard {
            session: self
                .graph
                .session()
                .epoch_guard(self.manifest.session_key)?,
            deadline: self.deadline,
            verified: Arc::downgrade(&self.publication_verified),
        })
    }

    fn check_current(&self) -> DownloadResult<()> {
        if self.cancelled.load(Ordering::Acquire)
            || self.graph.session().is_revoked()
            || self.graph.session().cache_key() != self.manifest.session_key
        {
            return Err(FolderDownloadError::Stopped);
        }
        if self.poisoned || self.finished {
            return Err(FolderDownloadError::InvalidSequence);
        }
        if Instant::now() >= self.deadline {
            return Err(FolderDownloadError::Limit);
        }
        Ok(())
    }

    fn check(&mut self) -> DownloadResult<()> {
        let result = self.check_current();
        if result.is_err() {
            self.poisoned = true;
            self.publication_verified.store(false, Ordering::Release);
            self.stream = None;
        }
        result
    }

    async fn observe_chain(&mut self, id: &str) -> DownloadResult<()> {
        let result = timeout_at(
            self.deadline,
            self.graph
                .revalidate_folder_download_entry(self.manifest, id, self.cancelled),
        )
        .await
        .map_err(|_| FolderDownloadError::Limit)?
        .map_err(FolderDownloadError::Manifest)?;
        if !result {
            return Err(FolderDownloadError::Stopped);
        }
        Ok(())
    }

    /// One pre-observed manifest file, once; no folder or arbitrary URL can
    /// be passed. An authenticated 302 triggers only the verified fresh metadata path.
    pub async fn open_file(&mut self, id: &str) -> DownloadResult<()> {
        self.check()?;
        self.poisoned = true;
        self.progress.begin(id)?;
        let item = self
            .manifest
            .entries
            .iter()
            .find(|e| e.id == id)
            .ok_or(FolderDownloadError::InvalidSequence)?;
        let LibraryManifestKind::File { size } = item.kind else {
            return Err(FolderDownloadError::InvalidSequence);
        };
        let (parent, name, e_tag) = (
            item.parent_id.clone(),
            item.components
                .last()
                .cloned()
                .ok_or(FolderDownloadError::InvalidSequence)?,
            item.e_tag.clone(),
        );
        self.observe_chain(id).await?;
        let file = VerifiedLibraryFile {
            drive: &self.manifest.drive_id,
            parent: &parent,
            item: id,
            name: &name,
            e_tag: &e_tag,
            size,
        };
        let read = timeout_at(
            self.deadline,
            self.graph.session().open_verified_library_content_once(
                self.manifest.session_key,
                &file,
                self.cancelled,
            ),
        )
        .await
        .map_err(|_| FolderDownloadError::Limit)?
        .map_err(FolderDownloadError::Content)?;
        self.stream = Some(read);
        self.poisoned = false;
        self.check()
    }

    /// Only actual EOF followed by a fresh exact ancestor/file observation
    /// yields Ok(None). No implicit EOF from cancellation or dropped reader.
    pub async fn read_next(&mut self) -> DownloadResult<Option<Vec<u8>>> {
        self.check()?;
        self.poisoned = true;
        let id = self
            .progress
            .active
            .clone()
            .ok_or(FolderDownloadError::InvalidSequence)?;
        let stream = self
            .stream
            .as_mut()
            .ok_or(FolderDownloadError::InvalidSequence)?;
        let chunk = timeout_at(
            self.deadline,
            stream.read_next(self.graph.session(), self.cancelled),
        )
        .await
        .map_err(|_| FolderDownloadError::Limit)?
        .map_err(FolderDownloadError::Content)?;
        if chunk.is_none() {
            self.stream = None;
            self.observe_chain(&id).await?;
            self.progress.complete(&id)?;
        }
        self.poisoned = false;
        self.check()?;
        Ok(chunk)
    }

    /// One re-observation per exact immutable entry, including every empty
    /// directory, after all file EOFs. This checks identity/version against
    /// the manifest; it cannot provide an atomic remote snapshot.
    pub async fn verify_before_publish(&mut self) -> DownloadResult<()> {
        self.check()?;
        self.poisoned = true;
        if !self.progress.complete_all() || self.stream.is_some() {
            return Err(FolderDownloadError::InvalidSequence);
        }
        let session = self.graph.session();
        let scope = Scope::graph(FILES_SCOPE);
        for expected in &self.manifest.entries {
            if self.cancelled.load(Ordering::Acquire)
                || session.is_revoked()
                || session.cache_key() != self.manifest.session_key
            {
                return Err(FolderDownloadError::Stopped);
            }
            if Instant::now() >= self.deadline {
                return Err(FolderDownloadError::Limit);
            }
            let ancestors = &expected.components[..expected.components.len() - 1];
            let actual = if self.manifest.strict_metadata {
                let Some(actual) = strict_observe_item(
                    session,
                    self.manifest,
                    expected,
                    ancestors,
                    self.cancelled,
                    self.deadline,
                )
                .await
                .map_err(FolderDownloadError::Manifest)?
                else {
                    return Err(FolderDownloadError::Stopped);
                };
                actual
            } else {
                let url = format!(
                    "{}?$select={SELECT}",
                    urls::drive_item(&self.manifest.drive_id, &expected.id)
                );
                let response = timeout_at(
                    self.deadline,
                    session.request(Method::Get, &url, &scope, None),
                )
                .await
                .map_err(|_| FolderDownloadError::Limit)?
                .map_err(|_| FolderDownloadError::Manifest(LibraryManifestError::Unavailable))?;
                if self.cancelled.load(Ordering::Acquire)
                    || session.is_revoked()
                    || session.cache_key() != self.manifest.session_key
                {
                    return Err(FolderDownloadError::Stopped);
                }
                if response.status != 200 {
                    return Err(FolderDownloadError::Manifest(
                        LibraryManifestError::Unavailable,
                    ));
                }
                parse_item(
                    &response.body,
                    &self.manifest.drive_id,
                    &expected.parent_id,
                    ancestors,
                )
                .map_err(FolderDownloadError::Manifest)?
            };
            if &actual != expected {
                return Err(FolderDownloadError::Manifest(LibraryManifestError::Changed));
            }
        }
        self.poisoned = false;
        self.check()?;
        self.finished = true;
        self.publication_verified.store(true, Ordering::Release);
        Ok(())
    }
}

fn path_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'!' | b'-' | b'_'))
}

fn valid_name(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 255
        || name.trim() != name
        || name.ends_with('.')
        || matches!(name, "." | "..")
        || name.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
    {
        return false;
    }
    // Common reserved Windows device names (even with an extension).
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !(matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(*prefix).is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    }))
}

fn text<'a>(raw: &'a Value, field: &str) -> Result<&'a str> {
    raw.get(field)
        .and_then(Value::as_str)
        .ok_or(LibraryManifestError::InvalidEntry)
}

fn absent(raw: &Value, field: &str) -> bool {
    raw.get(field).is_none_or(Value::is_null)
}

fn parse_item(
    raw: &Value,
    drive: &str,
    parent: &str,
    ancestors: &[String],
) -> Result<LibraryManifestItem> {
    let id = text(raw, "id")?;
    let name = text(raw, "name")?;
    let e_tag = text(raw, "eTag")?;
    if !path_id(id)
        || id == parent
        || !valid_name(name)
        || e_tag.trim().is_empty()
        || e_tag.trim() == "*"
        || e_tag.len() > 1024
        || e_tag.chars().any(char::is_control)
        || raw
            .pointer("/parentReference/driveId")
            .and_then(Value::as_str)
            != Some(drive)
        || raw.pointer("/parentReference/id").and_then(Value::as_str) != Some(parent)
        || ["package", "remoteItem", "root", "deleted"]
            .iter()
            .any(|f| !absent(raw, f))
    {
        return Err(LibraryManifestError::InvalidEntry);
    }
    let kind = if raw.get("folder").is_some_and(Value::is_object) && absent(raw, "file") {
        LibraryManifestKind::Folder
    } else if raw.get("file").is_some_and(Value::is_object) && absent(raw, "folder") {
        LibraryManifestKind::File {
            size: raw
                .get("size")
                .and_then(Value::as_u64)
                .ok_or(LibraryManifestError::InvalidEntry)?,
        }
    } else {
        return Err(LibraryManifestError::InvalidEntry);
    };
    let mut components = ancestors.to_vec();
    components.push(name.to_owned());
    if components.len() > MAX_DEPTH
        || components.iter().map(|part| part.len() + 1).sum::<usize>() > 2048
    {
        return Err(LibraryManifestError::Limit);
    }
    Ok(LibraryManifestItem {
        id: id.into(),
        parent_id: parent.into(),
        e_tag: e_tag.into(),
        components,
        kind,
    })
}

fn projected_item(
    item: ArchiveMetadataEntry,
    parent: &str,
    ancestors: &[String],
) -> Result<LibraryManifestItem> {
    let kind = match item.kind {
        ArchiveMetadataKind::Folder => LibraryManifestKind::Folder,
        ArchiveMetadataKind::File { size } => LibraryManifestKind::File { size },
    };
    if !path_id(&item.id)
        || item.id == parent
        || item.parent_id != parent
        || !valid_name(&item.name)
        || item.e_tag.trim().is_empty()
        || item.e_tag.trim() == "*"
        || item.e_tag.len() > 1024
        || item.e_tag.chars().any(char::is_control)
    {
        return Err(LibraryManifestError::InvalidEntry);
    }
    let mut components = ancestors.to_vec();
    components.push(item.name);
    if components.len() > MAX_DEPTH
        || components.iter().map(|part| part.len() + 1).sum::<usize>() > 2048
    {
        return Err(LibraryManifestError::Limit);
    }
    Ok(LibraryManifestItem {
        id: item.id,
        parent_id: item.parent_id,
        e_tag: item.e_tag,
        components,
        kind,
    })
}

fn map_archive_error(error: ArchiveMetadataError) -> LibraryManifestError {
    match error {
        ArchiveMetadataError::Changed => LibraryManifestError::Changed,
        ArchiveMetadataError::InvalidResponse => LibraryManifestError::InvalidPage,
        ArchiveMetadataError::Limit => LibraryManifestError::Limit,
        _ => LibraryManifestError::Unavailable,
    }
}

async fn strict_page(
    session: &Session,
    key: (u64, u64),
    request: &ArchiveMetadataRequest<'_>,
    cancelled: &AtomicBool,
    deadline: Instant,
) -> Result<Option<ArchiveMetadataReply>> {
    match session
        .read_archive_metadata(key, request, cancelled, deadline)
        .await
    {
        Ok(reply) => Ok(Some(reply)),
        Err(ArchiveMetadataError::Stopped) => Ok(None),
        Err(error) => Err(map_archive_error(error)),
    }
}

fn one_projected(
    reply: ArchiveMetadataReply,
    parent: &str,
    ancestors: &[String],
) -> Result<LibraryManifestItem> {
    if reply.next.is_some() || reply.entries.len() != 1 {
        return Err(LibraryManifestError::InvalidPage);
    }
    projected_item(
        reply.entries.into_iter().next().expect("exactly one"),
        parent,
        ancestors,
    )
}

async fn strict_observe_item(
    session: &Session,
    manifest: &LibraryFolderManifest,
    expected: &LibraryManifestItem,
    ancestors: &[String],
    cancelled: &AtomicBool,
    deadline: Instant,
) -> Result<Option<LibraryManifestItem>> {
    let request = ArchiveMetadataRequest::Item {
        drive: &manifest.drive_id,
        parent: &expected.parent_id,
        item: &expected.id,
    };
    strict_page(session, manifest.session_key, &request, cancelled, deadline)
        .await?
        .map(|reply| one_projected(reply, &expected.parent_id, ancestors))
        .transpose()
}

fn decoded(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    if bytes.iter().enumerate().any(|(i, b)| {
        *b == b'%'
            && !bytes
                .get(i + 1..i + 3)
                .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit))
    }) {
        return None;
    }
    percent_encoding::percent_decode_str(raw)
        .decode_utf8()
        .ok()
        .map(|v| v.into_owned())
}

fn same_collection(drive: &str, folder: &str, link: &str) -> bool {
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
    let actual = path.split('/').map(decoded).collect::<Option<Vec<_>>>();
    if !matches!(actual.as_deref(), Some([a,b,c,d,e]) if a == "drives" && b == drive && c == "items" && d == folder && e == "children")
    {
        return false;
    }
    // Preserve the server's original skip token; accept no other query
    // capability or expansions. Equivalent escaping of fixed keys is fine.
    let mut keys = HashSet::new();
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return false;
        };
        let Some(key) = decoded(key) else {
            return false;
        };
        if !keys.insert(key.clone()) || value.is_empty() {
            return false;
        }
        match key.as_str() {
            "$skiptoken" => {
                let bytes = value.as_bytes();
                if bytes.iter().enumerate().any(|(i, b)| {
                    *b == b'%'
                        && !bytes
                            .get(i + 1..i + 3)
                            .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit))
                }) {
                    return false;
                }
            }
            "$top" => {
                if !decoded(value)
                    .filter(|v| v.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|v| v.parse::<u16>().ok())
                    .is_some_and(|v| (1..=200).contains(&v))
                {
                    return false;
                }
            }
            "$select" => {
                let Some(value) = decoded(value) else {
                    return false;
                };
                let expected: HashSet<_> = SELECT.split(',').collect();
                let fields: Vec<_> = value.split(',').collect();
                if fields.len() != expected.len()
                    || fields.iter().copied().collect::<HashSet<_>>() != expected
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
    keys.contains("$skiptoken")
}

/// Frozen listed identity with no URL, author, or other unneeded fields.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RootExpectation {
    id: String,
    name: String,
    e_tag: String,
    kind: LibraryManifestKind,
}

/// Validate every root before making any request. This private helper also
/// prepares the bounded selection shape for a future strict read-only
/// multi-root API, without exposing or activating that API here.
fn selected_root_expectations(
    parent: &DriveFolder,
    listed: &[DriveEntry],
) -> Result<Vec<RootExpectation>> {
    if listed.len() > MAX_SELECTED_ROOTS {
        return Err(LibraryManifestError::Limit);
    }
    if listed.is_empty()
        || !listed.iter().any(DriveEntry::is_folder)
        || !path_id(&parent.drive_id)
        || !path_id(&parent.item_id)
    {
        return Err(LibraryManifestError::Changed);
    }
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    let mut bytes = 0u64;
    let mut roots = Vec::with_capacity(listed.len());
    for entry in listed {
        if !entry.can_modify_in(parent)
            || !path_id(&entry.id)
            || !valid_name(&entry.name)
            || !ids.insert(entry.id.as_str())
            || !names.insert(entry.name.to_lowercase())
        {
            return Err(LibraryManifestError::Changed);
        }
        let e_tag = entry
            .e_tag
            .as_ref()
            .filter(|tag| {
                !tag.trim().is_empty()
                    && tag.trim() != "*"
                    && tag.len() <= 1024
                    && !tag.chars().any(char::is_control)
            })
            .ok_or(LibraryManifestError::Changed)?;
        let kind = if entry.is_folder() {
            LibraryManifestKind::Folder
        } else {
            bytes = bytes
                .checked_add(entry.size)
                .filter(|sum| *sum <= MAX_BYTES)
                .ok_or(LibraryManifestError::Limit)?;
            LibraryManifestKind::File { size: entry.size }
        };
        roots.push(RootExpectation {
            id: entry.id.clone(),
            name: entry.name.clone(),
            e_tag: e_tag.clone(),
            kind,
        });
    }
    Ok(roots)
}

struct Builder {
    manifest: LibraryFolderManifest,
    ids: HashSet<String>,
    siblings: HashSet<(String, String)>,
    pending: VecDeque<(String, Vec<String>)>,
}

impl Builder {
    fn new(drive: &str, parent: &str, session_key: (u64, u64)) -> Self {
        Self {
            manifest: LibraryFolderManifest {
                drive_id: drive.into(),
                entries: Vec::new(),
                total_file_bytes: 0,
                session_key,
                parent_id: parent.into(),
                roots: HashSet::new(),
                strict_metadata: false,
            },
            ids: HashSet::from([parent.into()]),
            siblings: HashSet::new(),
            pending: VecDeque::new(),
        }
    }

    fn insert_root(&mut self, item: LibraryManifestItem) -> Result<()> {
        if self.manifest.roots.len() >= MAX_SELECTED_ROOTS {
            return Err(LibraryManifestError::Limit);
        }
        if item.parent_id != self.manifest.parent_id || item.components.len() != 1 {
            return Err(LibraryManifestError::InvalidEntry);
        }
        let id = item.id.clone();
        self.insert(item)?;
        self.manifest.roots.insert(id);
        Ok(())
    }

    fn insert_verified_root(&mut self, expected: &RootExpectation, raw: &Value) -> Result<()> {
        let item = parse_item(raw, &self.manifest.drive_id, &self.manifest.parent_id, &[])?;
        self.insert_expected_root(expected, item)
    }

    fn insert_expected_root(
        &mut self,
        expected: &RootExpectation,
        item: LibraryManifestItem,
    ) -> Result<()> {
        if item.id != expected.id
            || item.components.len() != 1
            || item.components.first().map(String::as_str) != Some(expected.name.as_str())
            || item.e_tag != expected.e_tag
            || item.kind != expected.kind
        {
            return Err(LibraryManifestError::Changed);
        }
        self.insert_root(item)
    }

    fn insert(&mut self, item: LibraryManifestItem) -> Result<()> {
        if self.manifest.entries.len() >= MAX_NODES {
            return Err(LibraryManifestError::Limit);
        }
        let name = item
            .components
            .last()
            .ok_or(LibraryManifestError::InvalidEntry)?;
        if !self.ids.insert(item.id.clone())
            || !self
                .siblings
                .insert((item.parent_id.clone(), name.to_lowercase()))
        {
            return Err(LibraryManifestError::InvalidEntry);
        }
        match item.kind {
            LibraryManifestKind::Folder => {
                self.pending
                    .push_back((item.id.clone(), item.components.clone()));
            }
            LibraryManifestKind::File { size } => {
                self.manifest.total_file_bytes = self
                    .manifest
                    .total_file_bytes
                    .checked_add(size)
                    .filter(|sum| *sum <= MAX_BYTES)
                    .ok_or(LibraryManifestError::Limit)?;
            }
        }
        self.manifest.entries.push(item);
        Ok(())
    }
}

trait SelectedMetadataReader {
    fn read<'a>(
        &'a self,
        request: ArchiveMetadataRequest<'a>,
    ) -> impl std::future::Future<Output = Result<Option<ArchiveMetadataReply>>> + Send + 'a;
}

struct NativeSelectedReader<'a> {
    session: &'a Session,
    key: (u64, u64),
    cancelled: &'a AtomicBool,
    deadline: Instant,
}

impl SelectedMetadataReader for NativeSelectedReader<'_> {
    fn read<'a>(
        &'a self,
        request: ArchiveMetadataRequest<'a>,
    ) -> impl std::future::Future<Output = Result<Option<ArchiveMetadataReply>>> + Send + 'a {
        async move {
            strict_page(
                self.session,
                self.key,
                &request,
                self.cancelled,
                self.deadline,
            )
            .await
        }
    }
}

async fn build_selected_manifest(
    parent: &DriveFolder,
    roots: &[RootExpectation],
    key: (u64, u64),
    deadline: Instant,
    stopped: impl Fn() -> bool,
    reader: &impl SelectedMetadataReader,
) -> Result<Option<LibraryFolderManifest>> {
    let mut builder = Builder::new(&parent.drive_id, &parent.item_id, key);
    builder.manifest.strict_metadata = true;
    // Freeze and verify every explicitly selected root before traversing any
    // descendants. One global builder/budget, never concatenate subtrees.
    for expected in roots {
        if stopped() {
            return Ok(None);
        }
        if Instant::now() >= deadline {
            return Err(LibraryManifestError::Limit);
        }
        let Some(reply) = reader
            .read(ArchiveMetadataRequest::Item {
                drive: &parent.drive_id,
                parent: &parent.item_id,
                item: &expected.id,
            })
            .await?
        else {
            return Ok(None);
        };
        if stopped() {
            return Ok(None);
        }
        let item = one_projected(reply, &parent.item_id, &[])?;
        builder.insert_expected_root(expected, item)?;
    }

    let mut total_pages = 0;
    while let Some((folder, path)) = builder.pending.pop_front() {
        let mut cursor = None;
        let mut seen = HashSet::new();
        for page_no in 0..MAX_FOLDER_PAGES {
            if stopped() {
                return Ok(None);
            }
            if total_pages >= MAX_PAGES || Instant::now() >= deadline {
                return Err(LibraryManifestError::Limit);
            }
            total_pages += 1;
            let Some(reply) = reader
                .read(ArchiveMetadataRequest::Children {
                    drive: &parent.drive_id,
                    folder: &folder,
                    cursor: cursor.as_ref(),
                })
                .await?
            else {
                return Ok(None);
            };
            if stopped() {
                return Ok(None);
            }
            if reply.entries.len() > 200 {
                return Err(LibraryManifestError::Limit);
            }
            for item in reply.entries {
                builder.insert(projected_item(item, &folder, &path)?)?;
            }
            match reply.next {
                None => break,
                Some(next) => {
                    if page_no + 1 == MAX_FOLDER_PAGES {
                        return Err(LibraryManifestError::Limit);
                    }
                    if !seen.insert(next.clone()) {
                        return Err(LibraryManifestError::InvalidPage);
                    }
                    cursor = Some(next);
                }
            }
        }
    }
    if stopped() {
        return Ok(None);
    }
    if Instant::now() >= deadline {
        return Err(LibraryManifestError::Limit);
    }
    operation_request_budget(&builder.manifest).map_err(|error| match error {
        FolderDownloadError::Manifest(inner) => inner,
        FolderDownloadError::Limit => LibraryManifestError::Limit,
        _ => LibraryManifestError::Unavailable,
    })?;
    Ok(Some(builder.manifest))
}

impl Graph {
    /// Start a native-only operation after selection confirmation. Caller owns
    /// staged local archive and active org/window context; the deadline includes
    /// token acquisition, pre/post checks, direct reads and final re-observation.
    pub fn folder_download_operation<'a>(
        &'a self,
        manifest: &'a LibraryFolderManifest,
        cancelled: &'a AtomicBool,
    ) -> DownloadResult<FolderDownloadOperation<'a>> {
        if cancelled.load(Ordering::Acquire)
            || self.session().is_revoked()
            || self.session().cache_key() != manifest.session_key
        {
            return Err(FolderDownloadError::Stopped);
        }
        if !self.session().is_native() {
            return Err(FolderDownloadError::Content(GraphContentError::Unavailable));
        }
        operation_request_budget(manifest)?;
        Ok(FolderDownloadOperation {
            graph: self,
            manifest,
            cancelled,
            deadline: Instant::now() + OPERATION_DEADLINE,
            progress: FolderDownloadProgress::new(manifest),
            stream: None,
            poisoned: false,
            finished: false,
            publication_verified: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Prepare one archive for an explicitly selected set of direct sibling
    /// entries. Existing file-only and one-folder paths remain separate.
    /// Strict native metadata only, original key, no file bytes or writes.
    pub async fn prepare_selected_folder_download(
        &self,
        parent: &DriveFolder,
        listed: &[DriveEntry],
        expected_key: (u64, u64),
        cancelled: &AtomicBool,
    ) -> Result<Option<LibraryFolderManifest>> {
        if listed.len() < 2 {
            return Err(LibraryManifestError::Changed);
        }
        let roots = selected_root_expectations(parent, listed)?;
        let session = self.session();
        let stopped = || {
            cancelled.load(Ordering::Acquire)
                || session.is_revoked()
                || session.cache_key() != expected_key
        };
        if stopped() {
            return Ok(None);
        }
        if !session.is_native() {
            return Err(LibraryManifestError::Unavailable);
        }
        let deadline = Instant::now() + DEADLINE;
        let reader = NativeSelectedReader {
            session,
            key: expected_key,
            cancelled,
            deadline,
        };
        build_selected_manifest(parent, &roots, expected_key, deadline, stopped, &reader).await
    }

    /// Enumerate a single selected direct folder and all ordinary descendants
    /// in the same drive, from observed accessible pages only. This is not a
    /// snapshot, does not verify ACL completeness, and creates nothing.
    /// No Remote/UI caller is enabled. Any error/cancel/limit discards all
    /// partial metadata rather than presenting an incomplete archive plan.
    pub async fn prepare_folder_download(
        &self,
        parent: &DriveFolder,
        listed: &DriveEntry,
        cancelled: &AtomicBool,
    ) -> Result<Option<LibraryFolderManifest>> {
        let roots = selected_root_expectations(parent, std::slice::from_ref(listed))?;
        let expected = roots.first().ok_or(LibraryManifestError::Changed)?;
        let session = self.session();
        let key = session.cache_key();
        let stopped = || {
            cancelled.load(Ordering::Acquire) || session.is_revoked() || session.cache_key() != key
        };
        if stopped() {
            return Ok(None);
        }
        let deadline = Instant::now() + DEADLINE;
        let scope = Scope::graph(FILES_SCOPE);
        let root_url = format!(
            "{}?$select={SELECT}",
            urls::drive_item(&parent.drive_id, &listed.id)
        );
        let root = timeout_at(
            deadline,
            session.request(Method::Get, &root_url, &scope, None),
        )
        .await
        .map_err(|_| LibraryManifestError::Limit)?
        .map_err(|_| LibraryManifestError::Unavailable)?;
        if stopped() {
            return Ok(None);
        }
        if root.status != 200 {
            return Err(LibraryManifestError::Unavailable);
        }
        let mut builder = Builder::new(&parent.drive_id, &parent.item_id, key);
        builder.insert_verified_root(expected, &root.body)?;
        let mut total_pages = 0;
        while let Some((folder, path)) = builder.pending.pop_front() {
            let mut url = format!(
                "{}&$select={SELECT}",
                urls::folder_children(&parent.drive_id, &folder)
            );
            let mut visited_pages = HashSet::new();
            for page_no in 0..MAX_FOLDER_PAGES {
                if stopped() {
                    return Ok(None);
                }
                if total_pages >= MAX_PAGES || Instant::now() >= deadline {
                    return Err(LibraryManifestError::Limit);
                }
                if !visited_pages.insert(url.clone()) {
                    return Err(LibraryManifestError::InvalidPage);
                }
                total_pages += 1;
                let response =
                    timeout_at(deadline, session.request(Method::Get, &url, &scope, None))
                        .await
                        .map_err(|_| LibraryManifestError::Limit)?
                        .map_err(|_| LibraryManifestError::Unavailable)?;
                if stopped() {
                    return Ok(None);
                }
                if response.status != 200 {
                    return Err(LibraryManifestError::Unavailable);
                }
                let page = response.body;
                let values = page
                    .get("value")
                    .and_then(Value::as_array)
                    .ok_or(LibraryManifestError::InvalidPage)?;
                if values.len() > 200 {
                    return Err(LibraryManifestError::Limit);
                }
                for raw in values {
                    builder.insert(parse_item(raw, &parent.drive_id, &folder, &path)?)?;
                }
                match page.get("@odata.nextLink") {
                    None | Some(Value::Null) => break,
                    Some(Value::String(next))
                        if same_collection(&parent.drive_id, &folder, next) =>
                    {
                        if page_no + 1 == MAX_FOLDER_PAGES {
                            return Err(LibraryManifestError::Limit);
                        }
                        url = next.clone();
                    }
                    _ => return Err(LibraryManifestError::ForeignContinuation),
                }
            }
        }
        if stopped() {
            return Ok(None);
        }
        if Instant::now() >= deadline {
            return Err(LibraryManifestError::Limit);
        }
        Ok(Some(builder.manifest))
    }

    /// Check the exact selected root, every recorded ancestor and the
    /// requested file or folder in order. This is a bounded observation,
    /// not an atomic snapshot, authorization for a later request or proof
    /// that bytes subsequently fetched belong to the observed revision.
    /// No URLs or file contents are exposed; no transport is activated.
    pub async fn revalidate_folder_download_entry(
        &self,
        manifest: &LibraryFolderManifest,
        entry_id: &str,
        cancelled: &AtomicBool,
    ) -> Result<bool> {
        let session = self.session();
        let stopped = || {
            cancelled.load(Ordering::Acquire)
                || session.is_revoked()
                || session.cache_key() != manifest.session_key
        };
        if stopped() {
            return Ok(false);
        }
        let chain = manifest.chain(entry_id)?;
        let deadline = Instant::now() + DEADLINE;
        let scope = Scope::graph(FILES_SCOPE);
        let mut components = Vec::new();
        for expected in chain {
            if stopped() {
                return Ok(false);
            }
            let actual = if manifest.strict_metadata {
                let Some(actual) = strict_observe_item(
                    session,
                    manifest,
                    expected,
                    &components,
                    cancelled,
                    deadline,
                )
                .await?
                else {
                    return Ok(false);
                };
                actual
            } else {
                let url = format!(
                    "{}?$select={SELECT}",
                    urls::drive_item(&manifest.drive_id, &expected.id)
                );
                let response =
                    timeout_at(deadline, session.request(Method::Get, &url, &scope, None))
                        .await
                        .map_err(|_| LibraryManifestError::Limit)?
                        .map_err(|_| LibraryManifestError::Unavailable)?;
                if stopped() {
                    return Ok(false);
                }
                if response.status != 200 {
                    return Err(LibraryManifestError::Unavailable);
                }
                parse_item(
                    &response.body,
                    &manifest.drive_id,
                    &expected.parent_id,
                    &components,
                )?
            };
            if &actual != expected {
                return Err(LibraryManifestError::Changed);
            }
            components = actual.components;
        }
        if stopped() {
            return Ok(false);
        }
        if Instant::now() >= deadline {
            return Err(LibraryManifestError::Limit);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(id: &str, parent: &str, name: &str, folder: bool) -> Value {
        let mut raw = json!({
            "id": id, "name": name, "size": 42, "eTag": "\"v1\"",
            "parentReference": { "driveId":"b!drive", "id":parent },
            "@microsoft.graph.downloadUrl":"https://fake.invalid/signed-secret",
            "webUrl":"https://fake.invalid/never-use-this"
        });
        if folder {
            raw["folder"] = json!({});
        } else {
            raw["file"] = json!({});
        }
        raw
    }

    fn fixture() -> (DriveFolder, DriveEntry, Value) {
        let parent = DriveFolder {
            drive_id: "b!drive".into(),
            item_id: "parent".into(),
        };
        let raw = item("selected", "parent", "Archive", true);
        let listed = serde_json::from_value(raw.clone()).unwrap();
        (parent, listed, raw)
    }

    struct SelectedScript(std::sync::Mutex<VecDeque<(String, Option<ArchiveMetadataReply>)>>);

    impl SelectedMetadataReader for SelectedScript {
        fn read<'a>(
            &'a self,
            request: ArchiveMetadataRequest<'a>,
        ) -> impl std::future::Future<Output = Result<Option<ArchiveMetadataReply>>> + Send + 'a
        {
            async move {
                let (expected, reply) = self
                    .0
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected metadata read");
                let actual = match request {
                    ArchiveMetadataRequest::Item {
                        drive,
                        parent,
                        item,
                    } => {
                        assert_eq!(drive, "b!drive");
                        assert_eq!(parent, "parent");
                        format!("item:{item}")
                    }
                    ArchiveMetadataRequest::Children {
                        drive,
                        folder,
                        cursor,
                    } => {
                        assert_eq!(drive, "b!drive");
                        assert!(cursor.is_none(), "unexpected continuation");
                        format!("children:{folder}")
                    }
                };
                assert_eq!(actual, expected);
                Ok(reply)
            }
        }
    }

    fn projected(id: &str, parent: &str, name: &str, folder: bool) -> ArchiveMetadataEntry {
        ArchiveMetadataEntry {
            id: id.into(),
            parent_id: parent.into(),
            name: name.into(),
            e_tag: "\"v1\"".into(),
            kind: if folder {
                ArchiveMetadataKind::Folder
            } else {
                ArchiveMetadataKind::File { size: 42 }
            },
        }
    }

    fn reply(entries: Vec<ArchiveMetadataEntry>) -> Option<ArchiveMetadataReply> {
        Some(ArchiveMetadataReply {
            entries,
            next: None,
        })
    }

    #[tokio::test]
    async fn selected_archive_strict_traversal_checks_all_roots_before_shared_bfs() {
        let (parent, first, _) = fixture();
        let other: DriveEntry =
            serde_json::from_value(item("other", "parent", "Other", true)).unwrap();
        let direct: DriveEntry =
            serde_json::from_value(item("direct", "parent", "Report.docx", false)).unwrap();
        let roots = selected_root_expectations(&parent, &[first, other, direct]).unwrap();
        let script = SelectedScript(std::sync::Mutex::new(VecDeque::from([
            (
                "item:selected".into(),
                reply(vec![projected("selected", "parent", "Archive", true)]),
            ),
            (
                "item:other".into(),
                reply(vec![projected("other", "parent", "Other", true)]),
            ),
            (
                "item:direct".into(),
                reply(vec![projected("direct", "parent", "Report.docx", false)]),
            ),
            (
                "children:selected".into(),
                reply(vec![projected("nested", "selected", "Empty", true)]),
            ),
            (
                "children:other".into(),
                reply(vec![projected("inner", "other", "Inner.docx", false)]),
            ),
            ("children:nested".into(), reply(vec![])),
        ])));
        let manifest = build_selected_manifest(
            &parent,
            &roots,
            (7, 8),
            Instant::now() + DEADLINE,
            || false,
            &script,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(script.0.lock().unwrap().is_empty());
        assert!(manifest.strict_metadata);
        assert_eq!(manifest.entries.len(), 5);
        assert_eq!(manifest.total_file_bytes(), 84);
        assert_eq!(manifest.session_key, (7, 8));
        assert_eq!(manifest.chain("direct").unwrap().len(), 1);
        assert_eq!(manifest.chain("nested").unwrap().len(), 2);
        assert_eq!(manifest.chain("inner").unwrap().len(), 2);
    }

    #[tokio::test]
    async fn selected_archive_strict_traversal_rejects_changed_stopped_or_alias_without_partial_plan()
     {
        let (parent, first, _) = fixture();
        let direct: DriveEntry =
            serde_json::from_value(item("direct", "parent", "Report.docx", false)).unwrap();
        let roots = selected_root_expectations(&parent, &[first, direct]).unwrap();
        let mut changed = projected("direct", "parent", "Report.docx", false);
        changed.kind = ArchiveMetadataKind::File { size: 43 };
        for reply_two in [None, reply(vec![changed])] {
            let is_stopped = reply_two.is_none();
            let script = SelectedScript(std::sync::Mutex::new(VecDeque::from([
                (
                    "item:selected".into(),
                    reply(vec![projected("selected", "parent", "Archive", true)]),
                ),
                ("item:direct".into(), reply_two),
            ])));
            let result = build_selected_manifest(
                &parent,
                &roots,
                (7, 8),
                Instant::now() + DEADLINE,
                || false,
                &script,
            )
            .await;
            if is_stopped {
                assert_eq!(result, Ok(None));
            } else {
                assert_eq!(result, Err(LibraryManifestError::Changed));
            }
            assert!(script.0.lock().unwrap().is_empty());
        }
        let script = SelectedScript(std::sync::Mutex::new(VecDeque::from([
            (
                "item:selected".into(),
                reply(vec![projected("selected", "parent", "Archive", true)]),
            ),
            (
                "item:direct".into(),
                reply(vec![projected("direct", "parent", "Report.docx", false)]),
            ),
            (
                "children:selected".into(),
                reply(vec![projected("direct", "selected", "Alias.docx", false)]),
            ),
        ])));
        assert_eq!(
            build_selected_manifest(
                &parent,
                &roots,
                (7, 8),
                Instant::now() + DEADLINE,
                || false,
                &script
            )
            .await,
            Err(LibraryManifestError::InvalidEntry)
        );
        assert!(script.0.lock().unwrap().is_empty());
        assert!(
            projected_item(projected("bad", "parent", "CON.txt", false), "parent", &[]).is_err()
        );
    }

    #[tokio::test]
    async fn selected_archive_strict_traversal_bounds_total_across_all_roots() {
        let (parent, _, _) = fixture();
        let mut listed = Vec::new();
        let mut steps = VecDeque::new();
        for root in ["one", "two", "three"] {
            listed.push(serde_json::from_value(item(root, "parent", root, true)).unwrap());
            steps.push_back((
                format!("item:{root}"),
                reply(vec![projected(root, "parent", root, true)]),
            ));
        }
        let roots = selected_root_expectations(&parent, &listed).unwrap();
        for root in ["one", "two", "three"] {
            let entries = (0..200)
                .map(|i| {
                    let id = format!("{root}{i}");
                    projected(&id, root, &id, false)
                })
                .collect();
            steps.push_back((format!("children:{root}"), reply(entries)));
        }
        let script = SelectedScript(std::sync::Mutex::new(steps));
        assert_eq!(
            build_selected_manifest(
                &parent,
                &roots,
                (7, 8),
                Instant::now() + DEADLINE,
                || false,
                &script
            )
            .await,
            Err(LibraryManifestError::Limit)
        );
        assert!(script.0.lock().unwrap().is_empty());
        assert_eq!(
            build_selected_manifest(&parent, &roots, (7, 8), Instant::now(), || false, &script)
                .await,
            Err(LibraryManifestError::Limit)
        );
        assert_eq!(
            build_selected_manifest(
                &parent,
                &roots,
                (7, 8),
                Instant::now() + DEADLINE,
                || true,
                &script
            )
            .await,
            Ok(None)
        );
    }

    #[tokio::test]
    async fn selected_archive_native_entry_refuses_page_only_and_stale_before_metadata() {
        let tab = session::TabChannel::new(false);
        let session = session::Session::with_transport(
            std::sync::Arc::new(ReadTab(tab.control.clone())),
            session::SessionConfig {
                native_http: false,
                apps: &[session::App::Teams],
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let graph = Graph::new(session.clone());
        let (parent, first, _) = fixture();
        let direct: DriveEntry =
            serde_json::from_value(item("direct", "parent", "Report.docx", false)).unwrap();
        let listed = [first, direct];
        let cancel = AtomicBool::new(false);
        let key = session.cache_key();
        assert_eq!(
            graph
                .prepare_selected_folder_download(&parent, &listed, key, &cancel)
                .await,
            Err(LibraryManifestError::Unavailable)
        );
        assert_eq!(
            graph
                .prepare_selected_folder_download(
                    &parent,
                    &listed,
                    (key.0, key.1.wrapping_add(1)),
                    &cancel
                )
                .await,
            Ok(None)
        );
    }

    #[test]
    fn selected_archive_roots_are_explicit_and_independently_revalidated() {
        let (parent, first, _) = fixture();
        let other_raw = item("other", "parent", "Other", true);
        let file_raw = item("direct", "parent", "Report.docx", false);
        let listed = vec![
            first,
            serde_json::from_value(other_raw.clone()).unwrap(),
            serde_json::from_value(file_raw.clone()).unwrap(),
        ];
        let roots = selected_root_expectations(&parent, &listed).unwrap();
        let mut builder = Builder::new(&parent.drive_id, &parent.item_id, (0, 0));
        builder
            .insert_verified_root(&roots[0], &fixture().2)
            .unwrap();
        builder.insert_verified_root(&roots[1], &other_raw).unwrap();
        let mut changed = file_raw.clone();
        changed["size"] = json!(43);
        assert_eq!(
            builder.insert_verified_root(&roots[2], &changed),
            Err(LibraryManifestError::Changed)
        );
        builder.insert_verified_root(&roots[2], &file_raw).unwrap();
        builder
            .insert(
                parse_item(
                    &item("nested", "other", "Nested.docx", false),
                    "b!drive",
                    "other",
                    &["Other".into()],
                )
                .unwrap(),
            )
            .unwrap();
        assert_eq!(builder.manifest.total_file_bytes(), 84);
        assert_eq!(
            builder
                .manifest
                .chain("direct")
                .unwrap()
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            ["direct"]
        );
        assert_eq!(
            builder
                .manifest
                .chain("nested")
                .unwrap()
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            ["other", "nested"]
        );
        assert_eq!(builder.manifest.chain("selected").unwrap().len(), 1);
        assert_eq!(operation_request_budget(&builder.manifest), Ok(16));
        assert_eq!(
            builder.insert(
                parse_item(
                    &item("direct", "other", "Alias", false),
                    "b!drive",
                    "other",
                    &["Other".into()]
                )
                .unwrap()
            ),
            Err(LibraryManifestError::InvalidEntry)
        );
        builder
            .insert(
                parse_item(
                    &item("unselected", "parent", "Unselected", false),
                    "b!drive",
                    "parent",
                    &[],
                )
                .unwrap(),
            )
            .unwrap();
        assert_eq!(
            builder.manifest.chain("unselected"),
            Err(LibraryManifestError::InvalidEntry)
        );
        // The archive budget must reject a stray empty folder too, even
        // though it would never be opened by the file stream.
        let mut builder = Builder::new("b!drive", "parent", (0, 0));
        builder
            .insert_verified_root(&roots[0], &fixture().2)
            .unwrap();
        builder
            .insert(
                parse_item(
                    &item("stray", "parent", "Stray", true),
                    "b!drive",
                    "parent",
                    &[],
                )
                .unwrap(),
            )
            .unwrap();
        assert_eq!(
            operation_request_budget(&builder.manifest),
            Err(FolderDownloadError::Manifest(
                LibraryManifestError::InvalidEntry
            ))
        );
    }

    #[test]
    fn selected_archive_budget_is_global_across_individually_valid_roots() {
        let mut builder = Builder::new("b!drive", "parent", (0, 0));
        for root in ["one", "two"] {
            builder
                .insert_root(
                    parse_item(&item(root, "parent", root, true), "b!drive", "parent", &[])
                        .unwrap(),
                )
                .unwrap();
            for index in 0..200 {
                let id = format!("{root}{index}");
                builder
                    .insert(
                        parse_item(
                            &item(&id, root, &id, false),
                            "b!drive",
                            root,
                            &[root.into()],
                        )
                        .unwrap(),
                    )
                    .unwrap();
            }
            if root == "one" {
                assert!(operation_request_budget(&builder.manifest).is_ok());
            }
        }
        assert_eq!(
            operation_request_budget(&builder.manifest),
            Err(FolderDownloadError::Limit)
        );
        assert_eq!(builder.manifest.entries.len(), 402);
    }

    #[test]
    fn selected_archive_roots_reject_duplicates_foreign_items_and_limits() {
        let (parent, first, _) = fixture();
        assert_eq!(
            selected_root_expectations(&parent, &[first.clone(), first.clone()]),
            Err(LibraryManifestError::Changed)
        );
        let mut alias = first.clone();
        alias.id = "other".into();
        alias.name = "ARCHIVE".into();
        assert_eq!(
            selected_root_expectations(&parent, &[first.clone(), alias]),
            Err(LibraryManifestError::Changed)
        );
        let mut foreign: DriveEntry =
            serde_json::from_value(item("direct", "parent", "Report.docx", false)).unwrap();
        foreign.parent_item_id = Some("different".into());
        assert_eq!(
            selected_root_expectations(&parent, &[first.clone(), foreign.clone()]),
            Err(LibraryManifestError::Changed)
        );
        foreign.parent_item_id = Some("parent".into());
        foreign.size = MAX_BYTES + 1;
        assert_eq!(
            selected_root_expectations(&parent, &[first.clone(), foreign]),
            Err(LibraryManifestError::Limit)
        );
        let mut many = vec![first];
        for i in 1..MAX_SELECTED_ROOTS {
            let id = format!("root{i}");
            many.push(serde_json::from_value(item(&id, "parent", &id, false)).unwrap());
        }
        assert_eq!(
            selected_root_expectations(&parent, &many).unwrap().len(),
            MAX_SELECTED_ROOTS
        );
        many.push(many[0].clone());
        assert_eq!(
            selected_root_expectations(&parent, &many),
            Err(LibraryManifestError::Limit)
        );
    }

    #[test]
    fn folder_download_sequence_rejects_reuse_and_incomplete_archive() {
        let mut builder = Builder::new("b!drive", "parent", (0, 0));
        let root = parse_item(
            &item("selected", "parent", "Archive", true),
            "b!drive",
            "parent",
            &[],
        )
        .unwrap();
        builder.insert_root(root).unwrap();
        builder
            .insert(
                parse_item(
                    &item("file", "selected", "Report", false),
                    "b!drive",
                    "selected",
                    &["Archive".into()],
                )
                .unwrap(),
            )
            .unwrap();
        builder
            .insert(
                parse_item(
                    &item("empty", "selected", "Empty", true),
                    "b!drive",
                    "selected",
                    &["Archive".into()],
                )
                .unwrap(),
            )
            .unwrap();
        assert_eq!(operation_request_budget(&builder.manifest), Ok(10));
        let mut progress = FolderDownloadProgress::new(&builder.manifest);
        assert!(!progress.complete_all());
        assert_eq!(
            progress.begin("empty"),
            Err(FolderDownloadError::InvalidSequence)
        );
        assert_eq!(
            progress.begin("unknown"),
            Err(FolderDownloadError::InvalidSequence)
        );
        assert_eq!(
            progress.complete("file"),
            Err(FolderDownloadError::InvalidSequence)
        );
        progress.begin("file").unwrap();
        assert_eq!(
            progress.begin("file"),
            Err(FolderDownloadError::InvalidSequence)
        );
        assert!(!progress.complete_all());
        progress.complete("file").unwrap();
        assert!(progress.complete_all());
        assert_eq!(
            progress.begin("file"),
            Err(FolderDownloadError::InvalidSequence)
        );
    }

    #[test]
    fn folder_download_aggregate_budget_rejects_expensive_manifest() {
        let mut builder = Builder::new("b!drive", "parent", (0, 0));
        let root = parse_item(
            &item("selected", "parent", "Archive", true),
            "b!drive",
            "parent",
            &[],
        )
        .unwrap();
        builder.insert_root(root).unwrap();
        builder
            .insert(
                parse_item(
                    &item("nested", "selected", "Nested", true),
                    "b!drive",
                    "selected",
                    &["Archive".into()],
                )
                .unwrap(),
            )
            .unwrap();
        let path = vec!["Archive".into(), "Nested".into()];
        for i in 0..400 {
            let id = format!("file{i}");
            builder
                .insert(
                    parse_item(&item(&id, "nested", &id, false), "b!drive", "nested", &path)
                        .unwrap(),
                )
                .unwrap();
        }
        assert_eq!(
            operation_request_budget(&builder.manifest),
            Err(FolderDownloadError::Limit)
        );
    }

    #[tokio::test]
    async fn folder_download_operation_refuses_page_only_and_stale_before_read() {
        let tab = session::TabChannel::new(false);
        let session = session::Session::with_transport(
            std::sync::Arc::new(ReadTab(tab.control.clone())),
            session::SessionConfig {
                native_http: false,
                apps: &[session::App::Teams],
                ..session::SessionConfig::default()
            },
        )
        .await
        .unwrap();
        let graph = Graph::new(session.clone());
        let cancel = AtomicBool::new(false);
        let mut builder = Builder::new("b!drive", "parent", session.cache_key());
        builder
            .insert_root(
                parse_item(
                    &item("selected", "parent", "Archive", true),
                    "b!drive",
                    "parent",
                    &[],
                )
                .unwrap(),
            )
            .unwrap();
        assert!(matches!(
            graph.folder_download_operation(&builder.manifest, &cancel),
            Err(FolderDownloadError::Content(GraphContentError::Unavailable))
        ));
        cancel.store(true, Ordering::Release);
        assert!(matches!(
            graph.folder_download_operation(&builder.manifest, &cancel),
            Err(FolderDownloadError::Stopped)
        ));
        cancel.store(false, Ordering::Release);
        session.end_token_cooldowns();
        assert!(matches!(
            graph.folder_download_operation(&builder.manifest, &cancel),
            Err(FolderDownloadError::Stopped)
        ));
    }

    #[tokio::test]
    async fn folder_download_final_observation_rejects_changed_empty_folder() {
        for changed in [false, true] {
            let mut tab = session::TabChannel::new(false);
            let session = session::Session::with_transport(
                std::sync::Arc::new(ReadTab(tab.control.clone())),
                session::SessionConfig {
                    native_http: false,
                    apps: &[session::App::Teams],
                    ..session::SessionConfig::default()
                },
            )
            .await
            .unwrap();
            let graph = Graph::new(session.clone());
            let cancel = AtomicBool::new(false);
            let mut builder = Builder::new("b!drive", "parent", session.cache_key());
            let root = item("selected", "parent", "Archive", true);
            builder
                .insert_root(parse_item(&root, "b!drive", "parent", &[]).unwrap())
                .unwrap();
            let mut operation = FolderDownloadOperation {
                graph: &graph,
                manifest: &builder.manifest,
                cancelled: &cancel,
                deadline: Instant::now() + OPERATION_DEADLINE,
                progress: FolderDownloadProgress::new(&builder.manifest),
                stream: None,
                poisoned: false,
                finished: false,
                publication_verified: Arc::new(AtomicBool::new(false)),
            };
            let serve = async {
                let mut cmd = tab.commands.recv().await.expect("final observation");
                let expression = cmd.params["expression"].as_str().unwrap();
                let offset = expression.rfind(")({").unwrap() + 2;
                let payload: Value =
                    serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
                let requests = payload["requests"].as_array().unwrap();
                assert_eq!(requests.len(), 1);
                assert_eq!(requests[0]["method"], "GET");
                assert_eq!(
                    requests[0]["url"],
                    format!(
                        "{}?$select={SELECT}",
                        urls::drive_item("b!drive", "selected")
                    )
                );
                let mut body = root;
                if changed {
                    body["eTag"] = json!("changed");
                }
                assert!(cmd.begin_dispatch());
                cmd.respond(Ok(
                    json!({"result":{"value":{"results":[{"status":200,"body":body}]}}}),
                ));
            };
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(operation.verify_before_publish(), serve)
            })
            .await
            .unwrap();
            assert_eq!(
                result,
                if changed {
                    Err(FolderDownloadError::Manifest(LibraryManifestError::Changed))
                } else {
                    Ok(())
                }
            );
            let receipt = operation.publication_guard();
            if changed {
                assert!(receipt.is_none());
            } else {
                assert!(receipt.as_ref().unwrap().is_current());
            }
            assert_eq!(
                operation.verify_before_publish().await,
                Err(FolderDownloadError::InvalidSequence)
            );
            if let Some(receipt) = receipt {
                assert!(!receipt.is_current());
            }
            assert!(matches!(
                tab.commands.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ));
        }
    }

    #[test]
    fn folder_manifest_rejects_untrusted_entries_and_names() {
        for name in [
            "",
            ".",
            "..",
            "../x",
            "a\\b",
            "foo:bar",
            "CON.txt",
            "LPT¹.docx",
            "trail.",
            "trail ",
            "x\nfile",
        ] {
            assert!(
                parse_item(
                    &item("f", "selected", name, false),
                    "b!drive",
                    "selected",
                    &[]
                )
                .is_err(),
                "{name:?}"
            );
        }
        let valid = item("f", "selected", "Résumé.docx", false);
        for (field, value) in [
            ("id", json!("selected")),
            ("id", json!("../x")),
            ("size", Value::Null),
            ("eTag", json!("*")),
            ("folder", json!({})),
            ("package", json!({})),
            ("root", json!({})),
            ("remoteItem", json!({})),
            ("deleted", json!({})),
            ("file", Value::Null),
            (
                "parentReference",
                json!({"driveId":"other","id":"selected"}),
            ),
            ("parentReference", json!({"driveId":"b!drive","id":"other"})),
            ("parentReference", json!({"id":"selected"})),
        ] {
            let mut raw = valid.clone();
            raw[field] = value;
            assert!(
                parse_item(&raw, "b!drive", "selected", &[]).is_err(),
                "{field}"
            );
        }
        assert!(parse_item(&valid, "b!drive", "selected", &[]).is_ok());
    }

    #[test]
    fn folder_manifest_bounds_tree_and_rejects_cycles_duplicate_names() {
        let mut builder = Builder::new("b!drive", "parent", (0, 0));
        let root = parse_item(
            &item("selected", "parent", "Archive", true),
            "b!drive",
            "parent",
            &[],
        )
        .unwrap();
        builder.insert_root(root).unwrap();
        let path = vec!["Archive".to_owned()];
        let first = parse_item(
            &item("one", "selected", "Report", false),
            "b!drive",
            "selected",
            &path,
        )
        .unwrap();
        builder.insert(first.clone()).unwrap();
        assert_eq!(
            builder.insert(first),
            Err(LibraryManifestError::InvalidEntry)
        );
        let cycle = parse_item(
            &item("parent", "selected", "Back", true),
            "b!drive",
            "selected",
            &path,
        )
        .unwrap();
        assert_eq!(
            builder.insert(cycle),
            Err(LibraryManifestError::InvalidEntry)
        );
        let alias = parse_item(
            &item("two", "selected", "report", true),
            "b!drive",
            "selected",
            &path,
        )
        .unwrap();
        assert_eq!(
            builder.insert(alias),
            Err(LibraryManifestError::InvalidEntry)
        );
        let huge = LibraryManifestItem {
            id: "large".into(),
            parent_id: "selected".into(),
            e_tag: "v".into(),
            components: vec!["Large".into()],
            kind: LibraryManifestKind::File { size: u64::MAX },
        };
        assert_eq!(builder.insert(huge), Err(LibraryManifestError::Limit));
        let ancestors = vec!["folder".to_owned(); MAX_DEPTH];
        assert_eq!(
            parse_item(
                &item("deep", "selected", "deep", false),
                "b!drive",
                "selected",
                &ancestors
            ),
            Err(LibraryManifestError::Limit)
        );

        let mut builder = Builder::new("b!drive", "parent", (0, 0));
        for i in 0..MAX_NODES {
            let id = format!("node{i}");
            let entry =
                parse_item(&item(&id, "parent", &id, false), "b!drive", "parent", &[]).unwrap();
            builder.insert(entry).unwrap();
        }
        let entry = parse_item(
            &item("extra", "parent", "extra", false),
            "b!drive",
            "parent",
            &[],
        )
        .unwrap();
        assert_eq!(builder.insert(entry), Err(LibraryManifestError::Limit));
    }

    #[test]
    fn folder_manifest_continuation_accepts_only_same_collection() {
        let base = format!("{GRAPH}/v1.0/drives/b%21drive/items/selected/children");
        assert!(same_collection(
            "b!drive",
            "selected",
            &format!("{base}?%24skiptoken=opaque%2Fvalue&$top=200&$select={SELECT}")
        ));
        for url in [
            format!("{base}?$skiptoken=opaque&$expand=permissions"),
            format!("{base}?$skiptoken=opaque&$skiptoken=another"),
            format!("{base}?$skiptoken=%zz"),
            format!("{base}?$skiptoken=x&$select=id"),
            format!("{base}?$top=1"),
            format!("{base}?$skiptoken=x#fragment"),
            format!("{GRAPH}/v1.0/drives/b!drive/items/other/children?$skiptoken=x"),
            format!("{GRAPH}/v1.0/drives/b!drive/items/selected/children/../content?$skiptoken=x"),
            format!("{GRAPH}/v1.0/drives/b!drive/items/selected%2Fother/children?$skiptoken=x"),
            "https://evil.invalid/v1.0/drives/b!drive/items/selected/children?$skiptoken=x".into(),
        ] {
            assert!(!same_collection("b!drive", "selected", &url), "{url}");
        }
    }

    struct ReadTab(session::TabControl);
    impl session::Transport for ReadTab {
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
        fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
            panic!("no reload")
        }
        fn diagnose(
            &self,
            _: &'static [session::App],
        ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
            panic!("no diagnoses")
        }
    }

    async fn serve_manifest(
        responses: Vec<(String, Value)>,
        stop_after: Option<usize>,
        revoke_after: Option<usize>,
    ) -> Result<Option<LibraryFolderManifest>> {
        serve_manifest_and_check(responses, stop_after, revoke_after, None).await
    }

    async fn serve_manifest_and_check(
        responses: Vec<(String, Value)>,
        stop_after: Option<usize>,
        revoke_after: Option<usize>,
        revalidate: Option<&str>,
    ) -> Result<Option<LibraryFolderManifest>> {
        let (parent, listed, _) = fixture();
        let cancelled = AtomicBool::new(false);
        let mut tab = session::TabChannel::new(false);
        let session = session::Session::with_transport(
            std::sync::Arc::new(ReadTab(tab.control.clone())),
            session::SessionConfig {
                native_http: false,
                apps: &[session::App::Teams],
                ..session::SessionConfig::default()
            },
        )
        .await
        .unwrap();
        let graph = Graph::new(session.clone());
        let serve = async {
            for (i, (url, body)) in responses.into_iter().enumerate() {
                let mut cmd = tab.commands.recv().await.expect("read request");
                let expression = cmd.params["expression"].as_str().unwrap();
                let offset = expression.rfind(")({").unwrap() + 2;
                let payload: Value =
                    serde_json::from_str(&expression[offset..expression.len() - 1]).unwrap();
                let requests = payload["requests"].as_array().unwrap();
                assert_eq!(requests.len(), 1);
                assert_eq!(requests[0]["method"], "GET");
                assert_eq!(requests[0]["url"], url);
                assert_eq!(requests[0]["anonymous"], false);
                assert!(requests[0]["body"].is_null());
                assert!(cmd.begin_dispatch());
                if stop_after == Some(i) {
                    cancelled.store(true, Ordering::Release);
                }
                if revoke_after == Some(i) {
                    session.end_token_cooldowns();
                }
                cmd.respond(Ok(
                    json!({"result":{"value":{"results":[{"status":200,"body":body}]}}}),
                ));
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(
                async {
                    let result = graph
                        .prepare_folder_download(&parent, &listed, &cancelled)
                        .await?;
                    if let (Some(manifest), Some(id)) = (&result, revalidate) {
                        if !graph
                            .revalidate_folder_download_entry(manifest, id, &cancelled)
                            .await?
                        {
                            return Ok(None);
                        }
                    }
                    Ok(result)
                },
                serve
            )
        })
        .await
        .unwrap();
        assert!(matches!(
            tab.commands.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        result
    }

    fn root_response() -> (String, Value) {
        (
            format!(
                "{}?$select={SELECT}",
                urls::drive_item("b!drive", "selected")
            ),
            fixture().2,
        )
    }
    fn children(id: &str) -> String {
        format!("{}&$select={SELECT}", urls::folder_children("b!drive", id))
    }

    #[tokio::test]
    async fn folder_manifest_reads_exact_nested_pages_and_preserves_empty_folder() {
        let next =
            format!("{GRAPH}/v1.0/drives/b%21drive/items/selected/children?$skiptoken=opaque");
        let manifest = serve_manifest(vec![
            root_response(),
            (children("selected"),json!({"value":[item("nested","selected","Sous-dossier",true)],"@odata.nextLink":next})),
            (next.clone(),json!({"value":[item("first","selected","Rapport.docx",false)]})),
            (children("nested"),json!({"value":[item("empty","nested","Vide",true),item("second","nested","Résumé.docx",false)]})),
            (children("empty"),json!({"value":[]})),
        ],None,None).await.unwrap().unwrap();
        assert_eq!(manifest.entries.len(), 5);
        assert_eq!(manifest.total_file_bytes, 84);
        assert!(manifest.entries.iter().any(|entry| entry.components
            == ["Archive", "Sous-dossier", "Vide"]
            && entry.kind == LibraryManifestKind::Folder));
        assert!(manifest.entries.iter().any(|entry| entry.components
            == ["Archive", "Sous-dossier", "Résumé.docx"]
            && entry.kind == LibraryManifestKind::File { size: 42 }));
        assert!(!format!("{manifest:?}").contains("signed-secret"));
    }

    fn entry_response(id: &str, parent: &str, name: &str, folder: bool) -> (String, Value) {
        (
            format!("{}?$select={SELECT}", urls::drive_item("b!drive", id)),
            item(id, parent, name, folder),
        )
    }

    fn nested_listing() -> Vec<(String, Value)> {
        vec![
            root_response(),
            (
                children("selected"),
                json!({"value":[item("nested","selected","Nested",true)]}),
            ),
            (
                children("nested"),
                json!({"value":[item("file","nested","Report.docx",false)]}),
            ),
        ]
    }

    #[tokio::test]
    async fn folder_manifest_revalidates_exact_ancestor_chain() {
        let mut responses = nested_listing();
        responses.extend([
            root_response(),
            entry_response("nested", "selected", "Nested", true),
            entry_response("file", "nested", "Report.docx", false),
        ]);
        assert!(
            serve_manifest_and_check(responses, None, None, Some("file"))
                .await
                .unwrap()
                .is_some()
        );
        // A selected empty or non-empty folder can be rechecked as well.
        let mut responses = nested_listing();
        responses.extend([
            root_response(),
            entry_response("nested", "selected", "Nested", true),
        ]);
        assert!(
            serve_manifest_and_check(responses, None, None, Some("nested"))
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            serve_manifest_and_check(nested_listing(), None, None, Some("unlisted")).await,
            Err(LibraryManifestError::InvalidEntry)
        );
    }

    #[tokio::test]
    async fn folder_manifest_revalidation_rejects_changes_and_stale_context() {
        for (field, value) in [
            ("eTag", json!("changed")),
            ("name", json!("Renamed")),
            ("id", json!("other")),
        ] {
            let mut responses = nested_listing();
            responses.push(root_response());
            let mut changed = entry_response("nested", "selected", "Nested", true);
            changed.1[field] = value;
            responses.push(changed);
            assert_eq!(
                serve_manifest_and_check(responses, None, None, Some("file")).await,
                Err(LibraryManifestError::Changed)
            );
        }
        for field in ["folder", "remoteItem", "parentReference"] {
            let mut responses = nested_listing();
            responses.push(root_response());
            let mut changed = entry_response("nested", "selected", "Nested", true);
            changed.1[field] = json!({"id":"foreign","driveId":"other"});
            if field == "folder" {
                changed.1[field] = Value::Null;
            }
            responses.push(changed);
            assert_eq!(
                serve_manifest_and_check(responses, None, None, Some("file")).await,
                Err(LibraryManifestError::InvalidEntry)
            );
        }
        let mut responses = nested_listing();
        responses.extend([
            root_response(),
            entry_response("nested", "selected", "Nested", true),
        ]);
        let mut changed = entry_response("file", "nested", "Report.docx", false);
        changed.1["eTag"] = json!("v2");
        responses.push(changed);
        assert_eq!(
            serve_manifest_and_check(responses, None, None, Some("file")).await,
            Err(LibraryManifestError::Changed)
        );
        for (cancel, revoke) in [(Some(3), None), (None, Some(3))] {
            let mut responses = nested_listing();
            responses.push(root_response());
            assert_eq!(
                serve_manifest_and_check(responses, cancel, revoke, Some("file")).await,
                Ok(None)
            );
        }
    }

    #[tokio::test]
    async fn folder_manifest_never_returns_partial_or_stale_listing() {
        let next = format!("{GRAPH}/v1.0/drives/b!drive/items/selected/children?$skiptoken=x");
        for (page, expected) in [
            (json!({}), LibraryManifestError::InvalidPage),
            (
                json!({"value":[item("other","foreign","x",false)]}),
                LibraryManifestError::InvalidEntry,
            ),
            (
                json!({"value":[],"@odata.nextLink":format!("{GRAPH}/v1.0/drives/b!drive/items/other/children?$skiptoken=x")}),
                LibraryManifestError::ForeignContinuation,
            ),
        ] {
            assert_eq!(
                serve_manifest(
                    vec![root_response(), (children("selected"), page)],
                    None,
                    None
                )
                .await,
                Err(expected)
            );
        }
        assert_eq!(
            serve_manifest(
                vec![
                    root_response(),
                    (
                        children("selected"),
                        json!({"value":[],"@odata.nextLink":next})
                    ),
                    (next.clone(), json!({"value":[],"@odata.nextLink":next}))
                ],
                None,
                None
            )
            .await,
            Err(LibraryManifestError::InvalidPage)
        );
        let (url, mut root) = root_response();
        root["eTag"] = json!("changed");
        assert_eq!(
            serve_manifest(vec![(url, root)], None, None).await,
            Err(LibraryManifestError::Changed)
        );
        let oversized: Vec<_> = (0..201)
            .map(|id| item(&format!("f{id}"), "selected", &format!("File{id}"), false))
            .collect();
        assert_eq!(
            serve_manifest(
                vec![
                    root_response(),
                    (children("selected"), json!({"value":oversized}))
                ],
                None,
                None
            )
            .await,
            Err(LibraryManifestError::Limit)
        );
        let base = format!("{GRAPH}/v1.0/drives/b!drive/items/selected/children?$skiptoken=");
        let mut pages = vec![root_response()];
        for page in 0..MAX_FOLDER_PAGES {
            let url = if page == 0 {
                children("selected")
            } else {
                format!("{base}{page}")
            };
            pages.push((
                url,
                json!({"value":[],"@odata.nextLink":format!("{base}{}",page+1)}),
            ));
        }
        assert_eq!(
            serve_manifest(pages, None, None).await,
            Err(LibraryManifestError::Limit)
        );
        assert_eq!(
            serve_manifest(vec![root_response()], Some(0), None).await,
            Ok(None)
        );
        assert_eq!(
            serve_manifest(
                vec![
                    root_response(),
                    (
                        children("selected"),
                        json!({"value":[item("nested","selected","Nested",true)]})
                    )
                ],
                None,
                Some(1)
            )
            .await,
            Ok(None)
        );
    }
}
