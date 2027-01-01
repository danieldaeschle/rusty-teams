//! Back and Forward through the places this window showed: the title bar arrows, the mouse side
//! buttons and Alt+Left / Alt+Right (Cmd+[ / Cmd+] on macOS).

use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;

use super::{AppShell, LastViewWaits, covers_conversation};
use crate::app_state::{Selection, selection_for_or_store, selection_title};
use crate::nav_history::Direction;
use crate::views::sidebar::SidebarTab;
use crate::views::title_bar::TitleNav;

/// As many places as Teams lists.
const MENU_PLACES: usize = 10;

/// The open list of places behind or ahead.
pub(super) struct NavMenu {
    direction: Direction,
    menu: Entity<PopupMenu>,
    focus_before: Option<FocusHandle>,
    _dismissed: Subscription,
}

/// One entry of the history: the rail tab, the conversation next to it and the open channel thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Place {
    tab: SidebarTab,
    selection: Option<Selection>,
    thread_root_id: Option<String>,
}

impl NavMenu {
    /// Not when the user has already put the focus elsewhere.
    fn restore_focus(&self, window: &mut Window, cx: &mut App) {
        if let Some(before) = &self.focus_before
            && self.menu.focus_handle(cx).contains_focused(window, cx)
        {
            before.focus(window, cx);
        }
    }
}

impl AppShell {
    /// What the window shows now. Saved, drafts, mentions, a new chat, the manage team page
    /// and the search results are not places: Back closes them first.
    fn current_place(&self, cx: &App) -> Option<Place> {
        if cx.has_global::<LastViewWaits>() {
            return None;
        }
        let state = self.state.read(cx);
        if state.quick_view.is_some()
            || state.app_page.is_some()
            || state.new_chat
            || state.manage_team.is_some()
            || state.all_teams.is_some()
            || state.manage_channel.is_some()
            || state.search_page.is_some()
            || state.organization.is_some()
            || state.document.is_some()
        {
            return None;
        }
        let tab = self.sidebar.read(cx).tab();
        // Activity with nothing opened from it is passed over, as Teams does: Calendar, Activity,
        // Calendar, then Back returns to the chat before.
        if tab == SidebarTab::Activity
            && self
                .activity_entered_with
                .as_ref()
                .is_some_and(|entered| *entered == state.selection)
        {
            return None;
        }
        if covers_conversation(tab) {
            return Some(Place {
                tab,
                selection: None,
                thread_root_id: None,
            });
        }
        // A step cannot close an open conversation, so a tab without one is no place to go back to.
        let selection = state.selection.clone()?;
        let thread_root_id = self
            .conversation
            .read(cx)
            .open_thread_root()
            .filter(|_| matches!(selection, Selection::Channel(_)));
        Some(Place {
            tab,
            selection: Some(selection),
            thread_root_id,
        })
    }

    /// Remembers what was selected when Activity opened. A step back to Activity shows a place
    /// that had an item opened, so it counts as it is.
    pub(super) fn note_activity_entry(&mut self, cx: &App) {
        let on_activity = self.sidebar.read(cx).tab() == SidebarTab::Activity;
        self.activity_entered_with =
            (on_activity && !self.stepping).then(|| self.state.read(cx).selection.clone());
    }

    /// Once an Activity item opens another conversation, Activity counts as a place, also when a
    /// later item opens the conversation it was entered with.
    fn forget_activity_entry_once_another_opens(&mut self, cx: &App) {
        let on_activity = self.sidebar.read(cx).tab() == SidebarTab::Activity;
        let selection = &self.state.read(cx).selection;
        if on_activity
            && self
                .activity_entered_with
                .as_ref()
                .is_some_and(|entered| entered != selection)
        {
            self.activity_entered_with = None;
        }
    }

    /// Notes the place once the current changes have settled: opening a chat from the calendar
    /// changes the selection first and the tab right after, and only the end is a place.
    pub(super) fn note_place_soon(&mut self, cx: &mut Context<Self>) {
        if self.stepping || self.place_queued {
            return;
        }
        self.place_queued = true;
        let shell = cx.weak_entity();
        cx.defer(move |cx| {
            shell
                .update(cx, |this, cx| {
                    this.place_queued = false;
                    if this.stepping {
                        return;
                    }
                    this.forget_activity_entry_once_another_opens(cx);
                    if let Some(place) = this.current_place(cx) {
                        let could = this.nav_state(cx);
                        this.history.visit(place);
                        if this.nav_state(cx) != could {
                            cx.notify();
                        }
                    }
                })
                .ok();
        });
    }

    /// Back is on while there is a place behind, or a view on top of the place that Back closes.
    fn nav_state(&self, cx: &App) -> (bool, bool) {
        (
            self.history.can_go(Direction::Back) || self.transient_open(cx),
            self.history.can_go(Direction::Forward),
        )
    }

    fn place_exists(&self, place: &Place, cx: &App) -> bool {
        if !self.sidebar.read(cx).tab_available(place.tab, cx) {
            return false;
        }
        match &place.selection {
            Some(selection) => {
                let state = self.state.read(cx);
                // A conversation opened from a notification may be known only to the store.
                selection_for_or_store(&state.sidebar, &state.store, selection.conversation_id())
                    .as_ref()
                    == Some(selection)
            }
            None => true,
        }
    }

    /// A dialog, the image viewer, the switcher or the cloud file picker is open: Back and Forward
    /// wait until it closes, so files picked there still go to the chat it was opened in.
    fn overlay_open(&self, cx: &App) -> bool {
        self.state.read(cx).task_dialog.is_some()
            || self.switcher.is_some()
            || self.forward_dialog.is_some()
            || self.lightbox.is_some()
            || self.status_dialog.is_some()
            || self.calendar_event_peek.is_some()
            || self.shortcuts_dialog.is_some()
            || self.agent_dialog.is_some()
            || self.settings_dialog.is_some()
            || self.profile_card.is_some()
            || self.email_prompt.is_some()
            || self.shows_cloud_picker(cx)
    }

    /// Saved, drafts, mentions, a new chat, Manage team or the search results are open on top of the place.
    pub(super) fn transient_open(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        state.quick_view.is_some()
            || state.app_page.is_some()
            || state.new_chat
            || state.manage_team.is_some()
            || state.all_teams.is_some()
            || state.manage_channel.is_some()
            || state.search_page.is_some()
            || state.organization.is_some()
            || state.document.is_some()
    }

    /// No calendar, document or other page stands in place of the conversation.
    pub(super) fn conversation_shown(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        !covers_conversation(self.sidebar.read(cx).tab())
            && state.manage_team.is_none()
            && state.all_teams.is_none()
            && state.manage_channel.is_none()
            && state.search_page.is_none()
            && state.organization.is_none()
            && !state.contacts.open
            && state.document.is_none()
            && state.app_page.is_none()
    }

    /// The page of a team that was opened from the page with all of them.
    fn team_over_all_teams(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        state.manage_team.is_some()
            && state.all_teams.is_some()
            && state.document.is_none()
            && state.search_page.is_none()
    }

    /// It stays open below the other tabs, such as Activity.
    pub(super) fn quick_view_shown(&self, cx: &App) -> bool {
        self.state.read(cx).quick_view.is_some()
            && self.sidebar.read(cx).tab() == SidebarTab::Chats
            && self.conversation_shown(cx)
    }

    /// Closes what is open on top of the place.
    fn close_transient(&mut self, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            if state.document.is_some() {
                state.close_document(cx);
                return;
            }
            state.close_quick_view(cx);
            state.close_app_page(cx);
            state.close_new_chat(cx);
            state.close_manage_team(cx);
            state.close_all_teams(cx);
            state.close_manage_channel(cx);
            state.close_search_page(cx);
            state.close_organization(cx);
            state.close_contacts(cx);
        });
    }

    pub(super) fn go(&mut self, direction: Direction, window: &mut Window, cx: &mut Context<Self>) {
        if self.stepping || window.has_active_dialog(cx) || self.overlay_open(cx) {
            return;
        }
        if direction == Direction::Back && self.team_over_all_teams(cx) {
            self.state
                .update(cx, |state, cx| state.close_manage_team(cx));
            return;
        }
        if self.transient_open(cx) {
            // Back only closes the view on top and returns to the place it covered. Forward
            // leaves it open when there is nowhere to go.
            let place = match direction {
                Direction::Back => self.history.current().cloned(),
                Direction::Forward => {
                    let mut history = std::mem::take(&mut self.history);
                    let place = history.step(direction, |place| self.place_exists(place, cx));
                    self.history = history;
                    // The step may have dropped places that are gone: the arrows change too.
                    cx.notify();
                    let Some(place) = place else {
                        return;
                    };
                    Some(place)
                }
            };
            // Closing reopens a conversation below: that is no new visit.
            self.stepping = true;
            self.close_transient(cx);
            self.show_after_close(place, window, cx);
            return;
        }
        let mut history = std::mem::take(&mut self.history);
        let place = history.step(direction, |place| self.place_exists(place, cx));
        self.history = history;
        cx.notify();
        if let Some(place) = place {
            self.show_place(place, window, cx);
        }
    }

    fn place_label(&self, place: &Place, cx: &App) -> String {
        match &place.selection {
            Some(selection) => selection_title(&self.state.read(cx).sidebar, selection),
            None => place.tab.title(),
        }
    }

    pub(super) fn toggle_nav_menu(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(open) = self.nav_menu.take() {
            open.restore_focus(window, cx);
            cx.notify();
            if open.direction == direction {
                return;
            }
        }
        if self.stepping || window.has_active_dialog(cx) || self.overlay_open(cx) {
            return;
        }
        let covered = (direction == Direction::Back && self.transient_open(cx))
            .then(|| self.history.current_entry())
            .flatten();
        let places: Vec<(usize, Place, String)> = covered
            .into_iter()
            .chain(self.history.places(direction))
            .filter(|(_, place)| self.place_exists(place, cx))
            .take(MENU_PLACES)
            .map(|(index, place)| (index, place.clone(), self.place_label(place, cx)))
            .collect();
        if places.is_empty() {
            return;
        }
        let shell = cx.weak_entity();
        let focus_before = window.focused(cx);
        let menu = PopupMenu::build(window, cx, move |menu, _, _| {
            places
                .into_iter()
                .fold(menu, |menu, (index, place, label)| {
                    let shell = shell.clone();
                    menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        shell
                            .update(cx, |shell, cx| shell.go_to(index, &place, window, cx))
                            .ok();
                    }))
                })
        });
        menu.focus_handle(cx).focus(window, cx);
        let dismissed =
            cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
                if this
                    .nav_menu
                    .as_ref()
                    .is_some_and(|open| open.menu == *menu)
                    && let Some(open) = this.nav_menu.take()
                {
                    open.restore_focus(window, cx);
                    cx.notify();
                }
            });
        self.nav_menu = Some(NavMenu {
            direction,
            menu,
            focus_before,
            _dismissed: dismissed,
        });
        cx.notify();
    }

    /// Goes to a place picked from the list.
    fn go_to(&mut self, index: usize, place: &Place, window: &mut Window, cx: &mut Context<Self>) {
        if self.stepping || !self.history.jump(index, place) {
            return;
        }
        cx.notify();
        if self.transient_open(cx) {
            self.stepping = true;
            self.close_transient(cx);
            self.show_after_close(Some(place.clone()), window, cx);
        } else {
            self.show_place(place.clone(), window, cx);
        }
    }

    /// Shows the place once the view on top has closed: Back returns to the place it covered (Saved
    /// opens in Chats), Forward to the next one. The close's own reactions are deferred, some twice
    /// (the selection event, then the tab change), so the place is shown two turns later, after
    /// them, and nothing is recorded until then. A place that is gone by then leaves the history at
    /// what is shown.
    fn show_after_close(
        &mut self,
        place: Option<Place>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.defer_in(window, move |_, window, cx| {
            cx.defer_in(window, move |this, window, cx| {
                this.stepping = false;
                match place.filter(|place| this.place_exists(place, cx)) {
                    Some(place) => this.show_place(place, window, cx),
                    None => {
                        if let Some(shown) = this.current_place(cx) {
                            this.history.settle(shown);
                        }
                    }
                }
                cx.notify();
            });
        });
    }

    /// Opens the place's tab, conversation and channel thread without recording a visit.
    fn show_place(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        self.stepping = true;
        self.sidebar.update(cx, |sidebar, cx| {
            if sidebar.tab() != place.tab {
                sidebar.open_tab(place.tab, cx);
            }
        });
        // Selecting again would also cancel a meeting prejoin, so only a change selects.
        if let Some(selection) = place.selection.clone()
            && self.state.read(cx).selection.as_ref() != Some(&selection)
        {
            self.state
                .update(cx, |state, cx| state.select(selection, cx));
        }
        // The conversation opens the channel when the selection event reaches it.
        cx.defer_in(window, move |this, window, cx| {
            if let Some(Selection::Channel(channel_id)) = &place.selection {
                this.conversation.update(cx, |conversation, cx| {
                    conversation.show_thread(
                        channel_id,
                        place.thread_root_id.as_deref(),
                        window,
                        cx,
                    )
                });
            }
            this.stepping = false;
            if let Some(shown) = this.current_place(cx) {
                this.history.settle(shown);
            }
            cx.notify();
        });
    }

    pub(super) fn title_nav(&self, cx: &Context<Self>) -> TitleNav {
        let shell = cx.weak_entity();
        let menu_shell = shell.clone();
        let (can_go_back, can_go_forward) = self.nav_state(cx);
        TitleNav {
            can_go_back,
            can_go_forward,
            on_step: Rc::new(move |direction, window, cx| {
                shell
                    .update(cx, |shell, cx| shell.go(direction, window, cx))
                    .ok();
            }),
            on_menu: Rc::new(move |direction, window, cx| {
                menu_shell
                    .update(cx, |shell, cx| shell.toggle_nav_menu(direction, window, cx))
                    .ok();
            }),
            menu: self
                .nav_menu
                .as_ref()
                .map(|open| (open.direction, open.menu.clone())),
        }
    }
}

/// The mouse side buttons, wherever the pointer is: elements that occlude the shell (title bar
/// controls, banners, pills) would otherwise swallow them. They step on release, except on macOS:
/// mice such as the Logitech MX Master send them as swipes, which arrive as a press only.
pub(super) fn side_button_probe(shell: WeakEntity<AppShell>) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            if cfg!(target_os = "macos") {
                let shell = shell.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    side_button_step(&shell, event.button, phase, window, cx);
                });
            } else {
                let shell = shell.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    side_button_step(&shell, event.button, phase, window, cx);
                });
            }
        },
    )
}

fn side_button_step(
    shell: &WeakEntity<AppShell>,
    button: MouseButton,
    phase: DispatchPhase,
    window: &mut Window,
    cx: &mut App,
) {
    let direction = match button {
        MouseButton::Navigate(NavigationDirection::Back) => Direction::Back,
        MouseButton::Navigate(NavigationDirection::Forward) => Direction::Forward,
        _ => return,
    };
    if phase == DispatchPhase::Bubble {
        shell
            .update(cx, |shell, cx| shell.go(direction, window, cx))
            .ok();
    }
}
