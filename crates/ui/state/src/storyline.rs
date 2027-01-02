use std::sync::Arc;

use app_base::task_dialog::sdk::{HostContext, HostPage};
use chatsvc::cards::task_url_allowed;
use gpui_kit::*;
use store::ChatRecord;
use teams_core::{
    NOTES_CHAT_ID, StorylinePolicy, entity_tab_link, entity_tab_link_with_sub_entity, is_notes_chat,
};

use crate::account_context::TeamsContext;
use crate::app_state::{AppEvent, AppState};
use crate::backend::Engine;
use crate::data::{Directory, Person, is_one_on_one, one_on_one_bot, others};
use crate::runtime;
use crate::task_dialog::fetch_identity;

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

pub fn can_post_storyline_policy(
    me: Option<&Person>,
    personal_account: bool,
    active_guest_org: bool,
    policy: StorylinePolicy,
) -> bool {
    !personal_account
        && !active_guest_org
        && me.is_some()
        && policy.yammer_enabled
        && policy.storyline_enabled
        && policy.allow_storyline_post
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

pub fn storyline_publisher_sub_entity_id(user_id: &str) -> String {
    format!("type=custom,data=officeuserstorylinepublisher:{user_id}")
}

/// The tab in Teams itself, for a browser: the page of the tab works only inside Teams.
pub fn storyline_link(chat_id: &str) -> String {
    entity_tab_link(chat_id, STORYLINE_APP_ID, STORYLINE_ENTITY_ID)
}

/// The Storyline tab deep link, optionally targeting a sub-entity.
pub fn storyline_link_with_sub_entity(chat_id: &str, sub_entity_id: Option<&str>) -> String {
    entity_tab_link_with_sub_entity(
        chat_id,
        STORYLINE_APP_ID,
        STORYLINE_ENTITY_ID,
        sub_entity_id,
    )
}

/// The Storyline tab deep link targeting the publisher composer for the current user.
pub fn storyline_compose_link(chat_id: &str, user_id: &str) -> String {
    storyline_link_with_sub_entity(chat_id, Some(&storyline_publisher_sub_entity_id(user_id)))
}

/// The address that Teams web opens for the tab: the storyline of one person. The start page of the
/// app shows nothing.
fn page_url(user_id: &str, session_id: &str) -> Option<String> {
    uuid::Uuid::parse_str(user_id).ok()?;
    Some(format!(
        "https://engage.cloud.microsoft/teams-branded-exp/officeusers/{user_id}/storyline?hostappname=Teams&appsessionid={session_id}"
    ))
}

/// Whose storyline the chat shows: the other person's, in the notes chat the user's own.
pub fn storyline_person(chat: &ChatRecord, me: Option<&Person>) -> Option<String> {
    if is_self_chat(chat, me) {
        return me.map(|me| me.user_id.clone());
    }
    others(chat, me).into_iter().next()?.0
}

/// The page of the tab inside our host page, with what the app may ask about.
#[derive(Clone)]
pub struct StorylinePage {
    pub html: String,
    pub context: HostContext,
}

pub async fn storyline_page(
    engine: Arc<Engine>,
    chat_id: &str,
    person_id: &str,
    sub_entity_id: Option<String>,
) -> Option<StorylinePage> {
    let apps = match engine.user_apps().await {
        Ok(apps) => apps,
        Err(error) => {
            log::warn!("storyline apps: {error}");
            return None;
        }
    };
    let app = apps
        .iter()
        .find(|app| app.app_id.eq_ignore_ascii_case(STORYLINE_APP_ID))?;
    let session_id = uuid::Uuid::new_v4().to_string();
    let url = page_url(person_id, &session_id)?;
    if !task_url_allowed(&app.valid_domains, &url) {
        log::warn!("storyline: refused a page outside the app's domains");
        return None;
    }
    let web_application_resource = app.web_application_resource.clone();
    let identity = fetch_identity(Some(engine.clone())).await;
    let context = HostContext {
        user_id: identity.user_id,
        user_display_name: identity.display_name,
        tenant_id: identity.tenant_id,
        conversation_id: chat_id.to_owned(),
        app_id: STORYLINE_APP_ID.to_owned(),
        session_id,
        dark: crate::theme::custom::is_dark(crate::theme::background_hex()),
        web_application_resource,
        page_host: None,
        tab: Some(STORYLINE_ENTITY_ID.to_owned()),
        sub_entity_id,
        in_meeting: false,
        on_stage: false,
        meeting: Default::default(),
        live_share: false,
        may_go_on_stage: false,
        sets_up_tab: false,
    };
    let html = HostPage {
        task_url: &url,
        background: crate::theme::background_hex(),
        token_acquirer_script: &session::token_acquirer_script(),
    }
    .html();
    Some(StorylinePage { html, context })
}

impl AppState {
    pub fn storyline_person(&self, chat_id: &str) -> Option<String> {
        if is_notes_chat(chat_id) {
            return self.directory.me.as_ref().map(|me| me.user_id.clone());
        }
        let chat = self.sidebar.chats.iter().find(|chat| chat.id == chat_id)?;
        storyline_person(chat, self.directory.me.as_ref())
    }

    pub fn can_post_storyline(&self) -> bool {
        can_post_storyline_policy(
            self.directory.me.as_ref(),
            self.mode.context == TeamsContext::Personal,
            self.orgs.active_guest().is_some(),
            self.storyline_policy,
        )
    }

    pub fn open_new_storyline_post(&mut self, cx: &mut Context<Self>) {
        if !self.can_post_storyline() {
            return;
        }
        let Some(user_id) = self.directory.me.as_ref().map(|me| me.user_id.clone()) else {
            return;
        };
        self.select(
            crate::app_state::Selection::Chat(NOTES_CHAT_ID.to_owned()),
            cx,
        );
        if cfg!(windows) {
            cx.emit(AppEvent::OpenStoryline {
                chat_id: NOTES_CHAT_ID.to_owned(),
                sub_entity_id: Some(storyline_publisher_sub_entity_id(&user_id)),
            });
        } else {
            app_base::open_link::open_url(cx, &storyline_compose_link(NOTES_CHAT_ID, &user_id));
        }
    }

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
}

#[cfg(test)]
mod tests {
    use store::{ChatRecord, MemberRecord};
    use teams_core::StorylinePolicy;

    use super::{can_show_storyline_tab, page_url, storyline_link, storyline_person};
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
    fn the_browser_opens_the_tab_in_teams() {
        let url = storyline_link("19:a@unq.gbl.spaces");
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
    fn the_page_is_the_storyline_of_the_other_person_or_my_own() {
        let mine = me();
        let person = |chat| storyline_person(&chat, Some(&mine));
        assert_eq!(person(colleague_chat()).as_deref(), Some("colleague-1"));
        assert_eq!(person(self_chat()).as_deref(), Some("me-1"));

        let id = "00000000-0000-4000-8000-000000000001";
        assert_eq!(
            page_url(id, "session-1").unwrap(),
            format!(
                "https://engage.cloud.microsoft/teams-branded-exp/officeusers/{id}/storyline?hostappname=Teams&appsessionid=session-1"
            )
        );
        assert_eq!(page_url("../feed", "session-1"), None);
    }

    #[test]
    fn new_storyline_post_requires_all_three_flags_and_work_account() {
        let mine = me();
        assert!(super::can_post_storyline_policy(
            Some(&mine),
            false,
            false,
            enabled()
        ));
        assert!(!super::can_post_storyline_policy(
            None,
            false,
            false,
            enabled()
        ));
        assert!(!super::can_post_storyline_policy(
            Some(&mine),
            true,
            false,
            enabled()
        ));
        assert!(!super::can_post_storyline_policy(
            Some(&mine),
            false,
            true,
            enabled()
        ));
        let mut no_post = enabled();
        no_post.allow_storyline_post = false;
        assert!(!super::can_post_storyline_policy(
            Some(&mine),
            false,
            false,
            no_post
        ));
        assert_eq!(
            super::storyline_publisher_sub_entity_id("u-1"),
            "type=custom,data=officeuserstorylinepublisher:u-1"
        );
        let link = super::storyline_compose_link("48:notes", "u-1");
        assert!(link.contains("officeuserstorylinepublisher"));
    }
}
