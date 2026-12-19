//! In a narrow window the rail folds away and a menu button at the left of the title bar opens it
//! over the islands, as Teams does when its window gets small.

use app_ui_kit::layout::{ISLAND_GAP, RAIL_WIDTH};
use gpui_kit::assets::IconName;
use gpui_kit::component::Selectable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::*;

use super::AppShell;
use crate::i18n::tr;
use crate::theme;
use crate::views::rail::{RailEvent, RailView};

pub const SHOW_APPS_TAG: &str = "shell/title-bar/show-apps";
pub const RAIL_FLYOUT_TAG: &str = "shell/rail-flyout";

impl AppShell {
    /// The title bar button that opens and closes the folded rail.
    pub(super) fn show_apps_button(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .debug_selector(|| SHOW_APPS_TAG.into())
            .flex_none()
            // Capture runs from back to front, so this sees the flyout before the press outside
            // the overlay closes it.
            .capture_any_mouse_down(cx.listener(|this, _, _, _| {
                this.rail_flyout_at_press = this.rail_flyout;
            }))
            .child(
                Button::new("title-show-apps")
                    .ghost()
                    .icon(IconName::Menu)
                    .selected(self.rail_flyout)
                    .tooltip(tr("shell.show_apps"))
                    .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                        let was_open = match event {
                            ClickEvent::Mouse(_) => this.rail_flyout_at_press,
                            _ => this.rail_flyout,
                        };
                        this.rail_flyout = !was_open;
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    /// The rail over the islands while the menu button has it open. A click on an app opens it
    /// and closes the flyout; a click anywhere else below the title bar only closes the flyout.
    /// The backdrop leaves the title bar free so the window can still be moved and closed, and a
    /// press there closes the flyout and still reaches what it is on, such as the search.
    pub(super) fn rail_flyout_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.rail_flyout {
            return None;
        }
        let panel = div()
            .debug_selector(|| RAIL_FLYOUT_TAG.into())
            .occlude()
            .absolute()
            .top_0()
            .left(px(ISLAND_GAP))
            .bottom(px(ISLAND_GAP))
            .w(px(RAIL_WIDTH))
            .pt(px(ISLAND_GAP))
            .rounded(px(8.))
            .bg(theme::surface())
            .shadow(theme::toast_shadow())
            // A press on the panel must not reach the backdrop, which closes on mouse down; the
            // app under the pointer handles the click first and the release closes the flyout.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.close_rail_flyout(cx)),
            )
            .child(self.rail.clone());
        Some(
            div()
                .id("rail-flyout-backdrop")
                .occlude()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .bottom_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.close_rail_flyout(cx)),
                )
                .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    if event.button == MouseButton::Left {
                        this.close_rail_flyout(cx);
                    }
                }))
                .child(panel)
                .into_any_element(),
        )
    }

    /// A pick in the account group's "more" menu closes the flyout, also when the window stays
    /// as it was: the menu lies over the flyout, so the release on the entry does not reach it.
    pub(super) fn close_rail_flyout_on_pick(
        rail: &Entity<RailView>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(rail, |this, _, event: &RailEvent, cx| match event {
            RailEvent::AccountPicked => this.close_rail_flyout(cx),
        })
    }

    /// The flyout is open.
    #[cfg(test)]
    pub(crate) fn rail_flyout_open(&self) -> bool {
        self.rail_flyout
    }

    /// The rail the window shows, docked or in the flyout.
    #[cfg(test)]
    pub(crate) fn rail(&self) -> &Entity<RailView> {
        &self.rail
    }

    /// Also called on Escape and whenever the app changes, so a keyboard switch closes it too.
    pub(crate) fn close_rail_flyout(&mut self, cx: &mut Context<Self>) {
        if self.rail_flyout {
            self.rail_flyout = false;
            cx.notify();
        }
    }
}
