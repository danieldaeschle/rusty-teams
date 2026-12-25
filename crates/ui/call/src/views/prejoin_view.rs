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
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::call_extras::quality_items;
use super::call_view::{device_items, round_control};
use super::camera_menu::{CameraMenu, background_items, demo_devices};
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

const CONTENT_WIDTH: f32 = 560.;
const PREVIEW_HEIGHT: f32 = 315.;
const PREVIEW_RADIUS: f32 = 12.;
const AVATAR_SIZE: f32 = 96.;
const SELECT_WIDTH: f32 = 176.;
const SECTION_GAP: f32 = 12.;
const PANE_PADDING: f32 = 12.;
const PREVIEW_MIN_HEIGHT: f32 = 60.;
const ROOM_LIST_MAX_HEIGHT: f32 = 148.;
const ROOM_AVAILABILITY_MINUTES: i64 = 30;
/// Cap concurrent `getSchedule` room lookups to avoid throttling in large tenants (ADR 0061).
const ROOM_STATUS_LIMIT: usize = 140;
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
    app: Entity<AppState>,
    pending_id: u64,
    separate_window: bool,
    demo: bool,
    preview: CameraPreview,
    options: JoinOptions,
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
    room_search: Entity<InputState>,
    rooms: Option<RoomList>,
    room_statuses: RoomStatuses,
    /// Counts room listings so retries ignore stale answers.
    rooms_load: u64,
    _room_search_subscription: Subscription,
    _subscription: Subscription,
    _media_subscription: Option<Subscription>,
    _release: Subscription,
}

struct DeviceSelect {
    id: &'static str,
    label: String,
    entries: Vec<DeviceEntry>,
    current: DeviceChoice,
    enabled: bool,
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
            loop {
                cx.background_executor().timer(FPS_TICK).await;
                if this
                    .update(cx, |view, cx| {
                        view.preview.tick(Instant::now());
                        // A pick that keeps the live capture may finish without
                        // a Camera update. Recheck a suspended preview then.
                        if view.source == PreviewSource::InUse {
                            view.sync_preview(cx);
                        }
                        cx.notify();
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

    fn pick_room(&mut self, room: MeetingRoom, cx: &mut Context<Self>) {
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
        let options = self.options.clone();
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
                args.insert("detail".to_owned(), reason.clone());
                tr_args("calls.prejoin.camera_failed", &args)
            }
            None => tr("calls.prejoin.starting_camera"),
        }
    }

    fn preview_box(&self, cx: &mut Context<Self>) -> Div {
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
                centered_note(&tr("settings.devices.camera_in_use"))
            }
            (_, true) if self.preview.background_failed() => {
                centered_note(&tr(calling::notices::BACKGROUND_IMAGE_FAILED_NOTICE))
            }
            (Some(image), _) => img(ImageSource::Render(image.clone()))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            (None, true) if self.source == PreviewSource::LiveCall => {
                centered_note(&tr("calls.prejoin.starting_camera"))
            }
            (None, true) => centered_note(&self.preview_status()),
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
                .child(
                    div()
                        .text_size(theme::text_label())
                        .text_color(theme::text_muted())
                        .child(tr("calls.prejoin.camera_off")),
                )
                .into_any_element(),
        };
        div()
            .debug_selector(|| "shell/islands/main/prejoin/preview".into())
            .relative()
            .w_full()
            .h(px(PREVIEW_HEIGHT))
            .flex_shrink(1.)
            .min_h(px(PREVIEW_MIN_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .rounded(px(PREVIEW_RADIUS))
            .bg(theme::background())
            .child(face)
    }

    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let camera_view = view.clone();
        let mic_view = view.clone();
        let (camera_glyph, camera_bg, camera_fg) = if self.options.camera_on {
            (IconName::Video, theme::accent(), theme::on_accent())
        } else {
            (IconName::VideoOff, theme::surface_raised(), theme::text())
        };
        let (mic_glyph, mic_bg, mic_fg) = if self.mic.is_on(self.options.mic_on) {
            (IconName::Mic, theme::surface_raised(), theme::text())
        } else {
            (IconName::MicOff, theme::red(), theme::white())
        };
        let audio_on = self.options.audio == AudioChoice::Computer;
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
        h_flex()
            .debug_selector(|| "shell/islands/main/prejoin/controls".into())
            .flex_none()
            .gap(px(10.))
            .items_center()
            .justify_center()
            .child(
                round_control("prejoin-camera", camera_glyph, camera_bg, camera_fg).on_click(
                    move |_, _, cx| camera_view.update(cx, |view, cx| view.toggle_camera(cx)),
                ),
            )
            .child(
                round_control("prejoin-mic", mic_glyph, mic_bg, mic_fg)
                    .when(!audio_on, |button| button.opacity(0.4).cursor_default())
                    .when(audio_on, |button| {
                        button.on_click(move |_, _, cx| {
                            mic_view.update(cx, |view, cx| view.toggle_mic(cx))
                        })
                    }),
            )
            .child(
                Button::new("prejoin-background")
                    .outline()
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
    }

    fn select(
        &self,
        spec: DeviceSelect,
        pick: impl Fn(&mut PrejoinView, DeviceChoice, &mut Context<PrejoinView>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let DeviceSelect {
            id,
            label,
            entries,
            current,
            enabled,
        } = spec;
        let view = cx.entity();
        let face = label_of(&entries, &current);
        let rows = entries.len();
        let items_entries = entries;
        let items_current = current;
        let button = Button::new(id)
            .outline()
            .w_full()
            .label(face)
            .icon(IconName::ChevronDown)
            .disabled(!enabled)
            .dropdown_menu(move |menu, _, _| {
                let view = view.clone();
                let pick = pick.clone();
                device_items(items_entries.clone(), &items_current, move |choice, cx| {
                    let pick = pick.clone();
                    view.update(cx, |view, cx| pick(view, choice, cx));
                })
                .into_iter()
                .fold(scroll_long_list(menu, rows), |menu, item| menu.item(item))
            });
        v_flex()
            .flex_1()
            .min_w_0()
            .max_w(px(SELECT_WIDTH))
            .gap(px(4.))
            .child(
                div()
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(label),
            )
            .child(div().w_full().overflow_hidden().child(button))
    }

    fn audio_choice(&self, choice: AudioChoice, cx: &mut Context<Self>) -> Stateful<Div> {
        let selected = self.options.audio == choice;
        let view = cx.entity();
        h_flex()
            .id(match choice {
                AudioChoice::Computer => "prejoin-audio-computer",
                AudioChoice::RoomAudio => "prejoin-audio-room",
                AudioChoice::NoAudio => "prejoin-audio-none",
            })
            .h(px(32.))
            .px(px(14.))
            .items_center()
            .rounded(px(8.))
            .border_1()
            .border_color(if selected {
                theme::accent()
            } else {
                theme::border_strong()
            })
            .when(selected, |option| option.bg(theme::surface_raised()))
            .cursor_pointer()
            .text_size(theme::text_label())
            .text_color(theme::text())
            .child(choice.label())
            .on_click(move |_, window, cx| {
                view.update(cx, |view, cx| view.set_audio(choice, window, cx))
            })
    }

    fn room_detail(room: &MeetingRoom) -> Option<String> {
        match (room.capacity, room.building.as_deref()) {
            (Some(capacity), Some(building)) => Some(format!("{capacity} · {building}")),
            (Some(capacity), None) => Some(capacity.to_string()),
            (None, Some(building)) => Some(building.to_owned()),
            (None, None) => None,
        }
    }

    fn room_status_badge(&self, address: &str) -> Option<AnyElement> {
        let status = self.room_statuses.get(&address.to_lowercase())?;
        let (label, color) = match status {
            RoomStatus::Available => (tr("calls.meeting.room_available"), theme::green()),
            RoomStatus::Unavailable => (tr("calls.meeting.room_unavailable"), theme::text_muted()),
        };
        Some(
            div()
                .flex_none()
                .text_size(theme::text_small())
                .text_color(color)
                .child(label)
                .into_any_element(),
        )
    }

    fn room_picker(&self, cx: &mut Context<Self>) -> Div {
        let view = cx.entity();
        let body: AnyElement = if let Some(selected) = &self.options.room {
            let clear_view = view.clone();
            let subtitle = Self::room_detail(selected);
            let badge = self.room_status_badge(&selected.address);
            h_flex()
                .id("prejoin-room-selected")
                .w_full()
                .px(px(10.))
                .py(px(8.))
                .gap(px(8.))
                .items_center()
                .rounded(px(6.))
                .border_1()
                .border_color(theme::accent())
                .bg(theme::surface_raised())
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_size(theme::text_label())
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text_strong())
                                .child(selected.name.clone()),
                        )
                        .children(subtitle.map(|detail| {
                            div()
                                .truncate()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(detail)
                        })),
                )
                .children(badge)
                .child(
                    Button::new("prejoin-room-clear")
                        .ghost()
                        .compact()
                        .icon(IconName::Close)
                        .on_click(move |_, window, cx| {
                            clear_view.update(cx, |view, cx| view.clear_room(window, cx));
                        }),
                )
                .into_any_element()
        } else {
            let query = self.room_search.read(cx).value().to_string();
            let list_content: AnyElement = match &self.rooms {
                None | Some(RoomList::Loading) => div()
                    .py(px(8.))
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(tr("calls.meeting.rooms_loading"))
                    .into_any_element(),
                Some(RoomList::Failed) => {
                    let retry_view = view.clone();
                    h_flex()
                        .py(px(6.))
                        .gap(px(8.))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .child(tr("calls.prejoin.rooms_failed")),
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
                    let highlight_first = !query.trim().is_empty();
                    if matches.is_empty() {
                        div()
                            .py(px(8.))
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(tr("calls.prejoin.rooms_none"))
                            .into_any_element()
                    } else {
                        v_flex()
                            .id("prejoin-room-list")
                            .max_h(px(ROOM_LIST_MAX_HEIGHT))
                            .overflow_y_scroll()
                            .gap(px(2.))
                            .children(matches.into_iter().enumerate().map(|(index, room)| {
                                let pick_view = view.clone();
                                let picked = room.clone();
                                let subtitle = Self::room_detail(&room);
                                let badge = self.room_status_badge(&room.address);
                                h_flex()
                                    .id(("prejoin-room-row", index))
                                    .flex_none()
                                    .w_full()
                                    .px(px(8.))
                                    .py(px(6.))
                                    .gap(px(8.))
                                    .items_center()
                                    .rounded(px(6.))
                                    .when(highlight_first && index == 0, |row| {
                                        row.bg(theme::surface_raised())
                                    })
                                    .cursor_pointer()
                                    .hover(|style| style.bg(theme::surface_raised()))
                                    .on_click(move |_, _, cx| {
                                        let room = picked.clone();
                                        pick_view.update(cx, |view, cx| view.pick_room(room, cx));
                                    })
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(theme::text_label())
                                                    .text_color(theme::text())
                                                    .child(room.name),
                                            )
                                            .children(subtitle.map(|detail| {
                                                div()
                                                    .truncate()
                                                    .text_size(theme::text_small())
                                                    .text_color(theme::text_muted())
                                                    .child(detail)
                                            })),
                                    )
                                    .children(badge)
                            }))
                            .into_any_element()
                    }
                }
            };
            v_flex()
                .w_full()
                .gap(px(6.))
                .child(Input::new(&self.room_search).cleanable(true))
                .child(list_content)
                .into_any_element()
        };
        v_flex()
            .debug_selector(|| "shell/islands/main/prejoin/room-picker".into())
            .flex_shrink(1.)
            .min_h_0()
            .w_full()
            .p(px(10.))
            .gap(px(8.))
            .rounded(px(6.))
            .bg(theme::background())
            .child(
                div()
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(tr("calls.prejoin.room_audio_hint")),
            )
            .child(body)
    }
}

fn centered_note(text: &str) -> AnyElement {
    div()
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
        .child(text.to_owned())
        .into_any_element()
}

impl PrejoinView {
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
            return Some(centered_note(&label));
        }
        let app = self.app.clone();
        Some(
            Popover::new("prejoin-people")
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
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(tr("calls.prejoin.in_meeting")),
                        )
                        .child(
                            v_flex()
                                .id("prejoin-people-list")
                                .max_h(px(280.))
                                .overflow_y_scroll()
                                .children(attendance.people.iter().map(|person| {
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
                                            div()
                                                .min_w_0()
                                                .flex_1()
                                                .truncate()
                                                .child(person.name.clone()),
                                        )
                                })),
                        )
                })
                .into_any_element(),
        )
    }
}

impl Render for PrejoinView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        let audio_on = self.options.audio == AudioChoice::Computer;
        let (cameras, camera) = (self.cameras.clone(), self.camera.clone());
        // The call opens the system default for a saved device that is not listed, so the
        // menus tick and name what the call will use.
        let (inputs, input) = (
            self.devices.input_entries(),
            calling::devices::in_use(&self.devices.inputs, &self.input),
        );
        let (outputs, output) = (
            self.devices.output_entries(),
            calling::devices::in_use(&self.devices.outputs, &self.output),
        );
        let devices = h_flex()
            .debug_selector(|| "shell/islands/main/prejoin/devices".into())
            .flex_none()
            .w_full()
            .gap(px(10.))
            .child(self.select(
                DeviceSelect {
                    id: "prejoin-camera-select",
                    label: tr("calls.prejoin.camera"),
                    entries: cameras,
                    current: camera,
                    enabled: true,
                },
                |view, choice, cx| view.pick_camera(choice, cx),
                cx,
            ))
            .child(self.select(
                DeviceSelect {
                    id: "prejoin-mic-select",
                    label: tr("calls.prejoin.microphone"),
                    entries: inputs,
                    current: input,
                    enabled: audio_on,
                },
                |view, choice, cx| view.pick_input(choice, cx),
                cx,
            ))
            .child(self.select(
                DeviceSelect {
                    id: "prejoin-speaker-select",
                    label: tr("calls.prejoin.speaker"),
                    entries: outputs,
                    current: output,
                    enabled: audio_on,
                },
                |view, choice, cx| view.pick_output(choice, cx),
                cx,
            ));
        let audio_row = h_flex()
            .debug_selector(|| "shell/islands/main/prejoin/audio".into())
            .flex_none()
            .flex_wrap()
            .gap(px(8.))
            .child(self.audio_choice(AudioChoice::Computer, cx))
            .child(self.audio_choice(AudioChoice::RoomAudio, cx))
            .child(self.audio_choice(AudioChoice::NoAudio, cx));
        let room_picker =
            (self.options.audio == AudioChoice::RoomAudio).then(|| self.room_picker(cx));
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
                    .w(px(CONTENT_WIDTH))
                    .max_w_full()
                    .max_h_full()
                    .min_h_0()
                    .gap(px(SECTION_GAP))
                    .child(
                        v_flex()
                            .flex_none()
                            .gap(px(2.))
                            .child(
                                h_flex()
                                    .w_full()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(theme::text_title())
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text_strong())
                                            .child(title),
                                    )
                                    .children(attendance),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(theme::text_label())
                                    .text_color(theme::text_muted())
                                    .child(tr("calls.prejoin.choose_av")),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("prejoin-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .gap(px(SECTION_GAP))
                            .child(self.preview_box(cx))
                            .child(self.controls(cx))
                            .child(devices)
                            .child(audio_row)
                            .children(room_picker),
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
