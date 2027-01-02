//! The way through a company proxy, for connections that `reqwest` does not make.

use std::io;
use std::time::Duration;

use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::proxy::{SocksV5, Tunnel};
pub use hyper_util::client::proxy::matcher::{Intercept, Matcher};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::http::Uri;
use tower_service::Service;

/// Short enough that a direct connection still gets its turn within the connect budget of the
/// live connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

/// The proxy that the environment or the system names for this host, as `reqwest` picks it.
/// Read anew each time: a VPN changes it while the app runs.
pub fn proxy_for(host: &str) -> Option<Intercept> {
    Matcher::from_system().intercept(&destination(host).ok()?)
}

fn destination(host: &str) -> io::Result<Uri> {
    let uri = format!("https://{host}:443").parse();
    uri.map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

/// The errors never name the proxy: its address can hold a password.
fn failed(step: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("proxy: {step}"))
}

/// Whether [`connect_through`] knows this kind of proxy.
pub fn is_supported(proxy: &Intercept) -> bool {
    matches!(
        proxy.uri().scheme_str(),
        Some("http" | "socks5" | "socks5h")
    )
}

pub async fn connect_through(proxy: &Intercept, host: &str) -> io::Result<TcpStream> {
    tokio::time::timeout(CONNECT_TIMEOUT, connect(proxy, host))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "proxy: timed out"))?
}

async fn connect(proxy: &Intercept, host: &str) -> io::Result<TcpStream> {
    let destination = destination(host)?;
    let address = proxy.uri().clone();
    let connector = HttpConnector::new();
    let connected = match address.scheme_str() {
        Some("http") => {
            let mut tunnel = Tunnel::new(address, connector);
            if let Some(login) = proxy.basic_auth() {
                tunnel = tunnel.with_auth(login.clone());
            }
            std::future::poll_fn(|cx| tunnel.poll_ready(cx))
                .await
                .map_err(failed)?;
            tunnel.call(destination).await.map_err(failed)?
        }
        Some("socks5" | "socks5h") => {
            let mut connector = connector;
            connector.enforce_http(false);
            let mut tunnel = SocksV5::new(address, connector);
            if let Some((user, password)) = proxy.raw_auth() {
                tunnel = tunnel.with_auth(user.to_owned(), password.to_owned());
            }
            std::future::poll_fn(|cx| tunnel.poll_ready(cx))
                .await
                .map_err(failed)?;
            tunnel.call(destination).await.map_err(failed)?
        }
        _ => return Err(failed("this kind of proxy is not supported")),
    };
    Ok(connected.into_inner())
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    const HOST: &str = "go.trouter.example";

    /// A proxy that answers one request, and the request it got.
    async fn proxy(answer: &'static str) -> (u16, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                request.push(stream.read_u8().await.unwrap());
            }
            stream.write_all(answer.as_bytes()).await.unwrap();
            if let Ok(byte) = stream.read_u8().await {
                stream.write_u8(byte).await.unwrap();
            }
            String::from_utf8(request).unwrap()
        });
        (port, served)
    }

    fn matched(address: String) -> Intercept {
        let matcher = Matcher::builder().https(address).build();
        matcher.intercept(&destination(HOST).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn the_connection_goes_through_the_proxy_with_its_login() {
        let (port, served) = proxy("HTTP/1.1 200 Connection established\r\n\r\n").await;
        let proxy = matched(format!("http://ada:secret@127.0.0.1:{port}"));
        let mut stream = connect_through(&proxy, HOST).await.unwrap();
        stream.write_u8(b'x').await.unwrap();
        assert_eq!(stream.read_u8().await.unwrap(), b'x');
        let request = served.await.unwrap().to_ascii_lowercase();
        assert!(
            request.starts_with("connect go.trouter.example:443 http/1.1\r\n"),
            "{request}"
        );
        assert!(request.contains("proxy-authorization: basic "), "{request}");
    }

    #[tokio::test]
    async fn a_refusal_is_told_without_the_password() {
        let (port, _served) = proxy("HTTP/1.1 407 Proxy Authentication Required\r\n\r\n").await;
        let proxy = matched(format!("http://ada:secret@127.0.0.1:{port}"));
        let error = connect_through(&proxy, HOST).await.unwrap_err().to_string();
        assert!(error.starts_with("proxy: "), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }

    #[test]
    fn a_proxy_that_wants_tls_itself_is_not_supported() {
        assert!(is_supported(&matched("http://proxy.example:8080".into())));
        assert!(is_supported(&matched("socks5://proxy.example:1080".into())));
        assert!(!is_supported(&matched("https://proxy.example:443".into())));
    }

    #[test]
    fn a_host_on_the_exception_list_needs_no_proxy() {
        let matcher = Matcher::builder()
            .https("http://proxy.example:8080")
            .no("trouter.example")
            .build();
        assert!(matcher.intercept(&destination(HOST).unwrap()).is_none());
    }
}
