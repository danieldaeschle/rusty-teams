use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use app_ui_kit::key_stops::with_key_stops;
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::image_menu::{ImageShare, with_image_menu};
use super::widgets::icon;
use crate::theme;
use crate::views::image_memory::{preview, preview_path};

pub const GIF_BUTTON_TAG: &str = "message-picture/gif-button";

/// A GIF stops by itself after this time, as in Teams.
const PLAY_TIME: Duration = Duration::from_secs(15);
const BUTTON_SIZE: f32 = 24.;
const BUTTON_INSET: f32 = 6.;

struct Playback {
    playing: bool,
    _stop: Option<Task<()>>,
}

impl Playback {
    fn start(cx: &mut Context<Self>) -> Self {
        let mut playback = Playback {
            playing: false,
            _stop: None,
        };
        playback.play(cx);
        playback
    }

    fn play(&mut self, cx: &mut Context<Self>) {
        self.playing = true;
        self._stop = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PLAY_TIME).await;
            this.update(cx, |this, cx| {
                this.playing = false;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.playing {
            self.playing = false;
            self._stop = None;
            cx.notify();
        } else {
            self.play(cx);
        }
    }
}

/// A picture that is on disk. A click opens it, or pauses and plays it when it is a GIF.
#[derive(IntoElement)]
pub struct MessagePicture {
    pub frame: Stateful<Div>,
    pub id: ElementId,
    pub path: PathBuf,
    pub radius: f32,
    pub badge: Option<Div>,
    pub open: Rc<dyn Fn(&mut App)>,
    pub share: Option<ImageShare>,
    pub is_key_stop: bool,
}

impl RenderOnce for MessagePicture {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let animated = self.badge.is_none()
            && !cx.reduce_motion()
            && preview_path(&self.path, window, cx)
                .and_then(Result::ok)
                .is_some_and(|image| image.frame_count() > 1);
        let playback = animated.then(|| {
            let key = ElementId::Name(format!("{}-playback", self.id).into());
            window.use_keyed_state(key, cx, |_, cx| Playback::start(cx))
        });
        let playing = (playback.as_ref()).is_none_or(|playback| playback.read(cx).playing);
        let picture = img(preview(self.path.clone()))
            .size_full()
            .rounded(px(self.radius))
            .object_fit(ObjectFit::Cover);
        // GPUI plays an animation only with an id; without one it draws the first frame.
        let picture = if playing {
            picture.id(self.id).into_any_element()
        } else {
            picture.into_any_element()
        };
        let group = SharedString::from("message-picture");
        let open = self.open;
        let frame = with_key_stops(self.is_key_stop, || {
            self.frame
                .group(group.clone())
                .cursor_pointer()
                .role(Role::Button)
                .child(picture)
                .children(self.badge)
                .when(animated, |frame| frame.child(gif_button(playing, group)))
                .on_press(move |_, _, cx| match &playback {
                    Some(playback) => playback.update(cx, |playback, cx| playback.toggle(cx)),
                    None => open(cx),
                })
        });
        with_image_menu(frame, self.path, self.share)
    }
}

fn gif_button(playing: bool, group: SharedString) -> impl IntoElement {
    let glyph = if playing {
        IconName::Pause
    } else {
        IconName::Play
    };
    h_flex()
        .debug_selector(|| GIF_BUTTON_TAG.into())
        .absolute()
        .right(px(BUTTON_INSET))
        .bottom(px(BUTTON_INSET))
        .size(px(BUTTON_SIZE))
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(black().opacity(0.5))
        .when(playing, |button| {
            button
                .invisible()
                .group_hover(group, |button| button.visible())
        })
        .child(icon(glyph, 12., theme::white()))
}
