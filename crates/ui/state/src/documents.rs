//! The Office file or PDF that is open inside the main window.

use std::sync::Arc;

use app_base::open_link::{
    OfficeOpen, desktop_app_opens_links, file_target, load_office_open, office_kind_letter,
    open_url, url_file_name,
};
use gpui_kit::{App, Context};
use session::trusted_url::{HostRule, trusted_https_url};
use teams_core::FileKind;

use crate::app_state::{AppEvent, AppHandle, AppState};

const SHAREPOINT_HOSTS: [HostRule; 2] = [
    HostRule::Domain("sharepoint.com"),
    HostRule::Domain("sharepoint.us"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenDocument {
    /// `None` for a sharing link, which does not carry the name.
    pub name: Option<String>,
    pub kind: FileKind,
    /// The page that shows the file.
    pub page_url: String,
    pub web_url: String,
}

/// What a web view shows in place of the chat list and the conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenPage {
    File(OpenDocument),
    /// The page around Immersive Reader, with the message in it.
    Reader(Arc<str>),
}

impl OpenDocument {
    /// `None` for a file that SharePoint has no page for, and for a file elsewhere.
    pub fn new(web_url: &str, name: Option<&str>) -> Option<OpenDocument> {
        let mut page = trusted_https_url(web_url, &SHAREPOINT_HOSTS)?;
        let name = name.map(str::to_owned).or_else(|| url_file_name(&page));
        let kind = match office_kind_letter(&page) {
            Some('w') => FileKind::Word,
            Some('x') => FileKind::Excel,
            Some('p') => FileKind::PowerPoint,
            Some('b') => FileKind::Pdf,
            _ => FileKind::from_name(name.as_deref()?),
        };
        if !kind.is_document() {
            return None;
        }
        // Without it SharePoint may send the file itself.
        if !page.query_pairs().any(|(key, _)| key == "web") {
            page.query_pairs_mut().append_pair("web", "1");
        }
        Some(OpenDocument {
            name,
            kind,
            page_url: page.into(),
            web_url: web_url.to_owned(),
        })
    }
}

/// SharePoint sends an Office file or a PDF as a download unless the link asks for its page.
pub fn browser_page(url: &str) -> String {
    let downloads =
        url::Url::parse(url).is_ok_and(|url| url.query_pairs().any(|(key, _)| key == "download"));
    let document = OpenDocument::new(url, None).filter(|_| !downloads);
    document.map_or_else(|| url.to_owned(), |document| document.page_url)
}

/// Opens a file where the user wants Office files: in the app, the browser or its desktop app.
pub fn open_file(url: &str, name: &str, cx: &mut App) {
    if open_preferred_in_app(url, name, cx) {
        return;
    }
    let open = cx
        .try_global::<AppHandle>()
        .map(|handle| load_office_open(&handle.0.read(cx).store))
        .unwrap_or_default();
    open_url(cx, &file_target(url, open, desktop_app_opens_links()));
}

/// False when the user wants files elsewhere, or when the app cannot show this one.
pub fn open_preferred_in_app(url: &str, name: &str, cx: &mut App) -> bool {
    let Some(app) = cx.try_global::<AppHandle>().map(|handle| handle.0.clone()) else {
        return false;
    };
    let state = app.read(cx);
    if !state.shows_documents || load_office_open(&state.store) != OfficeOpen::ThisApp {
        return false;
    }
    let Some(document) = OpenDocument::new(url, Some(name)) else {
        return false;
    };
    app.update(cx, |state, cx| state.open_document(document, cx));
    true
}

/// "Open in this app" of a document link, whatever the setting says.
pub fn open_link_in_app(url: &str, cx: &mut App) {
    let app = cx.try_global::<AppHandle>().map(|handle| handle.0.clone());
    match app.zip(OpenDocument::new(url, None)) {
        Some((app, document)) => app.update(cx, |state, cx| state.open_document(document, cx)),
        None => open_url(cx, url),
    }
}

impl AppState {
    pub fn open_document(&mut self, document: OpenDocument, cx: &mut Context<Self>) {
        self.open_page(OpenPage::File(document), cx);
    }

    pub(crate) fn open_page(&mut self, page: OpenPage, cx: &mut Context<Self>) {
        self.organization = None;
        self.all_teams = None;
        self.contacts.open = false;
        self.document = Some(page);
        cx.emit(AppEvent::Document);
        cx.notify();
    }

    pub fn close_document(&mut self, cx: &mut Context<Self>) {
        if self.document.take().is_some() {
            cx.emit(AppEvent::Sidebar);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(url: &str, name: &str) -> Option<String> {
        OpenDocument::new(url, Some(name)).map(|document| document.page_url)
    }

    #[test]
    fn office_files_and_pdfs_of_sharepoint_open_as_a_page() {
        let plan = "https://contoso-my.sharepoint.com/personal/ann/Documents/plan.docx";
        assert_eq!(page(plan, "plan.docx"), Some(format!("{plan}?web=1")));
        let doc = "https://contoso.sharepoint.com/sites/Dev/_layouts/15/Doc.aspx?sourcedoc=1";
        assert_eq!(page(doc, "table.xlsx"), Some(format!("{doc}&web=1")));
        let shown = "https://contoso.sharepoint.com/sites/Dev/a.pdf?web=1";
        assert_eq!(page(shown, "a.pdf").as_deref(), Some(shown));
    }

    #[test]
    fn a_link_alone_tells_the_kind_and_the_name_when_it_has_one() {
        let shared = "https://contoso.sharepoint.com/:x:/s/Dev/Eabc?e=1";
        let shared = OpenDocument::new(shared, None).unwrap();
        assert_eq!((shared.name, shared.kind), (None, FileKind::Excel));
        let plan = "https://contoso.sharepoint.com/sites/Dev/our%20plan.docx";
        let plan = OpenDocument::new(plan, None).unwrap();
        assert_eq!(plan.name.as_deref(), Some("our plan.docx"));
        assert_eq!(plan.kind, FileKind::Word);
    }

    #[test]
    fn the_browser_shows_a_document_and_downloads_only_when_asked() {
        let sheet = "https://contoso.sharepoint.com/sites/Dev/costs.xlsx";
        assert_eq!(browser_page(sheet), format!("{sheet}?web=1"));
        for unchanged in [
            "https://contoso.sharepoint.com/sites/Dev/costs.xlsx?download=1",
            "https://contoso.sharepoint.com/sites/Dev/a.zip",
            "https://example.com/costs.xlsx",
        ] {
            assert_eq!(browser_page(unchanged), unchanged);
        }
    }

    #[test]
    fn other_files_and_other_hosts_do_not() {
        let host = "https://contoso.sharepoint.com/sites/Dev";
        assert_eq!(page(&format!("{host}/a.zip"), "a.zip"), None);
        assert_eq!(page("https://example.com/a.docx", "a.docx"), None);
        assert_eq!(page("http://contoso.sharepoint.com/a.docx", "a.docx"), None);
        let lookalike = "https://sharepoint.com.example.com/a.docx";
        assert_eq!(page(lookalike, "a.docx"), None);
    }
}
