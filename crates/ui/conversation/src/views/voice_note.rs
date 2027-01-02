//! A voice message as Teams web draws it: play or pause, a slider and the time that is left. One
//! recording plays at a time, in every window.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use app_desktop::voice_player::{Playback, Recording};
use app_ui_kit::key_stops::key_stops_wanted;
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
/// How far an arrow key moves the slider.
const STEP: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(200);
/// The loader gives up earlier; this ends the wait when it never answers.
const LOAD_TICKS: usize = 5 * 90;

pub const PLAY_TAG: &str = "voice-note/play";
pub const TRACK_TAG: &str = "voice-note/track";

actions!(voice_slider, [Back, Forward, ToStart, ToEnd]);

const SLIDER_CONTEXT: &str = "VoiceSlider";

pub fn bind_keys(cx: &mut App) {
    let context = Some(SLIDER_CONTEXT);
    cx.bind_keys([
        KeyBinding::new("left", Back, context),
        KeyBinding::new("down", Back, context),
        KeyBinding::new("right", Forward, context),
        KeyBinding::new("up", Forward, context),
        KeyBinding::new("home", ToStart, context),
        KeyBinding::new("end", ToEnd, context),
    ]);
}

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
    /// Where a recording was left and its length, as long as the app runs.
    places: HashMap<String, (Duration, Duration)>,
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
            None => (self.places.get(&note.url).copied()).unwrap_or((Duration::ZERO, written)),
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

    /// Moves to where `find` says, from the place and the length, and returns that place.
    fn seek(
        &mut self,
        note: &VoiceNote,
        find: impl FnOnce(Duration, Duration) -> Duration,
        cx: &mut Context<Self>,
    ) -> Duration {
        let (place, length) = self.times(note);
        let place = find(place, length).min(length);
        match self.playback(&note.url) {
            Some(playback) => playback.seek(place),
            None => {
                self.places.insert(note.url.clone(), (place, length));
            }
        }
        cx.notify();
        place
    }

    /// Keeps the place of the one before, which stops.
    fn leave(&mut self) {
        if let Some(active) = self.active.take()
            && let Phase::Playing(playback) = active.phase
            && !playback.ended()
        {
            let times = (playback.position(), playback.length());
            self.places.insert(active.url, times);
        }
    }

    fn load(&mut self, app: Entity<AppState>, url: String, cx: &mut Context<Self>) {
        self.leave();
        let wanted = url.clone();
        let work = cx.spawn(async move |this, cx| {
            let recording = recording(&app, &wanted, cx).await;
            let started = this.update(cx, |this, cx| {
                let (from, _) = this.places.remove(&wanted).unwrap_or_default();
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
            let track = VoiceTrack {
                note: note.clone(),
                id: format!("{id}-track").into(),
                times,
                is_playing: shown == Shown::Playing,
                enabled,
                is_stop: enabled && key_stops_wanted(),
            };
            card.child(left_to_right(track)).child(
                div()
                    .flex_none()
                    .text_size(theme::text_small())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(clock(time_left(times))),
            )
        })
        .into_any_element()
}

#[derive(IntoElement)]
struct VoiceTrack {
    note: VoiceNote,
    id: SharedString,
    /// The place and the length.
    times: (Duration, Duration),
    is_playing: bool,
    enabled: bool,
    is_stop: bool,
}

/// What a screen reader is told of the place. It reads out each change while the slider has the
/// keyboard, and would talk over the recording.
struct Told {
    focus: FocusHandle,
    place: Duration,
}

impl VoiceTrack {
    fn share(&self) -> f32 {
        let (place, length) = self.times;
        match length.is_zero() {
            true => 0.,
            false => (place.as_secs_f32() / length.as_secs_f32()).clamp(0., 1.),
        }
    }

    fn told(&self, window: &mut Window, cx: &mut App) -> Entity<Told> {
        let told = window.use_keyed_state(self.id.clone(), cx, |_, cx| Told {
            focus: cx.focus_handle().tab_index(0).tab_stop(true),
            place: Duration::ZERO,
        });
        let holds_still = self.is_playing && told.read(cx).focus.is_focused(window);
        if !holds_still {
            told.update(cx, |told, _| told.place = self.times.0);
        }
        told
    }

    /// Moves the recording, and tells the new place.
    fn seek(&self, told: &Entity<Told>) -> Seek {
        let (note, told) = (self.note.clone(), told.clone());
        Rc::new(move |find, cx| {
            let place = voice_player(cx).update(cx, |player, cx| player.seek(&note, find, cx));
            told.update(cx, |told, _| told.place = place);
        })
    }

    /// How far the keys go. A recording that plays is over at its end and goes back to its start,
    /// so they leave its last second.
    fn end_for_keys(&self) -> Duration {
        let (place, length) = self.times;
        match self.is_playing {
            true => length.saturating_sub(STEP).max(place),
            false => length,
        }
    }
}

/// Finds the new place from the place and the length.
type Find<'a> = &'a dyn Fn(Duration, Duration) -> Duration;
type Seek = Rc<dyn Fn(Find, &mut App)>;

impl RenderOnce for VoiceTrack {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let told = self.told(window, cx);
        let seek = self.seek(&told);
        let Told { focus, place } = told.read(cx);
        let told_place = Duration::from_secs(place.as_secs());
        let (share, length, end) = (self.share(), self.times.1, self.end_for_keys());
        div()
            .id(ElementId::Name(self.id.clone()))
            .debug_selector(|| TRACK_TAG.into())
            .role(Role::Slider)
            .aria_label(tr("voice_note.position"))
            .aria_numeric_value(told_place.as_secs_f64())
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(length.as_secs() as f64)
            .aria_numeric_value_step(STEP.as_secs_f64())
            .relative()
            .min_w_0()
            .flex_1()
            .h(px(BUTTON))
            .children(slider_drawing(share))
            .when(self.is_stop, |track| {
                track.track_focus(focus).key_context(SLIDER_CONTEXT)
            })
            .when(self.enabled, |track| {
                let track = moved_by_keys(track, &seek, end);
                let track = moved_by_screen_reader(track, &seek, told_place, end);
                moved_by_mouse(track, &seek)
            })
    }
}

fn back(seek: &Seek) -> impl Fn(&mut App) + use<> {
    let seek = seek.clone();
    move |cx| seek(&|place, _| place.saturating_sub(STEP), cx)
}

fn forward(seek: &Seek, end: Duration) -> impl Fn(&mut App) + use<> {
    let seek = seek.clone();
    move |cx| seek(&|place, _| (place + STEP).min(end.max(place)), cx)
}

fn moved_by_keys(track: Stateful<Div>, seek: &Seek, end: Duration) -> Stateful<Div> {
    let (back, forward) = (back(seek), forward(seek, end));
    let (to_start, to_end) = (seek.clone(), seek.clone());
    track
        .on_action(move |_: &Back, _, cx| back(cx))
        .on_action(move |_: &Forward, _, cx| forward(cx))
        .on_action(move |_: &ToStart, _, cx| to_start(&|_, _| Duration::ZERO, cx))
        .on_action(move |_: &ToEnd, _, cx| to_end(&|_, _| end, cx))
}

/// macOS asks for a step, Windows and Linux for a value.
fn moved_by_screen_reader(
    track: Stateful<Div>,
    seek: &Seek,
    told: Duration,
    end: Duration,
) -> Stateful<Div> {
    let (back, forward) = (back(seek), forward(seek, end));
    let to_value = seek.clone();
    track
        .on_a11y_action(AccessibleAction::Decrement, move |_, _, cx| back(cx))
        .on_a11y_action(AccessibleAction::Increment, move |_, _, cx| forward(cx))
        .on_a11y_action(AccessibleAction::SetValue, move |value, _, cx| {
            if let Some(wanted) = wanted_place(value) {
                let to_wanted = |place, _| place_for(wanted, told, place).min(end.max(place));
                to_value(&to_wanted, cx);
            }
        })
}

/// A step arrives as the place that was told and one step more or less. The recording has played on
/// since then, so the step goes from where it is now.
fn place_for(wanted: Duration, told: Duration, place: Duration) -> Duration {
    if wanted == told + STEP {
        place + STEP
    } else if wanted + STEP == told {
        place.saturating_sub(STEP)
    } else {
        wanted
    }
}

fn wanted_place(value: Option<&accesskit::ActionData>) -> Option<Duration> {
    match value {
        Some(accesskit::ActionData::NumericValue(seconds)) => {
            Duration::try_from_secs_f64(seconds.max(0.)).ok()
        }
        _ => None,
    }
}

fn moved_by_mouse(track: Stateful<Div>, seek: &Seek) -> Stateful<Div> {
    let bounds: Rc<Cell<Bounds<Pixels>>> = Rc::default();
    let seen = bounds.clone();
    let seek = seek.clone();
    let seek_to_pointer = move |x: Pixels, cx: &mut App| {
        let bounds = bounds.get();
        let width = f32::from(bounds.size.width) - THUMB;
        if width > 0. {
            let share = (f32::from(x - bounds.left()) - THUMB / 2.) / width;
            seek(&|_, length| length.mul_f32(share.clamp(0., 1.)), cx);
        }
    };
    let (press, drag) = (seek_to_pointer.clone(), seek_to_pointer);
    track
        .child(
            canvas(move |bounds, _, _| seen.set(bounds), |_, _, _, _| {})
                .absolute()
                .size_full(),
        )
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
}

/// The line, its played part and the thumb.
fn slider_drawing(share: f32) -> [Div; 3] {
    let thumb = div()
        .absolute()
        .left(relative(share))
        .top(px((BUTTON - THUMB) / 2.))
        .size(px(THUMB))
        .rounded_full()
        .bg(theme::accent());
    [
        line().w_full().bg(theme::text_muted().opacity(0.4)),
        line().w(relative(share)).bg(theme::accent()),
        div()
            .absolute()
            .left_0()
            .right(px(THUMB))
            .h_full()
            .child(thumb),
    ]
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
    use gpui_kit::accesskit::ActionData;
    use gpui_kit::{
        Context, IntoElement, ParentElement as _, Render, Styled as _, TestAppContext,
        VisualTestContext, Window, div,
    };
    use teams_core::VoiceNote;

    use super::{
        Shown, VoiceTrack, bind_keys, clock, place_for, time_left, voice_player, wanted_place,
    };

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
            player.seek(&first, |_, length| length / 2, cx);
            assert_eq!(player.times(&first).0, Duration::from_secs(30));
            assert_eq!(player.times(&second).0, Duration::ZERO);
            assert_eq!(player.shown("a"), Shown::Idle);
        });
    }

    /// A message that is at `place` of ten seconds.
    struct Message {
        place: Duration,
        is_playing: bool,
    }

    impl Render for Message {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().flex().child(VoiceTrack {
                note: note("a", 10),
                id: "slider".into(),
                times: (self.place, Duration::from_secs(10)),
                is_playing: self.is_playing,
                enabled: true,
                is_stop: true,
            })
        }
    }

    fn spoken_place(visual: &mut VisualTestContext) -> f64 {
        let tree = visual.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            window
                .debug_a11y_tree_json()
                .expect("an accessibility tree")
        });
        let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
        let mut nodes = tree["nodes"].as_object().unwrap().values();
        let slider = nodes.find(|node| node["aria"]["role"] == "Slider");
        slider.unwrap()["aria"]["numeric_value"].as_f64().unwrap()
    }

    /// Otherwise a screen reader talks over the recording, second by second.
    #[gpui_kit::test]
    fn the_spoken_place_holds_still_while_it_plays_until_a_key(cx: &mut TestAppContext) {
        cx.update(bind_keys);
        let (message, visual) = cx.add_window_view(|window, _| {
            window.activate_a11y_for_test();
            Message {
                place: Duration::from_secs(3),
                is_playing: true,
            }
        });
        let go_to = |visual: &mut VisualTestContext, seconds: u64, is_playing: bool| {
            message.update(visual, |message, _| {
                message.place = Duration::from_secs(seconds);
                message.is_playing = is_playing;
            });
            spoken_place(visual)
        };
        assert_eq!(spoken_place(visual), 3.);
        assert_eq!(go_to(visual, 4, true), 4.);
        visual.update(|window, cx| window.focus_next(cx));
        assert_eq!(go_to(visual, 5, true), 4.);
        // The end would finish the recording, which then starts again.
        visual.simulate_keystrokes("end");
        assert_eq!(spoken_place(visual), 9.);
        visual.simulate_keystrokes("right left");
        assert_eq!(spoken_place(visual), 8.);
        assert_eq!(go_to(visual, 6, false), 6.);
        visual.simulate_keystrokes("end");
        let place = cx
            .update(voice_player)
            .update(cx, |player, _| player.times(&note("a", 10)).0);
        assert_eq!(place, Duration::from_secs(10));
    }

    #[test]
    fn a_screen_reader_asks_for_a_place_in_seconds() {
        let wanted = |seconds: f64| wanted_place(Some(&ActionData::NumericValue(seconds)));
        assert_eq!(wanted(2.), Some(Duration::from_secs(2)));
        assert_eq!(wanted(-2.), Some(Duration::ZERO));
        assert_eq!(wanted(f64::INFINITY), None);
        assert_eq!(wanted_place(None), None);
    }

    #[test]
    fn a_step_of_a_screen_reader_goes_from_where_the_recording_is_now() {
        let seconds = Duration::from_secs;
        for (wanted, place) in [(5, 31), (3, 29), (4, 4), (6, 6), (0, 0)] {
            let found = place_for(seconds(wanted), seconds(4), seconds(30));
            assert_eq!(found, seconds(place), "{wanted}");
        }
        assert_eq!(place_for(seconds(0), seconds(1), seconds(0)), seconds(0));
    }

    /// Teams leaves the length out at times, and the recording knows it only once it was loaded.
    #[gpui_kit::test]
    fn a_recording_that_was_left_keeps_its_length(cx: &mut TestAppContext) {
        let without_length = note("a", 0);
        let player = cx.update(voice_player);
        player.update(cx, |player, cx| {
            let known = (Duration::from_secs(3), Duration::from_secs(6));
            player.places.insert("a".into(), known);
            assert_eq!(player.times(&without_length), known);
            player.seek(&without_length, |place, _| place * 3, cx);
            assert_eq!(player.times(&without_length), (known.1, known.1));
        });
    }
}
