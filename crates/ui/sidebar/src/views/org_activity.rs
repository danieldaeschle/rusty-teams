//! The button at the bottom of the app bar for the activity in the user's other accounts and orgs,
//! with the pinned orgs above it. Counts, limits and texts are those of Teams.

use std::collections::HashMap;

use app_base::orgs::Org;
use app_ui_kit::layout::{RAIL_ITEM_HEIGHT, RAIL_ITEM_WIDTH};
use app_ui_kit::spoken::{SpokenControl as _, counted, joined, read_heading, read_text};
use chrono::{Local, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::activity_panel::{headline, kind_glyph};
use super::app_hooks::{self, PopOutTarget};
use super::widgets::{RAIL_BADGE, badge_pill, filled_icon, icon};
use crate::activity::Entry;
use crate::activity_center::ActivityCenter;
use crate::app_state::{AppEvent, AppState, selection_for_or_store};
use crate::format;
use crate::i18n::tr;
use crate::sidebar_model::{unread_channel_count, unread_chat_count};
use crate::theme;

pub const OTHER_ORGS_TAG: &str = "shell/islands/rail/other-orgs";
pub const OTHER_ORGS_PANEL_TAG: &str = "shell/other-orgs-panel";
const PINS_KEY: &str = "appearance.pinned_orgs";
const MAX_PINS: usize = 3;
/// More entries of one org are behind "See all activity".
const MAX_ENTRIES: usize = 10;
const PANEL_WIDTH: f32 = 340.;
const PANEL_MAX_HEIGHT: f32 = 560.;
const PANEL_PADDING: f32 = 16.;
const TILE_SIZE: f32 = 32.;
const TILE_RADIUS: f32 = 6.;
const ROW_ICON_SIZE: f32 = 24.;

/// The orgs pinned to the app bar, by [`OtherOrg::key`]. Every org's app bar shows the same ones.
struct PinnedOrgs(Vec<String>);

impl Global for PinnedOrgs {}

/// An org of one of the loaded accounts.
#[derive(Clone)]
struct OtherOrg {
    key: String,
    name: String,
    email: String,
    home: Entity<AppState>,
    /// `None` when the account knows no orgs.
    org: Option<Org>,
    /// `None` for a guest org that was not opened in this run.
    state: Option<Entity<AppState>>,
    current: bool,
    signed_out: bool,
    chats: usize,
    channels: usize,
    activity: usize,
}

impl OtherOrg {
    fn count(&self) -> usize {
        if self.current {
            0
        } else {
            self.chats + self.channels + self.activity
        }
    }

    fn bring(&self, cx: &mut App) {
        match &self.org {
            Some(org) => self.home.update(cx, |state, cx| state.bring_org(org, cx)),
            None => app_hooks::show_account(&self.home, cx),
        }
    }
}

struct Watched {
    state: Entity<AppState>,
    activity: Option<Entity<ActivityCenter>>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Flyout {
    Others,
    Pinned(String),
}

pub struct OrgActivityBar {
    app: Entity<AppState>,
    watched: Vec<Watched>,
    open: Option<Flyout>,
}

impl OrgActivityBar {
    pub fn new(app: Entity<AppState>) -> Self {
        OrgActivityBar {
            app,
            watched: Vec::new(),
            open: None,
        }
    }

    /// Follows the loaded orgs. They come and go while other orgs are in the window.
    fn watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let states = app_hooks::loaded_orgs(cx);
        self.watched.retain(|known| states.contains(&known.state));
        for state in states {
            if self.watched.iter().any(|known| known.state == state) {
                continue;
            }
            let mut subscriptions = vec![cx.subscribe(&state, |_, _, event: &AppEvent, cx| {
                if matches!(
                    event,
                    AppEvent::Sidebar | AppEvent::Status | AppEvent::Directory | AppEvent::Refresh
                ) {
                    cx.notify();
                }
            })];
            let activity = app_hooks::open_activity(&state, window, cx);
            if let Some(activity) = &activity {
                subscriptions.push(cx.observe(activity, |_, _, cx| cx.notify()));
            }
            self.watched.push(Watched {
                state,
                activity,
                _subscriptions: subscriptions,
            });
        }
    }

    fn activity_of(&self, state: &Entity<AppState>) -> Option<&Entity<ActivityCenter>> {
        let known = self.watched.iter().find(|known| known.state == *state)?;
        known.activity.as_ref()
    }

    /// Every org of every account in the order of the profile menu, the one in the window too.
    fn orgs(&self, cx: &App) -> Vec<OtherOrg> {
        let accounts = app_hooks::accounts(cx);
        accounts
            .iter()
            .flat_map(|home| self.orgs_of(home, cx))
            .collect()
    }

    fn orgs_of(&self, home: &Entity<AppState>, cx: &App) -> Vec<OtherOrg> {
        let account = home.read(cx);
        let slot = account.account.name().unwrap_or_default();
        let loaded_as = |org: &Org| {
            let states = self.watched.iter().map(|known| &known.state);
            states
                .filter(|state| state.read(cx).account == account.account)
                .find(|state| state.read(cx).orgs.is_active(org))
                .cloned()
        };
        let build = |org: Option<&Org>, state: Option<Entity<AppState>>| {
            let me = account.directory.me.as_ref();
            let own_name = || me.map_or_else(|| tr("auth.sign_in"), |me| me.display_name.clone());
            let guest = org.filter(|org| org.guest);
            let (chats, channels) = match (&state, org) {
                (Some(state), _) => {
                    let sidebar = &state.read(cx).sidebar;
                    (
                        unread_chat_count(&sidebar.chats) as usize,
                        unread_channel_count(sidebar),
                    )
                }
                (None, Some(org)) => (account.org_unread_count(org), 0),
                (None, None) => (0, 0),
            };
            let activity = state.as_ref().and_then(|state| self.activity_of(state));
            OtherOrg {
                key: format!("{slot}/{}", guest.map_or("", |org| org.id.as_str())),
                name: org.map_or_else(own_name, |org| org.name.clone()),
                email: account.own_email.clone(),
                home: home.clone(),
                org: org.cloned(),
                current: state.as_ref() == Some(&self.app),
                signed_out: org.is_some_and(|org| account.org_needs_sign_in(org)),
                state,
                chats,
                channels,
                activity: activity.map_or(0, |activity| activity.read(cx).feed().bell_count()),
            }
        };
        if account.orgs.list.iter().all(|org| org.guest) {
            return vec![build(None, Some(home.clone()))];
        }
        let on = account
            .orgs
            .list
            .iter()
            .filter(|org| account.orgs.is_on(org));
        on.map(|org| build(Some(org), loaded_as(org))).collect()
    }

    fn pins(&self, cx: &mut App) -> Vec<String> {
        if !cx.has_global::<PinnedOrgs>() {
            let saved = self.app.read(cx).store.meta(PINS_KEY).ok().flatten();
            let saved = saved.unwrap_or_default();
            cx.set_global(PinnedOrgs(saved.lines().map(str::to_owned).collect()));
        }
        cx.global::<PinnedOrgs>().0.clone()
    }

    fn set_pinned(&mut self, key: &str, pinned: bool, cx: &mut Context<Self>) {
        let mut pins = self.pins(cx);
        pins.retain(|pin| pin != key);
        if pinned {
            pins.push(key.to_owned());
        }
        if let Err(error) = self.app.read(cx).store.set_meta(PINS_KEY, &pins.join("\n")) {
            app_base::diagnostics::record(format!("orgs: the pins are not saved: {error}"));
        }
        cx.set_global(PinnedOrgs(pins));
        self.close(cx);
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        self.open = None;
        cx.notify();
    }

    /// As in Teams the chat or channel gets a window of its own and the main window stays.
    fn open_entry(&mut self, state: &Entity<AppState>, entry: &Entry, cx: &mut Context<Self>) {
        self.close(cx);
        if let Some(activity) = self.activity_of(state).cloned() {
            activity.update(cx, |activity, cx| activity.mark_read(&entry.id, cx));
        }
        let org = state.read(cx);
        let id = &entry.conversation_id;
        if selection_for_or_store(&org.sidebar, &org.store, id).is_some() {
            let target = PopOutTarget {
                conversation_id: id.clone(),
                thread_root: None,
            };
            app_hooks::pop_out(state, &target, cx);
        } else {
            state.update(cx, |state, cx| state.show_activity_here(cx));
        }
    }

    fn flyout(
        &self,
        flyout: Flyout,
        orgs: Vec<OtherOrg>,
        full: bool,
        trigger: Button,
        cx: &mut Context<Self>,
    ) -> Popover {
        let bar = cx.entity();
        let toggled = bar.clone();
        let id = match &flyout {
            Flyout::Others => "other-orgs-flyout".to_owned(),
            Flyout::Pinned(key) => format!("pinned-org-flyout-{key}"),
        };
        let open = self.open.as_ref() == Some(&flyout);
        let opened = flyout.clone();
        let pinned = flyout != Flyout::Others;
        Popover::new(SharedString::from(id))
            .accessibility_label(panel_title(&orgs, pinned))
            .anchor(Anchor::LeftCenter)
            .p(px(0.))
            .trigger(trigger)
            .open(open)
            .on_open_change(move |open, _, cx| {
                let (open, opened) = (*open, opened.clone());
                toggled.update(cx, |bar, cx| {
                    if open {
                        bar.open = Some(opened);
                    } else if bar.open.as_ref() == Some(&opened) {
                        bar.open = None;
                    }
                    cx.notify();
                })
            })
            .content(move |_, _, cx| panel(&bar, &orgs, pinned, full, cx))
    }
}

impl Render for OrgActivityBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.watch(window, cx);
        let orgs = self.orgs(cx);
        let bar = v_flex().w_full().items_center().gap(px(2.));
        if orgs.len() < 2 {
            return bar;
        }
        let pins = self.pins(cx);
        let pinned: Vec<OtherOrg> = pins
            .iter()
            .filter_map(|pin| orgs.iter().find(|org| org.key == *pin).cloned())
            .take(MAX_PINS)
            .collect();
        let others: Vec<OtherOrg> = orgs
            .into_iter()
            .filter(|org| org.count() > 0 && !pinned.iter().any(|pin| pin.key == org.key))
            .collect();
        let full = pinned.len() == MAX_PINS;
        let total = others.iter().map(OtherOrg::count).sum();
        let pinned = pinned.into_iter().map(|org| {
            let selector = format!("pinned-org/{}", org.key);
            let trigger = pinned_button(&org);
            let flyout = Flyout::Pinned(org.key.clone());
            div().debug_selector(move || selector).child(self.flyout(
                flyout,
                vec![org],
                full,
                trigger,
                cx,
            ))
        });
        let pinned: Vec<_> = pinned.collect();
        let open = self.open == Some(Flyout::Others);
        let hub = self.flyout(Flyout::Others, others, full, others_button(total, open), cx);
        bar.children(pinned)
            .child(div().debug_selector(|| OTHER_ORGS_TAG.into()).child(hub))
            // The folded app bar closes on a release that reaches it.
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    }
}

fn rail_button(id: String, name: String, count: usize, glyph: AnyElement) -> Button {
    let unread = (count > 0).then(|| counted(&tr("sidebar.filter.unread"), count));
    Button::new(SharedString::from(id))
        .ghost()
        .w(px(RAIL_ITEM_WIDTH))
        .h(px(RAIL_ITEM_HEIGHT))
        .p(px(0.))
        .accessibility_label(joined([name.clone(), unread.unwrap_or_default()]))
        .tooltip(name)
        .child(
            div()
                .relative()
                .size(px(TILE_SIZE))
                .flex()
                .items_center()
                .justify_center()
                .child(glyph)
                .children(corner_count(count)),
        )
}

fn corner_count(count: usize) -> Option<Div> {
    let shown = count.min(u32::MAX as usize) as u32;
    (count > 0).then(|| {
        badge_pill(shown, RAIL_BADGE, theme::accent(), theme::on_accent())
            .absolute()
            .bottom(px(TILE_SIZE - 10.))
            .left(px(TILE_SIZE - 12.))
    })
}

fn others_button(count: usize, open: bool) -> Button {
    let color = if open {
        theme::accent_text()
    } else {
        theme::text_muted()
    };
    let glyph = div()
        .relative()
        .size(px(20.))
        .child(icon(IconName::UserRound, 20., color))
        .child(
            div()
                .absolute()
                .top(px(9.))
                .left(px(10.))
                .p(px(1.))
                .rounded_full()
                .bg(theme::background())
                .child(filled_icon(IconName::Bell, 11., color)),
        );
    rail_button(
        "other-orgs".to_owned(),
        tr("rail.other_orgs"),
        count,
        glyph.into_any_element(),
    )
}

fn pinned_button(org: &OtherOrg) -> Button {
    rail_button(
        format!("pinned-org-{}", org.key),
        org.name.clone(),
        org.count(),
        org_tile(org).into_any_element(),
    )
}

fn org_tile(org: &OtherOrg) -> Div {
    div()
        .size(px(TILE_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(TILE_RADIUS))
        .bg(theme::avatar_color(theme::palette_index(&org.key)))
        .text_color(theme::white())
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
        .child(format::team_initials(&org.name))
}

fn panel_title(orgs: &[OtherOrg], pinned: bool) -> String {
    match orgs.first() {
        Some(org) if pinned && org.current => tr("rail.current_org"),
        Some(org) if pinned => org.name.clone(),
        _ => tr("rail.other_orgs"),
    }
}

fn panel(
    bar: &Entity<OrgActivityBar>,
    orgs: &[OtherOrg],
    pinned: bool,
    full: bool,
    cx: &App,
) -> AnyElement {
    let blocks = orgs
        .iter()
        .enumerate()
        .map(|(index, org)| org_block(bar, org, pinned, full, index > 0, cx));
    v_flex()
        .debug_selector(|| OTHER_ORGS_PANEL_TAG.into())
        .w(px(PANEL_WIDTH))
        .max_h(px(PANEL_MAX_HEIGHT))
        .child(
            read_heading("other-orgs-title", panel_title(orgs, pinned))
                .px(px(PANEL_PADDING))
                .pt(px(PANEL_PADDING))
                .pb(px(8.))
                .text_size(theme::text_body())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text()),
        )
        .child(
            v_flex()
                .id("other-orgs-list")
                .max_h(px(PANEL_MAX_HEIGHT - 48.))
                .overflow_y_scrollbar()
                .pb(px(8.))
                .children(blocks)
                .when(orgs.is_empty(), |list| list.child(caught_up())),
        )
        .into_any_element()
}

fn caught_up() -> Stateful<Div> {
    read_text("other-orgs-empty", tr("rail.caught_up"))
        .px(px(PANEL_PADDING))
        .py(px(24.))
        .text_center()
        .text_size(theme::text_label())
        .text_color(theme::text_muted())
}

fn org_block(
    bar: &Entity<OrgActivityBar>,
    org: &OtherOrg,
    pinned: bool,
    full: bool,
    divided: bool,
    cx: &App,
) -> Div {
    let rows = if org.signed_out || org.current {
        Vec::new()
    } else {
        org_rows(bar, org, cx)
    };
    let quiet = rows.is_empty() && !org.signed_out;
    v_flex()
        .when(divided, |block| {
            block
                .mt(px(8.))
                .border_t_1()
                .border_color(theme::border())
                .pt(px(4.))
        })
        .child(org_header(bar, org, pinned, full))
        .when(org.signed_out, |block| {
            block.child(
                read_text(
                    SharedString::from(format!("org-signed-out-{}", org.key)),
                    tr("rail.org_signed_out"),
                )
                .px(px(PANEL_PADDING))
                .py(px(8.))
                .text_size(theme::text_label())
                .text_color(theme::text_muted()),
            )
        })
        .children(rows)
        .when(quiet, |block| block.child(caught_up()))
}

fn org_header(bar: &Entity<OrgActivityBar>, org: &OtherOrg, pinned: bool, full: bool) -> Div {
    let (shown, switched) = (org.clone(), bar.clone());
    let (key, pin_bar) = (org.key.clone(), bar.clone());
    let selector = format!("org-pin/{}", org.key);
    let blocked = !pinned && full;
    let (pin_icon, pin_text) = match (pinned, blocked) {
        (true, _) => (IconName::PinOff, "rail.unpin_org"),
        (false, true) => (IconName::Pin, "rail.pins_full"),
        (false, false) => (IconName::Pin, "rail.pin_org"),
    };
    let switch_label = if org.signed_out {
        tr("auth.sign_in")
    } else {
        tr("rail.switch_org")
    };
    h_flex()
        .px(px(PANEL_PADDING))
        .py(px(8.))
        .gap(px(10.))
        .items_center()
        .child(org_tile(org).relative().children(corner_count(org.count())))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    read_heading(
                        SharedString::from(format!("org-name-{}", org.key)),
                        org.name.clone(),
                    )
                    .truncate()
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text()),
                )
                .when(!org.email.is_empty(), |lines| {
                    lines.child(
                        div()
                            .truncate()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(org.email.clone()),
                    )
                }),
        )
        .when(!org.current, |header| {
            header.child(
                Button::new(SharedString::from(format!("switch-org-{}", org.key)))
                    .small()
                    .label(switch_label)
                    .on_click(move |_, _, cx| {
                        switched.update(cx, |bar, cx| bar.close(cx));
                        shown.bring(cx);
                    }),
            )
        })
        .child(
            div().debug_selector(move || selector).child(
                Button::new(SharedString::from(format!("pin-org-{}", org.key)))
                    .ghost()
                    .small()
                    .icon(pin_icon)
                    .disabled(blocked)
                    .accessibility_label(tr(pin_text))
                    .tooltip(tr(pin_text))
                    .on_click(move |_, _, cx| {
                        pin_bar.update(cx, |bar, cx| bar.set_pinned(&key, !pinned, cx))
                    }),
            ),
        )
}

fn org_rows(bar: &Entity<OrgActivityBar>, org: &OtherOrg, cx: &App) -> Vec<AnyElement> {
    let mut rows = Vec::new();
    for (count, name, glyph) in [
        (org.chats, "rail.unread_chats", IconName::MessageSquare),
        (org.channels, "rail.unread_channels", IconName::Users),
    ] {
        if count == 0 {
            continue;
        }
        let (bar, target) = (bar.clone(), org.clone());
        let glyph = icon(glyph, 14., theme::accent_text()).into_any_element();
        rows.push(
            activity_row(
                format!("{name}-{}", org.key),
                glyph,
                tr(name),
                String::new(),
            )
            .on_press(move |_, _, cx| {
                bar.update(cx, |bar, cx| bar.close(cx));
                target.bring(cx);
            })
            .into_any_element(),
        );
    }
    let feed = org.state.as_ref().and_then(|state| {
        let activity = bar.read(cx).activity_of(state)?;
        Some((state, activity.read(cx).feed()))
    });
    let Some((state, feed)) = feed else {
        return rows;
    };
    let mut entries: Vec<&Entry> = feed
        .entries()
        .iter()
        .filter(|entry| entry.counts_for_bell)
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.updated_at));
    let today = Utc::now().with_timezone(&Local).date_naive();
    for entry in entries.iter().take(MAX_ENTRIES) {
        let (bar, state, entry) = (bar.clone(), state.clone(), (*entry).clone());
        rows.push(
            activity_row(
                format!("org-entry-{}-{}", org.key, entry.id),
                kind_glyph(&entry, 14.),
                headline(&entry, &state.read(cx).sidebar, &HashMap::new()),
                format::list_time_label(entry.updated_at, today, format::Zone::Local),
            )
            .on_press(move |_, _, cx| bar.update(cx, |bar, cx| bar.open_entry(&state, &entry, cx)))
            .into_any_element(),
        );
    }
    if entries.len() > MAX_ENTRIES {
        let (bar, state) = (bar.clone(), state.clone());
        rows.push(
            h_flex()
                .px(px(PANEL_PADDING))
                .pt(px(4.))
                .child(
                    Button::new(SharedString::from(format!("all-activity-{}", org.key)))
                        .ghost()
                        .small()
                        .label(tr("rail.all_activity"))
                        .on_click(move |_, _, cx| {
                            bar.update(cx, |bar, cx| bar.close(cx));
                            state.update(cx, |state, cx| state.show_activity_here(cx));
                        }),
                )
                .into_any_element(),
        );
    }
    rows
}

fn activity_row(id: String, glyph: AnyElement, text: String, time: String) -> Stateful<Div> {
    let selector = id.clone();
    h_flex()
        .id(SharedString::from(id))
        .debug_selector(move || selector)
        .button_named(joined([text.clone(), time.clone()]))
        .mx(px(8.))
        .px(px(8.))
        .py(px(6.))
        .gap(px(10.))
        .items_start()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|row| row.bg(theme::row_hover()))
        .child(
            div()
                .size(px(ROW_ICON_SIZE))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(theme::surface_raised())
                .child(glyph),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pt(px(2.))
                .line_clamp(2)
                .text_size(theme::text_label())
                .text_color(theme::text())
                .child(text),
        )
        .when(!time.is_empty(), |row| {
            row.child(
                div()
                    .flex_none()
                    .pt(px(4.))
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(time),
            )
        })
}
