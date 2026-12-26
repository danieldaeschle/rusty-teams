//! Strict, native-only direct Graph content reader. This intentionally does
//! not follow legacy redirects or extract temporary authentication URLs.
//! Microsoft documents direct content responses in the new Graph URL mode;
//! a tenant still returning a redirect is unsupported by this primitive.
//! No caller is activated here; existing single/bulk downloads are unchanged.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::{Session, scope::GRAPH};
use reqwest::header::{
    ACCEPT, ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE,
    HeaderMap,
};

pub(crate) const MAX_CONTENT_BYTES: u64 = 10 * 1024 * 1024 * 1024;
const MAX_CHUNK_BYTES: usize = 1024 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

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
    crate::native::ensure_crypto_provider();
    reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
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

fn content_url(drive: &str, item: &str) -> String {
    format!("{GRAPH}/v1.0/drives/{drive}/items/{item}/content")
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

async fn open_to(
    client: reqwest::Client,
    session: &Session,
    key: (u64, u64),
    url: &str,
    expected: u64,
    token: &str,
    stopped: &AtomicBool,
) -> Result<GraphContentRead, GraphContentError> {
    if !current(session, key, stopped) {
        return Err(GraphContentError::Stopped);
    }
    if expected > MAX_CONTENT_BYTES {
        return Err(GraphContentError::InvalidRequest);
    }
    let response = client
        .get(url)
        .bearer_auth(token)
        .header(ACCEPT, "application/octet-stream")
        .header(ACCEPT_ENCODING, "identity")
        .header(CACHE_CONTROL, "no-store")
        .send()
        .await
        .map_err(|_| GraphContentError::Unavailable)?;
    if !current(session, key, stopped) {
        return Err(GraphContentError::Stopped);
    }
    let status = response.status();
    if status.is_redirection() {
        // Never read or forward a Location, and never retry in legacy mode.
        return Err(GraphContentError::RedirectUnsupported);
    }
    if status.as_u16() != 200 {
        return Err(GraphContentError::InvalidResponse);
    }
    validate_headers(response.headers(), expected)?;
    Ok(GraphContentRead {
        response: Some(response),
        session_key: key,
        remaining: expected,
        finished: false,
    })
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
}
