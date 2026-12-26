use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};

use crate::sdp::{self, Attribute};

/// Teams rejected answers with 64 candidates (406/4122 FinalAnswerError) and accepted 12. The
/// exact limit is unknown. How the 12 are chosen: docs/decisions/0080.
const MAX_CANDIDATES: usize = 12;

pub fn teams_candidate(browser: &str) -> Option<String> {
    let line = browser
        .trim()
        .trim_start_matches("a=")
        .trim_start_matches("candidate:");
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let [
        foundation,
        component,
        transport,
        priority,
        address,
        port,
        "typ",
        kind,
        rest @ ..,
    ] = tokens.as_slice()
    else {
        return None;
    };
    if address.ends_with(".local") {
        return None;
    }
    let mut related = Vec::new();
    let mut tcp_type = None;
    for pair in rest.chunks(2) {
        match pair {
            ["raddr", value] | ["rport", value] => related.push(format!("{} {value}", pair[0])),
            ["tcptype", value] => tcp_type = Some(*value),
            _ => {}
        }
    }
    let transport = match (transport.to_ascii_lowercase().as_str(), tcp_type) {
        ("udp", _) => "UDP",
        ("tcp" | "ssltcp", Some("active")) => "TCP-ACT",
        ("tcp" | "ssltcp", Some("passive")) => "TCP-PASS",
        ("tcp" | "ssltcp", Some("so")) => "TCP-SO",
        // TURN TCP/TLS relay candidates may omit `tcptype` or report `ssltcp`.
        ("tcp" | "ssltcp", None) if kind.eq_ignore_ascii_case("relay") => "TCP-PASS",
        _ => return None,
    };
    let mut text =
        format!("{foundation} {component} {transport} {priority} {address} {port} typ {kind}");
    for part in related {
        text.push(' ');
        text.push_str(&part);
    }
    Some(text)
}

fn candidate_field<'a>(browser: &'a str, name: &str) -> Option<&'a str> {
    let tokens: Vec<&str> = browser.split_whitespace().collect();
    tokens
        .windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1])
}

fn host_address(browser: &str) -> Option<IpAddr> {
    let tokens: Vec<&str> = browser.split_whitespace().collect();
    (tokens.get(7) == Some(&"host"))
        .then(|| tokens.get(4)?.parse().ok())
        .flatten()
}

/// The local addresses the system uses to reach the internet. Connecting a UDP socket only
/// looks up the route, nothing is sent.
pub fn default_route_addresses() -> Vec<IpAddr> {
    let probes: [(IpAddr, IpAddr); 2] = [
        (
            Ipv4Addr::UNSPECIFIED.into(),
            Ipv4Addr::new(1, 1, 1, 1).into(),
        ),
        (
            Ipv6Addr::UNSPECIFIED.into(),
            Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111).into(),
        ),
    ];
    probes
        .into_iter()
        .filter_map(|(local, remote)| {
            let socket = UdpSocket::bind((local, 0)).ok()?;
            socket.connect((remote, 443)).ok()?;
            Some(socket.local_addr().ok()?.ip())
        })
        .collect()
}

/// Every container bridge or virtual adapter is a network of its own with a full set of
/// candidates. Over the limit, a relay of each kind stays first, because without one a call can
/// connect without media. Then come the direct paths of the default route, one direct UDP path
/// of each other network in turn, and last the TCP paths and the other relays.
fn within_limit<'a>(
    candidates: Vec<&'a String>,
    default_route: impl FnOnce() -> Vec<IpAddr>,
) -> Vec<&'a String> {
    if candidates.len() <= MAX_CANDIDATES {
        return candidates;
    }
    let default_route = default_route();
    let network = |candidate: &'a str| candidate_field(candidate, "network-id");
    let default_networks: Vec<&str> = candidates
        .iter()
        .filter(|candidate| {
            host_address(candidate).is_some_and(|address| default_route.contains(&address))
        })
        .filter_map(|candidate| network(candidate))
        .collect();
    let on_default_route =
        |candidate: &'a str| network(candidate).is_some_and(|id| default_networks.contains(&id));

    // Best first; the sort keeps the gathered order within a network.
    let mut ranked = candidates;
    ranked.sort_by_key(|candidate| {
        let number = network(candidate).and_then(|id| id.parse::<u32>().ok());
        (!on_default_route(candidate), number.unwrap_or(u32::MAX))
    });
    let first_relay = |wanted: &dyn Fn(u32) -> bool| {
        ranked
            .iter()
            .position(|candidate| relay_preference(candidate).is_some_and(wanted))
    };
    let kept_relays = [
        first_relay(&|preference| preference == UDP_RELAY_PREFERENCE),
        first_relay(&|preference| preference < UDP_RELAY_PREFERENCE),
    ];
    let mut turns: HashMap<Option<&str>, usize> = HashMap::new();
    let mut slots: Vec<((u8, usize), &String)> = ranked
        .into_iter()
        .enumerate()
        .map(|(index, candidate)| {
            let direct_udp = relay_preference(candidate).is_none() && is_udp(candidate);
            let slot = if kept_relays.contains(&Some(index)) {
                (0, 0)
            } else if direct_udp && on_default_route(candidate) {
                (1, 0)
            } else if direct_udp {
                let turn = turns.entry(network(candidate)).or_default();
                *turn += 1;
                (2, *turn)
            } else {
                (3, 0)
            };
            (slot, candidate)
        })
        .collect();
    slots.sort_by_key(|(slot, _)| *slot);
    slots.truncate(MAX_CANDIDATES);
    slots.into_iter().map(|(_, candidate)| candidate).collect()
}

fn is_udp(browser: &str) -> bool {
    browser.to_ascii_lowercase().contains(" udp ")
}

/// WebRTC names a relay `udp` whichever way it is reached. The type preference, the top byte of
/// the priority, tells them apart: 2 over UDP, 1 over TCP and 0 over TLS.
const UDP_RELAY_PREFERENCE: u32 = 2;

fn relay_preference(browser: &str) -> Option<u32> {
    let tokens: Vec<&str> = browser.split_whitespace().collect();
    (tokens.get(7) == Some(&"relay"))
        .then(|| tokens.get(3)?.parse::<u32>().ok())
        .flatten()
        .map(|priority| priority >> 24)
}

pub fn is_udp_relay(browser: &str) -> bool {
    let lower = browser.to_ascii_lowercase();
    lower.contains(" udp ") && lower.contains(" typ relay")
}

struct DefaultAddress {
    address: String,
    port: String,
}

fn default_address(candidates: &[String]) -> Option<DefaultAddress> {
    let rank = |kind: &str| match kind {
        "relay" => 0,
        "srflx" => 1,
        _ => 2,
    };
    candidates
        .iter()
        .filter_map(|candidate| {
            let tokens: Vec<&str> = candidate.split_whitespace().collect();
            (tokens.get(1) == Some(&"1")).then_some(())?;
            let transport_rank = if tokens.get(2) == Some(&"UDP") { 0 } else { 1 };
            Some((
                (transport_rank, rank(tokens.get(7)?)),
                tokens.get(4)?.to_string(),
                tokens.get(5)?.to_string(),
            ))
        })
        .min_by_key(|(rank, _, _)| *rank)
        .map(|(_, address, port)| DefaultAddress { address, port })
}

fn connection_for(address: &str) -> String {
    if address.contains(':') {
        format!("IN IP6 {address}")
    } else {
        format!("IN IP4 {address}")
    }
}

/// Replaces the placeholder transport of a signaled SDP with the gathered candidates, for a peer that is not the mixer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdpKind {
    Offer,
    Answer,
}

fn settled_role(sdp: &str) -> Option<&str> {
    sdp.lines()
        .filter_map(|line| line.trim_end_matches('\r').strip_prefix("a=setup:"))
        .find(|role| matches!(*role, "active" | "passive"))
}

/// The DTLS role this side took in the last negotiation; Teams keeps it in re-offers instead of `actpass`.
pub fn negotiated_setup(local_sdp: Option<&str>, remote_sdp: Option<&str>) -> Option<String> {
    if let Some(role) = local_sdp.and_then(settled_role) {
        return Some(role.to_owned());
    }
    match remote_sdp.and_then(settled_role)? {
        "active" => Some("passive".to_owned()),
        _ => Some("active".to_owned()),
    }
}

pub fn with_candidates(
    teams_sdp: &str,
    browser_candidates: &[String],
    kind: SdpKind,
    default_route: impl FnOnce() -> Vec<IpAddr>,
) -> crate::error::Result<String> {
    let mut description = sdp::parse(teams_sdp)?;
    let ufrag = description
        .media
        .first()
        .and_then(|media| media.value("ice-ufrag"))
        .map(str::to_owned);
    let current: Vec<&String> = browser_candidates
        .iter()
        .filter(|candidate| {
            ufrag.as_deref().is_none_or(|ufrag| {
                candidate_field(candidate, "ufrag").is_none_or(|own| own == ufrag)
            })
        })
        .filter(|candidate| teams_candidate(candidate).is_some())
        .collect();
    let candidates: Vec<String> = within_limit(current, default_route)
        .into_iter()
        .filter_map(|candidate| teams_candidate(candidate))
        .collect();
    let Some(default) = default_address(&candidates) else {
        return Ok(teams_sdp.to_owned());
    };
    let connection = connection_for(&default.address);
    if description.session.connection.is_some() {
        description.session.connection = Some(connection.clone());
    }
    for media in &mut description.media {
        if media.port == "0" {
            continue;
        }
        media.port = default.port.clone();
        media.connection = Some(connection.clone());
        let carried_candidates = media
            .attributes
            .iter()
            .any(|attribute| attribute.name == "candidate");
        let mut attributes = Vec::with_capacity(media.attributes.len() + candidates.len());
        for attribute in media.attributes.drain(..) {
            match attribute.name.as_str() {
                "candidate" => {}
                "rtcp" if kind == SdpKind::Offer => {
                    attributes.push(Attribute::with_value("rtcp", &default.port))
                }
                "rtcp" => {}
                _ => attributes.push(attribute),
            }
        }
        if carried_candidates {
            let position = attributes
                .iter()
                .position(|attribute| attribute.name == "ssrc" || attribute.name == "label")
                .unwrap_or(attributes.len());
            for (offset, candidate) in candidates.iter().enumerate() {
                attributes.insert(
                    position + offset,
                    Attribute::with_value("candidate", candidate),
                );
            }
        }
        media.attributes = attributes;
    }
    Ok(sdp::write(&description))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_candidates_take_the_teams_form() {
        assert_eq!(
            teams_candidate("candidate:842163049 1 udp 1677729535 203.0.113.7 61001 typ srflx raddr 10.0.0.2 rport 61001 generation 0 ufrag abc network-id 1 network-cost 10").as_deref(),
            Some("842163049 1 UDP 1677729535 203.0.113.7 61001 typ srflx raddr 10.0.0.2 rport 61001")
        );
        assert_eq!(
            teams_candidate(
                "a=candidate:1 1 tcp 1518280447 10.0.0.2 9 typ host tcptype active generation 0"
            )
            .as_deref(),
            Some("1 1 TCP-ACT 1518280447 10.0.0.2 9 typ host")
        );
        assert_eq!(
            teams_candidate(
                "candidate:2 1 udp 2122260223 abcd-1234.local 50000 typ host generation 0"
            ),
            None
        );
        assert_eq!(
            teams_candidate(
                "candidate:3 1 tcp 41885439 203.0.113.7 443 typ relay raddr 10.0.0.2 rport 50001"
            )
            .as_deref(),
            Some("3 1 TCP-PASS 41885439 203.0.113.7 443 typ relay raddr 10.0.0.2 rport 50001")
        );
        assert_eq!(
            teams_candidate(
                "candidate:4 1 ssltcp 41885439 203.0.113.7 443 typ relay raddr 10.0.0.2 rport 50002"
            )
            .as_deref(),
            Some("4 1 TCP-PASS 41885439 203.0.113.7 443 typ relay raddr 10.0.0.2 rport 50002")
        );
        assert_eq!(
            teams_candidate("candidate:5 1 tcp 1518280447 10.0.0.2 9 typ host generation 0"),
            None
        );
        assert_eq!(
            teams_candidate("candidate:6 1 ssltcp 1518280447 10.0.0.2 443 typ srflx generation 0"),
            None
        );
    }

    #[test]
    fn the_relay_candidate_becomes_the_default_transport() {
        let teams = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nc=IN IP4 10.10.10.10\r\nt=0 0\r\nm=audio 1234 RTP/SAVP 111\r\nc=IN IP4 10.10.10.10\r\na=rtcp:1234\r\na=candidate:1755259772 1 UDP 2122197247 10.10.10.10 1234 typ host\r\na=rtpmap:111 opus/48000/2\r\na=label:main-audio\r\na=mid:0\r\nm=video 1234 RTP/SAVP 102\r\nc=IN IP4 10.10.10.10\r\na=rtcp:1234\r\na=rtpmap:102 H264/90000\r\na=label:main-video\r\na=mid:1\r\nm=video 0 RTP/SAVP 34\r\na=mid:2\r\na=label:applicationsharing-video\r\n";
        let gathered = vec![
            "candidate:1 1 udp 2122260223 10.0.0.2 50000 typ host generation 0".to_owned(),
            "candidate:2 1 udp 1677729535 203.0.113.7 61001 typ srflx raddr 10.0.0.2 rport 50000"
                .to_owned(),
            "candidate:3 1 udp 41885439 52.114.0.9 3480 typ relay raddr 203.0.113.7 rport 61001"
                .to_owned(),
        ];
        let text = with_candidates(teams, &gathered, SdpKind::Offer, Vec::new).unwrap();
        assert!(text.contains("m=audio 3480 RTP/SAVP 111"));
        assert!(text.contains("m=video 3480 RTP/SAVP 102"));
        assert!(text.contains("m=video 0 RTP/SAVP 34"));
        let parsed = sdp::parse(&text).unwrap();
        assert_eq!(parsed.media[2].connection, None);
        assert!(parsed.media[2].values("candidate").next().is_none());
        assert_eq!(parsed.media[2].direction(), None);
        assert!(text.contains("c=IN IP4 52.114.0.9"));
        assert!(text.contains("a=rtcp:3480"));
        assert!(!text.contains("10.10.10.10"));
        assert_eq!(text.matches("a=candidate:").count(), 3);
        assert!(text.contains(
            "a=candidate:3 1 UDP 41885439 52.114.0.9 3480 typ relay raddr 203.0.113.7 rport 61001"
        ));
    }

    #[test]
    fn old_ice_generations_and_tcp_only_gathering_are_handled() {
        let teams = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=audio 1234 RTP/SAVP 111\r\nc=IN IP4 10.10.10.10\r\na=ice-ufrag:new\r\na=candidate:1755259772 1 UDP 2122197247 10.10.10.10 1234 typ host\r\na=mid:0\r\n";
        let gathered = vec![
            "candidate:1 1 udp 2122260223 10.0.0.2 50000 typ host generation 0 ufrag old".to_owned(),
            "candidate:2 1 tcp 1518280447 10.0.0.2 9 typ host tcptype active generation 0 ufrag new".to_owned(),
        ];
        let text = with_candidates(teams, &gathered, SdpKind::Offer, Vec::new).unwrap();
        assert!(!text.contains("50000"));
        assert!(text.contains("m=audio 9 RTP/SAVP 111"));
        assert!(text.contains("a=candidate:2 1 TCP-ACT 1518280447 10.0.0.2 9 typ host"));
        assert!(is_udp_relay(
            "candidate:3 1 udp 41885439 52.114.0.9 3480 typ relay raddr 1.2.3.4 rport 5"
        ));
        assert!(!is_udp_relay(
            "candidate:3 1 tcp 41885439 52.114.0.9 443 typ relay tcptype passive"
        ));
    }

    #[test]
    fn without_candidates_the_sdp_stays_as_it_is() {
        assert_eq!(
            with_candidates("v=0\r\n", &[], SdpKind::Offer, Vec::new).unwrap(),
            "v=0\r\n"
        );
        assert_eq!(
            negotiated_setup(Some("v=0\r\na=setup:actpass\r\na=setup:active\r\n"), None).as_deref(),
            Some("active")
        );
        assert_eq!(
            negotiated_setup(Some("a=setup:actpass\r\n"), Some("a=setup:active\r\n")).as_deref(),
            Some("passive")
        );
        assert_eq!(negotiated_setup(Some("a=setup:actpass\r\n"), None), None);
    }

    const ANSWER: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=audio 1234 RTP/SAVP 111\r\nc=IN IP4 10.10.10.10\r\na=candidate:1755259772 1 UDP 2122197247 10.10.10.10 1234 typ host\r\na=mid:0\r\n";

    fn network_candidates(id: usize, address: &str) -> Vec<String> {
        let tail = format!("generation 0 ufrag abc network-id {id}");
        vec![
            format!("candidate:{id}1 1 udp 2122260223 {address} 50000 typ host {tail}"),
            format!("candidate:{id}2 1 tcp 1518280447 {address} 9 typ host tcptype active {tail}"),
            format!(
                "candidate:{id}3 1 udp 1686052607 203.0.113.7 {id}000 typ srflx raddr {address} rport 50000 {tail}"
            ),
            format!(
                "candidate:{id}4 1 udp 41885439 198.51.100.{id} 3480 typ relay raddr 203.0.113.7 rport {id}000 {tail}"
            ),
            format!(
                "candidate:{id}5 1 udp 25108223 198.51.100.{id} 3481 typ relay raddr 203.0.113.7 rport {id}001 {tail}"
            ),
        ]
    }

    #[test]
    fn many_networks_are_cut_to_the_limit_with_the_default_route_first() {
        let gathered: Vec<String> = (1..=12)
            .flat_map(|id| network_candidates(id, &format!("192.0.2.{id}")))
            .collect();
        let default_route = || vec!["192.0.2.9".parse().unwrap()];
        let text = with_candidates(ANSWER, &gathered, SdpKind::Answer, default_route).unwrap();
        assert_eq!(text.matches("a=candidate:").count(), MAX_CANDIDATES);
        for number in [1, 3, 4, 5] {
            assert!(text.contains(&format!("a=candidate:9{number} ")));
        }
        for id in (1..=12).filter(|id| *id != 9).take(8) {
            assert!(text.contains(&format!("a=candidate:{id}1 1 UDP")), "{id}");
        }
        assert!(text.contains("c=IN IP4 198.51.100.9\r\n"));
    }

    #[test]
    fn a_network_with_a_relay_survives_the_limit_without_a_known_default_route() {
        let mut gathered: Vec<String> = (1..=30)
            .map(|id| {
                format!("candidate:{id} 1 udp 2122260223 192.0.2.{id} 50000 typ host generation 0 network-id {id}")
            })
            .collect();
        gathered.extend(network_candidates(99, "192.0.2.99"));
        let text = with_candidates(ANSWER, &gathered, SdpKind::Answer, Vec::new).unwrap();
        assert_eq!(text.matches("a=candidate:").count(), MAX_CANDIDATES);
        assert!(text.contains("a=candidate:994 1 UDP"));
    }

    #[test]
    fn a_lan_beside_a_vpn_keeps_its_direct_path_over_the_limit() {
        let gathered: Vec<String> = [(1, "10.8.0.2"), (2, "192.168.1.20"), (3, "172.17.0.1")]
            .into_iter()
            .flat_map(|(id, address)| network_candidates(id, address))
            .collect();
        let vpn = || vec!["10.8.0.2".parse().unwrap()];
        let text = with_candidates(ANSWER, &gathered, SdpKind::Answer, vpn).unwrap();
        assert_eq!(text.matches("a=candidate:").count(), MAX_CANDIDATES);
        assert!(text.contains(" 10.8.0.2 50000 typ host"));
        assert!(text.contains(" 192.168.1.20 50000 typ host"));
    }

    #[test]
    fn the_only_relays_are_sent_even_when_they_were_gathered_last() {
        let mut gathered: Vec<String> = (1..=30)
            .map(|id| {
                format!("candidate:{id} 1 udp 2122260223 192.0.2.{id} 50000 typ host generation 0 network-id {id}")
            })
            .collect();
        // Over UDP and over TCP.
        for (number, priority) in [(91, 41885439), (92, 25108223)] {
            gathered.push(format!(
                "candidate:{number} 1 udp {priority} 198.51.100.9 3480 typ relay raddr 203.0.113.7 rport 9000 generation 0 network-id 30"
            ));
        }
        let text = with_candidates(ANSWER, &gathered, SdpKind::Answer, Vec::new).unwrap();
        assert_eq!(text.matches("a=candidate:").count(), MAX_CANDIDATES);
        assert!(text.contains("a=candidate:91 1 UDP"));
        assert!(text.contains("a=candidate:92 1 UDP"));
    }

    #[test]
    fn a_few_networks_keep_every_candidate_in_order() {
        let gathered: Vec<String> = (1..=2)
            .flat_map(|id| network_candidates(id, &format!("192.0.2.{id}")))
            .collect();
        let default_route = || vec!["192.0.2.2".parse().unwrap()];
        let text = with_candidates(ANSWER, &gathered, SdpKind::Answer, default_route).unwrap();
        let written: Vec<&str> = text
            .lines()
            .filter_map(|line| line.strip_prefix("a=candidate:"))
            .collect();
        let expected: Vec<String> = gathered.iter().filter_map(|c| teams_candidate(c)).collect();
        assert_eq!(written, expected);
    }
}
