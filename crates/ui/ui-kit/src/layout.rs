pub const ISLAND_GAP: f32 = 6.;
/// The app bar and its entries have the sizes of Teams: 8 px beside an entry, where the bar of the
/// open one stands.
pub const RAIL_ITEM_WIDTH: f32 = 52.;
pub const RAIL_ITEM_HEIGHT: f32 = 48.;
pub const RAIL_WIDTH: f32 = 68.;
pub const SIDEBAR_WIDTH: f32 = 300.;
/// Below this window width the rail folds into a menu button in the title bar, as Teams does,
/// so the chat list and the conversation get its room.
pub const RAIL_COLLAPSE_WIDTH: f32 = 800.;
pub const ROW_PADDING: f32 = 20.;
pub const COMFY_RUNWAY_WIDTH: f32 = 1060.;

pub fn rail_collapsed(window_width: f32) -> bool {
    window_width < RAIL_COLLAPSE_WIDTH
}

/// The space left of the list column: the rail, or only the outer gap while it is folded away.
pub fn rail_space(window_width: f32) -> f32 {
    if rail_collapsed(window_width) {
        ISLAND_GAP
    } else {
        RAIL_WIDTH
    }
}
