//! "Apps" in the toolbar of a meeting: the apps of its chat, and the one that is open beside the
//! stage.

use app_base::open_link::open_url;
use app_ui_kit::key_stops::with_stops_in_view;
use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::scroll_edge::{EdgeTags, edge_lines};
use app_ui_kit::spinner::spinner;
use app_ui_kit::spoken::{SpokenControl as _, read_heading, read_text};
use app_viewers::views::web_board::{WebBoard, WebBoardEvent};
use app_widgets::views::app_picture::app_picture;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;
use state::app_page::HostedPage;
use state::call::board::BoardPage;
use state::call::meeting_apps::{MeetingApp, MeetingApps, OfferedApp};
use state::tab_apps::{ChatApp, TabApp};

use app_conversation::views::tab_app_dialog::{TabPlace, open_setup};

use app_people::views::chat_apps_dialog::open_chat_apps;

use super::call_toolbar::{tool_face, tool_trigger};
use super::call_view::side_panel;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::theme;
use state::personal_apps::{APP_STORE_LINK, PersonalApps};

const ICON: IconName = IconName::Grid2x2Plus;
const LIST_EDGES: EdgeTags = EdgeTags {
    start: "call-apps/line-top",
    end: "call-apps/line-bottom",
};
const FLYOUT_WIDTH: f32 = 340.;
const LIST_MAX_HEIGHT: f32 = 400.;
const PADDING: f32 = 16.;
const COLUMNS: usize = 3;
const TILE_WIDTH: f32 = 100.;
const TILE_HEIGHT: f32 = 92.;
const TILE_ICON: f32 = 36.;
/// An organization can offer hundreds of apps: more rows follow when the list is scrolled.
const OFFERS_AT_ONCE: usize = 30;
const GROWS_BEFORE_END: f32 = 300.;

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
            scroll: ScrollHandle::new(),
            offers_shown: OFFERS_AT_ONCE,
        })
    }
}

struct AppsFlyout {
    app: Entity<AppState>,
    /// The field is there while the flyout is open.
    search: Option<(Entity<InputState>, Subscription)>,
    scroll: ScrollHandle,
    offers_shown: usize,
}

#[derive(Clone, Copy)]
enum Entry<'a> {
    Ready(&'a MeetingApp),
    /// It asks first what it shows.
    SetUp(&'a TabApp),
}

impl Entry<'_> {
    fn app(&self) -> &ChatApp {
        match self {
            Entry::Ready(app) => &app.app,
            Entry::SetUp(found) => &found.app,
        }
    }

    fn id(&self) -> &str {
        match self {
            Entry::Ready(app) => &app.id,
            Entry::SetUp(found) => &found.app.app_id,
        }
    }

    fn name(&self) -> &str {
        match self {
            Entry::Ready(app) => &app.name,
            Entry::SetUp(found) => &found.app.name,
        }
    }
}

/// As in Teams: the apps of the meeting and the user's own come first, the last used ones in
/// front, then the other offers.
fn sections<'a>(
    apps: &'a MeetingApps,
    used: &PersonalApps,
    typed: &str,
) -> (Vec<Entry<'a>>, Vec<Entry<'a>>) {
    let matches = |entry: &Entry| entry.name().to_lowercase().contains(typed);
    let in_chat: Vec<Entry> = (apps.found.iter().map(Entry::Ready))
        .chain(apps.to_set_up.iter().map(Entry::SetUp))
        .collect();
    let is_in_chat = |app: &ChatApp| {
        let mut known = in_chat.iter().map(|entry| &entry.app().app_id);
        known.any(|id| id.eq_ignore_ascii_case(&app.app_id))
    };
    let offers = (apps.offers.iter()).filter(|offer| !is_in_chat(&offer.found.app));
    let (mine, others): (Vec<_>, Vec<_>) = offers.partition(|offer| offer.is_mine);
    let entry = |offer: &'a OfferedApp| Entry::SetUp(&offer.found);
    let others = others.into_iter().map(entry).filter(matches).collect();
    let mine = mine.into_iter().map(entry);
    let mut first: Vec<Entry> = (in_chat.iter().copied().chain(mine))
        .filter(matches)
        .collect();
    first.sort_by_key(|entry| used.use_rank(&entry.app().app_id));
    (first, others)
}

impl AppsFlyout {
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.app).update(cx, |state, cx| {
            state.refresh_meeting_apps(cx);
            state.load_meeting_offers(cx);
        });
        self.scroll = ScrollHandle::new();
        self.offers_shown = OFFERS_AT_ONCE;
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

    fn set_up(&mut self, found: TabApp, window: &mut Window, cx: &mut Context<Self>) {
        self.close(cx);
        let Some(chat_id) = self.app.read(cx).meeting_to_add_apps_to() else {
            return;
        };
        let app = self.app.clone();
        window.defer(cx, move |window, cx| {
            open_setup(app, chat_id, found, TabPlace::Meeting, window, cx)
        });
    }

    fn grow_near_the_end(&mut self) {
        let left = self.scroll.max_offset().y + self.scroll.offset().y;
        if self.scroll.offset().y < px(0.) && left < px(GROWS_BEFORE_END) {
            self.offers_shown += OFFERS_AT_ONCE;
        }
    }

    fn panel(&self, this: &Entity<Self>, cx: &App) -> AnyElement {
        let state = self.app.read(cx);
        let search = self.search.as_ref().map(|(search, _)| search);
        let typed = search.map(|search| search.read(cx).value().trim().to_lowercase());
        let typed = typed.unwrap_or_default();
        let (first, others) = sections(&state.meeting_apps, &state.personal_apps, &typed);
        let apps = &state.meeting_apps;
        let is_empty = first.is_empty() && others.is_empty();
        let loading = apps.loading_offers || (apps.loading && is_empty);
        let has_sections = !first.is_empty() && !others.is_empty();
        let rows = |entries: &[Entry]| {
            let rows = entries.chunks(COLUMNS).map(|row| {
                let tiles = row.iter().map(|entry| tile(this, state, *entry));
                h_flex().gap(px(4.)).children(tiles)
            });
            v_flex().flex_none().gap(px(4.)).children(rows)
        };
        let others_shown = &others[..others.len().min(self.offers_shown)];
        let list = v_flex().px(px(PADDING)).gap(px(4.));
        let list =
            if !is_empty || loading {
                let recent = tr("rail.recent_apps");
                list.children(has_sections.then(|| section_title("call-apps-recent", recent)))
                    .child(rows(&first))
                    .children((!others.is_empty()).then(|| {
                        section_title("call-apps-offers", tr("rail.optimized_for_meetings"))
                    }))
                    .child(rows(others_shown))
                    .children(loading.then(|| {
                        (h_flex().flex_none().py(px(24.)).justify_center()).child(spinner(28.))
                    }))
            } else {
                list.child(
                    read_text("call-apps-none", tr("rail.no_apps"))
                        .py(px(24.))
                        .text_center()
                        .text_size(theme::text_label())
                        .text_color(theme::text_muted()),
                )
            };
        let list = div()
            .id("call-apps-list")
            .max_h(px(LIST_MAX_HEIGHT))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(with_stops_in_view("call-apps-stops", &self.scroll, list));
        let closes = this.clone();
        let manages = this.clone();
        let manage = state.meeting_to_manage_apps_of().map(|chat_id| {
            Button::new("call-apps-manage")
                .debug_selector(|| "call-apps-manage".into())
                .ghost()
                .small()
                .label(tr("chat_apps.title"))
                .on_click(move |_, window, cx| {
                    let app = manages.update(cx, |this, cx| {
                        this.close(cx);
                        this.app.clone()
                    });
                    let chat_id = chat_id.clone();
                    window.defer(cx, move |window, cx| {
                        open_chat_apps(&app, &chat_id, window, cx)
                    });
                })
        });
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
                        .aria_label(tr("rail.search_apps"))
                        .prefix(icon(IconName::Search, 14., theme::text_muted())),
                )
            }))
            .child(
                div()
                    .relative()
                    .child(list)
                    .vertical_scrollbar(&self.scroll)
                    .child(edge_lines(&self.scroll, Axis::Vertical, LIST_EDGES)),
            )
            .child(
                h_flex()
                    .justify_between()
                    .p(px(PADDING))
                    .pt(px(10.))
                    .children(manage)
                    .child(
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

fn section_title(id: &'static str, title: String) -> impl IntoElement {
    read_heading(id, title)
        .flex_none()
        .py(px(6.))
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
}

fn tile(this: &Entity<AppsFlyout>, state: &AppState, entry: Entry) -> impl IntoElement + use<> {
    let (this, id, app) = (this.clone(), entry.id().to_owned(), entry.app());
    let name = entry.name().to_owned();
    let to_set_up = match entry {
        Entry::Ready(_) => None,
        Entry::SetUp(found) => Some(found.clone()),
    };
    let selector = format!("call-apps/{id}");
    let icon = app.icon_url.as_deref();
    let picture = app_picture(&state.directory, &app.name, icon, TILE_ICON);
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
                .text_ellipsis()
                .text_center()
                .text_size(theme::text_small())
                .line_height(px(15.))
                .text_color(theme::text())
                .child(name),
        )
        .on_press(move |_, window, cx| {
            this.update(cx, |this, cx| match to_set_up.clone() {
                Some(found) => this.set_up(found, window, cx),
                None => this.pick(&id, cx),
            })
        })
}

impl Render for AppsFlyout {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.entity();
        let name = tr("composer.apps.title");
        let active = self.app.read(cx).meeting_apps.open.is_some();
        let face = tool_face("call-apps-face", ICON, name.clone(), active);
        let toggled = this.clone();
        Popover::new("call-apps-popover")
            .accessibility_label(name.clone())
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
            .content(move |_, _, cx| {
                this.update(cx, |this, _| this.grow_near_the_end());
                this.read(cx).panel(&this, cx)
            })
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
    let is_shown = page.is_some();
    let body = div().relative().flex_1().min_h_0().w_full();
    let body = match page {
        Some(page) => body.child(page),
        None => (body.flex().items_center().justify_center()).child(spinner(28.)),
    };
    let share = state.app_for_stage().filter(|_| is_shown).map(|shared| {
        let shares = app.clone();
        let hint = tr_with("calls.chrome.shares_app", &[("app", &shared.name)]);
        Button::new("call-app-share")
            .debug_selector(|| "call-app-share".into())
            .primary()
            .w_full()
            .label(tr("calls.chrome.start_sharing"))
            .tooltip(hint)
            .disabled(state.is_on_stage(&shared))
            .on_click(move |_, _, cx| shares.update(cx, |state, cx| state.share_meeting_app(cx)))
    });
    let body = v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .child(body)
        .children(share.map(|share| div().flex_none().p(px(PADDING)).child(share)));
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
