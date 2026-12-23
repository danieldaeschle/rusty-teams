//! Where a chat dragged onto another chat lands: a line above or below that row.

use gpui_kit::*;

use super::{DraggedChat, SidebarView};
use crate::data::{DropEdge, is_pending_folder};
use crate::sidebar_model::ChatItem;
use crate::theme;

const DROP_LINE_HEIGHT: f32 = 2.;
const DROP_LINE_INSET: f32 = 8.;
/// The side margin `channel_row` keeps inside the full-width drop zone around it.
const CHANNEL_ROW_MARGIN: f32 = 6.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChatDropSpot {
    target_id: String,
    edge: DropEdge,
}

pub(super) fn reorder_folder(item: &ChatItem) -> Option<String> {
    item.folder_id
        .clone()
        .filter(|folder_id| !is_pending_folder(folder_id))
}

/// The upper half of a row drops above it, the lower half below it.
fn drop_edge_at(row_bounds: Bounds<Pixels>, pointer_y: Pixels) -> DropEdge {
    if pointer_y < row_bounds.center().y {
        DropEdge::Above
    } else {
        DropEdge::Below
    }
}

/// The spot under the pointer, if it is over the visible part of another chat's row.
fn spot_over_row(
    target_id: &str,
    dragged_id: &str,
    row_bounds: Bounds<Pixels>,
    visible_list: Bounds<Pixels>,
    pointer: Point<Pixels>,
) -> Option<ChatDropSpot> {
    let is_over_row = row_bounds.contains(&pointer) && visible_list.contains(&pointer);
    (is_over_row && target_id != dragged_id).then(|| ChatDropSpot {
        target_id: target_id.to_owned(),
        edge: drop_edge_at(row_bounds, pointer.y),
    })
}

impl SidebarView {
    pub(super) fn with_chat_drop_zone(
        row: Stateful<Div>,
        item: &ChatItem,
        folder_id: String,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        // Teams reorders only under Custom; elsewhere the chat just joins the section.
        if !item.reorderable {
            return row
                .drag_over::<DraggedChat>(|style, _, _, _| style.bg(theme::drop_background()))
                .on_drop(cx.listener(move |this, dragged: &DraggedChat, _, cx| {
                    if dragged.folder_id.as_ref() == Some(&folder_id) {
                        return;
                    }
                    this.state.update(cx, |state, cx| {
                        state.move_chat(&dragged.id, Some(&folder_id), cx)
                    });
                }));
        }
        let target_id = item.id.as_str();
        let (move_target, drop_target) = (target_id.to_owned(), target_id.to_owned());
        row.on_drag_move(
            cx.listener(move |this, event: &DragMoveEvent<DraggedChat>, _, cx| {
                this.track_chat_drop(&move_target, event, cx)
            }),
        )
        .on_drop(cx.listener(move |this, dragged: &DraggedChat, _, cx| {
            this.drop_chat(&dragged.id, &drop_target, &folder_id, cx)
        }))
    }

    /// Lets chats be dropped beside a channel kept in a chat section, such as Favorites.
    pub(super) fn with_channel_drop_zone(
        &self,
        row: AnyElement,
        item: &ChatItem,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(folder_id) = reorder_folder(item) else {
            return row;
        };
        let zone = div()
            .id(SharedString::from(format!("channel-drop-{}", item.id)))
            .relative();
        Self::with_chat_drop_zone(zone, item, folder_id, cx)
            .child(row)
            .children(self.drop_line(&item.id, DROP_LINE_INSET + CHANNEL_ROW_MARGIN, cx))
            .into_any_element()
    }

    pub(super) fn chat_drop_line(&self, row_id: &str, cx: &App) -> Option<Div> {
        self.drop_line(row_id, DROP_LINE_INSET, cx)
    }

    fn drop_line(&self, row_id: &str, side_inset: f32, cx: &App) -> Option<Div> {
        let spot = self
            .chat_drop
            .as_ref()
            .filter(|spot| spot.target_id == row_id && cx.has_active_drag())?;
        let line = div()
            .absolute()
            .left(px(side_inset))
            .right(px(side_inset))
            .h(px(DROP_LINE_HEIGHT))
            .rounded_full()
            .bg(theme::accent());
        Some(match spot.edge {
            DropEdge::Above => line.top_0(),
            DropEdge::Below => line.bottom_0(),
        })
    }

    /// A drag cancelled or ended outside the rows leaves no line for the next drag.
    pub(super) fn forget_ended_chat_drop(&mut self, cx: &App) {
        if !cx.has_active_drag() {
            self.chat_drop = None;
        }
    }

    /// Scrolling moves the rows without a mouse move, so the shown spot is out of date.
    pub(super) fn forget_chat_drop_on_scroll(&mut self, cx: &mut Context<Self>) {
        if self.chat_drop.take().is_some() {
            cx.notify();
        }
    }

    fn track_chat_drop(
        &mut self,
        target_id: &str,
        event: &DragMoveEvent<DraggedChat>,
        cx: &mut Context<Self>,
    ) {
        let dragged_id = &event.drag(cx).id;
        let visible_list = self.chats_scroll.bounds();
        let spot = spot_over_row(
            target_id,
            dragged_id,
            event.bounds,
            visible_list,
            event.event.position,
        );
        let shows_this_row = self
            .chat_drop
            .as_ref()
            .is_some_and(|shown| shown.target_id == target_id);
        if (spot.is_some() || shows_this_row) && self.chat_drop != spot {
            self.chat_drop = spot;
            cx.notify();
        }
    }

    /// Drops on the shown side; a quick flick that showed no line keeps the drag direction.
    fn drop_chat(
        &mut self,
        chat_id: &str,
        target_id: &str,
        folder_id: &str,
        cx: &mut Context<Self>,
    ) {
        let shown_edge = self
            .chat_drop
            .take()
            .filter(|spot| spot.target_id == target_id)
            .map(|spot| spot.edge);
        cx.notify();
        self.state.update(cx, |state, cx| {
            let edge = shown_edge.unwrap_or_else(|| {
                state
                    .directory
                    .edge_from_drag_direction(folder_id, chat_id, target_id)
            });
            state.drop_chat_on(chat_id, target_id, edge, folder_id, cx)
        });
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, Pixels, point, px, size};

    use super::{ChatDropSpot, DropEdge, drop_edge_at, spot_over_row};

    fn row() -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(100.)), size(px(240.), px(56.)))
    }

    fn whole_list() -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(0.)), size(px(240.), px(800.)))
    }

    fn spot(edge: DropEdge) -> Option<ChatDropSpot> {
        Some(ChatDropSpot {
            target_id: "b".to_owned(),
            edge,
        })
    }

    #[test]
    fn the_upper_half_of_a_row_drops_above_and_the_lower_half_below() {
        assert_eq!(drop_edge_at(row(), px(101.)), DropEdge::Above);
        assert_eq!(drop_edge_at(row(), px(127.)), DropEdge::Above);
        assert_eq!(drop_edge_at(row(), px(128.)), DropEdge::Below);
        assert_eq!(drop_edge_at(row(), px(155.)), DropEdge::Below);
    }

    #[test]
    fn a_spot_shows_only_over_the_visible_part_of_another_chat() {
        let at = |y: f32| point(px(20.), px(y));
        let list = whole_list();
        assert_eq!(
            spot_over_row("b", "a", row(), list, at(110.)),
            spot(DropEdge::Above)
        );
        assert_eq!(
            spot_over_row("b", "a", row(), list, at(150.)),
            spot(DropEdge::Below)
        );
        assert_eq!(spot_over_row("b", "b", row(), list, at(110.)), None);
        assert_eq!(spot_over_row("b", "a", row(), list, at(170.)), None);
        let list_below_header = Bounds::new(point(px(0.), px(140.)), size(px(240.), px(660.)));
        assert_eq!(
            spot_over_row("b", "a", row(), list_below_header, at(130.)),
            None
        );
        assert_eq!(
            spot_over_row("b", "a", row(), list_below_header, at(150.)),
            spot(DropEdge::Below)
        );
    }
}
