use std::collections::HashMap;

use chatsvc::BotProfile;
use chrono::Utc;
use graph::{Chat, Photo};
use store::{AvatarRecord, BOT_MRI_PREFIX, ChatRecord, MemberRecord, UNKNOWN_USER_NAME};

use crate::engine::SyncEngine;
use crate::error::{Error, Result};
use crate::mapping::chat_record;
use crate::remote::Remote;

const ALONE_TITLE: &str = "(only you)";

/// Bots Graph leaves out of 1:1 chat members, such as the Echo test call bot, by the id in the chat id.
#[derive(Default)]
pub(crate) struct BotPartners {
    known: HashMap<String, Option<BotProfile>>,
}

impl BotPartners {
    pub(crate) fn unknown_ids(&self, chats: &[Chat], my_user_id: &str) -> Vec<String> {
        let mut unknown: Vec<String> = chats
            .iter()
            .flat_map(|chat| {
                chat.memberless_partner_id(my_user_id)
                    .into_iter()
                    .chain(
                        chat.bots
                            .iter()
                            .filter_map(|bot| bot.user_id.as_deref())
                            .filter_map(|id| id.strip_prefix(BOT_MRI_PREFIX)),
                    )
                    // A bot can also arrive among the Graph members; the
                    // record mapping splits it out beside the people.
                    .chain(
                        (!chat.chat_type.eq_ignore_ascii_case("oneOnOne"))
                            .then(|| {
                                chat.members
                                    .iter()
                                    .filter_map(|member| member.user_id.as_deref())
                                    .filter_map(|id| id.strip_prefix(BOT_MRI_PREFIX))
                            })
                            .into_iter()
                            .flatten(),
                    )
            })
            .filter(|bot_id| !self.known.contains_key(*bot_id))
            .map(str::to_owned)
            .collect();
        unknown.sort();
        unknown.dedup();
        unknown
    }

    pub(crate) fn remember(&mut self, asked: &[String], profiles: Vec<BotProfile>) {
        for bot_id in asked {
            self.known.entry(bot_id.clone()).or_insert(None);
        }
        for profile in profiles {
            self.known.insert(profile.bot_id.clone(), Some(profile));
        }
    }

    pub(crate) fn profile(&self, bot_id: &str) -> Option<&BotProfile> {
        self.known.get(bot_id)?.as_ref()
    }

    pub(crate) fn chat_record(&self, chat: &Chat, my_user_id: &str) -> ChatRecord {
        let mut record = chat_record(chat, my_user_id);
        // Group-chat bots arrive without a name on the roster; the profile
        // lookup gives them their real one.
        for bot in &mut record.bots {
            let profile = bot
                .user_id
                .as_deref()
                .and_then(|id| id.strip_prefix(BOT_MRI_PREFIX))
                .and_then(|bot_id| self.profile(bot_id));
            if let Some(profile) = profile {
                bot.display_name = profile.display_name.clone();
            }
        }
        let partner = chat
            .memberless_partner_id(my_user_id)
            .and_then(|partner_id| self.profile(partner_id));
        if let Some(profile) = partner {
            record.title = profile.display_name.clone();
            record.member_summary = profile.display_name.clone();
            let bot_id = format!("{BOT_MRI_PREFIX}{}", profile.bot_id);
            match record
                .members
                .iter_mut()
                .find(|member| member.user_id.as_deref() == Some(bot_id.as_str()))
            {
                // The roster already listed the bot, without its name.
                Some(member) => member.display_name = profile.display_name.clone(),
                None => record.members.push(MemberRecord {
                    user_id: Some(bot_id),
                    display_name: profile.display_name.clone(),
                }),
            }
        }
        record
    }
}

/// Graph either drops a departed person from a 1:1 chat or keeps them without a name.
fn departed_partner_id<'a>(chat: &'a Chat, my_user_id: &str) -> Option<&'a str> {
    if let Some(partner_id) = chat.memberless_partner_id(my_user_id) {
        return Some(partner_id);
    }
    if !chat.chat_type.eq_ignore_ascii_case("oneOnOne") {
        return None;
    }
    let partner = chat
        .members
        .iter()
        .find(|member| member.user_id.as_deref() != Some(my_user_id))?;
    (partner.name() == UNKNOWN_USER_NAME).then_some(partner.user_id.as_deref()?)
}

impl<R: Remote> SyncEngine<R> {
    pub(crate) async fn resolve_bot_partners(&self, chats: &[Chat], my_user_id: &str) {
        let unknown = self.bot_partners().unknown_ids(chats, my_user_id);
        self.fetch_bot_profiles(&unknown).await;
    }

    async fn fetch_bot_profiles(&self, bot_ids: &[String]) {
        if bot_ids.is_empty() {
            return;
        }
        match self.remote.bot_profiles(bot_ids).await {
            Ok(profiles) => self.bot_partners().remember(bot_ids, profiles),
            Err(Error::Unsupported(_)) => self.bot_partners().remember(bot_ids, Vec::new()),
            Err(error) => self.report(format!("cannot look up bot chats: {error}")),
        }
    }

    pub(crate) fn bot_partners(&self) -> std::sync::MutexGuard<'_, BotPartners> {
        self.bot_partners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn partner_chat_record(&self, chat: &Chat, my_user_id: &str) -> ChatRecord {
        let mut record = self.bot_partners().chat_record(chat, my_user_id);
        self.name_departed_partners(
            std::slice::from_ref(chat),
            std::slice::from_mut(&mut record),
            my_user_id,
        );
        self.keep_confirmed_reads(std::slice::from_mut(&mut record));
        record
    }

    /// Graph drops a departed person from the members; Teams keeps their name from the chat history.
    pub(crate) fn name_departed_partners(
        &self,
        chats: &[Chat],
        records: &mut [ChatRecord],
        my_user_id: &str,
    ) {
        let partner_ids: HashMap<&str, &str> = chats
            .iter()
            .filter_map(|chat| Some((chat.id.as_str(), departed_partner_id(chat, my_user_id)?)))
            .collect();
        let departed: Vec<(usize, String)> = records
            .iter()
            .enumerate()
            .filter(|(_, record)| record.title == ALONE_TITLE || record.title == UNKNOWN_USER_NAME)
            .filter_map(|(index, record)| {
                Some((index, (*partner_ids.get(record.id.as_str())?).to_owned()))
            })
            .collect();
        if departed.is_empty() {
            return;
        }
        let partner_ids: Vec<String> = departed
            .iter()
            .map(|(_, partner_id)| partner_id.clone())
            .collect();
        let names = match self.store.display_names(&partner_ids) {
            Ok(names) => names,
            Err(error) => {
                self.report(format!("cannot name departed chat partners: {error}"));
                return;
            }
        };
        for (index, partner_id) in departed {
            let name = names
                .get(&partner_id)
                .map_or(UNKNOWN_USER_NAME, String::as_str)
                .to_owned();
            records[index].member_summary = name.clone();
            records[index].title = name;
        }
    }

    pub(crate) async fn fetch_bot_icons(&self, bot_mris: &[String]) -> Result<Vec<String>> {
        let bot_ids: Vec<String> = bot_mris
            .iter()
            .filter_map(|mri| mri.strip_prefix(BOT_MRI_PREFIX))
            .map(str::to_owned)
            .collect();
        let missing: Vec<String> = {
            let partners = self.bot_partners();
            bot_ids
                .iter()
                .filter(|bot_id| !partners.known.contains_key(*bot_id))
                .cloned()
                .collect()
        };
        self.fetch_bot_profiles(&missing).await;
        let mut changed = Vec::new();
        for bot_id in bot_ids {
            let image_url = {
                let partners = self.bot_partners();
                if !partners.known.contains_key(&bot_id) {
                    continue;
                }
                partners
                    .profile(&bot_id)
                    .and_then(|profile| profile.image_url.clone())
            };
            let photo = match image_url {
                Some(url) => match self.bot_icon(&url).await {
                    Ok(photo) => Some(photo),
                    Err(error) => {
                        self.report(format!("cannot load a bot icon: {error}"));
                        continue;
                    }
                },
                None => None,
            };
            let user_id = format!("{BOT_MRI_PREFIX}{bot_id}");
            let previous = self.store.avatar(&user_id)?;
            let next_bytes = photo.as_ref().map(|photo| photo.bytes.as_slice());
            if previous.as_ref().and_then(|record| record.bytes.as_deref()) != next_bytes {
                changed.push(user_id.clone());
            }
            self.store.upsert_avatar(&AvatarRecord {
                user_id,
                content_type: photo
                    .as_ref()
                    .map(|photo| photo.content_type.clone())
                    .unwrap_or_default(),
                bytes: photo.map(|photo| photo.bytes),
                fetched_at: Utc::now(),
            })?;
        }
        Ok(changed)
    }

    /// An organization's own app keeps its icon on the chat service, which answers 401 without the account.
    async fn bot_icon(&self, url: &str) -> Result<Photo> {
        if chatsvc::is_ams_object_url(url) {
            self.remote.hosted_content(url).await
        } else {
            self.remote.external_image(url).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn echo_chat() -> Chat {
        serde_json::from_value(serde_json::json!({
            "id": "19:user-me_bot-echo@unq.gbl.spaces",
            "chatType": "oneOnOne",
            "members": [{"userId": "user-me", "displayName": "Test Me"}],
        }))
        .unwrap()
    }

    fn echo_profile() -> BotProfile {
        BotProfile {
            bot_id: "bot-echo".into(),
            display_name: "Echo".into(),
            image_url: None,
        }
    }

    #[test]
    fn a_resolved_bot_names_the_chat_and_joins_its_members() {
        let mut partners = BotPartners::default();
        let chats = [echo_chat()];
        assert_eq!(partners.unknown_ids(&chats, "user-me"), ["bot-echo"]);
        partners.remember(&["bot-echo".to_owned()], vec![echo_profile()]);
        assert!(partners.unknown_ids(&chats, "user-me").is_empty());
        let record = partners.chat_record(&chats[0], "user-me");
        assert_eq!(record.title, "Echo");
        assert_eq!(record.member_summary, "Echo");
        let bot = record.members.last().unwrap();
        assert_eq!(bot.user_id.as_deref(), Some("28:bot-echo"));
        assert!(bot.is_bot());
    }

    #[test]
    fn a_group_bot_gets_its_profile_name_beside_the_people() {
        let chat: Chat = serde_json::from_value(serde_json::json!({
            "id": "19:group@thread.v2",
            "chatType": "group",
            "topic": "Plan",
            "members": [
                {"userId": "user-me", "displayName": "Test Me"},
                {"userId": "ann", "displayName": "Ann"},
            ],
            "bots": [{"userId": "28:bot-helper"}],
        }))
        .unwrap();
        let mut partners = BotPartners::default();
        assert_eq!(
            partners.unknown_ids(&[chat.clone()], "user-me"),
            ["bot-helper"]
        );
        partners.remember(
            &["bot-helper".to_owned()],
            vec![BotProfile {
                bot_id: "bot-helper".into(),
                display_name: "Helper".into(),
                image_url: None,
            }],
        );
        let record = partners.chat_record(&chat, "user-me");
        assert_eq!(record.title, "Plan");
        assert_eq!(record.member_summary, "Ann");
        assert_eq!(record.members.len(), 2);
        assert_eq!(record.bots.len(), 1);
        assert_eq!(record.bots[0].display_name, "Helper");
        assert!(record.bots[0].is_bot());
    }

    #[test]
    fn a_group_bot_among_the_members_gets_its_profile_name() {
        let chat: Chat = serde_json::from_value(serde_json::json!({
            "id": "19:group@thread.v2",
            "chatType": "group",
            "topic": "Plan",
            "members": [
                {"userId": "user-me", "displayName": "Test Me"},
                {"userId": "28:bot-helper"},
            ],
        }))
        .unwrap();
        let mut partners = BotPartners::default();
        assert_eq!(
            partners.unknown_ids(&[chat.clone()], "user-me"),
            ["bot-helper"]
        );
        partners.remember(
            &["bot-helper".to_owned()],
            vec![BotProfile {
                bot_id: "bot-helper".into(),
                display_name: "Helper".into(),
                image_url: None,
            }],
        );
        let record = partners.chat_record(&chat, "user-me");
        assert_eq!(record.members.len(), 1);
        assert_eq!(record.bots.len(), 1);
        assert_eq!(record.bots[0].display_name, "Helper");
    }

    #[test]
    fn a_partner_that_is_no_bot_is_asked_once_and_keeps_the_graph_title() {
        let mut partners = BotPartners::default();
        let chats = [echo_chat()];
        partners.remember(&["bot-echo".to_owned()], Vec::new());
        assert!(partners.unknown_ids(&chats, "user-me").is_empty());
        let record = partners.chat_record(&chats[0], "user-me");
        assert_eq!(record.title, "(only you)");
        assert_eq!(record.members.len(), 1);
    }
}
