//! How a new meeting repeats: the "Recurring" part of the event form of Teams.

use app_ui_kit::spoken::joined;
use chatsvc::{MonthDay, Repeat, week_of_month};
use chrono::{Datelike as _, Days, Months, NaiveDate, NaiveTime, Weekday, WeekdaySet};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::calendar::Date;
use gpui_kit::component::date_picker::{DatePicker, DatePickerState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::radio::Radio;
use gpui_kit::component::time_field::{TimeFieldEvent, TimeFieldState};
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use app_base::ui_locale::active_language;

use super::new_meeting_dialog::DATE_FIELD_WIDTH;
use super::scheduler::FormTimeFields;
use super::widgets::date_field;
use crate::format::{
    WeekdayWidth, clock_label, day_month_label, month_name, month_name_of_a_day,
    regional_first_day, weekday_date_year_label, weekday_name,
};
use crate::i18n::{tr, tr_with};
use crate::theme;

const LABEL_SIZE: f32 = 12.;
const GAP: f32 = 8.;
const DAY_SIZE: f32 = 32.;
const MENU_HEIGHT: f32 = 320.;
const MAX_EVERY: u32 = 99;
const WEEKS: [&str; 5] = [
    "calls.meeting.week_first",
    "calls.meeting.week_second",
    "calls.meeting.week_third",
    "calls.meeting.week_fourth",
    "calls.meeting.week_last",
];
pub const REPEAT_UNTIL_TAG: &str = "new-meeting/repeat-until";
pub const SERIES_SUMMARY_TAG: &str = "new-meeting/series-summary";

/// Debug selector of the round button of a day.
pub fn series_day_selector(day: Weekday) -> String {
    format!("new-meeting/series-day/{}", day.num_days_from_monday())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Day,
    Week,
    Month,
    Year,
}

impl Unit {
    const ALL: [Unit; 4] = [Unit::Day, Unit::Week, Unit::Month, Unit::Year];

    fn of(repeat: Repeat) -> Option<Unit> {
        match repeat {
            Repeat::Never => None,
            Repeat::Daily { .. } => Some(Unit::Day),
            Repeat::Weekly { .. } => Some(Unit::Week),
            Repeat::Monthly { .. } => Some(Unit::Month),
            Repeat::Yearly { .. } => Some(Unit::Year),
        }
    }

    fn label(self) -> String {
        tr(match self {
            Unit::Day => "calls.meeting.unit_day",
            Unit::Week => "calls.meeting.unit_week",
            Unit::Month => "calls.meeting.unit_month",
            Unit::Year => "calls.meeting.unit_year",
        })
    }

    /// How long a series runs in Teams when nobody picks an end.
    fn default_length(self) -> Option<Months> {
        match self {
            Unit::Day => Some(Months::new(3)),
            Unit::Week => Some(Months::new(6)),
            Unit::Month => Some(Months::new(12)),
            Unit::Year => None,
        }
    }
}

fn every(repeat: Repeat) -> u32 {
    match repeat {
        Repeat::Daily { every } | Repeat::Weekly { every, .. } | Repeat::Monthly { every, .. } => {
            every
        }
        Repeat::Never | Repeat::Yearly { .. } => 1,
    }
}

fn with_every(repeat: Repeat, count: u32) -> Repeat {
    let mut repeat = repeat;
    if let Repeat::Daily { every } | Repeat::Weekly { every, .. } | Repeat::Monthly { every, .. } =
        &mut repeat
    {
        *every = count;
    }
    repeat
}

fn join_days(days: &[String]) -> String {
    match days {
        [] => String::new(),
        [day] => day.clone(),
        [first, last] => tr_with(
            "calls.meeting.two_days",
            &[("first", first), ("last", last)],
        ),
        [days @ .., last] => tr_with(
            "calls.meeting.many_days",
            &[("days", days.join(", ").as_str()), ("last", last)],
        ),
    }
}

/// Weekdays and months in the middle of a sentence. The catalog has them as they stand alone.
fn inside_sentence(name: String) -> String {
    const LOWERCASE: [&str; 9] = ["es", "fr", "it", "nl", "pl", "pt-BR", "ru", "sk", "uk"];
    match LOWERCASE.contains(&active_language().as_str()) {
        true => name.to_lowercase(),
        false => name,
    }
}

fn weekday_text(day: Weekday) -> String {
    inside_sentence(weekday_name(day, WeekdayWidth::Full))
}

fn month_text(date: NaiveDate) -> String {
    inside_sentence(month_name(date))
}

/// A label starts with a capital, also in languages where it begins with a weekday.
fn as_label(text: String) -> String {
    let mut letters = text.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => text,
    }
}

/// The label of a round day button. Vietnamese numbers its days: T2, T3, ...
fn day_letter(day: Weekday) -> String {
    let short = weekday_name(day, WeekdayWidth::Short);
    match short.chars().any(|letter| letter.is_ascii_digit()) {
        true => short,
        false => weekday_name(day, WeekdayWidth::Letter),
    }
}

/// "December 20"
fn day_of_month(date: NaiveDate) -> String {
    /// The month has another ending after a day here, and the catalog has only one form.
    const NUMERIC: [&str; 4] = ["pl", "ru", "sk", "uk"];
    if NUMERIC.contains(&active_language().as_str()) {
        return day_month_label(date);
    }
    let month = inside_sentence(month_name_of_a_day(date));
    tr_with(
        "calls.meeting.month_day",
        &[
            ("month", month.as_str()),
            ("day", date.day().to_string().as_str()),
        ],
    )
}

/// "every third Sunday"
fn pattern_text(repeat: Repeat, date: NaiveDate) -> String {
    let count = every(repeat).to_string();
    let once = every(repeat) == 1;
    let day = date.day().to_string();
    let week = tr(WEEKS[week_of_month(date)]);
    let weekday = weekday_text(date.weekday());
    let month = month_text(date);
    let args = |names: &[&str]| -> Vec<(&'static str, String)> {
        [
            ("count", &count),
            ("day", &day),
            ("week", &week),
            ("weekday", &weekday),
            ("month", &month),
        ]
        .into_iter()
        .filter(|(name, _)| names.contains(name))
        .map(|(name, value)| (name, value.clone()))
        .collect()
    };
    let text = |key: &str, names: &[&str]| {
        let args = args(names);
        let args: Vec<(&str, &str)> = args.iter().map(|(name, value)| (*name, &**value)).collect();
        tr_with(key, &args)
    };
    match repeat {
        Repeat::Never => String::new(),
        Repeat::Daily { .. } if once => tr("calls.meeting.every_day"),
        Repeat::Daily { .. } => text("calls.meeting.every_days", &["count"]),
        Repeat::Weekly { days, .. } => {
            let days: Vec<String> = days.iter(regional_first_day()).map(weekday_text).collect();
            let days = join_days(&days);
            match once {
                true => tr_with("calls.meeting.every_week", &[("days", &days)]),
                false => tr_with(
                    "calls.meeting.every_weeks",
                    &[("count", &count), ("days", &days)],
                ),
            }
        }
        Repeat::Monthly {
            on: MonthDay::Date, ..
        } => match once {
            true => text("calls.meeting.every_month_date", &["day"]),
            false => text("calls.meeting.every_months_date", &["day", "count"]),
        },
        Repeat::Monthly {
            on: MonthDay::Weekday,
            ..
        } => match once {
            true => text("calls.meeting.every_month_weekday", &["week", "weekday"]),
            false => text(
                "calls.meeting.every_months_weekday",
                &["week", "weekday", "count"],
            ),
        },
        Repeat::Yearly { on: MonthDay::Date } => tr_with(
            "calls.meeting.every_year_date",
            &[("date", &day_of_month(date))],
        ),
        Repeat::Yearly {
            on: MonthDay::Weekday,
        } => text(
            "calls.meeting.every_year_weekday",
            &["week", "weekday", "month"],
        ),
    }
}

/// "Occurs every Sunday from 12:30 PM to 1:00 PM effective Sun 12/20/2026 until Sun 6/13/2027".
/// A whole day has no `times`. A meeting over midnight says after how many days it ends, "1:00 AM (+1)".
fn summary(
    repeat: Repeat,
    (date, end_date): (NaiveDate, NaiveDate),
    times: Option<(NaiveTime, NaiveTime)>,
    until: Option<NaiveDate>,
) -> String {
    let pattern = pattern_text(repeat, date);
    let first = weekday_date_year_label(date);
    let mut args = vec![("pattern", pattern.as_str()), ("date", first.as_str())];
    let clocks = times.map(|(start, end)| {
        let end = match (end_date - date).num_days() {
            nights @ 1.. => format!("{} (+{nights})", clock_label(&end)),
            _ => clock_label(&end),
        };
        (clock_label(&start), end)
    });
    if let Some((start, end)) = &clocks {
        args.extend([("start", start.as_str()), ("end", end.as_str())]);
    }
    let last = until.map(weekday_date_year_label);
    if let Some(last) = &last {
        args.push(("until", last));
    }
    let key = match (clocks.is_some(), last.is_some()) {
        (true, true) => "calls.meeting.series_until",
        (true, false) => "calls.meeting.series_no_end",
        (false, true) => "calls.meeting.series_all_day_until",
        (false, false) => "calls.meeting.series_all_day_no_end",
    };
    tr_with(key, &args)
}

pub struct SeriesField {
    date: Entity<DatePickerState>,
    start: Entity<TimeFieldState>,
    end_date: Entity<DatePickerState>,
    end: Entity<TimeFieldState>,
    /// Empty for a series without an end.
    until: Entity<DatePickerState>,
    repeat: Repeat,
    all_day: bool,
    _subscriptions: Vec<Subscription>,
}

impl SeriesField {
    pub fn new(when: FormTimeFields, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let FormTimeFields {
            date,
            start,
            end_date,
            end,
        } = when;
        let until = date_field(None, window, cx);
        let subscriptions = vec![
            // The Scheduler moves the date too, and tells it with a notify only.
            cx.observe_in(&date, window, |series, _, window, cx| {
                series.follow_date(window, cx)
            }),
            cx.observe(&until, |_, _, cx| cx.notify()),
            cx.observe(&end_date, |_, _, cx| cx.notify()),
            cx.subscribe(&start, |_, _, _: &TimeFieldEvent, cx| cx.notify()),
            cx.subscribe(&end, |_, _, _: &TimeFieldEvent, cx| cx.notify()),
        ];
        SeriesField {
            date,
            start,
            end_date,
            end,
            until,
            repeat: Repeat::Never,
            all_day: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    /// The last day of the series. `None` without an end.
    pub fn until(&self, cx: &App) -> Option<NaiveDate> {
        (self.repeat != Repeat::Never)
            .then(|| self.until.read(cx).date().start())
            .flatten()
    }

    pub fn set_all_day(&mut self, all_day: bool, cx: &mut Context<Self>) {
        self.all_day = all_day;
        cx.notify();
    }

    /// Starts like Teams: every week on the day of the meeting.
    pub fn set_recurring(&mut self, recurring: bool, window: &mut Window, cx: &mut Context<Self>) {
        match recurring {
            true => self.set_unit(Unit::Week, window, cx),
            false => {
                self.repeat = Repeat::Never;
                cx.notify();
            }
        }
    }

    fn first_day(&self, cx: &App) -> Option<NaiveDate> {
        self.date.read(cx).date().start()
    }

    fn set_unit(&mut self, unit: Unit, window: &mut Window, cx: &mut Context<Self>) {
        let Some(date) = self.first_day(cx) else {
            return;
        };
        if Unit::of(self.repeat) == Some(unit) {
            return;
        }
        let every = every(self.repeat);
        self.repeat = match unit {
            Unit::Day => Repeat::Daily { every },
            Unit::Week => Repeat::Weekly {
                every,
                days: WeekdaySet::single(date.weekday()),
                week_start: regional_first_day(),
            },
            Unit::Month => Repeat::Monthly {
                every,
                on: MonthDay::Date,
            },
            Unit::Year => Repeat::Yearly { on: MonthDay::Date },
        };
        self.reset_until(window, cx);
        cx.notify();
    }

    fn reset_until(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let end = self
            .first_day(cx)
            .zip(Unit::of(self.repeat).and_then(Unit::default_length))
            .and_then(|(date, length)| date.checked_add_months(length));
        self.until.update(cx, |until, cx| {
            until.set_date(Date::Single(end), window, cx)
        });
    }

    /// The first meeting is always part of the series, and never after its end.
    fn follow_date(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(date) = self.first_day(cx) else {
            return;
        };
        if let Repeat::Weekly { days, .. } = &mut self.repeat
            && !days.contains(date.weekday())
        {
            if days.len() == 1 {
                *days = WeekdaySet::EMPTY;
            }
            days.insert(date.weekday());
        }
        // A yearly series has no end to go back to. Saving says that the picked one is too early.
        let has_default = Unit::of(self.repeat)
            .and_then(Unit::default_length)
            .is_some();
        if has_default && self.until(cx).is_some_and(|until| until < date) {
            self.reset_until(window, cx);
        }
        cx.notify();
    }

    /// A day taken off a daily series leaves a weekly one. When it is the day of the first meeting,
    /// that one moves to the next day of the series.
    fn toggle_day(&mut self, day: Weekday, window: &mut Window, cx: &mut Context<Self>) {
        let (every, mut days, week_start) = match self.repeat {
            Repeat::Daily { every } => (every, WeekdaySet::ALL, regional_first_day()),
            Repeat::Weekly {
                every,
                days,
                week_start,
            } => (every, days, week_start),
            _ => return,
        };
        if !days.remove(day) {
            days.insert(day);
        }
        if days.is_empty() {
            return;
        }
        self.repeat = Repeat::Weekly {
            every,
            days,
            week_start,
        };
        let next = self.first_day(cx).and_then(|date| {
            (0..7)
                .filter_map(|ahead| date.checked_add_days(Days::new(ahead)))
                .find(|date| days.contains(date.weekday()))
        });
        if let Some(next) = next.filter(|next| Some(*next) != self.first_day(cx)) {
            self.date
                .update(cx, |date, cx| date.set_date(next, window, cx));
        }
        cx.notify();
    }

    fn set_month_day(&mut self, day: MonthDay, cx: &mut Context<Self>) {
        if let Repeat::Monthly { on, .. } | Repeat::Yearly { on } = &mut self.repeat {
            *on = day;
        }
        cx.notify();
    }

    fn every_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let field = cx.entity();
        let current = every(self.repeat);
        Button::new("series-every")
            .outline()
            .small()
            .label(current.to_string())
            .accessibility_label(joined([
                tr("calls.meeting.repeat_every"),
                current.to_string(),
            ]))
            .icon(IconName::ChevronDown)
            .dropdown_menu(move |menu, _, _| {
                let menu = menu.max_h(px(MENU_HEIGHT)).scrollable(true);
                (1..=MAX_EVERY).fold(menu, |menu, count| {
                    let field = field.clone();
                    menu.item(
                        PopupMenuItem::new(count.to_string())
                            .checked(count == current)
                            .on_click(move |_, _, cx| {
                                field.update(cx, |field, cx| {
                                    field.repeat = with_every(field.repeat, count);
                                    cx.notify();
                                })
                            }),
                    )
                })
            })
            .listbox()
    }

    fn unit_button(&self, unit: Unit, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let field = cx.entity();
        Button::new("series-unit")
            .outline()
            .small()
            .label(unit.label())
            .accessibility_label(joined([tr("calls.meeting.repeat_every"), unit.label()]))
            .icon(IconName::ChevronDown)
            .dropdown_menu(move |menu, _, _| {
                Unit::ALL.into_iter().fold(menu, |menu, choice| {
                    let field = field.clone();
                    menu.item(
                        PopupMenuItem::new(choice.label())
                            .checked(choice == unit)
                            .on_click(move |_, window, cx| {
                                field.update(cx, |field, cx| field.set_unit(choice, window, cx))
                            }),
                    )
                })
            })
            .listbox()
    }

    fn day_buttons(&self, days: WeekdaySet, cx: &mut Context<Self>) -> Div {
        let week = WeekdaySet::ALL.iter(regional_first_day());
        h_flex().gap(px(GAP)).children(week.map(|day| {
            let on = days.contains(day);
            Button::new(("series-day", day.num_days_from_monday() as usize))
                .debug_selector(move || series_day_selector(day))
                .when_else(on, |button| button.primary(), |button| button.outline())
                .toggled(on)
                .size(px(DAY_SIZE))
                .rounded(px(DAY_SIZE / 2.))
                .label(day_letter(day))
                .accessibility_label(weekday_name(day, WeekdayWidth::Full))
                .tooltip(weekday_name(day, WeekdayWidth::Full))
                .on_click(
                    cx.listener(move |field, _, window, cx| field.toggle_day(day, window, cx)),
                )
        }))
    }

    /// "On day 20" or "On the third Sunday"
    fn month_days(
        &self,
        on: MonthDay,
        yearly: bool,
        date: NaiveDate,
        cx: &mut Context<Self>,
    ) -> Div {
        let week = tr(WEEKS[week_of_month(date)]);
        let weekday = weekday_text(date.weekday());
        let (by_date, by_weekday) = match yearly {
            true => (
                tr_with("calls.meeting.on_date", &[("date", &day_of_month(date))]),
                tr_with(
                    "calls.meeting.on_weekday_of",
                    &[
                        ("week", &week),
                        ("weekday", &weekday),
                        ("month", &month_text(date)),
                    ],
                ),
            ),
            false => (
                tr_with(
                    "calls.meeting.on_day",
                    &[("day", date.day().to_string().as_str())],
                ),
                tr_with(
                    "calls.meeting.on_weekday",
                    &[("week", &week), ("weekday", &weekday)],
                ),
            ),
        };
        let choice = |id: &'static str, day: MonthDay, label: String, cx: &mut Context<Self>| {
            Radio::new(id)
                .checked(on == day)
                .label(as_label(label))
                .on_click(cx.listener(move |field, _, _, cx| field.set_month_day(day, cx)))
        };
        v_flex()
            .gap(px(GAP))
            .child(choice("series-on-date", MonthDay::Date, by_date, cx))
            .child(choice(
                "series-on-weekday",
                MonthDay::Weekday,
                by_weekday,
                cx,
            ))
    }
}

impl Render for SeriesField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((unit, date)) = Unit::of(self.repeat).zip(self.first_day(cx)) else {
            return div();
        };
        let days = match self.repeat {
            Repeat::Daily { every: 1 } => Some(self.day_buttons(WeekdaySet::ALL, cx)),
            Repeat::Weekly { days, .. } => Some(self.day_buttons(days, cx)),
            Repeat::Monthly { on, .. } => Some(self.month_days(on, false, date, cx)),
            Repeat::Yearly { on } => Some(self.month_days(on, true, date, cx)),
            Repeat::Never | Repeat::Daily { .. } => None,
        };
        let times = (!self.all_day).then(|| {
            let time = |field: &Entity<TimeFieldState>| field.read(cx).time();
            (time(&self.start), time(&self.end))
        });
        let until = self.until(cx);
        let end_date = self.end_date.read(cx).date().start().unwrap_or(date);
        let text = summary(self.repeat, (date, end_date), times, until);
        // Without an end date only the placeholder is drawn, so it is part of the name.
        let no_end = tr("calls.meeting.repeat_no_end");
        let until_name = match until {
            Some(_) => tr("calls.meeting.repeat_until"),
            None => joined([tr("calls.meeting.repeat_until"), no_end.clone()]),
        };
        let muted = |text: String| {
            div()
                .text_size(px(LABEL_SIZE))
                .text_color(theme::text_muted())
                .child(text)
        };
        v_flex()
            .debug_selector(|| "new-meeting/series".into())
            .gap(px(GAP))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(GAP))
                    .items_center()
                    .child(muted(tr("calls.meeting.repeat_every")))
                    .when(unit != Unit::Year, |row| row.child(self.every_button(cx)))
                    .child(self.unit_button(unit, cx))
                    .when(until.is_some(), |row| {
                        row.child(muted(tr("calls.meeting.repeat_until")))
                    })
                    .child(
                        div()
                            .debug_selector(|| REPEAT_UNTIL_TAG.into())
                            .w(px(DATE_FIELD_WIDTH))
                            .child(
                                DatePicker::new(&self.until)
                                    .accessibility_label(until_name)
                                    .cleanable(true)
                                    .placeholder(no_end),
                            ),
                    ),
            )
            .children(days)
            .child(muted(text).debug_selector(|| SERIES_SUMMARY_TAG.into()))
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::{MonthDay, Repeat};
    use chrono::{NaiveDate, NaiveTime, Weekday};
    use gpui_kit::component::date_picker::DatePickerState;
    use gpui_kit::component::time_field::TimeFieldState;
    use gpui_kit::{
        AppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext, WindowOptions,
    };

    use super::{FormTimeFields, SeriesField, Unit, as_label, series_day_selector, summary};

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    /// A series from the third Sunday of December 2026, 12:30 to 13:00.
    fn open(cx: &mut TestAppContext) -> (VisualTestContext, Entity<SeriesField>) {
        cx.update(gpui_kit::init);
        let time = |hour, minute| NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
        let (handle, field) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let [day, end_date] = [date(2026, 12, 20); 2].map(|date| {
                    cx.new(|cx| {
                        let mut picker = DatePickerState::new(window, cx);
                        picker.set_date(date, window, cx);
                        picker
                    })
                });
                let mut time_field = |value| {
                    cx.new(|cx| {
                        let mut field = TimeFieldState::new(window, cx);
                        field.set_time(value, window, cx);
                        field
                    })
                };
                let (start, end) = (time_field(time(12, 30)), time_field(time(13, 0)));
                let when = FormTimeFields {
                    date: day,
                    start,
                    end_date,
                    end,
                };
                cx.new(|cx| {
                    let mut field = SeriesField::new(when, window, cx);
                    field.set_recurring(true, window, cx);
                    field
                })
            })
            .unwrap()
        });
        cx.run_until_parked();
        (VisualTestContext::from_window(handle, cx), field)
    }

    fn set_unit(visual: &mut VisualTestContext, field: &Entity<SeriesField>, unit: Unit) {
        visual.update(|window, cx| field.update(cx, |field, cx| field.set_unit(unit, window, cx)));
        visual.run_until_parked();
    }

    fn toggle(visual: &mut VisualTestContext, day: Weekday) {
        let tag: &'static str = Box::leak(series_day_selector(day).into_boxed_str());
        let bounds = visual.debug_bounds(tag).expect(tag);
        visual.simulate_click(bounds.center(), Modifiers::default());
        visual.run_until_parked();
    }

    fn days(visual: &VisualTestContext, field: &Entity<SeriesField>) -> Vec<Weekday> {
        match field.read_with(visual, |field, _| field.repeat()) {
            Repeat::Weekly { days, .. } => days.iter(Weekday::Mon).collect(),
            other => panic!("not weekly: {other:?}"),
        }
    }

    fn first_day(visual: &VisualTestContext, field: &Entity<SeriesField>) -> Option<NaiveDate> {
        field.read_with(visual, |field, cx| field.first_day(cx))
    }

    #[gpui_kit::test]
    fn each_unit_starts_with_an_end_date_of_its_own(cx: &mut TestAppContext) {
        let (mut visual, field) = open(cx);
        let until =
            |visual: &VisualTestContext| field.read_with(visual, |field, cx| field.until(cx));
        assert_eq!(days(&visual, &field), [Weekday::Sun]);
        assert_eq!(until(&visual), Some(date(2027, 6, 20)));
        set_unit(&mut visual, &field, Unit::Day);
        assert_eq!(until(&visual), Some(date(2027, 3, 20)));
        set_unit(&mut visual, &field, Unit::Month);
        assert_eq!(until(&visual), Some(date(2027, 12, 20)));
        set_unit(&mut visual, &field, Unit::Year);
        assert_eq!(until(&visual), None);
    }

    #[gpui_kit::test]
    fn the_first_meeting_stays_on_a_day_of_the_series(cx: &mut TestAppContext) {
        let (mut visual, field) = open(cx);
        toggle(&mut visual, Weekday::Sun);
        assert_eq!(days(&visual, &field), [Weekday::Sun], "the last day stays");
        toggle(&mut visual, Weekday::Wed);
        toggle(&mut visual, Weekday::Sun);
        assert_eq!(days(&visual, &field), [Weekday::Wed]);
        assert_eq!(first_day(&visual, &field), Some(date(2026, 12, 23)));

        let picker = field.read_with(&visual, |field, _| field.date.clone());
        visual.update(|window, cx| {
            picker.update(cx, |picker, cx| {
                picker.set_date(date(2026, 12, 25), window, cx)
            })
        });
        visual.run_until_parked();
        assert_eq!(days(&visual, &field), [Weekday::Fri]);
    }

    #[gpui_kit::test]
    fn the_end_follows_a_first_meeting_after_it(cx: &mut TestAppContext) {
        let (mut visual, field) = open(cx);
        let pick = |visual: &mut VisualTestContext, first: bool, day: NaiveDate| {
            let picker = field.read_with(visual, |field, _| match first {
                true => field.date.clone(),
                false => field.until.clone(),
            });
            visual.update(|window, cx| {
                picker.update(cx, |picker, cx| picker.set_date(day, window, cx))
            });
            visual.run_until_parked();
        };
        let until =
            |visual: &VisualTestContext| field.read_with(visual, |field, cx| field.until(cx));
        pick(&mut visual, true, date(2027, 8, 1));
        assert_eq!(until(&visual), Some(date(2028, 2, 1)));
        // A picked end of a yearly series is not dropped: it would go on for ever.
        set_unit(&mut visual, &field, Unit::Year);
        pick(&mut visual, false, date(2030, 1, 1));
        pick(&mut visual, true, date(2031, 1, 1));
        assert_eq!(until(&visual), Some(date(2030, 1, 1)));
    }

    #[gpui_kit::test]
    fn a_daily_series_without_a_day_is_weekly(cx: &mut TestAppContext) {
        let (mut visual, field) = open(cx);
        set_unit(&mut visual, &field, Unit::Day);
        toggle(&mut visual, Weekday::Sat);
        assert_eq!(days(&visual, &field).len(), 6);
        assert!(!days(&visual, &field).contains(&Weekday::Sat));
        assert_eq!(first_day(&visual, &field), Some(date(2026, 12, 20)));
    }

    #[test]
    fn a_label_starts_with_a_capital() {
        let label = |text: &str| as_label(text.to_owned());
        assert_eq!(label("domingo, 3º/3ª do mês"), "Domingo, 3º/3ª do mês");
        assert_eq!(label("środa"), "Środa");
        assert_eq!(label(""), "");
    }

    #[test]
    fn the_summary_reads_like_teams() {
        let _guard = app_base::ui_locale::locale_test_lock();
        crate::format::set_date_locale(Some("en-US"));
        let sunday = date(2026, 12, 20);
        let time = |hour, minute| NaiveTime::from_hms_opt(hour, minute, 0).unwrap();
        let times = Some((time(12, 30), time(13, 0)));
        let text = |repeat, until| summary(repeat, (sunday, sunday), times, until);
        let weekly = |days: &[Weekday]| Repeat::weekly_on(days.iter().copied());
        assert_eq!(
            text(weekly(&[Weekday::Sun]), Some(date(2027, 6, 13))),
            "Occurs every Sunday from 12:30 PM to 1:00 PM effective Sun 12/20/2026 until Sun 6/13/2027"
        );
        assert_eq!(
            text(
                weekly(&[Weekday::Sun, Weekday::Mon, Weekday::Tue, Weekday::Wed]),
                Some(date(2027, 6, 22))
            ),
            "Occurs every Sunday, Monday, Tuesday, and Wednesday from 12:30 PM to 1:00 PM effective Sun 12/20/2026 until Tue 6/22/2027"
        );
        assert_eq!(
            text(Repeat::Daily { every: 1 }, Some(date(2027, 3, 20))),
            "Occurs every day from 12:30 PM to 1:00 PM effective Sun 12/20/2026 until Sat 3/20/2027"
        );
        let monthly = |on| Repeat::Monthly { every: 1, on };
        assert_eq!(
            text(monthly(MonthDay::Date), Some(date(2027, 12, 20))),
            "Occurs on day 20 of every month from 12:30 PM to 1:00 PM effective Sun 12/20/2026 until Mon 12/20/2027"
        );
        assert_eq!(
            text(monthly(MonthDay::Weekday), Some(date(2027, 12, 20))),
            "Occurs every third Sunday from 12:30 PM to 1:00 PM effective Sun 12/20/2026 until Mon 12/20/2027"
        );
        assert_eq!(
            text(Repeat::Yearly { on: MonthDay::Date }, None),
            "Occurs every December 20 from 12:30 PM to 1:00 PM effective Sun 12/20/2026"
        );
        let start = |repeat| {
            let text = text(repeat, None);
            text.split(" from ").next().unwrap().to_owned()
        };
        let second_week = Repeat::Weekly {
            every: 2,
            days: [Weekday::Sun, Weekday::Mon].into_iter().collect(),
            week_start: Weekday::Sun,
        };
        assert_eq!(
            start(second_week),
            "Occurs every 2 weeks on Sunday and Monday"
        );
        assert_eq!(
            start(Repeat::Yearly {
                on: MonthDay::Weekday
            }),
            "Occurs every third Sunday of December"
        );
        app_base::ui_locale::apply_locale("pl");
        let polish = text(monthly(MonthDay::Weekday), None);
        assert!(polish.contains("niedziela, 3. w miesiącu"), "{polish}");
        app_base::ui_locale::apply_locale("el");
        let greek = text(Repeat::Yearly { on: MonthDay::Date }, None);
        assert!(greek.contains("κάθε 20 Δεκεμβρίου"), "{greek}");
        app_base::ui_locale::apply_locale("en");
        assert_eq!(
            summary(
                weekly(&[Weekday::Sun]),
                (sunday, sunday),
                None,
                Some(date(2027, 6, 13))
            ),
            "Occurs every Sunday effective Sun 12/20/2026 until Sun 6/13/2027"
        );
        let two_nights = (sunday, date(2026, 12, 22));
        assert_eq!(
            summary(weekly(&[Weekday::Sun]), two_nights, times, None),
            "Occurs every Sunday from 12:30 PM to 1:00 PM (+2) effective Sun 12/20/2026"
        );
        crate::format::set_date_locale(None);
    }
}
