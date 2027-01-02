use crate::{ActiveTheme, Disableable, StyledExt, h_flex};
use gpui::{
    AccessibleAction, AnyElement, App, ClickEvent, ElementId, InteractiveElement, IntoElement,
    MouseButton, ParentElement, RenderOnce, Role, SharedString, StatefulInteractiveElement as _,
    StyleRefinement, Styled, Window, prelude::FluentBuilder as _,
};
use gpui_base::TestSupportExt as _;
use smallvec::SmallVec;
use std::rc::Rc;

/// Asked to open (`Some(true)`), to close (`Some(false)`) or to turn over (`None`).
type FoldRequest = Rc<dyn Fn(&Option<bool>, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub(crate) struct MenuItemElement {
    id: ElementId,
    aria_label: Option<SharedString>,
    debug_selector: Option<Box<dyn FnOnce() -> String>>,
    style: StyleRefinement,
    disabled: bool,
    inactive: bool,
    toggled: Option<bool>,
    selected: bool,
    silent: bool,
    on_click: Option<Rc<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_hover: Option<Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>>,
    submenu: Option<(bool, FoldRequest)>,
    has_slider: bool,
    children: SmallVec<[AnyElement; 2]>,
}

impl MenuItemElement {
    /// Create a new MenuItem with the given ID.
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        let id: ElementId = id.into();
        Self {
            id: id.clone(),
            aria_label: None,
            debug_selector: None,
            style: StyleRefinement::default(),
            disabled: false,
            inactive: false,
            toggled: None,
            selected: false,
            silent: false,
            on_click: None,
            on_hover: None,
            submenu: None,
            has_slider: false,
            children: SmallVec::new(),
        }
    }

    /// Set ListItem as the selected item style.
    pub(crate) fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Set the accessible label for the menu item.
    pub(crate) fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    pub(crate) fn debug_selector(mut self, selector: impl FnOnce() -> String + 'static) -> Self {
        self.debug_selector = Some(Box::new(selector));
        self
    }

    /// Set the disabled state of the MenuItem.
    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Show the MenuItem as inactive: no hover highlight and a default
    /// cursor. Unlike `disabled`, it keeps its click handler and colors; the
    /// owner decides what a click does and dims the content (the popup menu
    /// dims the icon and the label together).
    pub(crate) fn inactive(mut self, inactive: bool) -> Self {
        self.inactive = inactive;
        self
    }

    /// Make the MenuItem a switch row with this on/off state: its node is
    /// a `menuitemcheckbox` and carries the state. `None` keeps a plain
    /// `menuitem`.
    pub(crate) fn toggled(mut self, toggled: Option<bool>) -> Self {
        self.toggled = toggled;
        self
    }

    /// Say whether the submenu of the MenuItem is open for a screen reader, and answer when it asks
    /// to open or close it. The mouse opens it by pointing at the row.
    pub(crate) fn on_fold_request(
        mut self,
        open: bool,
        handler: impl Fn(&Option<bool>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.submenu = Some((open, Rc::new(handler)));
        self
    }

    /// A screen reader presses the middle of a row, which would move the slider there. This runs
    /// the click handler instead.
    pub(crate) fn has_slider(mut self, has_slider: bool) -> Self {
        self.has_slider = has_slider;
        self
    }

    /// Leave the MenuItem out of what a screen reader reads.
    pub(crate) fn silent(mut self) -> Self {
        self.silent = true;
        self
    }

    /// Set a handler for when the MenuItem is clicked.
    pub(crate) fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    /// Set a handler for when the mouse enters the MenuItem.
    #[allow(unused)]
    pub fn on_hover(mut self, handler: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_hover = Some(Box::new(handler));
        self
    }
}

impl Disableable for MenuItemElement {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Styled for MenuItemElement {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for MenuItemElement {
    fn extend(&mut self, elements: impl IntoIterator<Item = gpui::AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for MenuItemElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let highlight = crate::elevation::flyout(window, cx).hover;
        h_flex()
            .id(self.id)
            .test_support()
            .when(!self.silent, |this| {
                this.role(if self.toggled.is_some() {
                    Role::MenuItemCheckBox
                } else {
                    Role::MenuItem
                })
            })
            .when_some(self.toggled, |this, toggled| {
                this.aria_toggled(if toggled {
                    gpui::accesskit::Toggled::True
                } else {
                    gpui::accesskit::Toggled::False
                })
            })
            .when_some(self.aria_label, |this, label| this.aria_label(label))
            .when_some(self.debug_selector, |this, selector| {
                this.debug_selector(selector)
            })
            .aria_selected(self.selected)
            .aria_disabled(self.disabled || self.inactive)
            // The menu keeps the focus while the arrow keys move over its rows.
            .when(self.selected, |this| this.aria_active_descendant())
            .when_some(
                self.submenu.filter(|_| !self.disabled),
                |this, (open, request)| {
                    [
                        (AccessibleAction::Click, None),
                        (AccessibleAction::Expand, Some(true)),
                        (AccessibleAction::Collapse, Some(false)),
                    ]
                    .into_iter()
                    .fold(this.aria_expanded(open), |this, (action, opens)| {
                        let request = request.clone();
                        this.on_a11y_action(action, move |_, window, cx| {
                            request(&opens, window, cx)
                        })
                    })
                },
            )
            .gap_x_1()
            .py_1()
            .px_2()
            .text_base()
            .text_color(cx.theme().foreground)
            .relative()
            .items_center()
            .justify_between()
            .refine_style(&self.style)
            .when_some(self.on_hover, |this, on_hover| {
                this.on_hover(move |hovered, window, cx| (on_hover)(hovered, window, cx))
            })
            .when(!self.disabled, |this| {
                // Not `group_hover` on the item's own group: GPUI styles an
                // element before registering its group, and that fallback keeps
                // the pointer's item lit after a key moves the highlight away.
                this.when(!self.inactive, |this| {
                    this.hover(|this| {
                        this.bg(highlight)
                            .text_color(cx.theme().sidebar_accent_foreground)
                    })
                })
                .when(self.inactive, |this| this.cursor_default())
                .when(self.selected, |this| {
                    this.bg(highlight)
                        .text_color(cx.theme().sidebar_accent_foreground)
                })
                .when_some(self.on_click, |this, on_click| {
                    let pressed = on_click.clone();
                    this.on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .when(self.has_slider, |this| {
                        this.on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            pressed(&ClickEvent::default(), window, cx)
                        })
                    })
                    .on_click(move |event, window, cx| on_click(event, window, cx))
                })
            })
            .when(self.disabled, |this| {
                this.text_color(cx.theme().muted_foreground)
            })
            .children(self.children)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn aria_label_sets_accessible_name(_cx: &mut gpui::TestAppContext) {
        let item = MenuItemElement::new("open").aria_label("Open");

        assert_eq!(item.aria_label, Some("Open".into()));
    }
}
