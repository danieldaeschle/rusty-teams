//! Recording and sending a voice message, for work and personal accounts and the demo.

use std::sync::Arc;

pub use calling::voice_recording::{LONGEST_NAME, Purpose, VoiceClip, VoiceRecording};
use gpui_kit::Context;
use teams_core::{CoreEvent, VOICE_FILE_NAME, VoicePost, voice_card_id};

use crate::app_state::AppState;
use crate::backend::BackendEvent;
use crate::runtime;

impl AppState {
    pub fn can_record_voice(&self) -> bool {
        !self.mode.read_only
            && (self.mode.demo || self.engine.is_some() || self.personal_session.is_some())
    }

    /// With the microphone of the calls. The demo records silence and leaves the real one alone.
    pub fn record_voice(&self, purpose: Purpose) -> VoiceRecording {
        if self.mode.demo {
            VoiceRecording::silence(purpose)
        } else {
            VoiceRecording::start(self.call_input.clone(), purpose)
        }
    }

    /// Answers when Teams has the message. The caller keeps `clip` until then.
    pub fn send_voice(
        &mut self,
        conversation_id: String,
        clip: Arc<VoiceClip>,
        cx: &mut Context<Self>,
    ) -> tokio::sync::oneshot::Receiver<Result<(), String>> {
        let (answer, answered) = tokio::sync::oneshot::channel();
        if self.mode.demo {
            let sent = self.keep_voice(
                &conversation_id,
                &demo_id(),
                crate::demo::VOICE_URL,
                clip.seconds,
            );
            self.show_sent_voice(conversation_id, cx);
            let _ = answer.send(sent);
        } else if let Some(engine) = self.engine.clone() {
            runtime::spawn(async move {
                let sent = engine
                    .send_voice_note(&conversation_id, &clip.bytes, clip.seconds)
                    .await;
                let _ = answer.send(
                    sent.map(|_| ())
                        .map_err(|error| crate::notice::short_error(&error)),
                );
            });
        } else if let Some(session) = self.personal_session.clone() {
            let name = self.store.meta("me_display_name").ok().flatten();
            let chat = conversation_id.clone();
            let sent = runtime::spawn(async move {
                let uploaded = chatsvc::personal::upload_voice(
                    &session,
                    &conversation_id,
                    &clip.bytes,
                    VOICE_FILE_NAME,
                )
                .await
                .map_err(|error| error.to_string())?;
                let post = VoicePost::new(&voice_card_id(), &uploaded.url, clip.seconds);
                let properties = serde_json::json!({"formatVariant": "TEAMS", "cards": post.cards});
                let message_id = chatsvc::personal::post_html_message_with_properties(
                    &chatsvc::personal::messages(&session),
                    &conversation_id,
                    &post.html,
                    &name.unwrap_or_default(),
                    &properties,
                )
                .await
                .map_err(|error| error.to_string())?;
                Ok::<_, String>((message_id, uploaded.url, clip.seconds))
            });
            cx.spawn(async move |this, cx| {
                let sent = match sent.await {
                    Ok(sent) => sent,
                    Err(error) => Err(error.to_string()),
                };
                let sent = sent.map(|(message_id, url, seconds)| {
                    // Sent is sent: when the cache fails, the next sync brings the message.
                    this.update(cx, |state, cx| {
                        let _ = state.keep_voice(&chat, &message_id, &url, seconds);
                        state.show_sent_voice(chat, cx);
                    })
                    .ok();
                });
                let _ = answer.send(sent);
            })
            .detach();
        } else {
            let _ = answer.send(Err(app_base::ui_locale::tr(
                "conversation.notice.not_connected",
            )));
        }
        answered
    }

    fn keep_voice(
        &self,
        conversation_id: &str,
        message_id: &str,
        url: &str,
        seconds: u32,
    ) -> Result<(), String> {
        let meta = |key| self.store.meta(key).ok().flatten().unwrap_or_default();
        let post = VoicePost::new(&voice_card_id(), url, seconds);
        let me = (meta("me_user_id"), meta("me_display_name"));
        let record = post
            .message(message_id, (&me.0, &me.1))
            .and_then(|message| teams_core::message_record(conversation_id, &message))
            .ok_or("the message has no shape")?;
        self.store
            .upsert_messages(&[record])
            .map_err(|error| error.to_string())
    }

    fn show_sent_voice(&mut self, conversation_id: String, cx: &mut Context<Self>) {
        self.apply(
            BackendEvent::Core(CoreEvent::MessagesChanged { conversation_id }),
            cx,
        );
    }
}

fn demo_id() -> String {
    chrono::Utc::now().timestamp_millis().to_string()
}
