//! The full view's actions for an invited person, in the order of Outlook's meeting toolbar.

use chatsvc::{EventChange, EventReminder, Reply, ResponseType, ShowAs};
use chrono::{Local, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, h_flex};
use gpui_kit::*;

use super::{EventPeek, reminder_label};
use crate::call::can_forward;
use crate::event_change::{can_change_own_copy, can_propose_time, toggled_category};
use crate::i18n::tr;
use crate::theme;
use crate::views::forward_meeting_dialog::open_forward_meeting;
use crate::views::new_meeting_dialog::show_as_label;
use crate::views::propose_time_dialog::open_propose_time;

/// Outlook's reminder choices, in minutes before the start.
const REMINDER_MINUTES: [u32; 11] = [0, 5, 10, 15, 30, 60, 120, 720, 1440, 2880, 10080];
/// Outlook names this choice "1 week before", not "7 days before".
const WEEK_MINUTES: u32 = 10080;
const SWATCH_SIZE: f32 = 10.;

impl EventPeek {
    fn change(&mut self, change: EventChange, cx: &mut Context<Self>) {
        let event = self.event.clone();
        self.calendar.update(cx, |calendar, cx| {
            calendar.change_calendar_event(&event, change, cx)
        });
    }

    /// Accept and Decline in one click until the meeting is answered. A series keeps only the
    /// RSVP menu, which asks whether the answer is for the occurrence or the series.
    pub(super) fn quick_replies(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if !can_change_own_copy(&self.event)
            || !self.can_rsvp()
            || self.event.series
            || self.event.response != ResponseType::NotResponded
        {
            return Vec::new();
        }
        [
            (
                "calendar-peek-accept",
                "calendar.peek.accept",
                IconName::Check,
                Reply::Accept,
            ),
            (
                "calendar-peek-decline",
                "calendar.peek.decline",
                IconName::X,
                Reply::Decline,
            ),
        ]
        .into_iter()
        .map(|(id, label, icon, reply)| {
            Button::new(id)
                .ghost()
                .icon(icon)
                .label(tr(label))
                .on_click(cx.listener(move |this, _, _, cx| this.respond(reply, cx)))
                .into_any_element()
        })
        .collect()
    }

    pub(super) fn own_copy_actions(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut actions = Vec::new();
        if can_propose_time(&self.event, &Local, Utc::now()) {
            actions.push(self.propose_time_button(cx));
        }
        if can_forward(&self.event) {
            actions.push(self.forward_button(cx));
        }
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
            .icon(IconName::Bell)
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
    use chatsvc::EventReminder;

    use super::{REMINDER_MINUTES, reminder_choices};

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
