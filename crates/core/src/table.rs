use serde::{Deserialize, Serialize};

use crate::draft::{CUSTOM_EMOJI_MARK, Draft, Mark, range_within};
use crate::markdown::escape_html;

pub const TABLE_MARK: char = '\u{FFFB}';
pub const PICKER_COLUMNS: usize = 7;
pub const PICKER_ROWS: usize = 5;
const EMPTY_CELL: &str = "&nbsp;";
/// The most cells filling short rows may create (`Table::fills_within_budget`).
const MAX_FILLED_CELLS: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cell {
    pub row: usize,
    pub column: usize,
}

impl Cell {
    pub fn new(row: usize, column: usize) -> Cell {
        Cell { row, column }
    }
}

/// A cell drawn over several rows or columns. The covered places keep empty cells in the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MergedCell {
    pub row: usize,
    pub column: usize,
    pub rows: usize,
    pub columns: usize,
}

impl MergedCell {
    pub fn covers(&self, cell: Cell) -> bool {
        (self.row..self.row + self.rows).contains(&cell.row)
            && (self.column..self.column + self.columns).contains(&cell.column)
    }
}

/// What to draw at a place of the grid. `open` says that the cell goes on in the next row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CellPlace {
    #[default]
    Single,
    Start {
        columns: usize,
        open: bool,
    },
    /// A later row of a merged cell: empty, as wide as the cell.
    Below {
        columns: usize,
        open: bool,
    },
    Covered,
}

impl CellPlace {
    pub fn of(merged: &[MergedCell], cell: Cell) -> CellPlace {
        let Some(over) = merged.iter().find(|merged| merged.covers(cell)) else {
            return CellPlace::Single;
        };
        let columns = over.columns;
        let open = cell.row + 1 < over.row + over.rows;
        match (cell.row == over.row, cell.column == over.column) {
            (_, false) => CellPlace::Covered,
            (true, true) => CellPlace::Start { columns, open },
            (false, true) => CellPlace::Below { columns, open },
        }
    }

    pub fn columns(self) -> usize {
        match self {
            CellPlace::Single => 1,
            CellPlace::Start { columns, .. } | CellPlace::Below { columns, .. } => columns,
            CellPlace::Covered => 0,
        }
    }

    pub fn open(self) -> bool {
        matches!(
            self,
            CellPlace::Start { open: true, .. } | CellPlace::Below { open: true, .. }
        )
    }
}

/// A composer table: text cells with inline formats, every row as wide as the first.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Table {
    pub rows: Vec<Vec<String>>,
    /// Each cell's formats, offsets into its text; empty while no cell has any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    marks: Vec<Vec<Vec<Mark>>>,
    /// How many rows at the top are header rows: pasted `<thead>`/`<th>` or a markdown table's
    /// header. CKEditor's `headingRows`.
    #[serde(default, skip_serializing_if = "is_zero")]
    header_rows: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    merged: Vec<MergedCell>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableEdit {
    InsertRowAbove,
    InsertRowBelow,
    InsertColumnLeft,
    InsertColumnRight,
    DeleteRow,
    DeleteColumn,
    DeleteTable,
}

impl TableEdit {
    pub const INSERTS: [TableEdit; 4] = [
        TableEdit::InsertRowAbove,
        TableEdit::InsertRowBelow,
        TableEdit::InsertColumnLeft,
        TableEdit::InsertColumnRight,
    ];
    pub const DELETES: [TableEdit; 3] = [
        TableEdit::DeleteRow,
        TableEdit::DeleteColumn,
        TableEdit::DeleteTable,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TableEdit::InsertRowAbove => "Insert row above",
            TableEdit::InsertRowBelow => "Insert row below",
            TableEdit::InsertColumnLeft => "Insert column to the left",
            TableEdit::InsertColumnRight => "Insert column to the right",
            TableEdit::DeleteRow => "Delete row",
            TableEdit::DeleteColumn => "Delete column",
            TableEdit::DeleteTable => "Delete table",
        }
    }
}

impl Table {
    pub fn new(rows: usize, columns: usize) -> Table {
        Table {
            rows: vec![vec![String::new(); columns.max(1)]; rows.max(1)],
            marks: Vec::new(),
            header_rows: 0,
            merged: Vec::new(),
        }
    }

    /// `from_rows` with each cell's formats.
    pub fn from_rich_rows(rows: Vec<Vec<(String, Vec<Mark>)>>) -> Table {
        let (texts, marks): (Vec<Vec<String>>, Vec<Vec<Vec<Mark>>>) = rows
            .into_iter()
            .filter(|row| !row.is_empty())
            .map(|row| row.into_iter().unzip())
            .unzip();
        let mut table = Table::from_rows(texts);
        let formatted = marks.iter().flatten().any(|cell| !cell.is_empty());
        if formatted && table.rows.len() == marks.len() {
            let columns = table.column_count();
            table.marks = marks
                .into_iter()
                .zip(&table.rows)
                .map(|(cells, texts)| {
                    let mut row: Vec<Vec<Mark>> = cells
                        .into_iter()
                        .zip(texts)
                        .map(|(cell_marks, text)| Draft::inline(text, &cell_marks).marks().to_vec())
                        .collect();
                    row.resize_with(columns, Vec::new);
                    row
                })
                .collect();
            table.tidy_marks();
        }
        table
    }

    /// Short rows are filled up to the widest one. Check `fills_within_budget` first for rows
    /// from outside the app: one very long row would fill every other row up to it.
    pub fn from_rows(mut rows: Vec<Vec<String>>) -> Table {
        rows.retain(|row| !row.is_empty());
        let columns = rows.iter().map(Vec::len).max().unwrap_or(1);
        for row in &mut rows {
            row.resize(columns, String::new());
        }
        if rows.is_empty() {
            return Table::new(1, 1);
        }
        Table {
            rows,
            marks: Vec::new(),
            header_rows: 0,
            merged: Vec::new(),
        }
    }

    /// Whether filling these rows up to the widest stays within `MAX_FILLED_CELLS`, or within
    /// the cells they already have when those are more.
    pub fn fills_within_budget<Item>(rows: &[Vec<Item>]) -> bool {
        let rows = rows.iter().filter(|row| !row.is_empty());
        let given_cells: usize = rows.clone().map(Vec::len).sum();
        let widest = rows.clone().map(Vec::len).max().unwrap_or(0);
        widest.saturating_mul(rows.count()) <= MAX_FILLED_CELLS.max(given_cells)
    }

    /// The rows of a table from outside the draft (clipboard metadata, a stored message) with
    /// each cell format on whole characters of its cell, and the header rows among them. Rows
    /// may still differ in width: `from_rich_rows` fills them.
    pub fn fitted_rows(&self) -> (Vec<Vec<(String, Vec<Mark>)>>, usize) {
        let rows = self
            .rows
            .iter()
            .enumerate()
            .map(|(row, texts)| {
                texts
                    .iter()
                    .enumerate()
                    .map(|(column, text)| {
                        let marks = self
                            .cell_marks(Cell::new(row, column))
                            .iter()
                            .filter_map(|mark| {
                                Some(Mark {
                                    range: range_within(text, &mark.range)?,
                                    kind: mark.kind.clone(),
                                })
                            })
                            .collect();
                        (text.clone(), marks)
                    })
                    .collect()
            })
            .collect();
        // Empty rows are dropped while rebuilding, so only the header rows that stay count.
        let header_rows = self
            .rows
            .iter()
            .take(self.header_rows)
            .filter(|row| !row.is_empty())
            .count();
        (rows, header_rows)
    }

    pub fn with_header_rows(mut self, header_rows: usize) -> Table {
        self.header_rows = header_rows.min(self.rows.len());
        self
    }

    /// Only merges that lie in the table, do not overlap and cover empty cells: nothing is hidden.
    pub fn with_merged(mut self, merged: &[MergedCell]) -> Table {
        self.merged.clear();
        for merge in merged {
            let mut places = (merge.row..merge.row.saturating_add(merge.rows))
                .take(self.row_count() + 1)
                .flat_map(|row| {
                    (merge.column..merge.column.saturating_add(merge.columns))
                        .take(self.column_count() + 1)
                        .map(move |column| Cell::new(row, column))
                });
            let start = Cell::new(merge.row, merge.column);
            let fits = merge.rows > 0
                && merge.columns > 0
                && (merge.rows > 1 || merge.columns > 1)
                && places.all(|place| {
                    let free = self.place(place) == CellPlace::Single;
                    let text = self.cell(place);
                    free && text.is_some_and(|text| place == start || text.trim().is_empty())
                });
            if fits {
                self.merged.push(*merge);
            }
        }
        self
    }

    pub fn merged(&self) -> &[MergedCell] {
        &self.merged
    }

    pub fn place(&self, cell: Cell) -> CellPlace {
        CellPlace::of(&self.merged, cell)
    }

    /// The cell that is drawn at `cell`.
    pub fn drawn_cell(&self, cell: Cell) -> Cell {
        self.merged
            .iter()
            .find(|merged| merged.covers(cell))
            .map_or(cell, |merged| Cell::new(merged.row, merged.column))
    }

    /// The row under the cell that is drawn at `cell`.
    pub fn row_below(&self, cell: Cell) -> usize {
        self.merged
            .iter()
            .find(|merged| merged.covers(cell))
            .map_or(cell.row + 1, |merged| merged.row + merged.rows)
    }

    fn tidy_merged(&mut self) {
        self.merged.retain(|merged| {
            merged.rows > 0 && merged.columns > 0 && merged.rows * merged.columns > 1
        });
    }

    pub fn has_header(&self) -> bool {
        self.header_rows > 0
    }

    pub fn header_rows(&self) -> usize {
        self.header_rows
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn column_count(&self) -> usize {
        self.rows.first().map_or(0, Vec::len)
    }

    pub fn cell(&self, cell: Cell) -> Option<&str> {
        self.rows
            .get(cell.row)?
            .get(cell.column)
            .map(String::as_str)
    }

    pub fn cell_marks(&self, cell: Cell) -> &[Mark] {
        self.marks
            .get(cell.row)
            .and_then(|row| row.get(cell.column))
            .map_or(&[], Vec::as_slice)
    }

    /// The cell as an inline draft, to format or edit it like composer text.
    pub fn cell_draft(&self, cell: Cell) -> Draft {
        Draft::inline(self.cell(cell).unwrap_or_default(), self.cell_marks(cell))
    }

    /// New text for a cell; its formats follow the edit.
    pub fn set_cell(&mut self, cell: Cell, text: &str) {
        let mut draft = self.cell_draft(cell);
        draft.apply_inline_edit(text, text.len(), None);
        self.set_cell_draft(cell, &draft);
    }

    pub fn set_cell_draft(&mut self, cell: Cell, draft: &Draft) {
        let Some(slot) = self
            .rows
            .get_mut(cell.row)
            .and_then(|row| row.get_mut(cell.column))
        else {
            return;
        };
        *slot = draft.text().to_owned();
        if draft.marks().is_empty() && self.marks.is_empty() {
            return;
        }
        self.shape_marks();
        self.marks[cell.row][cell.column] = draft.marks().to_vec();
        self.tidy_marks();
    }

    fn shape_marks(&mut self) {
        let columns = self.column_count();
        self.marks.resize_with(self.rows.len(), Vec::new);
        for row in &mut self.marks {
            row.resize_with(columns, Vec::new);
        }
    }

    /// No formats left: back to no marks at all, so equal tables compare equal.
    fn tidy_marks(&mut self) {
        if self.marks.iter().flatten().all(Vec::is_empty) {
            self.marks.clear();
        }
    }

    /// A row inserted among the header rows is a header row too, as in CKEditor.
    fn insert_row(&mut self, at: usize) {
        if at < self.header_rows {
            self.header_rows += 1;
        }
        for merged in &mut self.merged {
            if at <= merged.row {
                merged.row += 1;
            } else if at < merged.row + merged.rows {
                merged.rows += 1;
            }
        }
        self.rows
            .insert(at, vec![String::new(); self.column_count()]);
        if !self.marks.is_empty() {
            let columns = self.column_count();
            self.marks.insert(at, vec![Vec::new(); columns]);
        }
    }

    fn insert_column(&mut self, at: usize) {
        for merged in &mut self.merged {
            if at <= merged.column {
                merged.column += 1;
            } else if at < merged.column + merged.columns {
                merged.columns += 1;
            }
        }
        for row in &mut self.rows {
            row.insert(at, String::new());
        }
        for row in &mut self.marks {
            row.insert(at, Vec::new());
        }
    }

    pub fn last_cell(&self) -> Cell {
        Cell::new(self.row_count() - 1, self.column_count() - 1)
    }

    /// Tab: the next cell, and past the last one a new row (`true`) like Teams.
    pub fn next_cell(&mut self, cell: Cell) -> (Cell, bool) {
        let columns = self.column_count();
        let places = cell.row * columns + cell.column + 1..self.row_count() * columns;
        let next = places
            .map(|place| Cell::new(place / columns, place % columns))
            .find(|place| self.drawn_cell(*place) == *place);
        if let Some(next) = next {
            return (next, false);
        }
        self.insert_row(self.row_count());
        (Cell::new(cell.row + 1, 0), true)
    }

    /// Shift+Tab: the previous cell; the first cell stays.
    pub fn previous_cell(&self, cell: Cell) -> Cell {
        let columns = self.column_count();
        (0..cell.row * columns + cell.column)
            .rev()
            .map(|place| Cell::new(place / columns, place % columns))
            .find(|place| self.drawn_cell(*place) == *place)
            .unwrap_or(cell)
    }

    /// The cell to focus afterwards; `None` when the table is gone.
    pub fn apply(&mut self, edit: TableEdit, cell: Cell) -> Option<Cell> {
        let columns = self.column_count();
        let target = match edit {
            TableEdit::InsertRowAbove => {
                self.insert_row(cell.row);
                Some(Cell::new(cell.row, cell.column))
            }
            TableEdit::InsertRowBelow => {
                let below = self.row_below(cell);
                self.insert_row(below);
                Some(Cell::new(below, cell.column))
            }
            TableEdit::InsertColumnLeft => {
                self.insert_column(cell.column);
                Some(Cell::new(cell.row, cell.column))
            }
            TableEdit::InsertColumnRight => {
                let beside = cell.column + self.place(cell).columns().max(1);
                self.insert_column(beside);
                Some(Cell::new(cell.row, beside))
            }
            TableEdit::DeleteRow if self.row_count() > 1 => {
                if cell.row < self.header_rows {
                    self.header_rows -= 1;
                }
                for merged in &mut self.merged {
                    if cell.row < merged.row {
                        merged.row -= 1;
                    } else if cell.row < merged.row + merged.rows {
                        merged.rows -= 1;
                    }
                }
                self.rows.remove(cell.row);
                if cell.row < self.marks.len() {
                    self.marks.remove(cell.row);
                }
                Some(Cell::new(cell.row.min(self.row_count() - 1), cell.column))
            }
            TableEdit::DeleteColumn if columns > 1 => {
                for merged in &mut self.merged {
                    if cell.column < merged.column {
                        merged.column -= 1;
                    } else if cell.column < merged.column + merged.columns {
                        merged.columns -= 1;
                    }
                }
                for row in &mut self.rows {
                    row.remove(cell.column);
                }
                for row in &mut self.marks {
                    if cell.column < row.len() {
                        row.remove(cell.column);
                    }
                }
                Some(Cell::new(
                    cell.row,
                    cell.column.min(self.column_count() - 1),
                ))
            }
            TableEdit::DeleteRow | TableEdit::DeleteColumn | TableEdit::DeleteTable => None,
        };
        self.tidy_marks();
        self.tidy_merged();
        target
    }

    pub fn is_blank(&self) -> bool {
        self.rows
            .iter()
            .flatten()
            .all(|cell| cell.trim().is_empty())
    }

    /// Rows on lines, cells split by tabs: what a spreadsheet pastes.
    pub fn plain_text(&self) -> String {
        self.rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let mut row = std::borrow::Cow::Borrowed(row);
                for column in 0..row.len() {
                    if row[column].contains(CUSTOM_EMOJI_MARK) {
                        row.to_mut()[column] =
                            self.cell_draft(Cell::new(index, column)).plain_text();
                    }
                }
                row.join("\t").replace('\n', " ")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The table Teams sends: CKEditor's `figure.table`, `copy-paste-table` on the table, a one
    /// line cell without `<p>`, every line of a longer cell in its own `<p>`, empty `&nbsp;`.
    /// A header row goes in `<thead>` with `<th>` cells, as Teams sends a pasted one.
    pub fn to_html(&self) -> String {
        let mut html = String::from("<figure class=\"table\"><table class=\"copy-paste-table\">");
        html.push_str(if self.has_header() {
            "<thead>"
        } else {
            "<tbody>"
        });
        for (row_index, row) in self.rows.iter().enumerate() {
            let head = row_index < self.header_rows;
            html.push_str("<tr>");
            for (column, text) in row.iter().enumerate() {
                let place = Cell::new(row_index, column);
                if self.drawn_cell(place) != place {
                    continue;
                }
                html.push_str(if head { "<th" } else { "<td" });
                for merged in self.merged.iter().filter(|merged| merged.covers(place)) {
                    for (name, count) in [("colspan", merged.columns), ("rowspan", merged.rows)] {
                        if count > 1 {
                            html.push_str(&format!(" {name}=\"{count}\""));
                        }
                    }
                }
                html.push('>');
                let marks = self.cell_marks(Cell::new(row_index, column));
                if text.trim().is_empty() {
                    html.push_str(EMPTY_CELL);
                } else if marks.is_empty() && !text.contains('\n') {
                    html.push_str(&escape_html(text));
                } else {
                    let lines = Draft::inline(text, marks).inline_lines_html();
                    if let [line] = lines.as_slice() {
                        html.push_str(line);
                    } else {
                        for line in lines {
                            html.push_str("<p>");
                            html.push_str(if line.trim().is_empty() {
                                EMPTY_CELL
                            } else {
                                &line
                            });
                            html.push_str("</p>");
                        }
                    }
                }
                html.push_str(if head { "</th>" } else { "</td>" });
            }
            html.push_str("</tr>");
            if head && row_index + 1 == self.header_rows {
                html.push_str("</thead>");
                if row_index + 1 < self.rows.len() {
                    html.push_str("<tbody>");
                }
            }
        }
        if !self.has_header() || self.header_rows < self.rows.len() {
            html.push_str("</tbody>");
        }
        html.push_str("</table></figure>");
        html
    }
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn split_row(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if !trimmed.contains('|') {
        return None;
    }
    let inner = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut characters = inner.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\\' if characters.peek() == Some(&'|') => {
                current.push('|');
                characters.next();
            }
            '|' => cells.push(std::mem::take(&mut current).trim().to_owned()),
            other => current.push(other),
        }
    }
    cells.push(current.trim().to_owned());
    Some(cells)
}

fn is_delimiter_row(line: &str) -> bool {
    split_row(line).is_some_and(|cells| {
        cells.iter().all(|cell| {
            let dashes = cell.trim_start_matches(':').trim_end_matches(':');
            !dashes.is_empty() && dashes.chars().all(|character| character == '-')
        })
    })
}

/// A GitHub markdown table at the start of `lines`: header, delimiter row, body rows.
/// Returns the raw cell sources and how many lines it spans.
pub(crate) fn markdown_table(lines: &[&str]) -> Option<(Vec<Vec<String>>, usize)> {
    let header = split_row(lines.first()?)?;
    if !lines.get(1).is_some_and(|line| is_delimiter_row(line)) {
        return None;
    }
    let delimiter_columns = split_row(lines[1])?.len();
    if delimiter_columns != header.len() {
        return None;
    }
    let mut rows = vec![header];
    let mut consumed = 2;
    for line in &lines[2..] {
        match split_row(line) {
            Some(cells) if !line.trim().is_empty() => rows.push(cells),
            _ => break,
        }
        consumed += 1;
    }
    Some((rows, consumed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_cells_are_sent_and_follow_edits() {
        let html = "<table><tr><td colspan=\"3\">title</td></tr>\
            <tr><td rowspan=\"2\">a</td><td>b</td><td>c</td></tr>\
            <tr><td>d</td><td>e</td></tr></table>";
        let spans = crate::spans::html_to_spans(html);
        let [crate::Span::Table { rows, merged, .. }] = &spans[..] else {
            panic!("one table");
        };
        let text = |cell: &Vec<crate::Span>| match &cell[..] {
            [crate::Span::Text(text)] => text.clone(),
            _ => String::new(),
        };
        let rows: Vec<Vec<String>> = rows
            .iter()
            .map(|row| row.iter().map(text).collect())
            .collect();
        let mut table = Table::from_rows(rows).with_merged(merged);
        assert_eq!(table.merged().len(), 2);
        let sent = |table: &Table| {
            table
                .to_html()
                .replace(
                    "<figure class=\"table\"><table class=\"copy-paste-table\"><tbody>",
                    "",
                )
                .replace("</tbody></table></figure>", "")
        };
        assert_eq!(
            sent(&table),
            "<tr><td colspan=\"3\">title</td></tr>\
             <tr><td rowspan=\"2\">a</td><td>b</td><td>c</td></tr>\
             <tr><td>d</td><td>e</td></tr>"
        );
        assert_eq!(table.next_cell(Cell::new(0, 0)), (Cell::new(1, 0), false));
        assert_eq!(table.next_cell(Cell::new(1, 2)), (Cell::new(2, 1), false));
        assert_eq!(table.previous_cell(Cell::new(1, 0)), Cell::new(0, 0));

        table.apply(TableEdit::InsertColumnRight, Cell::new(1, 1));
        table.apply(TableEdit::DeleteRow, Cell::new(2, 1));
        assert_eq!(
            sent(&table),
            "<tr><td colspan=\"4\">title</td></tr>\
             <tr><td>a</td><td>b</td><td>&nbsp;</td><td>c</td></tr>"
        );
    }

    #[test]
    fn a_merge_never_hides_text() {
        let merge = |row, column, rows, columns| MergedCell {
            row,
            column,
            rows,
            columns,
        };
        let table = Table::from_rows(vec![
            vec!["a".into(), "b".into(), String::new()],
            vec![String::new(), String::new(), String::new()],
        ]);
        for wrong in [
            merge(0, 0, 1, 2),
            merge(1, 0, 2, 1),
            merge(0, 1, 1, 3),
            merge(0, 0, 1, 1),
            merge(0, 0, usize::MAX, usize::MAX),
        ] {
            assert!(table.clone().with_merged(&[wrong]).merged().is_empty());
        }
        let table = table.with_merged(&[merge(0, 1, 2, 2), merge(1, 1, 1, 2)]);
        assert_eq!(table.merged(), [merge(0, 1, 2, 2)]);
        assert_eq!(
            table.place(Cell::new(1, 1)),
            CellPlace::Below {
                columns: 2,
                open: false
            }
        );
    }

    #[test]
    fn tab_walks_the_cells_and_adds_a_row_after_the_last() {
        let mut table = Table::new(2, 2);
        assert_eq!(table.next_cell(Cell::new(0, 0)), (Cell::new(0, 1), false));
        assert_eq!(table.next_cell(Cell::new(0, 1)), (Cell::new(1, 0), false));
        assert_eq!(table.next_cell(Cell::new(1, 1)), (Cell::new(2, 0), true));
        assert_eq!(table.row_count(), 3);
        assert_eq!(table.column_count(), 2);
    }

    #[test]
    fn shift_tab_walks_back_and_stops_at_the_first_cell() {
        let table = Table::new(2, 3);
        assert_eq!(table.previous_cell(Cell::new(1, 0)), Cell::new(0, 2));
        assert_eq!(table.previous_cell(Cell::new(0, 1)), Cell::new(0, 0));
        assert_eq!(table.previous_cell(Cell::new(0, 0)), Cell::new(0, 0));
    }

    #[test]
    fn rows_and_columns_insert_and_delete_around_the_cell() {
        let mut table = Table::from_rows(vec![
            vec!["a".into(), "b".into()],
            vec!["c".into(), "d".into()],
        ]);
        assert_eq!(
            table.apply(TableEdit::InsertRowAbove, Cell::new(1, 1)),
            Some(Cell::new(1, 1))
        );
        assert_eq!(table.rows[1], ["", ""]);
        assert_eq!(
            table.apply(TableEdit::InsertColumnRight, Cell::new(0, 0)),
            Some(Cell::new(0, 1))
        );
        assert_eq!(table.rows[0], ["a", "", "b"]);
        table.apply(TableEdit::DeleteColumn, Cell::new(0, 1));
        table.apply(TableEdit::DeleteRow, Cell::new(1, 0));
        assert_eq!(table.rows, [["a", "b"], ["c", "d"]]);
        assert_eq!(table.apply(TableEdit::DeleteTable, Cell::new(0, 0)), None);
    }

    #[test]
    fn deleting_the_last_row_or_column_deletes_the_table() {
        let mut table = Table::new(1, 2);
        assert_eq!(table.apply(TableEdit::DeleteRow, Cell::new(0, 0)), None);
        let mut table = Table::new(2, 1);
        assert_eq!(table.apply(TableEdit::DeleteColumn, Cell::new(0, 0)), None);
    }

    #[test]
    fn html_is_the_copy_paste_table_teams_sends() {
        let table = Table::from_rows(vec![vec!["a<b".into(), String::new()], vec!["x\ny".into()]]);
        assert_eq!(
            table.to_html(),
            "<figure class=\"table\"><table class=\"copy-paste-table\"><tbody>\
             <tr><td>a&lt;b</td><td>&nbsp;</td></tr>\
             <tr><td><p>x</p><p>y</p></td><td>&nbsp;</td></tr></tbody></table></figure>"
        );
    }

    #[test]
    fn markdown_tables_need_a_delimiter_row() {
        let lines = ["| A | B |", "|---|:-:|", "| 1 | 2 \\| 3 |", "", "after"];
        let (rows, consumed) = markdown_table(&lines).unwrap();
        assert_eq!(consumed, 3);
        assert_eq!(rows, [["A", "B"], ["1", "2 | 3"]]);
        assert!(markdown_table(&["a | b", "c | d"]).is_none());
        assert!(markdown_table(&["| a | b |", "|---|"]).is_none());
    }

    #[test]
    fn small_ragged_rows_fit_the_budget_but_one_huge_row_does_not() {
        let small = vec![vec!["a".to_owned()], vec!["b".to_owned(), "c".to_owned()]];
        assert!(Table::fills_within_budget(&small));
        assert_eq!(Table::from_rows(small).rows, [["a", ""], ["b", "c"]]);

        let mut huge = vec![vec!["x".to_owned()]; 49_999];
        huge.push(vec!["y".to_owned(); 50_000]);
        assert!(!Table::fills_within_budget(&huge));
        let square = vec![vec!["x".to_owned(); 400]; 400];
        assert!(Table::fills_within_budget(&square));
    }

    #[test]
    fn fitting_keeps_only_the_header_rows_that_survive() {
        let table = Table {
            rows: vec![vec!["H".into()], Vec::new(), vec!["B".into()]],
            marks: Vec::new(),
            header_rows: 2,
            merged: Vec::new(),
        };
        let (rows, header_rows) = table.fitted_rows();
        assert_eq!(header_rows, 1);
        let fitted = Table::from_rich_rows(rows).with_header_rows(header_rows);
        assert_eq!(fitted.rows, [["H"], ["B"]]);
        assert_eq!(fitted.header_rows(), 1);
    }

    #[test]
    fn rich_rows_keep_each_cell_format_in_a_large_table() {
        let bold = |end| {
            vec![Mark {
                range: 0..end,
                kind: crate::draft::MarkKind::Bold,
            }]
        };
        let rows: Vec<Vec<(String, Vec<Mark>)>> = (0..300)
            .map(|_| (0..300).map(|_| ("ab".to_owned(), bold(1))).collect())
            .collect();
        let started = std::time::Instant::now();
        let table = Table::from_rich_rows(rows);
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
        assert_eq!(table.cell_marks(Cell::new(299, 299)), bold(1));
        let plain = Table::from_rich_rows(vec![vec![("a".to_owned(), Vec::new())]]);
        assert_eq!(plain, Table::from_rows(vec![vec!["a".into()]]));
    }
}
