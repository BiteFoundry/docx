//! Interactive tables: the block model, grid layout, cell hit-testing and row / column edits.

use bitefoundry_docx::{
    resolve_table_footprints, CellBorders, CellFootprint, CellVAlign, ParagraphAlign,
    TableCellData, TableCellResolvedStyle, TableData, TableRowData, TableWidth, VMerge,
};
use cosmic_text::FontSystem;

use super::layout::{
    join_boxes, twips_to_px, BlockId, CanvasBlock, CanvasDoc, MarkupView, ParaBlock,
};

pub const CELL_PAD_X: i32 = 8;
pub const CELL_PAD_Y: i32 = 5;
/// Vertical gap between the paragraphs of one cell.
pub const CELL_PARA_GAP: i32 = 4;
const MIN_ROW_H: i32 = 28;

/// One thing stacked in a cell: paragraph or nested table, by its index among its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellChild {
    Para(usize),
    Table(usize),
}

pub struct TableCellBlock {
    pub id: BlockId,
    pub grid_span: u16,
    pub v_merge: Option<VMerge>,
    /// Background fill as 6 hex digits.
    pub shading: Option<String>,
    pub v_align: Option<CellVAlign>,
    pub borders: Option<CellBorders>,
    /// What the table style gives the cell. It is only drawn: it never reaches the runs, the
    /// cell's own properties above, the baseline or a save.
    pub resolved_style: Option<TableCellResolvedStyle>,
    /// The cell's paragraphs, never empty: what is edited and saved.
    pub paras: Vec<ParaBlock>,
    /// The tables nested in the cell. They are only drawn and stay in the file untouched.
    pub nested_tables: Vec<TableBlock>,
    /// Where the file has the paragraphs and the nested tables, top to bottom.
    pub order: Vec<CellChild>,
}

impl TableCellBlock {
    /// The paragraphs and nested tables top to bottom: `order`, with a paragraph it does not
    /// know, one typed since the file was read, below the rest.
    pub fn stack(&self) -> Vec<CellChild> {
        let n = self.paras.len();
        let known = |child: &&CellChild| !matches!(child, CellChild::Para(i) if *i >= n);
        let mut stack: Vec<CellChild> = self.order.iter().filter(known).copied().collect();
        let is_para = |child: &&CellChild| matches!(child, CellChild::Para(_));
        let listed = stack.iter().filter(is_para).count();
        stack.extend((listed..n).map(CellChild::Para));
        stack
    }

    /// Whether the cell, or a table nested in it, shows an image.
    pub fn has_images(&self) -> bool {
        let nested = self.nested_tables.iter().flat_map(|t| &t.rows);
        self.paras.iter().any(|p| !p.images.is_empty())
            || nested.flat_map(|row| &row.cells).any(Self::has_images)
    }

    /// Height of the paragraphs and nested tables stacked with their gaps.
    fn content_height(&self) -> i32 {
        let gaps = CELL_PARA_GAP * ((self.paras.len() + self.nested_tables.len()) as i32 - 1);
        let tables = self.nested_tables.iter().map(|t| t.height).sum::<i32>();
        self.paras.iter().map(|p| p.height).sum::<i32>() + tables + gaps
    }
}

pub struct TableRowBlock {
    pub id: BlockId,
    /// Grid columns the row leaves empty before its first cell.
    pub grid_before: u16,
    /// The row repeats as a header on every page.
    pub tbl_header: bool,
    /// The row never splits between pages.
    pub cant_split: bool,
    /// The row carries a pending tracked deletion (`<w:trPr><w:del/>`).
    pub deleted: bool,
    pub cells: Vec<TableCellBlock>,
}

pub struct TableBlock {
    pub id: BlockId,
    pub orig_path: Option<String>,
    pub grid_cols_dxa: Vec<u32>,
    /// The width the file gives the table; without one it fills the text width.
    pub width: Option<TableWidth>,
    /// Identity of each grid column, so a save can tell an added column from an edited one.
    pub col_ids: Vec<BlockId>,
    pub rows: Vec<TableRowBlock>,
    /// Spanned or vertically merged cells: columns cannot be added or deleted.
    pub has_merged_cells: bool,
    pub borders: Option<CellBorders>,
    /// Grid position of every cell that is drawn, set by each layout. A cell that continues a
    /// vertical merge has none: it is part of the cell above.
    pub footprints: Vec<CellFootprint>,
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

    /// Grid column where cell `col` of `row` starts.
    fn col_start(&self, row: usize, col: usize) -> usize {
        let span = |cell: &TableCellBlock| usize::from(cell.grid_span.max(1));
        self.rows.get(row).map_or(0, |r| {
            usize::from(r.grid_before) + r.cells.iter().take(col).map(span).sum::<usize>()
        })
    }

    /// `(x, width)` of cell `col` of `row`, relative to the table's left edge.
    pub fn cell_span(&self, row: usize, col: usize) -> (i32, i32) {
        let start = self.col_start(row, col);
        let span = usize::from(self.rows[row].cells[col].grid_span.max(1));
        let x = self.edge(start);
        (x, self.edge(start + span) - x)
    }

    /// Grid footprint of the cell drawn at cell `col` of `row`: its own, or that of the cell
    /// above whose vertical merge it continues.
    pub fn footprint(&self, row: usize, col: usize) -> CellFootprint {
        let start = self.col_start(row, col);
        let own = |f: &&CellFootprint| (f.physical_row, f.physical_col) == (row, col);
        let covers = |f: &&CellFootprint| {
            f.col_start == start && (f.row_start..f.row_start + f.row_span).contains(&row)
        };
        let found = self.footprints.iter().find(own);
        let found = found.or_else(|| self.footprints.iter().find(covers));
        found.copied().unwrap_or(CellFootprint {
            physical_row: row,
            physical_col: col,
            col_start: start,
            col_span: 1,
            row_start: row,
            row_span: 1,
        })
    }

    /// `(row, col)` of the cell drawn at cell `col` of `row`, which is another cell only for
    /// one that continues a vertical merge.
    pub fn master(&self, row: usize, col: usize) -> (usize, usize) {
        let f = self.footprint(row, col);
        (f.physical_row, f.physical_col)
    }

    /// `(x, y, width, height)` of the cell with footprint `f`, relative to the table's top-left.
    pub fn cell_rect(&self, f: &CellFootprint) -> (i32, i32, i32, i32) {
        let x = self.edge(f.col_start);
        let rows = f.row_start..f.row_start + f.row_span;
        let height = self.row_hs[rows].iter().sum();
        let width = self.edge(f.col_start + f.col_span) - x;
        (x, self.row_ys[f.row_start], width, height)
    }

    /// Cell under the point `(x, y)` relative to the table's top-left (the nearest one when the
    /// point is on a border or outside). Inside a vertical merge that is its first cell.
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
        (cells > 0).then(|| self.master(row, col))
    }

    /// Cell and paragraph in it under the point `(x, y)` relative to the table's top-left, as
    /// `(row, col, para)`; below the last paragraph of a cell that is the last one.
    pub fn hit_test(&self, x: i32, y: i32) -> Option<(usize, usize, usize)> {
        let (row, col) = self.cell_at(x, y)?;
        let paras = &self.rows[row].cells[col].paras;
        let below = |p: &ParaBlock| p.y_top + p.height + CELL_PARA_GAP <= self.y_top + y;
        let para = paras.iter().take_while(|p| below(p)).count();
        Some((row, col, para.min(paras.len() - 1)))
    }

    /// Moves the table, laid out at the origin, with all it holds by `(dx, dy)`.
    fn shift(&mut self, dx: i32, dy: i32) {
        self.y_top += dy;
        for cell in self.rows.iter_mut().flat_map(|row| &mut row.cells) {
            for p in &mut cell.paras {
                (p.x_left, p.y_top) = (p.x_left + dx, p.y_top + dy);
            }
            cell.nested_tables.iter_mut().for_each(|t| t.shift(dx, dy));
        }
    }

    /// Lays the table out in a text area `text_w` pixels wide with its top at document height
    /// `y_top`. The table takes the share of that width its file gives it, an absolute width
    /// being a share of `page_text_px`, the text width `text_w` stands for on the page. With all
    /// `markup` on, the tracked changes of each paragraph are laid out too.
    pub fn layout(
        &mut self,
        fonts: &mut FontSystem,
        text_w: f32,
        page_text_px: i32,
        y_top: i32,
        markup: MarkupView,
    ) {
        let share = match self.width {
            Some(TableWidth::Pct(p)) => p.min(5000) as f32 / 5000.0,
            Some(TableWidth::Dxa(w)) => {
                (twips_to_px(w as i32) as f32 / page_text_px.max(1) as f32).min(1.0)
            }
            None => 1.0,
        };
        let table_w = ((text_w.floor() * share).round() as u64).max(24);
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
            (acc * table_w / total) as i32
        }));
        self.col_xs = edges[..n].to_vec();
        self.col_ws = edges.windows(2).map(|e| e[1] - e[0]).collect();

        let cell = |c: &TableCellBlock| TableCellData {
            path: String::new(),
            blocks: Vec::new(),
            grid_span: c.grid_span,
            v_merge: c.v_merge,
            shading: None,
            v_align: None,
            borders: None,
            resolved_style: None,
        };
        let row = |r: &TableRowBlock| TableRowData {
            cells: r.cells.iter().map(cell).collect(),
            grid_before: r.grid_before,
            tbl_header: r.tbl_header,
            cant_split: false,
            deleted: r.deleted,
        };
        self.footprints = resolve_table_footprints(&TableData {
            path: String::new(),
            rows: self.rows.iter().map(row).collect(),
            grid_cols_dxa: Vec::new(),
            width: None,
            style: None,
            borders: None,
        });

        self.y_top = y_top;
        self.row_hs = vec![MIN_ROW_H; self.rows.len()];
        // Cells merged down, with the height each needs.
        let mut tall = Vec::new();
        for f in self.footprints.clone() {
            let x = self.edge(f.col_start);
            let w = self.edge(f.col_start + f.col_span) - x;
            let cell = &mut self.rows[f.physical_row].cells[f.physical_col];
            let text_w = (w - 2 * CELL_PAD_X).max(24);
            for para in &mut cell.paras {
                // The table style's text defaults reach a paragraph here, wherever it came from.
                if para.cell_style != cell.resolved_style {
                    para.cell_style.clone_from(&cell.resolved_style);
                    para.rebuild(fonts);
                }
                para.markup = None;
                para.layout(fonts, x + CELL_PAD_X, 0, text_w);
                para.layout_cell_images();
                if markup == MarkupView::All {
                    para.project(fonts);
                }
            }
            // A nested table is as wide as the cell's text; it is moved to its place below.
            for nested in &mut cell.nested_tables {
                nested.layout(fonts, text_w as f32, text_w, 0, markup);
            }
            let need = cell.content_height() + 2 * CELL_PAD_Y;
            if f.row_span == 1 {
                self.row_hs[f.row_start] = self.row_hs[f.row_start].max(need);
            } else {
                tall.push((f, need));
            }
        }
        // The last row of a merge grows until the merged cell fits.
        for (f, need) in tall {
            let last = f.row_start + f.row_span - 1;
            let have: i32 = self.row_hs[f.row_start..=last].iter().sum();
            self.row_hs[last] += (need - have).max(0);
        }
        let mut y = 0;
        self.row_ys.clear();
        for row_h in &self.row_hs {
            self.row_ys.push(y);
            y += row_h;
        }
        for f in self.footprints.clone() {
            let (x, top, _, height) = self.cell_rect(&f);
            let cell = &mut self.rows[f.physical_row].cells[f.physical_col];
            let free = height - cell.content_height() - 2 * CELL_PAD_Y;
            let styled = cell.resolved_style.as_ref().and_then(|s| s.v_align);
            let down = match cell.v_align.or(styled) {
                Some(CellVAlign::Center) => free / 2,
                Some(CellVAlign::Bottom) => free,
                _ => 0,
            };
            // The paragraphs and nested tables move together, one below the other.
            let mut y = y_top + top + CELL_PAD_Y + down;
            let stack = cell.stack();
            for child in &stack {
                let height = match *child {
                    CellChild::Para(i) => {
                        cell.paras[i].y_top = y;
                        cell.paras[i].height
                    }
                    CellChild::Table(i) => {
                        cell.nested_tables[i].shift(x + CELL_PAD_X, y);
                        cell.nested_tables[i].height
                    }
                };
                y += height + CELL_PARA_GAP;
            }
            // Paragraphs with a nested table between them keep their own boxes.
            let mut paras = cell.paras.iter_mut();
            join_boxes(stack.iter().map(|child| match child {
                CellChild::Para(_) => paras.next(),
                CellChild::Table(_) => None,
            }));
        }
        // One more pixel for the bottom border; a table with no row takes no room.
        self.height = if self.rows.is_empty() { 0 } else { y + 1 };
    }

    /// Takes the rows with a pending tracked deletion out, those of the nested tables too. A
    /// vertical merge that started on such a row starts on the row below it.
    fn strip_deleted_rows(&mut self) {
        let starts = |row: &TableRowBlock| {
            let mut g = usize::from(row.grid_before);
            let start = |cell: &TableCellBlock| {
                g += usize::from(cell.grid_span.max(1));
                g - usize::from(cell.grid_span.max(1))
            };
            row.cells.iter().map(start).collect::<Vec<usize>>()
        };
        for r in 1..self.rows.len() {
            let (above, below) = self.rows.split_at_mut(r);
            let (above, below) = (&above[r - 1], &mut below[0]);
            let restarts = |cell: &TableCellBlock| cell.v_merge == Some(VMerge::Restart);
            let from: Vec<usize> = (starts(above).into_iter().zip(&above.cells))
                .filter(|(_, cell)| above.deleted && restarts(cell))
                .map(|(g, _)| g)
                .collect();
            for (g, cell) in starts(below).into_iter().zip(&mut below.cells) {
                if cell.v_merge == Some(VMerge::Continue) && from.contains(&g) {
                    cell.v_merge = Some(VMerge::Restart);
                }
            }
        }
        self.rows.retain(|row| !row.deleted);
        let cells = self.rows.iter_mut().flat_map(|row| &mut row.cells);
        cells
            .flat_map(|cell| &mut cell.nested_tables)
            .for_each(Self::strip_deleted_rows);
    }

    fn has_deleted_rows(&self) -> bool {
        let nested = |row: &TableRowBlock| {
            let mut tables = row.cells.iter().flat_map(|cell| &cell.nested_tables);
            tables.any(Self::has_deleted_rows)
        };
        self.rows.iter().any(|row| row.deleted || nested(row))
    }
}

/// Whether a table of `blocks`, or one nested in it, has a row with a pending tracked deletion.
pub fn has_deleted_table_rows(blocks: &[CanvasBlock]) -> bool {
    let deleted =
        |block: &CanvasBlock| matches!(block, CanvasBlock::Table(t) if t.has_deleted_rows());
    blocks.iter().any(deleted)
}

/// Takes the table rows with a pending tracked deletion out of `blocks`, for an export that
/// shows no markup: it prints as if the deletion was accepted. A table that loses every row
/// stays a block, so each block keeps its index in the document.
pub fn strip_deleted_table_rows(blocks: &mut [CanvasBlock]) {
    for block in blocks {
        if let CanvasBlock::Table(t) = block {
            t.strip_deleted_rows();
        }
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
        let (id, para_id) = (self.fresh_id(), self.fresh_id());
        let (align, text_w) = (ParagraphAlign::Left, self.text_w);
        TableCellBlock {
            id,
            grid_span,
            v_merge: None,
            shading: None,
            v_align: None,
            borders: None,
            resolved_style: None,
            paras: vec![ParaBlock::new(
                &mut self.fonts,
                para_id,
                Vec::new(),
                align,
                None,
                text_w,
            )],
            nested_tables: Vec::new(),
            order: Vec::new(),
        }
    }

    /// Inserts an empty `rows` x `cols` table as block `at`.
    pub fn insert_table(&mut self, at: usize, rows: usize, cols: usize) {
        let table = TableBlock {
            id: self.fresh_id(),
            orig_path: None,
            grid_cols_dxa: Vec::new(),
            width: None,
            col_ids: (0..cols).map(|_| self.fresh_id()).collect(),
            rows: (0..rows)
                .map(|_| TableRowBlock {
                    id: self.fresh_id(),
                    grid_before: 0,
                    tbl_header: false,
                    cant_split: false,
                    deleted: false,
                    cells: (0..cols).map(|_| self.empty_cell(1)).collect(),
                })
                .collect(),
            has_merged_cells: false,
            borders: None,
            footprints: Vec::new(),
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
            grid_before: 0,
            tbl_header: false,
            cant_split: false,
            deleted: false,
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
