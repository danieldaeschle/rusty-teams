use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use store::MessageRecord;
use teams_core::{
    DriveEntry, DriveFolder, DriveItemVersion, FileCard, LibraryFile, files, preview_text,
    public_links,
};

use app_base::format;

const WEEK_DAYS: i64 = 6;
const EXCERPT_WORDS: usize = 6;
const DOWNLOAD_URL_LIFETIME: Duration = Duration::from_secs(50 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadSource {
    Share,
    Library(LibraryFile),
}

pub fn library_file(entry: &DriveEntry, listed_at: Option<Instant>, now: Instant) -> LibraryFile {
    let fresh = listed_at
        .is_some_and(|listed_at| now.saturating_duration_since(listed_at) < DOWNLOAD_URL_LIFETIME);
    LibraryFile {
        drive_id: entry.drive_id.clone(),
        item_id: entry.id.clone(),
        name: entry.name.clone(),
        size: entry.size,
        cached_url: entry.download_url.clone().filter(|_| fresh),
        version_id: None,
    }
}

/// An earlier version under a name of its own: "Report.docx" of version 1.0 is
/// "Report (1.0).docx". Its address is asked for with the download, the listed one expires.
pub fn library_version(entry: &DriveEntry, version: &DriveItemVersion) -> (FileCard, LibraryFile) {
    let (stem, extension) = match entry.name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem, format!(".{extension}")),
        _ => (entry.name.as_str(), String::new()),
    };
    let name = format!("{stem} ({}){extension}", version.id);
    let size = version.size.unwrap_or(entry.size);
    let card = FileCard {
        name: name.clone(),
        size: Some(size),
        ..file_card(entry)
    };
    let file = LibraryFile {
        name,
        size,
        cached_url: None,
        version_id: Some(version.id.clone()),
        ..library_file(entry, None, Instant::now())
    };
    (card, file)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Crumb {
    pub name: String,
    pub folder: DriveFolder,
    pub web_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryPath {
    crumbs: Vec<Crumb>,
}

impl LibraryPath {
    pub fn new(root: Crumb) -> Self {
        LibraryPath { crumbs: vec![root] }
    }

    pub fn crumbs(&self) -> &[Crumb] {
        &self.crumbs
    }

    pub fn current(&self) -> &DriveFolder {
        &self.crumbs[self.crumbs.len() - 1].folder
    }

    pub fn current_web_url(&self) -> &str {
        &self.crumbs[self.crumbs.len() - 1].web_url
    }

    pub fn enter(&mut self, entry: &DriveEntry) {
        self.crumbs.push(Crumb {
            name: entry.name.clone(),
            folder: entry.folder(),
            web_url: entry.web_url.clone(),
        });
    }

    pub fn go_to(&mut self, index: usize) {
        self.crumbs.truncate(index + 1);
    }
}

pub fn count_label(child_count: u64) -> String {
    match child_count {
        1 => app_base::ui_locale::tr("base.drive.one_item"),
        count => app_base::ui_locale::tr_with("base.drive.items", &[("count", &count.to_string())]),
    }
}

pub fn size_label(entry: &DriveEntry) -> String {
    match entry.child_count {
        Some(count) => count_label(count),
        None => format::file_size_label(entry.size),
    }
}

pub fn sorted_entries(mut entries: Vec<DriveEntry>) -> Vec<DriveEntry> {
    entries.sort_by_cached_key(|entry| (!entry.is_folder(), store::name_sort_key(&entry.name)));
    entries
}

/// Presentation only: an index always refers to the original library listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibrarySortField {
    #[default]
    Name,
    Type,
    Modified,
    ModifiedBy,
    Size,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LibrarySort {
    pub field: LibrarySortField,
    pub descending: bool,
}

impl LibrarySort {
    pub fn select(self, field: LibrarySortField) -> Self {
        Self {
            field,
            descending: if field == self.field {
                !self.descending
            } else {
                false
            },
        }
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum LibrarySortValue {
    Text(store::NameSortKey),
    Date(DateTime<Utc>),
    Size(u64),
}

fn file_extension(name: &str) -> Option<&str> {
    name.rsplit_once('.').and_then(|(stem, extension)| {
        (!stem.is_empty() && !extension.is_empty()).then_some(extension)
    })
}

fn library_sort_value(entry: &DriveEntry, field: LibrarySortField) -> Option<LibrarySortValue> {
    use LibrarySortValue::*;
    match field {
        LibrarySortField::Name => Some(Text(store::name_sort_key(&entry.name))),
        LibrarySortField::Type => (!entry.is_folder())
            .then(|| file_extension(&entry.name))
            .flatten()
            .map(|extension| Text(store::name_sort_key(extension))),
        LibrarySortField::Modified => entry.modified_at.map(Date),
        LibrarySortField::ModifiedBy => entry
            .modified_by
            .as_deref()
            .filter(|author| !author.trim().is_empty())
            .map(|author| Text(store::name_sort_key(author))),
        LibrarySortField::Size => (!entry.is_folder()).then_some(Size(entry.size)),
    }
}

pub fn library_name_matches(entry: &DriveEntry, query: &str) -> bool {
    store::folded_name(&entry.name).contains(&store::folded_name(query.trim()))
}

/// Keep folders first and missing values last, in either direction. Retain the
/// original index for selection, menus, downloads and mutation guards.
pub fn visible_library_indices(
    entries: &[DriveEntry],
    query: &str,
    sort: LibrarySort,
) -> Vec<usize> {
    let query = store::folded_name(query.trim());
    let mut keys: Vec<_> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| store::folded_name(&entry.name).contains(&query))
        .map(|(index, entry)| {
            (
                index,
                !entry.is_folder(),
                library_sort_value(entry, sort.field),
                store::name_sort_key(&entry.name),
            )
        })
        .collect();
    keys.sort_by(|left, right| {
        left.1
            .cmp(&right.1)
            .then_with(|| left.2.is_none().cmp(&right.2.is_none()))
            .then_with(|| {
                let order = left.2.cmp(&right.2);
                if sort.descending {
                    order.reverse()
                } else {
                    order
                }
            })
            .then_with(|| left.3.cmp(&right.3))
            .then_with(|| left.0.cmp(&right.0))
    });
    keys.into_iter().map(|(index, ..)| index).collect()
}

pub fn file_card(entry: &DriveEntry) -> FileCard {
    FileCard {
        kind: teams_core::FileKind::from_name(&entry.name),
        name: entry.name.clone(),
        content_type: None,
        size: Some(entry.size),
        open_url: entry.web_url.clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageFilter {
    All,
    Files,
    Links,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedContent {
    File(FileCard),
    Link(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedItem {
    pub content: SharedContent,
    pub author: String,
    pub post_label: String,
    pub message_id: String,
    pub created_at: DateTime<Utc>,
}

impl SharedItem {
    pub fn name(&self) -> &str {
        match &self.content {
            SharedContent::File(card) => &card.name,
            SharedContent::Link(url) => url,
        }
    }

    /// The original URL from the message only: never generate a sharing link
    /// or copy a Graph-resolved, preauthenticated download URL.
    pub fn copy_url(&self) -> Option<&str> {
        let raw = match &self.content {
            SharedContent::Link(url) => url.as_str(),
            SharedContent::File(card) => card.open_url.as_str(),
        };
        let parsed = url::Url::parse(raw).ok()?;
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.port().is_some()
            || raw.trim() != raw
            || raw.contains('\\')
            || raw.chars().any(char::is_control)
        {
            return None;
        }
        let allowed = match &self.content {
            SharedContent::Link(_) => teams_core::is_public_link(raw),
            SharedContent::File(_) => teams_core::is_cloud_file_link(raw),
        };
        allowed.then_some(raw)
    }

    pub fn matches_query(&self, filter: MessageFilter, query: &str) -> bool {
        self.matches(filter)
            && store::folded_name(self.name()).contains(&store::folded_name(query.trim()))
    }

    fn matches(&self, filter: MessageFilter) -> bool {
        matches!(
            (filter, &self.content),
            (MessageFilter::All, _)
                | (MessageFilter::Files, SharedContent::File(_))
                | (MessageFilter::Links, SharedContent::Link(_))
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedGroup {
    ThisWeek,
    Earlier,
}

impl SharedGroup {
    pub fn label(self) -> String {
        match self {
            SharedGroup::ThisWeek => app_base::ui_locale::tr("status.duration_this_week"),
            SharedGroup::Earlier => app_base::ui_locale::tr("base.drive.earlier"),
        }
    }
}

fn post_label(root: Option<&MessageRecord>) -> String {
    let Some(root) = root else {
        return String::new();
    };
    if let Some(subject) = root
        .subject
        .as_deref()
        .filter(|subject| !subject.is_empty())
    {
        return subject.to_owned();
    }
    let text = preview_text(&root.body_html).unwrap_or_default();
    let words: Vec<&str> = text.split_whitespace().collect();
    let shown = words[..words.len().min(EXCERPT_WORDS)].join(" ");
    if words.len() > EXCERPT_WORDS {
        format!("{shown} ...")
    } else {
        shown
    }
}

/// Shared searches a bounded recent window of the existing local cache.
/// The user may deliberately expand it; no Teams request is made here.
pub const INITIAL_SHARED_CACHE_LIMIT: usize = 5_000;
pub const MAX_SHARED_CACHE_LIMIT: usize = 20_000;
pub const SHARED_CACHE_STEP: usize = 1_000;

pub struct SharedCacheWindow {
    pub items: Vec<SharedItem>,
    pub scanned_messages: usize,
    /// There is at least one additional *cached* message, not necessarily
    /// another file/link or any message available from the server.
    pub has_more_cached: bool,
    pub scan_limit: usize,
}

pub fn shared_cache_window(
    store: &store::Store,
    conversation_id: &str,
    requested_limit: usize,
) -> store::Result<SharedCacheWindow> {
    let scan_limit = requested_limit.clamp(INITIAL_SHARED_CACHE_LIMIT, MAX_SHARED_CACHE_LIMIT);
    // Store returns the newest records in ascending (timestamp, id) order.
    // The sentinel is the oldest extra record, so this also handles a tie in
    // created_at without skipping messages at a timestamp-only cursor.
    let mut records = store.messages(conversation_id, None, scan_limit + 1)?;
    let has_more_cached = records.len() > scan_limit;
    if has_more_cached {
        records.drain(..records.len() - scan_limit);
    }
    let scanned_messages = records.len();
    let items = shared_items(&records);
    Ok(SharedCacheWindow {
        items,
        scanned_messages,
        has_more_cached,
        scan_limit,
    })
}

pub fn shared_items(records: &[MessageRecord]) -> Vec<SharedItem> {
    let roots: HashMap<&str, &MessageRecord> = records
        .iter()
        .filter(|record| record.reply_to_id.is_none())
        .map(|record| (record.message_id.as_str(), record))
        .collect();
    let mut items = Vec::new();
    for record in records.iter().filter(|record| !record.deleted) {
        let root = match record.reply_to_id.as_deref() {
            Some(root_id) => roots.get(root_id).copied(),
            None => Some(record),
        };
        let label = post_label(root);
        let author = record.sender_name.clone().unwrap_or_default();
        let contents = files(record)
            .into_iter()
            .map(SharedContent::File)
            .chain(public_links(record).into_iter().map(SharedContent::Link));
        items.extend(contents.map(|content| SharedItem {
            content,
            author: author.clone(),
            post_label: label.clone(),
            message_id: record.message_id.clone(),
            created_at: record.created_at,
        }));
    }
    items.sort_by_key(|item| std::cmp::Reverse(item.created_at));
    items
}

pub fn group_of(created_at: DateTime<Utc>, today: NaiveDate, offset: FixedOffset) -> SharedGroup {
    let day = created_at.with_timezone(&offset).date_naive();
    if (today - day).num_days() <= WEEK_DAYS {
        SharedGroup::ThisWeek
    } else {
        SharedGroup::Earlier
    }
}

pub fn grouped_items(
    items: &[SharedItem],
    filter: MessageFilter,
    query: &str,
    today: NaiveDate,
    offset: FixedOffset,
) -> Vec<(SharedGroup, Vec<usize>)> {
    let query = store::folded_name(query.trim());
    let mut groups: Vec<(SharedGroup, Vec<usize>)> = Vec::new();
    for (index, item) in items.iter().enumerate().filter(|(_, item)| {
        item.matches(filter) && store::folded_name(item.name()).contains(&query)
    }) {
        let group = group_of(item.created_at, today, offset);
        match groups.iter_mut().find(|(known, _)| *known == group) {
            Some((_, members)) => members.push(index),
            None => groups.push((group, vec![index])),
        }
    }
    groups.sort_by_key(|(group, _)| *group as u8);
    groups
}

/// Keep the rendered Shared list bounded even when thousands of cached
/// messages have attachments or links. Indices always refer to the unchanged
/// source item slice rather than the visible page.
pub const SHARED_RESULT_PAGE_SIZE: usize = 200;

pub struct SharedResultPage {
    pub groups: Vec<(SharedGroup, Vec<usize>)>,
    pub matched: usize,
    pub page: usize,
    pub pages: usize,
}

pub fn shared_result_page(
    items: &[SharedItem],
    filter: MessageFilter,
    query: &str,
    today: NaiveDate,
    offset: FixedOffset,
    requested_page: usize,
) -> SharedResultPage {
    let groups = grouped_items(items, filter, query, today, offset);
    let matched = groups
        .iter()
        .map(|(_, indices)| indices.len())
        .sum::<usize>();
    let pages = matched.div_ceil(SHARED_RESULT_PAGE_SIZE).max(1);
    let page = requested_page.min(pages - 1);
    let mut skip = page * SHARED_RESULT_PAGE_SIZE;
    let mut remaining = SHARED_RESULT_PAGE_SIZE;
    let mut visible = Vec::new();
    for (group, indices) in groups {
        if skip >= indices.len() {
            skip -= indices.len();
            continue;
        }
        let selected = indices
            .into_iter()
            .skip(skip)
            .take(remaining)
            .collect::<Vec<_>>();
        remaining -= selected.len();
        visible.push((group, selected));
        skip = 0;
        if remaining == 0 {
            break;
        }
    }
    SharedResultPage {
        groups: visible,
        matched,
        page,
        pages,
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn shared_message_copy_uses_original_safe_reference_only() {
        let item = |content| SharedItem {
            content,
            author: "Test".into(),
            post_label: String::new(),
            message_id: "message".into(),
            created_at: Utc::now(),
        };
        let link = item(SharedContent::Link("https://example.com/a?q=1".into()));
        assert_eq!(link.copy_url(), Some("https://example.com/a?q=1"));
        assert!(link.matches_query(MessageFilter::Links, "EXAMPLE"));
        assert!(!link.matches_query(MessageFilter::Files, "EXAMPLE"));
        for bad in [
            "https://user:pass@example.com/a",
            "https://example.com:8443/a",
            "https://example.com/\nother",
            "javascript:alert(1)",
            "https://localhost/a",
            "https://tenant.sharepoint.com/a",
        ] {
            assert!(
                item(SharedContent::Link(bad.into())).copy_url().is_none(),
                "{bad}"
            );
        }
        let file = |url: &str| {
            item(SharedContent::File(FileCard {
                kind: teams_core::FileKind::Word,
                name: "Report.docx".into(),
                content_type: None,
                size: None,
                open_url: url.into(),
            }))
        };
        let original = "https://tenant.sharepoint.com/:w:/r/sites/test/Report.docx";
        assert_eq!(file(original).copy_url(), Some(original));
        for bad in [
            "http://tenant.sharepoint.com/Report.docx",
            "https://tenant.sharepoint.com.evil.example/Report.docx",
            "https://evilsharepoint.com/Report.docx",
            "https://user@tenant.sharepoint.com/Report.docx",
            "https://graph.microsoft.com/v1.0/me/drive/content",
        ] {
            assert!(file(bad).copy_url().is_none(), "{bad}");
        }
    }

    fn folder(id: &str) -> DriveFolder {
        DriveFolder {
            drive_id: "drive".to_owned(),
            item_id: id.to_owned(),
        }
    }

    fn entry(name: &str, child_count: Option<u64>, size: u64) -> DriveEntry {
        DriveEntry {
            drive_id: "drive".to_owned(),
            id: format!("id-{name}"),
            name: name.to_owned(),
            web_url: format!("https://x/{name}"),
            size,
            modified_at: None,
            modified_by: None,
            child_count,
            download_url: None,
            parent_item_id: None,
            e_tag: None,
            folder_color: None,
        }
    }

    #[test]
    fn an_earlier_version_is_saved_under_its_own_name() {
        let version = DriveItemVersion {
            id: "1.0".into(),
            modified_at: None,
            modified_by: None,
            size: Some(3),
            download_url: Some("https://x/expires".into()),
        };
        let (card, file) = library_version(&entry("Report.docx", None, 9), &version);
        assert_eq!(card.name, "Report (1.0).docx");
        assert_eq!((file.name.as_str(), file.size), (card.name.as_str(), 3));
        assert_eq!(file.version_id.as_deref(), Some("1.0"));
        assert_eq!(file.cached_url, None);
        let (card, _) = library_version(&entry("README", None, 9), &version);
        assert_eq!(card.name, "README (1.0)");
    }

    fn record(id: &str, reply_to: Option<&str>, days_ago: i64, html: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: "channel".to_owned(),
            message_id: id.to_owned(),
            reply_to_id: reply_to.map(str::to_owned),
            sender_id: None,
            sender_name: Some("Mara".to_owned()),
            created_at: Utc.with_ymd_and_hms(2026, 10, 9, 12, 0, 0).unwrap()
                - chrono::Duration::days(days_ago),
            edited_at: None,
            deleted: false,
            body_html: html.to_owned(),
            attachments_json: "[]".to_owned(),
            reactions_json: "[]".to_owned(),
            mentions_json: "[]".to_owned(),
            sender_application_id: None,
            links_json: "[]".to_owned(),
            subject: None,
            call_event_json: None,
            importance: Default::default(),
            shared_in_main: false,
        }
    }

    fn with_file(mut record: MessageRecord, name: &str) -> MessageRecord {
        record.attachments_json = format!(
            r#"[{{"content_type":"reference","name":"{name}","url":"https://x/{name}","text":null,"size":10}}]"#
        );
        record
    }

    fn today() -> (NaiveDate, FixedOffset) {
        let offset = FixedOffset::east_opt(0).unwrap();
        (NaiveDate::from_ymd_opt(2026, 10, 9).unwrap(), offset)
    }

    #[test]
    fn shared_cache_window_finds_older_attachment_and_keeps_timestamp_ties_local() {
        let store = store::Store::open_in_memory().unwrap();
        let mut records = (0..=INITIAL_SHARED_CACHE_LIMIT)
            .map(|i| {
                let id = format!("{i:05}");
                if i == 0 {
                    with_file(
                        record(&id, None, 0, "<p>old attachment</p>"),
                        "Older-report.docx",
                    )
                } else {
                    record(&id, None, 0, "<p>message</p>")
                }
            })
            .collect::<Vec<_>>();
        let mut foreign = with_file(
            record("foreign", None, 0, "<p>foreign</p>"),
            "Other-chat.docx",
        );
        foreign.conversation_id = "different-conversation".into();
        records.push(foreign);
        store.upsert_messages(&records).unwrap();

        // Every selected record has the same timestamp; stable newest ID
        // sorting means the sentinel still reveals that there is more.
        let first = shared_cache_window(&store, "channel", INITIAL_SHARED_CACHE_LIMIT).unwrap();
        assert_eq!(first.scanned_messages, INITIAL_SHARED_CACHE_LIMIT);
        assert!(first.has_more_cached);
        assert!(first.items.is_empty());
        let next = shared_cache_window(
            &store,
            "channel",
            INITIAL_SHARED_CACHE_LIMIT + SHARED_CACHE_STEP,
        )
        .unwrap();
        assert_eq!(next.scanned_messages, INITIAL_SHARED_CACHE_LIMIT + 1);
        assert!(!next.has_more_cached);
        assert_eq!(next.items.len(), 1);
        assert_eq!(next.items[0].name(), "Older-report.docx");
        assert_eq!(next.items[0].message_id, "00000");
        assert!(next.items[0].matches_query(MessageFilter::Files, "older"));
        assert!(!next.items[0].matches_query(MessageFilter::Links, "older"));
        let empty = shared_cache_window(&store, "no-such-conversation", usize::MAX).unwrap();
        assert_eq!(empty.scan_limit, MAX_SHARED_CACHE_LIMIT);
        assert_eq!(empty.scanned_messages, 0);
        assert!(!empty.has_more_cached);
    }

    #[test]
    fn shared_result_page_preserves_indices_across_groups_and_filters() {
        let (today, offset) = today();
        let items = (0..410)
            .map(|index| SharedItem {
                content: SharedContent::Link(format!(
                    "https://example.test/{}-{index}",
                    if index % 2 == 0 { "even" } else { "odd" }
                )),
                author: String::new(),
                post_label: String::new(),
                message_id: index.to_string(),
                created_at: Utc
                    .with_ymd_and_hms(2026, 10, if index < 205 { 9 } else { 1 }, 0, 0, 0)
                    .unwrap(),
            })
            .collect::<Vec<_>>();
        let page0 = shared_result_page(&items, MessageFilter::All, "", today, offset, 0);
        assert_eq!((page0.matched, page0.pages, page0.page), (410, 3, 0));
        assert_eq!(
            page0.groups,
            vec![(SharedGroup::ThisWeek, (0..200).collect::<Vec<usize>>())]
        );
        let page1 = shared_result_page(&items, MessageFilter::Links, "", today, offset, 1);
        assert_eq!(
            page1.groups,
            vec![
                (SharedGroup::ThisWeek, (200..205).collect::<Vec<usize>>()),
                (SharedGroup::Earlier, (205..400).collect::<Vec<usize>>()),
            ]
        );
        let page2 = shared_result_page(&items, MessageFilter::All, "", today, offset, usize::MAX);
        assert_eq!(page2.page, 2);
        assert_eq!(
            page2.groups,
            vec![(SharedGroup::Earlier, (400..410).collect::<Vec<usize>>())]
        );
        let filtered = shared_result_page(&items, MessageFilter::Links, "even", today, offset, 1);
        assert_eq!((filtered.matched, filtered.pages), (205, 2));
        assert_eq!(
            filtered.groups,
            vec![(SharedGroup::Earlier, vec![400, 402, 404, 406, 408])]
        );
        let empty = shared_result_page(&items, MessageFilter::Files, "", today, offset, usize::MAX);
        assert_eq!((empty.matched, empty.pages, empty.page), (0, 1, 0));
        assert!(empty.groups.is_empty());
    }

    #[test]
    fn library_filter_and_sort_preserve_original_indices_and_folder_group() {
        let entries = vec![
            entry("Été.pdf", None, 2),
            entry("Docs", Some(5), 0),
            entry("Budget.xlsx", None, 30),
            entry("Photo.pdf", None, 8),
        ];
        assert_eq!(
            visible_library_indices(&entries, "ete", LibrarySort::default()),
            vec![0]
        );
        assert_eq!(
            visible_library_indices(&entries, "", LibrarySort::default()),
            vec![1, 2, 0, 3]
        );
        assert_eq!(
            visible_library_indices(
                &entries,
                "",
                LibrarySort {
                    field: LibrarySortField::Size,
                    descending: true
                }
            ),
            vec![1, 2, 3, 0]
        );
        assert_eq!(
            visible_library_indices(
                &entries,
                "pdf",
                LibrarySort {
                    field: LibrarySortField::Size,
                    descending: true
                }
            ),
            vec![3, 0]
        );
    }

    #[test]
    fn library_type_and_modified_sort_keep_missing_values_last() {
        let mut entries = vec![
            entry("Z.txt", None, 1),
            entry("A.pdf", None, 1),
            entry("Unknown", None, 1),
        ];
        entries[0].modified_at = Some(Utc.with_ymd_and_hms(2026, 10, 9, 12, 0, 0).unwrap());
        entries[1].modified_at = Some(Utc.with_ymd_and_hms(2026, 10, 8, 12, 0, 0).unwrap());
        for field in [LibrarySortField::Type, LibrarySortField::Modified] {
            let asc = LibrarySort {
                field,
                descending: false,
            };
            assert_eq!(visible_library_indices(&entries, "", asc), vec![1, 0, 2]);
            assert_eq!(
                visible_library_indices(&entries, "", asc.select(field)),
                vec![0, 1, 2]
            );
        }
    }

    #[test]
    fn library_author_sort_uses_accent_aware_names_and_keeps_unknown_last() {
        let mut entries = vec![
            entry("A.docx", None, 1),
            entry("B.docx", None, 1),
            entry("C.docx", None, 1),
        ];
        entries[0].modified_by = Some("Zoë".into());
        entries[1].modified_by = Some("Élodie".into());
        let sort = LibrarySort {
            field: LibrarySortField::ModifiedBy,
            descending: false,
        };
        assert_eq!(visible_library_indices(&entries, "", sort), vec![1, 0, 2]);
        assert_eq!(
            visible_library_indices(&entries, "", sort.select(sort.field)),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn shared_message_query_respects_kind_and_preserves_indices() {
        let records = [
            with_file(record("1", None, 0, "<p>text</p>"), "Été.pdf"),
            with_file(record("2", None, 1, "<p>text</p>"), "Budget.xlsx"),
        ];
        let items = shared_items(&records);
        let (day, offset) = today();
        let indices = |filter, query| {
            grouped_items(&items, filter, query, day, offset)
                .into_iter()
                .flat_map(|(_, indices)| indices)
                .collect::<Vec<_>>()
        };
        assert_eq!(indices(MessageFilter::Files, "budget"), vec![1]);
        assert_eq!(indices(MessageFilter::All, "ete"), vec![0]);
        assert!(indices(MessageFilter::Links, "ete").is_empty());
    }

    #[test]
    fn a_listed_download_url_is_used_until_it_is_about_to_expire() {
        let mut listed = entry("a.pdf", None, 5);
        listed.download_url = Some("https://dl.example/a".to_owned());
        let start = Instant::now();
        let url = |age_minutes: u64| {
            library_file(
                &listed,
                Some(start),
                start + Duration::from_secs(age_minutes * 60),
            )
            .cached_url
        };
        assert_eq!(url(10).as_deref(), Some("https://dl.example/a"));
        assert_eq!(url(49).as_deref(), Some("https://dl.example/a"));
        assert_eq!(url(51), None);
        assert_eq!(library_file(&listed, None, start).cached_url, None);
        let without = entry("b.pdf", None, 5);
        assert_eq!(library_file(&without, Some(start), start).cached_url, None);
    }

    #[test]
    fn breadcrumb_path_grows_and_shrinks() {
        let mut path = LibraryPath::new(Crumb {
            name: "Channel".to_owned(),
            folder: folder("root"),
            web_url: "https://x/root".to_owned(),
        });
        path.enter(&entry("Specs", Some(2), 0));
        path.enter(&entry("2026", Some(0), 0));
        let names: Vec<&str> = path
            .crumbs()
            .iter()
            .map(|crumb| crumb.name.as_str())
            .collect();
        assert_eq!(names, ["Channel", "Specs", "2026"]);
        assert_eq!(path.current().item_id, "id-2026");
        path.go_to(1);
        assert_eq!(path.current().item_id, "id-Specs");
        path.go_to(0);
        assert_eq!(path.current(), &folder("root"));
        assert_eq!(path.current_web_url(), "https://x/root");
    }

    #[test]
    fn sizes_and_item_counts_read_like_teams() {
        assert_eq!(size_label(&entry("a", Some(0), 0)), "0 items");
        assert_eq!(size_label(&entry("a", Some(1), 0)), "1 item");
        assert_eq!(size_label(&entry("a", Some(12), 0)), "12 items");
        assert_eq!(size_label(&entry("a.pdf", None, 48_213)), "47 KB");
    }

    #[test]
    fn folders_sort_before_files_by_name() {
        let sorted = sorted_entries(vec![
            entry("b.pdf", None, 1),
            entry("Zeta", Some(0), 0),
            entry("a.pdf", None, 1),
            entry("alpha", Some(0), 0),
        ]);
        let names: Vec<&str> = sorted.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Zeta", "a.pdf", "b.pdf"]);
    }

    #[test]
    fn names_with_an_accent_sort_under_their_letter() {
        let sorted = sorted_entries(vec![
            entry("Zahlen.xlsx", None, 1),
            entry("Évaluation.docx", None, 1),
            entry("Fiche.pdf", None, 1),
            entry("Zeitplan", Some(0), 0),
            entry("Übersicht", Some(0), 0),
        ]);
        let names: Vec<&str> = sorted.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Übersicht",
                "Zeitplan",
                "Évaluation.docx",
                "Fiche.pdf",
                "Zahlen.xlsx"
            ]
        );
    }

    #[test]
    fn messages_group_into_this_week_and_earlier() {
        let records = vec![
            with_file(record("old", None, 20, "<p>Old plan</p>"), "Old.pdf"),
            with_file(record("new", None, 1, "<p>New plan</p>"), "New.xlsx"),
            record(
                "link",
                None,
                2,
                "<p><a href=\"https://a.example/x\">x</a></p>",
            ),
        ];
        let items = shared_items(&records);
        let (day, offset) = today();
        let groups = grouped_items(&items, MessageFilter::All, "", day, offset);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, SharedGroup::ThisWeek);
        let week: Vec<&str> = groups[0]
            .1
            .iter()
            .map(|index| items[*index].name())
            .collect();
        assert_eq!(week, ["New.xlsx", "https://a.example/x"]);
        assert_eq!(groups[1].0, SharedGroup::Earlier);
        assert_eq!(items[groups[1].1[0]].name(), "Old.pdf");
    }

    #[test]
    fn filter_chips_split_files_from_links() {
        let records = vec![
            with_file(record("a", None, 1, "<p>Plan</p>"), "Plan.pdf"),
            record("b", None, 1, "<p><a href=\"https://a.example\">a</a></p>"),
        ];
        let items = shared_items(&records);
        let (day, offset) = today();
        let count = |filter| -> usize {
            grouped_items(&items, filter, "", day, offset)
                .iter()
                .map(|(_, members)| members.len())
                .sum()
        };
        assert_eq!(count(MessageFilter::All), 2);
        assert_eq!(count(MessageFilter::Files), 1);
        assert_eq!(count(MessageFilter::Links), 1);
    }

    #[test]
    fn replies_name_their_post_by_subject_or_first_words() {
        let mut root = record(
            "root",
            None,
            1,
            "<p>One two three four five six seven eight</p>",
        );
        let reply = with_file(record("reply", Some("root"), 1, "<p>See file</p>"), "A.pdf");
        let subject_root = {
            let mut other = record("other", None, 1, "<p>Body</p>");
            other.subject = Some("Release 42".to_owned());
            other
        };
        let other_reply = with_file(record("r2", Some("other"), 1, "<p>x</p>"), "B.pdf");
        root.sender_name = Some("Tobias".to_owned());
        let items = shared_items(&[root, reply, subject_root, other_reply]);
        let label_of = |name: &str| {
            items
                .iter()
                .find(|item| item.name() == name)
                .map(|item| item.post_label.clone())
        };
        assert_eq!(
            label_of("A.pdf").as_deref(),
            Some("One two three four five six ...")
        );
        assert_eq!(label_of("B.pdf").as_deref(), Some("Release 42"));
        assert_eq!(
            items
                .iter()
                .find(|item| item.name() == "A.pdf")
                .unwrap()
                .message_id,
            "reply"
        );
    }
}
