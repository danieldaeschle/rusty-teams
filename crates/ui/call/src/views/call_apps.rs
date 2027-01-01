//! "Apps" in the toolbar of a meeting: the apps of its chat, and the one that is open beside the
//! stage.

use app_base::open_link::open_url;
use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spinner::spinner;
use app_ui_kit::spoken::{SpokenControl as _, read_heading, read_text};
use app_viewers::views::app_page::app_picture;
use app_viewers::views::web_board::{WebBoard, WebBoardEvent};
use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;
use state::app_page::HostedPage;
use state::call::board::BoardPage;
use state::call::meeting_apps::MeetingApp;

use super::call_toolbar::{tool_face, tool_trigger};
use super::call_view::side_panel;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::i18n::tr;
use crate::theme;
use state::personal_apps::APP_STORE_LINK;

const ICON: IconName = IconName::Grid2x2Plus;
const FLYOUT_WIDTH: f32 = 340.;
const LIST_MAX_HEIGHT: f32 = 400.;
const PADDING: f32 = 16.;
const COLUMNS: usize = 3;
const TILE_WIDTH: f32 = 100.;
const TILE_HEIGHT: f32 = 92.;
const TILE_ICON: f32 = 36.;

#[derive(IntoElement)]
pub struct AppsButton {
    app: Entity<AppState>,
}

pub fn apps_button(app: &Entity<AppState>) -> AppsButton {
    AppsButton { app: app.clone() }
}

impl RenderOnce for AppsButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        window.use_keyed_state("call-apps-flyout", cx, |_, _| AppsFlyout {
            app: self.app,
            search: None,
        })
    }
}

struct AppsFlyout {
    app: Entity<AppState>,
    /// The field is there while the flyout is open.
    search: Option<(Entity<InputState>, Subscription)>,
}

impl AppsFlyout {
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.app).update(cx, |state, cx| state.refresh_meeting_apps(cx));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("rail.search_apps")));
        let typed = cx.observe(&search, |_, _, cx| cx.notify());
        search.update(cx, |search, cx| search.focus(window, cx));
        self.search = Some((search, typed));
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        cx.notify();
    }

    fn pick(&mut self, id: &str, cx: &mut Context<Self>) {
        self.close(cx);
        (self.app).update(cx, |state, cx| state.open_meeting_app(id, cx));
    }

    fn panel(&self, this: &Entity<Self>, cx: &App) -> AnyElement {
        let state = self.app.read(cx);
        let search = self.search.as_ref().map(|(search, _)| search);
        let typed = search.map(|search| search.read(cx).value().trim().to_lowercase());
        let typed = typed.unwrap_or_default();
        let apps: Vec<&MeetingApp> = (state.meeting_apps.found.iter())
            .filter(|app| app.name.to_lowercase().contains(&typed))
            .collect();
        let list = v_flex()
            .id("call-apps-list")
            .max_h(px(LIST_MAX_HEIGHT))
            .overflow_y_scrollbar()
            .px(px(PADDING))
            .gap(px(4.));
        let list = if !apps.is_empty() {
            list.children(apps.chunks(COLUMNS).map(|row| {
                let tiles = row.iter().map(|app| tile(this, state, app));
                h_flex().gap(px(4.)).children(tiles)
            }))
        } else if state.meeting_apps.loading {
            list.child(h_flex().py(px(24.)).justify_center().child(spinner(28.)))
        } else {
            list.child(
                read_text("call-apps-none", tr("rail.no_apps"))
                    .py(px(24.))
                    .text_center()
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted()),
            )
        };
        let closes = this.clone();
        v_flex()
            .debug_selector(|| "call-apps-panel".into())
            .w(px(FLYOUT_WIDTH))
            .child(
                read_heading("call-apps-title", tr("composer.apps.title"))
                    .px(px(PADDING))
                    .pt(px(PADDING))
                    .pb(px(10.))
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text()),
            )
            .children(search.map(|search| {
                div().px(px(PADDING)).pb(px(10.)).child(
                    Input::new(search)
                        .small()
                        .aria_label(tr("rail.search_apps"))
                        .prefix(icon(IconName::Search, 14., theme::text_muted())),
                )
            }))
            .child(list)
            .child(
                h_flex().p(px(PADDING)).pt(px(10.)).child(
                    Button::new("call-apps-store")
                        .ghost()
                        .small()
                        .icon(IconName::ExternalLink)
                        .label(tr("rail.get_more_apps"))
                        .on_click(move |_, _, cx| {
                            closes.update(cx, |this, cx| this.close(cx));
                            open_url(cx, APP_STORE_LINK);
                        }),
                ),
            )
            .into_any_element()
    }
}

fn tile(this: &Entity<AppsFlyout>, state: &AppState, app: &MeetingApp) -> impl IntoElement + use<> {
    let (this, id, name) = (this.clone(), app.id.clone(), app.name.clone());
    let selector = format!("call-apps/{id}");
    let picture = app_picture(
        &state.directory,
        &app.app.name,
        app.app.icon_url.as_deref(),
        TILE_ICON,
    );
    v_flex()
        .id(SharedString::from(format!("call-app-{id}")))
        .debug_selector(move || selector)
        .w(px(TILE_WIDTH))
        .h(px(TILE_HEIGHT))
        .p(px(8.))
        .gap(px(6.))
        .items_center()
        .rounded(px(8.))
        .tab_stop_with_ring()
        .cursor_pointer()
        .button_named(name.clone())
        .hover(|tile| tile.bg(theme::popup_hover()))
        .child(picture)
        .child(
            div()
                .w_full()
                .line_clamp(2)
                .text_center()
                .text_size(theme::text_small())
                .line_height(px(15.))
                .text_color(theme::text())
                .child(name),
        )
        .on_press(move |_, _, cx| this.update(cx, |this, cx| this.pick(&id, cx)))
}

impl Render for AppsFlyout {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let name = tr("composer.apps.title");
        let active = self.app.read(cx).meeting_apps.open.is_some();
        let face = tool_face("call-apps-face", ICON, name.clone(), active);
        let toggled = this.clone();
        Popover::new("call-apps-popover")
            .anchor(Anchor::TopRight)
            .offset(px(6.))
            .p(px(0.))
            .trigger(tool_trigger("call-apps", name, face))
            .open(self.search.is_some())
            .on_open_change(move |open, window, cx| {
                toggled.update(cx, |this, cx| match *open {
                    true if this.search.is_none() => this.open(window, cx),
                    true => {}
                    false => this.close(cx),
                })
            })
            .content(move |_, _, cx| this.read(cx).panel(&this, cx))
    }
}

/// The apps in "More", where the toolbar has no room for the button.
pub(super) fn apps_submenu(
    popup: PopupMenu,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
    app: &Entity<AppState>,
) -> PopupMenu {
    let app = app.clone();
    popup.submenu_with_icon(
        Some(Icon::new(ICON)),
        tr("composer.apps.title"),
        window,
        cx,
        move |mut menu, _, cx| {
            let refreshed = app.clone();
            cx.defer(move |cx| refreshed.update(cx, |state, cx| state.refresh_meeting_apps(cx)));
            let apps = &app.read(cx).meeting_apps;
            let open = apps.open.as_ref().map(|open| open.app.id.as_str());
            for found in &apps.found {
                let (app, id) = (app.clone(), found.id.clone());
                menu = menu.item(
                    PopupMenuItem::new(found.name.clone())
                        .checked(open == Some(found.id.as_str()))
                        .on_click(move |_, _, cx| {
                            app.update(cx, |state, cx| state.open_meeting_app(&id, cx))
                        }),
                );
            }
            menu.item(
                PopupMenuItem::new(tr("rail.get_more_apps"))
                    .icon(IconName::ExternalLink)
                    .on_click(|_, _, cx| open_url(cx, APP_STORE_LINK)),
            )
        },
    )
}

pub fn app_panel(app: &Entity<AppState>, state: &AppState) -> Option<AnyElement> {
    let open = state.meeting_apps.open.as_ref()?;
    let closes = app.clone();
    let page = open.page.clone().map(|page| AppInPanel {
        app: app.clone(),
        id: open.id,
        page,
    });
    let body = div().relative().flex_1().min_h_0().w_full();
    let body = match page {
        Some(page) => body.child(page),
        None => (body.flex().items_center().justify_center()).child(spinner(28.)),
    };
    let panel = side_panel(
        "call-app-panel",
        open.app.name.clone(),
        tr("common.close"),
        move |cx| closes.update(cx, |state, cx| state.close_meeting_app(cx)),
        body,
    );
    Some(
        panel
            .debug_selector(|| "call-app-panel".into())
            .into_any_element(),
    )
}

#[derive(IntoElement)]
struct AppInPanel {
    app: Entity<AppState>,
    id: u64,
    page: HostedPage,
}

struct ShownApp {
    page: Entity<WebBoard>,
    _events: Subscription,
}

impl RenderOnce for AppInPanel {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let AppInPanel { app, id, page } = self;
        let shown = window.use_keyed_state(("call-app-page", id), cx, |window, cx| {
            let HostedPage { html, context, .. } = page;
            let ready = std::future::ready(Some(BoardPage { html, context }));
            let page = cx.new(|cx| WebBoard::new(app.clone(), ready, window, cx));
            let events = cx.subscribe(&page, move |_, _, event, cx| {
                if *event == WebBoardEvent::Failed {
                    app.update(cx, |state, cx| state.give_meeting_app_to_browser(id, cx));
                }
            });
            ShownApp {
                page,
                _events: events,
            }
        });
        shown.read(cx).page.clone()
    }
}
