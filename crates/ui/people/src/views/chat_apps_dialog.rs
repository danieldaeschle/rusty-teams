//! "Manage apps" of a chat: what is installed in it, and removing an app for everybody.

use app_base::open_link::open_url;
use app_ui_kit::scroll_edge::{EdgeTags, scroll_with_edges};
use app_ui_kit::spinner::spinner;
use app_ui_kit::spoken::{SpokenControl as _, joined, read_news, read_text};
use app_widgets::views::app_picture::app_picture;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;
use state::personal_apps::{APP_STORE_LINK, app_details_link};
use teams_core::ChatApp;

use super::widgets::{icon, menu_icon};
use crate::app_state::{AppState, chat_title};
use crate::i18n::{tr, tr_with};
use crate::{runtime, theme};

const DIALOG_WIDTH: f32 = 520.;
const DIALOG_PADDING: f32 = 16.;
const LIST_EDGES: EdgeTags = EdgeTags {
    start: "chat-apps/line-top",
    end: "chat-apps/line-bottom",
};
const LIST_HEIGHT: f32 = 320.;
const ROW_PADDING: f32 = 8.;
const ICON_SIZE: f32 = 32.;
const GAP: f32 = 12.;

struct ChatApps {
    state: Entity<AppState>,
    chat_id: String,
    search: Entity<InputState>,
    /// `None` while they are looked up.
    found: Option<Vec<ChatApp>>,
    /// The ids of the apps that are on their way out.
    removing: Vec<String>,
    problem: Option<String>,
    _loading: Task<()>,
    _redraws: [Subscription; 2],
}

impl ChatApps {
    fn new(
        state: Entity<AppState>,
        chat_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr("rail.search_apps")));
        let looking = runtime::spawn(state.read(cx).installed_apps(&chat_id));
        let loading = cx.spawn(async move |this, cx| {
            let found = looking.await.map_err(|error| error.to_string()).flatten();
            this.update(cx, |this, cx| {
                let found = found.unwrap_or_else(|error| {
                    this.note(format!("apps of a chat not read: {error}"), cx);
                    this.problem = Some(tr("chat_tabs.apps_failed"));
                    Vec::new()
                });
                (this.state).update(cx, |state, cx| state.request_app_icons(found.iter(), cx));
                this.found = Some(found);
                cx.notify();
            })
            .ok();
        });
        ChatApps {
            _redraws: [
                cx.observe(&search, |_, _, cx| cx.notify()),
                cx.observe(&state, |_, _, cx| cx.notify()),
            ],
            state,
            chat_id,
            search,
            found: None,
            removing: Vec::new(),
            problem: None,
            _loading: loading,
        }
    }

    fn note(&self, problem: String, cx: &App) {
        self.state.read(cx).diagnostics.record(problem);
    }

    fn place(&self, cx: &App) -> String {
        let chats = &self.state.read(cx).sidebar.chats;
        let chat = chats.iter().find(|chat| chat.id == self.chat_id);
        chat.map(chat_title)
            .unwrap_or_else(|| tr("common.chat").to_string())
    }

    fn ask_to_remove(&self, app: ChatApp, window: &mut Window, cx: &mut Context<Self>) {
        let question = tr_with("chat_apps.remove_question", &[("name", &app.name)]);
        let place = self.place(cx);
        let body = tr_with(
            "chat_apps.remove_body",
            &[("name", &app.name), ("place", &place)],
        );
        let this = cx.entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (this, app) = (this.clone(), app.clone());
            let cancel = Button::new("chat-app-keep")
                .label(tr("common.cancel"))
                .on_click(|_, window, cx| window.close_dialog(cx));
            let remove = Button::new("chat-app-remove")
                .debug_selector(|| "chat-app-remove".into())
                .label(tr("common.remove"))
                .danger()
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    this.update(cx, |this, cx| this.remove(app.clone(), cx));
                });
            alert
                .title(question.clone())
                .description(body.clone())
                .footer(DialogFooter::new().child(cancel).child(remove))
                .on_ok(|_, _, _| false)
        });
    }

    fn remove(&mut self, app: ChatApp, cx: &mut Context<Self>) {
        if self.removing.contains(&app.app_id) {
            return;
        }
        self.problem = None;
        self.removing.push(app.app_id.clone());
        cx.notify();
        let state = self.state.clone();
        let removing = state.read(cx).remove_installed_app(&self.chat_id, &app);
        let (removing, chat_id) = (runtime::spawn(removing), self.chat_id.clone());
        cx.spawn(async move |this, cx| {
            let removed = removing.await.map_err(|error| error.to_string()).flatten();
            if removed.is_ok() {
                state.update(cx, |state, cx| {
                    state.installed_app_removed(&chat_id, &app.app_id, cx)
                });
            }
            this.update(cx, |this, cx| {
                this.removing.retain(|id| *id != app.app_id);
                match removed {
                    Ok(()) => {
                        let found = this.found.iter_mut().flatten();
                        let kept = found.map(|app| app.clone());
                        this.found = Some(kept.filter(|kept| kept.app_id != app.app_id).collect());
                    }
                    Err(error) => {
                        this.note(format!("app not removed from the chat: {error}"), cx);
                        this.problem = Some(tr("chat_apps.not_removed"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn row(&self, app: &ChatApp, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let directory = &self.state.read(cx).directory;
        let picture = app_picture(directory, &app.name, app.icon_url.as_deref(), ICON_SIZE);
        let about = app.short_description.clone().unwrap_or_default();
        let leaving = self.removing.contains(&app.app_id);
        let (this, app_id) = (cx.entity(), app.app_id.clone());
        let (name, selector) = (app.name.clone(), format!("chat-apps/{app_id}"));
        let menu_app = app.clone();
        let more = Button::new(SharedString::from(format!("chat-app-more-{app_id}")))
            .debug_selector(move || selector)
            .icon(IconName::Ellipsis)
            .ghost()
            .small()
            .disabled(leaving)
            .loading(leaving)
            .accessibility_label(joined([tr("sidebar.more_options"), name.clone().into()]))
            .tooltip(tr("sidebar.more_options"))
            .dropdown_menu(move |menu, _, _| {
                let (this, app) = (this.clone(), menu_app.clone());
                let (details, copied) =
                    (app_details_link(&app.app_id), app_details_link(&app.app_id));
                menu.item(
                    PopupMenuItem::new(tr("chat_apps.view_details"))
                        .icon(menu_icon(IconName::ExternalLink))
                        .on_click(move |_, _, cx| open_url(cx, &details)),
                )
                .item(
                    PopupMenuItem::new(tr("common.copy_link"))
                        .icon(menu_icon(IconName::Link))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("chat_apps.uninstall"))
                        .icon(menu_icon(IconName::Trash))
                        .on_click(move |_, window, cx| {
                            this.update(cx, |this, cx| this.ask_to_remove(app.clone(), window, cx))
                        }),
                )
            });
        let spoken = joined([name.clone(), about.clone()]);
        h_flex()
            .flex_none()
            .p(px(ROW_PADDING))
            .gap(px(GAP))
            .child(picture)
            .child(
                v_flex()
                    .id(SharedString::from(format!("chat-app-{app_id}")))
                    .text_reading(spoken)
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_body())
                            .text_color(theme::text())
                            .child(name),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(about),
                    ),
            )
            .child(more)
    }
}

impl Render for ChatApps {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let typed = self.search.read(cx).value().trim().to_lowercase();
        let matches = |app: &&ChatApp| app.name.to_lowercase().contains(&typed);
        let found: Vec<ChatApp> = (self.found.iter().flatten())
            .filter(matches)
            .cloned()
            .collect();
        let rows: Vec<_> = found.iter().map(|app| self.row(app, cx)).collect();
        let list = v_flex().w_full().px(px(DIALOG_PADDING));
        let list = if self.found.is_none() {
            list.child(h_flex().py(px(24.)).justify_center().child(spinner(28.)))
        } else if rows.is_empty() && self.problem.is_none() {
            list.child(
                read_text("chat-apps-none", tr("rail.no_apps"))
                    .py(px(24.))
                    .text_center()
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted()),
            )
        } else {
            list.children(rows)
        };
        v_flex()
            .debug_selector(|| "chat-apps-dialog".into())
            .gap(px(GAP))
            .child(
                Input::new(&self.search)
                    .aria_label(tr("rail.search_apps"))
                    .prefix(icon(IconName::Search, 14., theme::text_muted())),
            )
            .children(self.problem.clone().map(|problem| {
                read_news("chat-apps-problem", problem)
                    .text_size(theme::text_label())
                    .text_color(theme::red_soft())
            }))
            .child(
                v_flex()
                    .h(px(LIST_HEIGHT))
                    .mx(px(-DIALOG_PADDING))
                    .child(scroll_with_edges("chat-apps", LIST_EDGES, list)),
            )
    }
}

pub fn open_chat_apps(state: &Entity<AppState>, chat_id: &str, window: &mut Window, cx: &mut App) {
    let apps = cx.new(|cx| ChatApps::new(state.clone(), chat_id.to_owned(), window, cx));
    let search = apps.read(cx).search.clone();
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        let store = Button::new("chat-apps-store")
            .icon(IconName::ExternalLink)
            .label(tr("rail.get_more_apps"))
            .on_click(|_, window, cx| {
                window.close_dialog(cx);
                open_url(cx, APP_STORE_LINK);
            });
        dialog
            .title(tr("chat_apps.title"))
            .w(px(DIALOG_WIDTH))
            .child(apps.clone())
            .on_ok(|_, _, _| false)
            .footer(DialogFooter::new().justify_start().child(store))
    });
    window.defer(cx, move |window, cx| {
        search.update(cx, |search, cx| search.focus(window, cx));
    });
}
