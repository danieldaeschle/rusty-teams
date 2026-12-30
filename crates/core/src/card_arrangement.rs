//! `layouts` of a card or container: items that flow in rows, or sit in the areas of a grid.

use serde_json::Value;

use crate::adaptive_card::{CardSpacing, parse_spacing, pixel_field, string_field};
use crate::card_layout::{HorizontalAlignment, parse_horizontal_alignment};
use crate::card_width::{TargetWidth, WidthClass};

const FLOW: &str = "Layout.Flow";
const AREA_GRID: &str = "Layout.AreaGrid";

#[derive(Debug, Clone, PartialEq)]
pub struct CardArrangement {
    target_width: Option<TargetWidth>,
    pub column_spacing: CardSpacing,
    pub row_spacing: CardSpacing,
    pub kind: ArrangementKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ArrangementKind {
    Stack,
    Flow(FlowArrangement),
    Grid(GridArrangement),
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlowArrangement {
    pub alignment: HorizontalAlignment,
    pub fill: bool,
    pub item_width: Option<f32>,
    pub min_item_width: Option<f32>,
    pub max_item_width: Option<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GridArrangement {
    columns: Vec<GridColumn>,
    areas: Vec<GridArea>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum GridColumn {
    Percent(f32),
    Pixels(f32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct GridArea {
    name: String,
    pub column: usize,
    pub column_span: usize,
    pub row: usize,
    pub row_span: usize,
}

impl CardArrangement {
    pub(crate) fn parse_all(value: &Value) -> Vec<CardArrangement> {
        value
            .get("layouts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Self::parse)
            .collect()
    }

    fn parse(value: &Value) -> Option<CardArrangement> {
        let kind = match string_field(value, "type")? {
            "Layout.Stack" => ArrangementKind::Stack,
            FLOW => ArrangementKind::Flow(FlowArrangement {
                alignment: parse_horizontal_alignment(string_field(
                    value,
                    "horizontalItemsAlignment",
                ))
                .unwrap_or(HorizontalAlignment::Center),
                fill: string_field(value, "itemFit")
                    .is_some_and(|fit| fit.eq_ignore_ascii_case("fill")),
                item_width: pixel_field(value, "itemWidth"),
                min_item_width: pixel_field(value, "minItemWidth"),
                max_item_width: pixel_field(value, "maxItemWidth"),
            }),
            AREA_GRID => ArrangementKind::Grid(GridArrangement::parse(value)?),
            _ => return None,
        };
        Some(CardArrangement {
            target_width: string_field(value, "targetWidth").and_then(TargetWidth::parse),
            column_spacing: parse_spacing(string_field(value, "columnSpacing")),
            row_spacing: parse_spacing(string_field(value, "rowSpacing")),
            kind,
        })
    }

    /// The one made for this width, else the first that fits every width.
    pub fn pick(all: &[CardArrangement], width: WidthClass) -> Option<&CardArrangement> {
        all.iter()
            .find(|one| one.target_width.is_some_and(|target| target.matches(width)))
            .or_else(|| all.iter().find(|one| one.target_width.is_none()))
            .filter(|one| one.kind != ArrangementKind::Stack)
    }
}

impl GridArrangement {
    fn parse(value: &Value) -> Option<GridArrangement> {
        let list = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        };
        let areas: Vec<GridArea> = list("areas").filter_map(GridArea::parse).collect();
        let columns = list("columns")
            .filter_map(|column| match column.as_f64() {
                Some(percent) => Some(GridColumn::Percent(percent as f32)),
                None => {
                    let pixels = column.as_str()?.trim().strip_suffix("px")?;
                    pixels.trim().parse().ok().map(GridColumn::Pixels)
                }
            })
            .collect();
        (!areas.is_empty()).then_some(GridArrangement { columns, areas })
    }

    /// An item without a known area sits in the first one.
    pub fn area(&self, name: Option<&str>) -> &GridArea {
        self.areas
            .iter()
            .find(|area| Some(area.name.as_str()) == name)
            .unwrap_or(&self.areas[0])
    }

    /// The share of each column in percent, together 100. Columns without a width share the rest.
    pub fn column_shares(&self, width: f32) -> Vec<f32> {
        let used = self
            .areas
            .iter()
            .map(|area| area.column + area.column_span - 1);
        let count = used.max().unwrap_or(1).max(self.columns.len());
        let mut shares: Vec<f32> = self
            .columns
            .iter()
            .map(|column| match column {
                GridColumn::Percent(percent) => percent.max(0.),
                GridColumn::Pixels(pixels) => 100. * pixels.max(0.) / width.max(1.),
            })
            .collect();
        let open = count - shares.len();
        if open > 0 {
            let rest = (100. - shares.iter().sum::<f32>()).max(1.);
            shares.resize(count, rest / open as f32);
        }
        let total = shares.iter().sum::<f32>().max(1.);
        shares.iter().map(|share| 100. * share / total).collect()
    }
}

impl GridArea {
    fn parse(value: &Value) -> Option<GridArea> {
        // The numbers come from a bot: a huge span would make a grid of that size.
        const MOST: u64 = 24;
        let count = |name: &str| {
            let number = value.get(name).and_then(Value::as_u64).unwrap_or(1);
            number.clamp(1, MOST) as usize
        };
        Some(GridArea {
            name: string_field(value, "name")?.to_owned(),
            column: count("column"),
            column_span: count("columnSpan"),
            row: count("row"),
            row_span: count("rowSpan"),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_layout_for_this_width_wins_over_the_one_for_every_width() {
        let layouts = CardArrangement::parse_all(&json!({"layouts": [
            {"type": "Layout.Flow", "itemWidth": "80px"},
            {"type": "Layout.Stack", "targetWidth": "atMost:narrow"},
            {"type": "Layout.Unknown"}
        ]}));
        assert_eq!(layouts.len(), 2);
        assert_eq!(CardArrangement::pick(&layouts, WidthClass::Narrow), None);
        let wide = CardArrangement::pick(&layouts, WidthClass::Wide).unwrap();
        let ArrangementKind::Flow(flow) = &wide.kind else {
            panic!("a flow layout");
        };
        assert_eq!(flow.item_width, Some(80.));
        assert_eq!(flow.alignment, HorizontalAlignment::Center);
    }

    #[test]
    fn a_grid_gives_columns_without_a_width_the_rest() {
        let layouts = CardArrangement::parse_all(&json!({"layouts": [{
            "type": "Layout.AreaGrid", "columns": [40, "50px"],
            "areas": [{"name": "picture"}, {"name": "text", "column": 3, "row": 2, "columnSpan": 9000}]
        }]}));
        let ArrangementKind::Grid(grid) = &layouts[0].kind else {
            panic!("a grid");
        };
        let shares = grid.column_shares(500.);
        assert_eq!(shares.len(), 26);
        assert_eq!([shares[0].round(), shares[1].round()], [40., 10.]);
        assert!((shares.iter().sum::<f32>() - 100.).abs() < 0.01);
        assert_eq!(grid.area(Some("text")).row, 2);
        assert_eq!(grid.area(Some("nowhere")).column, 1);
    }
}
