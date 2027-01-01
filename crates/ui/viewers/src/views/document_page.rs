//! An Office file or PDF in place of the chat list and the conversation, as in Teams: SharePoint's
//! own page in a web view, and a bar above it with Close.

use std::sync::Arc;

use app_base::open_link::{desktop_app_opens_links, office_app_url, open_url};
use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use state::immersive_reader::ReaderEvent;

use super::file_badge::{file_badge, kind_description};
use super::widgets::icon;
use crate::app_state::AppState;
use crate::documents::{OpenDocument, OpenPage};
use crate::i18n::tr;
use crate::theme;
use crate::web_embed::Native;

const DOCUMENT_TAG: &str = "shell/islands/main/document";
const BAR_HEIGHT: f32 = 44.;
const BAR_PADDING: f32 = 12.;
const BADGE_SIZE: f32 = 28.;
const BUTTON_HEIGHT: f32 = 28.;

struct Shown {
    page: OpenPage,
    /// `None` in demo mode, which has no file to show.
    native: Option<Native>,
    _new_windows: Task<()>,
}

pub struct DocumentPage {
    app: Entity<AppState>,
    shown: Option<Shown>,
    _app_changes: Subscription,
}

impl DocumentPage {
    pub fn new(app: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        // The main window may already draw another organization, so `sync` would not run.
        let changes = cx.observe(&app, |this, app, cx| {
            if app.read(cx).document.is_none() {
                this.close(cx);
            }
        });
        DocumentPage {
            app,
            shown: None,
            _app_changes: changes,
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if let Some(shown) = self.shown.take() {
            if let Some(native) = shown.native {
                native.close();
            }
            cx.notify();
        }
    }

    /// Follows the document of the app state. Called while the main window draws.
    pub fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.app.read(cx).document.clone();
        if self.shown.as_ref().map(|shown| &shown.page) == wanted.as_ref() {
            return;
        }
        self.close(cx);
        let document = match wanted {
            Some(OpenPage::File(document)) => document,
            Some(OpenPage::Reader(html)) => {
                self.show_reader(html, window, cx);
                return;
            }
            None => return,
        };
        if self.app.read(cx).mode.demo {
            self.shown = Some(Shown {
                page: OpenPage::File(document),
                native: None,
                _new_windows: Task::ready(()),
            });
            return;
        }
        let profile = self.app.read(cx).web_pages.clone();
        let opened = profile.and_then(|profile| Native::open(&profile, &document.page_url, window));
        let Some((native, mut new_windows)) = opened else {
            let app = self.app.clone();
            cx.defer(move |cx| give_to_browser(&app, &document, cx));
            return;
        };
        let (app, opened) = (self.app.clone(), document.clone());
        let task = cx.spawn(async move |_, cx| {
            while let Some(target) = new_windows.recv().await {
                cx.update(|cx| open_url(cx, &target));
            }
            // The web view is gone although nobody closed the page.
            cx.update(|cx| give_to_browser(&app, &opened, cx));
        });
        self.shown = Some(Shown {
            page: OpenPage::File(document),
            native: Some(native),
            _new_windows: task,
        });
    }

    fn show_reader(&mut self, html: Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        let page = OpenPage::Reader(html.clone());
        let app = self.app.clone();
        let profile = app.read(cx).web_pages.clone();
        let opened =
            profile.and_then(|profile| Native::open_hosted(&profile, html.to_string(), window));
        let Some((native, mut messages)) = opened else {
            cx.defer(move |cx| end_reader(&app, &page, ReaderEvent::Failed, cx));
            return;
        };
        let shown = page.clone();
        let task = cx.spawn(async move |_, cx| {
            // The web view can also go away although nobody closed the page.
            let mut end = ReaderEvent::Failed;
            while let Some(raw) = messages.recv().await {
                match ReaderEvent::parse(&raw) {
                    Some(ReaderEvent::Link(url)) => cx.update(|cx| open_url(cx, &url)),
                    Some(event) => {
                        end = event;
                        break;
                    }
                    None => {}
                }
            }
            cx.update(|cx| end_reader(&app, &shown, end, cx));
        });
        self.shown = Some(Shown {
            page,
            native: Some(native),
            _new_windows: task,
        });
    }

    fn bar(&self, document: &OpenDocument) -> Div {
        let name = document
            .name
            .clone()
            .unwrap_or_else(|| kind_description(document.kind));
        let app_url = office_app_url(&document.web_url).filter(|_| desktop_app_opens_links());
        let web_url = document.web_url.clone();
        let app = self.app.clone();
        h_flex()
            .h(px(BAR_HEIGHT))
            .flex_none()
            .px(px(BAR_PADDING))
            .gap(px(8.))
            .items_center()
            .child(file_badge(document.kind, BADGE_SIZE))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::text_body())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(name),
            )
            .children(app_url.map(|url| {
                bar_button(
                    "document-in-app",
                    IconName::AppWindow,
                    tr("common.open_in_app"),
                )
                .on_click(move |_, _, cx| open_url(cx, &url))
            }))
            .child(
                bar_button(
                    "document-in-browser",
                    IconName::ExternalLink,
                    tr("common.open_in_browser"),
                )
                .on_click(move |_, _, cx| open_url(cx, &web_url)),
            )
            .child(
                bar_button("document-close", IconName::X, tr("common.close"))
                    .on_click(move |_, _, cx| app.update(cx, |state, cx| state.close_document(cx))),
            )
    }
}

/// Shows the document in the browser when it is still the open one.
fn give_to_browser(app: &Entity<AppState>, document: &OpenDocument, cx: &mut App) {
    let open = app.read(cx).document.as_ref();
    if !matches!(open, Some(OpenPage::File(open)) if open == document) {
        return;
    }
    app.update(cx, |state, cx| state.close_document(cx));
    open_url(cx, &document.web_url);
}

fn end_reader(app: &Entity<AppState>, page: &OpenPage, event: ReaderEvent, cx: &mut App) {
    if app.read(cx).document.as_ref() != Some(page) {
        return;
    }
    app.update(cx, |state, cx| match event {
        ReaderEvent::Exit => state.close_document(cx),
        ReaderEvent::Failed => state.immersive_reader_failed(cx),
        ReaderEvent::Link(_) => {}
    });
}

pub(super) fn bar_button(id: &'static str, symbol: IconName, label: String) -> Stateful<Div> {
    h_flex()
        .id(id)
        .debug_selector(move || id.into())
        .h(px(BUTTON_HEIGHT))
        .flex_none()
        .px(px(10.))
        .gap(px(6.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .text_size(theme::text_label())
        .text_color(theme::text_soft())
        .hover(|button| button.bg(theme::row_hover()))
        .child(icon(symbol, 14., theme::text_muted()))
        .child(label)
}

/// The web view is a window of its own above the app, so what the app draws over the page is cut
/// out of it.
fn slot(page: Entity<DocumentPage>) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, cx| {
            let covers = window.blocking_bounds_over(&hitbox);
            let visible = !covers
                .iter()
                .any(|cover| cover.intersect(&bounds) == bounds);
            if let Some(native) = page
                .read(cx)
                .shown
                .as_ref()
                .and_then(|it| it.native.as_ref())
            {
                native.place(bounds, &covers, window.scale_factor(), visible);
            }
        },
    )
    .absolute()
    .inset_0()
}

impl Render for DocumentPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shown) = &self.shown else {
            return div().into_any_element();
        };
        // The reader brings its own way back, as in Teams.
        let bar = match &shown.page {
            OpenPage::File(document) => Some(self.bar(document)),
            OpenPage::Reader(_) => None,
        };
        v_flex()
            .debug_selector(|| DOCUMENT_TAG.into())
            .flex_1()
            .min_w_0()
            .h_full()
            .rounded(px(10.))
            .bg(theme::surface())
            .overflow_hidden()
            .children(bar.map(|bar| {
                v_flex()
                    .flex_none()
                    .child(bar)
                    .child(div().w_full().h(px(1.)).bg(theme::border()))
            }))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(slot(cx.entity())),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui_kit::{
        Bounds, Context, HitboxBehavior, InteractiveElement as _, IntoElement, ParentElement as _,
        Pixels, Render, Styled as _, TestAppContext, Window, canvas, deferred, div, point, px,
        size,
    };

    struct Covered(Rc<RefCell<Vec<Bounds<Pixels>>>>);

    impl Render for Covered {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let found = self.0.clone();
            let page = canvas(
                |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                move |_, hitbox, window, _| {
                    *found.borrow_mut() = window.blocking_bounds_over(&hitbox)
                },
            );
            let below = div().absolute().inset_0().occlude();
            let button = div().absolute().size(px(20.)).block_mouse_except_scroll();
            let menu = div().absolute().left(px(350.)).size(px(100.)).occlude();
            div()
                .relative()
                .w(px(400.))
                .h(px(300.))
                .child(below)
                .child(page.absolute().inset_0())
                .child(deferred(menu))
                .child(button)
        }
    }

    #[gpui_kit::test]
    fn only_what_blocks_the_mouse_above_the_page_is_cut_out(cx: &mut TestAppContext) {
        let covers = Rc::new(RefCell::new(Vec::new()));
        let found = covers.clone();
        let (_, cx) = cx.add_window_view(|_, _| Covered(found));
        cx.run_until_parked();
        let menu = Bounds::new(point(px(350.), px(0.)), size(px(50.), px(100.)));
        let button = Bounds::new(point(px(0.), px(0.)), size(px(20.), px(20.)));
        assert_eq!(*covers.borrow(), vec![button, menu]);
    }
}
