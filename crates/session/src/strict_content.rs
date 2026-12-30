//! Strict, native-only library content reader. Prefer a direct Graph body.
//! On exact 302, fetch fresh verified Graph metadata (not Location) and use
//! the documented short-lived, same-origin SharePoint URL anonymously.
//! Existing single/bulk downloads are unchanged.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::{Session, scope::GRAPH};
use reqwest::header::{
    ACCEPT, ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE,
    HeaderMap,
};
use serde_json::Value;

pub(crate) const MAX_CONTENT_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const MAX_CHUNK_BYTES: usize = 1024 * 1024;
/// Without a byte for this long a download is stuck. A limit on the whole request would end a
/// large file on a slow line; the archive has its own deadline.
const STALLED_AFTER: Duration = Duration::from_secs(60);
const MAX_METADATA_BYTES: usize = 1024 * 1024;

/// Errors deliberately contain no URL, token, body or raw transport error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphContentError {
    Stopped,
    InvalidRequest,
    Unavailable,
    RedirectUnsupported,
    InvalidResponse,
}

pub(crate) fn path_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'!' | b'-' | b'_'))
}

pub(crate) fn current(session: &Session, key: (u64, u64), stopped: &AtomicBool) -> bool {
    !stopped.load(Ordering::Acquire) && !session.is_revoked() && session.cache_key() == key
}

pub(crate) fn client() -> Option<reqwest::Client> {
    client_with(STALLED_AFTER)
}

fn client_with(stalled_after: Duration) -> Option<reqwest::Client> {
    crate::native::ensure_crypto_provider();
    reqwest::Client::builder()
        .read_timeout(stalled_after)
        .connect_timeout(Duration::from_secs(5))
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .referer(false)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .build()
        .ok()
}

fn item_url(drive: &str, item: &str) -> String {
    format!("{GRAPH}/v1.0/drives/{drive}/items/{item}")
}

fn content_url(drive: &str, item: &str) -> String {
    format!("{}/content", item_url(drive, item))
}

/// Original immutable manifest fields for a single verified library file.
/// Contains no preauthenticated URL or credential.
pub struct VerifiedLibraryFile<'a> {
    pub drive: &'a str,
    pub parent: &'a str,
    pub item: &'a str,
    pub name: &'a str,
    pub e_tag: &'a str,
    pub size: u64,
}

impl VerifiedLibraryFile<'_> {
    pub(crate) fn valid(&self) -> bool {
        [self.drive, self.parent, self.item]
            .into_iter()
            .all(path_id)
            && self.parent != self.item
            && !self.name.trim().is_empty()
            && !self.e_tag.trim().is_empty()
            && self.e_tag.trim() != "*"
            && self.size <= MAX_CONTENT_BYTES
    }
}

fn metadata_download_target(
    raw: &Value,
    file: &VerifiedLibraryFile<'_>,
) -> Result<url::Url, GraphContentError> {
    if !file.valid()
        || !raw.get("file").is_some_and(Value::is_object)
        || ["folder", "package", "remoteItem", "root", "deleted"]
            .into_iter()
            .any(|key| raw.get(key).is_some_and(|v| !v.is_null()))
        || raw.get("id").and_then(Value::as_str) != Some(file.item)
        || raw.get("name").and_then(Value::as_str) != Some(file.name)
        || raw.get("size").and_then(Value::as_u64) != Some(file.size)
        || raw.get("eTag").and_then(Value::as_str) != Some(file.e_tag)
        || raw
            .pointer("/parentReference/driveId")
            .and_then(Value::as_str)
            != Some(file.drive)
        || raw.pointer("/parentReference/id").and_then(Value::as_str) != Some(file.parent)
    {
        return Err(GraphContentError::InvalidResponse);
    }
    let web = raw
        .get("webUrl")
        .and_then(Value::as_str)
        .ok_or(GraphContentError::RedirectUnsupported)?;
    let link = raw
        .get("@microsoft.graph.downloadUrl")
        .and_then(Value::as_str)
        .ok_or(GraphContentError::RedirectUnsupported)?;
    crate::trusted_url::same_library_download_url(web, link)
        .ok_or(GraphContentError::RedirectUnsupported)
}

async fn read_metadata(
    client: &reqwest::Client,
    session: &Session,
    key: (u64, u64),
    url: &str,
    file: &VerifiedLibraryFile<'_>,
    token: &str,
    stopped: &AtomicBool,
) -> Result<url::Url, GraphContentError> {
    if !current(session, key, stopped) {
        return Err(GraphContentError::Stopped);
    }
    // Same exact Graph item metadata without select: service returns the
    // short-lived annotation through the existing documented driveItem route.
    // No browser, standard Session retry, response body or redirect logging.
    let mut response = client
        .get(url)
        .bearer_auth(token)
        .header(ACCEPT, "application/json")
        .header(ACCEPT_ENCODING, "identity")
        .header(CACHE_CONTROL, "no-store")
        .send()
        .await
        .map_err(|_| GraphContentError::Unavailable)?;
    if !current(session, key, stopped) {
        return Err(GraphContentError::Stopped);
    }
    if response.status().as_u16() != 200
        || response.headers().contains_key(CONTENT_RANGE)
        || single_header(response.headers(), CONTENT_ENCODING)?
            .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
    {
        return Err(GraphContentError::RedirectUnsupported);
    }
    if let Some(length) = single_header(response.headers(), CONTENT_LENGTH)? {
        if length.is_empty()
            || !length.bytes().all(|b| b.is_ascii_digit())
            || length
                .parse::<usize>()
                .ok()
                .is_none_or(|n| n > MAX_METADATA_BYTES)
        {
            return Err(GraphContentError::InvalidResponse);
        }
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| GraphContentError::Unavailable)?
    {
        if !current(session, key, stopped) {
            return Err(GraphContentError::Stopped);
        }
        if chunk.len() > MAX_METADATA_BYTES.saturating_sub(bytes.len()) {
            return Err(GraphContentError::InvalidResponse);
        }
        bytes.extend_from_slice(&chunk);
    }
    if !current(session, key, stopped) {
        return Err(GraphContentError::Stopped);
    }
    let raw = serde_json::from_slice(&bytes).map_err(|_| GraphContentError::InvalidResponse)?;
    metadata_download_target(&raw, file)
}

fn single_header(
    headers: &HeaderMap,
    key: reqwest::header::HeaderName,
) -> Result<Option<&str>, GraphContentError> {
    let values = headers.get_all(key);
    let mut iter = values.iter();
    let value = iter
        .next()
        .map(|v| v.to_str().map_err(|_| GraphContentError::InvalidResponse))
        .transpose()?;
    if iter.next().is_some() {
        return Err(GraphContentError::InvalidResponse);
    }
    Ok(value)
}

fn validate_headers(headers: &HeaderMap, expected: u64) -> Result<(), GraphContentError> {
    if headers.contains_key(CONTENT_RANGE) {
        return Err(GraphContentError::InvalidResponse);
    }
    if single_header(headers, CONTENT_ENCODING)?
        .is_some_and(|v| !v.eq_ignore_ascii_case("identity"))
    {
        return Err(GraphContentError::InvalidResponse);
    }
    if let Some(length) = single_header(headers, CONTENT_LENGTH)? {
        if length.is_empty()
            || !length.bytes().all(|b| b.is_ascii_digit())
            || length.parse::<u64>().ok() != Some(expected)
        {
            return Err(GraphContentError::InvalidResponse);
        }
    }
    Ok(())
}

/// Opaque response stream. Dropping it stops observation, not an operation on
/// the server. No Debug/serialization, no Location or response body retained
/// beyond the unread stream. A failed, stale or cancelled read poisons it.
pub struct GraphContentRead {
    response: Option<reqwest::Response>,
    session_key: (u64, u64),
    remaining: u64,
    finished: bool,
}

impl GraphContentRead {
    /// A successful chunk is bounded and counted against the original size.
    /// Only verified EOF yields Ok(None). Any failure destroys the stream,
    /// never allowing an error to masquerade as EOF or restart a request.
    /// Caller must keep staging unpublished until verified EOF and fresh
    /// post-read metadata checks; this is not proof of atomic content version.
    pub async fn read_next(
        &mut self,
        session: &Session,
        stopped: &AtomicBool,
    ) -> Result<Option<Vec<u8>>, GraphContentError> {
        if !current(session, self.session_key, stopped) {
            self.response.take();
            self.finished = false;
            return Err(GraphContentError::Stopped);
        }
        if self.finished {
            return Ok(None);
        }
        let mut response = self.response.take().ok_or(GraphContentError::Unavailable)?;
        let chunk = response
            .chunk()
            .await
            .map_err(|_| GraphContentError::Unavailable)?;
        if !current(session, self.session_key, stopped) {
            return Err(GraphContentError::Stopped);
        }
        match chunk {
            Some(bytes) => {
                if bytes.is_empty()
                    || bytes.len() > MAX_CHUNK_BYTES
                    || bytes.len() as u64 > self.remaining
                {
                    return Err(GraphContentError::InvalidResponse);
                }
                self.remaining -= bytes.len() as u64;
                self.response = Some(response);
                Ok(Some(bytes.to_vec()))
            }
            None if self.remaining == 0 => {
                self.finished = true;
                Ok(None)
            }
            None => Err(GraphContentError::InvalidResponse),
        }
    }
}

pub(crate) async fn open(
    client: reqwest::Client,
    session: &Session,
    key: (u64, u64),
    drive: &str,
    item: &str,
    expected: u64,
    token: &str,
    stopped: &AtomicBool,
) -> Result<GraphContentRead, GraphContentError> {
    if !path_id(drive) || !path_id(item) {
        return Err(GraphContentError::InvalidRequest);
    }
    open_to(
        client,
        session,
        key,
        &content_url(drive, item),
        expected,
        token,
        stopped,
    )
    .await
}

enum ContentResponse {
    Ready(GraphContentRead),
    MetadataRequired,
}

async fn open_response(
    client: &reqwest::Client,
    session: &Session,
    key: (u64, u64),
    url: &str,
    expected: u64,
    token: Option<&str>,
    stopped: &AtomicBool,
) -> Result<ContentResponse, GraphContentError> {
    if !current(session, key, stopped) {
        return Err(GraphContentError::Stopped);
    }
    if expected > MAX_CONTENT_BYTES {
        return Err(GraphContentError::InvalidRequest);
    }
    let mut request = client
        .get(url)
        .header(ACCEPT, "application/octet-stream")
        .header(ACCEPT_ENCODING, "identity")
        .header(CACHE_CONTROL, "no-store");
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|_| GraphContentError::Unavailable)?;
    if !current(session, key, stopped) {
        return Err(GraphContentError::Stopped);
    }
    let status = response.status();
    if status.as_u16() == 302 && token.is_some() {
        // Ignore Location completely. Only the authenticated fixed Graph
        // endpoint can ask for a separate fresh metadata observation.
        return Ok(ContentResponse::MetadataRequired);
    }
    if status.is_redirection() {
        return Err(GraphContentError::RedirectUnsupported);
    }
    if status.as_u16() != 200 {
        return Err(GraphContentError::InvalidResponse);
    }
    validate_headers(response.headers(), expected)?;
    Ok(ContentResponse::Ready(GraphContentRead {
        response: Some(response),
        session_key: key,
        remaining: expected,
        finished: false,
    }))
}

async fn open_to(
    client: reqwest::Client,
    session: &Session,
    key: (u64, u64),
    url: &str,
    expected: u64,
    token: &str,
    stopped: &AtomicBool,
) -> Result<GraphContentRead, GraphContentError> {
    match open_response(&client, session, key, url, expected, Some(token), stopped).await? {
        ContentResponse::Ready(stream) => Ok(stream),
        ContentResponse::MetadataRequired => Err(GraphContentError::RedirectUnsupported),
    }
}

pub(crate) async fn open_verified(
    client: reqwest::Client,
    session: &Session,
    key: (u64, u64),
    file: &VerifiedLibraryFile<'_>,
    token: &str,
    stopped: &AtomicBool,
) -> Result<GraphContentRead, GraphContentError> {
    if !file.valid() {
        return Err(GraphContentError::InvalidRequest);
    }
    let content = content_url(file.drive, file.item);
    let metadata = item_url(file.drive, file.item);
    open_verified_from(
        client,
        session,
        key,
        file,
        token,
        stopped,
        &content,
        &metadata,
        |url| url,
    )
    .await
}

async fn open_verified_from(
    client: reqwest::Client,
    session: &Session,
    key: (u64, u64),
    file: &VerifiedLibraryFile<'_>,
    token: &str,
    stopped: &AtomicBool,
    content: &str,
    metadata: &str,
    target_for_request: impl FnOnce(url::Url) -> url::Url,
) -> Result<GraphContentRead, GraphContentError> {
    match open_response(
        &client,
        session,
        key,
        content,
        file.size,
        Some(token),
        stopped,
    )
    .await?
    {
        ContentResponse::Ready(stream) => Ok(stream),
        ContentResponse::MetadataRequired => {
            let target =
                read_metadata(&client, session, key, metadata, file, token, stopped).await?;
            let target = target_for_request(target);
            // Fresh verified same-origin SharePoint URL, never Graph's Location.
            // Separate client/request: absolutely no Authorization header.
            let anonymous = self::client().ok_or(GraphContentError::Unavailable)?;
            match open_response(
                &anonymous,
                session,
                key,
                target.as_str(),
                file.size,
                None,
                stopped,
            )
            .await?
            {
                ContentResponse::Ready(stream) => Ok(stream),
                ContentResponse::MetadataRequired => Err(GraphContentError::RedirectUnsupported),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SessionConfig, test_tab::ScriptedTab};
    use reqwest::header::HeaderValue;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn session() -> Session {
        Session::with_transport(ScriptedTab::answering(vec![]), SessionConfig::default())
            .await
            .unwrap()
    }

    async fn fixture(response: String) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut buf = [0; 4096];
            loop {
                let read = stream.read(&mut buf).await.unwrap();
                assert!(read > 0);
                request.extend_from_slice(&buf[..read]);
                if request.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
            assert!(
                tokio::time::timeout(Duration::from_millis(150), listener.accept())
                    .await
                    .is_err()
            );
            String::from_utf8(request).unwrap()
        });
        (format!("http://{addr}/test"), task)
    }

    /// Answers with `chunks` single bytes, one every `gap`, then keeps quiet with the line open.
    async fn dripping(chunks: usize, gap: Duration, expected: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0; 4096];
            let _ = stream.read(&mut buf).await.unwrap();
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {expected}\r\n\r\n");
            stream.write_all(head.as_bytes()).await.unwrap();
            for _ in 0..chunks {
                tokio::time::sleep(gap).await;
                stream.write_all(b"a").await.unwrap();
            }
            std::future::pending::<()>().await;
        });
        format!("http://{addr}/test")
    }

    #[tokio::test]
    async fn a_slow_download_goes_on_and_a_stuck_one_ends() {
        const STALLED: Duration = Duration::from_millis(1000);
        let session = session().await;
        let stopped = AtomicBool::new(false);
        let read = async |url: String| {
            let mut stream = open_to(
                client_with(STALLED).unwrap(),
                &session,
                session.cache_key(),
                &url,
                8,
                "synthetic-token",
                &stopped,
            )
            .await?;
            read_all(&mut stream, &session, &stopped).await
        };
        let started = std::time::Instant::now();
        let slow = dripping(8, Duration::from_millis(200), 8).await;
        assert_eq!(read(slow).await.unwrap(), b"aaaaaaaa");
        assert!(started.elapsed() > STALLED);

        let stuck = dripping(2, Duration::ZERO, 8).await;
        assert!(matches!(
            read(stuck).await,
            Err(GraphContentError::Unavailable)
        ));
    }

    async fn open_fixture(
        session: &Session,
        url: &str,
        expected: u64,
        stopped: &AtomicBool,
    ) -> Result<GraphContentRead, GraphContentError> {
        open_to(
            client().unwrap(),
            session,
            session.cache_key(),
            url,
            expected,
            "synthetic-token",
            stopped,
        )
        .await
    }

    async fn read_all(
        stream: &mut GraphContentRead,
        session: &Session,
        stopped: &AtomicBool,
    ) -> Result<Vec<u8>, GraphContentError> {
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.read_next(session, stopped).await? {
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    #[test]
    fn strict_content_path_and_headers_are_narrow() {
        assert_eq!(
            content_url("b!drive", "item"),
            format!("{GRAPH}/v1.0/drives/b!drive/items/item/content")
        );
        for bad in ["", "../item", "a/b", "a%2fb", "a?x", "a#x", "a\\b"] {
            assert!(!path_id(bad));
        }
        let mut headers = HeaderMap::new();
        assert_eq!(validate_headers(&headers, 3), Ok(()));
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("3"));
        assert_eq!(validate_headers(&headers, 3), Ok(()));
        headers.append(CONTENT_LENGTH, HeaderValue::from_static("3"));
        assert_eq!(
            validate_headers(&headers, 3),
            Err(GraphContentError::InvalidResponse)
        );
        for value in ["+3", "3,3", "2", "4", "x"] {
            headers.insert(CONTENT_LENGTH, HeaderValue::from_str(value).unwrap());
            assert_eq!(
                validate_headers(&headers, 3),
                Err(GraphContentError::InvalidResponse)
            );
        }
        headers.remove(CONTENT_LENGTH);
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        assert_eq!(
            validate_headers(&headers, 3),
            Err(GraphContentError::InvalidResponse)
        );
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("identity"));
        assert_eq!(validate_headers(&headers, 3), Ok(()));
        headers.append(CONTENT_ENCODING, HeaderValue::from_static("identity"));
        assert_eq!(
            validate_headers(&headers, 3),
            Err(GraphContentError::InvalidResponse)
        );
        headers.remove(CONTENT_ENCODING);
        headers.insert(CONTENT_RANGE, HeaderValue::from_static("bytes 0-2/3"));
        assert_eq!(
            validate_headers(&headers, 3),
            Err(GraphContentError::InvalidResponse)
        );
    }

    #[tokio::test]
    async fn strict_content_direct_200_and_empty_verified_eof() {
        let session = session().await;
        let stopped = AtomicBool::new(false);
        for body in ["abc", ""] {
            let (url, request) = fixture(format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ))
            .await;
            let mut stream = open_fixture(&session, &url, body.len() as u64, &stopped)
                .await
                .unwrap();
            assert_eq!(
                read_all(&mut stream, &session, &stopped).await.unwrap(),
                body.as_bytes()
            );
            assert_eq!(stream.read_next(&session, &stopped).await, Ok(None));
            let sent = request.await.unwrap().to_ascii_lowercase();
            assert!(sent.starts_with("get /test "));
            assert!(sent.contains("authorization: bearer synthetic-token"));
            assert!(sent.contains("accept-encoding: identity"));
            assert!(
                !sent.contains("cookie:") && !sent.contains("referer:") && !sent.contains("range:")
            );
        }
    }

    #[tokio::test]
    async fn strict_content_redirect_and_error_are_not_followed() {
        let session = session().await;
        let stopped = AtomicBool::new(false);
        for (status, error) in [
            ("302 Found", GraphContentError::RedirectUnsupported),
            (
                "307 Temporary Redirect",
                GraphContentError::RedirectUnsupported,
            ),
            ("206 Partial Content", GraphContentError::InvalidResponse),
            ("401 Unauthorized", GraphContentError::InvalidResponse),
            ("429 Too Many Requests", GraphContentError::InvalidResponse),
            (
                "500 Internal Server Error",
                GraphContentError::InvalidResponse,
            ),
        ] {
            let (url, request) = fixture(format!("HTTP/1.1 {status}\r\nLocation: /other\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc")).await;
            assert!(
                matches!(open_fixture(&session, &url, 3, &stopped).await, Err(e) if e == error)
            );
            assert!(request.await.unwrap().starts_with("GET "));
        }
    }

    #[tokio::test]
    async fn strict_content_short_or_extra_chunked_body_poisoned() {
        let session = session().await;
        let stopped = AtomicBool::new(false);
        for body in ["2\r\nab\r\n0\r\n\r\n", "4\r\nabcd\r\n0\r\n\r\n"] {
            let (url, request) = fixture(format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{body}"
            ))
            .await;
            let mut stream = open_fixture(&session, &url, 3, &stopped).await.unwrap();
            assert_eq!(
                read_all(&mut stream, &session, &stopped).await,
                Err(GraphContentError::InvalidResponse)
            );
            assert_eq!(
                stream.read_next(&session, &stopped).await,
                Err(GraphContentError::Unavailable)
            );
            request.await.unwrap();
        }
    }

    #[tokio::test]
    async fn strict_content_chunked_exact_and_truncated_declared_body() {
        let session = session().await;
        let stopped = AtomicBool::new(false);
        let (url, request) = fixture("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n1\r\na\r\n2\r\nbc\r\n0\r\n\r\n".into()).await;
        let mut stream = open_fixture(&session, &url, 3, &stopped).await.unwrap();
        assert_eq!(
            read_all(&mut stream, &session, &stopped).await.unwrap(),
            b"abc"
        );
        request.await.unwrap();
        let (url, request) =
            fixture("HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nab".into())
                .await;
        let mut stream = open_fixture(&session, &url, 3, &stopped).await.unwrap();
        assert!(read_all(&mut stream, &session, &stopped).await.is_err());
        assert_eq!(
            stream.read_next(&session, &stopped).await,
            Err(GraphContentError::Unavailable)
        );
        request.await.unwrap();
    }

    #[tokio::test]
    async fn strict_content_stale_or_cancelled_stream_never_yields_bytes() {
        let session = session().await;
        let stopped = AtomicBool::new(false);
        let response =
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc".to_owned();
        let (url, request) = fixture(response.clone()).await;
        let mut stream = open_fixture(&session, &url, 3, &stopped).await.unwrap();
        let another = session.in_tenant("other");
        assert_eq!(
            stream.read_next(&another, &stopped).await,
            Err(GraphContentError::Stopped)
        );
        assert_eq!(
            stream.read_next(&session, &stopped).await,
            Err(GraphContentError::Unavailable)
        );
        request.await.unwrap();
        let (url, request) = fixture(response).await;
        let mut stream = open_fixture(&session, &url, 3, &stopped).await.unwrap();
        stopped.store(true, Ordering::Release);
        assert_eq!(
            stream.read_next(&session, &stopped).await,
            Err(GraphContentError::Stopped)
        );
        stopped.store(false, Ordering::Release);
        assert_eq!(
            stream.read_next(&session, &stopped).await,
            Err(GraphContentError::Unavailable)
        );
        request.await.unwrap();
    }
    fn expected_file() -> VerifiedLibraryFile<'static> {
        VerifiedLibraryFile {
            drive: "drive",
            parent: "parent",
            item: "item",
            name: "example.txt",
            e_tag: "\"v1\"",
            size: 3,
        }
    }

    fn exact_metadata() -> Value {
        serde_json::json!({
            "id": "item", "name": "example.txt", "size": 3, "eTag": "\"v1\"",
            "file": {}, "parentReference": {"driveId":"drive", "id":"parent"},
            "webUrl": "https://contoso.sharepoint.com/sites/demo/Shared%20Documents/example.txt",
            "@microsoft.graph.downloadUrl": "https://contoso.sharepoint.com/sites/demo/_layouts/15/download.aspx?UniqueId=opaque&tempauth=synthetic-secret"
        })
    }

    #[test]
    fn strict_content_fresh_metadata_requires_exact_ordinary_file() {
        let expected = expected_file();
        let raw = exact_metadata();
        assert!(metadata_download_target(&raw, &expected).is_ok());
        for (field, value) in [
            ("id", serde_json::json!("another")),
            ("name", serde_json::json!("changed")),
            ("size", serde_json::json!(4)),
            ("eTag", serde_json::json!("\"v2\"")),
            ("file", serde_json::json!(null)),
            ("folder", serde_json::json!({})),
            ("remoteItem", serde_json::json!({})),
            ("root", serde_json::json!({})),
            ("deleted", serde_json::json!({})),
            ("package", serde_json::json!({})),
            (
                "parentReference",
                serde_json::json!({"driveId":"other", "id":"parent"}),
            ),
            (
                "parentReference",
                serde_json::json!({"driveId":"drive", "id":"other"}),
            ),
            ("@microsoft.graph.downloadUrl", serde_json::json!(null)),
            (
                "@microsoft.graph.downloadUrl",
                serde_json::json!(
                    "https://other.sharepoint.com/_layouts/15/download.aspx?secret=test"
                ),
            ),
        ] {
            let mut changed = raw.clone();
            changed[field] = value;
            let error = metadata_download_target(&changed, &expected).unwrap_err();
            assert!(!format!("{error:?}").contains("synthetic-secret"));
        }
    }

    #[tokio::test]
    async fn strict_content_302_uses_only_fresh_metadata_and_anonymous_body() {
        let session = session().await;
        let stopped = AtomicBool::new(false);
        let expected = expected_file();
        let raw = exact_metadata().to_string();
        let (direct, direct_request) = fixture("HTTP/1.1 302 Found\r\nLocation: https://attacker.invalid/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()).await;
        let (metadata, metadata_request) = fixture(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",raw.len())).await;
        let (body, body_request) =
            fixture("HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc".into())
                .await;
        let mut stream = open_verified_from(
            client().unwrap(),
            &session,
            session.cache_key(),
            &expected,
            "synthetic-token",
            &stopped,
            &direct,
            &metadata,
            |target| {
                assert!(target.as_str().contains("tempauth=synthetic-secret"));
                url::Url::parse(&body).unwrap()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            read_all(&mut stream, &session, &stopped).await.unwrap(),
            b"abc"
        );
        for sent in [
            direct_request.await.unwrap(),
            metadata_request.await.unwrap(),
        ] {
            assert!(
                sent.to_ascii_lowercase()
                    .contains("authorization: bearer synthetic-token")
            );
        }
        let sent = body_request.await.unwrap().to_ascii_lowercase();
        assert!(sent.starts_with("get /test "));
        assert!(sent.contains("accept-encoding: identity"));
        assert!(
            !sent.contains("authorization:")
                && !sent.contains("cookie:")
                && !sent.contains("referer:")
        );
    }

    #[tokio::test]
    async fn strict_content_direct_success_never_resolves_metadata() {
        let session = session().await;
        let stopped = AtomicBool::new(false);
        let (direct, sent) =
            fixture("HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc".into())
                .await;
        let mut stream = open_verified_from(
            client().unwrap(),
            &session,
            session.cache_key(),
            &expected_file(),
            "synthetic-token",
            &stopped,
            &direct,
            "not-a-url",
            |_| panic!("no fallback on 200"),
        )
        .await
        .unwrap();
        assert_eq!(
            read_all(&mut stream, &session, &stopped).await.unwrap(),
            b"abc"
        );
        sent.await.unwrap();
    }

    #[tokio::test]
    async fn strict_content_changed_metadata_never_downloads_and_anonymous_redirect_refused() {
        let session = session().await;
        let stopped = AtomicBool::new(false);
        let mut changed = exact_metadata();
        changed["eTag"] = serde_json::json!("\"changed\"");
        let text = changed.to_string();
        let (direct, sent) = fixture("HTTP/1.1 302 Found\r\nLocation: /wrong\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()).await;
        let (metadata, meta_sent) = fixture(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
            text.len()
        ))
        .await;
        assert!(matches!(
            open_verified_from(
                client().unwrap(),
                &session,
                session.cache_key(),
                &expected_file(),
                "synthetic-token",
                &stopped,
                &direct,
                &metadata,
                |_| panic!("changed item cannot download")
            )
            .await,
            Err(GraphContentError::InvalidResponse)
        ));
        sent.await.unwrap();
        meta_sent.await.unwrap();
        let (url, sent) = fixture("HTTP/1.1 302 Found\r\nLocation: /wrong\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()).await;
        assert!(matches!(
            open_response(
                &client().unwrap(),
                &session,
                session.cache_key(),
                &url,
                3,
                None,
                &stopped
            )
            .await,
            Err(GraphContentError::RedirectUnsupported)
        ));
        assert!(
            !sent
                .await
                .unwrap()
                .to_ascii_lowercase()
                .contains("authorization:")
        );
    }
    #[tokio::test]
    async fn strict_content_cancel_after_metadata_stops_before_anonymous_request() {
        let session = session().await;
        let stopped = AtomicBool::new(false);
        let raw = exact_metadata().to_string();
        let (direct, direct_sent) = fixture("HTTP/1.1 302 Found\r\nLocation: /wrong\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()).await;
        let (metadata, meta_sent) = fixture(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{raw}",
            raw.len()
        ))
        .await;
        assert!(matches!(
            open_verified_from(
                client().unwrap(),
                &session,
                session.cache_key(),
                &expected_file(),
                "synthetic-token",
                &stopped,
                &direct,
                &metadata,
                |_| {
                    stopped.store(true, Ordering::Release);
                    url::Url::parse("http://127.0.0.1:9/no-request").unwrap()
                }
            )
            .await,
            Err(GraphContentError::Stopped)
        ));
        direct_sent.await.unwrap();
        meta_sent.await.unwrap();
    }
}
