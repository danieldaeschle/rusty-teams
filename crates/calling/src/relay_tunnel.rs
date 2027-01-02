//! The way to the relay through a company proxy. WebRTC knows no proxy, so it connects to this
//! computer, and each connection goes on through the proxy (#2447).

use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;

use chatsvc::realtime::proxy::{Intercept, connect_through, is_supported, proxy_for};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

/// WebRTC opens one connection for each network card and peer. Any program on this computer can
/// connect too, but gets no further than the relay.
const MAX_CONNECTIONS: usize = 128;
/// Without a pause, a lack of file descriptors would keep the loop busy.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// Open until it is dropped, together with the connections through it.
#[derive(Debug)]
pub struct RelayTunnel {
    port: u16,
    accepting: JoinHandle<()>,
}

impl RelayTunnel {
    /// `None` when the system names no proxy for this relay, or one that cannot be used.
    pub async fn open(relay_host: &str) -> Option<RelayTunnel> {
        if !is_supported(&proxy_for(relay_host)?) {
            log::warn!("calls: this kind of proxy cannot carry a call");
            return None;
        }
        RelayTunnel::through(proxy_for, relay_host)
            .await
            .inspect_err(|error| {
                log::warn!("calls: no way to the relay through the proxy: {error}")
            })
            .ok()
    }

    /// `proxy` is asked anew for each connection: a VPN changes the proxy during a call.
    async fn through(
        proxy: impl Fn(&str) -> Option<Intercept> + Send + 'static,
        relay_host: &str,
    ) -> io::Result<RelayTunnel> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let port = listener.local_addr()?.port();
        let accepting = tokio::spawn(accept(listener, proxy, relay_host.to_owned()));
        Ok(RelayTunnel { port, accepting })
    }

    pub fn url(&self) -> String {
        format!("turn:{}:{}?transport=tcp", Ipv4Addr::LOCALHOST, self.port)
    }
}

impl Drop for RelayTunnel {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

async fn accept(
    listener: TcpListener,
    proxy: impl Fn(&str) -> Option<Intercept>,
    relay_host: String,
) {
    // Dropped with this task, which ends the connections too.
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                // Going on matters: the end of this task would end the running call.
                let local = match accepted {
                    Ok((local, _)) => local,
                    Err(error) => {
                        log::warn!("calls: relay through the proxy: {error}");
                        tokio::time::sleep(ACCEPT_RETRY).await;
                        continue;
                    }
                };
                let (proxy, relay_host) = (proxy(&relay_host), relay_host.clone());
                connections.spawn(async move {
                    if let Err(error) = forward(local, proxy, &relay_host).await {
                        log::info!("calls: relay through the proxy: {error}");
                    }
                });
            }
            Some(_) = connections.join_next() => {}
        }
    }
}

async fn forward(
    mut local: TcpStream,
    proxy: Option<Intercept>,
    relay_host: &str,
) -> io::Result<()> {
    let proxy = proxy.ok_or_else(|| io::Error::other("the system names none any more"))?;
    let mut remote = connect_through(&proxy, relay_host).await?;
    // Sound goes out in small packets that must not wait for each other.
    local.set_nodelay(true)?;
    remote.set_nodelay(true)?;
    tokio::io::copy_bidirectional(&mut local, &mut remote).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chatsvc::realtime::proxy::Matcher;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    const RELAY: &str = "relay.example";

    fn proxy_at(port: u16) -> Intercept {
        let matcher = Matcher::builder()
            .https(format!("http://127.0.0.1:{port}"))
            .build();
        let relay = format!("https://{RELAY}:443").parse().unwrap();
        matcher.intercept(&relay).unwrap()
    }

    async fn proxy_and_tunnel() -> (TcpListener, RelayTunnel) {
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = proxy.local_addr().unwrap().port();
        let tunnel = RelayTunnel::through(move |_| Some(proxy_at(port)), RELAY).await;
        (proxy, tunnel.unwrap())
    }

    async fn assert_ends(connection: &mut TcpStream) {
        let limit = Duration::from_secs(5);
        let ended = tokio::time::timeout(limit, connection.read_u8()).await;
        assert!(ended.expect("the connection ends").is_err());
    }

    /// Takes one CONNECT, answers it, and hands over its first line and the connection.
    async fn answered(listener: &TcpListener, status: &str) -> (String, TcpStream) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        let answer = format!("HTTP/1.1 {status}\r\n\r\n");
        stream.write_all(answer.as_bytes()).await.unwrap();
        let request = String::from_utf8(request).unwrap();
        (request.lines().next().unwrap().to_owned(), stream)
    }

    #[tokio::test]
    async fn bytes_pass_both_ways_until_the_tunnel_is_dropped() {
        let (proxy, tunnel) = proxy_and_tunnel().await;
        let address = ("127.0.0.1", tunnel.port);
        let mut webrtc = TcpStream::connect(address).await.unwrap();
        let (request, mut relay) = answered(&proxy, "200 OK").await;
        assert_eq!(request, "CONNECT relay.example:443 HTTP/1.1");
        webrtc.write_u8(1).await.unwrap();
        assert_eq!(relay.read_u8().await.unwrap(), 1);
        relay.write_u8(2).await.unwrap();
        assert_eq!(webrtc.read_u8().await.unwrap(), 2);

        drop(tunnel);
        assert_ends(&mut webrtc).await;
        assert!(TcpStream::connect(address).await.is_err());
    }

    #[tokio::test]
    async fn the_tunnel_outlives_a_connection_the_proxy_refuses() {
        let (proxy, tunnel) = proxy_and_tunnel().await;
        let address = ("127.0.0.1", tunnel.port);
        let mut refused = TcpStream::connect(address).await.unwrap();
        answered(&proxy, "403 Forbidden").await;
        assert_ends(&mut refused).await;

        let mut webrtc = TcpStream::connect(address).await.unwrap();
        let (_, mut relay) = answered(&proxy, "200 OK").await;
        webrtc.write_u8(1).await.unwrap();
        assert_eq!(relay.read_u8().await.unwrap(), 1);
    }

    /// WebRTC itself asks the relay for an address through the proxy.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn webrtc_reaches_the_relay_through_the_proxy() {
        use std::sync::Arc;

        use libwebrtc::peer_connection::OfferOptions;
        use libwebrtc::peer_connection_factory::RtcConfiguration;

        use crate::relay::{RelayCredentials, RelayGrant};

        const ALLOCATE_REQUEST: u16 = 3;

        let (proxy, tunnel) = proxy_and_tunnel().await;
        let grant = RelayGrant {
            credentials: RelayCredentials {
                realm: String::new(),
                username: "user".into(),
                password: "password".into(),
            },
            expires_in_seconds: 604_800,
            tunnel: Some(Arc::new(tunnel)),
        };
        let mut configuration = RtcConfiguration::default();
        // The direct addresses lead nowhere.
        configuration.ice_servers = vec![grant.ice_server("192.0.2.1")];
        configuration.unbound_ports = grant.needs_unbound_ports();
        let factory = crate::devices::shared_factory();
        let peer = factory.create_peer_connection(configuration).unwrap();
        let options = OfferOptions {
            offer_to_receive_audio: true,
            ..Default::default()
        };
        let offer = peer.create_offer(options).await.unwrap();
        peer.set_local_description(offer).await.unwrap();

        let limit = Duration::from_secs(10);
        let asked = tokio::time::timeout(limit, async {
            let (request, mut relay) = answered(&proxy, "200 OK").await;
            (request, relay.read_u16().await.unwrap())
        });
        let (request, message) = asked.await.expect("WebRTC uses the tunnel");
        peer.close();
        assert_eq!(request, "CONNECT relay.example:443 HTTP/1.1");
        assert_eq!(message, ALLOCATE_REQUEST);
    }
}
