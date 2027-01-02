use std::rc::Rc;

use app_ui_kit::form_field::{labeled, labeled_group, under_label};
use app_ui_kit::spoken::{joined, read_news};
use calling::{LabelChoice, LabelPick, OptionPicks};
use chatsvc::ical::{TimeZoneChoice, computer_zone_label, time_zone_choices};
use chatsvc::{CalendarEvent, EventOptions, EventReminder, Repeat, ShowAs};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::date_picker::DatePicker;
use gpui_kit::component::date_picker::{DatePickerEvent, DatePickerState};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::time_field::{TimeField, TimeFieldEvent, TimeFieldState};
use gpui_kit::component::{Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::label_reason_dialog::ask_label_reason;
use super::meeting_option_picks::{EditPicks, option_picks_view};
use super::meeting_options::label_menu;
use super::meeting_print::MeetingPrint;
use super::new_chat::{NewChatDraft, NewChatEvent, Pick, email_pick};
use super::room_field::RoomField;
use super::scheduler::{DAY_VIEW_WIDTH, FormTimeFields, Scheduler, TimeChanged};
use super::series_field::SeriesField;
use super::shortcuts::{MEETING_FORM_CONTEXT, SaveMeeting};
use super::widgets::{date_field, time_field};
use crate::app_state::AppState;
use crate::call::scheduler::{LaneKind, LaneOwner};
use crate::call::{
    FormValues, Invitee, MeetingEdit, all_day_window, default_window, draft_from_form, edit_for,
    form_moments, form_window, only_optional,
};
use crate::external_browser;
use crate::i18n::{tr, tr_with};
use crate::theme;

pub const NEW_MEETING_SEND_TAG: &str = "new-meeting/send";
const DIALOG_WIDTH: f32 = 520.;
const SCHEDULER_WIDTH: f32 = 980.;
const DAY_GAP: f32 = 24.;
/// What stays free beside a dialog.
const DIALOG_MARGIN: f32 = 32.;
const FIELD_GAP: f32 = 12.;
const LABEL_SIZE: f32 = 12.;
const DETAILS_MIN_ROWS: usize = 3;
const DETAILS_MAX_ROWS: usize = 6;
pub const TIME_FIELD_WIDTH: f32 = 96.;
pub const DATE_FIELD_WIDTH: f32 = 176.;
const OPTION_WIDTH: f32 = 240.;
const CATEGORY_DOT: f32 = 10.;
const CATEGORY_MENU_HEIGHT: f32 = 320.;
const HOUR: u32 = 60;
const DAY: u32 = 24 * HOUR;
/// The Teams form starts with this one checked.
const DEFAULT_REMINDER: EventReminder = EventReminder::MinutesBefore(15);
/// The choices of the Reminder menu in Teams, in minutes before the start.
const REMINDER_MINUTES: [u32; 9] = [0, 5, 15, 30, HOUR, 2 * HOUR, 12 * HOUR, DAY, 7 * DAY];
pub const ALL_DAY_TAG: &str = "new-meeting/all-day";
pub const SCHEDULER_TAG: &str = "new-meeting/scheduler";
pub const TIME_ZONE_TAG: &str = "new-meeting/time-zone";
pub const RECURRING_TAG: &str = "new-meeting/recurring";
pub const CATEGORY_TAG: &str = "new-meeting/category";
pub const SENSITIVITY_TAG: &str = "new-meeting/sensitivity";
pub const MEETING_OPTIONS_TAG: &str = "new-meeting/meeting-options";
pub const MEETING_CANCEL_TAG: &str = "meeting-cancel";
const MEETING_DISCARD_TAG: &str = "meeting-discard";
const PRINT_TAG: &str = "new-meeting/print";
pub const PRINT_ALL_TAG: &str = "new-meeting/print-all";
pub const ADD_OPTIONAL_TAG: &str = "new-meeting/add-optional";

struct MeetingForm {
    state: Entity<AppState>,
    title: Entity<InputState>,
    people: Entity<NewChatDraft>,
    optional: Entity<NewChatDraft>,
    optional_shown: bool,
    date: Entity<DatePickerState>,
    start: Entity<TimeFieldState>,
    end_date: Entity<DatePickerState>,
    /// The date the end was last moved along with.
    followed_date: NaiveDate,
    followed_start: NaiveTime,
    end: Entity<TimeFieldState>,
    room: Entity<RoomField>,
    details: Entity<TextareaState>,
    /// The zone the times are in, `None` for the one of the computer.
    zone: Option<TimeZoneChoice>,
    series: Entity<SeriesField>,
    /// `None` until the user picks one.
    show_as: Option<ShowAs>,
    edit: Option<MeetingEdit>,
    options: EventOptions,
    meeting_options: OptionPicks,
    /// The Teams options are in place of the form.
    meeting_options_open: bool,
    meeting_options_focus: FocusHandle,
    /// Only Outlook has categories.
    saves_to_outlook: bool,
    /// The own day beside the form, or in place of it everybody's.
    scheduler: Entity<Scheduler>,
    scheduler_open: bool,
    /// The print preview is in place of the form.
    print_open: bool,
    print_focus: FocusHandle,
    print_all_people: bool,
    error: Option<String>,
    sending: bool,
    opened_with: Option<FormContent>,
    _subscriptions: Vec<Subscription>,
}

type FormContent = (FormValues, OptionPicks);

impl MeetingForm {
    fn new(
        state: Entity<AppState>,
        when: Option<(NaiveDateTime, NaiveDateTime)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (start_moment, end_moment) = when.unwrap_or_else(|| default_window(Utc::now(), &Local));
        let title = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr("calls.meeting.title_placeholder"))
        });
        let mut people_field = || {
            let state = state.clone();
            cx.new(|cx| {
                NewChatDraft::new(state, window, cx)
                    .compact()
                    .floating()
                    .invite_by_email()
            })
        };
        let (people, optional) = (people_field(), people_field());
        let date = date_field(Some(start_moment.date()), window, cx);
        let start = time_field(start_moment.time(), window, cx);
        let end_date = date_field(Some(end_moment.date()), window, cx);
        let end = time_field(end_moment.time(), window, cx);
        let series = {
            let when = FormTimeFields {
                date: date.clone(),
                start: start.clone(),
                end_date: end_date.clone(),
                end: end.clone(),
            };
            cx.new(|cx| SeriesField::new(when, window, cx))
        };
        let details = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(DETAILS_MIN_ROWS, DETAILS_MAX_ROWS)
                .placeholder(tr("calls.meeting.details_placeholder"))
        });
        let accounts = store::load_calendar_accounts(&state.read(cx).store);
        let saves_to_outlook = accounts
            .resolved_write_targets()
            .iter()
            .any(|target| target.provider == store::CalendarProvider::Outlook);
        let room_state = state.clone();
        let room = cx.new(|cx| RoomField::new(room_state, window, cx));
        let mut subscriptions = vec![
            // The Scheduler and the series move the date too, and tell it with a notify only.
            cx.observe_in(&date, window, |form: &mut Self, _, window, cx| {
                form.move_end_date(window, cx)
            }),
            cx.observe(&end_date, |form: &mut Self, _, cx| form.check_rooms(cx)),
            cx.subscribe(&date, |form: &mut Self, _, _: &DatePickerEvent, cx| {
                form.check_rooms(cx)
            }),
            cx.subscribe_in(
                &start,
                window,
                |form: &mut Self, _, _: &TimeFieldEvent, window, cx| {
                    form.move_end_time(window, cx);
                    form.check_rooms(cx)
                },
            ),
            // The Scheduler sets both times itself, and tells it with a notify only.
            cx.observe(&start, |form: &mut Self, start, cx| {
                form.followed_start = start.read(cx).time()
            }),
            cx.subscribe(&end, |form: &mut Self, _, _: &TimeFieldEvent, cx| {
                form.check_rooms(cx)
            }),
            cx.subscribe(&people, |form: &mut Self, _, _: &NewChatEvent, cx| {
                form.check_rooms(cx);
                cx.notify();
            }),
            cx.subscribe(&optional, |form: &mut Self, _, _: &NewChatEvent, cx| {
                form.check_rooms(cx);
                cx.notify();
            }),
            cx.observe(&series, |form: &mut Self, series, cx| {
                let repeats = series.read(cx).repeat() != Repeat::Never;
                form.room
                    .update(cx, |room, cx| room.set_repeats(repeats, cx));
                // Taking the first weekday off a series moves the date.
                form.check_rooms(cx);
                cx.notify();
            }),
            // A picked room turns Save into Send.
            cx.observe(&room, |_, _, cx| cx.notify()),
            // The categories and the mailbox time zone may load after the form opened.
            cx.observe(&state, |form: &mut Self, _, cx| {
                if !form.state.read(cx).copilot_available() {
                    form.meeting_options.facilitator = None;
                }
                form.check_rooms(cx);
                cx.notify();
            }),
        ];
        let scheduler = {
            let (state, date) = (state.clone(), date.clone());
            let when = FormTimeFields {
                date,
                start: start.clone(),
                end_date: end_date.clone(),
                end: end.clone(),
            };
            cx.new(|cx| Scheduler::new(state, when, Vec::new(), None, cx))
        };
        subscriptions.push(
            cx.subscribe(&scheduler, |form: &mut Self, _, _: &TimeChanged, cx| {
                form.check_rooms(cx)
            }),
        );
        let form = MeetingForm {
            state,
            title,
            people,
            optional,
            optional_shown: false,
            date,
            start,
            end_date,
            followed_date: start_moment.date(),
            followed_start: start_moment.time(),
            end,
            room,
            details,
            zone: None,
            series,
            show_as: None,
            edit: None,
            options: EventOptions {
                reminder: Some(DEFAULT_REMINDER),
                ..EventOptions::default()
            },
            meeting_options: OptionPicks::default(),
            meeting_options_open: false,
            meeting_options_focus: cx.focus_handle(),
            saves_to_outlook,
            scheduler,
            scheduler_open: false,
            print_open: false,
            print_focus: cx.focus_handle(),
            print_all_people: false,
            error: None,
            sending: false,
            opened_with: None,
            _subscriptions: subscriptions,
        };
        form.check_rooms(cx);
        form
    }

    /// The labels of the organization for a new Teams meeting. None for a meeting that exists:
    /// its options have the label.
    fn label_choices(&self, cx: &App) -> Vec<LabelChoice> {
        if self.edit.is_some() || !self.options.teams_meeting {
            return Vec::new();
        }
        let labels = &self.state.read(cx).sensitivity_labels;
        let choices = labels.for_own_meetings();
        if choices.is_empty() || labels.policy.mandatory {
            return choices;
        }
        std::iter::once(LabelChoice::default())
            .chain(choices)
            .collect()
    }

    /// The picked label, or the default of the organization.
    fn label_pick(&self, cx: &App) -> Option<LabelPick> {
        if self.label_choices(cx).is_empty() {
            return None;
        }
        self.meeting_options.sensitivity_label.clone().or_else(|| {
            let label = (self.state.read(cx).sensitivity_labels).default_for_own_meetings()?;
            Some(LabelPick {
                label,
                lowering_reason: None,
                preset: true,
            })
        })
    }

    fn label_missing(&self, cx: &App) -> bool {
        self.state.read(cx).sensitivity_labels.policy.mandatory
            && !self.label_choices(cx).is_empty()
            && self.label_pick(cx).is_none()
    }

    /// The organization wants to know why the meeting is less sensitive than its default.
    fn label_reason_missing(&self, cx: &App) -> bool {
        let labels = &self.state.read(cx).sensitivity_labels;
        labels.policy.lowering_needs_reason
            && self.label_pick(cx).is_some_and(|pick| {
                pick.lowering_reason.is_none()
                    && (labels.default_for_own_meetings())
                        .is_some_and(|preset| pick.label.priority < preset.priority)
            })
    }

    fn label_field(&self, cx: &mut Context<Self>) -> Option<Div> {
        let choices = self.label_choices(cx);
        if choices.is_empty() {
            return None;
        }
        let current = self.label_pick(cx).map(|pick| pick.label);
        let button = Button::new("meeting-sensitivity")
            .outline()
            .w(px(OPTION_WIDTH));
        let form = cx.entity();
        let menu = label_menu(
            button,
            &current.unwrap_or_default(),
            choices,
            move |label, cx| {
                form.update(cx, |form, cx| {
                    form.error = None;
                    form.meeting_options.sensitivity_label = Some(LabelPick {
                        label,
                        lowering_reason: None,
                        preset: false,
                    });
                    cx.notify();
                })
            },
        );
        Some(under_label(
            &tr("calendar.peek.sensitivity"),
            div().w(px(OPTION_WIDTH)).child(menu),
        ))
    }

    /// Another date moves the whole meeting, so it keeps the number of days it runs over. An end
    /// that was picked before its start stays, unless it still is too early.
    fn move_end_date(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(date) = self.date.read(cx).date().start() else {
            return;
        };
        let from = std::mem::replace(&mut self.followed_date, date);
        if from == date {
            return;
        }
        let end_date = self.end_date.read(cx).date().start().unwrap_or(from);
        let end_date = match end_date < from {
            true => end_date.max(date),
            false => date + (end_date - from),
        };
        self.end_date
            .update(cx, |field, cx| field.set_date(end_date, window, cx));
    }

    /// Another start moves the end along, so the meeting keeps its length.
    fn move_end_time(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let start = self.start.read(cx).time();
        let from = std::mem::replace(&mut self.followed_start, start);
        let Some((new_start, end)) = self.typed_times(cx) else {
            return;
        };
        let length = end - new_start.date().and_time(from);
        if length < chrono::Duration::zero() {
            return;
        }
        let end = new_start + length;
        self.end
            .update(cx, |field, cx| field.set_time(end.time(), window, cx));
        self.end_date
            .update(cx, |field, cx| field.set_date(end.date(), window, cx));
    }

    /// When the typed times say that the meeting starts and ends, `None` without a date.
    fn typed_times(&self, cx: &App) -> Option<(NaiveDateTime, NaiveDateTime)> {
        let date = self.date.read(cx).date().start()?;
        let end_date = self.end_date.read(cx).date().start().unwrap_or(date);
        Some((
            date.and_time(self.start.read(cx).time()),
            end_date.and_time(self.end.read(cx).time()),
        ))
    }

    /// The time the rooms would be booked for.
    fn room_window(&self, cx: &App) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
        let (start, end) = self.typed_times(cx)?;
        if self.options.all_day {
            let mailbox_zone = self.state.read(cx).own_time_zone.as_deref();
            return all_day_window(start.date(), end.date(), mailbox_zone, &Local);
        }
        match self.zone {
            Some(picked) => form_window(start, end, &picked.zone),
            None => form_window(start, end, &Local),
        }
    }

    /// The typed times stay and mean another moment, as in Teams.
    fn set_zone(&mut self, zone: Option<TimeZoneChoice>, cx: &mut Context<Self>) {
        self.zone = zone;
        self.scheduler
            .update(cx, |scheduler, cx| scheduler.set_zone(zone, cx));
        self.check_rooms(cx);
        cx.notify();
    }

    /// Tells the room field the time and the number of people the form has now.
    fn check_rooms(&self, cx: &mut Context<Self>) {
        let window = self.room_window(cx);
        let required = invitees(self.people.read(cx));
        let optional = only_optional(invitees(self.optional.read(cx)), &required);
        let people = required.len() + optional.len() + 1;
        self.room.update(cx, |room, cx| {
            room.set_people(people, cx);
            room.set_window(window, cx);
        });
        let owners = self.lane_owners(cx);
        self.scheduler
            .update(cx, |scheduler, cx| scheduler.set_owners(owners, cx));
    }

    /// Everybody whose day the Scheduler shows, the user first.
    fn lane_owners(&self, cx: &App) -> Vec<LaneOwner> {
        let required = invitees(self.people.read(cx));
        let optional = only_optional(invitees(self.optional.read(cx)), &required);
        let me = Invitee {
            user_id: String::new(),
            name: tr("common.you"),
            mail: Some(self.state.read(cx).own_email.clone()),
        };
        let rooms = self.room.read(cx).picked().iter().map(|room| Invitee {
            user_id: String::new(),
            name: room.name.clone(),
            mail: Some(room.address.clone()),
        });
        let lane = |kind| move |invitee| LaneOwner { kind, invitee };
        std::iter::once(me)
            .chain(required)
            .map(lane(LaneKind::Required))
            .chain(optional.into_iter().map(lane(LaneKind::Optional)))
            .chain(rooms.map(lane(LaneKind::Room)))
            .collect()
    }

    fn set_scheduler_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.scheduler_open = open;
        self.scheduler
            .update(cx, |scheduler, cx| scheduler.set_as_day(!open, cx));
        cx.notify();
    }

    fn set_print_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.error = open.then(|| self.print_error(cx)).flatten();
        self.print_open = open && self.error.is_none();
        // The focused field is not on the screen any more, and keys would go nowhere.
        if self.print_open {
            self.print_focus.focus(window, cx);
        } else if !open {
            self.title.update(cx, |title, cx| title.focus(window, cx));
        }
        cx.notify();
    }

    /// Why the form cannot be printed, for the same reasons its times could not be saved.
    fn print_error(&self, cx: &App) -> Option<String> {
        let Some((start, end)) = self.typed_times(cx) else {
            return Some(tr("calls.meeting.err_date"));
        };
        if self.options.all_day {
            return (end.date() < start.date()).then(|| tr("calls.meeting.err_order"));
        }
        let kept = (self.edit.as_ref())
            .map(|edit| {
                edit.kept_moments(
                    (Some(start.date()), start.time()),
                    (Some(end.date()), end.time()),
                )
            })
            .unwrap_or_default();
        let moments = match self.zone {
            Some(picked) => form_moments((start, end), &picked.zone, kept),
            None => form_moments((start, end), &Local, kept),
        };
        moments.err()
    }

    /// What the form has now, `None` without a date.
    fn printed(&self, cx: &App) -> Option<MeetingPrint> {
        let (start, end) = self.typed_times(cx)?;
        let title = self.title.read(cx).value().trim().to_owned();
        let room = self.room.read(cx);
        let names = |people: Vec<Invitee>| people.into_iter().map(|person| person.name).collect();
        let required = invitees(self.people.read(cx));
        let optional = only_optional(invitees(self.optional.read(cx)), &required);
        Some(MeetingPrint {
            title: match title.is_empty() {
                true => tr("calendar.peek.no_title"),
                false => title,
            },
            places: (room.picked().iter().map(|room| room.name.clone()))
                .chain(room.typed_location(cx))
                .collect(),
            start,
            end,
            all_day: self.options.all_day,
            zone: self.zone,
            show_as: self.show_as(),
            required: names(required),
            optional: names(optional),
        })
    }

    fn print(&mut self, cx: &mut Context<Self>) {
        let Some(printed) = self.printed(cx) else {
            return;
        };
        self.error = None;
        let rows = printed.rows(self.print_all_people);
        let served = app_base::print_page::serve(&printed.title, &rows);
        cx.spawn(async move |this, cx| {
            let served = served.await;
            this.update(cx, |form, cx| match served {
                Ok(Ok(url)) => {
                    let store = form.state.read(cx).store.clone();
                    external_browser::open_url(cx, &store, &url);
                }
                _ => {
                    form.error = Some(tr("calls.meeting.print_failed"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_meeting_options_open(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.meeting_options_open = open;
        // As for the preview: the focused field leaves the screen.
        if open {
            self.meeting_options_focus.focus(window, cx);
        } else {
            self.title.update(cx, |title, cx| title.focus(window, cx));
        }
        cx.notify();
    }

    fn meeting_options_view(&self, cx: &mut Context<Self>) -> Div {
        let form = cx.entity();
        let edit_picks: EditPicks = Rc::new(move |edit, cx| {
            form.update(cx, |form, cx| {
                edit(&mut form.meeting_options);
                cx.notify();
            })
        });
        let show_facilitator = self.state.read(cx).copilot_available();
        v_flex()
            .track_focus(&self.meeting_options_focus)
            .gap(px(FIELD_GAP))
            .child(option_picks_view(
                &edit_picks,
                &self.meeting_options,
                show_facilitator,
            ))
            .child(
                h_flex().child(
                    Button::new("meeting-options-back")
                        .debug_selector(|| MEETING_OPTIONS_TAG.into())
                        .icon(IconName::ArrowLeft)
                        .label(tr("calls.meeting.back_to_form"))
                        .on_click(cx.listener(|form, _, window, cx| {
                            form.set_meeting_options_open(false, window, cx)
                        })),
                ),
            )
            .children(self.error_line())
    }

    fn print_view(&self, printed: &MeetingPrint, cx: &mut Context<Self>) -> Div {
        v_flex()
            .track_focus(&self.print_focus)
            .gap(px(FIELD_GAP))
            .child(printed.preview(self.print_all_people))
            .when(printed.has_more_people(), |view| {
                view.child(
                    div().debug_selector(|| PRINT_ALL_TAG.into()).child(
                        Checkbox::new("meeting-print-all")
                            .label(tr("calls.meeting.print_all_people"))
                            .checked(self.print_all_people)
                            .on_click(cx.listener(|form, checked: &bool, _, cx| {
                                form.print_all_people = *checked;
                                cx.notify();
                            })),
                    ),
                )
            })
            .children(self.error_line())
    }

    fn error_line(&self) -> Option<Stateful<Div>> {
        self.error.clone().map(|error| {
            read_news("meeting-problem", error)
                .text_size(px(LABEL_SIZE))
                .text_color(theme::red_soft())
        })
    }

    /// Whether the own day has room beside the form. A whole day has no time to show there.
    fn shows_day(&self, window: &Window) -> bool {
        let wanted = DIALOG_WIDTH + DAY_GAP + DAY_VIEW_WIDTH + 2. * DIALOG_MARGIN;
        !self.options.all_day && f32::from(window.viewport_size().width) >= wanted
    }

    fn edits_an_occurrence(&self) -> bool {
        self.edit.as_ref().is_some_and(|edit| edit.occurrence)
    }

    fn set_show_as(&mut self, show_as: ShowAs, cx: &mut Context<Self>) {
        self.show_as = Some(show_as);
        cx.notify();
    }

    /// An all-day event shows the time as free unless the user picks something else, like Teams.
    fn show_as(&self) -> ShowAs {
        self.show_as.unwrap_or(match self.options.all_day {
            true => ShowAs::Free,
            false => ShowAs::Busy,
        })
    }

    fn set_all_day(&mut self, all_day: bool, cx: &mut Context<Self>) {
        self.options.all_day = all_day;
        self.series
            .update(cx, |series, cx| series.set_all_day(all_day, cx));
        self.check_rooms(cx);
        cx.notify();
    }

    fn set_reminder(&mut self, reminder: EventReminder, cx: &mut Context<Self>) {
        self.options.reminder = Some(reminder);
        cx.notify();
    }

    fn toggle_category(&mut self, name: &str, cx: &mut Context<Self>) {
        let categories = &mut self.options.categories;
        match categories.iter().position(|picked| picked == name) {
            Some(index) => {
                categories.remove(index);
            }
            None => categories.push(name.to_owned()),
        }
        cx.notify();
    }

    fn show_optional(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.optional_shown = true;
        self.optional
            .update(cx, |people, cx| people.focus_query(window, cx));
        cx.notify();
    }

    /// The categories to choose from, none when no calendar would keep them.
    fn categories(&self, cx: &App) -> Vec<graph::OutlookCategory> {
        match self.saves_to_outlook {
            true => self.state.read(cx).outlook_categories.clone(),
            false => Vec::new(),
        }
    }

    /// Whether saving sends an invitation to anybody. Teams then says Send, otherwise Save.
    fn invites(&self, cx: &App) -> bool {
        !(self.people.read(cx).chips().is_empty()
            && self.optional.read(cx).chips().is_empty()
            && self.room.read(cx).picked().is_empty())
    }

    fn values(&self, cx: &App) -> FormValues {
        FormValues {
            subject: self.title.read(cx).value().to_string(),
            date: self.date.read(cx).date().start(),
            start: self.start.read(cx).time(),
            end_date: self.end_date.read(cx).date().start(),
            end: self.end.read(cx).time(),
            repeat: self.series.read(cx).repeat(),
            details: self.details.read(cx).value().to_string(),
            show_as: self.show_as(),
            people: invitees(self.people.read(cx)),
            optional_people: invitees(self.optional.read(cx)),
            rooms: self.room.read(cx).picked().to_vec(),
            location: self.room.read(cx).typed_location(cx),
            options: EventOptions {
                repeat_until: self.series.read(cx).until(cx),
                picked_zone: self.zone.map(|picked| picked.zone.name().to_owned()),
                ..self.options.clone()
            },
        }
    }

    fn content(&self, cx: &App) -> FormContent {
        (self.values(cx), self.meeting_options.clone())
    }

    fn changed(&self, cx: &App) -> bool {
        (self.opened_with.as_ref()).is_some_and(|opened| *opened != self.content(cx))
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        if self.label_missing(cx) {
            self.error = Some(tr("calls.meeting.label_required"));
            cx.notify();
            return;
        }
        let values = self.values(cx);
        let time_zone_name = self.state.read(cx).own_time_zone.clone();
        let draft = match &self.edit {
            Some(edit) => edit.draft_from_form(values, &Local, time_zone_name),
            // A day has no zone.
            None => match self.zone.filter(|_| !self.options.all_day) {
                Some(picked) => draft_from_form(values, &picked.zone, Some(picked.name.to_owned())),
                None => draft_from_form(values, &Local, time_zone_name),
            },
        };
        let mut draft = match draft {
            Ok(draft) => draft,
            Err(message) => {
                self.error = Some(message);
                cx.notify();
                return;
            }
        };
        self.error = None;
        if self.label_reason_missing(cx) {
            let form = cx.entity();
            ask_label_reason(window, cx, move |reason, window, cx| {
                form.update(cx, |form, cx| {
                    if let Some(pick) = &mut form.meeting_options.sensitivity_label {
                        pick.lowering_reason = Some(reason);
                    }
                    form.submit(window, cx);
                })
            });
            cx.notify();
            return;
        }
        let mut meeting_options = self.meeting_options.clone();
        if !self.state.read(cx).copilot_available() {
            meeting_options.facilitator = None;
        }
        draft.meeting_options = OptionPicks {
            sensitivity_label: self.label_pick(cx),
            ..meeting_options
        };
        self.sending = true;
        let edit = self.edit.clone();
        let created = self.state.update(cx, |state, cx| match edit {
            Some(edit) => state.update_meeting(edit, draft, cx),
            None => state.create_meeting(draft, cx),
        });
        cx.notify();
        let dialog_id = window.top_dialog(cx);
        cx.spawn_in(window, async move |this, cx| {
            let outcome = created
                .await
                .unwrap_or_else(|_| Err(tr("calendar.dialog.request_cancelled")));
            this.update_in(cx, |form, window, cx| {
                form.sending = false;
                cx.notify();
                match outcome {
                    Ok(()) => window.close_dialog_id(dialog_id, cx),
                    Err(message) => form.error = Some(message),
                }
            })
            .ok();
        })
        .detach();
    }
}

fn invitees(field: &NewChatDraft) -> Vec<Invitee> {
    field
        .chips()
        .iter()
        .map(|pick| Invitee {
            user_id: pick.user_id.clone(),
            name: pick.name.clone(),
            mail: pick.mail.clone(),
        })
        .collect()
}

fn reminder_label(reminder: EventReminder) -> String {
    let minutes = match reminder {
        EventReminder::Off => return tr("calls.meeting.reminder_off"),
        EventReminder::MinutesBefore(0) => return tr("calls.meeting.reminder_at_start"),
        EventReminder::MinutesBefore(minutes) => minutes,
    };
    let (key, count) = if minutes % (7 * DAY) == 0 {
        ("calls.meeting.week_before", minutes / (7 * DAY))
    } else if minutes % DAY == 0 {
        ("calendar.peek.day_before", minutes / DAY)
    } else if minutes == HOUR {
        ("calendar.peek.hour_before", 1)
    } else if minutes % HOUR == 0 {
        ("calendar.peek.hours_before", minutes / HOUR)
    } else {
        ("calendar.peek.minutes_before", minutes)
    };
    tr_with(key, &[("count", count.to_string().as_str())])
}

fn category_row(name: &str, preset: Option<u8>) -> Div {
    let color = preset
        .and_then(theme::category_color)
        .unwrap_or_else(theme::text_muted);
    h_flex()
        .gap(px(8.))
        .items_center()
        .child(div().size(px(CATEGORY_DOT)).rounded_full().bg(color))
        .child(name.to_owned())
}

pub fn show_as_label(show_as: ShowAs) -> String {
    tr(match show_as {
        ShowAs::Free => "calls.meeting.show_as_free",
        ShowAs::WorkingElsewhere => "calls.meeting.show_as_working_elsewhere",
        ShowAs::Tentative => "calls.meeting.show_as_tentative",
        ShowAs::Busy => "calls.meeting.show_as_busy",
        ShowAs::OutOfOffice => "calls.meeting.show_as_out_of_office",
    })
}

/// A date beside its time, named after what they set. A whole day has no `time`.
pub fn date_and_time(
    label: &str,
    date: &Entity<DatePickerState>,
    time: Option<&Entity<TimeFieldState>>,
) -> Div {
    let named = |part: &str| joined([label.to_owned(), tr(part)]);
    let date = DatePicker::new(date)
        .accessibility_label(named("calls.meeting.date"))
        .cleanable(false);
    let time =
        time.map(|time| TimeField::new(time).accessibility_label(named("calls.meeting.time")));
    under_label(
        label,
        h_flex()
            .gap(px(8.))
            .child(div().w(px(DATE_FIELD_WIDTH)).child(date))
            .children(time.map(|time| div().w(px(TIME_FIELD_WIDTH)).child(time))),
    )
}

impl Render for MeetingForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.print_open
            && let Some(printed) = self.printed(cx)
        {
            return self.print_view(&printed, cx);
        }
        if self.scheduler_open {
            let scheduler = self.scheduler.clone();
            return v_flex().gap(px(FIELD_GAP)).child(scheduler).child(
                h_flex().child(
                    Button::new("meeting-scheduler-back")
                        .debug_selector(|| SCHEDULER_TAG.into())
                        .icon(IconName::ArrowLeft)
                        .label(tr("calls.meeting.back_to_form"))
                        .on_click(cx.listener(|form, _, _, cx| form.set_scheduler_open(false, cx))),
                ),
            );
        }
        if self.meeting_options_open {
            return self.meeting_options_view(cx);
        }
        let show_as_form = cx.entity();
        let current_show_as = self.show_as();
        let show_as_button = Button::new("meeting-show-as")
            .outline()
            .w(px(OPTION_WIDTH))
            .label(show_as_label(current_show_as))
            .accessibility_label(joined([
                tr("calls.meeting.show_as"),
                show_as_label(current_show_as),
            ]))
            .icon(IconName::ChevronDown)
            .dropdown_menu(move |menu, _, _| {
                ShowAs::ALL.into_iter().fold(menu, |menu, show_as| {
                    let form = show_as_form.clone();
                    menu.item(
                        PopupMenuItem::new(show_as_label(show_as))
                            .checked(show_as == current_show_as)
                            .on_click(move |_, _, cx| {
                                form.update(cx, |form, cx| form.set_show_as(show_as, cx))
                            }),
                    )
                })
            })
            .listbox();
        let form = cx.entity();
        let reminder_form = form.clone();
        let current_reminder = self.options.reminder.unwrap_or(DEFAULT_REMINDER);
        let reminder_button = Button::new("meeting-reminder")
            .outline()
            .w(px(OPTION_WIDTH))
            .label(reminder_label(current_reminder))
            .accessibility_label(joined([
                tr("calls.meeting.reminder"),
                reminder_label(current_reminder),
            ]))
            .icon(IconName::ChevronDown)
            .dropdown_menu(move |menu, _, _| {
                std::iter::once(EventReminder::Off)
                    .chain(REMINDER_MINUTES.map(EventReminder::MinutesBefore))
                    .fold(menu, |menu, reminder| {
                        let form = reminder_form.clone();
                        menu.item(
                            PopupMenuItem::new(reminder_label(reminder))
                                .checked(current_reminder == reminder)
                                .on_click(move |_, _, cx| {
                                    form.update(cx, |form, cx| form.set_reminder(reminder, cx))
                                }),
                        )
                    })
            })
            .listbox();
        let categories = self.categories(cx);
        let picked = self.options.categories.clone();
        let category_button = (!categories.is_empty()).then(|| {
            let category_form = form.clone();
            let shown = match picked.is_empty() {
                true => tr("calls.meeting.category_none"),
                false => picked.join(", "),
            };
            Button::new("meeting-category")
                .outline()
                .w(px(OPTION_WIDTH))
                .accessibility_label(joined([tr("calls.meeting.category"), shown.clone()]))
                .label(shown)
                .icon(IconName::ChevronDown)
                .dropdown_menu(move |menu, _, _| {
                    let menu = menu.max_h(px(CATEGORY_MENU_HEIGHT)).scrollable(true);
                    categories.iter().fold(menu, |menu, category| {
                        let form = category_form.clone();
                        let (name, preset) = (category.name.clone(), category.preset);
                        let row_name = name.clone();
                        menu.item(
                            PopupMenuItem::element(move |_, _| category_row(&row_name, preset))
                                .aria_label(name.clone())
                                .checked(picked.contains(&name))
                                .on_click(move |_, _, cx| {
                                    form.update(cx, |form, cx| form.toggle_category(&name, cx))
                                }),
                        )
                    })
                })
                .listbox()
        });
        let picked_zone = self.zone;
        let computer_label = computer_zone_label();
        let zone_form = form.clone();
        let shown_zone = picked_zone
            .map(|picked| picked.label())
            .or_else(|| computer_label.clone());
        let zone_name = tr("calls.meeting.time_zone");
        let zone_button = Button::new("meeting-time-zone")
            .debug_selector(|| TIME_ZONE_TAG.into())
            .ghost()
            .small()
            .icon(IconName::Globe)
            .accessibility_label(joined(
                std::iter::once(zone_name.clone()).chain(shown_zone.clone()),
            ))
            .label(shown_zone.unwrap_or(zone_name))
            .tooltip(tr("calls.meeting.time_zone"))
            .dropdown_menu(move |menu, _, _| {
                let menu = menu.max_h(px(CATEGORY_MENU_HEIGHT)).scrollable(true);
                let choices = time_zone_choices();
                let listed = |label: &String| choices.iter().any(|choice| choice.label() == *label);
                let own = computer_label.clone().filter(|label| !listed(label));
                let menu = own.into_iter().fold(menu, |menu, label| {
                    let form = zone_form.clone();
                    let item = PopupMenuItem::new(label).checked(picked_zone.is_none());
                    menu.item(item.on_click(move |_, _, cx| {
                        form.update(cx, |form, cx| form.set_zone(None, cx))
                    }))
                });
                choices.into_iter().fold(menu, |menu, choice| {
                    let form = zone_form.clone();
                    let label = choice.label();
                    let is_computer = computer_label.as_ref() == Some(&label);
                    let shown = picked_zone.map_or(is_computer, |picked| picked == choice);
                    menu.item(
                        PopupMenuItem::new(label)
                            .checked(shown)
                            .on_click(move |_, _, cx| {
                                let zone = (!is_computer).then_some(choice);
                                form.update(cx, |form, cx| form.set_zone(zone, cx))
                            }),
                    )
                })
            });
        let editing = self.edit.is_some();
        let all_day = self.options.all_day;
        let all_day_form = form.clone();
        let all_day_switch = Switch::new("meeting-all-day")
            .checked(all_day)
            .label(tr("calendar.peek.all_day"))
            .on_click(move |checked, _, cx| {
                let checked = *checked;
                all_day_form.update(cx, |form, cx| form.set_all_day(checked, cx))
            });
        let recurring = self.series.read(cx).repeat() != Repeat::Never;
        let recurring_series = self.series.clone();
        let recurring_switch = Switch::new("meeting-recurring")
            .checked(recurring)
            .label(tr("calls.meeting.recurring"))
            .on_click(move |checked, window, cx| {
                let checked = *checked;
                recurring_series.update(cx, |series, cx| series.set_recurring(checked, window, cx))
            });
        let private_form = form.clone();
        let private_switch = Switch::new("meeting-private")
            .checked(self.options.private)
            .label(tr("calls.meeting.private"))
            .on_click(move |checked, _, cx| {
                let checked = *checked;
                private_form.update(cx, |form, cx| {
                    form.options.private = checked;
                    cx.notify();
                })
            });
        let teams_switch = Switch::new("meeting-teams")
            .checked(self.options.teams_meeting)
            .label(tr("calendar.peek.teams_meeting"))
            .on_click(move |checked, _, cx| {
                let checked = *checked;
                form.update(cx, |form, cx| {
                    form.options.teams_meeting = checked;
                    cx.notify();
                })
            });
        let people_field = |people: &Entity<NewChatDraft>| {
            div()
                .rounded(px(6.))
                .border_1()
                .border_color(theme::border())
                .child(people.clone())
        };
        let day = self.shows_day(window).then(|| self.scheduler.clone());
        let fields = v_flex()
            .flex_1()
            .min_w_0()
            .debug_selector(|| "new-meeting".into())
            .gap(px(FIELD_GAP))
            .child(labeled(
                &tr("calls.meeting.title_label"),
                Input::new(&self.title),
            ))
            .child(labeled_group(
                &tr("calls.meeting.people"),
                people_field(&self.people).debug_selector(|| "new-meeting/people".into()),
            ))
            .child(if self.optional_shown {
                labeled_group(
                    &tr("calls.meeting.optional_people"),
                    people_field(&self.optional)
                        .debug_selector(|| "new-meeting/optional-people".into()),
                )
            } else {
                h_flex().child(
                    div().debug_selector(|| ADD_OPTIONAL_TAG.into()).child(
                        Button::new("meeting-add-optional")
                            .ghost()
                            .small()
                            .icon(IconName::Plus)
                            .label(tr("calls.meeting.add_optional"))
                            .on_click(
                                cx.listener(|form, _, window, cx| form.show_optional(window, cx)),
                            ),
                    ),
                )
            })
            .child(
                h_flex()
                    .debug_selector(|| "new-meeting/when".into())
                    .gap(px(8.))
                    .items_end()
                    .child(date_and_time(
                        &tr("calls.meeting.start"),
                        &self.date,
                        (!all_day).then_some(&self.start),
                    )),
            )
            .child(
                h_flex()
                    .debug_selector(|| "new-meeting/until".into())
                    .gap(px(8.))
                    .items_end()
                    .child(date_and_time(
                        &tr("calls.meeting.end"),
                        &self.end_date,
                        (!all_day).then_some(&self.end),
                    ))
                    // An edit keeps the kind of meeting: with times, online or not, private or not.
                    .when(!editing, |row| {
                        row.child(
                            div()
                                .debug_selector(|| ALL_DAY_TAG.into())
                                .pb(px(6.))
                                .child(all_day_switch),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(8.))
                    .items_center()
                    .when(!self.edits_an_occurrence(), |row| {
                        row.child(
                            div()
                                .debug_selector(|| RECURRING_TAG.into())
                                .child(recurring_switch),
                        )
                    })
                    .when(!all_day, |row| {
                        row.child(
                            Button::new("meeting-scheduler")
                                .debug_selector(|| SCHEDULER_TAG.into())
                                .ghost()
                                .small()
                                .icon(IconName::CalendarClock)
                                .label(tr("calls.meeting.scheduler"))
                                .on_click(
                                    cx.listener(|form, _, _, cx| form.set_scheduler_open(true, cx)),
                                ),
                        )
                        // An edit keeps the zone of the meeting.
                        .when(!editing, |row| row.child(zone_button))
                    }),
            )
            .when(recurring, |form| form.child(self.series.clone()))
            .child(labeled_group(
                &tr("calls.meeting.location"),
                div()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme::border())
                    .child(self.room.clone()),
            ))
            .child(
                h_flex()
                    .debug_selector(|| "new-meeting/options".into())
                    .gap(px(8.))
                    .child(under_label(&tr("calls.meeting.show_as"), show_as_button))
                    .child(under_label(&tr("calls.meeting.reminder"), reminder_button)),
            )
            .children(category_button.map(|button| {
                under_label(&tr("calls.meeting.category"), button)
                    .debug_selector(|| CATEGORY_TAG.into())
            }))
            .children(
                self.label_field(cx)
                    .map(|field| field.debug_selector(|| SENSITIVITY_TAG.into())),
            )
            .child(labeled(
                &tr("calls.meeting.details"),
                Textarea::new(&self.details),
            ))
            .when(!editing, |form| {
                form.child(
                    h_flex()
                        .debug_selector(|| "new-meeting/switches".into())
                        .flex_wrap()
                        .gap_x(px(24.))
                        .gap_y(px(8.))
                        .items_center()
                        .child(teams_switch)
                        .when(self.options.teams_meeting, |row| {
                            row.child(
                                Button::new("meeting-options")
                                    .debug_selector(|| MEETING_OPTIONS_TAG.into())
                                    .ghost()
                                    .small()
                                    .icon(IconName::Settings)
                                    .label(tr("calls.options.title"))
                                    .on_click(cx.listener(|form, _, window, cx| {
                                        form.set_meeting_options_open(true, window, cx)
                                    })),
                            )
                        })
                        .child(private_switch),
                )
            })
            .children(self.error_line());
        h_flex()
            .key_context(MEETING_FORM_CONTEXT)
            .on_action(cx.listener(|form, _: &SaveMeeting, window, cx| form.submit(window, cx)))
            .items_start()
            .gap(px(DAY_GAP))
            .child(fields)
            .children(day)
    }
}

pub fn open_new_meeting(state: Entity<AppState>, window: &mut Window, cx: &mut App) {
    open_new_meeting_with(state, Vec::new(), window, cx);
}

/// New meeting with the date and times already set, e.g. from a block picked on the grid.
pub fn open_new_meeting_at(
    state: Entity<AppState>,
    date: NaiveDate,
    start: NaiveTime,
    end: NaiveTime,
    window: &mut Window,
    cx: &mut App,
) {
    let when = (date.and_time(start), date.and_time(end));
    open_meeting_form(state, Vec::new(), Some(when), None, window, cx);
}

/// New meeting over the whole of `date`. `time` is what the form shows when all day is turned off.
pub fn open_new_all_day_meeting(
    state: Entity<AppState>,
    date: NaiveDate,
    (start, end): (NaiveTime, NaiveTime),
    window: &mut Window,
    cx: &mut App,
) {
    let when = (date.and_time(start), date.and_time(end));
    let form = open_meeting_form(state, Vec::new(), Some(when), None, window, cx);
    form.update(cx, |form, cx| form.set_all_day(true, cx));
}

/// The people of an existing meeting are known by address only. As typed addresses they keep it
/// when a search in the field does not find them.
fn picks(invitees: &[Invitee]) -> Vec<Pick> {
    invitees
        .iter()
        .map(|invitee| Pick {
            user_id: invitee
                .mail
                .as_deref()
                .and_then(email_pick)
                .map_or_else(|| invitee.user_id.clone(), |typed| typed.user_id),
            name: invitee.name.clone(),
            mail: invitee.mail.clone(),
            aliases: Vec::new(),
            organization: None,
        })
        .collect()
}

pub fn open_edit_meeting(
    state: Entity<AppState>,
    event: &CalendarEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let edit = edit_for(event, &Local);
    let values = edit.original.clone();
    let date = values
        .date
        .unwrap_or_else(|| edit.original_start.with_timezone(&Local).date_naive());
    let end_date = values.end_date.unwrap_or(date);
    let when = (date.and_time(values.start), end_date.and_time(values.end));
    let people = picks(&values.people);
    open_meeting_form(state, people, Some(when), Some(edit), window, cx);
}

/// What Duplicate takes over from a meeting into the form.
pub struct MeetingCopy {
    pub title: String,
    pub people: Vec<Pick>,
    pub optional_people: Vec<Pick>,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    pub all_day: bool,
    pub show_as: ShowAs,
    pub details: String,
}

/// New meeting filled in like `copy`. Nothing is saved before Send.
pub fn open_meeting_copy(
    state: Entity<AppState>,
    copy: MeetingCopy,
    window: &mut Window,
    cx: &mut App,
) {
    let form = open_meeting_form(
        state,
        copy.people,
        Some((copy.start, copy.end)),
        None,
        window,
        cx,
    );
    form.update(cx, |form, cx| {
        form.title
            .update(cx, |title, cx| title.set_value(copy.title, window, cx));
        form.details.update(cx, |details, cx| {
            details.set_value(copy.details, window, cx)
        });
        form.set_show_as(copy.show_as, cx);
        form.set_all_day(copy.all_day, cx);
        if !copy.optional_people.is_empty() {
            form.optional_shown = true;
            form.optional
                .update(cx, |people, cx| people.set_chips(copy.optional_people, cx));
        }
    });
}

pub fn open_new_meeting_with(
    state: Entity<AppState>,
    people: Vec<Pick>,
    window: &mut Window,
    cx: &mut App,
) {
    open_meeting_form(state, people, None, None, window, cx);
}

/// Asks before typed content is lost, as Teams does.
fn may_close(form: &Entity<MeetingForm>, window: &mut Window, cx: &mut App) -> bool {
    if !form.read(cx).changed(cx) {
        return true;
    }
    window.open_alert_dialog(cx, |alert, _, _| {
        let discard = Button::new("meeting-discard")
            .debug_selector(|| MEETING_DISCARD_TAG.into())
            .label(tr("proposal.discard"))
            .danger()
            .on_click(|_, window, cx| {
                window.close_dialog(cx);
                window.close_dialog(cx);
            });
        let keep = Button::new("meeting-keep-editing")
            .label(tr("calls.meeting.keep_editing"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        alert
            .title(tr("calls.meeting.discard_title"))
            .description(tr("calls.meeting.discard_detail"))
            .footer(DialogFooter::new().child(discard).child(keep))
            .on_ok(|_, _, _| false)
    });
    false
}

fn open_meeting_form(
    state: Entity<AppState>,
    people: Vec<Pick>,
    when: Option<(NaiveDateTime, NaiveDateTime)>,
    edit: Option<MeetingEdit>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<MeetingForm> {
    // A card still waiting from Activity must not pop up over the new meeting.
    state.update(cx, |state, cx| state.drop_calendar_event_peek_target(cx));
    let editing = edit.is_some();
    if !editing {
        state.update(cx, |state, cx| state.load_sensitivity_labels(cx));
    }
    let form = cx.new(|cx| {
        let mut form = MeetingForm::new(state, when, window, cx);
        if let Some(edit) = edit {
            let values = &edit.original;
            form.title.update(cx, |input, cx| {
                input.set_value(values.subject.clone(), window, cx)
            });
            form.details.update(cx, |input, cx| {
                input.set_value(values.details.clone(), window, cx)
            });
            form.show_as = Some(values.show_as);
            form.options = values.options.clone();
            let place = values.location.clone().unwrap_or_default();
            form.room
                .update(cx, |room, cx| room.set_location(place, window, cx));
            let optional = picks(&values.optional_people);
            if !optional.is_empty() {
                form.optional_shown = true;
                form.optional
                    .update(cx, |people, cx| people.set_chips(optional, cx));
            }
            let (start, end) = (edit.original_start, edit.original_end);
            form.scheduler
                .update(cx, |scheduler, _| scheduler.set_edited(start, end));
            form.edit = Some(edit);
        }
        form
    });
    if !people.is_empty() {
        let draft = form.read(cx).people.clone();
        draft.update(cx, |draft, cx| draft.set_chips(people, cx));
    }
    form.update(cx, |form, cx| form.opened_with = Some(form.content(cx)));
    let first_field = form.read(cx).title.clone();
    let opened = form.clone();
    window.open_dialog(cx, move |dialog: Dialog, window, cx| {
        let submit_form = form.clone();
        let sending = form.read(cx).sending;
        let had_people = form.read(cx).edit.as_ref().is_some_and(|edit| {
            !(edit.original.people.is_empty() && edit.original.optional_people.is_empty())
        });
        let has_people = had_people || form.read(cx).invites(cx);
        let send_label = match (sending, editing, has_people) {
            (true, _, _) => tr("common.sending"),
            (false, true, true) => tr("calls.meeting.send_update"),
            (false, _, false) => tr("common.save"),
            (false, false, true) => tr("common.send"),
        };
        let print_open = form.read(cx).print_open;
        let meeting_options_open = form.read(cx).meeting_options_open;
        let open_print = {
            let form = form.clone();
            move |open| {
                let form = form.clone();
                move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                    form.update(cx, |form, cx| form.set_print_open(open, window, cx))
                }
            }
        };
        let print_form = form.clone();
        let print_footer = DialogFooter::new()
            .child(
                Button::new("meeting-print-back")
                    .label(tr("calls.meeting.back_to_form"))
                    .on_click(open_print(false)),
            )
            .child(
                Button::new("meeting-print-now")
                    .primary()
                    .icon(IconName::Printer)
                    .label(tr("calls.meeting.print"))
                    .on_click(move |_, _, cx| print_form.update(cx, |form, cx| form.print(cx))),
            );
        let footer = DialogFooter::new()
            .when(
                !form.read(cx).scheduler_open && !meeting_options_open,
                |footer| {
                    footer.child(
                        Button::new("meeting-print")
                            .debug_selector(|| PRINT_TAG.into())
                            .ghost()
                            .icon(IconName::Printer)
                            .label(tr("calls.meeting.print"))
                            .disabled(sending)
                            .on_click(open_print(true)),
                    )
                },
            )
            .child(
                Button::new("meeting-cancel")
                    .label(tr("common.cancel"))
                    .debug_selector(|| MEETING_CANCEL_TAG.into())
                    .disabled(sending)
                    .on_click({
                        let form = form.clone();
                        move |_, window, cx| {
                            if may_close(&form, window, cx) {
                                window.close_dialog(cx);
                            }
                        }
                    }),
            )
            .child(
                Button::new("meeting-send")
                    .debug_selector(|| NEW_MEETING_SEND_TAG.into())
                    .primary()
                    .label(send_label)
                    .on_click(move |_, window, cx| {
                        submit_form.update(cx, |form, cx| form.submit(window, cx));
                    }),
            );
        dialog
            .title(if print_open {
                tr("calls.meeting.print")
            } else if meeting_options_open {
                tr("calls.options.title")
            } else if editing {
                tr("calls.meeting.edit_title")
            } else {
                tr("calls.meeting.new_title")
            })
            .w(px(if form.read(cx).scheduler_open {
                SCHEDULER_WIDTH
            } else if !print_open && !meeting_options_open && form.read(cx).shows_day(window) {
                DIALOG_WIDTH + DAY_GAP + DAY_VIEW_WIDTH
            } else {
                DIALOG_WIDTH
            }))
            // Closing does not stop what is on its way, and a failure would be lost.
            .keyboard(!sending)
            .overlay_closable(!sending)
            .close_button(!sending)
            .on_ok(|_, _, _| false)
            .on_cancel({
                let form = form.clone();
                move |_, window, cx| may_close(&form, window, cx)
            })
            .when(print_open, |dialog| {
                // The preview is a step of the form: leaving it must not drop what was typed.
                let form = form.clone();
                let print_form = form.clone();
                let dialog = dialog.on_ok(move |_, _, cx| {
                    print_form.update(cx, |form, cx| form.print(cx));
                    false
                });
                dialog.on_cancel(move |_, window, cx| {
                    form.update(cx, |form, cx| form.set_print_open(false, window, cx));
                    false
                })
            })
            .when(meeting_options_open, |dialog| {
                let form = form.clone();
                let back = move |window: &mut Window, cx: &mut App| {
                    form.update(cx, |form, cx| {
                        form.set_meeting_options_open(false, window, cx)
                    });
                    false
                };
                let confirm = back.clone();
                dialog
                    .on_ok(move |_, window, cx| confirm(window, cx))
                    .on_cancel(move |_, window, cx| back(window, cx))
            })
            .child(form.clone())
            .footer(if print_open { print_footer } else { footer })
    });
    window.defer(cx, move |window, cx| {
        first_field.update(cx, |input, cx| input.focus(window, cx));
    });
    opened
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chatsvc::{EventReminder, Repeat, ShowAs};
    use gpui_kit::{
        AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, WindowOptions,
    };
    use store::Store;

    use super::{
        ADD_OPTIONAL_TAG, ALL_DAY_TAG, CATEGORY_TAG, MeetingForm, Pick, RECURRING_TAG,
        REMINDER_MINUTES, SCHEDULER_TAG, reminder_label,
    };
    use crate::app_state::{AppState, Mode};
    use crate::views::series_field::{SERIES_SUMMARY_TAG, series_day_selector};

    fn day(day: u32) -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
    }

    fn pick(
        field: &Entity<super::DatePickerState>,
        date: chrono::NaiveDate,
        visual: &mut VisualTestContext,
    ) {
        visual.update(|window, cx| {
            field.update(cx, |field, cx| field.set_date(date, window, cx));
        });
        visual.run_until_parked();
    }

    fn end_date(form: &Entity<MeetingForm>, visual: &VisualTestContext) -> chrono::NaiveDate {
        form.read_with(visual, |form, cx| {
            form.end_date.read(cx).date().start().unwrap()
        })
    }

    fn open(cx: &mut TestAppContext) -> (VisualTestContext, Entity<MeetingForm>) {
        open_at((12, 0), (12, 30), cx)
    }

    fn open_at(
        start: (u32, u32),
        end: (u32, u32),
        cx: &mut TestAppContext,
    ) -> (VisualTestContext, Entity<MeetingForm>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let at = |(hour, minute)| day(23).and_hms_opt(hour, minute, 0).unwrap();
        let when = (at(start), at(end));
        let (handle, form) = cx.update(|cx| {
            let app = cx.new(|_| AppState::new(store, mode));
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| MeetingForm::new(app, Some(when), window, cx))
            })
            .unwrap()
        });
        cx.run_until_parked();
        (VisualTestContext::from_window(handle, cx), form)
    }

    fn click(visual: &mut VisualTestContext, tag: &'static str) {
        let bounds = visual.debug_bounds(tag).expect(tag);
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    }

    fn open_dialog(cx: &mut TestAppContext) -> (VisualTestContext, Entity<MeetingForm>) {
        cx.update(gpui_kit::init);
        // The dialogs slide in by the real clock, and a click would miss a moving button.
        cx.update(|cx| cx.set_reduce_motion(true));
        let store = Arc::new(Store::open_in_memory().unwrap());
        let (handle, _) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| gpui_kit::Empty)
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        let form = visual.update(|window, cx| {
            let app = cx.new(|_| AppState::new(store, Mode::default()));
            super::open_meeting_form(app, Vec::new(), None, None, window, cx)
        });
        visual.run_until_parked();
        (visual, form)
    }

    fn dialogs(visual: &mut VisualTestContext) -> [bool; 2] {
        visual.run_until_parked();
        ["dialog-0", "dialog-1"].map(|tag| visual.debug_bounds(tag).is_some())
    }

    #[gpui_kit::test]
    fn the_form_stays_open_while_the_meeting_is_created(cx: &mut TestAppContext) {
        let (mut visual, form) = open_dialog(cx);
        let sending = |sending: bool, visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                form.update(cx, |form, _| form.sending = sending);
                window.refresh();
            });
            visual.run_until_parked();
        };
        sending(true, &mut visual);
        visual.simulate_keystrokes("escape");
        click(&mut visual, super::MEETING_CANCEL_TAG);
        assert_eq!(dialogs(&mut visual), [true, false]);
        sending(false, &mut visual);
        visual.simulate_keystrokes("escape");
        assert_eq!(dialogs(&mut visual), [false, false]);
    }

    #[gpui_kit::test]
    fn a_filled_in_form_is_not_lost(cx: &mut TestAppContext) {
        let (mut visual, form) = open_dialog(cx);
        visual.simulate_input("Planning");
        visual.simulate_keystrokes("enter");
        assert_eq!(dialogs(&mut visual), [true, false], "Enter keeps the form");
        visual.simulate_keystrokes("escape");
        assert_eq!(dialogs(&mut visual), [true, true], "Escape asks");
        visual.simulate_keystrokes("escape");
        assert_eq!(dialogs(&mut visual), [true, false], "Escape goes back");
        visual.update(|_, cx| assert_eq!(form.read(cx).title.read(cx).value(), "Planning"));
        click(&mut visual, super::MEETING_CANCEL_TAG);
        click(&mut visual, super::MEETING_DISCARD_TAG);
        assert_eq!(dialogs(&mut visual), [false, false], "Discard closes both");
    }

    #[test]
    fn the_reminder_menu_reads_like_teams() {
        let labels: Vec<String> = REMINDER_MINUTES
            .map(|minutes| reminder_label(EventReminder::MinutesBefore(minutes)))
            .into();
        assert_eq!(
            labels,
            [
                "At time of event",
                "5 minutes before",
                "15 minutes before",
                "30 minutes before",
                "1 hour before",
                "2 hours before",
                "12 hours before",
                "1 day before",
                "1 week before",
            ]
        );
    }

    #[gpui_kit::test]
    fn the_scheduler_moves_the_time_of_the_form(cx: &mut TestAppContext) {
        use crate::views::scheduler::{SCHEDULER_BLOCK_TAG, SCHEDULER_NEXT_TAG};
        let (mut visual, form) = open(cx);
        let times = |visual: &VisualTestContext| {
            form.read_with(visual, |form, cx| {
                let time = |field: &Entity<_>| {
                    let field: &super::TimeFieldState = field.read(cx);
                    field.time().format("%H:%M").to_string()
                };
                (time(&form.start), time(&form.end))
            })
        };
        click(&mut visual, SCHEDULER_TAG);
        let block = visual.debug_bounds(SCHEDULER_BLOCK_TAG).expect("block");
        visual.simulate_mouse_down(
            block.center(),
            gpui_kit::MouseButton::Left,
            Modifiers::default(),
        );
        let later = block.center() + gpui_kit::point(gpui_kit::px(56.), gpui_kit::px(0.));
        visual.simulate_mouse_move(later, gpui_kit::MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(later, gpui_kit::MouseButton::Left, Modifiers::default());
        assert_eq!(times(&visual), ("13:00".to_owned(), "13:30".to_owned()));

        assert!(visual.debug_bounds(SCHEDULER_NEXT_TAG).is_some());
        click(&mut visual, SCHEDULER_TAG);
        assert!(visual.debug_bounds(SCHEDULER_BLOCK_TAG).is_none(), "back");
    }

    #[gpui_kit::test]
    fn another_start_keeps_the_length(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        let hour = |hour| chrono::NaiveTime::from_hms_opt(hour, 0, 0).unwrap();
        visual.update(|window, cx| {
            form.update(cx, |form, cx| {
                (form.start).update(cx, |field, cx| field.set_time(hour(11), window, cx));
                (form.end).update(cx, |field, cx| field.set_time(hour(12), window, cx));
            })
        });
        let start = form.read_with(&visual, |form, _| form.start.clone());
        visual.update(|window, cx| {
            start.update(cx, |field, cx| {
                cx.emit(super::TimeFieldEvent::Change(hour(15)));
                field.set_time(hour(15), window, cx);
            })
        });
        let end = form.read_with(&visual, |form, cx| form.end.read(cx).time());
        assert_eq!(end, hour(16));
    }

    #[gpui_kit::test]
    fn the_day_beside_the_form_moves_the_meeting(cx: &mut TestAppContext) {
        use crate::views::scheduler::{DAY_BLOCK_TAG, DAY_VIEW_TAG};
        use gpui_kit::{MouseButton, point, px, size};
        let (mut visual, form) = open(cx);
        visual.simulate_resize(size(px(1200.), px(900.)));
        let block = visual.debug_bounds(DAY_BLOCK_TAG).expect("block");
        let later = block.center() + point(px(0.), px(44.));
        visual.simulate_mouse_down(block.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(later, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(later, MouseButton::Left, Modifiers::default());
        let start = form.read_with(&visual, |form, cx| form.start.read(cx).time());
        assert_eq!(start.format("%H:%M").to_string(), "13:00");

        visual.simulate_resize(size(px(700.), px(900.)));
        assert!(visual.debug_bounds(DAY_VIEW_TAG).is_none(), "no room");
        visual.simulate_resize(size(px(1200.), px(900.)));
        assert!(visual.debug_bounds(DAY_VIEW_TAG).is_some());
        click(&mut visual, ALL_DAY_TAG);
        assert!(visual.debug_bounds(DAY_VIEW_TAG).is_none(), "all day");
    }

    #[gpui_kit::test]
    fn another_date_keeps_the_number_of_days(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        let (date, until) = form.read_with(&visual, |form, _| {
            (form.date.clone(), form.end_date.clone())
        });
        pick(&date, day(24), &mut visual);
        assert_eq!(end_date(&form, &visual), day(24));
        pick(&until, day(26), &mut visual);
        pick(&date, day(28), &mut visual);
        assert_eq!(end_date(&form, &visual), day(30));
        pick(&date, day(1), &mut visual);
        assert_eq!(end_date(&form, &visual), day(3));
    }

    #[gpui_kit::test]
    fn an_end_date_picked_first_waits_for_the_start(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        let (date, until) = form.read_with(&visual, |form, _| {
            (form.date.clone(), form.end_date.clone())
        });
        pick(&until, day(21), &mut visual);
        pick(&date, day(20), &mut visual);
        assert_eq!(end_date(&form, &visual), day(21));
        pick(&until, day(10), &mut visual);
        pick(&date, day(12), &mut visual);
        assert_eq!(end_date(&form, &visual), day(12));
    }

    #[gpui_kit::test]
    fn the_rooms_are_checked_until_the_last_day(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        let until = form.read_with(&visual, |form, _| form.end_date.clone());
        let checked = |visual: &VisualTestContext| {
            form.read_with(visual, |form, cx| {
                let window = form.room.read(cx).checked_window();
                window.map(|(start, end)| (end - start).num_minutes())
            })
        };
        pick(&until, day(25), &mut visual);
        assert_eq!(checked(&visual), Some(2 * 24 * 60 + 30));
        click(&mut visual, ALL_DAY_TAG);
        assert_eq!(checked(&visual), Some(3 * 24 * 60));
        pick(&until, day(22), &mut visual);
        assert_eq!(checked(&visual), None);
        visual.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.set_print_open(true, window, cx);
                assert!(!form.print_open && form.error.is_some());
            })
        });
    }

    #[gpui_kit::test]
    fn a_dragged_block_keeps_the_length_of_a_meeting_over_days(cx: &mut TestAppContext) {
        use crate::views::scheduler::DAY_BLOCK_TAG;
        use gpui_kit::{MouseButton, point, px, size};
        let (mut visual, form) = open_at((22, 0), (1, 0), cx);
        visual.simulate_resize(size(px(1200.), px(900.)));
        let until = form.read_with(&visual, |form, _| form.end_date.clone());
        pick(&until, day(24), &mut visual);
        let drag = |hours: f32, visual: &mut VisualTestContext| {
            let from = visual.debug_bounds(DAY_BLOCK_TAG).expect("block").center();
            let to = from + point(px(0.), px(44. * hours));
            visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            form.read_with(visual, |form, cx| {
                form.typed_times(cx)
                    .map(|(start, end)| (start.to_string(), end.to_string()))
                    .unwrap()
            })
        };
        assert_eq!(
            drag(-0.5, &mut visual),
            ("2026-12-23 21:30:00".into(), "2026-12-24 00:30:00".into())
        );
        assert_eq!(
            drag(-2.5, &mut visual),
            ("2026-12-23 19:00:00".into(), "2026-12-23 22:00:00".into())
        );
        pick(&until, day(24), &mut visual);
        visual.update(|window, cx| {
            form.update(cx, |form, cx| {
                let hour = |hour| chrono::NaiveTime::from_hms_opt(hour, 0, 0).unwrap();
                (form.start).update(cx, |field, cx| field.set_time(hour(22), window, cx));
                (form.end).update(cx, |field, cx| field.set_time(hour(1), window, cx));
            })
        });
        assert_eq!(
            drag(-1., &mut visual),
            ("2026-12-23 21:00:00".into(), "2026-12-24 00:00:00".into())
        );
    }

    #[gpui_kit::test]
    fn a_click_on_a_block_to_midnight_keeps_its_times(cx: &mut TestAppContext) {
        use crate::views::scheduler::DAY_BLOCK_TAG;
        use gpui_kit::{point, px, size};
        for minute in [30, 45, 50] {
            let (mut visual, form) = open_at((23, minute), (23, 59), cx);
            visual.simulate_resize(size(px(1200.), px(900.)));
            let block = visual.debug_bounds(DAY_BLOCK_TAG).expect("block");
            let bottom = point(block.center().x, block.bottom() - px(1.));
            for place in [bottom, block.center()] {
                visual.simulate_click(place, Modifiers::default());
                let times = form.read_with(&visual, |form, cx| {
                    [&form.start, &form.end].map(|field| field.read(cx).time().to_string())
                });
                assert_eq!(times, [format!("23:{minute}:00"), "23:59:00".to_owned()]);
            }
        }
    }

    #[gpui_kit::test]
    fn taking_the_first_weekday_off_checks_the_rooms_for_the_new_date(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        click(&mut visual, RECURRING_TAG);
        let day = |visual: &VisualTestContext| {
            form.read_with(visual, |form, cx| {
                let (start, _) = form.room.read(cx).checked_window().expect("a time");
                start.with_timezone(&chrono::Local).date_naive()
            })
        };
        assert_eq!(day(&visual).to_string(), "2026-12-23");
        for weekday in [chrono::Weekday::Fri, chrono::Weekday::Wed] {
            let tag: &'static str = Box::leak(series_day_selector(weekday).into_boxed_str());
            click(&mut visual, tag);
        }
        assert_eq!(day(&visual).to_string(), "2026-12-25");
    }

    #[gpui_kit::test]
    fn recurring_switches_the_series_on_and_off(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        let series = |visual: &VisualTestContext| {
            form.read_with(visual, |form, cx| {
                let series = form.series.read(cx);
                (series.repeat(), series.until(cx).map(|day| day.to_string()))
            })
        };
        assert!(visual.debug_bounds(SERIES_SUMMARY_TAG).is_none());
        click(&mut visual, RECURRING_TAG);
        assert!(visual.debug_bounds(SERIES_SUMMARY_TAG).is_some());
        assert!(matches!(series(&visual).0, Repeat::Weekly { every: 1, .. }));
        assert_eq!(series(&visual).1.as_deref(), Some("2027-06-23"));
        click(&mut visual, RECURRING_TAG);
        assert_eq!(series(&visual), (Repeat::Never, None));
        assert!(visual.debug_bounds(SERIES_SUMMARY_TAG).is_none());
    }

    #[gpui_kit::test]
    fn all_day_is_switched_by_a_click(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        click(&mut visual, ALL_DAY_TAG);
        assert!(form.read_with(&visual, |form, _| form.options.all_day));
        click(&mut visual, ALL_DAY_TAG);
        assert!(!form.read_with(&visual, |form, _| form.options.all_day));
    }

    #[gpui_kit::test]
    fn all_day_shows_the_time_as_free_until_the_user_picks(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        let show_as = |visual: &VisualTestContext| form.read_with(visual, |form, _| form.show_as());
        assert_eq!(show_as(&visual), ShowAs::Busy);
        click(&mut visual, ALL_DAY_TAG);
        assert_eq!(show_as(&visual), ShowAs::Free);
        click(&mut visual, ALL_DAY_TAG);
        assert_eq!(show_as(&visual), ShowAs::Busy);
        form.update(&mut visual, |form, cx| {
            form.set_show_as(ShowAs::OutOfOffice, cx)
        });
        click(&mut visual, ALL_DAY_TAG);
        assert_eq!(show_as(&visual), ShowAs::OutOfOffice);
    }

    #[gpui_kit::test]
    fn all_day_checks_the_rooms_for_the_day_of_the_mailbox(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        let app = form.read_with(&visual, |form, _| form.state.clone());
        app.update(&mut visual, |state, _| {
            state.own_time_zone = Some("Tokyo Standard Time".into())
        });
        let window = |visual: &VisualTestContext| {
            form.read_with(visual, |form, cx| {
                let (start, end) = form.room_window(cx).unwrap();
                (
                    start.format("%H:%M").to_string(),
                    (end - start).num_minutes(),
                )
            })
        };
        assert_eq!(window(&visual).1, 30);
        click(&mut visual, ALL_DAY_TAG);
        assert_eq!(window(&visual), ("15:00".to_owned(), 24 * 60));
    }

    #[test]
    fn the_people_of_an_existing_meeting_have_ids_of_their_own() {
        let guest = |name: &str| crate::call::Invitee {
            user_id: String::new(),
            name: name.into(),
            mail: Some(format!("{name}@example.invalid")),
        };
        let picks = super::picks(&[guest("mara"), guest("jonas")]);
        assert_eq!(picks[0].name, "mara");
        assert_eq!(picks[0].mail.as_deref(), Some("mara@example.invalid"));
        assert_eq!(picks[0].user_id, "email:mara@example.invalid");
        assert_eq!(picks[1].user_id, "email:jonas@example.invalid");
    }

    #[gpui_kit::test]
    fn the_typed_time_counts_in_the_picked_zone(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        assert!(visual.debug_bounds(super::TIME_ZONE_TAG).is_some());
        let tokyo = super::time_zone_choices()
            .into_iter()
            .find(|choice| choice.name == "Tokyo Standard Time");
        form.update(&mut visual, |form, cx| form.set_zone(tokyo, cx));
        let start = form.read_with(&visual, |form, cx| form.room_window(cx).unwrap().0);
        assert_eq!(start.format("%H:%M").to_string(), "03:00");
        click(&mut visual, ALL_DAY_TAG);
        assert!(visual.debug_bounds(super::TIME_ZONE_TAG).is_none());
    }

    #[gpui_kit::test]
    fn the_print_preview_has_what_the_form_has(cx: &mut TestAppContext) {
        use crate::views::meeting_print::PRINT_PREVIEW_TAG;
        let (mut visual, form) = open(cx);
        let guest = |index: usize| Pick {
            user_id: format!("guest-{index}"),
            name: format!("Guest {index}"),
            mail: None,
            aliases: Vec::new(),
            organization: None,
        };
        visual.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.title
                    .update(cx, |title, cx| title.set_value("Sync", window, cx));
                let place = "Library".to_owned();
                form.room
                    .update(cx, |room, cx| room.set_location(place, window, cx));
                form.people.update(cx, |people, cx| {
                    people.set_chips((0..7).map(guest).collect(), cx)
                });
                form.set_print_open(true, window, cx);
            })
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(PRINT_PREVIEW_TAG).is_some());
        let printed = form.read_with(&visual, |form, cx| form.printed(cx).unwrap());
        assert_eq!(
            (printed.title.as_str(), printed.required.len()),
            ("Sync", 7)
        );
        assert_eq!(printed.places, ["Library"]);
        assert_eq!(printed.start.format("%H:%M").to_string(), "12:00");
        click(&mut visual, super::PRINT_ALL_TAG);
        assert!(form.read_with(&visual, |form, _| form.print_all_people));
        visual.update(|window, cx| {
            form.update(cx, |form, cx| form.set_print_open(false, window, cx))
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(PRINT_PREVIEW_TAG).is_none());
    }

    #[gpui_kit::test]
    fn times_that_cannot_be_saved_are_not_printed(cx: &mut TestAppContext) {
        let (mut visual, form) = open_at((15, 0), (14, 0), cx);
        visual.update(|window, cx| {
            form.update(cx, |form, cx| {
                form.set_print_open(true, window, cx);
                assert!(!form.print_open && form.error.is_some());
                form.set_all_day(true, cx);
                form.set_print_open(true, window, cx);
                assert!(form.print_open && form.error.is_none());
                assert!(form.print_focus.is_focused(window));
                form.set_print_open(false, window, cx);
                form.date.update(cx, |date, cx| {
                    date.set_date(
                        gpui_kit::component::calendar::Date::Single(None),
                        window,
                        cx,
                    )
                });
                form.set_print_open(true, window, cx);
                assert!(!form.print_open && form.error.is_some(), "no date");
            })
        });
    }

    #[gpui_kit::test]
    fn the_teams_options_are_picked_in_place_of_the_form(cx: &mut TestAppContext) {
        use super::MEETING_OPTIONS_TAG;
        use calling::OptionPicks;
        use calling::meeting_options::BYPASS_CHOICES;
        let (mut visual, form) = open(cx);
        visual.simulate_resize(gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(1000.)));
        click(&mut visual, MEETING_OPTIONS_TAG);
        assert!(visual.debug_bounds(ALL_DAY_TAG).is_none());
        form.update(&mut visual, |form, _| {
            assert!(form.meeting_options.is_empty(), "nothing is preset");
        });
        // "Default" is the first entry and the current one.
        click(&mut visual, "pick-bypass");
        visual.simulate_keystrokes("down down enter");
        visual.run_until_parked();
        visual.update(|window, cx| {
            let form = form.read(cx);
            assert!(form.meeting_options_focus.contains_focused(window, cx));
            assert_eq!(
                form.meeting_options,
                OptionPicks {
                    bypass_lobby: Some(BYPASS_CHOICES[0].0),
                    ..Default::default()
                }
            );
        });
        click(&mut visual, MEETING_OPTIONS_TAG);
        assert!(visual.debug_bounds(ALL_DAY_TAG).is_some(), "back");
        form.update(&mut visual, |form, cx| {
            assert!(!form.meeting_options.is_empty(), "the pick is kept");
            form.options.teams_meeting = false;
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(MEETING_OPTIONS_TAG).is_none(),
            "without a Teams link there are none"
        );
    }

    #[gpui_kit::test]
    fn facilitator_pick_is_shown_only_when_copilot_is_available(cx: &mut TestAppContext) {
        use super::MEETING_OPTIONS_TAG;
        let (mut visual, form) = open(cx);
        visual.simulate_resize(gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(1000.)));
        click(&mut visual, MEETING_OPTIONS_TAG);
        assert!(
            visual.debug_bounds("pick-facilitator").is_some(),
            "shown in demo mode where Copilot is available"
        );

        let state = form.read_with(&visual, |form, _| form.state.clone());
        form.update(&mut visual, |form, _| {
            form.meeting_options.facilitator = Some(true);
        });
        state.update(&mut visual, |state, cx| {
            state.mode.demo = false;
            state.copilot_licence = Some(false);
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("pick-facilitator").is_none(),
            "hidden when the account has no Copilot licence"
        );
        form.read_with(&visual, |form, _| {
            assert_eq!(
                form.meeting_options.facilitator, None,
                "stale facilitator pick is cleared when Copilot becomes unavailable"
            );
        });

        state.update(&mut visual, |state, cx| {
            state.copilot_licence = Some(true);
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            visual.debug_bounds("pick-facilitator").is_some(),
            "shown when the account has a Copilot licence"
        );
    }

    fn labelled(
        mandatory: bool,
        preset: bool,
        cx: &mut TestAppContext,
    ) -> (VisualTestContext, Entity<MeetingForm>) {
        use chatsvc::sensitivity_labels::{LabelPolicy, SensitivityLabel};
        let (mut visual, form) = open(cx);
        let label = |priority: u128, name: &str| SensitivityLabel {
            id: uuid::Uuid::from_u128(priority),
            name: name.to_owned(),
            parent: None,
            priority: priority as i64,
            for_own_meetings: true,
            is_default: preset && priority == 2,
        };
        let policy = LabelPolicy {
            mandatory,
            lowering_needs_reason: true,
        };
        let state = form.read_with(&visual, |form, _| form.state.clone());
        state.update(&mut visual, |state, cx| {
            let labels = vec![label(2, "Internal"), label(1, "Public")];
            state.sensitivity_labels.set_for_test(labels, policy);
            cx.notify();
        });
        visual.run_until_parked();
        (visual, form)
    }

    fn pick_label(form: &Entity<MeetingForm>, name: &str, visual: &mut VisualTestContext) {
        form.update(visual, |form, cx| {
            let label = (form.label_choices(cx).into_iter())
                .find(|choice| choice.name == name)
                .unwrap();
            form.meeting_options.sensitivity_label = Some(calling::LabelPick {
                label,
                lowering_reason: None,
                preset: false,
            });
        });
    }

    #[gpui_kit::test]
    fn a_new_meeting_starts_with_the_label_of_the_organization(cx: &mut TestAppContext) {
        let (mut visual, form) = labelled(false, true, cx);
        assert!(visual.debug_bounds(super::SENSITIVITY_TAG).is_some());
        form.read_with(&visual, |form, cx| {
            let names: Vec<_> = form.label_choices(cx).into_iter().map(|c| c.name).collect();
            assert_eq!(names, ["", "Public", "Internal"]);
            assert_eq!(form.label_pick(cx).unwrap().label.name, "Internal");
            assert!(!form.label_reason_missing(cx) && !form.changed(cx));
        });
        pick_label(&form, "Public", &mut visual);
        assert!(form.read_with(&visual, |form, cx| form.label_reason_missing(cx)));
        form.update(&mut visual, |form, cx| {
            let pick = form.meeting_options.sensitivity_label.as_mut().unwrap();
            pick.lowering_reason = Some("Not needed".into());
            assert!(!form.label_reason_missing(cx));
            form.options.teams_meeting = false;
            assert!(
                form.label_pick(cx).is_none(),
                "only Teams meetings have one"
            );
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(super::SENSITIVITY_TAG).is_none());
    }

    #[gpui_kit::test]
    fn ctrl_s_saves_the_meeting_from_a_text_field(cx: &mut TestAppContext) {
        use crate::views::shortcuts::{Scope, bind_scopes};

        let (mut visual, form) = labelled(true, false, cx);
        visual.update(|window, cx| {
            bind_scopes(cx, &[Scope::MeetingForm]);
            let title = form.read(cx).title.clone();
            title.update(cx, |title, cx| title.focus(window, cx));
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("ctrl-s");
        let required = crate::i18n::tr("calls.meeting.label_required");
        visual.update(|_, cx| assert_eq!(form.read(cx).error, Some(required)));
    }

    #[gpui_kit::test]
    fn a_meeting_without_the_required_label_is_not_saved(cx: &mut TestAppContext) {
        let (mut visual, form) = labelled(true, false, cx);
        let submit = |visual: &mut VisualTestContext| {
            visual.update(|window, cx| {
                form.update(cx, |form, cx| {
                    form.title
                        .update(cx, |title, cx| title.set_value("Plan", window, cx));
                    form.submit(window, cx);
                    (form.sending, form.error.clone())
                })
            })
        };
        let required = crate::i18n::tr("calls.meeting.label_required");
        assert_eq!(submit(&mut visual), (false, Some(required)));
        pick_label(&form, "Public", &mut visual);
        assert_eq!(submit(&mut visual), (true, None));
    }

    #[gpui_kit::test]
    fn an_optional_person_alone_makes_it_an_invitation(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        assert!(!form.read_with(&visual, |form, cx| form.invites(cx)));
        click(&mut visual, ADD_OPTIONAL_TAG);
        assert!(visual.debug_bounds("new-meeting/optional-people").is_some());
        let optional = form.read_with(&visual, |form, _| form.optional.clone());
        optional.update(&mut visual, |people, cx| {
            people.set_chips(
                vec![Pick {
                    user_id: "jonas".into(),
                    name: "Jonas".into(),
                    mail: None,
                    aliases: Vec::new(),
                    organization: None,
                }],
                cx,
            )
        });
        assert!(form.read_with(&visual, |form, cx| form.invites(cx)));
    }

    #[gpui_kit::test]
    fn categories_that_arrive_late_show_up_only_with_an_outlook_calendar(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        assert!(visual.debug_bounds(CATEGORY_TAG).is_none());
        let app = form.read_with(&visual, |form, _| form.state.clone());
        app.update(&mut visual, |state, cx| {
            state.outlook_categories = vec![graph::OutlookCategory {
                name: "Blue category".into(),
                preset: Some(7),
            }];
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds(CATEGORY_TAG).is_some());
        form.update(&mut visual, |form, cx| {
            form.saves_to_outlook = false;
            assert!(form.categories(cx).is_empty());
        });
    }

    #[gpui_kit::test]
    fn picking_a_category_again_takes_it_off(cx: &mut TestAppContext) {
        let (mut visual, form) = open(cx);
        form.update(&mut visual, |form, cx| {
            form.toggle_category("Blue category", cx);
            form.toggle_category("Green category", cx);
            form.toggle_category("Blue category", cx);
            assert_eq!(form.options.categories, ["Green category"]);
        });
    }
}
