//! What the pictures and the emoji of the dialog have in common.

use std::ops::Range;
use std::sync::Arc;

use app_ui_kit::list_cursor::RING_WIDTH;
use app_ui_kit::spoken::SpokenControl as _;
use futures_util::AsyncReadExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::http_client::HttpClient;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::MAX_GROUP_PICTURE_BYTES;

use crate::theme;

pub(super) const TILE_SIZE: f32 = 48.;

pub(super) async fn download(client: Arc<dyn HttpClient>, url: String) -> Option<Vec<u8>> {
    let mut response = client.get(&url, ().into(), true).await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    let mut limited = response.body_mut().take(MAX_GROUP_PICTURE_BYTES as u64 + 1);
    limited.read_to_end(&mut body).await.ok()?;
    (body.len() <= MAX_GROUP_PICTURE_BYTES).then_some(body)
}

pub(super) fn tile() -> Div {
    h_flex()
        .size(px(TILE_SIZE))
        .flex_none()
        .justify_center()
        .rounded_full()
}

pub(super) struct TileState {
    pub(super) name: String,
    pub(super) chosen: bool,
    pub(super) focus: FocusHandle,
    /// The grid has one Tab stop.
    pub(super) is_stop: bool,
}

pub(super) fn choice(
    id: ElementId,
    state: TileState,
    act: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let chosen = state.chosen;
    tile()
        .id(id)
        .track_focus(&state.focus.tab_index(0).tab_stop(state.is_stop))
        .border(px(RING_WIDTH))
        .focus_visible(|tile| tile.border_color(theme::text()))
        .cursor_pointer()
        .role(Role::RadioButton)
        .aria_label(state.name)
        .aria_toggled(chosen.into())
        .aria_selected(chosen)
        .map(|tile| match chosen {
            true => tile.bg(theme::accent()),
            false => tile.hover(|tile| tile.bg(theme::popup_hover())),
        })
        .on_press(act)
}

/// Where a key goes from `here`. `None` for a key that is not for the grid; the same place at an edge.
pub(super) fn step(rows: &[Range<usize>], here: usize, key: &Keystroke) -> Option<usize> {
    if key.modifiers.modified() {
        return None;
    }
    let row = rows.iter().position(|row| row.contains(&here))?;
    let last = rows.last()?.end - 1;
    let column = here - rows[row].start;
    let beside =
        |row: Option<&Range<usize>>| row.map_or(here, |row| (row.start + column).min(row.end - 1));
    Some(match reading_key(&key.key) {
        "right" => (here + 1).min(last),
        "left" => here.saturating_sub(1),
        "down" => beside(rows.get(row + 1)),
        "up" => beside(row.checked_sub(1).and_then(|row| rows.get(row))),
        "home" => 0,
        "end" => last,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::step;
    use gpui_kit::Keystroke;

    #[test]
    fn the_arrow_keys_go_through_rows_of_different_length() {
        let rows = [0..8, 8..11, 11..19];
        let go = |here, key| step(&rows, here, &Keystroke::parse(key).unwrap());
        assert_eq!(go(7, "right"), Some(8));
        assert_eq!(go(8, "left"), Some(7));
        assert_eq!(go(6, "down"), Some(10));
        assert_eq!(go(9, "down"), Some(12));
        assert_eq!(go(18, "up"), Some(10));
        assert_eq!(go(3, "up"), Some(3));
        assert_eq!(go(12, "down"), Some(12));
        assert_eq!(go(18, "right"), Some(18));
        assert_eq!(go(5, "end"), Some(18));
        assert_eq!(go(5, "home"), Some(0));
        assert_eq!(go(5, "a"), None);
        assert_eq!(go(5, "ctrl-right"), None);
    }
}
