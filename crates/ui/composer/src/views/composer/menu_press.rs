use super::*;
use gpui_kit::{DispatchPhase, MouseDownEvent, MouseUpEvent, canvas};

use super::format_menus::FormatPopup;
use super::table::TableLineMenu;
use crate::views::title_bar::TITLE_BAR_HEIGHT;

/// The menus of the composer that are open.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct OpenMenus {
    pub(super) adjust: bool,
    pub(super) attach: bool,
    pub(super) plus: bool,
    pub(super) code_language: Option<usize>,
    pub(super) code_options: Option<usize>,
    pub(super) format_popup: Option<FormatPopup>,
    pub(super) format_overflow: bool,
    pub(super) table_picker: bool,
    pub(super) table_menu: Option<TableLineMenu>,
}

impl Composer {
    pub(super) fn open_menus(&self) -> OpenMenus {
        OpenMenus {
            adjust: self.rewrite.adjust_menu,
            attach: self.attach_menu.open,
            plus: self.plus_menu,
            code_language: self.code_language_menu,
            code_options: self.code_options_menu,
            format_popup: self.format_popup,
            format_overflow: self.format_overflow,
            table_picker: self.table_picker.is_some(),
            table_menu: self.table_menu.as_ref().map(|menu| menu.kind),
        }
    }

    /// Notes which menus are open before a press closes them, so that a click on the button of an
    /// open menu does not open it again. Comes first in the composer to see the press first.
    pub(super) fn menu_press_probe(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let composer = cx.weak_entity();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let pressed = composer.clone();
                window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        pressed
                            .update(cx, |this, _| this.menus_at_press = this.open_menus())
                            .ok();
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        composer
                            .update(cx, |this, _| this.menus_at_press = OpenMenus::default())
                            .ok();
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }
}

/// Room that the highest of the menus beside the box needs.
const MENU_ROOM: f32 = 400.;
const MENU_GAP: f32 = 6.;

impl Composer {
    /// The menus of the buttons in the box, above it or, for a box at the top of the window, below.
    pub(super) fn render_menus(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let below = self.composer_bounds.get().is_some_and(|bounds| {
            let above = f32::from(bounds.top()) - TITLE_BAR_HEIGHT;
            let below = f32::from(window.viewport_size().height - bounds.bottom());
            above < MENU_ROOM && below > above
        });
        self.menus_below.set(below);
        let menus: Vec<AnyElement> = [
            self.render_schedule(cx),
            self.render_delivery_menu(cx),
            self.render_reply_limit_menu(cx),
            self.render_cross_post_menu(cx),
            self.render_plus_menu(cx),
            self.render_attach_menu(cx),
            self.render_app_picker(cx),
        ]
        .into_iter()
        .flatten()
        .collect();
        if menus.is_empty() {
            return None;
        }
        let layer = div().absolute().inset_0().children(menus);
        // The messages below the box are drawn after it.
        Some(match below {
            true => deferred(layer).into_any_element(),
            false => layer.into_any_element(),
        })
    }

    pub(super) fn beside_the_box<E: Styled>(&self, menu: E) -> E {
        let menu = menu.absolute().right_0();
        match self.menus_below.get() {
            true => menu.top(relative(1.)).mt(px(MENU_GAP)),
            false => menu.bottom(relative(1.)).mb(px(MENU_GAP)),
        }
    }
}
