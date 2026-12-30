use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use app_ui_kit::spoken::{SpokenControl as _, read_text};
use calling::camera::{CAMERA_SETTLE, CAMERA_WATCH_PERIOD, CameraHotplug, list_cameras};
use calling::devices::{DeviceLists, list_devices, shared_factory};
use calling::green_screen::ScreenColor;
use calling::{CameraEffects, DeviceChoice, DeviceEntry, MicSettings, camera_entries};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ElementExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppState;
use crate::call::device_name::device_name;
use crate::call::second_ringer::{SecondRinger, ringer_from_entry};
use crate::call::{BackgroundPick, CameraPreview};
use crate::i18n::{tr, tr_with};
use crate::theme;
use crate::views::camera_menu::{CameraMenu, background_items, demo_devices};
use crate::views::settings_rows::{
    Choice, SELECT_WIDTH, caption, control_row, locked_toggle_row, menu_select, row, select,
    text_button, toggle_row,
};

const FPS_TICK: Duration = Duration::from_millis(500);
const PREVIEW_WIDTH: f32 = 288.;
const PREVIEW_HEIGHT: f32 = 162.;
const PREVIEW_RADIUS: f32 = 10.;
const SOFT_FOCUS_LEVELS: [(&str, &str, u8); 3] = [
    ("soft-focus-low", "settings.devices.soft_focus_low", 25),
    (
        "soft-focus-medium",
        "settings.devices.soft_focus_medium",
        50,
    ),
    ("soft-focus-high", "settings.devices.soft_focus_high", 75),
];
const DISABLED_OPACITY: f32 = 0.4;
const SWATCH: f32 = 28.;
pub const PREVIEW_TAG: &str = "settings/devices/preview";
pub const SWATCH_TAG: &str = "settings/devices/screen-color";

struct Effect {
    id: &'static str,
    title_key: &'static str,
    read: fn(&CameraEffects) -> bool,
    flip: fn(&mut CameraEffects),
}

const EFFECTS: [Effect; 4] = [
    Effect {
        id: "effect-mirror",
        title_key: "calls.chrome.mirror_video",
        read: |effects| effects.mirror,
        flip: |effects| effects.mirror = !effects.mirror,
    },
    Effect {
        id: "effect-framing",
        title_key: "settings.devices.auto_framing",
        read: |effects| effects.auto_framing,
        flip: |effects| effects.auto_framing = !effects.auto_framing,
    },
    Effect {
        id: "effect-brightness",
        title_key: "calls.chrome.adjust_brightness",
        read: |effects| effects.adjust_brightness,
        flip: |effects| effects.adjust_brightness = !effects.adjust_brightness,
    },
    Effect {
        id: "effect-soft-focus",
        title_key: "calls.chrome.soft_focus",
        read: |effects| effects.soft_focus,
        flip: |effects| effects.soft_focus = !effects.soft_focus,
    },
];

fn camera_in_call(state: &AppState) -> bool {
    state.call.is_some()
}

fn label_of(entries: &[DeviceEntry], choice: &DeviceChoice, fallback: &str) -> String {
    entries
        .iter()
        .find(|entry| &entry.choice == choice)
        .map_or_else(|| fallback.to_owned(), device_name)
}

pub struct DevicesView {
    app: Entity<AppState>,
    preview: CameraPreview,
    cameras: Vec<DeviceEntry>,
    audio_devices: DeviceLists,
    camera: DeviceChoice,
    preview_blocked: bool,
    /// The next click into the preview picks the colour of the green screen.
    picking: bool,
    /// The colour under the pointer meanwhile.
    hovered: Option<ScreenColor>,
    preview_area: Rc<Cell<Bounds<Pixels>>>,
    /// Counts device listings so only the newest one is applied.
    devices_load: u64,
    _app_subscription: Subscription,
    _release: Subscription,
}

impl DevicesView {
    pub fn new(app: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let app_subscription = cx.observe(&app, |view, _, cx| {
            view.sync_preview_block(cx);
            view.sync_background(cx);
        });
        let release = cx.on_release(|view, cx| view.preview.stop(cx));
        let (preview, mut updates) = CameraPreview::new();
        let state = app.read(cx);
        let demo = state.mode.demo;
        let camera = state.call_camera.clone();
        preview.set_effects(state.call_effects);
        let preview_blocked = camera_in_call(state);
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
                let ticked = this.update(cx, |view, cx| {
                    if !view.preview_blocked && view.preview.tick(Instant::now()) {
                        cx.notify();
                    }
                });
                if ticked.is_err() {
                    break;
                }
            }
        })
        .detach();
        let mut view = DevicesView {
            app,
            preview,
            cameras: camera_entries(&[]),
            audio_devices: if demo {
                demo_devices()
            } else {
                DeviceLists::default()
            },
            camera,
            preview_blocked,
            picking: false,
            hovered: None,
            preview_area: Rc::default(),
            devices_load: 0,
            _app_subscription: app_subscription,
            _release: release,
        };
        view.load_devices(demo, false, cx);
        view.watch_cameras(demo, cx);
        view.sync_background(cx);
        let app = view.app.clone();
        cx.defer(move |cx| app.update(cx, |state, cx| state.prepare_preview_backgrounds(cx)));
        view.start_preview(cx);
        view
    }

    fn take_frames(&mut self, cx: &mut Context<Self>) {
        self.preview.take_frames(cx);
        cx.notify();
    }

    /// After a camera was plugged in, `hotplug` also restarts a failed preview.
    fn load_devices(&mut self, demo: bool, hotplug: bool, cx: &mut Context<Self>) {
        self.devices_load += 1;
        let load = self.devices_load;
        cx.spawn(async move |this, cx| {
            let (cameras, audio_devices) = cx
                .background_executor()
                .spawn(async move {
                    let audio_devices = (!demo).then(|| list_devices(&shared_factory()));
                    (list_cameras(), audio_devices)
                })
                .await;
            this.update(cx, |view, cx| {
                // A slower, older listing must not overwrite a newer one.
                if load != view.devices_load {
                    return;
                }
                if let Some(camera) = view
                    .app
                    .update(cx, |state, _| state.adopt_camera_list(&cameras))
                {
                    view.camera = camera;
                }
                view.cameras = camera_entries(&cameras);
                if let Some(audio_devices) = audio_devices {
                    view.audio_devices = audio_devices;
                }
                if hotplug && view.preview.failure().is_some() {
                    view.preview.stop(cx);
                    view.start_preview(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Teams updates the camera list when one is plugged in, so reload it then.
    fn watch_cameras(&self, demo: bool, cx: &mut Context<Self>) {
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
                    let reload = this.update(cx, |view, cx| view.load_devices(demo, true, cx));
                    if reload.is_err() {
                        return;
                    }
                }
            }
        })
        .detach();
    }

    fn start_preview(&mut self, cx: &Context<Self>) {
        // Tests never open the real camera of the machine.
        let testing = cfg!(any(test, feature = "test-support"));
        if !self.preview_blocked && !testing {
            let quality = self.app.read(cx).call_video_quality;
            self.preview.start(&self.camera, quality);
        }
    }

    fn sync_preview_block(&mut self, cx: &mut Context<Self>) {
        let blocked = camera_in_call(self.app.read(cx));
        if blocked == self.preview_blocked {
            return;
        }
        self.preview_blocked = blocked;
        if blocked && self.picking {
            self.set_picking(false, cx);
        }
        if blocked {
            self.preview.stop(cx);
        } else {
            self.start_preview(cx);
        }
        cx.notify();
    }

    fn select_camera(&mut self, camera: DeviceChoice, cx: &mut Context<Self>) {
        self.camera = camera.clone();
        self.app
            .update(cx, |state, cx| state.select_call_camera(camera, cx));
        self.start_preview(cx);
        cx.notify();
    }

    /// The menu sets the app's background, as in a call; the preview follows it.
    fn sync_background(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let (library, chosen) = (&state.call_backgrounds, &state.call_background);
        let effects = state.call_effects;
        let keyed = effects.green_screen && effects.screen_color.is_some();
        // As in Teams the green screen shows with some picture when none is chosen.
        let pick = match (self.picking, keyed && !chosen.is_picture()) {
            (true, _) => BackgroundPick::None,
            (false, true) => library.ready_picture().unwrap_or_else(|| chosen.clone()),
            (false, false) => chosen.clone(),
        };
        if self.preview.sync_background(library, &pick) {
            cx.notify();
        }
    }

    fn set_mic(&mut self, settings: MicSettings, cx: &mut Context<Self>) {
        self.app
            .update(cx, |state, cx| state.set_call_mic(settings, cx));
        cx.notify();
    }

    fn set_effects(&mut self, effects: CameraEffects, cx: &mut Context<Self>) {
        self.preview.set_effects(effects);
        self.app
            .update(cx, |state, cx| state.set_call_effects(effects, cx));
        cx.notify();
    }

    fn set_picking(&mut self, picking: bool, cx: &mut Context<Self>) {
        self.picking = picking && !self.preview_blocked;
        self.hovered = None;
        self.preview.set_picking(self.picking);
        self.sync_background(cx);
        cx.notify();
    }

    fn set_green_screen(&mut self, on: bool, cx: &mut Context<Self>) {
        let effects = CameraEffects {
            green_screen: on,
            ..self.app.read(cx).call_effects
        };
        self.set_effects(effects, cx);
        self.set_picking(on && effects.screen_color.is_none(), cx);
    }

    fn color_under(&self, position: Point<Pixels>) -> Option<ScreenColor> {
        let area = self.preview_area.get();
        let inside = position - area.origin;
        self.preview.color_at(
            (inside.x / area.size.width, inside.y / area.size.height),
            area.size.width / area.size.height,
        )
    }

    fn pick_color(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(color) = self.color_under(position) else {
            return;
        };
        let effects = CameraEffects {
            screen_color: Some(color),
            ..self.app.read(cx).call_effects
        };
        self.set_effects(effects, cx);
        self.set_picking(false, cx);
    }

    fn green_screen_rows(&self, effects: CameraEffects, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let on = effects.green_screen;
        let toggle = toggle_row(
            "effect-green-screen",
            tr("settings.devices.green_screen"),
            tr("settings.devices.green_screen_detail"),
            theme::text_muted(),
            on,
        )
        .on_press(cx.listener(move |view, _, _, cx| view.set_green_screen(!on, cx)));
        let color = (self.hovered.or(effects.screen_color))
            .map(|color| rgb(u32::from_be_bytes([0, color.0[0], color.0[1], color.0[2]])));
        let picking = self.picking;
        let swatch = div()
            .id("screen-color")
            .debug_selector(|| SWATCH_TAG.into())
            .size(px(SWATCH))
            .rounded(px(6.))
            .bg(color.map_or(theme::surface_raised(), Into::into))
            .button_named(tr("settings.devices.pick_screen_color"))
            .aria_toggled(picking.into())
            .tooltip(|window, cx| {
                Tooltip::new(tr("settings.devices.pick_screen_color")).build(window, cx)
            })
            .map(|swatch| match self.preview_blocked {
                true => swatch.opacity(DISABLED_OPACITY).on_press_nothing(),
                false => swatch
                    .cursor_pointer()
                    .on_press(cx.listener(move |view, _, _, cx| view.set_picking(!picking, cx))),
            });
        let color_row = on.then(|| {
            control_row(tr("settings.devices.screen_color"), "", swatch).into_any_element()
        });
        [toggle.into_any_element()]
            .into_iter()
            .chain(color_row)
            .collect()
    }

    /// Said when it changes, except the frames per second, which change all the time.
    fn read_preview_status(&self) -> Stateful<Div> {
        let status = read_text("camera-preview-status", self.preview_status());
        match self.preview_fps() {
            Some(_) => status,
            None => status.aria_live_polite(),
        }
    }

    fn preview_fps(&self) -> Option<f32> {
        let is_shown = !self.preview_blocked
            && !self.picking
            && self.preview.failure().is_none()
            && !self.preview.background_failed();
        self.preview.fps().filter(|_| is_shown)
    }

    fn preview_status(&self) -> String {
        if self.preview_blocked {
            return tr("settings.devices.camera_in_use");
        }
        if self.picking && self.preview.failure().is_none() {
            return tr("settings.devices.pick_screen_color");
        }
        match self.preview.failure() {
            Some(reason) => tr_with(
                "calls.prejoin.camera_failed",
                &[(
                    "detail",
                    app_base::ui_locale::camera_failure(&reason).as_str(),
                )],
            ),
            None if self.preview.background_failed() => {
                tr(calling::notices::BACKGROUND_IMAGE_FAILED_NOTICE)
            }
            None => self
                .preview
                .fps()
                .map_or(tr("calls.prejoin.starting_camera"), |fps| {
                    format!("{fps:.0} fps")
                }),
        }
    }

    fn audio_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let view = cx.entity();
        let state = self.app.read(cx);
        let (input, output, mic) = (
            state.call_input.clone(),
            state.call_output.clone(),
            state.call_mic,
        );
        let device_choices = |entries: Vec<DeviceEntry>, current: &DeviceChoice, output: bool| {
            entries
                .into_iter()
                .map(|entry| {
                    let (app, choice) = (self.app.clone(), entry.choice.clone());
                    Choice::new(device_name(&entry), &entry.choice == current, move |cx| {
                        let choice = choice.clone();
                        app.update(cx, |state, cx| {
                            if output {
                                state.select_call_output(choice, cx)
                            } else {
                                state.select_call_input(choice, cx)
                            }
                        })
                    })
                })
                .collect::<Vec<_>>()
        };
        let (outputs, inputs) = (
            self.audio_devices.output_entries(),
            self.audio_devices.input_entries(),
        );
        let ringer_row = self.second_ringer_row(&outputs, cx);
        let speaker_label = label_of(&outputs, &output, &tr("calls.prejoin.default_device"));
        let microphone_label = label_of(&inputs, &input, &tr("calls.prejoin.default_device"));
        let music_view = view.clone();
        let call_app = self.app.clone();
        let mut rows = vec![
            control_row(
                tr("calls.prejoin.speaker"),
                "",
                select(
                    "settings-speaker",
                    speaker_label,
                    false,
                    device_choices(outputs, &output, true),
                ),
            )
            .into_any_element(),
            control_row(
                tr("calls.prejoin.microphone"),
                "",
                select(
                    "settings-microphone",
                    microphone_label,
                    false,
                    device_choices(inputs, &input, false),
                ),
            )
            .into_any_element(),
            ringer_row.into_any_element(),
            self.auto_gain_row(mic, cx).into_any_element(),
            self.noise_suppression_row(mic, cx).into_any_element(),
            self.incoming_noise_row(cx).into_any_element(),
            toggle_row(
                "music-mode-row",
                tr("calls.chrome.music_mode"),
                tr("settings.devices.music_mode_detail"),
                theme::text_muted(),
                mic.music_mode,
            )
            .on_press(move |_, _, cx| {
                music_view.update(cx, |view, cx| {
                    view.set_mic(
                        MicSettings {
                            music_mode: !mic.music_mode,
                            ..mic
                        },
                        cx,
                    )
                })
            })
            .into_any_element(),
            control_row(
                tr("status_menu.test_call"),
                tr("settings.devices.test_call_detail"),
                text_button("settings-test-call", tr("status_menu.test_call")).on_press(
                    move |_, _, cx| call_app.update(cx, |state, cx| state.start_test_call(cx)),
                ),
            )
            .into_any_element(),
        ];
        if cfg!(windows) {
            let before_test_call = rows.len() - 1;
            rows.insert(
                before_test_call,
                self.headset_buttons_row(cx).into_any_element(),
            );
        }
        rows
    }

    fn headset_buttons_row(&self, cx: &App) -> Stateful<Div> {
        let app = self.app.clone();
        let on = app.read(cx).headset_buttons;
        toggle_row(
            "settings-headset-buttons",
            tr("settings.devices.headset_buttons"),
            tr("settings.devices.headset_buttons_detail"),
            theme::text_muted(),
            on,
        )
        .on_press(move |_, _, cx| app.update(cx, |state, cx| state.set_headset_buttons(!on, cx)))
    }

    fn incoming_noise_row(&self, cx: &App) -> Stateful<Div> {
        let app = self.app.clone();
        let on = app.read(cx).incoming_noise;
        toggle_row(
            "settings-incoming-noise",
            tr("settings.devices.incoming_noise"),
            tr("settings.devices.incoming_noise_detail"),
            theme::text_muted(),
            on,
        )
        .on_press(move |_, _, cx| app.update(cx, |state, cx| state.set_incoming_noise(!on, cx)))
    }

    fn second_ringer_row(&self, outputs: &[DeviceEntry], cx: &App) -> Stateful<Div> {
        let chosen = self.app.read(cx).second_ringer.clone();
        let options = ringer_options(outputs, chosen);
        let current = options
            .iter()
            .find(|option| option.chosen)
            .map(|option| option.label.clone())
            .unwrap_or_default();
        let choices = options
            .into_iter()
            .map(|option| {
                let app = self.app.clone();
                Choice::new(option.label, option.chosen, move |cx| {
                    app.update(cx, |state, cx| {
                        state.select_second_ringer(option.ringer.clone(), cx)
                    })
                })
            })
            .collect();
        control_row(
            tr("settings.devices.second_ringer"),
            tr("settings.devices.second_ringer_detail"),
            select("settings-second-ringer", current, false, choices),
        )
    }

    fn auto_gain_row(&self, mic: MicSettings, cx: &mut Context<Self>) -> Stateful<Div> {
        self.mic_switch_row(
            (
                "settings-auto-gain",
                tr("settings.devices.auto_gain"),
                String::new(),
            ),
            mic,
            mic.auto_gain,
            |mic| MicSettings {
                auto_gain: !mic.auto_gain,
                ..mic
            },
            cx,
        )
    }

    fn noise_suppression_row(&self, mic: MicSettings, cx: &mut Context<Self>) -> Stateful<Div> {
        self.mic_switch_row(
            (
                "settings-noise-suppression",
                tr("settings.devices.noise_suppression"),
                tr("settings.devices.noise_suppression_detail"),
            ),
            mic,
            mic.noise_suppression,
            |mic| MicSettings {
                noise_suppression: !mic.noise_suppression,
                ..mic
            },
            cx,
        )
    }

    /// A mic processing switch; music mode turns processing off, so the row is locked then.
    fn mic_switch_row(
        &self,
        (id, title, detail): (&'static str, String, String),
        mic: MicSettings,
        on: bool,
        flip: fn(MicSettings) -> MicSettings,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        if mic.music_mode {
            return locked_toggle_row(
                id,
                title,
                tr("settings.devices.off_in_music_mode"),
                theme::text_muted(),
                false,
            )
            .opacity(DISABLED_OPACITY);
        }
        let view = cx.entity();
        toggle_row(id, title, detail, theme::text_muted(), on)
            .on_press(move |_, _, cx| view.update(cx, |view, cx| view.set_mic(flip(mic), cx)))
    }

    fn camera_block(&self, cx: &mut Context<Self>) -> Div {
        let view = cx.entity();
        let camera_label = label_of(
            &self.cameras,
            &self.camera,
            &tr("calls.prejoin.default_camera"),
        );
        let camera_choices = self
            .cameras
            .iter()
            .map(|entry| {
                let (view, choice) = (view.clone(), entry.choice.clone());
                Choice::new(device_name(entry), entry.choice == self.camera, move |cx| {
                    view.update(cx, |view, cx| view.select_camera(choice.clone(), cx))
                })
            })
            .collect();
        let state = self.app.read(cx);
        // The app's choice, not the one the preview shows: a picture still downloading is chosen.
        let mut background_menu = CameraMenu::of(state);
        background_menu.links_green_screen = false;
        let background_label = background_menu.label();
        let background_app = self.app.clone();
        let image = self.preview.image(Instant::now());
        v_flex()
            .w_full()
            .child(
                row()
                    .items_start()
                    .flex_wrap()
                    .child(
                        div()
                            .id("camera-preview")
                            .debug_selector(|| PREVIEW_TAG.into())
                            .on_prepaint({
                                let area = self.preview_area.clone();
                                move |bounds, _, _| area.set(bounds)
                            })
                            .when(self.picking, |preview| {
                                preview
                                    .cursor(CursorStyle::Crosshair)
                                    .on_mouse_move(cx.listener(
                                        |view, event: &MouseMoveEvent, _, cx| {
                                            view.hovered = view.color_under(event.position);
                                            cx.notify();
                                        },
                                    ))
                                    .on_hover(cx.listener(|view, inside: &bool, _, cx| {
                                        if !inside {
                                            view.hovered = None;
                                            cx.notify();
                                        }
                                    }))
                                    .on_click(cx.listener(|view, event: &ClickEvent, _, cx| {
                                        view.pick_color(event.position(), cx)
                                    }))
                            })
                            .w(px(PREVIEW_WIDTH))
                            .h(px(PREVIEW_HEIGHT))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .overflow_hidden()
                            .rounded(px(PREVIEW_RADIUS))
                            .bg(theme::surface())
                            .children(image.map(|image| {
                                img(ImageSource::Render(image))
                                    .size_full()
                                    .object_fit(ObjectFit::Cover)
                                    .rounded(px(PREVIEW_RADIUS))
                            })),
                    )
                    .child(
                        v_flex()
                            .gap(px(12.))
                            .child(labelled(
                                tr("calls.prejoin.camera"),
                                select("camera-select", camera_label, false, camera_choices),
                            ))
                            .child(labelled(
                                tr("calls.prejoin.background"),
                                menu_select(
                                    "background-select",
                                    background_label,
                                    SELECT_WIDTH,
                                    false,
                                    move |menu| {
                                        background_items(menu, &background_app, &background_menu)
                                    },
                                ),
                            )),
                    ),
            )
            .child(
                div()
                    .px(px(crate::views::settings_rows::ROW_INSET))
                    .text_size(theme::text_small())
                    .text_color(theme::text_muted())
                    .child(self.read_preview_status()),
            )
    }

    fn effect_rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let effects = self.app.read(cx).call_effects;
        let mut rows: Vec<AnyElement> = EFFECTS
            .iter()
            .map(|effect| {
                let view = cx.entity();
                let flip = effect.flip;
                toggle_row(
                    effect.id,
                    tr(effect.title_key),
                    "",
                    theme::text_muted(),
                    (effect.read)(&effects),
                )
                .on_press(move |_, _, cx| {
                    view.update(cx, |view, cx| {
                        let mut changed = view.app.read(cx).call_effects;
                        flip(&mut changed);
                        view.set_effects(changed, cx)
                    })
                })
                .into_any_element()
            })
            .collect();
        if effects.soft_focus {
            rows.push(self.strength_row(effects, cx).into_any_element());
        }
        rows.extend(self.green_screen_rows(effects, cx));
        rows
    }

    fn strength_row(&self, effects: CameraEffects, cx: &mut Context<Self>) -> Stateful<Div> {
        let levels = SOFT_FOCUS_LEVELS.map(|(id, label_key, level)| {
            let view = cx.entity();
            text_button(id, tr(label_key))
                .aria_toggled((effects.soft_focus_strength == level).into())
                .when(effects.soft_focus_strength == level, |button| {
                    button.bg(theme::accent()).text_color(theme::on_accent())
                })
                .on_press(move |_, _, cx| {
                    view.update(cx, |view, cx| {
                        let changed = CameraEffects {
                            soft_focus_strength: level,
                            ..view.app.read(cx).call_effects
                        };
                        view.set_effects(changed, cx)
                    })
                })
        });
        control_row(
            tr("settings.devices.soft_focus_strength"),
            "",
            h_flex().gap(px(8.)).children(levels),
        )
    }
}

#[derive(Debug, PartialEq)]
struct RingerOption {
    label: String,
    ringer: Option<SecondRinger>,
    chosen: bool,
}

/// None, the connected devices, and the chosen one also while it is not connected.
fn ringer_options(outputs: &[DeviceEntry], chosen: Option<SecondRinger>) -> Vec<RingerOption> {
    let connected: Vec<_> = outputs.iter().filter_map(ringer_from_entry).collect();
    let found = chosen
        .as_ref()
        .and_then(|chosen| chosen.find_in(connected.clone(), Clone::clone));
    let mut options = vec![RingerOption {
        label: tr("settings.devices.no_second_ringer"),
        ringer: None,
        chosen: chosen.is_none(),
    }];
    options.extend(connected.into_iter().map(|ringer| RingerOption {
        label: ringer.name.clone(),
        chosen: Some(&ringer) == found.as_ref(),
        ringer: Some(ringer),
    }));
    if let Some(missing) = chosen.filter(|_| found.is_none()) {
        // No device at all means that the list is still loading.
        let label = if options.len() == 1 {
            missing.name.clone()
        } else {
            tr_with(
                "settings.devices.second_ringer_missing",
                &[("device", &missing.name)],
            )
        };
        options.push(RingerOption {
            label,
            ringer: Some(missing),
            chosen: true,
        });
    }
    options
}

fn labelled(name: String, control: impl IntoElement) -> Stateful<Div> {
    let label = div()
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(name.clone());
    v_flex()
        .id(SharedString::from(name.clone()))
        .group_named(name)
        .gap(px(12.))
        .child(label)
        .child(control)
}

impl Render for DevicesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let report_on = self.app.read(cx).call_report_enabled;
        let report_app = self.app.clone();
        v_flex()
            .w_full()
            .child(caption(tr("settings.caption.audio_devices")))
            .children(self.audio_rows(cx))
            .child(caption(tr("settings.caption.camera")))
            .child(self.camera_block(cx))
            .children(self.effect_rows(cx))
            .child(caption(tr("settings.caption.diagnostics")))
            .child(
                toggle_row(
                    "call-report-row",
                    tr("settings.devices.report"),
                    tr("settings.devices.report_detail"),
                    theme::text_muted(),
                    report_on,
                )
                .on_press(move |_, _, cx| {
                    report_app.update(cx, |state, cx| {
                        state.set_call_report_enabled(!report_on, cx)
                    })
                }),
            )
    }
}

#[cfg(test)]
mod tests {
    use calling::{DeviceChoice, DeviceEntry};

    use super::ringer_options;
    use crate::call::second_ringer::ringer_from_entry;

    fn entry(choice: DeviceChoice, label: &str) -> DeviceEntry {
        DeviceEntry {
            choice,
            label: label.into(),
        }
    }

    fn device(id: &str, label: &str) -> DeviceEntry {
        entry(DeviceChoice::Device(id.into()), label)
    }

    /// The labels in the menu, with a star before the chosen one.
    fn menu(outputs: &[DeviceEntry], chosen: Option<&DeviceEntry>) -> Vec<String> {
        ringer_options(outputs, chosen.and_then(ringer_from_entry))
            .into_iter()
            .map(|option| format!("{}{}", if option.chosen { "*" } else { "" }, option.label))
            .collect()
    }

    #[test]
    fn exactly_one_second_ringer_is_chosen_and_a_missing_one_says_so() {
        let default = entry(DeviceChoice::SystemDefault, "Default device");
        let left = device("left", "Monitor");
        let right = device("right", "Monitor");
        let outputs = [default.clone(), left.clone(), right.clone()];
        assert_eq!(menu(&outputs, None), ["*None", "Monitor", "Monitor"]);
        assert_eq!(menu(&outputs, Some(&left)), ["None", "*Monitor", "Monitor"]);
        assert_eq!(
            menu(&outputs, Some(&right)),
            ["None", "Monitor", "*Monitor"]
        );
        let with_a_new_id = device("old id", "Monitor");
        assert_eq!(
            menu(&outputs, Some(&with_a_new_id)),
            ["None", "*Monitor", "Monitor"]
        );
        let speakers = device("speakers", "Speakers");
        assert_eq!(
            menu(&[default.clone(), speakers], Some(&left)),
            ["None", "Speakers", "*Monitor (not connected)"]
        );
        assert_eq!(menu(&[default], Some(&left)), ["None", "*Monitor"]);
    }
}
