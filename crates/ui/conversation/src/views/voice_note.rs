//! A voice message as Teams web draws it: play or pause, a slider and the time that is left. One
//! recording plays at a time, in every window.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use app_desktop::voice_player::{Playback, Recording};
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::h_flex;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{ImageRef, VoiceNote};

use super::widgets::symbol;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;

const CARD_WIDTH: f32 = 280.;
const BUTTON: f32 = 32.;
const THUMB: f32 = 14.;
const TRACK: f32 = 4.;
const TICK: Duration = Duration::from_millis(200);
/// The loader gives up earlier; this ends the wait when it never answers.
const LOAD_TICKS: usize = 5 * 90;

pub const PLAY_TAG: &str = "voice-note/play";
pub const TRACK_TAG: &str = "voice-note/track";

enum Phase {
    Loading,
    Playing(Playback),
    Failed,
}

struct Active {
    url: String,
    phase: Phase,
    _work: Task<()>,
}

#[derive(Default)]
pub struct VoicePlayer {
    active: Option<Active>,
    /// Where a recording was left, as long as the app runs.
    places: HashMap<String, Duration>,
}

struct PlayerHandle(Entity<VoicePlayer>);

impl Global for PlayerHandle {}

pub fn voice_player(cx: &mut App) -> Entity<VoicePlayer> {
    if let Some(handle) = cx.try_global::<PlayerHandle>() {
        return handle.0.clone();
    }
    let player = cx.new(|_| VoicePlayer::default());
    cx.set_global(PlayerHandle(player.clone()));
    player
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Idle,
    Loading,
    Playing,
    Failed,
}

impl VoicePlayer {
    fn shown(&self, url: &str) -> Shown {
        match self.active.as_ref().filter(|active| active.url == url) {
            None => Shown::Idle,
            Some(active) => match &active.phase {
                Phase::Loading => Shown::Loading,
                Phase::Playing(playback) if playback.paused() => Shown::Idle,
                Phase::Playing(_) => Shown::Playing,
                Phase::Failed => Shown::Failed,
            },
        }
    }

    /// The place and the length. The sender's app rounds the length, the recording knows it.
    fn times(&self, note: &VoiceNote) -> (Duration, Duration) {
        let written = Duration::from_secs(u64::from(note.seconds));
        match self.playback(&note.url) {
            Some(playback) => (playback.position(), playback.length()),
            None => (
                self.places.get(&note.url).copied().unwrap_or_default(),
                written,
            ),
        }
    }

    fn playback(&self, url: &str) -> Option<&Playback> {
        match self.active.as_ref().filter(|active| active.url == url) {
            Some(Active {
                phase: Phase::Playing(playback),
                ..
            }) => Some(playback),
            _ => None,
        }
    }

    fn toggle(&mut self, app: &Entity<AppState>, note: &VoiceNote, cx: &mut Context<Self>) {
        if let Some(playback) = self.playback(&note.url) {
            playback.set_paused(!playback.paused());
        } else if self.shown(&note.url) != Shown::Loading {
            self.load(app.clone(), note.url.clone(), cx);
        }
        cx.notify();
    }

    fn seek(&mut self, note: &VoiceNote, share: f32, cx: &mut Context<Self>) {
        let (_, length) = self.times(note);
        let place = length.mul_f32(share.clamp(0., 1.));
        match self.playback(&note.url) {
            Some(playback) => playback.seek(place),
            None => {
                self.places.insert(note.url.clone(), place);
            }
        }
        cx.notify();
    }

    /// Keeps the place of the one before, which stops.
    fn leave(&mut self) {
        if let Some(active) = self.active.take()
            && let Phase::Playing(playback) = active.phase
            && !playback.ended()
        {
            self.places.insert(active.url, playback.position());
        }
    }

    fn load(&mut self, app: Entity<AppState>, url: String, cx: &mut Context<Self>) {
        self.leave();
        let wanted = url.clone();
        let work = cx.spawn(async move |this, cx| {
            let recording = recording(&app, &wanted, cx).await;
            let started = this.update(cx, |this, cx| {
                let from = this.places.remove(&wanted).unwrap_or_default();
                let Some(active) = this.active.as_mut().filter(|active| active.url == wanted)
                else {
                    return false;
                };
                active.phase = match recording {
                    Ok(recording) => {
                        let from = if from < recording.length() {
                            from
                        } else {
                            Duration::ZERO
                        };
                        Phase::Playing(Playback::start(recording, from))
                    }
                    Err(error) => {
                        app.read(cx)
                            .diagnostics
                            .record(format!("voice message: {error}"));
                        Phase::Failed
                    }
                };
                cx.notify();
                !matches!(active.phase, Phase::Failed)
            });
            if started.unwrap_or(false) {
                follow(&this, &wanted, cx).await;
            }
        });
        self.active = Some(Active {
            url,
            phase: Phase::Loading,
            _work: work,
        });
    }
}

/// Redraws while it plays, and forgets it at its end.
async fn follow(this: &WeakEntity<VoicePlayer>, url: &str, cx: &mut AsyncApp) {
    loop {
        cx.background_executor().timer(TICK).await;
        let goes_on = this.update(cx, |this, cx| {
            let Some(playback) = this.playback(url) else {
                return false;
            };
            if playback.failed() {
                if let Some(active) = &mut this.active {
                    active.phase = Phase::Failed;
                }
                cx.notify();
                return false;
            }
            if playback.ended() {
                this.active = None;
                cx.notify();
                return false;
            }
            if !playback.paused() {
                cx.notify();
            }
            true
        });
        if !goes_on.unwrap_or(false) {
            return;
        }
    }
}

/// The recording comes the way pictures do, which knows work and personal accounts.
async fn recording(
    app: &Entity<AppState>,
    url: &str,
    cx: &mut AsyncApp,
) -> Result<Recording, String> {
    let demo = cx.update(|cx| {
        app.update(cx, |state, cx| {
            if !state.mode.demo && state.directory.image(url).is_none() {
                let image = ImageRef {
                    id: url.to_owned(),
                    url: url.to_owned(),
                    width: None,
                    height: None,
                    alt: None,
                };
                state.request_images(vec![image], cx);
            }
            state.mode.demo
        })
    });
    if demo {
        let bytes = include_bytes!("../../assets/demo-voice.m4a").to_vec();
        return cx
            .background_executor()
            .spawn(async move { Recording::decode(bytes) })
            .await;
    }
    for _ in 0..LOAD_TICKS {
        let (path, failed) = cx.update(|cx| {
            let directory = &app.read(cx).directory;
            let path = directory.image(url).map(|entry| entry.path.clone());
            (path, directory.image_failed(url))
        });
        if let Some(path) = path {
            return cx
                .background_executor()
                .spawn(async move {
                    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
                    Recording::decode(bytes)
                })
                .await;
        }
        if failed {
            return Err("the recording did not load".to_owned());
        }
        cx.background_executor().timer(TICK).await;
    }
    Err("the recording took too long".to_owned())
}

/// `01:05`, as Teams writes it.
fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

fn time_left((place, length): (Duration, Duration)) -> Duration {
    Duration::from_secs(length.as_secs().saturating_sub(place.as_secs()))
}

pub fn voice_note_card(
    app: &Entity<AppState>,
    note: &VoiceNote,
    id: &str,
    enabled: bool,
    cx: &App,
) -> AnyElement {
    let player = cx.try_global::<PlayerHandle>().map(|handle| &handle.0);
    let empty = VoicePlayer::default();
    let state = player.map_or(&empty, |player| player.read(cx));
    let shown = state.shown(&note.url);
    let times = state.times(note);
    let share = if times.1.is_zero() {
        0.
    } else {
        (times.0.as_secs_f32() / times.1.as_secs_f32()).clamp(0., 1.)
    };
    let (glyph, label) = match shown {
        Shown::Playing => ("pause", tr("voice_note.pause")),
        Shown::Failed => ("refresh", tr("voice_note.retry")),
        Shown::Loading => ("play_arrow", tr("voice_note.loading")),
        Shown::Idle => ("play_arrow", tr("voice_note.play")),
    };
    let (play_app, play_note) = (app.clone(), note.clone());
    let button = div()
        .id(ElementId::Name(format!("{id}-play").into()))
        .debug_selector(|| PLAY_TAG.into())
        .role(Role::Button)
        .aria_label(label.clone())
        .flex_none()
        .size(px(BUTTON))
        .rounded_full()
        .bg(theme::accent())
        .when(shown == Shown::Loading, |button| button.opacity(0.5))
        .child(
            // An open tooltip keeps its first text for as long as the id stays the same.
            h_flex()
                .id(glyph)
                .size_full()
                .justify_center()
                .child(symbol(glyph, 20., theme::on_accent()))
                .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx)),
        )
        .when(enabled, |button| {
            button.cursor_pointer().on_press(move |_, _, cx| {
                cx.stop_propagation();
                voice_player(cx).update(cx, |player, cx| player.toggle(&play_app, &play_note, cx));
            })
        });
    let failed = shown == Shown::Failed;
    h_flex()
        .id(ElementId::Name(id.to_owned().into()))
        .w(px(CARD_WIDTH))
        .max_w_full()
        .gap(px(12.))
        .p(px(10.))
        .items_center()
        .rounded(px(8.))
        .bg(theme::row_hover())
        .child(button)
        .when(failed, |card| {
            card.child(
                div()
                    .min_w_0()
                    .flex_1()
                    .text_size(theme::text_small())
                    .child(tr("voice_note.failed")),
            )
        })
        .when(!failed, |card| {
            card.child(left_to_right(track(note, id, share, enabled)))
                .child(
                    div()
                        .flex_none()
                        .text_size(theme::text_small())
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(clock(time_left(times))),
                )
        })
        .into_any_element()
}

fn track(note: &VoiceNote, id: &str, share: f32, enabled: bool) -> Stateful<Div> {
    let bounds: Rc<Cell<Bounds<Pixels>>> = Rc::default();
    let seen = bounds.clone();
    let seek = {
        let note = note.clone();
        move |x: Pixels, cx: &mut App| {
            let bounds = bounds.get();
            let width = f32::from(bounds.size.width) - THUMB;
            if width > 0. {
                let share = (f32::from(x - bounds.left()) - THUMB / 2.) / width;
                voice_player(cx).update(cx, |player, cx| player.seek(&note, share, cx));
            }
        }
    };
    let (press, drag) = (seek.clone(), seek);
    div()
        .id(ElementId::Name(format!("{id}-track").into()))
        .debug_selector(|| TRACK_TAG.into())
        .role(Role::Slider)
        .aria_label(tr("voice_note.position"))
        .relative()
        .min_w_0()
        .flex_1()
        .h(px(BUTTON))
        .child(
            canvas(move |bounds, _, _| seen.set(bounds), |_, _, _, _| {})
                .absolute()
                .size_full(),
        )
        .child(line().w_full().bg(theme::text_muted().opacity(0.4)))
        .child(line().w(relative(share)).bg(theme::accent()))
        .child(
            div().absolute().left_0().right(px(THUMB)).h_full().child(
                div()
                    .absolute()
                    .left(relative(share))
                    .top(px((BUTTON - THUMB) / 2.))
                    .size(px(THUMB))
                    .rounded_full()
                    .bg(theme::accent()),
            ),
        )
        .when(enabled, |track| {
            track
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    press(event.position.x, cx);
                })
                .on_mouse_move(move |event, _, cx| {
                    if event.pressed_button == Some(MouseButton::Left) {
                        cx.stop_propagation();
                        drag(event.position.x, cx);
                    }
                })
                .on_click(|_, _, cx| cx.stop_propagation())
        })
}

fn line() -> Div {
    div()
        .absolute()
        .left_0()
        .top(px((BUTTON - TRACK) / 2.))
        .h(px(TRACK))
        .rounded_full()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use app_desktop::voice_player::Recording;
    use gpui_kit::TestAppContext;
    use teams_core::VoiceNote;

    use super::{Shown, clock, time_left, voice_player};

    fn note(url: &str, seconds: u32) -> VoiceNote {
        VoiceNote {
            url: url.to_owned(),
            seconds,
        }
    }

    #[test]
    fn the_time_counts_down_in_minutes_and_seconds() {
        let left = |place: f32, length: u64| {
            clock(time_left((
                Duration::from_secs_f32(place),
                Duration::from_secs(length),
            )))
        };
        assert_eq!(left(0., 65), "01:05");
        assert_eq!(left(5.9, 65), "01:00");
        assert_eq!(left(70., 65), "00:00");
    }

    #[test]
    fn the_demo_recording_is_an_aac_file_the_player_reads() {
        let bytes = include_bytes!("../../assets/demo-voice.m4a").to_vec();
        let length = Recording::decode(bytes).unwrap().length();
        assert!((5.8..6.3).contains(&length.as_secs_f32()), "{length:?}");
    }

    #[gpui_kit::test]
    fn a_place_chosen_before_playing_is_kept(cx: &mut TestAppContext) {
        let player = cx.update(voice_player);
        player.update(cx, |player, cx| {
            let (first, second) = (note("a", 60), note("b", 10));
            player.seek(&first, 0.5, cx);
            assert_eq!(player.times(&first).0, Duration::from_secs(30));
            assert_eq!(player.times(&second).0, Duration::ZERO);
            assert_eq!(player.shown("a"), Shown::Idle);
        });
    }
}
