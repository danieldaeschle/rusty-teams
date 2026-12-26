use serde_json::{Value, json};
use session::{Method, Request};

use super::Pins;
use super::chats::{FOLDER_QUERY, NO_OP_CODES, api_error, ensure_success, with_answer_context};
use super::state::{error_code, hierarchy_version};
use super::transport::CsaTransport;
use crate::error::{Error, Result};
use crate::messages::encode;

const VIEW_ALL: &str = "All";
const VIEW_UNREAD_ONLY: &str = "UnreadOnly";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderKind {
    Favorites,
    UserCreated,
    Recent,
    Meeting,
    Muted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub id: String,
    pub name: String,
    pub kind: FolderKind,
    pub expanded: bool,
    /// Raw `sortType` as the server sends it, e.g. `UserDefinedCustomOrder` or `MostRecent`.
    pub sort_type: Option<String>,
    /// `viewType` is `UnreadOnly`; the key is missing on a folder whose view was never changed.
    pub unread_only: bool,
    pub conversation_ids: Vec<String>,
    /// Teams emoji metadata id for a user-created section icon, when one is set.
    pub emoji: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folders {
    pub hierarchy_version: i64,
    pub folders: Vec<Folder>,
    pub order: Vec<String>,
}

impl Folders {
    fn find(&self, folder_id: &str) -> Result<&Folder> {
        self.folders
            .iter()
            .find(|folder| folder.id == folder_id)
            .ok_or_else(|| Error::UnknownFolder(folder_id.to_owned()))
    }

    fn user_created(&self, folder_id: &str) -> Result<&Folder> {
        let folder = self.find(folder_id)?;
        if folder.kind != FolderKind::UserCreated {
            return Err(Error::SystemFolder(folder_id.to_owned()));
        }
        Ok(folder)
    }

    fn containing(&self, conversation_id: &str) -> Option<&Folder> {
        self.folders.iter().find(|folder| {
            matches!(folder.kind, FolderKind::Favorites | FolderKind::UserCreated)
                && folder
                    .conversation_ids
                    .iter()
                    .any(|id| id == conversation_id)
        })
    }
}

pub fn parse_folders(body: &Value) -> Result<Folders> {
    let hierarchy_version = hierarchy_version(body)?;
    let raw = body
        .get("conversationFolders")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::UnexpectedAnswer("conversationFolders missing".into()))?;
    let mut folders: Vec<Folder> = raw.iter().filter_map(parse_folder).collect();
    let parsed_ids: Vec<String> = folders.iter().map(|folder| folder.id.clone()).collect();
    let mut order: Vec<String> = body
        .get("conversationFolderOrder")
        .and_then(Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if order.is_empty() {
        order = parsed_ids;
    } else {
        let rank = |folder: &Folder| {
            order
                .iter()
                .position(|id| *id == folder.id)
                .unwrap_or(usize::MAX)
        };
        folders.sort_by_key(rank);
    }
    Ok(Folders {
        hierarchy_version,
        folders,
        order,
    })
}

fn parse_folder(folder: &Value) -> Option<Folder> {
    if folder.get("isDeleted").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let kind = match folder.get("folderType").and_then(Value::as_str)? {
        "Favorites" => FolderKind::Favorites,
        "UserCreated" => FolderKind::UserCreated,
        "RecentChats" => FolderKind::Recent,
        "MeetingChats" => FolderKind::Meeting,
        "MutedChats" => FolderKind::Muted,
        _ => return None,
    };
    Some(Folder {
        id: folder.get("id")?.as_str()?.to_owned(),
        name: folder
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        kind,
        expanded: folder
            .get("isExpanded")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        unread_only: folder.get("viewType").and_then(Value::as_str) == Some(VIEW_UNREAD_ONLY),
        sort_type: folder
            .get("sortType")
            .and_then(Value::as_str)
            .map(str::to_owned),
        conversation_ids: folder
            .get("conversationFolderItems")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("conversationId").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        // Only user-created sections carry an icon in Teams.
        emoji: (kind == FolderKind::UserCreated)
            .then(|| folder.get("emojiMetadataId").and_then(Value::as_str))
            .flatten()
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
    })
}

fn expanded_body(hierarchy_version: i64, expanded: bool) -> Value {
    json!({
        "folderHierarchyVersion": hierarchy_version,
        "supportsAdditionalSystemGeneratedFolders": true,
        "supportsSliceItems": true,
        "isExpanded": expanded,
    })
}

fn add_item(folder_id: &str, conversation_id: &str, index: Option<usize>) -> Value {
    let mut action = json!({"action": "AddItem", "folderId": folder_id, "itemId": conversation_id});
    if let Some(index) = index {
        action["itemIndex"] = json!(index);
    }
    action
}

fn reorder_items(folder_id: &str, conversation_ids: Vec<String>) -> Value {
    json!({"action": "ReorderItems", "folderId": folder_id, "newItemsOrder": conversation_ids})
}

fn placed_order(conversation_ids: &[String], conversation_id: &str, index: usize) -> Vec<String> {
    let mut order: Vec<String> = conversation_ids
        .iter()
        .filter(|id| *id != conversation_id)
        .cloned()
        .collect();
    order.insert(index.min(order.len()), conversation_id.to_owned());
    order
}

fn place_actions(
    state: &Folders,
    conversation_id: &str,
    target_folder_id: &str,
    index: Option<usize>,
) -> Result<Vec<Value>> {
    let target = state.find(target_folder_id)?;
    if target
        .conversation_ids
        .iter()
        .any(|id| id == conversation_id)
    {
        let Some(index) = index else {
            return Ok(Vec::new());
        };
        let order = placed_order(&target.conversation_ids, conversation_id, index);
        if order == target.conversation_ids {
            return Ok(Vec::new());
        }
        return Ok(vec![reorder_items(target_folder_id, order)]);
    }
    let mut actions = vec![add_item(target_folder_id, conversation_id, index)];
    if let Some(current) = state.containing(conversation_id) {
        actions.push(remove_item(&current.id, conversation_id));
    }
    Ok(actions)
}

fn remove_item(folder_id: &str, conversation_id: &str) -> Value {
    json!({"action": "RemoveItem", "folderId": folder_id, "itemId": conversation_id})
}

struct FolderWrite {
    method: Method,
    folder_id: Option<String>,
    fields: Value,
    answer_is_state: bool,
}

impl FolderWrite {
    fn actions(actions: Vec<Value>) -> Self {
        FolderWrite {
            method: Method::Post,
            folder_id: None,
            fields: json!({"actions": actions}),
            answer_is_state: true,
        }
    }

    fn reread(method: Method, folder_id: Option<&str>, fields: Value) -> Self {
        FolderWrite {
            method,
            folder_id: folder_id.map(str::to_owned),
            fields,
            answer_is_state: false,
        }
    }

    fn body(&self, hierarchy_version: i64) -> Value {
        let mut body = json!({
            "folderHierarchyVersion": hierarchy_version,
            "supportsAdditionalSystemGeneratedFolders": true,
            "supportsSliceItems": true,
        });
        if let (Some(target), Some(fields)) = (body.as_object_mut(), self.fields.as_object()) {
            target.extend(fields.clone());
        }
        body
    }
}

fn reordered(order: &[String], folder_id: &str, target_folder_id: &str) -> Result<Vec<String>> {
    let position = |id: &str| {
        order
            .iter()
            .position(|candidate| candidate == id)
            .ok_or_else(|| Error::UnknownFolder(id.to_owned()))
    };
    let (source, target) = (position(folder_id)?, position(target_folder_id)?);
    let mut reordered = order.to_vec();
    let moved = reordered.remove(source);
    reordered.insert(target, moved);
    Ok(reordered)
}

fn is_full_state(body: &Value) -> bool {
    body.get("isPartialResponse").and_then(Value::as_bool) != Some(true)
}

/// A write answer may omit folders without the partial flag (seen as a sidebar left with only the
/// target section after a chat move); it counts as the state only when it keeps every known folder,
/// and the sort and view of each folder that had one.
fn keeps_folders(before: &Folders, after: &Folders) -> bool {
    before.folders.iter().all(|folder| {
        after.folders.iter().any(|kept| {
            kept.id == folder.id
                && (folder.sort_type.is_none() || kept.sort_type.is_some())
                && (!folder.unread_only || kept.unread_only)
        })
    })
}

fn new_user_folders<'a>(before: &Folders, state: &'a Folders) -> Vec<&'a Folder> {
    state
        .folders
        .iter()
        .filter(|folder| {
            folder.kind == FolderKind::UserCreated
                && !before.folders.iter().any(|old| old.id == folder.id)
        })
        .collect()
}

fn normalized_emoji(emoji: Option<&str>) -> Option<&str> {
    emoji.filter(|id| !id.is_empty())
}

fn folder_emoji_field(emoji: Option<&str>) -> Value {
    json!(normalized_emoji(emoji).unwrap_or(""))
}

fn folder_create_fields(name: &str, emoji: Option<&str>) -> Value {
    json!({
        "folderName": name,
        "emojiMetadataId": folder_emoji_field(emoji),
        "actions": [{"action": "AddFolder"}],
    })
}

fn folder_rename_fields(name: &str, emoji: Option<&str>) -> Value {
    json!({
        "folderName": name,
        "emojiMetadataId": folder_emoji_field(emoji),
    })
}

impl<T: CsaTransport> Pins<T> {
    pub async fn folders(&self) -> Result<Folders> {
        let url = format!("{}/conversationFolders?{FOLDER_QUERY}", self.base_url);
        let answer = self.transport.send(Request::get(url)).await?;
        ensure_success(&answer)?;
        with_answer_context(parse_folders(&answer.body), &answer)
    }

    pub async fn move_to_folder(
        &self,
        conversation_id: &str,
        target_folder_id: &str,
        index: Option<usize>,
    ) -> Result<Folders> {
        self.write_folders(|state| place_actions(state, conversation_id, target_folder_id, index))
            .await
    }

    pub async fn remove_from_folder(
        &self,
        conversation_id: &str,
        folder_id: &str,
    ) -> Result<Folders> {
        self.write_folders(|state| {
            let folder = state
                .folders
                .iter()
                .find(|folder| folder.id == folder_id)
                .ok_or_else(|| Error::UnknownFolder(folder_id.to_owned()))?;
            if !folder
                .conversation_ids
                .iter()
                .any(|id| id == conversation_id)
            {
                return Ok(Vec::new());
            }
            Ok(vec![remove_item(folder_id, conversation_id)])
        })
        .await
    }

    pub async fn create_folder(&self, name: &str, emoji: Option<&str>) -> Result<Folders> {
        let emoji = normalized_emoji(emoji);
        let (folders, answer, before) = self
            .write_answer(|_| {
                Ok(Some(FolderWrite::reread(
                    Method::Post,
                    None,
                    folder_create_fields(name, emoji),
                )))
            })
            .await?;
        if let Some(emoji) = emoji {
            // Compare against the snapshot the successful POST was planned from, not an earlier
            // read, so another section created before planning does not look like ours.
            // Tie confirmation to the folder created by the POST when its answer identifies one;
            // a later replacement with the same name and icon must not count as success.
            let written_id = answer.as_ref().and_then(|state| {
                let created = new_user_folders(&before, state);
                (created.len() == 1 && created[0].name == name).then(|| created[0].id.clone())
            });
            let created = match written_id {
                Some(id) => folders.folders.iter().find(|folder| folder.id == id),
                None => {
                    let new = new_user_folders(&before, &folders);
                    if new.len() != 1 || new[0].name != name {
                        return Err(Error::UnexpectedAnswer(format!(
                            "new folder {name} could not be identified unambiguously"
                        )));
                    }
                    Some(new[0])
                }
            };
            if created.and_then(|folder| folder.emoji.as_deref()) != Some(emoji) {
                return Err(Error::UnexpectedAnswer(format!(
                    "new folder {name} was not created with the selected icon"
                )));
            }
        }
        Ok(folders)
    }

    /// Changes the name, the icon, or both. `name: None` keeps the current name and
    /// `emoji: None` keeps the current icon; `emoji: Some(None)` clears it. Untouched fields are
    /// taken from the freshly read folder, so a concurrent change to the other field is not
    /// overwritten with a stale dialog value.
    pub async fn rename_folder(
        &self,
        folder_id: &str,
        name: Option<&str>,
        emoji: Option<Option<&str>>,
    ) -> Result<Folders> {
        let requested_emoji = emoji.map(|value| normalized_emoji(value).map(str::to_owned));
        let folders = self
            .write(|state| {
                let folder = state.user_created(folder_id)?;
                let next_name = name.unwrap_or(&folder.name);
                let next_emoji = match &requested_emoji {
                    Some(value) => value.clone(),
                    None => folder.emoji.clone(),
                };
                if next_name == folder.name && next_emoji == folder.emoji {
                    return Ok(None);
                }
                Ok(Some(FolderWrite::reread(
                    Method::Put,
                    Some(folder_id),
                    folder_rename_fields(next_name, next_emoji.as_deref()),
                )))
            })
            .await?;
        let updated = folders
            .folders
            .iter()
            .find(|folder| folder.id == folder_id)
            .ok_or_else(|| Error::UnknownFolder(folder_id.to_owned()))?;
        if let Some(name) = name
            && updated.name != name
        {
            return Err(Error::UnexpectedAnswer(format!(
                "folder {folder_id} was not renamed to {name}"
            )));
        }
        if let Some(emoji) = emoji
            && updated.emoji.as_deref() != normalized_emoji(emoji)
        {
            return Err(Error::UnexpectedAnswer(format!(
                "folder {folder_id} icon change was not confirmed"
            )));
        }
        Ok(folders)
    }

    pub async fn set_folder_sort(&self, folder_id: &str, sort_type: &str) -> Result<Folders> {
        self.write(|state| {
            let folder = state.find(folder_id)?;
            if !matches!(folder.kind, FolderKind::Favorites | FolderKind::UserCreated) {
                return Err(Error::SystemFolder(folder_id.to_owned()));
            }
            if folder.sort_type.as_deref() == Some(sort_type) {
                return Ok(None);
            }
            Ok(Some(FolderWrite::reread(
                Method::Put,
                Some(folder_id),
                json!({"sortType": sort_type}),
            )))
        })
        .await
    }

    /// Sets whether Teams lists all chats of the folder or only the unread ones.
    pub async fn set_folder_unread_only(
        &self,
        folder_id: &str,
        unread_only: bool,
    ) -> Result<Folders> {
        self.write(|state| {
            if state.find(folder_id)?.unread_only == unread_only {
                return Ok(None);
            }
            let view = if unread_only {
                VIEW_UNREAD_ONLY
            } else {
                VIEW_ALL
            };
            Ok(Some(FolderWrite::reread(
                Method::Put,
                Some(folder_id),
                json!({"viewType": view}),
            )))
        })
        .await
    }

    pub async fn delete_folder(&self, folder_id: &str) -> Result<Folders> {
        self.write(|state| {
            let Some(folder) = state.folders.iter().find(|folder| folder.id == folder_id) else {
                return Ok(None);
            };
            if folder.kind != FolderKind::UserCreated {
                return Err(Error::SystemFolder(folder_id.to_owned()));
            }
            Ok(Some(FolderWrite::reread(
                Method::Delete,
                Some(folder_id),
                json!({}),
            )))
        })
        .await
    }

    pub async fn move_folder(&self, folder_id: &str, target_folder_id: &str) -> Result<Folders> {
        self.write(|state| {
            let order = reordered(&state.order, folder_id, target_folder_id)?;
            if order == state.order {
                return Ok(None);
            }
            Ok(Some(FolderWrite::actions(vec![
                json!({"action": "ReorderFolders", "newFoldersOrder": order}),
            ])))
        })
        .await
    }

    pub async fn set_folder_expanded(&self, folder_id: &str, expanded: bool) -> Result<()> {
        let mut hierarchy_version = self.folders().await?.hierarchy_version;
        for attempt in 0..2 {
            let url = format!(
                "{}/conversationFolders/{}?{FOLDER_QUERY}",
                self.base_url,
                encode(folder_id)
            );
            let body = expanded_body(hierarchy_version, expanded);
            let answer = self
                .transport
                .send(Request::with_body(Method::Put, url, body))
                .await?;
            match answer.status {
                200..=299 => return Ok(()),
                412 if attempt == 0 => {
                    hierarchy_version = match parse_folders(&answer.body) {
                        Ok(current) => current.hierarchy_version,
                        Err(_) => self.folders().await?.hierarchy_version,
                    };
                }
                412 => return Err(Error::VersionConflict),
                _ => return Err(api_error(&answer)),
            }
        }
        Err(Error::VersionConflict)
    }

    async fn write_folders(
        &self,
        plan: impl Fn(&Folders) -> Result<Vec<Value>>,
    ) -> Result<Folders> {
        self.write(|state| {
            let actions = plan(state)?;
            Ok((!actions.is_empty()).then(|| FolderWrite::actions(actions)))
        })
        .await
    }

    async fn write(
        &self,
        plan: impl Fn(&Folders) -> Result<Option<FolderWrite>>,
    ) -> Result<Folders> {
        Ok(self.write_answer(plan).await?.0)
    }

    /// Applies a write and also returns the full folder state carried by its 2xx answer, when
    /// there was one. The state may still be followed by a reread when the answer is not trusted
    /// as the final state.
    async fn write_answer(
        &self,
        plan: impl Fn(&Folders) -> Result<Option<FolderWrite>>,
    ) -> Result<(Folders, Option<Folders>, Folders)> {
        let mut state = self.folders().await?;
        for attempt in 0..2 {
            let Some(write) = plan(&state)? else {
                return Ok((state.clone(), None, state));
            };
            let planned_from = state.clone();
            let path = match &write.folder_id {
                Some(folder_id) => format!("conversationFolders/{}", encode(folder_id)),
                None => "conversationFolders".to_owned(),
            };
            let url = format!("{}/{path}?{FOLDER_QUERY}", self.base_url);
            let request =
                Request::with_body(write.method, url, write.body(state.hierarchy_version));
            let answer = self.transport.send(request).await?;
            match answer.status {
                200..=299 => {
                    let parsed = parse_folders(&answer.body)
                        .ok()
                        .filter(|_| is_full_state(&answer.body));
                    if write.answer_is_state
                        && parsed
                            .as_ref()
                            .is_some_and(|current| keeps_folders(&state, current))
                    {
                        return Ok((parsed.expect("checked"), None, planned_from));
                    }
                    let folders = self.folders().await?;
                    return Ok((folders, parsed, planned_from));
                }
                412 if attempt == 0 => {
                    // The conflict answer is trusted on the same terms as a success answer, and
                    // only when it is newer than the state the write was planned from.
                    state = match parse_folders(&answer.body) {
                        Ok(current)
                            if is_full_state(&answer.body)
                                && keeps_folders(&state, &current)
                                && current.hierarchy_version > state.hierarchy_version =>
                        {
                            current
                        }
                        _ => self.folders().await?,
                    };
                }
                412 => return Err(Error::VersionConflict),
                400 if error_code(&answer.body).is_some_and(|code| NO_OP_CODES.contains(&code)) => {
                    return Ok((self.folders().await?, None, planned_from));
                }
                _ => return Err(api_error(&answer)),
            }
        }
        Err(Error::VersionConflict)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_folders_in_server_order() {
        let body = json!({
            "folderHierarchyVersion": 5,
            "conversationFolderOrder": ["b", "a", "r"],
            "conversationFolders": [
                {"id": "a", "name": "A", "folderType": "UserCreated", "conversationFolderItems": [{"conversationId": "c1"}, {"conversationId": "c2"}]},
                {"id": "r", "folderType": "RecentChats", "conversationFolderItems": []},
                {"id": "b", "name": "Pins", "folderType": "Favorites", "conversationFolderItems": []},
                {"id": "x", "folderType": "UserCreated", "isDeleted": true}
            ]
        });
        let parsed = parse_folders(&body).unwrap();
        let ids: Vec<&str> = parsed
            .folders
            .iter()
            .map(|folder| folder.id.as_str())
            .collect();
        assert_eq!(ids, ["b", "a", "r"]);
        assert_eq!(parsed.folders[1].conversation_ids, ["c1", "c2"]);
        assert_eq!(parsed.folders[0].kind, FolderKind::Favorites);
    }

    #[test]
    fn falls_back_to_parsed_ids_without_folder_order() {
        let body = json!({
            "folderHierarchyVersion": 5,
            "conversationFolders": [
                {"id": "a", "name": "A", "folderType": "UserCreated", "conversationFolderItems": []},
                {"id": "r", "folderType": "RecentChats", "conversationFolderItems": []}
            ]
        });
        let parsed = parse_folders(&body).unwrap();
        assert_eq!(parsed.order, ["a", "r"]);
    }

    #[test]
    fn keeps_system_folders_with_id_order_and_expanded_state() {
        let body = json!({
            "folderHierarchyVersion": 5,
            "conversationFolderOrder": ["m", "f", "r", "u"],
            "conversationFolders": [
                {"id": "r", "folderType": "RecentChats", "isExpanded": true, "conversationFolderItems": []},
                {"id": "u", "folderType": "MutedChats", "isExpanded": false, "conversationFolderItems": []},
                {"id": "m", "folderType": "MeetingChats", "conversationFolderItems": []},
                {"id": "f", "name": "Pins", "folderType": "Favorites", "conversationFolderItems": []},
                {"id": "q", "folderType": "QuickViews", "conversationFolderItems": []}
            ]
        });
        let parsed = parse_folders(&body).unwrap();
        let summary: Vec<(&str, FolderKind, bool)> = parsed
            .folders
            .iter()
            .map(|folder| (folder.id.as_str(), folder.kind, folder.expanded))
            .collect();
        assert_eq!(
            summary,
            [
                ("m", FolderKind::Meeting, true),
                ("f", FolderKind::Favorites, true),
                ("r", FolderKind::Recent, true),
                ("u", FolderKind::Muted, false),
            ]
        );
    }

    #[test]
    fn reads_the_sort_and_view_of_each_folder() {
        let body = json!({
            "folderHierarchyVersion": 5,
            "conversationFolders": [
                {"id": "f", "folderType": "Favorites", "sortType": "MostRecent", "viewType": "All", "conversationFolderItems": []},
                {"id": "a", "name": "A", "folderType": "UserCreated", "sortType": "UserDefinedCustomOrder", "viewType": "UnreadOnly", "conversationFolderItems": []},
                {"id": "r", "folderType": "RecentChats", "conversationFolderItems": []}
            ]
        });
        let parsed = parse_folders(&body).unwrap();
        let sorts: Vec<Option<&str>> = parsed
            .folders
            .iter()
            .map(|folder| folder.sort_type.as_deref())
            .collect();
        assert_eq!(
            sorts,
            [Some("MostRecent"), Some("UserDefinedCustomOrder"), None]
        );
        let unread_only: Vec<bool> = parsed.folders.iter().map(|it| it.unread_only).collect();
        assert_eq!(unread_only, [false, true, false]);
    }

    #[test]
    fn reorder_swaps_with_an_adjacent_target_in_both_directions() {
        let order: Vec<String> = ["q", "a", "f", "r", "m"].map(String::from).to_vec();
        assert_eq!(
            reordered(&order, "f", "a").unwrap(),
            ["q", "f", "a", "r", "m"]
        );
        assert_eq!(
            reordered(&order, "f", "r").unwrap(),
            ["q", "a", "r", "f", "m"]
        );
        assert!(matches!(
            reordered(&order, "f", "x"),
            Err(Error::UnknownFolder(_))
        ));
    }

    fn state(folders: &[(&str, FolderKind, &[&str])]) -> Folders {
        Folders {
            hierarchy_version: 1,
            folders: folders
                .iter()
                .map(|(id, kind, ids)| Folder {
                    id: (*id).to_owned(),
                    name: (*id).to_owned(),
                    kind: *kind,
                    expanded: true,
                    sort_type: None,
                    unread_only: false,
                    conversation_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
                    emoji: None,
                })
                .collect(),
            order: Vec::new(),
        }
    }

    #[test]
    fn placing_inside_the_same_folder_sends_the_full_new_order() {
        let folders = state(&[("fav", FolderKind::Favorites, &["a", "b", "c", "d"])]);
        assert_eq!(
            place_actions(&folders, "a", "fav", Some(2)).unwrap(),
            [
                json!({"action": "ReorderItems", "folderId": "fav", "newItemsOrder": ["b", "c", "a", "d"]})
            ]
        );
        assert_eq!(
            place_actions(&folders, "d", "fav", Some(1)).unwrap(),
            [
                json!({"action": "ReorderItems", "folderId": "fav", "newItemsOrder": ["a", "d", "b", "c"]})
            ]
        );
        assert!(
            place_actions(&folders, "b", "fav", Some(1))
                .unwrap()
                .is_empty()
        );
        assert!(
            place_actions(&folders, "b", "fav", None)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn moving_out_of_favorites_adds_at_the_index_then_removes_like_teams() {
        let folders = state(&[
            ("fav", FolderKind::Favorites, &["a"]),
            ("work", FolderKind::UserCreated, &["b", "c"]),
        ]);
        assert_eq!(
            place_actions(&folders, "a", "work", Some(1)).unwrap(),
            [
                json!({"action": "AddItem", "folderId": "work", "itemId": "a", "itemIndex": 1}),
                json!({"action": "RemoveItem", "folderId": "fav", "itemId": "a"}),
            ]
        );
        assert_eq!(
            place_actions(&folders, "b", "fav", None).unwrap(),
            [
                json!({"action": "AddItem", "folderId": "fav", "itemId": "b"}),
                json!({"action": "RemoveItem", "folderId": "work", "itemId": "b"}),
            ]
        );
    }

    #[test]
    fn write_body_puts_the_lock_before_the_fields() {
        let write = FolderWrite::reread(Method::Put, Some("a"), json!({"folderName": "B"}));
        assert_eq!(
            write.body(3),
            json!({
                "folderHierarchyVersion": 3,
                "supportsAdditionalSystemGeneratedFolders": true,
                "supportsSliceItems": true,
                "folderName": "B",
            })
        );
    }

    #[test]
    fn expanded_body_carries_only_the_flag_and_the_lock() {
        assert_eq!(
            expanded_body(7, false),
            json!({
                "folderHierarchyVersion": 7,
                "supportsAdditionalSystemGeneratedFolders": true,
                "supportsSliceItems": true,
                "isExpanded": false,
            })
        );
    }

    #[test]
    fn folder_icons_read_emoji_metadata_and_ignore_empty_values() {
        let body = json!({
            "folderHierarchyVersion": 2,
            "conversationFolders": [
                {"id": "a", "name": "Work", "folderType": "UserCreated", "emojiMetadataId": "rocket", "conversationFolderItems": []},
                {"id": "b", "name": "Cleared", "folderType": "UserCreated", "emojiMetadataId": "", "conversationFolderItems": []},
                {"id": "c", "name": "Plain", "folderType": "UserCreated", "conversationFolderItems": []},
                {"id": "f", "name": "Favorites", "folderType": "Favorites", "emojiMetadataId": "star", "conversationFolderItems": []}
            ]
        });
        let parsed = parse_folders(&body).unwrap();
        assert_eq!(parsed.folders[0].emoji.as_deref(), Some("rocket"));
        assert_eq!(parsed.folders[1].emoji, None);
        assert_eq!(parsed.folders[2].emoji, None);
        assert_eq!(parsed.folders[3].emoji, None);
    }

    #[test]
    fn non_string_or_empty_icons_are_ignored() {
        let body = json!({
            "folderHierarchyVersion": 2,
            "conversationFolders": [
                {"id": "a", "name": "Work", "folderType": "UserCreated", "emojiMetadataId": 42, "conversationFolderItems": []},
                {"id": "b", "name": "Empty", "folderType": "UserCreated", "emojiMetadataId": "   ", "conversationFolderItems": []}
            ]
        });
        let parsed = parse_folders(&body).unwrap();
        assert_eq!(parsed.folders[0].emoji, None);
        assert_eq!(parsed.folders[1].emoji.as_deref(), Some("   "));
    }

    #[test]
    fn create_and_rename_send_the_icon_and_an_empty_value_clears_it() {
        assert_eq!(
            folder_create_fields("Work", Some("rocket")),
            json!({"folderName": "Work", "emojiMetadataId": "rocket", "actions": [{"action": "AddFolder"}]})
        );
        assert_eq!(
            folder_create_fields("Work", None),
            json!({"folderName": "Work", "emojiMetadataId": "", "actions": [{"action": "AddFolder"}]})
        );
        assert_eq!(
            folder_rename_fields("Work", Some("rocket")),
            json!({"folderName": "Work", "emojiMetadataId": "rocket"})
        );
        assert_eq!(
            folder_rename_fields("Work", Some("")),
            json!({"folderName": "Work", "emojiMetadataId": ""})
        );
    }
}
