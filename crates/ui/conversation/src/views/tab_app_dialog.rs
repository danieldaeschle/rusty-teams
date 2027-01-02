//! "+" beside the tabs of a chat: a website or an app, and the page on which an app asks what its
//! tab shows.

use app_base::task_dialog::sdk::{SetupMessage, TabSetup};
use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spinner::spinner;
use app_ui_kit::spoken::{SpokenControl as _, read_news, read_text};
use app_viewers::views::web_board::{WebBoard, WebBoardEvent};
use app_widgets::views::app_picture::app_picture;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{Dialog, DialogFooter};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{DialogId, Disableable as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use state::tab_apps::TabApp;

use super::chat_tab_dialog::open_add_tab_dialog;
use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::{runtime, theme};

pub const TAB_APP_WEBSITE: &str = "tab-app/website";
pub const TAB_APP_SAVE: &str = "tab-app/save";
pub const TAB_APP_PAGE: &str = "tab-app/page";
pub const TAB_APP_ADD: &str = "tab-app/add";
const PICKER_WIDTH: f32 = 520.;
const LIST_HEIGHT: f32 = 320.;
const SETUP_WIDTH: f32 = 640.;
const SETUP_HEIGHT: f32 = 440.;
const SETUP_MIN_HEIGHT: f32 = 160.;
/// Title, buttons, an error line and the space around the dialog.
const SETUP_MARGIN: f32 = 240.;
const TILE_WIDTH: f32 = 112.;
const TILE_HEIGHT: f32 = 92.;
const TILE_ICON: f32 = 36.;

/// Goes straight to the website where no page of an app can be shown.
pub fn open_tab_picker(
    app: Entity<AppState>,
    conversation_id: String,
    window: &mut Window,
    cx: &mut App,
) {
    if !app.read(cx).offers_tab_apps(&conversation_id) {
        return open_add_tab_dialog(app, conversation_id, "", window, cx);
    }
    let picker = cx.new(|cx| TabPicker::new(app, conversation_id, cx));
    window.open_dialog(cx, move |dialog: Dialog, _, _| {
        dialog
            .title(tr("chat_tabs.add"))
            .w(px(PICKER_WIDTH))
            .child(picker.clone())
    });
}

struct TabPicker {
    app: Entity<AppState>,
    conversation_id: String,
    /// `None` while they are looked up.
    found: Option<Vec<TabApp>>,
    failed: bool,
    _loading: Task<()>,
    _images: Subscription,
}

impl TabPicker {
    fn new(app: Entity<AppState>, conversation_id: String, cx: &mut Context<Self>) -> Self {
        let looking = runtime::spawn(app.read(cx).tab_apps(&conversation_id));
        let loading = cx.spawn(async move |this, cx| {
            let found = match looking.await {
                Ok(Ok(found)) => Some(found),
                Ok(Err(error)) => {
                    log::warn!("apps for a tab: {error}");
                    None
                }
                Err(_) => None,
            };
            this.update(cx, |this, cx| {
                this.failed = found.is_none();
                let found = found.unwrap_or_default();
                this.app.update(cx, |state, cx| {
                    state.request_app_icons(found.iter().map(|found| &found.app), cx)
                });
                this.found = Some(found);
                cx.notify();
            })
            .ok();
        });
        TabPicker {
            _images: cx.observe(&app, |_, _, cx| cx.notify()),
            app,
            conversation_id,
            found: None,
            failed: false,
            _loading: loading,
        }
    }
}

fn tile<A: Fn(&mut Window, &mut App) + 'static>(
    tag: &str,
    name: String,
    picture: AnyElement,
    act: A,
) -> impl IntoElement + use<A> {
    let selector = tag.to_owned();
    v_flex()
        .id(SharedString::from(tag.to_owned()))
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
        .on_press(move |_, window, cx| act(window, cx))
}

impl Render for TabPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let globe = div()
            .size(px(TILE_ICON))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .bg(theme::surface_raised())
            .child(Icon::new(IconName::Globe).text_color(theme::text()))
            .into_any_element();
        let (app, id) = (self.app.clone(), self.conversation_id.clone());
        let website = tile(
            TAB_APP_WEBSITE,
            tr("chat_tabs.website"),
            globe,
            move |window, cx| {
                window.close_dialog(cx);
                open_add_tab_dialog(app.clone(), id.clone(), "", window, cx);
            },
        );
        let directory = &self.app.read(cx).directory;
        let apps = self.found.iter().flatten().map(|found| {
            let icon = found.app.icon_url.as_deref();
            let picture = app_picture(directory, &found.app.name, icon, TILE_ICON);
            let tag = format!("tab-app/{}", found.app.app_id);
            let (app, id, found) = (
                self.app.clone(),
                self.conversation_id.clone(),
                found.clone(),
            );
            tile(&tag, found.app.name.clone(), picture, move |window, cx| {
                window.close_dialog(cx);
                let (app, id, found) = (app.clone(), id.clone(), found.clone());
                open_setup(app, id, found, TabPlace::Chat, window, cx);
            })
        });
        v_flex()
            .id("tab-apps")
            .w_full()
            .max_h(px(LIST_HEIGHT))
            .overflow_y_scrollbar()
            .pb(px(4.))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .child(website)
                    .children(apps),
            )
            .when(self.found.is_none(), |list| list.child(loading()))
            .when(self.failed, |list| {
                list.child(problem_line("tab-apps-failed", tr("chat_tabs.apps_failed")))
            })
    }
}

fn loading() -> impl IntoElement {
    h_flex().py(px(24.)).justify_center().child(spinner(28.))
}

fn problem_line(id: &'static str, problem: String) -> impl IntoElement {
    read_news(id, problem)
        .text_size(theme::text_label())
        .text_color(theme::red_soft())
}

/// What gets the new tab.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TabPlace {
    Chat,
    /// The tab also opens beside the running meeting of the chat.
    Meeting,
}

pub fn open_setup(
    app: Entity<AppState>,
    conversation_id: String,
    found: TabApp,
    place: TabPlace,
    window: &mut Window,
    cx: &mut App,
) {
    let title = found.app.name.clone();
    let setup = cx.new(|cx| AppSetup::new(app, conversation_id, found, place, window, cx));
    window.open_dialog(cx, move |dialog: Dialog, _, cx| {
        let (asks, adding, can_save) = {
            let setup = setup.read(cx);
            let adding = setup.adding.is_some();
            (setup.found.to_add.is_some(), adding, setup.can_save())
        };
        let cancel = Button::new("tab-app-cancel")
            .label(tr("common.cancel"))
            .disabled(adding)
            .on_click(|_, window, cx| window.close_dialog(cx));
        let setup_of_button = setup.clone();
        let confirm = if asks {
            Button::new(TAB_APP_ADD)
                .debug_selector(|| TAB_APP_ADD.into())
                .label(tr("common.add"))
                .disabled(adding)
                .on_click(move |_, window, cx| {
                    setup_of_button.update(cx, |this, cx| this.add(window, cx))
                })
        } else {
            Button::new(TAB_APP_SAVE)
                .debug_selector(|| TAB_APP_SAVE.into())
                .label(tr("common.save"))
                .disabled(!can_save)
                .on_click(move |_, window, cx| {
                    setup_of_button.update(cx, |this, cx| this.save(window, cx))
                })
        };
        dialog
            .title(title.clone())
            .w(px(SETUP_WIDTH))
            .overlay_closable(false)
            .child(setup.clone())
            .footer(DialogFooter::new().child(cancel).child(confirm.primary()))
            .on_ok(|_, _, _| false)
            // Closing does not stop what is on its way, and a failure would be lost.
            .on_cancel(move |_, _, _| !adding)
    });
}

struct AppSetup {
    app: Entity<AppState>,
    conversation_id: String,
    found: TabApp,
    place: TabPlace,
    adding: Option<Task<()>>,
    /// The dialog to close once the page has saved.
    dialog_id: Option<DialogId>,
    /// `None` until the chat has the app.
    page: Option<(Entity<WebBoard>, Subscription)>,
    valid: bool,
    saving: bool,
    setup: Option<TabSetup>,
    problem: Option<String>,
    failed: bool,
}

impl AppSetup {
    fn new(
        app: Entity<AppState>,
        conversation_id: String,
        found: TabApp,
        place: TabPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let in_chat = found.to_add.is_none();
        let mut this = AppSetup {
            app,
            conversation_id,
            found,
            place,
            adding: None,
            dialog_id: None,
            page: None,
            valid: false,
            saving: false,
            setup: None,
            problem: None,
            failed: false,
        };
        if in_chat {
            this.show_page(window, cx);
        }
        this
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let adding = (self.app.read(cx)).add_tab_app(&self.conversation_id, &self.found);
        let adding = runtime::spawn(adding);
        self.problem = None;
        self.adding = Some(cx.spawn_in(window, async move |this, cx| {
            let added = adding.await.map_err(|error| error.to_string());
            this.update_in(cx, |this, window, cx| {
                this.adding = None;
                if let Err(error) = added.flatten() {
                    log::warn!("app not added to the chat: {error}");
                    let name = this.found.app.name.as_str();
                    this.problem = Some(tr_with("rail.app_not_added", &[("app", name)]));
                } else {
                    this.found.to_add = None;
                    this.show_page(window, cx);
                }
                cx.notify();
                window.refresh();
            })
            .ok();
        }));
        cx.notify();
        window.refresh();
    }

    fn show_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (state, found) = (self.app.read(cx), self.found.clone());
        let preparing = state.tab_setup_page(&self.conversation_id, found);
        let app = self.app.clone();
        let page = cx.new(|cx| WebBoard::new(app, preparing, window, cx));
        let events = cx.subscribe_in(&page, window, Self::on_event);
        self.page = Some((page, events));
        cx.notify();
    }

    fn can_save(&self) -> bool {
        self.valid && !self.saving && !self.failed
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((page, _)) = &self.page else {
            return;
        };
        page.read(cx).save_tab();
        self.saving = true;
        self.dialog_id = window.top_dialog(cx);
        self.problem = None;
        cx.notify();
    }

    fn on_event(
        &mut self,
        _: &Entity<WebBoard>,
        event: &WebBoardEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            WebBoardEvent::Setup(SetupMessage::Valid(valid)) => self.valid = *valid,
            WebBoardEvent::Setup(SetupMessage::Tab(setup)) => self.setup = Some(setup.clone()),
            WebBoardEvent::Setup(SetupMessage::Saved) if self.saving => {
                self.saving = false;
                let Some(setup) = self.setup.take() else {
                    self.problem = Some(tr("chat_tabs.save_failed"));
                    return cx.notify();
                };
                let (chat_id, found) = (&self.conversation_id, &self.found);
                self.app.update(cx, |state, cx| match self.place {
                    TabPlace::Chat => state.add_app_tab(chat_id, found, setup, cx),
                    TabPlace::Meeting => state.add_meeting_app_tab(chat_id, found, setup, cx),
                });
                window.close_dialog_id(self.dialog_id, cx);
            }
            WebBoardEvent::Setup(SetupMessage::NotSaved) => {
                self.saving = false;
                self.problem = Some(tr("chat_tabs.save_failed"));
            }
            WebBoardEvent::Failed => {
                self.failed = true;
                self.problem = Some(tr("chat_tabs.page_failed"));
            }
            _ => {}
        }
        cx.notify();
        window.refresh();
    }
}

impl Render for AppSetup {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let room = f32::from(window.viewport_size().height) - SETUP_MARGIN;
        let height = SETUP_HEIGHT.min(room).max(SETUP_MIN_HEIGHT);
        let page = self.page.as_ref().filter(|_| !self.failed);
        let about = (self.found.app.short_description.clone()).filter(|_| self.page.is_none());
        v_flex()
            .w_full()
            .gap(px(8.))
            .children(about.map(|about| {
                read_text("tab-app-about", about)
                    .text_size(theme::text_label())
                    .text_color(theme::text())
            }))
            .children(self.adding.is_some().then(loading))
            .children(page.map(|(page, _)| {
                div()
                    .w_full()
                    .h(px(height))
                    .debug_selector(|| TAB_APP_PAGE.into())
                    .child(page.clone())
            }))
            .children(
                (self.problem.clone()).map(|problem| problem_line("tab-app-problem", problem)),
            )
    }
}
