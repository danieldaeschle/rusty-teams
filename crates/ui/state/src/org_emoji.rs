//! Adding and deleting the emoji that everybody in the organization can use.

use app_base::ui_locale::{tr, tr_with};
use chatsvc::ams::Ams;
use chatsvc::custom_emojis::{CustomEmojis, EmojiCreation, OrgEmoji};
use chrono::{DateTime, Local, Utc};
use gpui_kit::*;

use crate::app_state::AppState;

/// As many as Teams allows in an organization.
pub const MAX_ORG_EMOJI: usize = 5000;
const MAX_NAME: usize = 50;

#[derive(Debug, Clone, Default)]
pub(crate) struct EmojiOrigin {
    creator: Option<String>,
    created_at: Option<DateTime<Utc>>,
}

/// Why an emoji was not added.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmojiRefusal {
    NameTaken,
    Full,
    Failed,
}

impl EmojiRefusal {
    pub fn text(self) -> String {
        match self {
            EmojiRefusal::NameTaken => tr("custom_emoji.taken"),
            EmojiRefusal::Full => full_text(),
            EmojiRefusal::Failed => tr("custom_emoji.failed"),
        }
    }
}

pub fn full_text() -> String {
    let limit = MAX_ORG_EMOJI.to_string();
    tr_with("custom_emoji.full", &[("count", &limit)])
}

pub fn is_emoji_name(name: &str) -> bool {
    let known = |letter: char| {
        letter.is_ascii_lowercase() || letter.is_ascii_digit() || matches!(letter, '-' | '_')
    };
    (1..=MAX_NAME).contains(&name.len()) && name.chars().all(known)
}

/// The name Teams proposes for a file.
pub fn emoji_name_of(file_stem: &str) -> String {
    let name: String = file_stem
        .to_lowercase()
        .chars()
        .map(|letter| match letter {
            'a'..='z' | '0'..='9' | '_' => letter,
            _ => '-',
        })
        .take(MAX_NAME)
        .collect();
    name.trim_matches('-').to_owned()
}

impl AppState {
    pub fn may_add_org_emoji(&self) -> bool {
        self.mode.demo || self.engine.is_some() && self.may_add_emoji
    }

    pub fn may_delete_org_emoji(&self) -> bool {
        self.mode.demo || self.engine.is_some() && self.may_delete_emoji
    }

    pub fn org_emoji_full(&self) -> bool {
        self.custom_emoji.len() >= MAX_ORG_EMOJI
    }

    /// Among the emoji of the organization and those of Teams.
    pub fn emoji_name_taken(&self, name: &str) -> bool {
        crate::emoji::custom_key(name, &self.custom_emoji).is_some()
            || crate::emoji::lookup(name).is_some()
    }

    /// "Created by Mara Lindqvist on 1/12/2026", when both are known.
    pub fn org_emoji_origin(&self, key: &str) -> Option<String> {
        let origin = self.emoji_origins.get(key)?;
        let creator = origin.creator.clone()?;
        let mut names = crate::people::resolve_names(self, std::slice::from_ref(&creator));
        let profile = || {
            self.profiles
                .get(&creator)?
                .profile
                .as_ref()?
                .display_name
                .clone()
        };
        let person = names.remove(&creator).or_else(profile)?;
        let day = origin.created_at?.with_timezone(&Local).date_naive();
        Some(tr_with(
            "custom_emoji.created_by",
            &[
                ("person", &person),
                ("date", &app_base::format::date_label(day)),
            ],
        ))
    }

    /// For [`Self::org_emoji_origin`]: a colleague without a common chat is not known yet.
    pub fn request_emoji_creator(&mut self, key: &str, cx: &mut Context<Self>) {
        let origin = self.emoji_origins.get(key);
        if let Some(creator) = origin.and_then(|origin| origin.creator.clone()) {
            self.request_profile(&creator, false, cx);
        }
    }

    pub(crate) fn keep_emoji_origins(&mut self, emojis: Vec<OrgEmoji>) -> Vec<String> {
        self.emoji_origins.clear();
        let keep = |emoji| self.keep_emoji_origin(emoji);
        emojis.into_iter().map(keep).collect()
    }

    fn keep_emoji_origin(&mut self, emoji: OrgEmoji) -> String {
        let origin = EmojiOrigin {
            creator: emoji.creator,
            created_at: emoji.created_at,
        };
        self.emoji_origins.insert(emoji.key.clone(), origin);
        emoji.key
    }

    pub fn add_org_emoji(
        &mut self,
        name: String,
        picture: Vec<u8>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), EmojiRefusal>> {
        if self.mode.demo {
            let key = crate::demo::add_custom_emoji(self, &name, &picture);
            self.org_emoji_added(key, &name, cx);
            return Task::ready(Ok(()));
        }
        let Some(engine) = self.engine.clone() else {
            return Task::ready(Err(EmojiRefusal::Failed));
        };
        let wanted = name.clone();
        let adding = crate::runtime::spawn(async move {
            let tenant_id = engine.my_tenant_id().await?;
            let session = engine.remote().session();
            let uploaded = Ams::new(session).upload_emoji(&tenant_id, &picture).await?;
            let emojis = CustomEmojis::new(session);
            Ok::<_, teams_core::Error>(emojis.create(&wanted, &uploaded.object_id).await?)
        });
        cx.spawn(async move |this, cx| {
            let answer = adding.await;
            this.update(cx, |state, cx| match answer {
                Ok(Ok(EmojiCreation::Added(emoji))) => {
                    let key = state.keep_emoji_origin(emoji);
                    state.org_emoji_added(key, &name, cx);
                    Ok(())
                }
                Ok(Ok(EmojiCreation::NameTaken)) => Err(EmojiRefusal::NameTaken),
                Ok(Ok(EmojiCreation::Full)) => Err(EmojiRefusal::Full),
                Ok(Err(error)) => {
                    let text = format!("emoji not added: {error}");
                    state.diagnostics.record(text);
                    Err(EmojiRefusal::Failed)
                }
                Err(_) => Err(EmojiRefusal::Failed),
            })
            .unwrap_or(Err(EmojiRefusal::Failed))
        })
    }

    fn org_emoji_added(&mut self, key: String, name: &str, cx: &mut Context<Self>) {
        self.change_custom_emoji(
            |keys| {
                keys.push(key);
                keys.sort_unstable();
                keys.dedup();
            },
            cx,
        );
        let name = format!(":{name}:");
        let text = tr_with("custom_emoji.added", &[("name", &name)]);
        self.raise_notice(text, None, cx);
    }

    pub fn delete_org_emoji(&mut self, key: String, cx: &mut Context<Self>) {
        if self.mode.demo {
            return self.org_emoji_deleted(&key, cx);
        }
        let Some(engine) = self.engine.clone() else {
            return self.raise_notice(tr("custom_emoji.delete_failed"), None, cx);
        };
        let gone = key.clone();
        let deleting = crate::runtime::spawn(async move {
            CustomEmojis::new(engine.remote().session())
                .delete(&key)
                .await
        });
        cx.spawn(async move |this, cx| {
            let answer = deleting.await;
            this.update(cx, |state, cx| match answer {
                Ok(Ok(())) => state.org_emoji_deleted(&gone, cx),
                failed => {
                    if let Ok(Err(error)) = failed {
                        let text = format!("emoji not deleted: {error}");
                        state.diagnostics.record(text);
                    }
                    state.raise_notice(tr("custom_emoji.delete_failed"), None, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn org_emoji_deleted(&mut self, key: &str, cx: &mut Context<Self>) {
        self.emoji_origins.remove(key);
        self.change_custom_emoji(|keys| keys.retain(|known| known != key), cx);
        let name = chatsvc::custom_emoji(key).map(|emoji| format!(":{}:", emoji.name));
        let name = name.unwrap_or_default();
        let text = tr_with("custom_emoji.deleted", &[("name", &name)]);
        self.raise_notice(text, None, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{emoji_name_of, is_emoji_name};

    #[test]
    fn a_file_name_becomes_an_emoji_name() {
        assert_eq!(emoji_name_of("Team Party (2)"), "team-party--2");
        assert_eq!(emoji_name_of("Über"), "ber");
        assert_eq!(emoji_name_of("???"), "");
        for good in ["team-party", "a_1", &"a".repeat(50)] {
            assert!(is_emoji_name(good), "{good}");
        }
        for bad in ["", "Party", "team party", "ü", &"a".repeat(51)] {
            assert!(!is_emoji_name(bad), "{bad}");
        }
    }
}
