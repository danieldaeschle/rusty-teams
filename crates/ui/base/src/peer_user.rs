//! Tells whether a loopback connection comes from the user who runs the app. Every user of the
//! computer can connect to a loopback address.

use std::net::SocketAddr;

/// `peer` is the other end of a connection that `server` accepted. False when the system does not
/// say whose it is.
pub(crate) async fn is_same_user(peer: SocketAddr, server: SocketAddr) -> bool {
    tokio::task::spawn_blocking(move || owned_by_this_user(peer, server))
        .await
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn owned_by_this_user(peer: SocketAddr, server: SocketAddr) -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let user = unsafe { libc::geteuid() };
    // A browser may reach an IPv4 address through an IPv6 socket, which is in the second table.
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|table| std::fs::read_to_string(table).ok())
        .find_map(|table| owner(&table, peer, server))
        == Some(user)
}

/// The user in the row of the socket that is connected from `peer` to `server`.
#[cfg(target_os = "linux")]
fn owner(table: &str, peer: SocketAddr, server: SocketAddr) -> Option<u32> {
    const ESTABLISHED: &str = "01";
    let (peer, server) = (table_addresses(peer)?, table_addresses(server)?);
    table.lines().find_map(|line| {
        let mut fields = line.split_whitespace().skip(1);
        let (local, remote, state) = (fields.next()?, fields.next()?, fields.next()?);
        let wanted = (peer.iter().zip(&server)).any(|(from, to)| local == from && remote == to);
        if !wanted || state != ESTABLISHED {
            return None;
        }
        // Between them: queues, timer, retransmits.
        fields.nth(3)?.parse().ok()
    })
}

/// How the tables write an IPv4 address: of an IPv4 socket, and of an IPv6 one.
#[cfg(target_os = "linux")]
fn table_addresses(address: SocketAddr) -> Option<[String; 2]> {
    let SocketAddr::V4(address) = address else {
        return None;
    };
    let word = |bytes: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(bytes));
    let end = format!("{}:{:04X}", word(address.ip().octets()), address.port());
    let mapped = format!("{:016}{}{end}", 0, word([0, 0, 0xFF, 0xFF]));
    Some([end, mapped])
}

/// Without root, lsof lists only the sockets of its own user. `-u` keeps that true for root.
#[cfg(target_os = "macos")]
fn owned_by_this_user(peer: SocketAddr, server: SocketAddr) -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let user = unsafe { libc::geteuid() };
    let listed = std::process::Command::new("/usr/sbin/lsof")
        .args(["-nP", "-a", "-u", &user.to_string(), "-Fn"])
        .arg(format!("-iTCP:{}", peer.port()))
        .output();
    let wanted = format!("n{peer}->{server}");
    listed.is_ok_and(|listed| {
        String::from_utf8_lossy(&listed.stdout)
            .lines()
            .any(|line| line == wanted)
    })
}

/// Other users cannot read the command line of a process on Windows, so they never learn the
/// address.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn owned_by_this_user(_peer: SocketAddr, _server: SocketAddr) -> bool {
    true
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use std::net::{Ipv4Addr, TcpListener, TcpStream};

    use super::*;

    #[tokio::test]
    async fn an_own_connection_is_recognised() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server = listener.local_addr().unwrap();
        let _client = TcpStream::connect(server).unwrap();
        let (_accepted, peer) = listener.accept().unwrap();
        assert!(is_same_user(peer, server).await);
        let nobody = SocketAddr::from((Ipv4Addr::LOCALHOST, 1));
        assert!(!is_same_user(nobody, server).await);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_own_connection_through_an_ipv6_socket_is_recognised() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server = listener.local_addr().unwrap();
        let mapped = (Ipv4Addr::LOCALHOST.to_ipv6_mapped(), server.port());
        let _client = TcpStream::connect(mapped).unwrap();
        let (_accepted, peer) = listener.accept().unwrap();
        assert!(is_same_user(peer, server).await);
    }

    #[cfg(all(target_os = "linux", target_endian = "little"))]
    #[test]
    fn the_owner_is_the_one_of_the_connecting_end() {
        let table = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: 0100007F:1F90 0100007F:C000 01 00000000:00000000 00:00000000 00000000  1000        0 11 1\n\
             1: 0100007F:C000 0100007F:1F90 01 00000000:00000000 00:00000000 00000000  1001        0 12 1\n\
             2: 0100007F:C001 0100007F:1F90 06 00000000:00000000 00:00000000 00000000  1000        0 0 1\n";
        let at = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        assert_eq!(owner(table, at(0xC000), at(0x1F90)), Some(1001));
        assert_eq!(owner(table, at(0xC001), at(0x1F90)), None);
        assert_eq!(owner(table, at(0xC002), at(0x1F90)), None);
    }
}
