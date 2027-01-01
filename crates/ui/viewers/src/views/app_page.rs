//! The page of an app beside the Activity list, as Teams opens the entry of an app: the app's icon
//! and name above its own page in a web view.

use app_base::open_link::open_url;
use app_base::task_dialog::sdk::{self, Effect};
use app_ui_kit::spinner::spinner;
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use state::app_page::{AppPage, HostedPage};

use super::avatar::square_avatar;
use super::document_page::bar_button;
use crate::app_state::AppState;
use crate::data::Directory;
use crate::i18n::tr;
use crate::theme;
use crate::web_embed::Native;

const TITLE_BAR: f32 = 60.;
const TITLE_PADDING: f32 = 20.;
const ICON_SIZE: f32 = 32.;
const NAME_SIZE: f32 = 16.;

struct Shown {
    id: u64,
    native: Native,
    _messages: Task<()>,
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.native.close();
    }
}

pub struct AppPageView {
    app: Entity<AppState>,
    shown: Option<Shown>,
    _app_changes: Subscription,
}

impl AppPageView {
    pub fn new(app: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let changes = cx.observe(&app, |this, app, cx| {
            let open = app.read(cx).app_page.as_ref().map(|page| page.id);
            if this.shown.as_ref().is_some_and(|it| Some(it.id) != open) {
                this.shown = None;
            }
            cx.notify();
        });
        AppPageView {
            app,
            shown: None,
            _app_changes: changes,
        }
    }

    /// Takes the web view off the window. It lies above everything that the app draws.
    pub fn leave(&mut self) {
        self.shown = None;
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(AppPage {
            id,
            page: Some(page),
            ..
        }) = self.app.read(cx).app_page.clone()
        else {
            return;
        };
        if self.shown.is_some() {
            return;
        }
        let HostedPage { html, context, .. } = page;
        let profile = self.app.read(cx).web_pages.clone();
        let opened = profile.and_then(|profile| Native::open_hosted(&profile, html, window));
        let app = self.app.clone();
        let Some((native, mut messages)) = opened else {
            cx.defer(move |cx| {
                app.update(cx, |state, cx| state.give_app_page_to_browser(id, cx));
            });
            return;
        };
        let task = cx.spawn(async move |this, cx| {
            while let Some(raw) = messages.recv().await {
                let handled = sdk::handle(&raw, &context);
                let alive = this.update(cx, |this, cx| {
                    if let Some(shown) = &this.shown {
                        for directive in &handled.directives {
                            shown.native.post(directive.to_string());
                        }
                    }
                    match handled.effect {
                        Some(Effect::OpenLink(link)) => open_url(cx, &link),
                        Some(Effect::Failed) => return false,
                        _ => {}
                    }
                    true
                });
                match alive {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(_) => return,
                }
            }
            // The web view is gone although nobody left the page, or the page cannot work here.
            cx.update(|cx| app.update(cx, |state, cx| state.give_app_page_to_browser(id, cx)));
        });
        self.shown = Some(Shown {
            id,
            native,
            _messages: task,
        });
    }

    fn title(&self, open: &AppPage, cx: &App) -> Div {
        let page = open.page.as_ref();
        let name = page.map(|page| page.name.clone()).unwrap_or_default();
        let link = open.link.url.clone();
        h_flex()
            .h(px(TITLE_BAR))
            .flex_none()
            .px(px(TITLE_PADDING))
            .gap(px(12.))
            .items_center()
            .children(page.map(|page| {
                let directory = &self.app.read(cx).directory;
                app_picture(directory, &page.name, page.icon.as_deref(), ICON_SIZE)
            }))
            .child(
                div()
                    .id("app-page-name")
                    .heading_reading(name.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(NAME_SIZE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(name),
            )
            .child(
                bar_button(
                    "app-page-in-browser",
                    IconName::ExternalLink,
                    tr("common.open_in_browser"),
                )
                .on_click(move |_, _, cx| open_url(cx, &link)),
            )
    }
}

/// The icon of an app, or the initials of its name until it is there.
pub fn app_picture(directory: &Directory, name: &str, url: Option<&str>, size: f32) -> AnyElement {
    let (name, radius) = (name.to_owned(), (size / 5.).round());
    let initials = move || square_avatar(&name, &name, size, radius).into_any_element();
    let source: Option<ImageSource> = url.and_then(|url| {
        if teams_core::is_account_image_url(url) {
            Some(directory.image(url)?.path.clone().into())
        } else {
            Some(url.to_owned().into())
        }
    });
    let Some(source) = source else {
        return initials();
    };
    div()
        .size(px(size))
        .flex_none()
        .rounded(px(radius))
        .overflow_hidden()
        .child(
            img(source)
                .size_full()
                .object_fit(ObjectFit::Cover)
                .with_loading(initials.clone())
                .with_fallback(initials),
        )
        .into_any_element()
}

fn slot(view: Entity<AppPageView>) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, cx| {
            let covers = window.blocking_bounds_over(&hitbox);
            let visible = !covers
                .iter()
                .any(|cover| cover.intersect(&bounds) == bounds);
            if let Some(shown) = &view.read(cx).shown {
                let scale = window.scale_factor();
                shown.native.place(bounds, &covers, scale, visible);
            }
        },
    )
    .absolute()
    .inset_0()
}

impl Render for AppPageView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync(window, cx);
        let Some(open) = self.app.read(cx).app_page.clone() else {
            return div().into_any_element();
        };
        let body = div().relative().flex_1().min_h_0().w_full();
        let body = if open.page.is_some() {
            body.child(slot(cx.entity()))
        } else {
            body.flex()
                .items_center()
                .justify_center()
                .child(spinner(28.))
        };
        v_flex()
            .debug_selector(|| "shell/islands/main/app-page".into())
            .flex_1()
            .min_w_0()
            .h_full()
            .rounded(px(10.))
            .bg(theme::surface())
            .overflow_hidden()
            .child(self.title(&open, cx))
            .child(div().w_full().h(px(1.)).flex_none().bg(theme::border()))
            .child(body)
            .into_any_element()
    }
}
