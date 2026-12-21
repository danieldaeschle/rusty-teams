use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::widgets::symbol;
use super::{COMPOSER_BUTTON_SIZE, COMPOSER_ICON_SIZE, Composer};
use crate::theme;

const VOICE_FILENAME: &str = "voice_message.m4a";

pub(super) struct VoiceRecording {
    child: Option<Child>,
    path: PathBuf,
    started_at: Instant,
    conversation_id: String,
}

impl Drop for VoiceRecording {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn temp_voice_path() -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("rusty-voice-{}-{stamp}.m4a", std::process::id()))
}

fn start_recorder(path: &PathBuf) -> std::io::Result<Child> {
    Command::new("ffmpeg")
        .args([
            "-y",
            "-f",
            "pulse",
            "-i",
            "default",
            "-ac",
            "1",
            "-ar",
            "48000",
            "-c:a",
            "aac",
            "-b:a",
            "64k",
            "-movflags",
            "+faststart",
        ])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn voice_card_id() -> String {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:016x}{:016x}", stamp as u64, std::process::id() as u64)
}

impl Composer {
    pub(super) fn render_voice_button(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let can_record = self.editing.is_none()
            && self.conversation_id.is_some()
            && self.app.read(cx).personal_session.is_some();
        if !can_record {
            return None;
        }
        let recording = self.voice_recording.is_some();
        let tooltip_text = if recording {
            "Stop and send voice note"
        } else {
            "Record voice note"
        };
        Some(
            div()
                .id("composer-voice")
                .size(px(COMPOSER_BUTTON_SIZE))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .cursor_pointer()
                .when(recording, |button| button.bg(theme::popup_hover()))
                .hover(|button| button.bg(theme::popup_hover()))
                .tooltip(move |window, cx| Tooltip::new(tooltip_text).build(window, cx))
                .child(symbol(
                    if recording { "stop_circle" } else { "mic" },
                    COMPOSER_ICON_SIZE,
                    if recording {
                        theme::red()
                    } else {
                        theme::text_muted()
                    },
                ))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_voice_recording(cx))),
        )
    }

    pub(super) fn toggle_voice_recording(&mut self, cx: &mut Context<Self>) {
        if let Some(mut recording) = self.voice_recording.take() {
            let duration_seconds = recording.started_at.elapsed().as_secs().max(1) as u32;
            let conversation_id = recording.conversation_id.clone();
            let path = std::mem::take(&mut recording.path);
            let child = recording.child.take();
            drop(recording);
            let app = self.app.clone();
            let session = app.read(cx).personal_session.clone();
            let display_name = app
                .read(cx)
                .store
                .meta("me_display_name")
                .ok()
                .flatten()
                .unwrap_or_default();
            cx.notify();
            let Some(session) = session else {
                if let Some(mut child) = child {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let _ = std::fs::remove_file(&path);
                return;
            };
            cx.spawn(async move |_, cx| {
                let result = app_base::runtime::spawn(async move {
                    if let Some(mut child) = child {
                        if let Some(mut stdin) = child.stdin.take() {
                            let _ = stdin.write_all(b"q\n");
                            let _ = stdin.flush();
                        }
                        let _ = child.wait();
                    }
                    let bytes = tokio::fs::read(&path)
                        .await
                        .map_err(|error| format!("Could not read voice recording: {error}"))?;
                    let _ = tokio::fs::remove_file(&path).await;
                    if bytes.is_empty() {
                        return Err("Voice recording is empty".to_owned());
                    }
                    let uploaded = chatsvc::personal::upload_audio(
                        &session,
                        &conversation_id,
                        &bytes,
                        VOICE_FILENAME,
                    )
                    .await
                    .map_err(|error| format!("Voice upload failed: {error}"))?;
                    let card_id = voice_card_id();
                    let html = chatsvc::personal::voice_note_html(&card_id);
                    let properties = chatsvc::personal::voice_note_properties(
                        &card_id,
                        &uploaded.url,
                        duration_seconds,
                    );
                    let messages = chatsvc::personal::messages(&session);
                    chatsvc::personal::post_html_message_with_properties(
                        &messages,
                        &conversation_id,
                        &html,
                        &display_name,
                        &properties,
                    )
                    .await
                    .map_err(|error| format!("Voice send failed: {error}"))?;
                    Ok::<(), String>(())
                })
                .await;
                if let Ok(Err(message)) = result {
                    let _ = app.update(cx, |state, cx| {
                        state.raise_notice(message, None, cx);
                    });
                }
            })
            .detach();
            return;
        }
        let Some(conversation_id) = self.conversation_id.clone() else {
            return;
        };
        let path = temp_voice_path();
        match start_recorder(&path) {
            Ok(child) => {
                self.voice_recording = Some(VoiceRecording {
                    child: Some(child),
                    path,
                    started_at: Instant::now(),
                    conversation_id,
                });
                cx.notify();
            }
            Err(error) => {
                self.app.update(cx, |state, cx| {
                    state.raise_notice(
                        format!("Could not start voice recorder (ffmpeg): {error}"),
                        None,
                        cx,
                    );
                });
            }
        }
    }
}
