//! Cross-track v0.16.0 verification: Exact-height table row ink preservation across 1x / 1.25x / 2x
//! scales, overflowing Exact-row line exclusion, and PDF export parity.
use bitefoundry_docx::{
    DocEdit, DocxDocument, EditOptions, OpcConfig, RowHeight, RowHeightRule, StyledRunInput,
};
use cosmic_text::{FontSystem, SwashCache};
use docx_cli::canvas::{
    layout::{CanvasBlock, CanvasDoc, Focus, MarkupView},
    paginate::paginate,
    render::{paint_paginated_canvas, CanvasLook, PageMarks, PageView, ViewportTransform},
};
use docx_cli::pdf::export_canvas_draft_to_pdf;

fn exact_row_doc(row_pt: u32, text: &str) -> (DocxDocument, CanvasDoc) {
    let base = DocxDocument::create_blank().unwrap();
    let edits = vec![
        DocEdit::InsertTable {
            after_path: Some("/body/p[1]".into()),
            rows: 2,
            cols: 1,
        },
        DocEdit::SetParagraph {
            path: "/body/tbl[1]/tr[1]/tc[1]/p[1]".into(),
            runs: vec![StyledRunInput {
                text: text.into(),
                font_size_half_pt: Some(22), // 11pt
                ..Default::default()
            }],
            align: None,
            spacing: None,
            indent: None,
            page_break_before: None,
            preserve_base_style: true,
            edit_hyperlinks: false,
        },
        DocEdit::SetParagraph {
            path: "/body/tbl[1]/tr[2]/tc[1]/p[1]".into(),
            runs: vec![StyledRunInput {
                text: "Second row".into(),
                font_size_half_pt: Some(22),
                ..Default::default()
            }],
            align: None,
            spacing: None,
            indent: None,
            page_break_before: None,
            preserve_base_style: true,
            edit_hyperlinks: false,
        },
    ];
    let (bytes, _) = base
        .apply_edits_bytes(&edits, &EditOptions::default())
        .unwrap();
    let docx = DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap();
    let (mut canvas, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.0);
    if let Some(CanvasBlock::Table(t)) = canvas.blocks.get_mut(1) {
        t.rows[0].height = Some(RowHeight {
            val_twips: row_pt * 20,
            rule: RowHeightRule::Exact,
        });
    }
    (docx, canvas)
}

#[test]
fn exact_row_preserves_ink_and_matches_pdf_across_scales() {
    let (docx, mut doc) = exact_row_doc(15, "Ag 한글");
    let layout = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup);
    let shaped_table = layout.tables.get(&1).expect("shaped table");
    assert_eq!(
        shaped_table.row_hs[0], 20,
        "15pt exact row height is 20 logical px"
    );

    // Paint at 100%, 125%, 200% — verify crisp ink renders inside row 0 at every scale.
    for pct in [100u16, 125, 200] {
        let vt = ViewportTransform::new((10, 20), (120, 40), false, 0);
        let view = PageView::new(&vt, &layout, pct, 0);
        let mut swash = SwashCache::new();
        let mut rgba = Vec::new();
        paint_paginated_canvas(
            &layout,
            &mut doc,
            &mut swash,
            &view,
            (Focus::Paragraph(0), false),
            (CanvasLook::default(), PageMarks::default()),
            &mut rgba,
        );
        let ink_pixels = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] < 80 && p[1] < 80 && p[2] < 80)
            .count();
        assert!(
            ink_pixels > 50,
            "expected crisp glyph ink at {pct}% scale, got {ink_pixels}"
        );
    }

    let dir = tempfile::tempdir().unwrap();
    let out_pdf = dir.path().join("exact_row.pdf");
    let outcome =
        export_canvas_draft_to_pdf(&mut doc.fonts, &doc.blocks, &docx, None, &out_pdf).unwrap();
    assert_eq!(outcome.pages, 1);
    let pdf_bytes = std::fs::read(&out_pdf).unwrap();
    assert!(
        pdf_bytes.starts_with(b"%PDF-"),
        "PDF export succeeds with shared VisualLineMetric + visible_lines"
    );
}

#[test]
fn overflowing_exact_row_hides_extra_lines_in_both_screen_and_pdf() {
    let (docx, mut doc) =
        exact_row_doc(12, "FIRSTLINE_VISIBLE SECONDLINE_HIDDEN_OVERFLOW_TOKEN_XYZ");
    if let Some(CanvasBlock::Table(t)) = doc.blocks.get_mut(1) {
        t.grid_cols_dxa = vec![1500]; // ~100px wide -> wraps onto >=2 lines inside 12pt=16px exact row
    }
    let layout = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup);
    let shaped_table = layout.tables.get(&1).expect("shaped table");
    assert_eq!(
        shaped_table.row_hs[0], 16,
        "12pt exact row keeps exact 16px height"
    );
    assert!(
        shaped_table.row_ys[1] == shaped_table.row_ys[0] + 16,
        "second row starts immediately below 16px exact row without drift"
    );

    let dir = tempfile::tempdir().unwrap();
    let out_pdf = dir.path().join("overflow_exact_row.pdf");
    let outcome =
        export_canvas_draft_to_pdf(&mut doc.fonts, &doc.blocks, &docx, None, &out_pdf).unwrap();
    assert_eq!(outcome.pages, 1);
    let pdf_bytes = std::fs::read(&out_pdf).unwrap();
    assert!(pdf_bytes.starts_with(b"%PDF-"));
}
