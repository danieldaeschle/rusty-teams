use std::time::Duration;

use chatsvc::emotions::user_id_from_mri;
use gpui_kit::{Context, Task};
use store::MessageImportance;
use teams_core::NOTES_CHAT_ID;

use crate::app_state::{AppState, Selection};
use crate::data::is_one_on_one;
use crate::runtime;

pub fn delivery_button_title() -> String {
    app_base::ui_locale::tr("state.delivery.button_title")
}
pub const URGENT_MAX_MEMBERS: usize = 20;
pub fn urgent_too_many_members() -> String {
    app_base::ui_locale::tr("state.delivery.urgent_too_many")
}
const MEETING_KIND: &str = "meeting";
const PRIORITY_CONTACTS_REFRESH: Duration = Duration::from_secs(60 * 60);

impl DeliveryOption {
    pub fn header_text(&self) -> String {
        app_base::ui_locale::tr(match self.importance {
            MessageImportance::Normal => "state.delivery.standard",
            MessageImportance::High => "state.delivery.important",
            MessageImportance::Urgent => "state.delivery.urgent",
        })
    }

    pub fn content_text(&self) -> String {
        app_base::ui_locale::tr(match self.importance {
            MessageImportance::Normal => "state.delivery.standard_content",
            MessageImportance::High => "state.delivery.important_content",
            MessageImportance::Urgent => "state.delivery.urgent_content",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeliveryOption {
    pub importance: MessageImportance,
    pub header: &'static str,
    pub content: &'static str,
    pub symbol: &'static str,
    pub tag: &'static str,
}

pub const STANDARD: DeliveryOption = DeliveryOption {
    importance: MessageImportance::Normal,
    header: "Standard",
    content: "Message will be sent as usual",
    symbol: "chat_bubble",
    tag: "standard-delivery-option",
};

pub const IMPORTANT: DeliveryOption = DeliveryOption {
    importance: MessageImportance::High,
    header: "Important",
    content: "Message will be marked as important",
    symbol: "priority_high",
    tag: "important-delivery-option",
};

pub const URGENT: DeliveryOption = DeliveryOption {
    importance: MessageImportance::Urgent,
    header: "Urgent",
    content: "Recipient(s) notified every 2 min for 20 min",
    symbol: "notification_important",
    tag: "urgent-delivery-option",
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrgentAvailability {
    Hidden,
    Disabled,
    Available,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DeliveryContext<'a> {
    pub conversation_id: &'a str,
    pub chat_kind: &'a str,
    pub member_count: usize,
    pub channel: bool,
    pub one_on_one_bot: bool,
    pub editing: bool,
    pub policy_allows_urgent: bool,
}

/// Teams hides Urgent while editing, in notes, bot 1:1 chats, meeting chats, channels and when the messaging policy denies priority messages; more than 20 people disable it.
pub fn urgent_availability(context: &DeliveryContext) -> UrgentAvailability {
    let hidden = context.editing
        || !context.policy_allows_urgent
        || context.conversation_id == NOTES_CHAT_ID
        || context.one_on_one_bot
        || context.channel
        || context.chat_kind.eq_ignore_ascii_case(MEETING_KIND);
    if hidden {
        UrgentAvailability::Hidden
    } else if context.member_count > URGENT_MAX_MEMBERS {
        UrgentAvailability::Disabled
    } else {
        UrgentAvailability::Available
    }
}

impl AppState {
    pub fn urgent_availability(&self, conversation_id: &str, editing: bool) -> UrgentAvailability {
        let chat = self
            .sidebar
            .chats
            .iter()
            .find(|chat| chat.id == conversation_id);
        let one_on_one_bot = chat.is_some_and(|chat| {
            is_one_on_one(chat)
                && self
                    .bot_apps
                    .get(&chat.id)
                    .is_some_and(|apps| apps.iter().any(|app| !app.bot_ids.is_empty()))
        });
        urgent_availability(&DeliveryContext {
            conversation_id,
            chat_kind: chat.map_or("", |chat| chat.kind.as_str()),
            member_count: chat.map_or(0, |chat| chat.members.len()),
            channel: chat.is_none() && !conversation_id.is_empty(),
            one_on_one_bot,
            editing,
            policy_allows_urgent: self.allow_priority_messages,
        })
    }

    /// Reads the list now and then again and again: nothing tells when it changes in Teams.
    pub fn follow_priority_contacts(&mut self, cx: &mut Context<Self>) {
        if self.engine.is_none() {
            return;
        }
        self.priority_contacts_task = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some(engine)) = this.update(cx, |state, _| state.engine.clone()) else {
                    return;
                };
                let read = runtime::spawn(async move { engine.priority_contacts().await });
                let read = read.await.ok().and_then(Result::ok);
                this.update(cx, |state, _| match read {
                    Some(contacts) => {
                        state.priority_contacts = contacts
                            .iter()
                            .map(|mri| user_id_from_mri(mri).to_owned())
                            .collect()
                    }
                    None => state.account_settings_failed = true,
                })
                .ok();
                cx.background_executor()
                    .timer(PRIORITY_CONTACTS_REFRESH)
                    .await;
            }
        }));
    }

    /// Whether attendance reports name this account; `None` when the organization leaves no choice.
    pub fn in_attendance_reports(&self) -> Option<bool> {
        let by_policy = match self.mode.demo {
            true => Some(true),
            false => self.recording_policy.attendance_report_default,
        };
        by_policy.map(|named| {
            let chosen = self.account_chat_settings().in_attendance_reports;
            chosen.unwrap_or(named)
        })
    }

    /// "Manage my work location"; `None` where the organization or the system leaves no choice.
    pub fn updates_work_location(&self) -> Option<bool> {
        let policy = match self.mode.demo {
            true => chatsvc::workplace::WorkplacePolicy {
                allowed: true,
                on_by_default: false,
            },
            false => self.workplace.policy,
        };
        policy.allowed.then(|| {
            let chosen = self.account_chat_settings().update_location;
            crate::workplace_link::wanted(policy, chosen)
        })
    }

    /// The list on the account; the caller shows the change once this answers `true`.
    pub fn set_priority_contact(
        &mut self,
        mri: &str,
        priority: bool,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let Some(engine) = self.chat_action_engine(cx) else {
            return Task::ready(false);
        };
        let person = mri.to_owned();
        let sent = engine.map(|engine| {
            let person = person.clone();
            runtime::spawn(async move { engine.set_priority_contact(&person, priority).await })
        });
        cx.spawn(async move |this, cx| {
            let failure = match sent {
                None => None,
                Some(sent) => match sent.await {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(crate::notice::short_error(&error)),
                    Err(_) => Some(app_base::ui_locale::tr("state.cancelled")),
                },
            };
            this.update(cx, |state, cx| {
                if let Some(reason) = &failure {
                    let label = app_base::ui_locale::tr("state.label.setting");
                    let notice = app_base::ui_locale::tr_with(
                        "state.action_failed",
                        &[("label", &label), ("reason", reason)],
                    );
                    state.raise_notice(notice, None, cx);
                    return false;
                }
                let user_id = user_id_from_mri(&person).to_owned();
                match priority {
                    true => state.priority_contacts.insert(user_id),
                    false => state.priority_contacts.remove(&user_id),
                };
                true
            })
            .unwrap_or(false)
        })
    }

    pub fn refresh_messaging_policy(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let read = runtime::spawn(async move { engine.messaging_policy().await.ok() });
        cx.spawn(async move |this, cx| {
            let policy = read.await.ok().flatten();
            this.update(cx, |state, cx| {
                let Some(policy) = policy else {
                    state.account_settings_failed = true;
                    return;
                };
                state.allow_priority_messages = policy.allow_priority_messages;
                state.allow_video_messages = policy.allow_video_messages;
                state.may_block_colleagues = policy.may_block_colleagues;
                state.reports = policy.reports;
                state.allow_immersive_reader = policy.allow_immersive_reader;
                state.allow_channel_email = policy.allow_channel_email;
                state.student = policy.student;
                state.may_add_emoji = policy.create_custom_emoji;
                state.may_delete_emoji = policy.delete_custom_emoji;
                let suggests = policy.suggests_replies && !state.suggests_replies;
                state.suggests_replies = policy.suggests_replies;
                if suggests && let Some(Selection::Chat(chat_id)) = state.selection.clone() {
                    state.refresh_suggested_replies(&chat_id, cx);
                }
                state.changed(cx);
            })
            .ok();
        })
        .detach();
    }
}

pub fn delivery_options(urgent: UrgentAvailability) -> Vec<(DeliveryOption, bool)> {
    let mut options = vec![(STANDARD, true), (IMPORTANT, true)];
    match urgent {
        UrgentAvailability::Hidden => {}
        UrgentAvailability::Disabled => options.push((URGENT, false)),
        UrgentAvailability::Available => options.push((URGENT, true)),
    }
    options
}

/// The importance that can still be sent once the chat or the policy changed.
pub fn allowed_importance(
    importance: MessageImportance,
    urgent: UrgentAvailability,
) -> MessageImportance {
    if importance == MessageImportance::Urgent && urgent != UrgentAvailability::Available {
        MessageImportance::Normal
    } else {
        importance
    }
}

pub fn urgent_banner(member_count: usize) -> String {
    if member_count > 2 {
        app_base::ui_locale::tr("state.delivery.banner_many")
    } else {
        app_base::ui_locale::tr("state.delivery.banner_one")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(member_count: usize) -> DeliveryContext<'static> {
        DeliveryContext {
            conversation_id: "19:group@thread.v2",
            chat_kind: "group",
            member_count,
            policy_allows_urgent: true,
            ..Default::default()
        }
    }

    #[test]
    fn urgent_is_offered_in_ordinary_chats() {
        assert_eq!(
            urgent_availability(&group(5)),
            UrgentAvailability::Available
        );
        let options: Vec<_> = delivery_options(UrgentAvailability::Available)
            .into_iter()
            .map(|(option, enabled)| (option.header, enabled))
            .collect();
        assert_eq!(
            options,
            [("Standard", true), ("Important", true), ("Urgent", true)]
        );
    }

    #[test]
    fn urgent_is_hidden_where_teams_hides_it() {
        let hidden = [
            DeliveryContext {
                conversation_id: NOTES_CHAT_ID,
                ..group(1)
            },
            DeliveryContext {
                chat_kind: "meeting",
                ..group(4)
            },
            DeliveryContext {
                one_on_one_bot: true,
                ..group(1)
            },
            DeliveryContext {
                channel: true,
                ..group(4)
            },
            DeliveryContext {
                editing: true,
                ..group(4)
            },
            DeliveryContext {
                policy_allows_urgent: false,
                ..group(4)
            },
        ];
        for context in hidden {
            assert_eq!(
                urgent_availability(&context),
                UrgentAvailability::Hidden,
                "{context:?}"
            );
        }
        assert_eq!(delivery_options(UrgentAvailability::Hidden).len(), 2);
    }

    #[test]
    fn more_than_twenty_people_disable_urgent() {
        assert_eq!(
            urgent_availability(&group(20)),
            UrgentAvailability::Available
        );
        assert_eq!(
            urgent_availability(&group(21)),
            UrgentAvailability::Disabled
        );
        assert_eq!(
            delivery_options(UrgentAvailability::Disabled)[2],
            (URGENT, false)
        );
    }

    #[test]
    fn a_chosen_urgent_falls_back_to_standard_where_it_is_not_allowed() {
        assert_eq!(
            allowed_importance(MessageImportance::Urgent, UrgentAvailability::Disabled),
            MessageImportance::Normal
        );
        assert_eq!(
            allowed_importance(MessageImportance::High, UrgentAvailability::Hidden),
            MessageImportance::High
        );
    }

    #[test]
    fn the_banner_uses_the_plural_for_more_than_two_members() {
        assert_eq!(
            urgent_banner(2),
            "Notify recipient every 2 minutes for 20 minutes"
        );
        assert_eq!(
            urgent_banner(3),
            "Notify recipients every 2 minutes for 20 minutes"
        );
    }
}
