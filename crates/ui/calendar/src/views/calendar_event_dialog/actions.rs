//! The full view's actions for an invited person, in the order of Outlook's meeting toolbar.

use chatsvc::{
    CalendarSource, EventAttendee, EventChange, EventReminder, Reply, ResponseType, ShowAs,
};
use chrono::{Duration, Local, NaiveTime, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, WindowExt as _, h_flex};
use gpui_kit::*;

use super::{EventPeek, reminder_label};
use crate::CalendarState;
use crate::call::can_forward;
use crate::call::week_grid::{all_day_dates, is_effective_all_day};
use crate::event_change::{can_change_own_copy, can_propose_time, toggled_category};
use crate::i18n::{tr, tr_with};
use crate::theme;
use crate::views::forward_meeting_dialog::open_forward_meeting;
use crate::views::new_chat::{Pick, email_pick};
use crate::views::new_meeting_dialog::{MeetingCopy, open_meeting_copy, show_as_label};
use crate::views::propose_time_dialog::open_propose_time;

/// Outlook's reminder choices, in minutes before the start.
const REMINDER_MINUTES: [u32; 11] = [0, 5, 10, 15, 30, 60, 120, 720, 1440, 2880, 10080];
/// Outlook names this choice "1 week before", not "7 days before".
const WEEK_MINUTES: u32 = 10080;
const SWATCH_SIZE: f32 = 10.;
const DIVIDER_HEIGHT: f32 = 20.;
/// Outlook puts its own part of the invitation, with the join link, below such a line.
const JOIN_BLOCK_LINE: &str = "__________";

fn confirm_delete(
    calendar: Entity<CalendarState>,
    key: String,
    title: String,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (calendar, key) = (calendar.clone(), key.clone());
        let cancel = Button::new("calendar-delete-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let delete = Button::new("calendar-delete-confirm")
            .label(tr("common.delete"))
            .primary()
            .on_click(move |_, window, cx| {
                calendar.update(cx, |state, cx| state.delete_calendar_event(&key, cx));
                window.close_dialog(cx);
            });
        alert
            .title(title.clone())
            .footer(DialogFooter::new().child(cancel).child(delete))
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

/// The organizer's own text, line by line. The join link of the old meeting must not go along.
fn copied_details(html: &str) -> String {
    let mut lined = html.replace(['\r', '\n'], " ");
    for (open, close) in [
        ("<head", "</head>"),
        ("<style", "</style>"),
        ("<!--", "-->"),
    ] {
        while let Some(from) = lined.find(open) {
            let to = lined[from..]
                .find(close)
                .map_or(lined.len(), |at| from + at + close.len());
            lined.replace_range(from..to, "");
        }
    }
    for tag in [
        "<br", "</p>", "</div>", "</li>", "</tr>", "</h1>", "</h2>", "</h3>",
    ] {
        lined = lined.replace(tag, &format!("\n{tag}"));
    }
    let lines: Vec<String> = lined
        .lines()
        .map(chatsvc::strip_html)
        .take_while(|line| !line.contains(JOIN_BLOCK_LINE) && !line.contains("/meetup-join/"))
        .collect();
    let mut text = String::new();
    for line in lines {
        if !line.is_empty() || !text.ends_with("\n\n") {
            text.push_str(&line);
            text.push('\n');
        }
    }
    text.trim().to_owned()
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
        [answers, meeting, self.own_copy_actions(cx)]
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
            .tooltip(tr("common.delete"))
            .on_click(cx.listener(|this, _, window, cx| {
                let (calendar, key) = (this.calendar.clone(), this.event.object_id.clone());
                let title = tr_with(
                    "calendar.actions.delete_title",
                    &[("title", &this.subject_label())],
                );
                this.close(cx);
                confirm_delete(calendar, key, title, window, cx);
            }))
            .into_any_element()
    }

    /// The form has only one day, so longer events have no Duplicate.
    fn duplicate_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let event = &self.event;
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
        let offered = !self.state.read(cx).mode.read_only
            && !event.source.is_read_only()
            && start.date() == end.date();
        offered.then(|| {
            Button::new("calendar-peek-duplicate")
                .ghost()
                .icon(IconName::Copy)
                .tooltip(tr("calendar.actions.duplicate"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let state = this.state.clone();
                    let me = state.read(cx).directory.me.as_ref();
                    let me = me.map(|me| me.display_name.as_str());
                    let attendees = &this.event.attendees;
                    let copy = MeetingCopy {
                        title: this.event.subject.clone(),
                        people: copied_people(attendees, true, me),
                        optional_people: copied_people(attendees, false, me),
                        start,
                        end,
                        all_day,
                        show_as: ShowAs::Busy,
                        details: this
                            .event
                            .body_html
                            .as_deref()
                            .map(copied_details)
                            .unwrap_or_default(),
                    };
                    this.close(cx);
                    open_meeting_copy(state, copy, window, cx);
                }))
                .into_any_element()
        })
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

    fn change_item(
        peek: &Entity<Self>,
        item: PopupMenuItem,
        chosen: bool,
        change: EventChange,
    ) -> PopupMenuItem {
        let peek = peek.clone();
        item.checked(chosen).on_click(move |_, _, cx| {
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
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                ShowAs::ALL.into_iter().fold(menu, |menu, show_as| {
                    menu.item(Self::change_item(
                        &peek,
                        PopupMenuItem::new(show_as_label(show_as)),
                        show_as == current,
                        EventChange::ShowAs(show_as),
                    ))
                })
            })
            .into_any_element()
    }

    fn reminder_button(&self, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let (peek, current) = (cx.entity(), self.event.reminder);
        let choices = reminder_choices(current);
        Button::new("calendar-peek-reminder")
            .ghost()
            .disabled(busy)
            .icon(IconName::AlarmClock)
            .tooltip(tr("calendar.actions.reminder"))
            .dropdown_menu(move |menu, _, _| {
                choices.iter().fold(menu, |menu, reminder| {
                    let label = match reminder {
                        EventReminder::Off => tr("calendar.actions.reminder_off"),
                        EventReminder::MinutesBefore(WEEK_MINUTES) => {
                            tr("calendar.actions.week_before")
                        }
                        EventReminder::MinutesBefore(minutes) => reminder_label(*minutes),
                    };
                    menu.item(Self::change_item(
                        &peek,
                        PopupMenuItem::new(label),
                        Some(*reminder) == current,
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
        let mut names: Vec<String> = presets.keys().chain(&current).cloned().collect();
        names.sort();
        names.dedup();
        if names.is_empty() {
            return None;
        }
        let choices: Vec<(String, Option<Hsla>)> = names
            .into_iter()
            .map(|name| {
                let color = presets.get(&name).copied().and_then(theme::category_color);
                (name, color)
            })
            .collect();
        let peek = cx.entity();
        Some(
            Button::new("calendar-peek-categories")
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
                        });
                        menu.item(Self::change_item(
                            &peek,
                            item,
                            current.contains(name),
                            EventChange::Categories(toggled_category(&current, name)),
                        ))
                    });
                    if current.is_empty() {
                        return menu;
                    }
                    menu.separator().item(Self::change_item(
                        &peek,
                        PopupMenuItem::new(tr("calendar.actions.clear_categories")),
                        false,
                        EventChange::Categories(Vec::new()),
                    ))
                })
                .into_any_element(),
        )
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
    use chatsvc::{EventAttendee, EventReminder, ResponseType};

    use super::{REMINDER_MINUTES, copied_details, copied_people, reminder_choices};

    #[test]
    fn a_copy_keeps_the_text_but_not_the_old_join_link() {
        let html = "<html><head><style>p { color: red }</style></head><body>\r\n<p>Agenda &amp; goals</p>\
                    <ul><li>First</li><li>Second</li></ul><div>______________________________</div>\
                    <a href=\"https://teams.example/meetup-join/1\">Join</a></body></html>";
        assert_eq!(copied_details(html), "Agenda & goals\nFirst\nSecond");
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
