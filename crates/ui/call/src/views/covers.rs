//! What covers the whole call, and has the keyboard until it goes.

use gpui_kit::base::GlobalState;
use gpui_kit::component::{FocusTrapElement as _, WindowExt as _};
use gpui_kit::*;

use super::{share_camera, share_panel};
use crate::app_state::AppState;

/// A cover has the keyboard while it is the topmost one: what lies below it isn't seen.
pub struct Covers {
    shared_content: Cover,
    question: Cover,
    meeting_options: Cover,
    share_camera: Cover,
    share_panel: Cover,
    window: FocusHandle,
    /// Where the keyboard goes when nothing covers the call any more.
    below: Option<FocusHandle>,
    was_covered: bool,
    /// Before the first draw the window knows no controls.
    was_drawn: bool,
}

struct Cover {
    focus: FocusHandle,
    /// The last control with the keyboard. It gets it back when another cover above this one goes.
    control: Option<FocusHandle>,
}

impl Cover {
    fn new(focus: FocusHandle) -> Self {
        Self {
            focus,
            control: None,
        }
    }

    fn remember_control(&mut self, window: &Window, cx: &App) {
        self.control = window.focused(cx);
    }

    /// A dialog can give the keyboard back to a control that went with its cover.
    fn has(&self, focused: &FocusHandle, window: &Window) -> bool {
        self.focus.contains(focused, window) || self.control.as_ref() == Some(focused)
    }

    fn take_keyboard(&self, window: &mut Window, cx: &mut App) {
        let control = self.control.as_ref();
        let drawn = control.filter(|control| self.focus.contains(control, window));
        window.focus(&drawn.unwrap_or(&self.focus).clone(), cx);
    }
}

impl Covers {
    pub(super) fn new(window: FocusHandle, cx: &App) -> Self {
        Self {
            // It can have no controls: the Tab key would go below it then.
            shared_content: Cover::new(cx.focus_handle().tab_stop(true)),
            question: Cover::new(cx.focus_handle()),
            meeting_options: Cover::new(cx.focus_handle()),
            share_camera: Cover::new(cx.focus_handle()),
            // The arrow keys go through what can be shared while it has the keyboard itself.
            share_panel: Cover::new(cx.focus_handle().tab_stop(true)),
            window,
            below: None,
            was_covered: false,
            was_drawn: false,
        }
    }

    fn covers(&self) -> [&Cover; 5] {
        [
            &self.shared_content,
            &self.question,
            &self.meeting_options,
            &self.share_camera,
            &self.share_panel,
        ]
    }

    pub(super) fn all(&self) -> [&FocusHandle; 5] {
        self.covers().map(|cover| &cover.focus)
    }

    /// For the page of the camera, which keeps the Tab key itself.
    pub(super) fn share_camera(&self) -> FocusHandle {
        self.share_camera.focus.clone()
    }

    /// For the panel, which keeps the Tab key itself.
    pub(super) fn share_panel(&self) -> FocusHandle {
        self.share_panel.focus.clone()
    }

    pub(super) fn shared_content(&self, layer: Stateful<Div>) -> AnyElement {
        let focus = &self.shared_content.focus;
        keeps_keyboard("call-stage-overlay-keyboard", focus, layer)
    }

    pub(super) fn question(&self, layer: Stateful<Div>) -> AnyElement {
        keeps_keyboard("call-question-keyboard", &self.question.focus, layer)
    }

    pub(super) fn meeting_options(&self, layer: Stateful<Div>) -> AnyElement {
        keeps_keyboard("options-keyboard", &self.meeting_options.focus, layer)
    }

    /// Runs at each draw: a dialog that closes can give the keyboard to what lies below a cover.
    /// A dialog, an open menu and the image viewer (`viewer_is_open`) lie above all covers.
    pub(super) fn sync(
        &mut self,
        state: &AppState,
        viewer_is_open: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let was_drawn = std::mem::replace(&mut self.was_drawn, true);
        if viewer_is_open || window.has_active_dialog(cx) {
            return;
        }
        let a_menu_is_open = was_drawn && self.a_menu_has_keyboard(window, cx);
        let focused_below = self.focused_below(window, cx);
        let Some(cover) = self.topmost(state) else {
            match focused_below {
                Some(_) => self.was_covered = false,
                None => self.give_keyboard_back(window, cx),
            }
            self.below = self.focused_below(window, cx);
            return;
        };
        if cover.focus.contains_focused(window, cx) {
            cover.remember_control(window, cx);
        } else if !a_menu_is_open {
            cover.take_keyboard(window, cx);
            self.below = focused_below.or(self.below.take());
        }
        self.was_covered = true;
    }

    fn topmost(&mut self, state: &AppState) -> Option<&mut Cover> {
        let call = state.call.as_ref()?;
        if state.stage_fullscreen() && !call.share_stage.popped {
            Some(&mut self.shared_content)
        } else if call.model.consent_required || call.alone_minutes.is_some() {
            Some(&mut self.question)
        } else if call.options_dialog.is_some() {
            Some(&mut self.meeting_options)
        } else if share_camera::is_open(call) {
            Some(&mut self.share_camera)
        } else {
            share_panel::is_open(call).then_some(&mut self.share_panel)
        }
    }

    /// Also when a dialog gives the keyboard to a cover that has gone since.
    fn give_keyboard_back(&mut self, window: &mut Window, cx: &mut App) {
        let focused = window.focused(cx);
        let is_in_cover = focused.is_some_and(|focused| focused != self.window);
        let was_covered = std::mem::take(&mut self.was_covered);
        if !was_covered && !is_in_cover {
            return;
        }
        let below = self.below.take();
        let drawn = below.filter(|below| self.window.contains(below, window));
        window.focus(&drawn.unwrap_or_else(|| self.window.clone()), cx);
    }

    /// What has the keyboard, if it is neither the window nor part of a cover.
    fn focused_below(&self, window: &Window, cx: &App) -> Option<FocusHandle> {
        let focused = window.focused(cx)?;
        let is_in_cover = self
            .covers()
            .iter()
            .any(|cover| cover.has(&focused, window));
        (focused != self.window && !is_in_cover).then_some(focused)
    }

    /// A menu has the keyboard before it is drawn for the first time.
    fn a_menu_has_keyboard(&self, window: &Window, cx: &App) -> bool {
        let is_drawn = self.window.contains_focused(window, cx);
        let contexts = window.context_stack();
        GlobalState::is_in_deferred_context(cx)
            && (!is_drawn || contexts.iter().any(|context| context.contains("Popover")))
    }
}

fn keeps_keyboard(id: &'static str, focus: &FocusHandle, layer: Stateful<Div>) -> AnyElement {
    layer.focus_trap(id, focus).into_any_element()
}
