use std::collections::{HashMap, HashSet};

use crate::error::Result;
use crate::sdp::parse;

const DIRECTIONS: [&str; 4] = ["sendrecv", "sendonly", "recvonly", "inactive"];
pub const INACTIVE: &str = "inactive";
const REJECTED_PORT: &str = "0";
const DATA_KINDS: [&str; 2] = ["x-data", "application"];
const MAIN_VIDEO_LABEL: &str = "main-video";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HoldState {
    #[default]
    Active,
    Local,
    Remote,
}

impl HoldState {
    pub fn from_flags(local: bool, remote: bool) -> HoldState {
        if local {
            HoldState::Local
        } else if remote {
            HoldState::Remote
        } else {
            HoldState::Active
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct MediaLine<'a> {
    pub kind: &'a str,
    pub mid: &'a str,
}

struct Section {
    kind: String,
    mid: String,
    direction_line: Option<usize>,
    start: usize,
    end: usize,
}

fn sections(lines: &[String]) -> Vec<Section> {
    let mut found: Vec<Section> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if let Some(rest) = line.strip_prefix("m=") {
            if let Some(previous) = found.last_mut() {
                previous.end = index;
            }
            let kind = rest.split(' ').next().unwrap_or_default().to_owned();
            found.push(Section {
                kind,
                mid: String::new(),
                direction_line: None,
                start: index,
                end: lines.len(),
            });
        } else if let Some(section) = found.last_mut() {
            if let Some(mid) = line.strip_prefix("a=mid:") {
                section.mid = mid.to_owned();
            } else if line
                .strip_prefix("a=")
                .is_some_and(|name| DIRECTIONS.contains(&name))
            {
                section.direction_line = Some(index);
            }
        }
    }
    found
}

pub fn rewrite_directions(
    sdp: &str,
    pick: impl Fn(MediaLine<'_>) -> Option<&'static str>,
) -> String {
    let newline = if sdp.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = sdp
        .split('\n')
        .map(|line| line.trim_end_matches('\r').to_owned())
        .collect();
    for section in sections(&lines) {
        let Some(direction_line) = section.direction_line else {
            continue;
        };
        if let Some(direction) = pick(MediaLine {
            kind: &section.kind,
            mid: &section.mid,
        }) {
            lines[direction_line] = format!("a={direction}");
        }
    }
    lines.join(newline)
}

pub fn direction_of(sdp: &str, mid: &str) -> Option<String> {
    let lines: Vec<String> = sdp
        .split('\n')
        .map(|line| line.trim_end_matches('\r').to_owned())
        .collect();
    sections(&lines)
        .into_iter()
        .find(|section| section.mid == mid)
        .and_then(|section| section.direction_line)
        .and_then(|line| lines[line].strip_prefix("a=").map(str::to_owned))
}

pub fn stop_sending_on(sdp: &str, mid: &str) -> String {
    let newline = if sdp.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = sdp
        .split('\n')
        .map(|line| line.trim_end_matches('\r').to_owned())
        .collect();
    for section in sections(&lines) {
        let Some(direction_line) = section.direction_line else {
            continue;
        };
        if section.mid != mid {
            continue;
        }
        let receive_only = match lines[direction_line].as_str() {
            "a=sendrecv" => "recvonly",
            "a=sendonly" => INACTIVE,
            _ => continue,
        };
        lines[direction_line] = format!("a={receive_only}");
    }
    lines.join(newline)
}

/// Rejects `mid` in a browser SDP answer (`m=<kind> 0`, `a=inactive`, dropped from `BUNDLE`)
/// so libwebrtc stops the transceiver immediately instead of leaving it open as `inactive`.
pub fn reject_line(sdp: &str, mid: &str) -> String {
    let newline = if sdp.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = sdp
        .split('\n')
        .map(|line| line.trim_end_matches('\r').to_owned())
        .collect();
    let mut rejected = false;
    let mut drop_indices = Vec::new();
    for section in sections(&lines) {
        if section.mid != mid {
            continue;
        }
        rejected = true;
        let parts: Vec<&str> = lines[section.start].splitn(4, ' ').collect();
        if parts.len() == 4 {
            lines[section.start] = format!("{} 0 {} {}", parts[0], parts[2], parts[3]);
        }
        if let Some(direction_line) = section.direction_line {
            lines[direction_line] = format!("a={INACTIVE}");
        }
        for index in (section.start + 1)..section.end {
            let line = &lines[index];
            if line.starts_with("a=ssrc:")
                || line.starts_with("a=ssrc-group:")
                || line.starts_with("a=msid:")
            {
                drop_indices.push(index);
            }
        }
    }
    if !rejected {
        return sdp.to_owned();
    }
    for index in drop_indices.into_iter().rev() {
        lines.remove(index);
    }
    for line in &mut lines {
        if let Some(mids) = line.strip_prefix("a=group:BUNDLE ") {
            let kept: Vec<&str> = mids.split_whitespace().filter(|m| *m != mid).collect();
            *line = format!("a=group:BUNDLE {}", kept.join(" "));
        }
    }
    lines.join(newline)
}

fn mirrored(direction: &str) -> &'static str {
    match direction {
        "sendonly" => "recvonly",
        "recvonly" => "sendonly",
        "inactive" => INACTIVE,
        _ => "sendrecv",
    }
}

pub fn keep_media_running(browser_answer: &str, browser_offer: &str) -> String {
    let offer_lines: Vec<String> = browser_offer
        .split('\n')
        .map(|line| line.trim_end_matches('\r').to_owned())
        .collect();
    let offered: HashMap<String, &'static str> = sections(&offer_lines)
        .into_iter()
        .filter_map(|section| {
            let direction = offer_lines[section.direction_line?].strip_prefix("a=")?;
            Some((section.mid, mirrored(direction)))
        })
        .collect();
    rewrite_directions(browser_answer, |line| offered.get(line.mid).copied())
}

/// Keeps non-rejected audio lines sending in libwebrtc when a remote answer
/// downgrades audio to `inactive` or `sendonly`. libwebrtc does not restart an
/// `AudioSendStream` once an inactive/recvonly local negotiation stops it.
pub fn keep_audio_running(browser_answer: &str, browser_offer: &str) -> String {
    let offer_lines: Vec<String> = browser_offer
        .split('\n')
        .map(|line| line.trim_end_matches('\r').to_owned())
        .collect();
    let offered: HashMap<String, &'static str> = sections(&offer_lines)
        .into_iter()
        .filter(|section| section.kind == "audio")
        .filter_map(|section| {
            let port = offer_lines[section.start].split(' ').nth(1)?;
            if port == REJECTED_PORT {
                return None;
            }
            let direction = offer_lines[section.direction_line?].strip_prefix("a=")?;
            matches!(direction, "sendrecv" | "sendonly")
                .then_some((section.mid, mirrored(direction)))
        })
        .collect();
    let answer_lines: Vec<String> = browser_answer
        .split('\n')
        .map(|line| line.trim_end_matches('\r').to_owned())
        .collect();
    let rejected: HashSet<String> = sections(&answer_lines)
        .into_iter()
        .filter(|section| {
            section.kind == "audio"
                && answer_lines[section.start].split(' ').nth(1) == Some(REJECTED_PORT)
        })
        .map(|section| section.mid)
        .collect();
    rewrite_directions(browser_answer, |line| {
        (line.kind == "audio" && !rejected.contains(line.mid))
            .then(|| offered.get(line.mid).copied())
            .flatten()
    })
}

pub fn all_inactive(sdp: &str) -> String {
    rewrite_directions(sdp, |_| Some(INACTIVE))
}

/// Whether every non-rejected audio section in `teams_sdp` refuses our
/// outgoing audio (`inactive` or `sendonly`).
pub fn is_audio_inactive(teams_sdp: &str) -> bool {
    parse(teams_sdp).is_ok_and(|description| {
        let mut audio = description
            .media
            .iter()
            .filter(|line| line.kind == "audio" && line.port != REJECTED_PORT)
            .peekable();
        audio.peek().is_some()
            && audio.all(|line| matches!(line.direction(), Some(INACTIVE | "sendonly")))
    })
}

pub fn is_hold(teams_sdp: &str) -> Result<bool> {
    let description = parse(teams_sdp)?;
    let mut media = description
        .media
        .iter()
        .filter(|line| line.port != REJECTED_PORT && !DATA_KINDS.contains(&line.kind.as_str()))
        .peekable();
    if media.peek().is_none() {
        return Ok(false);
    }
    Ok(media.all(|line| line.direction() == Some(INACTIVE)))
}

pub fn offer_sends_video(teams_sdp: &str) -> bool {
    parse(teams_sdp).is_ok_and(|description| {
        description.media.iter().any(|line| {
            line.kind == "video"
                && line.port != REJECTED_PORT
                && line
                    .value("label")
                    .is_none_or(|label| label == MAIN_VIDEO_LABEL)
                && matches!(line.direction(), None | Some("sendrecv" | "sendonly"))
        })
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareModality {
    None,
    Viewer,
    Sharer,
}

pub fn offer_modalities(video: bool, sharing: ShareModality) -> Vec<String> {
    let mut modalities = accepted_modalities(video);
    // Matches Teams `getSignalingMediaTypes`: `ScreenSharer` when sending a
    // share (`sendonly`), `ScreenViewer` when receiving a share or on a
    // conference/mixer leg (without `ScreenViewer` the mixer forwards no
    // remote screen video), and neither on a direct 1:1 leg when nobody shares.
    match sharing {
        ShareModality::Sharer => modalities.push(SCREEN_SHARER.to_owned()),
        ShareModality::Viewer => modalities.push(SCREEN_VIEWER.to_owned()),
        ShareModality::None => {}
    }
    modalities
}

const SCREEN_SHARER: &str = "ScreenSharer";
const SCREEN_VIEWER: &str = "ScreenViewer";

pub fn accepted_modalities(video: bool) -> Vec<String> {
    let mut modalities = vec!["Audio".to_owned()];
    if video {
        modalities.push("Video".to_owned());
    }
    modalities
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_direction_of_a_line_is_read_by_mid() {
        let sdp = "v=0\r\nm=audio 9 RTP 0\r\na=mid:0\r\na=sendrecv\r\nm=video 9 RTP 96\r\na=mid:2\r\na=recvonly\r\n";
        assert_eq!(super::direction_of(sdp, "2").as_deref(), Some("recvonly"));
        assert_eq!(super::direction_of(sdp, "7"), None);
    }

    #[test]
    fn reject_line_zeros_port_drops_ssrcs_and_removes_mid_from_bundle() {
        let sdp = "v=0\r\na=group:BUNDLE 0 1 3\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\na=sendrecv\r\nm=video 9 UDP/TLS/RTP/SAVPF 107\r\na=mid:1\r\na=sendrecv\r\nm=video 9 UDP/TLS/RTP/SAVPF 107 99\r\na=mid:3\r\na=sendonly\r\na=msid:screen t\r\na=ssrc-group:FID 1 2\r\na=ssrc:1 cname:x\r\n";
        let rejected = super::reject_line(sdp, "3");
        assert!(rejected.contains("a=group:BUNDLE 0 1\r\n"));
        assert!(rejected.contains("m=video 0 UDP/TLS/RTP/SAVPF 107 99\r\n"));
        assert_eq!(
            super::direction_of(&rejected, "3").as_deref(),
            Some("inactive")
        );
        assert!(!rejected.contains("a=ssrc:"));
        assert!(!rejected.contains("a=ssrc-group:"));
        assert!(!rejected.contains("a=msid:screen"));
        assert_eq!(
            super::direction_of(&rejected, "1").as_deref(),
            Some("sendrecv")
        );
    }

    #[test]
    fn a_line_that_stops_sending_keeps_receiving() {
        let sdp = "v=0\r\nm=audio 9 RTP 0\r\na=mid:0\r\na=sendrecv\r\nm=video 9 RTP 96\r\na=mid:1\r\na=sendrecv\r\nm=video 9 RTP 96\r\na=mid:2\r\na=sendonly\r\n";
        let camera_off = super::stop_sending_on(sdp, "1");
        assert!(camera_off.contains("a=mid:1\r\na=recvonly"));
        assert!(camera_off.contains("a=mid:0\r\na=sendrecv"));
        assert!(super::stop_sending_on(sdp, "2").contains("a=mid:2\r\na=inactive"));
    }

    use super::*;

    const OFFER: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1 2\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=mid:0\r\na=sendrecv\r\na=rtpmap:111 opus/48000/2\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\nc=IN IP4 0.0.0.0\r\na=mid:1\r\na=sendrecv\r\na=rtpmap:102 H264/90000\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\nc=IN IP4 0.0.0.0\r\na=mid:2\r\na=recvonly\r\na=rtpmap:102 H264/90000\r\n";

    fn directions(sdp: &str) -> Vec<String> {
        parse(sdp)
            .unwrap()
            .media
            .iter()
            .map(|line| line.direction().unwrap_or("none").to_owned())
            .collect()
    }

    #[test]
    fn holding_puts_every_line_on_inactive_and_nothing_else_changes() {
        let held = all_inactive(OFFER);
        assert_eq!(directions(&held), vec!["inactive", "inactive", "inactive"]);
        assert_eq!(held.lines().count(), OFFER.lines().count());
        assert!(held.contains("a=mid:2\r\na=inactive\r\n"));
        assert!(held.ends_with("\r\n"));
    }

    #[test]
    fn resuming_keeps_the_offer_as_libwebrtc_wrote_it() {
        let resumed = rewrite_directions(OFFER, |_| None);
        assert_eq!(resumed, OFFER);
        assert_eq!(
            directions(&resumed),
            vec!["sendrecv", "sendrecv", "recvonly"]
        );
    }

    #[test]
    fn single_lines_can_be_picked_by_kind_and_mid() {
        let picked = rewrite_directions(OFFER, |line| match (line.kind, line.mid) {
            ("video", "1") => Some("inactive"),
            ("video", "2") => Some("sendonly"),
            _ => None,
        });
        assert_eq!(
            directions(&picked),
            vec!["sendrecv", "inactive", "sendonly"]
        );
    }

    #[test]
    fn plain_line_feeds_survive() {
        let unix = OFFER.replace("\r\n", "\n");
        let held = all_inactive(&unix);
        assert!(!held.contains('\r'));
        assert_eq!(directions(&held), vec!["inactive", "inactive", "inactive"]);
    }

    #[test]
    fn a_hold_answer_mirrors_our_offer_so_nothing_stops_locally() {
        let answer = all_inactive(&OFFER.replace("a=setup:actpass", "a=setup:passive"));
        let kept = keep_media_running(&answer, OFFER);
        assert_eq!(directions(&kept), vec!["sendrecv", "sendrecv", "sendonly"]);
        assert_eq!(kept.lines().count(), answer.lines().count());
    }

    #[test]
    fn keep_audio_running_preserves_only_non_rejected_audio_lines() {
        let answer = all_inactive(&OFFER.replace("a=setup:actpass", "a=setup:passive"));
        let kept = keep_audio_running(&answer, OFFER);
        assert_eq!(directions(&kept), vec!["sendrecv", "inactive", "inactive"]);
        let rejected_audio = answer.replace("m=audio 9 ", "m=audio 0 ");
        let kept_rejected = keep_audio_running(&rejected_audio, OFFER);
        assert_eq!(
            directions(&kept_rejected),
            vec!["inactive", "inactive", "inactive"]
        );
    }

    #[test]
    fn is_audio_inactive_detects_inactive_and_sendonly_audio_only() {
        assert!(is_audio_inactive(&all_inactive(OFFER)));
        assert!(!is_audio_inactive(OFFER));
        let sendonly_audio =
            rewrite_directions(OFFER, |line| (line.kind == "audio").then_some("sendonly"));
        assert!(is_audio_inactive(&sendonly_audio));
        let recvonly_audio =
            rewrite_directions(OFFER, |line| (line.kind == "audio").then_some("recvonly"));
        assert!(!is_audio_inactive(&recvonly_audio));
        let rejected_audio = all_inactive(OFFER).replace("m=audio 9 ", "m=audio 0 ");
        assert!(!is_audio_inactive(&rejected_audio));
    }

    #[test]
    fn a_hold_is_every_audio_and_video_line_inactive() {
        assert!(is_hold(&all_inactive(OFFER)).unwrap());
        assert!(!is_hold(OFFER).unwrap());
        let sendonly_audio = rewrite_directions(&all_inactive(OFFER), |line| {
            (line.kind == "audio").then_some("sendonly")
        });
        assert!(!is_hold(&sendonly_audio).unwrap());
    }

    #[test]
    fn rejected_and_data_lines_do_not_stop_a_hold() {
        let teams = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=audio 1234 RTP/SAVP 111\r\na=mid:0\r\na=inactive\r\nm=video 0 RTP/SAVP 102\r\na=mid:1\r\na=inactive\r\nm=x-data 1234 RTP/SAVP 127\r\na=mid:2\r\na=sendrecv\r\n";
        assert!(is_hold(teams).unwrap());
        assert!(!is_hold("v=0\r\ns=-\r\nt=0 0\r\n").unwrap());
    }

    #[test]
    fn an_offer_with_a_sending_main_video_line_is_a_video_call() {
        let teams = |direction: &str, label: &str| {
            format!(
                "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=audio 1234 RTP/SAVP 111\r\na=mid:0\r\na=sendrecv\r\nm=video 1234 RTP/SAVP 102\r\na=mid:1\r\na={direction}\r\na=label:{label}\r\n"
            )
        };
        assert!(offer_sends_video(&teams("sendrecv", "main-video")));
        assert!(offer_sends_video(&teams("sendonly", "main-video")));
        assert!(!offer_sends_video(&teams("recvonly", "main-video")));
        assert!(!offer_sends_video(&teams("inactive", "main-video")));
        assert!(!offer_sends_video(&teams(
            "sendrecv",
            "applicationsharing-video"
        )));
    }

    #[test]
    fn the_hold_state_prefers_your_own_hold() {
        assert_eq!(HoldState::from_flags(false, false), HoldState::Active);
        assert_eq!(HoldState::from_flags(true, true), HoldState::Local);
        assert_eq!(HoldState::from_flags(false, true), HoldState::Remote);
    }

    #[test]
    fn an_offer_without_a_share_of_our_own_views_screen_shares() {
        assert_eq!(
            super::offer_modalities(false, ShareModality::Viewer),
            vec!["Audio", "ScreenViewer"]
        );
        assert_eq!(
            super::offer_modalities(true, ShareModality::Viewer),
            vec!["Audio", "Video", "ScreenViewer"]
        );
    }

    #[test]
    fn accepting_with_video_adds_the_modality() {
        assert_eq!(accepted_modalities(false), vec!["Audio"]);
        assert_eq!(accepted_modalities(true), vec!["Audio", "Video"]);
        assert_eq!(
            super::offer_modalities(false, ShareModality::None),
            vec!["Audio"]
        );
        assert_eq!(
            super::offer_modalities(true, ShareModality::None),
            vec!["Audio", "Video"]
        );
        assert_eq!(
            super::offer_modalities(false, ShareModality::Sharer),
            vec!["Audio", "ScreenSharer"]
        );
        assert_eq!(
            super::offer_modalities(true, ShareModality::Sharer),
            vec!["Audio", "Video", "ScreenSharer"]
        );
    }
}
