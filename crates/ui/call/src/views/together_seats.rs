//! Together mode: who sits where in the picture of the scene, with a name for whoever speaks, raises
//! a hand, is pinned or spotlighted, or lies under the pointer. Sizes and rules as in Teams.

use std::time::Instant;

use app_ui_kit::spoken::{SpokenControl as _, joined};
use calling::Reaction;
use calling::together::Seat;
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::call_view::reaction_chip;
use super::hand_badge::RaisedHand;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::call::CallModel;
use crate::i18n::tr;
use crate::theme;

const LABEL_FROM_WIDTH: f32 = 50.;
const LARGE_FROM_WIDTH: f32 = 140.;
const EDGE: f32 = 5.;
const LABEL_BOTTOM: f32 = 0.05;
const LABEL_PADDING: f32 = 6.;
const LABEL_GAP: f32 = 4.;
const LABEL_BACKGROUND: f32 = 0.6;

#[derive(Debug, Clone, Copy, PartialEq)]
struct SeatBox {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

impl SeatBox {
    /// In the scene only the middle of a seat belongs to its person, the wide picture has no
    /// room between the seats.
    fn of(seat: &Seat, scene: (f32, f32), wide: bool) -> Self {
        let (width_share, height_share) = if wide { (1., 1.) } else { (0.6, 0.8) };
        let (width, height) = (seat.width * scene.0, seat.height * scene.1);
        SeatBox {
            left: seat.left * scene.0 + width * (1. - width_share) / 2.,
            top: seat.top * scene.1 + height * (1. - height_share),
            width: width * width_share,
            height: height * height_share,
        }
    }

    fn holds(&self, (x, y): (f32, f32)) -> bool {
        (self.left..=self.left + self.width).contains(&x)
            && (self.top..=self.top + self.height).contains(&y)
    }

    fn distance(&self, (x, y): (f32, f32)) -> f32 {
        (self.left + self.width / 2. - x).hypot(self.top + self.height / 2. - y)
    }
}

/// Seats overlap. The one whose middle is nearest counts.
fn seat_under(boxes: &[SeatBox], pointer: (f32, f32)) -> Option<usize> {
    (boxes.iter().enumerate())
        .filter(|(_, place)| place.holds(pointer))
        .min_by(|(_, a), (_, b)| a.distance(pointer).total_cmp(&b.distance(pointer)))
        .map(|(index, _)| index)
}

/// Centred over the seat, but inside the picture.
fn label_left(place: &SeatBox, label: f32, scene: f32) -> f32 {
    (place.left + (place.width - label) / 2.)
        .min(scene - EDGE - label)
        .max(EDGE)
}

struct Sitter {
    mri: String,
    name: String,
    place: SeatBox,
    hand: bool,
    speaking: bool,
    muted: bool,
    pinned: bool,
    spotlight: bool,
    reaction: Option<(Reaction, u64)>,
}

impl Sitter {
    fn of(
        state: &AppState,
        model: &CallModel,
        seat: &Seat,
        place: SeatBox,
        wide: bool,
        now: Instant,
    ) -> Option<Self> {
        let reaction = model
            .chip_of(&seat.mri, now)
            .map(|chip| (chip.reaction.clone(), chip.serial));
        let pinned = model.is_pinned(&seat.mri);
        if model.own_mri.as_ref() == Some(&seat.mri) {
            let me = state.directory.me.as_ref();
            return (wide || model.camera_on).then(|| Sitter {
                mri: seat.mri.clone(),
                name: me.map_or_else(|| tr("common.you"), |me| me.display_name.clone()),
                place,
                hand: RaisedHand::own(model).is_some(),
                speaking: model.local_speaking,
                muted: model.muted,
                pinned,
                spotlight: model.own_spotlight.is_some(),
                reaction,
            });
        }
        let tile = (model.tiles.iter()).find(|tile| tile.mri == seat.mri)?;
        (wide || tile.has_video).then(|| Sitter {
            mri: seat.mri.clone(),
            name: (state.directory).tagged_name(&tile.mri, &tile.name, usize::MAX),
            place,
            hand: tile.hand.is_some(),
            speaking: model.tile_speaking(tile),
            muted: tile.muted,
            pinned,
            spotlight: tile.spotlight.is_some(),
            reaction,
        })
    }

    fn icons(&self) -> Vec<(IconName, Hsla)> {
        let white = theme::white();
        [
            (self.hand, IconName::Hand, theme::amber()),
            (self.speaking, IconName::Volume2, white),
            (self.muted && !self.speaking, IconName::MicOff, white),
            (self.pinned && !self.spotlight, IconName::Frame, white),
            (self.spotlight, IconName::Star, white),
        ]
        .into_iter()
        .filter(|(shown, ..)| *shown)
        .map(|(_, name, color)| (name, color))
        .collect()
    }

    fn has_label(&self, hovered: bool) -> bool {
        let speaks_up = self.speaking || self.hand || self.pinned || self.spotlight;
        self.place.width > LABEL_FROM_WIDTH && (hovered || speaks_up)
    }

    fn shows_name(&self, hovered: bool) -> bool {
        hovered || self.place.width > LARGE_FROM_WIDTH || self.icons().is_empty()
    }

    fn words(&self) -> String {
        let when = |on: bool, key: &str| on.then(|| tr(key)).unwrap_or_default();
        joined([
            self.name.clone(),
            when(self.muted, "calls.people.muted"),
            when(self.hand, "calls.chrome.hand_raised"),
            when(self.pinned, "sidebar.pinned"),
            when(self.spotlight, "calls.organizer.spotlight"),
        ])
    }
}

pub(super) fn seat_layer(
    state: &AppState,
    model: &CallModel,
    seats: &[Seat],
    scene: (f32, f32),
    wide: bool,
    now: Instant,
) -> impl IntoElement + use<> {
    let sitters = (seats.iter())
        .filter_map(|seat| {
            let place = SeatBox::of(seat, scene, wide);
            Sitter::of(state, model, seat, place, wide, now)
        })
        .collect();
    SeatLayer { sitters, scene }
}

#[derive(IntoElement)]
struct SeatLayer {
    sitters: Vec<Sitter>,
    scene: (f32, f32),
}

impl RenderOnce for SeatLayer {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pointer = window.use_keyed_state("together-pointer", cx, |_, _| None::<(f32, f32)>);
        let corner = window.use_keyed_state("together-corner", cx, |_, _| Point::default());
        let boxes: Vec<SeatBox> = (self.sitters.iter()).map(|sitter| sitter.place).collect();
        let hovered = (*pointer.read(cx)).and_then(|pointer| seat_under(&boxes, pointer));
        let labels: Vec<AnyElement> = (self.sitters.iter().enumerate())
            .filter(|(index, sitter)| sitter.has_label(hovered == Some(*index)))
            .map(|(index, sitter)| {
                seat_label(sitter, hovered == Some(index), self.scene, window).into_any_element()
            })
            .collect();
        let measured = corner.clone();
        div()
            .id("together-seats")
            .absolute()
            .inset_0()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, cx| measured.update(cx, |corner, _| *corner = bounds.origin),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .on_mouse_move({
                let pointer = pointer.clone();
                move |event, _, cx| {
                    let at = event.position - *corner.read(cx);
                    let at = Some((f32::from(at.x), f32::from(at.y)));
                    pointer.update(cx, |pointer, cx| {
                        *pointer = at;
                        cx.notify();
                    });
                }
            })
            .on_hover(move |inside, _, cx| {
                if !inside {
                    pointer.update(cx, |pointer, cx| {
                        *pointer = None;
                        cx.notify();
                    });
                }
            })
            .children(self.sitters.into_iter().map(|sitter| {
                let words = sitter.words();
                let SeatBox {
                    left,
                    top,
                    width,
                    height,
                } = sitter.place;
                div()
                    .id(SharedString::from(format!("seat-{}", sitter.mri)))
                    .group_named(words)
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(width))
                    .h(px(height))
                    .children(
                        (sitter.reaction).map(|(reaction, serial)| reaction_chip(reaction, serial)),
                    )
            }))
            .children(labels)
    }
}

fn seat_label(
    sitter: &Sitter,
    hovered: bool,
    scene: (f32, f32),
    window: &Window,
) -> impl IntoElement + use<> {
    let large = sitter.place.width > LARGE_FROM_WIDTH;
    let (text_size, glyph) = if large {
        (theme::text_label(), 16.)
    } else {
        (theme::text_small(), 12.)
    };
    let icons = sitter.icons();
    let name = (sitter.shows_name(hovered)).then(|| SharedString::from(sitter.name.clone()));
    let text_width = name.as_ref().map(|name| {
        let run = window.text_style().to_run(name.len());
        let line = (window.text_system()).shape_line(name.clone(), text_size, &[run], None);
        f32::from(line.width).ceil() + 1.
    });
    let parts = icons.len() + usize::from(text_width.is_some());
    let width = 2. * LABEL_PADDING
        + icons.len() as f32 * glyph
        + text_width.unwrap_or_default()
        + LABEL_GAP * parts.saturating_sub(1) as f32;
    let width = width.min(scene.0 - 2. * EDGE);
    let bottom = scene.1 - sitter.place.top - sitter.place.height * (1. - LABEL_BOTTOM);
    let tag = format!("seat-label-{}", sitter.mri);
    h_flex()
        .debug_selector(move || tag)
        .absolute()
        .left(px(label_left(&sitter.place, width, scene.0)))
        .bottom(px(bottom.max(EDGE)))
        .w(px(width))
        .px(px(LABEL_PADDING))
        .py(px(2.))
        .gap(px(LABEL_GAP))
        .items_center()
        .rounded(px(4.))
        .bg(hsla(0., 0., 0., LABEL_BACKGROUND))
        .text_size(text_size)
        .text_color(theme::white())
        .when_some(name, |label, name| {
            label.child(div().min_w_0().truncate().child(name))
        })
        .children((icons.into_iter()).map(|(name, color)| icon(name, glyph, color)))
}

#[cfg(test)]
mod tests {
    use calling::together::Seat;

    use super::{SeatBox, label_left, seat_under};

    fn seat(left: f32, width: f32) -> Seat {
        Seat {
            mri: "8:a".into(),
            left,
            top: 0.5,
            width,
            height: 0.5,
        }
    }

    #[test]
    fn a_seat_gives_its_middle_to_the_person_and_all_of_it_in_the_wide_picture() {
        let place = SeatBox::of(&seat(0.2, 0.2), (1000., 500.), false);
        let near = |a: f32, b: f32| (a - b).abs() < 0.01;
        assert!(near(place.left, 240.) && near(place.width, 120.));
        assert!(near(place.top, 300.) && near(place.height, 200.));
        let place = SeatBox::of(&seat(0.2, 0.2), (1000., 500.), true);
        assert!(near(place.left, 200.) && near(place.height, 250.));
    }

    #[test]
    fn the_nearest_of_two_overlapping_seats_is_under_the_pointer() {
        let boxes = [0.1, 0.2].map(|left| SeatBox::of(&seat(left, 0.4), (1000., 500.), true));
        assert_eq!(seat_under(&boxes, (320., 400.)), Some(0));
        assert_eq!(seat_under(&boxes, (390., 400.)), Some(1));
        assert_eq!(seat_under(&boxes, (320., 100.)), None);
    }

    #[test]
    fn a_label_stays_in_the_picture() {
        let left = SeatBox::of(&seat(0., 0.1), (1000., 500.), true);
        let right = SeatBox::of(&seat(0.9, 0.1), (1000., 500.), true);
        assert_eq!(label_left(&left, 200., 1000.), 5.);
        assert_eq!(label_left(&right, 200., 1000.), 795.);
    }
}
