use std::collections::HashMap;

use crate::i18n::tr;
use app_ui_kit::layout::ISLAND_GAP;
use gpui_kit::component::v_flex;
use gpui_kit::*;

use super::app_hooks::main_window;
use super::conversation::{ConversationView, hosted_conversation};
use super::image_viewer_host::ImageViewerHost;
use crate::app_state::{AppState, Selection, selection_title};
use crate::theme;
use crate::window_corners::WindowCorners as _;

pub fn pop_in_tooltip() -> String {
    tr("chat_pop_out.pop_in")
}
const CHAT_WINDOW_SIZE: (f32, f32) = (760., 820.);
const CHAT_WINDOW_MIN_SIZE: (f32, f32) = (420., 480.);

#[derive(Default)]
struct ChatPopOuts {
    windows: HashMap<String, AnyWindowHandle>,
    /// The conversation each pop-out shows, so closing it can save and stop its agent chat.
    /// By its window: two can show the same chat once the chat of one gets another id.
    conversations: Vec<(AnyWindowHandle, WeakEntity<ConversationView>)>,
    opening: Vec<String>,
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
        chat_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let handle = window.window_handle();
        window.on_window_should_close(cx, move |_, cx| {
            forget(handle, cx);
            true
        });
        let selection = Selection::Chat(chat_id.clone());
        let viewer_app = app.clone();
        let conversation = cx.new(|cx| ConversationView::popped_out(app, selection, window, cx));
        cx.default_global::<ChatPopOuts>()
            .conversations
            .push((handle, conversation.downgrade()));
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

/// The pop-out behind `handle` is closing: its agent chat saves what streamed so far and stops
/// its agent, as the main window does when the panel closes.
fn forget(handle: AnyWindowHandle, cx: &mut App) {
    if !cx.has_global::<ChatPopOuts>() {
        return;
    }
    let pop_outs = cx.global_mut::<ChatPopOuts>();
    pop_outs.windows.retain(|_, window| *window != handle);
    let conversations: Vec<_> = pop_outs
        .conversations
        .extract_if(.., |(window, _)| *window == handle)
        .map(|(_, conversation)| conversation)
        .collect();
    for conversation in conversations {
        conversation
            .update(cx, |view, cx| view.dispose_agents_chat(cx))
            .ok();
    }
}

pub(super) fn rekey_window(old_id: &str, new_id: &str, cx: &mut App) {
    if cx.has_global::<ChatPopOuts>() {
        let pop_outs = cx.global_mut::<ChatPopOuts>();
        if let Some(handle) = pop_outs.windows.remove(old_id) {
            pop_outs.windows.entry(new_id.to_owned()).or_insert(handle);
        }
    }
}

pub fn pop_out_chat(app: &Entity<AppState>, chat_id: &str, cx: &mut App) {
    let pop_outs = cx.default_global::<ChatPopOuts>();
    if pop_outs.opening.iter().any(|opening| opening == chat_id) {
        return;
    }
    if let Some(handle) = pop_outs.windows.get(chat_id).copied() {
        if handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            return;
        }
        cx.global_mut::<ChatPopOuts>().windows.remove(chat_id);
    }
    cx.global_mut::<ChatPopOuts>()
        .opening
        .push(chat_id.to_owned());
    let title = selection_title(&app.read(cx).sidebar, &Selection::Chat(chat_id.to_owned()));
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
    let (app, chat_id) = (app.clone(), chat_id.to_owned());
    // open_window draws right away, and the conversation view reads the app entity while rendering.
    cx.defer(move |cx| {
        let window_chat_id = chat_id.clone();
        let opened = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| ChatPopOutView::new(app, window_chat_id, window, cx))
        });
        let pop_outs = cx.global_mut::<ChatPopOuts>();
        pop_outs.opening.retain(|opening| opening != &chat_id);
        if let Ok((handle, _)) = opened {
            pop_outs.windows.insert(chat_id, handle);
        }
    });
}

pub fn return_to_main_window(
    app: &Entity<AppState>,
    chat_id: &str,
    window: &mut Window,
    cx: &mut App,
) {
    forget(window.window_handle(), cx);
    let selection = Selection::Chat(chat_id.to_owned());
    app.update(cx, |state, cx| state.select(selection, cx));
    if let Some(main_window) = main_window(cx) {
        main_window
            .update(cx, |_, window, _| window.activate_window())
            .ok();
    }
    window.remove_window();
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AnyWindowHandle, App, AppContext as _, TestAppContext, WindowOptions};

    use super::{ChatPopOutView, ChatPopOuts, forget, rekey_window};
    use crate::app_state::{AppState, Mode};

    #[gpui_kit::test]
    fn two_pop_outs_that_end_up_with_the_same_chat_each_close_their_own_conversation(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, Mode::default())));
        let open = |chat_id: &str| {
            let (app, chat_id) = (app.clone(), chat_id.to_owned());
            cx.update(|cx| {
                let id = chat_id.clone();
                let handle = cx
                    .open_window(WindowOptions::default(), move |window, cx| {
                        cx.new(|cx| ChatPopOutView::new(app, id, window, cx))
                    })
                    .unwrap()
                    .into();
                cx.global_mut::<ChatPopOuts>()
                    .windows
                    .insert(chat_id, handle);
                handle
            })
        };
        let (draft, chat): (AnyWindowHandle, AnyWindowHandle) = (open("draft"), open("chat"));
        cx.update(|cx| {
            let shown = |cx: &App| -> Vec<AnyWindowHandle> {
                let pop_outs = cx.global::<ChatPopOuts>();
                pop_outs.conversations.iter().map(|it| it.0).collect()
            };
            rekey_window("draft", "chat", cx);
            assert_eq!(cx.global::<ChatPopOuts>().windows.get("chat"), Some(&chat));
            assert_eq!(shown(cx), [draft, chat]);
            forget(draft, cx);
            assert_eq!(shown(cx), [chat]);
            assert_eq!(cx.global::<ChatPopOuts>().windows.get("chat"), Some(&chat));
            forget(chat, cx);
            assert!(shown(cx).is_empty());
        });
    }
}
