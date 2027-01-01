//! Calendar list pane left of the grid, laid out like Teams: heading, mini month,
//! Add calendar, and one collapsible group per account with show/hide boxes.

use app_ui_kit::spoken::{
    SpokenControl as _, joined, open_words, read_heading, read_news, read_text,
};
use std::collections::HashMap;
use std::rc::Rc;

use chatsvc::outlook_people_calendars::{PeopleGroup, PeopleList, PersonCalendar};
use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::{CalDavAccount, CalendarAccounts, GoogleAccount, IcsSubscription, OutlookCalendarInfo};

use super::add_person_calendar::open_add_from_directory;
use super::people_group_dialogs::{confirm_delete_group, open_group_name};
use super::person_color_dialog::open_custom_color;
use crate::CalendarState;
use crate::app_state::AppState;
use crate::call::calendar_list::{GroupCheck, group_check, listed_calendars, offers_show_all};
use crate::call::calendar_prefs::{CalendarPrefs, OUTLOOK_GROUP, OUTLOOK_GROUPS};
use crate::call::week_grid::{google_calendar_index, outlook_calendar_index};
use crate::i18n::tr;
use crate::people_calendars::{PERSON_COLORS, PeopleCalendars};
use crate::settings_section::SettingsSection;
use crate::theme;
use crate::views::widgets::icon;
use app_ui_kit::mini_month::mini_month_grid;

pub const PICKER_WIDTH: f32 = 236.;
pub const CALENDAR_PANE_TAG: &str = "shell/islands/calendar/picker";
pub const MINI_MONTH_TAG: &str = "shell/islands/calendar/picker/mini-month";
pub const PEOPLE_GROUP_TAG: &str = "shell/islands/calendar/picker/people";
pub const OTHER_PEOPLE_GROUP_TAG: &str = "shell/islands/calendar/picker/other-people";
pub const ORG_TEAM_GROUP_TAG: &str = "shell/islands/calendar/picker/org-team";
pub const PERSON_LOADING_TAG: &str = "shell/islands/calendar/picker/person-loading";
pub const PEOPLE_FAILED_TAG: &str = "shell/islands/calendar/picker/people-failed";
pub const ADD_CALENDAR_TAG: &str = "shell/islands/calendar/picker/add";
pub const OWN_GROUP_MENU_TAG: &str = "shell/islands/calendar/picker/own_menu";
const PEOPLE_GROUP: &str = "people";
/// "Other calendars" of the account's calendar list.
const OTHER_PEOPLE_GROUP: &str = "other-people";
const SWATCH: f32 = 22.;
const SWATCH_GAP: f32 = 6.;
const SWATCH_COLUMNS: usize = 5;
const ROW_HEIGHT: f32 = 28.;
const MINI_CELL: f32 = 30.;
const CHECK_SIZE: f32 = 14.;

pub fn render(
    app: &Entity<AppState>,
    calendar_state: &Entity<CalendarState>,
    cx: &App,
) -> Stateful<Div> {
    let state = calendar_state.read(cx);
    let accounts = state.calendar_accounts();
    let prefs = &state.calendar_prefs;
    let is_work = app.read(cx).mode.capabilities().changes_calendar();
    let people_offered = is_work && !state.people_calendars.list.on_premises;
    let mut column = v_flex()
        .id("calendar-picker")
        .overflow_y_scroll()
        .debug_selector(|| CALENDAR_PANE_TAG.into())
        .w(px(PICKER_WIDTH))
        .flex_none()
        .h_full()
        .border_r_1()
        .border_color(theme::border())
        .bg(theme::surface())
        .px(px(12.))
        .py(px(12.))
        .gap(px(4.))
        .child(
            read_heading("calendar-title", tr("calendar.view.title"))
                .text_size(theme::text_heading())
                .font_weight(FontWeight::BOLD)
                .text_color(theme::text())
                .pb(px(8.)),
        )
        .child(mini_month(calendar_state, state))
        .child(add_calendar_row(app, calendar_state, people_offered))
        .child(outlook_group(
            calendar_state,
            if is_work { "Outlook" } else { "Teams" },
            &accounts,
            prefs.group_collapsed(OUTLOOK_GROUP),
            people_offered,
        ))
        .children(outlook_groups(
            calendar_state,
            &accounts,
            prefs.group_collapsed(OUTLOOK_GROUPS),
            state
                .calendar_expanded_groups
                .iter()
                .any(|group| group == OUTLOOK_GROUPS),
        ))
        .children(people_groups(
            calendar_state,
            &accounts,
            &state.people_calendars,
            prefs,
        ))
        .children(
            state
                .people_calendars
                .list_failed
                .then(|| people_not_listed(calendar_state)),
        );
    for account in &accounts.google_accounts {
        column = column.child(google_group(
            calendar_state,
            &accounts,
            account,
            prefs.group_collapsed(&account.id),
            state.calendar_expanded_groups.contains(&account.id),
        ));
    }
    for account in &accounts.caldav_accounts {
        column = column.child(caldav_group(
            calendar_state,
            &accounts,
            account,
            prefs.group_collapsed(&account.id),
        ));
    }
    for subscription in &accounts.ics_subscriptions {
        column = column.child(ics_row(calendar_state, subscription));
    }
    column
}

/// Mini month with its own month arrows; a click shows the span around that day.
fn mini_month(calendar_state: &Entity<CalendarState>, state: &CalendarState) -> Div {
    let month = state.calendar_mini_month_shown();
    let (back, forward, pick) = (
        calendar_state.clone(),
        calendar_state.clone(),
        calendar_state.clone(),
    );
    v_flex()
        .debug_selector(|| MINI_MONTH_TAG.into())
        .pb(px(8.))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .pb(px(4.))
                .child(
                    read_text(
                        "calendar-mini-title",
                        app_base::format::month_year_label(month),
                    )
                    // Said for its own arrows. The page says its days itself.
                    .when(state.calendar_mini_month_chosen(), |title| {
                        title.aria_live_polite()
                    })
                    .pl(px(4.))
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text()),
                )
                .child(
                    h_flex()
                        .child(
                            Button::new("calendar-mini-back")
                                .xsmall()
                                .ghost()
                                .icon(IconName::ChevronUp)
                                .tooltip(tr("calendar.view.previous_month_short"))
                                .on_click(move |_, _, cx| {
                                    back.update(cx, |state, cx| {
                                        state.move_calendar_mini_month(-1, cx)
                                    })
                                }),
                        )
                        .child(
                            Button::new("calendar-mini-forward")
                                .xsmall()
                                .ghost()
                                .icon(IconName::ChevronDown)
                                .tooltip(tr("calendar.view.next_month_short"))
                                .on_click(move |_, _, cx| {
                                    forward.update(cx, |state, cx| {
                                        state.move_calendar_mini_month(1, cx)
                                    })
                                }),
                        ),
                ),
        )
        .child({
            let show_week_numbers = state.calendar_prefs.show_week_numbers;
            let cell_size = if show_week_numbers { 27. } else { MINI_CELL };
            mini_month_grid(
                "calendar-mini",
                month,
                &state.calendar_marked_dates(),
                state.calendar_layout().first_day,
                Local::now().date_naive(),
                cell_size,
                show_week_numbers,
                ..,
                Rc::new(move |date, _, cx| {
                    pick.update(cx, |state, cx| state.show_calendar_date(date, cx))
                }),
            )
        })
}

fn add_calendar_row(
    app: &Entity<AppState>,
    calendar_state: &Entity<CalendarState>,
    people_offered: bool,
) -> Div {
    let (app, calendar_state) = (app.clone(), calendar_state.clone());
    h_flex().flex_none().w_full().h(px(ROW_HEIGHT)).child(
        Button::new("calendar-add-calendar")
            .debug_selector(|| ADD_CALENDAR_TAG.into())
            .small()
            .ghost()
            .w_full()
            .justify_start()
            .px(px(4.))
            .icon(icon(IconName::Plus, 14., theme::accent_text()))
            .label(tr("calendar.view.add_calendar"))
            .text_color(theme::accent_text())
            .dropdown_menu(move |menu, _, _| {
                let (directory, calendar_state) = (app.clone(), calendar_state.clone());
                let settings = app.clone();
                menu.when(people_offered, |menu| {
                    menu.item(
                        PopupMenuItem::new(tr("calendar.view.add_from_directory")).on_click(
                            move |_, window, cx| {
                                open_add_from_directory(
                                    directory.clone(),
                                    calendar_state.clone(),
                                    window,
                                    cx,
                                )
                            },
                        ),
                    )
                })
                .item(
                    PopupMenuItem::new(tr("calendar.view.add_other_calendar")).on_click(
                        move |_, _, cx| {
                            settings.update(cx, |state, cx| {
                                state.open_settings(SettingsSection::CalendarAccounts, cx)
                            })
                        },
                    ),
                )
            }),
    )
}

fn outlook_group(
    calendar_state: &Entity<CalendarState>,
    own_name: &str,
    accounts: &CalendarAccounts,
    collapsed: bool,
    people_offered: bool,
) -> Div {
    let on = accounts.outlook_selected;
    let others: Vec<&OutlookCalendarInfo> = accounts
        .outlook_calendars
        .iter()
        .filter(|calendar| !calendar.group && !calendar.shared)
        .collect();
    let selected: Vec<bool> = std::iter::once(on)
        .chain(others.iter().map(|calendar| calendar.selected))
        .collect();
    let check = group_check(&selected);
    let (toggle_group, toggle_row) = (calendar_state.clone(), calendar_state.clone());
    let hover = SharedString::from(format!("calendar-group-{OUTLOOK_GROUP}-hover"));
    let mut body = group(
        format!("calendar-group-{OUTLOOK_GROUP}"),
        tr("calendar.view.my_calendars"),
        check,
        move |cx| {
            toggle_group.update(cx, |state, cx| {
                state.set_outlook_calendars_selected(false, check != GroupCheck::All, cx)
            })
        },
        GroupFold::new(calendar_state, OUTLOOK_GROUP, collapsed),
        people_offered.then(|| {
            row_menu_button(
                format!("calendar-group-menu-{OUTLOOK_GROUP}"),
                &tr("calendar.view.my_calendars"),
                hover.clone(),
                {
                    let app = calendar_state.clone();
                    // Always there, also before the first colleague or group.
                    move |menu, _, _| menu.item(new_group_item(&app))
                },
            )
            .debug_selector(|| OWN_GROUP_MENU_TAG.into())
            .into_any_element()
        }),
    )
    .group(hover);
    if collapsed {
        return body;
    }
    body = body.child(calendar_row(
        "calendar-picker-outlook",
        own_name.to_owned(),
        None,
        on,
        theme::calendar_color(0),
        move |cx| toggle_row.update(cx, |state, cx| state.toggle_outlook_calendar_selected(cx)),
    ));
    for calendar in others {
        body = body.child(outlook_row(calendar_state, accounts, calendar));
    }
    body
}

/// Microsoft 365 group calendars, listed under "Groups" as in Outlook. A user is in a group
/// for every team, so a long list shows the ones turned on until "Show all".
fn outlook_groups(
    calendar_state: &Entity<CalendarState>,
    accounts: &CalendarAccounts,
    collapsed: bool,
    expanded: bool,
) -> Option<Div> {
    let groups: Vec<&OutlookCalendarInfo> = accounts
        .outlook_calendars
        .iter()
        .filter(|calendar| calendar.group)
        .collect();
    if groups.is_empty() {
        return None;
    }
    let selected: Vec<bool> = groups.iter().map(|calendar| calendar.selected).collect();
    let check = group_check(&selected);
    let (toggle_group, expand) = (calendar_state.clone(), calendar_state.clone());
    let mut body = group(
        format!("calendar-group-{OUTLOOK_GROUPS}"),
        tr("calendar.view.outlook_groups"),
        check,
        move |cx| {
            toggle_group.update(cx, |state, cx| {
                state.set_outlook_calendars_selected(true, check != GroupCheck::All, cx)
            })
        },
        GroupFold::new(calendar_state, OUTLOOK_GROUPS, collapsed),
        None,
    );
    if collapsed {
        return Some(body);
    }
    for index in listed_calendars(&selected, &[], expanded) {
        body = body.child(outlook_row(calendar_state, accounts, groups[index]));
    }
    if offers_show_all(groups.len()) {
        body = body.child(show_all_row(OUTLOOK_GROUPS, expanded, expand));
    }
    Some(body)
}

/// Colleagues from the account's calendar list, all of them as in Teams, in "People's
/// calendars", "Other calendars", the teams of the org chart and the groups the user made.
/// Calendars shared into the mailbox stand in "People's calendars" too.
fn people_groups(
    app: &Entity<CalendarState>,
    accounts: &CalendarAccounts,
    calendars: &PeopleCalendars,
    prefs: &CalendarPrefs,
) -> Vec<Div> {
    let shared: Vec<&OutlookCalendarInfo> = accounts
        .outlook_calendars
        .iter()
        .filter(|calendar| calendar.shared)
        .collect();
    let list = &with_place_for_shared(&calendars.list, !shared.is_empty());
    let colors = calendars.colors();
    let rows: Vec<_> = list.people.iter().zip(colors).collect();
    list.groups
        .iter()
        .filter(|group| shows_group(list, group) || (is_people(group) && !shared.is_empty()))
        .map(|people| {
            let shared: &[_] = if is_people(people) { &shared } else { &[] };
            let members = rows
                .iter()
                .filter(|(person, _)| person.group == people.guid);
            let selected: Vec<bool> = members
                .clone()
                .map(|(person, _)| person.selected)
                .chain(shared.iter().map(|calendar| calendar.selected))
                .collect();
            let (has_shared, only_shared) = (!shared.is_empty(), selected.len() == shared.len());
            let check = group_check(&selected);
            let key = if people.custom || people.org_team {
                people.guid.clone()
            } else if people.outlook_other {
                OTHER_PEOPLE_GROUP.to_owned()
            } else {
                PEOPLE_GROUP.to_owned()
            };
            let collapsed = prefs.group_collapsed(&key);
            let (toggle_group, toggle_id) = (app.clone(), people.guid.clone());
            let hover = SharedString::from(format!("calendar-people-group-{key}"));
            let body = group(
                format!("calendar-group-{key}"),
                group_name(people),
                check,
                move |cx| {
                    toggle_group.update(cx, |state, cx| {
                        let on = check != GroupCheck::All;
                        if has_shared {
                            state.set_shared_calendars_selected(on, cx);
                        }
                        if !(has_shared && only_shared) {
                            state.select_people_group(&toggle_id, on, cx);
                        }
                    })
                },
                GroupFold::new(app, &key, collapsed),
                (!people.guid.is_empty()).then(|| {
                    let id = format!("calendar-group-menu-{key}");
                    row_menu_button(id, &group_name(people), hover.clone(), {
                        let (app, people, list) = (app.clone(), people.clone(), list.clone());
                        move |menu, _, _| group_menu(menu, &app, &people, &list)
                    })
                    .into_any_element()
                }),
            )
            .group(hover)
            .when(!people.custom, |body| {
                let tag = if people.outlook_other {
                    OTHER_PEOPLE_GROUP_TAG
                } else if people.org_team {
                    ORG_TEAM_GROUP_TAG
                } else {
                    PEOPLE_GROUP_TAG
                };
                body.debug_selector(|| tag.into())
            });
            if collapsed {
                return body;
            }
            body.children(members.map(|(person, color)| person_row(app, calendars, person, *color)))
                .children((shared.iter()).map(|calendar| outlook_row(app, accounts, calendar)))
        })
        .collect()
}

/// The list of people did not load: without this, it looks like an account without people.
fn people_not_listed(app: &Entity<CalendarState>) -> Div {
    let app = app.clone();
    let source = HashMap::from([("source".to_owned(), tr("calendar.view.people_calendars"))]);
    h_flex()
        .debug_selector(|| PEOPLE_FAILED_TAG.into())
        .flex_none()
        .w_full()
        .py(px(4.))
        .px(px(4.))
        .gap(px(8.))
        .items_center()
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(
            read_news(
                "calendar-people-failed",
                crate::i18n::tr_args("calendar.view.source_failed", &source),
            )
            .flex_1()
            .min_w_0(),
        )
        .child(
            Button::new("calendar-people-retry")
                .flex_none()
                .xsmall()
                .outline()
                .label(tr("common.retry"))
                .on_click(move |_, _, cx| {
                    app.update(cx, |state, cx| state.retry_calendar_week(cx))
                }),
        )
}

fn is_people(group: &PeopleGroup) -> bool {
    !group.custom && !group.org_team && !group.outlook_other
}

/// The list has no "People's calendars" until it is read, and never for an on-premises mailbox.
fn with_place_for_shared(list: &PeopleList, has_shared: bool) -> PeopleList {
    let mut list = list.clone();
    if has_shared && !list.groups.iter().any(is_people) {
        list.groups.push(PeopleGroup::default());
    }
    list
}

/// An empty "People's calendars" shows only beside a group people can move back from.
fn shows_group(list: &PeopleList, group: &PeopleGroup) -> bool {
    let movable = |group: &PeopleGroup| group.custom || group.outlook_other;
    group.org_team
        || movable(group)
        || list.members(&group.guid).next().is_some()
        || list.groups.iter().any(movable)
}

fn group_name(group: &PeopleGroup) -> String {
    if group.custom || group.org_team {
        group.name.clone()
    } else if group.outlook_other {
        tr("calendar.view.other_calendars")
    } else {
        tr("calendar.view.people_calendars")
    }
}

/// The "..." of a row, shown while the pointer is over `hover`.
fn row_menu_button(
    id: String,
    name: &str,
    hover: SharedString,
    build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> Div {
    div()
        .flex_none()
        // Not `invisible`: a screen reader could not open it then.
        .opacity(0.)
        .group_hover(hover, |menu| menu.opacity(1.))
        // The row's own click would toggle the calendar.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            Button::new(SharedString::from(id))
                .xsmall()
                .ghost()
                .icon(IconName::Ellipsis)
                .tab_stop(false)
                .accessibility_label(joined([tr("card.more_actions"), name.to_owned()]))
                .dropdown_menu(build),
        )
}

fn new_group_item(app: &Entity<CalendarState>) -> PopupMenuItem {
    let app = app.clone();
    PopupMenuItem::new(tr("calendar.view.new_group"))
        .on_click(move |_, window, cx| open_group_name(app.clone(), None, window, cx))
}

/// The "..." menu of a group, in Teams' order and with Teams' rules: only a group the user made
/// has another name, and only an empty one can go.
fn group_menu(
    menu: PopupMenu,
    app: &Entity<CalendarState>,
    group: &PeopleGroup,
    list: &PeopleList,
) -> PopupMenu {
    let empty = group.others == 0 && list.members(&group.guid).next().is_none();
    let action = |key: &str, run: fn(&mut CalendarState, &str, &mut Context<CalendarState>)| {
        let (app, guid) = (app.clone(), group.guid.clone());
        PopupMenuItem::new(tr(key))
            .on_click(move |_, _, cx| app.update(cx, |state, cx| run(state, &guid, cx)))
    };
    let (rename, rename_group) = (app.clone(), group.clone());
    let (delete, delete_group) = (app.clone(), group.clone());
    menu.item(
        PopupMenuItem::new(tr("calendar.view.rename_group"))
            .disabled(!group.custom)
            .on_click(move |_, window, cx| {
                open_group_name(rename.clone(), Some(&rename_group), window, cx)
            }),
    )
    .item(
        PopupMenuItem::new(tr("calendar.view.delete_group"))
            .disabled(!group.custom || !empty)
            .on_click(move |_, window, cx| {
                confirm_delete_group(delete.clone(), &delete_group, window, cx)
            }),
    )
    .separator()
    .item(new_group_item(app))
    .item(
        action("calendar.view.arrange_by_name", |state, guid, cx| {
            state.arrange_people_by_name(guid, cx)
        })
        .disabled(group.org_team),
    )
    .separator()
    .item(
        action("calendar.view.move_up", |state, guid, cx| {
            state.step_people_group(guid, true, cx)
        })
        .disabled(!list.can_step_group(&group.guid, true)),
    )
    .item(
        action("calendar.view.move_down", |state, guid, cx| {
            state.step_people_group(guid, false, cx)
        })
        .disabled(!list.can_step_group(&group.guid, false)),
    )
}

fn person_row(
    app: &Entity<CalendarState>,
    calendars: &PeopleCalendars,
    person: &PersonCalendar,
    color: u32,
) -> Stateful<Div> {
    let (toggle, menu_app) = (app.clone(), app.clone());
    let toggle_id = person.id.clone();
    let row_group = SharedString::from(format!("calendar-person-{}", person.id));
    let loading = person.selected && calendars.loading(&person.id);
    let failed = person.selected && calendars.week(&person.id).is_some_and(|week| week.failed);
    let note = match (loading, failed) {
        (true, _) => Some(tr("calendar.view.loading")),
        (_, true) => Some(tr("calendar.view.person_not_loaded")),
        _ => None,
    };
    calendar_row(
        format!("calendar-picker-person-{}", person.id),
        person.name.clone(),
        note,
        person.selected,
        theme::color(color),
        move |cx| toggle.update(cx, |state, cx| state.toggle_person_calendar(&toggle_id, cx)),
    )
    .group(row_group.clone())
    .when(loading, |row| {
        row.child(
            div()
                .id(SharedString::from(format!(
                    "calendar-person-loading-{}",
                    person.id
                )))
                .debug_selector(|| PERSON_LOADING_TAG.into())
                .flex_none()
                .child(icon(IconName::Loader, 14., theme::text_muted()))
                .tooltip(|window, cx| Tooltip::new(tr("calendar.view.loading")).build(window, cx)),
        )
    })
    .when(failed, |row| {
        row.child(
            div()
                .id(SharedString::from(format!(
                    "calendar-person-failed-{}",
                    person.id
                )))
                .flex_none()
                .child(icon(IconName::TriangleAlert, 14., theme::text_muted()))
                .tooltip(|window, cx| {
                    Tooltip::new(tr("calendar.view.person_not_loaded")).build(window, cx)
                }),
        )
    })
    .child(row_menu_button(
        format!("calendar-person-menu-{}", person.id),
        &person.name,
        row_group,
        {
            let (person, color, list) = (person.clone(), color, calendars.list.clone());
            move |menu, window, cx| person_menu(menu, &menu_app, &person, color, &list, window, cx)
        },
    ))
}

/// The "..." menu of a person, in Teams' order.
fn person_menu(
    menu: PopupMenu,
    app: &Entity<CalendarState>,
    person: &PersonCalendar,
    color: u32,
    list: &PeopleList,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let action = |key: &str, run: fn(&mut CalendarState, &str, &mut Context<CalendarState>)| {
        let (app, id) = (app.clone(), person.id.clone());
        PopupMenuItem::new(tr(key))
            .on_click(move |_, _, cx| app.update(cx, |state, cx| run(state, &id, cx)))
    };
    let menu = menu.item(action("calendar.view.show_this_only", |state, id, cx| {
        state.show_only_person_calendar(id, cx)
    }));
    // The org chart decides who is in a team.
    if list.in_org_team(&person.group) {
        return menu;
    }
    let menu = menu.item(action("common.remove", |state, id, cx| {
        state.remove_person_calendar(id, cx)
    }));
    let (color_app, color_person) = (app.clone(), person.clone());
    let menu = menu
        .submenu(tr("calendar.view.color"), window, cx, move |menu, _, _| {
            color_menu(menu, &color_app, &color_person, color)
        })
        .item(
            action("calendar.view.move_up", |state, id, cx| {
                state.step_person_calendar(id, true, cx)
            })
            .disabled(!list.can_step_person(&person.id, true)),
        )
        .item(
            action("calendar.view.move_down", |state, id, cx| {
                state.step_person_calendar(id, false, cx)
            })
            .disabled(!list.can_step_person(&person.id, false)),
        );
    let targets = move_targets(list, person);
    if targets.is_empty() {
        return menu;
    }
    let (move_app, move_id) = (app.clone(), person.id.clone());
    menu.submenu(
        tr("calendar.view.move_to"),
        window,
        cx,
        move |menu, _, _| {
            targets.iter().fold(menu, |menu, group| {
                let (app, id, guid) = (move_app.clone(), move_id.clone(), group.guid.clone());
                menu.item(
                    PopupMenuItem::new(group_name(group)).on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| state.move_person_calendar(&id, &guid, cx))
                    }),
                )
            })
        },
    )
}

/// The groups "Move to" offers. As in Teams, "Other calendars" is not among them.
fn move_targets(list: &PeopleList, person: &PersonCalendar) -> Vec<PeopleGroup> {
    list.groups
        .iter()
        .filter(|group| group.guid != person.group && !group.outlook_other && !group.org_team)
        .cloned()
        .collect()
}

fn color_menu(
    menu: PopupMenu,
    app: &Entity<CalendarState>,
    person: &PersonCalendar,
    color: u32,
) -> PopupMenu {
    let picked = person.color;
    let (automatic, automatic_id) = (app.clone(), person.id.clone());
    let (swatches, swatches_id) = (app.clone(), person.id.clone());
    let (custom, custom_person) = (app.clone(), person.clone());
    menu.item(
        PopupMenuItem::new(tr("calendar.view.color_automatic"))
            .checked(picked.is_none())
            .on_click(move |_, _, cx| {
                automatic.update(cx, |state, cx| {
                    state.color_person_calendar(&automatic_id, None, cx)
                })
            }),
    )
    .item(
        PopupMenuItem::element(move |_, _| color_swatches(&swatches, &swatches_id, picked))
            .aria_label(tr("calendar.view.color"))
            // Closes the menu after a swatch took the click.
            .on_click(|_, _, _| {}),
    )
    .item(
        PopupMenuItem::new(tr("calendar.view.color_custom"))
            .checked(picked.is_some_and(|picked| !PERSON_COLORS.contains(&picked)))
            .on_click(move |_, window, cx| {
                open_custom_color(custom.clone(), &custom_person, color, window, cx)
            }),
    )
}

fn color_swatches(app: &Entity<CalendarState>, id: &str, picked: Option<u32>) -> Div {
    v_flex()
        .py(px(4.))
        .gap(px(SWATCH_GAP))
        .children(PERSON_COLORS.chunks(SWATCH_COLUMNS).map(|row| {
            h_flex()
                .gap(px(SWATCH_GAP))
                .children(row.iter().map(|&color| {
                    let (app, id) = (app.clone(), id.to_owned());
                    div()
                        .id(SharedString::from(format!("calendar-color-{color:06x}")))
                        .size(px(SWATCH))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        // The picked colour stands in a ring.
                        .when(picked == Some(color), |swatch| swatch.bg(theme::text()))
                        .hover(|swatch| swatch.opacity(0.85))
                        .child(
                            div()
                                .size(px(SWATCH - 4.))
                                .rounded_full()
                                .bg(theme::color(color)),
                        )
                        .button_named(format!("{} #{color:06x}", tr("calendar.view.color")))
                        .aria_toggled((picked == Some(color)).into())
                        .on_press_in_menu(move |_, cx| {
                            app.update(cx, |state, cx| {
                                state.color_person_calendar(&id, Some(color), cx)
                            })
                        })
                }))
        }))
}

fn outlook_row(
    calendar_state: &Entity<CalendarState>,
    accounts: &CalendarAccounts,
    calendar: &OutlookCalendarInfo,
) -> Stateful<Div> {
    let toggle = calendar_state.clone();
    let (calendar_id, group) = (calendar.id.clone(), calendar.group);
    // Turned on but refused for lack of permission: say why its events are missing.
    let no_access = calendar.selected && calendar.no_access;
    let color = outlook_calendar_index(accounts, &calendar.id, calendar.group)
        .map_or_else(theme::accent, theme::calendar_color);
    calendar_row(
        format!(
            "calendar-picker-outlook-{}-{}",
            if group { "group" } else { "mailbox" },
            calendar.id
        ),
        calendar.name.clone(),
        no_access.then(|| tr("calendar.view.outlook_no_access")),
        calendar.selected,
        color,
        move |cx| {
            toggle.update(cx, |state, cx| {
                state.toggle_other_outlook_calendar(&calendar_id, group, cx)
            });
        },
    )
    .when(no_access, |row| {
        row.child(
            div()
                .flex_none()
                .text_size(theme::text_caption())
                .text_color(theme::text_muted())
                .child(tr("calendar.view.outlook_no_access")),
        )
    })
}

/// "Show all" / "Show fewer" under a long group.
fn show_all_row(
    group_id: &str,
    expanded: bool,
    calendar_state: Entity<CalendarState>,
) -> Stateful<Div> {
    let expand_id = group_id.to_owned();
    let label = if expanded {
        tr("calendar.view.show_fewer")
    } else {
        tr("calendar.view.show_all")
    };
    div()
        .id(SharedString::from(format!("calendar-show-all-{group_id}")))
        .pl(px(28.))
        .h(px(ROW_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .cursor_pointer()
        .text_size(theme::text_small())
        .text_color(theme::accent_text())
        .button_named(label.clone())
        .child(label)
        .on_press(move |_, _, cx| {
            calendar_state.update(cx, |state, cx| {
                state.toggle_calendar_group_expanded(&expand_id, cx)
            })
        })
}

fn google_group(
    calendar_state: &Entity<CalendarState>,
    accounts: &CalendarAccounts,
    account: &GoogleAccount,
    collapsed: bool,
    expanded: bool,
) -> Div {
    let selected: Vec<bool> = account
        .calendars
        .iter()
        .map(|calendar| calendar.selected)
        .collect();
    let primary: Vec<bool> = account
        .calendars
        .iter()
        .map(|calendar| calendar.primary)
        .collect();
    let check = group_check(&selected);
    let (toggle_group, expand) = (calendar_state.clone(), calendar_state.clone());
    let group_id = account.id.clone();
    let mut body = group(
        format!("calendar-group-{}", account.id),
        account.email.clone(),
        check,
        move |cx| {
            toggle_group.update(cx, |state, cx| {
                state.set_google_account_selected(&group_id, check != GroupCheck::All, cx)
            })
        },
        GroupFold::new(calendar_state, &account.id, collapsed),
        None,
    );
    if collapsed {
        return body;
    }
    for index in listed_calendars(&selected, &primary, expanded) {
        let calendar = &account.calendars[index];
        let toggle = calendar_state.clone();
        let (account_id, calendar_id) = (account.id.clone(), calendar.id.clone());
        let color = google_calendar_index(accounts, &account.id, &calendar.id)
            .map_or_else(theme::accent, theme::calendar_color);
        body = body.child(calendar_row(
            format!("calendar-picker-{}-{}", account.id, calendar.id),
            calendar.summary.clone(),
            None,
            calendar.selected,
            color,
            move |cx| {
                toggle.update(cx, |state, cx| {
                    state.toggle_google_calendar_selected(&account_id, &calendar_id, cx)
                });
            },
        ));
    }
    if offers_show_all(account.calendars.len()) {
        body = body.child(show_all_row(&account.id, expanded, expand));
    }
    body
}

fn caldav_group(
    calendar_state: &Entity<CalendarState>,
    accounts: &CalendarAccounts,
    account: &CalDavAccount,
    collapsed: bool,
) -> Div {
    let selected: Vec<bool> = account
        .calendars
        .iter()
        .map(|calendar| calendar.selected)
        .collect();
    let check = group_check(&selected);
    let (toggle_group, group_id) = (calendar_state.clone(), account.id.clone());
    let mut body = group(
        format!("calendar-group-caldav-{}", account.id),
        format!("CalDAV · {}", account.display_name),
        check,
        move |cx| {
            toggle_group.update(cx, |state, cx| {
                state.set_caldav_account_selected(&group_id, check != GroupCheck::All, cx)
            })
        },
        GroupFold::new(calendar_state, &account.id, collapsed),
        None,
    );
    if collapsed {
        return body;
    }
    for calendar in &account.calendars {
        let toggle = calendar_state.clone();
        let (account_id, calendar_id) = (account.id.clone(), calendar.id.clone());
        let color_index = accounts
            .google_accounts
            .iter()
            .map(|account| account.calendars.len())
            .sum::<usize>()
            + 1
            + accounts
                .caldav_accounts
                .iter()
                .flat_map(|account| account.calendars.iter().map(|c| c.id.as_str()))
                .position(|id| id == calendar.id)
                .unwrap_or(0);
        body = body.child(calendar_row(
            format!("calendar-picker-caldav-{}-{}", account.id, calendar.id),
            calendar.summary.clone(),
            None,
            calendar.selected,
            theme::calendar_color(color_index),
            move |cx| {
                toggle.update(cx, |state, cx| {
                    state.toggle_caldav_calendar_selected(&account_id, &calendar_id, cx)
                });
            },
        ));
    }
    body
}

fn ics_row(
    calendar_state: &Entity<CalendarState>,
    subscription: &IcsSubscription,
) -> Stateful<Div> {
    let toggle = calendar_state.clone();
    let id = subscription.id.clone();
    calendar_row(
        format!("calendar-picker-ics-{}", subscription.id),
        subscription.summary.clone(),
        None,
        subscription.selected,
        theme::calendar_color(8),
        move |cx| {
            toggle.update(cx, |state, cx| {
                state.toggle_ics_subscription_selected(&id, cx)
            })
        },
    )
}

/// Folds the calendars under a group header.
#[derive(Clone)]
struct GroupFold {
    calendar: Entity<CalendarState>,
    group: String,
    /// As it is drawn.
    collapsed: bool,
}

impl GroupFold {
    fn new(calendar: &Entity<CalendarState>, group: &str, collapsed: bool) -> Self {
        GroupFold {
            calendar: calendar.clone(),
            group: group.to_owned(),
            collapsed,
        }
    }

    fn is_open(&self, cx: &App) -> bool {
        let prefs = &self.calendar.read(cx).calendar_prefs;
        !prefs.group_collapsed(&self.group)
    }

    fn toggle(&self, cx: &mut App) {
        self.calendar.update(cx, |state, cx| {
            state.update_calendar_prefs(|prefs| prefs.toggle_group(&self.group), cx)
        })
    }
}

/// Group header: chevron to collapse, a check box for the whole group, the title.
fn group(
    id: String,
    title: String,
    check: GroupCheck,
    toggle: impl Fn(&mut App) + 'static,
    fold: GroupFold,
    menu: Option<AnyElement>,
) -> Div {
    let open = !fold.collapsed;
    let is_open = {
        let fold = fold.clone();
        move |cx: &App| fold.is_open(cx)
    };
    v_flex().w_full().pt(px(6.)).child(
        h_flex()
            .h(px(ROW_HEIGHT))
            .flex_none()
            .w_full()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .id(SharedString::from(format!("{id}-chevron")))
                    .button_named(joined([title.clone(), open_words(open)]))
                    .flex_none()
                    .cursor_pointer()
                    .child(icon(
                        if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        14.,
                        theme::text_muted(),
                    ))
                    .on_fold(open, is_open, move |_, _, cx| fold.toggle(cx)),
            )
            .child(
                div()
                    .id(SharedString::from(format!("{id}-check")))
                    .role(Role::CheckBox)
                    .aria_label(title.clone())
                    .aria_toggled(toggled(check))
                    .flex_none()
                    .cursor_pointer()
                    .child(check_box(check, theme::accent()))
                    .on_press(move |_, _, cx| toggle(cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(title),
            )
            .children(menu),
    )
}

fn toggled(check: GroupCheck) -> Toggled {
    match check {
        GroupCheck::All => Toggled::True,
        GroupCheck::Some => Toggled::Mixed,
        GroupCheck::None => Toggled::False,
    }
}

/// `note` is what the row draws after the label, as that it is loading.
fn calendar_row(
    id: impl Into<ElementId>,
    label: String,
    note: Option<String>,
    on: bool,
    color: Hsla,
    on_click: impl Fn(&mut App) + 'static,
) -> Stateful<Div> {
    let check = if on {
        GroupCheck::All
    } else {
        GroupCheck::None
    };
    let on_click = Rc::new(on_click);
    let press = on_click.clone();
    h_flex()
        .id(id)
        .h(px(ROW_HEIGHT))
        .flex_none()
        .w_full()
        .items_center()
        .gap(px(8.))
        .pl(px(24.))
        .pr(px(4.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|row| row.bg(theme::popup_hover()))
        .on_click(move |_, _, cx| on_click(cx))
        .child(
            h_flex()
                .id("calendar")
                .role(Role::CheckBox)
                .aria_label(joined([label.clone(), note.unwrap_or_default()]))
                .aria_toggled(toggled(check))
                .on_a11y_action(AccessibleAction::Click, move |_, _, cx| press(cx))
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .child(check_box(check, color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_label())
                        .text_color(theme::text())
                        .child(label),
                ),
        )
}

/// Check box in the calendar's colour: filled with a tick when on, a dash when partly on.
fn check_box(check: GroupCheck, color: Hsla) -> Div {
    div()
        .size(px(CHECK_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .map(|check_box| match check {
            GroupCheck::All => {
                check_box
                    .bg(color)
                    .child(icon(IconName::Check, 10., theme::on_accent()))
            }
            GroupCheck::Some => check_box.bg(color.opacity(0.5)).child(
                div()
                    .w(px(8.))
                    .h(px(2.))
                    .rounded_full()
                    .bg(theme::on_accent()),
            ),
            // Lines stay soft: an empty box is a light fill of the calendar colour.
            GroupCheck::None => check_box.bg(color.opacity(0.22)),
        })
}

#[cfg(test)]
mod tests {
    use super::{
        PeopleGroup, PeopleList, PersonCalendar, is_people, move_targets, shows_group,
        with_place_for_shared,
    };

    #[test]
    fn nobody_is_moved_to_other_calendars() {
        let group = |guid: &str, custom, outlook_other| PeopleGroup {
            guid: guid.to_owned(),
            custom,
            outlook_other,
            ..PeopleGroup::default()
        };
        let person = |id: &str, group: &str| PersonCalendar {
            id: id.to_owned(),
            name: id.to_owned(),
            email: format!("{id}@example.com"),
            color: None,
            selected: false,
            group: group.to_owned(),
            order: String::new(),
        };
        let list = PeopleList {
            groups: vec![
                group("people", false, false),
                group("other", false, true),
                group("team", true, false),
            ],
            people: vec![person("mara", "people"), person("sofia", "other")],
            ..PeopleList::default()
        };
        let targets = |index: usize| -> Vec<String> {
            let targets = move_targets(&list, &list.people[index]);
            targets.into_iter().map(|group| group.guid).collect()
        };
        assert_eq!(targets(0), ["team"]);
        assert_eq!(targets(1), ["people", "team"]);

        let mut org = group("org", false, false);
        org.org_team = true;
        let mut list = PeopleList {
            groups: vec![org, group("people", false, false)],
            people: vec![person("lea", "org")],
            ..PeopleList::default()
        };
        assert!(move_targets(&list, &person("mara", "people")).is_empty());
        let shown = |list: &PeopleList| -> Vec<bool> {
            let groups = list.groups.iter();
            groups.map(|group| shows_group(list, group)).collect()
        };
        assert_eq!(shown(&list), [true, false]);
        list.people.push(person("mara", "people"));
        assert_eq!(shown(&list), [true, true]);

        assert_eq!(with_place_for_shared(&list, true), list);
        let unread = PeopleList::default();
        assert_eq!(with_place_for_shared(&unread, false), unread);
        assert!(is_people(&with_place_for_shared(&unread, true).groups[0]));
    }
}
