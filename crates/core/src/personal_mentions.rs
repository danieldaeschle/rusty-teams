//! Mentions of a personal account, which has no sync engine: people come from the stored chat and
//! go out in the chat service's form with `8:live:` ids.

use std::collections::HashSet;

use graph::MentionTarget;
use serde_json::Value;
use store::{Store, is_bot_id};

use crate::engine::META_USER_ID;
use crate::error::{Error, Result};
use crate::mentions::{MentionInput, apply_mentions, ensure_allowed_in_chat};
use crate::people::{
    MentionCandidate, PersonCandidate, PersonSource, everyone_entry, is_unnamed, normalized, ranked,
};
use crate::teams_quote::{chatsvc_mention_html, mention_entries};

/// The members of a stored chat for the `@` list, best match first, with Everyone last in a group.
pub fn stored_mention_candidates(
    store: &Store,
    conversation_id: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<MentionCandidate>> {
    let Some(chat) = store.chat(conversation_id)? else {
        return Ok(Vec::new());
    };
    let my_user_id = store.meta(META_USER_ID)?.unwrap_or_default();
    let mut seen = HashSet::from([my_user_id]);
    let members: Vec<(String, String)> = chat
        .members
        .into_iter()
        .filter_map(|member| Some((member.user_id?, member.display_name)))
        .filter(|(user_id, _)| !is_bot_id(user_id) && seen.insert(user_id.clone()))
        .collect();
    let unnamed: Vec<String> = members
        .iter()
        .filter(|(_, name)| is_unnamed(name))
        .map(|(user_id, _)| user_id.clone())
        .collect();
    let names = store.display_names(&unnamed)?;
    let people = members.into_iter().filter_map(|(user_id, name)| {
        let display_name = if is_unnamed(&name) {
            names.get(&user_id)?.clone()
        } else {
            name
        };
        Some(MentionCandidate::Person(PersonCandidate {
            user_id,
            display_name,
            mail: None,
            job_title: None,
            source: PersonSource::Member,
        }))
    });
    let everyone = everyone_entry(store, conversation_id)?;
    let mut candidates = ranked(people, &normalized(query));
    candidates.truncate(limit.saturating_sub(usize::from(everyone.is_some())));
    candidates.extend(everyone);
    Ok(candidates)
}

/// The html with its mentions as Teams' spans, and the JSON text of the `mentions` property.
pub fn personal_mentions(html: &str, inputs: &[MentionInput]) -> Result<(String, String)> {
    ensure_allowed_in_chat(inputs)?;
    let (html, mut mentions) = apply_mentions(html, inputs);
    for mention in &mut mentions {
        if let MentionTarget::User { user_id } | MentionTarget::Contact { user_id } =
            &mut mention.target
        {
            *user_id = chatsvc::personal::mri_for_user_id(user_id);
        }
    }
    let entries = mention_entries(&mentions).ok_or(Error::Unsupported(
        "a channel, team or tag mention in a chat",
    ))?;
    Ok((
        chatsvc_mention_html(&html, &mentions),
        Value::Array(entries).to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use store::{ChatRecord, MemberRecord, MessageRecord};

    use super::*;

    const CHAT: &str = "19:family@thread.v2";

    fn store_with(kind: &str) -> Store {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(META_USER_ID, "me").unwrap();
        let member = |user_id: &str, name: &str| MemberRecord {
            user_id: Some(user_id.into()),
            display_name: name.into(),
            ..Default::default()
        };
        store
            .upsert_chats(&[ChatRecord {
                id: CHAT.into(),
                kind: kind.into(),
                members: vec![
                    member("me", "Me Myself"),
                    member("ada", "Ada Sample"),
                    member("bo", store::UNKNOWN_USER_NAME),
                    member("ghost", store::UNKNOWN_USER_NAME),
                ],
                ..Default::default()
            }])
            .unwrap();
        store
            .upsert_messages(&[MessageRecord {
                conversation_id: CHAT.into(),
                message_id: "1".into(),
                sender_id: Some("bo".into()),
                sender_name: Some("Bo Example".into()),
                ..Default::default()
            }])
            .unwrap();
        store
    }

    fn names(store: &Store, query: &str, limit: usize) -> Vec<String> {
        stored_mention_candidates(store, CHAT, query, limit)
            .unwrap()
            .iter()
            .map(|candidate| candidate.display_name().to_owned())
            .collect()
    }

    #[test]
    fn a_personal_chat_offers_its_members_by_name() {
        let group = store_with("group");
        assert_eq!(
            names(&group, "", 8),
            ["Ada Sample", "Bo Example", "Everyone"]
        );
        assert_eq!(names(&group, "exa", 8), ["Bo Example", "Everyone"]);
        assert_eq!(names(&group, "", 2), ["Ada Sample", "Everyone"]);
        assert_eq!(names(&store_with("oneOnOne"), "@ad", 8), ["Ada Sample"]);
        assert!(
            stored_mention_candidates(&group, "19:other", "", 8)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_personal_mention_names_the_live_account() {
        let inputs = [MentionInput::user("ada-live", "Ada Sample")];
        let (html, entries) = personal_mentions("<p>hi @Ada Sample</p>", &inputs).unwrap();
        assert_eq!(
            html,
            "<p>hi <span itemscope=\"\" itemtype=\"http://schema.skype.com/Mention\" itemid=\"0\">Ada Sample</span></p>"
        );
        assert_eq!(
            serde_json::from_str::<Value>(&entries).unwrap(),
            json!([{
                "@type": "http://schema.skype.com/Mention",
                "itemid": "0",
                "mri": "8:live:ada-live",
                "mentionType": "person",
                "displayName": "Ada Sample",
            }])
        );
        assert_eq!(
            personal_mentions("<p>hi</p>", &[]).unwrap(),
            ("<p>hi</p>".to_owned(), "[]".to_owned())
        );
    }
}
