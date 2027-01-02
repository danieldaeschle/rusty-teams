//! "Custom" of the Remind me menu: any day and time.

use app_ui_kit::spoken::read_news;
use chrono::{DateTime, Local, NaiveDate, NaiveTime, TimeZone as _, Utc};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::date_picker::{DatePicker, DatePickerState};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::time_field::{TimeField, TimeFieldState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::message_actions::RemindAction;
use super::new_meeting_dialog::{DATE_FIELD_WIDTH, TIME_FIELD_WIDTH};
use super::widgets::{date_field, time_field};
use crate::i18n::tr;
use crate::reminders::ReminderChoice;
use crate::theme;

const DIALOG_WIDTH: f32 = 340.;

struct ReminderTimeForm {
    date: Entity<DatePickerState>,
    time: Entity<TimeFieldState>,
    error: Option<String>,
}

fn reminder_time(
    date: Option<NaiveDate>,
    time: NaiveTime,
    now: DateTime<Local>,
) -> Result<DateTime<Utc>, String> {
    let at = date
        .and_then(|date| Local.from_local_datetime(&date.and_time(time)).earliest())
        .ok_or_else(|| tr("composer.schedule.bad_time"))?;
    if at <= now {
        return Err(tr("base.schedule.past"));
    }
    Ok(at.with_timezone(&Utc))
}

impl Render for ReminderTimeForm {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .debug_selector(|| "reminder-time".into())
            .gap(px(8.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        div().w(px(DATE_FIELD_WIDTH)).child(
                            DatePicker::new(&self.date)
                                .accessibility_label(tr("calls.meeting.date"))
                                .cleanable(false),
                        ),
                    )
                    .child(div().w(px(TIME_FIELD_WIDTH)).child(
                        TimeField::new(&self.time).accessibility_label(tr("calls.meeting.time")),
                    )),
            )
            .when_some(self.error.clone(), |form, error| {
                form.child(
                    read_news("reminder-problem", error)
                        .text_size(theme::text_small())
                        .text_color(theme::red_soft()),
                )
            })
    }
}

/// `set_at` is the reminder that is changed, `None` for a new one.
pub fn open_reminder_time(
    set_at: Option<DateTime<Utc>>,
    remind: RemindAction,
    window: &mut Window,
    cx: &mut App,
) {
    let now = Local::now();
    let start = set_at
        .filter(|at| *at > now)
        .unwrap_or_else(|| ReminderChoice::LaterToday.at(now))
        .with_timezone(&Local)
        .naive_local();
    let form = cx.new(|cx| ReminderTimeForm {
        date: date_field(Some(start.date()), window, cx),
        time: time_field(start.time(), window, cx),
        error: None,
    });
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let (form, save_form, remind) = (form.clone(), form.clone(), remind.clone());
        let footer = DialogFooter::new()
            .child(
                Button::new("reminder-time-cancel")
                    .label(tr("common.cancel"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new("reminder-time-save")
                    .primary()
                    .label(tr("common.save"))
                    .on_click(move |_, window, cx| {
                        let picked = {
                            let form = save_form.read(cx);
                            let (date, time) = (form.date.read(cx), form.time.read(cx));
                            reminder_time(date.date().start(), time.time(), Local::now())
                        };
                        match picked {
                            Ok(at) => {
                                window.close_dialog(cx);
                                remind(at, window, cx);
                            }
                            Err(message) => save_form.update(cx, |form, cx| {
                                form.error = Some(message);
                                cx.notify();
                            }),
                        }
                    }),
            );
        dialog
            .title(tr("message_menu.remind_me"))
            .w(px(DIALOG_WIDTH))
            .child(form)
            .on_ok(|_, _, _| false)
            .footer(footer)
    });
}

#[cfg(test)]
mod tests {
    use chrono::{Local, NaiveDate, NaiveTime, TimeZone as _};

    use super::reminder_time;

    #[test]
    fn a_picked_time_has_to_be_ahead_and_may_be_months_away() {
        let now = Local.with_ymd_and_hms(2026, 12, 25, 10, 0, 0).unwrap();
        let day = |month, day| NaiveDate::from_ymd_opt(2026, month, day);
        let nine = NaiveTime::from_hms_opt(9, 0, 0).unwrap();
        assert!(reminder_time(day(12, 25), nine, now).is_err());
        assert!(reminder_time(None, nine, now).is_err());
        let spring = NaiveDate::from_ymd_opt(2027, 4, 1);
        let at = reminder_time(spring, nine, now).unwrap();
        assert_eq!(
            at.with_timezone(&Local).naive_local(),
            spring.unwrap().and_time(nine)
        );
    }
}
