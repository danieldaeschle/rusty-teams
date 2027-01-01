use app_ui_kit::spoken::read_news;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use app_ui_kit::spinner::spinner;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use image::{Frame, RgbaImage};

use super::image_memory::bounded;
use super::image_viewer::{
    BACKDROP, BUTTON_RADIUS, BUTTON_SIZE, DISABLED_OPACITY, HEADER_HEIGHT, SIDE_PADDING,
    control_button, header_left_padding, sender_heading,
};
use super::shortcuts::ToggleCallFullscreen;
use super::widgets::symbol;
use super::window_drag::moves_window;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::image_view_gallery::VideoClipRequest;
use crate::image_view_math::{Pair, display_size, image_origin};
use crate::theme;
use crate::video_player::{
    self, DecodedFrame, PlaybackPhase, PlayerCommand, PlayerSnapshot, PlayerUpdate, SPEEDS,
    VideoPlayerSession, format_timecode, next_speed, progress_fraction, scrub_position,
    speed_label,
};
use crate::window_corners::WindowCorners as _;

const CONTROLS_HEIGHT: f32 = 48.;
const CONTROLS_MAX_WIDTH: f32 = 720.;
const CAPTION_HEIGHT: f32 = 22.;
const FOOTER_BOTTOM_PADDING: f32 = 12.;
const TIMECODE_WIDTH: f32 = 96.;
const SPEED_WIDTH: f32 = 48.;
const SEEK_HIT_HEIGHT: f32 = 24.;
const TRACK_HEIGHT: f32 = 4.;
const THUMB_SIZE: f32 = 12.;
const SEEK_STEP_SECS: f64 = 5.;
const CENTER_BUTTON_SIZE: f32 = 56.;
const ERROR_TEXT_MAX_WIDTH: f32 = 480.;

pub enum VideoViewerEvent {
    Close,
}

pub struct VideoViewer {
    app: Entity<AppState>,
    request: VideoClipRequest,
    session: Option<VideoPlayerSession>,
    snapshot: PlayerSnapshot,
    frame: Option<Arc<RenderImage>>,
    scrub_secs: Option<f64>,
    speed: f64,
    speed_menu_open: bool,
    track: Rc<Cell<Bounds<Pixels>>>,
    entered_fullscreen: bool,
    under_traffic_lights: bool,
    focus_handle: FocusHandle,
    _observation: Subscription,
    _updates: Option<Task<()>>,
}

impl EventEmitter<VideoViewerEvent> for VideoViewer {}

fn contain_scale(source: Pair, stage: Pair) -> f32 {
    if source.0 <= 0. || source.1 <= 0. || stage.0 <= 0. || stage.1 <= 0. {
        return 1.;
    }
    (stage.0 / source.0).min(stage.1 / source.1)
}

fn render_image(frame: DecodedFrame) -> Option<Arc<RenderImage>> {
    let pixels = RgbaImage::from_raw(frame.width, frame.height, frame.bgra)?;
    Some(Arc::new(RenderImage::new(vec![Frame::new(pixels)])))
}

impl VideoViewer {
    pub fn new(
        app: Entity<AppState>,
        request: VideoClipRequest,
        under_traffic_lights: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let observation = cx.observe(&app, |_, _, cx| cx.notify());
        let (session, snapshot) = match video_player::open(request.path.clone()) {
            Ok(session) => (Some(session), PlayerSnapshot::default()),
            Err(error) => (
                None,
                PlayerSnapshot {
                    phase: PlaybackPhase::Error(error),
                    ..PlayerSnapshot::default()
                },
            ),
        };
        let updates = session.as_ref().map(|session| {
            let updates = session.updates();
            cx.spawn_in(window, async move |this, cx| {
                while let Some(update) = updates.next().await {
                    let applied = this.update_in(cx, |this, window, cx| {
                        this.apply(update, window, cx);
                    });
                    if applied.is_err() {
                        break;
                    }
                }
            })
        });
        cx.on_release_in(window, |this, window, _| {
            if let Some(frame) = this.frame.take() {
                window.drop_image(frame).ok();
            }
            if this.entered_fullscreen && window.is_fullscreen() {
                window.toggle_fullscreen();
            }
        })
        .detach();
        VideoViewer {
            app,
            request,
            session,
            snapshot,
            frame: None,
            scrub_secs: None,
            speed: 1.,
            speed_menu_open: false,
            track: Rc::default(),
            entered_fullscreen: false,
            under_traffic_lights: cfg!(target_os = "macos") && under_traffic_lights,
            focus_handle,
            _observation: observation,
            _updates: updates,
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn disarm_fullscreen(&mut self) {
        self.entered_fullscreen = false;
    }

    fn apply(&mut self, update: PlayerUpdate, window: &mut Window, cx: &mut Context<Self>) {
        self.snapshot = update.snapshot;
        if let Some(image) = update.frame.and_then(render_image)
            && let Some(previous) = self.frame.replace(image)
        {
            window.drop_image(previous).ok();
        }
        cx.notify();
    }

    fn send(&self, command: PlayerCommand) {
        if let Some(session) = &self.session {
            session.send(command);
        }
    }

    fn controls_active(&self) -> bool {
        matches!(
            self.snapshot.phase,
            PlaybackPhase::Playing | PlaybackPhase::Paused | PlaybackPhase::Ended
        )
    }

    fn toggle_play(&mut self) {
        self.send(PlayerCommand::TogglePause);
    }

    fn toggle_mute(&mut self) {
        self.send(PlayerCommand::ToggleMute);
    }

    fn set_speed(&mut self, speed: f64, cx: &mut Context<Self>) {
        if !self.controls_active() {
            return;
        }
        self.speed = speed;
        self.send(PlayerCommand::SetSpeed(speed));
        cx.notify();
    }

    fn open_externally(&mut self, cx: &mut Context<Self>) {
        self.send(PlayerCommand::SetPaused(true));
        cx.open_with_system(&self.request.path);
    }

    fn toggle_fullscreen(&mut self, window: &mut Window) {
        self.entered_fullscreen = !window.is_fullscreen();
        window.toggle_fullscreen();
    }

    fn can_scrub(&self) -> bool {
        self.controls_active()
            && self.snapshot.duration_secs.is_finite()
            && self.snapshot.duration_secs > 0.
    }

    fn scrub_to(&mut self, pointer_x: Pixels, cx: &mut Context<Self>) {
        if !self.can_scrub() {
            return;
        }
        let track = self.track.get();
        let width = f32::from(track.size.width);
        if width <= 0. {
            return;
        }
        let seconds = scrub_position(
            f32::from(pointer_x),
            f32::from(track.left()),
            width,
            self.snapshot.duration_secs,
        );
        self.scrub_secs = Some(seconds);
        self.send(PlayerCommand::SeekAbsolute(seconds));
        cx.notify();
    }

    fn end_scrub(&mut self, cx: &mut Context<Self>) {
        if self.scrub_secs.take().is_some() {
            cx.notify();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let in_menu = window
            .context_stack()
            .iter()
            .any(|context| context.contains("PopupMenu"));
        if in_menu {
            cx.stop_propagation();
            return;
        }
        let modifiers = event.keystroke.modifiers;
        if modifiers.alt && modifiers.number_of_modifiers() == 1 && !event.is_held {
            match event.keystroke.key.as_str() {
                "x" => self.set_speed(next_speed(self.speed, true), cx),
                "z" => self.set_speed(next_speed(self.speed, false), cx),
                _ => {}
            }
        }
        let unmodified = !modifiers.modified();
        match (event.keystroke.key.as_str(), unmodified, event.is_held) {
            ("escape", true, false) => cx.emit(VideoViewerEvent::Close),
            ("space", true, false) => self.toggle_play(),
            ("m", true, false) => self.toggle_mute(),
            ("left", true, _) => self.send(PlayerCommand::SeekRelative(-SEEK_STEP_SECS)),
            ("right", true, _) => self.send(PlayerCommand::SeekRelative(SEEK_STEP_SECS)),
            ("f11", true, false) => self.toggle_fullscreen(window),
            _ => {}
        }
        cx.stop_propagation();
    }

    fn footer_height(&self) -> f32 {
        let caption = if self.request.caption.is_empty() {
            0.
        } else {
            CAPTION_HEIGHT
        };
        CONTROLS_HEIGHT + caption + FOOTER_BOTTOM_PADDING
    }

    fn stage_size(&self, window: &Window) -> Pair {
        let viewport = window.viewport_size();
        (
            f32::from(viewport.width).max(1.),
            (f32::from(viewport.height) - HEADER_HEIGHT - self.footer_height()).max(1.),
        )
    }

    fn header(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let subtitle = format!(
            "{} \u{b7} {}",
            self.request.time, self.request.conversation_title
        );
        h_flex()
            .id("video-viewer-header")
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(HEADER_HEIGHT))
            .map(|header| {
                let lights = header_left_padding(self.under_traffic_lights, window.is_fullscreen());
                // The traffic lights stay on the left in every language.
                if mirrored() {
                    header.pr(px(lights)).pl(px(SIDE_PADDING))
                } else {
                    header.pl(px(lights)).pr(px(SIDE_PADDING))
                }
            })
            .gap(px(12.))
            .items_center()
            .child(sender_heading(
                &self.app.read(cx).directory,
                self.request.sender_id.as_deref(),
                self.request.author.clone(),
                subtitle,
            ))
            .child(
                h_flex()
                    .flex_none()
                    .occlude()
                    .gap(px(2.))
                    .items_center()
                    .child(control_button(
                        "video-viewer-open",
                        "open_in_new",
                        tr("video_viewer.open_externally"),
                        true,
                        cx.listener(|this, _, _, cx| this.open_externally(cx)),
                    ))
                    .child(control_button(
                        "video-viewer-fullscreen",
                        "fullscreen",
                        tr("video_viewer.full_screen"),
                        true,
                        cx.listener(|this, _, window, _| this.toggle_fullscreen(window)),
                    ))
                    .child(control_button(
                        "video-viewer-close",
                        "close",
                        tr("video_viewer.close"),
                        true,
                        cx.listener(|_, _, _, cx| cx.emit(VideoViewerEvent::Close)),
                    )),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
    }

    fn picture(&self, stage: Pair, cx: &mut Context<Self>) -> AnyElement {
        if let PlaybackPhase::Error(detail) = &self.snapshot.phase {
            return self.error_panel(
                tr_with("video_viewer.failed", &[("detail", detail.as_str())]),
                cx,
            );
        }
        let shown = self.frame.as_ref().map(|frame| {
            let size = frame.size(0);
            (size.width.0 as u32, size.height.0 as u32)
        });
        let source = shown
            .or(self.snapshot.video_size)
            .or(self.request.declared_size)
            .map_or(stage, |(width, height)| (width as f32, height as f32));
        let display = display_size(source, contain_scale(source, stage));
        let origin = image_origin(display, stage, (0., 0.));
        let poster = self
            .request
            .thumbnail_url
            .as_deref()
            .and_then(|url| self.app.read(cx).directory.image(url))
            .map(|entry| entry.path.clone());
        let content = match (&self.frame, poster) {
            (Some(frame), _) => img(ImageSource::Render(frame.clone()))
                .size_full()
                .object_fit(ObjectFit::Fill)
                .into_any_element(),
            (None, Some(poster)) => img(bounded(poster))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            (None, None) => Empty.into_any_element(),
        };
        let overlay = match self.snapshot.phase {
            PlaybackPhase::Loading => Some(spinner(28.).into_any_element()),
            PlaybackPhase::Paused | PlaybackPhase::Ended => Some(
                div()
                    .size(px(CENTER_BUTTON_SIZE))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(black().opacity(0.5))
                    .child(symbol("play_arrow", 32., white()))
                    .into_any_element(),
            ),
            _ => None,
        };
        div()
            .id("video-viewer-picture")
            .absolute()
            .left(px(origin.0))
            .top(px(origin.1))
            .w(px(display.0))
            .h(px(display.1))
            .cursor_pointer()
            .child(content)
            .children(overlay.map(|overlay| {
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(overlay)
            }))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.toggle_play();
            }))
            .into_any_element()
    }

    fn error_panel(&self, message: String, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .size_full()
            .gap(px(12.))
            .items_center()
            .justify_center()
            .child(symbol("error", 28., white().opacity(0.6)))
            .child(
                read_news("video-problem", message)
                    .max_w(px(ERROR_TEXT_MAX_WIDTH))
                    .text_center()
                    .text_size(theme::text_label())
                    .text_color(white().opacity(0.8)),
            )
            .child(
                h_flex()
                    .id("video-viewer-error-open")
                    .flex_none()
                    .h(px(32.))
                    .px(px(14.))
                    .gap(px(6.))
                    .items_center()
                    .rounded(px(6.))
                    .bg(theme::accent())
                    .cursor_pointer()
                    .hover(|button| button.opacity(0.9))
                    .text_size(theme::text_label())
                    .text_color(white())
                    .child(symbol("open_in_new", 16., white()))
                    .child(tr("video_viewer.open_externally"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_externally(cx);
                    })),
            )
            .into_any_element()
    }

    fn seek_bar(&self, enabled: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let position = self.scrub_secs.unwrap_or(self.snapshot.position_secs);
        let fraction = progress_fraction(position, self.snapshot.duration_secs);
        let track = self.track.clone();
        div()
            .id("video-viewer-seek")
            .flex_1()
            .min_w_0()
            .h(px(SEEK_HIT_HEIGHT))
            .px(px(THUMB_SIZE / 2.))
            .relative()
            .flex()
            .items_center()
            .when(enabled, |bar| bar.cursor_pointer())
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(TRACK_HEIGHT))
                    .rounded_full()
                    .bg(white().opacity(0.25))
                    .child(
                        canvas(move |bounds, _, _| track.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .child(
                        div()
                            .h_full()
                            .w(relative(fraction))
                            .rounded_full()
                            .bg(theme::accent()),
                    ),
            )
            .when(enabled, |bar| bar.child(seek_thumb(fraction)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    if enabled {
                        this.scrub_to(event.position.x, cx);
                    }
                }),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
    }

    fn speed_button(&self, enabled: bool, cx: &mut Context<Self>) -> Div {
        let speed = self.speed;
        if !enabled {
            return h_flex()
                .flex_none()
                .justify_center()
                .w(px(SPEED_WIDTH))
                .text_color(white())
                .opacity(DISABLED_OPACITY)
                .child(speed_label(speed));
        }
        // Weak: the window keeps the menu's state, and the clip must stop with the viewer.
        let viewer = cx.entity().downgrade();
        let opened = viewer.clone();
        let button = Button::new("video-viewer-speed")
            .debug_selector(|| "video-viewer/speed".into())
            .accessibility_label(tr_with(
                "video_viewer.speed_now",
                &[("speed", &speed_label(speed))],
            ))
            .custom(
                ButtonCustomVariant::new(cx)
                    .foreground(white())
                    .hover(white().opacity(0.12))
                    .active(white().opacity(0.12)),
            )
            .rounded(px(BUTTON_RADIUS))
            .p_0()
            .w(px(SPEED_WIDTH))
            .h(px(BUTTON_SIZE))
            .label(speed_label(speed))
            .tooltip(tr("video_viewer.speed"))
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                SPEEDS.into_iter().fold(menu, |menu, choice| {
                    let viewer = viewer.clone();
                    menu.item(
                        PopupMenuItem::new(speed_label(choice))
                            .checked(choice == speed)
                            .on_click(move |_, _, cx| {
                                viewer
                                    .update(cx, |this, cx| this.set_speed(choice, cx))
                                    .ok();
                            }),
                    )
                })
            })
            .on_open_change(move |open, _, cx| {
                opened
                    .update(cx, |this, cx| {
                        this.speed_menu_open = *open;
                        cx.notify();
                    })
                    .ok();
            });
        // The keys that press the focused button must not play or pause as well.
        div()
            .flex_none()
            .on_key_down(|event, _, cx| {
                if matches!(event.keystroke.key.as_str(), "space" | "enter") {
                    cx.stop_propagation();
                }
            })
            .child(button)
    }

    fn footer(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let width = (f32::from(window.viewport_size().width) - 2. * SIDE_PADDING)
            .clamp(0., CONTROLS_MAX_WIDTH);
        let active = self.controls_active();
        let (play_glyph, play_tooltip) = match self.snapshot.phase {
            PlaybackPhase::Playing => ("pause", tr("video_viewer.pause")),
            PlaybackPhase::Ended => ("play_arrow", tr("video_viewer.replay")),
            _ => ("play_arrow", tr("video_viewer.play")),
        };
        let (mute_glyph, mute_tooltip) = if self.snapshot.muted {
            ("volume_off", tr("video_viewer.unmute"))
        } else {
            ("volume_up", tr("video_viewer.mute"))
        };
        let position = self.scrub_secs.unwrap_or(self.snapshot.position_secs);
        let timecode = format!(
            "{} / {}",
            format_timecode(position),
            format_timecode(self.snapshot.duration_secs)
        );
        v_flex()
            .id("video-viewer-footer")
            .absolute()
            .bottom_0()
            .left_0()
            .w_full()
            .h(px(self.footer_height()))
            .pb(px(FOOTER_BOTTOM_PADDING))
            .items_center()
            .justify_end()
            .when(!self.request.caption.is_empty(), |footer| {
                footer.child(
                    div()
                        .w(px(width))
                        .h(px(CAPTION_HEIGHT))
                        .flex_none()
                        .truncate()
                        .text_center()
                        .text_size(theme::text_label())
                        .text_color(white().opacity(0.9))
                        .child(self.request.caption.clone()),
                )
            })
            .child(
                h_flex()
                    .w(px(width))
                    .h(px(CONTROLS_HEIGHT))
                    .flex_none()
                    .gap(px(8.))
                    .items_center()
                    .child(control_button(
                        "video-viewer-play",
                        play_glyph,
                        play_tooltip,
                        active,
                        cx.listener(|this, _, _, _| this.toggle_play()),
                    ))
                    .child(
                        div()
                            .w(px(TIMECODE_WIDTH))
                            .flex_none()
                            .text_size(theme::text_small())
                            .text_color(white().opacity(0.8))
                            .child(timecode),
                    )
                    .child(left_to_right(self.seek_bar(self.can_scrub(), cx)))
                    .child(self.speed_button(active, cx))
                    .child(control_button(
                        "video-viewer-mute",
                        mute_glyph,
                        mute_tooltip,
                        active,
                        cx.listener(|this, _, _, _| this.toggle_mute()),
                    )),
            )
            .on_click(|_, _, cx| cx.stop_propagation())
    }
}

impl Render for VideoViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stage = self.stage_size(window);
        let picture = self.picture(stage, cx);
        let header = moves_window(self.header(window, cx), window, cx);
        let footer = self.footer(window, cx);
        div()
            .id("video-viewer")
            .key_context("VideoViewer")
            .track_focus(&self.focus_handle)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(rgba(BACKDROP))
            .window_corners(window, cx)
            .occlude()
            .on_action(cx.listener(|this, _: &ToggleCallFullscreen, window, _| {
                this.toggle_fullscreen(window);
            }))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.scrub_secs.is_some() {
                    if event.dragging() {
                        this.scrub_to(event.position.x, cx);
                    } else {
                        this.end_scrub(cx);
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.end_scrub(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.end_scrub(cx)),
            )
            .on_click(cx.listener(|_, event: &ClickEvent, _, cx| {
                if !matches!(event, ClickEvent::Keyboard(_)) {
                    cx.emit(VideoViewerEvent::Close);
                }
            }))
            .child(
                div()
                    .absolute()
                    .top(px(HEADER_HEIGHT))
                    .left_0()
                    .w(px(stage.0))
                    .h(px(stage.1))
                    .overflow_hidden()
                    .child(left_to_right(div().size_full().relative().child(picture))),
            )
            .child(header)
            // A click beside the open menu only closes the menu, not the viewer.
            .when(self.speed_menu_open, |viewer| {
                viewer.child(div().absolute().top_0().left_0().size_full().occlude())
            })
            .child(footer)
    }
}

fn seek_thumb(fraction: f32) -> Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .right(px(THUMB_SIZE))
        .h_full()
        .child(
            div()
                .absolute()
                .top(px((SEEK_HIT_HEIGHT - THUMB_SIZE) / 2.))
                .left(relative(fraction))
                .size(px(THUMB_SIZE))
                .rounded_full()
                .bg(white()),
        )
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui_kit::{
        AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, WindowOptions,
        point, px,
    };
    use store::Store;

    use super::{DecodedFrame, VideoViewer, VideoViewerEvent, contain_scale, render_image};
    use crate::app_state::{AppState, Mode};
    use crate::image_view_gallery::VideoClipRequest;
    use crate::video_player::{self, PlaybackPhase};

    fn clip_request(directory: &Path) -> VideoClipRequest {
        let path = directory.join("clip.avi");
        std::fs::write(&path, crate::demo_clip::avi()).unwrap();
        VideoClipRequest {
            path,
            thumbnail_url: None,
            conversation_title: "Release".to_owned(),
            sender_id: None,
            author: "Priya".to_owned(),
            time: "12:45".to_owned(),
            caption: String::new(),
            declared_size: Some(crate::demo_clip::SIZE),
        }
    }

    fn shown_frame(
        viewer: &Entity<VideoViewer>,
        cx: &mut TestAppContext,
        what: &str,
        done: impl Fn(&[u8]) -> bool,
    ) -> Vec<u8> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let shown = cx.update(|cx| {
                let viewer = viewer.read(cx);
                let frame = viewer.frame.as_ref()?;
                let size = frame.size(0);
                assert_eq!(
                    (size.width.0 as u32, size.height.0 as u32),
                    crate::demo_clip::SIZE
                );
                Some(frame.as_bytes(0)?.to_vec())
            });
            if let Some(bytes) = shown.filter(|bytes| done(bytes)) {
                return bytes;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[gpui_kit::test]
    fn the_viewer_shows_the_clip_moving(cx: &mut TestAppContext) {
        if video_player::libmpv_missing() {
            return;
        }
        cx.update(gpui_kit::init);
        // libmpv's worker thread wakes the viewer, which the test scheduler
        // would otherwise reject as nondeterministic.
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let request = clip_request(directory.path());
        let viewer = cx.update(|cx| {
            let store = Arc::new(Store::open_in_memory().unwrap());
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| VideoViewer::new(app, request, false, window, cx))
            })
            .unwrap()
            .1
        });

        let first = shown_frame(&viewer, cx, "the first frame", |_| true);
        shown_frame(&viewer, cx, "a later frame", |bytes| bytes != first);
        let phase = cx.update(|cx| viewer.read(cx).snapshot.phase.clone());
        assert_eq!(phase, PlaybackPhase::Playing);
    }

    #[gpui_kit::test]
    fn space_toggles_playback_without_closing_the_viewer(cx: &mut TestAppContext) {
        if video_player::libmpv_missing() {
            return;
        }
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let request = clip_request(directory.path());
        let closed = Rc::new(Cell::new(false));
        let (window, viewer) = cx.update(|cx| {
            let store = Arc::new(Store::open_in_memory().unwrap());
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            let closed = closed.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let viewer = cx.new(|cx| VideoViewer::new(app, request, false, window, cx));
                cx.subscribe(&viewer, move |_, _: &VideoViewerEvent, _| {
                    closed.set(true);
                })
                .detach();
                viewer
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(window, cx);
        wait_until(&mut visual, &viewer, "playback", |viewer| {
            viewer.snapshot.phase == PlaybackPhase::Playing
        });
        visual.simulate_keystrokes("space");
        wait_until(&mut visual, &viewer, "pause", |viewer| {
            viewer.snapshot.phase == PlaybackPhase::Paused
        });
        assert!(!closed.get(), "space must not close the viewer");
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert!(closed.get(), "escape closes the viewer");
    }

    fn wait_until(
        visual: &mut VisualTestContext,
        viewer: &Entity<VideoViewer>,
        what: &str,
        done: impl Fn(&VideoViewer) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            visual.run_until_parked();
            if visual.read(|cx| done(viewer.read(cx))) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[gpui_kit::test]
    fn the_speed_changes_with_the_keys_and_the_menu(cx: &mut TestAppContext) {
        if video_player::libmpv_missing() {
            return;
        }
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let directory = tempfile::tempdir().unwrap();
        let request = clip_request(directory.path());
        let closed = Rc::new(Cell::new(false));
        let (window, viewer) = cx.update(|cx| {
            let store = Arc::new(Store::open_in_memory().unwrap());
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            let closed = closed.clone();
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let viewer = cx.new(|cx| VideoViewer::new(app, request, false, window, cx));
                cx.subscribe(&viewer, move |_, _: &VideoViewerEvent, _| closed.set(true))
                    .detach();
                viewer
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(window, cx);
        wait_until(&mut visual, &viewer, "playback", |viewer| {
            viewer.controls_active()
        });
        let speed = |visual: &VisualTestContext| visual.read(|cx| viewer.read(cx).speed);
        let menu_open =
            |visual: &VisualTestContext| visual.read(|cx| viewer.read(cx).speed_menu_open);
        visual.simulate_keystrokes("alt-x alt-x");
        assert_eq!(speed(&visual), 1.5);
        visual.simulate_keystrokes("alt-z x ctrl-alt-x");
        assert_eq!(speed(&visual), 1.2);

        let press = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            let button = visual.debug_bounds("video-viewer/speed").unwrap();
            visual.simulate_click(button.center(), Modifiers::default());
            visual.run_until_parked();
        };
        press(&mut visual);
        assert!(menu_open(&visual));
        // The menu starts with the fastest speed.
        visual.simulate_keystrokes("down enter");
        visual.run_until_parked();
        assert!(!menu_open(&visual));
        assert_eq!(speed(&visual), 2.);

        press(&mut visual);
        assert!(menu_open(&visual));
        visual.simulate_click(point(px(20.), px(200.)), Modifiers::default());
        visual.run_until_parked();
        assert!(!menu_open(&visual));
        assert!(
            !closed.get(),
            "a click beside the menu only closes the menu"
        );

        // Space presses the focused button. It must not start the clip again as well.
        wait_until(&mut visual, &viewer, "the end", |viewer| {
            viewer.snapshot.phase == PlaybackPhase::Ended
        });
        visual.update(|window, cx| window.focus_next(cx));
        visual.simulate_keystrokes("space");
        visual.run_until_parked();
        assert!(menu_open(&visual));
        std::thread::sleep(Duration::from_millis(200));
        visual.run_until_parked();
        assert!(visual.read(|cx| viewer.read(cx).snapshot.phase == PlaybackPhase::Ended));
        // An open menu without the focus leaves the keys to the viewer.
        let focus_viewer = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                let focus = viewer.read(cx).focus_handle();
                window.focus(&focus, cx);
            })
        };
        let menu_focus = visual.update(|window, cx| window.focused(cx).unwrap());
        focus_viewer(&mut visual);
        visual.simulate_keystrokes("alt-z");
        assert_eq!(speed(&visual), 1.8);
        visual.update(|window, cx| window.focus(&menu_focus, cx));
        visual.simulate_keystrokes("alt-z escape");
        visual.run_until_parked();
        assert_eq!(speed(&visual), 1.8, "the menu keeps its keys");
        assert!(!menu_open(&visual));
        assert!(!closed.get(), "escape closes the menu first");

        // The player follows: the clip of 3 seconds takes longer at the slowest speed.
        focus_viewer(&mut visual);
        visual.simulate_keystrokes("alt-z alt-z alt-z alt-z alt-z alt-z space");
        assert_eq!(speed(&visual), 0.8);
        let started = Instant::now();
        wait_until(&mut visual, &viewer, "the replay", |viewer| {
            viewer.snapshot.phase == PlaybackPhase::Playing
        });
        wait_until(&mut visual, &viewer, "the end of the replay", |viewer| {
            viewer.snapshot.phase == PlaybackPhase::Ended
        });
        assert!(started.elapsed() > Duration::from_millis(3300));
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        assert!(closed.get());
    }

    #[test]
    fn a_small_clip_grows_to_fill_the_stage_with_its_shape_kept() {
        assert_eq!(contain_scale((180., 320.), (800., 640.)), 2.);
        assert_eq!(contain_scale((1920., 1080.), (960., 1080.)), 0.5);
    }

    #[test]
    fn an_unknown_size_is_not_scaled() {
        assert_eq!(contain_scale((0., 320.), (800., 640.)), 1.);
        assert_eq!(contain_scale((180., 320.), (0., 640.)), 1.);
    }

    #[test]
    fn a_frame_becomes_a_render_image_only_when_its_buffer_fits() {
        let frame = |bytes| DecodedFrame {
            width: 2,
            height: 2,
            bgra: vec![0; bytes],
        };
        assert!(render_image(frame(16)).is_some());
        assert!(render_image(frame(15)).is_none());
    }
}
