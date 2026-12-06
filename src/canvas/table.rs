//! Interactive tables: the block model, grid layout, cell hit-testing and row / column edits.

use bitefoundry_docx::{ParagraphAlign, VMerge};
use cosmic_text::{Edit, FontSystem};

use super::layout::{BlockId, CanvasBlock, CanvasDoc, ParaBlock};

pub const CELL_PAD_X: i32 = 8;
pub const CELL_PAD_Y: i32 = 5;
const MIN_ROW_H: i32 = 28;

pub struct TableCellBlock {
    pub id: BlockId,
    pub grid_span: u16,
    pub v_merge: Option<VMerge>,
    /// The cell's first paragraph, which is the one that is shown and edited.
    pub para: ParaBlock,
}

pub struct TableRowBlock {
    pub id: BlockId,
    pub cells: Vec<TableCellBlock>,
}

pub struct TableBlock {
    pub id: BlockId,
    pub orig_path: Option<String>,
    pub grid_cols_dxa: Vec<u32>,
    /// Identity of each grid column, so a save can tell an added column from an edited one.
    pub col_ids: Vec<BlockId>,
    pub rows: Vec<TableRowBlock>,
    /// Spanned or vertically merged cells: columns cannot be added or deleted.
    pub has_merged_cells: bool,
    pub y_top: i32,
    pub height: i32,
    /// Left edge and width of each grid column, relative to the table's left edge.
    pub col_xs: Vec<i32>,
    pub col_ws: Vec<i32>,
    /// Top and height of each row, relative to the table's top.
    pub row_ys: Vec<i32>,
    pub row_hs: Vec<i32>,
}

impl TableBlock {
    /// Left edge of grid column `g`; the right edge of the table for `g` past the last column.
    fn edge(&self, g: usize) -> i32 {
        match self.col_xs.get(g) {
            Some(&x) => x,
            None => self
                .col_xs
                .last()
                .map_or(0, |x| x + self.col_ws[self.col_xs.len() - 1]),
        }
    }

    /// `(x, width)` of cell `col` of `row`, relative to the table's left edge.
    pub fn cell_span(&self, row: usize, col: usize) -> (i32, i32) {
        let cells = &self.rows[row].cells;
        let span = |cell: &TableCellBlock| usize::from(cell.grid_span.max(1));
        let start: usize = cells[..col].iter().map(span).sum();
        let x = self.edge(start);
        (x, self.edge(start + span(&cells[col])) - x)
    }

    /// Cell under the point `(x, y)` relative to the table's top-left (the nearest one when the
    /// point is on a border or outside).
    pub fn cell_at(&self, x: i32, y: i32) -> Option<(usize, usize)> {
        let row = self
            .row_ys
            .partition_point(|&top| top <= y)
            .saturating_sub(1);
        let cells = self.rows.get(row)?.cells.len();
        let col = (0..cells)
            .take_while(|&col| self.cell_span(row, col).0 <= x)
            .last()
            .unwrap_or(0);
        (cells > 0).then_some((row, col))
    }

    /// Lays the table out `text_w` pixels wide with its top at document height `y_top`.
    pub fn layout(&mut self, fonts: &mut FontSystem, text_w: f32, y_top: i32) {
        let n = self.col_ids.len();
        // Saved widths that do not describe these columns give way to equal widths.
        let dxa: Vec<u64> = if self.grid_cols_dxa.len() == n && !self.grid_cols_dxa.contains(&0) {
            self.grid_cols_dxa.iter().map(|&w| u64::from(w)).collect()
        } else {
            vec![1; n]
        };
        let total: u64 = dxa.iter().sum::<u64>().max(1);
        let mut acc = 0;
        let mut edges = vec![0];
        edges.extend(dxa.iter().map(|w| {
            acc += w;
            (acc * text_w as u64 / total) as i32
        }));
        self.col_xs = edges[..n].to_vec();
        self.col_ws = edges.windows(2).map(|e| e[1] - e[0]).collect();

        self.y_top = y_top;
        self.row_ys.clear();
        self.row_hs.clear();
        let mut y = 0;
        for r in 0..self.rows.len() {
            let mut row_h = MIN_ROW_H;
            for c in 0..self.rows[r].cells.len() {
                let (x, w) = self.cell_span(r, c);
                let para = &mut self.rows[r].cells[c].para;
                let text_w = ((w - 2 * CELL_PAD_X) as f32).max(24.0);
                para.editor
                    .with_buffer_mut(|buffer| buffer.set_size(Some(text_w), None));
                para.layout(fonts, x + CELL_PAD_X, y_top + y + CELL_PAD_Y, text_w as i32);
                row_h = row_h.max(para.height + 2 * CELL_PAD_Y);
            }
            self.row_ys.push(y);
            self.row_hs.push(row_h);
            y += row_h;
        }
        // One more pixel for the bottom border.
        self.height = y + 1;
    }
}

impl CanvasDoc {
    pub fn table(&self, idx: usize) -> Option<&TableBlock> {
        match self.blocks.get(idx)? {
            CanvasBlock::Table(t) => Some(t),
            CanvasBlock::Paragraph(_) => None,
        }
    }

    fn table_mut(&mut self, idx: usize) -> Option<&mut TableBlock> {
        match self.blocks.get_mut(idx)? {
            CanvasBlock::Table(t) => Some(t),
            CanvasBlock::Paragraph(_) => None,
        }
    }

    pub(super) fn empty_cell(&mut self, grid_span: u16) -> TableCellBlock {
        let id = self.fresh_id();
        let (align, text_w) = (ParagraphAlign::Left, self.text_w);
        TableCellBlock {
            id,
            grid_span,
            v_merge: None,
            para: ParaBlock::new(&mut self.fonts, id, Vec::new(), align, None, text_w),
        }
    }

    /// Inserts an empty `rows` x `cols` table as block `at`.
    pub fn insert_table(&mut self, at: usize, rows: usize, cols: usize) {
        let table = TableBlock {
            id: self.fresh_id(),
            orig_path: None,
            grid_cols_dxa: Vec::new(),
            col_ids: (0..cols).map(|_| self.fresh_id()).collect(),
            rows: (0..rows)
                .map(|_| TableRowBlock {
                    id: self.fresh_id(),
                    cells: (0..cols).map(|_| self.empty_cell(1)).collect(),
                })
                .collect(),
            has_merged_cells: false,
            y_top: 0,
            height: 0,
            col_xs: Vec::new(),
            col_ws: Vec::new(),
            row_ys: Vec::new(),
            row_hs: Vec::new(),
        };
        self.blocks.insert(at, CanvasBlock::Table(table));
        self.layout();
    }

    /// Inserts an empty row as row `at` (0-based) of table `block`. Its cells take their spans
    /// from the row above, or from the first row when it becomes the first.
    pub fn table_add_row(&mut self, block: usize, at: usize) {
        let Some(table) = self.table(block) else {
            return;
        };
        let spans: Vec<u16> = table
            .rows
            .get(at.saturating_sub(1))
            .map(|row| row.cells.iter().map(|cell| cell.grid_span).collect())
            .unwrap_or_default();
        let row = TableRowBlock {
            id: self.fresh_id(),
            cells: spans.into_iter().map(|s| self.empty_cell(s)).collect(),
        };
        if let Some(table) = self.table_mut(block) {
            table.rows.insert(at.min(table.rows.len()), row);
        }
        self.layout();
    }

    /// Deletes row `row` (0-based); deleting the last row removes the table.
    pub fn table_delete_row(&mut self, block: usize, row: usize) {
        if let Some(table) = self.table_mut(block).filter(|t| row < t.rows.len()) {
            table.rows.remove(row);
        }
        self.drop_table_if_empty(block);
    }

    /// Inserts an empty column as column `at` (0-based) of table `block`.
    pub fn table_add_col(&mut self, block: usize, at: usize) {
        let rows = self.table(block).map_or(0, |t| t.rows.len());
        let col_id = self.fresh_id();
        let cells: Vec<TableCellBlock> = (0..rows).map(|_| self.empty_cell(1)).collect();
        if let Some(table) = self.table_mut(block) {
            table.col_ids.insert(at.min(table.col_ids.len()), col_id);
            // The saved widths no longer match; the columns share the width until the next save.
            table.grid_cols_dxa.clear();
            for (row, cell) in table.rows.iter_mut().zip(cells) {
                row.cells.insert(at.min(row.cells.len()), cell);
            }
        }
        self.layout();
    }

    /// Deletes column `col` (0-based); deleting the last column removes the table.
    pub fn table_delete_col(&mut self, block: usize, col: usize) {
        if let Some(table) = self.table_mut(block).filter(|t| col < t.col_ids.len()) {
            table.col_ids.remove(col);
            if col < table.grid_cols_dxa.len() {
                table.grid_cols_dxa.remove(col);
            }
            for row in &mut table.rows {
                if col < row.cells.len() {
                    row.cells.remove(col);
                }
            }
        }
        self.drop_table_if_empty(block);
    }

    /// Removes table `block` once it has no row or no column left. The document keeps at least
    /// one block, as the file keeps at least one paragraph.
    fn drop_table_if_empty(&mut self, block: usize) {
        if self
            .table(block)
            .is_some_and(|t| t.rows.is_empty() || t.col_ids.is_empty())
        {
            self.blocks.remove(block);
            if self.blocks.is_empty() {
                let id = self.fresh_id();
                let (align, text_w) = (ParagraphAlign::Left, self.text_w);
                let para = ParaBlock::new(&mut self.fonts, id, Vec::new(), align, None, text_w);
                self.blocks.push(CanvasBlock::Paragraph(para));
            }
        }
        self.layout();
    }
}
