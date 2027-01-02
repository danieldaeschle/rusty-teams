//! "More apps" in the app bar: the apps of the user that are not pinned, as in Teams.

use app_base::open_link::open_url;
use app_ui_kit::layout::{RAIL_ITEM_HEIGHT, RAIL_ITEM_WIDTH};
use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::scroll_edge::{EdgeTags, scroll_with_edges};
use app_ui_kit::spoken::{SpokenControl as _, read_heading, read_text};
use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::BarApp;

use super::app_tile::app_icon;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;
use state::personal_apps::APP_STORE_LINK;

pub const MORE_APPS_TAG: &str = "shell/islands/rail/more-apps";
pub const MORE_APPS_PANEL_TAG: &str = "shell/more-apps-panel";
const LIST_EDGES: EdgeTags = EdgeTags {
    start: "more-apps/line-top",
    end: "more-apps/line-bottom",
};
const PANEL_WIDTH: f32 = 340.;
const LIST_MAX_HEIGHT: f32 = 400.;
const PADDING: f32 = 16.;
const COLUMNS: usize = 3;
const TILE_WIDTH: f32 = 100.;
const TILE_HEIGHT: f32 = 92.;
const TILE_ICON: f32 = 36.;

/// An app was opened from the list.
pub struct AppPicked;

pub struct MoreApps {
    app: Entity<AppState>,
    search: Option<Entity<InputState>>,
    _search_changes: Option<Subscription>,
}

impl EventEmitter<AppPicked> for MoreApps {}

impl MoreApps {
    pub fn new(app: Entity<AppState>) -> Self {
        MoreApps {
            app,
            search: None,
            _search_changes: None,
        }
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("rail.search_apps")));
        self._search_changes = Some(cx.subscribe_in(
            &search,
            window,
            |this, search, event: &InputEvent, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => {
                    let typed = search.read(cx).value();
                    let apps = &this.app.read(cx).personal_apps;
                    let first = apps
                        .others(&typed)
                        .first()
                        .map(|app| app.app.app_id.clone());
                    if let Some(first) = first.filter(|_| !typed.trim().is_empty()) {
                        this.pick(&first, cx);
                    }
                }
                _ => {}
            },
        ));
        search.update(cx, |search, cx| search.focus(window, cx));
        self.search = Some(search);
        cx.notify();
    }

    pub(super) fn close(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        self._search_changes = None;
        cx.notify();
    }

    fn pick(&mut self, app_id: &str, cx: &mut Context<Self>) {
        self.close(cx);
        cx.emit(AppPicked);
        self.app
            .update(cx, |state, cx| state.open_personal_app(app_id, cx));
    }

    fn panel(&self, this: &Entity<Self>, cx: &App) -> AnyElement {
        let state = self.app.read(cx);
        let typed = self.search.as_ref().map(|search| search.read(cx).value());
        let apps = state.personal_apps.others(&typed.unwrap_or_default());
        let rows: Vec<Div> = apps
            .chunks(COLUMNS)
            .map(|row| {
                h_flex()
                    .gap(px(4.))
                    .children(row.iter().map(|app| tile(this, state, app)))
            })
            .collect();
        let list = v_flex()
            .px(px(PADDING))
            .gap(px(4.))
            .when(rows.is_empty(), |list| {
                list.child(
                    read_text("more-apps-none", tr("rail.no_apps"))
                        .py(px(24.))
                        .text_center()
                        .text_size(theme::text_label())
                        .text_color(theme::text_muted()),
                )
            })
            .children(rows);
        v_flex()
            .debug_selector(|| MORE_APPS_PANEL_TAG.into())
            .w(px(PANEL_WIDTH))
            .child(
                read_heading("more-apps-title", tr("rail.more_apps"))
                    .px(px(PADDING))
                    .pt(px(PADDING))
                    .pb(px(10.))
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text()),
            )
            .children(self.search.as_ref().map(|search| {
                div().px(px(PADDING)).pb(px(10.)).child(
                    Input::new(search)
                        .aria_label(tr("rail.search_apps"))
                        .prefix(icon(IconName::Search, 14., theme::text_muted())),
                )
            }))
            .child(v_flex().max_h(px(LIST_MAX_HEIGHT)).child(scroll_with_edges(
                "more-apps-list",
                LIST_EDGES,
                list,
            )))
            .child(
                h_flex().p(px(PADDING)).pt(px(10.)).child(
                    Button::new("more-apps-store")
                        .ghost()
                        .small()
                        .icon(IconName::ExternalLink)
                        .label(tr("rail.get_more_apps"))
                        .on_click({
                            let this = this.clone();
                            move |_, _, cx| {
                                this.update(cx, |this, cx| this.close(cx));
                                open_url(cx, APP_STORE_LINK);
                            }
                        }),
                ),
            )
            .into_any_element()
    }
}

fn tile(this: &Entity<MoreApps>, state: &AppState, app: &BarApp) -> impl IntoElement + use<> {
    let id = app.app.app_id.clone();
    let name = app.app.name.clone();
    let (opens, pins) = (this.clone(), this.clone());
    let (open_id, pin_id) = (id.clone(), id.clone());
    let can_pin = state.personal_apps.can_pin;
    let selector = format!("more-apps/{id}");
    v_flex()
        .id(SharedString::from(format!("more-apps-{id}")))
        .debug_selector(move || selector)
        .w(px(TILE_WIDTH))
        .h(px(TILE_HEIGHT))
        .p(px(8.))
        .gap(px(6.))
        .items_center()
        .rounded(px(8.))
        .tab_stop_with_ring()
        .menu_key_as_right_click()
        .cursor_pointer()
        .button_named(name.clone())
        .hover(|tile| tile.bg(theme::popup_hover()))
        .child(app_icon(&state.directory, app, TILE_ICON))
        .child(
            div()
                .w_full()
                .line_clamp(2)
                .text_ellipsis()
                .text_center()
                .text_size(theme::text_small())
                .line_height(px(15.))
                .text_color(theme::text())
                .child(name),
        )
        .on_press(move |_, _, cx| opens.update(cx, |this, cx| this.pick(&open_id, cx)))
        .context_menu(move |menu, _, _| {
            let (pins, pin_id) = (pins.clone(), pin_id.clone());
            menu.when(can_pin, |menu| {
                menu.item(
                    PopupMenuItem::new(tr("rail.pin_app")).on_click(move |_, _, cx| {
                        let app = pins.read(cx).app.clone();
                        app.update(cx, |state, cx| state.pin_app(&pin_id, true, cx));
                    }),
                )
            })
        })
}

impl Render for MoreApps {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let open = self.search.is_some();
        let color = if open {
            theme::accent_text()
        } else {
            theme::text_muted()
        };
        let name = tr("rail.more_apps");
        let trigger = Button::new("more-apps")
            .ghost()
            .w(px(RAIL_ITEM_WIDTH))
            .h(px(RAIL_ITEM_HEIGHT))
            .p(px(0.))
            .accessibility_label(name.clone())
            .tooltip(name)
            .child(icon(IconName::Ellipsis, 20., color));
        let toggled = this.clone();
        div()
            .debug_selector(|| MORE_APPS_TAG.into())
            // The folded app bar closes on a release that reaches it.
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Popover::new("more-apps-flyout")
                    .accessibility_label(tr("rail.more_apps"))
                    .anchor(Anchor::LeftCenter)
                    .p(px(0.))
                    .trigger(trigger)
                    .open(open)
                    .on_open_change(move |open, window, cx| {
                        toggled.update(cx, |this, cx| match *open {
                            true if this.search.is_none() => this.open(window, cx),
                            true => {}
                            false => this.close(cx),
                        })
                    })
                    .content(move |_, _, cx| this.read(cx).panel(&this, cx)),
            )
    }
}
