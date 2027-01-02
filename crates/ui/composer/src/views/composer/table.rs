use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::ActiveTheme as _;
use gpui_kit::component::input::{
    Copy, Cut, InlineToken, InputContent, InputEvent, Paste, Textarea, TextareaState,
};
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::component::{Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde::Deserialize;
use teams_core::{
    CUSTOM_EMOJI_MARK, Cell, CellPlace, Draft, DraftLine, LineKind, MarkKind, MergedCell,
    PICKER_COLUMNS, PICKER_ROWS, TABLE_MARK, Table, TableEdit, TypingStyle,
};

use super::menu_keys::row_spoken;
use super::{Composer, DraftDecorations, FormatButton, StepKind, custom_emoji, emoji_pictures};
use crate::i18n::{tr, tr_with};
use crate::theme::{self, ElevatedSurface as _};
use crate::views::actions::{
    DeleteTable, DeleteTableColumn, DeleteTableRow, InsertTableColumnLeft, InsertTableColumnRight,
    InsertTableRowAbove, InsertTableRowBelow,
};
use crate::views::draft_style::{emoji_fonts, marks_style};

pub(super) const TOKEN_PREFIX: &str = "table-";
const CELL_MAX_ROWS: usize = 12;
const PICKER_SQUARE: f32 = 16.;
const PICKER_GAP: f32 = 3.;
const TABLE_MARGIN: f32 = 4.;
const CELL_PADDING_X: f32 = 2.;
const CELL_PADDING_Y: f32 = 3.;
const MENU_WIDTH: f32 = 200.;
const MENU_PADDING: f32 = 4.;
const MENU_ROW_PADDING_X: f32 = 10.;
const MENU_ROW_PADDING_Y: f32 = 6.;
pub(super) const SELECTED_TABLE_TAG: &str = "composer/table-selected";

pub(super) struct TableView {
    cells: Vec<Vec<Entity<TextareaState>>>,
    styles: Vec<Vec<DraftDecorations>>,
    header_rows: usize,
    merged: Vec<MergedCell>,
    context_press: Rc<std::cell::Cell<Option<Cell>>>,
    _subscriptions: Vec<Subscription>,
}

pub(super) struct CellFormat {
    pub(super) draft: Draft,
    pub(super) selection: Range<usize>,
    pub(super) pending: Option<TypingStyle>,
}

impl TableView {
    pub(super) fn shape(&self) -> (usize, usize) {
        (self.cells.len(), self.cells.first().map_or(0, Vec::len))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub(super) enum TableLine {
    Row(usize),
    Column(usize),
}

impl TableLine {
    fn includes(self, cell: Cell) -> bool {
        match self {
            Self::Row(row) => row == cell.row,
            Self::Column(column) => column == cell.column,
        }
    }

    fn cells(self, table: &Table) -> (Range<usize>, Range<usize>) {
        match self {
            Self::Row(row) => (row..row + 1, 0..table.column_count()),
            Self::Column(column) => (0..table.row_count(), column..column + 1),
        }
    }
}

#[derive(Action, Clone, Deserialize, PartialEq, Eq)]
#[action(namespace = composer, no_json)]
pub struct SelectTableLine {
    token_id: String,
    row: usize,
    column: usize,
    line: TableLine,
}

impl SelectTableLine {
    pub fn new(token_id: String, cell: Cell, line: TableLine) -> Self {
        Self {
            token_id,
            row: cell.row,
            column: cell.column,
            line,
        }
    }
}

/// The rows and columns that the pointer or the arrow keys went to in the size picker.
pub(super) struct TablePicker {
    pub(super) rows: usize,
    pub(super) columns: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TableLineMenu {
    Insert,
    Remove,
}

impl TableLineMenu {
    fn button(self) -> FormatButton {
        match self {
            TableLineMenu::Insert => FormatButton::TableInsertLine,
            TableLineMenu::Remove => FormatButton::TableRemoveLine,
        }
    }

    /// Teams' order: "Insert column or row" and "Delete column, row, or table".
    pub(super) fn edits(self) -> &'static [TableEdit] {
        match self {
            TableLineMenu::Insert => &[
                TableEdit::InsertColumnRight,
                TableEdit::InsertColumnLeft,
                TableEdit::InsertRowAbove,
                TableEdit::InsertRowBelow,
            ],
            TableLineMenu::Remove => &[
                TableEdit::DeleteColumn,
                TableEdit::DeleteRow,
                TableEdit::DeleteTable,
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct TableMenu {
    pub(super) kind: TableLineMenu,
    pub(super) highlighted: usize,
}

impl TableMenu {
    pub fn new(kind: TableLineMenu) -> Self {
        TableMenu {
            kind,
            highlighted: 0,
        }
    }

    pub(super) fn step(&mut self, delta: isize) {
        let count = self.kind.edits().len() as isize;
        self.highlighted = (self.highlighted as isize + delta).rem_euclid(count) as usize;
    }

    pub(super) fn chosen(&self) -> TableEdit {
        self.kind.edits()[self.highlighted]
    }
}

pub(super) fn token(number: usize) -> InlineToken {
    InlineToken::new(format!("{TOKEN_PREFIX}{number}"), TABLE_MARK.to_string()).block()
}

pub(super) fn is_table_token(token: &InlineToken) -> bool {
    token.id().starts_with(TOKEN_PREFIX)
}

fn token_number(id: &str) -> usize {
    id.strip_prefix(TOKEN_PREFIX)
        .and_then(|number| number.parse().ok())
        .unwrap_or_default()
}

fn caret_on_first_line(state: &TextareaState) -> bool {
    !state.value()[..state.cursor()].contains('\n')
}

fn caret_on_last_line(state: &TextareaState) -> bool {
    !state.value()[state.cursor()..].contains('\n')
}

fn cell_content(table: &Table, cell: Cell) -> InputContent {
    let text = table.cell(cell).unwrap_or_default();
    let mut content = InputContent::new(text);
    for mark in table.cell_marks(cell) {
        if let MarkKind::CustomEmoji(key) = &mark.kind {
            content = content
                .clone()
                .with_token(mark.range.clone(), custom_emoji::token(key))
                .unwrap_or(content);
        }
    }
    emoji_pictures::with_pictures(content, &table.cell_draft(cell))
}

fn needs_tokens(text: &str) -> bool {
    text.contains(CUSTOM_EMOJI_MARK) || !emoji_pictures::pictures(text).is_empty()
}

impl Composer {
    pub(super) fn cell_inputs(&self) -> impl Iterator<Item = &Entity<TextareaState>> {
        self.tables
            .values()
            .flat_map(|view| view.cells.iter().flatten())
    }

    /// Each cell's input with what it holds.
    pub(super) fn cell_drafts(&self, cx: &App) -> Vec<(Entity<TextareaState>, Draft)> {
        let mut drafts = Vec::new();
        for (id, view) in &self.tables {
            let line = self.table_line(id, cx);
            let Some(table) = line.and_then(|line| self.draft.table(line)) else {
                continue;
            };
            for (row, inputs) in view.cells.iter().enumerate() {
                for (column, input) in inputs.iter().enumerate() {
                    drafts.push((input.clone(), table.cell_draft(Cell::new(row, column))));
                }
            }
        }
        drafts
    }

    fn table_tokens(&self, cx: &App) -> Vec<(Range<usize>, String)> {
        self.input
            .read(cx)
            .tokens()
            .iter()
            .filter(|span| is_table_token(span.token()))
            .map(|span| (span.range(), span.token().id().to_string()))
            .collect()
    }

    fn table_line(&self, token_id: &str, cx: &App) -> Option<usize> {
        let (range, _) = self
            .table_tokens(cx)
            .into_iter()
            .find(|(_, id)| id == token_id)?;
        let index = self.draft.line_at(range.start);
        self.draft.table(index).is_some().then_some(index)
    }

    /// Every table line gets its token and cell inputs; inputs follow the draft's cells.
    pub(super) fn sync_tables(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.input.read(cx).value().as_ref() != self.draft.text() {
            return;
        }
        let ranges = self.draft.line_ranges();
        let tokens = self.table_tokens(cx);
        for (index, line) in ranges.iter().enumerate() {
            if self.draft.table(index).is_none() || tokens.iter().any(|(range, _)| range == line) {
                continue;
            }
            self.table_counter += 1;
            let token = token(self.table_counter);
            self.input.update(cx, |state, cx| {
                let selection = state.selected_range();
                if state
                    .replace_range_with_token(line.clone(), token, window, cx)
                    .is_ok()
                {
                    state.set_selected_range(selection, cx);
                }
            });
        }
        let tokens = self.table_tokens(cx);
        self.tables
            .retain(|id, _| tokens.iter().any(|(_, token_id)| token_id == id));
        if self
            .table_selection
            .as_ref()
            .is_some_and(|(id, _)| !self.tables.contains_key(id))
        {
            self.table_selection = None;
        }
        for (range, id) in tokens {
            let Some(table) = self.draft.table(self.draft.line_at(range.start)).cloned() else {
                continue;
            };
            self.sync_table_view(&id, &table, window, cx);
        }
        self.sync_rules(window, cx);
        self.sync_code_headers(window, cx);
        self.sync_custom_emoji(window, cx);
        self.sync_emoji_pictures(window, cx);
    }

    fn sync_table_view(
        &mut self,
        token_id: &str,
        table: &Table,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shape = (table.row_count(), table.column_count());
        if self
            .tables
            .get(token_id)
            .is_some_and(|view| view.shape() == shape)
        {
            let cells = self.tables[token_id].cells.clone();
            for (row, inputs) in cells.iter().enumerate() {
                for (column, input) in inputs.iter().enumerate() {
                    let cell = Cell::new(row, column);
                    let state = input.read(cx);
                    let text = table.cell(cell).unwrap_or_default();
                    if state.value().as_ref() == text && !needs_tokens(text) {
                        continue;
                    }
                    // Undo can replace the emoji ID without changing the marker text.
                    let content = cell_content(table, cell);
                    if state.content() != content {
                        input.update(cx, |state, cx| state.set_value(content, window, cx));
                    }
                }
            }
            if let Some(view) = self.tables.get_mut(token_id) {
                view.header_rows = table.header_rows();
                view.merged = table.merged().to_vec();
            }
            self.style_cells(token_id, table, cx);
            return;
        }
        if self
            .table_selection
            .as_ref()
            .is_some_and(|(id, _)| id == token_id)
        {
            self.table_selection = None;
        }
        let mut subscriptions = Vec::new();
        let cells: Vec<Vec<Entity<TextareaState>>> = table
            .rows
            .iter()
            .enumerate()
            .map(|(row, texts)| {
                texts
                    .iter()
                    .enumerate()
                    .map(|(column, text)| {
                        let cell = Cell::new(row, column);
                        let input = cx.new(|cx| {
                            let mut state =
                                TextareaState::new(window, cx).auto_grow(1, CELL_MAX_ROWS);
                            if needs_tokens(text) {
                                state.set_value(cell_content(table, cell), window, cx);
                                state
                            } else {
                                state.default_value(text.clone())
                            }
                        });
                        let id = token_id.to_owned();
                        subscriptions.push(cx.subscribe_in(
                            &input,
                            window,
                            move |this, _, event: &InputEvent, window, cx| {
                                this.on_cell_event(&id, cell, event, window, cx)
                            },
                        ));
                        let id = token_id.to_owned();
                        subscriptions.push(cx.observe(&input, move |this, input, cx| {
                            if this.active_cell.as_ref().is_some_and(|(table_id, active)| {
                                *table_id == id && *active == cell
                            }) && this
                                .table_selection
                                .as_ref()
                                .is_some_and(|(table_id, _)| *table_id == id)
                                && !cell_caret_is_at_end(&input, cx)
                            {
                                this.table_selection = None;
                                cx.notify();
                            }
                        }));
                        input
                    })
                    .collect()
            })
            .collect();
        let styles = cells
            .iter()
            .map(|inputs| {
                inputs
                    .iter()
                    .map(|input| {
                        input.update(cx, |state, cx| {
                            (
                                state.create_decorations_collection(Vec::new(), cx),
                                state.create_range_decorations_collection(Vec::new(), cx),
                            )
                        })
                    })
                    .collect()
            })
            .collect();
        self.tables.insert(
            token_id.to_owned(),
            TableView {
                context_press: Rc::default(),
                cells,
                styles,
                header_rows: table.header_rows(),
                merged: table.merged().to_vec(),
                _subscriptions: subscriptions,
            },
        );
        self.style_cells(token_id, table, cx);
    }

    fn style_cells(&self, token_id: &str, table: &Table, cx: &mut App) {
        let Some(view) = self.tables.get(token_id) else {
            return;
        };
        let mono = cx.theme().mono_font_family.clone();
        for (row, styles) in view.styles.iter().enumerate() {
            for (column, (text, ranges)) in styles.iter().enumerate() {
                let cell = Cell::new(row, column);
                let marks = table.cell_marks(cell);
                // The first font for a byte wins, as in `draft_style`.
                let mut text_styles = emoji_fonts(table.cell(cell).unwrap_or_default());
                let (mark_styles, fills) = marks_style(marks, mono.clone());
                text_styles.extend(mark_styles);
                text.set(text_styles, cx);
                ranges.set(fills, cx);
            }
        }
    }

    pub(super) fn cell_format(&self, window: &Window, cx: &App) -> Option<CellFormat> {
        let (token_id, cell) = self.focused_cell(window, cx)?;
        let index = self.table_line(&token_id, cx)?;
        let draft = self.draft.table(index)?.cell_draft(cell);
        let selection = self.cell_input(&token_id, cell)?.read(cx).selected_range();
        let pending = self
            .cell_style
            .as_ref()
            .filter(|(id, at, _)| *id == token_id && *at == cell)
            .map(|(_, _, style)| style.clone());
        Some(CellFormat {
            draft,
            selection,
            pending,
        })
    }

    /// `false` when no table cell has the keyboard, so the composer's text takes the format.
    pub(super) fn format_cell(
        &mut self,
        typing: impl FnOnce(&mut TypingStyle, &[MarkKind]),
        apply: impl FnOnce(&mut Draft, Range<usize>),
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((token_id, cell)) = self.focused_cell(window, cx) else {
            return false;
        };
        let Some(index) = self.table_line(&token_id, cx) else {
            return true;
        };
        let (Some(mut table), Some(input)) = (
            self.draft.table(index).cloned(),
            self.cell_input(&token_id, cell),
        ) else {
            return true;
        };
        let selection = input.read(cx).selected_range();
        let mut draft = table.cell_draft(cell);
        if selection.is_empty() {
            let cursor = selection.start;
            let mut pending = self
                .cell_style
                .take()
                .filter(|(id, at, style)| *id == token_id && *at == cell && style.at == cursor)
                .map_or_else(
                    || TypingStyle {
                        at: cursor,
                        ..TypingStyle::default()
                    },
                    |(_, _, style)| style,
                );
            typing(&mut pending, &draft.style_at(cursor));
            self.cell_style = (!pending.is_empty()).then_some((token_id, cell, pending));
        } else {
            apply(&mut draft, selection);
            table.set_cell_draft(cell, &draft);
            self.draft.set_table(index, table.clone());
            self.record(StepKind::Other, cx);
            self.style_cells(&token_id, &table, cx);
            self.schedule_draft_save(cx);
        }
        cx.notify();
        true
    }

    fn on_cell_event(
        &mut self,
        token_id: &str,
        cell: Cell,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Focus => {
                if self
                    .active_cell
                    .as_ref()
                    .is_none_or(|(id, active)| id != token_id || *active != cell)
                {
                    self.table_selection = None;
                }
                self.active_cell = Some((token_id.to_owned(), cell));
                self.table_picker = None;
            }
            InputEvent::Change => {
                let Some(index) = self.table_line(token_id, cx) else {
                    return;
                };
                let Some(input) = self.cell_input(token_id, cell) else {
                    return;
                };
                let (text, cursor) = {
                    let state = input.read(cx);
                    (state.value().to_string(), state.cursor())
                };
                let Some(mut table) = self.draft.table(index).cloned() else {
                    return;
                };
                if table.cell(cell) == Some(text.as_str()) {
                    return;
                }
                self.table_selection = None;
                let typing = self
                    .cell_style
                    .take()
                    .filter(|(id, at, _)| id == token_id && *at == cell)
                    .map(|(_, _, style)| style);
                let mut draft = table.cell_draft(cell);
                draft.apply_inline_edit(&text, cursor, typing.as_ref());
                table.set_cell_draft(cell, &draft);
                self.draft.set_table(index, table.clone());
                self.style_cells(token_id, &table, cx);
                self.sync_cell_pictures(&input, &draft, window, cx);
                self.record(
                    StepKind::CellTyping {
                        table: token_number(token_id),
                        row: cell.row,
                        column: cell.column,
                    },
                    cx,
                );
                self.schedule_draft_save(cx);
            }
            _ => {}
        }
        cx.notify();
    }

    pub(super) fn cell_input(&self, token_id: &str, cell: Cell) -> Option<Entity<TextareaState>> {
        self.tables
            .get(token_id)?
            .cells
            .get(cell.row)?
            .get(cell.column)
            .cloned()
    }

    pub(super) fn focused_cell_input(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<Entity<TextareaState>> {
        let (token_id, cell) = self.focused_cell(window, cx)?;
        self.cell_input(&token_id, cell)
    }

    /// Leave ordinary text selections to the cell's native copy and cut handlers.
    pub(super) fn copy_cell_emoji(
        &mut self,
        id: &str,
        cell: Cell,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TextareaState>> {
        let input = self.cell_input(id, cell)?;
        let state = input.read(cx);
        let selection = state.selected_range();
        if !state.value()[selection.clone()].contains(CUSTOM_EMOJI_MARK) {
            return None;
        }
        let table = self.draft.table(self.table_line(id, cx)?)?;
        let lines = table.cell_draft(cell).slice(selection);
        let text = Draft::from_lines(&lines).plain_text();
        cx.write_to_clipboard(ClipboardItem::new_string_with_json_metadata(text, lines));
        Some(input)
    }

    /// The cell that has the keyboard, if any.
    pub(super) fn focused_cell(&self, window: &Window, cx: &App) -> Option<(String, Cell)> {
        self.tables.iter().find_map(|(id, view)| {
            view.cells.iter().enumerate().find_map(|(row, inputs)| {
                inputs.iter().enumerate().find_map(|(column, input)| {
                    input
                        .focus_handle(cx)
                        .is_focused(window)
                        .then(|| (id.clone(), Cell::new(row, column)))
                })
            })
        })
    }

    pub(super) fn focus_cell(
        &mut self,
        token_id: &str,
        cell: Cell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cell = self
            .tables
            .get(token_id)
            .and_then(|view| view.merged.iter().find(|merged| merged.covers(cell)))
            .map_or(cell, |merged| Cell::new(merged.row, merged.column));
        let Some(input) = self.cell_input(token_id, cell) else {
            return;
        };
        input.update(cx, |state, cx| {
            let end = state.value().len();
            state.focus(window, cx);
            state.set_selected_range(end..end, cx);
        });
        self.active_cell = Some((token_id.to_owned(), cell));
        cx.notify();
    }

    fn token_at_line(&self, index: usize, cx: &App) -> Option<String> {
        let line = self.draft.line_ranges().get(index)?.clone();
        self.table_tokens(cx)
            .into_iter()
            .find(|(range, _)| *range == line)
            .map(|(_, id)| id)
    }

    pub(super) fn focus_table_line(
        &mut self,
        index: usize,
        last: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(token_id) = self.token_at_line(index, cx) else {
            return;
        };
        let Some(table) = self.draft.table(index) else {
            return;
        };
        let cell = if last {
            table.last_cell()
        } else {
            Cell::new(0, 0)
        };
        self.focus_cell(&token_id, cell, window, cx);
    }

    pub(super) fn insert_table(
        &mut self,
        rows: usize,
        columns: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.table_picker = None;
        let cursor = match self.focused_cell(window, cx) {
            Some((token_id, _)) => self
                .table_line(&token_id, cx)
                .map_or(self.selection(cx).end, |index| {
                    self.draft.line_ranges()[index].end
                }),
            None => self.selection(cx).end,
        };
        let index = self.draft.insert_table(cursor, Table::new(rows, columns));
        let after = self.draft.line_ranges()[index].end;
        self.commit(Some(after), window, cx);
        self.focus_table_line(index, false, window, cx);
    }

    fn leave_table(
        &mut self,
        token_id: &str,
        below: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.table_line(token_id, cx) else {
            return;
        };
        let cursor = self.draft.line_beside_table(index, below);
        self.active_cell = None;
        self.table_selection = None;
        self.focus(window, cx);
        self.commit(Some(cursor), window, cx);
    }

    /// Tab, Shift+Tab, Up and Down while a cell has the keyboard. `false` leaves the key to
    /// the cell.
    pub(super) fn table_key(
        &mut self,
        key: TableKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((token_id, cell)) = self.focused_cell(window, cx) else {
            return false;
        };
        let Some(index) = self.table_line(&token_id, cx) else {
            return false;
        };
        let Some(mut table) = self.draft.table(index).cloned() else {
            return false;
        };
        let Some(input) = self.cell_input(&token_id, cell) else {
            return false;
        };
        self.table_selection = None;
        let target = match key {
            TableKey::Next => {
                let (next, added_row) = table.next_cell(cell);
                if added_row {
                    self.draft.set_table(index, table);
                    self.record(StepKind::Other, cx);
                    self.sync_tables(window, cx);
                    self.schedule_draft_save(cx);
                }
                next
            }
            TableKey::Previous => table.previous_cell(cell),
            TableKey::Down if !caret_on_last_line(input.read(cx)) => return false,
            TableKey::Up if !caret_on_first_line(input.read(cx)) => return false,
            TableKey::Down if table.row_below(cell) >= table.row_count() => {
                self.leave_table(&token_id, true, window, cx);
                return true;
            }
            TableKey::Up if cell.row == 0 => {
                self.leave_table(&token_id, false, window, cx);
                return true;
            }
            TableKey::Down => Cell::new(table.row_below(cell), cell.column),
            TableKey::Up => Cell::new(cell.row - 1, cell.column),
        };
        self.focus_cell(&token_id, target, window, cx);
        true
    }

    pub(super) fn edit_table(
        &mut self,
        edit: TableEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((token_id, cell)) = self
            .focused_cell(window, cx)
            .or_else(|| self.active_cell.clone())
        else {
            return;
        };
        let Some(index) = self.table_line(&token_id, cx) else {
            return;
        };
        let Some(mut table) = self.draft.table(index).cloned() else {
            return;
        };
        self.table_selection = None;
        match table.apply(edit, cell) {
            Some(target) => {
                self.cell_style = None;
                self.draft.set_table(index, table);
                self.record(StepKind::Other, cx);
                self.sync_tables(window, cx);
                self.schedule_draft_save(cx);
                self.focus_cell(&token_id, target, window, cx);
            }
            None => {
                let cursor = self.draft.remove_table(index);
                self.active_cell = None;
                self.focus(window, cx);
                self.commit(Some(cursor), window, cx);
            }
        }
        cx.notify();
    }

    /// The caret never rests on a table's line: coming from above it enters the first
    /// cell, from below the first cell of the last row. Only a move without an edit
    /// counts, so a paste that passes the table on its way does not enter it.
    pub(super) fn redirect_caret_from_table(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.input.read(cx);
        let selection = state.selected_range();
        let focused = state.focus_handle(cx).is_focused(window);
        let value = state.value();
        if value.as_ref() != self.caret_text {
            self.caret_text = value.to_string();
            self.caret_before_table = selection.start;
            return;
        }
        if !focused || !selection.is_empty() || value.as_ref() != self.draft.text() {
            return;
        }
        let Some(index) = self.draft.table_at(selection.start) else {
            self.caret_before_table = selection.start;
            return;
        };
        let line = self.draft.line_ranges()[index].clone();
        let from_below = self.caret_before_table > line.end;
        let resting = if from_below {
            self.draft
                .line_ranges()
                .get(index + 1)
                .map_or(line.end, |next| next.start)
        } else {
            line.start.saturating_sub(1)
        };
        self.input.update(cx, |state, cx| {
            state.set_selected_range(resting..resting, cx)
        });
        self.caret_before_table = resting;
        let token = self.token_at_line(index, cx);
        let Some(token_id) = token else {
            return;
        };
        let row = if from_below {
            self.draft
                .table(index)
                .map_or(0, |table| table.row_count() - 1)
        } else {
            0
        };
        self.focus_cell(&token_id, Cell::new(row, 0), window, cx);
    }

    pub(super) fn in_table(&self, window: &Window, cx: &App) -> bool {
        self.focused_cell(window, cx).is_some()
    }

    /// Ctrl+Alt+= and Ctrl+Alt+- or the format bar buttons; only inside a table, like Teams.
    pub(super) fn open_table_menu(
        &mut self,
        kind: TableLineMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.in_table(window, cx) {
            return false;
        }
        self.table_picker = None;
        self.table_menu = Some(TableMenu::new(kind));
        if !self.format_bar_open() {
            self.set_format_bar(true, cx);
        }
        cx.notify();
        true
    }

    /// The format bar button closes its open menu, the shortcut keeps it open.
    pub(super) fn press_table_menu(
        &mut self,
        kind: TableLineMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.table_menu = None;
        if self.menus_at_press.table_menu != Some(kind) {
            self.open_table_menu(kind, window, cx);
        }
    }

    pub(super) fn accept_table_menu(
        &mut self,
        edit: Option<TableEdit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.table_menu.take() else {
            return;
        };
        self.edit_table(edit.unwrap_or(menu.chosen()), window, cx);
    }

    pub(super) fn compact_table_remove_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::views::format_toolbar::{self, ButtonState, FormatButton};
        use teams_core::FormatState;

        let kind = TableLineMenu::Remove;
        let menu = self.table_menu.is_some_and(|menu| menu.kind == kind);
        let composer = cx.weak_entity();
        format_toolbar::button(
            FormatButton::TableRemoveLine,
            ButtonState::enabled(if menu {
                FormatState::On
            } else {
                FormatState::Off
            }),
            std::rc::Rc::new(move |_, _, cx| {
                let _ = composer.update(cx, |this, cx| {
                    let open = menu || this.menus_at_press.table_menu == Some(kind);
                    this.table_menu = (!open).then(|| TableMenu::new(kind));
                    cx.notify();
                });
            }),
            self.render_table_menu(kind, cx),
        )
        .debug_selector(|| "composer/table-remove".into())
    }

    pub(super) fn render_table_menu(
        &self,
        kind: TableLineMenu,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.table_menu.filter(|menu| menu.kind == kind)?;
        let rows = kind.edits().iter().enumerate().map(|(index, edit)| {
            let edit = *edit;
            div()
                .id(ElementId::Name(format!("table-menu-{edit:?}").into()))
                .role(Role::MenuItem)
                .aria_label(edit_label(edit))
                .debug_selector(move || format!("composer/table-menu-{edit:?}").into())
                .px(px(MENU_ROW_PADDING_X))
                .py(px(MENU_ROW_PADDING_Y))
                .rounded(px(6.))
                .text_size(theme::text_label())
                .text_color(theme::text())
                .cursor_pointer()
                .when(index == menu.highlighted, |row| {
                    row.bg(theme::popup_hover())
                })
                .hover(|row| row.bg(theme::popup_hover()))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.accept_table_menu(Some(edit), window, cx)
                }))
                .child(edit_label(edit))
        });
        Some(
            v_flex()
                .id("table-line-menu")
                .role(Role::Menu)
                .aria_label(kind.button().menu_label())
                .child(row_spoken(menu.highlighted, edit_label(menu.chosen())))
                .min_w(px(MENU_WIDTH))
                .p(px(MENU_PADDING))
                .rounded(px(10.))
                .flyout_surface()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.table_menu = None;
                    cx.notify();
                }))
                .children(rows)
                .into_any_element(),
        )
    }

    pub(super) fn open_table_picker(&mut self, cx: &mut Context<Self>) {
        self.table_picker = Some(TablePicker {
            rows: 1,
            columns: 1,
        });
        cx.notify();
    }

    pub(super) fn render_table_picker(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.table_picker.as_ref()?;
        let size = tr_with(
            "composer.table.insert",
            &[
                ("columns", &picker.columns.to_string()),
                ("rows", &picker.rows.to_string()),
            ],
        );
        let grid = v_flex()
            .gap(px(PICKER_GAP))
            .children((1..=PICKER_ROWS).map(|row| {
                h_flex()
                    .gap(px(PICKER_GAP))
                    .children((1..=PICKER_COLUMNS).map(|column| {
                        let covered = row <= picker.rows && column <= picker.columns;
                        div()
                            .id(ElementId::Name(format!("table-size-{row}-{column}").into()))
                            .button_named(format!("{row} × {column}"))
                            .size(px(PICKER_SQUARE))
                            .rounded(px(2.))
                            .bg(if covered {
                                theme::accent().opacity(0.6)
                            } else {
                                theme::border_strong()
                            })
                            .cursor_pointer()
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered && let Some(picker) = this.table_picker.as_mut() {
                                    picker.rows = row;
                                    picker.columns = column;
                                    cx.notify();
                                }
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.insert_table(row, column, window, cx)
                            }))
                    }))
            }));
        Some(
            v_flex()
                .id("table-picker")
                .group_named(FormatButton::Table.menu_label())
                .child(row_spoken(
                    picker.rows * (PICKER_COLUMNS + 1) + picker.columns,
                    size.clone(),
                ))
                .p(px(10.))
                .gap(px(8.))
                .rounded(px(10.))
                .flyout_surface()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.table_picker = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(size),
                )
                .child(grid)
                .into_any_element(),
        )
    }

    pub(super) fn select_table_line(
        &mut self,
        action: &SelectTableLine,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cell = Cell::new(action.row, action.column);
        if self.cell_input(&action.token_id, cell).is_none() {
            return;
        }
        self.focus_cell(&action.token_id, cell, window, cx);
        self.table_selection = Some((action.token_id.clone(), action.line));
        cx.notify();
    }

    fn selected_table_line(&self, window: &Window, cx: &App) -> Option<(String, Cell, TableLine)> {
        let (selected_id, line) = self.table_selection.as_ref()?;
        let (id, cell) = self.focused_cell(window, cx)?;
        (*selected_id == id
            && line.includes(cell)
            && self
                .cell_input(&id, cell)
                .is_some_and(|input| cell_caret_is_at_end(&input, cx)))
        .then_some((id, cell, *line))
    }

    pub(super) fn copy_table_line(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some((id, _, line)) = self.selected_table_line(window, cx) else {
            return false;
        };
        let Some(table) = self
            .table_line(&id, cx)
            .and_then(|index| self.draft.table(index))
        else {
            return false;
        };
        let (rows, columns) = line.cells(table);
        let header_rows = rows
            .clone()
            .take_while(|row| *row < table.header_rows())
            .count();
        let cells = rows
            .map(|row| {
                columns
                    .clone()
                    .map(|column| {
                        let cell = Cell::new(row, column);
                        (
                            table.cell(cell).unwrap_or_default().to_owned(),
                            table.cell_marks(cell).to_vec(),
                        )
                    })
                    .collect()
            })
            .collect();
        let table = Table::from_rich_rows(cells).with_header_rows(header_rows);
        let lines = vec![DraftLine {
            kind: LineKind::Table(table),
            number: None,
            content: TABLE_MARK.to_string(),
            marks: Vec::new(),
        }];
        let text = Draft::from_lines(&lines).plain_text();
        cx.write_to_clipboard(ClipboardItem::new_string_with_json_metadata(text, lines));
        true
    }

    pub(super) fn clear_table_line(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((id, cell, line)) = self.selected_table_line(window, cx) else {
            return false;
        };
        let Some(index) = self.table_line(&id, cx) else {
            return false;
        };
        let Some(mut table) = self.draft.table(index).cloned() else {
            return false;
        };
        let (rows, columns) = line.cells(&table);
        for row in rows {
            for column in columns.clone() {
                table.set_cell_draft(Cell::new(row, column), &Draft::default());
            }
        }
        self.cell_style = None;
        self.draft.set_table(index, table);
        self.record(StepKind::Other, cx);
        self.sync_tables(window, cx);
        self.schedule_draft_save(cx);
        self.focus_cell(&id, cell, window, cx);
        true
    }

    /// The table token: a grid of cell inputs over the full width, solid lines like Teams.
    /// The editor leaves a selected token's highlight to the token, so a selection over the
    /// table tints every cell in the text selection color.
    pub(super) fn render_table_token(
        &self,
        token_id: &str,
        width: Pixels,
        selected: bool,
        composer: WeakEntity<Composer>,
    ) -> Option<AnyElement> {
        let view = self.tables.get(token_id)?;
        let line = self
            .table_selection
            .as_ref()
            .filter(|(id, _)| id == token_id)
            .map(|(_, line)| *line);
        let draft_input = self.input.clone();
        let cell_composer = composer.clone();
        let rows = view.cells.iter().enumerate().map(|(row, inputs)| {
            h_flex()
                .w_full()
                .items_stretch()
                .when(row < view.header_rows, |line| {
                    line.bg(theme::table_header())
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_strong())
                })
                .children(inputs.iter().enumerate().filter_map(|(column, input)| {
                    let place = CellPlace::of(&view.merged, Cell::new(row, column));
                    let share = relative(place.columns() as f32 / inputs.len() as f32);
                    let frame = div()
                        .map(|cell| match view.merged.is_empty() {
                            true => cell.flex_1(),
                            false => cell.flex_none().w(share),
                        })
                        .min_w_0()
                        .px(px(CELL_PADDING_X))
                        .py(px(CELL_PADDING_Y))
                        .border_r_1()
                        .when(!place.open(), |cell| cell.border_b_1())
                        .border_color(theme::border_strong());
                    match place {
                        CellPlace::Covered => return None,
                        CellPlace::Below { .. } => return Some(frame),
                        CellPlace::Single | CellPlace::Start { .. } => {}
                    }
                    let token_id = token_id.to_owned();
                    let focus_input = input.clone();
                    let cell = Cell::new(row, column);
                    let menu_composer = cell_composer.clone();
                    let menu_table_id = token_id.clone();
                    let press_composer = cell_composer.clone();
                    let picture_composer = cell_composer.clone();
                    let press_table_id = token_id.clone();
                    let press = view.context_press.clone();
                    let release = press.clone();
                    let cell_selected = selected || line.is_some_and(|line| line.includes(cell));
                    let cell_view = frame
                        .capture_any_mouse_down(move |event, window, cx| {
                            if event.button != MouseButton::Right {
                                return;
                            }
                            let selected = press_composer
                                .read_with(cx, |this, cx| {
                                    this.selected_table_line(window, cx).is_some_and(
                                        |(id, _, line)| id == press_table_id && line.includes(cell),
                                    )
                                })
                                .unwrap_or(false);
                            press.set(selected.then_some(cell));
                            if selected {
                                cx.stop_propagation();
                            }
                        })
                        .capture_any_mouse_up(move |event, window, cx| {
                            if event.button != MouseButton::Right || release.take() != Some(cell) {
                                return;
                            }
                            let opened = menu_composer
                                .update(cx, |this, cx| {
                                    if !this.selected_table_line(window, cx).is_some_and(
                                        |(id, _, line)| id == menu_table_id && line.includes(cell),
                                    ) {
                                        return false;
                                    }
                                    this.focus_cell(&menu_table_id, cell, window, cx);
                                    let menu =
                                        table_menu(NativeMenu::new(), &menu_table_id, row, column);
                                    let position = event.position;
                                    cx.defer_in(window, move |_, window, cx| {
                                        menu.show(position, window, cx)
                                    });
                                    true
                                })
                                .unwrap_or(false);
                            if opened {
                                cx.stop_propagation();
                            }
                        })
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            if !focus_input.focus_handle(cx).is_focused(window) {
                                focus_input.update(cx, |state, cx| state.focus(window, cx));
                            }
                        })
                        .when(cell_selected, |cell| cell.bg(theme::selection()))
                        .when(cell_selected && !selected, |cell| {
                            cell.debug_selector(move || {
                                format!("composer/table-selected-cell-{row}-{column}").into()
                            })
                        })
                        .child(
                            Textarea::new(input)
                                .token(move |context, _, cx| {
                                    let picture = picture_composer.read_with(cx, |composer, cx| {
                                        let directory = &composer.app.read(cx).directory;
                                        emoji_pictures::render(context, directory)
                                    });
                                    if let Ok(Some(picture)) = picture {
                                        return picture;
                                    }
                                    div()
                                        .h(context.line_height())
                                        .when(context.is_selected(), |cell| {
                                            cell.bg(theme::selection())
                                        })
                                        .child(context.token().label().clone())
                                        .into_any_element()
                                })
                                .appearance(false)
                                .bordered(false)
                                .small()
                                .context_menu(move |menu, _, _| {
                                    table_menu(menu, &token_id, row, column)
                                }),
                        );
                    Some(cell_view)
                }))
        });
        let release_inside = view.context_press.clone();
        let release_outside = release_inside.clone();
        Some(
            v_flex()
                .id(ElementId::Name(format!("composer-{token_id}").into()))
                .on_mouse_up(MouseButton::Right, move |_, _, _| release_inside.set(None))
                .on_mouse_up_out(MouseButton::Right, move |_, _, _| release_outside.set(None))
                .when(selected, |table| {
                    table.debug_selector(|| SELECTED_TABLE_TAG.into())
                })
                .w(width)
                .my(px(TABLE_MARGIN))
                .border_t_1()
                .border_l_1()
                .border_color(theme::border_strong())
                .capture_any_mouse_down(move |event, _, cx| {
                    if event.button == MouseButton::Left {
                        let _ = composer.update(cx, |this, cx| {
                            if this.table_selection.take().is_some() {
                                cx.notify();
                            }
                        });
                    }
                })
                .on_any_mouse_down(move |event, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if event.button == MouseButton::Left
                        && !draft_input.read(cx).selected_range().is_empty()
                    {
                        draft_input.update(cx, |state, cx| {
                            let cursor = state.cursor();
                            state.set_selected_range(cursor..cursor, cx);
                        });
                    }
                })
                .children(rows)
                .into_any_element(),
        )
    }
}

fn cell_caret_is_at_end(input: &Entity<TextareaState>, cx: &App) -> bool {
    let state = input.read(cx);
    let end = state.value().len();
    state.selected_range() == (end..end)
}

fn edit_label(edit: TableEdit) -> String {
    tr(match edit {
        TableEdit::InsertRowAbove => "composer.table_edit.insert_row_above",
        TableEdit::InsertRowBelow => "composer.table_edit.insert_row_below",
        TableEdit::InsertColumnLeft => "composer.table_edit.insert_column_left",
        TableEdit::InsertColumnRight => "composer.table_edit.insert_column_right",
        TableEdit::DeleteRow => "composer.table_edit.delete_row",
        TableEdit::DeleteColumn => "composer.table_edit.delete_column",
        TableEdit::DeleteTable => "composer.table_edit.delete_table",
    })
}

fn table_menu(menu: NativeMenu, token_id: &str, row: usize, column: usize) -> NativeMenu {
    let select = |line| {
        Box::new(SelectTableLine::new(
            token_id.to_owned(),
            Cell::new(row, column),
            line,
        ))
    };
    let menu = menu
        .menu(
            tr("composer.table_edit.select_row"),
            select(TableLine::Row(row)),
        )
        .menu(
            tr("composer.table_edit.select_column"),
            select(TableLine::Column(column)),
        )
        .separator();
    let menu = TableEdit::INSERTS
        .into_iter()
        .fold(menu, |menu, edit| {
            menu.menu(edit_label(edit), edit_action(edit))
        })
        .separator();
    TableEdit::DELETES
        .into_iter()
        .fold(menu, |menu, edit| {
            menu.menu(edit_label(edit), edit_action(edit))
        })
        .separator()
        .menu(tr("app_menu.cut"), Box::new(Cut))
        .menu(tr("app_menu.copy"), Box::new(Copy))
        .menu(tr("app_menu.paste"), Box::new(Paste))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TableKey {
    Next,
    Previous,
    Up,
    Down,
}

fn edit_action(edit: TableEdit) -> Box<dyn Action> {
    match edit {
        TableEdit::InsertRowAbove => Box::new(InsertTableRowAbove),
        TableEdit::InsertRowBelow => Box::new(InsertTableRowBelow),
        TableEdit::InsertColumnLeft => Box::new(InsertTableColumnLeft),
        TableEdit::InsertColumnRight => Box::new(InsertTableColumnRight),
        TableEdit::DeleteRow => Box::new(DeleteTableRow),
        TableEdit::DeleteColumn => Box::new(DeleteTableColumn),
        TableEdit::DeleteTable => Box::new(DeleteTable),
    }
}

pub(super) type TableViews = HashMap<String, TableView>;

#[cfg(test)]
mod tests {
    use gpui_kit::component::input::InputContent;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use teams_core::{Cell, Draft, Table, TableEdit};

    use super::{Composer, TableLineMenu, TableMenu, custom_emoji};
    use crate::app_state::{AppState, Mode};

    fn emoji_table(key: &str) -> Table {
        let mut cell = Draft::plain("éX");
        cell.replace_with_custom_emoji(2..3, key);
        let mut table = Table::new(1, 1);
        table.set_cell_draft(Cell::new(0, 0), &cell);
        table
    }

    #[test]
    fn custom_emoji_cell_preserves_adjacent_pasted_ids_in_display_order() {
        let mut draft = Draft::plain("| icons |\n| --- |\n| XX |");
        for key in ["wave;demo-wave", "cat;demo-cat"] {
            let at = draft.text().find('X').unwrap();
            draft.replace_with_custom_emoji(at..at + 1, key);
        }
        let draft = draft.into_markdown();
        let table = draft.table(0).unwrap();
        let content = super::cell_content(table, Cell::new(1, 0));
        let labels: Vec<&str> = content
            .tokens()
            .iter()
            .map(|span| span.token().label().as_ref())
            .collect();
        assert_eq!(labels, [":wave:", ":cat:"]);
        assert_eq!(table.plain_text(), "icons\n:wave::cat:");
    }

    #[gpui_kit::test]
    fn custom_emoji_cell_shows_shortcodes_and_keeps_identity_on_edit(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.update(super::super::bind_keys);
        let (handle, composer) = cx.update(|cx| {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            let app = cx.new(|_| {
                AppState::new(
                    store,
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                )
            });
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| Composer::new(app, window, cx))
            })
            .unwrap()
        });
        let input = cx
            .update_window(handle, |_, window, cx| {
                let input = composer.update(cx, |this, cx| {
                    let mut draft = Draft::default();
                    let line = draft.insert_table(0, emoji_table("cat;demo-cat"));
                    let content = InputContent::new(draft.text().to_owned());
                    this.load_draft(draft, content, window, cx);
                    this.focus_table_line(line, false, window, cx);
                    let input = this.focused_cell_input(window, cx).unwrap();
                    let token = &input.read(cx).tokens()[0];
                    assert_eq!(token.range(), 2..5);
                    assert_eq!(token.token().label().as_ref(), ":cat:");

                    this.draft.set_table(line, emoji_table("wave;demo-wave"));
                    this.sync_tables(window, cx);
                    let token = input.read(cx).tokens()[0].token();
                    assert_eq!(custom_emoji::key(token), Some("wave;demo-wave"));
                    assert_eq!(token.label().as_ref(), ":wave:");
                    input
                });
                window.render_frame(cx);
                input.update(cx, |state, cx| {
                    state.set_selected_range(5..5, cx);
                    state.replace("!", window, cx);
                });
                input
            })
            .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let html = composer.read(cx).outgoing(cx).unwrap().html();
            assert!(html.contains(r#"itemid="wave;demo-wave""#));
            assert!(html.contains("!</td>"));
        });
        let (copy, cut) = if cfg!(target_os = "macos") {
            ("cmd-c", "cmd-x")
        } else {
            ("ctrl-c", "ctrl-x")
        };
        for (keys, selection, expected) in [(copy, 0..6, "é:wave:!"), (cut, 2..5, ":wave:")] {
            cx.update_window(handle, |_, window, cx| {
                input.update(cx, |state, cx| state.set_selected_range(selection, cx));
                window.press(keys, cx);
            })
            .unwrap();
            cx.run_until_parked();
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some(expected)
            );
        }
        cx.update(|cx| assert_eq!(composer.read(cx).draft.plain_text().trim(), "é!"));
    }

    #[test]
    fn the_line_menus_list_teams_entries_in_teams_order() {
        assert_eq!(
            TableLineMenu::Insert.edits(),
            &[
                TableEdit::InsertColumnRight,
                TableEdit::InsertColumnLeft,
                TableEdit::InsertRowAbove,
                TableEdit::InsertRowBelow
            ]
        );
        assert_eq!(
            TableLineMenu::Remove.edits(),
            &[
                TableEdit::DeleteColumn,
                TableEdit::DeleteRow,
                TableEdit::DeleteTable
            ]
        );
    }

    #[test]
    fn the_menu_highlight_wraps_both_ways() {
        let mut menu = TableMenu::new(TableLineMenu::Remove);
        assert_eq!(menu.chosen(), TableEdit::DeleteColumn);
        menu.step(-1);
        assert_eq!(menu.chosen(), TableEdit::DeleteTable);
        menu.step(1);
        menu.step(1);
        assert_eq!(menu.chosen(), TableEdit::DeleteRow);
    }
}
