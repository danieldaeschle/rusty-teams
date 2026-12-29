use std::sync::LazyLock;

use graph::Chat;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::{Value, json};
use url::Url;

const MEETING_HOSTS: [&str; 3] = [
    "teams.microsoft.com",
    "teams.cloud.microsoft",
    "teams.live.com",
];
const WORK_DOMAIN: &str = "teams.microsoft.com";
const LIVE_DOMAIN: &str = "teams.live.com";
const MEETUP_SEGMENT: &str = "meetup-join";
const MEET_SEGMENT: &str = "meet";
const THREAD_PREFIX: &str = "19:";
const PASSCODE_KEY: &str = "p";
const CONTEXT_KEY: &str = "context";
/// `msteams:` from Outlook and most launchers; `web+msteams:` from the Teams web launcher on
/// desktop browsers when Microsoft turns on its `enableWebMsteamsProtocol` flag.
const APP_SCHEMES: [&str; 2] = ["msteams", "web+msteams"];
/// The launcher names the web host it came from in this parameter of a host-less link.
const FQDN_KEY: &str = "fqdn";
const MAX_OPENED_LINK: usize = 8 * 1024;

static URL_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"https://[^\s<>"'\])]+"#).expect("url pattern"));
static ANCHOR_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("a[href]").expect("anchor selector"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadMeeting {
    pub thread_id: String,
    /// The chat message the link points at (`/l/meetup-join/<thread>/<message>`); Teams anchors the meeting to it.
    pub message_id: Option<String>,
    pub tenant_id: String,
    pub organizer_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingCode {
    pub code: String,
    pub passcode: Option<String>,
    pub url: String,
}

/// How a meeting chat can be joined. Both fields may be set: `url` takes precedence, `target` is the fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMeeting {
    pub url: Option<String>,
    pub target: Option<ThreadMeeting>,
}

impl ChatMeeting {
    /// A meeting chat joins from its link, or from its organizer and tenant when the chat has no link.
    pub fn from_chat(chat: Chat) -> Option<Self> {
        let info = chat.online_meeting_info;
        let url = info
            .as_ref()
            .and_then(|info| info.join_web_url.clone())
            .filter(|url| !url.is_empty());
        let target = info.and_then(|info| {
            Some(ThreadMeeting {
                thread_id: chat.id,
                message_id: None,
                tenant_id: info.tenant_id.filter(|id| !id.is_empty())?,
                organizer_id: info.organizer_id.filter(|id| !id.is_empty())?,
            })
        });
        (url.is_some() || target.is_some()).then_some(Self { url, target })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeetingLink {
    Thread(ThreadMeeting),
    Code(MeetingCode),
}

impl MeetingCode {
    pub fn meeting_data(&self) -> Value {
        json!({
            "meetingCode": self.code,
            "passcode": self.passcode,
            "meetingUrl": self.url,
        })
    }
}

fn thread_meeting(url: &Url, segments: &[&str]) -> Option<ThreadMeeting> {
    let thread_id = percent_decode_str(segments.get(2)?).decode_utf8().ok()?;
    if !thread_id.starts_with(THREAD_PREFIX) {
        return None;
    }
    let context = url.query_pairs().find(|(key, _)| key == CONTEXT_KEY)?.1;
    let context: Value = serde_json::from_str(&context).ok()?;
    let text = |key: &str| {
        context
            .get(key)?
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let message_id = segments
        .get(3)
        .and_then(|segment| percent_decode_str(segment).decode_utf8().ok())
        .filter(|message| !message.is_empty())
        .map(|message| message.into_owned());
    Some(ThreadMeeting {
        thread_id: thread_id.into_owned(),
        message_id,
        tenant_id: text("Tid")?,
        organizer_id: text("Oid")?,
    })
}

fn meeting_code(url: &Url, segments: &[&str]) -> Option<MeetingCode> {
    let code = *segments.get(1)?;
    if code.is_empty() || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let passcode = url
        .query_pairs()
        .find(|(key, _)| key == PASSCODE_KEY)
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty());
    Some(MeetingCode {
        code: code.to_owned(),
        passcode,
        url: url.to_string(),
    })
}

/// Reconstructs a standard Teams `/l/meetup-join/...` link from thread, tenant, and organizer IDs
/// when no explicit invitation URL is available.
/// RFC 3986 unreserved characters (`-`, `.`, `_`, `~`) stay unencoded in Teams join URLs so
/// reconstructed links match Graph calendar `joinUrl` values under `normalize_join_url`.
const UNRESERVED_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub fn meetup_join_url(
    thread_id: &str,
    message_id: Option<&str>,
    tenant_id: &str,
    organizer_id: &str,
) -> Option<String> {
    let thread_id = thread_id.trim();
    let tenant_id = tenant_id.trim();
    let organizer_id = organizer_id.trim();
    if !thread_id.starts_with(THREAD_PREFIX) || tenant_id.is_empty() || organizer_id.is_empty() {
        return None;
    }
    let message_id = message_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("0");
    let context = json!({ "Tid": tenant_id, "Oid": organizer_id }).to_string();
    Some(format!(
        "https://{WORK_DOMAIN}/l/{MEETUP_SEGMENT}/{}/{}?{CONTEXT_KEY}={}",
        utf8_percent_encode(thread_id, UNRESERVED_ENCODE_SET),
        utf8_percent_encode(message_id, UNRESERVED_ENCODE_SET),
        utf8_percent_encode(&context, UNRESERVED_ENCODE_SET),
    ))
}

pub fn parse_meeting_link(text: &str) -> Option<MeetingLink> {
    let url = Url::parse(text.trim()).ok()?;
    if url.scheme() != "https" || !MEETING_HOSTS.contains(&url.host_str()?) {
        return None;
    }
    let segments: Vec<&str> = url.path_segments()?.collect();
    match segments.as_slice() {
        ["l", MEETUP_SEGMENT, ..] => thread_meeting(&url, &segments).map(MeetingLink::Thread),
        [MEET_SEGMENT, ..] => meeting_code(&url, &segments).map(MeetingLink::Code),
        _ => None,
    }
}

/// The web form of a meeting link another app opened with this one, `None` for any other link.
/// `msteams:/l/meetup-join/...` (or `web+msteams:`), as Outlook and the Teams web launcher open it, becomes
/// `https://teams.microsoft.com/l/meetup-join/...`; a Teams web meeting link stays as it is.
pub fn opened_meeting_link(text: &str) -> Option<String> {
    if text.len() > MAX_OPENED_LINK {
        return None;
    }
    teams_web_link(text).filter(|link| parse_meeting_link(link).is_some())
}

fn teams_web_link(text: &str) -> Option<String> {
    let url = Url::parse(text.trim()).ok()?;
    let host = url.host_str().filter(|host| !host.is_empty());
    match url.scheme() {
        "https" if host.is_some_and(|host| MEETING_HOSTS.contains(&host)) => Some(url.into()),
        scheme
            if APP_SCHEMES.contains(&scheme)
                && host.is_none_or(|host| MEETING_HOSTS.contains(&host)) =>
        {
            let named = url
                .query_pairs()
                .find(|(key, _)| key == FQDN_KEY)
                .and_then(|(_, value)| MEETING_HOSTS.into_iter().find(|host| *host == value));
            let host = host.or(named).unwrap_or_else(|| host_for_path(url.path()));
            let query = url
                .query()
                .map(|query| format!("?{query}"))
                .unwrap_or_default();
            Some(format!("https://{host}{}{query}", url.path()))
        }
        _ => None,
    }
}

/// A host-less `msteams:` link gets the host Teams uses for it: a meeting ID from Teams free
/// (93 to 95) is on teams.live.com, like [`meeting_code_from_id`] picks it.
fn host_for_path(path: &str) -> &'static str {
    let code = path
        .strip_prefix(&format!("/{MEET_SEGMENT}/"))
        .unwrap_or_default();
    match code.get(..2).and_then(|prefix| prefix.parse::<u8>().ok()) {
        Some(93..=95) => LIVE_DOMAIN,
        _ => WORK_DOMAIN,
    }
}

pub fn find_meeting_link(text: &str) -> Option<(String, MeetingLink)> {
    URL_PATTERN.find_iter(text).find_map(|candidate| {
        let url = candidate
            .as_str()
            .trim_end_matches(['.', ',', ';', ':', '!', '?']);
        parse_meeting_link(url).map(|link| (url.to_owned(), link))
    })
}

pub fn meeting_link_in_html(html: &str) -> Option<String> {
    // The host can be written with character references or percent encoding.
    if !html.contains("&#")
        && !html.contains('%')
        && !html.contains("&period;")
        && !html
            .as_bytes()
            .windows(6)
            .any(|window| window.eq_ignore_ascii_case(b"teams."))
    {
        return None;
    }
    let fragment = Html::parse_fragment(html);
    let linked = fragment
        .select(&ANCHOR_SELECTOR)
        .filter_map(|anchor| anchor.value().attr("href"))
        .find(|href| parse_meeting_link(href).is_some());
    match linked {
        Some(href) => Some(href.to_owned()),
        None => {
            let text = fragment.root_element().text().collect::<Vec<_>>().join(" ");
            find_meeting_link(&text).map(|(url, _)| url)
        }
    }
}

pub fn meeting_code_from_id(meeting_id: &str, passcode: &str) -> Option<MeetingCode> {
    let digits: String = meeting_id
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .collect();
    if digits.len() < 2 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let domain = match (
        digits[..1].parse::<u8>().ok()?,
        digits[..2].parse::<u8>().ok()?,
    ) {
        (2..=4, _) | (_, 90..=92) => WORK_DOMAIN,
        (_, 93..=95) => LIVE_DOMAIN,
        _ => return None,
    };
    let passcode: String = passcode.chars().filter(|c| !c.is_whitespace()).collect();
    let mut url = Url::parse(&format!("https://{domain}/{MEET_SEGMENT}/{digits}")).ok()?;
    if !passcode.is_empty() {
        url.query_pairs_mut().append_pair(PASSCODE_KEY, &passcode);
    }
    Some(MeetingCode {
        code: digits,
        passcode: (!passcode.is_empty()).then_some(passcode),
        url: url.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const THREAD: &str = "19:meeting_ZDk5@thread.v2";
    const JOIN_LINK: &str = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_ZDk5%40thread.v2/0?context=%7b%22Tid%22%3a%22tenant-1%22%2c%22Oid%22%3a%22organizer-1%22%7d";

    fn meeting_chat(info: Option<Value>) -> Chat {
        serde_json::from_value(json!({
            "id": THREAD,
            "chatType": "meeting",
            "onlineMeetingInfo": info,
        }))
        .unwrap()
    }

    #[test]
    fn a_chat_with_a_link_keeps_the_link_and_the_target() {
        let chat = meeting_chat(Some(json!({
            "joinWebUrl": JOIN_LINK, "tenantId": "tenant-1", "organizerId": "organizer-1"
        })));
        let meeting = ChatMeeting::from_chat(chat).unwrap();
        assert_eq!(meeting.url.as_deref(), Some(JOIN_LINK));
        assert_eq!(meeting.target.unwrap().tenant_id, "tenant-1");
    }

    #[test]
    fn a_chat_without_a_link_joins_from_organizer_and_tenant() {
        let chat = meeting_chat(Some(
            json!({"tenantId": "tenant-1", "organizerId": "organizer-1"}),
        ));
        let meeting = ChatMeeting::from_chat(chat).unwrap();
        assert_eq!(meeting.url, None);
        let target = meeting.target.unwrap();
        assert_eq!(target.thread_id, THREAD);
        assert_eq!(target.organizer_id, "organizer-1");
    }

    #[test]
    fn an_empty_link_counts_as_no_link() {
        let chat = meeting_chat(Some(json!({
            "joinWebUrl": "", "tenantId": "tenant-1", "organizerId": "organizer-1"
        })));
        assert_eq!(ChatMeeting::from_chat(chat).unwrap().url, None);
    }

    #[test]
    fn incomplete_metadata_without_a_link_is_not_joinable() {
        for info in [
            None,
            Some(json!({})),
            Some(json!({"tenantId": "tenant-1"})),
            Some(json!({"organizerId": "organizer-1"})),
            Some(json!({"tenantId": "", "organizerId": "organizer-1"})),
            Some(json!({"tenantId": "tenant-1", "organizerId": ""})),
        ] {
            assert_eq!(ChatMeeting::from_chat(meeting_chat(info)), None);
        }
    }

    fn thread(link: Option<MeetingLink>) -> ThreadMeeting {
        match link {
            Some(MeetingLink::Thread(meeting)) => meeting,
            other => panic!("not a thread link: {other:?}"),
        }
    }

    #[test]
    fn a_meetup_join_link_gives_thread_tenant_and_organizer() {
        let meeting = thread(parse_meeting_link(JOIN_LINK));
        assert_eq!(meeting.thread_id, THREAD);
        assert_eq!(meeting.tenant_id, "tenant-1");
        assert_eq!(meeting.organizer_id, "organizer-1");
    }

    #[test]
    fn a_meetup_join_link_on_the_new_host_parses_too() {
        let link = JOIN_LINK.replace("teams.microsoft.com", "teams.cloud.microsoft");
        assert_eq!(thread(parse_meeting_link(&link)).thread_id, THREAD);
    }

    #[test]
    fn a_channel_meeting_link_keeps_the_message_it_is_anchored_to() {
        let link = "https://teams.microsoft.com/l/meetup-join/19%3a3a7f%40thread.tacv2/1797033417047?context=%7b%22Tid%22%3a%22tenant-1%22%2c%22Oid%22%3a%22organizer-1%22%7d";
        assert_eq!(
            thread(parse_meeting_link(link)).message_id.as_deref(),
            Some("1797033417047")
        );
        // Meeting links without an anchored message end in "/0", which is also the default.
        assert_eq!(
            thread(parse_meeting_link(JOIN_LINK)).message_id.as_deref(),
            Some("0")
        );
    }

    #[test]
    fn a_meetup_join_link_without_a_usable_context_is_invalid() {
        let bare = "https://teams.microsoft.com/l/meetup-join/19%3ameeting_ZDk5%40thread.v2/0";
        assert_eq!(parse_meeting_link(bare), None);
        let broken = format!("{bare}?context=not-json");
        assert_eq!(parse_meeting_link(&broken), None);
        let no_organizer = format!("{bare}?context=%7b%22Tid%22%3a%22t%22%7d");
        assert_eq!(parse_meeting_link(&no_organizer), None);
        let not_a_thread = JOIN_LINK.replace("19%3ameeting", "20%3ameeting");
        assert_eq!(parse_meeting_link(&not_a_thread), None);
    }

    #[test]
    fn an_app_link_becomes_the_web_link_of_the_same_meeting() {
        let app_link = JOIN_LINK.replace("https://teams.microsoft.com", "msteams:")
            + "&anon=true&deeplinkId=d1";
        let web = teams_web_link(&app_link).unwrap();
        assert!(web.starts_with("https://teams.microsoft.com/l/meetup-join/"));
        assert_eq!(thread(parse_meeting_link(&web)).thread_id, THREAD);
        let with_host = JOIN_LINK.replace("https://", "msteams://");
        assert_ne!(with_host, JOIN_LINK);
        assert_eq!(
            thread(parse_meeting_link(&teams_web_link(&with_host).unwrap())).thread_id,
            THREAD
        );
        assert_eq!(
            teams_web_link("msteams:/meet/123?p=abc").as_deref(),
            Some("https://teams.microsoft.com/meet/123?p=abc")
        );
        assert_eq!(teams_web_link(JOIN_LINK).as_deref(), Some(JOIN_LINK));
        assert_eq!(
            teams_web_link("msteams:/meet/9412345?p=x").as_deref(),
            Some("https://teams.live.com/meet/9412345?p=x")
        );
    }

    #[test]
    fn the_web_launcher_link_opens_on_the_host_it_names() {
        let launched = "web+msteams:/meet/3123456789012?p=abc&anon=true&deeplinkId=d1&launchAgent=join_launcher&type=meet&fqdn=teams.microsoft.com";
        let web = opened_meeting_link(launched).unwrap();
        assert!(web.starts_with("https://teams.microsoft.com/meet/3123456789012?p=abc&"));
        let live = launched.replace("fqdn=teams.microsoft.com", "fqdn=teams.live.com");
        assert!(
            teams_web_link(&live)
                .unwrap()
                .starts_with("https://teams.live.com/meet/")
        );
        let foreign = launched.replace("fqdn=teams.microsoft.com", "fqdn=evil.example");
        assert!(
            teams_web_link(&foreign)
                .unwrap()
                .starts_with("https://teams.microsoft.com/meet/")
        );
        let web_thread = JOIN_LINK.replace("https://teams.microsoft.com", "web+msteams:");
        assert_eq!(
            thread(parse_meeting_link(
                &opened_meeting_link(&web_thread).unwrap()
            ))
            .thread_id,
            THREAD
        );
    }

    #[test]
    fn only_meeting_links_are_opened() {
        let app_link = JOIN_LINK.replace("https://teams.microsoft.com", "msteams:");
        assert!(opened_meeting_link(&app_link).is_some());
        assert!(opened_meeting_link("msteams:/meet/123?p=abc").is_some());
        assert_eq!(opened_meeting_link("msteams:/l/chat/0/0"), None);
        let long = format!("{app_link}&x={}", "a".repeat(MAX_OPENED_LINK));
        assert_eq!(opened_meeting_link(&long), None);
        assert_eq!(
            opened_meeting_link("https://teams.microsoft.com/l/message/19:a@thread.v2/1"),
            None
        );
    }

    #[test]
    fn links_to_other_hosts_or_schemes_are_no_teams_links() {
        assert_eq!(
            teams_web_link("msteams://evil.example/l/meetup-join/x"),
            None
        );
        assert_eq!(teams_web_link("https://evil.example/l/meetup-join/x"), None);
        assert_eq!(
            teams_web_link("http://teams.microsoft.com/l/meetup-join/x"),
            None
        );
        assert_eq!(teams_web_link("file:///etc/passwd"), None);
        assert_eq!(teams_web_link("not a link"), None);
    }

    #[test]
    fn a_meet_link_gives_code_and_passcode() {
        let link = parse_meeting_link("https://teams.cloud.microsoft/meet/123456789012?p=AbC12xyz");
        let Some(MeetingLink::Code(code)) = link else {
            panic!("not a code link");
        };
        assert_eq!(code.code, "123456789012");
        assert_eq!(code.passcode.as_deref(), Some("AbC12xyz"));
        let without = parse_meeting_link("https://teams.microsoft.com/meet/9876543210");
        let Some(MeetingLink::Code(code)) = without else {
            panic!("not a code link");
        };
        assert_eq!(code.passcode, None);
    }

    #[test]
    fn other_links_are_no_meeting_links() {
        for text in [
            "",
            "hello",
            "https://example.com/meet/123456789012?p=x",
            "https://teams.microsoft.com/l/message/19:abc/1",
            "https://teams.microsoft.com/meet/",
            "https://teams.microsoft.com/meet/bad id",
            "http://teams.microsoft.com/meet/123456789012",
        ] {
            assert_eq!(parse_meeting_link(text), None, "{text}");
        }
    }

    #[test]
    fn a_link_is_found_inside_a_sentence_and_inside_markdown() {
        let sentence = format!("Join here {JOIN_LINK}, see you.");
        let (url, link) = find_meeting_link(&sentence).unwrap();
        assert_eq!(url, JOIN_LINK);
        assert!(matches!(link, MeetingLink::Thread(_)));
        let markdown = "[our call](https://teams.microsoft.com/meet/123456789012?p=abc)";
        let (url, _) = find_meeting_link(markdown).unwrap();
        assert_eq!(url, "https://teams.microsoft.com/meet/123456789012?p=abc");
        assert_eq!(find_meeting_link("see https://example.com/x"), None);
    }

    #[test]
    fn a_meeting_link_is_found_in_an_anchor_or_in_plain_html_text() {
        let anchor = format!("<p>Join: <a href=\"{JOIN_LINK}\">Click here</a></p>");
        assert_eq!(meeting_link_in_html(&anchor).as_deref(), Some(JOIN_LINK));
        let plain = format!("<p>Join {JOIN_LINK}</p>");
        assert_eq!(meeting_link_in_html(&plain).as_deref(), Some(JOIN_LINK));
        for dot in ["&#46;", "&#x2e;", "&period;", "%2e"] {
            let encoded = anchor.replace("teams.", &format!("teams{dot}"));
            assert_eq!(meeting_link_in_html(&encoded).as_deref(), Some(JOIN_LINK));
        }
        let percent = anchor.replace("teams.", "teams%2e");
        assert!(meeting_link_in_html(&percent).is_some());
        assert_eq!(
            meeting_link_in_html("<p>see <a href=\"https://example.com\">x</a></p>"),
            None
        );
    }

    #[test]
    fn a_meeting_id_with_spaces_and_a_passcode_becomes_a_meet_link() {
        let code = meeting_code_from_id("234 567 890 123", " Ab Cd12 ").unwrap();
        assert_eq!(code.code, "234567890123");
        assert_eq!(code.passcode.as_deref(), Some("AbCd12"));
        assert_eq!(
            code.url,
            "https://teams.microsoft.com/meet/234567890123?p=AbCd12"
        );
        assert_eq!(
            meeting_code_from_id("93-456-789-012", "").unwrap().url,
            "https://teams.live.com/meet/93456789012"
        );
        assert_eq!(
            meeting_code_from_id("91 234 567 890", "x").unwrap().code,
            "91234567890"
        );
    }

    #[test]
    fn a_meeting_id_needs_digits_from_a_known_cloud() {
        assert_eq!(meeting_code_from_id("", "x"), None);
        assert_eq!(meeting_code_from_id("12abc", "x"), None);
        assert_eq!(meeting_code_from_id("1234567890", "x"), None);
        assert_eq!(meeting_code_from_id("96 1234 5678", "x"), None);
    }

    #[test]
    fn the_request_body_carries_code_passcode_and_url() {
        let code = meeting_code_from_id("234567890123", "pw").unwrap();
        assert_eq!(
            code.meeting_data(),
            json!({
                "meetingCode": "234567890123",
                "passcode": "pw",
                "meetingUrl": "https://teams.microsoft.com/meet/234567890123?p=pw",
            })
        );
    }
}
