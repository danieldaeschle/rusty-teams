use std::cell::Cell;

pub const ISLAND_GAP: f32 = 6.;
/// The app bar and its entries have the sizes of Teams: 8 px beside an entry, where the bar of the
/// open one stands.
pub const RAIL_ITEM_WIDTH: f32 = 52.;
pub const RAIL_ITEM_HEIGHT: f32 = 48.;
pub const RAIL_WIDTH: f32 = 68.;
pub const SIDEBAR_WIDTH: f32 = 320.;
/// Below this window width the rail folds into a menu button in the title bar, as Teams does,
/// so the chat list and the conversation get its room.
pub const RAIL_COLLAPSE_WIDTH: f32 = 800.;
pub const ROW_PADDING: f32 = 20.;
pub const COMFY_RUNWAY_WIDTH: f32 = 1060.;

thread_local! {
    static AUTO_COLLAPSE: Cell<bool> = const { Cell::new(false) };
}

/// The user folds the rail at every width. For the thread that draws the windows.
pub fn set_rail_auto_collapse(collapse: bool) {
    AUTO_COLLAPSE.set(collapse);
}

pub fn rail_collapsed(window_width: f32) -> bool {
    window_width < RAIL_COLLAPSE_WIDTH || AUTO_COLLAPSE.get()
}

/// The space left of the list column: the rail, or only the outer gap while it is folded away.
pub fn rail_space(window_width: f32) -> f32 {
    if rail_collapsed(window_width) {
        ISLAND_GAP
    } else {
        RAIL_WIDTH
    }
}

#[cfg(test)]
mod tests {
    use super::{ISLAND_GAP, RAIL_WIDTH, rail_collapsed, rail_space, set_rail_auto_collapse};

    #[test]
    fn the_setting_folds_the_rail_in_a_wide_window_too() {
        assert!(!rail_collapsed(1400.));
        assert_eq!(rail_space(1400.), RAIL_WIDTH);
        set_rail_auto_collapse(true);
        assert!(rail_collapsed(1400.));
        assert_eq!(rail_space(1400.), ISLAND_GAP);
        set_rail_auto_collapse(false);
        assert!(!rail_collapsed(1400.));
        assert!(rail_collapsed(700.));
    }
}
