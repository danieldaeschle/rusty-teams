use std::collections::HashMap;

use crate::i18n::tr;
use app_ui_kit::layout::ISLAND_GAP;
use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::app_hooks::{PopOutTarget, main_window};
use super::conversation::{ConversationView, hosted_conversation};
use super::image_viewer_host::ImageViewerHost;
use crate::app_state::{AppState, Selection, selection_for_or_store, selection_title};
use crate::theme;
use crate::window_corners::WindowCorners as _;

pub fn pop_in_tooltip() -> String {
    tr("chat_pop_out.pop_in")
}
const CHAT_WINDOW_SIZE: (f32, f32) = (760., 820.);
const CHAT_WINDOW_MIN_SIZE: (f32, f32) = (420., 480.);

#[derive(Default)]
struct ChatPopOuts {
    windows: HashMap<PopOutTarget, AnyWindowHandle>,
    opening: Vec<PopOutTarget>,
}

impl Global for ChatPopOuts {}

pub struct ChatPopOutView {
    conversation: Entity<ConversationView>,
    image_viewer: Entity<ImageViewerHost>,
    focus: FocusHandle,
}

impl ChatPopOutView {
    fn new(
        app: Entity<AppState>,
        target: PopOutTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let handle = window.window_handle();
        window.on_window_should_close(cx, move |_, cx| {
            forget(handle, cx);
            true
        });
        let selection = selection_of(&app, &target.conversation_id, cx);
        let thread_root = target.thread_root;
        let viewer_app = app.clone();
        let conversation =
            cx.new(|cx| ConversationView::popped_out(app, selection, thread_root, window, cx));
        // after the viewer closes, focus comes back here so keys keep working
        let focus = cx.focus_handle();
        let viewer_focus = Some(focus.clone());
        let image_viewer =
            cx.new(|cx| ImageViewerHost::new(viewer_app, viewer_focus, false, window, cx));
        ChatPopOutView {
            conversation,
            image_viewer,
            focus,
        }
    }
}

impl Render for ChatPopOutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("chat-pop-out")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .p(px(ISLAND_GAP))
            .bg(theme::background())
            .window_corners(window, cx)
            .child(hosted_conversation(self.conversation.clone(), cx))
            .child(self.image_viewer.clone())
    }
}

fn forget(handle: AnyWindowHandle, cx: &mut App) {
    if cx.has_global::<ChatPopOuts>() {
        cx.global_mut::<ChatPopOuts>()
            .windows
            .retain(|_, window| *window != handle);
    }
}

pub(super) fn rekey_window(old_id: &str, new_id: &str, cx: &mut App) {
    if cx.has_global::<ChatPopOuts>() {
        let windows = &mut cx.global_mut::<ChatPopOuts>().windows;
        let whole = |id: &str| PopOutTarget {
            conversation_id: id.to_owned(),
            thread_root: None,
        };
        if let Some(handle) = windows.remove(&whole(old_id)) {
            windows.entry(whole(new_id)).or_insert(handle);
        }
    }
}

fn selection_of(app: &Entity<AppState>, conversation_id: &str, cx: &App) -> Selection {
    let state = app.read(cx);
    selection_for_or_store(&state.sidebar, &state.store, conversation_id)
        .unwrap_or_else(|| Selection::Chat(conversation_id.to_owned()))
}

pub fn pop_out(app: &Entity<AppState>, target: &PopOutTarget, cx: &mut App) {
    let pop_outs = cx.default_global::<ChatPopOuts>();
    if pop_outs.opening.contains(target) {
        return;
    }
    if let Some(handle) = pop_outs.windows.get(target).copied() {
        if handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            return;
        }
        cx.global_mut::<ChatPopOuts>().windows.remove(target);
    }
    cx.global_mut::<ChatPopOuts>().opening.push(target.clone());
    let selection = selection_of(app, &target.conversation_id, cx);
    let title = selection_title(&app.read(cx).sidebar, &selection);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(CHAT_WINDOW_SIZE.0), px(CHAT_WINDOW_SIZE.1)),
            cx,
        ))),
        window_min_size: Some(size(px(CHAT_WINDOW_MIN_SIZE.0), px(CHAT_WINDOW_MIN_SIZE.1))),
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let (app, target) = (app.clone(), target.clone());
    // open_window draws right away, and the conversation view reads the app entity while rendering.
    cx.defer(move |cx| {
        let shown = target.clone();
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| ChatPopOutView::new(app, shown, window, cx))
        });
        let pop_outs = cx.global_mut::<ChatPopOuts>();
        pop_outs.opening.retain(|opening| opening != &target);
        if let Ok((handle, _)) = opened {
            pop_outs.windows.insert(target, handle);
        }
    });
}

pub fn return_to_main_window(
    app: &Entity<AppState>,
    selection: Selection,
    thread_root: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    forget(window.window_handle(), cx);
    app.update(cx, |state, cx| match thread_root {
        Some(root) => state.jump_to_message(selection, root, cx),
        None => state.show_conversation(selection, cx),
    });
    if let Some(main_window) = main_window(cx) {
        main_window
            .update(cx, |_, window, _| window.activate_window())
            .ok();
    }
    window.remove_window();
}
