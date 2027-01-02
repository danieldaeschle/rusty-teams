//! The arrow keys and Enter in the menus of the format bar. The text keeps the focus meanwhile.

use app_ui_kit::spoken::announcement;
use gpui_kit::*;
use teams_core::{FormatState, PICKER_COLUMNS, PICKER_ROWS};

use super::Composer;
use super::format_menus::{FONT_SIZES, FormatPopup, PARAGRAPH_STYLES, SWATCH_COLUMNS};
use super::table::{CellFormat, TablePicker};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MenuKey {
    Up,
    Down,
    Left,
    Right,
}

/// Said for every row that the keys go to. Two rows are two elements, so each is said.
pub(super) fn row_spoken(row: usize, text: String) -> impl IntoElement {
    announcement(("format-menu-spoken", row), text)
}

/// The row after `row` in a list of `count`, which goes round.
fn step_in_list(row: usize, count: usize, key: MenuKey) -> usize {
    match key {
        MenuKey::Up => (row + count - 1) % count,
        MenuKey::Down => (row + 1) % count,
        MenuKey::Left | MenuKey::Right => row,
    }
}

/// The color after `row`. The last row has one wide button, which takes the color away.
fn step_in_swatches(row: usize, count: usize, key: MenuKey) -> usize {
    let clear = count - 1;
    match key {
        MenuKey::Left => (row + count - 1) % count,
        MenuKey::Right => (row + 1) % count,
        MenuKey::Up if row == clear => clear - SWATCH_COLUMNS,
        MenuKey::Up => row.checked_sub(SWATCH_COLUMNS).unwrap_or(clear),
        MenuKey::Down if row == clear => 0,
        MenuKey::Down => (row + SWATCH_COLUMNS).min(clear),
    }
}

impl TablePicker {
    fn step(&mut self, key: MenuKey) {
        match key {
            MenuKey::Up => self.rows = self.rows.saturating_sub(1).max(1),
            MenuKey::Down => self.rows = (self.rows + 1).min(PICKER_ROWS),
            MenuKey::Left => self.columns = self.columns.saturating_sub(1).max(1),
            MenuKey::Right => self.columns = (self.columns + 1).min(PICKER_COLUMNS),
        }
    }
}

impl Composer {
    /// A menu stays set when its toolbar goes away, and must not take the keys then.
    fn format_menus_are_drawn(&self, cx: &App) -> bool {
        !self.app.read(cx).markdown_mode
            && (self.format_bar_open() || self.post_layout() || self.toolbar_requested(cx))
    }

    /// The row of an open format menu that Enter picks: the one the keys went to, else what the
    /// text has now.
    pub(super) fn format_menu_row(
        &self,
        popup: FormatPopup,
        cell: Option<&CellFormat>,
        cx: &App,
    ) -> usize {
        if let Some(row) = self.format_menu_row {
            return row;
        }
        match popup {
            FormatPopup::ParagraphStyle => {
                let current = self.draft.heading_at(self.selection(cx).start);
                let row = (PARAGRAPH_STYLES.iter()).position(|(level, _)| *level == current);
                row.unwrap_or(0)
            }
            FormatPopup::FontSize => {
                let row = (FONT_SIZES.iter())
                    .position(|(_, size, _)| self.size_state(*size, cell, cx) == FormatState::On);
                row.unwrap_or(0)
            }
            FormatPopup::Highlight | FormatPopup::FontColor => {
                let current = self.current_color(popup, cell, cx);
                let palette = popup.palette();
                let row = (palette.iter()).position(|swatch| Some(swatch.color) == current);
                row.unwrap_or(palette.len())
            }
        }
    }

    /// `false` leaves the key to the text.
    pub(super) fn step_in_menu(
        &mut self,
        key: MenuKey,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(menu) = self.table_menu.as_mut() {
            match key {
                MenuKey::Up => menu.step(-1),
                MenuKey::Down => menu.step(1),
                MenuKey::Left | MenuKey::Right => {}
            }
            cx.notify();
            return true;
        }
        if !self.format_menus_are_drawn(cx) {
            return false;
        }
        if let Some(picker) = self.table_picker.as_mut() {
            picker.step(key);
            cx.notify();
            return true;
        }
        let Some(popup) = self.format_popup else {
            return false;
        };
        let cell = self.cell_format(window, cx);
        let row = self.format_menu_row(popup, cell.as_ref(), cx);
        self.format_menu_row = Some(match popup {
            FormatPopup::ParagraphStyle => step_in_list(row, PARAGRAPH_STYLES.len(), key),
            FormatPopup::FontSize => step_in_list(row, FONT_SIZES.len(), key),
            FormatPopup::Highlight | FormatPopup::FontColor => {
                step_in_swatches(row, popup.palette().len() + 1, key)
            }
        });
        cx.notify();
        true
    }

    /// `false` leaves Enter to the text.
    pub(super) fn accept_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.table_menu.is_some() {
            self.accept_table_menu(None, window, cx);
            return true;
        }
        if !self.format_menus_are_drawn(cx) {
            return false;
        }
        if let Some(picker) = &self.table_picker {
            let (rows, columns) = (picker.rows, picker.columns);
            self.insert_table(rows, columns, window, cx);
            return true;
        }
        let Some(popup) = self.format_popup else {
            return false;
        };
        let cell = self.cell_format(window, cx);
        let row = self.format_menu_row(popup, cell.as_ref(), cx);
        match popup {
            FormatPopup::ParagraphStyle => {
                self.set_paragraph_style(PARAGRAPH_STYLES[row].0, window, cx)
            }
            FormatPopup::FontSize => self.apply_font_size(FONT_SIZES[row].0, window, cx),
            FormatPopup::Highlight | FormatPopup::FontColor => {
                let color = popup.palette().get(row).map(|swatch| swatch.color);
                self.apply_color(popup, color, window, cx)
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{MenuKey, step_in_list, step_in_swatches};

    #[test]
    fn the_arrows_go_round_in_a_list() {
        assert_eq!(step_in_list(0, 3, MenuKey::Up), 2);
        assert_eq!(step_in_list(2, 3, MenuKey::Down), 0);
        assert_eq!(step_in_list(1, 3, MenuKey::Left), 1);
    }

    #[test]
    fn the_arrows_reach_every_color_and_the_button_below() {
        let step = |row, key| step_in_swatches(row, 9, key);
        assert_eq!(step(1, MenuKey::Down), 5);
        assert_eq!(step(5, MenuKey::Down), 8);
        assert_eq!(step(8, MenuKey::Down), 0);
        assert_eq!(step(2, MenuKey::Up), 8);
        assert_eq!(step(8, MenuKey::Up), 4);
        assert_eq!(step(7, MenuKey::Right), 8);
        assert_eq!(step(0, MenuKey::Left), 8);
    }
}
