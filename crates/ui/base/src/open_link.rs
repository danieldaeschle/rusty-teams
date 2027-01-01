use gpui_kit::{App, Global};
use percent_encoding::percent_decode_str;
use url::Url;

const WEB_SCHEMES: [&str; 2] = ["https", "http"];
const PLAIN_SCHEMES: [&str; 6] = ["mailto", "tel", "sip", "callto", "msteams", "web+msteams"];
const OFFICE_SCHEMES: [&str; 8] = [
    "ms-word",
    "ms-excel",
    "ms-powerpoint",
    "ms-visio",
    "ms-access",
    "ms-project",
    "ms-publisher",
    "ms-infopath",
];

pub fn openable_url(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    let scheme = url.scheme();
    // The whole text after the scheme, query and fragment included: the handler gets all of it.
    let target = url.as_str().split_once(':').map_or("", |(_, rest)| rest);
    let allowed = if WEB_SCHEMES.contains(&scheme) {
        url.host_str().is_some_and(|host| !host.is_empty())
    } else if PLAIN_SCHEMES.contains(&scheme) {
        url.host().is_none() && !target.contains('\\')
    } else if scheme == "onenote" {
        !target.contains('\\') && web_document(target).is_some()
    } else if OFFICE_SCHEMES.contains(&scheme) {
        // Only `<command>[|<command>…]|u|<https document>`: other `|` arguments could hide a UNC path.
        // Accept either raw `|` or `%7C`-encoded delimiters (never mixed) because macOS requires `%7C`.
        is_allowed_office_target(target)
    } else {
        false
    };
    allowed.then(|| url.into())
}

fn is_allowed_office_target(target: &str) -> bool {
    let has_raw = target.contains('|');
    let has_encoded = target.contains("%7C") || target.contains("%7c");
    if has_raw && has_encoded {
        return false;
    }
    let normalized = if has_encoded {
        std::borrow::Cow::Owned(target.replace("%7C", "|").replace("%7c", "|"))
    } else {
        std::borrow::Cow::Borrowed(target)
    };
    matches!(
        normalized.split('|').collect::<Vec<_>>()[..],
        [ref commands @ .., "u", document]
            if !commands.is_empty()
                && commands.iter().all(|command| {
                    !command.is_empty() && command.bytes().all(|b| b.is_ascii_alphanumeric())
                })
                && !document.contains('\\')
                && web_document(document).is_some()
    )
}

/// Encodes characters that `url::Url` (WHATWG) leaves raw in query/fragment components but
/// `NSURL initWithString:` rejects under RFC 3986, preventing fallback double-encoding of `%`.
fn encode_for_nsurl(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for ch in url.chars() {
        match ch {
            '{' => out.push_str("%7B"),
            '}' => out.push_str("%7D"),
            '[' => out.push_str("%5B"),
            ']' => out.push_str("%5D"),
            '^' => out.push_str("%5E"),
            '`' => out.push_str("%60"),
            _ => out.push(ch),
        }
    }
    out
}

/// The raw text must already be the parsed form: Office gets the raw text, so a form the
/// parser rewrites (`https:\\host\share`) would be checked as one thing and opened as another.
fn web_document(document: &str) -> Option<Url> {
    // Office may percent-decode before interpreting the document as a path. Reject the
    // encoded form of the backslash already refused above, including either hex casing.
    if document.as_bytes().windows(3).any(|window| {
        window[0] == b'%' && window[1] == b'5' && window[2].eq_ignore_ascii_case(&b'c')
    }) {
        return None;
    }
    let parsed = Url::parse(document).ok()?;
    // Case-insensitive: the parser lowercases the host, which changes nothing Office sees.
    (parsed.scheme() == "https"
        && parsed.host_str().is_some()
        && parsed.as_str().eq_ignore_ascii_case(document))
    .then_some(parsed)
}

/// Hosts whose documents the Office apps can open from a link: the domain itself or any subdomain.
const DOCUMENT_HOSTS: [&str; 3] = ["sharepoint.com", "onedrive.com", "onedrive.live.com"];

/// The `ms-word:ofe|u|<document>` form (with `%7C` delimiters on macOS) of a SharePoint or
/// OneDrive document link, so the matching Office app opens it for editing. `None` when the host
/// is not one of [`DOCUMENT_HOSTS`], the link does not say which app it belongs to, or the app is
/// unavailable on this platform.
pub fn office_app_url(raw: &str) -> Option<String> {
    office_app_url_for(raw, cfg!(target_os = "macos"))
}

fn office_app_url_for(raw: &str, macos: bool) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    let host = url.host_str()?;
    let on_document_host = DOCUMENT_HOSTS.iter().any(|suffix| {
        host == *suffix
            || host
                .strip_suffix(suffix)
                .is_some_and(|rest| rest.ends_with('.'))
    });
    // Office splits the text on `|`, so a `|` anywhere in the document could add an argument.
    // The encoded form is refused too, in case Office decodes before it splits.
    if url.scheme() != "https"
        || !on_document_host
        || !url.username().is_empty()
        || url.password().is_some()
        || url.as_str().contains('|')
        || url.as_str().to_ascii_lowercase().contains("%7c")
    {
        return None;
    }
    let scheme = office_scheme_for(&url)?;
    // There is no native Visio desktop app on macOS.
    if macos && scheme == "ms-visio" {
        return None;
    }
    let (sep, document) = if macos {
        (
            "%7C",
            std::borrow::Cow::Owned(encode_for_nsurl(url.as_str())),
        )
    } else {
        ("|", std::borrow::Cow::Borrowed(url.as_str()))
    };
    openable_url(&format!("{scheme}:ofe{sep}u{sep}{document}"))
}

/// Teams' "Always open Word, PowerPoint, and Excel files in".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OfficeOpen {
    #[cfg_attr(windows, default)]
    ThisApp,
    #[cfg_attr(not(windows), default)]
    Browser,
    DesktopApp,
}

const OFFICE_OPEN_KEY: &str = "office_files_open_in";
const DESKTOP_APP: &str = "desktop_app";
const BROWSER: &str = "browser";
const THIS_APP: &str = "this_app";

/// Windows and macOS hand a document link over to the Office app. On macOS the `|` delimiters
/// must be `%7C`-encoded so `NSURL initWithString:` does not double-encode the document URL.
pub const fn desktop_app_opens_links() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// Local database: Teams says that the desktop app counts for this device only.
pub fn load_office_open(store: &store::Store) -> OfficeOpen {
    match store.meta(OFFICE_OPEN_KEY).ok().flatten().as_deref() {
        Some(DESKTOP_APP) => OfficeOpen::DesktopApp,
        Some(BROWSER) => OfficeOpen::Browser,
        Some(THIS_APP) => OfficeOpen::ThisApp,
        _ => OfficeOpen::default(),
    }
}

pub fn save_office_open(store: &store::Store, open: OfficeOpen) {
    let value = match open {
        OfficeOpen::ThisApp => THIS_APP,
        OfficeOpen::Browser => BROWSER,
        OfficeOpen::DesktopApp => DESKTOP_APP,
    };
    if let Err(error) = store.set_meta(OFFICE_OPEN_KEY, value) {
        log::warn!("saving {OFFICE_OPEN_KEY} failed: {error}");
    }
}

/// What a click on a file opens: the Office app when the user chose it and it can take the file.
pub fn file_target(url: &str, open: OfficeOpen, app_opens_links: bool) -> String {
    let in_app = open == OfficeOpen::DesktopApp && app_opens_links;
    in_app
        .then(|| office_app_url(url))
        .flatten()
        .unwrap_or_else(|| url.to_owned())
}

/// The letter of the kind in a SharePoint sharing link (`/:w:/r/...`).
pub fn office_kind_letter(url: &Url) -> Option<char> {
    let first = url.path_segments()?.next()?;
    let first = percent_decode_str(first).decode_utf8_lossy();
    first
        .strip_prefix(':')?
        .strip_suffix(':')?
        .parse::<char>()
        .ok()
}

/// The file name at the end of a link, or in the query of `Doc.aspx?file=plan.docx`.
pub fn url_file_name(url: &Url) -> Option<String> {
    let last = url.path_segments()?.next_back()?;
    let last = percent_decode_str(last).decode_utf8_lossy().into_owned();
    if last.to_ascii_lowercase().ends_with(".aspx") {
        return url
            .query_pairs()
            .find_map(|(key, value)| (key == "file").then(|| value.into_owned()));
    }
    last.contains('.').then_some(last)
}

/// SharePoint share links name the app in the first path segment (`/:w:/r/...`); other links
/// end in the file name.
fn office_scheme_for(url: &Url) -> Option<&'static str> {
    let mut segments = url
        .path_segments()?
        .map(|segment| percent_decode_str(segment).decode_utf8_lossy());
    let first = segments.next().unwrap_or_default();
    let last = segments.next_back().unwrap_or_else(|| first.clone());
    match first.as_ref() {
        ":w:" => return Some("ms-word"),
        ":x:" => return Some("ms-excel"),
        ":p:" => return Some("ms-powerpoint"),
        _ => {}
    }
    // `Doc.aspx?file=plan.docx` carries the file name in the query.
    let query_file = url
        .query_pairs()
        .find_map(|(key, value)| (key == "file").then(|| value.into_owned()))
        .filter(|_| last.eq_ignore_ascii_case("Doc.aspx"));
    [Some(last.as_ref()), query_file.as_deref()]
        .into_iter()
        .flatten()
        .find_map(office_scheme_for_file_name)
}

fn office_scheme_for_file_name(file_name: &str) -> Option<&'static str> {
    let (_, extension) = file_name.rsplit_once('.')?;
    match extension.to_ascii_lowercase().as_str() {
        "doc" | "docx" | "docm" | "dot" | "dotx" | "dotm" => Some("ms-word"),
        "xls" | "xlsx" | "xlsm" | "xlsb" | "xltx" | "xltm" => Some("ms-excel"),
        "ppt" | "pptx" | "pptm" | "ppsx" | "ppsm" | "potx" | "potm" => Some("ms-powerpoint"),
        "vsdx" | "vsdm" => Some("ms-visio"),
        _ => None,
    }
}

pub fn is_openable_url(raw: &str) -> bool {
    openable_url(raw).is_some()
}

/// Opens web links in the browser of the settings. Set by the shell.
pub struct WebLinks(pub fn(&str, &mut App));

impl Global for WebLinks {}

pub fn open_url(cx: &mut App, raw: &str) {
    let web = is_web_link(raw);
    match cx.try_global::<WebLinks>().filter(|_| web).map(|web| web.0) {
        Some(open) => open(raw, cx),
        None => open_with_system(cx, raw),
    }
}

pub fn is_web_link(raw: &str) -> bool {
    Url::parse(raw.trim()).is_ok_and(|url| WEB_SCHEMES.contains(&url.scheme()))
}

/// Opens the link with the system's own program for it.
pub fn open_with_system(cx: &mut App, raw: &str) {
    match openable_url(raw) {
        Some(url) => cx.open_url(&url),
        None => crate::diagnostics::record(format!("refused to open a link: {}", scheme_of(raw))),
    }
}

/// The page of the system settings where the user allows notifications.
pub fn open_notification_settings(cx: &mut App) {
    cx.open_url(if cfg!(target_os = "macos") {
        "x-apple.systempreferences:com.apple.Notifications-Settings.extension"
    } else {
        "ms-settings:notifications"
    });
}

/// The page of the system settings where the user lets apps see the location.
pub fn open_location_settings(cx: &mut App) {
    cx.open_url("ms-settings:privacy-location");
}

/// The page of the Windows settings where the user picks this app for a kind of link.
pub fn open_default_apps_settings(cx: &mut App) {
    cx.open_url(&default_apps_page(&crate::app_name()));
}

fn default_apps_page(app: &str) -> String {
    let name = percent_encoding::utf8_percent_encode(app, percent_encoding::NON_ALPHANUMERIC);
    format!("ms-settings:defaultapps?registeredAppUser={name}")
}

fn scheme_of(raw: &str) -> &str {
    raw.trim()
        .split_once(':')
        .map_or("no scheme", |(scheme, _)| scheme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_office_file_opens_where_the_user_chose() {
        use super::{OfficeOpen, file_target};
        let plan = "https://contoso.sharepoint.com/sites/a/plan.docx";
        let picture = "https://contoso.sharepoint.com/sites/a/plan.png";
        assert_eq!(file_target(plan, OfficeOpen::Browser, true), plan);
        let sep = if cfg!(target_os = "macos") {
            "%7C"
        } else {
            "|"
        };
        assert_eq!(
            file_target(plan, OfficeOpen::DesktopApp, true),
            format!("ms-word:ofe{sep}u{sep}{plan}")
        );
        assert_eq!(file_target(plan, OfficeOpen::DesktopApp, false), plan);
        assert_eq!(file_target(picture, OfficeOpen::DesktopApp, true), picture);
    }

    #[test]
    fn the_default_apps_page_is_the_one_of_this_app() {
        assert_eq!(
            default_apps_page("Rusty Teams (work)"),
            "ms-settings:defaultapps?registeredAppUser=Rusty%20Teams%20%28work%29"
        );
    }

    #[test]
    fn web_mail_and_teams_links_open() {
        for url in [
            "https://contoso.sharepoint.com/x.pdf",
            "http://intranet.example/x",
            "mailto:someone@example.com",
            "tel:+491234",
            "msteams:/l/chat/0/0",
            "web+msteams:/meet/123?p=abc",
            "onenote:https://contoso.sharepoint.com/n.one",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx",
            "ms-word:ofe|ofc|u|https://contoso.sharepoint.com/a.docx",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx?web=1",
            "ms-word:ofe%7Cu%7Chttps://contoso.sharepoint.com/a%20%E6%B8%AC.docx",
            "ms-word:ofe%7Cofc%7Cu%7Chttps://contoso.sharepoint.com/a.docx",
            "mailto:someone@example.com?subject=Hi",
        ] {
            assert!(is_openable_url(url), "{url}");
        }
    }

    #[test]
    fn document_links_open_in_their_office_app_for_editing() {
        for (link, expected) in [
            (
                "https://contoso.sharepoint.com/sites/team/Shared%20Documents/plan.docx",
                "ms-word:ofe|u|https://contoso.sharepoint.com/sites/team/Shared%20Documents/plan.docx",
            ),
            (
                "https://contoso-my.sharepoint.com/personal/a/Documents/b.XLSX?web=1",
                "ms-excel:ofe|u|https://contoso-my.sharepoint.com/personal/a/Documents/b.XLSX?web=1",
            ),
            (
                "https://contoso.sharepoint.com/:p:/r/sites/team/_layouts/15/Doc.aspx?sourcedoc=%7B1%7D",
                "ms-powerpoint:ofe|u|https://contoso.sharepoint.com/:p:/r/sites/team/_layouts/15/Doc.aspx?sourcedoc=%7B1%7D",
            ),
            (
                "https://contoso.sharepoint.com/:x:/s/team/EAbc",
                "ms-excel:ofe|u|https://contoso.sharepoint.com/:x:/s/team/EAbc",
            ),
            (
                "https://onedrive.live.com/view/deck.pptx",
                "ms-powerpoint:ofe|u|https://onedrive.live.com/view/deck.pptx",
            ),
            (
                "https://sharepoint.com/a.docx",
                "ms-word:ofe|u|https://sharepoint.com/a.docx",
            ),
            (
                "https://onedrive.com/a.xlsx",
                "ms-excel:ofe|u|https://onedrive.com/a.xlsx",
            ),
            (
                "https://www.onedrive.com/a.pptx",
                "ms-powerpoint:ofe|u|https://www.onedrive.com/a.pptx",
            ),
            (
                "https://contoso.sharepoint.com/:w:/r/x.xlsx",
                "ms-word:ofe|u|https://contoso.sharepoint.com/:w:/r/x.xlsx",
            ),
            (
                "https://contoso.sharepoint.com/a.docx?x=1#top",
                "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx?x=1#top",
            ),
            (
                "https://contoso.sharepoint.com/sites/t/_layouts/15/Doc.aspx?sourcedoc=%7B1%7D&file=Plan.XLSX",
                "ms-excel:ofe|u|https://contoso.sharepoint.com/sites/t/_layouts/15/Doc.aspx?sourcedoc=%7B1%7D&file=Plan.XLSX",
            ),
            (
                "HTTPS://CONTOSO.SharePoint.com/A.DOCX",
                "ms-word:ofe|u|https://contoso.sharepoint.com/A.DOCX",
            ),
            (
                "https://contoso.sharepoint.com/old/template.DOT",
                "ms-word:ofe|u|https://contoso.sharepoint.com/old/template.DOT",
            ),
            (
                "https://contoso.sharepoint.com/flow.vsdx",
                "ms-visio:ofe|u|https://contoso.sharepoint.com/flow.vsdx",
            ),
            (
                "https://contoso.sharepoint.com/a.%64ocx",
                "ms-word:ofe|u|https://contoso.sharepoint.com/a.%64ocx",
            ),
            (
                "https://contoso.sharepoint.com/%3Ax%3A/s/team/EAbc",
                "ms-excel:ofe|u|https://contoso.sharepoint.com/%3Ax%3A/s/team/EAbc",
            ),
        ] {
            assert_eq!(
                office_app_url_for(link, false).as_deref(),
                Some(expected),
                "{link}"
            );
        }
    }

    #[test]
    fn macos_office_links_encode_pipes_and_skip_visio() {
        for (link, expected) in [
            (
                "https://contoso.sharepoint.com/sites/team/Shared%20Documents/plan%20%E6%B8%AC.docx",
                Some(
                    "ms-word:ofe%7Cu%7Chttps://contoso.sharepoint.com/sites/team/Shared%20Documents/plan%20%E6%B8%AC.docx",
                ),
            ),
            (
                "https://contoso.sharepoint.com/:p:/r/sites/team/_layouts/15/Doc.aspx?sourcedoc=%7B1%7D",
                Some(
                    "ms-powerpoint:ofe%7Cu%7Chttps://contoso.sharepoint.com/:p:/r/sites/team/_layouts/15/Doc.aspx?sourcedoc=%7B1%7D",
                ),
            ),
            (
                "https://contoso.sharepoint.com/sites/team/_layouts/15/Doc.aspx?sourcedoc={1234}&file=plan%20%E6%B8%AC.docx",
                Some(
                    "ms-word:ofe%7Cu%7Chttps://contoso.sharepoint.com/sites/team/_layouts/15/Doc.aspx?sourcedoc=%7B1234%7D&file=plan%20%E6%B8%AC.docx",
                ),
            ),
            (
                "https://contoso-my.sharepoint.com/personal/a/Documents/b.xlsx?web=1",
                Some(
                    "ms-excel:ofe%7Cu%7Chttps://contoso-my.sharepoint.com/personal/a/Documents/b.xlsx?web=1",
                ),
            ),
            ("https://contoso.sharepoint.com/flow.vsdx", None),
            ("https://contoso.sharepoint.com/flow.vsdm", None),
        ] {
            assert_eq!(
                office_app_url_for(link, true).as_deref(),
                expected,
                "{link}"
            );
        }
    }

    #[test]
    fn other_hosts_and_unknown_documents_get_no_office_link() {
        for link in [
            "https://example.com/a.docx",
            "https://evilsharepoint.com/a.docx",
            "https://sharepoint.com.evil.io/a.docx",
            "https://sharepoint.com@evil.io/a.docx",
            "https://user:pw@contoso.sharepoint.com/a.docx",
            "http://contoso.sharepoint.com/a.docx",
            "https://live.com/a.docx",
            "https://contoso.sharepoint.com/a.pdf",
            "https://contoso.sharepoint.com/sites/team",
            "https://contoso.sharepoint.com/:f:/s/team/folder",
            "https://contoso.sharepoint.com/a.docx#x|u|\\\\203.0.113.5\\s\\a.docx",
            "https://contoso.sharepoint.com./a.docx",
            "https://contoso.sharepoint.com/Doc.aspx?file=a.pdf",
            "https://contoso.sharepoint.com/report.pdf?file=plan.docx",
            "https://contoso.sharepoint.com/a.docx?x=%7Cu%7C",
            "https://contoso.sharepoint.com/a%7cb.docx",
            "https://contoso.sharepoint.com/a.docx?x=|u|\\\\203.0.113.5\\s\\a.docx",
            "https://contoso.sharepoint.com/a|u|b.docx",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx",
            "file:///C:/a.docx",
            "",
        ] {
            assert_eq!(office_app_url(link), None, "{link}");
        }
    }

    #[test]
    fn files_shares_and_local_handlers_do_not_open() {
        for url in [
            "\\\\203.0.113.5\\s\\x.lnk",
            "file:///C:/Windows/System32/calc.exe",
            "file://203.0.113.5/s/x.lnk",
            "search-ms:query=x&crumb=location:\\\\203.0.113.5\\s",
            "javascript:alert(1)",
            "ms-msdt:/id x",
            "ms-word:ofe|u|\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe|u|\\\\203.0.113.5\\s\\a.docx|s|https://contoso.sharepoint.com/x",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx|u|\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe%7Cu%7C\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe%7Cu%7Chttps://contoso.sharepoint.com/a.docx%7Cu%7C\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe%7Cu%7Chttps://contoso.sharepoint.com/a.docx|u|\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx%7Cu%7C\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe%7Cu|https://contoso.sharepoint.com/a.docx",
            "ms-word:ofe%7Cu%7Chttps://contoso.sharepoint.com/a%7cb.docx",
            "ms-word:ofe|u|file:///C:/a.docx",
            "ms-word:ofe|u|https:\\\\203.0.113.5\\s\\a.docx",
            "ms-word:|u|https://contoso.sharepoint.com/a.docx",
            "ms-word:ofe|u|http://203.0.113.5/a.docx",
            "mailto:\\\\203.0.113.5\\s",
            "web+msteams:\\\\203.0.113.5\\s",
            "onenote:\\\\203.0.113.5\\s\\n.one",
            "onenote://203.0.113.5/s/n.one",
            "onenote:file:///C:/n.one",
            "onenote:https://contoso.sharepoint.com/n.one?x=\\\\203.0.113.5\\s",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx?|u|\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx#|u|\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx?x=\\\\203.0.113.5\\s",
            "mailto:a@example.com?body=\\\\203.0.113.5\\s",
            "C:\\Windows\\System32\\calc.exe",
            "",
        ] {
            assert!(!is_openable_url(url), "{url}");
        }
    }

    #[test]
    fn encoded_backslashes_do_not_become_local_office_paths() {
        for url in [
            "ms-word:ofe|u|https://contoso.sharepoint.com/%5C%5C203.0.113.5%5Cs%5Ca.docx",
            "ms-word:ofe%7Cu%7Chttps://contoso.sharepoint.com/a%5cb.docx",
            "onenote:https://contoso.sharepoint.com/%5c%5c203.0.113.5%5cs%5cn.one",
        ] {
            assert!(!is_openable_url(url), "{url}");
        }
        for url in [
            "https://contoso.sharepoint.com/a%5Cb.docx",
            "https://contoso.sharepoint.com/a.docx?x=%5c%5c203.0.113.5%5cs%5ca.docx",
        ] {
            assert_eq!(office_app_url(url), None, "{url}");
        }
        // The same escaped character is harmless in an ordinary web URL; only the
        // external Office/OneNote path interpretation is restricted here.
        assert!(is_openable_url("https://contoso.sharepoint.com/a%5Cb.docx"));
    }

    #[test]
    fn every_url_the_app_opens_goes_through_this_module() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut offenders = Vec::new();
        visit(&crates, &mut offenders);
        assert!(
            offenders.is_empty(),
            "use app_base::open_link::open_url instead of cx.open_url: {offenders:#?}"
        );
    }

    fn visit(directory: &std::path::Path, offenders: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name != "target") {
                    visit(&path, offenders);
                }
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs")
                || path.ends_with("ui/base/src/open_link.rs")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            for (number, line) in text.lines().enumerate() {
                if line.contains("cx.open_url(") {
                    offenders.push(format!("{}:{}", path.display(), number + 1));
                }
            }
        }
    }
}
