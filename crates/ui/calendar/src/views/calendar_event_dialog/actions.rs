//! The full view's actions for an invited person, in the order of Outlook's meeting toolbar.

use app_base::print_page::PrintRow;
use app_ui_kit::spoken::{joined, read_text};
use chatsvc::{
    CalendarEvent, CalendarSource, EventAttendee, EventChange, EventReminder, Reply, ResponseType,
    ShowAs,
};
use chrono::{Duration, Local, NaiveTime, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{EventPeek, reminder_label};
use crate::CalendarState;
use crate::call::can_forward;
use crate::call::week_grid::{all_day_dates, is_effective_all_day};
use crate::event_change::{can_change_own_copy, can_propose_time, toggled_category};
use crate::external_browser;
use crate::i18n::{tr, tr_with};
use crate::theme;
use crate::views::forward_meeting_dialog::open_forward_meeting;
use crate::views::meeting_print::MeetingPrint;
use crate::views::new_chat::{Pick, email_pick};
use crate::views::new_meeting_dialog::{MeetingCopy, open_meeting_copy, show_as_label};
use crate::views::propose_time_dialog::open_propose_time;

/// Outlook's reminder choices, in minutes before the start.
const REMINDER_MINUTES: [u32; 11] = [0, 5, 10, 15, 30, 60, 120, 720, 1440, 2880, 10080];
/// Outlook names this choice "1 week before", not "7 days before".
const WEEK_MINUTES: u32 = 10080;
pub(crate) const SWATCH_SIZE: f32 = 10.;
const DIVIDER_HEIGHT: f32 = 20.;
pub(crate) const DELETE_SERIES_ID: &str = "calendar-delete-series";
pub(crate) const PRINT_TAG: &str = "calendar-peek/print";

/// Teams deletes an appointment and cancels a meeting.
pub(crate) fn cancels_meeting(event: &CalendarEvent) -> bool {
    event.response == ResponseType::Organizer && !event.cancelled && event.is_meeting()
}

/// Asks before the event goes. A meeting takes a note to everybody invited, and an event of a
/// series can take the whole series along; both only in the Teams calendar.
pub(crate) fn confirm_delete(
    calendar: Entity<CalendarState>,
    event: &CalendarEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let outlook = event.source == CalendarSource::Outlook;
    let cancels = outlook && cancels_meeting(event);
    let has_series = outlook && event.series_master_id.is_some();
    let key = event.object_id.clone();
    let title = if cancels {
        tr("calendar.actions.cancel_meeting_title")
    } else {
        let subject = match event.subject.trim() {
            "" => tr("calendar.peek.no_title"),
            subject => subject.to_owned(),
        };
        tr_with("calendar.actions.delete_title", &[("title", &subject)])
    };
    let note = cancels.then(|| {
        cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 6)
                .placeholder(tr("calendar.actions.cancel_note"))
        })
    });
    let one = match (cancels, has_series) {
        (true, true) => "calendar.actions.cancel_occurrence",
        (true, false) => "calendar.actions.cancel_meeting",
        (false, true) => "calendar.actions.delete_occurrence",
        (false, false) => "common.delete",
    };
    let all = if cancels {
        "calendar.actions.cancel_series"
    } else {
        "calendar.actions.delete_series"
    };
    window.open_alert_dialog(cx, move |alert, _, _| {
        let button = |id: &'static str, label: &str, series: bool| {
            let (calendar, key, note) = (calendar.clone(), key.clone(), note.clone());
            Button::new(id)
                .label(tr(label))
                .on_click(move |_, window, cx| {
                    let note = note
                        .as_ref()
                        .map(|note| note.read(cx).value().trim().to_owned());
                    calendar.update(cx, |state, cx| {
                        state.delete_calendar_event(&key, series, note, cx)
                    });
                    window.close_dialog(cx);
                })
        };
        let back = Button::new("calendar-delete-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        alert
            .title(title.clone())
            .when_some(note.clone(), |alert, note| {
                let body = tr("calendar.actions.cancel_meeting_body");
                alert.accessibility_description(body.clone()).child(
                    v_flex()
                        .gap_3()
                        .child(read_text("cancel-meeting-text", body))
                        .child(Textarea::new(&note)),
                )
            })
            .footer(
                DialogFooter::new()
                    .child(back)
                    .when(has_series, |footer| {
                        footer.child(
                            button(DELETE_SERIES_ID, all, true)
                                .debug_selector(|| DELETE_SERIES_ID.into()),
                        )
                    })
                    .child(button("calendar-delete-confirm", one, false).primary()),
            )
            .on_ok(|_, _, _| false)
    });
}

/// The invited people of a copied meeting, without the user and without anybody who has no
/// address to invite.
fn copied_people(attendees: &[EventAttendee], required: bool, me: Option<&str>) -> Vec<Pick> {
    attendees
        .iter()
        .filter(|attendee| attendee.required == required)
        .filter(|attendee| me != Some(attendee.name.as_str()))
        .filter_map(|attendee| {
            let address = attendee.address.clone()?;
            Some(Pick {
                name: attendee.name.clone(),
                ..email_pick(&address)?
            })
        })
        .collect()
}

/// What the details show, as the printed new meeting form has it, with the organizer and the text.
fn printed_rows(event: &CalendarEvent, organizer: &str) -> Vec<PrintRow> {
    let all_day = is_effective_all_day(event, Local);
    let (start, end) = if all_day {
        let (start, end) = all_day_dates(event, Local);
        let last = (end - Duration::days(1)).max(start);
        (
            start.and_time(NaiveTime::MIN),
            last.and_time(NaiveTime::MIN),
        )
    } else {
        let local = |moment: chrono::DateTime<Utc>| moment.with_timezone(&Local).naive_local();
        (local(event.start), local(event.end))
    };
    let people = |required| {
        let guests = (event.attendees.iter())
            .filter(|attendee| attendee.required == required && !event.is_organizer(attendee));
        guests.map(|attendee| attendee.name.clone()).collect()
    };
    let mut rows = MeetingPrint {
        title: event.subject.clone(),
        places: event.location.iter().cloned().collect(),
        start,
        end,
        all_day,
        zone: None,
        show_as: event.show_as,
        required: people(true),
        optional: people(false),
    }
    .rows(true);
    let mut add = |label: &str, values: Vec<String>| {
        if !values.is_empty() {
            rows.push(PrintRow {
                label: tr(label),
                values,
            });
        }
    };
    let organizer = (!organizer.is_empty()).then(|| organizer.to_owned());
    add("calendar.peek.organizer", organizer.into_iter().collect());
    let text = match &event.body_html {
        Some(html) => chatsvc::reusable_event_text(html),
        None => event.body_preview.clone().unwrap_or_default(),
    };
    let lines = text.trim().lines().map(str::to_owned).collect();
    add("calls.meeting.details", lines);
    rows
}

pub(crate) fn duplicate_copy(event: &CalendarEvent, me: Option<&str>) -> MeetingCopy {
    let all_day = is_effective_all_day(event, Local);
    let (start, end) = if all_day {
        let (first, after_last) = all_day_dates(event, Local);
        // Only shown when the user turns All day off again.
        let half_hour = Duration::minutes(30);
        let morning = NaiveTime::MIN + Duration::hours(9);
        let last = after_last - Duration::days(1);
        (first.and_time(morning), last.and_time(morning + half_hour))
    } else {
        (
            event.start.with_timezone(&Local).naive_local(),
            event.end.with_timezone(&Local).naive_local(),
        )
    };
    MeetingCopy {
        title: event.subject.clone(),
        people: copied_people(&event.attendees, true, me),
        optional_people: copied_people(&event.attendees, false, me),
        start,
        end,
        all_day,
        show_as: ShowAs::Busy,
        details: event
            .body_html
            .as_deref()
            .map(chatsvc::reusable_event_text)
            .unwrap_or_default(),
    }
}

pub(crate) fn category_choices(
    presets: &std::collections::HashMap<String, u8>,
    current: &[String],
) -> Vec<(String, Option<Hsla>)> {
    let mut names: Vec<String> = presets.keys().chain(current).cloned().collect();
    names.sort();
    names.dedup();
    names
        .into_iter()
        .map(|name| {
            let color = presets.get(&name).copied().and_then(theme::category_color);
            (name, color)
        })
        .collect()
}

impl EventPeek {
    fn change(&mut self, change: EventChange, cx: &mut Context<Self>) {
        let event = self.event.clone();
        self.calendar.update(cx, |calendar, cx| {
            calendar.change_calendar_event(&event, change, cx)
        });
    }

    /// The toolbar of the full view in the groups and order of Teams: answers, the meeting itself,
    /// the own copy. Teams' Follow and Apps are not there: no API offers Follow, and we have no
    /// meeting apps.
    pub(super) fn toolbar_actions(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut answers = self.quick_replies(cx);
        let arrow_last = !answers.is_empty();
        let menu = self.rsvp_menu(cx);
        let mut others = Vec::new();
        others.extend(self.note_button(cx));
        if can_propose_time(&self.event, &Local, Utc::now()) {
            others.push(self.propose_time_button(cx));
        }
        if arrow_last {
            answers.extend(others);
            answers.extend(menu);
        } else {
            answers.extend(menu);
            answers.extend(others);
        }
        let mut meeting = Vec::new();
        // Read-only calendars have nothing to delete.
        if !self.event.source.is_read_only() {
            meeting.push(self.delete_button(cx));
        }
        if can_forward(&self.event) {
            meeting.push(self.forward_button(cx));
        }
        meeting.extend(self.duplicate_button(cx));
        let file = vec![self.print_button(cx), self.save_file_button(cx)];
        [answers, meeting, self.own_copy_actions(cx), file]
            .into_iter()
            .filter(|group| !group.is_empty())
            .enumerate()
            .flat_map(|(index, group)| {
                let divider = (index > 0).then(|| {
                    div()
                        .w(px(1.))
                        .h(px(DIVIDER_HEIGHT))
                        .flex_none()
                        .bg(theme::border())
                        .into_any_element()
                });
                divider.into_iter().chain(group)
            })
            .collect()
    }

    pub(super) fn has_quick_replies(&self) -> bool {
        can_change_own_copy(&self.event)
            && self.can_rsvp()
            && !self.event.series
            && self.event.response == ResponseType::NotResponded
    }

    /// Goes to the message that is sent with the answer. Only Outlook sends one.
    fn note_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        (self.can_rsvp() && self.event.source == CalendarSource::Outlook).then(|| {
            Button::new("calendar-peek-note")
                .ghost()
                .icon(IconName::MessageSquare)
                .tooltip(tr("calendar.actions.note"))
                .on_click(cx.listener(|this, _, window, cx| {
                    if !this.calendar.read(cx).rsvp_send_response {
                        this.toggle_email_organizer(cx);
                    }
                    this.message
                        .update(cx, |message, cx| message.focus(window, cx));
                }))
                .into_any_element()
        })
    }

    fn delete_button(&self, cx: &mut Context<Self>) -> AnyElement {
        Button::new("calendar-peek-delete")
            .ghost()
            .icon(IconName::Trash)
            .tooltip(tr(if cancels_meeting(&self.event) {
                "calendar.actions.cancel_meeting"
            } else {
                "common.delete"
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                let (calendar, event) = (this.calendar.clone(), this.event.clone());
                this.close(cx);
                confirm_delete(calendar, &event, window, cx);
            }))
            .into_any_element()
    }

    /// Teams' only button on the card of a cancelled event. It removes the event without asking.
    pub(super) fn remove_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.state.read(cx).mode.read_only || self.event.source.is_read_only() {
            return None;
        }
        Some(
            Button::new("calendar-peek-remove")
                .outline()
                .label(tr("calendar.peek.remove_event"))
                .on_click(cx.listener(|this, _, _, cx| this.remove(cx)))
                .into_any_element(),
        )
    }

    /// Only this event, not the rest of its series.
    fn remove(&mut self, cx: &mut Context<Self>) {
        let key = self.event.object_id.clone();
        self.calendar.update(cx, |calendar, cx| {
            calendar.delete_calendar_event(&key, false, None, cx)
        });
        self.close(cx);
    }

    fn duplicate_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let event = &self.event;
        if self.state.read(cx).mode.read_only || event.source.is_read_only() {
            return None;
        }
        Some(
            Button::new("calendar-peek-duplicate")
                .ghost()
                .icon(IconName::Copy)
                .tooltip(tr("calendar.actions.duplicate"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let state = this.state.clone();
                    let me = state.read(cx).directory.me.as_ref();
                    let me = me.map(|me| me.display_name.as_str());
                    let copy = duplicate_copy(&this.event, me);
                    this.close(cx);
                    open_meeting_copy(state, copy, window, cx);
                }))
                .into_any_element(),
        )
    }

    /// Accept and Decline in one click until the meeting is answered. A series keeps only the
    /// RSVP menu, which asks whether the answer is for the occurrence or the series.
    fn quick_replies(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !self.has_quick_replies() {
            return Vec::new();
        }
        [
            (
                "calendar-peek-accept",
                "calendar.peek.accept",
                (IconName::Check, theme::green()),
                Reply::Accept,
            ),
            (
                "calendar-peek-decline",
                "calendar.peek.decline",
                (IconName::X, theme::red()),
                Reply::Decline,
            ),
        ]
        .into_iter()
        .map(|(id, label, (icon, color), reply)| {
            Button::new(id)
                .ghost()
                .icon(Icon::new(icon).text_color(color))
                .label(tr(label))
                .on_click(cx.listener(move |this, _, _, cx| this.respond(reply, cx)))
                .into_any_element()
        })
        .collect()
    }

    fn own_copy_actions(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut actions = Vec::new();
        if can_change_own_copy(&self.event) && !self.state.read(cx).mode.read_only {
            // One change at a time: the buttons wait for Outlook's answer.
            let busy = self
                .calendar
                .read(cx)
                .calendar_changes_in_flight
                .contains(&self.event.object_id);
            actions.push(self.show_as_button(busy, cx));
            actions.push(self.reminder_button(busy, cx));
            actions.extend(self.categories_button(busy, cx));
        }
        actions
    }

    /// Teams' "Print".
    fn print_button(&self, cx: &mut Context<Self>) -> AnyElement {
        Button::new("calendar-peek-print")
            .debug_selector(|| PRINT_TAG.into())
            .ghost()
            .icon(IconName::Printer)
            .tooltip(tr("calls.meeting.print"))
            .on_click(cx.listener(|this, _, _, cx| this.print(cx)))
            .into_any_element()
    }

    fn print(&self, cx: &mut Context<Self>) {
        let rows = printed_rows(&self.event, &self.organizer_label());
        let served = app_base::print_page::serve(&self.subject_label(), &rows);
        let state = self.state.clone();
        // The card may be closed before the browser opens.
        cx.spawn(async move |_, cx| {
            let served = served.await;
            state.update(cx, |state, cx| match served {
                Ok(Ok(url)) => external_browser::open_url(cx, &state.store.clone(), &url),
                _ => state.raise_notice(tr("calls.meeting.print_failed"), None, cx),
            });
        })
        .detach();
    }

    /// Teams' "Save as .ics".
    fn save_file_button(&self, cx: &mut Context<Self>) -> AnyElement {
        Button::new("calendar-peek-save-file")
            .ghost()
            .icon(IconName::Download)
            .tooltip(tr("calendar.actions.save_file"))
            .on_click(cx.listener(|this, _, _, cx| this.save_file(cx)))
            .into_any_element()
    }

    fn save_file(&self, cx: &mut Context<Self>) {
        let text = chatsvc::ical::event_file(&self.event, &Local, Utc::now());
        let folder = app_base::downloads::downloads_directory();
        let name = format!("{}.ics", self.subject_label());
        let name = app_base::downloads::free_name(&folder, &name);
        let chosen = cx.prompt_for_new_path(&folder, Some(&name));
        let state = self.state.clone();
        // The card may be closed before the file is written.
        cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let written = cx
                .background_spawn(async move { std::fs::write(path, text) })
                .await;
            if let Err(error) = written {
                state.update(cx, |state, cx| {
                    let detail = error.to_string();
                    let text = tr_with("notice.generic_detail", &[("detail", &detail)]);
                    state.raise_notice(text, None, cx);
                });
            }
        })
        .detach();
    }

    fn propose_time_button(&self, cx: &mut Context<Self>) -> AnyElement {
        Button::new("calendar-peek-propose")
            .ghost()
            .icon(IconName::CalendarClock)
            .tooltip(tr("calendar.actions.propose_time"))
            .on_click(cx.listener(|this, _, window, cx| {
                let (state, event) = (this.state.clone(), this.event.clone());
                this.close(cx);
                open_propose_time(state, event, window, cx);
            }))
            .into_any_element()
    }

    fn forward(&mut self, series: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (state, event) = (self.state.clone(), self.event.clone());
        self.close(cx);
        open_forward_meeting(state, event, series, window, cx);
    }

    /// Forward, with Teams' choice between occurrence and series on a recurring meeting.
    fn forward_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let button = Button::new("calendar-peek-forward")
            .ghost()
            .icon(IconName::Forward)
            .tooltip(tr("calendar.peek.forward"));
        if self.event.series_master_id.is_none() {
            return button
                .on_click(cx.listener(|this, _, window, cx| this.forward(false, window, cx)))
                .into_any_element();
        }
        let peek = cx.entity();
        button
            .dropdown_menu(move |menu, _, _| {
                [
                    ("calendar.peek.forward_occurrence", false),
                    ("calendar.peek.forward_series", true),
                ]
                .into_iter()
                .fold(menu, |menu, (label, series)| {
                    let peek = peek.clone();
                    menu.item(
                        PopupMenuItem::new(tr(label)).on_click(move |_, window, cx| {
                            peek.update(cx, |peek, cx| peek.forward(series, window, cx));
                        }),
                    )
                })
            })
            .into_any_element()
    }

    fn change_item(peek: &Entity<Self>, item: PopupMenuItem, change: EventChange) -> PopupMenuItem {
        let peek = peek.clone();
        item.on_click(move |_, _, cx| {
            peek.update(cx, |peek, cx| peek.change(change.clone(), cx));
        })
    }

    fn show_as_button(&self, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let (peek, current) = (cx.entity(), self.event.show_as);
        Button::new("calendar-peek-show-as")
            .ghost()
            .disabled(busy)
            .label(show_as_label(current))
            .tooltip(tr("calls.meeting.show_as"))
            .accessibility_label(joined([
                tr("calls.meeting.show_as"),
                show_as_label(current),
            ]))
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                ShowAs::ALL.into_iter().fold(menu, |menu, show_as| {
                    menu.item(Self::change_item(
                        &peek,
                        PopupMenuItem::new(show_as_label(show_as)).checked(show_as == current),
                        EventChange::ShowAs(show_as),
                    ))
                })
            })
            .into_any_element()
    }

    fn reminder_button(&self, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let (peek, current) = (cx.entity(), self.event.reminder);
        let choices = reminder_choices(current);
        let chosen = current.map(choice_label).unwrap_or_default();
        Button::new("calendar-peek-reminder")
            .ghost()
            .disabled(busy)
            .icon(IconName::AlarmClock)
            .tooltip(tr("calendar.actions.reminder"))
            .accessibility_label(joined([tr("calendar.actions.reminder"), chosen]))
            .dropdown_menu(move |menu, _, _| {
                choices.iter().fold(menu, |menu, reminder| {
                    let label = choice_label(*reminder);
                    menu.item(Self::change_item(
                        &peek,
                        PopupMenuItem::new(label).checked(Some(*reminder) == current),
                        EventChange::Reminder(*reminder),
                    ))
                })
            })
            .into_any_element()
    }

    /// `None` while the mailbox has no category to pick.
    fn categories_button(&self, busy: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let presets = &self.calendar.read(cx).category_presets;
        let current = self.event.categories.clone();
        let choices = category_choices(presets, &current);
        if choices.is_empty() {
            return None;
        }
        let peek = cx.entity();
        let spoken = [vec![tr("calendar.actions.categorize")], current.clone()].concat();
        Some(
            Button::new("calendar-peek-categories")
                .accessibility_label(joined(spoken))
                .ghost()
                .disabled(busy)
                .icon(IconName::Tag)
                .tooltip(tr("calendar.actions.categorize"))
                .dropdown_menu(move |menu, _, _| {
                    let menu = choices.iter().fold(menu, |menu, (name, color)| {
                        let (label, color) = (name.clone(), *color);
                        let item = PopupMenuItem::element(move |_, _| {
                            h_flex()
                                .gap(px(8.))
                                .items_center()
                                .child(
                                    div()
                                        .size(px(SWATCH_SIZE))
                                        .flex_none()
                                        .rounded_full()
                                        .bg(color.unwrap_or_else(theme::text_muted)),
                                )
                                .child(label.clone())
                        })
                        .aria_label(name.clone())
                        .checked(current.contains(name));
                        menu.item(Self::change_item(
                            &peek,
                            item,
                            EventChange::Categories(toggled_category(&current, name)),
                        ))
                    });
                    if current.is_empty() {
                        return menu;
                    }
                    menu.separator().item(Self::change_item(
                        &peek,
                        PopupMenuItem::new(tr("calendar.actions.clear_categories")),
                        EventChange::Categories(Vec::new()),
                    ))
                })
                .into_any_element(),
        )
    }
}

fn choice_label(reminder: EventReminder) -> String {
    match reminder {
        EventReminder::Off => tr("calendar.actions.reminder_off"),
        EventReminder::MinutesBefore(WEEK_MINUTES) => tr("calendar.actions.week_before"),
        EventReminder::MinutesBefore(minutes) => reminder_label(minutes),
    }
}

/// Off, Outlook's choices, and the current value when it is none of them.
fn reminder_choices(current: Option<EventReminder>) -> Vec<EventReminder> {
    let mut minutes = REMINDER_MINUTES.to_vec();
    if let Some(EventReminder::MinutesBefore(own)) = current {
        minutes.push(own);
        minutes.sort_unstable();
        minutes.dedup();
    }
    std::iter::once(EventReminder::Off)
        .chain(minutes.into_iter().map(EventReminder::MinutesBefore))
        .collect()
}

#[cfg(test)]
mod tests {
    use chatsvc::{CalendarEvent, EventAttendee, EventReminder, ResponseType};

    use super::{REMINDER_MINUTES, copied_people, duplicate_copy, printed_rows, reminder_choices};

    #[test]
    fn a_copy_runs_over_the_same_days() {
        let at = |day, hour| {
            let date = chrono::NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
            crate::call::utc_of(
                &chrono::Local,
                date,
                chrono::NaiveTime::from_hms_opt(hour, 0, 0).unwrap(),
            )
            .unwrap()
        };
        let night = CalendarEvent {
            start: at(14, 22),
            end: at(15, 1),
            ..Default::default()
        };
        let copy = duplicate_copy(&night, None);
        assert_eq!(copy.start.to_string(), "2026-12-14 22:00:00");
        assert_eq!(copy.end.to_string(), "2026-12-15 01:00:00");
        let midnight = |day| {
            at(day, 0)
                .with_timezone(&chrono::Local)
                .naive_local()
                .and_utc()
        };
        let offsite = CalendarEvent {
            start: midnight(14),
            end: midnight(17),
            all_day: true,
            ..Default::default()
        };
        let copy = duplicate_copy(&offsite, None);
        assert!(copy.all_day);
        let days = [copy.start, copy.end].map(|moment| moment.date().to_string());
        assert_eq!(days, ["2026-12-14", "2026-12-16"]);
    }

    #[test]
    fn a_copy_invites_everyone_but_the_user() {
        let person = |name: &str, address: Option<&str>| EventAttendee {
            name: name.into(),
            address: address.map(str::to_owned),
            response: ResponseType::Accepted,
            required: true,
        };
        let people = copied_people(
            &[
                person("Ann", Some("ann@example.com")),
                person("Me", Some("me@example.com")),
                person("Room", None),
            ],
            true,
            Some("Me"),
        );
        assert_eq!(people.len(), 1);
        assert_eq!(people[0].name, "Ann");
        assert_eq!(people[0].mail.as_deref(), Some("ann@example.com"));
    }

    #[test]
    fn the_printed_event_has_its_people_and_its_text() {
        let person = |name: &str, required, response| EventAttendee {
            name: name.into(),
            address: None,
            response,
            required,
        };
        let event = CalendarEvent {
            subject: "Review".into(),
            location: Some("Room 2".into()),
            attendees: vec![
                person("Ann", true, ResponseType::Organizer),
                person("Bo", true, ResponseType::Accepted),
                person("Cy", false, ResponseType::NotResponded),
            ],
            body_html: Some("<p>First</p><p>Second</p>".into()),
            ..Default::default()
        };
        let values: Vec<_> = printed_rows(&event, "Ann")
            .into_iter()
            .map(|row| row.values)
            .collect();
        assert_eq!(values.len(), 8);
        assert_eq!(values[0], ["Room 2"]);
        assert_eq!(values[4], ["Bo"]);
        assert_eq!(values[5], ["Cy"]);
        assert_eq!(values[6], ["Ann"]);
        let lines: Vec<_> = values[7].iter().filter(|line| !line.is_empty()).collect();
        assert_eq!(lines, ["First", "Second"]);
        assert_eq!(printed_rows(&CalendarEvent::default(), "").len(), 3);
    }

    #[test]
    fn an_unusual_reminder_is_among_the_choices() {
        let choices = reminder_choices(Some(EventReminder::MinutesBefore(45)));
        assert_eq!(choices.len(), REMINDER_MINUTES.len() + 2);
        assert_eq!(choices[0], EventReminder::Off);
        assert_eq!(choices[6], EventReminder::MinutesBefore(45));
        assert_eq!(
            reminder_choices(Some(EventReminder::MinutesBefore(15))).len(),
            REMINDER_MINUTES.len() + 1
        );
    }
}
