//! The microphone in the compose box: a click records, a second one sends. While it records, the
//! time and a way to throw the recording away are beside it.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::h_flex;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::voice_messages::{Purpose, VoiceClip, VoiceRecording};

use super::{COMPOSER_BUTTON_SIZE, COMPOSER_ICON_SIZE, Composer};
use crate::i18n::{tr, tr_with};
use crate::theme;
use crate::views::widgets::symbol;

pub const VOICE_TAG: &str = "composer/voice";
pub const VOICE_DISCARD_TAG: &str = "composer/voice-discard";
const TICK: Duration = Duration::from_millis(250);

pub(super) enum Voice {
    Recording(VoiceRecording),
    Sending,
    /// Not sent; it stays until it is sent or thrown away.
    Kept(Arc<VoiceClip>),
}

impl Composer {
    /// A clip is recorded, being sent, or was not sent. No draft holds it.
    pub fn has_voice_clip(&self, cx: &App) -> bool {
        self.voice.is_some() || self.unsent_voice.keys().any(|id| self.is_known(id, cx))
    }

    /// Chats only, as in Teams, and not while something else is written or edited.
    pub(super) fn offers_voice(&self, cx: &App) -> bool {
        self.voice.is_some()
            || self.editing.is_none()
                && self.replies.is_empty()
                && self.draft_thread.is_none()
                && !self.post_layout()
                && !self.files_refused(cx)
                && self.app.read(cx).can_record_voice()
                && self.conversation_id.as_deref().is_some_and(|id| {
                    let state = self.app.read(cx);
                    id == teams_core::NOTES_CHAT_ID
                        || state.sidebar.chats.iter().any(|chat| chat.id == id)
                })
    }

    fn drop_voice(&mut self) {
        self.voice = None;
        self.voice_turn += 1;
    }

    /// A recording belongs to the chat it was made in. Leaving that chat stops the microphone, and
    /// one that was not sent is there again on the way back. Called before the chat changes.
    pub(super) fn leave_voice(&mut self) {
        if let (Some(Voice::Kept(clip)), Some(left)) = (self.voice.take(), &self.conversation_id) {
            self.unsent_voice.insert(left.clone(), clip);
        }
        self.drop_voice();
    }

    pub(super) fn keeps_voice(&self) -> bool {
        matches!(self.voice, Some(Voice::Kept(_)))
    }

    /// The chat of `old_id` goes on as `new_id`.
    pub(super) fn move_waiting_voice(&mut self, old_id: &str, new_id: &str) {
        let Some(clip) = self.unsent_voice.remove(old_id) else {
            return;
        };
        if self.voice.is_none() && self.conversation_id.as_deref() == Some(new_id) {
            self.voice = Some(Voice::Kept(clip));
        } else {
            self.unsent_voice.insert(new_id.to_owned(), clip);
        }
    }

    pub(super) fn take_voice(&mut self, conversation_id: &str) {
        self.voice = self.unsent_voice.remove(conversation_id).map(Voice::Kept);
    }

    pub(super) fn press_voice(&mut self, cx: &mut Context<Self>) {
        match self.voice.take() {
            None => {
                self.voice = Some(Voice::Recording(
                    self.app.read(cx).record_voice(Purpose::Message),
                ));
                self.follow_recording(cx);
            }
            Some(Voice::Recording(recording)) => self.finish_recording(recording, cx),
            Some(Voice::Kept(clip)) => {
                if let Some(conversation_id) = self.conversation_id.clone() {
                    self.voice = Some(Voice::Sending);
                    self.send_clip(conversation_id, self.voice_turn, clip, cx);
                }
            }
            Some(Voice::Sending) => self.voice = Some(Voice::Sending),
        }
        cx.notify();
    }

    fn follow_recording(&mut self, cx: &mut Context<Self>) {
        self.voice_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let goes_on = this.update(cx, |this, cx| {
                    let Some(Voice::Recording(recording)) = &this.voice else {
                        return false;
                    };
                    cx.notify();
                    if !recording.ended() {
                        return true;
                    }
                    // The longest time is over, or the microphone failed.
                    if let Some(Voice::Recording(recording)) = this.voice.take() {
                        this.keep_recording(recording, cx);
                    }
                    false
                });
                if !goes_on.unwrap_or(false) {
                    return;
                }
            }
        }));
    }

    /// The chat is the one of the click: another one may be open when the file is ready.
    fn finish_recording(&mut self, recording: VoiceRecording, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.conversation_id.clone() else {
            return;
        };
        self.voice = Some(Voice::Sending);
        let turn = self.voice_turn;
        let clip = cx
            .background_executor()
            .spawn(async move { recording.finish() });
        cx.spawn(async move |this, cx| {
            let clip = clip.await;
            this.update(cx, |this, cx| match clip {
                Ok(clip) => this.send_clip(conversation_id, turn, Arc::new(clip), cx),
                Err(error) => {
                    this.voice_answered(&conversation_id, turn, None);
                    this.voice_failed("composer.voice.not_recorded", &error, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Nobody pressed Send, so it waits for that.
    fn keep_recording(&mut self, recording: VoiceRecording, cx: &mut Context<Self>) {
        match recording.finish() {
            Ok(clip) => self.voice = Some(Voice::Kept(Arc::new(clip))),
            Err(error) => self.voice_failed("composer.voice.not_recorded", &error, cx),
        }
    }

    fn send_clip(
        &mut self,
        conversation_id: String,
        turn: u64,
        clip: Arc<VoiceClip>,
        cx: &mut Context<Self>,
    ) {
        let sent = self.app.update(cx, |state, cx| {
            state.send_voice(conversation_id.clone(), clip.clone(), cx)
        });
        cx.spawn(async move |this, cx| {
            let sent = sent
                .await
                .unwrap_or_else(|_| Err(tr("conversation.notice.not_connected")));
            this.update(cx, |this, cx| match sent {
                Ok(()) => {
                    this.voice_answered(&conversation_id, turn, None);
                    cx.notify();
                }
                Err(error) => {
                    this.voice_answered(&conversation_id, turn, Some(clip));
                    this.voice_failed("composer.voice.not_sent", &error, cx);
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The turn, not the chat, tells whether the box still waits: a new 1:1 chat gets another id
    /// while the message goes out.
    pub(super) fn voice_answered(
        &mut self,
        conversation_id: &str,
        turn: u64,
        not_sent: Option<Arc<VoiceClip>>,
    ) {
        let is_back =
            self.voice.is_none() && self.conversation_id.as_deref() == Some(conversation_id);
        if turn == self.voice_turn {
            self.voice = not_sent.map(Voice::Kept);
        } else if let Some(clip) = not_sent {
            if is_back {
                self.voice = Some(Voice::Kept(clip));
            } else {
                self.unsent_voice.insert(conversation_id.to_owned(), clip);
            }
        }
    }

    fn voice_failed(&mut self, key: &str, error: &str, cx: &mut Context<Self>) {
        let text = tr_with(key, &[("detail", error)]);
        self.app
            .update(cx, |state, cx| state.raise_notice(text, None, cx));
        cx.notify();
    }

    pub(super) fn render_voice_button(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.offers_voice(cx) {
            return None;
        }
        let (glyph, color, label, time) = match &self.voice {
            None => (
                "mic",
                theme::text_muted(),
                tr("composer.voice.record"),
                None,
            ),
            Some(Voice::Recording(recording)) => (
                "send",
                theme::text(),
                tr("composer.voice.send"),
                Some(recording.elapsed().as_secs()),
            ),
            Some(Voice::Kept(clip)) => (
                "send",
                theme::text(),
                tr("composer.voice.send"),
                Some(u64::from(clip.seconds)),
            ),
            Some(Voice::Sending) => (
                "send",
                theme::text_muted(),
                tr("composer.voice.sending"),
                None,
            ),
        };
        let sending = matches!(self.voice, Some(Voice::Sending));
        let recording = matches!(self.voice, Some(Voice::Recording(_)));
        let button = |id: &'static str, tag: &'static str, label: String| {
            div()
                .id(id)
                .debug_selector(move || tag.into())
                .role(Role::Button)
                .aria_label(label.clone())
                .size(px(COMPOSER_BUTTON_SIZE))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
        };
        // An open tooltip keeps its first text for as long as the id stays the same.
        let id = if self.voice.is_none() {
            "composer-voice-record"
        } else {
            "composer-voice-send"
        };
        let main = button(id, VOICE_TAG, label)
            .child(symbol(glyph, COMPOSER_ICON_SIZE, color))
            .aria_disabled(sending)
            .when(sending, |button| button.opacity(0.5))
            .when(!sending, |button| {
                button
                    .cursor_pointer()
                    .hover(|button| button.bg(theme::popup_hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.press_voice(cx)))
            });
        let Some(seconds) = time else {
            return Some(h_flex().flex_none().child(main));
        };
        let discard = button(
            "composer-voice-discard",
            VOICE_DISCARD_TAG,
            tr("composer.voice.discard"),
        )
        .cursor_pointer()
        .hover(|button| button.bg(theme::popup_hover()))
        .child(symbol("delete", COMPOSER_ICON_SIZE, theme::text_muted()))
        .on_click(cx.listener(|this, _, _, cx| {
            this.drop_voice();
            cx.notify();
        }));
        Some(
            h_flex()
                .flex_none()
                .items_center()
                .rounded(px(8.))
                .bg(if recording {
                    theme::red().opacity(0.18)
                } else {
                    theme::row_hover()
                })
                .child(discard)
                .child(
                    div()
                        .px(px(4.))
                        .text_size(theme::text_small())
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("{:02}:{:02}", seconds / 60, seconds % 60)),
                )
                .child(main),
        )
    }
}
