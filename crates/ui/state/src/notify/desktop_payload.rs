use super::stack::{ToastModel, base_duration};
use super::text::describe;
use crate::call::ReminderPhase;
use crate::call::reminder::MeetingToast;

pub mod action {
    pub const DEFAULT: &str = "default";
    pub const MARK_READ: &str = "mark-read";
    pub const REPLY: &str = "inline-reply";
    pub const DECLINE: &str = "decline";
    pub const ACCEPT_AUDIO: &str = "accept-audio";
    pub const ACCEPT_VIDEO: &str = "accept-video";
    pub const JOIN: &str = "join";
    pub const SNOOZE: &str = "snooze";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Urgency {
    Low = 0,
    Normal = 1,
    Critical = 2,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DesktopKey {
    Message(u64),
    Ring(u64),
    Meeting(u64),
}

impl DesktopKey {
    pub fn replace_token(&self) -> String {
        match self {
            DesktopKey::Message(id) => format!("message:{id}"),
            DesktopKey::Ring(id) => format!("ring:{id}"),
            DesktopKey::Meeting(id) => format!("meeting:{id}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopAction {
    pub id: &'static str,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopPayload {
    pub key: DesktopKey,
    pub replace_key: String,
    pub summary: String,
    pub body: String,
    pub actions: Vec<DesktopAction>,
    /// Milliseconds. `0` means do not expire.
    pub timeout_ms: i32,
    pub urgency: Urgency,
    pub category: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageLabels {
    pub mark_read: String,
    pub reply: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingLabels {
    pub decline: String,
    pub accept: String,
    pub audio: String,
    pub video: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingLabels {
    pub join: String,
    pub snooze: String,
}

pub fn message_payload(
    model: &ToastModel,
    preview_on: bool,
    labels: &MessageLabels,
) -> DesktopPayload {
    let text = describe(model, preview_on);
    let body = if model.agent.is_some() {
        if text.preview.is_empty() {
            model
                .agent
                .as_ref()
                .map(|agent| agent.body.clone())
                .unwrap_or_default()
        } else {
            text.preview.clone()
        }
    } else {
        text.preview.clone()
    };
    let summary = if let Some(agent) = &model.agent {
        if agent.title.is_empty() {
            text.title
        } else {
            agent.title.clone()
        }
    } else if model.status_change {
        text.title
    } else {
        summary_with_count(text.title, model.count)
    };
    let mention = model.mentions_me;
    let timeout_ms = base_duration(mention, model.timer.stay).as_millis() as i32;
    let urgency = if model.urgent {
        Urgency::Critical
    } else {
        Urgency::Normal
    };
    let mut actions = Vec::new();
    // A status change has no buttons, as on its in-app card: its chat holds no message to read.
    if !model.status_change && !model.reminder && !model.watched() {
        actions.push(DesktopAction {
            id: action::MARK_READ,
            label: labels.mark_read.clone(),
        });
    }
    if model.agent.is_none() && !model.status_change && !model.reminder && !model.watched() {
        actions.push(DesktopAction {
            id: action::REPLY,
            label: labels.reply.clone(),
        });
    }
    DesktopPayload {
        key: DesktopKey::Message(model.id),
        replace_key: message_replace_key(model),
        summary,
        body,
        actions,
        timeout_ms,
        urgency,
        category: if model.agent.is_some() {
            "im"
        } else {
            "im.received"
        },
    }
}

fn summary_with_count(summary: String, count: u32) -> String {
    if count <= 1 {
        return summary;
    }
    let trimmed = summary.trim_end();
    if trimmed.is_empty() {
        format!("({count})")
    } else {
        format!("{trimmed} ({count})")
    }
}

fn message_replace_key(model: &ToastModel) -> String {
    if model.agent.is_some() {
        format!("agent:{}", model.id)
    } else if model.status_change {
        format!("status:{}", model.id)
    } else if model.reminder {
        format!("reminder:{}", model.id)
    } else {
        format!("conversation:{}", model.conversation_id)
    }
}

pub fn one_per_replace_key(toasts: &[ToastModel]) -> Vec<&ToastModel> {
    let mut chosen: Vec<(String, &ToastModel)> = Vec::new();
    for toast in toasts {
        let key = message_replace_key(toast);
        match chosen.iter_mut().find(|(chosen_key, _)| *chosen_key == key) {
            // Another account in the same chat has a card of its own: the newest message shows.
            Some((_, kept))
                if !kept.takes_new_messages()
                    || kept.source != toast.source && kept.message_at <= toast.message_at =>
            {
                *kept = toast
            }
            Some(_) => {}
            None => chosen.push((key, toast)),
        }
    }
    // Desktop banners have their own timeout. Neither a dismissed toast nor
    // its still-fading predecessor should reappear after a desktop close.
    chosen
        .into_iter()
        .map(|(_, toast)| toast)
        .filter(|toast| !toast.dismissed && !toast.is_leaving())
        .collect()
}

pub fn ring_payload(
    ring_id: u64,
    caller_name: &str,
    subtitle: &str,
    video: bool,
    labels: &RingLabels,
) -> DesktopPayload {
    let accept_label = if video {
        labels.audio.clone()
    } else {
        labels.accept.clone()
    };
    let mut actions = vec![
        DesktopAction {
            id: action::DECLINE,
            label: labels.decline.clone(),
        },
        DesktopAction {
            id: action::ACCEPT_AUDIO,
            label: accept_label,
        },
    ];
    if video {
        actions.push(DesktopAction {
            id: action::ACCEPT_VIDEO,
            label: labels.video.clone(),
        });
    }
    DesktopPayload {
        key: DesktopKey::Ring(ring_id),
        replace_key: format!("ring:{ring_id}"),
        summary: caller_name.to_owned(),
        body: subtitle.to_owned(),
        actions,
        timeout_ms: 0,
        urgency: Urgency::Critical,
        category: "x-teams.call.incoming",
    }
}

pub fn meeting_payload(toast: &MeetingToast, body: &str, labels: &MeetingLabels) -> DesktopPayload {
    let mut actions = Vec::new();
    if toast.phase == ReminderPhase::Soon {
        actions.push(DesktopAction {
            id: action::SNOOZE,
            label: labels.snooze.clone(),
        });
    }
    actions.push(DesktopAction {
        id: action::JOIN,
        label: labels.join.clone(),
    });
    DesktopPayload {
        key: DesktopKey::Meeting(toast.id),
        replace_key: format!("meeting:{}", toast.event_key),
        summary: toast.shown_subject(),
        body: body.to_owned(),
        actions,
        timeout_ms: 0,
        urgency: Urgency::Normal,
        category: "x-teams.meeting.reminder",
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::notify::rules::{ChatKind, Preview};
    use crate::notify::stack::{
        Curve, Fade, MENTION_DURATION, MESSAGE_DURATION, ReplyState, ToastTimer,
    };

    fn message_labels() -> MessageLabels {
        MessageLabels {
            mark_read: "Mark as read".into(),
            reply: "Reply".into(),
        }
    }

    fn ring_labels() -> RingLabels {
        RingLabels {
            decline: "Decline".into(),
            accept: "Accept".into(),
            audio: "Audio".into(),
            video: "Video".into(),
        }
    }

    fn meeting_labels() -> MeetingLabels {
        MeetingLabels {
            join: "Join".into(),
            snooze: "Snooze".into(),
        }
    }

    fn toast(mention: bool, urgent: bool, preview: Preview) -> ToastModel {
        ToastModel {
            id: 7,
            conversation_id: "chat-a".into(),
            message_id: "m1".into(),
            message_at: None,
            kind: ChatKind::Direct,
            chat_title: String::new(),
            sender_id: Some("u1".into()),
            sender_name: "Priya Nair".into(),
            preview,
            mentions_me: mention,
            count: 1,
            timer: ToastTimer::new(Instant::now(), mention),
            reply: ReplyState::Closed,
            reply_text: String::new(),
            reply_attempt: 0,
            reply_failures: 0,
            sent_reactions: Default::default(),
            reply_origin: None,
            answering: None,
            reaction: Default::default(),
            hovered: false,
            time: String::new(),
            queued: false,
            dismissed: false,
            fade: Fade::shown(Instant::now()),
            agent: None,
            status_change: false,
            event: None,
            reminder: false,
            urgent,
            os_sound: false,
            org: None,
            source: None,
            watched_by: None,
        }
    }

    fn published_ids(toasts: &[ToastModel]) -> Vec<u64> {
        one_per_replace_key(toasts)
            .iter()
            .map(|toast| toast.id)
            .collect()
    }

    #[test]
    fn dismissing_a_banner_does_not_republish_it_during_fade_out() {
        let mut first = toast(false, false, Preview::Text("A1".into()));
        assert_eq!(published_ids(std::slice::from_ref(&first)), [7]);
        first.dismissed = true;
        assert!(published_ids(std::slice::from_ref(&first)).is_empty());

        let mut next = toast(false, false, Preview::Text("A2".into()));
        next.id = 8;
        assert_eq!(published_ids(&[first, next]), [8]);
    }

    #[test]
    fn a_fading_toast_gives_way_to_the_new_toast_of_the_same_chat() {
        let mut leaving = toast(false, false, Preview::Text("A2".into()));
        leaving.fade = Fade::new(
            1.,
            0.,
            Instant::now(),
            std::time::Duration::from_millis(300),
            Curve::Linear,
        );
        let mut other = toast(false, false, Preview::Text("B1".into()));
        other.id = 8;
        other.conversation_id = "chat-b".into();
        let mut newer = toast(false, false, Preview::Text("A3".into()));
        newer.id = 9;
        let mut stack = vec![leaving, other, newer];
        assert_eq!(published_ids(&stack), [9, 8]);
        stack[2].dismissed = true;
        assert_eq!(published_ids(&stack), [8]);
        stack.pop();
        assert_eq!(published_ids(&stack), [8]);
    }

    #[test]
    fn the_toast_new_messages_bundle_into_stays_published() {
        let chat = toast(false, false, Preview::Text("A1".into()));
        let mut status = toast(false, false, Preview::Text("away".into()));
        status.id = 8;
        status.status_change = true;
        let mut later = toast(false, false, Preview::Text("A2".into()));
        later.id = 9;
        later.dismissed = true;
        assert_eq!(published_ids(&[chat, status, later]), [7, 8]);
    }

    #[test]
    fn status_changes_without_a_chat_each_get_their_own_notification() {
        let mut first = toast(false, false, Preview::Text("away".into()));
        first.status_change = true;
        first.conversation_id = String::new();
        let mut second = first.clone();
        second.id = 8;
        assert_eq!(published_ids(&[first, second]), [7, 8]);
    }

    #[test]
    fn preview_off_hides_message_text() {
        let model = toast(false, false, Preview::Text("secret".into()));
        let payload = message_payload(&model, false, &message_labels());
        assert_eq!(payload.body, "New message");
        assert_eq!(payload.replace_key, "conversation:chat-a");
        assert_eq!(payload.timeout_ms, MESSAGE_DURATION.as_millis() as i32);
    }

    #[test]
    fn mention_uses_longer_timeout() {
        let model = toast(true, false, Preview::Text("hi".into()));
        let payload = message_payload(&model, true, &message_labels());
        assert_eq!(payload.timeout_ms, MENTION_DURATION.as_millis() as i32);
    }

    #[test]
    fn urgent_sets_critical_urgency() {
        let model = toast(false, true, Preview::Text("down".into()));
        let payload = message_payload(&model, true, &message_labels());
        assert_eq!(payload.urgency, Urgency::Critical);
    }

    #[test]
    fn a_message_from_another_org_offers_no_actions() {
        let mut model = toast(false, false, Preview::Text("hi".into()));
        model.org = Some(app_base::orgs::Org {
            id: "guest".into(),
            name: "Guest Org".into(),
            guest: true,
            member: false,
        });
        assert!(
            message_payload(&model, true, &message_labels())
                .actions
                .is_empty()
        );
    }

    #[test]
    fn a_reminder_offers_no_actions_and_keeps_its_own_banner() {
        let mut model = toast(false, false, Preview::Text("hi".into()));
        model.reminder = true;
        let payload = message_payload(&model, true, &message_labels());
        assert!(payload.actions.is_empty());
        assert_eq!(payload.replace_key, format!("reminder:{}", model.id));
    }

    #[test]
    fn message_offers_mark_read_and_reply() {
        let model = toast(false, false, Preview::Text("hi".into()));
        let payload = message_payload(&model, true, &message_labels());
        let ids: Vec<_> = payload.actions.iter().map(|a| a.id).collect();
        assert_eq!(ids, vec![action::MARK_READ, action::REPLY]);
    }

    #[test]
    fn a_status_change_offers_no_actions() {
        let mut model = toast(false, false, Preview::Text("is available".into()));
        model.status_change = true;
        assert!(
            message_payload(&model, true, &message_labels())
                .actions
                .is_empty()
        );
    }

    #[test]
    fn bundling_shares_conversation_replace_key() {
        let first = toast(false, false, Preview::Text("one".into()));
        let mut second = toast(false, false, Preview::Text("two".into()));
        second.id = 99;
        let a = message_payload(&first, true, &message_labels());
        let b = message_payload(&second, true, &message_labels());
        assert_eq!(a.replace_key, b.replace_key);
        assert_ne!(a.key, b.key);
    }

    #[test]
    fn audio_ring_has_no_timeout_and_no_video_action() {
        let payload = ring_payload(3, "Alex", "Incoming audio call", false, &ring_labels());
        assert_eq!(payload.timeout_ms, 0);
        assert_eq!(payload.urgency, Urgency::Critical);
        let ids: Vec<_> = payload.actions.iter().map(|a| a.id).collect();
        assert_eq!(ids, vec![action::DECLINE, action::ACCEPT_AUDIO]);
        assert_eq!(payload.actions[1].label, "Accept");
    }

    #[test]
    fn video_ring_offers_audio_and_video() {
        let payload = ring_payload(3, "Alex", "Incoming video call", true, &ring_labels());
        let ids: Vec<_> = payload.actions.iter().map(|a| a.id).collect();
        assert_eq!(
            ids,
            vec![action::DECLINE, action::ACCEPT_AUDIO, action::ACCEPT_VIDEO]
        );
        assert_eq!(payload.actions[1].label, "Audio");
    }

    #[test]
    fn meeting_soon_offers_snooze_and_join() {
        let toast = MeetingToast {
            id: 1,
            event_key: "e@1".into(),
            event_id: "e".into(),
            phase: ReminderPhase::Soon,
            subject: "Standup".into(),
            start: chrono::Utc::now(),
            join_url: "https://teams.microsoft.com/l/meetup-join/x".into(),
        };
        let payload = meeting_payload(&toast, "in 5 minutes", &meeting_labels());
        let ids: Vec<_> = payload.actions.iter().map(|a| a.id).collect();
        assert_eq!(ids, vec![action::SNOOZE, action::JOIN]);
        assert_eq!(payload.timeout_ms, 0);
    }

    #[test]
    fn a_meeting_notification_names_an_untitled_event() {
        for (subject, summary) in [("", "(No title)"), ("Standup", "Standup")] {
            let toast = MeetingToast {
                id: 1,
                event_key: "e@1".into(),
                event_id: "e".into(),
                phase: ReminderPhase::Soon,
                subject: subject.into(),
                start: chrono::Utc::now(),
                join_url: "https://example.invalid".into(),
            };
            let payload = meeting_payload(&toast, "in 5 minutes", &meeting_labels());
            assert_eq!(payload.summary, summary);
        }
    }

    #[test]
    fn meeting_live_drops_snooze_same_replace_key() {
        let soon = MeetingToast {
            id: 1,
            event_key: "e@1".into(),
            event_id: "e".into(),
            phase: ReminderPhase::Soon,
            subject: "Standup".into(),
            start: chrono::Utc::now(),
            join_url: "https://example".into(),
        };
        let live = MeetingToast {
            id: 2,
            phase: ReminderPhase::Live,
            ..soon.clone()
        };
        let a = meeting_payload(&soon, "soon", &meeting_labels());
        let b = meeting_payload(&live, "live now", &meeting_labels());
        assert_eq!(a.replace_key, b.replace_key);
        assert_eq!(
            b.actions.iter().map(|a| a.id).collect::<Vec<_>>(),
            vec![action::JOIN]
        );
    }

    #[test]
    fn summary_shows_message_count_only_above_one() {
        let mut model = toast(false, false, Preview::Text("hi".into()));
        model.sender_name = "Anna".into();
        for (count, expected) in [(0, "Anna"), (1, "Anna"), (2, "Anna (2)"), (3, "Anna (3)")] {
            model.count = count;
            let payload = message_payload(&model, true, &message_labels());
            assert_eq!(payload.summary, expected);
        }
        model.sender_name = "Anna  ".into();
        assert_eq!(
            message_payload(&model, true, &message_labels()).summary,
            "Anna (3)"
        );

        model.sender_name = "A&B <team>".into();
        model.count = 2;
        assert_eq!(
            message_payload(&model, true, &message_labels()).summary,
            "A&B <team> (2)"
        );
    }

    #[test]
    fn bundled_group_channel_urgent_and_hidden_preview_show_count() {
        let mut group = toast(false, false, Preview::Text("hi".into()));
        group.kind = ChatKind::Group { member_count: 4 };
        group.chat_title = "Design (EU)".into();
        group.count = 3;
        assert_eq!(
            message_payload(&group, true, &message_labels()).summary,
            "Design (EU) (3)"
        );

        let mut empty_group = group.clone();
        empty_group.chat_title = "   ".into();
        assert_eq!(
            message_payload(&empty_group, true, &message_labels()).summary,
            "(3)"
        );

        let mut channel = toast(false, false, Preview::Text("deploy".into()));
        channel.kind = ChatKind::Channel {
            team: "Platform".into(),
            channel: "Releases".into(),
        };
        channel.sender_name = "王小明".into();
        channel.count = 2;
        assert_eq!(
            message_payload(&channel, true, &message_labels()).summary,
            "王小明 (2)"
        );

        let mut urgent = toast(false, true, Preview::Text("down".into()));
        urgent.sender_name = "Anna".into();
        urgent.count = 2;
        assert_eq!(
            message_payload(&urgent, true, &message_labels()).summary,
            "Anna sent an urgent message (2)"
        );

        let mut hidden = toast(false, false, Preview::Text("secret".into()));
        hidden.sender_name = "Anna".into();
        hidden.count = 4;
        let payload = message_payload(&hidden, false, &message_labels());
        assert_eq!(payload.summary, "Anna (4)");
        assert_eq!(payload.body, "New message");
    }

    #[test]
    fn agent_and_status_change_titles_omit_message_count() {
        let mut status = toast(false, false, Preview::Text("away".into()));
        status.sender_name = "Anna".into();
        status.status_change = true;
        status.count = 3;
        assert_eq!(
            message_payload(&status, true, &message_labels()).summary,
            "Anna"
        );

        let mut agent = toast(false, false, Preview::Text("done".into()));
        agent.sender_name = "Anna".into();
        agent.agent = Some(crate::notify::stack::AgentToast {
            kind: crate::notify::stack::AgentToastKind::Proposal {
                proposal_id: "p1".into(),
            },
            header: "Agent".into(),
            title: "Draft ready".into(),
            body: "Review draft".into(),
        });
        agent.count = 2;
        assert_eq!(
            message_payload(&agent, true, &message_labels()).summary,
            "Draft ready"
        );

        agent.agent.as_mut().unwrap().title.clear();
        assert_eq!(
            message_payload(&agent, true, &message_labels()).summary,
            "Anna"
        );
    }
}
