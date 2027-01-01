use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use chatsvc::DialogLength;
use gpui_kit::*;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;
use webview::{
    DialogEvent, DialogHandle, DialogMode, DialogSpec, EmbedBounds, EmbedEvent, EmbedSpec,
    MainEmbed, NEW_WINDOW_KIND, WebViewTransport,
};

use super::sdk::{self, Effect, HostContext, HostPage};
use super::{UrlDialog, UrlDialogFrame, UrlDialogNext, fetch_identity};
use crate::app_state::AppState;
use crate::backend::Engine;
use crate::card_actions::CardTask;
use crate::{notify, theme};

static NEXT_DIALOG: AtomicU64 = AtomicU64::new(1);
/// The separate window, used when the page cannot be drawn in the main window, sizes
/// small/medium/large against a typical window.
const WINDOW_FALLBACK_AREA: (f32, f32) = (1280., 800.);

fn fallback_width(width: DialogLength) -> u32 {
    width.width_in(WINDOW_FALLBACK_AREA.0) as u32
}

fn fallback_height(height: DialogLength) -> u32 {
    height.height_in(WINDOW_FALLBACK_AREA.1) as u32
}

/// The page of the open URL dialog, placed where the main window draws the dialog's body.
#[derive(Default)]
struct OpenEmbed {
    dialog: Option<(u64, MainEmbed)>,
    placed: Cell<Option<(EmbedBounds, bool)>>,
    cut: RefCell<Vec<EmbedBounds>>,
}

impl Global for OpenEmbed {}

/// Where the dialog's page is: the main window passes its body bounds every frame.
pub fn place(
    id: u64,
    bounds: Bounds<Pixels>,
    covers: &[Bounds<Pixels>],
    scale: f32,
    visible: bool,
    cx: &App,
) {
    let Some(open) = cx.try_global::<OpenEmbed>() else {
        return;
    };
    let Some((_, embed)) = open.dialog.as_ref().filter(|(open_id, _)| *open_id == id) else {
        return;
    };
    let physical = |part: Bounds<Pixels>| {
        EmbedBounds::from_logical(
            f32::from(part.origin.x),
            f32::from(part.origin.y),
            f32::from(part.size.width),
            f32::from(part.size.height),
            scale,
        )
    };
    let cut: Vec<EmbedBounds> = covers.iter().map(|part| physical(*part)).collect();
    if *open.cut.borrow() != cut {
        embed.set_cutouts(cut.clone());
        *open.cut.borrow_mut() = cut;
    }
    let placement = (physical(bounds), visible);
    if open.placed.get() != Some(placement) {
        open.placed.set(Some(placement));
        embed.place(placement.0, placement.1);
    }
}

pub(crate) fn close_embed(id: u64, cx: &mut App) {
    if !cx.has_global::<OpenEmbed>() {
        return;
    }
    let open = cx.global_mut::<OpenEmbed>();
    if open
        .dialog
        .as_ref()
        .is_some_and(|(open_id, _)| *open_id == id)
        && let Some((_, embed)) = open.dialog.take()
    {
        open.placed.set(None);
        open.cut.borrow_mut().clear();
        embed.close();
    }
}

pub fn open(
    dialog: UrlDialog,
    host: Option<Arc<WebViewTransport>>,
    engine: Option<Arc<Engine>>,
    window: Option<AnyWindowHandle>,
    state: Entity<AppState>,
    cx: &mut App,
) {
    // `state` is the org whose bot opened the dialog, not the org shown now: its frame, its
    // `shown` check and its submits all belong to that org. It is being updated while this runs,
    // so the caller also hands in the shell's window.
    // The shell draws the frame, so the page belongs in the shell's window, not a pop-out.
    let owner = window
        .or_else(|| cx.active_window())
        .and_then(|window| {
            window
                .update(cx, |_, window, _| notify::native_handle(window))
                .ok()
        })
        .flatten();
    cx.spawn(async move |cx| run(host, dialog, state, engine, owner, cx).await)
        .detach();
}

async fn run(
    host: Option<Arc<WebViewTransport>>,
    dialog: UrlDialog,
    state: Entity<AppState>,
    engine: Option<Arc<Engine>>,
    owner: Option<isize>,
    cx: &mut AsyncApp,
) {
    let identity = fetch_identity(engine).await;
    let context = HostContext {
        user_id: identity.user_id,
        user_display_name: identity.display_name,
        tenant_id: identity.tenant_id,
        conversation_id: dialog.scope.conversation_id.clone(),
        app_id: dialog.app_id.clone(),
        session_id: uuid::Uuid::new_v4().to_string(),
        dark: true,
        web_application_resource: dialog.web_application_resource.clone(),
        page_host: None,
        tab: None,
        sub_entity_id: None,
        in_meeting: false,
        on_stage: false,
        meeting: Default::default(),
        live_share: false,
        may_go_on_stage: false,
        sets_up_tab: false,
    };
    let page_html = HostPage {
        task_url: &dialog.url,
        background: theme::background_hex(),
        token_acquirer_script: &session::token_acquirer_script(),
    }
    .html();
    let embedded = owner.and_then(|owner| {
        cx.update(|cx| open_in_window(&dialog, owner, page_html.clone(), &state, cx))
    });
    if let Some((id, embed, events)) = embedded {
        let sink = Sink::Embed { id, embed };
        let started_or_dismissed = run_embedded(&sink, events, &dialog, &context, &state, cx).await;
        // WebView2 that fails to start ends the page before it ever loads: the user did not close
        // the dialog, so it opens in a window of its own instead of vanishing.
        let still_open = cx.update(|cx| {
            state
                .read(cx)
                .url_dialog
                .as_ref()
                .is_some_and(|frame| frame.id == id)
        });
        sink.close(&state, cx);
        if started_or_dismissed || !still_open {
            return;
        }
        state.read_with(cx, |state, _| {
            state
                .diagnostics
                .record("task dialog: the page did not start in the main window")
        });
    }
    // The separate window needs the sign-in host; without it the page opens in the browser.
    let Some(host) = host else {
        cx.update(|cx| app_base::open_link::open_url(cx, &dialog.fallback_url));
        return;
    };
    let (handle, events) = host.open_dialog(DialogSpec {
        mode: DialogMode::Hosted,
        title: dialog.title.clone(),
        width: fallback_width(dialog.width),
        height: fallback_height(dialog.height),
        background: theme::background_hex(),
        owner,
        page_url: sdk::host_page_url(),
        page_html,
    });
    run_window(&Sink::Window(handle), events, &dialog, &context, &state, cx).await;
}

/// Draws the dialog in the main window like Teams: the shell paints the frame, the page is an embed.
fn open_in_window(
    dialog: &UrlDialog,
    owner: isize,
    page_html: String,
    state: &Entity<AppState>,
    cx: &mut App,
) -> Option<(u64, MainEmbed, UnboundedReceiver<EmbedEvent>)> {
    // An answer that arrives after the user switched orgs must not draw over the other org.
    if !state.read(cx).shown {
        return None;
    }
    let profile = state.read(cx).web_pages.clone()?;
    let host = webview::embed_host(&profile.user_data_folder, profile.os_sso);
    let (embed, events) = host.open(EmbedSpec {
        parent: owner,
        url: sdk::host_page_url(),
        background: theme::background_hex(),
        page_html: Some(page_html),
    })?;
    let id = NEXT_DIALOG.fetch_add(1, Ordering::Relaxed);
    state.update(cx, |state, cx| state.close_url_dialog(cx));
    let open = cx.default_global::<OpenEmbed>();
    // One page at a time, whichever org opened the one before.
    if let Some((_, previous)) = open.dialog.replace((id, embed.clone())) {
        previous.close();
    }
    open.placed.set(None);
    open.cut.borrow_mut().clear();
    state.update(cx, |state, cx| {
        state.url_dialog = Some(UrlDialogFrame {
            id,
            app_name: dialog.app_name.clone(),
            app_icon: dialog.app_icon.clone(),
            title: dialog.title.clone(),
            width: dialog.width,
            height: dialog.height,
        });
        // An app icon on Teams' own picture store (AMS) answers only with the account's token.
        if let Some(icon) = dialog
            .app_icon
            .as_deref()
            .filter(|icon| teams_core::is_account_image_url(icon))
            .filter(|icon| state.directory.image(icon).is_none())
        {
            state.request_images(vec![crate::data::card_image(icon)], cx);
        }
        cx.emit(crate::app_state::AppEvent::TaskDialog);
        cx.notify();
    });
    Some((id, embed, events))
}

/// False only when the page ended before it ever loaded, which is WebView2 failing to start: the
/// caller then opens the dialog another way. Escape and the page's own close are the user's choice.
async fn run_embedded(
    sink: &Sink,
    mut events: UnboundedReceiver<EmbedEvent>,
    dialog: &UrlDialog,
    context: &HostContext,
    state: &Entity<AppState>,
    cx: &mut AsyncApp,
) -> bool {
    let mut loaded = false;
    while let Some(event) = events.recv().await {
        let raw = match event {
            EmbedEvent::Message(raw) => raw,
            EmbedEvent::NewWindow(url) => json!({"kind": NEW_WINDOW_KIND, "url": url}).to_string(),
            EmbedEvent::Loaded => {
                // Each page the dialog loads takes the keyboard, as in Teams.
                if let Sink::Embed { embed, .. } = sink {
                    embed.focus();
                }
                loaded = true;
                continue;
            }
            EmbedEvent::Navigated(_) => continue,
            EmbedEvent::Escape => return true,
            EmbedEvent::Closed => return loaded,
        };
        if handle_message(&raw, sink, dialog, context, state, cx).await {
            return true;
        }
    }
    loaded
}

async fn run_window(
    sink: &Sink,
    mut events: UnboundedReceiver<DialogEvent>,
    dialog: &UrlDialog,
    context: &HostContext,
    state: &Entity<AppState>,
    cx: &mut AsyncApp,
) {
    while let Some(DialogEvent::Message(raw)) = events.recv().await {
        handle_message(&raw, sink, dialog, context, state, cx).await;
    }
}

/// True once the dialog closed itself.
async fn handle_message(
    raw: &str,
    sink: &Sink,
    dialog: &UrlDialog,
    context: &HostContext,
    state: &Entity<AppState>,
    cx: &mut AsyncApp,
) -> bool {
    let handled = sdk::handle(raw, context);
    for directive in &handled.directives {
        sink.post(directive.to_string());
    }
    match handled.effect {
        Some(effect) => apply(effect, dialog, state, sink, cx).await,
        None => false,
    }
}

/// The open dialog: a page in the main window, or the separate window when it cannot be embedded.
enum Sink {
    Embed { id: u64, embed: MainEmbed },
    Window(DialogHandle),
}

impl Sink {
    fn post(&self, json: String) {
        match self {
            Sink::Embed { embed, .. } => embed.post(json),
            Sink::Window(handle) => handle.post(json),
        }
    }

    fn resize(
        &self,
        width: Option<DialogLength>,
        height: Option<DialogLength>,
        state: &Entity<AppState>,
        cx: &mut AsyncApp,
    ) {
        match self {
            Sink::Embed { id, .. } => {
                let id = *id;
                cx.update(|cx| {
                    state.update(cx, |state, cx| {
                        if let Some(frame) =
                            state.url_dialog.as_mut().filter(|frame| frame.id == id)
                        {
                            frame.width = width.unwrap_or(frame.width);
                            frame.height = height.unwrap_or(frame.height);
                            cx.emit(crate::app_state::AppEvent::TaskDialog);
                            cx.notify();
                        }
                    })
                });
            }
            Sink::Window(handle) => {
                handle.resize(width.map(fallback_width), height.map(fallback_height));
            }
        }
    }

    fn close(&self, state: &Entity<AppState>, cx: &mut AsyncApp) {
        match self {
            Sink::Embed { id, embed } => {
                // The page goes even when the frame already went with another org.
                embed.close();
                let id = *id;
                cx.update(|cx| {
                    state.update(cx, |state, cx| {
                        if state
                            .url_dialog
                            .as_ref()
                            .is_some_and(|frame| frame.id == id)
                        {
                            state.close_url_dialog(cx);
                        }
                    })
                });
            }
            Sink::Window(handle) => handle.close(),
        }
    }
}

/// True once the dialog closed itself.
async fn apply(
    effect: Effect,
    dialog: &UrlDialog,
    state: &Entity<AppState>,
    sink: &Sink,
    cx: &mut AsyncApp,
) -> bool {
    match effect {
        Effect::Resize { width, height } => sink.resize(
            width.map(DialogLength::Pixels),
            height.map(DialogLength::Pixels),
            state,
            cx,
        ),
        // Only other pages say that, no dialogs.
        Effect::Board(_)
        | Effect::Setup(_)
        | Effect::LiveShare(_)
        | Effect::Stage(_)
        | Effect::Failed => {}
        Effect::OpenLink(link) => {
            cx.update(|cx| app_base::open_link::open_url(cx, &link));
        }
        Effect::Submit(result) => {
            let scope = dialog.scope.clone();
            let recipient = dialog.recipient.clone();
            let task = CardTask::of_dialog(dialog.purpose.clone(), result);
            let next = state
                .update(cx, |state, cx| {
                    state.submit_url_dialog(scope, recipient, task, cx)
                })
                .await;
            match next {
                UrlDialogNext::Close => {
                    sink.close(state, cx);
                    return true;
                }
                UrlDialogNext::Navigate { url, .. }
                    if !chatsvc::cards::task_url_allowed(&dialog.valid_domains, &url) =>
                {
                    state.read_with(cx, |state, _| {
                        state
                            .diagnostics
                            .record("task dialog: refused a url outside the app's domains")
                    });
                    sink.close(state, cx);
                    return true;
                }
                UrlDialogNext::Navigate { url, width, height } => {
                    sink.resize(Some(width), Some(height), state, cx);
                    sink.post(json!({"kind": "load", "url": url}).to_string());
                }
            }
        }
    }
    false
}
