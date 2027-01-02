//! Items of a card in rows that wrap, or in the areas of a grid.

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{
    ArrangementKind, CardArrangement, CardItem, FlowArrangement, GridArrangement,
    HorizontalAlignment,
};

use super::adaptive_card::{CardContext, element_view, shown_items, spacing_pixels};

/// Columns take shares in percent, so the grid has a track for each.
const GRID_TRACKS: u16 = 100;

pub(super) fn arranged_items(
    arrangement: &CardArrangement,
    items: &[CardItem],
    id: &str,
    context: &CardContext,
) -> Div {
    let shown = shown_items(items, context);
    let column_gap = spacing_pixels(arrangement.column_spacing);
    let row_gap = spacing_pixels(arrangement.row_spacing);
    match &arrangement.kind {
        ArrangementKind::Stack => super::adaptive_card::items_view(items, id, context, false),
        ArrangementKind::Flow(flow) => flow_view(flow, &shown, id, context)
            .gap_x(px(column_gap))
            .gap_y(px(row_gap)),
        ArrangementKind::Grid(grid) => {
            grid_view(grid, &shown, id, context, column_gap).gap_y(px(row_gap))
        }
    }
}

fn flow_view(
    flow: &FlowArrangement,
    shown: &[(usize, &CardItem)],
    id: &str,
    context: &CardContext,
) -> Div {
    h_flex()
        .w_full()
        .flex_wrap()
        .items_start()
        .map(|row| match flow.alignment {
            HorizontalAlignment::Left => row.justify_start(),
            HorizontalAlignment::Center => row.justify_center(),
            HorizontalAlignment::Right => row.justify_end(),
        })
        .children(shown.iter().map(|(index, item)| {
            div()
                .max_w(relative(1.))
                .when(flow.fill, |cell| cell.flex_grow(1.))
                .when_some(flow.max_item_width, |cell, width| cell.max_w(px(width)))
                .when_some(flow.min_item_width, |cell, width| cell.min_w(px(width)))
                .when_some(flow.item_width, |cell, width| cell.w(px(width)))
                .child(element_view(
                    &item.element,
                    item.id.as_ref(),
                    &format!("{id}-{index}"),
                    context,
                    None,
                ))
        }))
}

fn grid_view(
    grid: &GridArrangement,
    shown: &[(usize, &CardItem)],
    id: &str,
    context: &CardContext,
    column_gap: f32,
) -> Div {
    let tracks = track_edges(&grid.column_shares(context.content_width));
    let mut cells: Vec<(&teams_core::GridArea, Div)> = Vec::new();
    for (index, item) in shown {
        let area = grid.area(item.grid_area.as_deref());
        let content = element_view(
            &item.element,
            item.id.as_ref(),
            &format!("{id}-{index}"),
            context,
            None,
        );
        match cells.iter_mut().find(|(known, _)| *known == area) {
            Some((_, cell)) => *cell = std::mem::replace(cell, div()).child(content),
            None => {
                let (first, last) = (area.column - 1, area.column + area.column_span - 1);
                let cell = v_flex()
                    .min_w_0()
                    .overflow_hidden()
                    .col_start(tracks[first] as i16 + 1)
                    .col_span((tracks[last] - tracks[first]).max(1))
                    .row_start(area.row as i16)
                    .row_span(area.row_span as u16)
                    .when(first > 0, |cell| cell.pl(px(column_gap)))
                    .child(content);
                cells.push((area, cell));
            }
        }
    }
    div()
        .grid()
        .grid_cols(GRID_TRACKS)
        .w_full()
        .children(cells.into_iter().map(|(_, cell)| cell))
}

/// Where each column starts, and where the last one ends.
fn track_edges(shares: &[f32]) -> Vec<u16> {
    let mut sum = 0.;
    std::iter::once(0)
        .chain(shares.iter().map(|share| {
            sum += share;
            (sum.round() as u16).min(GRID_TRACKS)
        }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::track_edges;

    #[test]
    fn three_equal_columns_fill_the_grid() {
        let third = 100. / 3.;
        assert_eq!(track_edges(&[third, third, third]), [0, 33, 67, 100]);
    }
}
