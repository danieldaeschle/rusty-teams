use std::collections::{HashMap, HashSet};

use crate::error::{Error, Result};

const SIGNALED_PORT: &str = "1234";
const SIGNALED_PROTO: &str = "RTP/SAVP";
const SESSION_BANDWIDTH: &str = "CT:4000";
const PLACEHOLDER_CANDIDATE: &str = "1755259772 1 UDP 2122197247 10.10.10.10 1234 typ host";
const PLACEHOLDER_CONNECTION: &str = "IN IP4 10.10.10.10";
const SSRC_RANGE_SIZE: u32 = 100;
const BACKSLASHED_EXTENSIONS: [&str; 2] = [
    "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time",
    "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
];
const DROPPED_EXTENSIONS: [&str; 1] =
    ["http://www.webrtc.org/experiments/rtp-hdrext/playout-delay"];
const LAYERS_ALLOCATION: &str =
    "http://www.webrtc.org/experiments/rtp-hdrext/video-layers-allocation00";
const NOT_ADVERTISED_SUFFIX: &str = "-non-advertised";
const DIRECTIONS: [&str; 4] = ["sendrecv", "sendonly", "recvonly", "inactive"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    pub name: String,
    pub value: Option<String>,
}

impl Attribute {
    pub fn with_value(name: &str, value: impl Into<String>) -> Self {
        Attribute::new(name, value)
    }

    fn new(name: &str, value: impl Into<String>) -> Self {
        Attribute {
            name: name.to_owned(),
            value: Some(value.into()),
        }
    }

    fn flag(name: &str) -> Self {
        Attribute {
            name: name.to_owned(),
            value: None,
        }
    }

    fn render(&self) -> String {
        match &self.value {
            Some(value) => format!("a={}:{value}", self.name),
            None => format!("a={}", self.name),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Session {
    pub version: String,
    pub origin: String,
    pub name: String,
    pub connection: Option<String>,
    pub bandwidths: Vec<String>,
    pub timing: String,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone)]
pub struct Media {
    pub kind: String,
    pub port: String,
    pub proto: String,
    pub formats: Vec<String>,
    pub connection: Option<String>,
    pub bandwidths: Vec<String>,
    pub attributes: Vec<Attribute>,
}

#[derive(Debug, Clone)]
pub struct SessionDescription {
    pub session: Session,
    pub media: Vec<Media>,
}

impl Media {
    pub fn values<'a>(&'a self, name: &str) -> impl Iterator<Item = &'a str> + 'a {
        let name = name.to_owned();
        self.attributes
            .iter()
            .filter(move |attribute| attribute.name == name)
            .filter_map(|attribute| attribute.value.as_deref())
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        self.values(name).next()
    }

    pub fn has(&self, name: &str) -> bool {
        self.attributes
            .iter()
            .any(|attribute| attribute.name == name)
    }

    pub fn mid(&self) -> Option<&str> {
        self.value("mid")
    }

    pub fn direction(&self) -> Option<&str> {
        self.attributes
            .iter()
            .find(|attribute| DIRECTIONS.contains(&attribute.name.as_str()))
            .map(|attribute| attribute.name.as_str())
    }

    fn rtpmap(&self) -> HashMap<String, String> {
        self.values("rtpmap")
            .filter_map(|value| value.split_once(' '))
            .map(|(payload, encoding)| (payload.to_owned(), encoding.to_owned()))
            .collect()
    }
}

/// Teams accepts audio RED only under payload type 97, the number Teams clients and Teams web
/// use; libwebrtc numbers it 63. Renumbers RED in the audio section of a local offer before it is
/// set, so the RTP packets carry the payload type Teams answered with.
pub fn with_teams_red_payload(sdp: &str) -> String {
    let newline = if sdp.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = sdp.split(newline).map(str::to_owned).collect();
    let taken = format!("a=rtpmap:{TEAMS_RED_PAYLOAD} ");
    if lines.iter().any(|line| line.starts_with(&taken)) {
        return sdp.to_owned();
    }
    let Some(start) = lines.iter().position(|line| line.starts_with("m=audio ")) else {
        return sdp.to_owned();
    };
    let end = lines[start + 1..]
        .iter()
        .position(|line| line.starts_with("m="))
        .map_or(lines.len(), |offset| start + 1 + offset);
    let Some(red) = lines[start..end].iter().find_map(|line| {
        let (payload, encoding) = line.strip_prefix("a=rtpmap:")?.split_once(' ')?;
        encoding
            .eq_ignore_ascii_case("red/48000/2")
            .then(|| payload.to_owned())
    }) else {
        return sdp.to_owned();
    };
    let media_line: Vec<&str> = lines[start].split(' ').collect();
    lines[start] = media_line
        .iter()
        .enumerate()
        .map(|(index, part)| {
            if index >= 3 && *part == red {
                TEAMS_RED_PAYLOAD
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    for line in &mut lines[start + 1..end] {
        for attribute in ["a=rtpmap:", "a=fmtp:", "a=rtcp-fb:"] {
            if let Some(rest) = line.strip_prefix(&format!("{attribute}{red} ")) {
                *line = format!("{attribute}{TEAMS_RED_PAYLOAD} {rest}");
            }
        }
    }
    lines.join(newline)
}

const TEAMS_RED_PAYLOAD: &str = "97";

pub fn parse(text: &str) -> Result<SessionDescription> {
    let mut session = Session::default();
    let mut media: Vec<Media> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let (kind, value) = line
            .split_once('=')
            .ok_or_else(|| Error::Sdp(format!("line without '=': {line}")))?;
        if kind == "m" {
            let mut parts = value.split(' ');
            let (Some(media_kind), Some(port), Some(proto)) =
                (parts.next(), parts.next(), parts.next())
            else {
                return Err(Error::Sdp(format!("short m-line: {line}")));
            };
            media.push(Media {
                kind: media_kind.to_owned(),
                port: port.to_owned(),
                proto: proto.to_owned(),
                formats: parts.map(str::to_owned).collect(),
                connection: None,
                bandwidths: Vec::new(),
                attributes: Vec::new(),
            });
            continue;
        }
        let attribute = || {
            let (name, value) = match value.split_once(':') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (value, None),
            };
            Attribute {
                name: name.to_owned(),
                value,
            }
        };
        match (media.last_mut(), kind) {
            (None, "v") => session.version = value.to_owned(),
            (None, "o") => session.origin = value.to_owned(),
            (None, "s") => session.name = value.to_owned(),
            (None, "c") => session.connection = Some(value.to_owned()),
            (None, "b") => session.bandwidths.push(value.to_owned()),
            (None, "t") => session.timing = value.to_owned(),
            (None, "a") => session.attributes.push(attribute()),
            (Some(current), "c") => current.connection = Some(value.to_owned()),
            (Some(current), "b") => current.bandwidths.push(value.to_owned()),
            (Some(current), "a") => current.attributes.push(attribute()),
            _ => {}
        }
    }
    Ok(SessionDescription { session, media })
}

fn session_rank(name: &str) -> usize {
    match name {
        "x-mediabw" => 0,
        "extmap-allow-mixed" => 1,
        "msid-semantic" => 2,
        "group" => 3,
        _ => 99,
    }
}

fn media_rank(name: &str) -> usize {
    match name {
        "x-multi-stream" => 0,
        "x-data-protocol" => 1,
        "x-signaling-fb" => 2,
        "x-ssrc-range" => 3,
        "x-source-streamid" => 4,
        "rtpmap" => 10,
        "fmtp" => 11,
        "rtcp" => 12,
        "rtcp-fb" => 13,
        "extmap" => 14,
        "extmap-allow-mixed" => 15,
        "setup" => 16,
        "mid" => 17,
        "msid" => 18,
        "ptime" => 19,
        "maxptime" => 20,
        "sendrecv" | "sendonly" | "recvonly" | "inactive" => 21,
        "ice-ufrag" => 22,
        "ice-pwd" => 23,
        "fingerprint" => 24,
        "candidate" => 25,
        "end-of-candidates" => 26,
        "ice-options" => 27,
        "ssrc" => 28,
        "ssrc-group" => 29,
        "rtcp-mux" => 30,
        "rtcp-rsize" => 31,
        "rid" => 32,
        "simulcast" => 33,
        "label" => 34,
        "sctp-port" => 35,
        "max-message-size" => 36,
        _ => 99,
    }
}

pub fn write(description: &SessionDescription) -> String {
    let session = &description.session;
    let mut lines = vec![
        format!("v={}", session.version),
        format!("o={}", session.origin),
        format!("s={}", session.name),
    ];
    lines.extend(
        session
            .connection
            .iter()
            .map(|connection| format!("c={connection}")),
    );
    lines.extend(
        session
            .bandwidths
            .iter()
            .map(|bandwidth| format!("b={bandwidth}")),
    );
    lines.push(format!("t={}", session.timing));
    let mut session_attributes: Vec<&Attribute> = session.attributes.iter().collect();
    session_attributes.sort_by_key(|attribute| session_rank(&attribute.name));
    lines.extend(session_attributes.into_iter().map(Attribute::render));
    for media in &description.media {
        let mut header = vec![media.kind.clone(), media.port.clone(), media.proto.clone()];
        header.extend(media.formats.iter().cloned());
        lines.push(format!("m={}", header.join(" ")));
        lines.extend(
            media
                .connection
                .iter()
                .map(|connection| format!("c={connection}")),
        );
        lines.extend(
            media
                .bandwidths
                .iter()
                .map(|bandwidth| format!("b={bandwidth}")),
        );
        let mut attributes: Vec<&Attribute> = media.attributes.iter().collect();
        attributes.sort_by_key(|attribute| media_rank(&attribute.name));
        lines.extend(attributes.into_iter().map(Attribute::render));
    }
    let mut text = lines.join("\r\n");
    text.push_str("\r\n");
    text
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineRole {
    MainAudio,
    MainVideo,
    ScreenShare,
    Data,
}

impl LineRole {
    fn label(self) -> &'static str {
        match self {
            LineRole::MainAudio => "main-audio",
            LineRole::MainVideo => "main-video",
            LineRole::ScreenShare => "applicationsharing-video",
            LineRole::Data => "data",
        }
    }

    fn stream_prefix(self) -> &'static str {
        match self {
            LineRole::MainAudio => "mainAudio",
            LineRole::MainVideo => "mainVideo",
            LineRole::ScreenShare => "applicationsharingVideo",
            LineRole::Data => "data",
        }
    }
}

/// Which browser m-lines play which Teams role.
/// `gallery_mids` / `fold_groups` collapse several browser mids into one Teams `x-multi-stream` line.
#[derive(Debug, Clone, Default)]
pub struct OfferPlan {
    pub screen_share_mids: Vec<String>,
    pub gallery_mids: Vec<String>,
    /// Each group is one Teams line; the last mid is the carrier written back to Teams.
    pub fold_groups: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignaledLine {
    pub browser_mids: Vec<String>,
    pub role: LineRole,
}

#[derive(Debug, Clone)]
pub struct SignaledOffer {
    pub sdp: String,
    pub lines: Vec<SignaledLine>,
}

/// Random numbers for SSRCs; injected so tests stay deterministic.
pub trait NumberSource {
    fn next_u32(&mut self) -> u32;
}

impl<F: FnMut() -> u32> NumberSource for F {
    fn next_u32(&mut self) -> u32 {
        self()
    }
}

/// Teams web filters the video codecs of every offer it sends to its
/// `allowedVideoCodecs`: H264, AV1 and rtx (`filterCodecsInSdp`). Lines that a
/// Teams offer created otherwise list every libwebrtc codec when we re-offer them.
pub fn to_teams_offer(
    browser_sdp: &str,
    plan: &OfferPlan,
    numbers: &mut impl NumberSource,
) -> Result<SignaledOffer> {
    let mut browser = parse(browser_sdp)?;
    browser.media.iter_mut().for_each(keep_offered_video_codecs);
    signal(browser, plan, false, numbers)
}

const OFFERED_VIDEO_CODECS: [&str; 2] = ["h264", "av1"];

fn keep_offered_video_codecs(media: &mut Media) {
    if media.kind != "video" || media.port == "0" {
        return;
    }
    let rtpmap = media.rtpmap();
    let codec = |payload: &str| {
        rtpmap
            .get(payload)
            .and_then(|encoding| encoding.split('/').next())
            .map(str::to_ascii_lowercase)
    };
    let primary: HashSet<String> = media
        .formats
        .iter()
        .filter(|payload| {
            codec(payload).is_some_and(|name| OFFERED_VIDEO_CODECS.contains(&name.as_str()))
        })
        .cloned()
        .collect();
    if primary.is_empty() {
        return;
    }
    let apt: HashMap<String, String> = media
        .values("fmtp")
        .filter_map(|value| {
            let (payload, parameters) = value.split_once(' ')?;
            let repaired = parameters
                .split(';')
                .find_map(|parameter| parameter.trim().strip_prefix("apt="))?;
            Some((payload.to_owned(), repaired.to_owned()))
        })
        .collect();
    let kept: HashSet<String> = media
        .formats
        .iter()
        .filter(|payload| {
            primary.contains(*payload)
                || (codec(payload).as_deref() == Some("rtx")
                    && apt
                        .get(*payload)
                        .is_some_and(|repaired| primary.contains(repaired)))
        })
        .cloned()
        .collect();
    media.formats.retain(|payload| kept.contains(payload));
    media
        .attributes
        .retain(|attribute| match attribute.name.as_str() {
            "rtpmap" | "fmtp" | "rtcp-fb" => attribute
                .value
                .as_deref()
                .and_then(|value| value.split(' ').next())
                .is_none_or(|payload| payload == "*" || kept.contains(payload)),
            _ => true,
        });
}

fn signal(
    browser: SessionDescription,
    plan: &OfferPlan,
    is_answer: bool,
    numbers: &mut impl NumberSource,
) -> Result<SignaledOffer> {
    let cname = browser
        .media
        .iter()
        .flat_map(|media| media.values("ssrc"))
        .find_map(|value| {
            value
                .split_once(" cname:")
                .map(|(_, cname)| cname.to_owned())
        })
        .unwrap_or_else(|| format!("{:08x}{:08x}", numbers.next_u32(), numbers.next_u32()));
    let fold_groups = effective_fold_groups(plan);
    let mut lines = Vec::new();
    let mut media = Vec::new();
    for source in &browser.media {
        let mid = source.mid().unwrap_or_default().to_owned();
        let fold_group = fold_groups
            .iter()
            .find(|group| group.iter().any(|entry| entry == &mid));
        let fold_carrier = fold_group.and_then(|group| group.last());
        if fold_group.is_some() && Some(&mid) != fold_carrier {
            continue;
        }
        let role = match source.kind.as_str() {
            "audio" => LineRole::MainAudio,
            "application" => LineRole::Data,
            _ if plan.screen_share_mids.contains(&mid) => LineRole::ScreenShare,
            _ => LineRole::MainVideo,
        };
        let multi_stream = fold_group.map(|group| group.len());
        let is_first = media.is_empty();
        let signaled = if source.port == "0" {
            signal_rejected_line(source, role, multi_stream)
        } else if role == LineRole::Data {
            signal_data_line(source, numbers)
        } else {
            signal_rtp_line(
                source,
                role,
                multi_stream,
                &cname,
                is_first,
                is_answer,
                numbers,
            )
        };
        media.push(signaled);
        lines.push(SignaledLine {
            browser_mids: match fold_group {
                Some(group) => group.clone(),
                None => vec![mid],
            },
            role,
        });
    }
    let mut session = browser.session.clone();
    session.bandwidths = vec![SESSION_BANDWIDTH.to_owned()];
    for attribute in &mut session.attributes {
        match attribute.name.as_str() {
            "msid-semantic" => attribute.value = Some(" WMS *".to_owned()),
            "group"
                if attribute
                    .value
                    .as_deref()
                    .is_some_and(|value| value.starts_with("BUNDLE")) =>
            {
                let mids: Vec<&str> = media
                    .iter()
                    .filter(|line| line.port != "0")
                    .filter_map(Media::mid)
                    .collect();
                attribute.value = Some(format!("BUNDLE {}", mids.join(" ")));
            }
            _ => {}
        }
    }
    let description = SessionDescription { session, media };
    Ok(SignaledOffer {
        sdp: write(&description),
        lines,
    })
}

fn signal_rejected_line(source: &Media, role: LineRole, multi_stream: Option<usize>) -> Media {
    let mut attributes = Vec::new();
    if let Some(count) = multi_stream {
        attributes.push(Attribute::new("x-multi-stream", format!("{count} 1 1 1")));
    }
    attributes.push(Attribute::new("mid", source.mid().unwrap_or_default()));
    attributes.push(Attribute::new("label", role.label()));
    // Teams `toMsSdp` strips disabled (`port == 0`) m-lines to type, port,
    // protocol, static payload, mid, and label (no `c=` and no `a=inactive`).
    let formats = match role {
        LineRole::MainVideo | LineRole::ScreenShare => vec!["34".to_owned()],
        LineRole::Data => vec!["127".to_owned()],
        LineRole::MainAudio => vec!["0".to_owned()],
    };
    Media {
        kind: if role == LineRole::Data {
            "x-data".to_owned()
        } else {
            source.kind.clone()
        },
        port: "0".to_owned(),
        proto: SIGNALED_PROTO.to_owned(),
        formats,
        connection: None,
        bandwidths: Vec::new(),
        attributes,
    }
}

fn signal_rtp_line(
    source: &Media,
    role: LineRole,
    multi_stream: Option<usize>,
    cname: &str,
    carries_candidate: bool,
    is_answer: bool,
    numbers: &mut impl NumberSource,
) -> Media {
    let mut media = source.clone();
    media.port = SIGNALED_PORT.to_owned();
    media.proto = SIGNALED_PROTO.to_owned();
    media.connection = Some(PLACEHOLDER_CONNECTION.to_owned());
    let rtpmap = source.rtpmap();
    let is_rtx = |payload: &str| {
        rtpmap
            .get(payload)
            .is_some_and(|encoding| encoding.starts_with("rtx/"))
    };
    let mid = source.mid().unwrap_or_default().to_owned();

    let mut attributes = Vec::new();
    if let Some(count) = multi_stream {
        attributes.push(Attribute::new("x-multi-stream", format!("{count} 1 1 1")));
    }
    attributes.push(Attribute::new(
        "x-signaling-fb",
        match role {
            LineRole::MainAudio => "* x-message app recv:dsh",
            _ => "* x-message app send:src recv:src,vc",
        },
    ));
    let simulcast = source.has("simulcast");
    let receive_only = source.direction() == Some("recvonly");
    // libwebrtc keeps the sender's SSRCs and msid when a sendrecv line is rewritten
    // to recvonly afterwards (e.g. a share line after our share stops). Signaling
    // them tells Teams we still present, causing it to withdraw its own share.
    let stale_send =
        receive_only && role != LineRole::MainAudio && multi_stream.is_none() && !simulcast;
    let browser_ssrcs: Vec<u32> = source
        .values("ssrc")
        .filter(|_| !stale_send)
        .filter_map(|value| value.split(' ').next()?.parse().ok())
        .collect();
    let (range, ssrc_lines, copy_ssrc_groups) = if multi_stream.is_some() {
        // Teams rejects x-ssrc-range / ssrc-group on x-multi-stream lines with SdpParsingFailure (301000).
        (
            None,
            vec![Attribute::new("ssrc", format!("1 cname:{cname}"))],
            false,
        )
    } else if let Some(&first) = browser_ssrcs.first() {
        let lines = source
            .values("ssrc")
            .map(|value| Attribute::new("ssrc", rewrite_ssrc_msid(value, &mid)))
            .collect();
        (Some((first, first)), lines, true)
    } else if simulcast {
        let base = numbers.next_u32();
        let lines = vec![Attribute::new(
            "ssrc",
            format!("{base} fake_attribute:fake_value"),
        )];
        (Some((base, base + SSRC_RANGE_SIZE - 1)), lines, false)
    } else if receive_only && role != LineRole::MainAudio {
        (
            Some((1, 1)),
            vec![Attribute::new("ssrc", format!("1 cname:{cname}"))],
            false,
        )
    } else {
        let base = numbers.next_u32();
        (
            Some((base, base)),
            vec![Attribute::new("ssrc", format!("{base} cname:{cname}"))],
            false,
        )
    };
    if let Some((first, last)) = range {
        attributes.push(Attribute::new("x-ssrc-range", format!("{first}-{last}")));
    }

    let video = source.kind == "video";
    let feedback_by_payload = feedback_by_payload(source);
    let shared_feedback = shared_feedback(&feedback_by_payload, source, &is_rtx);
    let mut fmtp: Vec<(usize, Attribute)> = Vec::new();
    for attribute in &source.attributes {
        let value = attribute.value.as_deref().unwrap_or_default();
        match attribute.name.as_str() {
            "ssrc" | "ssrc-group" | "rid" | "simulcast" | "rtcp-xr" | "rtcp-fb" | "candidate"
            | "end-of-candidates" => {}
            "msid" if stale_send => {}
            "rtpmap" => attributes.push(Attribute::new("rtpmap", signal_rtpmap(value))),
            "fmtp" => {
                let payload = value.split(' ').next().unwrap_or_default();
                let position = source
                    .formats
                    .iter()
                    .position(|format| format == payload)
                    .unwrap_or(usize::MAX);
                let is_opus = rtpmap
                    .get(payload)
                    .is_some_and(|encoding| encoding.to_ascii_lowercase().starts_with("opus/"));
                let is_h264 = rtpmap
                    .get(payload)
                    .is_some_and(|encoding| encoding.to_ascii_lowercase().starts_with("h264/"));
                let cleaned = if video {
                    let cleaned = without_fmtp_parameter(
                        &value.replace(";sps-pps-idr-in-keyframe=1", ""),
                        H264_SEND_START[0].0,
                    );
                    if role == LineRole::ScreenShare && is_h264 {
                        with_share_h264_receive_quality(&cleaned, is_answer)
                    } else {
                        cleaned
                    }
                } else if is_opus {
                    with_fmtp_parameters(value, &OPUS_RECEIVE_FULLBAND)
                } else {
                    value.to_owned()
                };
                fmtp.push((position, Attribute::new("fmtp", cleaned)));
            }
            "rtcp" => attributes.push(Attribute::new("rtcp", SIGNALED_PORT)),
            "extmap" => {
                if let Some(signaled) = signal_extmap(value) {
                    attributes.push(Attribute::new("extmap", signaled));
                }
            }
            _ => attributes.push(attribute.clone()),
        }
    }
    fmtp.sort_by_key(|(position, _)| *position);
    attributes.extend(fmtp.into_iter().map(|(_, attribute)| attribute));
    match shared_feedback {
        Some(feedback) => attributes.extend(
            feedback
                .iter()
                .map(|kind| Attribute::new("rtcp-fb", format!("* {kind}"))),
        ),
        None => attributes.extend(
            source
                .attributes
                .iter()
                .filter(|attribute| attribute.name == "rtcp-fb")
                .cloned(),
        ),
    }
    if carries_candidate {
        attributes.push(Attribute::new("candidate", PLACEHOLDER_CANDIDATE));
    }
    attributes.extend(ssrc_lines);
    if copy_ssrc_groups {
        attributes.extend(
            source
                .attributes
                .iter()
                .filter(|attribute| attribute.name == "ssrc-group")
                .cloned(),
        );
    }
    attributes.push(Attribute::new("label", role.label()));
    if !source.has("rtcp-mux") {
        attributes.push(Attribute::flag("rtcp-mux"));
    }
    media.attributes = attributes;
    media
}

fn rewrite_ssrc_msid(value: &str, mid: &str) -> String {
    match value.split_once(" msid:") {
        Some((ssrc, msid)) => {
            let stream = msid.split(' ').next().unwrap_or("-");
            format!("{ssrc} msid:{stream} {mid}")
        }
        None => value.to_owned(),
    }
}

fn signal_rtpmap(value: &str) -> String {
    match value.split_once(' ') {
        Some((payload, encoding)) if encoding.eq_ignore_ascii_case("red/48000/2") => {
            format!("{payload} RED/8000")
        }
        _ => value.to_owned(),
    }
}

fn signal_extmap(value: &str) -> Option<String> {
    let (identifier, uri) = value.split_once(' ')?;
    if DROPPED_EXTENSIONS.contains(&uri) {
        return None;
    }
    if BACKSLASHED_EXTENSIONS.contains(&uri) {
        return Some(format!("{identifier} {}", uri.replace('/', "\\")));
    }
    if uri == LAYERS_ALLOCATION {
        return Some(format!("{identifier} {uri}{NOT_ADVERTISED_SUFFIX}"));
    }
    Some(value.to_owned())
}

fn feedback_by_payload(source: &Media) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for value in source.values("rtcp-fb") {
        if let Some((payload, kind)) = value.split_once(' ') {
            map.entry(payload.to_owned())
                .or_default()
                .push(kind.to_owned());
        }
    }
    map
}

fn shared_feedback(
    by_payload: &HashMap<String, Vec<String>>,
    source: &Media,
    is_rtx: &impl Fn(&str) -> bool,
) -> Option<Vec<String>> {
    let mut codecs = source.formats.iter().filter(|payload| !is_rtx(payload));
    let first = by_payload.get(codecs.next()?)?;
    codecs
        .all(|payload| by_payload.get(payload) == Some(first))
        .then(|| first.clone())
}

fn signal_data_line(source: &Media, numbers: &mut impl NumberSource) -> Media {
    let ssrc = numbers.next_u32();
    let mut attributes = vec![
        Attribute::new("x-data-protocol", "sctp"),
        Attribute::new("x-ssrc-range", format!("{ssrc}-{ssrc}")),
        Attribute::new("rtpmap", "127 x-data/90000"),
        Attribute::new("rtpmap", "126 rtx/90000"),
        Attribute::new("fmtp", "126 apt=127"),
        Attribute::flag("sendrecv"),
        Attribute::flag("rtcp-mux"),
        Attribute::new("label", LineRole::Data.label()),
    ];
    attributes.extend(
        source
            .attributes
            .iter()
            .filter(|attribute| {
                !matches!(attribute.name.as_str(), "candidate" | "end-of-candidates")
            })
            .cloned(),
    );
    Media {
        kind: "x-data".to_owned(),
        port: SIGNALED_PORT.to_owned(),
        proto: SIGNALED_PROTO.to_owned(),
        formats: vec!["127".to_owned(), "126".to_owned()],
        connection: Some(PLACEHOLDER_CONNECTION.to_owned()),
        bandwidths: Vec::new(),
        attributes,
    }
}

pub fn to_browser_answer(
    teams_sdp: &str,
    offer: &SignaledOffer,
    browser_offer_sdp: &str,
) -> Result<String> {
    let answer = parse(teams_sdp)?;
    let browser_offer = parse(browser_offer_sdp)?;
    if answer.media.len() != offer.lines.len() {
        return Err(Error::Sdp(format!(
            "answer has {} m-lines, offer signaled {}",
            answer.media.len(),
            offer.lines.len()
        )));
    }
    let offered: HashMap<&str, &Media> = browser_offer
        .media
        .iter()
        .filter_map(|media| Some((media.mid()?, media)))
        .collect();
    let mut media = Vec::new();
    for (index, (teams_line, signaled)) in answer.media.iter().zip(&offer.lines).enumerate() {
        for (stream_index, browser_mid) in signaled.browser_mids.iter().enumerate() {
            let offered_line = offered
                .get(browser_mid.as_str())
                .ok_or_else(|| Error::Sdp(format!("offer has no mid {browser_mid}")))?;
            let section = if signaled.role == LineRole::Data {
                browser_data_line(teams_line, offered_line, &answer.session)
            } else {
                browser_rtp_line(
                    teams_line,
                    offered_line,
                    signaled,
                    stream_index,
                    index == 0,
                    &answer.session,
                )
            };
            media.push(section);
        }
    }
    let mut session = answer.session.clone();
    session
        .attributes
        .retain(|attribute| attribute.name.starts_with("x-"));
    session
        .attributes
        .push(Attribute::flag("extmap-allow-mixed"));
    session
        .attributes
        .push(Attribute::new("msid-semantic", " WMS *"));
    session.attributes.push(Attribute::new(
        "group",
        bundle_group(media.iter().map(|line| (line.port.as_str(), line.mid()))),
    ));
    Ok(write(&SessionDescription { session, media }))
}

fn bundle_group<'a>(lines: impl Iterator<Item = (&'a str, Option<&'a str>)>) -> String {
    let mids: Vec<&str> = lines
        .filter(|(port, _)| *port != "0")
        .filter_map(|(_, mid)| mid)
        .collect();
    format!("BUNDLE {}", mids.join(" "))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamLine {
    pub mid: String,
    pub browser_mid: String,
    pub role: LineRole,
    pub source_stream_id: Option<u32>,
}

pub fn stream_lines(teams_sdp: &str, lines: &[SignaledLine]) -> Result<Vec<StreamLine>> {
    let teams = parse(teams_sdp)?;
    if teams.media.len() != lines.len() {
        return Err(Error::Sdp(format!(
            "sdp has {} m-lines, {} were signaled",
            teams.media.len(),
            lines.len()
        )));
    }
    let mut streams = Vec::new();
    for (media, line) in teams.media.iter().zip(lines) {
        let source_stream_id = media
            .value("x-source-streamid")
            .and_then(|value| value.trim().parse().ok());
        let mid = media.mid().unwrap_or_default().to_owned();
        match line.browser_mids.as_slice() {
            [browser_mid] => streams.push(StreamLine {
                mid,
                browser_mid: browser_mid.clone(),
                role: line.role,
                source_stream_id,
            }),
            folded => {
                let last = folded.len().saturating_sub(1);
                streams.extend(folded.iter().enumerate().map(|(index, browser_mid)| {
                    StreamLine {
                        mid: mid.clone(),
                        browser_mid: browser_mid.clone(),
                        role: line.role,
                        source_stream_id: (line.role == LineRole::ScreenShare && index == last)
                            .then_some(source_stream_id)
                            .flatten(),
                    }
                }))
            }
        }
    }
    Ok(streams)
}

fn transport_attributes(teams_line: &Media, session: &Session) -> Vec<Attribute> {
    ["setup", "ice-ufrag", "ice-pwd", "fingerprint"]
        .into_iter()
        .filter_map(|name| {
            teams_line
                .attributes
                .iter()
                .chain(&session.attributes)
                .find(|attribute| attribute.name == name)
                .cloned()
        })
        .collect()
}

/// What the voice gets on any connection. `voice_bitrate` raises it on a good one.
pub(crate) const VOICE_BITRATE: u64 = 48_000;
const OPUS_SEND_QUALITY: [(&str, &str); 3] = [
    ("maxaveragebitrate", "48000"),
    ("maxplaybackrate", "48000"),
    ("useinbandfec", "1"),
];

const OPUS_RECEIVE_FULLBAND: [(&str, &str); 2] = [
    ("maxplaybackrate", "48000"),
    ("sprop-maxcapturerate", "48000"),
];

/// libwebrtc sizes its Opus encoder from these remote fmtp parameters; without them it picks its own
/// bitrate and sends no in-band FEC. Teams answers Opus with `usedtx=1` at most.
pub(crate) fn with_opus_send_quality(fmtp: &str) -> String {
    with_fmtp_parameters(fmtp, &OPUS_SEND_QUALITY)
}

/// libwebrtc starts its bandwidth estimate at 300 kbit/s, which opens a 720p camera at 320x180.
const H264_SEND_START: [(&str, &str); 1] = [("x-google-start-bitrate", "1500")];
const H264_PROFILE_LEVEL_ID: &str = "profile-level-id=";
const SHARE_H264_MIN_LEVEL: u8 = 0x28;
const SHARE_H264_RECEIVE: [(&str, &str); 3] = [
    ("max-fs", "8160"),
    ("max-mbps", "135000"),
    ("max-fps", "1500"),
];

/// Advertises 1080p15 H.264 receive capability on outgoing `applicationsharing-video` lines,
/// matching `TsCalling` and `video_layout::SCREEN_REQUEST`. Without `max-fs=8160` and Level >= 4.0
/// (`28`), Teams Desktop caps incoming 1:1 screen shares at 720p (Level 3.1). Per RFC 6184
/// Section 8.2.2, answers raise `profile-level-id` only when `level-asymmetry-allowed=1`.
fn with_share_h264_receive_quality(fmtp: &str, is_answer: bool) -> String {
    let raised = if !is_answer || allows_level_asymmetry(fmtp) {
        with_h264_min_level(fmtp, SHARE_H264_MIN_LEVEL)
    } else {
        fmtp.to_owned()
    };
    with_fmtp_parameters(&raised, &SHARE_H264_RECEIVE)
}

fn allows_level_asymmetry(fmtp: &str) -> bool {
    fmtp.split_once(' ').is_some_and(|(_, parameters)| {
        parameters
            .split(';')
            .any(|parameter| parameter.trim() == "level-asymmetry-allowed=1")
    })
}

/// Only touches H264 lines, the sole codec here that carries a `profile-level-id`.
fn with_h264_send_quality(fmtp: &str) -> String {
    if !fmtp.contains(H264_PROFILE_LEVEL_ID) {
        return fmtp.to_owned();
    }
    with_fmtp_parameters(&with_full_hd_level(fmtp), &H264_SEND_START)
}

/// Teams answers a level below the frame size its own `max-fs` and `max-mbps` allow, and the
/// encoder stalls on every layer larger than that level. The explicit limits are what the peer
/// can really receive. The level is never lowered, and an answer without both limits stays as it is.
fn with_full_hd_level(fmtp: &str) -> String {
    let limit = |name: &str| {
        fmtp.split([' ', ';'])
            .find_map(|parameter| parameter.strip_prefix(name)?.strip_prefix('='))
            .and_then(|value| value.parse::<u32>().ok())
    };
    let (Some(max_fs), Some(max_mbps)) = (limit("max-fs"), limit("max-mbps")) else {
        return fmtp.to_owned();
    };
    let Some(needed) = h264_level_for(max_fs, max_mbps) else {
        return fmtp.to_owned();
    };
    with_h264_min_level(fmtp, needed)
}

/// Raises the level byte (last 2 hex digits) of `profile-level-id=` to at least `min_level`,
/// preserving the profile-iop bytes (first 4 hex digits). Leaves `fmtp` unchanged when
/// `profile-level-id` is absent, malformed, or already at least `min_level`.
fn with_h264_min_level(fmtp: &str, min_level: u8) -> String {
    let Some((payload, parameters)) = fmtp.split_once(' ') else {
        return fmtp.to_owned();
    };
    let base = payload.len() + 1;
    let mut offset = 0;
    for parameter in parameters.split(';') {
        let trimmed_leading = parameter.len() - parameter.trim_start().len();
        let trimmed = parameter.trim();
        if let Some(id) = trimmed.strip_prefix(H264_PROFILE_LEVEL_ID) {
            if id.len() == 6
                && id.bytes().all(|byte| byte.is_ascii_hexdigit())
                && let Ok(current) = u8::from_str_radix(&id[4..6], 16)
                && current < min_level
            {
                let level_start = base + offset + trimmed_leading + H264_PROFILE_LEVEL_ID.len() + 4;
                let mut raised = fmtp.to_owned();
                raised.replace_range(level_start..level_start + 2, &format!("{min_level:02x}"));
                return raised;
            }
            return fmtp.to_owned();
        }
        offset += parameter.len() + 1;
    }
    fmtp.to_owned()
}

/// H.264 Table A-1, lowest level whose MaxFS and MaxMBPS cover the peer limits.
fn h264_level_for(max_fs: u32, max_mbps: u32) -> Option<u8> {
    const LEVELS: [(u8, u32, u32); 16] = [
        (0x0a, 99, 1_485),
        (0x0b, 396, 3_000),
        (0x0c, 396, 6_000),
        (0x0d, 396, 11_880),
        (0x14, 396, 11_880),
        (0x15, 792, 19_800),
        (0x16, 1_620, 20_250),
        (0x1e, 1_620, 40_500),
        (0x1f, 3_600, 108_000),
        (0x20, 5_120, 216_000),
        (0x28, 8_192, 245_760),
        (0x29, 8_192, 245_760),
        (0x2a, 8_704, 522_240),
        (0x32, 22_080, 589_824),
        (0x33, 36_864, 983_040),
        (0x34, 36_864, 2_073_600),
    ];
    LEVELS
        .into_iter()
        .find(|(_, fs, mbps)| *fs >= max_fs && *mbps >= max_mbps)
        .map(|(level, _, _)| level)
}

fn without_fmtp_parameter(fmtp: &str, name: &str) -> String {
    let Some((payload, parameters)) = fmtp.split_once(' ') else {
        return fmtp.to_owned();
    };
    let kept: Vec<&str> = parameters
        .split(';')
        .filter(|parameter| parameter.split('=').next() != Some(name))
        .collect();
    format!("{payload} {}", kept.join(";"))
}

fn with_fmtp_parameters(fmtp: &str, parameters: &[(&str, &str)]) -> String {
    let mut value = fmtp.to_owned();
    for &(name, setting) in parameters {
        if value
            .split([' ', ';'])
            .any(|parameter| parameter.split('=').next() == Some(name))
        {
            continue;
        }
        if !value.ends_with(' ') {
            value.push(if value.contains(' ') { ';' } else { ' ' });
        }
        value.push_str(&format!("{name}={setting}"));
    }
    value
}

fn browser_rtp_line(
    teams_line: &Media,
    offered: &Media,
    signaled: &SignaledLine,
    stream_index: usize,
    carries_candidates: bool,
    session: &Session,
) -> Media {
    let offered_rtpmap = offered.rtpmap();
    let offered_codecs: HashMap<String, String> = offered_rtpmap
        .values()
        .filter_map(|encoding| {
            let (name, rest) = encoding.split_once('/')?;
            Some((name.to_ascii_lowercase(), rest.to_owned()))
        })
        .collect();
    let answer_rtpmap = teams_line.rtpmap();
    let kept: Vec<String> = teams_line
        .formats
        .iter()
        .filter(|payload| {
            answer_rtpmap
                .get(*payload)
                .and_then(|encoding| encoding.split('/').next())
                .is_some_and(|name| offered_codecs.contains_key(&name.to_ascii_lowercase()))
        })
        .cloned()
        .collect();
    let kept_set: HashSet<&str> = kept.iter().map(String::as_str).collect();
    let payload_of = |value: &str| value.split(' ').next().unwrap_or_default().to_owned();
    let codec_payload = |codec: &str| {
        kept.iter().find(|payload| {
            answer_rtpmap.get(*payload).is_some_and(|encoding| {
                encoding
                    .to_ascii_lowercase()
                    .starts_with(&format!("{codec}/"))
            })
        })
    };

    let mut attributes = Vec::new();
    attributes.extend(
        teams_line
            .values("x-source-streamid")
            .map(|value| Attribute::new("x-source-streamid", value)),
    );
    for value in teams_line.values("rtpmap") {
        let payload = payload_of(value);
        if !kept_set.contains(payload.as_str()) {
            continue;
        }
        let encoding = answer_rtpmap.get(&payload).cloned().unwrap_or_default();
        let name = encoding.split('/').next().unwrap_or_default();
        let offered_rest = offered_codecs.get(&name.to_ascii_lowercase());
        let rewritten = match offered_rest {
            Some(rest) if name.eq_ignore_ascii_case("red") => format!("{payload} {name}/{rest}"),
            _ => value.to_owned(),
        };
        attributes.push(Attribute::new("rtpmap", rewritten));
    }
    let mut fmtp_payloads = HashSet::new();
    for value in teams_line.values("fmtp") {
        let payload = payload_of(value);
        if !kept_set.contains(payload.as_str()) {
            continue;
        }
        let cleaned = value
            .split(';')
            .filter(|parameter| !parameter.starts_with("rtx-time="))
            .collect::<Vec<_>>()
            .join(";");
        let is_opus = codec_payload("opus").is_some_and(|opus| *opus == payload);
        fmtp_payloads.insert(payload);
        attributes.push(Attribute::new(
            "fmtp",
            if is_opus {
                with_opus_send_quality(&cleaned)
            } else {
                with_h264_send_quality(&cleaned)
            },
        ));
    }
    if let Some(opus) = codec_payload("opus").filter(|payload| !fmtp_payloads.contains(*payload)) {
        attributes.push(Attribute::new(
            "fmtp",
            with_opus_send_quality(&format!("{opus} usedtx=1")),
        ));
    }
    if let (Some(red), Some(opus)) = (codec_payload("red"), codec_payload("opus"))
        && !fmtp_payloads.contains(red)
    {
        attributes.push(Attribute::new("fmtp", format!("{red} {opus}/{opus}")));
    }
    attributes.extend(
        teams_line
            .values("rtcp")
            .map(|value| Attribute::new("rtcp", value)),
    );
    let answer_feedback: Vec<&str> = teams_line
        .values("rtcp-fb")
        .filter(|value| !value.contains("x-message"))
        .collect();
    if answer_feedback.is_empty() && !teams_line.has("rtcp-fb") {
        attributes.extend(
            offered
                .values("rtcp-fb")
                .filter(|value| kept_set.contains(payload_of(value).as_str()))
                .map(|value| Attribute::new("rtcp-fb", value)),
        );
    } else {
        attributes.extend(
            answer_feedback
                .into_iter()
                .map(|value| Attribute::new("rtcp-fb", value)),
        );
    }
    for value in teams_line.values("extmap") {
        let restored = value.replace('\\', "/").replace(NOT_ADVERTISED_SUFFIX, "");
        attributes.push(Attribute::new("extmap", restored));
    }
    attributes.extend(transport_attributes(teams_line, session));
    attributes.push(Attribute::new("mid", offered.mid().unwrap_or_default()));
    attributes.extend(
        teams_line
            .values("ptime")
            .map(|value| Attribute::new("ptime", value)),
    );
    if let Some(direction) = teams_line.direction() {
        attributes.push(Attribute::flag(direction));
    }
    if carries_candidates {
        attributes.extend(
            teams_line
                .values("candidate")
                .chain(teams_line.values("x-candidate-ipv6"))
                .map(|value| Attribute::new("candidate", browser_candidate(value))),
        );
    }
    if signaled.role == LineRole::ScreenShare && has_share_ranges(teams_line) {
        if let Some((primary, rtx)) =
            folded_share_ssrcs(teams_line, stream_index, signaled.browser_mids.len())
        {
            attributes.extend(ssrc_attributes(primary, rtx, signaled.role));
        }
    } else {
        attributes.extend(stream_ssrc_attributes(
            teams_line,
            stream_index as u32,
            signaled.role,
        ));
    }
    attributes.push(Attribute::flag("rtcp-mux"));
    if teams_line.has("rtcp-rsize") {
        attributes.push(Attribute::flag("rtcp-rsize"));
    }
    if let Some(simulcast) = offered
        .value("simulcast")
        .and_then(|value| value.strip_prefix("send "))
    {
        let rids: Vec<String> = simulcast
            .split(';')
            .map(|rid| rid.trim_start_matches('~').to_owned())
            .collect();
        attributes.extend(
            rids.iter()
                .map(|rid| Attribute::new("rid", format!("{rid} recv"))),
        );
        attributes.push(Attribute::new(
            "simulcast",
            format!("recv {}", rids.join(";")),
        ));
    }
    // A rejected line still needs a format. Teams rejects with a static payload
    // such as `34` that has no rtpmap, so fall back to the offered payload.
    let formats = if kept.is_empty() && teams_line.port == "0" {
        offered.formats.iter().take(1).cloned().collect()
    } else {
        kept
    };
    Media {
        kind: offered.kind.clone(),
        port: teams_line.port.clone(),
        proto: offered.proto.clone(),
        formats,
        connection: teams_line
            .connection
            .clone()
            .or_else(|| session.connection.clone())
            .or_else(|| {
                (teams_line.port == "0")
                    .then(|| offered.connection.clone())
                    .flatten()
            }),
        bandwidths: teams_line.bandwidths.clone(),
        attributes,
    }
}

fn stream_ssrc_attributes(teams_line: &Media, stream_index: u32, role: LineRole) -> Vec<Attribute> {
    let (Some(primary), retransmission) = stream_ssrcs(teams_line, stream_index) else {
        return Vec::new();
    };
    ssrc_attributes(primary, retransmission, role)
}

fn ssrc_attributes(primary: u32, retransmission: Option<u32>, role: LineRole) -> Vec<Attribute> {
    let stream = format!("{}-{primary}", role.stream_prefix());
    let mut attributes = Vec::new();
    for ssrc in [Some(primary), retransmission].into_iter().flatten() {
        attributes.push(Attribute::new(
            "ssrc",
            format!("{ssrc} cname:{}", stream_cname(primary)),
        ));
        attributes.push(Attribute::new(
            "ssrc",
            format!("{ssrc} msid:{stream} {stream}"),
        ));
    }
    if let Some(retransmission) = retransmission {
        attributes.push(Attribute::new(
            "ssrc-group",
            format!("FID {primary} {retransmission}"),
        ));
    }
    attributes
}

fn stream_cname(primary: u32) -> String {
    format!("teams{primary}")
}

fn stream_ssrcs(teams_line: &Media, stream_index: u32) -> (Option<u32>, Option<u32>) {
    let offset = stream_index * SSRC_RANGE_SIZE;
    if let Some(group) = teams_line
        .value("ssrc-group")
        .and_then(|value| value.strip_prefix("FID "))
    {
        let mut ssrcs = group
            .split(' ')
            .filter_map(|value| value.parse::<u32>().ok());
        let primary = ssrcs.next().map(|ssrc| ssrc + offset);
        return (primary, ssrcs.next().map(|ssrc| ssrc + offset));
    }
    let first = teams_line
        .value("x-ssrc-range")
        .and_then(|range| range.split('-').next()?.parse::<u32>().ok())
        .map(|ssrc| ssrc + offset);
    (first, None)
}

fn browser_candidate(value: &str) -> String {
    let mut parts: Vec<&str> = value.split(' ').collect();
    if let Some(position) = parts.iter().position(|part| *part == "MTURNID") {
        parts.truncate(position);
    }
    let tcp_type = match parts
        .get(2)
        .map(|transport| transport.to_ascii_lowercase())
        .as_deref()
    {
        Some("tcp-pass") => Some("passive"),
        Some("tcp-act") => Some("active"),
        Some("tcp-so") => Some("so"),
        _ => None,
    };
    if tcp_type.is_some() {
        parts[2] = "tcp";
    }
    let mut candidate = parts.join(" ");
    if let Some(tcp_type) = tcp_type {
        candidate.push_str(" tcptype ");
        candidate.push_str(tcp_type);
    }
    candidate
}

fn browser_data_line(teams_line: &Media, offered: &Media, session: &Session) -> Media {
    let mut attributes = Vec::new();
    attributes.extend(
        teams_line
            .values("x-source-streamid")
            .map(|value| Attribute::new("x-source-streamid", value)),
    );
    attributes.extend(transport_attributes(teams_line, session));
    attributes.push(Attribute::new("mid", offered.mid().unwrap_or_default()));
    attributes.extend(
        offered
            .values("sctp-port")
            .map(|value| Attribute::new("sctp-port", value)),
    );
    Media {
        kind: offered.kind.clone(),
        port: teams_line.port.clone(),
        proto: offered.proto.clone(),
        formats: offered.formats.clone(),
        connection: teams_line
            .connection
            .clone()
            .or_else(|| session.connection.clone())
            .or_else(|| {
                (teams_line.port == "0")
                    .then(|| offered.connection.clone())
                    .flatten()
            }),
        bandwidths: Vec::new(),
        attributes,
    }
}

const BROWSER_PORT: &str = "9";
const BROWSER_PROTO: &str = "UDP/TLS/RTP/SAVPF";
const BROWSER_CONNECTION: &str = "IN IP4 0.0.0.0";
const BROWSER_RTCP: &str = "9 IN IP4 0.0.0.0";
const BROWSER_DATA_PROTO: &str = "UDP/DTLS/SCTP";
const BROWSER_DATA_FORMAT: &str = "webrtc-datachannel";
const SCTP_PORT: &str = "5000";
const SCTP_MAX_MESSAGE_SIZE: &str = "262144";
const PLACEHOLDER_CANDIDATE_TAIL: &str = " 1234 typ host";
const TEAMS_ONLY_ATTRIBUTES: [&str; 6] = [
    "x-multi-stream",
    "x-signaling-fb",
    "x-ssrc-range",
    "x-source-streamid",
    "x-data-protocol",
    "label",
];
const TRANSPORT_ATTRIBUTES: [&str; 5] = [
    "setup",
    "ice-ufrag",
    "ice-pwd",
    "fingerprint",
    "ice-options",
];

/// A Teams offer translated for libwebrtc; `lines` remembers which browser mids each signaled line stands for.
#[derive(Debug, Clone)]
pub struct RemoteOffer {
    pub browser_sdp: String,
    pub lines: Vec<SignaledLine>,
}

impl RemoteOffer {
    pub fn plan(&self) -> OfferPlan {
        let mut plan = OfferPlan::default();
        for line in &self.lines {
            match line.role {
                LineRole::ScreenShare => plan
                    .screen_share_mids
                    .extend(line.browser_mids.iter().cloned()),
                _ => {}
            }
            if line.browser_mids.len() > 1 {
                plan.gallery_mids.extend(line.browser_mids.iter().cloned());
                plan.fold_groups.push(line.browser_mids.clone());
            }
        }
        plan
    }
}

fn effective_fold_groups(plan: &OfferPlan) -> Vec<Vec<String>> {
    if !plan.fold_groups.is_empty() {
        return plan.fold_groups.clone();
    }
    if plan.gallery_mids.len() > 1 {
        vec![plan.gallery_mids.clone()]
    } else {
        Vec::new()
    }
}

fn role_of_teams_line(line: &Media) -> LineRole {
    match line.value("label") {
        Some("main-audio") => LineRole::MainAudio,
        Some("main-video") => LineRole::MainVideo,
        Some("applicationsharing-video") => LineRole::ScreenShare,
        Some("data") => LineRole::Data,
        _ => match line.kind.as_str() {
            "audio" => LineRole::MainAudio,
            "x-data" | "application" => LineRole::Data,
            _ => LineRole::MainVideo,
        },
    }
}

/// Prefer adjacent numeric mids. Both naming schemes must avoid all offered
/// mids (including later lines) and the mids allocated to earlier groups.
fn folded_mids(carrier: &str, count: usize, taken: &[String]) -> Vec<String> {
    let extra = count - 1;
    let below = carrier.parse::<usize>().ok().and_then(|last| {
        let start = last.checked_sub(extra)?;
        Some((start..last).map(|mid| mid.to_string()).collect::<Vec<_>>())
    });
    let mut mids = below
        .filter(|mids| mids.iter().all(|mid| !taken.contains(mid)))
        .unwrap_or_else(|| {
            (0..)
                .map(|index| format!("{carrier}-{index}"))
                .filter(|mid| !taken.contains(mid))
                .take(extra)
                .collect()
        });
    mids.push(carrier.to_owned());
    mids
}

pub fn from_teams_offer(teams_sdp: &str) -> Result<RemoteOffer> {
    translate_offer(teams_sdp, None)
}

// Bound the extra sections across the whole offer, including gallery lines.
// Leave room for several galleries beyond our nine normal receive slots.
const MAX_EXTRA_SECTIONS: usize = 64;

fn browser_kind_of(teams_kind: &str) -> &str {
    match teams_kind {
        "x-data" | "application" => "application",
        other => other,
    }
}

fn previous_slot_carrier(
    source: &Media,
    browser_index: usize,
    previous_slots: &[(String, String)],
    previous: Option<&OfferPlan>,
    taken: &[String],
) -> Option<String> {
    let (prev_kind, prev_mid) = previous_slots.get(browser_index)?;
    if prev_kind != browser_kind_of(&source.kind) {
        return None;
    }
    if let Some(plan) = previous {
        for group in effective_fold_groups(plan) {
            if group.iter().any(|mid| mid == prev_mid) {
                if group.first() == Some(prev_mid) && group.iter().all(|mid| !taken.contains(mid)) {
                    return group.last().cloned();
                }
                return None;
            }
        }
    }
    (!taken.contains(prev_mid)).then(|| prev_mid.clone())
}

fn unused_previous_share_carrier(plan: &OfferPlan, taken: &[String]) -> Option<String> {
    let fold_groups = effective_fold_groups(plan);
    plan.screen_share_mids
        .iter()
        .find(|mid| {
            if taken.contains(*mid) {
                return false;
            }
            match fold_groups
                .iter()
                .find(|group| group.iter().any(|entry| entry == *mid))
            {
                Some(group) => {
                    group.last() == Some(*mid) && group.iter().all(|entry| !taken.contains(entry))
                }
                None => true,
            }
        })
        .cloned()
}

fn unused_previous_fold_carrier(plan: &OfferPlan, taken: &[String]) -> Option<String> {
    effective_fold_groups(plan)
        .into_iter()
        .find(|group| group.iter().all(|mid| !taken.contains(mid)))
        .and_then(|group| group.last().cloned())
}

pub(crate) fn translate_offer(
    teams_sdp: &str,
    previous: Option<&OfferPlan>,
) -> Result<RemoteOffer> {
    translate_offer_with_slots(teams_sdp, previous, None)
}

pub(crate) fn translate_offer_with_slots(
    teams_sdp: &str,
    previous: Option<&OfferPlan>,
    previous_browser_sdp: Option<&str>,
) -> Result<RemoteOffer> {
    let teams = parse(teams_sdp)?;
    let previous_slots: Vec<(String, String)> = previous_browser_sdp
        .and_then(|sdp| parse(sdp).ok())
        .map(|parsed| {
            parsed
                .media
                .into_iter()
                .filter_map(|line| {
                    let mid = line.mid()?.to_owned();
                    Some((line.kind, mid))
                })
                .collect()
        })
        .unwrap_or_default();
    let mut remaining = MAX_EXTRA_SECTIONS;
    let mut media = Vec::new();
    let mut lines = Vec::new();
    let mut taken: Vec<String> = teams
        .media
        .iter()
        .filter_map(|line| line.mid().map(str::to_owned))
        .collect();
    for source in &teams.media {
        let mut role = role_of_teams_line(source);
        // A renegotiation can append a video m-line with no `a=mid`, or reject a
        // previously negotiated line (such as a stopped direct 1:1 screen share)
        // without repeating `a=mid`. Reuse the previously negotiated mid when one
        // matches; otherwise mint a free one so libwebrtc does not see an empty mid.
        let labeled = source.mid().filter(|mid| !mid.is_empty());
        let unlabeled = labeled.is_none();
        let mut reused_share = false;
        let carrier = labeled.map(str::to_owned).unwrap_or_else(|| {
            if source.port == "0" {
                if let Some(mid) =
                    previous_slot_carrier(source, media.len(), &previous_slots, previous, &taken)
                {
                    if source.kind == "video"
                        && source.value("label").is_none()
                        && previous.is_some_and(|plan| plan.screen_share_mids.contains(&mid))
                    {
                        reused_share = true;
                    }
                    return mid;
                }
                if source.kind == "video"
                    && (role == LineRole::ScreenShare || source.value("label").is_none())
                    && let Some(plan) = previous
                    && let Some(mid) = unused_previous_share_carrier(plan, &taken)
                {
                    reused_share = true;
                    return mid;
                }
                if source.kind == "video"
                    && source.value("label").is_none()
                    && let Some(plan) = previous
                    && let Some(mid) = unused_previous_fold_carrier(plan, &taken)
                {
                    return mid;
                }
            }
            (lines.len()..)
                .map(|index| format!("extra-{index}"))
                .find(|mid| !taken.contains(mid))
                .unwrap_or_default()
        });
        if reused_share
            || (source.port == "0"
                && source.kind == "video"
                && source.value("label").is_none()
                && previous.is_some_and(|plan| plan.screen_share_mids.contains(&carrier)))
        {
            role = LineRole::ScreenShare;
        }
        let ranged_share = role == LineRole::ScreenShare && has_share_ranges(source);
        let folded = (source.port != "0")
            .then(|| {
                source
                    .value("x-multi-stream")
                    .and_then(|value| value.split_ascii_whitespace().next()?.parse::<usize>().ok())
                    .filter(|count| *count > 1)
                    .filter(|_| role != LineRole::ScreenShare || ranged_share)
            })
            .flatten();
        // A reoffer may change the SSRC ranges, but adding sections before
        // an existing carrier would move it and every subsequent m-line.
        let negotiated = previous.filter(|plan| {
            (role == LineRole::ScreenShare && plan.screen_share_mids.contains(&carrier))
                || (source.port == "0"
                    && effective_fold_groups(plan)
                        .iter()
                        .any(|group| group.last() == Some(&carrier)))
        });
        let group = negotiated.and_then(|plan| {
            effective_fold_groups(plan)
                .into_iter()
                .find(|group| group.last() == Some(&carrier))
        });
        let count = if negotiated.is_some() {
            group.as_ref().map_or(1, Vec::len)
        } else {
            folded.unwrap_or(1)
        };
        remaining = remaining
            .checked_sub(count - 1)
            .ok_or_else(|| Error::Sdp("too many folded media sections".into()))?;
        let mids = match group {
            Some(group) => group,
            None if count > 1 => folded_mids(&carrier, count, &taken),
            None => vec![carrier.clone()],
        };
        taken.extend(mids.iter().cloned());
        for (index, mid) in mids.iter().enumerate() {
            let converted = if role == LineRole::Data {
                browser_data_from_teams(source, mid, &teams.session)
            } else {
                browser_rtp_from_teams(
                    source,
                    mid,
                    role,
                    // If a folded share becomes plain again, only the carrier
                    // takes its explicit SSRCs. Keep the other slots empty.
                    (ranged_share || folded.is_some() || index + 1 < count)
                        .then_some((index, count)),
                    index == 0 && lines.is_empty(),
                    &teams.session,
                )
            };
            media.push(converted);
        }
        if unlabeled {
            let secured = source
                .attributes
                .iter()
                .chain(&teams.session.attributes)
                .any(|attribute| attribute.name == "fingerprint");
            if source.port == "0" || !secured {
                for line in media.iter_mut().rev().take(mids.len()) {
                    line.port = "0".to_owned();
                }
            }
        }
        lines.push(SignaledLine {
            browser_mids: mids,
            role,
        });
    }
    fill_missing_transport(&mut media);
    let mut session = teams.session.clone();
    session.bandwidths.clear();
    session.connection = None;
    session.attributes.retain(|attribute| {
        matches!(
            attribute.name.as_str(),
            "extmap-allow-mixed" | "msid-semantic"
        )
    });
    session.attributes.push(Attribute::new(
        "group",
        bundle_group(media.iter().map(|line| (line.port.as_str(), line.mid()))),
    ));
    Ok(RemoteOffer {
        browser_sdp: write(&SessionDescription { session, media }),
        lines,
    })
}

/// Bundled m-lines often omit ICE and the fingerprint; libwebrtc still requires
/// them on every non-rejected line. Copy them from the first line that has them.
fn fill_missing_transport(media: &mut [Media]) {
    let donor = media.iter().find_map(|line| {
        let fingerprint = line.value("fingerprint")?.to_owned();
        Some((
            fingerprint,
            line.value("setup").map(str::to_owned),
            line.value("ice-ufrag").map(str::to_owned),
            line.value("ice-pwd").map(str::to_owned),
        ))
    });
    let Some((fingerprint, setup, ufrag, pwd)) = donor else {
        return;
    };
    for line in media.iter_mut() {
        if line.port == "0" {
            continue;
        }
        if !line.has("fingerprint") {
            line.attributes
                .push(Attribute::new("fingerprint", fingerprint.clone()));
        }
        if let Some(setup) = &setup
            && !line.has("setup")
        {
            line.attributes.push(Attribute::new("setup", setup.clone()));
        }
        if let Some(ufrag) = &ufrag
            && !line.has("ice-ufrag")
        {
            line.attributes
                .push(Attribute::new("ice-ufrag", ufrag.clone()));
        }
        if let Some(pwd) = &pwd
            && !line.has("ice-pwd")
        {
            line.attributes.push(Attribute::new("ice-pwd", pwd.clone()));
        }
    }
}

fn transport_from_teams(source: &Media, session: &Session) -> Vec<Attribute> {
    TRANSPORT_ATTRIBUTES
        .iter()
        .filter_map(|name| {
            source
                .attributes
                .iter()
                .chain(&session.attributes)
                .find(|attribute| attribute.name == *name)
                .cloned()
        })
        .collect()
}

fn browser_data_from_teams(source: &Media, mid: &str, session: &Session) -> Media {
    let mut attributes = transport_from_teams(source, session);
    attributes.push(Attribute::new("mid", mid));
    if source.port == "0" {
        attributes.push(Attribute::flag("inactive"));
    } else {
        attributes.push(Attribute::new("sctp-port", SCTP_PORT));
        attributes.push(Attribute::new("max-message-size", SCTP_MAX_MESSAGE_SIZE));
    }
    Media {
        kind: "application".to_owned(),
        port: if source.port == "0" {
            "0".to_owned()
        } else {
            BROWSER_PORT.to_owned()
        },
        proto: BROWSER_DATA_PROTO.to_owned(),
        formats: vec![BROWSER_DATA_FORMAT.to_owned()],
        connection: Some(BROWSER_CONNECTION.to_owned()),
        bandwidths: Vec::new(),
        attributes,
    }
}

fn browser_rtp_from_teams(
    source: &Media,
    mid: &str,
    role: LineRole,
    folded: Option<(usize, usize)>,
    carries_candidate: bool,
    session: &Session,
) -> Media {
    let rtpmap = source.rtpmap();
    let is_rtx = |payload: &str| {
        rtpmap
            .get(payload)
            .is_some_and(|encoding| encoding.starts_with("rtx/"))
    };
    let mut attributes = Vec::new();
    let mut expanded_feedback: Vec<Attribute> = Vec::new();
    let mut signals_ssrc = false;
    let mut ssrc_groups = Vec::new();
    for attribute in &source.attributes {
        let value = attribute.value.as_deref().unwrap_or_default();
        match attribute.name.as_str() {
            name if TEAMS_ONLY_ATTRIBUTES.contains(&name) => {}
            "x-candidate-ipv6" => {
                if carries_candidate {
                    attributes.push(Attribute::new("candidate", browser_candidate(value)));
                }
            }
            name if name.starts_with("x-") => {}
            "mid" | "rtcp-mux" => {}
            // Folded slots get per-stream identities or stay empty. Only
            // the plain carrier keeps the media-level track on a reoffer.
            "msid" if role == LineRole::ScreenShare && folded.is_some() => {}
            name if TRANSPORT_ATTRIBUTES.contains(&name) => {}
            "candidate" => {
                if carries_candidate && !value.contains(PLACEHOLDER_CANDIDATE_TAIL) {
                    attributes.push(Attribute::new("candidate", browser_candidate(value)));
                }
            }
            "ssrc" => {
                let placeholder = value.contains("fake_attribute") || value.starts_with("1 ");
                if folded.is_none() && !placeholder {
                    signals_ssrc = true;
                    attributes.push(attribute.clone());
                }
            }
            "ssrc-group" => {
                if folded.is_none() {
                    ssrc_groups.push(attribute.clone());
                }
            }
            "rtcp" => attributes.push(Attribute::new("rtcp", BROWSER_RTCP)),
            "rtpmap" => attributes.push(Attribute::new("rtpmap", browser_rtpmap(value))),
            "extmap" => attributes.push(Attribute::new("extmap", browser_extmap(value))),
            "fmtp" => {
                let is_opus = rtpmap
                    .get(value.split(' ').next().unwrap_or_default())
                    .is_some_and(|encoding| encoding.to_ascii_lowercase().starts_with("opus/"));
                let send_quality = if is_opus {
                    with_opus_send_quality(value)
                } else {
                    with_h264_send_quality(value)
                };
                attributes.push(Attribute::new("fmtp", send_quality));
            }
            "rtcp-fb" => match value.strip_prefix("* ") {
                Some(kind) => expanded_feedback.extend(
                    source
                        .formats
                        .iter()
                        .filter(|payload| !is_rtx(payload))
                        .map(|payload| Attribute::new("rtcp-fb", format!("{payload} {kind}"))),
                ),
                None => attributes.push(attribute.clone()),
            },
            _ => attributes.push(attribute.clone()),
        }
    }
    if let Some((opus, _)) = rtpmap
        .iter()
        .find(|(_, encoding)| encoding.to_ascii_lowercase().starts_with("opus/"))
        .filter(|(opus, _)| {
            !source
                .values("fmtp")
                .any(|value| value.split(' ').next() == Some(opus.as_str()))
        })
    {
        attributes.push(Attribute::new("fmtp", with_opus_send_quality(opus)));
    }
    attributes.extend(expanded_feedback);
    attributes.extend(transport_from_teams(source, session));
    attributes.push(Attribute::new("mid", mid));
    if source.port == "0" {
        if source.direction().is_none() {
            attributes.push(Attribute::flag("inactive"));
        }
    } else if signals_ssrc {
        attributes.extend(ssrc_groups);
    } else if let Some((index, count)) = folded {
        if role == LineRole::ScreenShare
            && has_share_ranges(source)
            && let Some((primary, rtx)) = folded_share_ssrcs(source, index, count)
        {
            attributes.extend(ssrc_attributes(primary, rtx, role));
        }
    } else {
        attributes.extend(stream_ssrc_attributes(source, 0, role));
    }
    attributes.push(Attribute::flag("rtcp-mux"));
    Media {
        kind: source.kind.clone(),
        port: if source.port == "0" {
            "0".to_owned()
        } else {
            BROWSER_PORT.to_owned()
        },
        proto: BROWSER_PROTO.to_owned(),
        formats: source.formats.clone(),
        connection: Some(BROWSER_CONNECTION.to_owned()),
        bandwidths: Vec::new(),
        attributes,
    }
}

// The 1:1 offer advertises capacity with `count 1 1 1`. Keep its screen line
// intact as Teams web does; only mixer ranges identify separate streams.
fn has_share_ranges(source: &Media) -> bool {
    let Some(value) = source.value("x-multi-stream") else {
        return false;
    };
    let mut fields = value.split_ascii_whitespace();
    let (Some(count), Some(start), Some(stride)) = (
        fields.next().and_then(|v| v.parse::<u32>().ok()),
        fields.next().and_then(|v| v.parse::<u32>().ok()),
        fields.next().and_then(|v| v.parse::<u32>().ok()),
    ) else {
        return false;
    };
    if (start, stride, fields.next()) == (1, 1, Some("1")) {
        return false;
    }
    count > 0 && stride > 0 && u64::from(start) + u64::from(count) * u64::from(stride) <= 1 << 32
}

/// Teams web assigns substream zero to the original presentation mid. Unlike
/// gallery lines, additional presentation streams follow it in SSRC order.
fn folded_share_ssrcs(
    source: &Media,
    browser_index: usize,
    browser_count: usize,
) -> Option<(u32, Option<u32>)> {
    // The browser plan keeps the carrier last, including on same-peer reoffers.
    let index = (browser_index + 1) % browser_count;
    let mut fields = source.value("x-multi-stream")?.split_ascii_whitespace();
    if source.port == "0" || index >= fields.next()?.parse::<usize>().ok()? {
        return None;
    }
    let start = fields.next()?.parse::<u32>().ok()?;
    let stride = fields.next()?.parse::<u32>().ok()?;
    let offset = stride.checked_mul(u32::try_from(index).ok()?)?;
    let base = start.checked_add(offset)?;
    let end = base.checked_add(stride.checked_sub(1)?)?;
    if let Some(delta) = fields
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|&delta| delta > 0 && delta < stride)
    {
        return Some((base, Some(base + delta)));
    }
    for group in source.values("ssrc-group") {
        let mut parts = group.split_ascii_whitespace();
        if parts.next() == Some("FID")
            && let Some(primary) = parts.next().and_then(|s| s.parse::<u32>().ok())
            && let Some(rtx) = parts.next().and_then(|s| s.parse::<u32>().ok())
            && parts.next().is_none()
            && primary != rtx
            && (base..=end).contains(&primary)
            && (base..=end).contains(&rtx)
        {
            return Some((primary, Some(rtx)));
        }
    }
    Some((base, None))
}

fn browser_rtpmap(value: &str) -> String {
    match value.split_once(' ') {
        Some((payload, encoding)) if encoding.eq_ignore_ascii_case("red/8000") => {
            format!("{payload} red/48000/2")
        }
        _ => value.to_owned(),
    }
}

fn browser_extmap(value: &str) -> String {
    value.replace('\\', "/").replace(NOT_ADVERTISED_SUFFIX, "")
}

/// libwebrtc answers every offered line in the offer's order and with its mids, so the offer's plan applies unchanged.
pub fn to_teams_answer(
    browser_answer_sdp: &str,
    remote: &RemoteOffer,
    numbers: &mut impl NumberSource,
) -> Result<SignaledOffer> {
    signal(parse(browser_answer_sdp)?, &remote.plan(), true, numbers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counter() -> impl FnMut() -> u32 {
        let mut next = 1000u32;
        move || {
            next += 1;
            next
        }
    }

    #[test]
    fn h264_sends_start_high_and_use_the_level_the_peer_limits_allow() {
        let full_hd = "98 packetization-mode=1;profile-level-id=42e01f;max-fs=8160;max-mbps=244800";
        assert_eq!(
            with_h264_send_quality(full_hd),
            "98 packetization-mode=1;profile-level-id=42e028;max-fs=8160;max-mbps=244800;x-google-start-bitrate=1500"
        );
        let hd = "98 profile-level-id=42e01f;max-fs=3600;max-mbps=108000";
        assert_eq!(
            with_h264_send_quality(hd),
            "98 profile-level-id=42e01f;max-fs=3600;max-mbps=108000;x-google-start-bitrate=1500"
        );
        let level_30 = "98 profile-level-id=42C01E;max-fs=3600;max-mbps=108000";
        assert_eq!(
            with_h264_send_quality(level_30),
            "98 profile-level-id=42C01f;max-fs=3600;max-mbps=108000;x-google-start-bitrate=1500"
        );
        assert_eq!(
            with_h264_send_quality("98 profile-level-id=42C01E"),
            "98 profile-level-id=42C01E;x-google-start-bitrate=1500"
        );
        assert_eq!(with_h264_send_quality("99 apt=98"), "99 apt=98");
        assert_eq!(
            without_fmtp_parameter(
                "98 profile-level-id=42e01f;x-google-start-bitrate=1500",
                "x-google-start-bitrate"
            ),
            "98 profile-level-id=42e01f"
        );
    }

    #[test]
    fn offered_video_lines_keep_only_the_codecs_teams_web_offers() {
        let video = "m=video 9 UDP/TLS/RTP/SAVPF 96 97 102 103 45 46 114 115\r\nc=IN IP4 0.0.0.0\r\na=mid:1\r\na=recvonly\r\na=rtcp-mux\r\na=rtpmap:96 VP8/90000\r\na=rtcp-fb:96 nack\r\na=rtpmap:97 rtx/90000\r\na=fmtp:97 apt=96\r\na=rtpmap:102 H264/90000\r\na=rtcp-fb:102 nack pli\r\na=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42001f\r\na=rtpmap:103 rtx/90000\r\na=fmtp:103 apt=102\r\na=rtpmap:45 AV1/90000\r\na=rtpmap:46 rtx/90000\r\na=fmtp:46 apt=45\r\na=rtpmap:114 red/90000\r\na=rtpmap:115 rtx/90000\r\na=fmtp:115 apt=114\r\n";
        let browser = ONE_TO_ONE_BROWSER_OFFER
            .split("m=video")
            .next()
            .unwrap()
            .to_owned()
            + video;
        let offer = to_teams_offer(&browser, &OfferPlan::default(), &mut counter()).unwrap();
        let line = parse(&offer.sdp).unwrap().media.remove(1);
        assert_eq!(line.formats, ["102", "103", "45", "46"]);
        for name in ["rtpmap", "fmtp", "rtcp-fb"] {
            assert!(
                line.values(name)
                    .all(|value| ["102 ", "103 ", "45 ", "46 ", "* "]
                        .iter()
                        .any(|payload| value.starts_with(payload))),
                "{name}: {:?}",
                line.values(name).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn rejected_lines_stay_out_of_the_bundle() {
        let lines = [("9", Some("0")), ("0", Some("1")), ("9", Some("2"))];
        assert_eq!(bundle_group(lines.into_iter()), "BUNDLE 0 2");
    }

    const ONE_TO_ONE_BROWSER_OFFER: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1\r\na=msid-semantic: WMS stream\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\na=mid:0\r\na=sendrecv\r\na=msid:stream track\r\na=rtcp-mux\r\na=rtpmap:111 opus/48000/2\r\na=ssrc:42 cname:abc\r\nm=video 9 UDP/TLS/RTP/SAVPF 102 103\r\nc=IN IP4 0.0.0.0\r\na=mid:1\r\na=inactive\r\na=rtcp-mux\r\na=rtpmap:102 H264/90000\r\na=rtpmap:103 rtx/90000\r\na=fmtp:103 apt=102\r\n";
    const AUDIO_ONLY_OFFER: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\na=extmap-allow-mixed\r\na=msid-semantic: WMS stream\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111 63 9 0 8 13 110 126\r\nc=IN IP4 0.0.0.0\r\na=rtcp:9 IN IP4 0.0.0.0\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\na=ice-options:trickle\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\na=mid:0\r\na=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level\r\na=extmap:2 http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time\r\na=sendrecv\r\na=msid:stream track\r\na=rtcp-mux\r\na=rtpmap:111 opus/48000/2\r\na=rtcp-fb:111 transport-cc\r\na=fmtp:111 minptime=10;useinbandfec=1\r\na=rtpmap:63 red/48000/2\r\na=fmtp:63 111/111\r\na=rtpmap:9 G722/8000\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:8 PCMA/8000\r\na=rtpmap:13 CN/8000\r\na=rtpmap:110 telephone-event/48000\r\na=rtpmap:126 telephone-event/8000\r\na=ssrc:42 cname:abc\r\na=ssrc:42 msid:stream track\r\n";

    #[test]
    fn audio_only_offer_gets_the_teams_shape() {
        let offer =
            to_teams_offer(AUDIO_ONLY_OFFER, &OfferPlan::default(), &mut counter()).unwrap();
        let text = offer.sdp.replace("\r\n", "\n");
        assert!(text.contains("\nb=CT:4000\n"));
        assert!(text.contains("m=audio 1234 RTP/SAVP 111 63 9 0 8 13 110 126\n"));
        assert!(text.contains("a=x-signaling-fb:* x-message app recv:dsh\n"));
        assert!(text.contains("a=x-ssrc-range:42-42\n"));
        assert!(text.contains("a=rtpmap:63 RED/8000\n"));
        assert!(text.contains("a=fmtp:111 minptime=10;useinbandfec=1;maxplaybackrate=48000;sprop-maxcapturerate=48000\n"));
        assert!(text.contains("a=rtcp:1234\n"));
        assert!(text.contains(
            "a=extmap:2 http:\\\\www.webrtc.org\\experiments\\rtp-hdrext\\abs-send-time\n"
        ));
        assert!(text.contains("a=ssrc:42 msid:stream 0\n"));
        assert!(
            text.contains("a=candidate:1755259772 1 UDP 2122197247 10.10.10.10 1234 typ host\n")
        );
        assert!(
            text.contains("m=audio 1234 RTP/SAVP 111 63 9 0 8 13 110 126\nc=IN IP4 10.10.10.10\n")
        );
        assert!(text.ends_with("a=label:main-audio\n"));
        assert_eq!(
            offer.lines,
            vec![SignaledLine {
                browser_mids: vec!["0".into()],
                role: LineRole::MainAudio
            }]
        );
    }

    #[test]
    fn a_renegotiation_signals_only_the_placeholder_candidate() {
        let gathered = AUDIO_ONLY_OFFER.replace(
            "a=mid:0\r\n",
            "a=mid:0\r\na=candidate:1 1 udp 2121998079 192.0.2.1 45325 typ host generation 0 network-id 1\r\na=candidate:2 1 tcp 1518018303 2001:db8::1 47585 typ host tcptype passive generation 0 network-id 2\r\na=end-of-candidates\r\n",
        );
        let text = to_teams_offer(&gathered, &OfferPlan::default(), &mut counter())
            .unwrap()
            .sdp;
        let candidates: Vec<&str> = text
            .lines()
            .filter(|line| {
                line.starts_with("a=candidate:") || line.starts_with("a=end-of-candidates")
            })
            .collect();
        assert_eq!(
            candidates,
            vec!["a=candidate:1755259772 1 UDP 2122197247 10.10.10.10 1234 typ host"]
        );
    }

    #[test]
    fn answer_candidates_lose_teams_extensions() {
        assert_eq!(
            browser_candidate(
                "1 1 UDP 54001663 52.112.0.1 3480 typ relay raddr 10.0.0.1 rport 3480 MTURNID 158"
            ),
            "1 1 UDP 54001663 52.112.0.1 3480 typ relay raddr 10.0.0.1 rport 3480"
        );
        assert_eq!(
            browser_candidate(
                "3 1 tcp-pass 18087935 52.112.0.1 3478 typ relay raddr 10.0.0.1 rport 3478"
            ),
            "3 1 tcp 18087935 52.112.0.1 3478 typ relay raddr 10.0.0.1 rport 3478 tcptype passive"
        );
        assert_eq!(
            browser_candidate(
                "10 1 TCP-ACT 1684794366 192.0.2.1 59611 typ srflx raddr 192.0.2.1 rport 50009"
            ),
            "10 1 tcp 1684794366 192.0.2.1 59611 typ srflx raddr 192.0.2.1 rport 50009 tcptype active"
        );
    }

    #[test]
    fn audio_answer_maps_back_to_the_browser_mid_and_codecs() {
        let offer =
            to_teams_offer(AUDIO_ONLY_OFFER, &OfferPlan::default(), &mut counter()).unwrap();
        let answer = "v=0\r\no=- 7 0 IN IP4 52.112.0.1\r\ns=session\r\nc=IN IP4 52.112.0.1\r\nb=CT:10000000\r\nt=0 0\r\na=group:BUNDLE 0\r\nm=audio 3480 RTP/SAVP 109 111 97 13 101\r\nc=IN IP4 52.112.0.1\r\na=x-source-streamid:201\r\na=rtcp:3480\r\na=setup:passive\r\na=ice-ufrag:U\r\na=ice-pwd:P\r\na=rtcp-mux\r\na=candidate:1 1 UDP 54001663 52.112.0.1 3480 typ relay raddr 10.0.0.1 rport 3480 MTURNID 9\r\na=label:main-audio\r\na=mid:0\r\na=rtpmap:109 SATINFB/48000/2\r\na=rtpmap:111 OPUS/48000/2\r\na=rtpmap:97 RED/8000\r\na=rtpmap:13 CN/8000\r\na=rtpmap:101 telephone-event/8000\r\na=fmtp:101 0-16\r\na=fingerprint:sha-256 BB\r\na=x-ssrc-range:1000-1000\r\n";
        let browser = to_browser_answer(answer, &offer, AUDIO_ONLY_OFFER)
            .unwrap()
            .replace("\r\n", "\n");
        assert!(
            browser.contains("m=audio 3480 UDP/TLS/RTP/SAVPF 111 97 13 101\n"),
            "{browser}"
        );
        assert!(browser.contains("a=rtpmap:97 RED/48000/2\n"));
        assert!(browser.contains(
            "a=fmtp:111 usedtx=1;maxaveragebitrate=48000;maxplaybackrate=48000;useinbandfec=1\n"
        ));
        assert!(browser.contains("a=fmtp:97 111/111\n"));
        assert!(browser.contains("a=rtcp-fb:111 transport-cc\n"));
        assert!(browser.contains("a=ssrc:1000 msid:mainAudio-1000 mainAudio-1000\n"));
        assert!(browser.contains("a=group:BUNDLE 0\n"));
        assert!(
            !browser.contains("SATINFB")
                && !browser.contains("MTURNID")
                && !browser.contains("label")
        );
    }
    #[test]
    fn a_rejected_answer_line_without_rtpmap_keeps_an_offered_format() {
        let offer = to_teams_offer(
            ONE_TO_ONE_BROWSER_OFFER,
            &OfferPlan::default(),
            &mut counter(),
        )
        .unwrap();
        let answer = "v=0\r\no=- 7 0 IN IP4 52.112.0.1\r\ns=session\r\nc=IN IP4 52.112.0.1\r\nt=0 0\r\na=group:BUNDLE 0\r\nm=audio 3480 RTP/SAVP 111\r\nc=IN IP4 52.112.0.1\r\na=setup:passive\r\na=ice-ufrag:U\r\na=ice-pwd:P\r\na=rtcp-mux\r\na=mid:0\r\na=rtpmap:111 OPUS/48000/2\r\na=fingerprint:sha-256 BB\r\na=x-ssrc-range:1000-1000\r\nm=video 0 RTP/SAVP 34\r\na=mid:1\r\n";
        let browser = to_browser_answer(answer, &offer, ONE_TO_ONE_BROWSER_OFFER)
            .unwrap()
            .replace("\r\n", "\n");
        assert!(
            browser.contains("m=video 0 UDP/TLS/RTP/SAVPF 102\n"),
            "{browser}"
        );
        assert!(browser.contains("a=group:BUNDLE 0\n"));
    }

    #[test]
    fn an_audio_offer_from_teams_gets_the_browser_shape_back() {
        let offer =
            to_teams_offer(AUDIO_ONLY_OFFER, &OfferPlan::default(), &mut counter()).unwrap();
        let remote = from_teams_offer(&offer.sdp).unwrap();
        let text = remote.browser_sdp.replace("\r\n", "\n");
        assert!(
            text.contains("m=audio 9 UDP/TLS/RTP/SAVPF 111 63 9 0 8 13 110 126\n"),
            "{text}"
        );
        assert!(text.contains("c=IN IP4 0.0.0.0\n"));
        assert!(text.contains("a=rtcp:9 IN IP4 0.0.0.0\n"));
        assert!(text.contains("a=rtpmap:63 red/48000/2\n"));
        assert!(
            text.contains(
                "a=extmap:2 http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time\n"
            )
        );
        assert!(
            text.contains("a=ice-ufrag:u\n")
                && text.contains("a=fingerprint:sha-256 AA\n")
                && text.contains("a=setup:actpass\n")
        );
        assert!(text.contains("a=mid:0\n") && text.contains("a=group:BUNDLE 0\n"));
        assert!(
            !text.contains("10.10.10.10")
                && !text.contains("x-ssrc-range")
                && !text.contains("label")
                && !text.contains("1234")
        );
        assert_eq!(remote.lines, offer.lines);
    }

    #[test]
    fn shared_video_feedback_is_spelled_out_per_codec_again() {
        let teams = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\nm=video 1234 RTP/SAVP 102 103\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:102 H264/90000\r\na=rtpmap:103 rtx/90000\r\na=fmtp:103 apt=102\r\na=rtcp-fb:* nack\r\na=rtcp-fb:* nack pli\r\na=mid:0\r\na=sendrecv\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\na=label:main-video\r\n";
        let remote = from_teams_offer(teams).unwrap();
        let text = remote.browser_sdp.replace("\r\n", "\n");
        assert!(text.contains("a=rtcp-fb:102 nack\n") && text.contains("a=rtcp-fb:102 nack pli\n"));
        assert!(!text.contains("a=rtcp-fb:103") && !text.contains("a=rtcp-fb:*"));
    }

    #[test]
    fn a_peer_offer_with_only_ssrc_ranges_signals_the_streams_it_sends() {
        let teams = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1\r\nm=audio 1234 RTP/SAVP 111\r\nc=IN IP4 10.10.10.10\r\na=x-ssrc-range:40475-40475\r\na=rtpmap:111 opus/48000/2\r\na=mid:0\r\na=sendrecv\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\na=label:main-audio\r\nm=video 1234 RTP/SAVP 103 104\r\nc=IN IP4 10.10.10.10\r\na=x-ssrc-range:40476-40575\r\na=rtpmap:103 H264/90000\r\na=rtpmap:104 rtx/90000\r\na=fmtp:104 apt=103\r\na=ssrc-group:FID 40476 40526\r\na=mid:1\r\na=sendrecv\r\na=label:main-video\r\n";
        let remote = from_teams_offer(teams).unwrap();
        let parsed = parse(&remote.browser_sdp).unwrap();
        let audio: Vec<&str> = parsed.media[0].values("ssrc").collect();
        assert!(
            audio.iter().any(|value| value.starts_with("40475 cname:")),
            "{audio:?}"
        );
        assert_eq!(
            parsed.media[1].values("ssrc-group").collect::<Vec<_>>(),
            vec!["FID 40476 40526"]
        );
        let video: Vec<&str> = parsed.media[1].values("ssrc").collect();
        assert!(
            video.iter().any(|value| value.starts_with("40476 cname:"))
                && video.iter().any(|value| value.starts_with("40526 cname:")),
            "{video:?}"
        );
    }

    #[test]
    fn a_rejected_video_line_stays_rejected_and_out_of_the_bundle() {
        let audio_and_video = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1\r\nm=audio 1234 RTP/SAVP 111\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:111 opus/48000/2\r\na=mid:0\r\na=sendrecv\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\na=label:main-audio\r\nm=video 1234 RTP/SAVP 102\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:102 H264/90000\r\na=mid:1\r\na=sendrecv\r\na=label:main-video\r\n";
        let remote = from_teams_offer(audio_and_video).unwrap();
        let answer = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:111 opus/48000/2\r\na=mid:0\r\na=sendrecv\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 BB\r\na=setup:active\r\na=ssrc:7 cname:x\r\nm=video 0 UDP/TLS/RTP/SAVPF 102 103 107\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:102 H264/90000\r\na=mid:1\r\na=inactive\r\n";
        let signaled = to_teams_answer(answer, &remote, &mut counter()).unwrap();
        let text = signaled.sdp.replace("\r\n", "\n");
        assert!(text.contains("m=video 0 RTP/SAVP 34\n"), "{text}");
        assert!(text.contains("a=group:BUNDLE 0\n"));
        let parsed = parse(&signaled.sdp).unwrap();
        assert_eq!(parsed.media.len(), 2);
        let rejected = &parsed.media[1];
        assert_eq!(rejected.formats, vec!["34"]);
        assert_eq!(rejected.connection, None);
        assert_eq!(rejected.direction(), None);
        assert_eq!(rejected.value("mid"), Some("1"));
        assert_eq!(rejected.value("label"), Some("main-video"));
        assert_eq!(rejected.attributes.len(), 2);
    }

    #[test]
    fn rejected_share_and_non_video_lines_match_teams_disabled_format() {
        let browser = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\na=msid-semantic: WMS stream\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\na=mid:0\r\na=sendrecv\r\na=rtcp-mux\r\na=rtpmap:111 opus/48000/2\r\na=ssrc:42 cname:abc\r\nm=video 0 UDP/TLS/RTP/SAVPF 102 103 107\r\nc=IN IP4 0.0.0.0\r\na=mid:1\r\na=inactive\r\na=rtpmap:102 H264/90000\r\nm=application 0 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=mid:2\r\na=inactive\r\n";
        let plan = OfferPlan {
            screen_share_mids: vec!["1".into()],
            ..OfferPlan::default()
        };
        let offer = to_teams_offer(browser, &plan, &mut counter()).unwrap();
        let parsed = parse(&offer.sdp).unwrap();
        assert_eq!(parsed.media.len(), 3);
        let share = &parsed.media[1];
        assert_eq!(share.kind, "video");
        assert_eq!(share.port, "0");
        assert_eq!(share.formats, vec!["34"]);
        assert_eq!(share.connection, None);
        assert_eq!(share.direction(), None);
        assert_eq!(share.value("mid"), Some("1"));
        assert_eq!(share.value("label"), Some("applicationsharing-video"));
        assert_eq!(share.attributes.len(), 2);

        let data = &parsed.media[2];
        assert_eq!(data.kind, "x-data");
        assert_eq!(data.port, "0");
        assert_eq!(data.formats, vec!["127"]);
        assert_eq!(data.connection, None);
        assert_eq!(data.direction(), None);
        assert_eq!(data.value("mid"), Some("2"));
        assert_eq!(data.value("label"), Some("data"));
        assert_eq!(data.attributes.len(), 2);

        // Translating those directionless rejected Teams sections back to browser SDP must keep
        // every rejected role at port 0 and inactive (never reviving them as port 9 sendrecv).
        let remote = from_teams_offer(&offer.sdp).unwrap();
        let browser_back = parse(&remote.browser_sdp).unwrap();
        assert_eq!(browser_back.media.len(), 3);
        assert_eq!(browser_back.media[1].port, "0");
        assert_eq!(browser_back.media[1].direction(), Some("inactive"));
        assert_eq!(browser_back.media[2].port, "0");
        assert_eq!(browser_back.media[2].direction(), Some("inactive"));
        let bundle = browser_back
            .session
            .attributes
            .iter()
            .find(|a| a.name == "group")
            .and_then(|a| a.value.as_deref());
        assert_eq!(bundle, Some("BUNDLE 0"));

        // A rejected main-video line (including folded x-multi-stream) stays rejected and is not
        // unfolded into active port-9 sections.
        let rejected_main = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\nm=audio 1234 RTP/SAVP 111\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:111 opus/48000/2\r\na=mid:0\r\na=sendrecv\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\na=label:main-audio\r\nm=video 0 RTP/SAVP 34\r\na=x-multi-stream:4 1 1 1\r\na=mid:1\r\na=label:main-video\r\n";
        let remote_main = from_teams_offer(rejected_main).unwrap();
        let parsed_main = parse(&remote_main.browser_sdp).unwrap();
        assert_eq!(parsed_main.media.len(), 2);
        assert_eq!(parsed_main.media[1].port, "0");
        assert_eq!(parsed_main.media[1].direction(), Some("inactive"));
    }

    const ONE_TO_ONE_VIDEO_OFFER: &str = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1 2\r\nm=audio 1234 RTP/SAVP 111\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:111 opus/48000/2\r\na=mid:0\r\na=sendrecv\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\na=label:main-audio\r\nm=video 1234 RTP/SAVP 102\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:102 H264/90000\r\na=mid:1\r\na=sendrecv\r\na=label:main-video\r\nm=video 1234 RTP/SAVP 102\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:102 H264/90000\r\na=mid:2\r\na=sendrecv\r\na=label:applicationsharing-video\r\n";

    fn browser_answer(camera_direction: &str, share_port: &str, share_direction: &str) -> String {
        format!(
            "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:111 opus/48000/2\r\na=mid:0\r\na=sendrecv\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 BB\r\na=setup:active\r\na=ssrc:7 cname:x\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:102 H264/90000\r\na=mid:1\r\na={camera_direction}\r\na=ssrc:8 cname:x\r\nm=video {share_port} UDP/TLS/RTP/SAVPF 102\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:102 H264/90000\r\na=mid:2\r\na={share_direction}\r\n"
        )
    }

    #[test]
    fn a_folded_line_never_reuses_the_mid_of_another_line() {
        let folded = "m=video 1234 RTP/SAVP 102\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:102 H264/90000\r\na=mid:3\r\na=sendrecv\r\na=x-multi-stream:2 1 1 1\r\n";
        let teams = format!(
            "{}{folded}",
            ONE_TO_ONE_VIDEO_OFFER.replace("BUNDLE 0 1 2", "BUNDLE 0 1 2 3")
        );
        let remote = from_teams_offer(&teams).unwrap();
        let mids: Vec<String> = parse(&remote.browser_sdp)
            .unwrap()
            .media
            .iter()
            .filter_map(|line| line.mid().map(str::to_owned))
            .collect();
        let mut unique = mids.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), mids.len(), "{mids:?}");
        assert_eq!(
            remote.lines.last().unwrap().browser_mids,
            vec!["3-0".to_owned(), "3".to_owned()]
        );
    }

    #[test]
    fn a_one_to_one_offer_keeps_a_camera_line_and_a_sharing_line() {
        let remote = from_teams_offer(ONE_TO_ONE_VIDEO_OFFER).unwrap();
        let roles: Vec<LineRole> = remote.lines.iter().map(|line| line.role).collect();
        assert_eq!(
            roles,
            vec![
                LineRole::MainAudio,
                LineRole::MainVideo,
                LineRole::ScreenShare
            ]
        );
        assert_eq!(remote.plan().screen_share_mids, vec!["2".to_owned()]);
        assert!(remote.plan().gallery_mids.is_empty());
        assert_eq!(
            parse(&remote.browser_sdp)
                .unwrap()
                .media
                .iter()
                .filter(|media| media.kind == "video")
                .count(),
            2
        );
    }

    #[test]
    fn an_unlabeled_rejected_video_line_does_not_drop_the_fingerprint() {
        let teams = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0 1 2\r\n\
            m=audio 9 RTP/SAVP 111\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:111 opus/48000/2\r\n\
            a=mid:0\r\na=sendrecv\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\n\
            a=fingerprint:sha-256 AA\r\na=setup:actpass\r\na=label:main-audio\r\n\
            m=video 9 RTP/SAVP 102\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:102 H264/90000\r\n\
            a=mid:1\r\na=sendrecv\r\na=label:main-video\r\n\
            m=video 9 RTP/SAVP 102\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:102 H264/90000\r\n\
            a=mid:2\r\na=sendrecv\r\na=label:applicationsharing-video\r\n\
            m=video 0 RTP/SAVP 102\r\na=rtpmap:102 H264/90000\r\n";
        let remote = from_teams_offer(teams).unwrap();
        let text = remote.browser_sdp.replace("\r\n", "\n");
        assert!(!text.contains("a=mid:\n"), "{text}");
        let parsed = parse(&remote.browser_sdp).unwrap();
        let last = parsed.media.last().unwrap();
        assert_eq!(last.port, "0");
        assert!(last.mid().is_some_and(|mid| !mid.is_empty()));
        let share = parsed
            .media
            .iter()
            .find(|line| line.mid() == Some("2"))
            .unwrap();
        assert_eq!(share.port, "9");
        assert!(share.has("fingerprint"), "{text}");
        assert!(share.has("ice-ufrag"), "{text}");
    }

    #[test]
    fn a_made_up_mid_never_repeats_one_of_the_offer() {
        let teams = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n\
            a=fingerprint:sha-256 AA\r\na=setup:actpass\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\n\
            m=audio 9 RTP/SAVP 111\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:111 opus/48000/2\r\n\
            a=mid:extra-1\r\na=sendrecv\r\na=label:main-audio\r\n\
            m=video 9 RTP/SAVP 102\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:102 H264/90000\r\n\
            a=sendrecv\r\na=label:main-video\r\n";
        let remote = from_teams_offer(teams).unwrap();
        let parsed = parse(&remote.browser_sdp).unwrap();
        let mids: Vec<_> = parsed.media.iter().filter_map(Media::mid).collect();
        assert_eq!(mids, ["extra-1", "extra-2"]);
    }

    #[test]
    fn an_unlabeled_rejected_share_reuses_the_previously_negotiated_mid() {
        let previous = OfferPlan {
            screen_share_mids: vec!["2".to_owned()],
            ..OfferPlan::default()
        };
        let header = "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n\
            a=group:BUNDLE 0 1 data_3\r\n\
            m=audio 9 RTP/SAVP 111\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:111 opus/48000/2\r\n\
            a=mid:0\r\na=sendrecv\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\n\
            a=fingerprint:sha-256 AA\r\na=setup:actpass\r\na=label:main-audio\r\n\
            m=video 9 RTP/SAVP 102\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:102 H264/90000\r\n\
            a=mid:1\r\na=sendrecv\r\na=label:main-video\r\n";
        let data = "m=x-data 3480 RTP/SAVP 127\r\nc=IN IP4 0.0.0.0\r\n\
            a=x-data-protocol:sctp\r\na=rtpmap:127 x-data/90000\r\n\
            a=mid:data_3\r\na=sendrecv\r\na=label:data\r\na=sctp-port:5000\r\n";
        for (name, rejected_share) in [
            (
                "labeled share without mid",
                "m=video 0 RTP/SAVP 34\r\na=label:applicationsharing-video\r\n",
            ),
            (
                "bare rejected video without label or mid",
                "m=video 0 RTP/SAVP 34\r\n",
            ),
        ] {
            let reoffer = format!("{header}{rejected_share}{data}");
            let remote = translate_offer(&reoffer, Some(&previous)).unwrap();
            let parsed = parse(&remote.browser_sdp).unwrap();
            let mids: Vec<_> = parsed.media.iter().filter_map(Media::mid).collect();
            assert_eq!(mids, ["0", "1", "2", "data_3"], "{name}");
            assert_eq!(parsed.media[2].port, "0", "{name}");
            assert_eq!(remote.lines[2].role, LineRole::ScreenShare, "{name}");
            assert_eq!(
                remote.plan().screen_share_mids,
                vec!["2".to_owned()],
                "{name}"
            );
        }

        // A genuinely new appended unlabeled line when all previous share mids
        // are already taken still gets a fresh synthetic mid.
        let appended = format!(
            "{header}m=video 9 RTP/SAVP 102\r\nc=IN IP4 0.0.0.0\r\na=rtpmap:102 H264/90000\r\n\
            a=mid:2\r\na=sendrecv\r\na=label:applicationsharing-video\r\n{data}\
            m=video 0 RTP/SAVP 34\r\n"
        );
        let remote = translate_offer(&appended, Some(&previous)).unwrap();
        let parsed = parse(&remote.browser_sdp).unwrap();
        let mids: Vec<_> = parsed.media.iter().filter_map(Media::mid).collect();
        assert_eq!(mids, ["0", "1", "2", "data_3", "extra-4"]);
    }

    #[test]
    fn accepting_with_audio_answers_the_video_line_receive_only_and_with_video_sending() {
        let remote = from_teams_offer(ONE_TO_ONE_VIDEO_OFFER).unwrap();
        for (camera_direction, expected) in [("recvonly", "recvonly"), ("sendrecv", "sendrecv")] {
            let answer = to_teams_answer(
                &browser_answer(camera_direction, "0", "inactive"),
                &remote,
                &mut counter(),
            )
            .unwrap();
            let parsed = parse(&answer.sdp).unwrap();
            assert_eq!(parsed.media.len(), 3);
            assert_eq!(parsed.media[1].port, "1234");
            assert_eq!(parsed.media[1].direction(), Some(expected));
            assert_eq!(parsed.media[1].value("label"), Some("main-video"));
            assert_eq!(parsed.media[2].port, "0");
            assert_eq!(
                parsed.media[2].value("label"),
                Some("applicationsharing-video")
            );
        }
    }

    #[test]
    fn folded_gallery_lines_expand_below_their_carrier_mid_unless_those_are_taken() {
        let taken = ["0".to_owned(), "1".to_owned(), "17".to_owned()];
        assert_eq!(
            folded_mids("17", 8, &taken),
            (10..=17).map(|mid| mid.to_string()).collect::<Vec<_>>()
        );
        assert_eq!(
            folded_mids("x", 2, &taken),
            vec!["x-0".to_owned(), "x".to_owned()]
        );
        assert_eq!(
            folded_mids("2", 2, &taken),
            vec!["2-0".to_owned(), "2".to_owned()]
        );
    }

    #[test]
    fn an_offer_with_a_huge_multi_stream_count_is_refused() {
        let offer = |count: u64| {
            let folded = format!(
                "m=video 1234 RTP/SAVP 102\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:102 H264/90000\r\na=mid:3\r\na=sendrecv\r\na=x-multi-stream:{count} 1 1 1\r\n"
            );
            format!(
                "{}{folded}",
                ONE_TO_ONE_VIDEO_OFFER.replace("BUNDLE 0 1 2", "BUNDLE 0 1 2 3")
            )
        };
        assert!(from_teams_offer(&offer(49)).is_ok());
        assert!(from_teams_offer(&offer(1 << 40)).is_err());
    }

    /// Mid 2 is already taken, so mid 3 with x-multi-stream:2 folds to 3-0 + 3 (as in the Hyprland 1:1 call report).
    fn folded_carrier_neighbor_taken(label: &str) -> String {
        format!(
            "v=0\r\no=- 1 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 1 2 5 3 4\r\nm=audio 1234 RTP/SAVP 111\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:111 opus/48000/2\r\na=mid:1\r\na=sendrecv\r\na=label:main-audio\r\na=ice-ufrag:u\r\na=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\nm=video 1234 RTP/SAVP 102\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:102 H264/90000\r\na=mid:2\r\na=sendrecv\r\na=label:main-video\r\nm=video 1234 RTP/SAVP 102\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:102 H264/90000\r\na=mid:5\r\na=sendrecv\r\na=label:main-video\r\nm=video 1234 RTP/SAVP 102\r\nc=IN IP4 10.10.10.10\r\na=rtpmap:102 H264/90000\r\na=mid:3\r\na=sendrecv\r\na=label:{label}\r\na=x-multi-stream:2 1 1 1\r\nm=x-data 1234 RTP/SAVP 127\r\nc=IN IP4 10.10.10.10\r\na=mid:4\r\na=sendrecv\r\na=label:data\r\n"
        )
    }

    /// The Teams web client answers the screen line as one plain line (captured 1:1 call):
    /// it never unfolds `applicationsharing-video`, and the remote share arrives there.
    #[test]
    fn a_screen_share_line_stays_one_line_like_in_the_teams_web_client() {
        let offer = folded_carrier_neighbor_taken("applicationsharing-video");
        let remote = from_teams_offer(&offer).unwrap();
        let share = remote
            .lines
            .iter()
            .find(|line| line.role == LineRole::ScreenShare)
            .expect("screen line");
        assert_eq!(share.browser_mids, vec!["3".to_owned()]);
        // Nothing to fold back, so the answer carries no `x-multi-stream` for it either.
        assert!(remote.plan().fold_groups.is_empty());
    }

    #[test]
    fn folded_sections_share_one_offer_budget() {
        let offer = folded_carrier_neighbor_taken("applicationsharing-video");
        let limit = offer.replace("2 1 1 1", &format!("{} 5000 80 40", MAX_EXTRA_SECTIONS + 1));
        assert!(from_teams_offer(&limit).is_ok());
        let over = limit.replace("a=mid:2", "a=mid:2\r\na=x-multi-stream:2 1 1 1");
        assert!(matches!(from_teams_offer(&over), Err(Error::Sdp(_))));
        let huge = offer.replace("2 1 1 1", "1000000000 5000 2 1");
        assert!(matches!(from_teams_offer(&huge), Err(Error::Sdp(_))));
    }

    #[test]
    fn folded_screen_skips_occupied_fallback_mids() {
        let offer = folded_carrier_neighbor_taken("applicationsharing-video")
            .replace("2 1 1 1", "3 5000 80 40")
            .replace("1 2 5 3 4", "1 2 3-0 3 3-2")
            .replace("a=mid:5", "a=mid:3-0")
            .replace("a=mid:4", "a=mid:3-2");
        let remote = from_teams_offer(&offer).unwrap();
        assert_eq!(remote.plan().screen_share_mids, ["3-1", "3-3", "3"]);
        let browser = parse(&remote.browser_sdp).unwrap();
        let mids: HashSet<_> = browser.media.iter().filter_map(Media::mid).collect();
        assert_eq!(mids.len(), browser.media.len());
    }

    #[test]
    fn screen_reoffers_keep_negotiated_sections_when_the_count_changes() {
        let offer = folded_carrier_neighbor_taken("applicationsharing-video");
        let ranged = offer.replace("2 1 1 1", "3 5000 80 40");
        let plain = offer.replace(
            "a=x-multi-stream:2 1 1 1",
            "a=msid:shared track\r\na=ssrc:9000 cname:screen",
        );
        for (first, next) in [(&offer, &ranged), (&ranged, &plain)] {
            let before = from_teams_offer(first).unwrap();
            let after = translate_offer(next, Some(&before.plan())).unwrap();
            assert_eq!(before.lines, after.lines);
            if next == &plain {
                assert_eq!(after.browser_sdp.matches("a=ssrc:9000 ").count(), 1);
                assert_eq!(after.browser_sdp.matches("a=msid:shared track").count(), 1);
                let browser = parse(&after.browser_sdp).unwrap();
                let carrier = browser.media.iter().find(|m| m.mid() == Some("3")).unwrap();
                assert_eq!(carrier.value("msid"), Some("shared track"));
            }
            assert_eq!(
                after.browser_sdp.contains("a=ssrc-group:FID 5000 5040"),
                next == &ranged
            );
        }
    }

    #[test]
    fn a_mixer_answer_can_supply_ranges_for_a_single_screen_line() {
        let offer = folded_carrier_neighbor_taken("applicationsharing-video");
        let remote = from_teams_offer(&offer).unwrap();
        let signaled = to_teams_offer(&remote.browser_sdp, &remote.plan(), &mut counter()).unwrap();
        let answer = offer.replace("2 1 1 1", "2 5000 80 40");
        let browser = to_browser_answer(&answer, &signaled, &remote.browser_sdp).unwrap();
        let browser = parse(&browser).unwrap();
        let carrier = browser.media.iter().find(|m| m.mid() == Some("3")).unwrap();
        assert_eq!(carrier.value("ssrc-group"), Some("FID 5000 5040"));
        assert_eq!(browser.media.len(), remote.lines.len());
    }

    #[test]
    fn a_mixer_reoffer_routes_the_base_share_stream_to_the_subscribed_carrier() {
        let offer = folded_carrier_neighbor_taken("applicationsharing-video").replace(
            "a=x-multi-stream:2 1 1 1",
            "a=x-multi-stream:2 5000 80 40\r\na=x-source-streamid:72\r\na=msid:shared track",
        );
        let remote = from_teams_offer(&offer).unwrap();
        let streams = stream_lines(&offer, &remote.lines).unwrap();
        let carrier = streams
            .iter()
            .find(|s| s.source_stream_id == Some(72))
            .unwrap();
        let browser = parse(&remote.browser_sdp).unwrap();
        let line = |mid: &str| browser.media.iter().find(|m| m.mid() == Some(mid)).unwrap();
        assert_eq!(carrier.browser_mid, "3");
        assert_eq!(
            line(&carrier.browser_mid).value("ssrc-group"),
            Some("FID 5000 5040")
        );
        assert_eq!(line("3-0").value("ssrc-group"), Some("FID 5080 5120"));
        assert_eq!(line("3").values("ssrc").count(), 4);
        assert!(!line("3").has("msid") && !line("3-0").has("msid"));
        assert!(!line("3").has("x-multi-stream"));
    }

    #[test]
    fn a_same_peer_answer_keeps_the_folded_share_on_the_subscribed_carrier() {
        let offer = folded_carrier_neighbor_taken("applicationsharing-video")
            .replace("2 1 1 1", "2 3000 80 40");
        let remote = from_teams_offer(&offer).unwrap();
        let signaled = to_teams_offer(&remote.browser_sdp, &remote.plan(), &mut counter()).unwrap();
        let answer = offer.replace(
            "a=x-multi-stream:2 3000 80 40",
            "a=x-multi-stream:2 5000 80 40\r\na=x-source-streamid:72",
        );
        let streams = stream_lines(&answer, &signaled.lines).unwrap();
        let carrier = streams
            .iter()
            .find(|stream| stream.source_stream_id == Some(72))
            .unwrap();
        assert_eq!(carrier.browser_mid, "3");
        let browser = to_browser_answer(&answer, &signaled, &remote.browser_sdp).unwrap();
        let browser = parse(&browser).unwrap();
        let pairs: Vec<_> = browser
            .media
            .iter()
            .filter_map(|line| Some((line.mid()?, line.value("ssrc-group")?)))
            .collect();
        assert_eq!(pairs, [("3-0", "FID 5080 5120"), ("3", "FID 5000 5040")]);

        let reduced = answer.replace("2 5000 80 40", "1 5000 80 40");
        let browser = to_browser_answer(&reduced, &signaled, &remote.browser_sdp).unwrap();
        let browser = parse(&browser).unwrap();
        let line = |mid: &str| browser.media.iter().find(|m| m.mid() == Some(mid)).unwrap();
        assert_eq!(line("3").value("ssrc-group"), Some("FID 5000 5040"));
        assert!(!line("3-0").has("ssrc") && !line("3-0").has("ssrc-group"));
    }

    #[test]
    fn a_folded_share_keeps_the_base_on_the_carrier_with_numeric_neighbors() {
        let offer = folded_carrier_neighbor_taken("applicationsharing-video")
            .replace("BUNDLE 1 2 5 3 4", "BUNDLE 1 2 5 9 4")
            .replace("a=mid:3", "a=mid:9")
            .replace("a=x-multi-stream:2 1 1 1", "a=x-multi-stream:3 5000 80 40");
        let remote = from_teams_offer(&offer).unwrap();
        let browser = parse(&remote.browser_sdp).unwrap();
        for (mid, pair) in [
            ("9", "FID 5000 5040"),
            ("7", "FID 5080 5120"),
            ("8", "FID 5160 5200"),
        ] {
            let line = browser.media.iter().find(|m| m.mid() == Some(mid)).unwrap();
            assert_eq!(line.value("ssrc-group"), Some(pair));
        }
    }

    #[test]
    fn a_folded_share_keeps_only_the_matching_explicit_retransmission_pair() {
        let offer = folded_carrier_neighbor_taken("applicationsharing-video").replace(
            "a=x-multi-stream:2 1 1 1",
            "a=x-multi-stream:2 6000 100\r\na=ssrc-group:FID 6000 6050",
        );
        let remote = from_teams_offer(&offer).unwrap();
        let browser = parse(&remote.browser_sdp).unwrap();
        let extra = browser
            .media
            .iter()
            .find(|m| m.mid() == Some("3-0"))
            .unwrap();
        assert!(!extra.has("ssrc-group"));
        assert!(extra.value("ssrc").unwrap().starts_with("6100 "));
        let carrier = browser.media.iter().find(|m| m.mid() == Some("3")).unwrap();
        assert_eq!(carrier.value("ssrc-group"), Some("FID 6000 6050"));
    }

    #[test]
    fn a_folded_share_cannot_claim_the_next_stream_as_its_retransmission() {
        let offer = folded_carrier_neighbor_taken("applicationsharing-video").replace(
            "a=x-multi-stream:2 1 1 1",
            "a=x-multi-stream:2 6000 100\r\na=ssrc-group:FID 6000 6100",
        );
        let remote = from_teams_offer(&offer).unwrap();
        let browser = parse(&remote.browser_sdp).unwrap();
        for (mid, primary) in [("3", "6000 "), ("3-0", "6100 ")] {
            let line = browser.media.iter().find(|m| m.mid() == Some(mid)).unwrap();
            assert!(!line.has("ssrc-group"));
            assert!(line.values("ssrc").all(|value| value.starts_with(primary)));
            assert_eq!(line.values("ssrc").count(), 2);
        }
    }

    #[test]
    fn malformed_folded_share_ranges_do_not_invent_streams() {
        for fields in ["2", "2 0 0", "2 4294967290 100 50", "2 4294967196 100 50"] {
            let offer = folded_carrier_neighbor_taken("applicationsharing-video")
                .replace("2 1 1 1", fields);
            let remote = from_teams_offer(&offer).unwrap();
            assert!(remote.plan().fold_groups.is_empty());
            let browser = parse(&remote.browser_sdp).unwrap();
            assert!(
                browser
                    .media
                    .iter()
                    .all(|m| !m.has("ssrc") && !m.has("ssrc-group"))
            );
        }
    }

    #[test]
    fn a_folded_answer_keeps_one_teams_line_when_carrier_neighbors_are_taken() {
        for label in ["main-video", "applicationsharing-video"] {
            let offer = folded_carrier_neighbor_taken(label).replace("2 1 1 1", "2 5000 80 40");
            let remote = from_teams_offer(&offer).unwrap();
            let folded = remote
                .lines
                .iter()
                .find(|line| line.browser_mids.len() > 1)
                .expect("folded line");
            assert_eq!(folded.browser_mids, vec!["3-0".to_owned(), "3".to_owned()]);
            assert_eq!(
                remote.plan().fold_groups,
                vec![vec!["3-0".to_owned(), "3".to_owned()]]
            );
            let offer_lines = parse(&offer).unwrap().media.len();
            let browser = parse(&remote.browser_sdp).unwrap();
            assert_eq!(browser.media.len(), offer_lines + 1);
            for port in ["0", "9"] {
                let answer_browser = write(&SessionDescription {
                    session: browser.session.clone(),
                    media: browser
                        .media
                        .iter()
                        .map(|line| {
                            let mut line = line.clone();
                            line.port = if line.kind == "audio" || line.kind == "application" {
                                "9".to_owned()
                            } else {
                                port.to_owned()
                            };
                            line.attributes.retain(|attribute| {
                                !matches!(
                                    attribute.name.as_str(),
                                    "sendrecv" | "recvonly" | "sendonly" | "inactive"
                                )
                            });
                            if line.kind == "audio" || line.kind == "application" {
                                line.attributes.push(Attribute::flag("sendrecv"));
                            } else {
                                line.attributes.push(Attribute::flag("inactive"));
                            }
                            line
                        })
                        .collect(),
                });
                let answer = to_teams_answer(&answer_browser, &remote, &mut counter()).unwrap();
                let parsed = parse(&answer.sdp).unwrap();
                let mids: Vec<_> = parsed.media.iter().filter_map(|line| line.mid()).collect();
                assert_eq!(
                    parsed.media.len(),
                    offer_lines,
                    "{label} port {port}: answer mids {mids:?} must match the offer line count"
                );
                assert!(
                    !mids.iter().any(|mid| *mid == "3-0"),
                    "{label} port {port}: signaled answer must not expose the internal fold mid: {mids:?}"
                );
                assert!(mids.iter().any(|mid| *mid == "3"), "{label} port {port}");
                let carrier = parsed
                    .media
                    .iter()
                    .find(|line| line.mid() == Some("3"))
                    .unwrap();
                assert_eq!(
                    carrier
                        .value("x-multi-stream")
                        .and_then(|value| value.split(' ').next().map(str::to_owned)),
                    Some("2".to_owned()),
                    "{label} port {port}: carrier must keep x-multi-stream"
                );
                assert_eq!(carrier.value("label"), Some(label));
            }
        }
    }

    #[test]
    fn red_takes_the_payload_type_teams_web_offers() {
        let offer = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111 63 9\r\na=rtpmap:111 opus/48000/2\r\na=rtpmap:63 red/48000/2\r\na=fmtp:63 111/111\r\nm=video 9 UDP/TLS/RTP/SAVPF 63\r\na=rtpmap:63 H264/90000\r\n";
        let renumbered = with_teams_red_payload(offer);
        assert!(renumbered.contains("m=audio 9 UDP/TLS/RTP/SAVPF 111 97 9\r\n"));
        assert!(renumbered.contains("a=rtpmap:97 red/48000/2\r\na=fmtp:97 111/111\r\n"));
        assert!(renumbered.contains("m=video 9 UDP/TLS/RTP/SAVPF 63\r\na=rtpmap:63 H264/90000"));
    }

    #[test]
    fn red_keeps_its_payload_when_97_is_taken_or_red_is_missing() {
        let taken = "m=audio 9 RTP 111 63\na=rtpmap:63 red/48000/2\nm=video 9 RTP 97\na=rtpmap:97 rtx/90000\n";
        assert_eq!(with_teams_red_payload(taken), taken);
        let without = "m=audio 9 RTP 111\na=rtpmap:111 opus/48000/2\n";
        assert_eq!(with_teams_red_payload(without), without);
    }

    #[test]
    fn opus_fmtp_gets_the_send_quality_without_overriding_teams() {
        assert_eq!(
            with_opus_send_quality("111 minptime=10;useinbandfec=1"),
            "111 minptime=10;useinbandfec=1;maxaveragebitrate=48000;maxplaybackrate=48000"
        );
        assert_eq!(
            with_opus_send_quality("111 maxplaybackrate=16000"),
            "111 maxplaybackrate=16000;maxaveragebitrate=48000;useinbandfec=1"
        );
        assert_eq!(
            with_opus_send_quality("111"),
            "111 maxaveragebitrate=48000;maxplaybackrate=48000;useinbandfec=1"
        );
        assert_eq!(
            with_opus_send_quality("111 useinbandfec=0"),
            "111 useinbandfec=0;maxaveragebitrate=48000;maxplaybackrate=48000"
        );
    }

    #[test]
    fn a_teams_offer_without_opus_fmtp_gets_the_send_quality_too() {
        let offer: String = include_str!("../tests/fixtures/teams_p2p_offer.sdp")
            .split_inclusive('\n')
            .filter(|line| !line.starts_with("a=fmtp:102 "))
            .collect();
        let browser = from_teams_offer(&offer).unwrap().browser_sdp;
        let opus: Vec<&str> = browser
            .lines()
            .filter(|line| line.starts_with("a=fmtp:102 "))
            .collect();
        assert_eq!(
            opus,
            ["a=fmtp:102 maxaveragebitrate=48000;maxplaybackrate=48000;useinbandfec=1"]
        );
    }

    #[test]
    fn screen_share_offers_and_answers_advertise_full_hd_h264_receive_capabilities() {
        let browser_offer = "v=0\r\n\
o=- 1 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0 1 2\r\n\
a=msid-semantic: WMS stream\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 0.0.0.0\r\n\
a=ice-ufrag:u\r\n\
a=ice-pwd:p\r\n\
a=fingerprint:sha-256 AA\r\n\
a=setup:actpass\r\n\
a=mid:0\r\n\
a=sendrecv\r\n\
a=rtcp-mux\r\n\
a=rtpmap:111 opus/48000/2\r\n\
a=ssrc:42 cname:abc\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 102 103 45 46\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:1\r\n\
a=sendrecv\r\n\
a=rtcp-mux\r\n\
a=rtpmap:102 H264/90000\r\n\
a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f;sps-pps-idr-in-keyframe=1\r\n\
a=rtpmap:103 rtx/90000\r\n\
a=fmtp:103 apt=102\r\n\
a=rtpmap:45 AV1/90000\r\n\
a=fmtp:45 level-idx=5;profile=0;tier=0\r\n\
a=rtpmap:46 rtx/90000\r\n\
a=fmtp:46 apt=45\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 102 104 106 108 103 45 46\r\n\
c=IN IP4 0.0.0.0\r\n\
a=mid:2\r\n\
a=sendrecv\r\n\
a=rtcp-mux\r\n\
a=rtpmap:102 H264/90000\r\n\
a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f;sps-pps-idr-in-keyframe=1\r\n\
a=rtpmap:104 h264/90000\r\n\
a=fmtp:104 packetization-mode=1;profile-level-id=42C02A\r\n\
a=rtpmap:106 H264/90000\r\n\
a=fmtp:106 packetization-mode=1\r\n\
a=rtpmap:108 H264/90000\r\n\
a=fmtp:108 packetization-mode=1;profile-level-id=42001f;max-fs=3600\r\n\
a=rtpmap:103 rtx/90000\r\n\
a=fmtp:103 apt=102\r\n\
a=rtpmap:45 AV1/90000\r\n\
a=fmtp:45 level-idx=5;profile=0;tier=0\r\n\
a=rtpmap:46 rtx/90000\r\n\
a=fmtp:46 apt=45\r\n";

        let plan = OfferPlan {
            screen_share_mids: vec!["2".into()],
            ..OfferPlan::default()
        };
        let offer = to_teams_offer(browser_offer, &plan, &mut counter()).unwrap();
        let parsed = parse(&offer.sdp).unwrap();

        // MainVideo stays untouched.
        let camera_fmtp: Vec<&str> = parsed.media[1].values("fmtp").collect();
        assert_eq!(
            camera_fmtp,
            vec![
                "102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f",
                "103 apt=102",
                "45 level-idx=5;profile=0;tier=0",
                "46 apt=45",
            ]
        );

        // ScreenShare H.264 payloads raise level to >= 28 (preserving profile-iop) and inject 1080p15 limits.
        let share_fmtp: Vec<&str> = parsed.media[2].values("fmtp").collect();
        assert_eq!(
            share_fmtp,
            vec![
                "102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e028;max-fs=8160;max-mbps=135000;max-fps=1500",
                "104 packetization-mode=1;profile-level-id=42C02A;max-fs=8160;max-mbps=135000;max-fps=1500",
                "106 packetization-mode=1;max-fs=8160;max-mbps=135000;max-fps=1500",
                "108 packetization-mode=1;profile-level-id=420028;max-fs=3600;max-mbps=135000;max-fps=1500",
                "103 apt=102",
                "45 level-idx=5;profile=0;tier=0",
                "46 apt=45",
            ]
        );

        // Answering a Teams offer with an applicationsharing-video line applies the same H.264 capabilities.
        let remote = from_teams_offer(ONE_TO_ONE_VIDEO_OFFER).unwrap();
        let browser_answer = "v=0\r\n\
o=- 1 2 IN IP4 127.0.0.1\r\n\
s=-\r\n\
t=0 0\r\n\
a=group:BUNDLE 0 1 2\r\n\
m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
c=IN IP4 0.0.0.0\r\n\
a=rtpmap:111 opus/48000/2\r\n\
a=mid:0\r\n\
a=sendrecv\r\n\
a=ice-ufrag:u\r\n\
a=ice-pwd:p\r\n\
a=fingerprint:sha-256 BB\r\n\
a=setup:active\r\n\
a=ssrc:7 cname:x\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 102\r\n\
c=IN IP4 0.0.0.0\r\n\
a=rtpmap:102 H264/90000\r\n\
a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n\
a=mid:1\r\n\
a=recvonly\r\n\
m=video 9 UDP/TLS/RTP/SAVPF 102 103\r\n\
c=IN IP4 0.0.0.0\r\n\
a=rtpmap:102 H264/90000\r\n\
a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r\n\
a=rtpmap:103 rtx/90000\r\n\
a=fmtp:103 apt=102\r\n\
a=mid:2\r\n\
a=recvonly\r\n";
        let answer = to_teams_answer(browser_answer, &remote, &mut counter()).unwrap();
        let parsed_answer = parse(&answer.sdp).unwrap();
        assert_eq!(
            parsed_answer.media[1].values("fmtp").collect::<Vec<_>>(),
            vec!["102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"]
        );
        assert_eq!(
            parsed_answer.media[2].values("fmtp").collect::<Vec<_>>(),
            vec![
                "102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e028;max-fs=8160;max-mbps=135000;max-fps=1500",
                "103 apt=102",
            ]
        );

        // RFC 6184 Section 8.2.2: without `level-asymmetry-allowed=1`, an answer must not raise
        // `profile-level-id` above the offered level, while still advertising receive limits.
        let symmetric_answer = browser_answer.replace("level-asymmetry-allowed=1;", "");
        let symmetric = to_teams_answer(&symmetric_answer, &remote, &mut counter()).unwrap();
        let parsed_symmetric = parse(&symmetric.sdp).unwrap();
        assert_eq!(
            parsed_symmetric.media[2].values("fmtp").collect::<Vec<_>>(),
            vec![
                "102 packetization-mode=1;profile-level-id=42e01f;max-fs=8160;max-mbps=135000;max-fps=1500",
                "103 apt=102",
            ]
        );
    }
}
