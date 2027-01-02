use chrono::{DateTime, Utc};
use std::time::{Duration, Instant};

use app_desktop::notify::wake::Waker;
use gpui_kit::Entity;

use super::calendar_alerts::{CalendarAlert, EventTarget};
use super::rules::{ChatKind, Incoming, Preview, Stay};
use crate::app_state::AppState;

pub const MAX_VISIBLE: usize = 3;
pub const MESSAGE_DURATION: Duration = Duration::from_secs(6);
pub const MENTION_DURATION: Duration = Duration::from_secs(10);
pub const MAX_TOTAL: Duration = Duration::from_secs(20);
pub const RESUME_REMAINING: Duration = Duration::from_secs(2);
pub const SENT_DURATION: Duration = Duration::from_millis(1500);
pub const FADE_IN: Duration = Duration::from_millis(150);
pub const FAST_FADE: Duration = Duration::from_millis(150);
pub const SLOW_FADE: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Curve {
    Linear,
    EaseInCirc,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fade {
    from: f32,
    to: f32,
    start: Instant,
    duration: Duration,
    curve: Curve,
}

impl Fade {
    pub fn new(from: f32, to: f32, start: Instant, duration: Duration, curve: Curve) -> Self {
        Fade {
            from,
            to,
            start,
            duration,
            curve,
        }
    }

    #[cfg(test)]
    pub fn shown(now: Instant) -> Self {
        Fade::new(1., 1., now, Duration::ZERO, Curve::Linear)
    }

    pub fn value(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.to;
        }
        let progress = (now.saturating_duration_since(self.start).as_secs_f32()
            / self.duration.as_secs_f32())
        .clamp(0., 1.);
        let eased = match self.curve {
            Curve::Linear => progress,
            Curve::EaseInCirc => 1. - (1. - progress * progress).sqrt(),
        };
        self.from + (self.to - self.from) * eased
    }

    pub fn is_leaving(&self) -> bool {
        self.to == 0.
    }

    fn is_gone(&self, now: Instant) -> bool {
        self.is_leaving() && now.saturating_duration_since(self.start) >= self.duration
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ToastTimer {
    first_shown: Instant,
    started: Instant,
    duration: Duration,
    mention: bool,
    pub stay: Stay,
    paused: Option<Instant>,
    paused_total: Duration,
}

impl ToastTimer {
    pub fn new(now: Instant, mention: bool) -> Self {
        ToastTimer {
            first_shown: now,
            started: now,
            duration: base_duration(mention, Stay::Automatic),
            mention,
            stay: Stay::Automatic,
            paused: None,
            paused_total: Duration::ZERO,
        }
    }

    pub fn staying(self, stay: Stay) -> Self {
        ToastTimer {
            duration: base_duration(self.mention, stay),
            stay,
            ..self
        }
    }

    /// Whether it was shown for as long as it would be without a chosen time.
    fn had_its_time(&self, now: Instant) -> bool {
        self.stay != Stay::Automatic
            && self.paused.is_none()
            && (self.elapsed(now) >= base_duration(self.mention, Stay::Automatic)
                || self.age(now) >= MAX_TOTAL)
    }

    /// Takes the time chosen now, for a card that is already shown.
    fn follow(&mut self, stay: Stay, now: Instant) {
        if stay != self.stay {
            self.stay = stay;
            self.first_shown = now;
            self.paused_total = Duration::ZERO;
        }
    }

    fn age(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.first_shown)
            .saturating_sub(self.paused_total)
    }

    /// New messages keep a toast open, but not for ever.
    fn cap(&self) -> Duration {
        match self.stay {
            Stay::Automatic => MAX_TOTAL,
            Stay::Seconds(_) => self.stays_for() + MAX_TOTAL,
        }
    }

    fn stays_for(&self) -> Duration {
        base_duration(self.mention, self.stay)
    }

    pub fn restart(&mut self, now: Instant, mention: bool) {
        self.started = now;
        self.mention = mention;
        self.duration = self.stays_for();
        if self.paused.is_some() {
            self.paused = Some(now);
        }
    }

    pub fn pause(&mut self, now: Instant) {
        self.paused.get_or_insert(now);
    }

    pub fn resume(&mut self, now: Instant) {
        let left = self.duration.saturating_sub(self.elapsed(now));
        if let Some(paused_at) = self.paused.take() {
            self.paused_total += now.saturating_duration_since(paused_at);
            self.started = now;
            self.duration = match self.stay {
                Stay::Automatic => RESUME_REMAINING,
                Stay::Seconds(_) => left.max(RESUME_REMAINING),
            };
        }
    }

    fn elapsed(&self, now: Instant) -> Duration {
        self.paused
            .unwrap_or(now)
            .saturating_duration_since(self.started)
    }

    pub fn expired(&self, now: Instant) -> bool {
        if self.paused.is_some() {
            return false;
        }
        self.elapsed(now) >= self.duration || self.age(now) >= self.cap()
    }
}

pub fn base_duration(mention: bool, stay: Stay) -> Duration {
    match stay {
        Stay::Seconds(seconds) => Duration::from_secs(seconds.into()),
        Stay::Automatic if mention => MENTION_DURATION,
        Stay::Automatic => MESSAGE_DURATION,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplyState {
    Closed,
    Open,
    Sent,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentToastKind {
    Run {
        run_id: u64,
        session_id: String,
        failed: bool,
    },
    Proposal {
        proposal_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentToast {
    pub kind: AgentToastKind,
    pub header: String,
    pub title: String,
    pub body: String,
}

impl AgentToast {
    pub fn failed(&self) -> bool {
        matches!(self.kind, AgentToastKind::Run { failed: true, .. })
    }

    pub fn proposal_id(&self) -> Option<&str> {
        match &self.kind {
            AgentToastKind::Proposal { proposal_id } => Some(proposal_id),
            AgentToastKind::Run { .. } => None,
        }
    }
}

/// A reply to a channel post goes to the thread of that post, so its card must keep showing it.
#[derive(Debug, Clone, Default)]
pub struct Answering {
    /// Newer posts came meanwhile, on a card of their own or without one.
    pub newer_posts: bool,
}

/// A reaction to the message shown, given on the card.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ToastReaction {
    #[default]
    None,
    Sending,
    /// Shown large on the card before it goes, as in Teams.
    Sent(String),
    Failed,
}

/// For a screen reader: beside an open reply the card shows no sign of a reaction.
#[derive(Debug, Clone, Default)]
pub struct SentReactions {
    pub count: usize,
    /// What the last one is and whose message has it.
    pub words: String,
}

#[derive(Debug, Clone)]
pub struct ToastModel {
    pub id: u64,
    pub conversation_id: String,
    pub message_id: String,
    /// When the message shown was sent. `None` for a toast that shows no message.
    pub message_at: Option<DateTime<Utc>>,
    pub kind: ChatKind,
    pub chat_title: String,
    pub sender_id: Option<String>,
    pub sender_name: String,
    pub preview: Preview,
    pub mentions_me: bool,
    pub count: u32,
    pub timer: ToastTimer,
    pub reply: ReplyState,
    pub reply_text: String,
    /// Incremented on each reply submission so late completions cannot overwrite a newer attempt.
    pub reply_attempt: u64,
    /// The card stays as it is when a retry fails too, so a screen reader needs the number.
    pub reply_failures: usize,
    pub sent_reactions: SentReactions,
    /// Original card ID for a recovery card, so a retry's success only clears its own recovery cards.
    pub reply_origin: Option<u64>,
    /// Set from opening the reply field of a channel post until it is closed. Stays when newer
    /// posts came meanwhile: the card still shows the old one, and its reply can be opened again.
    pub answering: Option<Answering>,
    pub reaction: ToastReaction,
    pub hovered: bool,
    pub time: String,
    pub queued: bool,
    pub dismissed: bool,
    pub fade: Fade,
    pub agent: Option<AgentToast>,
    pub status_change: bool,
    /// An invitation, update or cancellation: a click opens the event.
    pub event: Option<EventTarget>,
    /// A local message reminder that came due: no reply, never bundled with new messages.
    pub reminder: bool,
    pub urgent: bool,
    /// When true, the Linux desktop notification service plays its alert sound instead of Teams.
    pub os_sound: bool,
    /// Set for a message of an org the window does not show; clicking switches to that org.
    pub org: Option<app_base::orgs::Org>,
    /// The loaded org whose state the message came from, when the window does not show it.
    pub source: Option<Entity<AppState>>,
    /// The account of a message from an org that is not open. Such a message has no `source`.
    pub watched_by: Option<Entity<AppState>>,
}

impl ToastModel {
    /// A message of an org that only its watch keeps live: nothing here can reply or mark it read.
    pub fn watched(&self) -> bool {
        self.org.is_some() && self.source.is_none()
    }

    /// Reply and "Mark as read" need a message in a chat that this app can write to.
    pub fn has_message_buttons(&self) -> bool {
        !self.status_change && !self.reminder && !self.watched()
    }

    pub fn holds_open(&self) -> bool {
        self.reply != ReplyState::Closed
            || matches!(
                self.reaction,
                ToastReaction::Sending | ToastReaction::Sent(_)
            )
    }

    pub fn open_reply(&mut self, now: Instant) {
        self.reply = ReplyState::Open;
        self.timer.pause(now);
        if matches!(self.kind, ChatKind::Channel { .. }) {
            self.answering.get_or_insert_default();
        }
    }

    pub fn close_reply(&mut self) {
        self.reply = ReplyState::Closed;
        self.reply_text.clear();
        self.answering.take_if(|answering| !answering.newer_posts);
        self.hovered = false;
    }

    pub fn opacity(&self, now: Instant) -> f32 {
        self.fade.value(now)
    }

    pub fn is_leaving(&self) -> bool {
        self.fade.is_leaving()
    }

    pub fn fade_back_in(&mut self, now: Instant, duration: Duration) {
        self.fade = Fade::new(self.opacity(now), 1., now, duration, Curve::Linear);
    }

    fn is_of_chat(&self, source: Option<&Entity<AppState>>, conversation_id: &str) -> bool {
        self.conversation_id == conversation_id && self.source.as_ref() == source
    }

    pub fn takes_new_messages(&self) -> bool {
        self.agent.is_none()
            && !self.status_change
            && !self.reminder
            && !self.watched()
            && self.answering.is_none()
            && !matches!(self.reaction, ToastReaction::Sent(_))
            && !self.dismissed
            && !self.is_leaving()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PushOutcome {
    pub id: u64,
    pub bundled: bool,
    pub became_mention: bool,
}

impl PushOutcome {
    pub fn plays_sound(self, throttle_allows: bool) -> bool {
        self.became_mention || (!self.bundled && throttle_allows)
    }
}

#[derive(Default)]
pub struct ToastStack {
    toasts: Vec<ToastModel>,
    next_id: u64,
    waker: Option<Waker>,
    /// For the toasts that come from now on.
    pub stay: Stay,
}

impl ToastStack {
    /// A stack whose new toasts wake `waker`'s loop.
    pub fn waking(waker: Waker) -> Self {
        ToastStack {
            waker: Some(waker),
            ..ToastStack::default()
        }
    }

    /// A new toast needs the notification center's fast tick; wake it if it sleeps.
    fn add(&mut self, mut toast: ToastModel) {
        toast.timer = toast.timer.staying(self.stay);
        self.toasts.push(toast);
        if let Some(waker) = &self.waker {
            waker.wake();
        }
    }

    pub fn note_newer_post(&mut self, source: Option<&Entity<AppState>>, incoming: &Incoming) {
        self.toasts
            .iter_mut()
            .filter(|toast| toast.is_of_chat(source, &incoming.conversation_id))
            // A tag mention is told late: it can be older than the post that is answered.
            .filter(|toast| {
                toast
                    .message_at
                    .is_none_or(|answered| answered <= incoming.created_at)
            })
            .filter_map(|toast| toast.answering.as_mut())
            .for_each(|answering| answering.newer_posts = true);
    }

    #[cfg(test)]
    fn push(&mut self, incoming: &Incoming, now: Instant) -> PushOutcome {
        self.push_from(None, incoming, now)
    }

    /// Two accounts can be in the same chat. Each has a card of its own, as a reply goes out from
    /// the account of the card.
    pub fn push_from(
        &mut self,
        source: Option<&Entity<AppState>>,
        incoming: &Incoming,
        now: Instant,
    ) -> PushOutcome {
        self.note_newer_post(source, incoming);
        // The newest card: an older one of the same channel may have been kept for a reply.
        if let Some(existing) = self.toasts.iter_mut().rfind(|toast| {
            toast.takes_new_messages() && toast.is_of_chat(source, &incoming.conversation_id)
        }) {
            let became_mention = incoming.mentions_me && !existing.mentions_me;
            existing.count += 1;
            existing.mentions_me |= incoming.mentions_me;
            // A tag mention is shown late: it counts, but does not replace a newer message.
            if existing
                .message_at
                .is_none_or(|shown| shown <= incoming.created_at)
            {
                existing.message_id = incoming.message_id.clone();
                if existing.reaction == ToastReaction::Failed {
                    existing.reaction = ToastReaction::None;
                }
                existing.message_at = Some(incoming.created_at);
                existing.sender_id = incoming.sender_id.clone();
                existing.sender_name = incoming.sender_name.clone();
                existing.preview = incoming.preview.clone();
                existing.urgent = incoming.is_urgent();
            }
            let mention = existing.mentions_me;
            existing.timer.follow(self.stay, now);
            existing.timer.restart(now, mention);
            return PushOutcome {
                id: existing.id,
                bundled: true,
                became_mention,
            };
        }
        let id = self.push_card(incoming, now);
        if let Some(card) = self.get_mut(id) {
            card.source = source.cloned();
        }
        PushOutcome {
            id,
            bundled: false,
            became_mention: false,
        }
    }

    /// Shows a card that was handed to the system, which did not take it.
    pub fn put_back(&mut self, card: ToastModel, now: Instant) {
        let queued = self.toasts.len() >= MAX_VISIBLE;
        self.add(ToastModel {
            timer: ToastTimer::new(now, card.timer.mention),
            queued,
            fade: Fade::new(0., 1., now, FADE_IN, Curve::Linear),
            ..card
        });
    }

    /// A message whose reply could not be sent, with the text ready to send again. It has a card
    /// of its own: a retry answers this message, whatever else came.
    pub fn push_unsent_reply(&mut self, incoming: &Incoming, text: String, now: Instant) -> u64 {
        let id = self.push_card(incoming, now);
        if let Some(card) = self.get_mut(id) {
            card.reply = ReplyState::Failed;
            card.reply_origin = Some(id);
            card.reply_text = text;
            // Nobody counted the posts that came to the channel before this card.
            card.answering = Some(Answering {
                newer_posts: matches!(card.kind, ChatKind::Channel { .. }),
            });
        }
        id
    }

    /// The reply submitted on `sent` did not go out. Its text goes back to the card, or to a card of
    /// its own when the card is gone, leaving, owned by a newer submission, or taken by a newer
    /// channel post.
    pub fn keep_unsent_reply(&mut self, sent: ToastModel, now: Instant) {
        let is_channel = matches!(sent.kind, ChatKind::Channel { .. });
        if let Some(card) = self.get_mut(sent.id)
            && !card.dismissed
            && !card.is_leaving()
        {
            if card.reply_attempt == sent.reply_attempt
                && (!is_channel || card.message_id == sent.message_id)
            {
                card.reply = ReplyState::Failed;
                card.reply_failures += 1;
                card.reply_text = sent.reply_text;
                if is_channel {
                    // Posts that came while the field was closed were not counted.
                    card.answering
                        .get_or_insert(Answering { newer_posts: true });
                }
                return;
            }
            if card.reply == ReplyState::Sent
                && card.reply_text == sent.reply_text
                && (!is_channel || card.message_id == sent.message_id)
            {
                return;
            }
        }
        self.next_id += 1;
        let queued = self.toasts.len() >= MAX_VISIBLE;
        let origin = sent.reply_origin.unwrap_or(sent.id);
        self.add(ToastModel {
            id: self.next_id,
            timer: ToastTimer::new(now, sent.mentions_me),
            reply: ReplyState::Failed,
            reply_attempt: 0,
            reply_failures: 0,
            sent_reactions: SentReactions::default(),
            reply_origin: Some(origin),
            answering: Some(Answering {
                newer_posts: is_channel,
            }),
            reaction: ToastReaction::None,
            hovered: false,
            queued,
            dismissed: false,
            fade: Fade::new(0., 1., now, FADE_IN, Curve::Linear),
            ..sent
        });
    }

    /// Removes failed recovery cards spawned from `origin_id` for the same post and `text` once a retry succeeds.
    pub fn clear_failed_replies_matching(
        &mut self,
        keep_id: u64,
        origin_id: u64,
        message_id: Option<&str>,
        text: &str,
    ) -> Vec<u64> {
        let mut removed = Vec::new();
        self.toasts.retain(|card| {
            let matches = card.id != keep_id
                && card.reply == ReplyState::Failed
                && card.reply_origin == Some(origin_id)
                && card.reply_text == text
                && message_id.is_none_or(|id| card.message_id == id);
            if matches {
                removed.push(card.id);
            }
            !matches
        });
        removed
    }

    fn push_card(&mut self, incoming: &Incoming, now: Instant) -> u64 {
        self.next_id += 1;
        let queued = self.toasts.len() >= MAX_VISIBLE;
        self.add(ToastModel {
            id: self.next_id,
            conversation_id: incoming.conversation_id.clone(),
            message_id: incoming.message_id.clone(),
            message_at: Some(incoming.created_at),
            kind: incoming.kind.clone(),
            chat_title: incoming.chat_title.clone(),
            sender_id: incoming.sender_id.clone(),
            sender_name: incoming.sender_name.clone(),
            preview: incoming.preview.clone(),
            mentions_me: incoming.mentions_me,
            count: 1,
            timer: ToastTimer::new(now, incoming.mentions_me),
            reply: ReplyState::Closed,
            reply_text: String::new(),
            reply_attempt: 0,
            reply_failures: 0,
            sent_reactions: SentReactions::default(),
            reply_origin: None,
            answering: None,
            reaction: ToastReaction::None,
            hovered: false,
            time: String::new(),
            queued,
            dismissed: false,
            fade: Fade::new(0., 1., now, FADE_IN, Curve::Linear),
            agent: None,
            status_change: false,
            event: None,
            reminder: false,
            urgent: incoming.is_urgent(),
            os_sound: false,
            org: None,
            source: None,
            watched_by: None,
        });
        self.next_id
    }

    pub fn push_agent(
        &mut self,
        agent: AgentToast,
        conversation_id: &str,
        message_id: &str,
        now: Instant,
    ) -> u64 {
        self.next_id += 1;
        let queued = self.toasts.len() >= MAX_VISIBLE;
        self.add(ToastModel {
            id: self.next_id,
            conversation_id: conversation_id.to_owned(),
            message_id: message_id.to_owned(),
            message_at: None,
            kind: ChatKind::Direct,
            chat_title: String::new(),
            sender_id: None,
            sender_name: String::new(),
            preview: Preview::Text(agent.body.clone()),
            mentions_me: false,
            count: 1,
            timer: ToastTimer::new(now, true),
            reply: ReplyState::Closed,
            reply_text: String::new(),
            reply_attempt: 0,
            reply_failures: 0,
            sent_reactions: SentReactions::default(),
            reply_origin: None,
            answering: None,
            reaction: ToastReaction::None,
            hovered: false,
            time: String::new(),
            queued,
            dismissed: false,
            fade: Fade::new(0., 1., now, FADE_IN, Curve::Linear),
            agent: Some(agent),
            status_change: false,
            event: None,
            reminder: false,
            urgent: false,
            os_sound: false,
            org: None,
            source: None,
            watched_by: None,
        });
        self.next_id
    }

    pub fn push_status_change(
        &mut self,
        user_id: &str,
        name: &str,
        text: &str,
        conversation_id: &str,
        now: Instant,
    ) -> u64 {
        self.next_id += 1;
        let queued = self.toasts.len() >= MAX_VISIBLE;
        self.add(ToastModel {
            id: self.next_id,
            conversation_id: conversation_id.to_owned(),
            message_id: String::new(),
            message_at: None,
            kind: ChatKind::Direct,
            chat_title: name.to_owned(),
            sender_id: Some(user_id.to_owned()),
            sender_name: name.to_owned(),
            preview: Preview::Text(text.to_owned()),
            mentions_me: false,
            count: 1,
            timer: ToastTimer::new(now, false),
            reply: ReplyState::Closed,
            reply_text: String::new(),
            reply_attempt: 0,
            reply_failures: 0,
            sent_reactions: SentReactions::default(),
            reply_origin: None,
            answering: None,
            reaction: ToastReaction::None,
            hovered: false,
            time: String::new(),
            queued,
            dismissed: false,
            fade: Fade::new(0., 1., now, FADE_IN, Curve::Linear),
            agent: None,
            status_change: true,
            event: None,
            reminder: false,
            urgent: false,
            os_sound: false,
            org: None,
            source: None,
            watched_by: None,
        });
        self.next_id
    }

    /// Shown like a status change: a title, a text and no buttons.
    pub fn push_calendar_alert(&mut self, alert: &CalendarAlert, now: Instant) -> u64 {
        let sender_id = alert.sender_id.as_deref().unwrap_or_default();
        let id = self.push_status_change(sender_id, &alert.title, &alert.text, "", now);
        if let Some(model) = self.get_mut(id) {
            model.sender_id.clone_from(&alert.sender_id);
            model.event = Some(alert.target.clone());
        }
        id
    }

    /// A message whose local reminder came due, shown like the message it points at.
    pub fn push_reminder(&mut self, incoming: &Incoming, now: Instant) -> u64 {
        self.next_id += 1;
        let queued = self.toasts.len() >= MAX_VISIBLE;
        self.add(ToastModel {
            answering: None,
            reaction: ToastReaction::None,
            message_at: None,
            id: self.next_id,
            conversation_id: incoming.conversation_id.clone(),
            message_id: incoming.message_id.clone(),
            kind: incoming.kind.clone(),
            chat_title: incoming.chat_title.clone(),
            sender_id: incoming.sender_id.clone(),
            sender_name: incoming.sender_name.clone(),
            preview: incoming.preview.clone(),
            mentions_me: false,
            count: 1,
            timer: ToastTimer::new(now, true),
            reply: ReplyState::Closed,
            reply_text: String::new(),
            reply_attempt: 0,
            reply_failures: 0,
            sent_reactions: SentReactions::default(),
            reply_origin: None,
            hovered: false,
            time: String::new(),
            queued,
            dismissed: false,
            fade: Fade::new(0., 1., now, FADE_IN, Curve::Linear),
            agent: None,
            status_change: false,
            event: None,
            reminder: true,
            urgent: false,
            os_sound: false,
            org: None,
            source: None,
            watched_by: None,
        });
        self.next_id
    }

    /// A chat message from an org that is not open. No quick reply: the open org's engine cannot send there.
    pub fn push_org_message(
        &mut self,
        message: &crate::org_watch::OrgMessage,
        now: Instant,
    ) -> u64 {
        self.next_id += 1;
        let queued = self.toasts.len() >= MAX_VISIBLE;
        self.add(ToastModel {
            id: self.next_id,
            conversation_id: message.conversation_id.clone(),
            message_id: message.message_id.clone(),
            message_at: None,
            kind: if message.direct {
                ChatKind::Direct
            } else {
                ChatKind::Group { member_count: 0 }
            },
            chat_title: message.chat_title.clone(),
            sender_id: None,
            sender_name: message.sender_name.clone(),
            preview: Preview::Text(message.preview.clone()),
            mentions_me: false,
            count: 1,
            timer: ToastTimer::new(now, false),
            reply: ReplyState::Closed,
            reply_text: String::new(),
            reply_attempt: 0,
            reply_failures: 0,
            sent_reactions: SentReactions::default(),
            reply_origin: None,
            answering: None,
            reaction: ToastReaction::None,
            hovered: false,
            time: String::new(),
            queued,
            dismissed: false,
            fade: Fade::new(0., 1., now, FADE_IN, Curve::Linear),
            agent: None,
            status_change: false,
            event: None,
            reminder: false,
            urgent: false,
            os_sound: false,
            org: Some(message.org.clone()),
            source: None,
            watched_by: None,
        });
        self.next_id
    }

    pub fn get(&self, id: u64) -> Option<&ToastModel> {
        self.toasts.iter().find(|toast| toast.id == id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut ToastModel> {
        self.toasts.iter_mut().find(|toast| toast.id == id)
    }

    pub fn remove(&mut self, id: u64) -> Option<ToastModel> {
        let index = self.toasts.iter().position(|toast| toast.id == id)?;
        Some(self.toasts.remove(index))
    }

    pub fn remove_conversation(&mut self, conversation_id: &str) -> Vec<u64> {
        let matches =
            |toast: &ToastModel| toast.agent.is_none() && toast.conversation_id == conversation_id;
        let ids: Vec<u64> = self
            .toasts
            .iter()
            .filter(|toast| matches(toast))
            .map(|toast| toast.id)
            .collect();
        self.toasts.retain(|toast| !matches(toast));
        ids
    }

    pub fn visible(&self) -> &[ToastModel] {
        let shown = self
            .toasts
            .iter()
            .position(|toast| toast.queued)
            .unwrap_or(self.toasts.len());
        &self.toasts[..shown]
    }

    pub fn queued_count(&self) -> usize {
        self.toasts.len() - self.visible().len()
    }

    pub fn promote(&mut self, now: Instant, fade_in: Duration) {
        for toast in self.toasts.iter_mut().take(MAX_VISIBLE) {
            if toast.queued {
                toast.queued = false;
                toast.timer = ToastTimer::new(now, toast.mentions_me).staying(self.stay);
                toast.fade = Fade::new(0., 1., now, fade_in, Curve::Linear);
            }
        }
    }

    pub fn fade_out(&mut self, id: u64, now: Instant, duration: Duration) {
        if let Some(toast) = self.get_mut(id)
            && !toast.is_leaving()
        {
            toast.fade = Fade::new(toast.opacity(now), 0., now, duration, Curve::EaseInCirc);
        }
    }

    pub fn dismiss(&mut self, id: u64, now: Instant, duration: Duration) {
        let Some(index) = self.toasts.iter().position(|toast| toast.id == id) else {
            return;
        };
        if self.toasts[index].queued {
            self.toasts.remove(index);
            return;
        }
        let toast = &mut self.toasts[index];
        if !toast.dismissed {
            toast.dismissed = true;
            toast.hovered = false;
            toast.fade = Fade::new(toast.opacity(now), 0., now, duration, Curve::Linear);
        }
    }

    pub fn restore(&mut self, now: Instant, duration: Duration) {
        for toast in self
            .toasts
            .iter_mut()
            .filter(|toast| toast.is_leaving() && !toast.dismissed)
        {
            toast.fade_back_in(now, duration);
        }
    }

    pub fn any_hovered(&self) -> bool {
        self.toasts.iter().any(|toast| toast.hovered)
    }

    pub fn ids(&self) -> Vec<u64> {
        self.toasts.iter().map(|toast| toast.id).collect()
    }

    pub fn gone(&self, now: Instant) -> Vec<u64> {
        self.toasts
            .iter()
            .filter(|toast| toast.fade.is_gone(now))
            .map(|toast| toast.id)
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.toasts.is_empty()
    }

    /// The toasts to take away now. While others wait for a place, the first ones make room as
    /// soon as they were shown for their usual time.
    pub fn expired(&self, now: Instant) -> Vec<u64> {
        let leaving = self.visible().iter().filter(|toast| toast.is_leaving());
        let mut wanted = self.queued_count().saturating_sub(leaving.count());
        let mut expired = Vec::new();
        for toast in &self.toasts {
            if toast.queued || toast.is_leaving() || toast.holds_open() {
                continue;
            }
            let makes_room = wanted > 0 && toast.timer.had_its_time(now);
            if makes_room || toast.timer.expired(now) {
                expired.push(toast.id);
                wanted = wanted.saturating_sub(1);
            }
        }
        expired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn incoming(conversation: &str, mention: bool) -> Incoming {
        Incoming {
            conversation_id: conversation.into(),
            message_id: "m".into(),
            kind: ChatKind::Direct,
            chat_title: "Chat".into(),
            sender_id: None,
            sender_name: "Mara".into(),
            preview: Preview::Text("Hello".into()),
            mentions_me: mention,
            everyone_only: false,
            mentions_everyone: false,
            muted: false,
            signals: Default::default(),
            chat: Default::default(),
            created_at: chrono::Utc::now(),
            importance: Default::default(),
        }
    }

    #[test]
    fn an_older_message_that_comes_late_counts_but_keeps_the_newer_one_shown() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let mut newer = incoming("channel", true);
        newer.message_id = "newer".into();
        let mut older = incoming("channel", false);
        older.message_id = "older".into();
        older.created_at = newer.created_at - chrono::TimeDelta::seconds(2);
        let id = stack.push(&newer, now).id;
        assert!(stack.push(&older, now).bundled);
        let toast = stack.get_mut(id).unwrap();
        assert_eq!((toast.message_id.as_str(), toast.count), ("newer", 2));
    }

    #[test]
    fn an_older_post_that_comes_late_is_not_newer_than_the_answered_one() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let answered = incoming("channel", true);
        let id = stack.push(&answered, now).id;
        stack.get_mut(id).unwrap().answering = Some(Answering::default());
        let newer_posts = |stack: &mut ToastStack, seconds: i64| {
            let mut post = incoming("channel", false);
            post.created_at = answered.created_at + chrono::TimeDelta::seconds(seconds);
            stack.note_newer_post(None, &post);
            let toast = stack.get_mut(id).unwrap();
            toast.answering.as_ref().unwrap().newer_posts
        };
        assert!(!newer_posts(&mut stack, -2));
        assert!(newer_posts(&mut stack, 2));
    }

    #[test]
    fn only_a_message_of_a_watched_org_is_watched() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let own = stack.push(&incoming("a", false), now).id;
        let message = crate::org_watch::OrgMessage {
            org: app_base::orgs::Org {
                id: "bbbb-02".into(),
                name: "Fabrikam".into(),
                guest: true,
                member: false,
            },
            conversation_id: "b".into(),
            message_id: "m".into(),
            chat_title: "Chat".into(),
            sender_name: "Mara".into(),
            preview: "Hello".into(),
            direct: true,
        };
        let watched = stack.push_org_message(&message, now);
        assert!(!stack.get(own).unwrap().watched());
        assert!(stack.get(watched).unwrap().watched());
        assert!(!stack.get(watched).unwrap().takes_new_messages());
    }

    #[test]
    fn same_chat_bundles_into_one_toast_with_counter() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let first = stack.push(&incoming("a", false), now);
        let second = stack.push(&incoming("a", false), now + Duration::from_secs(2));
        assert!(!first.bundled);
        assert!(second.bundled);
        assert_eq!(first.id, second.id);
        assert_eq!(stack.get(first.id).unwrap().count, 2);
        assert_eq!(stack.visible().len(), 1);
    }

    #[test]
    fn a_message_never_bundles_into_a_dismissed_toast() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let first = stack.push(&incoming("a", false), now);
        stack.dismiss(first.id, now, Duration::from_millis(150));
        let second = stack.push(&incoming("a", false), now);
        assert!(!second.bundled);
        assert_ne!(first.id, second.id);
    }

    #[test]
    fn bundling_restarts_timer() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let id = stack.push(&incoming("a", false), now).id;
        stack.push(&incoming("a", false), now + Duration::from_secs(5));
        assert!(stack.expired(now + Duration::from_secs(7)).is_empty());
        assert_eq!(stack.expired(now + Duration::from_secs(11)), vec![id]);
    }

    #[test]
    fn mention_in_burst_upgrades_and_plays_sound() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        stack.push(&incoming("a", false), now);
        let outcome = stack.push(&incoming("a", true), now);
        assert!(outcome.became_mention);
        assert!(outcome.plays_sound(false));
        assert!(stack.get(outcome.id).unwrap().mentions_me);
        let again = stack.push(&incoming("a", true), now);
        assert!(!again.plays_sound(true));
    }

    #[test]
    fn only_first_of_burst_plays_sound() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        assert!(stack.push(&incoming("a", false), now).plays_sound(true));
        assert!(!stack.push(&incoming("a", false), now).plays_sound(true));
        assert!(!stack.push(&incoming("b", false), now).plays_sound(false));
    }

    fn visible_chats(stack: &ToastStack) -> Vec<&str> {
        stack
            .visible()
            .iter()
            .map(|toast| toast.conversation_id.as_str())
            .collect()
    }

    #[test]
    fn shows_first_three_and_queues_the_rest() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        for chat in ["a", "b", "c", "d", "e"] {
            stack.push(&incoming(chat, false), now);
        }
        assert_eq!(visible_chats(&stack), ["a", "b", "c"]);
        assert_eq!(stack.queued_count(), 2);
    }

    #[test]
    fn queued_toast_starts_its_timer_when_promoted() {
        let mut stack = ToastStack::default();
        let start = Instant::now();
        let ids: Vec<u64> = ["a", "b", "c", "d"]
            .into_iter()
            .map(|chat| stack.push(&incoming(chat, false), start).id)
            .collect();
        let later = start + Duration::from_secs(30);
        assert!(!stack.expired(later).contains(&ids[3]));
        stack.remove(ids[0]);
        stack.promote(later, FADE_IN);
        assert_eq!(visible_chats(&stack), ["b", "c", "d"]);
        assert!(
            !stack
                .expired(later + Duration::from_secs(5))
                .contains(&ids[3])
        );
        assert!(
            stack
                .expired(later + Duration::from_secs(6))
                .contains(&ids[3])
        );
    }

    #[test]
    fn slow_fade_stays_visible_then_drops_and_is_gone() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let id = stack.push(&incoming("a", false), now).id;
        let hide_at = now + Duration::from_secs(6);
        stack.fade_out(id, hide_at, SLOW_FADE);
        let toast = stack.get(id).unwrap();
        assert!(toast.opacity(hide_at + Duration::from_secs(2)) > 0.8);
        assert!(stack.gone(hide_at + Duration::from_secs(3)).is_empty());
        assert_eq!(stack.gone(hide_at + SLOW_FADE), vec![id]);
    }

    #[test]
    fn restore_brings_a_fading_toast_back() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let id = stack.push(&incoming("a", false), now).id;
        stack.fade_out(id, now, SLOW_FADE);
        stack.restore(now + Duration::from_secs(3), FAST_FADE);
        let toast = stack.get(id).unwrap();
        assert!(!toast.is_leaving());
        assert_eq!(toast.opacity(now + Duration::from_secs(4)), 1.);
        assert!(stack.gone(now + Duration::from_secs(10)).is_empty());
    }

    #[test]
    fn hiding_a_queued_toast_drops_it_at_once() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let ids: Vec<u64> = ["a", "b", "c", "d"]
            .into_iter()
            .map(|chat| stack.push(&incoming(chat, false), now).id)
            .collect();
        stack.dismiss(ids[3], now, FAST_FADE);
        assert!(stack.get(ids[3]).is_none());
        assert_eq!(stack.queued_count(), 0);
    }

    #[test]
    fn dismiss_cuts_a_slow_fade_short_and_hover_does_not_undo_it() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let id = stack.push(&incoming("a", false), now).id;
        stack.fade_out(id, now, SLOW_FADE);
        stack.dismiss(id, now + Duration::from_secs(1), FAST_FADE);
        stack.restore(now + Duration::from_millis(1050), FAST_FADE);
        assert_eq!(stack.gone(now + Duration::from_millis(1150)), vec![id]);
    }

    #[test]
    fn mention_lasts_ten_seconds() {
        let now = Instant::now();
        let timer = ToastTimer::new(now, true);
        assert!(!timer.expired(now + Duration::from_secs(9)));
        assert!(timer.expired(now + Duration::from_secs(10)));
    }

    #[test]
    fn hard_cap_beats_restarts() {
        let mut stack = ToastStack::default();
        let start = Instant::now();
        let id = stack.push(&incoming("a", false), start).id;
        for second in [5, 10, 15, 19] {
            stack.push(&incoming("a", false), start + Duration::from_secs(second));
        }
        assert!(stack.expired(start + Duration::from_secs(19)).is_empty());
        assert_eq!(stack.expired(start + Duration::from_secs(20)), vec![id]);
    }

    #[test]
    fn pause_stops_expiry_and_resume_leaves_two_seconds() {
        let now = Instant::now();
        let mut timer = ToastTimer::new(now, false);
        timer.pause(now + Duration::from_secs(1));
        assert!(!timer.expired(now + Duration::from_secs(60)));
        let resumed = now + Duration::from_secs(60);
        timer.resume(resumed);
        assert!(!timer.expired(resumed + Duration::from_millis(1900)));
        assert!(timer.expired(resumed + Duration::from_secs(2)));
    }

    #[test]
    fn a_chosen_time_counts_for_every_toast_and_survives_a_pause() {
        let now = Instant::now();
        let after = |seconds| now + Duration::from_secs(seconds);
        for mention in [false, true] {
            let mut stack = ToastStack {
                stay: Stay::Seconds(60),
                ..Default::default()
            };
            let id = stack.push(&incoming("a", mention), now).id;
            assert!(stack.expired(after(59)).is_empty());
            assert_eq!(stack.expired(after(60)), vec![id]);
            let timer = &mut stack.get_mut(id).unwrap().timer;
            timer.pause(after(10));
            timer.resume(after(100));
            assert!(stack.expired(after(149)).is_empty());
            assert_eq!(stack.expired(after(150)), vec![id]);
            stack.push(&incoming("a", mention), after(149));
            assert!(stack.expired(after(169)).is_empty());
            assert_eq!(stack.expired(after(170)), vec![id]);
        }
    }

    #[test]
    fn a_shorter_time_starts_with_the_next_message() {
        let now = Instant::now();
        let after = |seconds| now + Duration::from_secs(seconds);
        let mut stack = ToastStack {
            stay: Stay::Seconds(300),
            ..Default::default()
        };
        let id = stack.push(&incoming("a", false), now).id;
        stack.stay = Stay::Seconds(5);
        stack.push(&incoming("a", false), after(60));
        assert!(stack.expired(after(64)).is_empty());
        assert_eq!(stack.expired(after(65)), vec![id]);
    }

    #[test]
    fn a_long_time_makes_nobody_wait() {
        let now = Instant::now();
        let after = |seconds| now + Duration::from_secs(seconds);
        let mut stack = ToastStack {
            stay: Stay::Seconds(300),
            ..Default::default()
        };
        let first = stack.push(&incoming("a", false), now).id;
        for chat in ["b", "c"] {
            stack.push(&incoming(chat, false), now);
        }
        assert!(stack.expired(after(30)).is_empty());
        stack.push(&incoming("d", true), after(30));
        assert_eq!(stack.expired(after(30)), vec![first]);
        // New messages in the same chat keep nobody waiting for long either.
        stack.push(&incoming("a", false), after(30));
        assert_eq!(stack.expired(after(30)), vec![first]);
        stack.fade_out(first, after(30), FAST_FADE);
        assert!(stack.expired(after(30)).is_empty());
    }

    #[test]
    fn open_reply_field_holds_toast() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let id = stack.push(&incoming("a", false), now).id;
        stack.get_mut(id).unwrap().reply = ReplyState::Open;
        assert!(stack.expired(now + Duration::from_secs(60)).is_empty());
    }

    fn channel_post(message_id: &str) -> Incoming {
        Incoming {
            message_id: message_id.into(),
            kind: ChatKind::Channel {
                team: "Team".into(),
                channel: "General".into(),
            },
            ..incoming("channel", false)
        }
    }

    #[test]
    fn every_unsent_reply_keeps_its_own_post() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let newest = stack.push(&channel_post("newest"), now).id;
        let second = stack.push_unsent_reply(&channel_post("b"), "To b".into(), now);
        let first = stack.push_unsent_reply(&channel_post("a"), "To a".into(), now);
        stack.push(&channel_post("later"), now);
        for (id, post, text) in [
            (newest, "later", ""),
            (first, "a", "To a"),
            (second, "b", "To b"),
        ] {
            let card = stack.get(id).unwrap();
            assert_eq!(
                (card.message_id.as_str(), card.reply_text.as_str()),
                (post, text)
            );
        }
    }

    #[test]
    fn a_reply_that_fails_after_its_field_was_closed_stays_with_its_post() {
        for newer_post in [false, true] {
            let mut stack = ToastStack::default();
            let now = Instant::now();
            let id = stack.push(&channel_post("a"), now).id;
            let card = stack.get_mut(id).unwrap();
            card.open_reply(now);
            card.reply_text = "To a".into();
            let sent = card.clone();
            card.close_reply();
            if newer_post {
                assert_eq!(stack.push(&channel_post("b"), now).id, id);
            }
            stack.keep_unsent_reply(sent, now);
            stack.push(&channel_post("c"), now);
            let failed: Vec<_> = stack
                .visible()
                .iter()
                .filter(|card| card.reply == ReplyState::Failed)
                .map(|card| (card.message_id.as_str(), card.reply_text.as_str()))
                .collect();
            assert_eq!(failed, [("a", "To a")], "newer post: {newer_post}");
        }
    }

    #[test]
    fn a_failed_reply_creates_a_recovery_card_when_original_card_is_gone_or_leaving() {
        for remove_card in [true, false] {
            let mut stack = ToastStack::default();
            let now = Instant::now();
            let id = stack.push(&incoming("chat", false), now).id;
            let card = stack.get_mut(id).unwrap();
            card.open_reply(now);
            card.reply_attempt += 1;
            card.reply_text = "Keep me".into();
            let sent = card.clone();
            if remove_card {
                stack.remove(id);
            } else {
                stack.dismiss(id, now, FAST_FADE);
            }
            stack.keep_unsent_reply(sent, now);
            let recovered: Vec<_> = stack
                .visible()
                .iter()
                .filter(|card| {
                    card.reply == ReplyState::Failed && !card.dismissed && !card.is_leaving()
                })
                .map(|card| card.reply_text.as_str())
                .collect();
            assert_eq!(recovered, ["Keep me"], "remove_card: {remove_card}");
        }
    }

    #[test]
    fn overlapping_failed_submissions_on_the_same_card_keep_both_texts() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let id = stack.push(&channel_post("a"), now).id;
        let card = stack.get_mut(id).unwrap();
        card.open_reply(now);
        card.reply_attempt += 1;
        card.reply_text = "First".into();
        let first = card.clone();
        card.reply_attempt += 1;
        card.reply_text = "Second".into();
        let second = card.clone();

        stack.keep_unsent_reply(second, now);
        stack.keep_unsent_reply(first, now);

        let mut failed: Vec<_> = stack
            .visible()
            .iter()
            .filter(|card| card.reply == ReplyState::Failed)
            .map(|card| (card.message_id.as_str(), card.reply_text.as_str()))
            .collect();
        failed.sort();
        assert_eq!(failed, [("a", "First"), ("a", "Second")]);

        // A late failure of an earlier retry for the same text does not create a false failure
        // once a newer retry has already succeeded.
        let mut stack = ToastStack::default();
        let id = stack.push(&channel_post("a"), now).id;
        let card = stack.get_mut(id).unwrap();
        card.reply = ReplyState::Failed;
        card.reply_attempt = 1;
        card.reply_text = "Same".into();
        let attempt_one = card.clone();
        card.reply_attempt = 2;
        card.reply = ReplyState::Sent;

        stack.keep_unsent_reply(attempt_one, now);
        assert_eq!(stack.visible().len(), 1);
        assert_eq!(stack.get(id).unwrap().reply, ReplyState::Sent);
    }

    #[test]
    fn a_new_channel_post_does_not_replace_the_one_being_answered() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let answered = stack.push(&channel_post("first"), now).id;
        stack.get_mut(answered).unwrap().open_reply(now);
        let newer = stack.push(&channel_post("second"), now);
        assert!(!newer.bundled);
        assert_eq!(stack.push(&channel_post("third"), now).id, newer.id);
        let toast = stack.get(answered).unwrap();
        assert_eq!((toast.message_id.as_str(), toast.count), ("first", 1));

        stack.get_mut(answered).unwrap().close_reply();
        assert_eq!(stack.push(&channel_post("fourth"), now).id, newer.id);
        assert_eq!(stack.get(newer.id).unwrap().message_id, "fourth");

        let toast = stack.get_mut(answered).unwrap();
        toast.open_reply(now);
        assert!(toast.answering.as_ref().unwrap().newer_posts);
    }

    #[test]
    fn a_closed_reply_without_newer_posts_lets_the_card_take_the_next_one() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let id = stack.push(&channel_post("first"), now).id;
        let toast = stack.get_mut(id).unwrap();
        toast.open_reply(now);
        toast.close_reply();
        assert!(stack.push(&channel_post("second"), now).bundled);
        let toast = stack.get_mut(id).unwrap();
        toast.open_reply(now);
        assert!(!toast.answering.as_ref().unwrap().newer_posts);
    }

    #[test]
    fn a_chat_being_answered_still_shows_its_newest_message() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let id = stack.push(&incoming("a", false), now).id;
        stack.get_mut(id).unwrap().open_reply(now);
        let mut newer = incoming("a", false);
        newer.message_id = "newer".into();
        assert!(stack.push(&newer, now).bundled);
        assert_eq!(stack.get(id).unwrap().message_id, "newer");
    }

    #[test]
    fn remove_conversation_returns_ids() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let id = stack.push(&incoming("a", false), now).id;
        stack.push(&incoming("b", false), now);
        assert_eq!(stack.remove_conversation("a"), vec![id]);
        assert_eq!(stack.visible().len(), 1);
    }

    #[test]
    fn a_reminder_stands_alone_and_new_messages_get_their_own_toast() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let reminder = stack.push_reminder(&incoming("a", false), now);
        let message = stack.push(&incoming("a", false), now);
        assert!(!message.bundled);
        assert_ne!(message.id, reminder);
        let shown = stack.get(reminder).unwrap();
        assert!(shown.reminder && shown.count == 1);
    }

    fn agent_toast() -> AgentToast {
        AgentToast {
            kind: AgentToastKind::Run {
                run_id: 7,
                session_id: "s".into(),
                failed: false,
            },
            header: "Answer this - Claude - 1:02".into(),
            title: "Claude finished: Answer this for Mara".into(),
            body: "Done".into(),
        }
    }

    #[test]
    fn agent_toasts_never_bundle_with_messages() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let agent_id = stack.push_agent(agent_toast(), "a", "m", now);
        let outcome = stack.push(&incoming("a", false), now);
        assert!(!outcome.bundled);
        assert_ne!(outcome.id, agent_id);
        assert_eq!(stack.visible().len(), 2);
    }

    #[test]
    fn opening_the_chat_keeps_the_agent_toast() {
        let mut stack = ToastStack::default();
        let now = Instant::now();
        let agent_id = stack.push_agent(agent_toast(), "a", "m", now);
        let message_id = stack.push(&incoming("a", false), now).id;
        assert_eq!(stack.remove_conversation("a"), vec![message_id]);
        assert!(stack.get(agent_id).is_some());
    }
}
