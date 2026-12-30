//! Fixed native Graph metadata reads for a future selected library archive.
//! No file content, signed URLs, raw response body, or credentials leave this module.

use std::{collections::HashSet, fmt, sync::atomic::AtomicBool, time::Duration};

use serde_json::Value;
use tokio::time::Instant;

use crate::strict_permissions::decode;
use crate::{AccessOverviewError, GRAPH, Session, strict_content, strict_permissions};

const SELECT: &str =
    "id,name,size,folder,file,package,remoteItem,root,deleted,parentReference,eTag";
const MAX_LINK: usize = 8192;
const MAX_PAGE: usize = 200;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArchiveMetadataError {
    Unsupported,
    Stopped,
    Changed,
    Denied,
    InvalidResponse,
    Limit,
    Unavailable,
}

impl From<AccessOverviewError> for ArchiveMetadataError {
    fn from(error: AccessOverviewError) -> Self {
        match error {
            AccessOverviewError::Unsupported => Self::Unsupported,
            AccessOverviewError::Stopped => Self::Stopped,
            AccessOverviewError::Changed => Self::Changed,
            AccessOverviewError::Denied => Self::Denied,
            AccessOverviewError::InvalidResponse => Self::InvalidResponse,
            AccessOverviewError::Limit => Self::Limit,
            AccessOverviewError::Unauthorized | AccessOverviewError::Unavailable => {
                Self::Unavailable
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArchiveMetadataKind {
    Folder,
    File { size: u64 },
}

#[derive(Clone, Eq, PartialEq)]
pub struct ArchiveMetadataEntry {
    pub id: String,
    pub parent_id: String,
    pub name: String,
    pub e_tag: String,
    pub kind: ArchiveMetadataKind,
}

impl fmt::Debug for ArchiveMetadataEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArchiveMetadataEntry")
            .field("identity", &"<redacted>")
            .field("kind", &self.kind)
            .finish()
    }
}

/// Opaque, comparable, original session- and collection-bound continuation.
/// No accessor can expose its raw skip token or URL.
#[derive(Clone, Eq, PartialEq, Hash)]
pub struct ArchiveChildrenCursor {
    key: (u64, u64),
    drive: String,
    folder: String,
    link: String,
}

impl fmt::Debug for ArchiveChildrenCursor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ArchiveChildrenCursor(<redacted>)")
    }
}

pub enum ArchiveMetadataRequest<'a> {
    Item {
        drive: &'a str,
        parent: &'a str,
        item: &'a str,
    },
    Children {
        drive: &'a str,
        folder: &'a str,
        cursor: Option<&'a ArchiveChildrenCursor>,
    },
}

#[derive(Debug)]
pub struct ArchiveMetadataReply {
    pub entries: Vec<ArchiveMetadataEntry>,
    pub next: Option<ArchiveChildrenCursor>,
}

type Result<T> = std::result::Result<T, AccessOverviewError>;

fn opaque_skip_token(raw: &str) -> bool {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_graphic()) {
        return false;
    }
    let bytes = raw.as_bytes();
    for (i, b) in bytes.iter().enumerate() {
        if *b == b'%' {
            let Some(hex) = bytes
                .get(i + 1..i + 3)
                .filter(|x| x.iter().all(u8::is_ascii_hexdigit))
            else {
                return false;
            };
            let decoded = u8::from_str_radix(std::str::from_utf8(hex).expect("ASCII hex"), 16)
                .expect("two hex digits");
            if decoded.is_ascii_control() || matches!(decoded, b'\\' | b'#') {
                return false;
            }
        }
    }
    true
}

fn same_collection(drive: &str, folder: &str, link: &str) -> bool {
    if link.len() > MAX_LINK
        || !link.bytes().all(|b| b.is_ascii_graphic())
        || link.contains(['#', '\\'])
        || !strict_content::path_id(drive)
        || !strict_content::path_id(folder)
        || url::Url::parse(link)
            .ok()
            .is_none_or(|parsed| parsed.as_str() != link)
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
    if !matches!(actual.as_deref(), Some([a,b,c,d,e]) if a == "drives" && b == drive && c == "items" && d == folder && e == "children")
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
        if !keys.insert(key.clone()) || value.is_empty() {
            return false;
        }
        match key.as_str() {
            "$skiptoken" if opaque_skip_token(value) => {}
            "$top"
                if decode(value)
                    .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|s| s.parse::<usize>().ok())
                    .is_some_and(|v| (1..=MAX_PAGE).contains(&v)) => {}
            "$select"
                if decode(value).is_some_and(|s| {
                    let expected: HashSet<_> = SELECT.split(',').collect();
                    let fields: Vec<_> = s.split(',').collect();
                    fields.len() == expected.len()
                        && fields.iter().copied().collect::<HashSet<_>>() == expected
                }) => {}
            _ => return false,
        }
    }
    keys.contains("$skiptoken")
}

impl ArchiveMetadataRequest<'_> {
    pub(crate) fn url(&self, key: (u64, u64)) -> Result<String> {
        match self {
            Self::Item {
                drive,
                parent,
                item,
            } if [*drive, *parent, *item]
                .into_iter()
                .all(strict_content::path_id)
                && parent != item =>
            {
                Ok(format!(
                    "{GRAPH}/v1.0/drives/{drive}/items/{item}?$select={SELECT}"
                ))
            }
            Self::Children {
                drive,
                folder,
                cursor,
            } if [*drive, *folder].into_iter().all(strict_content::path_id) => match cursor {
                None => Ok(format!(
                    "{GRAPH}/v1.0/drives/{drive}/items/{folder}/children?$top={MAX_PAGE}&$select={SELECT}"
                )),
                Some(cursor)
                    if cursor.key == key
                        && cursor.drive == *drive
                        && cursor.folder == *folder
                        && same_collection(drive, folder, &cursor.link) =>
                {
                    Ok(cursor.link.clone())
                }
                _ => Err(AccessOverviewError::Changed),
            },
            _ => Err(AccessOverviewError::Changed),
        }
    }
}

fn absent(raw: &Value, field: &str) -> bool {
    raw.get(field).is_none_or(Value::is_null)
}

fn field<'a>(raw: &'a Value, key: &str) -> Result<&'a str> {
    raw.get(key)
        .and_then(Value::as_str)
        .ok_or(AccessOverviewError::InvalidResponse)
}

fn project_item(
    raw: &Value,
    drive: &str,
    parent: &str,
    expected: Option<&str>,
) -> Result<ArchiveMetadataEntry> {
    let id = field(raw, "id")?;
    let name = field(raw, "name")?;
    let e_tag = field(raw, "eTag")?;
    if !strict_content::path_id(id)
        || id == parent
        || expected.is_some_and(|wanted| wanted != id)
        || name.is_empty()
        || name.len() > 255
        || name.trim() != name
        || name.ends_with('.')
        || matches!(name, "." | "..")
        || name.chars().any(|c| {
            c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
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
        return Err(AccessOverviewError::Changed);
    }
    let kind = if raw.get("folder").is_some_and(Value::is_object) && absent(raw, "file") {
        ArchiveMetadataKind::Folder
    } else if raw.get("file").is_some_and(Value::is_object) && absent(raw, "folder") {
        ArchiveMetadataKind::File {
            size: raw
                .get("size")
                .and_then(Value::as_u64)
                .ok_or(AccessOverviewError::InvalidResponse)?,
        }
    } else {
        return Err(AccessOverviewError::InvalidResponse);
    };
    Ok(ArchiveMetadataEntry {
        id: id.into(),
        parent_id: parent.into(),
        name: name.into(),
        e_tag: e_tag.into(),
        kind,
    })
}

fn project_reply(
    raw: &Value,
    key: (u64, u64),
    request: &ArchiveMetadataRequest<'_>,
) -> Result<ArchiveMetadataReply> {
    match request {
        ArchiveMetadataRequest::Item {
            drive,
            parent,
            item,
        } => Ok(ArchiveMetadataReply {
            entries: vec![project_item(raw, drive, parent, Some(item))?],
            next: None,
        }),
        ArchiveMetadataRequest::Children { drive, folder, .. } => {
            let values = raw
                .get("value")
                .and_then(Value::as_array)
                .ok_or(AccessOverviewError::InvalidResponse)?;
            if values.len() > MAX_PAGE {
                return Err(AccessOverviewError::Limit);
            }
            let mut ids = HashSet::new();
            let mut entries = Vec::with_capacity(values.len());
            for raw in values {
                let item = project_item(raw, drive, folder, None)?;
                if !ids.insert(item.id.clone()) {
                    return Err(AccessOverviewError::InvalidResponse);
                }
                entries.push(item);
            }
            let next = match raw.get("@odata.nextLink") {
                None | Some(Value::Null) => None,
                Some(Value::String(link)) if same_collection(drive, folder, link) => {
                    Some(ArchiveChildrenCursor {
                        key,
                        drive: (*drive).into(),
                        folder: (*folder).into(),
                        link: link.clone(),
                    })
                }
                _ => return Err(AccessOverviewError::InvalidResponse),
            };
            Ok(ArchiveMetadataReply { entries, next })
        }
    }
}

pub(crate) async fn read(
    client: reqwest::Client,
    session: &Session,
    key: (u64, u64),
    request: &ArchiveMetadataRequest<'_>,
    cancelled: &AtomicBool,
    token: &str,
    deadline: Instant,
) -> Result<ArchiveMetadataReply> {
    let url = request.url(key)?;
    read_from(
        client, session, key, request, cancelled, token, deadline, &url,
    )
    .await
}

async fn read_from(
    client: reqwest::Client,
    session: &Session,
    key: (u64, u64),
    request: &ArchiveMetadataRequest<'_>,
    cancelled: &AtomicBool,
    token: &str,
    deadline: Instant,
    url: &str,
) -> Result<ArchiveMetadataReply> {
    // The native token acquisition gate is already released. Stop stalled
    // headers/body on the original operation cancellation or epoch change.
    let stopped = async {
        loop {
            if !strict_content::current(session, key, cancelled) {
                return Err(AccessOverviewError::Stopped);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let raw = tokio::select! {
        biased;
        result = stopped => result,
        result = strict_permissions::get_json(&client,session,key,cancelled,deadline,url,token) => result,
    }?;
    if !strict_content::current(session, key, cancelled) {
        return Err(AccessOverviewError::Stopped);
    }
    project_reply(&raw, key, request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn item(id: &str, parent: &str, folder: bool) -> Value {
        let mut raw = json!({"id":id,"name":"Report.docx","eTag":"v1","size":42,
            "parentReference":{"driveId":"b!drive","id":parent},
            "webUrl":"https://private.example/canary",
            "@microsoft.graph.downloadUrl":"https://private.example/signed"});
        raw[if folder { "folder" } else { "file" }] = json!({});
        raw
    }
    #[test]
    fn archive_metadata_projects_only_exact_ordinary_items() {
        let request = ArchiveMetadataRequest::Item {
            drive: "b!drive",
            parent: "parent",
            item: "file",
        };
        let raw = item("file", "parent", false);
        let reply = project_reply(&raw, (1, 2), &request).unwrap();
        assert_eq!(
            reply.entries[0].kind,
            ArchiveMetadataKind::File { size: 42 }
        );
        assert!(!format!("{reply:?}").contains("private.example"));
        for (field, value) in [
            ("root", json!({})),
            ("remoteItem", json!({})),
            ("file", Value::Null),
            ("folder", json!({})),
            ("parentReference", json!({"id":"other","driveId":"b!drive"})),
            ("size", json!(-1)),
            ("id", json!("different")),
            ("eTag", json!("*")),
        ] {
            let mut changed = raw.clone();
            changed[field] = value;
            assert!(
                project_reply(&changed, (1, 2), &request).is_err(),
                "{field}"
            );
        }
    }
    #[test]
    fn archive_metadata_cursor_preserves_exact_collection_and_original_key() {
        let request = ArchiveMetadataRequest::Children {
            drive: "b!drive",
            folder: "parent",
            cursor: None,
        };
        let url = format!(
            "{GRAPH}/v1.0/drives/b%21drive/items/parent/children?$skiptoken=opaque%2Fvalue"
        );
        let raw = json!({"value":[item("file","parent",false)],"@odata.nextLink":url});
        let reply = project_reply(&raw, (1, 2), &request).unwrap();
        let cursor = reply.next.as_ref().unwrap();
        assert!(!format!("{cursor:?}").contains("opaque"));
        let next = ArchiveMetadataRequest::Children {
            drive: "b!drive",
            folder: "parent",
            cursor: Some(cursor),
        };
        assert_eq!(next.url((1, 2)).unwrap(), url);
        assert!(next.url((1, 3)).is_err());
        let reversed = SELECT.split(',').rev().collect::<Vec<_>>().join(",");
        let reordered = format!("{url}&$select={reversed}");
        assert!(same_collection("b!drive", "parent", &reordered));
        assert!(!same_collection(
            "b!drive",
            "parent",
            &format!("{url}&$select={SELECT},id")
        ));
        let foreign = ArchiveMetadataRequest::Children {
            drive: "b!drive",
            folder: "other",
            cursor: Some(cursor),
        };
        assert!(foreign.url((1, 2)).is_err());
        for link in [
            format!("{GRAPH}/v1.0/drives/b!drive/items/other/children?$skiptoken=x"),
            format!("{GRAPH}/v1.0/drives/b!drive/items/parent/children?$skiptoken=%00"),
            format!("{GRAPH}/v1.0/drives/b!drive/items/parent/children?$skiptoken=x'quote"),
            format!(
                "{GRAPH}/v1.0/drives/b!drive/items/parent/children?$skiptoken=x&$expand=permissions"
            ),
            format!("{GRAPH}/v1.0/drives/b!drive/items/parent/children?$skiptoken=x&$skiptoken=y"),
            "https://evil.example/x?$skiptoken=x".into(),
        ] {
            assert!(
                project_reply(
                    &json!({"value":[],"@odata.nextLink":link}),
                    (1, 2),
                    &request
                )
                .is_err()
            );
        }
        assert!(
            project_reply(
                &json!({"value":[item("same","parent",false),item("same","parent",false)]}),
                (1, 2),
                &request
            )
            .is_err()
        );
    }
    async fn session() -> Session {
        Session::with_transport(
            crate::test_tab::ScriptedTab::answering(vec![]),
            crate::SessionConfig {
                native_http: false,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    }

    async fn fixture(response: String) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut bytes = [0u8; 4096];
            loop {
                let n = stream.read(&mut bytes).await.unwrap();
                assert!(n > 0);
                raw.extend_from_slice(&bytes[..n]);
                if raw.windows(4).any(|p| p == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
            String::from_utf8(raw).unwrap()
        });
        (
            format!("http://{addr}/v1.0/drives/b!drive/items/file?$select={SELECT}"),
            task,
        )
    }

    fn response(status: &str, headers: &str, body: &Value) -> String {
        let body = body.to_string();
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn archive_metadata_native_exact_get_no_redirect_or_raw_secret() {
        let session = session().await;
        let cancel = AtomicBool::new(false);
        let request = ArchiveMetadataRequest::Item {
            drive: "b!drive",
            parent: "parent",
            item: "file",
        };
        let (url, wire) = fixture(response("200 OK", "", &item("file", "parent", false))).await;
        let reply = read_from(
            strict_content::client().unwrap(),
            &session,
            session.cache_key(),
            &request,
            &cancel,
            "synthetic-token",
            strict_permissions::deadline(),
            &url,
        )
        .await
        .unwrap();
        assert_eq!(reply.entries[0].name, "Report.docx");
        assert!(!format!("{reply:?}").contains("private.example"));
        let wire = wire.await.unwrap().to_ascii_lowercase();
        assert!(wire.starts_with("get /v1.0/drives/b!drive/items/file?$select="));
        assert!(wire.contains("authorization: bearer synthetic-token"));
        assert!(wire.contains("accept-encoding: identity"));
        assert!(!wire.contains("cookie:") && !wire.contains("referer:"));
        for (raw, expected) in [
            (
                response(
                    "302 Found",
                    "Location: /wrong\r\n",
                    &json!({"error":"secret"}),
                ),
                AccessOverviewError::Unavailable,
            ),
            (
                response(
                    "200 OK",
                    "Content-Encoding: gzip\r\n",
                    &item("file", "parent", false),
                ),
                AccessOverviewError::InvalidResponse,
            ),
            (
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    1024 * 1024 + 1
                ),
                AccessOverviewError::Limit,
            ),
        ] {
            let (url, wire) = fixture(raw).await;
            let result = read_from(
                strict_content::client().unwrap(),
                &session,
                session.cache_key(),
                &request,
                &cancel,
                "synthetic-token",
                strict_permissions::deadline(),
                &url,
            )
            .await;
            assert_eq!(result.unwrap_err(), expected);
            assert!(wire.await.unwrap().starts_with("GET "));
        }
    }

    #[tokio::test]
    async fn archive_metadata_native_stalled_get_stops_and_page_only_is_refused() {
        use tokio::{io::AsyncReadExt, net::TcpListener};
        let session = session().await;
        let cancel = AtomicBool::new(false);
        let request = ArchiveMetadataRequest::Item {
            drive: "b!drive",
            parent: "parent",
            item: "file",
        };
        let key = session.cache_key();
        assert_eq!(
            session
                .read_archive_metadata(key, &request, &cancel, strict_permissions::deadline())
                .await
                .unwrap_err(),
            ArchiveMetadataError::Unsupported
        );
        assert_eq!(
            session
                .read_archive_metadata(
                    (key.0, key.1.wrapping_add(1)),
                    &request,
                    &cancel,
                    strict_permissions::deadline()
                )
                .await
                .unwrap_err(),
            ArchiveMetadataError::Stopped
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (started, arrival) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut data = [0u8; 4096];
            assert!(stream.read(&mut data).await.unwrap() > 0);
            let _ = started.send(());
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let stop = async {
            arrival.await.unwrap();
            cancel.store(true, std::sync::atomic::Ordering::Release);
        };
        let url = format!("http://{addr}/stall");
        let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(
                read_from(
                    strict_content::client().unwrap(),
                    &session,
                    key,
                    &request,
                    &cancel,
                    "synthetic-token",
                    strict_permissions::deadline(),
                    &url
                ),
                stop
            )
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap_err(), AccessOverviewError::Stopped);
        server.abort();
    }
}
