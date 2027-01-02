//! Plays how somebody says their name.

use std::sync::Arc;
use std::time::Duration;

use app_desktop::voice_player::{Playback, Recording};
use gpui_kit::*;

use crate::app_state::AppState;
use crate::i18n::tr;

const PLAYING_CHECK: Duration = Duration::from_millis(50);

/// Stops when it is dropped.
pub(super) struct NameVoice {
    app: Entity<AppState>,
    playback: Option<Playback>,
    _playing: Option<Task<()>>,
}

impl NameVoice {
    pub(super) fn new(app: Entity<AppState>) -> Self {
        NameVoice {
            app,
            playback: None,
            _playing: None,
        }
    }

    pub(super) fn stop(&mut self) {
        self.playback = None;
        self._playing = None;
    }

    /// How much of the name was said, from 0 to 1, while it plays.
    pub(super) fn progress(&self) -> Option<f32> {
        let playback = self.playback.as_ref()?;
        let length = playback.length().as_secs_f32().max(f32::EPSILON);
        Some((playback.position().as_secs_f32() / length).min(1.))
    }

    pub(super) fn play(&mut self, recording: Arc<[u8]>, cx: &mut Context<Self>) {
        self.stop();
        self._playing = Some(cx.spawn(async move |this, cx| {
            let decoded = cx
                .background_executor()
                .spawn(async move { Recording::decode(recording.to_vec()) })
                .await;
            let mut played = decoded.is_ok();
            if let Ok(recording) = decoded {
                let started = this.update(cx, |this, cx| {
                    this.playback = Some(Playback::start(recording, Duration::ZERO));
                    cx.notify();
                });
                if started.is_err() {
                    return;
                }
                loop {
                    cx.background_executor().timer(PLAYING_CHECK).await;
                    let ended = this.update(cx, |this, cx| {
                        cx.notify();
                        if this.playback.as_ref().is_some_and(|said| !said.ended()) {
                            return false;
                        }
                        played = this.playback.take().is_some_and(|said| !said.failed());
                        true
                    });
                    if ended.unwrap_or(true) {
                        break;
                    }
                }
            }
            if !played {
                this.update(cx, |this, cx| {
                    this.app.update(cx, |state, cx| {
                        state.raise_notice(tr("profile_card.name_not_played"), None, cx)
                    })
                })
                .ok();
            }
        }));
    }
}
