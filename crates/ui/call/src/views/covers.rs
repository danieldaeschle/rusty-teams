//! What covers the whole call, and has the keyboard until it goes.

use gpui_kit::base::GlobalState;
use gpui_kit::component::{FocusTrapElement as _, WindowExt as _};
use gpui_kit::*;

use crate::app_state::AppState;

/// A cover has the keyboard while it is the topmost one: what lies below it isn't seen.
pub struct Covers {
    shared_content: FocusHandle,
    question: FocusHandle,
    meeting_options: FocusHandle,
    window: FocusHandle,
    /// Where the keyboard goes when nothing covers the call any more.
    below: Option<FocusHandle>,
    was_covered: bool,
    /// Before the first draw the window knows no controls.
    was_drawn: bool,
}

impl Covers {
    pub(super) fn new(window: FocusHandle, cx: &App) -> Self {
        Self {
            // It can have no controls: the Tab key would go below it then.
            shared_content: cx.focus_handle().tab_stop(true),
            question: cx.focus_handle(),
            meeting_options: cx.focus_handle(),
            window,
            below: None,
            was_covered: false,
            was_drawn: false,
        }
    }

    pub(super) fn all(&self) -> [&FocusHandle; 3] {
        [&self.shared_content, &self.question, &self.meeting_options]
    }

    pub(super) fn shared_content(&self, layer: Stateful<Div>) -> AnyElement {
        keeps_keyboard("call-stage-overlay-keyboard", &self.shared_content, layer)
    }

    pub(super) fn question(&self, layer: Stateful<Div>) -> AnyElement {
        keeps_keyboard("call-question-keyboard", &self.question, layer)
    }

    pub(super) fn meeting_options(&self, layer: Stateful<Div>) -> AnyElement {
        keeps_keyboard("options-keyboard", &self.meeting_options, layer)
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
        let Some(cover) = self.topmost(state).cloned() else {
            self.give_keyboard_back(window, cx);
            self.below = self.focused_below(window, cx);
            return;
        };
        self.was_covered = true;
        let is_hidden = viewer_is_open
            || window.has_active_dialog(cx)
            || (was_drawn && self.a_menu_has_keyboard(window, cx));
        if !is_hidden && !cover.contains_focused(window, cx) {
            self.below = self.focused_below(window, cx).or(self.below.take());
            window.focus(&cover, cx);
        }
    }

    fn topmost(&self, state: &AppState) -> Option<&FocusHandle> {
        let call = state.call.as_ref()?;
        if state.stage_fullscreen() && !call.share_stage.popped {
            Some(&self.shared_content)
        } else if call.model.consent_required || call.alone_minutes.is_some() {
            Some(&self.question)
        } else {
            call.options_dialog.as_ref().map(|_| &self.meeting_options)
        }
    }

    fn give_keyboard_back(&mut self, window: &mut Window, cx: &mut App) {
        let has_gone = std::mem::take(&mut self.was_covered);
        if !has_gone || self.focused_below(window, cx).is_some() {
            return;
        }
        let below = self.below.take();
        let drawn = below.filter(|below| self.window.contains(below, window));
        window.focus(&drawn.unwrap_or_else(|| self.window.clone()), cx);
    }

    /// What has the keyboard, if it is neither the window nor part of a cover.
    fn focused_below(&self, window: &Window, cx: &App) -> Option<FocusHandle> {
        window.focused(cx).filter(|focused| {
            let is_in = |cover: &FocusHandle| cover.contains(focused, window);
            *focused != self.window && !self.all().into_iter().any(is_in)
        })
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
