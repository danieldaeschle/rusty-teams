use app_ui_kit::layout::ISLAND_GAP;
use calling::AcceptMode;
use gpui_kit::component::{TitleBar, elevation, h_flex, input::InputState, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::actions::ToggleCallMute;
use super::call_board::BoardView;
use super::call_end_view::render_call_end;
use super::call_people::PeopleSearch;
use super::call_pop_out::on_share_view_keys;
use super::call_stage::{StageMode, render_stage_overlay, share_stage_size_changed};
use super::call_view::{CallParts, render_call_view};
use super::conversation::{CallChat, ConversationView, hosted_conversation};
use super::covers::Covers;
use super::image_viewer_host::ImageViewerHost;
use super::prejoin_view::PrejoinView;
use super::shortcuts::{
    AcceptAudioCall, AcceptCall, DeclineCall, GoToShareBar, HangUpCall, JoinMeetingFromToast,
    OpenLobbyList, PushToTalk, ToggleBackgroundBlur, ToggleCallCamera, ToggleCallFullscreen,
    ToggleCallHand, ToggleCallShare, ToggleCallSpeaker, ToggleLiveCaptions, ends_push_to_talk,
    push_to_talk_modifier_held,
};
use super::title_bar::{TITLE_BAR_HEIGHT, app_icon_image};
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;
use crate::window_corners::WindowCorners as _;

pub const CALL_WINDOW_TAG: &str = "call-window";
pub const CALL_WINDOW_SIZE: (f32, f32) = (1180., 760.);
pub const CALL_WINDOW_MIN_SIZE: (f32, f32) = (560., 420.);
const KEY_CONTEXT: &str = "CallWindow";
const APP_ICON_SIZE: f32 = 18.;

pub fn call_window_title(state: &AppState) -> String {
    state
        .call_title()
        .or_else(|| {
            state
                .prejoin
                .as_ref()
                .map(|pending| pending.join.title.clone())
        })
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| tr("common.call"))
}

/// The meeting window: like Teams, a call or meeting runs in its own window and the main window stays free for chats.
pub struct CallWindowView {
    app: Entity<AppState>,
    focus: FocusHandle,
    call_chat: Option<(CallChat, Entity<ConversationView>)>,
    image_viewer: Entity<ImageViewerHost>,
    prejoin: Option<Entity<PrejoinView>>,
    board: Option<Entity<BoardView>>,
    people_search: Option<(Entity<InputState>, Subscription)>,
    fullscreen: bool,
    was_fullscreen: bool,
    last_stage_mode: Option<StageMode>,
    last_stage_size: Option<(f32, f32)>,
    last_maximized: Option<bool>,
    last_window_title: Option<String>,
    _app_subscription: Subscription,
    _media_subscription: Option<Subscription>,
    _activation_subscription: Subscription,
    _tab_subscription: Subscription,
    covers: Covers,
    last_focused: Option<FocusHandle>,
    /// A key moved the keyboard to a control, and it is still there.
    went_to_control: bool,
}

impl CallWindowView {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let app_subscription = cx.observe(&app, |_, _, cx| cx.notify());
        let media_subscription = app
            .read(cx)
            .call_media
            .clone()
            .map(|media| cx.observe(&media, |_, _, cx| cx.notify()));
        let activation_subscription = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.app
                    .update(cx, |state, cx| state.release_push_to_talk(cx));
            }
        });
        let closing_app = app.clone();
        let closing_view = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            let Ok(pending_id) = closing_view.read_with(cx, Self::pending_id) else {
                return true;
            };
            leave_or_dismiss(&closing_app, pending_id, cx)
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        // A focused call button can vanish; the call shortcuts then still need the window.
        cx.on_focus_lost(window, |this, window, cx| window.focus(&this.focus, cx))
            .detach();
        let tab_subscription = show_toolbar_on_tab(&app, window, cx);
        let viewer_app = app.clone();
        let viewer_focus = Some(focus.clone());
        let covers = Covers::new(focus.clone(), cx);
        for cover in covers.all() {
            // The next draw gives the keyboard back to the cover, if it is still there.
            cx.on_focus_out(cover, window, |_, _, window, cx| {
                cx.defer_in(window, |_, _, cx| cx.notify());
            })
            .detach();
        }
        let image_viewer =
            cx.new(|cx| ImageViewerHost::new(viewer_app, viewer_focus, true, window, cx));
        CallWindowView {
            app,
            focus,
            call_chat: None,
            image_viewer,
            prejoin: None,
            board: None,
            people_search: None,
            fullscreen: false,
            was_fullscreen: false,
            last_stage_mode: None,
            last_stage_size: None,
            last_maximized: None,
            last_window_title: None,
            _app_subscription: app_subscription,
            _media_subscription: media_subscription,
            _activation_subscription: activation_subscription,
            _tab_subscription: tab_subscription,
            covers,
            last_focused: None,
            went_to_control: false,
        }
    }

    /// The toolbar of a full screen hides by itself, but not while the keyboard is on a control. A
    /// clicked control has the keyboard too, so it has to get there by a key.
    fn sync_toolbar_keyboard(&mut self, window: &Window, cx: &mut Context<Self>) {
        let focused = window.focused(cx);
        let moved = self.last_focused != focused;
        let on_control = focused
            .as_ref()
            .is_some_and(|focused| *focused != self.focus);
        self.went_to_control =
            on_control && (moved || self.went_to_control) && window.last_input_was_keyboard();
        self.last_focused = focused;
        let has_keyboard = self.went_to_control && window.is_window_active();
        self.app.update(cx, |state, cx| {
            state.set_call_chrome_has_keyboard(has_keyboard, cx)
        });
    }

    fn sync_covers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let viewer_is_open = self.image_viewer.read(cx).is_open();
        let app = self.app.clone();
        app.update(cx, |state, cx| {
            self.covers.sync(state, viewer_is_open, window, cx)
        });
    }

    fn sync_call_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match (CallChat::from_state(self.app.read(cx)), &mut self.call_chat) {
            (Some(wanted), Some((open, view)))
                if *open == wanted || wanted.matches_view(view.read(cx)) =>
            {
                *open = wanted;
            }
            (Some(wanted), _) => {
                let app = self.app.clone();
                let view = cx.new(|cx| ConversationView::for_call(app, &wanted, window, cx));
                self.call_chat = Some((wanted, view));
            }
            (None, _) => self.call_chat = None,
        }
    }

    fn pending_id(&self, cx: &App) -> Option<u64> {
        self.prejoin.as_ref().map(|view| view.read(cx).pending_id())
    }

    fn sync_prejoin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self
            .app
            .read(cx)
            .prejoin
            .clone()
            .filter(|pending| !pending.separate_window);
        match (wanted, self.pending_id(cx)) {
            (Some(pending), Some(id)) if pending.id == id => {}
            (Some(pending), _) => {
                let app = self.app.clone();
                self.prejoin = Some(cx.new(|cx| PrejoinView::new(app, &pending, window, cx)));
            }
            (None, _) => self.prejoin = None,
        }
    }

    /// The board for the stage. It stays loaded while the stage shows something else.
    fn sync_board(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<BoardView>> {
        let Some(wanted) = self.app.read(cx).shared_board() else {
            self.board = None;
            return None;
        };
        let open = self.board.take();
        let open = open.filter(|board| board.read(cx).shows(&wanted));
        let board = match open {
            Some(board) => {
                board.update(cx, |board, cx| board.follow(cx));
                board
            }
            None => {
                let app = self.app.clone();
                cx.new(|cx| BoardView::new(app, wanted, window, cx))
            }
        };
        self.board = Some(board.clone());
        let on_stage = self.app.read(cx).call.as_ref().is_some_and(|call| {
            call.model.screen_sharer.is_none() && call.model.hold == calling::HoldState::Active
        });
        if !on_stage {
            board.read(cx).hide(window, cx);
        }
        (on_stage && !board.read(cx).failed()).then_some(board)
    }

    fn sync_people_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = (self.app.read(cx).call.as_ref()).is_some_and(|call| call.people_open);
        if !open {
            self.people_search = None;
        } else if self.people_search.is_none() {
            let input = cx
                .new(|cx| InputState::new(window, cx).placeholder(tr("calls.people.type_a_name")));
            let subscription = cx.observe(&input, |_, _, cx| cx.notify());
            self.people_search = Some((input, subscription));
        }
    }

    fn sync_fullscreen(&mut self, wanted: bool, window: &mut Window) {
        if wanted == self.fullscreen {
            return;
        }
        self.fullscreen = wanted;
        if wanted {
            self.was_fullscreen = window.is_fullscreen();
        }
        if wanted != window.is_fullscreen() && (wanted || !self.was_fullscreen) {
            window.toggle_fullscreen();
        }
    }

    fn refit_share_stage_for_layout(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (stage_mode, stage_size) = {
            let state = self.app.read(cx);
            let stage_mode = state
                .call
                .as_ref()
                .filter(|call| call.model.screen_sharer.is_some())
                .map(|call| {
                    if call.share_stage.popped {
                        StageMode::PopOut
                    } else if state.stage_fullscreen() {
                        StageMode::Fullscreen
                    } else {
                        StageMode::Docked
                    }
                });
            let stage_size = state
                .call
                .as_ref()
                .filter(|call| call.model.screen_sharer.is_some() && !call.share_stage.popped)
                .map(|call| call.share_stage.size())
                .filter(|(width, height)| *width > 1. && *height > 1.);
            (stage_mode, stage_size)
        };
        let maximized = window.is_maximized();
        let mode_changed = self.last_stage_mode != stage_mode;
        let size_changed = share_stage_size_changed(self.last_stage_size, stage_size);
        let maximized_changed = self.last_maximized.is_none_or(|last| last != maximized);
        let owns_visible_stage =
            matches!(stage_mode, Some(StageMode::Docked | StageMode::Fullscreen));
        self.last_stage_mode = stage_mode;
        self.last_stage_size = stage_size;
        self.last_maximized = Some(maximized);
        if owns_visible_stage && (mode_changed || size_changed || maximized_changed) {
            self.app.update(cx, |state, cx| state.fit_share_stage(cx));
        }
    }
}

/// A second meeting's preview must leave the live call and its controls visible.
pub struct MeetingPreviewWindow {
    app: Entity<AppState>,
    preview: Entity<PrejoinView>,
    title: String,
}

impl MeetingPreviewWindow {
    pub fn new(
        app: Entity<AppState>,
        pending: &crate::call::PendingJoin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let id = pending.id;
        let closing = app.clone();
        window.on_window_should_close(cx, move |_, cx| leave_or_dismiss(&closing, Some(id), cx));
        let preview = cx.new(|cx| PrejoinView::new(app.clone(), pending, window, cx));
        Self {
            app,
            preview,
            title: pending.join.title.clone(),
        }
    }
}

impl Render for MeetingPreviewWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let id = self.preview.read(cx).pending_id();
        v_flex()
            .size_full()
            .bg(theme::background())
            .window_corners(window, cx)
            .text_color(theme::text())
            .text_size(theme::text_body())
            .child(title_bar(
                self.app.clone(),
                Some(id),
                self.title.clone(),
                cx,
            ))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(px(ISLAND_GAP))
                    .pb(px(ISLAND_GAP))
                    .child(self.preview.clone()),
            )
    }
}

fn title_bar(
    app: Entity<AppState>,
    pending_id: Option<u64>,
    title: String,
    cx: &App,
) -> impl IntoElement {
    let app_icon = crate::active_appearance::current(cx).app_icon;
    TitleBar::new()
        .h(px(TITLE_BAR_HEIGHT))
        .border_b_0()
        .bg(theme::background())
        .on_close_window(move |_, window, cx| {
            if leave_or_dismiss(&app, pending_id, cx) {
                window.remove_window();
            }
        })
        .child(
            h_flex()
                .debug_selector(|| "call-window/title-bar".into())
                .flex_1()
                .min_w_0()
                .h_full()
                .gap(px(12.))
                .items_center()
                .child(
                    img(app_icon_image(app_icon))
                        .size(px(APP_ICON_SIZE))
                        .flex_none(),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_label())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(title),
                ),
        )
}

pub(super) fn call_action<A: Action>(
    app: &Entity<AppState>,
    action: fn(&mut AppState, &mut Context<AppState>),
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let app = app.clone();
    move |_, _, cx| app.update(cx, |state, cx| action(state, cx))
}

/// On a Mac these keys do something else, but not while a call comes in or right after it.
fn accept_action<A: Action>(
    app: &Entity<AppState>,
    mode: AcceptMode,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let app = app.clone();
    move |_, _, cx| {
        if app.read(cx).call_coming() {
            app.update(cx, |state, cx| state.accept_ringing_call(mode, cx));
        } else {
            cx.propagate();
        }
    }
}

fn leave_or_dismiss(app: &Entity<AppState>, pending_id: Option<u64>, cx: &mut App) -> bool {
    app.update(cx, |state, cx| {
        if let Some(id) = pending_id {
            return state.cancel_prejoin(id, cx);
        }
        if state
            .prejoin
            .as_ref()
            .is_some_and(|pending| !pending.separate_window)
        {
            return false;
        }
        if state.call.is_some() {
            state.leave_call(cx);
            // Keep the stage for the remaining held call's Resume screen.
            return state.held_call.is_none();
        }
        state.dismiss_call_end(cx);
        true
    })
}

/// The Tab key shows the toolbar that a full screen has hidden, to get to its tools.
fn show_toolbar_on_tab(app: &Entity<AppState>, window: &Window, cx: &mut App) -> Subscription {
    let app = app.clone();
    let this_window = window.window_handle();
    cx.intercept_keystrokes(move |event, window, cx| {
        if event.keystroke.key == "tab" && window.window_handle() == this_window {
            app.update(cx, |state, cx| state.touch_call_chrome(cx));
        }
    })
}

impl Focusable for CallWindowView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for CallWindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refit_share_stage_for_layout(window, cx);
        self.sync_covers(window, cx);
        self.sync_toolbar_keyboard(window, cx);
        self.sync_call_chat(window, cx);
        self.sync_prejoin(window, cx);
        self.sync_people_search(window, cx);
        let board = self.sync_board(window, cx);
        let state = self.app.read(cx);
        let fullscreen = state.call_fullscreen();
        let open_dialogs = [
            state.transfer_picker.is_some(),
            state
                .call
                .as_ref()
                .is_some_and(|call| call.options_dialog.is_some()),
            state.call.as_ref().is_some_and(super::share_panel::is_open),
            state
                .call
                .as_ref()
                .is_some_and(super::share_camera::is_open),
            state
                .call
                .as_ref()
                .is_some_and(|call| call.model.consent_required || call.alone_minutes.is_some()),
        ]
        .into_iter()
        .filter(|open| *open)
        .count();
        let title = call_window_title(state);
        if self.last_window_title.as_deref() != Some(title.as_str()) {
            window.set_window_title(&title);
            self.last_window_title = Some(title.clone());
        }
        let window_width = f32::from(window.viewport_size().width);
        // The row is inset by ISLAND_GAP on both sides except in fullscreen.
        let call_width = if fullscreen {
            window_width
        } else {
            window_width - 2. * ISLAND_GAP
        };
        let chat_panel = self
            .call_chat
            .as_ref()
            .map(|(_, view)| hosted_conversation(view.clone(), cx).into_any_element());
        let people_search = self.people_search.as_ref().map(|(input, _)| PeopleSearch {
            input: input.clone(),
            query: input.read(cx).value().to_string(),
        });
        let stage = render_call_view(
            &self.app,
            state,
            fullscreen,
            call_width,
            CallParts {
                chat: chat_panel,
                people_search: people_search.as_ref(),
                board: board.map(|board| board.into_any_element()),
                covers: &self.covers,
            },
        )
        .or_else(|| render_call_end(&self.app, state))
        .or_else(|| {
            self.prejoin
                .clone()
                .map(|prejoin| prejoin.into_any_element())
        });
        let stage_overlay = render_stage_overlay(
            &self.app,
            state,
            &self.covers,
            gpui_kit::component::window_corner_radii(window, cx),
        );
        elevation::set_app_modal_layers(window, open_dialogs, cx);
        self.sync_fullscreen(fullscreen, window);
        let title_bar =
            (!fullscreen).then(|| title_bar(self.app.clone(), self.pending_id(cx), title, cx));
        let release_app = self.app.clone();
        let modifier_app = self.app.clone();
        let escape_app = self.app.clone();
        let root = v_flex()
            .id(CALL_WINDOW_TAG)
            .debug_selector(|| CALL_WINDOW_TAG.into())
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .bg(theme::background())
            .window_corners(window, cx)
            .text_color(theme::text())
            .text_size(theme::text_body());
        on_share_view_keys(root, &self.app)
            .on_action(call_action::<ToggleCallMute>(
                &self.app,
                AppState::toggle_call_mute,
            ))
            .on_action(call_action::<PushToTalk>(
                &self.app,
                AppState::press_push_to_talk,
            ))
            .on_action(call_action::<HangUpCall>(&self.app, AppState::leave_call))
            .on_action(call_action::<ToggleCallCamera>(
                &self.app,
                AppState::toggle_call_camera,
            ))
            .on_action(call_action::<ToggleCallShare>(
                &self.app,
                AppState::toggle_call_share,
            ))
            .on_action(call_action::<GoToShareBar>(
                &self.app,
                AppState::go_to_share_bar,
            ))
            .on_action(call_action::<ToggleCallHand>(
                &self.app,
                AppState::toggle_call_hand,
            ))
            .on_action(call_action::<ToggleCallSpeaker>(
                &self.app,
                AppState::toggle_call_speaker,
            ))
            .on_action(call_action::<OpenLobbyList>(
                &self.app,
                AppState::open_call_lobby_list,
            ))
            .on_action(call_action::<ToggleBackgroundBlur>(
                &self.app,
                AppState::toggle_call_background_blur,
            ))
            .on_action(call_action::<ToggleLiveCaptions>(
                &self.app,
                AppState::toggle_call_captions,
            ))
            .on_action(accept_action::<AcceptCall>(&self.app, AcceptMode::Video))
            .on_action(accept_action::<AcceptAudioCall>(
                &self.app,
                AcceptMode::Audio,
            ))
            .on_action(call_action::<DeclineCall>(
                &self.app,
                AppState::decline_ringing_call,
            ))
            .on_action(call_action::<JoinMeetingFromToast>(
                &self.app,
                AppState::join_latest_meeting_toast,
            ))
            .on_action(call_action::<ToggleCallFullscreen>(
                &self.app,
                AppState::toggle_call_fullscreen,
            ))
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    escape_app.update(cx, |state, cx| state.escape_call_fullscreen(cx));
                }
            })
            .on_key_up(move |event: &KeyUpEvent, _, cx| {
                if ends_push_to_talk(&event.keystroke.key) {
                    release_app.update(cx, |state, cx| state.release_push_to_talk(cx));
                }
            })
            .on_modifiers_changed(move |event: &ModifiersChangedEvent, _, cx| {
                if !push_to_talk_modifier_held(&event.modifiers) {
                    modifier_app.update(cx, |state, cx| state.release_push_to_talk(cx));
                }
            })
            .children(title_bar)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(!fullscreen, |row| row.px(px(ISLAND_GAP)).pb(px(ISLAND_GAP)))
                    .children(stage),
            )
            .children(stage_overlay)
            .child(self.image_viewer.clone())
    }
}

#[cfg(test)]
mod key_tests {
    use gpui_kit::{Action, AppContext as _, TestAppContext, VisualTestContext, WindowOptions};

    use super::{
        AcceptAudioCall, AcceptCall, AppState, CallWindowView, DeclineCall, ToggleBackgroundBlur,
        ToggleLiveCaptions,
    };

    #[gpui_kit::test]
    fn the_keys_for_calls_work_in_the_call_window(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The test call answers from its own network thread.
        cx.executor().allow_parking();
        let app = cx.new(|_| {
            AppState::new(
                std::sync::Arc::new(store::Store::open_in_memory().unwrap()),
                crate::app_state::Mode {
                    demo: true,
                    ..Default::default()
                },
            )
        });
        let shown = app.clone();
        let (window, _) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| CallWindowView::new(shown, window, cx))
            })
            .unwrap()
        });
        let visual = &mut VisualTestContext::from_window(window, cx);
        let (handle, mut control) = calling::call_channel();
        app.update(visual, |state, cx| {
            state.start_test_call(cx);
            let call = state.call.as_mut().unwrap();
            call.commands = handle.commands.clone();
            call.model.kind = crate::call::CallKind::Meeting;
            call.model.state = calling::CallState::Connected {
                since: std::time::Instant::now(),
            };
        });
        let press = |visual: &mut VisualTestContext, action: Box<dyn Action>| {
            visual.run_until_parked();
            visual.update(|window, cx| window.dispatch_action(action, cx));
            visual.run_until_parked();
        };
        let ringing =
            |visual: &VisualTestContext| app.read_with(visual, |state, _| state.rings.is_ringing());

        press(visual, Box::new(ToggleLiveCaptions));
        let sent: Vec<_> = std::iter::from_fn(|| control.try_recv_command()).collect();
        assert!(
            sent.contains(&calling::CallCommand::SetCaptions(true)),
            "{sent:?}"
        );
        let blurred = app.read_with(visual, |state, _| state.call_background.is_blur());
        press(visual, Box::new(ToggleBackgroundBlur));
        assert_ne!(
            app.read_with(visual, |state, _| state.call_background.is_blur()),
            blurred
        );

        app.update(visual, |state, cx| state.demo_incoming_ring(cx));
        press(visual, Box::new(DeclineCall));
        assert!(!ringing(visual));

        // The running call goes on hold for the new one.
        app.update(visual, |state, cx| state.demo_incoming_ring(cx));
        press(visual, Box::new(AcceptAudioCall));
        let sent: Vec<_> = std::iter::from_fn(|| control.try_recv_command()).collect();
        assert!(
            sent.contains(&calling::CallCommand::HoldForSwitch),
            "{sent:?}"
        );

        app.update(visual, |state, cx| state.decline_ringing_call(cx));
        for action in [
            Box::new(AcceptCall) as Box<dyn Action>,
            Box::new(AcceptAudioCall),
        ] {
            app.update(visual, |state, cx| {
                state.call = None;
                state.demo_incoming_ring(cx);
            });
            press(visual, action);
            assert!(!ringing(visual));
            assert!(app.read_with(visual, |state, _| state.call.is_some()));
        }
    }
}
