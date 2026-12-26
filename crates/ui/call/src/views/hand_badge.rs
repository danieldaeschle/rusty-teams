//! A raised hand on a tile, as in Teams: a badge with the place in the queue and the hand, and
//! an outline around the tile.

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, tooltip::Tooltip};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::widgets::icon;
use crate::call::{CallModel, Tile};
use crate::i18n::{tr, tr_with};
use crate::theme;

pub const HAND_BADGE: &str = "call/tile/raised-hand";
pub const HAND_OUTLINE: &str = "call/tile/raised-hand-outline";
const OUTLINE_WIDTH: f32 = 2.;

pub struct RaisedHand {
    id: SharedString,
    number: Option<usize>,
}

impl RaisedHand {
    pub fn of(model: &CallModel, tile: &Tile) -> Option<Self> {
        tile.hand.map(|rank| Self {
            id: format!("call-hand-{}", tile.mri).into(),
            number: model.hand_number(rank),
        })
    }

    pub fn own(model: &CallModel) -> Option<Self> {
        model.own_hand.map(|rank| Self {
            id: "call-own-hand".into(),
            number: model.hand_number(rank),
        })
    }

    fn label(&self) -> String {
        match self.number {
            Some(number) => tr_with(
                "calls.chrome.hand_position",
                &[("position", &number.to_string())],
            ),
            None => tr("calls.chrome.hand_raised"),
        }
    }
}

struct BadgeMetrics {
    height: f32,
    padding: f32,
    gap: f32,
    glyph: f32,
    text: Pixels,
}

fn badge_metrics(compact: bool) -> BadgeMetrics {
    if compact {
        BadgeMetrics {
            height: 16.,
            padding: 4.,
            gap: 2.,
            glyph: 11.,
            text: theme::text_caption(),
        }
    } else {
        BadgeMetrics {
            height: 24.,
            padding: 6.,
            gap: 3.,
            glyph: 14.,
            text: theme::text_small(),
        }
    }
}

pub fn hand_badge(hand: &RaisedHand, compact: bool) -> impl IntoElement + use<> {
    let dark = hsla(0., 0., 0.08, 1.);
    let metrics = badge_metrics(compact);
    let label = hand.label();
    h_flex()
        .id(hand.id.clone())
        .debug_selector(|| HAND_BADGE.into())
        .role(Role::Image)
        .aria_label(label.clone())
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        .flex_none()
        .h(px(metrics.height))
        .min_w(px(metrics.height))
        .justify_center()
        .gap(px(metrics.gap))
        .items_center()
        .rounded_full()
        .bg(theme::amber())
        .text_color(dark)
        .text_size(metrics.text)
        .font_weight(FontWeight::SEMIBOLD)
        .when_some(hand.number, |badge, number| {
            badge.px(px(metrics.padding)).child(number.to_string())
        })
        .child(icon(IconName::Hand, metrics.glyph, dark))
}

/// Lies inside a tile's border, so the green speaking border stays visible around it. `radius`
/// is the corner of the area inside that border.
pub fn hand_outline(radius: f32) -> impl IntoElement {
    div()
        .debug_selector(|| HAND_OUTLINE.into())
        .absolute()
        .inset_0()
        .rounded(px(radius))
        .border(px(OUTLINE_WIDTH))
        .border_color(theme::amber())
}

#[cfg(test)]
mod tests {
    use super::RaisedHand;
    use crate::call::{CallModel, Tile};
    use crate::i18n::locale_test_lock;

    #[test]
    fn the_label_has_the_number_while_there_is_one() {
        let _lock = locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let mut model = CallModel::meeting("Standup", false);
        let mut ada = Tile::invited("8:orgid:ada", "Ada");
        assert!(RaisedHand::of(&model, &ada).is_none() && RaisedHand::own(&model).is_none());
        ada.hand = Some(4);
        model.tiles.push(ada);
        model.own_hand = Some(u64::MAX);
        let labels = |model: &CallModel| {
            let ada = RaisedHand::of(model, &model.tiles[0]).unwrap();
            [ada.label(), RaisedHand::own(model).unwrap().label()]
        };
        assert_eq!(labels(&model), ["Hand 1", "Hand raised"]);
        model.own_hand = Some(7);
        assert_eq!(labels(&model), ["Hand 1", "Hand 2"]);
    }
}
