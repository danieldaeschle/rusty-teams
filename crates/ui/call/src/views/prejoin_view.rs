use std::iter;
use std::time::{Duration, Instant};

use calling::camera::{
    CAMERA_SETTLE, CAMERA_WATCH_PERIOD, CameraBinding, CameraHotplug, CameraSelection,
    list_cameras, preview_camera_key,
};
use calling::devices::{DeviceLists, list_devices, shared_factory};
use calling::{DeviceChoice, DeviceEntry, VideoKey, VideoQuality, camera_entries};
use chrono::{Duration as ChronoDuration, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::radio::Radio;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use app_ui_kit::spoken::{SpokenControl as _, joined, read_heading, read_text};

use super::avatar::person_avatar;
use super::call_extras::quality_items;
use super::call_view::device_items;
use super::camera_menu::{CameraMenu, background_items, demo_devices};
use super::prejoin_nearby::{Nearby, list_heading};
use crate::app_state::AppState;
use crate::call::device_name::device_name;
use crate::call::prejoin::PrejoinMic;
use crate::call::{
    AudioChoice, BackgroundPick, CallModel, CameraPreview, JoinOptions, MeetingRoom, PendingJoin,
    RoomList, RoomStatus, RoomStatuses, filter_prejoin_rooms,
};
use crate::i18n::{tr, tr_args, tr_with};
use crate::theme;
use crate::views::settings_rows::scroll_long_list;

/// Teams puts the picture beside the audio choices from this window width on.
const TWO_COLUMNS_FROM: f32 = 720.;
const CONTENT_WIDTH: f32 = 880.;
const ONE_COLUMN_WIDTH: f32 = 560.;
const PREVIEW_HEIGHT: f32 = 270.;
const PREVIEW_HEIGHT_ONE_COLUMN: f32 = 180.;
const CONTROLS_HEIGHT: f32 = 48.;
const AUDIO_ROW_HEIGHT: f32 = 44.;
const AUDIO_ROW_RADIUS: f32 = 8.;
const PREVIEW_RADIUS: f32 = 12.;
const AVATAR_SIZE: f32 = 96.;
const SECTION_GAP: f32 = 12.;
const PANE_PADDING: f32 = 12.;
const PREVIEW_MIN_HEIGHT: f32 = 60.;
const ROOM_LIST_MAX_HEIGHT: f32 = 148.;
const ROOM_AVATAR_SIZE: f32 = 28.;
const ROOM_LIST_LIMIT: usize = 100;
const ROOM_AVAILABILITY_MINUTES: i64 = 30;
/// Cap concurrent `getSchedule` room lookups to avoid throttling in large tenants (ADR 0061).
const ROOM_STATUS_LIMIT: usize = 140;
const PREVIEW_NOTE: &str = "prejoin-preview-note";
const FRAME_TICK: Duration = Duration::from_millis(100);
const FPS_TICK: Duration = Duration::from_millis(500);

#[derive(Debug, PartialEq)]
enum PreviewSource {
    Off,
    LiveCall,
    InUse,
    Capture(CameraSelection, VideoQuality),
}

fn preview_source(
    live: Option<(&CallModel, Option<String>)>,
    camera: &DeviceChoice,
    picker: &[DeviceEntry],
    preferred: impl FnOnce() -> Vec<Option<String>>,
    background: &BackgroundPick,
    quality: VideoQuality,
) -> PreviewSource {
    if let Some((model, capture_key)) = live.filter(|(model, _)| model.camera_on) {
        let shared = if model.background == *background {
            PreviewSource::LiveCall
        } else {
            // The self-view already has the live background applied.
            PreviewSource::InUse
        };
        let Some(running) = capture_key else {
            // Until capture resolves, a later preference cannot identify it.
            return if model.camera == *camera {
                shared
            } else {
                PreviewSource::InUse
            };
        };
        let is_running =
            |key: &str| key == running || (cfg!(windows) && key.eq_ignore_ascii_case(&running));
        let key = match camera {
            DeviceChoice::Device(key) if is_running(key) => return shared,
            // The picker may know a newly attached camera that wasn't present
            // when the live capture started. Its entry already has a stable key.
            DeviceChoice::Device(key) if picker.iter().any(|entry| entry.choice == *camera) => {
                key.clone()
            }
            _ => match preview_camera_key(&model.cameras, camera, preferred) {
                Some(key) => key,
                None => return PreviewSource::InUse,
            },
        };
        if is_running(&key) {
            return shared;
        }
        return PreviewSource::Capture(CameraSelection::Exact(key), quality);
    }
    PreviewSource::Capture(camera.into(), quality)
}

pub struct PrejoinView {
    pub(super) app: Entity<AppState>,
    pending_id: u64,
    separate_window: bool,
    pub(super) demo: bool,
    preview: CameraPreview,
    pub(super) options: JoinOptions,
    mic: PrejoinMic,
    cameras: Vec<DeviceEntry>,
    devices: DeviceLists,
    camera: DeviceChoice,
    input: DeviceChoice,
    output: DeviceChoice,
    source: PreviewSource,
    shared_binding: Option<CameraBinding>,
    tick: u32,
    /// Counts device listings so only the newest one is applied.
    devices_load: u64,
    pub(super) room_search: Entity<InputState>,
    pub(super) nearby: Nearby,
    rooms: Option<RoomList>,
    room_statuses: RoomStatuses,
    /// Counts room listings so retries ignore stale answers.
    rooms_load: u64,
    _room_search_subscription: Subscription,
    _subscription: Subscription,
    _media_subscription: Option<Subscription>,
    _release: Subscription,
}

fn label_of(entries: &[DeviceEntry], choice: &DeviceChoice) -> String {
    entries
        .iter()
        .find(|entry| &entry.choice == choice)
        .map_or_else(|| tr("calls.prejoin.default_device"), device_name)
}

impl PrejoinView {
    pub fn new(
        app: Entity<AppState>,
        pending: &PendingJoin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscription = cx.observe(&app, |view, _, cx| {
            view.sync_preview(cx);
        });
        let room_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr("calls.prejoin.search_room")));
        let room_search_subscription = cx.subscribe_in(
            &room_search,
            window,
            |view, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                } else if matches!(event, InputEvent::PressEnter { .. }) {
                    let query = view.room_search.read(cx).value().to_string();
                    if !query.trim().is_empty()
                        && let Some(RoomList::Loaded(rooms)) = &view.rooms
                        && let Some(first) =
                            filter_prejoin_rooms(rooms, &view.room_statuses, &query)
                                .into_iter()
                                .next()
                    {
                        view.pick_room(first, cx);
                    }
                }
            },
        );
        let media_subscription = app
            .read(cx)
            .call_media
            .clone()
            .filter(|_| pending.separate_window)
            .map(|media| {
                cx.observe(&media, |view, _, cx| {
                    if view.source == PreviewSource::LiveCall {
                        cx.notify();
                    }
                })
            });
        let release = cx.on_release(|view, cx| view.preview.stop(cx));
        let (preview, mut updates) = CameraPreview::new();
        let state = app.read(cx);
        state.register_preview_camera(&preview);
        preview.set_effects(state.call_effects);
        let demo = state.mode.demo;
        let mut options = state.join_options.clone();
        options.camera_on = options.camera_on && !state.mode.read_only;
        if options.audio == AudioChoice::RoomAudio {
            options.audio = AudioChoice::Computer;
            options.room = None;
        }
        let camera = state.call_camera.clone();
        let (input, output) = (state.call_input.clone(), state.call_output.clone());
        let mut view = PrejoinView {
            pending_id: pending.id,
            separate_window: pending.separate_window,
            demo,
            preview,
            options,
            mic: PrejoinMic::default(),
            cameras: camera_entries(&[]),
            devices: if demo {
                demo_devices()
            } else {
                DeviceLists::default()
            },
            camera,
            input,
            output,
            source: PreviewSource::Off,
            shared_binding: None,
            tick: 0,
            devices_load: 0,
            room_search,
            nearby: Nearby::default(),
            rooms: None,
            room_statuses: RoomStatuses::new(),
            rooms_load: 0,
            _room_search_subscription: room_search_subscription,
            _subscription: subscription,
            _media_subscription: media_subscription,
            _release: release,
            app,
        };
        cx.spawn(async move |this, cx| {
            while updates.recv().await.is_some() {
                if this.update(cx, |view, cx| view.take_frames(cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let mut attendance = None;
            loop {
                cx.background_executor().timer(FPS_TICK).await;
                if this
                    .update(cx, |view, cx| {
                        let mut changed = view.preview.tick(Instant::now());
                        // Who is in the meeting arrives on a channel that wakes no view.
                        let now_there = view.attendance_now(cx);
                        if now_there != attendance {
                            attendance = now_there;
                            changed = true;
                        }
                        // A pick that keeps the live capture may finish without
                        // a Camera update. Recheck a suspended preview then.
                        if view.source == PreviewSource::InUse {
                            view.sync_preview(cx);
                        }
                        if changed {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        if demo {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(FRAME_TICK).await;
                    if this.update(cx, |view, cx| view.demo_frame(cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        } else {
            view.load_devices(false, cx);
            view.watch_cameras(cx);
        }
        let app = view.app.clone();
        cx.defer(move |cx| app.update(cx, |state, cx| state.prepare_preview_backgrounds(cx)));
        view.sync_preview(cx);
        view
    }

    pub fn pending_id(&self) -> u64 {
        self.pending_id
    }

    fn take_frames(&mut self, cx: &mut Context<Self>) {
        self.preview.take_frames(cx);
        cx.notify();
    }

    fn demo_frame(&mut self, cx: &mut Context<Self>) {
        if matches!(self.source, PreviewSource::Capture(..)) {
            self.tick = self.tick.wrapping_add(1);
            self.preview.publish_demo_frame(self.tick);
            self.take_frames(cx);
        }
    }

    /// After a camera was plugged in, `hotplug` also restarts a failed preview.
    fn load_devices(&mut self, hotplug: bool, cx: &mut Context<Self>) {
        self.devices_load += 1;
        let load = self.devices_load;
        cx.spawn(async move |this, cx| {
            let (cameras, devices) = cx
                .background_executor()
                .spawn(async { (list_cameras(), list_devices(&shared_factory())) })
                .await;
            this.update(cx, |view, cx| {
                // A slower, older listing must not overwrite a newer one.
                if load != view.devices_load {
                    return;
                }
                if hotplug && view.preview.failure().is_some() {
                    view.source = PreviewSource::Off;
                }
                view.camera = view.app.update(cx, |state, _| {
                    state.adopt_preview_camera_list(&view.camera, &cameras)
                });
                view.cameras = camera_entries(&cameras);
                view.devices = devices;
                view.sync_preview(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Teams updates the camera list when one is plugged in, so reload it then.
    fn watch_cameras(&self, cx: &mut Context<Self>) {
        let Some(mut hotplug) = CameraHotplug::new() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CAMERA_WATCH_PERIOD).await;
                if this.upgrade().is_none() {
                    break;
                }
                if !hotplug.poll() {
                    continue;
                }
                // Another change while settling restarts the waits.
                let mut step = 0;
                while let Some(wait) = CAMERA_SETTLE.get(step) {
                    cx.background_executor().timer(*wait).await;
                    step = if hotplug.poll() { 0 } else { step + 1 };
                    if this
                        .update(cx, |view, cx| view.load_devices(true, cx))
                        .is_err()
                    {
                        return;
                    }
                }
            }
        })
        .detach();
    }

    fn sync_preview(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let pending = state
            .prejoin
            .as_ref()
            .filter(|join| join.id == self.pending_id);
        let (background, quality) = match pending {
            Some(join) if join.separate_window => (&join.background, join.quality),
            _ => (&state.call_background, state.call_video_quality),
        };
        let (live_key, live_binding) = state
            .call
            .as_ref()
            .map(|call| call.video.camera_identity())
            .unwrap_or_default();
        let source = if pending.is_none() || !self.options.camera_on {
            PreviewSource::Off
        } else if state.live_camera_starting() {
            PreviewSource::InUse
        } else {
            preview_source(
                state.call.as_ref().map(|call| (&call.model, live_key)),
                &self.camera,
                &self.cameras,
                || {
                    if self.demo {
                        Vec::new()
                    } else {
                        calling::camera_default::preferred_ids()
                    }
                },
                background,
                quality,
            )
        };
        self.shared_binding = live_binding;
        if self
            .preview
            .sync_background(&state.call_backgrounds, background)
        {
            cx.notify();
        }
        // The live call can revoke capture between two view updates, even
        // when the next source is the same (a failed start or another device).
        let revoked = !self.demo
            && matches!(source, PreviewSource::Capture(..))
            && !self.preview.capturing()
            && self.preview.failure().is_none();
        if self.source == source && !revoked {
            return;
        }
        match &source {
            PreviewSource::Capture(camera, quality) if !self.demo => {
                self.preview.stop(cx);
                self.preview.start(camera.clone(), *quality)
            }
            _ => self.preview.stop(cx),
        }
        self.source = source;
        cx.notify();
    }

    fn toggle_camera(&mut self, cx: &mut Context<Self>) {
        self.options.camera_on = !self.options.camera_on;
        self.sync_preview(cx);
    }

    fn toggle_mic(&mut self, cx: &mut Context<Self>) {
        self.mic = PrejoinMic::Manual(!self.mic.is_on(self.options.mic_on));
        cx.notify();
    }

    fn set_audio(&mut self, audio: AudioChoice, window: &mut Window, cx: &mut Context<Self>) {
        self.options.audio = audio;
        self.follow_nearby_rooms(cx);
        if audio == AudioChoice::RoomAudio {
            if self.rooms.is_none() || matches!(self.rooms, Some(RoomList::Failed)) {
                self.load_rooms(cx);
            }
            if self.options.room.is_none() {
                self.room_search
                    .update(cx, |input, cx| input.focus(window, cx));
            }
        }
        cx.notify();
    }

    fn load_rooms(&mut self, cx: &mut Context<Self>) {
        self.rooms_load += 1;
        let load = self.rooms_load;
        self.rooms = Some(RoomList::Loading);
        self.room_statuses.clear();
        let receiver = self.app.read(cx).meeting_rooms();
        cx.spawn(async move |this, cx| {
            let loaded = receiver.await.ok().and_then(Result::ok);
            let addresses = this
                .update(cx, |view, cx| {
                    if load != view.rooms_load {
                        return None;
                    }
                    match loaded {
                        Some(list) => {
                            let addresses: Vec<String> = list
                                .iter()
                                .take(ROOM_STATUS_LIMIT)
                                .map(|room| room.address.clone())
                                .collect();
                            view.rooms = Some(RoomList::Loaded(list));
                            cx.notify();
                            Some(addresses)
                        }
                        None => {
                            view.rooms = Some(RoomList::Failed);
                            cx.notify();
                            None
                        }
                    }
                })
                .ok()
                .flatten();
            let Some(addresses) = addresses.filter(|list| !list.is_empty()) else {
                return;
            };
            let now = Utc::now();
            let statuses_receiver = this
                .update(cx, |view, cx| {
                    view.app.read(cx).room_statuses(
                        addresses,
                        now,
                        now + ChronoDuration::minutes(ROOM_AVAILABILITY_MINUTES),
                    )
                })
                .ok();
            let Some(statuses_receiver) = statuses_receiver else {
                return;
            };
            if let Ok(statuses) = statuses_receiver.await {
                let _ = this.update(cx, |view, cx| {
                    if load != view.rooms_load {
                        return;
                    }
                    view.room_statuses = statuses;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn pick_room(&mut self, room: MeetingRoom, cx: &mut Context<Self>) {
        self.options.room = Some(room);
        cx.notify();
    }

    fn clear_room(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.options.room = None;
        self.room_search.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    fn pick_camera(&mut self, choice: DeviceChoice, cx: &mut Context<Self>) {
        self.camera = choice.clone();
        if !self.separate_window {
            self.app
                .update(cx, |state, _| state.save_call_camera(choice));
        }
        self.sync_preview(cx);
        cx.notify();
    }

    fn pick_input(&mut self, choice: DeviceChoice, cx: &mut Context<Self>) {
        self.input = choice.clone();
        if !self.separate_window {
            self.app
                .update(cx, |state, _| state.save_call_input(choice));
        }
        cx.notify();
    }

    fn pick_output(&mut self, choice: DeviceChoice, cx: &mut Context<Self>) {
        self.output = choice.clone();
        if !self.separate_window {
            self.app
                .update(cx, |state, _| state.save_call_output(choice));
        }
        cx.notify();
    }

    fn preview_binding(&self) -> Option<CameraBinding> {
        match self.source {
            PreviewSource::LiveCall => self.shared_binding.clone(),
            PreviewSource::Capture(..) => self.preview.binding(),
            PreviewSource::Off | PreviewSource::InUse => None,
        }
    }

    fn needs_camera_binding(&self) -> bool {
        self.separate_window && !self.demo && self.options.camera_on
    }

    fn needs_room_selection(&self) -> bool {
        self.options.audio == AudioChoice::RoomAudio && self.options.room.is_none()
    }

    fn join(&mut self, cx: &mut Context<Self>) {
        let binding = self.preview_binding();
        if (self.needs_camera_binding() && binding.is_none()) || self.needs_room_selection() {
            return;
        }
        // A second meeting waits for the first one's hold and opens its camera then.
        let running = (!self.separate_window && self.options.camera_on)
            .then(|| self.preview.hand_over())
            .flatten();
        self.preview.stop(cx);
        let mut options = self.options.clone();
        options.nearby_room = (options.room.as_ref()).and_then(|room| self.nearby.heard_as(room));
        self.app.update(cx, |state, cx| {
            state.set_preview_devices(
                self.pending_id,
                self.camera.clone(),
                binding,
                self.input.clone(),
                self.output.clone(),
            );
            state.confirm_prejoin(self.pending_id, options, self.mic, running, cx)
        });
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.app
            .update(cx, |state, cx| state.cancel_prejoin(self.pending_id, cx));
    }

    fn preview_status(&self) -> String {
        match self.preview.failure() {
            Some(reason) => {
                let mut args = std::collections::HashMap::new();
                args.insert(
                    "detail".to_owned(),
                    app_base::ui_locale::camera_failure(&reason),
                );
                tr_args("calls.prejoin.camera_failed", &args)
            }
            None => tr("calls.prejoin.starting_camera"),
        }
    }

    fn preview_box(&self, height: f32, cx: &mut Context<Self>) -> Div {
        let state = self.app.read(cx);
        let image = match self.source {
            PreviewSource::Off | PreviewSource::InUse => None,
            PreviewSource::LiveCall => state
                .call
                .as_ref()
                .and_then(|call| call.pictures.live(&VideoKey::LocalCamera, Instant::now())),
            PreviewSource::Capture(..) => self.preview.image(Instant::now()),
        };
        let me = state.directory.me.clone();
        let face = match (&image, self.options.camera_on) {
            (_, true) if self.source == PreviewSource::InUse => {
                centered_note(PREVIEW_NOTE, tr("settings.devices.camera_in_use"))
            }
            (_, true) if self.preview.background_failed() => centered_note(
                PREVIEW_NOTE,
                tr(calling::notices::BACKGROUND_IMAGE_FAILED_NOTICE),
            ),
            (Some(image), _) => img(ImageSource::Render(image.clone()))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            (None, true) if self.source == PreviewSource::LiveCall => {
                centered_note(PREVIEW_NOTE, tr("calls.prejoin.starting_camera"))
            }
            (None, true) => centered_note(PREVIEW_NOTE, self.preview_status()),
            (None, false) => v_flex()
                .items_center()
                .gap(px(10.))
                .child(person_avatar(
                    &state.directory,
                    me.as_ref().map(|me| me.user_id.as_str()),
                    me.as_ref()
                        .map_or(tr("common.you").as_str(), |me| me.display_name.as_str()),
                    AVATAR_SIZE,
                ))
                .child(centered_note(PREVIEW_NOTE, tr("calls.prejoin.camera_off")))
                .into_any_element(),
        };
        div()
            .debug_selector(|| "shell/islands/main/prejoin/body/preview".into())
            .relative()
            .w_full()
            .h(px(height))
            .flex_grow(1.)
            .flex_shrink(1.)
            .min_h(px(PREVIEW_MIN_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .child(face)
    }

    /// Below the picture: the camera switch, the backgrounds and which camera to use.
    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let camera_view = cx.entity();
        let camera_glyph = if self.options.camera_on {
            IconName::Video
        } else {
            IconName::VideoOff
        };
        let state = self.app.read(cx);
        let mut backgrounds = CameraMenu::of(state);
        backgrounds.preview_id = self.separate_window.then_some(self.pending_id);
        if let Some(pending) = state
            .prejoin
            .as_ref()
            .filter(|pending| Some(pending.id) == backgrounds.preview_id)
        {
            backgrounds.pick = pending.background.clone();
            backgrounds.quality = pending.quality;
        }
        let background_app = self.app.clone();
        let camera_name = label_of(&self.cameras, &self.camera);
        let cameras = self.device_menu(
            Button::new("prejoin-camera-select")
                .ghost()
                .compact()
                .icon(IconName::Settings)
                .accessibility_label(joined([tr("calls.prejoin.camera"), camera_name.clone()]))
                .tooltip(camera_name),
            self.cameras.clone(),
            self.camera.clone(),
            |view, choice, cx| view.pick_camera(choice, cx),
            cx,
        );
        h_flex()
            .debug_selector(|| "shell/islands/main/prejoin/body/controls".into())
            .flex_none()
            .w_full()
            .h(px(CONTROLS_HEIGHT))
            .px(px(12.))
            .gap(px(8.))
            .items_center()
            .rounded_b(px(PREVIEW_RADIUS))
            .bg(theme::surface_raised())
            .child(
                Icon::new(camera_glyph)
                    .size(px(18.))
                    .text_color(theme::text()),
            )
            .child(
                Switch::new("prejoin-camera")
                    .accessibility_label(tr("calls.prejoin.camera"))
                    .checked(self.options.camera_on)
                    .on_click(move |_, _, cx| {
                        camera_view.update(cx, |view, cx| view.toggle_camera(cx))
                    }),
            )
            .child(
                Button::new("prejoin-background")
                    .ghost()
                    .compact()
                    .label(tr("calls.prejoin.background"))
                    .icon(IconName::ChevronDown)
                    .dropdown_menu(move |menu: PopupMenu, _, _| {
                        background_items(
                            quality_items(menu, &background_app, &backgrounds),
                            &background_app,
                            &backgrounds,
                        )
                    }),
            )
            .child(div().flex_1().min_w_0())
            .child(cameras)
    }

    fn device_menu(
        &self,
        button: Button,
        entries: Vec<DeviceEntry>,
        current: DeviceChoice,
        pick: impl Fn(&mut PrejoinView, DeviceChoice, &mut Context<PrejoinView>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let view = cx.entity();
        let rows = entries.len();
        let menu = button.dropdown_menu(move |menu, _, _| {
            let view = view.clone();
            let pick = pick.clone();
            device_items(entries.clone(), &current, move |choice, cx| {
                let pick = pick.clone();
                view.update(cx, |view, cx| pick(view, choice, cx));
            })
            .into_iter()
            .fold(scroll_long_list(menu, rows), |menu, item| menu.item(item))
        });
        menu.into_any_element()
    }

    /// Microphone and speaker, inside the row "Computer audio".
    fn computer_audio(&self, cx: &mut Context<Self>) -> Div {
        let mic_on = self.mic.is_on(self.options.mic_on);
        let mic_view = cx.entity();
        // The call opens the system default for a saved device that is not listed, so the
        // menus tick and name what the call will use.
        let inputs = self.devices.input_entries();
        let input = calling::devices::in_use(&self.devices.inputs, &self.input);
        let outputs = self.devices.output_entries();
        let output = calling::devices::in_use(&self.devices.outputs, &self.output);
        let face = |id: &'static str, kind: String, label: String| {
            Button::new(id)
                .outline()
                .w_full()
                .accessibility_label(joined([kind.clone(), label.clone()]))
                .tooltip(kind)
                .label(label)
                .icon(IconName::ChevronDown)
        };
        let microphones = self.device_menu(
            face(
                "prejoin-mic-select",
                tr("calls.prejoin.microphone"),
                label_of(&inputs, &input),
            ),
            inputs,
            input,
            |view, choice, cx| view.pick_input(choice, cx),
            cx,
        );
        let speakers = self.device_menu(
            face(
                "prejoin-speaker-select",
                tr("calls.prejoin.speaker"),
                label_of(&outputs, &output),
            ),
            outputs,
            output,
            |view, choice, cx| view.pick_output(choice, cx),
            cx,
        );
        let line = |lead: AnyElement, menu: AnyElement| {
            h_flex()
                .w_full()
                .gap(px(8.))
                .items_center()
                .child(lead)
                .child(div().flex_1().min_w_0().overflow_hidden().child(menu))
        };
        v_flex()
            .w_full()
            .gap(px(8.))
            .child(line(
                h_flex()
                    .flex_none()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        Icon::new(if mic_on {
                            IconName::Mic
                        } else {
                            IconName::MicOff
                        })
                        .size(px(18.))
                        .text_color(theme::text()),
                    )
                    .child(
                        Switch::new("prejoin-mic")
                            .accessibility_label(tr("calls.prejoin.microphone"))
                            .checked(mic_on)
                            .on_click(move |_, _, cx| {
                                mic_view.update(cx, |view, cx| view.toggle_mic(cx))
                            }),
                    )
                    .into_any_element(),
                microphones,
            ))
            .child(line(
                Icon::new(IconName::Volume2)
                    .size(px(18.))
                    .text_color(theme::text())
                    .into_any_element(),
                speakers,
            ))
    }

    /// One row of the list with a round mark; what belongs to the chosen row opens below it.
    fn audio_choice(&self, choice: AudioChoice, cx: &mut Context<Self>) -> Div {
        let selected = self.options.audio == choice;
        let view = cx.entity();
        let (id, glyph) = match choice {
            AudioChoice::Computer => ("prejoin-audio-computer", IconName::Monitor),
            AudioChoice::RoomAudio => ("prejoin-audio-room", IconName::Building2),
            AudioChoice::NoAudio => ("prejoin-audio-none", IconName::VolumeOff),
        };
        let content = selected
            .then(|| match choice {
                AudioChoice::Computer => Some(self.computer_audio(cx)),
                AudioChoice::RoomAudio => Some(self.room_picker(cx)),
                AudioChoice::NoAudio => None,
            })
            .flatten();
        let (radio_view, pressed_view) = (view.clone(), view.clone());
        let radio = Radio::new(("prejoin-audio-mark", choice as usize))
            .accessibility_label(choice.label())
            .checked(selected)
            .on_click(move |_, window, cx| {
                radio_view.update(cx, |view, cx| view.set_audio(choice, window, cx))
            })
            // In a low window the choice can be scrolled away, with Join in its place.
            .when(!selected, |radio| {
                radio.on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    pressed_view.update(cx, |view, cx| view.set_audio(choice, window, cx))
                })
            });
        v_flex()
            .flex_none()
            .w_full()
            .rounded(px(AUDIO_ROW_RADIUS))
            .bg(theme::background())
            .child(
                h_flex()
                    .id(id)
                    .flex_none()
                    .w_full()
                    .h(px(AUDIO_ROW_HEIGHT))
                    .px(px(14.))
                    .gap(px(12.))
                    .items_center()
                    .rounded_t(px(AUDIO_ROW_RADIUS))
                    .when(content.is_none(), |row| row.rounded_b(px(AUDIO_ROW_RADIUS)))
                    .cursor_pointer()
                    .when(selected, |row| row.bg(theme::accent().opacity(0.2)))
                    .when(!selected, |row| {
                        row.hover(|style| style.bg(theme::surface_raised()))
                    })
                    .child(Icon::new(glyph).size(px(18.)).text_color(theme::text()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::text_label())
                            .text_color(theme::text())
                            .child(choice.label()),
                    )
                    .child(radio)
                    .on_click(move |_, window, cx| {
                        view.update(cx, |view, cx| view.set_audio(choice, window, cx))
                    }),
            )
            .children(content.map(|content| content.p(px(12.))))
    }

    fn room_title(room: &MeetingRoom) -> String {
        match room.capacity {
            Some(capacity) => format!("{} ({capacity})", room.name),
            None => room.name.clone(),
        }
    }

    /// Whether the room is free, and its building.
    fn room_details(&self, room: &MeetingRoom) -> Vec<String> {
        let status =
            self.room_statuses
                .get(&room.address.to_lowercase())
                .map(|status| match status {
                    RoomStatus::Available => tr("calls.meeting.room_available"),
                    RoomStatus::Unavailable => tr("calls.meeting.room_unavailable"),
                });
        status.into_iter().chain(room.building.clone()).collect()
    }

    fn room_words(&self, room: &MeetingRoom) -> String {
        joined(iter::once(Self::room_title(room)).chain(self.room_details(room)))
    }

    /// Initials, "Name (seats)" and below it whether the room is free, as in Teams.
    fn room_line(&self, room: &MeetingRoom, cx: &App) -> Div {
        let title = Self::room_title(room);
        let detail = self.room_details(room);
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(8.))
            .items_center()
            .child(person_avatar(
                &self.app.read(cx).directory,
                None,
                &room.name,
                ROOM_AVATAR_SIZE,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_label())
                            .text_color(theme::text())
                            .child(title),
                    )
                    .when(!detail.is_empty(), |line| {
                        line.child(
                            div()
                                .truncate()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(detail.join(" · ")),
                        )
                    }),
            )
    }

    /// The rooms close by come first, until somebody searches.
    fn room_list(
        &self,
        mut rooms: Vec<MeetingRoom>,
        searching: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut nearby = match searching {
            true => Vec::new(),
            false => self.nearby.rooms(),
        };
        for close in &mut nearby {
            let listed = |room: &MeetingRoom| room.address.eq_ignore_ascii_case(&close.address);
            if let Some(at) = rooms.iter().position(listed) {
                *close = rooms.remove(at);
            }
        }
        if rooms.is_empty() && nearby.is_empty() {
            return read_text("prejoin-rooms-note", tr("calls.prejoin.rooms_none"))
                .py(px(8.))
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .into_any_element();
        }
        let close = nearby.len();
        let mut rows: Vec<AnyElement> = (nearby.into_iter())
            .chain(rooms.into_iter().take(ROOM_LIST_LIMIT))
            .enumerate()
            .map(|(index, room)| {
                self.room_row(index, room, searching && index == 0, cx)
                    .into_any_element()
            })
            .collect();
        if close > 0 {
            if rows.len() > close {
                let heading = tr("calls.meeting.rooms_suggested");
                let heading = list_heading("prejoin-rooms-suggested", heading);
                rows.insert(close, heading.into_any_element());
            }
            let heading = list_heading("prejoin-rooms-nearby", tr("calls.prejoin.nearby_rooms"));
            rows.insert(0, heading.into_any_element());
        }
        v_flex()
            .id("prejoin-room-list")
            .max_h(px(ROOM_LIST_MAX_HEIGHT))
            .overflow_y_scroll()
            .gap(px(2.))
            .children(rows)
            .into_any_element()
    }

    fn room_row(
        &self,
        index: usize,
        room: MeetingRoom,
        marked: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let line = self.room_line(&room, cx);
        h_flex()
            .id(room_row_id(index, &room))
            .button_named(self.room_words(&room))
            .flex_none()
            .w_full()
            .px(px(8.))
            .py(px(6.))
            .gap(px(8.))
            .items_center()
            .rounded(px(6.))
            .when(marked, |row| row.bg(theme::surface_raised()))
            .cursor_pointer()
            .hover(|style| style.bg(theme::surface_raised()))
            .on_press(cx.listener(move |view, _, _, cx| view.pick_room(room.clone(), cx)))
            .child(line)
    }

    fn room_picker(&self, cx: &mut Context<Self>) -> Div {
        let view = cx.entity();
        let body: AnyElement = if let Some(selected) = &self.options.room {
            let clear_view = view.clone();
            h_flex()
                .id("prejoin-room-selected")
                .group_named(self.room_words(selected))
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .gap(px(8.))
                .items_center()
                .rounded(px(6.))
                .bg(theme::surface_raised())
                .child(self.room_line(selected, cx))
                .child(
                    Button::new("prejoin-room-clear")
                        .ghost()
                        .compact()
                        .icon(IconName::Close)
                        .accessibility_label(joined([tr("common.remove"), selected.name.clone()]))
                        .on_click(move |_, window, cx| {
                            clear_view.update(cx, |view, cx| view.clear_room(window, cx));
                        }),
                )
                .into_any_element()
        } else {
            let query = self.room_search.read(cx).value().to_string();
            let list_content: AnyElement = match &self.rooms {
                None | Some(RoomList::Loading) => {
                    read_text("prejoin-rooms-note", tr("calls.meeting.rooms_loading"))
                        .py(px(8.))
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .into_any_element()
                }
                Some(RoomList::Failed) => {
                    let retry_view = view.clone();
                    h_flex()
                        .py(px(6.))
                        .gap(px(8.))
                        .items_center()
                        .child(
                            read_text("prejoin-rooms-note", tr("calls.prejoin.rooms_failed"))
                                .flex_1()
                                .min_w_0()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted()),
                        )
                        .child(
                            Button::new("prejoin-rooms-retry")
                                .ghost()
                                .compact()
                                .label(tr("common.retry"))
                                .on_click(move |_, _, cx| {
                                    retry_view.update(cx, |view, cx| view.load_rooms(cx));
                                }),
                        )
                        .into_any_element()
                }
                Some(RoomList::Loaded(rooms)) => {
                    let matches = filter_prejoin_rooms(rooms, &self.room_statuses, &query);
                    self.room_list(matches, !query.trim().is_empty(), cx)
                }
            };
            let listed = matches!(self.rooms, Some(RoomList::Loaded(_)));
            let without_list = !listed && query.trim().is_empty() && !self.nearby.is_empty();
            v_flex()
                .w_full()
                .gap(px(6.))
                .child(Input::new(&self.room_search).cleanable(true))
                .children(self.nearby.note())
                .children(without_list.then(|| self.room_list(Vec::new(), false, cx)))
                .child(list_content)
                .into_any_element()
        };
        v_flex()
            .debug_selector(|| "shell/islands/main/prejoin/room-picker".into())
            .w_full()
            .gap(px(8.))
            .child(
                read_text("prejoin-room-hint", tr("calls.prejoin.room_audio_hint"))
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted()),
            )
            .child(body)
    }
}

/// The list changes while someone types, so a row is known by its room too.
fn room_row_id(index: usize, room: &MeetingRoom) -> ElementId {
    ElementId::from(SharedString::from(format!(
        "prejoin-room-row-{index}-{}",
        room.address
    )))
}

fn centered_note(id: &'static str, text: String) -> AnyElement {
    read_text(id, text)
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
        .into_any_element()
}

impl PrejoinView {
    fn attendance_now(
        &self,
        cx: &App,
    ) -> Option<std::sync::Arc<calling::call::prejoin::Attendance>> {
        let state = self.app.read(cx);
        let pending = state.prejoin.as_ref();
        pending
            .filter(|pending| pending.id == self.pending_id)
            .map(PendingJoin::attendance)
    }

    fn attendance(&mut self, pending: &PendingJoin) -> Option<AnyElement> {
        let attendance = pending.attendance();
        self.mic.observe_attendance(attendance.count);
        let label = match attendance.count {
            0 => return None,
            1 => tr("calls.prejoin.joined_one"),
            100.. => tr("calls.prejoin.joined_over_99"),
            count => tr_with(
                "calls.prejoin.joined_many",
                &[("count", &count.to_string())],
            ),
        };
        if attendance.people.is_empty() {
            return Some(centered_note("prejoin-attendance", label));
        }
        let app = self.app.clone();
        Some(
            Popover::new("prejoin-people")
                .accessibility_label(tr("calls.prejoin.in_meeting"))
                .anchor(Anchor::TopRight)
                .offset(px(6.))
                .trigger(
                    Button::new("prejoin-people-button")
                        .ghost()
                        .compact()
                        .icon(IconName::Users)
                        .label(label)
                        .tooltip(tr("calls.prejoin.in_meeting")),
                )
                .content(move |_, _, cx| {
                    let state = app.read(cx);
                    v_flex()
                        .w(px(250.))
                        .gap(px(6.))
                        .child(
                            read_heading("prejoin-people-title", tr("calls.prejoin.in_meeting"))
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(
                            v_flex()
                                .id("prejoin-people-list")
                                .max_h(px(280.))
                                .overflow_y_scroll()
                                .children(attendance.people.iter().enumerate().map(
                                    |(index, person)| {
                                        h_flex()
                                            .flex_none()
                                            .py(px(4.))
                                            .gap(px(8.))
                                            .child(person_avatar(
                                                &state.directory,
                                                person.user_id.as_deref(),
                                                &person.name,
                                                28.,
                                            ))
                                            .child(
                                                read_text(
                                                    ("prejoin-person", index),
                                                    person.name.clone(),
                                                )
                                                .min_w_0()
                                                .flex_1()
                                                .truncate(),
                                            )
                                    },
                                )),
                        )
                })
                .into_any_element(),
        )
    }
}

impl Render for PrejoinView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pending = self
            .app
            .read(cx)
            .prejoin
            .as_ref()
            .filter(|pending| pending.id == self.pending_id);
        let title = pending
            .map(|pending| pending.join.title.clone())
            .unwrap_or_default();
        let attendance = pending.and_then(|pending| self.attendance(pending));
        let two_columns = window.viewport_size().width >= px(TWO_COLUMNS_FROM);
        let picture = v_flex()
            .overflow_hidden()
            .rounded(px(PREVIEW_RADIUS))
            .bg(theme::background())
            .map(|card| match two_columns {
                true => card.flex_1().min_w_0(),
                false => card.flex_none().w_full(),
            })
            .child(self.preview_box(
                if two_columns {
                    PREVIEW_HEIGHT
                } else {
                    PREVIEW_HEIGHT_ONE_COLUMN
                },
                cx,
            ))
            .child(self.controls(cx));
        let audio = v_flex()
            .gap(px(8.))
            .map(|list| match two_columns {
                true => list.flex_1().min_w_0(),
                false => list.flex_none().w_full(),
            })
            .child(self.audio_choice(AudioChoice::Computer, cx))
            .child(self.audio_choice(AudioChoice::RoomAudio, cx))
            .child(self.audio_choice(AudioChoice::NoAudio, cx));
        let cancel_view = cx.entity();
        let join_view = cx.entity();
        let actions = h_flex()
            .debug_selector(|| "shell/islands/main/prejoin/actions".into())
            .flex_none()
            .gap(px(8.))
            .justify_end()
            .child(
                Button::new("prejoin-cancel")
                    .ghost()
                    .label(tr("common.cancel"))
                    .on_click(move |_, _, cx| cancel_view.update(cx, |view, cx| view.cancel(cx))),
            )
            .child(
                Button::new("prejoin-join")
                    .primary()
                    .disabled(
                        (self.needs_camera_binding() && self.preview_binding().is_none())
                            || self.needs_room_selection(),
                    )
                    .label(tr("calls.prejoin.join_now"))
                    .on_click(move |_, _, cx| join_view.update(cx, |view, cx| view.join(cx))),
            );
        v_flex()
            .debug_selector(|| "shell/islands/main".into())
            .size_full()
            .p(px(PANE_PADDING))
            .items_center()
            .justify_center()
            .rounded(px(10.))
            .bg(theme::surface())
            .overflow_hidden()
            .child(
                v_flex()
                    .debug_selector(|| "shell/islands/main/prejoin".into())
                    .w(px(if two_columns {
                        CONTENT_WIDTH
                    } else {
                        ONE_COLUMN_WIDTH
                    }))
                    .max_w_full()
                    .max_h_full()
                    .min_h_0()
                    .gap(px(SECTION_GAP))
                    .child(
                        v_flex()
                            .flex_none()
                            .w_full()
                            .items_center()
                            .gap(px(2.))
                            .child(
                                read_heading("prejoin-title", title)
                                    .max_w_full()
                                    .truncate()
                                    .text_size(theme::text_title())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text_strong()),
                            )
                            .child(
                                read_text("prejoin-hint", tr("calls.prejoin.choose_av"))
                                    .max_w_full()
                                    .truncate()
                                    .text_size(theme::text_label())
                                    .text_color(theme::text_muted()),
                            )
                            .children(attendance),
                    )
                    .child(
                        v_flex()
                            .id("prejoin-scroll")
                            .debug_selector(|| "shell/islands/main/prejoin/body".into())
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(
                                div()
                                    .flex()
                                    .w_full()
                                    .gap(px(SECTION_GAP))
                                    .map(|row| match two_columns {
                                        true => row.flex_row().items_start(),
                                        false => row.flex_col(),
                                    })
                                    .child(picture)
                                    .child(audio),
                            ),
                    )
                    .child(actions),
            )
    }
}

#[cfg(test)]
mod tests {
    use calling::camera::CameraSelection;
    use calling::{CameraDevice, DeviceChoice, VideoQuality};

    use super::{PreviewSource, preview_source};
    use crate::call::{BackgroundPick, CallModel};

    #[test]
    fn the_live_default_can_be_the_second_camera() {
        let mut model = CallModel::meeting("Standup", false);
        model.camera_on = true;
        model.cameras = ["first", "preferred"]
            .map(|key| CameraDevice {
                key: key.into(),
                name: key.into(),
                dshow_alias: None,
            })
            .to_vec();
        let ids = [Some("preferred".to_owned())];
        let first = DeviceChoice::Device("first".into());
        let preferred = DeviceChoice::Device("preferred".into());
        let source =
            |model: &CallModel, camera: &DeviceChoice, preferred: Option<&[Option<String>]>| {
                preview_source(
                    Some((model, Some("preferred".into()))),
                    camera,
                    &[],
                    || preferred.unwrap_or_default().to_vec(),
                    &BackgroundPick::Blur,
                    VideoQuality::Auto,
                )
            };
        assert_eq!(source(&model, &preferred, None), PreviewSource::InUse);
        assert_eq!(source(&model, &preferred, Some(&ids)), PreviewSource::InUse);
        assert_eq!(
            source(&model, &first, Some(&ids)),
            PreviewSource::Capture(CameraSelection::Exact("first".into()), VideoQuality::Auto)
        );
        model.camera = preferred;
        assert_eq!(
            source(&model, &DeviceChoice::SystemDefault, Some(&ids)),
            PreviewSource::InUse
        );
    }

    #[test]
    fn a_new_camera_in_the_picker_does_not_open_the_old_default() {
        let mut model = CallModel::meeting("Standup", false);
        model.camera_on = true;
        let device = |key: &str| CameraDevice {
            key: key.into(),
            name: key.into(),
            dshow_alias: None,
        };
        model.cameras = vec![device("default"), device("live")];
        let picker = calling::camera_entries(&[device("default"), device("new")]);
        assert_eq!(
            preview_source(
                Some((&model, Some("live".into()))),
                &DeviceChoice::Device("new".into()),
                &picker,
                || panic!("explicit picks do not need a default"),
                &BackgroundPick::None,
                VideoQuality::Auto,
            ),
            PreviewSource::Capture(CameraSelection::Exact("new".into()), VideoQuality::Auto)
        );
    }

    #[test]
    fn a_preference_change_does_not_move_the_running_default_camera() {
        let mut model = CallModel::meeting("Standup", false);
        model.camera_on = true;
        model.cameras = ["a", "b"]
            .map(|key| CameraDevice {
                key: key.into(),
                name: key.into(),
                dshow_alias: None,
            })
            .to_vec();
        let source = |camera: &DeviceChoice, background| {
            preview_source(
                Some((&model, Some("a".into()))),
                camera,
                &[],
                || vec![Some("b".into())],
                &background,
                VideoQuality::Auto,
            )
        };
        let a = DeviceChoice::Device("a".into());
        assert_eq!(source(&a, BackgroundPick::None), PreviewSource::LiveCall);
        assert_eq!(source(&a, BackgroundPick::Blur), PreviewSource::InUse);
        assert_eq!(
            source(&DeviceChoice::SystemDefault, BackgroundPick::None),
            PreviewSource::Capture(CameraSelection::Exact("b".into()), VideoQuality::Auto)
        );
    }

    #[test]
    fn enabling_default_preview_checks_the_current_preference_and_pins_it() {
        let mut model = CallModel::meeting("Standup", false);
        model.camera_on = true;
        model.cameras = ["a", "b"]
            .map(|key| CameraDevice {
                key: key.into(),
                name: key.into(),
                dshow_alias: None,
            })
            .to_vec();
        let preferred = std::cell::Cell::new("b");
        let source = || {
            preview_source(
                Some((&model, Some("a".into()))),
                &DeviceChoice::SystemDefault,
                &[],
                || vec![Some(preferred.get().into())],
                &BackgroundPick::None,
                VideoQuality::Auto,
            )
        };
        let approved = source();
        preferred.set("a");
        assert_eq!(source(), PreviewSource::LiveCall);
        assert_eq!(
            approved,
            PreviewSource::Capture(CameraSelection::Exact("b".into()), VideoQuality::Auto)
        );
    }

    #[test]
    fn a_shared_camera_never_previews_a_different_mask_in_either_direction() {
        let mut model = CallModel::meeting("Standup", false);
        model.camera_on = true;
        let source = |model: &CallModel, pick| {
            preview_source(
                Some((model, None)),
                &model.camera,
                &[],
                Vec::new,
                &pick,
                VideoQuality::Auto,
            )
        };
        assert_eq!(source(&model, BackgroundPick::Blur), PreviewSource::InUse);
        model.background = BackgroundPick::Blur;
        assert_eq!(source(&model, BackgroundPick::None), PreviewSource::InUse);
        assert_eq!(
            source(&model, BackgroundPick::Blur),
            PreviewSource::LiveCall
        );
        model.camera_on = false;
        assert!(matches!(
            source(&model, BackgroundPick::None),
            PreviewSource::Capture(..)
        ));
    }
}
