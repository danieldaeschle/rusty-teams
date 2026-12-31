//! Tells whether a loopback connection comes from the user who runs the app. Every user of the
//! computer can connect to a loopback address.

use std::net::SocketAddr;

#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
use std::net::IpAddr;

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

/// `insi_vflag` bits in Darwin `in_sockinfo` (`sys/proc_info.h`).
#[cfg(target_os = "macos")]
const INI_IPV4: u8 = 0x1;
#[cfg(target_os = "macos")]
const INI_IPV6: u8 = 0x2;

/// Whether a process owned by `user` holds a TCP connection from `peer` to `server`.
#[cfg(target_os = "macos")]
fn process_has_connection(pid: u32, user: u32, peer: SocketAddr, server: SocketAddr) -> bool {
    use libproc::bsd_info::BSDInfo;
    use libproc::file_info::{ListFDs, ProcFDType, pidfdinfo};
    use libproc::net_info::SocketFDInfo;
    use libproc::proc_pid::{listpidinfo, pidinfo};

    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    let Ok(info) = pidinfo::<BSDInfo>(pid, 0) else {
        return false;
    };
    if info.pbi_uid != user {
        return false;
    }
    let Ok(fds) = listpidinfo::<ListFDs>(pid, info.pbi_nfiles as usize) else {
        return false;
    };
    fds.iter().any(|fd| {
        matches!(ProcFDType::from(fd.proc_fdtype), ProcFDType::Socket)
            && pidfdinfo::<SocketFDInfo>(pid, fd.proc_fd)
                .is_ok_and(|socket| tcp_socket_matches(&socket, peer, server))
    })
}

/// Whether `socket` is an established TCP connection running from `peer` to `server`.
#[cfg(target_os = "macos")]
fn tcp_socket_matches(
    socket: &libproc::net_info::SocketFDInfo,
    peer: SocketAddr,
    server: SocketAddr,
) -> bool {
    use libproc::net_info::{SocketInfoKind, TcpSIState};

    if !matches!(
        SocketInfoKind::from(socket.psi.soi_kind),
        SocketInfoKind::Tcp
    ) {
        return false;
    }
    // SAFETY: `soi_kind` is TCP (checked above), so `soi_proto` holds a `pri_tcp`, and
    // `pidfdinfo` has fully initialized the struct.
    let tcp = unsafe { socket.psi.soi_proto.pri_tcp };
    if !matches!(TcpSIState::from(tcp.tcpsi_state), TcpSIState::Established) {
        return false;
    }
    let ini = tcp.tcpsi_ini;
    let (Some(local), Some(remote)) = (
        socket_addr(ini.insi_vflag, &ini.insi_laddr, ini.insi_lport),
        socket_addr(ini.insi_vflag, &ini.insi_faddr, ini.insi_fport),
    ) else {
        return false;
    };
    connection_matches(peer, server, local, remote)
}

/// A socket endpoint from a Darwin `in_sockinfo` address and network-order port.
#[cfg(target_os = "macos")]
fn socket_addr(
    vflag: u8,
    address: &libproc::net_info::InSIAddr,
    port: std::ffi::c_int,
) -> Option<SocketAddr> {
    use std::net::{Ipv4Addr, Ipv6Addr};

    let port = u16::from_be(port as u16);
    // SAFETY: `InSIAddr` is a union of the IPv4 form at offset 12 and the full IPv6 form; the
    // `vflag` bits select which form the kernel filled in, and both share the same buffer.
    let ip = if vflag & INI_IPV6 != 0 {
        IpAddr::V6(Ipv6Addr::from(unsafe { address.ina_6.s6_addr }))
    } else if vflag & INI_IPV4 != 0 {
        // `s_addr` is network byte order; its native bytes are the address octets.
        IpAddr::V4(Ipv4Addr::from(
            unsafe { address.ina_46.i46a_addr4.s_addr }.to_ne_bytes(),
        ))
    } else {
        return None;
    };
    Some(SocketAddr::new(ip, port))
}

/// Whether `local`/`remote` are the `peer`/`server` ends of a connection, treating an
/// IPv4-mapped IPv6 address as the IPv4 address it carries.
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
fn connection_matches(
    peer: SocketAddr,
    server: SocketAddr,
    local: SocketAddr,
    remote: SocketAddr,
) -> bool {
    let normalize = |address: SocketAddr| {
        let ip = match address.ip() {
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
            ip => ip,
        };
        (ip, address.port())
    };
    normalize(local) == normalize(peer) && normalize(remote) == normalize(server)
}

/// Lists only this user's processes via libproc, keeping the old `lsof -u` restriction.
#[cfg(target_os = "macos")]
fn owned_by_this_user(peer: SocketAddr, server: SocketAddr) -> bool {
    use libproc::processes::{ProcFilter, pids_by_type};

    // SAFETY: geteuid has no preconditions and cannot fail.
    let user = unsafe { libc::geteuid() };
    let Ok(pids) = pids_by_type(ProcFilter::ByUID { uid: user }) else {
        return false;
    };
    pids.iter()
        .any(|&pid| process_has_connection(pid, user, peer, server))
}

/// Other users cannot read the command line of a process on Windows, so they never learn the
/// address.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn owned_by_this_user(_peer: SocketAddr, _server: SocketAddr) -> bool {
    true
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};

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

    #[test]
    fn connection_matches_treats_mapped_ipv6_as_ipv4() {
        let at4 = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let at6 = |port| SocketAddr::from((Ipv4Addr::LOCALHOST.to_ipv6_mapped(), port));
        assert!(connection_matches(
            at6(1111),
            at6(2222),
            at4(1111),
            at4(2222)
        ));
        assert!(connection_matches(
            at4(1111),
            at4(2222),
            at6(1111),
            at6(2222)
        ));
        // The ends must not be swapped, and both ports must match.
        assert!(!connection_matches(
            at4(1111),
            at4(2222),
            at4(2222),
            at4(1111)
        ));
        assert!(!connection_matches(
            at4(1111),
            at4(2222),
            at4(1111),
            at4(3333)
        ));
        let v6 = |port| SocketAddr::from((Ipv6Addr::LOCALHOST, port));
        assert!(connection_matches(v6(1111), v6(2222), v6(1111), v6(2222)));
        assert!(!connection_matches(
            at4(1111),
            at4(2222),
            v6(1111),
            v6(2222)
        ));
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
