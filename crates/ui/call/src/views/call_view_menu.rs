use app_ui_kit::spoken::joined;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    switch::Switch,
};
use gpui_kit::*;

use super::call_toolbar::{tool_face, tool_trigger};
use super::call_view::DISABLED_OPACITY;
use super::camera_menu::MENU_WIDTH;
use super::shortcuts::{keys_for_label, label_text};
use super::widgets::menu_hint_row;
use crate::app_state::AppState;
use crate::call::{CallLayout, CallModel};
use crate::i18n::tr;

pub const FULL_SCREEN_LABEL: &str = "Full screen";

fn layout_item(app: &Entity<AppState>, model: &CallModel, layout: CallLayout) -> PopupMenuItem {
    let unavailable = layout == CallLayout::Content && !model.has_content();
    let item = if unavailable {
        PopupMenuItem::element(move |_, _| {
            menu_hint_row(
                layout.label().to_owned(),
                tr("calls.view.only_while_sharing"),
            )
            .opacity(DISABLED_OPACITY)
        })
        .aria_label(joined([
            layout.label().to_owned(),
            tr("calls.view.only_while_sharing"),
        ]))
    } else {
        PopupMenuItem::new(layout.label())
    };
    let app = app.clone();
    item.checked(layout == model.effective_layout())
        .disabled(unavailable)
        .on_click(move |_, _, cx| app.update(cx, |state, cx| state.set_call_layout(layout, cx)))
}

/// A menu row with a switch that toggles in place.
///
/// The menu stays open, so the user can flip several switches and then pick
/// an item that closes it. The menu is built once when it opens, so the
/// switch reads `on` from the live state on every render. The label is
/// also the row's accessible name, and the row tells assistive technology
/// whether the switch is on.
pub(super) fn switch_item(
    id: &'static str,
    label: impl Into<SharedString>,
    app: &Entity<AppState>,
    on: impl Fn(&AppState) -> bool + 'static,
    toggle: impl Fn(&mut AppState, &mut Context<AppState>) + 'static,
) -> PopupMenuItem {
    let label = label.into();
    let name = label.clone();
    let on = std::rc::Rc::new(on);
    let render_on = on.clone();
    let render_app = app.clone();
    let toggled_app = app.clone();
    let app = app.clone();
    PopupMenuItem::element(move |_, cx| {
        h_flex()
            .id(SharedString::from(format!("{id}-row")))
            .debug_selector(move || format!("call-menu/{id}"))
            .w_full()
            .gap(px(16.))
            .items_center()
            .justify_between()
            .child(label.clone())
            .child(menu_switch(id, render_on(render_app.read(cx))))
    })
    .aria_label(name)
    .toggled_when(move |cx| on(toggled_app.read(cx)))
    .keep_open(true)
    .on_click(move |_, _, cx| app.update(cx, |state, cx| toggle(state, cx)))
}

/// The switch of a menu row. The row's click toggles it, so the switch
/// itself takes no focus: focus stays in the menu for the arrow keys, and
/// the switch shows no focus ring after a click on its track.
pub(super) fn menu_switch(id: &'static str, checked: bool) -> impl IntoElement {
    div()
        .capture_any_mouse_down(|_, window, _| window.prevent_default())
        .child(Switch::new(id).checked(checked).tab_stop(false))
}

fn call_view(state: &AppState) -> Option<&crate::call::ViewSettings> {
    state.call.as_ref().map(|call| &call.model.view)
}

pub(super) fn view_items(
    popup: PopupMenu,
    app: &Entity<AppState>,
    model: &CallModel,
    fullscreen: bool,
) -> PopupMenu {
    let full_screen_app = app.clone();
    let mut popup = popup
        .min_w(px(MENU_WIDTH))
        .item(PopupMenuItem::label(tr("calls.view.layout")));
    for layout in [
        CallLayout::Gallery,
        CallLayout::Speaker,
        CallLayout::Content,
    ] {
        popup = popup.item(layout_item(app, model, layout));
    }
    popup
        .separator()
        .item(switch_item(
            "call-view-gallery-on-top",
            tr("calls.view.gallery_on_top"),
            app,
            |state| call_view(state).is_some_and(|view| view.gallery_on_top),
            |state, cx| state.toggle_call_gallery_on_top(cx),
        ))
        .item(switch_item(
            "call-view-hide-no-video",
            tr("calls.view.hide_no_video"),
            app,
            |state| call_view(state).is_some_and(|view| view.hide_no_video),
            |state, cx| state.toggle_call_hide_no_video(cx),
        ))
        .item(switch_item(
            "call-view-hide-me",
            tr("calls.view.hide_me"),
            app,
            |state| call_view(state).is_some_and(|view| view.hide_me),
            |state, cx| {
                let hidden = call_view(state).is_some_and(|view| view.hide_me);
                state.set_call_hide_me(!hidden, cx)
            },
        ))
        .item(switch_item(
            "call-view-hide-timer",
            tr("calls.view.hide_timer"),
            app,
            |state| call_view(state).is_some_and(|view| view.hide_timer),
            |state, cx| state.toggle_call_hide_timer(cx),
        ))
        .item(switch_item(
            "call-view-chat-bubbles",
            tr("calls.view.chat_bubbles"),
            app,
            |state| call_view(state).is_some_and(|view| view.chat_bubbles),
            |state, cx| state.toggle_call_chat_bubbles(cx),
        ))
        .separator()
        .item(
            PopupMenuItem::element(move |_, _| {
                menu_hint_row(
                    label_text(FULL_SCREEN_LABEL),
                    keys_for_label(FULL_SCREEN_LABEL).unwrap_or_default(),
                )
            })
            .aria_label(label_text(FULL_SCREEN_LABEL))
            .checked(fullscreen)
            .on_click(move |_, _, cx| {
                full_screen_app.update(cx, |state, cx| state.toggle_call_fullscreen(cx))
            }),
        )
}

pub(super) fn view_button(app: &Entity<AppState>, fullscreen: bool) -> AnyElement {
    let app = app.clone();
    tool_trigger(
        "call-view",
        tr("calls.chrome.view"),
        tool_face(
            "call-view-face",
            IconName::LayoutGrid,
            tr("calls.chrome.view"),
            false,
        ),
    )
    .dropdown_menu_with_anchor(Anchor::TopRight, move |popup, _, cx| {
        let state = app.read(cx);
        let Some(call) = state.call.as_ref() else {
            return popup;
        };
        view_items(popup, &app, &call.model, fullscreen)
    })
    .into_any_element()
}
