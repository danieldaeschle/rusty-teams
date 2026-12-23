use std::collections::HashMap;
use std::sync::LazyLock;

use regex::{Captures, Regex, RegexBuilder, escape};

use super::common_words::is_common_word;

pub const SELF_PLACEHOLDER: &str = "self";
pub const ECHO_PLACEHOLDER: &str = "echo-bot";
const ORGID_PREFIX: &str = "8:orgid:";
const MIN_NAME_PART: usize = 3;
const ID_SEGMENT_MIN: usize = 8;
const REMOVED: &str = "[removed]";

fn compiled(pattern: &str) -> Regex {
    Regex::new(pattern).expect("scrub pattern compiles")
}

static URL: LazyLock<Regex> =
    LazyLock::new(|| compiled(r#"(?i)\b[a-z][a-z0-9+.-]*://[^\s"'<>)\]]+"#));
static JWT: LazyLock<Regex> = LazyLock::new(|| compiled(r"\beyJ[\w-]+\.[\w-]+\.[\w-]*"));
static COOKIE: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"(?i)\b(set-cookie|cookie)\s*[:=][^\n]*"));
static BEARER: LazyLock<Regex> = LazyLock::new(|| compiled(r"(?i)\b(bearer|basic)\s+[\w\-.~+/=]+"));
const CREDENTIAL_KEYS: &str = "access_token|refresh_token|id_token|auth_token|authtoken|x-skypetoken|skypetoken|token|client_secret|secret|api_key|apikey|authorization|password|passwd|signature|sig";
// Single-nested JSON/Debug escaping (4k+3 backslashes stay inside as escaped quotes; 4k+1 close).
// Quoted branches fall back to (?Rm:$) so truncated values redact without swallowing the next line.
const QUOTED_CREDENTIAL_VALUE: &str = r#"\\"(?:\\\\\\\\|\\\\\\"|\\\\|\\[^"\\\r\n]|[^"\\\r\n])*(?:\\"|(?Rm:$))|"(?:\\[^\r\n]|[^"\\\r\n])*(?:"|(?Rm:$))|'(?:\\[^\r\n]|[^'\\\r\n])*(?:'|(?Rm:$))"#;
// Quoted-key form stops unquoted values before `}`/`]` to preserve JSON structure;
// plain unquoted `key=value` keeps `}`/`]` inside passwords and other secrets.
static QUOTED_CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    compiled(&format!(
        r#"(?i)(?:\\"|["'])({CREDENTIAL_KEYS})(?:\\"|["'])\s*[:=]\s*(?:{QUOTED_CREDENTIAL_VALUE}|[^\s&;,}}\]]+)"#
    ))
});
static CREDENTIAL: LazyLock<Regex> = LazyLock::new(|| {
    compiled(&format!(
        r#"(?i)\b({CREDENTIAL_KEYS})\b\s*[:=]\s*(?:(?:{QUOTED_CREDENTIAL_VALUE})[^\s&;,]*|[^\s&;,]+)"#
    ))
});
static ICE_CREDENTIAL: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"(?i)\b(ice-ufrag|ice-pwd|ufrag|pwd)\b[:=\s]+\S+"));
static FINGERPRINT: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"(?i)\b(?:[0-9a-f]{2}:){15,}[0-9a-f]{2}\b"));
static THREAD: LazyLock<Regex> =
    LazyLock::new(|| compiled(r#"\b19:[^\s,;"'<>()]+@[A-Za-z0-9.\-]+"#));
static ENCODED_THREAD: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"(?i)\b19%3a\S+?%40[A-Za-z0-9.\-]+"));
static MRI: LazyLock<Regex> = LazyLock::new(|| {
    compiled(
        r#"\b(?:8:(?:orgid|live|acs|teamsvisitor|spo|gid):[A-Za-z0-9_.+\-=]+|28:[A-Za-z0-9_.\-]{8,}|4:\+?\d{5,})"#,
    )
});
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"[A-Za-z0-9._%+'\-]+@[A-Za-z0-9\-]+(?:\.[A-Za-z0-9\-]+)+"));
static UUID: LazyLock<Regex> = LazyLock::new(|| {
    compiled(r"(?i)\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b")
});
const HEXTET: &str = "[0-9a-f]{1,4}";
const IPV4_PATTERN: &str = r"(?:\d{1,3}\.){3}\d{1,3}";
const IPV6_ZONE: &str = r"(?:%[0-9a-zA-Z_\-]+(?:\.[0-9a-zA-Z_\-]+)*)?";
static IPV4: LazyLock<Regex> = LazyLock::new(|| compiled(&format!(r"\b{IPV4_PATTERN}\b")));
static IPV6: LazyLock<Regex> = LazyLock::new(|| {
    let hextet = HEXTET;
    let ipv4 = IPV4_PATTERN;
    let zone = IPV6_ZONE;
    // IPv4-embedded forms precede pure-hextet forms because regex is leftmost-first.
    let pattern = format!(
        "(?i)(?:\
            \\b(?:{hextet}:){{6}}{ipv4}\\b\
            |\\b(?:{hextet}:){{5}}:{ipv4}\\b\
            |\\b(?:{hextet}:){{4}}:(?:{hextet}:)?{ipv4}\\b\
            |\\b(?:{hextet}:){{3}}:(?:{hextet}:){{0,2}}{ipv4}\\b\
            |\\b(?:{hextet}:){{2}}:(?:{hextet}:){{0,3}}{ipv4}\\b\
            |\\b{hextet}::(?:{hextet}:){{0,4}}{ipv4}\\b\
            |::(?:{hextet}:){{0,5}}{ipv4}\\b\
            |\\b(?:{hextet}:){{7}}{hextet}\\b\
            |(?:\\b{hextet}:){{1,7}}:(?:(?:{hextet}(?::{hextet}){{0,6}})\\b)?\
            |::(?:{hextet}:){{0,6}}{hextet}\\b\
        ){zone}"
    );
    compiled(&pattern)
});
static PHONE: LazyLock<Regex> = LazyLock::new(|| compiled(r"\+\d[\d ()\-/]{6,}\d"));
static OPAQUE: LazyLock<Regex> = LazyLock::new(|| compiled(r"[A-Za-z0-9+/_\-]{40,}={0,2}"));

#[derive(Debug, Clone)]
struct NameMatch {
    name: String,
    placeholder: String,
    exact_case: bool,
}

impl NameMatch {
    fn matches(&self, text: &str) -> bool {
        if self.exact_case {
            self.name == text
        } else {
            self.name.to_lowercase() == text.to_lowercase()
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Scrubber {
    people: HashMap<String, String>,
    names: Vec<NameMatch>,
    meetings: HashMap<String, String>,
    identifiers: HashMap<String, String>,
    person_count: usize,
}

impl Scrubber {
    pub fn new() -> Self {
        Scrubber::default()
    }

    pub fn register_self(&mut self, mri: &str, display_name: &str, email: &str) {
        for key in [mri, email]
            .into_iter()
            .filter(|key| !key.trim().is_empty())
        {
            self.alias(key, SELF_PLACEHOLDER);
        }
        self.add_name(display_name, SELF_PLACEHOLDER);
    }

    pub fn register_person(&mut self, mri: &str, display_name: &str) {
        let placeholder = if mri == calling::signaling::ECHO_BOT_MRI {
            self.alias(mri, ECHO_PLACEHOLDER);
            if !display_name.trim().is_empty() {
                self.push_name(display_name, ECHO_PLACEHOLDER, false);
            }
            return;
        } else if mri.is_empty() {
            self.person(display_name)
        } else {
            self.person(mri)
        };
        self.add_name(display_name, &placeholder);
    }

    pub fn person(&mut self, key: &str) -> String {
        let normalized = normalize(key);
        if let Some(found) = self.people.get(&normalized) {
            return found.clone();
        }
        self.person_count += 1;
        let placeholder = format!("person-{}", self.person_count);
        self.alias(key, &placeholder);
        placeholder
    }

    fn alias(&mut self, key: &str, placeholder: &str) {
        let normalized = normalize(key);
        if let Some(user_id) = normalized.strip_prefix(ORGID_PREFIX) {
            self.people
                .insert(user_id.to_owned(), placeholder.to_owned());
        }
        self.people.insert(normalized, placeholder.to_owned());
    }

    fn add_name(&mut self, name: &str, placeholder: &str) {
        if name.trim().is_empty() {
            return;
        }
        let full_name = name.trim();
        let parts: Vec<&str> = full_name
            .split(|character: char| !character.is_alphanumeric())
            .filter(|part| !part.is_empty())
            .collect();
        if full_name.chars().count() > 1 {
            self.push_name(
                full_name,
                placeholder,
                parts.len() == 1 && is_common_word(full_name),
            );
        }
        for part in parts.into_iter().filter(|part| is_name_part(part)) {
            self.push_name(part, placeholder, is_common_word(part));
        }
    }

    /// `exact_case`: a dictionary word only counts as the name in the name's own spelling ("Mark", not "mark").
    fn push_name(&mut self, name: &str, placeholder: &str, exact_case: bool) {
        if self
            .names
            .iter()
            .any(|known| known.name.eq_ignore_ascii_case(name))
        {
            return;
        }
        self.names.push(NameMatch {
            name: name.to_owned(),
            placeholder: placeholder.to_owned(),
            exact_case,
        });
    }

    pub fn scrub(&mut self, text: &str) -> String {
        let mut text = URL
            .replace_all(text, |captures: &Captures| scrub_url(&captures[0]))
            .into_owned();
        text = JWT.replace_all(&text, REMOVED).into_owned();
        text = COOKIE.replace_all(&text, "$1: [removed]").into_owned();
        text = BEARER.replace_all(&text, "$1 [removed]").into_owned();
        text = QUOTED_CREDENTIAL
            .replace_all(&text, "$1 [removed]")
            .into_owned();
        text = CREDENTIAL.replace_all(&text, "$1 [removed]").into_owned();
        text = ICE_CREDENTIAL
            .replace_all(&text, "$1 [removed]")
            .into_owned();
        text = FINGERPRINT.replace_all(&text, "[fingerprint]").into_owned();
        text = THREAD
            .replace_all(&text, |captures: &Captures| self.meeting(&captures[0]))
            .into_owned();
        text = ENCODED_THREAD
            .replace_all(&text, |captures: &Captures| self.meeting(&captures[0]))
            .into_owned();
        text = MRI
            .replace_all(&text, |captures: &Captures| self.person(&captures[0]))
            .into_owned();
        text = EMAIL
            .replace_all(&text, |captures: &Captures| self.person(&captures[0]))
            .into_owned();
        text = PHONE
            .replace_all(&text, |captures: &Captures| self.person(&captures[0]))
            .into_owned();
        text = UUID
            .replace_all(&text, |captures: &Captures| self.identifier(&captures[0]))
            .into_owned();
        text = IPV6.replace_all(&text, "[ip]").into_owned();
        text = IPV4.replace_all(&text, "[ip]").into_owned();
        text = self.replace_names(&text);
        OPAQUE.replace_all(&text, REMOVED).into_owned()
    }

    fn meeting(&mut self, key: &str) -> String {
        let next = self.meetings.len() + 1;
        self.meetings
            .entry(normalize(key))
            .or_insert_with(|| format!("meeting-{next}"))
            .clone()
    }

    fn identifier(&mut self, key: &str) -> String {
        let normalized = normalize(key);
        if let Some(found) = self.people.get(&normalized) {
            return found.clone();
        }
        let next = self.identifiers.len() + 1;
        self.identifiers
            .entry(normalized)
            .or_insert_with(|| format!("id-{next}"))
            .clone()
    }

    fn replace_names(&self, text: &str) -> String {
        if self.names.is_empty() {
            return text.to_owned();
        }
        let text_length = text.chars().count();
        let mut ordered: Vec<&NameMatch> = self
            .names
            .iter()
            .filter(|entry| entry.name.chars().count() <= text_length)
            .collect();
        if ordered.is_empty() {
            return text.to_owned();
        }
        ordered.sort_by_key(|entry| std::cmp::Reverse(entry.name.chars().count()));
        let alternatives: Vec<String> = ordered
            .iter()
            .map(|entry| {
                if entry.exact_case {
                    escape(&entry.name)
                } else {
                    format!("(?i:{})", escape(&entry.name))
                }
            })
            .collect();
        let pattern = format!(r"\b(?:{})\b", alternatives.join("|"));
        let Ok(names) = RegexBuilder::new(&pattern)
            .size_limit(64 * 1024 * 1024)
            .build()
        else {
            return REMOVED.to_owned();
        };
        names
            .replace_all(text, |captures: &Captures| {
                ordered
                    .iter()
                    .find(|entry| entry.matches(&captures[0]))
                    .map_or_else(|| REMOVED.to_owned(), |entry| entry.placeholder.clone())
            })
            .into_owned()
    }
}

fn is_name_part(part: &str) -> bool {
    part.chars().count() >= MIN_NAME_PART
        && !part.chars().all(|character| character.is_ascii_digit())
        && (!is_common_word(part) || part.chars().next().is_some_and(char::is_uppercase))
}

fn normalize(key: &str) -> String {
    key.trim().to_lowercase()
}

pub fn scrub_url(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let (authority_and_path, has_query) = match rest.find(['?', '#']) {
        Some(position) => (&rest[..position], true),
        None => (rest, false),
    };
    let (authority, path) = match authority_and_path.find('/') {
        Some(position) => authority_and_path.split_at(position),
        None => (authority_and_path, ""),
    };
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host_name = host.split(':').next().unwrap_or(host);
    let host = if IPV4.is_match(host_name) || host.starts_with('[') {
        "[ip]".to_owned()
    } else {
        host.to_lowercase()
    };
    let path: Vec<String> = path
        .split('/')
        .map(|segment| {
            if is_identifier_segment(segment) {
                "{id}".to_owned()
            } else {
                segment.to_owned()
            }
        })
        .collect();
    let query = if has_query { "?..." } else { "" };
    format!("{scheme}://{host}{}{query}", path.join("/"))
}

fn is_identifier_segment(segment: &str) -> bool {
    let has_digit = segment.chars().any(|character| character.is_ascii_digit());
    let encoded = segment.contains(['@', ':', '%', '=']);
    encoded || (segment.chars().count() >= ID_SEGMENT_MIN && has_digit) || UUID.is_match(segment)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrubber() -> Scrubber {
        let mut scrubber = Scrubber::new();
        scrubber.register_self(
            "8:orgid:11111111-2222-3333-4444-555555555555",
            "Daniel Daeschle",
            "daniel@example.com",
        );
        scrubber.register_person(
            "8:orgid:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "Mara Lindqvist",
        );
        scrubber
    }

    const FIXTURE: &str = "\
Mara Lindqvist called 8:orgid:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee from daniel@example.com; \
Daniel Daeschle answered. Colleague jonas.ortega@contoso.com and +49 170 1234567 joined, also 8:orgid:99999999-8888-7777-6666-555555555555 and 4:+4917012345678. \
Thread 19:meeting_ZmFrZWlkMTIzNDU2Nzg5@thread.v2 and 19:abc123_def456@unq.gbl.spaces. \
GET https://emea.ng.msg.teams.microsoft.com/v1/users/ME/conversations/19%3Aabc%40thread.v2/messages?token=abc123&skypetoken=zzz#frag \
Authorization: Bearer abcdef.ghijkl.mnopqr and eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiIxMjM0In0.c2lnbmF0dXJl. \
Cookie: session=abc; other=def\n\
Retry with access_token=hunter2 failed. \
a=ice-ufrag:Xy12 a=ice-pwd:supersecretpasswordvalue12 candidate 1 UDP 2122 203.0.113.9 50000 typ host ufrag Xy12 and 2001:db8:85a3::8a2e:370:7334 \
a=fingerprint:sha-256 AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89:AB:CD:EF:01:23:45:67:89 \
opaque QWxhZGRpbjpvcGVuIHNlc2FtZVF1ZXJ5U3RyaW5nVGhhdElzTG9uZ0Vub3VnaEZvckFUb2tlbg \
meeting id 12345678-aaaa-bbbb-cccc-1234567890ab at 12:30:45.";

    #[test]
    fn an_oversized_name_does_not_hide_unrelated_diagnostics() {
        let mut scrubber = Scrubber::new();
        // Unicode case folding exceeds regex's compiled-size limit without a huge input.
        scrubber.push_name(&"Ж".repeat(500_000), "person-1", false);
        scrubber.push_name("Sensitive Person", "person-2", false);
        assert_eq!(
            scrubber.replace_names("Sensitive Person joined"),
            "person-2 joined"
        );
    }

    #[test]
    fn nothing_personal_survives_the_fixture() {
        let scrubbed = scrubber().scrub(FIXTURE);
        for leaked in [
            "Mara",
            "Lindqvist",
            "Daniel",
            "Daeschle",
            "daniel@",
            "example.com",
            "jonas",
            "contoso",
            "+49",
            "1234567",
            "aaaaaaaa",
            "99999999",
            "11111111",
            "ZmFrZW",
            "abc123",
            "def456",
            "skypetoken=zzz",
            "token=abc",
            "abcdef.ghijkl",
            "eyJ",
            "session=abc",
            "access_token=hunter2",
            "Xy12",
            "supersecret",
            "203.0.113.9",
            "2001:db8",
            "AB:CD:EF",
            "QWxhZGRp",
            "12345678-aaaa",
        ] {
            assert!(!scrubbed.contains(leaked), "{leaked} leaked in: {scrubbed}");
        }
    }

    #[test]
    fn people_get_stable_placeholders_across_forms() {
        let mut scrubber = scrubber();
        let scrubbed = scrubber.scrub("Mara Lindqvist 8:orgid:AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee mara");
        assert_eq!(scrubbed, "person-1 person-1 person-1 person-1");
        assert_eq!(scrubber.scrub("daniel@example.com Daniel"), "self self");
        assert_eq!(
            scrubber.scrub("8:orgid:99999999-8888-7777-6666-555555555555"),
            "person-2"
        );
        assert_eq!(
            scrubber.scrub("jonas.ortega@contoso.com 8:orgid:99999999-8888-7777-6666-555555555555"),
            "person-3 person-2"
        );
    }

    #[test]
    fn threads_become_numbered_meetings() {
        let mut scrubber = Scrubber::new();
        let scrubbed =
            scrubber.scrub("19:abc@thread.v2 then 19:def@thread.v2 then 19:abc@thread.v2");
        assert_eq!(scrubbed, "meeting-1 then meeting-2 then meeting-1");
    }

    #[test]
    fn urls_keep_host_and_path_shape() {
        assert_eq!(
            scrub_url(
                "https://Host.Example.com/v1/users/ME/conversations/19%3Aabc%40thread.v2/messages/1699999999999?x=1"
            ),
            "https://host.example.com/v1/users/ME/conversations/{id}/messages/{id}?..."
        );
        assert_eq!(
            scrub_url("https://203.0.113.9:3478/turn"),
            "https://[ip]/turn"
        );
        assert_eq!(
            scrub_url("https://user:pass@host.example.com/a"),
            "https://host.example.com/a"
        );
    }

    #[test]
    fn plain_diagnostics_stay_readable() {
        let mut scrubber = scrubber();
        let text = "ICE state Connected at 12:30:45, in packets=1200 level=0.031 mixer reports 4 (rtt 31 ms)";
        assert_eq!(scrubber.scrub(text), text);
    }

    #[test]
    fn common_words_in_a_name_are_only_replaced_in_the_names_spelling() {
        let mut scrubber = Scrubber::new();
        scrubber.register_person(
            "8:orgid:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "Check Testperson",
        );
        scrubber.register_person("8:orgid:99999999-8888-7777-6666-555555555555", "Max Video");
        assert_eq!(
            scrubber.scrub(
                "check video max bitrate, Check Testperson and Max Video joined, testperson left"
            ),
            "check video max bitrate, person-1 and person-2 joined, person-1 left"
        );
    }

    #[test]
    fn name_parts_match_only_whole_words() {
        let mut scrubber = Scrubber::new();
        scrubber.register_person(
            "8:orgid:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "Quilla Brandtmoor",
        );
        assert_eq!(
            scrubber.scrub("Quillay quilla Brandtmoorish BRANDTMOOR"),
            "Quillay person-1 Brandtmoorish person-1"
        );
    }

    #[test]
    fn short_and_numeric_name_parts_are_ignored() {
        let mut scrubber = Scrubber::new();
        scrubber.register_person(
            "8:orgid:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "Yu Zentrel 2024",
        );
        assert_eq!(
            scrubber.scrub("yu 2024 Zentrel Yu Zentrel 2024"),
            "yu 2024 person-1 person-1"
        );
    }

    #[test]
    fn a_single_word_common_name_is_replaced_only_in_its_spelling() {
        let mut scrubber = Scrubber::new();
        scrubber.register_person("8:orgid:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", "Test");
        assert_eq!(scrubber.scrub("test call Test"), "test call person-1");
    }

    #[test]
    fn a_given_name_that_is_a_word_is_still_replaced_when_capitalized() {
        let mut scrubber = Scrubber::new();
        scrubber.register_person(
            "8:orgid:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
            "Mark Zentrel",
        );
        assert_eq!(
            scrubber.scrub("Mark joined, mark the stream"),
            "person-1 joined, mark the stream"
        );
    }

    #[test]
    fn the_echo_bot_is_named_not_numbered() {
        let mut scrubber = Scrubber::new();
        scrubber.register_person(calling::signaling::ECHO_BOT_MRI, "Teams echo");
        assert_eq!(
            scrubber.scrub(&format!("{} Teams echo", calling::signaling::ECHO_BOT_MRI)),
            "echo-bot echo-bot"
        );
    }

    #[test]
    fn ipv4_mapped_and_embedded_ipv6_addresses_collapse_to_one_placeholder() {
        let mut scrubber = scrubber();
        // Issue #1445 verbatim inputs.
        assert_eq!(
            scrubber.scrub("candidate ::ffff:203.0.113.9 50000"),
            "candidate [ip] 50000"
        );
        assert_eq!(
            scrubber.scrub("candidate 2001:db8::203.0.113.9 50000"),
            "candidate [ip] 50000"
        );
        assert_eq!(
            scrubber.scrub("candidate 0:0:0:0:0:ffff:192.168.1.50 50000"),
            "candidate [ip] 50000"
        );

        // Additional uncompressed, compressed, uppercase, zone-ID, and bracketed forms.
        for (input, expected) in [
            ("0:0:0:0:0:0:192.168.1.50", "[ip]"),
            ("2001:0db8:0000:0000:0000:ff00:192.0.2.1", "[ip]"),
            ("::203.0.113.9", "[ip]"),
            ("64:ff9b::203.0.113.9", "[ip]"),
            ("::FFFF:203.0.113.9", "[ip]"),
            ("2001:db8::1:2:3:203.0.113.9", "[ip]"),
            ("fe80::1%eth0", "[ip]"),
            ("::ffff:203.0.113.9%eth0", "[ip]"),
            ("[::ffff:203.0.113.9]:50000", "[[ip]]:50000"),
            ("fe80::1%eth0.10, ok", "[ip], ok"),
            ("fe80::1%eth0.", "[ip]."),
            ("1:2:3:4:5::203.0.113.9", "[ip]"),
            ("1:2:3:4::5:203.0.113.9", "[ip]"),
            ("fe80::203.0.113.9", "[ip]"),
        ] {
            assert_eq!(scrubber.scrub(input), expected, "input: {input}");
        }

        assert_eq!(
            scrub_url("https://[::ffff:203.0.113.9]:3478/turn"),
            "https://[ip]/turn"
        );
    }

    #[test]
    fn json_and_quoted_credentials_are_redacted_without_swallowing_siblings() {
        let mut scrubber = scrubber();
        // Issue #1445 verbatim input.
        let verbatim = r#"HTTP 401 {"access_token":"short_secret_123","skypetoken":"abc987","client_secret":"xyz123"}"#;
        let scrubbed = scrubber.scrub(verbatim);
        for leaked in ["short_secret_123", "abc987", "xyz123"] {
            assert!(!scrubbed.contains(leaked), "{leaked} leaked in: {scrubbed}");
        }
        assert_eq!(
            scrubbed,
            "HTTP 401 {access_token [removed],skypetoken [removed],client_secret [removed]}"
        );

        // Spaced JSON, escaped JSON, escaped quotes in values, single quotes, trailing brace,
        // compound keys, and authorization with Bearer + non-Bearer values.
        assert_eq!(
            scrubber.scrub(r#"{"client_secret": "short val", "status": "denied"}"#),
            r#"{client_secret [removed], "status": "denied"}"#
        );
        assert_eq!(
            scrubber.scrub(r#"\"access_token\":\"abc123\",\"next\":\"keep\""#),
            r#"access_token [removed],\"next\":\"keep\""#
        );
        assert_eq!(
            scrubber.scrub(r#"{"client_secret":"a\"b123","next":"keep"}"#),
            r#"{client_secret [removed],"next":"keep"}"#
        );
        assert_eq!(
            scrubber.scrub(r#"{"client_secret":"a\\","next":"keep"}"#),
            r#"{client_secret [removed],"next":"keep"}"#
        );
        assert_eq!(
            scrubber.scrub("'client_secret':'xyz123','next':'keep'"),
            "client_secret [removed],'next':'keep'"
        );
        assert_eq!(
            scrubber.scrub(r#"{"client_secret":"xyz123"}"#),
            "{client_secret [removed]}"
        );
        assert_eq!(
            scrubber
                .scrub(r#"{"api_key":"k123","auth_token":"t456","x-skypetoken":"s789","ok":1}"#),
            r#"{api_key [removed],auth_token [removed],x-skypetoken [removed],"ok":1}"#
        );
        assert_eq!(scrubber.scrub(r#"{"apikey":"k999"}"#), "{apikey [removed]}");
        assert_eq!(
            scrubber.scrub(r#"{"authorization":"short_tok","ok":1}"#),
            r#"{authorization [removed],"ok":1}"#
        );
        let bearer_json = scrubber.scrub(r#"{"authorization":"Bearer short_tok","ok":1}"#);
        assert!(
            !bearer_json.contains("short_tok"),
            "leaked in: {bearer_json}"
        );
        assert_eq!(bearer_json, r#"{authorization [removed],"ok":1}"#);
        let escaped_inner =
            scrubber.scrub(r#"{\"client_secret\":\"a\\\"b123\",\"next\":\"keep\"}"#);
        assert!(
            !escaped_inner.contains("b123"),
            "leaked in: {escaped_inner}"
        );
        assert_eq!(
            escaped_inner,
            r#"{client_secret [removed],\"next\":\"keep\"}"#
        );

        // Escaped JSON trailing brace, trailing escaped backslash, naive 2-backslash escape,
        // truncated/unclosed quoted values (LF and CRLF), unquoted quotes, `=` form for new keys,
        // quoted prose containing a credential key, and unquoted Bearer interaction.
        assert_eq!(
            scrubber.scrub(r#"{\"client_secret\":\"xyz123\"}"#),
            "{client_secret [removed]}"
        );
        assert_eq!(
            scrubber.scrub(r#"{\"client_secret\":\"a\\\\\",\"next\":\"keep\"}"#),
            r#"{client_secret [removed],\"next\":\"keep\"}"#
        );
        assert_eq!(
            scrubber.scrub(r#"\"client_secret\":\"a\\""#),
            "client_secret [removed]"
        );
        assert_eq!(
            scrubber.scrub(r#"{"access_token":"short_secret_trunc"#),
            "{access_token [removed]"
        );
        assert_eq!(
            scrubber.scrub("{'client_secret':'xyz_trunc with space"),
            "{client_secret [removed]"
        );
        assert_eq!(
            scrubber.scrub(r#"{\"access_token\":\"abc_trunc with space"#),
            "{access_token [removed]"
        );
        assert_eq!(
            scrubber.scrub("{\"client_secret\":\"line1\nnext=ok\"}"),
            "{client_secret [removed]\nnext=ok\"}"
        );
        assert_eq!(
            scrubber.scrub("{\"client_secret\":\"line1\r\nnext=ok\"}"),
            "{client_secret [removed]\r\nnext=ok\"}"
        );
        assert_eq!(scrubber.scrub(r#"token=abc"def"#), "token [removed]");
        assert_eq!(scrubber.scrub("token=abc'def"), "token [removed]");
        // Unquoted credentials keep `}` and `]` inside the value; quoted JSON preserves delimiters.
        assert_eq!(scrubber.scrub("password=abc}def"), "password [removed]");
        assert_eq!(scrubber.scrub("password=]hunter2"), "password [removed]");
        for input in [
            r#"password="abc"def"#,
            "password='abc'def",
            r#"password="abc"}def"#,
        ] {
            assert_eq!(
                scrubber.scrub(input),
                "password [removed]",
                "input: {input}"
            );
        }
        assert_eq!(
            scrubber.scrub(r#"{"password":"abc}def","next":"keep"}"#),
            r#"{password [removed],"next":"keep"}"#
        );
        assert_eq!(
            scrubber.scrub(r#"{"client_secret":123}"#),
            "{client_secret [removed]}"
        );
        for (input, expected) in [
            ("client_secret=xyz123", "client_secret [removed]"),
            ("api_key=k123", "api_key [removed]"),
            ("apikey=k999", "apikey [removed]"),
            ("auth_token=t456", "auth_token [removed]"),
            ("x-skypetoken=s789", "x-skypetoken [removed]"),
        ] {
            assert_eq!(scrubber.scrub(input), expected, "input: {input}");
        }
        let quoted_prose = scrubber.scrub(r#"msg="token=abc" ok="keep""#);
        assert!(!quoted_prose.contains("abc"), "leaked in: {quoted_prose}");
        assert!(
            quoted_prose.contains(r#"ok="keep""#),
            "swallowed sibling in: {quoted_prose}"
        );
        let unquoted_bearer = scrubber.scrub("Authorization: Bearer short_tok");
        assert!(
            !unquoted_bearer.contains("short_tok"),
            "leaked in: {unquoted_bearer}"
        );
    }

    #[test]
    fn non_address_and_non_credential_tokens_stay_unchanged() {
        let mut scrubber = scrubber();
        for text in [
            "12:30:45",
            "calling::signaling",
            "token_type=Bearer",
            "token_failed=true",
            "token_expires_in=3600",
            "client_secret_expires_at=1700000000",
            "signature_algorithm=RS256",
            "api_key_id=primary",
            "level=0.031",
            r#"{"token_type":"Bearer","token_failed":true}"#,
        ] {
            assert_eq!(scrubber.scrub(text), text, "input: {text}");
        }
    }
}
