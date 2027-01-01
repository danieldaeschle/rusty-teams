//! A Microsoft Whiteboard, ready to draw on: the page that Teams shows in a call and in the chat
//! of a meeting. The page of an app beside a meeting stands in it too.

use std::cell::Cell;
use std::future::Future;

use app_base::open_link::open_url;
use app_base::task_dialog::sdk::{
    self, BoardMessage, Effect, HostContext, LiveShareCall, SetupMessage, StageCall,
};
use app_ui_kit::spinner::spinner;
use gpui_kit::*;
use state::call::board::BoardPage;

use crate::app_state::AppState;
use crate::web_embed::Native;
use crate::{runtime, theme};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebBoardEvent {
    /// The page takes a new address from now on.
    Ready,
    /// The page has made the file of the board.
    Address {
        url: String,
        pass_through: Option<String>,
    },
    /// The page that sets up a new tab told something.
    Setup(SetupMessage),
    /// The page did not start or did not load.
    Failed,
}

struct Shown {
    native: Native,
    bounds: Cell<Bounds<Pixels>>,
    _messages: Task<()>,
}

impl Drop for Shown {
    fn drop(&mut self) {
        self.native.close();
    }
}

pub struct WebBoard {
    app: Entity<AppState>,
    shown: Option<Shown>,
    _opening: Task<()>,
}

impl EventEmitter<WebBoardEvent> for WebBoard {}

impl WebBoard {
    pub fn new(
        app: Entity<AppState>,
        page: impl Future<Output = Option<BoardPage>> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let opening = cx.spawn_in(window, async move |this, cx| {
            let page = runtime::spawn(page).await.ok().flatten();
            this.update_in(cx, |this, window, cx| this.open(page, window, cx))
                .ok();
        });
        WebBoard {
            app,
            shown: None,
            _opening: opening,
        }
    }

    fn open(&mut self, page: Option<BoardPage>, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let profile = self.app.read(cx).web_pages.clone();
        let opened = page.zip(profile).and_then(|(page, profile)| {
            let (native, messages) = Native::open_hosted(&profile, page.html, window)?;
            Some((native, messages, page.context))
        });
        let Some((native, mut messages, context)) = opened else {
            self.fail(cx);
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
                        Some(Effect::Board(message)) => this.on_message(message, cx),
                        Some(Effect::Setup(message)) => cx.emit(WebBoardEvent::Setup(message)),
                        Some(Effect::LiveShare(call)) => this.live_share(&context, call, cx),
                        Some(Effect::Stage(call)) => this.stage(&context, call, cx),
                        Some(Effect::Failed) => this.fail(cx),
                        _ => {}
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
            this.update(cx, |this, cx| this.fail(cx)).ok();
        });
        self.shown = Some(Shown {
            native,
            bounds: Cell::default(),
            _messages: task,
        });
    }

    fn live_share(&mut self, context: &HostContext, call: LiveShareCall, cx: &mut Context<Self>) {
        let asking = (self.app).update(cx, |state, cx| state.answer_live_share(context, call, cx));
        self.pass_on(asking, cx);
    }

    fn stage(&mut self, context: &HostContext, call: StageCall, cx: &mut Context<Self>) {
        let asking = (self.app).update(cx, |state, cx| state.answer_stage_call(context, call, cx));
        self.pass_on(asking, cx);
    }

    fn pass_on(&mut self, asking: Task<impl ToString + 'static>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let answer = asking.await;
            this.update(cx, |this, _| {
                if let Some(shown) = &this.shown {
                    shown.native.post(answer.to_string());
                }
            })
            .ok();
        })
        .detach();
    }

    fn on_message(&mut self, message: BoardMessage, cx: &mut Context<Self>) {
        match message {
            BoardMessage::Ready => cx.emit(WebBoardEvent::Ready),
            BoardMessage::Loaded(true) => {}
            BoardMessage::Loaded(false) => self.fail(cx),
            BoardMessage::Address { url, pass_through } => cx.emit(WebBoardEvent::Address {
                url,
                pass_through: pass_through.map(|data| data.to_string()),
            }),
        }
    }

    fn fail(&mut self, cx: &mut Context<Self>) {
        self.shown = None;
        cx.emit(WebBoardEvent::Failed);
        cx.notify();
    }

    /// Whether the page could be told.
    pub fn change_address(&self, url: &str, pass_through: Option<&str>) -> bool {
        let Some(shown) = &self.shown else {
            return false;
        };
        let change = sdk::board_address_changed(url, pass_through);
        shown.native.post(change.to_string());
        true
    }

    /// Asks the page to save the tab that it sets up.
    pub fn save_tab(&self) {
        if let Some(shown) = &self.shown {
            shown.native.post(sdk::save_tab().to_string());
        }
    }

    /// The web view lies above everything the window draws, so it has to go when something else
    /// stands in its place.
    pub fn hide(&self, window: &Window) {
        if let Some(shown) = &self.shown {
            let scale = window.scale_factor();
            (shown.native).place(shown.bounds.get(), &[], scale, false);
        }
    }
}

fn slot(view: Entity<WebBoard>) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |bounds, hitbox, window, cx| {
            let covers = window.blocking_bounds_over(&hitbox);
            let covered = |cover: &Bounds<Pixels>| cover.intersect(&bounds) == bounds;
            let visible = !covers.iter().any(covered);
            if let Some(shown) = &view.read(cx).shown {
                let scale = window.scale_factor();
                shown.bounds.set(bounds);
                shown.native.place(bounds, &covers, scale, visible);
            }
        },
    )
    .absolute()
    .inset_0()
}

impl Render for WebBoard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = div()
            .debug_selector(|| "web-board".into())
            .relative()
            .size_full()
            .bg(theme::surface());
        if self.shown.is_some() {
            return page.child(slot(cx.entity()));
        }
        page.flex()
            .items_center()
            .justify_center()
            .child(spinner(28.))
    }
}
