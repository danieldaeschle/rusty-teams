use app_ui_kit::spoken::{SpokenControl as _, counted, joined};
use chrono::{Local, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    Side,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{ForcedAvailability, ForcedKind, PresenceStatus, WorkLocationKind};

use super::avatar::{person_avatar, status_glyph, with_presence, with_presence_badge};
use super::widgets::{count_badge, icon, menu_icon, symbol};
use crate::app_state::AppState;
use crate::data::{Person, PresenceKind};
use crate::i18n::{tr, tr_with};
use crate::notify::pause;
use crate::own_status::{
    STATUS_CHOICES, STATUS_DURATIONS, StateSummary, StatusDuration, choice_label, duration_target,
    presence_kind_for, state_summary, work_location_label,
};
use crate::settings_section::SettingsSection;
use crate::theme;

pub const MENU_WIDTH: f32 = 250.;
pub const TITLE_AVATAR_SIZE: f32 = 28.;
pub const OWN_AVATAR_DISC: &str = "shell/title-bar/own-status/avatar/disc";
pub(crate) const SETTINGS_MORE_TAG: &str = "shell/title-bar/settings-more";
pub(crate) const SIGN_OUT_TAG: &str = "shell/title-bar/own-status/sign-out";
const VIEW_ACCOUNT_URL: &str = "https://myaccount.microsoft.com";
const TITLE_PRESENCE_SIZE: f32 = 14.;
const HEADER_AVATAR_SIZE: f32 = 40.;
const ACCOUNT_AVATAR_SIZE: f32 = 28.;
const PRESENCE_OVERHANG: f32 = 2.;
const TITLE_BUTTON_INSET: f32 = 2.;
const OWN_STATUS_BUTTON_SIZE: f32 =
    TITLE_AVATAR_SIZE + 2. * (PRESENCE_OVERHANG + TITLE_BUTTON_INSET);
const PRESENCE_ICON_SIZE: f32 = 14.;
const ICON_COLUMN: f32 = 16.;
const HEADER_INSET: f32 = 24.;
const SIGN_IN_ICON_SIZE: f32 = 14.;
const SIGN_IN_BADGE_SIZE: f32 = 14.;
const SIGN_IN_BADGE_ICON_SIZE: f32 = 10.;
const ORG_SIGN_IN_TAG: &str = "shell/title-bar/own-status/org-sign-in";

/// The warning sign Teams puts on an org that needs the user to sign in again, with its tooltip.
fn sign_in_sign(id: &'static str) -> Stateful<Div> {
    sign_in_icon(id, SIGN_IN_ICON_SIZE)
}

/// The same sign as a badge on the top-left corner of the title-bar picture.
fn sign_in_badge() -> Stateful<Div> {
    sign_in_icon("title-org-sign-in", SIGN_IN_BADGE_ICON_SIZE)
        .absolute()
        .top_0()
        .left_0()
        .size(px(SIGN_IN_BADGE_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme::background())
}

/// Extra on Teams: no notifications come from this org, the proxy in front of the browser blocks
/// its live updates. Muted, it is no problem to fix like the sign-in warning.
fn live_blocked_sign(id: impl Into<ElementId>) -> Stateful<Div> {
    let muted = theme::text_muted();
    div()
        .id(id)
        .flex_none()
        .tooltip(|window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tr("status_menu.org_live_blocked"))
                .build(window, cx)
        })
        .child(icon(IconName::BellOff, SIGN_IN_ICON_SIZE, muted))
}

fn sign_in_icon(id: &'static str, size: f32) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .tooltip(|window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tr("status_menu.org_sign_in"))
                .build(window, cx)
        })
        .child(icon(IconName::TriangleAlert, size, theme::amber()))
}

#[derive(Clone)]
struct MenuContext {
    app: Entity<AppState>,
    signed_in: bool,
    person: Person,
    email: String,
    note: Option<String>,
    status: PresenceStatus,
    summary: StateSummary,
}

fn out_of_office_line(status: &PresenceStatus) -> Option<String> {
    status.out_of_office.then(|| {
        match status
            .out_of_office_note
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            Some(text) => text.to_owned(),
            None => app_base::ui_locale::tr("state.presence.out_of_office"),
        }
    })
}

pub fn own_status_button(app: &Entity<AppState>, state: &AppState, cx: &App) -> Option<AnyElement> {
    let me = state.directory.me.clone();
    let signed_in = me.is_some();
    // An account that is not signed in yet has the button too: it leads back to the others.
    let person = me.or_else(|| {
        (super::app_hooks::accounts(cx).len() > 1).then(|| Person {
            user_id: String::new(),
            display_name: tr("auth.sign_in"),
        })
    })?;
    let presence = state.directory.presence_of(&person.user_id);
    let summary = state_summary(&state.own_status, state.own_presence_kind(), &Local::now());
    let status_label = if signed_in {
        summary.label.clone()
    } else {
        Default::default()
    };
    let spoken = joined([person.display_name.clone(), status_label]);
    let context = MenuContext {
        app: app.clone(),
        signed_in,
        email: state.own_email.clone(),
        note: state.own_status.note.as_ref().map(|note| note.text.clone()),
        status: state.own_status.clone(),
        summary,
        person: person.clone(),
    };
    let avatar = with_presence_badge(
        person_avatar(
            &state.directory,
            Some(&person.user_id),
            &person.display_name,
            TITLE_AVATAR_SIZE,
        ),
        presence,
        TITLE_AVATAR_SIZE,
        TITLE_PRESENCE_SIZE,
        theme::background(),
    )
    .debug_selector(|| OWN_AVATAR_DISC.into());
    let toggle = app.clone();
    let org_sign_in = state.any_org_needs_sign_in();
    Some(
        div()
            .debug_selector(|| "shell/title-bar/own-status".into())
            .flex_none()
            .child(
                Button::new("title-own-status")
                    .accessibility_label(spoken)
                    .tooltip(version_tooltip())
                    .ghost()
                    .p_0()
                    .size(px(OWN_STATUS_BUTTON_SIZE))
                    .rounded_full()
                    .child(
                        div()
                            .relative()
                            .debug_selector(|| "shell/title-bar/own-status/avatar".into())
                            .p(px(PRESENCE_OVERHANG))
                            .child(avatar)
                            // Teams shows the sign by the org name next to the picture; this title
                            // bar has no org name, so it sits on the picture's corner like the
                            // presence dot and the title bar keeps its layout.
                            .when(org_sign_in, |avatar| {
                                avatar.child(
                                    sign_in_badge().debug_selector(|| ORG_SIGN_IN_TAG.into()),
                                )
                            }),
                    )
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, window, cx| {
                        status_menu(popup, window, cx, &context)
                    })
                    .on_open_change(move |open, _, cx| {
                        let open = *open;
                        toggle.update(cx, |state, cx| state.set_status_menu_open(open, cx));
                    }),
            )
            .into_any_element(),
    )
}

fn version_tooltip() -> String {
    let build_id = crate::updater::running_version();
    format!(
        "{} {}\n{}",
        app_base::app_name(),
        crate::format::short_version(build_id, app_base::version::running_release()),
        tr_with("status_menu.build", &[("build_id", build_id)]),
    )
}

fn status_icon(kind: PresenceKind) -> gpui_kit::component::Icon {
    let (name, color) = status_glyph(kind).unwrap_or(("status_ring", theme::text_faint()));
    symbol(name, PRESENCE_ICON_SIZE, color)
}

fn header(context: &MenuContext, cx: &App) -> Div {
    let state = context.app.read(cx);
    let presence = state.directory.presence_of(&context.person.user_id);
    let avatar = with_presence(
        person_avatar(
            &state.directory,
            Some(&context.person.user_id),
            &context.person.display_name,
            HEADER_AVATAR_SIZE,
        ),
        presence,
        HEADER_AVATAR_SIZE,
        theme::surface(),
    );
    let sign_out_app = context.app.clone();
    let line = |text: String, color: Hsla| {
        div()
            .w_full()
            .truncate()
            .text_size(theme::text_small())
            .text_color(color)
            .child(text)
    };
    let profile_id = (context.signed_in && !context.person.user_id.is_empty())
        .then(|| context.person.user_id.clone());
    let profile_name = profile_id.clone();
    let profile_email = profile_id;
    let display_name = context.person.display_name.clone();
    h_flex()
        .w(px(MENU_WIDTH - HEADER_INSET))
        .ml(px(-(ICON_COLUMN + 4.)))
        .py(px(6.))
        .gap(px(10.))
        .items_center()
        .child(avatar)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .w_full()
                        .gap(px(8.))
                        .items_center()
                        .child(
                            div()
                                .id("status-menu-profile-name")
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(theme::text_body())
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(display_name.clone())
                                .when_some(profile_name, |name, id| {
                                    name.cursor_pointer()
                                        .hover(|name| name.underline())
                                        .button_named(display_name)
                                        .on_press_in_menu(move |window, cx| {
                                            let width = f32::from(window.viewport_size().width);
                                            super::profile_card::open_profile(
                                                &id,
                                                point(px(width - 380.), px(56.)),
                                                cx,
                                            );
                                        })
                                }),
                        )
                        .child(sign_out_link(sign_out_app)),
                )
                .when(!context.email.is_empty(), |lines| {
                    lines.child(
                        div()
                            .id("status-menu-profile-email")
                            .w_full()
                            .truncate()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(context.email.clone())
                            .when_some(profile_email, |email, id| {
                                email
                                    .cursor_pointer()
                                    .hover(|email| email.underline())
                                    .button_named(context.email.clone())
                                    .on_press_in_menu(move |window, cx| {
                                        let width = f32::from(window.viewport_size().width);
                                        super::profile_card::open_profile(
                                            &id,
                                            point(px(width - 380.), px(56.)),
                                            cx,
                                        );
                                    })
                            }),
                    )
                })
                .children(context.signed_in.then(|| {
                    h_flex()
                        .id("status-menu-view-account")
                        .gap(px(4.))
                        .items_center()
                        .cursor_pointer()
                        .text_size(theme::text_small())
                        .text_color(theme::text_soft())
                        .hover(|link| link.text_color(theme::accent_text()))
                        .button_named(tr("status_menu.view_account"))
                        .child(tr("status_menu.view_account"))
                        .child(menu_icon(IconName::ExternalLink).size(px(12.)))
                        .on_press_in_menu(|_, cx| {
                            app_base::open_link::open_url(cx, VIEW_ACCOUNT_URL)
                        })
                }))
                .children(
                    out_of_office_line(&state.own_status)
                        .map(|text| line(text, theme::out_of_office())),
                )
                .children(
                    context
                        .note
                        .clone()
                        .map(|note| line(note, theme::text_soft())),
                ),
        )
}

/// Top right of the account card, where Teams puts it.
/// A button, so it takes keyboard focus and Enter like the rest of the menu.
fn sign_out_link(app: Entity<AppState>) -> impl IntoElement {
    div()
        .debug_selector(|| SIGN_OUT_TAG.into())
        .flex_none()
        .child(
            Button::new("status-menu-sign-out")
                .text()
                .text_size(theme::text_small())
                .text_color(theme::text_soft())
                .label(tr("status_menu.sign_out"))
                .on_click(move |_, window, cx| {
                    super::app_hooks::confirm_sign_out(&app, window, cx)
                }),
        )
}

fn status_menu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    context: &MenuContext,
) -> PopupMenu {
    let header_context = context.clone();
    let message_app = context.app.clone();
    let row_label = match &context.summary.until {
        Some(until) => format!("{} {until}", context.summary.label),
        None => context.summary.label.to_owned(),
    };
    let submenu_context = context.clone();
    let popup = popup
        .min_w(px(MENU_WIDTH))
        .item(
            PopupMenuItem::element(move |_, cx| header(&header_context, cx)).aria_label(joined([
                context.person.display_name.clone(),
                context.email.clone(),
            ])),
        )
        .separator();
    if !context.signed_in {
        return account_items(popup, &context.app, cx);
    }
    let popup = org_items(popup, &context.app, cx);
    account_items(popup, &context.app, cx)
        .separator()
        .submenu_with_icon(
            Some(status_icon(context.summary.presence)),
            row_label,
            window,
            cx,
            move |submenu, window, cx| state_menu(submenu, window, cx, &submenu_context),
        )
        .item(pause_item(&context.app, window, cx))
        .item(work_location_item(context, window, cx))
        .item(
            PopupMenuItem::new(tr("status_menu.set_status_message"))
                .icon(menu_icon(IconName::Pencil))
                .on_click(move |_, _, cx| {
                    message_app.update(cx, |state, cx| state.request_status_message(cx));
                }),
        )
}

/// One row per organization of the account, the open one checked and the others with their
/// count of chats with new messages; picking another org restarts on it.
fn org_items(popup: PopupMenu, app: &Entity<AppState>, cx: &mut Context<PopupMenu>) -> PopupMenu {
    let state = app.read(cx);
    let rows: Vec<_> = state
        .switchable_orgs()
        .into_iter()
        .map(|org| {
            let label = if org.guest && !org.member {
                tr("status_menu.guest_org").replace("%{name}", &org.name)
            } else {
                org.name.clone()
            };
            (
                org.clone(),
                label,
                state.orgs.is_active(org),
                state.org_unread_count(org),
                state.org_needs_sign_in(org),
                state.org_live_blocked(org),
            )
        })
        .collect();
    if rows.is_empty() {
        return popup;
    }
    rows.into_iter()
        .fold(
            popup,
            |popup, (org, label, active, unread, sign_in, mute)| {
                let mute_id = SharedString::from(format!("org-live-blocked-{}", org.id));
                let app = app.clone();
                let spoken = org_label(&label, unread, sign_in, mute);
                popup.item(
                    PopupMenuItem::element(move |_, _| {
                        h_flex()
                            .w_full()
                            .gap(px(8.))
                            .items_center()
                            .child(div().min_w_0().truncate().child(label.clone()))
                            // Teams puts the sign right after the name.
                            .when(sign_in, |row| row.child(sign_in_sign("org-sign-in")))
                            .when(mute, |row| row.child(live_blocked_sign(mute_id.clone())))
                            .child(div().flex_1())
                            .when(unread > 0, |row| {
                                row.child(count_badge(unread.min(u32::MAX as usize) as u32, false))
                            })
                    })
                    .aria_label(spoken)
                    .checked(active)
                    .on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| state.switch_org(&org, cx));
                    }),
                )
            },
        )
        .separator()
}

/// The other accounts of the app, each with its unread chats, and a row to add one more.
fn account_items(
    popup: PopupMenu,
    app: &Entity<AppState>,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let account = app.read(cx).account.clone();
    let others: Vec<_> = super::app_hooks::accounts(cx)
        .into_iter()
        .filter(|home| home.read(cx).account != account)
        .collect();
    let can_add = super::app_hooks::can_add_account(cx);
    if others.is_empty() && !can_add {
        return popup;
    }
    others
        .into_iter()
        .fold(popup, |popup, home| {
            let state = home.read(cx);
            let me = state.directory.me.clone();
            let name = me.as_ref().map(|me| me.display_name.clone());
            let title = name.unwrap_or_else(|| tr("auth.sign_in"));
            let email = state.own_email.clone();
            let unread = crate::sidebar_model::unread_conversation_ids(&state.sidebar).len();
            let spoken = joined([org_label(&title, unread, false, false), email.clone()]);
            let row_home = home.clone();
            popup.item(
                PopupMenuItem::element(move |_, cx| {
                    let state = row_home.read(cx);
                    let avatar = person_avatar(
                        &state.directory,
                        me.as_ref().map(|me| me.user_id.as_str()),
                        &title,
                        ACCOUNT_AVATAR_SIZE,
                    );
                    h_flex()
                        .w(px(MENU_WIDTH - HEADER_INSET))
                        .ml(px(-(ICON_COLUMN + 4.)))
                        .py(px(4.))
                        .gap(px(8.))
                        .items_center()
                        .child(avatar)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().truncate().child(title.clone()))
                                .when(!email.is_empty(), |lines| {
                                    lines.child(
                                        div()
                                            .truncate()
                                            .text_size(theme::text_small())
                                            .text_color(theme::text_muted())
                                            .child(email.clone()),
                                    )
                                }),
                        )
                        .when(unread > 0, |row| {
                            row.child(count_badge(unread.min(u32::MAX as usize) as u32, false))
                        })
                })
                .aria_label(spoken)
                .on_click(move |_, _, cx| super::app_hooks::show_account(&home, cx)),
            )
        })
        .when(can_add, |popup| {
            popup.item(
                PopupMenuItem::new(tr("status_menu.add_account"))
                    .icon(menu_icon(IconName::Plus))
                    .on_click(|_, _, cx| super::app_hooks::add_account(cx)),
            )
        })
}

/// What a screen reader says for an organization: its name, then what the signs beside it mean.
fn org_label(name: &str, unread: usize, sign_in: bool, mute: bool) -> String {
    let sign = |shown: bool, key: &str| if shown { tr(key) } else { String::new() };
    let new_messages = (unread > 0).then(|| counted(&tr("sidebar.filter.unread"), unread));
    joined([
        name.to_owned(),
        sign(sign_in, "status_menu.org_sign_in"),
        sign(mute, "status_menu.org_live_blocked"),
        new_messages.unwrap_or_default(),
    ])
}

fn pause_item(
    app: &Entity<AppState>,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenuItem {
    let paused_until = app.read(cx).notifications_paused_until;
    let now = Local::now();
    let paused = pause::is_paused(paused_until, now.with_timezone(&Utc));
    let weekly_pause = app.read(cx).weekly_pause;
    let scheduled = weekly_pause.active(now.naive_local());
    let label = pause::menu_label(paused_until, now, scheduled);
    let app = app.clone();
    let submenu = PopupMenu::build(window, cx, move |menu, _, _| {
        let resume_app = app.clone();
        let menu = STATUS_DURATIONS.iter().fold(menu, |menu, duration| {
            let app = app.clone();
            let duration = *duration;
            menu.item(
                PopupMenuItem::new(duration.label()).on_click(move |_, _, cx| {
                    let until = duration.expires_at(Local::now());
                    app.update(cx, |state, cx| state.pause_notifications(until, cx));
                }),
            )
        });
        let menu = menu.when(weekly_pause.enabled, |menu| {
            menu.separator().item(
                PopupMenuItem::new(tr("settings.notifications.weekly_pause"))
                    .icon(menu_icon(IconName::Bell))
                    .on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| {
                            state.open_settings(SettingsSection::Notifications, cx)
                        });
                    }),
            )
        });
        if !paused {
            return menu;
        }
        menu.separator().item(
            PopupMenuItem::new(if scheduled {
                tr("settings.notifications.end_manual")
            } else {
                tr("status_menu.resume_notifications")
            })
            .icon(menu_icon(IconName::BellRing))
            .on_click(move |_, _, cx| {
                resume_app.update(cx, |state, cx| state.resume_notifications(cx));
            }),
        )
    });
    PopupMenuItem::submenu(label, submenu).icon(menu_icon(if paused || scheduled {
        IconName::BellOff
    } else {
        IconName::Bell
    }))
}

pub fn settings_more_button(
    app: &Entity<AppState>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let downloads = super::downloads_dialog::downloads_menu_anchor(app, window, cx);
    let news = super::downloads_dialog::downloads_news(app.read(cx));
    let app = app.clone();
    div()
        .debug_selector(|| SETTINGS_MORE_TAG.into())
        .relative()
        .flex_none()
        .child(
            Button::new("title-settings-more")
                .ghost()
                .icon(IconName::Ellipsis)
                .tooltip(tr("shell.settings_and_more"))
                .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, window, cx| {
                    settings_more_menu(popup, window, cx, &app)
                }),
        )
        .children(downloads)
        .children(news)
        .into_any_element()
}

fn settings_more_menu(
    popup: PopupMenu,
    _window: &mut Window,
    cx: &mut Context<PopupMenu>,
    app: &Entity<AppState>,
) -> PopupMenu {
    let settings_app = app.clone();
    let downloads_app = app.clone();
    let chat_list_app = app.clone();
    let translation_app = app.clone();
    let notification_app = app.clone();
    let call_app = app.clone();
    let zoom_app = app.clone();
    let ring_app = app.clone();
    let switch_account_app = app.clone();
    let demo = app.read(cx).mode.demo;
    let popup = popup
        .min_w(px(MENU_WIDTH))
        .item(
            PopupMenuItem::new(tr("common.settings"))
                .icon(menu_icon(IconName::Settings))
                .on_click(move |_, _, cx| {
                    settings_app.update(cx, |state, cx| {
                        state.open_settings(SettingsSection::General, cx)
                    });
                }),
        )
        .item(
            PopupMenuItem::new(tr("downloads.title"))
                .icon(menu_icon(IconName::Download))
                .on_click(move |_, _, cx| {
                    downloads_app.update(cx, |state, cx| state.set_downloads_open(true, cx));
                }),
        )
        .separator()
        .item(
            PopupMenuItem::new(tr("status_menu.chat_list"))
                .icon(menu_icon(IconName::LayoutList))
                .on_click(move |_, _, cx| {
                    chat_list_app.update(cx, |state, cx| {
                        state.open_settings(SettingsSection::Chats, cx)
                    });
                }),
        )
        .item(
            PopupMenuItem::new(tr("status_menu.translation"))
                .icon(menu_icon(IconName::Languages))
                .on_click(move |_, _, cx| {
                    translation_app.update(cx, |state, cx| {
                        state.open_settings(SettingsSection::General, cx)
                    });
                }),
        )
        .item(
            PopupMenuItem::new(tr("status_menu.notification_settings"))
                .icon(menu_icon(IconName::Bell))
                .on_click(move |_, _, cx| {
                    notification_app.update(cx, |state, cx| {
                        state.open_settings(SettingsSection::Notifications, cx)
                    });
                }),
        )
        .item(
            PopupMenuItem::new(tr("status_menu.test_call"))
                .icon(menu_icon(IconName::Phone))
                .on_click(move |_, _, cx| {
                    call_app.update(cx, |state, cx| state.start_test_call(cx));
                }),
        )
        .item(
            PopupMenuItem::element(move |_, cx| super::window_zoom::menu_row(&zoom_app, cx))
                .aria_label(tr("window_zoom.zoom")),
        );
    // Clears the persisted account context and relaunches onto the email prompt (ADR 0031).
    // Hidden in demo mode: the relaunch drops argv and would exit the demo without --demo.
    let popup = if demo {
        popup
    } else {
        popup.separator().item(
            PopupMenuItem::new(tr("status_menu.switch_account"))
                .icon(menu_icon(IconName::LogOut).text_color(theme::red_soft()))
                .on_click(move |_, _, cx| {
                    switch_account_app.update(cx, |state, cx| state.switch_account(cx));
                }),
        )
    };
    if !demo {
        return popup;
    }
    popup.item(
        PopupMenuItem::new(tr("status_menu.simulate_incoming"))
            .icon(menu_icon(IconName::Phone))
            .on_click(move |_, _, cx| {
                ring_app.update(cx, |state, cx| state.demo_incoming_ring(cx));
            }),
    )
}

fn work_location_icon(kind: Option<WorkLocationKind>) -> gpui_kit::component::Icon {
    menu_icon(match kind {
        Some(WorkLocationKind::Office) => IconName::Building2,
        Some(WorkLocationKind::Remote) => IconName::House,
        None => IconName::MapPin,
    })
}

fn work_location_item(
    context: &MenuContext,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenuItem {
    let current = context.status.work_location;
    let app = context.app.clone();
    let submenu = PopupMenu::build(window, cx, move |menu, _, _| {
        let pick = |label: String, kind: WorkLocationKind| {
            let app = app.clone();
            PopupMenuItem::new(label)
                .icon(work_location_icon(Some(kind)))
                .on_click(move |_, _, cx| {
                    app.update(cx, |state, cx| state.set_own_work_location(Some(kind), cx));
                })
        };
        let clear_app = app.clone();
        let menu = menu
            .item(PopupMenuItem::label(tr("status_menu.work_location_today")))
            .item(pick(tr("status_menu.office"), WorkLocationKind::Office))
            .item(pick(tr("status_menu.remote"), WorkLocationKind::Remote));
        if current.is_none() {
            return menu;
        }
        menu.separator().item(
            PopupMenuItem::new(tr("status_menu.clear_work_location"))
                .icon(menu_icon(IconName::X))
                .on_click(move |_, _, cx| {
                    clear_app.update(cx, |state, cx| state.set_own_work_location(None, cx));
                }),
        )
    });
    PopupMenuItem::submenu(work_location_label(current), submenu)
        .icon(work_location_icon(current.map(|location| location.kind)))
}

fn state_menu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    context: &MenuContext,
) -> PopupMenu {
    let current = context.status.forced.map(|forced| forced.kind);
    let mut popup = popup.check_side(Side::Right);
    for kind in STATUS_CHOICES {
        let app = context.app.clone();
        popup = popup.item(
            PopupMenuItem::new(choice_label(kind))
                .icon(status_icon(presence_kind_for(kind)))
                .checked(current == Some(kind))
                .on_click(move |_, _, cx| {
                    let forced = ForcedAvailability {
                        kind,
                        expires_at: None,
                    };
                    app.update(cx, |state, cx| state.set_own_availability(Some(forced), cx));
                }),
        );
    }
    let target = duration_target(&context.status);
    let app = context.app.clone();
    let durations = PopupMenu::build(window, cx, move |menu, _, _| {
        STATUS_DURATIONS.iter().fold(menu, |menu, duration| {
            menu.item(duration_item(&app, target, *duration))
        })
    });
    let reset_app = context.app.clone();
    popup
        .separator()
        .item(
            PopupMenuItem::submenu(tr("status_menu.duration"), durations)
                .icon(menu_icon(IconName::Clock))
                .disabled(target.is_none()),
        )
        .item(
            PopupMenuItem::new(tr("status_menu.reset_status"))
                .icon(menu_icon(IconName::RotateCcw))
                .on_click(move |_, _, cx| {
                    reset_app.update(cx, |state, cx| state.set_own_availability(None, cx));
                }),
        )
}

fn duration_item(
    app: &Entity<AppState>,
    target: Option<ForcedKind>,
    duration: StatusDuration,
) -> PopupMenuItem {
    let app = app.clone();
    PopupMenuItem::new(duration.label())
        .disabled(target.is_none())
        .on_click(move |_, _, cx| {
            let Some(kind) = target else {
                return;
            };
            let forced = ForcedAvailability {
                kind,
                expires_at: Some(duration.expires_at(Local::now())),
            };
            app.update(cx, |state, cx| state.set_own_availability(Some(forced), cx));
        })
}
