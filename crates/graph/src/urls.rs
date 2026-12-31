use chrono::{DateTime, SecondsFormat, Utc};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use session::GRAPH;

const ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

pub fn segment(value: &str) -> String {
    utf8_percent_encode(value, ENCODE).to_string()
}

pub fn me() -> String {
    format!("{GRAPH}/v1.0/me?$select=id,displayName,mail,userPrincipalName")
}

const PHOTO_SIZE: &str = "240x240";

pub fn user_photo(user_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/users/{}/photos/{PHOTO_SIZE}/$value",
        segment(user_id)
    )
}

pub fn user_photo_original(user_id: &str) -> String {
    format!("{GRAPH}/v1.0/users/{}/photo/$value", segment(user_id))
}

pub fn team_photo(team_id: &str) -> String {
    format!("{GRAPH}/v1.0/teams/{}/photo/$value", segment(team_id))
}

pub fn user_profile(user_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/users/{}?$select=id,displayName,jobTitle,department,companyName,\
         officeLocation,mail,userPrincipalName,businessPhones,mobilePhone",
        segment(user_id)
    )
}

pub fn user_mail(user_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/users/{}?$select=displayName,mail,userPrincipalName",
        segment(user_id)
    )
}

pub fn user_manager(user_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/users/{}/manager?$select=id,displayName,jobTitle,department,officeLocation",
        segment(user_id)
    )
}

pub fn user_direct_reports(user_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/users/{}/directReports?$select=id,displayName,jobTitle,department,officeLocation",
        segment(user_id)
    )
}

pub fn places_rooms() -> String {
    format!("{GRAPH}/v1.0/places/microsoft.graph.room?$top=100")
}

/// At most the first 100 rooms, without paging. Only the beta has it.
pub fn find_rooms() -> String {
    format!("{GRAPH}/beta/me/findRooms")
}

pub fn mailbox_settings() -> String {
    format!("{GRAPH}/v1.0/me/mailboxSettings")
}

pub fn master_categories() -> String {
    format!("{GRAPH}/v1.0/me/outlook/masterCategories")
}

pub fn own_licences() -> String {
    format!("{GRAPH}/v1.0/me/licenseDetails?$select=servicePlans")
}

pub fn get_schedule() -> String {
    format!("{GRAPH}/v1.0/me/calendar/getSchedule")
}

pub fn chat_message(chat_id: &str, message_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/chats/{}/messages/{}",
        segment(chat_id),
        segment(message_id)
    )
}

pub fn soft_delete(user_id: &str, chat_id: &str, message_id: &str) -> String {
    user_chat_message_action(user_id, chat_id, message_id, "softDelete")
}

pub fn undo_soft_delete(user_id: &str, chat_id: &str, message_id: &str) -> String {
    user_chat_message_action(user_id, chat_id, message_id, "undoSoftDelete")
}

fn user_chat_message_action(
    user_id: &str,
    chat_id: &str,
    message_id: &str,
    action: &str,
) -> String {
    format!(
        "{GRAPH}/v1.0/users/{}/chats/{}/messages/{}/{action}",
        segment(user_id),
        segment(chat_id),
        segment(message_id)
    )
}

pub const CHAT_FILES_FOLDER: &str = "Microsoft Teams Chat Files";

pub fn chat_files_upload_session(file_name: &str, number: usize) -> String {
    format!(
        "{}:/createUploadSession",
        chat_files_item(file_name, number)
    )
}

/// The first file of a name lies in the folder of the chat files, further ones in "1", "2" and
/// so on below it, so each keeps its name.
pub fn chat_files_item(file_name: &str, number: usize) -> String {
    let folder = segment(CHAT_FILES_FOLDER);
    let folder = match number {
        0 => folder,
        _ => format!("{folder}/{number}"),
    };
    format!(
        "{GRAPH}/v1.0/me/drive/root:/{folder}/{}",
        segment(file_name)
    )
}

pub fn folder_item(drive_id: &str, folder_id: &str, file_name: &str) -> String {
    format!(
        "{GRAPH}/v1.0/drives/{}/items/{}:/{}",
        segment(drive_id),
        segment(folder_id),
        segment(file_name)
    )
}

pub fn folder_upload_session(drive_id: &str, folder_id: &str, file_name: &str) -> String {
    format!(
        "{GRAPH}/v1.0/drives/{}/items/{}:/{}:/createUploadSession",
        segment(drive_id),
        segment(folder_id),
        segment(file_name)
    )
}

pub fn drive_item_upload_session(drive_id: &str, item_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/drives/{}/items/{}/createUploadSession",
        segment(drive_id),
        segment(item_id),
    )
}

pub fn channel_files_folder(team_id: &str, channel_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/teams/{}/channels/{}/filesFolder",
        segment(team_id),
        segment(channel_id)
    )
}

pub fn channel_members(team_id: &str, channel_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/teams/{}/channels/{}/members?$select=id&$top=999",
        segment(team_id),
        segment(channel_id)
    )
}

pub fn channel_member_list(team_id: &str, channel_id: &str) -> String {
    // Shared channels also admit people through other teams. Graph's
    // allMembers supports every channel type and supplies its own nextLink.
    format!(
        "{GRAPH}/v1.0/teams/{}/channels/{}/allMembers",
        segment(team_id),
        segment(channel_id)
    )
}

pub fn channel_tabs(team_id: &str, channel_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/teams/{}/channels/{}/tabs",
        segment(team_id),
        segment(channel_id)
    )
}

pub fn channel_tab(team_id: &str, channel_id: &str, tab_id: &str) -> String {
    format!("{}/{}", channel_tabs(team_id, channel_id), segment(tab_id))
}

pub fn catalog_app(app_id: &str) -> String {
    format!("{GRAPH}/v1.0/appCatalogs/teamsApps/{}", segment(app_id))
}

pub const CHILDREN_PAGE_SIZE: usize = 200;

pub fn folder_children(drive_id: &str, folder_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/drives/{}/items/{}/children?$top={CHILDREN_PAGE_SIZE}",
        segment(drive_id),
        segment(folder_id)
    )
}

pub fn folder_children_with_colors(drive_id: &str, folder_id: &str) -> String {
    format!(
        "{}&$expand=listItem($expand=fields($select=_ColorHex))",
        folder_children(drive_id, folder_id),
    )
}

pub fn folder_create(drive_id: &str, folder_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/drives/{}/items/{}/children",
        segment(drive_id),
        segment(folder_id)
    )
}

pub fn drive_item(drive_id: &str, item_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/drives/{}/items/{}",
        segment(drive_id),
        segment(item_id)
    )
}

pub fn drive_item_for_color(drive_id: &str, item_id: &str) -> String {
    format!(
        "{}?$select=id,name,eTag,folder,webUrl,parentReference,sharepointIds",
        drive_item(drive_id, item_id)
    )
}

pub fn drive_item_copy(drive_id: &str, item_id: &str) -> String {
    format!("{}/copy", drive_item(drive_id, item_id))
}

pub fn drive_item_versions(drive_id: &str, item_id: &str) -> String {
    format!("{}/versions", drive_item(drive_id, item_id))
}

pub fn drive_item_version(drive_id: &str, item_id: &str, version_id: &str) -> String {
    let versions = drive_item_versions(drive_id, item_id);
    format!("{versions}/{}", segment(version_id))
}

pub fn drive_item_version_restore(drive_id: &str, item_id: &str, version_id: &str) -> String {
    let version = drive_item_version(drive_id, item_id, version_id);
    format!("{version}/restoreVersion")
}

pub fn recent_drive_items(top: usize) -> String {
    format!("{GRAPH}/v1.0/me/drive/recent?$top={top}")
}

pub fn my_drive() -> String {
    format!("{GRAPH}/v1.0/me/drive?$select=id")
}

pub fn my_drive_address() -> String {
    format!("{GRAPH}/v1.0/me/drive?$select=webUrl")
}

pub fn site_drive(site_id: &str) -> String {
    format!("{GRAPH}/v1.0/sites/{}/drive?$select=id", segment(site_id))
}

pub fn shared_with_me() -> String {
    format!("{GRAPH}/v1.0/me/drive/sharedWithMe?$top=100")
}

pub fn site(site_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/sites/{}?$select=id,displayName,webUrl",
        segment(site_id)
    )
}

pub fn shared_drive_item(share_id: &str) -> String {
    format!("{GRAPH}/v1.0/shares/{}/driveItem", segment(share_id))
}

/// Graph converts Loop components of up to 2 MB, and redirects to the result.
pub fn shared_drive_item_as_html(share_id: &str) -> String {
    format!("{}/content?format=html", shared_drive_item(share_id))
}

/// What a sharing link lets people do.
pub fn share_permission(share_id: &str) -> String {
    format!("{GRAPH}/v1.0/shares/{}/permission", segment(share_id))
}

pub fn drive_item_invite(drive_id: &str, item_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/drives/{}/items/{}/invite",
        segment(drive_id),
        segment(item_id)
    )
}

pub fn drive_item_create_link(drive_id: &str, item_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/drives/{}/items/{}/createLink",
        segment(drive_id),
        segment(item_id)
    )
}

pub fn joined_teams() -> String {
    format!("{GRAPH}/v1.0/me/joinedTeams?$select=id,displayName")
}

pub fn team_visibility(team_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/teams/{}?$select=id,visibility",
        segment(team_id)
    )
}

pub fn team_tags(team_id: &str) -> String {
    // List teamworkTags supports $filter and $top, but not $select.
    format!("{GRAPH}/v1.0/teams/{}/tags", segment(team_id))
}

pub fn channels(team_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/teams/{}/channels?$select=id,displayName,membershipType",
        segment(team_id)
    )
}

/// The teams the user is in, and those that only host a shared channel the user is in.
pub fn associated_teams() -> String {
    format!("{GRAPH}/v1.0/me/teamwork/associatedTeams")
}

pub fn incoming_channels(team_id: &str) -> String {
    format!("{GRAPH}/v1.0/teams/{}/incomingChannels", segment(team_id))
}

pub fn channel(team_id: &str, channel_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/teams/{}/channels/{}",
        segment(team_id),
        segment(channel_id)
    )
}

pub fn channel_description(team_id: &str, channel_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/teams/{}/channels/{}?$select=description",
        segment(team_id),
        segment(channel_id)
    )
}

pub fn channel_messages(team_id: &str, channel_id: &str, top: usize) -> String {
    format!(
        "{GRAPH}/v1.0/teams/{}/channels/{}/messages?$top={top}&$expand=replies",
        segment(team_id),
        segment(channel_id)
    )
}

pub fn channel_post(team_id: &str, channel_id: &str) -> String {
    format!(
        "{GRAPH}/v1.0/teams/{}/channels/{}/messages",
        segment(team_id),
        segment(channel_id)
    )
}

pub fn channel_message(team_id: &str, channel_id: &str, message_id: &str) -> String {
    format!(
        "{}/{}",
        channel_post(team_id, channel_id),
        segment(message_id)
    )
}

pub fn channel_reply_post(team_id: &str, channel_id: &str, message_id: &str) -> String {
    format!(
        "{}/replies",
        channel_message(team_id, channel_id, message_id)
    )
}

pub fn channel_reply(team_id: &str, channel_id: &str, message_id: &str, reply_id: &str) -> String {
    format!(
        "{}/{}",
        channel_reply_post(team_id, channel_id, message_id),
        segment(reply_id)
    )
}

pub fn channel_replies(team_id: &str, channel_id: &str, message_id: &str, top: usize) -> String {
    format!(
        "{}?$top={top}",
        channel_reply_post(team_id, channel_id, message_id)
    )
}

pub fn channel_delta(
    team_id: &str,
    channel_id: &str,
    modified_after: Option<DateTime<Utc>>,
) -> String {
    let mut url = format!("{}/delta", channel_post(team_id, channel_id));
    if let Some(after) = modified_after {
        let stamp = after.to_rfc3339_opts(SecondsFormat::Millis, true);
        url.push_str(&format!(
            "?$filter=lastModifiedDateTime%20gt%20{}",
            segment(&stamp)
        ));
    }
    url
}

pub fn people_search(query: &str, top: usize, with_alias: bool) -> String {
    let term = query.replace('"', "");
    let fields: &[&str] = if with_alias {
        &["displayName", "mail", "mailNickname", "userPrincipalName"]
    } else {
        &["displayName", "mail"]
    };
    let clauses: Vec<String> = fields
        .iter()
        .map(|field| format!("\"{field}:{term}\""))
        .collect();
    let search = segment(&clauses.join(" OR "));
    format!(
        "{GRAPH}/v1.0/users?$search={search}&$select=id,displayName,mail,userPrincipalName,jobTitle,department&$top={top}"
    )
}

pub fn user_by_address(address: &str) -> String {
    let escaped = address.replace('\'', "''");
    let filter = segment(&format!(
        "mail eq '{escaped}' or userPrincipalName eq '{escaped}'"
    ));
    format!(
        "{GRAPH}/v1.0/users?$filter={filter}&$select=id,displayName,mail,userPrincipalName,jobTitle,department"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_tags_use_the_documented_collection_without_select() {
        assert_eq!(team_tags("t 1"), format!("{GRAPH}/v1.0/teams/t%201/tags"));
    }

    #[test]
    fn channel_members_ask_for_ids_only_in_large_pages() {
        assert_eq!(
            channel_members("t 1", "19:c@thread.tacv2"),
            format!(
                "{GRAPH}/v1.0/teams/t%201/channels/19%3Ac%40thread.tacv2/members?$select=id&$top=999"
            )
        );
    }

    #[test]
    fn photos_ask_for_the_240_rendition_then_the_original() {
        assert_eq!(
            user_photo("a b"),
            format!("{GRAPH}/v1.0/users/a%20b/photos/240x240/$value")
        );
        assert_eq!(
            user_photo_original("a b"),
            format!("{GRAPH}/v1.0/users/a%20b/photo/$value")
        );
    }

    #[test]
    fn chat_ids_are_path_encoded() {
        assert_eq!(segment("19:abc@thread.v2"), "19%3Aabc%40thread.v2");
    }

    #[test]
    fn a_chat_file_whose_name_is_taken_keeps_it_in_a_folder_of_its_own() {
        let folder =
            "https://graph.microsoft.com/v1.0/me/drive/root:/Microsoft%20Teams%20Chat%20Files";
        assert_eq!(chat_files_item("a b.txt", 0), format!("{folder}/a%20b.txt"));
        assert_eq!(
            chat_files_item("a b.txt", 2),
            format!("{folder}/2/a%20b.txt")
        );
        assert_eq!(
            chat_files_upload_session("a b.txt", 2),
            format!("{folder}/2/a%20b.txt:/createUploadSession")
        );
    }

    #[test]
    fn upload_session_urls_encode_the_file_name() {
        assert_eq!(
            chat_files_upload_session("Q3 plan (1).docx", 0),
            "https://graph.microsoft.com/v1.0/me/drive/root:/Microsoft%20Teams%20Chat%20Files/Q3%20plan%20%281%29.docx:/createUploadSession"
        );
        assert_eq!(
            folder_upload_session("b!d", "01F", "a.pdf"),
            "https://graph.microsoft.com/v1.0/drives/b%21d/items/01F:/a.pdf:/createUploadSession"
        );
        assert_eq!(
            drive_item_upload_session("b!d", "01F"),
            "https://graph.microsoft.com/v1.0/drives/b%21d/items/01F/createUploadSession"
        );
    }

    #[test]
    fn channel_messages_expand_replies() {
        let url = channel_messages("team-1", "19:chan@thread.tacv2", 20);
        assert!(url.contains("/teams/team-1/channels/19%3Achan%40thread.tacv2/messages?"));
        assert!(url.ends_with("$top=20&$expand=replies"));
    }
}
