use chrono::{DateTime, Local, NaiveDate, Timelike, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::date_picker::{DatePicker, DatePickerEvent, DatePickerState};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::radio::{Radio, RadioGroup};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::time_field::{HourCycle, TimeField, TimeFieldEvent, TimeFieldState};
use gpui_kit::component::{WindowExt as _, h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use graph::{ExternalAudience, MailboxDateTime};

use super::widgets::icon;

use crate::app_state::AppState;
use crate::i18n::tr;
use crate::out_of_office::{
    LoadedOutOfOffice, OutOfOfficeSettings, SaveOutOfOfficeError, build_schedule_window,
    validate_out_of_office,
};
use crate::theme;

const DIALOG_WIDTH: f32 = 520.;
const SECTION_GAP: f32 = 12.;
const FIELD_MIN_ROWS: usize = 3;
const FIELD_MAX_ROWS: usize = 5;
const DATE_FORMAT: &str = "%a, %b %-d, %Y";
const DATE_FIELD_WIDTH: f32 = 176.;
const TIME_FIELD_WIDTH: f32 = 96.;
const LABEL_SIZE: f32 = 12.;
const TEXT_RADIUS: f32 = 6.;

struct OutOfOfficeForm {
    app: Entity<AppState>,
    enabled: bool,
    internal_input: Entity<TextareaState>,
    send_outside_org: bool,
    external_audience: ExternalAudience,
    external_input: Entity<TextareaState>,
    scheduled: bool,
    start_date: Entity<DatePickerState>,
    start_time: Entity<TimeFieldState>,
    end_date: Entity<DatePickerState>,
    end_time: Entity<TimeFieldState>,
    loaded_start: DateTime<Utc>,
    loaded_end: DateTime<Utc>,
    raw_start: Option<MailboxDateTime>,
    raw_end: Option<MailboxDateTime>,
    start_unresolved: bool,
    end_unresolved: bool,
    loaded_scheduled_from_server: bool,
    raw_internal_html: Option<String>,
    raw_external_html: Option<String>,
    expected_snapshot: Option<graph::AutomaticRepliesSetting>,
    loading: bool,
    load_failed: bool,
    dirty: bool,
    saving: bool,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

fn schedule_unchanged(
    date_picker: &Entity<DatePickerState>,
    time_field: &Entity<TimeFieldState>,
    original: DateTime<Utc>,
    cx: &App,
) -> Option<DateTime<Utc>> {
    let original_local = original.with_timezone(&Local);
    let date: NaiveDate = date_picker.read(cx).date().start()?;
    let time = time_field.read(cx).time();
    (date == original_local.date_naive()
        && time.hour() == original_local.hour()
        && time.minute() == original_local.minute())
    .then_some(original)
}

impl OutOfOfficeForm {
    fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (initial, initial_snapshot) = {
            let state = app.read(cx);
            (
                state
                    .out_of_office
                    .clone()
                    .unwrap_or_else(|| OutOfOfficeSettings::default_at(Utc::now())),
                state.out_of_office_snapshot.clone(),
            )
        };
        let internal_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(FIELD_MIN_ROWS, FIELD_MAX_ROWS)
                .placeholder(tr("out_of_office.message_placeholder"))
                .default_value(initial.internal_message.clone())
        });
        let external_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(FIELD_MIN_ROWS, FIELD_MAX_ROWS)
                .placeholder(tr("out_of_office.external_placeholder"))
                .default_value(initial.external_message.clone())
        });
        let start_local = initial.start.with_timezone(&Local);
        let end_local = initial.end.with_timezone(&Local);
        let start_date = cx.new(|cx| {
            let mut picker = DatePickerState::new(window, cx).date_format(DATE_FORMAT);
            picker.set_date(start_local.date_naive(), window, cx);
            picker
        });
        let hour_cycle = if app_base::format::clock_format().contains("%p")
            || app_base::format::clock_format().contains("%P")
        {
            HourCycle::H12
        } else {
            HourCycle::H23
        };
        let start_time = cx.new(|cx| {
            let mut field = TimeFieldState::new(window, cx);
            field.set_hour_cycle(hour_cycle, window, cx);
            field.set_time(start_local.time(), window, cx);
            field
        });
        let end_date = cx.new(|cx| {
            let mut picker = DatePickerState::new(window, cx).date_format(DATE_FORMAT);
            picker.set_date(end_local.date_naive(), window, cx);
            picker
        });
        let end_time = cx.new(|cx| {
            let mut field = TimeFieldState::new(window, cx);
            field.set_hour_cycle(hour_cycle, window, cx);
            field.set_time(end_local.time(), window, cx);
            field
        });
        let subscriptions = vec![
            cx.subscribe_in(
                &internal_input,
                window,
                |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.dirty = true;
                        this.error = None;
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &external_input,
                window,
                |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.dirty = true;
                        this.error = None;
                        cx.notify();
                    }
                },
            ),
            cx.subscribe_in(
                &start_date,
                window,
                |this, _, _: &DatePickerEvent, _, cx| {
                    this.dirty = true;
                    this.error = None;
                    cx.notify();
                },
            ),
            cx.subscribe_in(&end_date, window, |this, _, _: &DatePickerEvent, _, cx| {
                this.dirty = true;
                this.error = None;
                cx.notify();
            }),
            cx.subscribe_in(&start_time, window, |this, _, _: &TimeFieldEvent, _, cx| {
                this.dirty = true;
                this.error = None;
                cx.notify();
            }),
            cx.subscribe_in(&end_time, window, |this, _, _: &TimeFieldEvent, _, cx| {
                this.dirty = true;
                this.error = None;
                cx.notify();
            }),
            cx.observe(&app, |_, _, cx| cx.notify()),
        ];
        let loaded_scheduled_from_server = initial.scheduled && initial_snapshot.is_some();
        let mut form = Self {
            app,
            enabled: initial.enabled,
            internal_input,
            send_outside_org: initial.send_outside_org,
            external_audience: initial.external_audience,
            external_input,
            scheduled: initial.scheduled,
            start_date,
            start_time,
            end_date,
            end_time,
            loaded_start: initial.start,
            loaded_end: initial.end,
            raw_start: initial.raw_start,
            raw_end: initial.raw_end,
            start_unresolved: initial.start_unresolved,
            end_unresolved: initial.end_unresolved,
            loaded_scheduled_from_server,
            raw_internal_html: initial.raw_internal_html,
            raw_external_html: initial.raw_external_html,
            expected_snapshot: initial_snapshot,
            loading: false,
            load_failed: false,
            dirty: false,
            saving: false,
            error: None,
            _subscriptions: subscriptions,
        };
        form.refresh_from_account(window, cx);
        form
    }

    fn refresh_from_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.app.read(cx).mode.demo {
            return;
        }
        self.loading = true;
        self.load_failed = false;
        let refresh = self
            .app
            .update(cx, |state, cx| state.refresh_out_of_office(cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = refresh.await;
            this.update_in(cx, |form, window, cx| {
                form.loading = false;
                match result {
                    Ok(Ok(loaded)) => {
                        form.load_failed = false;
                        if !form.dirty {
                            form.apply_loaded(&loaded, window, cx);
                            if form.enabled {
                                form.internal_input
                                    .update(cx, |input, cx| input.focus(window, cx));
                            }
                        }
                    }
                    Ok(Err(message)) => {
                        form.load_failed = true;
                        form.error = Some(message);
                    }
                    Err(_) => {
                        form.load_failed = true;
                        form.error = Some(tr("out_of_office.load_failed"));
                    }
                }
                window.refresh();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn apply_loaded(
        &mut self,
        loaded: &LoadedOutOfOffice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = &loaded.settings;
        self.enabled = settings.enabled;
        self.send_outside_org = settings.send_outside_org;
        self.external_audience = settings.external_audience;
        self.scheduled = settings.scheduled;
        self.raw_internal_html = settings.raw_internal_html.clone();
        self.raw_external_html = settings.raw_external_html.clone();
        self.raw_start = settings.raw_start.clone();
        self.raw_end = settings.raw_end.clone();
        self.start_unresolved = settings.start_unresolved;
        self.end_unresolved = settings.end_unresolved;
        self.loaded_scheduled_from_server = settings.scheduled && loaded.snapshot.is_some();
        self.expected_snapshot = loaded.snapshot.clone();
        self.internal_input.update(cx, |input, cx| {
            input.set_value(settings.internal_message.clone(), window, cx)
        });
        self.external_input.update(cx, |input, cx| {
            input.set_value(settings.external_message.clone(), window, cx)
        });
        self.set_window_fields(settings.start, settings.end, window, cx);
    }

    fn set_window_fields(
        &mut self,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.loaded_start = start;
        self.loaded_end = end;
        let start_local = start.with_timezone(&Local);
        let end_local = end.with_timezone(&Local);
        self.start_date.update(cx, |picker, cx| {
            picker.set_date(start_local.date_naive(), window, cx)
        });
        self.start_time.update(cx, |field, cx| {
            field.set_time(start_local.time(), window, cx)
        });
        self.end_date.update(cx, |picker, cx| {
            picker.set_date(end_local.date_naive(), window, cx)
        });
        self.end_time
            .update(cx, |field, cx| field.set_time(end_local.time(), window, cx));
    }

    /// Teams keeps Save off until there is a reply to send. Turning replies off needs none.
    fn lacks_message(&self, cx: &App) -> bool {
        self.enabled && self.internal_input.read(cx).value().trim().is_empty()
    }

    fn collect_settings(&self, cx: &App) -> Result<OutOfOfficeSettings, String> {
        let schedule_unresolved = self.start_unresolved || self.end_unresolved;
        let ((start, end), raw_start, raw_end, start_unresolved, end_unresolved) = if self.enabled
            && self.scheduled
        {
            if schedule_unresolved {
                if self.raw_start.is_none() || self.raw_end.is_none() {
                    return Err(tr("out_of_office.err_time"));
                }
                (
                    (self.loaded_start, self.loaded_end),
                    self.raw_start.clone(),
                    self.raw_end.clone(),
                    self.start_unresolved,
                    self.end_unresolved,
                )
            } else {
                let preserved_start =
                    schedule_unchanged(&self.start_date, &self.start_time, self.loaded_start, cx);
                let preserved_end =
                    schedule_unchanged(&self.end_date, &self.end_time, self.loaded_end, cx);
                if self.loaded_scheduled_from_server
                    && ((preserved_start.is_some() && self.raw_start.is_none())
                        || (preserved_end.is_some() && self.raw_end.is_none()))
                {
                    return Err(tr("out_of_office.err_time"));
                }
                let raw_start = preserved_start.and_then(|_| self.raw_start.clone());
                let raw_end = preserved_end.and_then(|_| self.raw_end.clone());
                let (window_start, window_end) = match (preserved_start, preserved_end) {
                    (Some(start), Some(end)) if end > start => (start, end),
                    (preserved_start, preserved_end) => {
                        let (built_start, built_end) = build_schedule_window(
                            self.start_date.read(cx).date().start(),
                            self.start_time.read(cx).time(),
                            self.end_date.read(cx).date().start(),
                            self.end_time.read(cx).time(),
                            &Local,
                        )?;
                        let start = preserved_start.unwrap_or(built_start);
                        let end = preserved_end.unwrap_or(built_end);
                        if end <= start {
                            return Err(tr("out_of_office.err_order"));
                        }
                        (start, end)
                    }
                };
                ((window_start, window_end), raw_start, raw_end, false, false)
            }
        } else {
            (
                (self.loaded_start, self.loaded_end),
                None,
                None,
                false,
                false,
            )
        };
        let settings = OutOfOfficeSettings {
            enabled: self.enabled,
            internal_message: self.internal_input.read(cx).value().to_string(),
            raw_internal_html: self.raw_internal_html.clone(),
            send_outside_org: self.send_outside_org,
            external_audience: self.external_audience,
            external_message: self.external_input.read(cx).value().to_string(),
            raw_external_html: self.raw_external_html.clone(),
            scheduled: self.scheduled,
            start,
            end,
            raw_start,
            raw_end,
            start_unresolved,
            end_unresolved,
        };
        validate_out_of_office(&settings)?;
        Ok(settings)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (mode_demo, app_saving) = {
            let state = self.app.read(cx);
            (state.mode.demo, state.out_of_office_saving)
        };
        if self.loading || self.load_failed || self.saving || app_saving {
            return;
        }
        if !mode_demo && self.expected_snapshot.is_none() {
            self.error = Some(tr("out_of_office.load_failed"));
            cx.notify();
            return;
        }
        let settings = match self.collect_settings(cx) {
            Ok(settings) => settings,
            Err(message) => {
                self.error = Some(message);
                cx.notify();
                return;
            }
        };
        self.error = None;
        self.saving = true;
        window.refresh();
        let expected = self.expected_snapshot.clone();
        let saved = self.app.update(cx, |state, cx| {
            state.save_out_of_office_checked(settings, expected, cx)
        });
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = saved.await.unwrap_or_else(|_| {
                Err(SaveOutOfOfficeError::Failed(tr(
                    "out_of_office.save_failed",
                )))
            });
            this.update_in(cx, |form, window, cx| match outcome {
                Ok(()) => window.close_dialog(cx),
                Err(SaveOutOfOfficeError::Conflict(latest)) => {
                    form.saving = false;
                    form.apply_loaded(&latest, window, cx);
                    form.dirty = false;
                    form.error = Some(tr("out_of_office.conflict"));
                    window.refresh();
                    cx.notify();
                }
                Err(SaveOutOfOfficeError::Failed(message)) => {
                    form.saving = false;
                    form.error = Some(message);
                    window.refresh();
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn message_box(input: &Entity<TextareaState>, disabled: bool) -> Div {
        div()
            .w_full()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(TEXT_RADIUS))
            .bg(theme::popup_hover())
            .child(
                Textarea::new(input)
                    .disabled(disabled)
                    .appearance(false)
                    .bordered(false),
            )
    }

    fn schedule_row(
        label: String,
        date: &Entity<DatePickerState>,
        time: &Entity<TimeFieldState>,
        disabled: bool,
    ) -> Div {
        h_flex()
            .w_full()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .w(px(56.))
                    .text_size(px(LABEL_SIZE))
                    .text_color(theme::text_muted())
                    .child(label),
            )
            .child(
                div()
                    .w(px(DATE_FIELD_WIDTH))
                    .child(DatePicker::new(date).disabled(disabled).cleanable(false)),
            )
            .child(
                div()
                    .w(px(TIME_FIELD_WIDTH))
                    .child(TimeField::new(time).disabled(disabled)),
            )
    }
}

impl Render for OutOfOfficeForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.app.read(cx);
        let missing_snapshot = !state.mode.demo && self.expected_snapshot.is_none();
        let schedule_unresolved = self.start_unresolved || self.end_unresolved;
        let busy = self.loading
            || self.load_failed
            || self.saving
            || missing_snapshot
            || state.out_of_office_saving;
        let fields_disabled = busy || !self.enabled;
        let schedule_disabled = fields_disabled || schedule_unresolved;
        let selected_audience = match self.external_audience {
            ExternalAudience::All => 1,
            ExternalAudience::ContactsOnly | ExternalAudience::None => 0,
        };
        v_flex()
            .debug_selector(|| "out-of-office-form".into())
            .w_full()
            .gap(px(SECTION_GAP))
            .when(self.loading, |form| {
                form.child(
                    div()
                        .text_size(px(LABEL_SIZE))
                        .text_color(theme::text_muted())
                        .child(tr("out_of_office.loading")),
                )
            })
            .child(
                v_flex()
                    .w_full()
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(SECTION_GAP))
                            .child(
                                div()
                                    .text_size(theme::text_label())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(tr("out_of_office.turn_on")),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "out-of-office-toggle".into())
                                    .child(
                                        Switch::new("out-of-office-toggle")
                                            .accessibility_label(tr("out_of_office.turn_on"))
                                            .disabled(busy)
                                            .checked(self.enabled)
                                            .on_click(cx.listener(
                                                |this, checked: &bool, window, cx| {
                                                    this.dirty = true;
                                                    this.error = None;
                                                    this.enabled = *checked;
                                                    if *checked {
                                                        this.internal_input
                                                            .update(cx, |input, cx| {
                                                                input.focus(window, cx)
                                                            });
                                                    }
                                                    cx.notify();
                                                },
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .debug_selector(|| "out-of-office-intro".into())
                            .text_size(px(LABEL_SIZE))
                            .line_height(relative(1.35))
                            .text_color(theme::text_muted())
                            .child(tr("out_of_office.intro")),
                    ),
            )
            .map(|form| {
                let info_tooltip = tr("out_of_office.message_info");
                form.child(
                    v_flex()
                        .w_full()
                        .gap(px(6.))
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .debug_selector(|| "out-of-office-message-label".into())
                                        .text_size(px(LABEL_SIZE))
                                        .text_color(if fields_disabled {
                                            theme::text_muted()
                                        } else {
                                            theme::text()
                                        })
                                        .child(tr("out_of_office.message_label")),
                                )
                                .child(
                                    div()
                                        .id("out-of-office-message-info")
                                        .flex()
                                        .items_center()
                                        .text_color(theme::text_muted())
                                        .tooltip(move |window, cx| {
                                            Tooltip::new(info_tooltip.clone()).build(window, cx)
                                        })
                                        .child(icon(IconName::Info, 14., theme::text_muted())),
                                ),
                        )
                        .child(Self::message_box(&self.internal_input, fields_disabled)),
                )
                .child(
                    div()
                        .debug_selector(|| "out-of-office-outside-org".into())
                        .child(
                            Checkbox::new("out-of-office-outside-org")
                                .label(tr("out_of_office.outside_org"))
                                .disabled(fields_disabled)
                                .checked(self.send_outside_org)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.dirty = true;
                                    this.error = None;
                                    this.send_outside_org = *checked;
                                    cx.notify();
                                })),
                        ),
                )
                .when(self.send_outside_org, |form| {
                    form.child(
                        v_flex()
                            .pl(px(24.))
                            .gap(px(8.))
                            .child(
                                RadioGroup::vertical("out-of-office-external-audience")
                                    .disabled(fields_disabled)
                                    .selected_index(Some(selected_audience))
                                    .child(
                                        Radio::new("out-of-office-contacts-only")
                                            .label(tr("out_of_office.contacts_only")),
                                    )
                                    .child(
                                        Radio::new("out-of-office-all-outside")
                                            .debug_selector(|| "out-of-office-all-outside".into())
                                            .label(tr("out_of_office.all_outside")),
                                    )
                                    .on_change(cx.listener(|this, index: &usize, _, cx| {
                                        this.dirty = true;
                                        this.error = None;
                                        this.external_audience = if *index == 1 {
                                            ExternalAudience::All
                                        } else {
                                            ExternalAudience::ContactsOnly
                                        };
                                        cx.notify();
                                    })),
                            )
                            .child(Self::message_box(&self.external_input, fields_disabled)),
                    )
                })
                .child(
                    div()
                        .debug_selector(|| "out-of-office-scheduled".into())
                        .child(
                            Checkbox::new("out-of-office-scheduled")
                                .label(tr("out_of_office.time_period"))
                                .disabled(fields_disabled)
                                .checked(self.scheduled)
                                .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                    this.dirty = true;
                                    this.error = None;
                                    this.scheduled = *checked;
                                    cx.notify();
                                })),
                        ),
                )
                .when(self.scheduled, |form| {
                    form.child(
                        v_flex()
                            .pl(px(24.))
                            .gap(px(8.))
                            .when(schedule_unresolved, |rows| {
                                rows.child(
                                    div()
                                        .text_size(px(LABEL_SIZE))
                                        .text_color(theme::red_soft())
                                        .child(tr("out_of_office.err_time")),
                                )
                            })
                            .child(Self::schedule_row(
                                tr("out_of_office.start"),
                                &self.start_date,
                                &self.start_time,
                                schedule_disabled,
                            ))
                            .child(Self::schedule_row(
                                tr("out_of_office.end"),
                                &self.end_date,
                                &self.end_time,
                                schedule_disabled,
                            )),
                    )
                })
            })
            .when_some(self.error.clone(), |form, error| {
                form.child(
                    div()
                        .debug_selector(|| "out-of-office-error".into())
                        .text_size(px(LABEL_SIZE))
                        .text_color(theme::red_soft())
                        .child(error),
                )
            })
    }
}

pub fn open_out_of_office_dialog(app: Entity<AppState>, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| OutOfOfficeForm::new(app, window, cx));
    let (should_focus_internal, focus_input) = {
        let state = form.read(cx);
        (
            state.enabled && !state.loading,
            state.internal_input.clone(),
        )
    };
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let submit_form = form.clone();
        let confirm_form = form.clone();
        let state = form.read(cx);
        let app_state = state.app.read(cx);
        let saving = state.saving || app_state.out_of_office_saving;
        let missing_snapshot = !app_state.mode.demo && state.expected_snapshot.is_none();
        let blocked = state.loading
            || state.load_failed
            || missing_snapshot
            || saving
            || state.lacks_message(cx);
        let footer = DialogFooter::new()
            .child(
                div()
                    .debug_selector(|| "out-of-office-cancel".into())
                    .child(
                        Button::new("out-of-office-cancel")
                            .disabled(saving)
                            .label(tr("common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
            .child(
                div().debug_selector(|| "out-of-office-save".into()).child(
                    Button::new("out-of-office-save")
                        .primary()
                        .disabled(blocked)
                        .label(if saving {
                            tr("out_of_office.saving")
                        } else {
                            tr("common.save")
                        })
                        .on_click(move |_, window, cx| {
                            submit_form.update(cx, |form, cx| form.submit(window, cx));
                        }),
                ),
            );
        dialog
            .title(tr("out_of_office.title"))
            .w(px(DIALOG_WIDTH))
            .close_button(!saving)
            .overlay_closable(!saving)
            .keyboard(!saving)
            .on_ok(move |_, window, cx| {
                confirm_form.update(cx, |form, cx| form.submit(window, cx));
                false
            })
            .child(form.clone())
            .footer(footer)
    });
    if should_focus_internal {
        window.defer(cx, move |window, cx| {
            focus_input.update(cx, |input, cx| input.focus(window, cx));
        });
    }
}
