use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::component::{h_flex, tooltip::Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::super::widgets::symbol;
use super::{COMPOSER_BUTTON_SIZE, COMPOSER_ICON_SIZE, Composer};
use crate::theme;

const VOICE_FILENAME: &str = "voice_message.m4a";
const VOICE_RECORDING_SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos"));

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
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

fn temp_voice_path() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("rusty-voice-{}", uuid::Uuid::new_v4()));
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    Ok(dir.join(VOICE_FILENAME))
}

fn format_elapsed(elapsed: Duration) -> String {
    let total = elapsed.as_secs();
    format!("{}:{:02}", total / 60, total % 60)
}

fn start_recorder(path: &PathBuf) -> std::io::Result<Child> {
    #[cfg(target_os = "linux")]
    let input = ["-f", "pulse", "-i", "default"];
    #[cfg(target_os = "macos")]
    let input = ["-f", "avfoundation", "-i", ":default"];
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "voice recording is not supported on this platform yet",
    ));
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Command::new("ffmpeg")
        .arg("-y")
        .args(input)
        .args([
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

const MAX_VOICE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_VOICE_DURATION: Duration = Duration::from_secs(15 * 60);

fn voice_card_id() -> String {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{:016x}{:016x}", stamp as u64, std::process::id() as u64)
}

impl Composer {
    pub(super) fn render_voice_button(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let state = self.app.read(cx);
        let can_record = VOICE_RECORDING_SUPPORTED
            && self.editing.is_none()
            && self.reply.is_none()
            && self.conversation_id.as_deref().is_some_and(|id| !id.is_empty())
            && !state.mode.read_only
            && state.personal_session.is_some();
        if !can_record {
            return None;
        }
        let sending = self.voice_sending;
        let elapsed = self
            .voice_recording
            .as_ref()
            .map(|r| r.started_at.elapsed());
        let recording = elapsed.is_some();
        let tooltip_text = if sending {
            crate::i18n::tr("composer.voice_sending_tooltip")
        } else if recording {
            crate::i18n::tr("composer.voice_stop")
        } else {
            crate::i18n::tr("composer.voice_record")
        };
        let label = if sending {
            Some(crate::i18n::tr("composer.voice_sending"))
        } else {
            elapsed.map(format_elapsed)
        };
        Some(
            div()
                .id("composer-voice")
                .h(px(COMPOSER_BUTTON_SIZE))
                .when(label.is_none(), |button| button.w(px(COMPOSER_BUTTON_SIZE)))
                .when(label.is_some(), |button| button.px(px(8.)))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .when(!sending, |button| {
                    button
                        .cursor_pointer()
                        .hover(|button| button.bg(theme::popup_hover()))
                })
                .when(recording, |button| button.bg(theme::red_tint()))
                .when(sending, |button| button.opacity(0.65))
                .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                .child(
                    h_flex()
                        .gap(px(5.))
                        .items_center()
                        .child(symbol(
                            if recording { "stop_circle" } else { "mic" },
                            COMPOSER_ICON_SIZE,
                            if recording {
                                theme::red()
                            } else {
                                theme::text_muted()
                            },
                        ))
                        .children(label.map(|text| {
                            div()
                                .text_size(px(12.))
                                .text_color(if recording {
                                    theme::red()
                                } else {
                                    theme::text_muted()
                                })
                                .child(text)
                        })),
                )
                .when(!sending, |button| {
                    button.on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_voice_recording(window, cx)
                    }))
                }),
        )
    }

    pub(super) fn toggle_voice_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.voice_sending {
            return;
        }
        if let Some(mut recording) = self.voice_recording.take() {
            self.flush_pending_restore(window, cx);
            let duration_seconds = recording.started_at.elapsed().as_secs().max(1) as u32;
            let conversation_id = recording.conversation_id.clone();
            let path = std::mem::take(&mut recording.path);
            let child = recording.child.take();
            drop(recording);
            self.voice_sending = true;
            let app = self.app.clone();
            let session = {
                let state = app.read(cx);
                (!state.mode.read_only)
                    .then(|| state.personal_session.clone())
                    .flatten()
            };
            let store = app.read(cx).store.clone();
            let (display_name, sender_id) = {
                let state = app.read(cx);
                (
                    state
                        .store
                        .meta("me_display_name")
                        .ok()
                        .flatten()
                        .unwrap_or_default(),
                    state.store.meta("me_user_id").ok().flatten(),
                )
            };
            let err_read = crate::i18n::tr("composer.voice_read_failed");
            let err_empty = crate::i18n::tr("composer.voice_empty");
            let err_upload = crate::i18n::tr("composer.voice_upload_failed");
            let err_send = crate::i18n::tr("composer.voice_send_failed");
            let err_save = crate::i18n::tr("composer.voice_save_failed");
            cx.notify();
            let Some(session) = session else {
                if let Some(mut child) = child {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                let _ = std::fs::remove_file(&path);
                if let Some(parent) = path.parent() {
                    let _ = std::fs::remove_dir(parent);
                }
                self.voice_sending = false;
                cx.notify();
                return;
            };
            cx.spawn(async move |this, cx| {
                let result = app_base::runtime::spawn(async move {
                    if let Some(mut child) = child {
                        let stop_path = path.display().to_string();
                        let stop_err = err_read.clone();
                        let stopped = tokio::task::spawn_blocking(move || {
                            if let Some(mut stdin) = child.stdin.take() {
                                let _ = stdin.write_all(b"q\n");
                                let _ = stdin.flush();
                            }
                            let deadline =
                                std::time::Instant::now() + std::time::Duration::from_secs(5);
                            loop {
                                match child.try_wait() {
                                    Ok(Some(status)) if status.success() => return Ok(()),
                                    Ok(Some(status)) => {
                                        return Err(stop_err.replace(
                                            "%{detail}",
                                            &format!("{status} ({stop_path})"),
                                        ));
                                    }
                                    Err(error) => {
                                        return Err(stop_err.replace(
                                            "%{detail}",
                                            &format!("{error} ({stop_path})"),
                                        ));
                                    }
                                    Ok(None) if std::time::Instant::now() >= deadline => {
                                        let _ = child.kill();
                                        let _ = child.wait();
                                        return Err(stop_err.replace(
                                            "%{detail}",
                                            &format!("timeout 5s ({stop_path})"),
                                        ));
                                    }
                                    Ok(None) => {
                                        std::thread::sleep(std::time::Duration::from_millis(25));
                                    }
                                }
                            }
                        })
                        .await
                        .map_err(|error| err_read.replace("%{detail}", &error.to_string()))?;
                        stopped?;
                    }
                    let file_len = tokio::fs::metadata(&path)
                        .await
                        .map_err(|error| err_read.replace("%{detail}", &error.to_string()))?
                        .len();
                    if file_len > MAX_VOICE_BYTES {
                        return Err(err_upload
                            .replace("%{path}", &path.display().to_string())
                            .replace("%{detail}", "recording exceeds 50 MiB limit"));
                    }
                    let bytes = tokio::fs::read(&path)
                        .await
                        .map_err(|error| err_read.replace("%{detail}", &error.to_string()))?;
                    if bytes.is_empty() {
                        let _ = tokio::fs::remove_file(&path).await;
                        if let Some(parent) = path.parent() {
                            let _ = tokio::fs::remove_dir(parent).await;
                        }
                        return Err(err_empty);
                    }
                    let uploaded = chatsvc::personal::upload_audio(
                        &session,
                        &conversation_id,
                        &bytes,
                        VOICE_FILENAME,
                    )
                    .await
                    .map_err(|error| {
                        err_upload
                            .replace("%{path}", &path.display().to_string())
                            .replace("%{detail}", &error.to_string())
                    })?;
                    let card_id = voice_card_id();
                    let html = chatsvc::personal::voice_note_html(&card_id);
                    let properties = chatsvc::personal::voice_note_properties(
                        &card_id,
                        &uploaded.url,
                        duration_seconds,
                    );
                    let messages = chatsvc::personal::messages(&session);
                    let message_id = chatsvc::personal::post_html_message_with_properties(
                        &messages,
                        &conversation_id,
                        &html,
                        &display_name,
                        &properties,
                    )
                    .await
                    .map_err(|error| {
                        err_send
                            .replace("%{path}", &path.display().to_string())
                            .replace("%{detail}", &error.to_string())
                    })?;
                    let attachments_json = chatsvc::personal::voice_note_attachments_json(
                        &card_id,
                        &uploaded.url,
                        duration_seconds,
                    );
                    let record = store::MessageRecord {
                        conversation_id: conversation_id.clone(),
                        message_id,
                        reply_to_id: None,
                        sender_id,
                        sender_name: (!display_name.is_empty()).then_some(display_name),
                        created_at: chrono::Utc::now(),
                        edited_at: None,
                        deleted: false,
                        body_html: html,
                        attachments_json,
                        reactions_json: "[]".to_owned(),
                        mentions_json: "[]".to_owned(),
                        sender_application_id: None,
                        links_json: "[]".to_owned(),
                        subject: None,
                        call_event_json: None,
                        importance: store::MessageImportance::Normal,
                    };
                    store.upsert_messages(&[record]).map_err(|error| {
                        err_save
                            .replace("%{path}", &path.display().to_string())
                            .replace("%{detail}", &error.to_string())
                    })?;
                    let _ = tokio::fs::remove_file(&path).await;
                    if let Some(parent) = path.parent() {
                        let _ = tokio::fs::remove_dir(parent).await;
                    }
                    Ok::<String, String>(conversation_id)
                })
                .await;
                let _ = this.update(cx, |composer, cx| {
                    composer.voice_sending = false;
                    cx.notify();
                });
                match result {
                    Ok(Ok(conversation_id)) => {
                        let _ = app.update(cx, |state, cx| {
                            state.apply(
                                crate::backend::BackendEvent::Core(
                                    teams_core::CoreEvent::MessagesChanged { conversation_id },
                                ),
                                cx,
                            );
                            state.raise_notice(
                                crate::i18n::tr("composer.voice_sent"),
                                None,
                                cx,
                            );
                        });
                    }
                    Ok(Err(message)) => {
                        let _ = app.update(cx, |state, cx| {
                            state.raise_notice(message, None, cx);
                        });
                    }
                    Err(_) => {}
                }
            })
            .detach();
            return;
        }
        let state = self.app.read(cx);
        if self.reply.is_some() || state.mode.read_only || state.personal_session.is_none() {
            return;
        }
        let Some(conversation_id) = self.conversation_id.clone().filter(|id| !id.is_empty())
        else {
            return;
        };
        let path = match temp_voice_path() {
            Ok(path) => path,
            Err(error) => {
                self.app.update(cx, |state, cx| {
                    state.raise_notice(
                        crate::i18n::tr_with(
                            "composer.voice_temp_failed",
                            &[("detail", &error.to_string())],
                        ),
                        None,
                        cx,
                    );
                });
                return;
            }
        };
        match start_recorder(&path) {
            Ok(child) => {
                self.voice_recording = Some(VoiceRecording {
                    child: Some(child),
                    path,
                    started_at: Instant::now(),
                    conversation_id,
                });
                cx.notify();
                // Tick the visible elapsed timer every 500 ms while recording, and stop if
                // ffmpeg exits early (e.g. missing or busy microphone) or reaches the max duration.
                cx.spawn_in(window, async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        let status = this
                            .update_in(cx, |composer, window, cx| {
                                let session_gone = {
                                    let state = composer.app.read(cx);
                                    state.personal_session.is_none() || state.mode.read_only
                                };
                                if session_gone && composer.voice_recording.is_some() {
                                    composer.voice_recording = None;
                                    composer.flush_pending_restore(window, cx);
                                    cx.notify();
                                    return Some(false);
                                }
                                let Some(recording) = composer.voice_recording.as_mut() else {
                                    return None;
                                };
                                if recording.started_at.elapsed() >= MAX_VOICE_DURATION {
                                    let Some(mut finished) = composer.voice_recording.take() else {
                                        return None;
                                    };
                                    let path = std::mem::take(&mut finished.path);
                                    let child = finished.child.take();
                                    drop(finished);
                                    let path_text = path.display().to_string();
                                    let notice = crate::i18n::tr_with(
                                        "composer.voice_stopped_early",
                                        &[("detail", &format!("15m limit ({path_text})"))],
                                    );
                                    app_base::runtime::spawn(async move {
                                        if let Some(mut child) = child {
                                            let _ = tokio::task::spawn_blocking(move || {
                                                if let Some(mut stdin) = child.stdin.take() {
                                                    let _ = stdin.write_all(b"q\n");
                                                    let _ = stdin.flush();
                                                }
                                                let deadline = std::time::Instant::now()
                                                    + std::time::Duration::from_secs(5);
                                                loop {
                                                    match child.try_wait() {
                                                        Ok(Some(_)) | Err(_) => break,
                                                        Ok(None)
                                                            if std::time::Instant::now()
                                                                >= deadline =>
                                                        {
                                                            let _ = child.kill();
                                                            let _ = child.wait();
                                                            break;
                                                        }
                                                        Ok(None) => {
                                                            std::thread::sleep(
                                                                std::time::Duration::from_millis(
                                                                    25,
                                                                ),
                                                            );
                                                        }
                                                    }
                                                }
                                            })
                                            .await;
                                        }
                                    });
                                    composer.app.update(cx, |state, cx| {
                                        state.raise_notice(notice, None, cx);
                                    });
                                    composer.flush_pending_restore(window, cx);
                                    cx.notify();
                                    return Some(false);
                                }
                                let exited = recording
                                    .child
                                    .as_mut()
                                    .and_then(|child| child.try_wait().ok().flatten());
                                if let Some(exit) = exited {
                                    composer.voice_recording = None;
                                    composer.app.update(cx, |state, cx| {
                                        state.raise_notice(
                                            crate::i18n::tr_with(
                                                "composer.voice_stopped_early",
                                                &[("detail", &exit.to_string())],
                                            ),
                                            None,
                                            cx,
                                        );
                                    });
                                    composer.flush_pending_restore(window, cx);
                                    cx.notify();
                                    return Some(false);
                                }
                                cx.notify();
                                Some(true)
                            })
                            .ok()
                            .flatten();
                        if status != Some(true) {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(error) => {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::remove_dir(parent);
                }
                self.app.update(cx, |state, cx| {
                    state.raise_notice(
                        crate::i18n::tr_with(
                            "composer.voice_start_failed",
                            &[("detail", &error.to_string())],
                        ),
                        None,
                        cx,
                    );
                });
            }
        }
    }
}
