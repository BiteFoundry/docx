//! Table fragments in table coordinates, independent of the continuous canvas width.
use bitefoundry_docx::{
    DocEdit, DocxDocument, EditOptions, NoteKind, OpcConfig, ParagraphAlign, ParagraphSpacing,
    RowHeight, RowHeightRule, StyledRunInput, VMerge,
};
use cosmic_text::FontSystem;
use docx_cli::canvas::{
    layout::{CanvasBlock, CanvasDoc, Focus, MarkupView, ParaBlock},
    paginate::{paginate, PageLayout, PageSliceKind, TableRowSlice},
    table::{CellChild, TableBlock},
};

fn document(height: u32, note: bool) -> DocxDocument {
    let mut edits = vec![DocEdit::SetPageSetup {
        section_index: None,
        width_twips: None,
        height_twips: Some(2880 + height * 15),
        landscape: None,
        margin_top_twips: Some(1440),
        margin_bottom_twips: Some(1440),
        margin_left_twips: None,
        margin_right_twips: None,
        margin_header_twips: None,
        margin_footer_twips: None,
        margin_gutter_twips: None,
        different_first_page: None,
        page_num_start: Default::default(),
        page_num_fmt: Default::default(),
    }];
    if note {
        edits.push(DocEdit::AddNote {
            kind: NoteKind::Footnote,
            path: "/body/p[1]".into(),
            at_char: None,
            text: "on the second page".into(),
        });
    }
    let (bytes, _) = DocxDocument::create_blank()
        .unwrap()
        .apply_edits_bytes(&edits, &EditOptions::default())
        .unwrap();
    DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap()
}

fn canvas(source: &DocxDocument, rows: usize, cols: usize) -> CanvasDoc {
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), source, 600.);
    doc.insert_table(0, rows, cols);
    doc
}

fn table(doc: &mut CanvasDoc) -> &mut TableBlock {
    let CanvasBlock::Table(t) = &mut doc.blocks[0] else {
        unreachable!()
    };
    t
}

fn text(p: &mut ParaBlock, px: u32, content: &str) {
    p.spacing = Some(ParagraphSpacing {
        line: Some(px * 15),
        line_rule: Some("exact".into()),
        ..Default::default()
    });
    p.runs = vec![StyledRunInput {
        text: content.into(),
        font_size_half_pt: Some(18),
        ..Default::default()
    }];
}

fn pages(doc: &mut CanvasDoc, source: &DocxDocument) -> PageLayout {
    paginate(
        &mut doc.fonts,
        &doc.blocks[..1],
        source,
        MarkupView::NoMarkup,
    )
}

fn rows(layout: &PageLayout, page: usize) -> (&[usize], &[TableRowSlice]) {
    let PageSliceKind::Table {
        repeated_header_rows,
        rows,
        ..
    } = &layout.pages[page].slices[0].kind
    else {
        unreachable!()
    };
    (repeated_header_rows, rows)
}

fn assert_whole(layout: &PageLayout) {
    let t = &layout.tables[&0];
    let mut start = 0;
    let mut units = Vec::new();
    for r in 0..t.cells.len() {
        units.extend(t.row_split_units(r, 0));
    }
    for i in 0..layout.pages.len() {
        for row in rows(layout, i).1 {
            assert_eq!(start, t.row_ys[row.row_idx] + row.clip_y_start);
            start = t.row_ys[row.row_idx] + row.clip_y_end;
        }
        for &(a, b) in &units {
            assert!(
                b <= start || a >= start,
                "page {i}: {a}..{b} crosses {start}"
            );
        }
    }
    assert_eq!(start, t.total_h_px - 1);
}

#[test]
fn staggered_wrapped_cells_keep_x_and_round_trip_both_sides_of_the_cut() {
    let source = document(155, false);
    let mut doc = canvas(&source, 1, 2);
    for (i, (height, align)) in [(17, ParagraphAlign::Justify), (23, ParagraphAlign::Right)]
        .into_iter()
        .enumerate()
    {
        let p = &mut table(&mut doc).rows[0].cells[i].paras[0];
        text(
            p,
            height,
            &"alpha beta charlie delta bravo echo ".repeat(26),
        );
        p.align = align;
    }
    let uncut = pages(&mut doc, &document(2800, false));
    assert_eq!(uncut.pages.len(), 1);
    let layout = pages(&mut doc, &source);
    assert!(layout.pages.len() >= 3);
    assert_whole(&layout);
    let cut = rows(&layout, 0).1[0].clip_y_end;
    assert_eq!(cut, 155);
    for col in 0..2 {
        let p = &layout.tables[&0].cells[0][col][0];
        let original = &uncut.tables[&0].cells[0][col][0];
        let boxes: Vec<_> = p.lines(0).collect();
        let next = boxes.partition_point(|&(a, _)| a < cut);
        assert_eq!(boxes[next].0, cut);
        assert_eq!(boxes.len(), original.lines(0).count());
        let glyphs = |b: &cosmic_text::Buffer| {
            b.layout_runs()
                .nth(next - 1)
                .unwrap()
                .glyphs
                .iter()
                .map(|g| (g.start, g.end, g.x))
                .collect::<Vec<_>>()
        };
        assert_eq!(glyphs(&p.buffer), glyphs(&original.buffer));
        let focus = Focus::Cell {
            block: 0,
            row: 0,
            col,
            para: 0,
        };
        for (idx, page) in [(next - 1, 0), (next, 1)] {
            let run = p.buffer.layout_runs().nth(idx).unwrap();
            for glyph in [&run.glyphs[0], run.glyphs.last().unwrap()] {
                let caret = layout
                    .caret_in_pages(focus, glyph.start, &doc.blocks)
                    .unwrap();
                assert_eq!(caret.page_index, page);
                let hit = layout
                    .hit_test_body(
                        caret.sheet_x_px,
                        caret.doc_y_px + caret.height_px / 2,
                        &doc.blocks,
                    )
                    .unwrap();
                assert_eq!(hit.focus, focus);
                assert_eq!(
                    layout.hit_to_caret_offset(hit, &doc.blocks),
                    Some(glyph.start)
                );
            }
        }
    }
}

fn height(px: u32, rule: RowHeightRule) -> Option<RowHeight> {
    Some(RowHeight {
        val_twips: px * 15,
        rule,
    })
}

#[test]
fn three_row_master_moves_whole_or_breaks_inside_the_last_row() {
    let source = document(153, false);
    for n in [6, 22] {
        let mut doc = canvas(&source, 4, 2);
        let t = table(&mut doc);
        t.rows[0].height = height(55, RowHeightRule::Exact);
        for r in 1..4 {
            t.rows[r].cells[0].v_merge = Some(if r == 1 {
                VMerge::Restart
            } else {
                VMerge::Continue
            });
            text(&mut t.rows[r].cells[1].paras[0], 26, "side");
        }
        text(
            &mut t.rows[1].cells[0].paras[0],
            19,
            &vec!["Ag"; n].join("\n"),
        );
        let layout = pages(&mut doc, &source);
        let t = &layout.tables[&0];
        assert!(t.cells[1][0][0]
            .lines(0)
            .any(|(a, b)| a < t.row_ys[2] && b > t.row_ys[2]));
        assert_whole(&layout);
        if n == 6 {
            assert_eq!(rows(&layout, 0).1.len(), 1);
            assert_eq!(rows(&layout, 1).1.len(), 3);
            assert!(rows(&layout, 1).1[0].continued_vmerges.is_empty());
        } else {
            assert!(layout.pages.len() > 2);
            assert_eq!(rows(&layout, 1).1[0].continued_vmerges, [(0, 1)]);
        }
    }
}

#[test]
fn nested_lines_and_following_paragraph_shift_with_the_sibling_grid() {
    let source = document(155, false);
    let mut doc = canvas(&source, 1, 2);
    doc.insert_table(0, 1, 1);
    let CanvasBlock::Table(mut nested) = doc.blocks.remove(0) else {
        unreachable!()
    };
    text(
        &mut nested.rows[0].cells[0].paras[0],
        17,
        &["Ag"; 19].join("\n"),
    );
    let row = &mut table(&mut doc).rows[0];
    text(&mut row.cells[1].paras[0], 23, &["by"; 15].join("\n"));
    let cell = &mut row.cells[0];
    cell.order = vec![CellChild::Table(0), CellChild::Para(0)];
    cell.nested_tables.push(nested);
    text(&mut cell.paras[0], 17, "after");
    let layout = pages(&mut doc, &source);
    assert_whole(&layout);
    let t = &layout.tables[&0];
    let (y, nested) = &t.nested_tables[0][0][0];
    assert!(nested.total_h_px > 19 * 17 + 1);
    assert_eq!(t.cells[0][0][0].y_offset_px, y + nested.total_h_px);
}

#[test]
fn bindings_move_to_a_fresh_page_and_release_when_too_tall() {
    let source = document(150, false);
    for kind in ["keepNext", "keepLines", "cantSplit", "oversize"] {
        let mut doc = canvas(&source, 3, 1);
        let t = table(&mut doc);
        t.rows[0].height = height(92, RowHeightRule::Exact);
        t.rows[1].cant_split = matches!(kind, "cantSplit" | "oversize");
        let p = &mut t.rows[1].cells[0].paras[0];
        let n = match kind {
            "keepNext" => 2,
            "oversize" => 12,
            _ => 4,
        };
        text(p, 20, &vec!["line"; n].join("\n"));
        p.flow.keep_next = kind == "keepNext";
        p.flow.keep_lines = kind == "keepLines";
        text(&mut t.rows[2].cells[0].paras[0], 25, "next");
        let layout = pages(&mut doc, &source);
        assert_whole(&layout);
        let first = rows(&layout, 0).1;
        match kind {
            // Only the last line travels with the first line of the next row.
            "keepNext" => assert_eq!(first[1].clip_y_end, 20),
            "oversize" => assert_eq!(first[1].clip_y_end, 40),
            _ => assert_eq!(first.len(), 1, "{kind}"),
        }
    }
}

#[test]
fn repeated_header_reserves_only_notes_of_lines_that_survive_the_cut() {
    let source = document(180, true);
    let mut doc = canvas(&source, 2, 1);
    let CanvasBlock::Paragraph(body) = &doc.blocks[1] else {
        unreachable!()
    };
    let mut refs = body.inline_anchors.clone();
    assert_eq!(refs.len(), 1);
    refs[0].byte_offset = 6 * 3;
    let t = table(&mut doc);
    t.rows[0].tbl_header = true;
    text(&mut t.rows[0].cells[0].paras[0], 20, "Header");
    let p = &mut t.rows[1].cells[0].paras[0];
    text(p, 20, &["Ag"; 11].join("\n"));
    p.inline_anchors = refs;
    let layout = pages(&mut doc, &source);
    assert_whole(&layout);
    assert_eq!(rows(&layout, 0).1[1].clip_y_end, 120);
    assert!(layout.pages[0].footnotes.is_empty());
    assert_eq!(rows(&layout, 1).0, [0]);
    assert_eq!(rows(&layout, 1).1[0].slice_y_offset, 20);
    assert_eq!(layout.pages[1].footnotes.len(), 1);
    let page = &layout.pages[1];
    let s = &page.slices[0];
    assert!(s.y_px + s.h_px <= page.footnote_rule_y_px.unwrap());
}

#[test]
fn exact_rows_keep_only_whole_ink_and_preserve_text_and_merged_height() {
    let source = document(200, false);
    let mut doc = canvas(&source, 5, 1);
    let t = table(&mut doc);
    for (r, h) in [20, 16, 8, 8, 12].into_iter().enumerate() {
        t.rows[r].height = height(h, RowHeightRule::Exact);
        text(&mut t.rows[r].cells[0].paras[0], 22, "Ag\nAg");
    }
    t.rows[2].cells[0].paras[0].runs[0].font_size_half_pt = Some(36);
    t.rows[3].cells[0].v_merge = Some(VMerge::Restart);
    t.rows[4].cells[0].v_merge = Some(VMerge::Continue);
    let layout = pages(&mut doc, &source);
    let t = &layout.tables[&0];
    assert_eq!(t.row_hs, [20, 16, 8, 8, 12]);
    for (r, n) in [(0, 1), (1, 1), (2, 0), (3, 1)] {
        let p = &t.cells[r][0][0];
        assert_eq!(p.buffer.layout_runs().count(), 2);
        assert_eq!(p.lines(0).count(), n, "row {r}");
        assert_eq!(
            layout.caret_in_pages(
                Focus::Cell {
                    block: 0,
                    row: r,
                    col: 0,
                    para: 0
                },
                3,
                &doc.blocks
            ),
            None
        );
    }
}

#[test]
fn oversized_text_stays_whole_and_a_header_that_excludes_the_first_unit_is_omitted() {
    let source = document(150, false);
    for px in [100, 210] {
        let mut doc = canvas(&source, 2, 1);
        let t = table(&mut doc);
        t.rows[0].tbl_header = true;
        text(&mut t.rows[0].cells[0].paras[0], 70, "header");
        text(&mut t.rows[1].cells[0].paras[0], px, "Ag");
        let layout = pages(&mut doc, &source);
        assert_whole(&layout);
        assert_eq!(layout.pages.len(), 2);
        assert_eq!(rows(&layout, 0).1.len(), 1);
        let (heads, body) = rows(&layout, 1);
        assert!(heads.is_empty());
        assert_eq!(body[0].clip_y_end, px as i32);
        assert_eq!(body[0].slice_y_offset, 0);
    }
}

#[test]
fn keep_next_within_a_cell_binds_the_final_line_to_the_next_paragraph() {
    let source = document(150, false);
    let mut doc = canvas(&source, 2, 2);
    let t = table(&mut doc);
    t.rows[0].height = height(91, RowHeightRule::Exact);
    let mut next = t.rows[1].cells[1].paras.pop().unwrap();
    text(&mut next, 25, "next");
    let cell = &mut t.rows[1].cells[0];
    text(&mut cell.paras[0], 20, "first\nlast");
    cell.paras[0].flow.keep_next = true;
    cell.paras.push(next);
    let layout = pages(&mut doc, &source);
    assert_whole(&layout);
    assert_eq!(rows(&layout, 0).1[1].clip_y_end, 20);
}
