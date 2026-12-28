//! Prints through the browser: GPUI has no printing, a browser has the dialog of the system.
//!
//! The page comes from a loopback address instead of a file. A browser in a sandbox cannot read
//! temporary files, and nothing private stays on the disk.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::{SecureRandom as _, SystemRandom};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinSet;

use crate::peer_user::is_same_user;
use crate::ui_locale::active_language;

/// Long enough for a browser that has to start first.
const LIFETIME: Duration = Duration::from_secs(120);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);
/// A browser needs one or two. More wait until one of these ends.
const MAX_CONNECTIONS: usize = 8;
const MAX_REQUEST: usize = 16 * 1024;
const STYLE: &str = "body{font:11pt/1.5 system-ui,sans-serif;color:#000;background:#fff;margin:2cm}\
h1{font-size:16pt;margin:0 0 1em;overflow-wrap:anywhere}\
dl{display:grid;grid-template-columns:max-content 1fr;gap:.5em 2em;margin:0}\
dt{font-weight:600}dd{margin:0;overflow-wrap:anywhere}\
@media print{body{margin:0}}";

pub struct PrintRow {
    pub label: String,
    /// One line each.
    pub values: Vec<String>,
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn document(title: &str, rows: &[PrintRow], language: &str, nonce: &str) -> String {
    let direction = if language.starts_with("ar") {
        "rtl"
    } else {
        "ltr"
    };
    let title = escape(title);
    let rows: String = rows
        .iter()
        .map(|row| {
            let values: Vec<String> = row.values.iter().map(|value| escape(value)).collect();
            format!(
                "<dt>{}</dt><dd>{}</dd>",
                escape(&row.label),
                values.join("<br>")
            )
        })
        .collect();
    format!(
        "<!doctype html><html lang=\"{}\" dir=\"{direction}\"><head><meta charset=\"utf-8\">\
         <title>{title}</title><style nonce=\"{nonce}\">{STYLE}</style></head>\
         <body><h1>{title}</h1><dl>{rows}</dl>\
         <script nonce=\"{nonce}\">addEventListener(\"load\",()=>print())</script></body></html>",
        escape(language)
    )
}

fn random_text() -> std::io::Result<String> {
    let mut bytes = [0_u8; 24];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| std::io::Error::other("no random numbers"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Offers the page once, for a short time, at an address nobody can guess, and says where.
///
/// Once and only to this user, because the address is an argument of the browser's command line,
/// which other users of the computer may see.
pub fn serve(title: &str, rows: &[PrintRow]) -> oneshot::Receiver<std::io::Result<String>> {
    let (title, language) = (title.to_owned(), active_language());
    let page = random_text().map(|nonce| (document(&title, rows, &language, &nonce), nonce));
    crate::runtime::spawn(async move {
        let (page, nonce) = page?;
        let path = format!("/{}", random_text()?);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let url = format!("http://{}{path}", listener.local_addr()?);
        let found = response("200 OK", &nonce, &page);
        tokio::spawn(tokio::time::timeout(
            LIFETIME,
            answer(listener, path, found),
        ));
        Ok(url)
    })
}

fn response(status: &str, nonce: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'nonce-{nonce}'; script-src 'nonce-{nonce}'; frame-ancestors 'none'\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Each connection has its own task: browsers open some that they never use. All of them end with
/// this future, so nothing gets the page after its lifetime.
async fn answer(listener: TcpListener, path: String, found: String) {
    let wanted = format!("GET {path} HTTP/");
    let found = Arc::new(Mutex::new(Some(found)));
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => match accepted {
                Ok((stream, peer)) => {
                    connections.spawn(answer_one(stream, peer, wanted.clone(), found.clone()));
                }
                // One failed connection says nothing about the next.
                Err(_) => tokio::time::sleep(ACCEPT_PAUSE).await,
            },
            Some(served) = connections.join_next() => {
                if served.unwrap_or(false) {
                    return;
                }
            }
        }
    }
}

/// Whether this connection got the page.
async fn answer_one(
    mut stream: TcpStream,
    peer: SocketAddr,
    wanted: String,
    found: Arc<Mutex<Option<String>>>,
) -> bool {
    let request = tokio::time::timeout(REQUEST_TIMEOUT, read_request(&mut stream)).await;
    let Ok(Ok(request)) = request else {
        return false;
    };
    let allowed = request.starts_with(wanted.as_bytes())
        && match stream.local_addr() {
            Ok(server) => is_same_user(peer, server).await,
            Err(_) => false,
        };
    let page = match allowed {
        true => found.lock().ok().and_then(|mut page| page.take()),
        false => None,
    };
    let served = page.is_some();
    let answer = page.unwrap_or_else(|| response("404 Not Found", "none", ""));
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
    served
}

async fn read_request(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut request = Vec::new();
    let mut part = [0_u8; 2048];
    while request.len() < MAX_REQUEST && !request.windows(4).any(|end| end == b"\r\n\r\n") {
        match stream.read(&mut part).await? {
            0 => break,
            read => request.extend_from_slice(&part[..read]),
        }
    }
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<PrintRow> {
        vec![PrintRow {
            label: "Location".into(),
            values: vec!["<img src=x>".into(), "Room & \"B\"".into()],
        }]
    }

    async fn get(url: &str) -> String {
        let (host, path) = url
            .strip_prefix("http://")
            .and_then(|rest| rest.split_once('/'))
            .unwrap();
        let mut stream = TcpStream::connect(host).await.unwrap();
        let request = format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        answer
    }

    #[test]
    fn typed_text_cannot_become_markup() {
        let page = document("</title><script>x", &rows(), "en", "n");
        assert!(page.contains("&lt;/title&gt;&lt;script&gt;x"));
        assert!(page.contains("&lt;img src=x&gt;<br>Room &amp; &quot;B&quot;"));
        assert_eq!(page.matches("<script").count(), 1);
        assert!(page.contains("dir=\"ltr\""));
        assert!(document("", &[], "ar", "n").contains("dir=\"rtl\""));
    }

    #[tokio::test]
    async fn the_page_is_only_at_its_own_address_and_only_once() {
        let url = serve("Sync", &rows()).await.unwrap().unwrap();
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(crate::open_link::is_openable_url(&url));
        let (host, _) = url.rsplit_once('/').unwrap();
        for wrong in [format!("{host}/"), format!("{url}x")] {
            let answer = get(&wrong).await;
            assert!(answer.starts_with("HTTP/1.1 404") && !answer.contains("Sync"));
        }
        let page = get(&url).await;
        assert!(page.starts_with("HTTP/1.1 200 OK"), "{page}");
        assert!(page.contains("<h1>Sync</h1>") && page.contains("no-store"));
        let address = host.strip_prefix("http://").unwrap();
        let closed = async {
            while TcpStream::connect(address).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(REQUEST_TIMEOUT, closed).await.unwrap();
    }

    #[tokio::test]
    async fn idle_connections_neither_block_the_page_nor_outlive_it() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut idle = Vec::new();
        for _ in 0..MAX_CONNECTIONS - 1 {
            idle.push(TcpStream::connect(address).await.unwrap());
        }
        let found = response("200 OK", "n", "page");
        let server = tokio::spawn(answer(listener, "/secret".into(), found));
        let page = get(&format!("http://{address}/secret")).await;
        assert!(page.ends_with("page"), "{page}");
        server.await.unwrap();
        for mut stream in idle {
            let mut rest = Vec::new();
            let closed = stream.read_to_end(&mut rest);
            let _ = tokio::time::timeout(Duration::from_secs(1), closed)
                .await
                .expect("closed");
            assert!(rest.is_empty());
        }
    }
}
