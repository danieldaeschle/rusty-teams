use crate::TestSupportExt as _;
use std::rc::Rc;

use gpui::{
    AccessibleAction, AnyElement, App, Div, ElementId, FocusHandle, InteractiveElement,
    Interactivity, IntoElement, ParentElement, RenderOnce, Role, StatefulInteractiveElement,
    StyleRefinement, Styled, Window, div, prelude::FluentBuilder as _,
};

use crate::{
    StyledExt as _,
    actions::{Cancel, Confirm},
};

type OpenChange = Rc<dyn Fn(bool, &mut Window, &mut App)>;

/// Unstyled controlled date-picker root. Applications own its trigger, calendar,
/// positioning, and visual presentation; Base owns focus and open/dismiss keyboard behavior.
#[derive(IntoElement)]
pub struct DatePicker {
    base: crate::ObservedElement<gpui::Stateful<Div>>,
    open: bool,
    disabled: bool,
    focus_handle: FocusHandle,
    style: StyleRefinement,
    children: Vec<AnyElement>,
    on_open_change: Option<OpenChange>,
}

impl DatePicker {
    pub fn new(id: impl Into<ElementId>, focus_handle: &FocusHandle) -> Self {
        Self {
            base: div().id(id).test_support(),
            open: false,
            disabled: false,
            focus_handle: focus_handle.clone(),
            style: StyleRefinement::default(),
            children: vec![],
            on_open_change: None,
        }
    }
    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    pub fn on_open_change(
        mut self,
        handler: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_change = Some(Rc::new(handler));
        self
    }
}
impl Styled for DatePicker {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}
impl ParentElement for DatePicker {
    fn extend(&mut self, children: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(children);
    }
}
impl InteractiveElement for DatePicker {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.base.interactivity()
    }

    fn track_focus(mut self, handle: &gpui::FocusHandle) -> Self {
        self.base = self.base.track_focus(handle);
        self
    }
}
impl StatefulInteractiveElement for DatePicker {}
impl RenderOnce for DatePicker {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let open = self.open;
        let disabled = self.disabled;
        let handler = self.on_open_change;
        let focus_handle = self.focus_handle.clone();
        self.base
            .role(Role::ComboBox)
            .aria_expanded(open)
            .aria_disabled(disabled)
            .track_focus(&self.focus_handle.tab_stop(!disabled))
            .on_action({
                let handler = handler.clone();
                move |_: &Confirm, window, cx| {
                    // Enter opens the picker, and closes it again once the
                    // value shown in the popup is the one the user wants.
                    if disabled {
                        cx.propagate();
                    } else if let Some(handler) = &handler {
                        handler(!open, window, cx);
                    }
                }
            })
            .when_some(handler.clone().filter(|_| !disabled), |this, handler| {
                // Not with a click: an open calendar can cover the trigger.
                [
                    (AccessibleAction::Click, !open),
                    (AccessibleAction::Expand, true),
                    (AccessibleAction::Collapse, false),
                ]
                .into_iter()
                .fold(this, |this, (request, opened)| {
                    let (handler, focus_handle) = (handler.clone(), focus_handle.clone());
                    this.on_a11y_action(request, move |_, window, cx| {
                        if opened {
                            focus_handle.focus(window, cx);
                        }
                        handler(opened, window, cx);
                    })
                })
            })
            .on_action(move |_: &Cancel, window, cx| {
                if open {
                    if let Some(handler) = &handler {
                        handler(false, window, cx);
                    }
                } else {
                    cx.propagate();
                }
            })
            .refine_style(&self.style)
            .children(self.children)
    }
}
