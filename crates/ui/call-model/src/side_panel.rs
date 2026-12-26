//! Width of the call side panels (chat, people, transcript).
//!
//! All open panels share one width. The user drags the left edge of the
//! leftmost panel to change it. The panels sit beside the stage, below the
//! call controls that span the whole call window, so their width never
//! squeezes the controls. Together they take at most
//! [`SIDE_PANELS_MAX_SHARE`] of the row, as in Teams, where a dragged chat
//! leaves the stage a narrow strip. Whether the panels sit beside the stage
//! or float over it is decided at the default width: beside it when the
//! stage keeps [`STAGE_MIN_WIDTH`].

/// Default and smallest width of one side panel.
pub const SIDE_PANEL_WIDTH: f32 = 320.;
/// The narrowest stage beside the panels: one column of tiles. Panels that
/// do not leave it at their default width lie over the stage.
pub const STAGE_MIN_WIDTH: f32 = 240.;
/// The share of the row all side panels, with their gaps, may take.
pub const SIDE_PANELS_MAX_SHARE: f32 = 0.8;

/// The widest one panel may be when `panels` panels sit beside the stage in
/// a row `row_width` wide, each with `gap` in front of it: together they
/// take at most [`SIDE_PANELS_MAX_SHARE`] of the row and leave the stage
/// [`STAGE_MIN_WIDTH`]. Never below [`SIDE_PANEL_WIDTH`].
pub fn side_panel_max_width(row_width: f32, panels: usize, gap: f32) -> f32 {
    let panels = panels.max(1) as f32;
    let taken = (row_width * SIDE_PANELS_MAX_SHARE).min(row_width - STAGE_MIN_WIDTH);
    (taken / panels - gap).max(SIDE_PANEL_WIDTH)
}

/// The width one panel gets: the user's width, held between the default and
/// what the row allows. Panels over the stage keep the default.
pub fn side_panel_width(chosen: f32, row_width: f32, panels: usize, gap: f32) -> f32 {
    if !side_panels_inline(row_width, panels, gap) {
        return SIDE_PANEL_WIDTH;
    }
    chosen.clamp(
        SIDE_PANEL_WIDTH,
        side_panel_max_width(row_width, panels, gap),
    )
}

/// Whether the panels sit beside the stage with room to grow wider than the
/// default.
pub fn side_panel_resizable(row_width: f32, panels: usize, gap: f32) -> bool {
    side_panels_inline(row_width, panels, gap)
        && side_panel_max_width(row_width, panels, gap) > SIDE_PANEL_WIDTH
}

/// Whether `panels` panels sit beside the stage. They do when the stage
/// keeps [`STAGE_MIN_WIDTH`] with panels at the default width. Decided from
/// the default width, so dragging a panel wider never floats it over the
/// stage.
pub fn side_panels_inline(row_width: f32, panels: usize, gap: f32) -> bool {
    panels > 0 && row_width - (SIDE_PANEL_WIDTH + gap) * panels as f32 >= STAGE_MIN_WIDTH
}

/// The panel width that puts the leftmost panel's edge handle under the
/// pointer. The panels sit flush with `row_right`, `gap` apart, and the
/// handle fills the gap in front of the leftmost panel.
pub fn dragged_side_panel_width(row_right: f32, pointer_x: f32, panels: usize, gap: f32) -> f32 {
    let panels = panels.max(1) as f32;
    (row_right - pointer_x - (panels - 1.) * gap - gap / 2.) / panels
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAP: f32 = 6.;

    #[test]
    fn one_panel_grows_to_four_fifths_of_the_row() {
        for row in [1260., 1900., 2540.] {
            let max = side_panel_max_width(row, 1, GAP);
            assert_eq!(max, row * 0.8 - GAP);
            assert_eq!(side_panel_width(5000., row, 1, GAP), max);
            assert!((row - max - GAP - row * 0.2).abs() < 0.01);
        }
    }

    #[test]
    fn several_panels_share_four_fifths_of_the_row() {
        for panels in 2..=3 {
            let max = side_panel_max_width(2540., panels, GAP);
            let taken = panels as f32 * (max + GAP);
            assert!((taken - 2540. * 0.8).abs() < 0.01, "{panels}: {taken}");
        }
    }

    #[test]
    fn the_panel_never_gets_narrower_than_the_default() {
        assert_eq!(side_panel_width(100., 1600., 1, GAP), SIDE_PANEL_WIDTH);
        assert_eq!(side_panel_width(600., 400., 1, GAP), SIDE_PANEL_WIDTH);
    }

    #[test]
    fn panels_over_the_stage_keep_the_default_width() {
        assert!(!side_panels_inline(560., 1, GAP));
        assert_eq!(side_panel_width(700., 560., 1, GAP), SIDE_PANEL_WIDTH);
        assert_eq!(side_panel_width(700., 1200., 3, GAP), SIDE_PANEL_WIDTH);
    }

    #[test]
    fn a_small_row_still_keeps_the_default_width() {
        assert_eq!(side_panel_max_width(300., 1, GAP), SIDE_PANEL_WIDTH);
        assert_eq!(side_panel_max_width(1000., 3, GAP), SIDE_PANEL_WIDTH);
        assert!(!side_panel_resizable(400., 1, GAP));
        assert!(!side_panel_resizable(566., 1, GAP));
        assert!(side_panel_resizable(1000., 1, GAP));
        assert!(!side_panel_resizable(1200., 3, GAP));
        assert!(side_panel_resizable(1280., 1, GAP));
    }

    #[test]
    fn the_handle_follows_the_pointer() {
        let width = 420.;
        for panels in 1..=3 {
            let right = 1800.;
            let left_edge = right - panels as f32 * width - (panels as f32 - 1.) * GAP;
            let handle_center = left_edge - GAP / 2.;
            let dragged = dragged_side_panel_width(right, handle_center, panels, GAP);
            assert!((dragged - width).abs() < 0.01, "{panels}: {dragged}");
        }
    }

    #[test]
    fn panels_dragged_to_the_maximum_leave_the_stage_a_fifth() {
        for panels in 1..=3 {
            let mut row = STAGE_MIN_WIDTH + 326. * panels as f32;
            while row < 4000. {
                let width = side_panel_width(f32::MAX, row, panels, GAP);
                assert!(side_panels_inline(row, panels, GAP), "{panels} @ {row}");
                let stage = row - (width + GAP) * panels as f32;
                let widened = width > SIDE_PANEL_WIDTH;
                let least = STAGE_MIN_WIDTH.max(if widened { row * 0.2 } else { 0. });
                assert!(stage >= least - 0.01, "{panels} @ {row}: {stage}");
                row += 0.37;
            }
        }
    }

    #[test]
    fn panels_float_when_the_default_width_does_not_fit() {
        assert!(side_panels_inline(240. + 326., 1, GAP));
        assert!(!side_panels_inline(240. + 325., 1, GAP));
        assert!(!side_panels_inline(1200., 3, GAP));
        assert!(side_panels_inline(240. + 3. * 326., 3, GAP));
        assert!(!side_panels_inline(1600., 0, GAP));
    }
}
