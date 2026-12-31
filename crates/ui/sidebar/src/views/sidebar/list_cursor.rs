//! The keyboard's place in the chat list and in the list of teams. The list draws only the rows
//! near the window, so the focus lies on the list and a ring marks the row.

use app_ui_kit::long_press::right_click_at;
use gpui_kit::component::ElementExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::SidebarTeam;

use super::{
    CHANNEL_LEVEL, QUICK_ROW_HEIGHT, QUICK_VIEWS_SECTION_ID, ROW_LEVEL, SECTION_GAP,
    SECTION_HEIGHT, SECTION_LEVEL, SidebarEvent, SidebarTab, SidebarView, TEAMS_SECTION_ID,
    id_prefix, save_collapsed_teams, team_expanded, team_holds,
};
use crate::app_state::{QuickView, Selection};
use crate::channel_filter::ChannelFilter;
use crate::sidebar_model::{Step, team_channel_rows, team_hoisted};
use crate::theme;

pub const LIST_CURSOR_TAG: &str = "shell/islands/sidebar/list-cursor";
pub(super) const PINNED_GROUP: &str = "pinned";
const RING_INSET: f32 = 6.;
const RING_WIDTH: f32 = 2.;
const RING_RADIUS: f32 = 8.;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Row {
    Section,
    More,
    Quick(QuickView),
    Conversation(Selection),
    Team(String),
    AllChannels(String),
    HiddenTeams,
}

/// `group` keeps apart the rows of a channel that is listed twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Place {
    pub group: String,
    pub row: Row,
}

impl Place {
    pub fn new(group: impl Into<String>, row: Row) -> Self {
        Place {
            group: group.into(),
            row,
        }
    }

    pub fn channel(group: &str, channel_id: &str) -> Self {
        let selection = Selection::Channel(channel_id.to_owned());
        Place::new(group, Row::Conversation(selection))
    }

    pub fn shows_conversation(&self, id: &str) -> bool {
        matches!(&self.row, Row::Conversation(shown) if shown.conversation_id() == id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyRow {
    place: Place,
    level: usize,
    /// `None`: the row has nothing to open or close.
    open: Option<bool>,
}

pub(super) fn team_group(team_id: &str, hoisted: bool) -> String {
    format!("{}{team_id}", id_prefix(hoisted))
}

impl SidebarView {
    fn key_rows(&self, cx: &App) -> Vec<KeyRow> {
        let mut rows = Vec::new();
        match self.tab {
            SidebarTab::Chats => {
                self.push_quick_views(&mut rows, cx);
                self.push_sections(&mut rows, cx);
                if let Some(filter) = self.combined_channel_filter(cx) {
                    self.push_teams(&mut rows, true, &filter, cx);
                }
            }
            SidebarTab::Channels => self.push_teams(&mut rows, false, &self.channel_filter, cx),
            _ => {}
        }
        rows
    }

    fn push_quick_views(&self, rows: &mut Vec<KeyRow>, cx: &App) {
        if self.chat_filter.is_active() {
            return;
        }
        let views = self.shown_quick_views(cx);
        if views.is_empty() {
            return;
        }
        let open = !(self.state.read(cx).collapsed).contains(QUICK_VIEWS_SECTION_ID);
        rows.push(section_row(QUICK_VIEWS_SECTION_ID, Some(open)));
        if open {
            rows.extend(views.into_iter().map(|(view, _)| KeyRow {
                place: Place::new(QUICK_VIEWS_SECTION_ID, Row::Quick(view)),
                level: ROW_LEVEL,
                open: None,
            }));
        }
    }

    fn push_sections(&self, rows: &mut Vec<KeyRow>, cx: &App) {
        for section in self.chat_sections(cx) {
            rows.push(section_row(&section.id, Some(!section.collapsed)));
            if section.collapsed {
                continue;
            }
            let more = section.hidden_count > 0 || section.list_expanded;
            rows.extend(section.items.iter().map(|item| {
                let selection = if item.team_id.is_some() {
                    Selection::Channel(item.id.clone())
                } else {
                    Selection::Chat(item.id.clone())
                };
                KeyRow {
                    place: Place::new(&section.id, Row::Conversation(selection)),
                    level: ROW_LEVEL,
                    open: None,
                }
            }));
            if more {
                rows.push(KeyRow {
                    place: Place::new(&section.id, Row::More),
                    level: ROW_LEVEL,
                    open: None,
                });
            }
        }
    }

    fn push_teams(&self, rows: &mut Vec<KeyRow>, combined: bool, filter: &ChannelFilter, cx: &App) {
        let state = self.state.read(cx);
        let filtering = filter.is_active();
        let filtered = filtering.then(|| filter.apply(&state.sidebar.teams));
        let teams: &[SidebarTeam] = filtered.as_deref().unwrap_or(&state.sidebar.teams);
        if combined && filtering && teams.is_empty() {
            return;
        }
        if !combined && !filtering {
            let pinned: Vec<&String> = (state.directory.pinned_channels.iter())
                .filter(|id| {
                    (teams.iter().flat_map(|entry| &entry.channels))
                        .any(|channel| &channel.id == *id)
                })
                .collect();
            if !pinned.is_empty() {
                rows.push(section_row(PINNED_GROUP, None));
                rows.extend(pinned.into_iter().map(|id| KeyRow {
                    place: Place::channel(PINNED_GROUP, id),
                    level: ROW_LEVEL,
                    open: None,
                }));
            }
        }
        let collapsed = combined && self.teams_section_collapsed(cx);
        let folds = combined && !self.chat_filter.is_active();
        rows.push(section_row(TEAMS_SECTION_ID, folds.then_some(!collapsed)));
        if collapsed {
            return;
        }
        let selected = state.selection.as_ref().filter(|_| !state.new_chat);
        for entry in teams
            .iter()
            .filter(|entry| !entry.hidden || team_hoisted(entry))
        {
            self.push_team(rows, entry, entry.hidden, filtering, selected, cx);
        }
        let mut hidden = teams.iter().filter(|entry| entry.hidden).peekable();
        if hidden.peek().is_none() {
            return;
        }
        let holds_selection = hidden.clone().any(|entry| team_holds(entry, selected));
        let open = self.hidden_teams_open || holds_selection;
        rows.push(KeyRow {
            place: Place::new(TEAMS_SECTION_ID, Row::HiddenTeams),
            level: ROW_LEVEL,
            open: (!holds_selection).then_some(open),
        });
        if open {
            for entry in hidden {
                self.push_team(rows, entry, false, filtering, selected, cx);
            }
        }
    }

    fn push_team(
        &self,
        rows: &mut Vec<KeyRow>,
        entry: &SidebarTeam,
        hoisted_only: bool,
        filtering: bool,
        selected: Option<&Selection>,
        cx: &App,
    ) {
        let team_id = &entry.team.id;
        let group = team_group(team_id, hoisted_only);
        let open = filtering || team_expanded(team_id, &self.collapsed_teams);
        rows.push(KeyRow {
            place: Place::new(&group, Row::Team(team_id.clone())),
            level: ROW_LEVEL,
            open: (!filtering).then_some(open),
        });
        if !open {
            return;
        }
        let shown_in = match selected {
            Some(Selection::Channel(id)) => {
                (self.state.read(cx).channel_team(id)).map(|team| &team.team.id == team_id)
            }
            _ => None,
        };
        let revealed = self.revealed_channel_teams.contains(team_id);
        let channels = team_channel_rows(entry, hoisted_only, revealed, |channel| {
            shown_in != Some(false)
                && matches!(selected, Some(Selection::Channel(id)) if id == &channel.id)
        });
        rows.extend(
            (channels.shown.iter().chain(&channels.revealed)).map(|channel| KeyRow {
                place: Place::channel(&group, &channel.id),
                level: CHANNEL_LEVEL,
                open: None,
            }),
        );
        if channels.hidden_count > 0 {
            rows.push(KeyRow {
                place: Place::new(&group, Row::AllChannels(team_id.clone())),
                level: CHANNEL_LEVEL,
                open: None,
            });
        }
    }

    /// The row with the ring, or else the open conversation.
    fn current_row(&self, rows: &[KeyRow], window: &Window, cx: &App) -> Option<usize> {
        if self.list_focus.is_focused(window)
            && let Some(cursor) = &self.cursor
            && let Some(at) = rows.iter().position(|row| &row.place == cursor)
        {
            return Some(at);
        }
        self.selected_row(rows, cx)
    }

    /// The open conversation, or the closed section or team that holds it.
    fn selected_row(&self, rows: &[KeyRow], cx: &App) -> Option<usize> {
        let state = self.state.read(cx);
        if let Some(view) = state.quick_view {
            return (rows.iter())
                .position(|row| row.place.row == Row::Quick(view))
                .or_else(|| position_of_section(rows, QUICK_VIEWS_SECTION_ID));
        }
        let selection = state.selection.as_ref().filter(|_| !state.new_chat)?;
        let shown = (rows.iter()).position(
            |row| matches!(&row.place.row, Row::Conversation(shown) if shown == selection),
        );
        shown.or_else(|| {
            let holder = match selection {
                Selection::Chat(_) => None,
                Selection::Channel(id) => state.channel_team(id).and_then(|team| {
                    let holder = Row::Team(team.team.id.clone());
                    rows.iter().position(|row| row.place.row == holder)
                }),
            };
            holder.or_else(|| {
                let id = selection.conversation_id();
                let sections = self.chat_sections(cx);
                let section = (sections.iter())
                    .find(|section| section.items.iter().any(|item| item.id == id))?;
                position_of_section(rows, &section.id)
            })
        })
    }

    pub fn has_focus(&self, window: &Window) -> bool {
        self.list_focus.is_focused(window)
    }

    pub fn focus_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.key_rows(cx);
        let at = self.selected_row(&rows, cx).unwrap_or(0);
        self.put_cursor(&rows, at, window, cx);
    }

    pub fn focus_section(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.key_rows(cx);
        let current = self.current_row(&rows, window, cx);
        if let Some(at) = section_beside(&rows, current, step) {
            self.put_cursor(&rows, at, window, cx);
        }
    }

    fn put_cursor(
        &mut self,
        rows: &[KeyRow],
        at: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = rows.get(at) else {
            return;
        };
        self.cursor = Some(row.place.clone());
        self.cursor_unseen.set(true);
        window.focus(&self.list_focus, cx);
        cx.notify();
    }

    /// The row can go while the keyboard is on it: its section is collapsed, the tab changes, or
    /// newer chats push it out of a short section.
    pub(super) fn leave_the_row_that_went(&mut self, cx: &App) {
        let Some(gone) = &self.cursor else {
            return;
        };
        let rows = self.key_rows(cx);
        let more = Place::new(&gone.group, Row::More);
        let pushed_out = rows.iter().position(|row| row.place == more);
        let at = pushed_out
            .or_else(|| rows.iter().position(|row| row.place.group == gone.group))
            .or_else(|| self.closed_teams_header(&rows, &gone.group, cx))
            .or_else(|| self.selected_row(&rows, cx))
            .unwrap_or(0);
        if let Some(row) = rows.get(at) {
            self.cursor = Some(row.place.clone());
            self.cursor_unseen.set(pushed_out.is_none());
        }
    }

    fn closed_teams_header(&self, rows: &[KeyRow], group: &str, cx: &App) -> Option<usize> {
        let teams = &self.state.read(cx).sidebar.teams;
        let of_a_team = teams.iter().any(|entry| {
            [true, false]
                .map(|hoisted| team_group(&entry.team.id, hoisted))
                .contains(&group.to_owned())
        });
        position_of_section(rows, TEAMS_SECTION_ID).filter(|_| of_a_team)
    }

    pub(super) fn on_list_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.list_focus.is_focused(window) {
            return;
        }
        if opens_a_menu(&event.keystroke) {
            cx.stop_propagation();
            self.ask_for_menu(window, cx);
            return;
        }
        // The menu can still wait to be drawn: this key came after it and goes first.
        self.cursor_menu_wanted.set(false);
        if event.keystroke.modifiers.modified() {
            return;
        }
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            cx.stop_propagation();
            cx.emit(SidebarEvent::RestoreFocus);
            return;
        }
        let rows = self.key_rows(cx);
        let Some(at) = self.current_row(&rows, window, cx) else {
            return;
        };
        let target = match (reading_key(key), rows[at].open) {
            ("up", _) => at.checked_sub(1),
            ("down", _) => Some(at + 1),
            ("right", Some(false)) | ("left", Some(true)) | ("enter" | "space", _) => {
                self.cursor = Some(rows[at].place.clone());
                self.press_row(&rows[at], cx);
                None
            }
            ("right", _) => Some(at + 1).filter(|next| {
                rows.get(*next)
                    .is_some_and(|row| row.level > rows[at].level)
            }),
            ("left", _) => (rows[..at].iter()).rposition(|row| row.level < rows[at].level),
            _ => return,
        };
        cx.stop_propagation();
        if let Some(target) = target {
            self.put_cursor(&rows, target, window, cx);
        }
    }

    /// The menu of the row with the ring, which may have to come into view first.
    fn ask_for_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.key_rows(cx);
        if let Some(at) = self.current_row(&rows, window, cx) {
            self.put_cursor(&rows, at, window, cx);
            self.cursor_menu_wanted.set(true);
        }
    }

    fn shows(&self, selection: &Selection, cx: &App) -> bool {
        let state = self.state.read(cx);
        !state.new_chat && state.quick_view.is_none() && state.selection.as_ref() == Some(selection)
    }

    /// What a click on the row does.
    fn press_row(&mut self, KeyRow { place, open, .. }: &KeyRow, cx: &mut Context<Self>) {
        let Place { group, row } = place;
        match row {
            Row::Section if open.is_none() => {}
            Row::Section => (self.state).update(cx, |state, cx| state.toggle_collapsed(group, cx)),
            Row::More => (self.state).update(cx, |state, cx| state.toggle_list_expanded(group, cx)),
            Row::Quick(view) => {
                (self.state).update(cx, |state, cx| state.open_quick_view(*view, cx))
            }
            // Opening it moves the focus there, but this one is open already.
            Row::Conversation(selection) if self.shows(selection, cx) => {
                cx.emit(SidebarEvent::FocusConversation)
            }
            Row::Conversation(selection) => {
                (self.state).update(cx, |state, cx| state.select(selection.clone(), cx))
            }
            Row::Team(team_id) => self.toggle_team(team_id, cx),
            Row::AllChannels(team_id) => {
                if !self.revealed_channel_teams.remove(team_id) {
                    self.revealed_channel_teams.insert(team_id.clone());
                }
            }
            Row::HiddenTeams => self.hidden_teams_open = !self.hidden_teams_open,
        }
        cx.notify();
    }

    pub(super) fn toggle_team(&mut self, team_id: &str, cx: &mut Context<Self>) {
        if !self.collapsed_teams.remove(team_id) {
            self.collapsed_teams.insert(team_id.to_owned());
        }
        save_collapsed_teams(&self.state.read(cx).store, &self.collapsed_teams);
        cx.notify();
    }

    /// The row the ring goes around, while the list has the focus.
    pub(super) fn shown_cursor(&self, window: &Window) -> Option<&Place> {
        (self.cursor.as_ref()).filter(|_| self.list_focus.is_focused(window))
    }

    /// Also true while the focus is elsewhere.
    pub(super) fn cursor_on(&self, group: &str, row: &Row) -> bool {
        (self.cursor.as_ref()).is_some_and(|at| at.group == group && &at.row == row)
    }

    pub(super) fn cursor_on_conversation(&self, group: &str, id: &str) -> bool {
        (self.cursor.as_ref()).is_some_and(|at| at.group == group && at.shows_conversation(id))
    }

    pub(super) fn quick_view_spot(&self, cursor: &Place, top: f32, cx: &App) -> Option<(f32, f32)> {
        if cursor.group != QUICK_VIEWS_SECTION_ID {
            return None;
        }
        let header = top + SECTION_GAP;
        let Row::Quick(view) = &cursor.row else {
            return Some((header, SECTION_HEIGHT));
        };
        if (self.state.read(cx).collapsed).contains(QUICK_VIEWS_SECTION_ID) {
            return None;
        }
        let views = self.shown_quick_views(cx);
        let at = views.iter().position(|(shown, _)| shown == view)?;
        let row = header + SECTION_HEIGHT + at as f32 * QUICK_ROW_HEIGHT;
        Some((row, QUICK_ROW_HEIGHT))
    }

    /// Only while the cursor shows: a click on the list must not take the focus from the composer.
    pub(super) fn takes_list_keys(&self, cursor_shown: bool, cx: &mut Context<Self>) -> Div {
        div().when(cursor_shown, |list| {
            list.track_focus(&self.list_focus)
                .on_key_down(cx.listener(Self::on_list_key))
                // Not the right button: the menu it opens takes the focus.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::RestoreFocus)),
                )
        })
    }

    /// `spot`: top and height of the row the cursor is on.
    pub(super) fn with_cursor_ring(
        &self,
        list: Div,
        spot: Option<(f32, f32)>,
        scroll: &ScrollHandle,
        cx: &mut Context<Self>,
    ) -> Div {
        let list = list.relative();
        let Some((top, height)) = spot else {
            self.cursor_menu_wanted.set(false);
            return list;
        };
        let moves = self.reveal_cursor(top, height, scroll, cx);
        let ring = cursor_ring(top, height);
        list.child(if !moves && self.cursor_menu_wanted.get() {
            let wanted = self.cursor_menu_wanted.clone();
            ring.on_prepaint(move |row, window, cx| {
                window.defer(cx, move |window, cx| {
                    if wanted.take() {
                        open_menu_in(row, window, cx);
                    }
                });
            })
            .into_any_element()
        } else {
            ring.into_any_element()
        })
    }

    /// Brings the row into view once after the cursor moved. Whether the list has to scroll for it.
    fn reveal_cursor(
        &self,
        top: f32,
        height: f32,
        scroll: &ScrollHandle,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.cursor_unseen.replace(false) {
            return false;
        }
        let shown = -f32::from(scroll.offset().y);
        let room = f32::from(scroll.bounds().size.height);
        let wanted = if top < shown {
            top
        } else if room > 1. && top + height > shown + room {
            top + height - room
        } else {
            return false;
        };
        scroll.set_offset(point(px(0.), px(-wanted)));
        let view = cx.entity();
        cx.defer(move |cx| view.update(cx, |_, cx| cx.notify()));
        true
    }
}

fn section_row(id: &str, open: Option<bool>) -> KeyRow {
    KeyRow {
        place: Place::new(id, Row::Section),
        level: SECTION_LEVEL,
        open,
    }
}

fn position_of_section(rows: &[KeyRow], id: &str) -> Option<usize> {
    rows.iter()
        .position(|row| row.place.row == Row::Section && row.place.group == id)
}

/// From inside a section the previous one is the section above, not its own header, as in Teams.
fn section_beside(rows: &[KeyRow], current: Option<usize>, step: Step) -> Option<usize> {
    let headers: Vec<usize> = (rows.iter().enumerate())
        .filter(|(_, row)| row.place.row == Row::Section)
        .map(|(at, _)| at)
        .collect();
    let own = current.and_then(|current| headers.iter().rposition(|at| *at <= current));
    match (own, step) {
        (Some(own), Step::Next) => headers.get(own + 1).copied(),
        (Some(own), Step::Previous) => own.checked_sub(1).map(|above| headers[above]),
        (None, Step::Next) => headers.first().copied(),
        (None, Step::Previous) => headers.last().copied(),
    }
}

/// Shift+F10, or the key that keyboards for Windows and Linux have for this.
fn opens_a_menu(keys: &Keystroke) -> bool {
    match keys.key.as_str() {
        "f10" => keys.modifiers == Modifiers::shift(),
        "menu" => !keys.modifiers.modified(),
        _ => false,
    }
}

/// Lies over the row, so that no row has to know about it.
fn cursor_ring(top: f32, height: f32) -> Div {
    div()
        .debug_selector(|| LIST_CURSOR_TAG.into())
        .absolute()
        .top(px(top))
        .left(px(RING_INSET))
        .right(px(RING_INSET))
        .h(px(height))
        .rounded(px(RING_RADIUS))
        .border(px(RING_WIDTH))
        .border_color(theme::accent())
}

fn open_menu_in(row: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    window.send_mouse_events_for_a_key(|window| right_click_at(row.center(), window, cx));
}
