//! "Record a video clip" of the + menu: camera, screen or window for up to a minute, then a look
//! at it, the choice of its start and end, and into the message box.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use app_ui_kit::settings_rows::{Choice, select_with_width};
use app_ui_kit::spoken::{SpokenControl as _, read_news, read_text};
use app_ui_kit::theme;
use app_viewers::video_player::{
    self, PlaybackPhase, PlayerCommand, PlayerUpdate, VideoPlayerSession,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use image::{Frame, RgbaImage};
use state::video_clips::{
    ClipPreview, ClipRecorder, LONGEST, RawClip, ShareKind, ShareSource, TempPath, clip_on_disk,
    clip_sources,
};

use super::Composer;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};

pub const CLIP_DIALOG_TAG: &str = "composer/clip";
pub const CLIP_RECORD_TAG: &str = "composer/clip-record";
pub const CLIP_ADD_TAG: &str = "composer/clip-add";
const DIALOG_WIDTH: f32 = 640.;
const PICTURE_HEIGHT: f32 = 342.;
const PICTURE_RADIUS: f32 = 8.;
const STRIP_HEIGHT: f32 = 44.;
const STRIP_STILLS: usize = 10;
const SOURCE_WIDTH: f32 = 280.;
const TICK: Duration = Duration::from_millis(100);
/// A clip shorter than this is a slip of the hand.
const SHORTEST: Duration = Duration::from_secs(1);

enum Step {
    /// The picture runs, nothing is recorded yet.
    Ready,
    Recording,
    /// The last pictures and the sound come in.
    Finishing,
    Review(Review),
    Uploading(Review),
}

struct Review {
    clip: Arc<RawClip>,
    stills: Vec<Arc<Image>>,
    range: Entity<SliderState>,
    playback: Option<Playback>,
    opening: Option<Task<()>>,
    /// Shown by the player of the system, gone with the review.
    handed_out: Option<TempPath>,
    _subscription: Subscription,
}

/// The chosen part, played in place of the picture. The file goes with it.
struct Playback {
    session: VideoPlayerSession,
    phase: PlaybackPhase,
    frame: Option<Arc<RenderImage>>,
    _file: TempPath,
    _updates: Task<()>,
}

impl Playback {
    fn is_running(&self) -> bool {
        matches!(self.phase, PlaybackPhase::Loading | PlaybackPhase::Playing)
    }
}

impl Review {
    fn chosen(&self, cx: &App) -> (Duration, Duration) {
        let value = self.range.read(cx).value();
        let seconds = |value: f32| Duration::from_secs_f32(value.max(0.));
        let end = seconds(value.end()).max(SHORTEST).min(self.clip.length());
        (
            seconds(value.start()).min(end.saturating_sub(SHORTEST)),
            end,
        )
    }

    fn still(&self, at: Duration) -> Option<Arc<Image>> {
        let index = (self.clip.stills().iter()).rposition(|still| still.at <= at);
        self.stills.get(index.unwrap_or_default()).cloned()
    }
}

pub(super) struct ClipDialog {
    app: Entity<AppState>,
    composer: WeakEntity<Composer>,
    conversation_id: String,
    focus: FocusHandle,
    sources: Vec<ShareSource>,
    source: ShareSource,
    with_sound: bool,
    preview: ClipPreview,
    recorder: Option<ClipRecorder>,
    /// Why the source stopped by itself, from its own thread.
    ended: Arc<Mutex<Option<String>>>,
    /// What to tell below the picture.
    problem: Option<String>,
    step: Step,
    _release: Subscription,
}

fn clock(time: Duration) -> String {
    let seconds = time.as_secs();
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

fn source_name(source: &ShareSource, number: usize) -> String {
    let title = source.title.trim();
    match source.kind {
        _ if !title.is_empty() => title.to_owned(),
        ShareKind::Camera => tr("calls.prejoin.default_camera"),
        ShareKind::Screen if number > 0 => {
            tr_with("calls.share.screen_n", &[("n", &number.to_string())])
        }
        ShareKind::Screen => tr("calls.share.entire_screen"),
        ShareKind::Window => tr("composer.clip.windows"),
    }
}

fn not_played(detail: &str) -> String {
    tr_with("video_viewer.failed", &[("detail", detail)])
}

impl ClipDialog {
    fn new(
        app: Entity<AppState>,
        composer: WeakEntity<Composer>,
        conversation_id: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let (preview, mut frames) = ClipPreview::new();
        cx.spawn(async move |this, cx| {
            while frames.recv().await.is_some() {
                let taken = this.update(cx, |dialog, cx| {
                    dialog.preview.take_frames(cx);
                    cx.notify();
                });
                if taken.is_err() {
                    return;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update(cx, |dialog, cx| dialog.tick(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        let source = app.read(cx).clip_camera();
        if !app.read(cx).mode.demo {
            cx.spawn(async move |this, cx| {
                let sources = cx
                    .background_executor()
                    .spawn(async { clip_sources() })
                    .await;
                this.update(cx, |dialog, cx| {
                    dialog.sources = sources;
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let release = cx.on_release(|dialog, cx| {
            dialog.preview.clear(cx);
            if let Step::Review(review) = &mut dialog.step
                && let Some(frame) = (review.playback.take()).and_then(|playback| playback.frame)
            {
                cx.drop_image(frame, None);
            }
        });
        let mut dialog = ClipDialog {
            focus: cx.focus_handle(),
            sources: vec![source.clone()],
            source,
            with_sound: true,
            preview,
            recorder: None,
            ended: Arc::default(),
            problem: None,
            step: Step::Ready,
            app,
            composer,
            conversation_id,
            _release: release,
        };
        dialog.open_source(cx);
        dialog
    }

    fn open_source(&mut self, cx: &mut Context<Self>) {
        self.end_playback(cx);
        // The old one lets go of the camera first.
        self.recorder = None;
        self.preview.clear(cx);
        self.ended = Arc::default();
        self.problem = None;
        self.step = Step::Ready;
        if self.app.read(cx).call.is_some() {
            self.problem = Some(tr("composer.clip.in_call"));
            return cx.notify();
        }
        let ended = self.ended.clone();
        let opened = self.app.read(cx).open_clip_recorder(
            self.source.clone(),
            self.preview.show(),
            move |reason| {
                if let Ok(mut ended) = ended.lock() {
                    *ended = Some(reason.unwrap_or_default());
                }
            },
        );
        match opened {
            Ok(recorder) => self.recorder = Some(recorder),
            Err(error) => self.fail(&error),
        }
        cx.notify();
    }

    fn fail(&mut self, detail: &str) {
        self.recorder = None;
        self.step = Step::Ready;
        self.problem = Some(tr_with(
            "composer.voice.not_recorded",
            &[("detail", detail)],
        ));
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        if self.recorder.is_some() && self.app.read(cx).call.is_some() {
            // The call needs the camera and the microphone. What was recorded until then is kept.
            match self.step {
                Step::Recording => self.stop(cx),
                _ => self.open_source(cx),
            }
            return;
        }
        let stopped = self.ended.lock().ok().and_then(|mut ended| ended.take());
        if matches!(self.step, Step::Recording) {
            let refused = (self.recorder.as_ref()).and_then(ClipRecorder::failure);
            let full = (self.recorder.as_ref())
                .and_then(ClipRecorder::elapsed)
                .is_some_and(|elapsed| elapsed >= LONGEST);
            if let Some(refused) = refused {
                self.fail(&refused);
            } else if full || stopped.is_some() {
                // What was recorded until then is kept.
                self.stop(cx);
            }
            cx.notify();
        } else if let (Step::Ready, Some(reason)) = (&self.step, stopped) {
            self.fail(&reason);
            cx.notify();
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if self.recorder.is_none() {
            return self.open_source(cx);
        }
        let microphone = (self.with_sound)
            .then(|| self.app.read(cx).clip_microphone())
            .flatten();
        if let Some(recorder) = &mut self.recorder {
            recorder.record(microphone);
            self.problem = None;
            self.step = Step::Recording;
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(recorder) = self.recorder.take() else {
            return;
        };
        self.step = Step::Finishing;
        let finished = cx
            .background_executor()
            .spawn(async move { recorder.finish() });
        cx.spawn(async move |this, cx| {
            let finished = finished.await;
            this.update(cx, |dialog, cx| {
                match finished {
                    Ok(clip) => dialog.review(clip, cx),
                    Err(error) => dialog.fail(&error),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn review(&mut self, clip: RawClip, cx: &mut Context<Self>) {
        self.problem = (clip.microphone_failed).then(|| tr("composer.clip.silent"));
        let length = clip.length().as_secs_f32().max(0.1);
        let range = cx.new(|_| {
            SliderState::new()
                .max(length)
                .step(0.1)
                .default_value(0. ..length)
        });
        let subscription = cx.subscribe(&range, |dialog, _, _: &SliderEvent, cx| {
            dialog.end_playback(cx);
            cx.notify();
        });
        let stills = (clip.stills().iter())
            .map(|still| Arc::new(Image::from_bytes(ImageFormat::Jpeg, still.jpeg.to_vec())))
            .collect();
        self.step = Step::Review(Review {
            clip: Arc::new(clip),
            stills,
            range,
            playback: None,
            opening: None,
            handed_out: None,
            _subscription: subscription,
        });
    }

    fn play(&mut self, cx: &mut Context<Self>) {
        let Step::Review(review) = &mut self.step else {
            return;
        };
        if let Some(playback) = &review.playback {
            return playback.session.send(PlayerCommand::TogglePause);
        }
        let (start, end) = review.chosen(cx);
        let clip = review.clip.cut(start, end);
        self.problem = None;
        let written = cx
            .background_executor()
            .spawn(async move { (clip_on_disk(&clip), video_player::available()) });
        review.opening = Some(cx.spawn(async move |this, cx| {
            let (written, in_app) = written.await;
            this.update(cx, |dialog, cx| dialog.play_file(written, in_app, cx))
                .ok();
        }));
        cx.notify();
    }

    fn play_file(
        &mut self,
        written: Result<TempPath, String>,
        in_app: bool,
        cx: &mut Context<Self>,
    ) {
        let Step::Review(review) = &mut self.step else {
            return;
        };
        let opened = match written {
            Ok(file) if !in_app => {
                cx.open_with_system(&file);
                review.handed_out = Some(file);
                return;
            }
            Ok(file) => video_player::open(file.to_path_buf()).map(|session| (session, file)),
            Err(error) => Err(error),
        };
        match opened {
            Ok((session, file)) => {
                let updates = session.updates();
                let updates = cx.spawn(async move |this, cx| {
                    while let Some(update) = updates.next().await {
                        let shown = this.update(cx, |dialog, cx| dialog.show_played(update, cx));
                        if shown.is_err() {
                            break;
                        }
                    }
                });
                review.playback = Some(Playback {
                    session,
                    phase: PlaybackPhase::Loading,
                    frame: None,
                    _file: file,
                    _updates: updates,
                });
            }
            Err(error) => self.problem = Some(not_played(&error)),
        }
        cx.notify();
    }

    fn show_played(&mut self, update: PlayerUpdate, cx: &mut Context<Self>) {
        let Step::Review(review) = &mut self.step else {
            return;
        };
        let Some(playback) = &mut review.playback else {
            return;
        };
        playback.phase = update.snapshot.phase;
        let picture = update.frame.and_then(|frame| {
            let pixels = RgbaImage::from_raw(frame.width, frame.height, frame.bgra)?;
            Some(Arc::new(RenderImage::new(vec![Frame::new(pixels)])))
        });
        if let Some(picture) = picture
            && let Some(previous) = playback.frame.replace(picture)
        {
            cx.drop_image(previous, None);
        }
        match &playback.phase {
            PlaybackPhase::Ended => self.end_playback(cx),
            PlaybackPhase::Error(error) => {
                self.problem = Some(not_played(error));
                self.end_playback(cx);
            }
            _ => {}
        }
        cx.notify();
    }

    fn end_playback(&mut self, cx: &mut Context<Self>) {
        let Step::Review(review) = &mut self.step else {
            return;
        };
        review.opening = None;
        if let Some(playback) = review.playback.take()
            && let Some(frame) = playback.frame
        {
            cx.drop_image(frame, None);
        }
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.end_playback(cx);
        let review = match std::mem::replace(&mut self.step, Step::Finishing) {
            Step::Review(review) => review,
            other => {
                self.step = other;
                return;
            }
        };
        let (start, end) = review.chosen(cx);
        let clip = review.clip.cut(start, end);
        self.problem = None;
        self.step = Step::Uploading(review);
        let (app, conversation_id) = (self.app.clone(), self.conversation_id.clone());
        let uploaded = app.update(cx, |state, cx| state.upload_clip(conversation_id, clip, cx));
        let dialog_id = window.top_dialog(cx);
        cx.spawn_in(window, async move |this, cx| {
            let uploaded = uploaded
                .await
                .unwrap_or_else(|_| Err(tr("conversation.notice.not_connected")));
            this.update_in(cx, |dialog, window, cx| {
                let added = uploaded.and_then(|(conversation_id, picture)| {
                    let placed = dialog.composer.update(cx, |composer, cx| {
                        let same = composer.conversation_id.as_deref();
                        let same = same == Some(conversation_id.as_str())
                            || same == Some(dialog.conversation_id.as_str());
                        if same {
                            composer.insert_remote_image(picture, window, cx);
                        }
                        same
                    });
                    match placed {
                        Ok(true) => Ok(()),
                        _ => Err(tr("conversation.notice.not_connected")),
                    }
                });
                match added {
                    Ok(()) => window.close_dialog_id(dialog_id, cx),
                    Err(error) => {
                        let step = std::mem::replace(&mut dialog.step, Step::Ready);
                        if let Step::Uploading(review) = step {
                            dialog.step = Step::Review(review);
                        }
                        let detail = [("detail", error.as_str())];
                        dialog.problem = Some(tr_with("composer.clip.not_added", &detail));
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn picture(&self, cx: &App) -> impl IntoElement {
        let frame = div()
            .debug_selector(|| "composer/clip-picture".into())
            .w_full()
            .h(px(PICTURE_HEIGHT))
            .flex_none()
            .rounded(px(PICTURE_RADIUS))
            .overflow_hidden()
            .bg(theme::background())
            .flex()
            .items_center()
            .justify_center()
            .text_size(theme::text_label())
            .text_color(theme::text_muted());
        let shown = match &self.step {
            Step::Review(review) | Step::Uploading(review) => (review.playback.as_ref())
                .and_then(|playback| playback.frame.clone())
                .map(ImageSource::Render)
                .or_else(|| review.still(review.chosen(cx).0).map(ImageSource::Image)),
            _ => self.preview.image().map(ImageSource::Render),
        };
        match shown {
            Some(picture) => frame.child(img(picture).size_full().object_fit(ObjectFit::Contain)),
            None if self.recorder.is_none() => frame,
            None if self.source.kind == ShareKind::Camera => {
                frame.child(tr("calls.prejoin.starting_camera"))
            }
            None => frame.child(tr("composer.clip.pick")),
        }
    }

    fn source_choice(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let screens = (self.sources.iter()).filter(|source| source.kind == ShareKind::Screen);
        let several = screens.count() > 1;
        let mut screen = 0;
        let mut names = self.sources.iter().map(|source| {
            let number = match source.kind {
                ShareKind::Screen if several => {
                    screen += 1;
                    screen
                }
                _ => 0,
            };
            (source.clone(), source_name(source, number))
        });
        let names: Vec<_> = names.by_ref().collect();
        let current = (names.iter())
            .find(|(source, _)| same_source(source, &self.source))
            .map_or_else(|| source_name(&self.source, 0), |(_, name)| name.clone());
        let dialog = cx.weak_entity();
        let choices = names
            .into_iter()
            .map(|(source, name)| {
                let dialog = dialog.clone();
                let checked = same_source(&source, &self.source);
                Choice::new(name, checked, move |cx| {
                    let source = source.clone();
                    dialog
                        .update(cx, |dialog, cx| {
                            dialog.source = source;
                            dialog.open_source(cx);
                        })
                        .ok();
                })
            })
            .collect();
        div()
            .id("composer-clip-source-group")
            .group_named(tr("composer.clip.source"))
            .child(select_with_width(
                "composer-clip-source",
                current,
                SOURCE_WIDTH,
                false,
                choices,
            ))
    }

    fn strip(&self, review: &Review, disabled: bool, cx: &App) -> impl IntoElement {
        let (start, end) = review.chosen(cx);
        let count = review.stills.len().min(STRIP_STILLS);
        let stills = (0..count).filter_map(|index| {
            let still = review.stills.get(index * review.stills.len() / count)?;
            Some(
                img(ImageSource::Image(still.clone()))
                    .h_full()
                    .flex_1()
                    .min_w_0()
                    .object_fit(ObjectFit::Cover),
            )
        });
        v_flex()
            .id("composer-clip-trim")
            .group_named(tr("composer.clip.trim"))
            .w_full()
            .gap(px(6.))
            .child(
                h_flex()
                    .w_full()
                    .h(px(STRIP_HEIGHT))
                    .rounded(px(6.))
                    .overflow_hidden()
                    .children(stills),
            )
            .child(
                Slider::new(&review.range)
                    .disabled(disabled)
                    .accessibility_start_label(tr("composer.clip.trim_start"))
                    .accessibility_label(tr("composer.clip.trim_end")),
            )
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(read_text("clip-trim-name", tr("composer.clip.trim")))
                    .child(read_text(
                        "clip-trim-times",
                        format!("{} - {}", clock(start), clock(end)),
                    )),
            )
    }

    fn controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let row = h_flex().w_full().items_center().gap(px(12.));
        match &self.step {
            Step::Ready => row
                .child(self.source_choice(cx))
                .child(div().flex_1())
                .child(
                    Switch::new("composer-clip-microphone")
                        .checked(self.with_sound)
                        .label(tr("composer.clip.microphone"))
                        .on_click(cx.listener(|dialog, checked: &bool, _, cx| {
                            dialog.with_sound = *checked;
                            cx.notify();
                        })),
                )
                .into_any_element(),
            Step::Recording | Step::Finishing => {
                let elapsed = (self.recorder.as_ref())
                    .and_then(ClipRecorder::elapsed)
                    .unwrap_or_default();
                let done = elapsed.as_secs_f32() / LONGEST.as_secs_f32();
                row.child(div().size(px(10.)).rounded_full().bg(theme::red()))
                    .child(
                        div()
                            .flex_none()
                            .text_size(theme::text_label())
                            .child(format!("{} / {}", clock(elapsed), clock(LONGEST))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h(px(4.))
                            .rounded_full()
                            .overflow_hidden()
                            .bg(theme::row_hover())
                            .child(div().h_full().w(relative(done)).bg(theme::red())),
                    )
                    .into_any_element()
            }
            Step::Review(review) => self.strip(review, false, cx).into_any_element(),
            Step::Uploading(review) => self.strip(review, true, cx).into_any_element(),
        }
    }

    fn footer(this: &Entity<Self>, cx: &App) -> DialogFooter {
        let dialog = this.read(cx);
        let press = |run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
            let this = this.clone();
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                this.update(cx, |dialog, cx| run(dialog, window, cx));
            }
        };
        let footer = DialogFooter::new();
        let cancel = Button::new("composer-clip-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        match &dialog.step {
            Step::Ready => footer.child(cancel).child(
                Button::new("composer-clip-record")
                    .debug_selector(|| CLIP_RECORD_TAG.into())
                    .primary()
                    .disabled(dialog.recorder.is_some() && dialog.preview.image().is_none())
                    .label(tr("composer.clip.start"))
                    .on_click(press(|dialog, _, cx| dialog.start(cx))),
            ),
            Step::Recording | Step::Finishing => footer.child(cancel).child(
                Button::new("composer-clip-stop")
                    .debug_selector(|| CLIP_RECORD_TAG.into())
                    .primary()
                    .disabled(matches!(dialog.step, Step::Finishing))
                    .label(tr("composer.clip.stop"))
                    .on_click(press(|dialog, _, cx| dialog.stop(cx))),
            ),
            Step::Review(review) | Step::Uploading(review) => {
                let running = (review.playback.as_ref()).is_some_and(Playback::is_running);
                let uploading = matches!(dialog.step, Step::Uploading(_));
                footer
                    .child(
                        Button::new("composer-clip-play")
                            .debug_selector(|| "composer/clip-play".into())
                            .disabled(uploading)
                            .label(tr(match running {
                                true => "composer.clip.pause",
                                false => "composer.clip.play",
                            }))
                            .on_click(press(|dialog, _, cx| dialog.play(cx))),
                    )
                    .child(
                        Button::new("composer-clip-retake")
                            .debug_selector(|| "composer/clip-retake".into())
                            .disabled(uploading)
                            .label(tr("composer.clip.retake"))
                            .on_click(press(|dialog, _, cx| dialog.open_source(cx))),
                    )
                    .child(cancel)
                    .child(
                        Button::new("composer-clip-add")
                            .debug_selector(|| CLIP_ADD_TAG.into())
                            .primary()
                            .disabled(uploading)
                            .label(tr(match uploading {
                                true => "composer.clip.uploading",
                                false => "composer.clip.add",
                            }))
                            .on_click(press(|dialog, window, cx| dialog.add(window, cx))),
                    )
            }
        }
    }
}

/// Two cameras differ in their device only.
fn same_source(one: &ShareSource, other: &ShareSource) -> bool {
    (one.kind, one.id) == (other.kind, other.id) && one.camera == other.camera
}

impl Render for ClipDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .debug_selector(|| CLIP_DIALOG_TAG.into())
            .track_focus(&self.focus)
            .w_full()
            .gap(px(12.))
            .child(self.picture(cx))
            .child(self.controls(cx))
            .when_some(self.problem.clone(), |body, problem| {
                body.child(read_news("composer-clip-problem", problem).text_color(theme::red()))
            })
    }
}

impl Composer {
    /// Chats only, and not in a message that is edited.
    pub(super) fn offers_clip(&self, cx: &App) -> bool {
        self.editing.is_none()
            && self.draft_thread.is_none()
            && !self.post_layout()
            && !self.files_refused(cx)
            && self.app.read(cx).can_record_clips()
            && self.conversation_id.as_deref().is_some_and(|id| {
                id == teams_core::NOTES_CHAT_ID
                    || (self.app.read(cx).sidebar.chats.iter()).any(|chat| chat.id == id)
            })
    }

    pub(super) fn open_clip_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(conversation_id) = self.conversation_id.clone() else {
            return;
        };
        if self.app.read(cx).call.is_some() {
            self.app.update(cx, |state, cx| {
                state.raise_notice(tr("composer.clip.in_call"), None, cx)
            });
            return;
        }
        let (app, composer) = (self.app.clone(), cx.weak_entity());
        let form = cx.new(|cx| ClipDialog::new(app, composer, conversation_id, cx));
        window.open_dialog(cx, move |dialog: Dialog, _, cx| {
            dialog
                .title(tr("composer.clip.title"))
                .w(px(DIALOG_WIDTH))
                .overlay_closable(false)
                .on_ok(|_, _, _| false)
                .child(form.clone())
                .footer(ClipDialog::footer(&form, cx))
        });
    }
}
