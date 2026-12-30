use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};

/// The file types of the filter in Teams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Word,
    Excel,
    PowerPoint,
    Pdf,
    OneNote,
    Images,
    Text,
    Loop,
}

impl FileKind {
    pub const ALL: [FileKind; 8] = [
        FileKind::Word,
        FileKind::Excel,
        FileKind::PowerPoint,
        FileKind::Pdf,
        FileKind::OneNote,
        FileKind::Images,
        FileKind::Text,
        FileKind::Loop,
    ];

    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            FileKind::Word => &["doc", "docx"],
            FileKind::Excel => &["xls", "xlsx"],
            FileKind::PowerPoint => &["ppt", "pptx"],
            FileKind::Pdf => &["pdf"],
            FileKind::OneNote => &["one"],
            FileKind::Images => &["png", "jpg", "jpeg", "gif"],
            FileKind::Text => &["txt"],
            FileKind::Loop => &["fluid", "loop"],
        }
    }

    /// The kind an extension or a name such as "excel" stands for.
    pub fn named(name: &str) -> Option<Self> {
        let name = name.trim_start_matches('.').to_lowercase();
        FileKind::ALL.into_iter().find(|kind| {
            kind.extensions().contains(&name.as_str()) || format!("{kind:?}").to_lowercase() == name
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileFilter {
    Author {
        name: String,
    },
    Kind(FileKind),
    Modified {
        from: DateTime<Utc>,
        before: DateTime<Utc>,
    },
    InChat {
        thread_id: String,
    },
    InChannel {
        thread_id: String,
        team_id: String,
    },
}

/// The query as Teams writes it: conditions in the text, the place as an annotation.
pub(super) fn file_query(text: &str, filters: &[FileFilter]) -> Value {
    let mut clauses: Vec<String> = Vec::new();
    let mut places = Vec::new();
    clauses.extend((!text.trim().is_empty()).then(|| text.trim().to_owned()));
    for filter in filters {
        match filter {
            FileFilter::Author { name } => {
                clauses.push(format!("(Author:\"{}\")", name.replace('"', "")))
            }
            FileFilter::Kind(kind) => {
                let either = |field: &str| {
                    let names = kind.extensions().iter();
                    names.map(|name| format!("{field}:{name}")).collect()
                };
                let mut terms: Vec<String> = either("filetype");
                terms.extend(either("fileExtension"));
                clauses.push(format!("({})", terms.join(" OR ")));
            }
            FileFilter::Modified { from, before } => {
                let time = |time: &DateTime<Utc>| time.to_rfc3339_opts(SecondsFormat::Millis, true);
                clauses.push(format!(
                    "(LastModifiedTime >= {} AND LastModifiedTime < {})",
                    time(from),
                    time(before)
                ))
            }
            FileFilter::InChat { thread_id } => {
                places.push(json!({"type": "Chat", "id": thread_id, "text": ANNOTATION_TEXT}))
            }
            FileFilter::InChannel { thread_id, team_id } => places.push(json!({
                "type": "Channel",
                "threadId": thread_id,
                "groupId": team_id,
                "text": ANNOTATION_TEXT,
            })),
        }
    }
    let mut query = json!({
        "queryString": clauses.join(" AND "),
        "displayQueryString": text,
    });
    if !places.is_empty() {
        query["queryAnnotations"] = json!(places);
    }
    query
}

/// Teams sends this word too: only the ids count.
const ANNOTATION_TEXT: &str = "dummyText";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_filters_are_written_as_teams_writes_them() {
        let query = file_query(
            "budget",
            &[
                FileFilter::Author {
                    name: "Ada \"Al\" Example".into(),
                },
                FileFilter::Kind(FileKind::Pdf),
                FileFilter::InChat {
                    thread_id: "19:a@thread.v2".into(),
                },
            ],
        );
        assert_eq!(
            query["queryString"],
            "budget AND (Author:\"Ada Al Example\") AND (filetype:pdf OR fileExtension:pdf)"
        );
        assert_eq!(query["queryAnnotations"][0]["id"], "19:a@thread.v2");
        assert_eq!(
            file_query("budget", &[]),
            json!({"queryString": "budget", "displayQueryString": "budget"})
        );
    }

    #[test]
    fn a_date_asks_for_the_last_change() {
        let time = |text: &str| text.parse::<DateTime<Utc>>().unwrap();
        let filter = FileFilter::Modified {
            from: time("2026-12-23T23:00:00Z"),
            before: time("2026-12-24T23:00:00Z"),
        };
        assert_eq!(
            file_query("", &[filter])["queryString"],
            "(LastModifiedTime >= 2026-12-23T23:00:00.000Z AND LastModifiedTime < 2026-12-24T23:00:00.000Z)"
        );
    }

    #[test]
    fn a_kind_is_found_by_extension_and_by_name() {
        assert_eq!(FileKind::named(".XLSX"), Some(FileKind::Excel));
        assert_eq!(FileKind::named("powerpoint"), Some(FileKind::PowerPoint));
        assert_eq!(FileKind::named("zip"), None);
    }
}
