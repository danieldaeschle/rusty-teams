use app_base::open_link::open_url;
use gpui_kit::*;
use store::ChatRecord;
use teams_core::{ChatApp, StorylinePolicy, entity_tab_link, is_notes_chat};

use crate::account_context::TeamsContext;
use crate::app_state::{AppEvent, AppState};
use crate::backend::Engine;
use crate::data::{Directory, Person, is_one_on_one, one_on_one_bot, others};
use crate::runtime;

pub const STORYLINE_APP_ID: &str = "683f3525-d193-4a67-8d91-22093beab1ca";
pub const STORYLINE_ENTITY_ID: &str = "storyline";

pub fn is_self_chat(chat: &ChatRecord, me: Option<&Person>) -> bool {
    if is_notes_chat(&chat.id) {
        return true;
    }
    let Some(me) = me else {
        return false;
    };
    !chat.members.is_empty()
        && chat
            .members
            .iter()
            .all(|member| member.user_id.as_deref() == Some(me.user_id.as_str()))
}

pub fn can_show_storyline_tab(
    chat: &ChatRecord,
    me: Option<&Person>,
    directory: &Directory,
    personal_account: bool,
    active_guest_org: bool,
    policy: StorylinePolicy,
) -> bool {
    if personal_account || active_guest_org || me.is_none() {
        return false;
    }
    if !policy.yammer_enabled || !policy.storyline_enabled {
        return false;
    }
    if !is_one_on_one(chat) || one_on_one_bot(chat, me).is_some() {
        return false;
    }
    if is_self_chat(chat, me) {
        return policy.allow_storyline_post;
    }
    let partners = others(chat, me);
    if partners.len() != 1 {
        return false;
    }
    let Some(partner_id) = partners[0].0.as_deref() else {
        return false;
    };
    !directory.is_external(partner_id)
}

pub fn storyline_fallback_url(chat_id: &str) -> String {
    entity_tab_link(chat_id, STORYLINE_APP_ID, STORYLINE_ENTITY_ID)
}

pub fn storyline_url(chat_id: &str, app: Option<&ChatApp>) -> String {
    app.and_then(|app| app.static_tab(STORYLINE_ENTITY_ID))
        .map(|tab| tab.content_url.clone())
        .unwrap_or_else(|| storyline_fallback_url(chat_id))
}

pub async fn resolve_storyline_url(engine: &Engine, chat_id: &str) -> String {
    let app = match engine.user_apps().await {
        Ok(apps) => apps
            .into_iter()
            .find(|app| app.app_id.eq_ignore_ascii_case(STORYLINE_APP_ID)),
        Err(error) => {
            log::warn!("storyline user_apps lookup failed: {error}");
            None
        }
    };
    storyline_url(chat_id, app)
}

impl AppState {
    pub fn can_show_storyline_tab(&self, chat_id: &str) -> bool {
        let Some(chat) = self.sidebar.chats.iter().find(|chat| chat.id == chat_id) else {
            return false;
        };
        can_show_storyline_tab(
            chat,
            self.directory.me.as_ref(),
            &self.directory,
            self.mode.context == TeamsContext::Personal,
            self.orgs.active_guest().is_some(),
            self.storyline_policy,
        )
    }

    pub fn refresh_storyline_policy(&mut self, cx: &mut Context<Self>) {
        if self.mode.context == TeamsContext::Personal || self.orgs.active_guest().is_some() {
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let read = runtime::spawn(async move { engine.storyline_policy().await.ok() });
        cx.spawn(async move |this, cx| {
            let policy = read.await.ok().flatten();
            this.update(cx, |state, cx| {
                let Some(policy) = policy else {
                    state.account_settings_failed = true;
                    return;
                };
                if state.storyline_policy != policy {
                    state.storyline_policy = policy;
                    cx.emit(AppEvent::StorylinePolicy);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn open_storyline_tab(&mut self, chat_id: &str, cx: &mut Context<Self>) {
        let chat_id = chat_id.to_owned();
        let Some(engine) = self.engine.clone().filter(|_| !self.mode.demo) else {
            open_url(cx, &storyline_fallback_url(&chat_id));
            return;
        };
        let lookup = runtime::spawn(async move { resolve_storyline_url(&engine, &chat_id).await });
        cx.spawn(async move |_, cx| {
            let Some(url) = lookup.await.ok() else {
                return;
            };
            cx.update(|cx| open_url(cx, &url));
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use store::{ChatRecord, MemberRecord};
    use teams_core::StorylinePolicy;

    use super::{can_show_storyline_tab, storyline_fallback_url};
    use crate::data::{Directory, Person};

    fn me() -> Person {
        Person {
            user_id: "me-1".into(),
            display_name: "Me".into(),
        }
    }

    fn colleague_chat() -> ChatRecord {
        ChatRecord {
            id: "19:me-1_colleague-1@unq.gbl.spaces".into(),
            kind: "oneOnOne".into(),
            members: vec![
                MemberRecord {
                    user_id: Some("me-1".into()),
                    display_name: "Me".into(),
                },
                MemberRecord {
                    user_id: Some("colleague-1".into()),
                    display_name: "Colleague".into(),
                },
            ],
            ..Default::default()
        }
    }

    fn self_chat() -> ChatRecord {
        ChatRecord {
            id: "48:notes".into(),
            kind: "oneOnOne".into(),
            members: vec![MemberRecord {
                user_id: Some("me-1".into()),
                display_name: "Me".into(),
            }],
            ..Default::default()
        }
    }

    fn enabled() -> StorylinePolicy {
        StorylinePolicy {
            yammer_enabled: true,
            storyline_enabled: true,
            allow_storyline_post: true,
        }
    }

    #[test]
    fn storyline_requires_license_and_tenant_setting() {
        let dir = Directory::default();
        let chat = colleague_chat();
        let mine = me();
        assert!(can_show_storyline_tab(
            &chat,
            Some(&mine),
            &dir,
            false,
            false,
            enabled()
        ));
        assert!(!can_show_storyline_tab(
            &chat,
            Some(&mine),
            &dir,
            false,
            false,
            StorylinePolicy {
                yammer_enabled: false,
                ..enabled()
            }
        ));
        assert!(!can_show_storyline_tab(
            &chat,
            Some(&mine),
            &dir,
            false,
            false,
            StorylinePolicy {
                storyline_enabled: false,
                ..enabled()
            }
        ));
    }

    #[test]
    fn storyline_hides_for_personal_guest_bot_and_group_chats() {
        let mut dir = Directory::default();
        dir.external.insert("guest-1".into(), None);
        let mine = me();
        let chat = colleague_chat();
        assert!(!can_show_storyline_tab(
            &chat,
            Some(&mine),
            &dir,
            true,
            false,
            enabled()
        ));
        assert!(!can_show_storyline_tab(
            &chat,
            Some(&mine),
            &dir,
            false,
            true,
            enabled()
        ));

        let guest_chat = ChatRecord {
            members: vec![
                MemberRecord {
                    user_id: Some("me-1".into()),
                    display_name: "Me".into(),
                },
                MemberRecord {
                    user_id: Some("guest-1".into()),
                    display_name: "Guest".into(),
                },
            ],
            ..colleague_chat()
        };
        assert!(!can_show_storyline_tab(
            &guest_chat,
            Some(&mine),
            &dir,
            false,
            false,
            enabled()
        ));

        let bot_chat = ChatRecord {
            members: vec![
                MemberRecord {
                    user_id: Some("me-1".into()),
                    display_name: "Me".into(),
                },
                MemberRecord {
                    user_id: Some("28:bot-1".into()),
                    display_name: "Bot".into(),
                },
            ],
            ..colleague_chat()
        };
        assert!(!can_show_storyline_tab(
            &bot_chat,
            Some(&mine),
            &dir,
            false,
            false,
            enabled()
        ));

        let group_chat = ChatRecord {
            kind: "group".into(),
            ..colleague_chat()
        };
        assert!(!can_show_storyline_tab(
            &group_chat,
            Some(&mine),
            &dir,
            false,
            false,
            enabled()
        ));
    }

    #[test]
    fn self_chat_requires_allow_storyline_post() {
        let dir = Directory::default();
        let chat = self_chat();
        let mine = me();
        assert!(can_show_storyline_tab(
            &chat,
            Some(&mine),
            &dir,
            false,
            false,
            enabled()
        ));
        assert!(!can_show_storyline_tab(
            &chat,
            Some(&mine),
            &dir,
            false,
            false,
            StorylinePolicy {
                allow_storyline_post: false,
                ..enabled()
            }
        ));
    }

    #[test]
    fn fallback_url_targets_storyline_entity() {
        let url = storyline_fallback_url("19:a@unq.gbl.spaces");
        assert!(url.starts_with(
            "https://teams.microsoft.com/l/entity/683f3525-d193-4a67-8d91-22093beab1ca/storyline?context="
        ));
    }

    #[test]
    fn missing_me_is_never_eligible() {
        let dir = Directory::default();
        assert!(!can_show_storyline_tab(
            &colleague_chat(),
            None,
            &dir,
            false,
            false,
            enabled()
        ));
    }

    #[test]
    fn storyline_url_uses_static_tab_and_keeps_chat_context_fallback() {
        assert_eq!(
            super::storyline_url("19:a@unq.gbl.spaces", None),
            storyline_fallback_url("19:a@unq.gbl.spaces")
        );

        let app = teams_core::ChatApp {
            app_id: super::STORYLINE_APP_ID.into(),
            name: "Viva Engage".into(),
            short_description: None,
            bot_ids: Vec::new(),
            icon_url: None,
            accent_color: None,
            web_application_resource: Some("api://engage.cloud.microsoft/app-1".into()),
            valid_domains: vec!["engage.cloud.microsoft".into()],
            static_tabs: vec![teams_core::StaticTab {
                entity_id: "storyline".into(),
                name: Some("Storyline".into()),
                content_url: "https://engage.cloud.microsoft/storyline".into(),
                website_url: Some("https://engage.cloud.microsoft/web".into()),
            }],
        };
        assert_eq!(
            super::storyline_url("19:a@unq.gbl.spaces", Some(&app)),
            "https://engage.cloud.microsoft/storyline"
        );
    }
}
