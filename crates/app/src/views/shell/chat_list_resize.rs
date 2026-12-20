use app_ui_kit::layout::{ISLAND_GAP, rail_space};
use gpui_kit::*;

use super::AppShell;
use crate::app_state::AppState;
use crate::chat_list_width::ChatListWidth;
use crate::theme;

pub const CHAT_LIST_HANDLE_TAG: &str = "shell/islands/chat-list-handle";
const HANDLE: &str = "chat-list-handle";

struct ChatListResize;

/// The width while the edge is dragged, for the views that wrap text to it. The app state only
/// gets it on release.
#[derive(Default)]
pub(crate) struct LiveChatListWidth(pub(crate) Option<ChatListWidth>);

impl Global for LiveChatListWidth {}

/// A drag of the list edge in progress.
#[derive(Clone, Copy)]
pub(crate) struct ListDrag {
    start: ChatListWidth,
    pub(crate) width: ChatListWidth,
}

/// The handle in the gap right of the list column. A double click goes back to the default width.
fn handle(app: &Entity<AppState>, rail: f32, list_width: f32) -> AnyElement {
    let app = app.clone();
    div()
        .id(HANDLE)
        .debug_selector(|| CHAT_LIST_HANDLE_TAG.into())
        .group(HANDLE)
        .absolute()
        .top_0()
        .bottom(px(ISLAND_GAP))
        .left(px(rail + list_width))
        .w(px(ISLAND_GAP))
        .flex()
        .justify_center()
        .cursor(CursorStyle::ResizeLeftRight)
        .child(
            div()
                .w(px(2.))
                .h_full()
                .rounded_full()
                .group_hover(HANDLE, |line| line.bg(theme::accent())),
        )
        .on_click(move |event, _, cx| {
            if event.click_count() == 2 {
                app.update(cx, |state, cx| {
                    state.set_chat_list_width(ChatListWidth::default(), cx)
                });
            }
        })
        .on_drag(ChatListResize, |_, _, _, cx| cx.new(|_| EmptyView))
        .into_any_element()
}

impl AppShell {
    /// Lets the user drag the edge between the list column and the main area.
    pub(super) fn resizable_list(
        &self,
        islands: Div,
        rail: f32,
        list_width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        islands
            .relative()
            .child(handle(&self.state, rail, list_width))
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<ChatListResize>, window, cx| {
                    // The button came up where the app could not see it, so the drag is over.
                    if event.event.pressed_button != Some(MouseButton::Left) {
                        cx.stop_active_drag(window);
                        this.end_list_drag(cx);
                        return;
                    }
                    let pointer = f32::from(event.event.position.x - event.bounds.left());
                    let window_width = f32::from(window.viewport_size().width);
                    let width = pointer - rail_space(window_width) - ISLAND_GAP / 2.;
                    let start = this
                        .list_drag
                        .map_or(this.state.read(cx).chat_list_width, |drag| drag.start);
                    let dragged = ChatListWidth::dragged(start, width, window_width);
                    if this.list_drag.map(|drag| drag.width) != Some(dragged) {
                        this.list_drag = Some(ListDrag {
                            start,
                            width: dragged,
                        });
                        cx.set_global(LiveChatListWidth(Some(dragged)));
                        cx.notify();
                    }
                }),
            )
            // The drag ends wherever the button comes up, also over a child that stops the event.
            .capture_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, _, cx| {
                if event.button == MouseButton::Left {
                    this.end_list_drag(cx);
                }
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.end_list_drag(cx)),
            )
    }

    pub(super) fn end_list_drag(&mut self, cx: &mut Context<Self>) {
        if let Some(drag) = self.list_drag.take() {
            cx.set_global(LiveChatListWidth(None));
            self.state
                .update(cx, |state, cx| state.set_chat_list_width(drag.width, cx));
            cx.notify();
        }
    }
}
