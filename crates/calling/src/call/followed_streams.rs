//! Teams desktop announces a range of stream ids for its camera in a direct call and may send
//! any of them. libwebrtc shows only the announced one, so the description follows the sender.
use super::*;
use crate::sdp::{Media, parse, write};

/// How much newer the unannounced stream's last packet has to be.
const SILENCE_MS: f64 = 500.0;
/// Pictures it needs first: right after a new offer the stream before it can still arrive.
const SETTLED_FRAMES: u32 = 10;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct InboundVideo {
    pub(super) mid: String,
    pub(super) ssrc: u32,
    pub(super) last_packet_ms: f64,
    pub(super) frames_decoded: u32,
}

fn announced(line: &Media) -> Option<(u32, Option<u32>)> {
    let mut groups = line.values("ssrc-group");
    let group = groups.next();
    if groups.next().is_some() {
        return None;
    }
    if let Some(group) = group {
        let mut ids = group.strip_prefix("FID ")?.split(' ').map(str::parse);
        return Some((ids.next()?.ok()?, Some(ids.next()?.ok()?)));
    }
    let id = line.value("ssrc")?.split(' ').next()?.parse().ok()?;
    Some((id, None))
}

/// The streams to announce instead: the line's mid, the announced id and the one that arrives.
fn moved(remote: &str, inbound: &[InboundVideo]) -> Vec<(String, u32, u32)> {
    let Ok(remote) = parse(remote) else {
        return Vec::new();
    };
    let taken: Vec<u32> = remote
        .media
        .iter()
        .flat_map(|line| line.values("ssrc"))
        .filter_map(|value| value.split(' ').next()?.parse().ok())
        .collect();
    let mut moves = Vec::new();
    for line in remote.media.iter().filter(|line| line.kind == "video") {
        let (Some(mid), Some((named, _))) = (line.value("mid"), announced(line)) else {
            continue;
        };
        let streams = || inbound.iter().filter(|stream| stream.mid == mid);
        let Some(newest) = streams().max_by(|a, b| a.last_packet_ms.total_cmp(&b.last_packet_ms))
        else {
            continue;
        };
        let named_ms = streams()
            .find(|stream| stream.ssrc == named)
            .map_or(0.0, |stream| stream.last_packet_ms);
        if !taken.contains(&newest.ssrc)
            && newest.frames_decoded >= SETTLED_FRAMES
            && newest.last_packet_ms > named_ms + SILENCE_MS
        {
            moves.push((mid.to_owned(), named, newest.ssrc));
        }
    }
    moves
}

fn announce(remote: &str, moves: &[(String, u32, u32)]) -> Result<String> {
    let mut remote = parse(remote)?;
    for line in &mut remote.media {
        let mid = line.value("mid").unwrap_or_default().to_owned();
        let Some((_, named, arriving)) = moves.iter().find(|(moved, ..)| *moved == mid) else {
            continue;
        };
        let retransmission = announced(line).and_then(|(_, retransmission)| retransmission);
        let moved = |id: &str| match id.parse::<u32>() {
            Ok(id) if id == *named || Some(id) == retransmission => {
                arriving.wrapping_add(id.wrapping_sub(*named)).to_string()
            }
            _ => id.to_owned(),
        };
        for attribute in &mut line.attributes {
            if !["ssrc", "ssrc-group"].contains(&attribute.name.as_str()) {
                continue;
            }
            if let Some(value) = &mut attribute.value {
                *value = value.split(' ').map(moved).collect::<Vec<_>>().join(" ");
            }
        }
    }
    Ok(write(&remote))
}

/// Announces the streams that really arrive, without asking Teams: only the local peer
/// negotiates again. Returns what changed.
pub(super) async fn follow_streams(
    peer: &PeerConnection,
    inbound: &[InboundVideo],
) -> Result<Vec<(String, u32, u32)>> {
    if peer.signaling_state() != SignalingState::Stable {
        return Ok(Vec::new());
    }
    let (Some(remote), Some(local)) = (
        peer.current_remote_description(),
        peer.current_local_description(),
    ) else {
        return Ok(Vec::new());
    };
    let remote = remote.to_string();
    let moves = moved(&remote, inbound);
    if moves.is_empty() {
        return Ok(moves);
    }
    let local = local.to_string();
    let mut offer = announce(&remote, &moves)?;
    // Teams still offers a line we refused; offered again it would come back on our side only.
    for line in parse(&local)?.media.iter().filter(|line| line.port == "0") {
        if let Some(mid) = line.value("mid") {
            offer = reject_line(&offer, mid);
        }
    }
    let offer = parse_sdp(&offer, SdpType::Offer)?;
    if let Err(error) = peer.set_remote_description(offer).await {
        return Err(Error::Webrtc(error.to_string()));
    }
    if let Err(error) = answer_as_before(peer, &local).await {
        rollback_remote_offer(peer).await;
        return Err(error);
    }
    Ok(moves)
}

/// Lines that did not send before, by a hold or a camera that is off, still do not.
async fn answer_as_before(peer: &PeerConnection, local: &str) -> Result<()> {
    let answer = peer
        .create_answer(AnswerOptions::default())
        .await
        .map_err(|error| Error::Webrtc(error.to_string()))?;
    let mut answer = answer.to_string();
    for line in &parse(local)?.media {
        if let Some(mid) = line.value("mid")
            && matches!(
                direction_of(local, mid).as_deref(),
                Some("recvonly" | INACTIVE)
            )
        {
            answer = stop_sending_on(&answer, mid);
        }
    }
    peer.set_local_description(parse_sdp(&answer, SdpType::Answer)?)
        .await
        .map_err(|error| Error::Webrtc(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REMOTE: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=video 9 UDP/TLS/RTP/SAVPF 102 103\r\nc=IN IP4 0.0.0.0\r\na=mid:1\r\na=sendrecv\r\na=ssrc-group:FID 400 450\r\na=ssrc:400 cname:a\r\na=ssrc:450 cname:a\r\nm=video 9 UDP/TLS/RTP/SAVPF 102 103\r\nc=IN IP4 0.0.0.0\r\na=mid:2\r\na=sendrecv\r\na=ssrc-group:FID 500 550\r\na=ssrc:500 cname:a\r\na=ssrc:550 cname:a\r\n";

    fn stream(mid: &str, ssrc: u32, last_packet_ms: f64) -> InboundVideo {
        InboundVideo {
            mid: mid.into(),
            ssrc,
            last_packet_ms,
            frames_decoded: 30,
        }
    }

    #[test]
    fn only_a_line_whose_announced_stream_is_silent_moves() {
        let silent = [stream("1", 407, 9000.0), stream("1", 400, 100.0)];
        assert_eq!(moved(REMOTE, &silent), vec![("1".into(), 400, 407)]);
        let both = [stream("1", 407, 9000.0), stream("1", 400, 8900.0)];
        assert!(moved(REMOTE, &both).is_empty());
        let other_line = [stream("1", 500, 9000.0)];
        assert!(moved(REMOTE, &other_line).is_empty());
        assert!(moved(REMOTE, &[stream("1", 400, 9000.0)]).is_empty());
        let mut early = stream("1", 407, 9000.0);
        early.frames_decoded = 2;
        assert!(moved(REMOTE, &[early]).is_empty());
    }

    #[test]
    fn the_retransmissions_move_along_and_other_lines_stay() {
        let text = announce(REMOTE, &[("1".into(), 400, 407)]).unwrap();
        assert!(text.contains("a=ssrc-group:FID 407 457\r\n"));
        assert!(text.contains("a=ssrc:407 cname:a\r\n") && text.contains("a=ssrc:457 cname:a\r\n"));
        assert!(!text.contains("400") && text.contains("a=ssrc-group:FID 500 550\r\n"));
    }
}
