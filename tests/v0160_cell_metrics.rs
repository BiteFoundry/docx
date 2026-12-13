//! Cell geometry shared by the continuous and paginated table layouts.
use bitefoundry_docx::{
    CellMargins, CellVAlign, DocxDocument, ParagraphAlign, ParagraphIndent, ParagraphSpacing,
    RowHeight, RowHeightRule, TableCellResolvedStyle, TableWidth, VMerge,
};
use cosmic_text::{Align, Edit, FontSystem};
use docx_cli::canvas::{
    layout::{CanvasBlock, CanvasDoc, MarkupView},
    paginate::{CELL_PAD_X_PX, CELL_PAD_Y_PX, CELL_PARA_GAP_PX},
    table::{CellChild, TableBlock},
};
use std::sync::Arc;

fn table(rows: usize, cols: usize) -> (FontSystem, TableBlock) {
    let docx = DocxDocument::create_blank().unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.);
    doc.insert_table(0, rows, cols);
    let CanvasBlock::Table(t) = doc.blocks.remove(0) else {
        unreachable!()
    };
    (doc.fonts, t)
}

fn layout(fonts: &mut FontSystem, t: &mut TableBlock) {
    t.layout(fonts, 600., 600, 31, MarkupView::NoMarkup);
}

fn spacing(before: u32, after: u32) -> ParagraphSpacing {
    ParagraphSpacing {
        before_twips: Some(before),
        after_twips: Some(after),
        line: Some(180),
        line_rule: Some("exact".into()),
    }
}

#[test]
fn ten_empty_rows_keep_only_the_paragraph_marks_and_one_final_border() {
    assert_eq!((CELL_PAD_X_PX, CELL_PAD_Y_PX, CELL_PARA_GAP_PX), (8, 0, 0));
    let (mut fonts, mut t) = table(10, 1);
    for row in &mut t.rows {
        row.height = Some(RowHeight {
            rule: RowHeightRule::Auto,
            val_twips: 900,
        });
        row.cells[0].paras[0].spacing = Some(spacing(0, 0));
    }
    layout(&mut fonts, &mut t);
    assert_eq!(t.row_hs, [12; 10]);
    for (i, row) in t.rows.iter().enumerate() {
        let p = &row.cells[0].paras[0];
        assert_eq!(
            (p.x_left, p.y_top, p.height),
            (8, t.y_top + i as i32 * 12, 12)
        );
        assert_eq!(p.editor.with_buffer(|b| b.size().0), Some(585.));
    }
    assert_eq!(t.height, 121);
}

#[test]
fn grid_then_single_cells_then_spans_then_unassigned_columns() {
    let (mut fonts, mut t) = table(2, 5);
    t.grid_cols_dxa = vec![1500, 0];
    let first = &mut t.rows[0].cells;
    first[0].format.width = Some(TableWidth::Dxa(3000));
    first[1].format.width = Some(TableWidth::Dxa(1500));
    let row = &mut t.rows[1];
    row.grid_before = 1;
    row.cells.truncate(2);
    row.cells[0].format.width = Some(TableWidth::Pct(1250));
    row.cells[1].grid_span = 2;
    row.cells[1].format.width = Some(TableWidth::Dxa(3000));
    layout(&mut fonts, &mut t);
    assert_eq!(t.col_ws, [100, 150, 100, 100, 150]);
    assert_eq!(t.cell_span(1, 1), (250, 200));

    t.grid_cols_dxa.clear();
    t.rows[0].cells[2].format.width = Some(TableWidth::Dxa(1200));
    layout(&mut fonts, &mut t);
    assert_eq!(t.col_ws, [200, 150, 80, 120, 50]);

    t.rows[0].cells[4].format.width = Some(TableWidth::Pct(3750));
    layout(&mut fonts, &mut t);
    assert_eq!(t.col_ws, [120, 90, 48, 72, 270]);
    t.grid_cols_dxa = vec![1500; 5];
    layout(&mut fonts, &mut t);
    assert_eq!(t.col_ws, [120; 5]);

    // A fractional percentage must still end at the right edge.
    t.grid_cols_dxa = vec![375; 4];
    t.rows[0].cells[4].format.width = Some(TableWidth::Pct(942));
    t.layout(&mut fonts, 401., 401, 0, MarkupView::NoMarkup);
    assert_eq!(t.col_ws.iter().sum::<i32>(), 401);
}

#[test]
fn margins_cascade_per_side_and_style_paragraph_defaults_stay_out_of_edits() {
    let (mut fonts, mut t) = table(1, 1);
    Arc::make_mut(&mut t.format).cell_margins = Some(CellMargins {
        left: Some(300),
        top: Some(150),
        ..Default::default()
    });
    let c = &mut t.rows[0].cells[0];
    c.resolved_style = Some(TableCellResolvedStyle {
        cell_margins: Some(CellMargins {
            left: Some(150),
            top: Some(225),
            right: Some(108),
            bottom: Some(75),
        }),
        align: Some(ParagraphAlign::Right),
        spacing: Some(spacing(120, 45)),
        indent: Some(ParagraphIndent {
            left_twips: Some(90),
            ..Default::default()
        }),
        ..Default::default()
    });
    c.format.margins = Some(CellMargins {
        top: Some(0),
        ..Default::default()
    });
    c.paras[0].spacing = Some(ParagraphSpacing {
        before_twips: Some(0),
        ..Default::default()
    });
    layout(&mut fonts, &mut t);
    let p = &t.rows[0].cells[0].paras[0];
    assert_eq!((p.x_left, p.y_top, p.height), (26, t.y_top, 12));
    assert_eq!(p.editor.with_buffer(|b| b.size().0), Some(567.));
    assert_eq!(
        p.editor.with_buffer(|b| b.lines[0].align()),
        Some(Align::Right)
    );
    assert_eq!(p.align, ParagraphAlign::Left);
    assert!(p.indent.is_none() && p.spacing.as_ref().unwrap().line.is_none());
    assert_eq!(t.row_hs, [12 + 3 + 5]);
    let c = &mut t.rows[0].cells[0];
    c.format.margins = Some(CellMargins {
        bottom: Some(0),
        ..Default::default()
    });
    c.paras[0].spacing = Some(spacing(0, 0));
    layout(&mut fonts, &mut t);
    assert_eq!(t.row_hs, [10 + 12]);
    let c = &mut t.rows[0].cells[0];
    c.resolved_style.as_mut().unwrap().before_lines = Some(50);
    c.paras[0].spacing = None;
    c.paras[0].indent = Some(ParagraphIndent {
        left_twips: Some(0),
        ..Default::default()
    });
    layout(&mut fonts, &mut t);
    let p = &t.rows[0].cells[0].paras[0];
    assert_eq!((p.x_left, p.y_top), (20, t.y_top + 10 + 8));
    assert_eq!(t.row_hs, [10 + 8 + 12 + 3]);
}

#[test]
fn adjacent_margins_collapse_and_hits_change_at_the_next_top() {
    let (mut fonts, mut t) = table(1, 2);
    let mut second = t.rows[0].cells.pop().unwrap().paras.pop().unwrap();
    second.spacing = Some(spacing(90, 45));
    let c = &mut t.rows[0].cells[0];
    c.paras[0].spacing = Some(spacing(30, 150));
    c.paras.push(second);
    layout(&mut fonts, &mut t);
    let ps = &t.rows[0].cells[0].paras;
    assert_eq!(ps[0].y_top, 33);
    assert_eq!(ps[1].y_top, 33 + 12 + 10);
    assert_eq!(t.row_hs, [2 + 12 + 10 + 12 + 3]);
    assert_eq!(t.hit_test(10, 23), Some((0, 0, 0)));
    assert_eq!(t.hit_test(10, 24), Some((0, 0, 1)));

    t.rows[0].cells[0].resolved_style = Some(TableCellResolvedStyle {
        contextual_spacing: Some(true),
        ..Default::default()
    });
    layout(&mut fonts, &mut t);
    assert_eq!(t.row_hs, [2 + 12 + 12 + 3]);
    t.rows[0].cells[0].paras[1].style_id = Some("Other".into());
    layout(&mut fonts, &mut t);
    assert_eq!(t.row_hs, [2 + 12 + 10 + 12 + 3]);
}

#[test]
fn nested_table_uses_each_neighbouring_margin_and_moves_with_bottom_alignment() {
    let (mut fonts, mut t) = table(1, 2);
    let (_, mut nested) = table(1, 1);
    nested.rows[0].cells[0].paras[0].spacing = Some(spacing(0, 0));
    let row = &mut t.rows[0];
    row.height = Some(RowHeight {
        rule: RowHeightRule::AtLeast,
        val_twips: 1500,
    });
    let mut last = row.cells.pop().unwrap().paras.pop().unwrap();
    last.spacing = Some(spacing(90, 45));
    let c = &mut row.cells[0];
    c.v_align = Some(CellVAlign::Bottom);
    c.format.margins = Some(CellMargins {
        bottom: Some(75),
        ..Default::default()
    });
    c.paras[0].spacing = Some(spacing(30, 150));
    c.paras.push(last);
    c.nested_tables.push(nested);
    c.order = vec![CellChild::Para(0), CellChild::Table(0), CellChild::Para(1)];
    layout(&mut fonts, &mut t);
    let c = &t.rows[0].cells[0];
    let (first, last, nested) = (&c.paras[0], &c.paras[1], &c.nested_tables[0]);
    assert_eq!(t.row_hs, [100]);
    assert_eq!(last.y_top + last.height + 3 + 5, t.y_top + 100);
    assert_eq!(nested.y_top + 13 + 6, last.y_top);
    assert_eq!(first.y_top + 12 + 10, nested.y_top);
    assert_eq!(t.hit_test(10, nested.y_top - t.y_top), Some((0, 0, 0)));
    assert_eq!(t.hit_test(10, last.y_top - t.y_top), Some((0, 0, 1)));
}

#[test]
fn merged_deficit_skips_hidden_and_exact_rows() {
    let (mut fonts, mut t) = table(4, 1);
    t.rows[0].cells[0].v_merge = Some(VMerge::Restart);
    t.rows[0].cells[0].paras[0].spacing = Some(spacing(0, 300));
    for row in &mut t.rows[1..] {
        row.cells[0].v_merge = Some(VMerge::Continue);
    }
    t.rows[0].height = Some(RowHeight {
        rule: RowHeightRule::AtLeast,
        val_twips: 150,
    });
    t.rows[2].deleted = true;
    t.rows[3].height = Some(RowHeight {
        rule: RowHeightRule::Exact,
        val_twips: 75,
    });
    layout(&mut fonts, &mut t);
    assert_eq!(t.row_hs, [10, 17, 0, 5]);
    assert_eq!(t.height, 33);
}
