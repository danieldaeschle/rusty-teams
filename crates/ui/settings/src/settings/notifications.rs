use crate::notify::pause::WeeklyPause;
use app_base::format::{WeekdayWidth, clock_label, weekday_name};
use app_ui_kit::spoken::SpokenControl as _;
use chrono::NaiveTime;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use teams_core::{ChatSettingChange, MissedActivityEmails};

use super::account::{
    ACTIVITY_OR_OFF, CHAT_MESSAGES, MEETING_CHATS, MENTIONS, PRESETS, account_select,
    missed_activity_emails, preset_detail,
};
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::notify::NotificationCenter;
use crate::notify::rules::{Corner, Settings, Stay, ToastSize};
use crate::notify::sounds::AlertSound;
use crate::presence_follow::{
    manage_status_notifications, status_notifications_description, turn_off,
};
use crate::theme;
use crate::views::settings_rows::{
    Choice, caption, control_group, control_row, listed_row, select, stacked_field, text_button,
    toggle_row,
};
use app_calendar_state::CalendarState;

type Accessor = fn(&mut Settings) -> &mut bool;
type SoundAccessor = fn(&mut Settings) -> &mut AlertSound;

struct Toggle {
    id: &'static str,
    title_key: &'static str,
    detail_key: Option<&'static str>,
    field: Accessor,
}

const ALL_OFF: Toggle = Toggle {
    id: "settings-all-notifications-off",
    title_key: "settings.notifications.turn_off_all",
    detail_key: Some("settings.notifications.turn_off_all_detail"),
    field: |settings| &mut settings.all_off,
};

const IN_APP_ONLY: Toggle = Toggle {
    id: "settings-notifications-in-app",
    title_key: "settings.notifications.in_app_only",
    detail_key: Some("settings.notifications.in_app_only_detail"),
    field: |settings| &mut settings.in_app_only,
};

const SYSTEM_NOTIFICATIONS: Toggle = Toggle {
    id: "settings-system-notifications",
    title_key: "settings.notifications.system_notifications",
    detail_key: Some("settings.notifications.system_notifications_detail"),
    field: |settings| &mut settings.system_notifications,
};

const UNREAD_BADGE: Toggle = Toggle {
    id: "settings-unread-badge",
    title_key: "settings.notifications.unread_badge",
    detail_key: None,
    field: |settings| &mut settings.unread_badge,
};

const FLASH: Toggle = Toggle {
    id: "settings-flash",
    title_key: "settings.notifications.flash_taskbar",
    detail_key: Some("settings.notifications.flash_taskbar_detail"),
    field: |settings| &mut settings.flash,
};

const NOTIFICATION_SOUND: Toggle = Toggle {
    id: "settings-notification-sound",
    title_key: "settings.notifications.play_sounds",
    detail_key: None,
    field: |settings| &mut settings.sounds.notification_sound,
};

const USE_TEAMS_SOUND: Toggle = Toggle {
    id: "settings-use-teams-sound",
    title_key: "settings.notifications.use_teams_sound",
    detail_key: Some("settings.notifications.use_teams_sound_detail"),
    field: |settings| &mut settings.use_teams_sound,
};

const URGENT_SOUND: Toggle = Toggle {
    id: "settings-urgent-sound",
    title_key: "settings.notifications.urgent_sounds",
    detail_key: None,
    field: |settings| &mut settings.sounds.urgent_sound,
};

const CALL_SOUNDS: [Toggle; 2] = [
    Toggle {
        id: "settings-call-sound",
        title_key: "settings.notifications.call_sounds",
        detail_key: None,
        field: |settings| &mut settings.sounds.call_and_meeting_sound,
    },
    Toggle {
        id: "settings-busy-sound",
        title_key: "settings.notifications.busy_sounds",
        detail_key: None,
        field: |settings| &mut settings.sounds.sound_when_busy,
    },
];

const HIDE_IN_CALLS: Toggle = Toggle {
    id: "settings-hide-in-calls",
    title_key: "settings.notifications.hide_in_calls",
    detail_key: Some("settings.notifications.hide_in_calls_detail"),
    field: |settings| &mut settings.mute_in_calls,
};

pub fn render(
    center: &Entity<NotificationCenter>,
    app: &Entity<AppState>,
    calendar: &Entity<CalendarState>,
    cx: &App,
) -> Div {
    let account = app.read(cx).account_chat_settings().notifications;
    let personal_account = app.read(cx).personal_session.is_some();
    let emails = account
        .missed_activity_emails
        .unwrap_or_else(|| MissedActivityEmails::default_for(personal_account));
    let mut current = center.read(cx).settings().clone();
    let (corner, stay, size) = (current.corner, current.stay, current.size);
    let sounds = current.sounds.clone();
    let offer_system = cfg!(any(windows, target_os = "macos")) && !current.in_app_only;
    let desktop_sound = center.read(cx).desktop_sound_available();
    let offer_teams_sound = cfg!(target_os = "linux") && !current.in_app_only && desktop_sound;
    let uses_teams_sound = current.plays_teams_notification_sound() || !desktop_sound;
    let mut toggle = |toggle: &Toggle| {
        let on = *(toggle.field)(&mut current);
        toggle_element(center, toggle, on)
    };
    let all_off = toggle(&ALL_OFF);
    let in_app_only = toggle(&IN_APP_ONLY);
    let flash = toggle(&FLASH);
    let notification_sound = toggle(&NOTIFICATION_SOUND);
    let use_teams_sound = offer_teams_sound.then(|| toggle(&USE_TEAMS_SOUND));
    let urgent_sound = toggle(&URGENT_SOUND);
    let call_sounds: Vec<Stateful<Div>> = CALL_SOUNDS.iter().map(&mut toggle).collect();
    let hide_in_calls = toggle(&HIDE_IN_CALLS);
    let badge_center = center.clone();
    let test_center = center.clone();
    v_flex()
        .w_full()
        .child(all_off)
        .child(in_app_only)
        .child(caption(tr("settings.caption.email")))
        .child(account_select(
            app,
            (
                "settings-missed-activity-emails",
                tr("settings.notifications.missed_activity_emails"),
                "",
            ),
            missed_activity_emails(personal_account, emails),
            emails,
            ChatSettingChange::MissedActivityEmails,
        ))
        .child(caption(tr("settings.caption.appearance_and_sound")))
        .when(offer_system, |page| {
            page.child(toggle(&SYSTEM_NOTIFICATIONS))
        })
        .children(if offer_system {
            Some(
                h_flex().justify_end().px_4().child(
                    text_button("system-notification-settings", tr("common.settings"))
                        .on_press(|_, _, cx| app_base::open_link::open_notification_settings(cx)),
                ),
            )
        } else {
            None
        })
        .child(toggle(&UNREAD_BADGE))
        .child(preview_toggle(app, account.show_preview))
        .child(flash)
        .child(control_row(
            tr("settings.notifications.position"),
            tr("settings.notifications.position_detail"),
            select(
                "settings-position",
                corner.label(),
                false,
                corner_choices(center, corner),
            ),
        ))
        .child(control_row(
            tr("settings.notifications.stay"),
            tr("settings.notifications.stay_detail"),
            select(
                "settings-notification-stay",
                stay.label(),
                false,
                stay_choices(center, stay),
            ),
        ))
        .child(control_row(
            tr("settings.notifications.size"),
            "",
            select(
                "settings-notification-size",
                size.label(),
                false,
                size_choices(center, size),
            ),
        ))
        .child(control_row(
            tr("settings.notifications.test"),
            center.read(cx).delivery_status(),
            text_button(
                "settings-test-notification",
                tr("settings.notifications.send_test"),
            )
            .on_press(move |_, _, cx| {
                test_center.update(cx, |center, cx| center.send_test_notification(cx))
            }),
        ))
        .when(!app.read(cx).mode.demo || cfg!(windows), |page| {
            page.child(control_row(
                tr("notify.badge_test"),
                tr(if center.read(cx).testing_badge() {
                    "notify.badge_running"
                } else {
                    "notify.badge_detail"
                }),
                text_button("settings-test-badge", tr("notify.badge_button")).on_press(
                    move |_, _, cx| badge_center.update(cx, |center, cx| center.test_badge(cx)),
                ),
            ))
        })
        .child(caption(tr("settings.caption.sound")))
        .child(notification_sound)
        .children(use_teams_sound)
        .child(sound_row(
            center,
            (
                "settings-notification-sound-type",
                "settings-notification-sound-preview",
            ),
            tr("settings.notifications.notification_sound"),
            &AlertSound::NORMAL,
            sounds.notification_sound_type,
            sounds.notification_sound && uses_teams_sound,
            |settings| &mut settings.sounds.notification_sound_type,
            cx,
        ))
        .child(urgent_sound)
        .child(sound_row(
            center,
            (
                "settings-urgent-sound-type",
                "settings-urgent-sound-preview",
            ),
            tr("settings.notifications.urgent_sound"),
            &AlertSound::URGENT,
            sounds.urgent_sound_type,
            sounds.urgent_sound && uses_teams_sound,
            |settings| &mut settings.sounds.urgent_sound_type,
            cx,
        ))
        .children(call_sounds)
        .child(caption(tr("settings.caption.teams_and_channels")))
        .child(account_select(
            app,
            (
                "settings-notification-preset",
                tr("settings.notifications.teams_channels"),
                preset_detail(account.preset),
            ),
            &PRESETS,
            account.preset,
            ChatSettingChange::Preset,
        ))
        .child(account_select(
            app,
            (
                "settings-team-mentions",
                tr("settings.notifications.team_mentions"),
                "",
            ),
            &ACTIVITY_OR_OFF,
            account.team_mentions,
            ChatSettingChange::TeamMentions,
        ))
        .child(account_select(
            app,
            (
                "settings-channel-mentions",
                tr("settings.notifications.channel_mentions"),
                "",
            ),
            &ACTIVITY_OR_OFF,
            account.channel_mentions,
            ChatSettingChange::ChannelMentions,
        ))
        .child(caption(tr("settings.caption.chat")))
        .child(account_select(
            app,
            (
                "settings-chat-messages",
                tr("settings.notifications.chat_messages"),
                "",
            ),
            &CHAT_MESSAGES,
            account.chat_messages,
            ChatSettingChange::ChatMessages,
        ))
        .child(account_select(
            app,
            (
                "settings-personal-mentions",
                tr("settings.notifications.personal_mentions"),
                "",
            ),
            &MENTIONS,
            account.personal_mentions,
            ChatSettingChange::PersonalMentions,
        ))
        .child(account_select(
            app,
            (
                "settings-everyone-mentions",
                tr("settings.notifications.everyone_mentions"),
                "",
            ),
            &ACTIVITY_OR_OFF,
            account.everyone_mentions,
            ChatSettingChange::EveryoneMentions,
        ))
        .child(account_select(
            app,
            (
                "settings-likes",
                tr("settings.notifications.likes_reactions"),
                "",
            ),
            &ACTIVITY_OR_OFF,
            account.likes,
            ChatSettingChange::Likes,
        ))
        .child(caption(tr("settings.caption.meetings_and_calls")))
        .child(account_select(
            app,
            (
                "settings-accepted-meeting-chats",
                tr("settings.notifications.accepted_meetings"),
                "",
            ),
            &MEETING_CHATS,
            account.accepted_meetings,
            ChatSettingChange::AcceptedMeetings,
        ))
        .child(account_select(
            app,
            (
                "settings-open-meeting-chats",
                tr("settings.notifications.open_meetings"),
                "",
            ),
            &MEETING_CHATS,
            account.open_meetings,
            ChatSettingChange::OpenMeetings,
        ))
        .child(account_select(
            app,
            (
                "settings-event-invites",
                tr("settings.notifications.event_invites"),
                "",
            ),
            &ACTIVITY_OR_OFF,
            account.event_invites,
            ChatSettingChange::EventInvites,
        ))
        .child(account_select(
            app,
            (
                "settings-event-forwards",
                tr("settings.notifications.event_forwards"),
                "",
            ),
            &ACTIVITY_OR_OFF,
            account.event_forwards,
            ChatSettingChange::EventForwards,
        ))
        .child(hide_in_calls)
        .child(caption(tr("settings.caption.people")))
        .child(control_row(
            manage_status_notifications(),
            status_notifications_description(),
            div(),
        ))
        .children(followed_rows(app, cx))
        .child(weekly_pause(app, calendar, cx))
}

fn weekly_pause(app: &Entity<AppState>, calendar: &Entity<CalendarState>, cx: &App) -> Div {
    let pause = app.read(cx).weekly_pause;
    let toggle = app.clone();
    let rows = v_flex().w_full().child(
        toggle_row(
            "settings-weekly-pause",
            tr("settings.notifications.weekly_pause"),
            tr("settings.notifications.pause_detail"),
            theme::text_muted(),
            pause.enabled,
        )
        .on_press(move |_, _, cx| {
            toggle.update(cx, |state, cx| {
                state.set_weekly_pause(
                    WeeklyPause {
                        enabled: !pause.enabled,
                        ..pause
                    },
                    cx,
                )
            });
        }),
    );
    if !pause.enabled {
        return rows;
    }

    let days = calendar.read(cx).calendar_layout().weekdays();
    let chips = h_flex().gap(px(4.)).flex_wrap().children(days.map(|day| {
        let on = pause.includes(day);
        let app = app.clone();
        let next = pause.days ^ (1 << day.num_days_from_monday());
        let chip = div()
            .id(SharedString::from(format!("settings-pause-day-{day}")))
            .min_w(px(32.))
            .px(px(4.))
            .h(px(32.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .text_size(theme::text_small())
            .font_weight(FontWeight::SEMIBOLD)
            .button_named(weekday_name(day, WeekdayWidth::Full))
            .aria_toggled(on.into())
            .child(weekday_name(day, WeekdayWidth::Short));
        let chip = if on {
            chip.bg(theme::accent()).text_color(theme::on_accent())
        } else {
            chip.bg(theme::surface_raised())
                .text_color(theme::text_soft())
                .hover(|chip| chip.bg(theme::popup_hover()))
        };
        if next == 0 {
            return chip.on_press_nothing();
        }
        chip.cursor_pointer().on_press(move |_, _, cx| {
            app.update(cx, |state, cx| {
                state.set_weekly_pause(
                    WeeklyPause {
                        days: next,
                        ..pause
                    },
                    cx,
                )
            });
        })
    }));
    rows.child(stacked_field(
        tr("settings.notifications.pause_days"),
        "",
        chips,
    ))
    .child(control_row(
        tr("settings.notifications.pause_start"),
        "",
        pause_time(app, pause, true),
    ))
    .child(control_row(
        tr("settings.notifications.pause_end"),
        if pause.end < pause.start {
            tr("settings.notifications.next_day")
        } else {
            String::new()
        },
        pause_time(app, pause, false),
    ))
}

fn pause_time(app: &Entity<AppState>, pause: WeeklyPause, start: bool) -> impl IntoElement {
    let (id, current, other) = if start {
        ("settings-pause-start", pause.start, pause.end)
    } else {
        ("settings-pause-end", pause.end, pause.start)
    };
    let choices = (0..48)
        .filter_map(|step| NaiveTime::from_hms_opt(step / 2, step % 2 * 30, 0))
        .filter(|&time| time != other)
        .map(|time| {
            let app = app.clone();
            Choice::new(clock_label(&time), time == current, move |cx| {
                app.update(cx, |state, cx| {
                    let mut wanted = state.weekly_pause;
                    if start {
                        wanted.start = time;
                    } else {
                        wanted.end = time;
                    }
                    state.set_weekly_pause(wanted, cx);
                });
            })
        })
        .collect();
    select(id, clock_label(&current), false, choices)
}

fn followed_rows(app: &Entity<AppState>, cx: &App) -> Vec<Stateful<Div>> {
    app.read(cx)
        .followed_presence
        .iter()
        .enumerate()
        .map(|(index, person)| {
            let (app, user_id, name) = (app.clone(), person.user_id.clone(), person.name.clone());
            let button = text_button(("settings-unfollow-presence", index), turn_off()).on_press(
                move |_, _, cx| {
                    app.update(cx, |state, cx| {
                        state.set_presence_followed(&user_id, &name, false, cx)
                    })
                },
            );
            let row = control_row(person.name.clone(), "", button);
            listed_row(("settings-followed-person", index), row)
        })
        .collect()
}

fn preview_toggle(app: &Entity<AppState>, on: bool) -> Stateful<Div> {
    let app = app.clone();
    toggle_row(
        "settings-preview",
        tr("settings.notifications.show_preview"),
        tr("settings.notifications.show_preview_detail"),
        theme::text_muted(),
        on,
    )
    .on_press(move |_, _, cx| {
        app.update(cx, |state, cx| {
            state.save_chat_setting(ChatSettingChange::ShowPreview(!on), cx)
        })
    })
}

fn toggle_element(center: &Entity<NotificationCenter>, toggle: &Toggle, on: bool) -> Stateful<Div> {
    let center = center.clone();
    let field = toggle.field;
    let detail = toggle.detail_key.map(tr).unwrap_or_default();
    toggle_row(
        toggle.id,
        tr(toggle.title_key),
        detail,
        theme::text_muted(),
        on,
    )
    .on_press(move |_, _, cx| {
        center.update(cx, |center, cx| {
            center.update_settings(cx, |settings| {
                let value = field(settings);
                *value = !*value;
            })
        })
    })
}

fn corner_choices(center: &Entity<NotificationCenter>, current: Corner) -> Vec<Choice> {
    Corner::ALL
        .into_iter()
        .map(|corner| {
            let center = center.clone();
            Choice::new(corner.label(), corner == current, move |cx| {
                center.update(cx, |center, cx| {
                    center.update_settings(cx, |settings| settings.corner = corner)
                })
            })
        })
        .collect()
}

fn stay_choices(center: &Entity<NotificationCenter>, current: Stay) -> Vec<Choice> {
    Stay::ALL
        .into_iter()
        .map(|stay| {
            let center = center.clone();
            Choice::new(stay.label(), stay == current, move |cx| {
                center.update(cx, |center, cx| {
                    center.update_settings(cx, |settings| settings.stay = stay)
                })
            })
        })
        .collect()
}

fn size_choices(center: &Entity<NotificationCenter>, current: ToastSize) -> Vec<Choice> {
    ToastSize::ALL
        .into_iter()
        .map(|size| {
            let center = center.clone();
            Choice::new(size.label(), size == current, move |cx| {
                center.update(cx, |center, cx| {
                    center.update_settings(cx, |settings| settings.size = size)
                })
            })
        })
        .collect()
}

fn sound_row(
    center: &Entity<NotificationCenter>,
    (id, preview_id): (&'static str, &'static str),
    title: impl Into<SharedString>,
    options: &'static [AlertSound],
    current: AlertSound,
    enabled: bool,
    field: SoundAccessor,
    cx: &App,
) -> Stateful<Div> {
    let choices = options
        .iter()
        .map(|sound| {
            let (center, sound) = (center.clone(), *sound);
            Choice::new(alert_sound_label(sound), sound == current, move |cx| {
                center.update(cx, |center, cx| {
                    center.update_settings(cx, |settings| *field(settings) = sound);
                    center.preview_sound(preview_id, sound.file_name(), cx);
                })
            })
        })
        .collect();
    control_row(
        title,
        "",
        control_group()
            .child(select(id, alert_sound_label(current), !enabled, choices))
            .child(preview_button(center, preview_id, current.file_name(), cx)),
    )
}

/// Plays the sound of a row, or stops it while it plays, as in Teams.
pub(super) fn preview_button(
    center: &Entity<NotificationCenter>,
    id: &'static str,
    file_name: &'static str,
    cx: &App,
) -> Stateful<Div> {
    let playing = center.read(cx).is_previewing(id);
    let label = if playing {
        tr("common.stop_preview")
    } else {
        tr("common.preview")
    };
    let center = center.clone();
    text_button(id, label).on_press(move |_, _, cx| {
        center.update(cx, |center, cx| {
            if playing {
                center.stop_preview(cx)
            } else {
                center.preview_sound(id, file_name, cx)
            }
        })
    })
}

fn alert_sound_label(sound: AlertSound) -> String {
    match sound {
        AlertSound::Default | AlertSound::DefaultUrgent => tr("settings.sound_choice.default"),
        other => other.label().to_owned(),
    }
}
