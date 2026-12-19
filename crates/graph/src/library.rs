use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use session::{Method, Scope};

use crate::client::Graph;
use crate::error::{Error, Result};
use crate::files::{DriveFolder, FILES_SCOPE};
use crate::urls;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "RawEntry")]
pub struct DriveEntry {
    pub drive_id: String,
    pub id: String,
    pub name: String,
    pub web_url: String,
    pub size: u64,
    pub modified_at: Option<DateTime<Utc>>,
    pub modified_by: Option<String>,
    pub child_count: Option<u64>,
    pub folder_color: Option<String>,
    pub download_url: Option<String>,
}

impl DriveEntry {
    pub fn is_folder(&self) -> bool {
        self.child_count.is_some()
    }

    fn fill_missing_drive_id(&mut self, drive_id: &str) {
        if self.drive_id.is_empty() {
            self.drive_id.push_str(drive_id);
        }
    }

    pub fn folder(&self) -> DriveFolder {
        DriveFolder {
            drive_id: self.drive_id.clone(),
            item_id: self.id.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawEntry {
    id: String,
    name: String,
    #[serde(default)]
    web_url: String,
    #[serde(default)]
    size: u64,
    last_modified_date_time: Option<DateTime<Utc>>,
    last_modified_by: Option<RawActor>,
    folder: Option<RawFolder>,
    decorator: Option<serde_json::Value>,
    list_item: Option<serde_json::Value>,
    #[serde(default, rename = "@microsoft.graph.downloadUrl")]
    download_url: Option<String>,
    parent_reference: Option<RawParent>,
}

#[derive(Deserialize)]
struct RawActor {
    user: Option<RawIdentity>,
    application: Option<RawIdentity>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIdentity {
    display_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFolder {
    #[serde(default)]
    child_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawParent {
    drive_id: Option<String>,
}

pub(crate) fn folder_icon_color(decorator: &serde_json::Value) -> Option<String> {
    decorator
        .get("iconColor")?
        .as_str()
        .filter(|color| !color.is_empty())
        .map(str::to_owned)
}

// SharePoint stores the folder palette index in a hidden list item field.
// The Graph fields expansion returns it as a decimal string.
pub(crate) fn folder_list_color(list_item: &serde_json::Value) -> Option<String> {
    let value = list_item.get("fields")?.get("_ColorHex")?;
    let index = match value {
        serde_json::Value::String(value) if value.is_empty() => 0,
        serde_json::Value::String(value) => value.parse::<usize>().ok()?,
        _ => usize::try_from(value.as_u64()?).ok()?,
    };
    const COLORS: [&str; 16] = [
        "yellow",
        "darkRed",
        "darkOrange",
        "darkGreen",
        "darkTeal",
        "darkBlue",
        "darkPurple",
        "darkPink",
        "gray",
        "lightRed",
        "lightOrange",
        "lightGreen",
        "lightTeal",
        "lightBlue",
        "lightPurple",
        "lightPink",
    ];
    COLORS.get(index).map(|color| (*color).to_owned())
}

fn can_retry_plain_listing(error: &Error) -> bool {
    matches!(
        error,
        Error::Session(session::Error::Api {
            status: 400 | 403 | 501,
            ..
        })
    )
}

impl From<RawEntry> for DriveEntry {
    fn from(raw: RawEntry) -> Self {
        let modified_by = raw.last_modified_by.and_then(|actor| {
            actor
                .user
                .or(actor.application)
                .and_then(|identity| identity.display_name)
        });
        let folder_color = if raw.folder.is_some() {
            raw.list_item
                .as_ref()
                .and_then(folder_list_color)
                .or_else(|| raw.decorator.as_ref().and_then(folder_icon_color))
        } else {
            None
        };
        DriveEntry {
            drive_id: raw
                .parent_reference
                .and_then(|parent| parent.drive_id)
                .unwrap_or_default(),
            id: raw.id,
            name: raw.name,
            web_url: raw.web_url,
            size: raw.size,
            modified_at: raw.last_modified_date_time,
            modified_by,
            child_count: raw.folder.map(|folder| folder.child_count),
            folder_color,
            download_url: raw.download_url.filter(|url| !url.is_empty()),
        }
    }
}

impl Graph {
    pub async fn channel_files_root(&self, team_id: &str, channel_id: &str) -> Result<DriveEntry> {
        let body = self
            .get(
                &urls::channel_files_folder(team_id, channel_id),
                &Scope::graph(FILES_SCOPE),
            )
            .await?;
        let entry: DriveEntry = serde_json::from_value(body)?;
        if entry.drive_id.is_empty() {
            return Err(Error::Upload("the channel folder has no drive".into()));
        }
        Ok(entry)
    }

    pub async fn list_children(&self, folder: &DriveFolder) -> Result<Vec<DriveEntry>> {
        let scope = Scope::graph(FILES_SCOPE);
        let mut entries: Vec<DriveEntry> = match self
            .get_all(
                &urls::folder_children_with_colors(&folder.drive_id, &folder.item_id),
                scope.clone(),
            )
            .await
        {
            Ok(entries) => entries,
            // Some drives or delegated scopes may not support expanding listItem.
            Err(error) if can_retry_plain_listing(&error) => {
                self.get_all(
                    &urls::folder_children(&folder.drive_id, &folder.item_id),
                    scope,
                )
                .await?
            }
            Err(error) => return Err(error),
        };
        for entry in &mut entries {
            entry.fill_missing_drive_id(&folder.drive_id);
        }
        Ok(entries)
    }

    pub async fn create_folder(&self, parent: &DriveFolder, name: &str) -> Result<DriveEntry> {
        let answer = self
            .session()
            .request(
                Method::Post,
                &urls::folder_create(&parent.drive_id, &parent.item_id),
                &Scope::graph(FILES_SCOPE),
                Some(json!({
                    "name": name,
                    "folder": {},
                    "@microsoft.graph.conflictBehavior": "rename",
                })),
            )
            .await?;
        let mut entry: DriveEntry = serde_json::from_value(answer.body)?;
        entry.fill_missing_drive_id(&parent.drive_id);
        Ok(entry)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use session::Scope;

    use super::*;
    use crate::page::Page;

    fn page(body: serde_json::Value) -> Page<DriveEntry> {
        Page::parse(body, Scope::graph(FILES_SCOPE)).unwrap()
    }

    #[test]
    fn children_parse_files_and_folders() {
        let parsed = page(json!({"value": [
            {
                "id": "f1", "name": "Plans", "webUrl": "https://x/Plans", "size": 0,
                "folder": {"childCount": 3},
                "lastModifiedDateTime": "2026-10-01T08:30:00Z",
                "lastModifiedBy": {"user": {"displayName": "Mara Lindqvist"}},
                "parentReference": {"driveId": "b!d"}
            },
            {
                "id": "i1", "name": "Plan.pdf", "webUrl": "https://x/Plan.pdf", "size": 2048,
                "file": {"mimeType": "application/pdf"},
                "@microsoft.graph.downloadUrl": "https://dl.example/plan",
                "lastModifiedBy": {"application": {"displayName": "Flow"}},
                "parentReference": {"driveId": "b!d"}
            }
        ]}));
        let [folder, file] = parsed.items.as_slice() else {
            panic!("two entries");
        };
        assert!(folder.is_folder());
        assert_eq!(folder.child_count, Some(3));
        assert_eq!(folder.modified_by.as_deref(), Some("Mara Lindqvist"));
        assert_eq!(folder.folder().drive_id, "b!d");
        assert!(!file.is_folder());
        assert_eq!(file.size, 2048);
        assert_eq!(file.modified_by.as_deref(), Some("Flow"));
        assert_eq!(
            file.download_url.as_deref(),
            Some("https://dl.example/plan")
        );
        assert_eq!(file.modified_at, None);
    }

    #[test]
    fn folder_colors_are_optional_and_do_not_affect_listing() {
        let entries = page(json!({"value": [
            {"id": "red", "name": "Red", "folder": {}, "decorator": {"iconColor": "darkRed"}},
            {"id": "plain", "name": "Plain", "folder": {}},
            {"id": "unknown", "name": "Unknown", "folder": {}, "decorator": {"iconColor": "futureColor"}},
            {"id": "invalid", "name": "Invalid", "folder": {}, "decorator": {"iconColor": 42}},
            {"id": "null", "name": "Null", "folder": {}, "decorator": null},
            {"id": "file", "name": "File.pdf", "decorator": {"iconColor": "darkOrange"}}
        ]})).items;
        assert_eq!(entries[0].folder_color.as_deref(), Some("darkRed"));
        assert_eq!(entries[1].folder_color, None);
        assert_eq!(entries[2].folder_color.as_deref(), Some("futureColor"));
        assert_eq!(entries[3].folder_color, None);
        assert_eq!(entries[4].folder_color, None);
        assert_eq!(entries[5].folder_color, None);
    }

    #[test]
    fn sharepoint_palette_indices_are_decoded() {
        let colors = [
            "yellow",
            "darkRed",
            "darkOrange",
            "darkGreen",
            "darkTeal",
            "darkBlue",
            "darkPurple",
            "darkPink",
            "gray",
            "lightRed",
            "lightOrange",
            "lightGreen",
            "lightTeal",
            "lightBlue",
            "lightPurple",
            "lightPink",
        ];
        for (index, color) in colors.iter().enumerate() {
            for value in [json!(index.to_string()), json!(index)] {
                let item = json!({"fields": {"_ColorHex": value}});
                assert_eq!(folder_list_color(&item).as_deref(), Some(*color));
            }
        }
        assert_eq!(
            folder_list_color(&json!({"fields": {"_ColorHex": ""}})).as_deref(),
            Some("yellow")
        );
        for value in [
            json!(null),
            json!("unknown"),
            json!(16),
            json!(-1),
            json!(false),
            json!({}),
        ] {
            assert_eq!(
                folder_list_color(&json!({"fields": {"_ColorHex": value}})),
                None
            );
        }
        assert_eq!(folder_list_color(&json!({"fields": {}})), None);
    }

    #[test]
    fn expanded_list_items_preserve_download_urls_and_use_decorator_as_fallback() {
        let entries = page(json!({"value": [
            {"id": "a", "name": "Folder", "folder": {}, "listItem": {"fields": {"_ColorHex": "5"}}, "decorator": {"iconColor": "darkRed"}},
            {"id": "b", "name": "Folder", "folder": {}, "listItem": {"fields": {"_ColorHex": "invalid"}}, "decorator": {"iconColor": "darkRed"}},
            {"id": "c", "name": "File.pdf", "file": {}, "listItem": {"fields": {"_ColorHex": "5"}}, "@microsoft.graph.downloadUrl": "https://dl.example/file"},
            {"id": "d", "name": "Folder", "folder": {}, "listItem": null}
        ]})).items;
        assert_eq!(entries[0].folder_color.as_deref(), Some("darkBlue"));
        assert_eq!(entries[1].folder_color.as_deref(), Some("darkRed"));
        assert_eq!(entries[2].folder_color, None);
        assert_eq!(
            entries[2].download_url.as_deref(),
            Some("https://dl.example/file")
        );
        assert_eq!(entries[3].folder_color, None);
    }

    #[test]
    fn only_unsupported_or_denied_expansion_retries_the_plain_listing() {
        for status in [400, 403, 501] {
            let error = session::Error::api(status, "url", json!({})).into();
            assert!(can_retry_plain_listing(&error));
        }
        for status in [401, 404, 429, 500, 503] {
            let error = session::Error::api(status, "url", json!({})).into();
            assert!(!can_retry_plain_listing(&error));
        }
        assert!(!can_retry_plain_listing(&Error::ForeignNextLink));
    }

    #[test]
    fn listing_fills_missing_drive_ids_and_keeps_explicit_ones() {
        let mut entries = page(json!({"value": [
            {"id": "subfolder", "name": "Subfolder", "folder": {}},
            {"id": "other", "name": "Other", "folder": {}, "parentReference": {"driveId": "other-drive"}}
        ]})).items;
        for entry in &mut entries {
            entry.fill_missing_drive_id("parent-drive");
        }
        assert_eq!(entries[0].folder().drive_id, "parent-drive");
        assert_eq!(entries[1].folder().drive_id, "other-drive");
    }

    #[test]
    fn a_next_link_continues_the_listing() {
        let first = page(json!({
            "value": [{"id": "1", "name": "a"}],
            "@odata.nextLink": "https://graph.microsoft.com/v1.0/drives/d/items/i/children?$skiptoken=x"
        }));
        let last = page(json!({"value": [{"id": "2", "name": "b"}]}));
        assert!(first.next_link.is_some());
        assert!(last.next_link.is_none());
    }

    #[test]
    fn listing_keeps_the_download_url_by_not_selecting_fields() {
        let url = urls::folder_children("b!d", "01ABC");
        assert!(url.ends_with("/children?$top=200"));
        assert!(!url.contains("$select"));
        let expanded = urls::folder_children_with_colors("b!d", "01ABC");
        assert_eq!(
            expanded,
            format!("{url}&$expand=listItem($expand=fields($select=_ColorHex))")
        );
    }
}
