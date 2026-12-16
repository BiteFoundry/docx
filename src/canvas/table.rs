//! Interactive tables: the block model, grid layout, cell hit-testing and row / column edits.

use bitefoundry_docx::{
    resolve_table_footprints, BodyBlock, CellBorders, CellFootprint, CellFormat, CellVAlign,
    DocxError, ParagraphAlign, RowHeight, RowHeightRule, TableCellData, TableCellResolvedStyle,
    TableData, TableFormat, TableRowData, TableWidth, VMerge,
};
use cosmic_text::{Edit, FontSystem};

use super::layout::{
    bounded_twips, join_boxes, lines_or_twips_px, para_boundary_gap_px, twips_to_px, BlockId,
    CanvasBlock, CanvasDoc, MarkupView, ParaBlock,
};

pub const CELL_PAD_X: i32 = 8;
pub const CELL_PAD_Y: i32 = 0;
/// Extra gap beyond the paragraphs' own spacing.
pub const CELL_PARA_GAP: i32 = 0;

const MAX_READ_TABLE_COLS: usize = 1024;

pub(super) fn read_columns(data: &TableData) -> Result<usize, DocxError> {
    let limit = |n: usize| {
        (n <= MAX_READ_TABLE_COLS).then_some(n).ok_or_else(|| {
            DocxError::Unsupported(format!(
                "{} exceeds the {MAX_READ_TABLE_COLS}-column limit",
                data.path
            ))
        })
    };
    let mut cols = limit(data.grid_cols_dxa.len())?;
    for row in &data.rows {
        let mut end = limit(usize::from(row.grid_before))?;
        for cell in &row.cells {
            end = limit(end + usize::from(cell.grid_span.max(1)))?;
        }
        cols = cols.max(end);
    }
    Ok(cols)
}

pub(super) fn validate_tables(blocks: &[BodyBlock]) -> Result<(), DocxError> {
    for block in blocks {
        if let BodyBlock::Table(t) = block {
            read_columns(t)?;
            for cell in t.rows.iter().flat_map(|r| &r.cells) {
                validate_tables(&cell.blocks)?;
            }
        }
    }
    Ok(())
}

pub(super) fn display_grid(data: &TableData) -> (usize, &[TableRowData], &[u32]) {
    match read_columns(data) {
        Ok(cols) => (cols, &data.rows, &data.grid_cols_dxa),
        Err(_) => (0, &[], &[]),
    }
}

/// One thing stacked in a cell: paragraph or nested table, by its index among its kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellChild {
    Para(usize),
    Table(usize),
}

pub struct TableCellBlock {
    pub format: CellFormat,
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
    pub(crate) fn padding(&self, format: &TableFormat) -> (i32, i32, i32, i32) {
        let own = self.format.margins.unwrap_or_default();
        let table = format.cell_margins.unwrap_or_default();
        let style = self
            .resolved_style
            .as_ref()
            .and_then(|s| s.cell_margins)
            .unwrap_or_default();
        let left = own.left.or(table.left).or(style.left).unwrap_or(115);
        let right = own.right.or(table.right).or(style.right).unwrap_or(115);
        let x = twips_to_px(bounded_twips(left));
        let vertical = |v: Option<u32>| v.map_or(CELL_PAD_Y, |t| twips_to_px(bounded_twips(t)));
        (
            x,
            vertical(own.top.or(table.top).or(style.top)),
            // Round the combined inset once so both 115-twip sides cost 15px in total.
            twips_to_px(bounded_twips(left.saturating_add(right))) - x,
            vertical(own.bottom.or(table.bottom).or(style.bottom)),
        )
    }

    pub(crate) fn shading<'a>(&'a self, format: &'a TableFormat) -> Option<&'a str> {
        self.shading
            .as_deref()
            .or_else(|| self.resolved_style.as_ref()?.shading.as_deref())
            .or(format.shading.as_deref())
    }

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

    /// Place children relative to the content origin, carrying the previous after-space
    /// until we know whether the next child is a paragraph.
    fn layout_stack(&mut self) -> i32 {
        let stack = self.stack();
        let style = self.resolved_style.as_ref();
        let spacing = style.and_then(|s| s.spacing.as_ref());
        let ctx = style.and_then(|s| s.contextual_spacing).unwrap_or(false);
        let (mut y, mut after, mut prev) = (0.0_f64, 0.0, None::<usize>);
        for &child in &stack {
            match child {
                CellChild::Para(i) => {
                    let p = &self.paras[i];
                    let direct = p.spacing.as_ref();
                    let gap = |twips: Option<u32>, lines, fallback| {
                        let lines = if twips.is_some() { None } else { lines };
                        lines_or_twips_px(
                            lines,
                            twips.or(fallback).map(bounded_twips),
                            p.grid_pitch_twips,
                        )
                    };
                    let before = gap(
                        direct.and_then(|s| s.before_twips),
                        style.and_then(|s| s.before_lines),
                        spacing.and_then(|s| s.before_twips),
                    );
                    y += match prev {
                        Some(j) => para_boundary_gap_px(
                            after,
                            ctx,
                            self.paras[j].style_id.as_deref(),
                            before,
                            ctx,
                            p.style_id.as_deref(),
                        ),
                        None => before,
                    };
                    after = gap(
                        direct.and_then(|s| s.after_twips),
                        style.and_then(|s| s.after_lines),
                        spacing.and_then(|s| s.after_twips),
                    );
                    self.paras[i].y_top = y.round() as i32;
                    y += f64::from(self.paras[i].height);
                    prev = Some(i);
                }
                CellChild::Table(i) => {
                    y += after;
                    let nested = &mut self.nested_tables[i];
                    nested.shift(0, y.round() as i32);
                    y += f64::from(nested.height);
                    after = 0.;
                    prev = None;
                }
            }
        }
        let mut paras = self.paras.iter_mut();
        join_boxes(stack.iter().map(|child| match child {
            CellChild::Para(_) => paras.next(),
            CellChild::Table(_) => None,
        }));
        (y + after).round() as i32
    }
}

pub struct TableRowBlock {
    pub inserted: bool,
    pub height: Option<RowHeight>,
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
    pub format: std::sync::Arc<TableFormat>,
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

impl TableRowBlock {
    pub(super) fn visible(&self, markup: MarkupView) -> bool {
        match markup {
            MarkupView::Original => !self.inserted,
            MarkupView::NoMarkup => !self.deleted,
            _ => true,
        }
    }

    fn exact(&self) -> bool {
        self.height.is_some_and(|h| h.rule == RowHeightRule::Exact)
    }

    fn minimum(&self) -> i32 {
        self.height
            .filter(|h| h.rule != RowHeightRule::Auto)
            .map_or(0, |h| twips_to_px(bounded_twips(h.val_twips)))
    }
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
        let row = if y < *self.row_ys.first()? {
            self.row_hs.iter().position(|&h| h > 0)?
        } else if self.row_hs.get(row) == Some(&0) {
            self.row_hs.iter().rposition(|&h| h > 0)?
        } else {
            row
        };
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
        let next = paras.partition_point(|p| p.y_top <= self.y_top + y);
        Some((row, col, next.saturating_sub(1)))
    }

    /// Moves the table, laid out at the origin, with all it holds by `(dx, dy)`.
    pub(super) fn shift(&mut self, dx: i32, dy: i32) {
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
        self.layout_with_objects(
            fonts,
            text_w,
            page_text_px,
            y_top,
            markup,
            &Default::default(),
        );
    }

    /// Grid and preferred cell widths in twips, used as weights for the final edges.
    fn column_widths(&self, table_dxa: f64) -> Vec<f64> {
        let mut widths: Vec<_> = self.grid_cols_dxa.iter().copied().map(f64::from).collect();
        widths.resize(self.col_ids.len(), 0.);
        if !widths.contains(&0.) {
            return widths;
        }
        let mut spans = Vec::new();
        for row in &self.rows {
            let mut end = usize::from(row.grid_before);
            for cell in &row.cells {
                let start = end;
                end += usize::from(cell.grid_span.max(1));
                let width = match cell.format.width {
                    Some(TableWidth::Dxa(w)) => f64::from(w),
                    Some(TableWidth::Pct(p)) => table_dxa * f64::from(p) / 5000.,
                    None => continue,
                };
                if end > start + 1 {
                    spans.push((start..end, width));
                } else if self.grid_cols_dxa.get(start).copied().unwrap_or(0) == 0 {
                    widths[start] = widths[start].max(width);
                }
            }
        }
        let distribute = |cols: &mut [f64], target: f64| {
            let remaining = target - cols.iter().sum::<f64>();
            let missing = cols.iter().filter(|&&w| w == 0.).count();
            if remaining > 0. && missing > 0 {
                for w in cols.iter_mut().filter(|w| **w == 0.) {
                    *w = remaining / missing as f64;
                }
            }
        };
        for (range, width) in spans {
            distribute(&mut widths[range], width);
        }
        if widths.iter().all(|&w| w == 0.) {
            widths.fill(1.);
        } else {
            distribute(&mut widths, table_dxa);
        }
        widths
    }

    pub(super) fn layout_with_objects(
        &mut self,
        fonts: &mut FontSystem,
        text_w: f32,
        page_text_px: i32,
        y_top: i32,
        markup: MarkupView,
        objects: &std::collections::HashMap<String, Vec<super::layout::WebSource>>,
    ) {
        let share = match self.width {
            Some(TableWidth::Pct(p)) => p.min(5000) as f32 / 5000.0,
            Some(TableWidth::Dxa(w)) => {
                (twips_to_px(bounded_twips(w)) as f32 / page_text_px.max(1) as f32).min(1.0)
            }
            None => 1.0,
        };
        let available = text_w.floor() as i32;
        let table_w = ((text_w.floor() * share).round() as i32).max(24);
        let indent = self.format.indent_dxa.map_or(0, twips_to_px);
        let left = match self.format.align {
            Some(ParagraphAlign::Right) => available - table_w,
            Some(ParagraphAlign::Center) => (available - table_w) / 2,
            _ => indent,
        };
        let table_w = f64::from(table_w.min(available - left).max(1));
        let n = self.col_ids.len();
        let dxa = self.column_widths(table_w * 15.);
        let total = dxa.iter().sum::<f64>();
        let mut acc = 0.;
        let mut edges = Vec::with_capacity(n + 1);
        for w in dxa {
            edges.push(left + (acc * table_w / total) as i32);
            acc += w;
        }
        edges.push(left + table_w as i32);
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
        let visible: Vec<_> = (0..self.rows.len())
            .filter(|&i| self.rows[i].visible(markup))
            .collect();
        let mut grid: Vec<_> = visible.iter().map(|&i| row(&self.rows[i])).collect();
        // A hidden merge master ends the preceding chain even if both neighbours
        // are continuations at the same grid position.
        for (pair, below) in visible.windows(2).zip(grid.iter_mut().skip(1)) {
            if pair[1] == pair[0] + 1 {
                continue;
            }
            let mut g = usize::from(below.grid_before);
            for cell in &mut below.cells {
                if cell.v_merge == Some(VMerge::Continue)
                    && (pair[0] + 1..pair[1]).any(|r| {
                        self.rows[r].cells.iter().enumerate().any(|(c, cell)| {
                            self.col_start(r, c) == g && cell.v_merge == Some(VMerge::Restart)
                        })
                    })
                {
                    cell.v_merge = Some(VMerge::Restart);
                }
                g += usize::from(cell.grid_span.max(1));
            }
        }
        self.footprints = resolve_table_footprints(&TableData {
            path: String::new(),
            rows: grid,
            grid_cols_dxa: Vec::new(),
            width: None,
            style: None,
            borders: None,
        });

        self.y_top = y_top;
        self.row_hs = self
            .rows
            .iter()
            .map(|r| if r.visible(markup) { r.minimum() } else { 0 })
            .collect();
        for f in &mut self.footprints {
            let end = visible[f.row_start + f.row_span - 1];
            f.physical_row = visible[f.physical_row];
            f.row_start = f.physical_row;
            f.row_span = end + 1 - f.row_start;
        }
        if !self.format.layout_fixed {
            self.fit_no_wrap(fonts, markup, left);
        }
        // Cells merged down, with the height each needs.
        let mut tall = Vec::new();
        let mut needs = Vec::with_capacity(self.footprints.len());
        for &f in &self.footprints {
            let x = self.edge(f.col_start);
            let w = self.edge(f.col_start + f.col_span) - x;
            let cell = &mut self.rows[f.physical_row].cells[f.physical_col];
            let (l, t, r, b) = cell.padding(&self.format);
            let text_w = (w - l - r).max(1);
            for p in &mut cell.paras {
                layout_cell_para(
                    fonts,
                    p,
                    &cell.resolved_style,
                    (x + l, text_w),
                    markup,
                    objects,
                );
            }
            // A nested table is as wide as the cell's text; it is moved to its place below.
            for nested in &mut cell.nested_tables {
                nested.layout_with_objects(fonts, text_w as f32, text_w, 0, markup, objects);
            }
            let need = cell.layout_stack() + t + b;
            needs.push(need);
            if f.row_span == 1 && !self.rows[f.row_start].exact() {
                self.row_hs[f.row_start] = self.row_hs[f.row_start].max(need);
            } else {
                tall.push((f, need));
            }
        }
        // The last row of a merge grows until the merged cell fits.
        for (f, need) in tall {
            let last = f.row_start + f.row_span - 1;
            let have: i32 = self.row_hs[f.row_start..=last].iter().sum();
            if let Some(r) = (f.row_start..=last)
                .rev()
                .find(|&r| self.rows[r].visible(markup) && !self.rows[r].exact())
            {
                self.row_hs[r] += (need - have).max(0);
            }
        }
        let mut y = 0;
        self.row_ys.clear();
        for row_h in &self.row_hs {
            self.row_ys.push(y);
            y += row_h;
        }
        for (f, need) in self.footprints.iter().zip(needs) {
            let (x, top, _, height) = self.cell_rect(f);
            let cell = &mut self.rows[f.physical_row].cells[f.physical_col];
            let (l, t, _, _) = cell.padding(&self.format);
            let free = (height - need).max(0);
            let styled = cell.resolved_style.as_ref().and_then(|s| s.v_align);
            let down = match cell.v_align.or(styled) {
                Some(CellVAlign::Center) => free / 2,
                Some(CellVAlign::Bottom) => free,
                _ => 0,
            };
            // The paragraphs and nested tables move together, one below the other.
            let y = y_top + top + t + down;
            for p in &mut cell.paras {
                p.y_top += y;
            }
            for nested in &mut cell.nested_tables {
                nested.shift(x + l, y);
            }
        }
        // One more pixel for the bottom border; a table with no row takes no room.
        self.height = if y == 0 { 0 } else { y + 1 };
    }

    fn fit_no_wrap(&mut self, fonts: &mut FontSystem, markup: MarkupView, left: i32) {
        if !self.footprints.iter().any(|f| {
            self.rows[f.physical_row].cells[f.physical_col]
                .format
                .no_wrap
        }) {
            return;
        }
        let mut min = vec![1; self.col_ws.len()];
        for f in &self.footprints {
            let cell = &mut self.rows[f.physical_row].cells[f.physical_col];
            let (l, _, r, _) = cell.padding(&self.format);
            if !cell.format.no_wrap {
                if f.col_span == 1 {
                    min[f.col_start] = min[f.col_start].max(l + r + 1);
                }
                continue;
            }
            let mut width = 0;
            for p in &mut cell.paras {
                if p.cell_style != cell.resolved_style {
                    p.rebuild_cell(fonts, &cell.resolved_style);
                }
                p.markup = None;
                p.editor.with_buffer_mut(|b| b.set_size(None, None));
                p.shape_text(fonts, 0, 0);
                p.project(fonts, markup);
                let measure = |b: &cosmic_text::Buffer| {
                    b.layout_runs()
                        .map(|r| r.line_w.ceil() as i32)
                        .max()
                        .unwrap_or(0)
                };
                width = width.max(match p.shown_markup() {
                    Some(m) => measure(&m.buffer),
                    None => p.editor.with_buffer(measure),
                });
            }
            let span = f.col_start..f.col_start + f.col_span;
            let need = (width.min(super::layout::MAX_PAGE_PX) + l + r
                - min[span.clone()].iter().sum::<i32>())
            .max(0);
            let mut remaining = need;
            for i in span.clone() {
                let amount = remaining / (span.end - i) as i32;
                min[i] += amount;
                remaining -= amount;
            }
        }
        let mut x = left;
        for i in 0..self.col_ws.len() {
            if self.col_ws[i] < min[i] {
                for (j, &floor) in min.iter().enumerate() {
                    let give = (self.col_ws[j] - floor).max(0).min(min[i] - self.col_ws[i]);
                    self.col_ws[i] += give;
                    self.col_ws[j] -= give;
                }
            }
        }
        for (pos, width) in self.col_xs.iter_mut().zip(&self.col_ws) {
            *pos = x;
            x += width;
        }
    }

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
            format: Default::default(),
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
            format: Default::default(),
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
                    inserted: false,
                    height: None,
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
        let at = at.min(table.rows.len());
        let template = table.rows.get(at.saturating_sub(1));
        let grid_before = template.map_or(0, |row| row.grid_before);
        let spans: Vec<u16> = template
            .map(|row| row.cells.iter().map(|cell| cell.grid_span).collect())
            .unwrap_or_default();
        let row = TableRowBlock {
            id: self.fresh_id(),
            grid_before,
            tbl_header: false,
            cant_split: false,
            deleted: false,
            inserted: false,
            height: None,
            cells: spans.into_iter().map(|s| self.empty_cell(s)).collect(),
        };
        if let Some(table) = self.table_mut(block) {
            table.rows.insert(at, row);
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
        if let Some(table) = self
            .table_mut(block)
            .filter(|t| !t.has_merged_cells && col < t.col_ids.len())
        {
            table.col_ids.remove(col);
            if col < table.grid_cols_dxa.len() {
                table.grid_cols_dxa.remove(col);
            }
            for row in &mut table.rows {
                if col < row.cells.len() {
                    row.cells.remove(col);
                }
            }
        } else {
            return;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableAffordance {
    /// The column immediately left of the dragged boundary.
    ColBorder {
        block_idx: usize,
        grid_col: usize,
        x_px: i32,
    },
    RowBorder {
        block_idx: usize,
        orig_row: usize,
        y_px: i32,
    },
    AddCol {
        block_idx: usize,
        boundary: usize,
        insert_before_col: Option<usize>,
    },
    /// None at the start, otherwise the zero-based original row.
    AddRow {
        block_idx: usize,
        after_row: Option<usize>,
    },
    SelectCol {
        block_idx: usize,
        grid_col: usize,
    },
    SelectRow {
        block_idx: usize,
        orig_row: usize,
    },
    SelectTable {
        block_idx: usize,
    },
}

#[derive(Debug, Clone)]
pub struct TableGeometry {
    pub block_idx: usize,
    pub table_path: Option<String>,
    /// All n+1 grid boundaries in document pixels, including inside spans.
    pub edges: Vec<i32>,
    /// Original row, visible top and bottom. Repeated headers retain their identity.
    pub rows: Vec<(usize, i32, i32)>,
}
impl TableBlock {
    pub fn geometry(&self, block_idx: usize) -> TableGeometry {
        let rows = self
            .row_ys
            .iter()
            .zip(&self.row_hs)
            .enumerate()
            .filter(|(_, (_, h))| **h > 0)
            .map(|(r, (y, h))| (r, self.y_top + y, self.y_top + y + h))
            .collect();
        TableGeometry {
            block_idx,
            table_path: self.orig_path.clone(),
            edges: (0..=self.col_ws.len()).map(|g| self.edge(g)).collect(),
            rows,
        }
    }

    /// All physical masters inside the smallest rectangle containing both
    /// cells and every merge it touches. Expanding one side may touch another.
    pub fn selection_masters(&self, a: (usize, usize), b: (usize, usize)) -> Vec<(usize, usize)> {
        let f = self.footprint(a.0, a.1);
        let g = self.footprint(b.0, b.1);
        let mut rows =
            f.row_start.min(g.row_start)..(f.row_start + f.row_span).max(g.row_start + g.row_span);
        let mut cols =
            f.col_start.min(g.col_start)..(f.col_start + f.col_span).max(g.col_start + g.col_span);
        loop {
            let mut result = Vec::new();
            let prev = (rows.clone(), cols.clone());
            for f in &self.footprints {
                let (bottom, right) = (f.row_start + f.row_span, f.col_start + f.col_span);
                if f.row_start < rows.end
                    && bottom > rows.start
                    && f.col_start < cols.end
                    && right > cols.start
                {
                    rows = rows.start.min(f.row_start)..rows.end.max(bottom);
                    cols = cols.start.min(f.col_start)..cols.end.max(right);
                    result.push((f.physical_row, f.physical_col));
                }
            }
            if prev.0 == rows && prev.1 == cols {
                return result;
            }
        }
    }
}
impl super::paginate::PageLayout {
    pub fn table_geometries(&self, blocks: &[CanvasBlock]) -> Vec<TableGeometry> {
        let mut out = Vec::new();
        for page in &self.pages {
            for s in &page.slices {
                let super::paginate::PageSliceKind::Table {
                    block_idx,
                    repeated_header_rows,
                    rows,
                } = &s.kind
                else {
                    continue;
                };
                let CanvasBlock::Table(src) = &blocks[*block_idx] else {
                    continue;
                };
                let t = &self.tables[block_idx];
                let x = (self.max_page_w_px - page.width_px) / 2 + s.x_px;
                let y = page.sheet_y_px + s.y_px;
                let rows = t
                    .row_bands(repeated_header_rows, rows)
                    .into_iter()
                    .map(|(r, from, to, dy)| (r, y + dy, y + dy + to - from))
                    .collect();
                let edges = (0..=t.col_ws.len()).map(|g| x + t.edge(g)).collect();
                out.push(TableGeometry {
                    block_idx: *block_idx,
                    table_path: src.orig_path.clone(),
                    edges,
                    rows,
                });
            }
        }
        out
    }
}
impl TableGeometry {
    pub fn add_col(&self, boundary: usize) -> Option<TableAffordance> {
        let n = self.edges.len().checked_sub(1)?;
        (boundary <= n).then_some(TableAffordance::AddCol {
            block_idx: self.block_idx,
            boundary,
            insert_before_col: (boundary < n).then_some(boundary + 1),
        })
    }
    pub fn delete_col(&self, grid_col: usize) -> Option<bitefoundry_docx::DocEdit> {
        (grid_col + 1 < self.edges.len()).then_some(bitefoundry_docx::DocEdit::TableDeleteCol {
            table_path: self.table_path.clone()?,
            col: grid_col + 1,
        })
    }

    /// Strips select rows/columns. The next band outside them holds insert
    /// chips. The whole intervening strip retains the nearest boundary.
    pub fn hit(&self, x: i32, y: i32, tolerance: i32) -> Option<TableAffordance> {
        self.hit_with_y_tolerance(x, y, tolerance, tolerance)
    }

    /// Same as [`Self::hit`], using separate horizontal and vertical snap tolerances
    /// so tall terminal cells do not leave vertical dead zones around row borders.
    pub fn hit_with_y_tolerance(
        &self,
        x: i32,
        y: i32,
        tol_x: i32,
        tol_y: i32,
    ) -> Option<TableAffordance> {
        use TableAffordance::*;
        let block_idx = self.block_idx;
        let (left, right) = (*self.edges.first()?, *self.edges.last()?);
        let (top, bottom) = (self.rows.first()?.1, self.rows.last()?.2);
        let t = tol_x.max(1);
        let ty = tol_y.max(1);
        if x < left - t * 4 || x > right + t || y < top - t * 4 || y > bottom + ty {
            return None;
        }
        let edge = self
            .edges
            .iter()
            .enumerate()
            .min_by_key(|(_, a)| x.abs_diff(**a))?;
        let &(orig_row, _, end) = self.rows.iter().min_by_key(|r| y.abs_diff(r.2))?;
        if y < top - t * 2 && (x - edge.1).abs() <= t * 2 {
            return self.add_col(edge.0);
        }
        if x < left - t * 2 && (y - top).abs().min((y - end).abs()) <= t * 2 {
            let after_row = if (y - top).abs() < (y - end).abs() {
                self.rows[0].0.checked_sub(1)
            } else {
                Some(orig_row)
            };
            return Some(AddRow {
                block_idx,
                after_row,
            });
        }
        if x < left && y < top {
            return Some(SelectTable { block_idx });
        }
        if y < top {
            let grid_col = self
                .edges
                .windows(2)
                .position(|e| (e[0]..e[1]).contains(&x))?;
            return Some(SelectCol {
                block_idx,
                grid_col,
            });
        }
        if x < left {
            let orig_row = self.rows.iter().find(|r| (r.1..r.2).contains(&y))?.0;
            return Some(SelectRow {
                block_idx,
                orig_row,
            });
        }
        if edge.0 > 0 && (x - edge.1).abs() <= t {
            return Some(ColBorder {
                block_idx,
                grid_col: edge.0 - 1,
                x_px: *edge.1,
            });
        }
        ((y - end).abs() <= ty).then_some(RowBorder {
            block_idx,
            orig_row,
            y_px: end,
        })
    }
}

/// Change the width to the left of the dragged edge, borrowing from its
/// neighbour for internal edges. Only the last edge changes the total.
pub fn resized_columns(widths: &[u32], grid_col: usize, delta_px: f64) -> Vec<u32> {
    let mut out = widths.to_vec();
    let Some(&value) = out.get(grid_col) else {
        return out;
    };
    let before = i64::from(value);
    let max = i64::from(u32::MAX);
    let mut delta = (delta_px * 15.).round() as i64;
    if let Some(next) = out.get_mut(grid_col + 1) {
        let after = i64::from(*next);
        if before + after < 2 {
            return out;
        }
        delta = delta.clamp((1 - before).max(after - max), (after - 1).min(max - before));
        *next = (i64::from(*next) - delta) as u32;
    }
    out[grid_col] = before.saturating_add(delta).clamp(1, max) as u32;
    out
}

pub fn resized_row(height_px: f64, delta_px: f64) -> RowHeight {
    RowHeight {
        val_twips: ((height_px + delta_px) * 15.).round().max(1.) as u32,
        rule: RowHeightRule::AtLeast,
    }
}

/// Lays out cell paragraph `p` at `x`, `text_w` px wide, shaped with the defaults of the
/// cell's style `style` and keeping its direct properties for edits and saves.
pub(super) fn layout_cell_para(
    fonts: &mut FontSystem,
    p: &mut ParaBlock,
    style: &Option<TableCellResolvedStyle>,
    (x, text_w): (i32, i32),
    markup: MarkupView,
    objects: &std::collections::HashMap<String, Vec<super::layout::WebSource>>,
) {
    let direct = (p.align, p.spacing.clone(), p.indent.clone());
    if let Some(style) = style {
        if p.align == ParagraphAlign::Left {
            p.align = style.align.unwrap_or(p.align);
        }
        if let Some(s) = &style.spacing {
            let dest = p.spacing.get_or_insert_default();
            if dest.line.is_none() {
                dest.line = s.line;
                dest.line_rule.clone_from(&s.line_rule);
            }
        }
        if let Some(i) = &style.indent {
            let dest = p.indent.get_or_insert_default();
            dest.left_twips = dest.left_twips.or(i.left_twips);
            dest.right_twips = dest.right_twips.or(i.right_twips);
            if dest.first_line_twips.is_none() && dest.hanging_twips.is_none() {
                dest.first_line_twips = i.first_line_twips;
                dest.hanging_twips = i.hanging_twips;
            }
        }
    }
    if p.cell_style != *style || p.align != direct.0 {
        p.rebuild_cell(fonts, style);
    }
    p.markup = None;
    p.layout(fonts, x, 0, text_w);
    p.layout_cell_images();
    p.project(fonts, markup);
    p.place_objects(fonts, objects);
    (p.align, p.spacing, p.indent) = direct;
}
