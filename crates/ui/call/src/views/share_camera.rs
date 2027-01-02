//! Set up a whiteboard or a document in front of the camera before the others see it, as the page
//! "Content from camera" of Teams.

use std::time::{Duration, Instant};

use calling::camera::list_cameras;
use calling::{ContentCamera, ContentLook, DeviceEntry, ShareSource, camera_entries};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::{Disableable as _, FocusTrapElement as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use app_ui_kit::key_stops::held_key_presses_nothing;
use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl as _, read_heading, read_news};

use super::call_share_prompt::{ShareStart, start_share};
use super::call_view::camera_on;
use super::covers::Covers;
use super::settings_rows::{Choice, select_with_width};
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::device_name::device_name;
use crate::call::{ActiveCall, CameraPreview};
use crate::i18n::{tr, tr_with};
use crate::theme::{self, ElevatedSurface as _};

pub const SHARE_CAMERA_TAG: &str = "call-share-camera";
pub const SHARE_CAMERA_CONFIRM_TAG: &str = "call-share-camera/share";
pub const SHARE_CAMERA_PICTURE_TAG: &str = "call-share-camera/picture";

const PAGE_WIDTH: f32 = 720.;
const PAGE_MARGIN: f32 = 12.;
const PAGE_RADIUS: f32 = 10.;
const PAGE_PADDING: f32 = 20.;
const PICTURE_RADIUS: f32 = 8.;
const PICTURE_MAX_HEIGHT: f32 = 382.;
const PICTURE_MIN_HEIGHT: f32 = 120.;
const CAMERA_LIST_WIDTH: f32 = 240.;
const BACKDROP_OPACITY: f32 = 0.5;
const TICK: Duration = Duration::from_millis(250);

const LOOKS: [(ContentLook, &str); 3] = [
    (ContentLook::Whiteboard, "calls.share.camera_whiteboard"),
    (ContentLook::Document, "calls.share.camera_document"),
    (ContentLook::Video, "calls.share.camera_video"),
];

pub fn share_camera_page(
    app: &Entity<AppState>,
    call: &ActiveCall,
    covers: &Covers,
) -> Option<AnyElement> {
    is_open(call).then(|| {
        ShareCameraLayer {
            app: app.clone(),
            focus: covers.share_camera(),
        }
        .into_any_element()
    })
}

pub fn is_open(call: &ActiveCall) -> bool {
    call.share_camera_open && call.model.can_share() && call.model.local_share_source.is_none()
}

/// Keeps the page's state, and with it the camera, from the moment it opens until it closes.
#[derive(IntoElement)]
struct ShareCameraLayer {
    app: Entity<AppState>,
    focus: FocusHandle,
}

impl RenderOnce for ShareCameraLayer {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { app, focus } = self;
        window.use_keyed_state("call-share-camera-state", cx, |_, cx| {
            ShareCameraPage::new(app, focus, cx)
        })
    }
}

struct ShareCameraPage {
    app: Entity<AppState>,
    focus: FocusHandle,
    preview: CameraPreview,
    demo: bool,
    cameras: Vec<DeviceEntry>,
    content: ContentCamera,
    /// What the preview shows now.
    shown: Option<ContentCamera>,
    tick: u32,
    _app_changes: Subscription,
    _release: Subscription,
}

impl ShareCameraPage {
    fn new(app: Entity<AppState>, focus: FocusHandle, cx: &mut Context<Self>) -> Self {
        let app_changes = cx.observe(&app, |page, _, cx| {
            page.sync_preview(cx);
            cx.notify();
        });
        let release = cx.on_release(|page, cx| page.preview.stop(cx));
        let (preview, mut updates) = CameraPreview::new();
        let state = app.read(cx);
        state.register_preview_camera(&preview);
        let demo = state.mode.demo;
        let content = ContentCamera {
            device: state.call_camera.clone(),
            look: ContentLook::default(),
            quarter_turns: 0,
        };
        cx.spawn(async move |this, cx| {
            while updates.recv().await.is_some() {
                if this.update(cx, |page, cx| page.take_frames(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let ticked = this.update(cx, |page, cx| {
                    page.sync_preview(cx);
                    if page.demo {
                        page.tick = page.tick.wrapping_add(1);
                        page.preview.publish_demo_frame(page.tick);
                    }
                    if page.preview.tick(Instant::now()) {
                        cx.notify();
                    }
                });
                if ticked.is_err() {
                    break;
                }
            }
        })
        .detach();
        if !demo {
            cx.spawn(async move |this, cx| {
                let cameras = cx
                    .background_executor()
                    .spawn(async { list_cameras() })
                    .await;
                this.update(cx, |page, cx| {
                    page.cameras = camera_entries(&cameras);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let mut page = ShareCameraPage {
            app,
            focus,
            preview,
            demo,
            cameras: camera_entries(&[]),
            content,
            shown: None,
            tick: 0,
            _app_changes: app_changes,
            _release: release,
        };
        page.sync_preview(cx);
        page
    }

    fn take_frames(&mut self, cx: &mut Context<Self>) {
        self.preview.take_frames(cx);
        cx.notify();
    }

    /// The call has to let go of the camera before the preview can have it.
    fn sync_preview(&mut self, cx: &mut Context<Self>) {
        if self.demo {
            return;
        }
        let state = self.app.read(cx);
        let taken = camera_on(state) || state.live_camera_starting();
        let wanted = (!taken).then(|| self.content.clone());
        let revoked =
            wanted.is_some() && !self.preview.capturing() && self.preview.failure().is_none();
        if self.shown == wanted && !revoked {
            return;
        }
        self.preview.stop(cx);
        if let Some(content) = &wanted {
            self.preview.start_content(content);
        }
        self.shown = wanted;
        cx.notify();
    }

    fn change(&mut self, change: impl FnOnce(&mut ContentCamera), cx: &mut Context<Self>) {
        change(&mut self.content);
        self.sync_preview(cx);
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.app
            .update(cx, |state, cx| state.set_call_share_camera(false, cx));
    }

    fn share(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The share opens the same camera.
        self.preview.stop(cx);
        let title = tr("calls.share.camera_yours");
        let source = ShareSource::of_camera(self.content.clone(), title);
        self.close(cx);
        start_share(&self.app, ShareStart::Source(source), window, cx);
    }

    fn picture(&self) -> impl IntoElement {
        let frame = div()
            .id("call-share-camera-picture")
            .debug_selector(|| SHARE_CAMERA_PICTURE_TAG.into())
            .w_full()
            .h(px(PICTURE_MAX_HEIGHT))
            .min_h(px(PICTURE_MIN_HEIGHT))
            .flex_shrink(1.)
            .rounded(px(PICTURE_RADIUS))
            .overflow_hidden()
            .bg(theme::background())
            .flex()
            .items_center()
            .justify_center()
            .text_size(theme::text_label())
            .text_color(theme::text_muted());
        if let Some(detail) = self.preview.failure() {
            let detail = tr_with("calls.prejoin.camera_failed", &[("detail", &detail)]);
            return frame
                .px(px(PAGE_PADDING))
                .child(read_news("call-share-camera-failed", detail));
        }
        match self.preview.image(Instant::now()) {
            Some(picture) => frame.child(
                img(ImageSource::Render(picture))
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            ),
            None => frame.child(tr("calls.prejoin.starting_camera")),
        }
    }

    /// How to hold the camera, then whether the app sees where the content ends.
    fn hint(&self) -> Option<String> {
        let how = match self.content.look {
            ContentLook::Whiteboard => "calls.share.camera_whiteboard_hint",
            ContentLook::Document => "calls.share.camera_document_hint",
            ContentLook::Video => return None,
        };
        Some(if self.preview.edges_found() {
            tr("calls.share.camera_edges_found")
        } else {
            tr(how)
        })
    }

    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let page = cx.weak_entity();
        let choices = self
            .cameras
            .iter()
            .map(|entry| {
                let (page, device) = (page.clone(), entry.choice.clone());
                Choice::new(
                    device_name(entry),
                    entry.choice == self.content.device,
                    move |cx| {
                        let device = device.clone();
                        page.update(cx, |page, cx| {
                            page.change(|content| content.device = device, cx)
                        })
                        .ok();
                    },
                )
            })
            .collect();
        let camera = (self.cameras.iter())
            .find(|entry| entry.choice == self.content.device)
            .or(self.cameras.first())
            .map(device_name)
            .unwrap_or_default();
        let looks = RadioGroup::horizontal("call-share-camera-look")
            .selected_index(
                LOOKS
                    .iter()
                    .position(|(look, _)| *look == self.content.look),
            )
            .children(LOOKS.map(|(_, label)| {
                Radio::new(label)
                    .debug_selector(move || label.into())
                    .label(tr(label))
            }))
            .on_change(cx.listener(|page, index: &usize, _, cx| {
                if let Some((look, _)) = LOOKS.get(*index) {
                    page.change(|content| content.look = *look, cx);
                }
            }));
        h_flex()
            .w_full()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(16.))
            .child(
                div()
                    .id("call-share-camera-looks")
                    .role(Role::Group)
                    .aria_label(tr("calls.share.camera_content_type"))
                    .child(looks),
            )
            .child(div().flex_1())
            .child(select_with_width(
                "call-share-camera-device",
                camera,
                CAMERA_LIST_WIDTH,
                false,
                choices,
            ))
            .child(
                Button::new("call-share-camera-rotate")
                    .debug_selector(|| "call-share-camera/rotate".into())
                    .ghost()
                    .child(icon(IconName::RotateCw, 16., theme::text()))
                    .accessibility_label(tr("calls.share.camera_rotate"))
                    .tooltip(tr("calls.share.camera_rotate"))
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.change(
                            |content| content.quarter_turns = (content.quarter_turns + 1) % 4,
                            cx,
                        )
                    })),
            )
    }
}

impl Render for ShareCameraPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let failed = self.preview.failure().is_some();
        let hint = self.hint();
        let buttons = h_flex()
            .w_full()
            .flex_none()
            .justify_end()
            .gap(px(8.))
            .child(
                Button::new("call-share-camera-cancel")
                    .label(tr("common.cancel"))
                    .on_click(cx.listener(|page, _, _, cx| page.close(cx))),
            )
            .child(
                div()
                    .debug_selector(|| SHARE_CAMERA_CONFIRM_TAG.into())
                    .child(
                        Button::new("call-share-camera-confirm")
                            .label(tr("calls.chrome.share"))
                            .primary()
                            .disabled(failed)
                            .on_click(cx.listener(|page, _, window, cx| page.share(window, cx))),
                    ),
            );
        div()
            .id("call-share-camera-layer")
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .p(px(PAGE_MARGIN))
            .flex()
            .items_center()
            .justify_center()
            .bg(black().opacity(BACKDROP_OPACITY))
            .occlude()
            .child(
                held_key_presses_nothing(v_flex().id(SHARE_CAMERA_TAG))
                    .debug_selector(|| SHARE_CAMERA_TAG.into())
                    .on_key_down(cx.listener(|page, event: &KeyDownEvent, _, cx| {
                        if event.keystroke.key == "escape" {
                            page.close(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .role(Role::Dialog)
                    .aria_label(tr("calls.share.camera_yours"))
                    .w(px(PAGE_WIDTH))
                    .max_w_full()
                    .max_h_full()
                    .p(px(PAGE_PADDING))
                    .gap(px(16.))
                    .rounded(px(PAGE_RADIUS))
                    .dialog_surface()
                    .text_color(theme::text())
                    .child(
                        read_heading("call-share-camera-title", tr("calls.share.camera_yours"))
                            .flex_none()
                            .text_size(theme::text_heading())
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(self.picture())
                    .children(hint.map(|hint| {
                        read_news("call-share-camera-hint", hint)
                            .flex_none()
                            .text_size(theme::text_label())
                            .text_color(theme::text_muted())
                    }))
                    .child(self.controls(cx))
                    .child(buttons)
                    .focus_trap("call-share-camera-keyboard", &self.focus),
            )
    }
}

/// The entry in the share panel.
pub fn content_camera_row(app: &Entity<AppState>) -> impl IntoElement {
    let app = app.clone();
    more_row(
        "call-share-content-camera",
        "call-share-panel/content-camera",
        IconName::Camera,
        tr("calls.share.camera"),
        Some(tr("calls.share.camera_detail")),
        move |cx| open_page(&app, cx),
    )
}

/// An entry under "More" in the share panel.
pub fn more_row(
    id: &'static str,
    tag: &'static str,
    glyph: IconName,
    name: String,
    detail: Option<String>,
    act: impl Fn(&mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .debug_selector(move || tag.into())
        .w_full()
        .flex_none()
        .p(px(12.))
        .gap(px(12.))
        .items_center()
        .rounded(px(PICTURE_RADIUS))
        .bg(theme::surface_raised())
        .hover(|row| row.bg(theme::popup_hover()))
        .cursor_pointer()
        .tab_stop_with_ring_inside()
        .button_named(name.clone())
        .when_some(detail.clone(), |row, detail| row.aria_description(detail))
        .on_press(move |_, _, cx| {
            cx.stop_propagation();
            act(cx)
        })
        .child(icon(glyph, 20., theme::text_soft()))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .text_size(theme::text_label())
                .child(name)
                .children(detail.map(|detail| {
                    div()
                        .child(detail)
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                })),
        )
}

pub fn open_page(app: &Entity<AppState>, cx: &mut App) {
    app.update(cx, |state, cx| state.set_call_share_camera(true, cx));
}
