use app_ui_kit::spoken::{SpokenControl as _, joined};
use gpui_kit::ClipboardItem;
use gpui_kit::component::v_flex;
use gpui_kit::*;
use store::{CalendarProvider, CalendarRef};

use std::collections::HashMap;

use app_base::format::{WeekdayWidth, clock_label, weekday_name};
use chrono::{NaiveTime, Weekday};
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;

use crate::call::calendar_prefs::{CalendarPrefs, DefaultView, TimeScale, WeekendWorkWeek};
use crate::i18n::tr;
use crate::theme;
use crate::views::settings_rows::{
    Choice, Detail, caption, control_group, control_row, locked_toggle_row, named_part, select,
    select_with_width, text_button, toggle_row,
};
use app_calendar_state::CalendarState;

pub fn render_view(calendar_state: &Entity<CalendarState>, cx: &App) -> Div {
    let prefs = calendar_state.read(cx).calendar_prefs.clone();
    v_flex()
        .w_full()
        .child(caption(tr("settings.calendar.section_view")))
        .children(view_rows(
            calendar_state,
            &prefs,
            calendar_state.read(cx).calendar_layout().first_day,
        ))
        .child(show_week_numbers_row(
            calendar_state,
            prefs.show_week_numbers,
        ))
        .child(secondary_time_zone_row(calendar_state, &prefs))
        .child(show_secondary_time_zone_row(calendar_state, &prefs))
        .child(open_expanded_row(calendar_state, prefs.open_expanded))
}

const TIME_ZONE_SELECT_WIDTH: f32 = 240.;

fn secondary_time_zone_row(
    calendar_state: &Entity<CalendarState>,
    prefs: &CalendarPrefs,
) -> impl IntoElement {
    let zones = chatsvc::ical::time_zone_choices();
    let current = prefs
        .secondary_time_zone
        .as_deref()
        .and_then(|name| zones.iter().find(|choice| choice.name == name).copied());
    let label = current.map_or_else(
        || tr("settings.calendar.secondary_time_zone_none"),
        |choice| choice.label(),
    );
    let mut choices = Vec::with_capacity(zones.len() + 1);
    let clear_state = calendar_state.clone();
    choices.push(Choice::new(
        tr("settings.calendar.secondary_time_zone_none"),
        current.is_none(),
        move |cx| {
            clear_state.update(cx, |state, cx| {
                state.update_calendar_behaviour(
                    |prefs| {
                        prefs.secondary_time_zone = None;
                        prefs.show_secondary_time_zone = false;
                    },
                    cx,
                )
            });
        },
    ));
    for choice in zones {
        let pick_state = calendar_state.clone();
        let selected = current == Some(choice);
        choices.push(Choice::new(choice.label(), selected, move |cx| {
            pick_state.update(cx, |state, cx| {
                state.update_calendar_behaviour(
                    |prefs| {
                        prefs.secondary_time_zone = Some(choice.name.to_owned());
                        prefs.show_secondary_time_zone = true;
                    },
                    cx,
                )
            });
        }));
    }
    control_row(
        tr("settings.calendar.secondary_time_zone"),
        tr("settings.calendar.secondary_time_zone_detail"),
        select_with_width(
            "settings-calendar-secondary-time-zone",
            label,
            TIME_ZONE_SELECT_WIDTH,
            false,
            choices,
        ),
    )
}

fn show_secondary_time_zone_row(
    calendar_state: &Entity<CalendarState>,
    prefs: &CalendarPrefs,
) -> impl IntoElement {
    let has_zone = prefs.secondary_time_zone.is_some();
    if !has_zone {
        return locked_toggle_row(
            "settings-calendar-show-secondary-time-zone",
            tr("settings.calendar.show_secondary_time_zone"),
            tr("settings.calendar.show_secondary_time_zone_detail"),
            theme::text_muted(),
            false,
        )
        .into_any_element();
    }
    let on = prefs.show_secondary_time_zone;
    let calendar_state = calendar_state.clone();
    toggle_row(
        "settings-calendar-show-secondary-time-zone",
        tr("settings.calendar.show_secondary_time_zone"),
        tr("settings.calendar.show_secondary_time_zone_detail"),
        theme::text_muted(),
        on,
    )
    .on_press(move |_, _, cx| {
        calendar_state.update(cx, |state, cx| {
            state.update_calendar_behaviour(
                |prefs| prefs.show_secondary_time_zone = !prefs.show_secondary_time_zone,
                cx,
            )
        })
    })
    .into_any_element()
}

/// Not in Teams: shows ISO 8601 (Monday start) or Jan 1-based week numbers in the month view
/// and date picker.
fn show_week_numbers_row(calendar_state: &Entity<CalendarState>, on: bool) -> impl IntoElement {
    let calendar_state = calendar_state.clone();
    toggle_row(
        "settings-calendar-show-week-numbers",
        tr("settings.calendar.show_week_numbers"),
        tr("settings.calendar.show_week_numbers_detail"),
        theme::text_muted(),
        on,
    )
    .on_press(move |_, _, cx| {
        calendar_state.update(cx, |state, cx| {
            state.update_calendar_behaviour(
                |prefs| prefs.show_week_numbers = !prefs.show_week_numbers,
                cx,
            )
        })
    })
}

/// Not in Teams, whose card always comes first: for people who always want the full details.
fn open_expanded_row(calendar_state: &Entity<CalendarState>, on: bool) -> impl IntoElement {
    let calendar_state = calendar_state.clone();
    toggle_row(
        "settings-calendar-open-expanded",
        tr("settings.calendar.open_expanded"),
        tr("settings.calendar.open_expanded_detail"),
        theme::text_muted(),
        on,
    )
    .on_press(move |_, _, cx| {
        calendar_state.update(cx, |state, cx| {
            state.update_calendar_behaviour(|prefs| prefs.open_expanded = !prefs.open_expanded, cx)
        })
    })
}

pub fn render_accounts(
    calendar_state: &Entity<CalendarState>,
    google_client: Option<&Entity<super::google_client_form::GoogleClientForm>>,
    caldav: Option<&Entity<super::caldav_form::CalDavForm>>,
    ics: Option<&Entity<super::caldav_form::IcsForm>>,
    cx: &App,
) -> Div {
    let accounts = calendar_state.read(cx).calendar_accounts();
    let pending = calendar_state.read(cx).google_connect_pending().is_some();
    let mut body = v_flex()
        .w_full()
        .child(caption(tr("settings.calendar.section_google")));
    if let Some(form) = google_client {
        body = body.child(form.clone());
    }
    body = body.child(connect_row(calendar_state, accounts.has_google(), pending));
    for account in &accounts.google_accounts {
        body = body.child(account_block(calendar_state, account, &accounts));
    }
    body = body.child(caption(tr("settings.calendar.section_caldav")));
    for account in &accounts.caldav_accounts {
        body = body.child(caldav_account_block(calendar_state, account, &accounts));
    }
    if let Some(form) = caldav {
        body = body.child(form.clone());
    }
    body = body.child(caption(tr("settings.calendar.section_ics")));
    for subscription in &accounts.ics_subscriptions {
        body = body.child(ics_block(calendar_state, subscription));
    }
    if let Some(form) = ics {
        body = body.child(form.clone());
    }
    body = body
        .child(caption(tr("settings.calendar.section_home")))
        .child(home_choices(calendar_state, &accounts))
        .child(caption(tr("settings.calendar.section_write")));
    if accounts.home.provider != CalendarProvider::Outlook {
        let write_app = calendar_state.clone();
        let target = CalendarRef::outlook();
        let selected = accounts
            .write_targets
            .iter()
            .any(|existing| existing.key() == target.key());
        body = body.child(
            toggle_row(
                "settings-write-outlook",
                tr("settings.calendar.outlook_mailbox"),
                tr("settings.calendar.dual_write_when_google_home"),
                theme::text_muted(),
                selected,
            )
            .on_press(move |_, _, cx| {
                write_app.update(cx, |state, cx| {
                    state.toggle_write_target(target.clone(), cx)
                })
            }),
        );
    } else if accounts.google_accounts.is_empty() && accounts.caldav_accounts.is_empty() {
        body = body.child(control_row(
            tr("settings.calendar.no_extra_targets"),
            tr("settings.calendar.connect_then_dual_write"),
            div(),
        ));
    }
    body
}

fn connect_row(
    calendar_state: &Entity<CalendarState>,
    connected: bool,
    pending: bool,
) -> Stateful<Div> {
    let calendar_state = calendar_state.clone();
    if connected {
        control_row(
            tr("settings.calendar.google_title"),
            tr("settings.calendar.connected_detail"),
            div(),
        )
    } else if pending {
        let reopen = calendar_state.clone();
        let copy = calendar_state.clone();
        let cancel = calendar_state.clone();
        control_row(
            tr("settings.calendar.google_title"),
            Detail::news(tr("settings.calendar.finish_in_browser")),
            control_group()
                .child(
                    text_button(
                        "settings-google-reopen",
                        tr("settings.calendar.open_browser_again"),
                    )
                    .on_press(move |_, _, cx| {
                        reopen.update(cx, |state, cx| state.reopen_google_connect(cx))
                    }),
                )
                .child(
                    text_button("settings-google-copy", tr("settings.calendar.copy_link"))
                        .on_press(move |_, _, cx| {
                            if let Some(url) =
                                copy.read(cx).google_connect_pending().map(str::to_owned)
                            {
                                cx.write_to_clipboard(ClipboardItem::new_string(url));
                            }
                        }),
                )
                .child(
                    text_button("settings-google-cancel", tr("common.cancel")).on_press(
                        move |_, _, cx| {
                            cancel.update(cx, |state, cx| state.cancel_google_connect(cx))
                        },
                    ),
                ),
        )
    } else {
        let connect = calendar_state.clone();
        control_row(
            tr("settings.calendar.google_title"),
            tr("settings.calendar.connect_hint"),
            text_button(
                "settings-google-connect",
                tr("settings.calendar.connect_button"),
            )
            .on_press(move |_, _, cx| {
                connect.update(cx, |state, cx| state.connect_google_calendar(cx))
            }),
        )
    }
}

fn account_block(
    calendar_state: &Entity<CalendarState>,
    account: &store::GoogleAccount,
    accounts: &store::CalendarAccounts,
) -> Stateful<Div> {
    let disconnect_app = calendar_state.clone();
    let account_id = account.id.clone();
    let block_id = SharedString::from(format!("settings-google-account-{}", account.id));
    let mut block = v_flex().id(block_id).w_full().child(control_row(
        account.email.clone(),
        tr("settings.calendar.google_account"),
        text_button(
            format!("settings-google-disconnect-{}", account.id),
            tr("settings.calendar.disconnect"),
        )
        .on_press(move |_, _, cx| {
            disconnect_app.update(cx, |state, cx| {
                state.disconnect_google_account(&account_id, cx)
            })
        }),
    ));
    for calendar in &account.calendars {
        let toggle_app = calendar_state.clone();
        let account_id = account.id.clone();
        let calendar_id = calendar.id.clone();
        let write_ref = CalendarRef::google(&account.id, &calendar.id);
        let is_home = accounts.home.key() == write_ref.key();
        let is_write = accounts
            .write_targets
            .iter()
            .any(|target| target.key() == write_ref.key());
        let detail = if calendar.primary {
            tr("settings.calendar.primary")
        } else {
            tr("settings.calendar.show_in_grid")
        };
        let description = joined([account.email.clone(), detail.clone()]);
        block = block.child(
            toggle_row(
                format!("settings-google-cal-{}", calendar.id),
                calendar.summary.clone(),
                detail,
                theme::text_muted(),
                calendar.selected,
            )
            .aria_description(description)
            .on_press(move |_, _, cx| {
                toggle_app.update(cx, |state, cx| {
                    state.toggle_google_calendar_selected(&account_id, &calendar_id, cx)
                })
            }),
        );
        if !is_home {
            let write_app = calendar_state.clone();
            let target = write_ref;
            block = block.child(
                toggle_row(
                    format!("settings-google-write-{}", calendar.id),
                    tr_args_write(&calendar.summary),
                    "",
                    theme::text_muted(),
                    is_write,
                )
                .aria_description(account.email.clone())
                .on_press(move |_, _, cx| {
                    write_app.update(cx, |state, cx| {
                        state.toggle_write_target(target.clone(), cx)
                    })
                }),
            );
        }
    }
    block
}

fn tr_args_write(summary: &str) -> String {
    let mut args = std::collections::HashMap::new();
    args.insert("name".to_owned(), summary.to_owned());
    crate::i18n::tr_args("settings.calendar.also_write_to", &args)
}

fn caldav_account_block(
    calendar_state: &Entity<CalendarState>,
    account: &store::CalDavAccount,
    accounts: &store::CalendarAccounts,
) -> Stateful<Div> {
    let disconnect_app = calendar_state.clone();
    let account_id = account.id.clone();
    let block_id = SharedString::from(format!("settings-caldav-account-{}", account.id));
    let account_name = format!("{} · {}", account.display_name, account.url);
    let spoken_account = joined([account.username.clone(), account.url.clone()]);
    let mut block = v_flex().id(block_id).w_full().child(control_row(
        account_name.clone(),
        tr("settings.calendar.caldav_title"),
        text_button(
            format!("settings-caldav-disconnect-{}", account.id),
            tr("settings.calendar.disconnect"),
        )
        .on_press(move |_, _, cx| {
            disconnect_app.update(cx, |state, cx| {
                state.disconnect_caldav_account(&account_id, cx)
            })
        }),
    ));
    for calendar in &account.calendars {
        let toggle_app = calendar_state.clone();
        let account_id = account.id.clone();
        let calendar_id = calendar.id.clone();
        let write_ref = CalendarRef::caldav(&account.id, &calendar.id);
        let is_home = accounts.home.key() == write_ref.key();
        let is_write = accounts
            .write_targets
            .iter()
            .any(|target| target.key() == write_ref.key());
        let detail = if calendar.writable {
            tr("settings.calendar.show_in_grid")
        } else {
            tr("settings.calendar.caldav_readonly")
        };
        let description = joined([spoken_account.clone(), detail.clone()]);
        block = block.child(
            toggle_row(
                format!("settings-caldav-cal-{}", calendar.id),
                calendar.summary.clone(),
                detail,
                theme::text_muted(),
                calendar.selected,
            )
            .aria_description(description)
            .on_press(move |_, _, cx| {
                toggle_app.update(cx, |state, cx| {
                    state.toggle_caldav_calendar_selected(&account_id, &calendar_id, cx)
                })
            }),
        );
        if calendar.writable && !is_home {
            let write_app = calendar_state.clone();
            let target = write_ref;
            block = block.child(
                toggle_row(
                    format!("settings-caldav-write-{}", calendar.id),
                    tr_args_write(&calendar.summary),
                    "",
                    theme::text_muted(),
                    is_write,
                )
                .aria_description(spoken_account.clone())
                .on_press(move |_, _, cx| {
                    write_app.update(cx, |state, cx| {
                        state.toggle_write_target(target.clone(), cx)
                    })
                }),
            );
        }
    }
    block
}

fn ics_block(
    calendar_state: &Entity<CalendarState>,
    subscription: &store::IcsSubscription,
) -> Stateful<Div> {
    let disconnect = calendar_state.clone();
    let toggle = calendar_state.clone();
    let id = subscription.id.clone();
    let id_toggle = subscription.id.clone();
    v_flex()
        .id(SharedString::from(format!(
            "settings-ics-{}",
            subscription.id
        )))
        .w_full()
        .child(control_row(
            subscription.summary.clone(),
            subscription.url.clone(),
            text_button(
                format!("settings-ics-disconnect-{}", subscription.id),
                tr("settings.calendar.disconnect"),
            )
            .on_press(move |_, _, cx| {
                disconnect.update(cx, |state, cx| state.disconnect_ics_subscription(&id, cx))
            }),
        ))
        .child(
            toggle_row(
                format!("settings-ics-selected-{}", subscription.id),
                tr("settings.calendar.show_in_grid"),
                tr("settings.calendar.caldav_readonly"),
                theme::text_muted(),
                subscription.selected,
            )
            .aria_label(joined([
                subscription.summary.clone(),
                tr("settings.calendar.show_in_grid"),
            ]))
            .on_press(move |_, _, cx| {
                toggle.update(cx, |state, cx| {
                    state.toggle_ics_subscription_selected(&id_toggle, cx)
                })
            }),
        )
}

fn home_choices(calendar_state: &Entity<CalendarState>, accounts: &store::CalendarAccounts) -> Div {
    let mut choices = v_flex().w_full();
    let outlook_app = calendar_state.clone();
    let outlook_home = accounts.home.provider == CalendarProvider::Outlook;
    choices = choices.child(
        toggle_row(
            "settings-home-outlook",
            tr("settings.calendar.outlook_mailbox"),
            tr("settings.calendar.outlook_home_detail"),
            theme::text_muted(),
            outlook_home,
        )
        .on_press(move |_, _, cx| {
            outlook_app.update(cx, |state, cx| {
                state.set_home_calendar(CalendarRef::outlook(), cx)
            })
        }),
    );
    for account in &accounts.google_accounts {
        for calendar in &account.calendars {
            let home_app = calendar_state.clone();
            let target = CalendarRef::google(&account.id, &calendar.id);
            let selected = accounts.home.key() == target.key();
            choices = choices.child(
                toggle_row(
                    format!("settings-home-google-{}-{}", account.id, calendar.id),
                    format!(
                        "{} · {}",
                        tr("settings.calendar.google_label"),
                        calendar.summary
                    ),
                    account.email.clone(),
                    theme::text_muted(),
                    selected,
                )
                .on_press(move |_, _, cx| {
                    home_app.update(cx, |state, cx| state.set_home_calendar(target.clone(), cx))
                }),
            );
        }
    }
    for account in &accounts.caldav_accounts {
        for calendar in &account.calendars {
            if !calendar.writable {
                continue;
            }
            let home_app = calendar_state.clone();
            let target = CalendarRef::caldav(&account.id, &calendar.id);
            let selected = accounts.home.key() == target.key();
            choices = choices.child(
                toggle_row(
                    format!("settings-home-caldav-{}-{}", account.id, calendar.id),
                    format!("CalDAV · {}", calendar.summary),
                    account.username.clone(),
                    theme::text_muted(),
                    selected,
                )
                .on_press(move |_, _, cx| {
                    home_app.update(cx, |state, cx| state.set_home_calendar(target.clone(), cx))
                }),
            );
        }
    }
    choices
}

const CHIP_SIZE: f32 = 32.;
const TIME_SELECT_WIDTH: f32 = 104.;

/// Default view, work days and hours, time scale, weekend Work week.
fn view_rows(
    calendar_state: &Entity<CalendarState>,
    prefs: &CalendarPrefs,
    first_day: Weekday,
) -> Vec<Stateful<Div>> {
    vec![
        control_row(
            tr("settings.calendar.default_view"),
            tr("settings.calendar.default_view_detail"),
            select(
                "settings-calendar-default-view",
                default_view_label(prefs.default_view),
                false,
                DefaultView::ALL
                    .into_iter()
                    .map(|view| {
                        prefs_choice(
                            calendar_state,
                            default_view_label(view),
                            prefs.default_view == view,
                            move |prefs| prefs.default_view = view,
                        )
                    })
                    .collect(),
            ),
        ),
        control_row(
            tr("settings.calendar.work_days"),
            tr("settings.calendar.mailbox_detail"),
            work_day_chips(calendar_state, prefs, first_day),
        ),
        control_row(
            tr("settings.calendar.work_hours"),
            tr("settings.calendar.mailbox_detail"),
            h_flex()
                .gap(px(8.))
                .child(named_part(
                    tr("settings.calendar.work_start"),
                    work_time_select(calendar_state, prefs, true),
                ))
                .child(named_part(
                    tr("settings.calendar.work_end"),
                    work_time_select(calendar_state, prefs, false),
                )),
        ),
        control_row(
            tr("settings.calendar.time_scale"),
            tr("settings.calendar.time_scale_detail"),
            select(
                "settings-calendar-time-scale",
                time_scale_label(prefs.time_scale),
                false,
                TimeScale::ALL
                    .into_iter()
                    .map(|scale| {
                        prefs_choice(
                            calendar_state,
                            time_scale_label(scale),
                            prefs.time_scale == scale,
                            move |prefs| prefs.time_scale = scale,
                        )
                    })
                    .collect(),
            ),
        ),
        control_row(
            tr("settings.calendar.weekend"),
            tr("settings.calendar.weekend_detail"),
            select(
                "settings-calendar-weekend",
                weekend_label(prefs.weekend_work_week),
                false,
                [WeekendWorkWeek::NextWeek, WeekendWorkWeek::ThisWeek]
                    .into_iter()
                    .map(|rule| {
                        prefs_choice(
                            calendar_state,
                            weekend_label(rule),
                            prefs.weekend_work_week == rule,
                            move |prefs| prefs.weekend_work_week = rule,
                        )
                    })
                    .collect(),
            ),
        ),
    ]
}

fn prefs_choice(
    calendar_state: &Entity<CalendarState>,
    label: String,
    checked: bool,
    change: impl Fn(&mut CalendarPrefs) + 'static,
) -> Choice {
    let calendar_state = calendar_state.clone();
    let change = std::rc::Rc::new(change);
    Choice::new(label, checked, move |cx| {
        let change = change.clone();
        calendar_state.update(cx, |state, cx| {
            state.update_calendar_prefs(|prefs| change(prefs), cx)
        });
    })
}

fn default_view_label(view: DefaultView) -> String {
    view.span()
        .map_or_else(|| tr("settings.calendar.last_used"), |span| span.label())
}

fn time_scale_label(scale: TimeScale) -> String {
    let mut args = HashMap::new();
    args.insert("count".to_owned(), scale.minutes().to_string());
    crate::i18n::tr_args("settings.calendar.minutes", &args)
}

fn weekend_label(rule: WeekendWorkWeek) -> String {
    match rule {
        WeekendWorkWeek::NextWeek => tr("settings.calendar.weekend_next"),
        WeekendWorkWeek::ThisWeek => tr("settings.calendar.weekend_this"),
    }
}

/// Seven day chips from the first day of week; the last work day cannot be turned off.
fn work_day_chips(
    calendar_state: &Entity<CalendarState>,
    prefs: &CalendarPrefs,
    first_day: Weekday,
) -> Div {
    let layout = prefs.layout(first_day);
    control_group()
        .gap(px(4.))
        .children(layout.weekdays().into_iter().map(|day| {
            let on = prefs.work_hours.is_work_day(day);
            let last = on && prefs.work_hours.days.len() == 1;
            let calendar_state = calendar_state.clone();
            let hours = prefs.work_hours.clone();
            div()
                .id(SharedString::from(format!(
                    "settings-calendar-work-day-{day}"
                )))
                .size(px(CHIP_SIZE))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .text_size(theme::text_small())
                .font_weight(FontWeight::SEMIBOLD)
                .button_named(weekday_name(day, WeekdayWidth::Full))
                .aria_toggled(on.into())
                .map(|chip| {
                    if on {
                        chip.bg(theme::accent()).text_color(theme::on_accent())
                    } else {
                        chip.bg(theme::surface_raised())
                            .text_color(theme::text_soft())
                            .hover(|chip| chip.bg(theme::popup_hover()))
                    }
                })
                .map(|chip| {
                    if last {
                        return chip.on_press_nothing();
                    }
                    chip.cursor_pointer().on_press(move |_, _, cx| {
                        let mut hours = hours.clone();
                        if on {
                            hours.days.retain(|existing| *existing != day);
                        } else {
                            hours.days.push(day);
                            hours.days.sort_by_key(Weekday::num_days_from_monday);
                        }
                        calendar_state.update(cx, |state, cx| state.set_work_hours(hours, cx));
                    })
                })
                .child(weekday_name(day, WeekdayWidth::Short))
        }))
}

/// Start or end of work in 30-minute steps; end choices stay after the start.
fn work_time_select(
    calendar_state: &Entity<CalendarState>,
    prefs: &CalendarPrefs,
    start: bool,
) -> impl IntoElement {
    let hours = prefs.work_hours.clone();
    let current = if start { hours.start } else { hours.end };
    let choices = (0..48)
        .filter_map(|step| NaiveTime::from_hms_opt(step / 2, (step % 2) * 30, 0))
        .filter(|time| {
            if start {
                *time < hours.end
            } else {
                *time > hours.start
            }
        })
        .map(|time| {
            let calendar_state = calendar_state.clone();
            let mut wanted = hours.clone();
            if start {
                wanted.start = time;
            } else {
                wanted.end = time;
            }
            Choice::new(clock_label(&time), time == current, move |cx| {
                let wanted = wanted.clone();
                calendar_state.update(cx, |state, cx| state.set_work_hours(wanted, cx));
            })
        })
        .collect();
    select_with_width(
        if start {
            "settings-calendar-work-start"
        } else {
            "settings-calendar-work-end"
        },
        clock_label(&current),
        TIME_SELECT_WIDTH,
        false,
        choices,
    )
}
