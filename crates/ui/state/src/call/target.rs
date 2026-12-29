use calling::meeting::LiveMeeting;
use store::{ChatRecord, is_bot_id};
use teams_core::is_notes_chat;

use crate::data::{Person, is_one_on_one, others};

const ORGID_PREFIX: &str = "8:orgid:";
const GROUP_KIND: &str = "group";

pub struct CallPlan {
    pub title: String,
    pub callees: Vec<(String, String)>,
}

pub fn plan_for_chat(chat: &ChatRecord, me: Option<&Person>) -> Option<CallPlan> {
    if is_notes_chat(&chat.id)
        || (!is_one_on_one(chat) && !chat.kind.eq_ignore_ascii_case(GROUP_KIND))
    {
        return None;
    }
    let fallback_title =
        Some(chat.title.trim()).filter(|title| !title.is_empty() && *title != "Unknown User");
    let callees: Vec<(String, String)> = others(chat, me)
        .into_iter()
        .filter(|(user_id, _)| !user_id.as_deref().is_some_and(is_bot_id))
        .filter_map(|(user_id, name)| {
            let id = user_id?;
            let mri = if id.starts_with("8:") {
                id
            } else if id.starts_with("live:") {
                format!("8:{id}")
            } else if id.starts_with(".cid.")
                || (chat.id.starts_with("19:uni01_")
                    && !id.contains(':')
                    && uuid::Uuid::try_parse(&id).is_err())
            {
                chatsvc::personal::mri_for_user_id(&id)
            } else {
                format!("{ORGID_PREFIX}{id}")
            };
            let display = if is_one_on_one(chat)
                && (name.trim().is_empty() || name.trim() == "Unknown User")
                && let Some(title) = fallback_title
            {
                title.to_owned()
            } else {
                name
            };
            Some((mri, display))
        })
        .collect();
    let title = match callees.as_slice() {
        [] => return None,
        [(_, name)] if is_one_on_one(chat) => name.clone(),
        _ => crate::app_state::chat_title(chat),
    };
    Some(CallPlan { title, callees })
}

/// Whether the chat has a room of its own that Meet now opens. It invites nobody, so a group
/// without anyone else to call has one too.
pub fn has_group_room(chat: &ChatRecord) -> bool {
    chat.kind.eq_ignore_ascii_case(GROUP_KIND) && !is_notes_chat(&chat.id)
}

/// Teams' `maxRosterSizeInGroupChatChatServiceLimit`: a bigger group has only Meet now, which
/// rings nobody.
pub const MAX_RINGING_GROUP: usize = 20;

pub fn too_big_to_ring(chat: &ChatRecord) -> bool {
    has_group_room(chat) && chat.members.len() > MAX_RINGING_GROUP
}

pub fn too_big_to_ring_text() -> String {
    app_base::ui_locale::tr_with(
        "calls.chrome.group_too_big",
        &[("count", &MAX_RINGING_GROUP.to_string())],
    )
}

/// Teams asks before it rings a group of three or more.
pub fn asks_before_ringing(chat: &ChatRecord) -> bool {
    has_group_room(chat) && !too_big_to_ring(chat) && chat.members.len() > 2
}

/// Teams starts the Echo test call from the Echo chat's call buttons.
pub fn is_echo_chat(chat: &ChatRecord) -> bool {
    let echo_id = calling::signaling::ECHO_BOT_MRI;
    let bare_id = echo_id.trim_start_matches("28:");
    is_one_on_one(chat)
        && (chat.id.contains(bare_id)
            || chat
                .members
                .iter()
                .filter_map(|member| member.user_id.as_deref())
                .any(|user_id| user_id == echo_id || user_id == bare_id))
}

pub fn is_organizer(meeting: &LiveMeeting, me: Option<&Person>) -> bool {
    me.is_some_and(|me| organized_by(meeting, &me.user_id))
}

/// Whether `organizer_id` organizes the running meeting. A meeting without a known organizer
/// belongs to nobody.
pub fn organized_by(meeting: &LiveMeeting, organizer_id: &str) -> bool {
    meeting.organizer_id.as_deref().is_some_and(|organizer| {
        !organizer.is_empty() && organizer.eq_ignore_ascii_case(organizer_id)
    })
}

#[cfg(test)]
mod tests {
    use store::MemberRecord;

    use super::*;

    fn chat(kind: &str, title: &str, members: &[(Option<&str>, &str)]) -> ChatRecord {
        ChatRecord {
            id: "19:chat".into(),
            kind: kind.into(),
            title: title.into(),
            members: members
                .iter()
                .map(|(user_id, name)| MemberRecord {
                    user_id: user_id.map(str::to_owned),
                    display_name: (*name).to_owned(),
                })
                .collect(),
            ..Default::default()
        }
    }

    fn me() -> Person {
        Person {
            user_id: "me-id".into(),
            display_name: "Me".into(),
        }
    }

    #[test]
    fn a_one_on_one_chat_calls_the_other_person_by_name() {
        let chat = chat(
            "oneOnOne",
            "",
            &[(Some("me-id"), "Me"), (Some("bea-id"), "Bea")],
        );
        let plan = plan_for_chat(&chat, Some(&me())).unwrap();
        assert_eq!(plan.title, "Bea");
        assert_eq!(
            plan.callees,
            vec![("8:orgid:bea-id".to_owned(), "Bea".to_owned())]
        );
    }

    #[test]
    fn a_group_chat_calls_everybody_else_under_the_chat_title() {
        let chat = chat(
            "group",
            "Retro team",
            &[
                (Some("me-id"), "Me"),
                (Some("bea-id"), "Bea"),
                (Some("cy-id"), "Cy"),
            ],
        );
        let plan = plan_for_chat(&chat, Some(&me())).unwrap();
        assert_eq!(plan.title, "Retro team");
        assert_eq!(plan.callees.len(), 2);
    }

    #[test]
    fn meeting_chats_and_chats_without_callable_members_have_no_call_button() {
        let meeting = chat("meeting", "Standup", &[(Some("bea-id"), "Bea")]);
        assert!(plan_for_chat(&meeting, Some(&me())).is_none());
        let alone = chat("oneOnOne", "Notes", &[(Some("me-id"), "Me")]);
        assert!(plan_for_chat(&alone, Some(&me())).is_none());
        let unknown_ids = chat("group", "Guests", &[(None, "Guest")]);
        assert!(plan_for_chat(&unknown_ids, Some(&me())).is_none());
        assert!(!has_group_room(&meeting) && !has_group_room(&alone));
        assert!(has_group_room(&unknown_ids));
    }

    #[test]
    fn the_notes_chat_has_no_call_button() {
        let mut notes = chat("oneOnOne", "Me (You)", &[(Some("me-id"), "Me")]);
        notes.id = teams_core::NOTES_CHAT_ID.into();
        assert!(plan_for_chat(&notes, Some(&me())).is_none());
    }

    #[test]
    fn the_echo_chat_is_recognised_by_its_id_or_its_bot_member() {
        let mut echo = chat(
            "oneOnOne",
            "Echo",
            &[
                (Some("me-id"), "Me"),
                (Some(calling::signaling::ECHO_BOT_MRI), "Echo"),
            ],
        );
        assert!(is_echo_chat(&echo));
        echo.members.truncate(1);
        assert!(!is_echo_chat(&echo));
        echo.id = "19:me-id_cf28171e-fcfd-47e4-a1d6-79460b0b3ca0@unq.gbl.spaces".into();
        assert!(is_echo_chat(&echo));
        let other = chat(
            "oneOnOne",
            "",
            &[(Some("me-id"), "Me"), (Some("bea-id"), "Bea")],
        );
        assert!(!is_echo_chat(&other));
    }

    #[test]
    fn the_organizer_may_end_the_meeting() {
        let meeting = LiveMeeting {
            subject: None,
            started_at: None,
            attendance: Default::default(),
            thread_id: "t".into(),
            message_id: None,
            conversation_url: None,
            expiration: None,
            organizer_id: Some("ME-ID".into()),
            tenant_id: None,
            meeting_code: None,
            passcode: None,
        };
        assert!(is_organizer(&meeting, Some(&me())));
        let other = LiveMeeting {
            organizer_id: Some("someone".into()),
            ..meeting.clone()
        };
        assert!(!is_organizer(&other, Some(&me())));
        assert!(!is_organizer(&meeting, None));
    }
}
