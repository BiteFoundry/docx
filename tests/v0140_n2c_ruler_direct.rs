use bitefoundry_docx::{
    DocEdit, DocxDocument, FloatingWrap, HeaderFooterAction, HeaderFooterKind, HeaderFooterSlot,
    ParagraphIndent, StyledRunInput, TabAlign, TabLeader, TabStop,
};
use cosmic_text::{Action, Edit, FontSystem, SwashCache};
use docx_cli::canvas::{
    chrome_contract::{CanvasProjection, ChromeHit, RulerUnit},
    image::ImageItem,
    layout::{
        leader_spans, line_offset, BlockId, CanvasBlock, CanvasDoc, Focus, MarkupView, ObjectKind,
    },
    paginate::paginate,
    render::*,
    ruler::*,
    table::*,
};
use docx_cli::pdf::export_canvas_draft_to_pdf_with_options;

const P: &str = "/body/p[1]";
fn make(edits: &[DocEdit]) -> DocxDocument {
    let (bytes, _) = DocxDocument::create_blank()
        .unwrap()
        .apply_edits_bytes(edits, &Default::default())
        .unwrap();
    DocxDocument::from_bytes(bytes, Default::default()).unwrap()
}
fn sheet() -> DocEdit {
    serde_json::from_value(serde_json::json!({"op":"set_page_setup","width_twips":11880,"margin_left_twips":1440,"margin_right_twips":1440})).unwrap()
}
fn canvas(doc: &DocxDocument) -> CanvasDoc {
    CanvasDoc::from_docx(FontSystem::new(), doc, 600.).0
}
fn indent(d: i32) -> ParagraphIndent {
    ParagraphIndent {
        left_twips: Some(900),
        right_twips: Some(600),
        first_line_twips: Some(d.max(0) as u32 * 15),
        hanging_twips: Some((-d).max(0) as u32 * 15),
    }
}

#[test]
fn first_visual_line_uses_its_own_measure() {
    let doc = make(&[sheet()]);
    let mut c = canvas(&doc);
    let focus = Focus::Paragraph(0);
    let text = "W".repeat(230);
    c.insert(
        focus,
        0,
        &text,
        &StyledRunInput {
            hyperlink: Some("https://example.org".into()),
            ..Default::default()
        },
    );
    for d in [40, -40] {
        c.format_para(0, |p| p.indent = Some(indent(d)));
        let mut layout = paginate(&mut c.fonts, &c.blocks, &doc, MarkupView::Simple);
        let a = &layout.paras[&0];
        assert_eq!(a.text, text);
        assert_eq!(a.shaped_width_px, 600);
        let p = c.para(0).unwrap();
        assert_eq!((p.x_left, p.first_line_offset()), (60, d));
        p.editor.with_buffer(|b| {
            assert_eq!(b.layout_runs().count(), a.lines.len());
            for (i, (r, s)) in b.layout_runs().zip(a.buffer.layout_runs()).enumerate() {
                let delta = if i == 0 { d } else { 0 };
                assert_eq!(a.lines[i].x_offset_px, delta);
                assert_eq!(line_offset(b, i), delta);
                assert_eq!(r.line_w, s.line_w);
                let right = (60 + delta) as f32 + r.line_w;
                assert!(right <= 560.01, "{i} {right}");
                if i + 1 < a.lines.len() {
                    assert!(right + r.glyphs[0].w > 560., "{i} {right}");
                }
            }
            let rects = selection_rects(b, 0..text.len(), 0..2);
            assert_eq!((rects[0].0, rects[1].0), (d, 0));
        });
        for byte in [0, a.lines[1].byte_start, a.lines[2].byte_start + 1] {
            c.para_mut(0).unwrap().set_caret(byte);
            let (x, y, h) = c.para(0).unwrap().caret_rect();
            let caret = layout.caret_in_pages(focus, byte, &c.blocks).unwrap();
            assert_eq!(caret.sheet_x_px, 156 + x);
            let hit = layout
                .hit_test_body(caret.sheet_x_px + 1, caret.doc_y_px + 2, &c.blocks)
                .unwrap();
            assert_eq!(layout.hit_to_caret_offset(hit, &c.blocks), Some(byte));
            c.act(
                focus,
                Action::Click {
                    x: x + 1,
                    y: y + h / 2,
                },
            );
            assert_eq!(c.para(0).unwrap().caret(), byte);
        }
        let (_, _, png) = paint_page_rgba(&layout, 0, &mut c, &mut SwashCache::new(), None);
        let first = layout.caret_in_pages(focus, 0, &c.blocks).unwrap();
        let row = png
            .as_chunks::<{ 792 * 4 }>()
            .0
            .iter()
            .skip(first.sheet_y_px as usize)
            .take(first.height_px as usize);
        let min_x = row
            .filter_map(|r| r.as_chunks::<4>().0.iter().position(|p| p[0] < 150))
            .min()
            .unwrap();
        assert!((min_x as i32 - first.sheet_x_px).abs() < 4);
        let out = tempfile::tempdir().unwrap();
        let path = out.path().join("indent.pdf");
        let pdf = export_canvas_draft_to_pdf_with_options(
            &mut c.fonts,
            &c.blocks,
            &doc,
            None,
            &path,
            MarkupView::Simple,
            None,
        )
        .unwrap();
        assert_eq!(pdf.pages, layout.pages.len());
        let bytes = std::fs::read(&path).unwrap();
        let content = String::from_utf8_lossy(&bytes);
        // The PDF link rectangles span the first and last glyph of each visual run.
        let links: Vec<_> = content
            .lines()
            .filter_map(|l| l.split_once("/Rect["))
            .map(|(_, r)| {
                r.split(']')
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .map(|v| v.parse::<f32>().unwrap())
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(links.len(), a.lines.len());
        for (i, (r, link)) in a.buffer.layout_runs().zip(links).enumerate() {
            let x = (156 + a.lines[i].x_offset_px) as f32;
            assert!((link[0] - x * 0.75).abs() < 0.01);
            assert!((link[2] - (x + r.line_w) * 0.75).abs() < 0.01);
        }
        // Keep the same line count even on fonts where the last W fills the line.
        let last = a.buffer.layout_runs().last().unwrap();
        let full_line = last.line_w + last.glyphs[0].w > 500.;
        if full_line {
            c.delete(focus, 1, 2);
        } else {
            c.insert(focus, 1, "W", &Default::default());
        }
        let CanvasBlock::Paragraph(p) = &c.blocks[0] else {
            panic!()
        };
        assert!(layout.try_update_para(&mut c.fonts, 0, p, MarkupView::Simple));
        let full = paginate(&mut c.fonts, &c.blocks, &doc, MarkupView::Simple);
        assert_eq!(layout.paras[&0].lines, full.paras[&0].lines);
        if full_line {
            c.insert(
                focus,
                1,
                "W",
                &StyledRunInput {
                    hyperlink: Some("https://example.org".into()),
                    ..Default::default()
                },
            );
        } else {
            c.delete(focus, 1, 2);
        }
    }
}

#[test]
fn tabs_clusters_and_explicit_breaks_keep_source_offsets() {
    let doc = make(&[sheet()]);
    let mut c = canvas(&doc);
    let text = format!("A\tB {}\nA\tB\n", "e\u{301}한글 שלום ".repeat(20));
    c.insert(Focus::Paragraph(0), 0, &text, &StyledRunInput::default());
    c.format_para(0, |p| {
        p.indent = Some(indent(40));
        p.tabs = vec![TabStop {
            pos_twips: 3000,
            align: TabAlign::Left,
            leader: TabLeader::Dot,
        }];
    });
    let p = c.para_mut(0).unwrap();
    p.select(1, text.len() - 1);
    assert_eq!(p.selection(), Some((1, text.len() - 1)));
    let layout = paginate(&mut c.fonts, &c.blocks, &doc, MarkupView::Simple);
    let a = &layout.paras[&0];
    assert_eq!(a.lines.last().unwrap().byte_end, text.len());
    for line in &a.lines {
        assert!(text.is_char_boundary(line.byte_start));
        assert!(!text[line.byte_start..].starts_with('\u{301}'));
    }
    let leaders = leader_spans(&a.buffer);
    assert_eq!(leaders.len(), 2);
    for span in leaders {
        assert!((span.x1_px + 60. - 200.).abs() < 1., "{span:?}");
    }
    c.set_width(280.);
    assert_eq!(c.para(0).unwrap().selection(), Some((1, text.len() - 1)));
}

#[test]
fn same_paragraph_live_targets_in_both_views() {
    let eq = DocEdit::InsertEquation {
        path: P.into(),
        latex: "x+1".into(),
        display: false,
    };
    let textbox = |x, wrap| DocEdit::InsertTextbox {
        path: P.into(),
        paragraphs: vec!["Same".into()],
        width_emu: 80 * 9525,
        height_emu: 40 * 9525,
        x_emu: x * 9525i64,
        y_emu: 150 * 9525,
        wrap,
        fill_color: None,
        border_color: None,
    };
    let doc = make(&[
        eq.clone(),
        eq,
        textbox(0, FloatingWrap::None),
        textbox(150, FloatingWrap::None),
        textbox(300, FloatingWrap::BehindText),
    ]);
    let mut c = canvas(&doc);
    let layout = paginate(&mut c.fonts, &c.blocks, &doc, MarkupView::Simple);
    for (idx, item) in doc.equations().iter().enumerate() {
        assert_eq!(
            layout.pages[0].equations[idx].hit.engine_target,
            item.target
        );
    }
    let web = c.rendered_objects();
    for (list, is_page) in [(&web, false), (&layout.pages[0].objects, true)] {
        for (suffix, kind) in [
            ("math[2]", ObjectKind::Equation),
            ("txbx[2]", ObjectKind::Textbox),
            ("txbx[3]", ObjectKind::Textbox),
        ] {
            let target = format!("{P}/{suffix}");
            let o = list.iter().find(|o| o.engine_target == target).unwrap();
            let (x, y, w, h) = o.rect_doc_px;
            let hit = |behind| {
                if is_page {
                    layout.hit_test_object(x + w / 2, y + h / 2, behind)
                } else {
                    c.hit_test_object(x + w / 2, y + h / 2, behind)
                }
            };
            assert_eq!(hit(true).as_ref(), Some(o));
            assert_eq!(o.orig_para_path, P);
            assert_eq!((o.block_idx, o.kind), (0, kind));
            assert_eq!(hit(false).is_none(), suffix == "txbx[3]");
        }
    }
}

fn view() -> CanvasProjection {
    CanvasProjection::new([800., 600.], [900., 1200.], 1.25, [62., 0.])
}

#[test]
fn ruler_projects_snaps_and_commits_from_capture() {
    use RulerMarker::{FirstLineIndent, HangingIndent, LeftIndentBox, LeftMargin, RightIndent};
    let mut s = RulerSnapshot {
        unit: RulerUnit::Inch,
        active_tab_align: TabAlign::Right,
        page_left_doc_x: 10.,
        page_right_doc_x: 810.,
        text_left_doc_x: 110.,
        text_right_doc_x: 710.,
        first_line_px: 100.,
        left_indent_px: 60.,
        right_indent_px: 40.,
        tabs: vec![TabStop {
            pos_twips: 2400,
            align: TabAlign::Left,
            leader: TabLeader::Dot,
        }],
        is_paginated: true,
    };
    let v = view();
    let screen = |x: f64| v.screen([110. + x, 0.])[0];
    assert_eq!(s.marker_x(FirstLineIndent, &v), screen(100.));
    let drag = |m, x, alt| {
        let grab = s.marker_x(m, &v) + 2.;
        s.drag(m, grab, &v, false)
            .preview(&v, screen(x) + 2., alt, false)
    };
    assert_eq!(
        drag(FirstLineIndent, 19., false),
        (screen(24.), RulerCommit::Indent(indent(-36)))
    );
    assert_eq!(
        drag(FirstLineIndent, 20., true).1,
        RulerCommit::Indent(indent(-40))
    );
    assert_eq!(
        drag(HangingIndent, 120., true).1,
        RulerCommit::Indent(ParagraphIndent {
            left_twips: Some(1800),
            ..indent(-20)
        })
    );
    assert_eq!(
        drag(LeftIndentBox, 120., true).1,
        RulerCommit::Indent(ParagraphIndent {
            left_twips: Some(1800),
            ..indent(40)
        })
    );
    assert_eq!(
        drag(RightIndent, 480., true).1,
        RulerCommit::Indent(ParagraphIndent {
            right_twips: Some(1800),
            ..indent(40)
        })
    );
    assert_eq!(
        drag(LeftMargin, 8., true).1,
        RulerCommit::Margins {
            left_twips: 1620,
            right_twips: 1500
        }
    );
    let tab = s.drag(RulerMarker::TabStop(0), screen(160.), &v, true);
    let RulerCommit::Tabs(tabs) = tab.preview(&v, screen(180.), false, true).1 else {
        panic!()
    };
    assert_eq!(tabs[0].align, TabAlign::Clear);
    let RulerCommit::Tabs(tabs) = tab.preview(&v, screen(180.), false, false).1 else {
        panic!()
    };
    assert_eq!((tabs[1].pos_twips, tabs[1].leader), (2700, TabLeader::Dot));
    let rect = ratatui::layout::Rect::new(4, 2, 100, 1);
    let mut buffer = ratatui::buffer::Buffer::empty(rect);
    let hits = s.paint(&mut buffer, rect, &v, 8.);
    assert_eq!(hits.hit(4, 2).unwrap().0, ChromeHit::RulerUnitToggle);
    assert_eq!(hits.hit(6, 2).unwrap().0, ChromeHit::RulerTabAlign);
    assert_eq!(
        hits.hit(4 + (screen(100.) / 8.) as u16, 2),
        Some((ChromeHit::RulerTrack, Some(FirstLineIndent)))
    );
    assert!(hits.hit(6, 3).is_none());
    s.unit = RulerUnit::Cm;
    s.is_paginated = false;
    let RulerCommit::Tabs(tabs) = s.add_tab(&v, screen(38.), false) else {
        panic!()
    };
    assert_eq!((tabs[0].pos_twips, tabs[0].align), (567, TabAlign::Right));
    assert_eq!(
        s.drag(LeftMargin, screen(0.), &v, false)
            .preview(&v, 0., false, false)
            .1,
        RulerCommit::OpenPageSetup
    );
}

#[test]
fn eight_handles_and_intrinsic_resize_preview() {
    use ResizeHandle::*;
    let unsized_image = ImageItem::from_cached_payload(BlockId(1), 0, None, (0, 0), None);
    let natural = ImageResizeAnchor::new(&unsized_image, (0, 0, 80, 24));
    assert_eq!(natural.orig_emu, (160 * 9525, 48 * 9525));
    let mut a = ImageResizeAnchor {
        orig_emu: (952500, 476250),
        orig_display_logical_px: (100., 50.),
        orig_rect_doc_px: (100, 100, 100, 50),
    };
    for (h, pt) in [
        (TopLeft, [0., 0.]),
        (Top, [50., 0.]),
        (TopRight, [100., 0.]),
        (Right, [100., 25.]),
        (BottomRight, [100., 50.]),
        (Bottom, [50., 50.]),
        (BottomLeft, [0., 50.]),
        (Left, [0., 25.]),
    ] {
        assert_eq!(
            image_handle_hit((0., 0., 100., 50.), pt, (8., 16.)),
            Some(h)
        );
    }
    assert_eq!(
        image_handle_hit((0., 0., 10., 10.), [9., 7.], (8., 16.)),
        Some(BottomRight)
    );
    assert_eq!(
        compute_resized_emu(&a, Right, [25., 20.], 1.25, Right.lock_aspect(false)),
        (952500 + 190500, 476250)
    );
    let emu = compute_resized_emu(&a, TopLeft, [-25., 0.], 1.25, TopLeft.lock_aspect(false));
    assert_eq!(a.preview_rect(TopLeft, emu), (80, 90, 120, 60));
    assert_eq!(
        compute_resized_emu(&a, Bottom, [1., -200.], 1.25, false).1,
        9525
    );
    a.orig_emu = (1905000, 952500);
    let larger = compute_resized_emu(&a, Right, [25., 0.], 1.25, Right.lock_aspect(true));
    assert_eq!(larger, (1905000 + 381000, 1143000));
    let mut rgba = vec![255; 800 * 600 * 4];
    let mut overlay = DirectOverlay {
        rgba: &mut rgba,
        view: view(),
        fonts: &mut FontSystem::new(),
        swash: &mut SwashCache::new(),
    };
    overlay.image(a.orig_rect_doc_px, None);
    let selected = overlay.rgba.to_vec();
    assert!(selected.contains(&0x25));
    overlay.image(a.preview_rect(Right, larger), Some(larger));
    assert!(overlay.rgba != selected);
}

#[test]
fn merged_grid_boundaries_never_use_physical_cell_indices() {
    use TableAffordance::*;
    let doc = make(&[
        DocEdit::InsertTable {
            after_path: Some(P.into()),
            rows: 3,
            cols: 4,
        },
        DocEdit::TableMergeCells {
            table_path: "/body/tbl[1]".into(),
            start_row: 1,
            start_col: 1,
            end_row: 2,
            end_col: 2,
        },
    ]);
    let mut c = canvas(&doc);
    let t = c.table(1).unwrap();
    assert_eq!(t.master(1, 0), (0, 0));
    assert!(!c.reading_order_focuses().contains(&Focus::Cell {
        block: 1,
        row: 1,
        col: 0,
        para: 0
    }));
    let cells = t.selection_masters((1, 0), (1, 1));
    assert!(cells.contains(&(0, 0)) && cells.contains(&(0, 1)) && !cells.contains(&(1, 0)));
    let grid = t.geometry(1);
    assert_eq!(grid.edges.len(), 5);
    for b in 0..=4 {
        let expected = AddCol {
            block_idx: 1,
            boundary: b,
            insert_before_col: (b < 4).then_some(b + 1),
        };
        assert_eq!(grid.add_col(b), Some(expected));
        assert_eq!(grid.hit(grid.edges[b], t.y_top - 15, 5), Some(expected));
    }
    assert_eq!(
        grid.hit(-15, t.y_top, 5),
        Some(AddRow {
            block_idx: 1,
            after_row: None
        })
    );
    assert!(matches!(
        grid.delete_col(3),
        Some(DocEdit::TableDeleteCol { col: 4, .. })
    ));
    assert_eq!(
        resized_columns(&[1000, 2000, 3000], 1, 10.),
        [1000, 2150, 2850]
    );
    assert_eq!(
        resized_columns(&[1000, 2000, 3000], 2, 10.),
        [1000, 2000, 3150]
    );
    assert_eq!(
        resized_row(30., 10.),
        bitefoundry_docx::RowHeight {
            val_twips: 600,
            rule: bitefoundry_docx::RowHeightRule::AtLeast
        }
    );
    let layout = paginate(&mut c.fonts, &c.blocks, &doc, MarkupView::Simple);
    let grids = layout.table_geometries(&c.blocks);
    let g = &grids[0];
    assert_eq!(g.table_path.as_deref(), Some("/body/tbl[1]"));
    let mut rgba = vec![255; 800 * 600 * 4];
    let mut overlay = DirectOverlay {
        rgba: &mut rgba,
        view: view(),
        fonts: &mut c.fonts,
        swash: &mut SwashCache::new(),
    };
    overlay.table(g, g.add_col(1), true);
    overlay.table(
        g,
        Some(AddRow {
            block_idx: 1,
            after_row: Some(1),
        }),
        false,
    );
    assert!(rgba.contains(&0x25));
}

#[test]
fn empty_and_populated_story_bands_are_separate_from_body_and_print() {
    let doc = make(&[DocEdit::SetHeaderFooter {
        section_index: None,
        kind: HeaderFooterKind::Header,
        slot: HeaderFooterSlot::Default,
        action: HeaderFooterAction::Set {
            text_runs: vec![StyledRunInput {
                text: "Header".into(),
                ..Default::default()
            }],
            align: None,
            page_numbers: None,
        },
    }]);
    let mut c = canvas(&doc);
    c.insert(Focus::Paragraph(0), 0, "Dark text", &Default::default());
    let layout = paginate(&mut c.fonts, &c.blocks, &doc, MarkupView::Simple);
    let page = &layout.pages[0];
    let band = layout.header_footer_band_at(130, 10).unwrap();
    assert!(band.has_content);
    assert_eq!(band.kind, HeaderFooterKind::Header);
    let footer = layout
        .header_footer_band_at(130, page.height_px - 10)
        .unwrap();
    assert_eq!(footer.kind, HeaderFooterKind::Footer);
    assert!(!footer.has_content);
    assert!(layout.hit_test_body(130, 10, &c.blocks).is_none());
    assert!(layout.hit_test_header_footer(130, 10).is_none());
    assert!(layout
        .header_footer_band_at(130, page.height_px + 1)
        .is_none());
    let vt = ViewportTransform::new((120, 80), (8, 16), false, 0);
    let pv = PageView::new(&vt, &layout, 100, 0);
    let mut swash = SwashCache::new();
    let print = paint_page_rgba(&layout, 0, &mut c, &mut swash, None).2;
    let mut paint = |editing_story| {
        let mut rgba = vec![];
        paint_paginated_canvas(
            &layout,
            &mut c,
            &mut swash,
            &pv,
            (Focus::Paragraph(0), false),
            (
                CanvasLook {
                    editing_story,
                    ..Default::default()
                },
                PageMarks::default(),
            ),
            &mut rgba,
        );
        rgba
    };
    let before = paint(None);
    let during = paint(Some((band.section_index, band.kind, band.slot)));
    let (x, y) = pv.to_canvas(0, 0);
    let k = ((y as u32 * vt.px_w + x as u32) * 4) as usize;
    assert_eq!(during[k..k + 4], [0x25, 0x63, 0xeb, 255]);
    let start = (y + page.content_rect_px.1) as usize * vt.px_w as usize * 4;
    assert!(before[start..]
        .iter()
        .zip(&during[start..])
        .any(|(&a, &b)| a < 120 && b > 140));
    assert!(print == paint_page_rgba(&layout, 0, &mut c, &mut swash, None).2);
}

#[test]
fn split_paragraph_resumes_at_l_and_export_keeps_physical_pages() {
    let doc = make(&[sheet()]);
    let mut c = canvas(&doc);
    let text = "한글 aW ".repeat(1200);
    c.insert(Focus::Paragraph(0), 0, &text, &Default::default());
    c.format_para(0, |p| p.indent = Some(indent(-40)));
    let layout = paginate(&mut c.fonts, &c.blocks, &doc, MarkupView::NoMarkup);
    assert!(layout.pages.len() >= 3);
    let page = &layout.pages[1];
    let docx_cli::canvas::paginate::PageSliceKind::Paragraph { line_start, .. } =
        page.slices[0].kind
    else {
        panic!()
    };
    let line = layout.paras[&0].lines[line_start];
    let caret = layout
        .caret_in_pages(Focus::Paragraph(0), line.byte_start, &c.blocks)
        .unwrap();
    assert_eq!((caret.page_index, caret.sheet_x_px), (1, 156));
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("pages.pdf");
    let mut export = |pages| {
        export_canvas_draft_to_pdf_with_options(
            &mut c.fonts,
            &c.blocks,
            &doc,
            None,
            &path,
            MarkupView::NoMarkup,
            Some(pages),
        )
    };
    assert_eq!(export("3,2-3").unwrap().pages, 2);
    let before = std::fs::read(&path).unwrap();
    assert!(export("0").is_err());
    assert!(before == std::fs::read(&path).unwrap());
}

#[test]
fn range_is_applied_after_markup_projection() {
    let edit = |text: String| DocEdit::SetParagraph {
        path: P.into(),
        runs: vec![StyledRunInput {
            text,
            ..Default::default()
        }],
        align: None,
        spacing: None,
        indent: None,
        page_break_before: None,
        preserve_base_style: false,
        edit_hyperlinks: true,
    };
    let old = make(&[sheet(), edit("long draft ".repeat(800))]);
    let (bytes, _) = old
        .apply_edits_bytes(
            &[edit("short".into())],
            &bitefoundry_docx::EditOptions {
                track_all_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let doc = DocxDocument::from_bytes(bytes, Default::default()).unwrap();
    let mut c = canvas(&doc);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("original.pdf");
    let mut export = |markup| {
        export_canvas_draft_to_pdf_with_options(
            &mut c.fonts,
            &c.blocks,
            &doc,
            None,
            &path,
            markup,
            Some("2"),
        )
    };
    assert!(export(MarkupView::NoMarkup).is_err());
    assert_eq!(export(MarkupView::Original).unwrap().pages, 1);
    assert_eq!(export(MarkupView::All).unwrap().pages, 1);
}

#[test]
fn repeated_header_and_split_row_use_document_rows() {
    let path = "/body/tbl[1]";
    let doc = make(&[
        DocEdit::InsertTable {
            after_path: Some(P.into()),
            rows: 3,
            cols: 2,
        },
        DocEdit::SetTableRowProps {
            table_path: path.into(),
            row: 1,
            cant_split: None,
            tbl_header: Some(true),
            height: None,
        },
    ]);
    let mut c = canvas(&doc);
    let focus = Focus::Cell {
        block: 1,
        row: 1,
        col: 0,
        para: 0,
    };
    c.insert(focus, 0, &"cell text\n".repeat(115), &Default::default());
    c.para_at_mut(focus).unwrap().indent = Some(indent(40));
    c.layout();
    let layout = paginate(&mut c.fonts, &c.blocks, &doc, MarkupView::Simple);
    let grids = layout.table_geometries(&c.blocks);
    assert!(grids.len() > 1);
    for grid in &grids[..2] {
        assert_eq!((grid.rows[0].0, grid.rows[1].0), (0, 1));
        assert_eq!(
            grid.hit(grid.edges[0] - 2, grid.rows[1].1 + 4, 4),
            Some(TableAffordance::SelectRow {
                block_idx: 1,
                orig_row: 1
            })
        );
    }
    let cell = &layout.tables[&1].cells[1][0][0];
    assert_eq!(line_offset(&cell.buffer, 0), 40);
    let p = c.para_at(focus).unwrap();
    assert_eq!(p.first_line_offset(), 40);
    assert_eq!(p.caret(), p.text().len());
}

#[test]
fn narrow_text_and_justification_match_a_first_width_probe() {
    use docx_cli::canvas::layout::glyph_at;
    let doc = make(&[sheet()]);
    let mut c = canvas(&doc);
    let focus = Focus::Paragraph(0);
    c.insert(focus, 0, &"A abc de ".repeat(30), &Default::default());
    c.set_align(focus, bitefoundry_docx::ParagraphAlign::Justify);
    c.set_width(460.);
    let first = |c: &CanvasDoc| {
        c.para(0).unwrap().editor.with_buffer(|b| {
            b.layout_runs()
                .next()
                .unwrap()
                .glyphs
                .iter()
                .map(|g| (g.start, g.x, g.w))
                .collect::<Vec<_>>()
        })
    };
    let probe = first(&c);
    c.set_width(600.);
    c.format_para(0, |p| p.indent = Some(indent(40)));
    for (a, b) in probe.iter().zip(first(&c)) {
        assert_eq!(a.0, b.0);
        assert!(
            (a.1 - b.1).abs() < 0.02 && (a.2 - b.2).abs() < 0.02,
            "{a:?} {b:?}"
        );
    }
    c.para(0).unwrap().editor.with_buffer(|b| {
        assert_eq!(glyph_at(b, 0, 4), None);
        assert_eq!(glyph_at(b, 41, 4), Some(0));
        let next = b.layout_runs().nth(1).unwrap();
        assert_eq!(
            glyph_at(b, 1, next.line_top as i32 + 4),
            Some(b.lines[0].text().len())
        );
    });
    c.set_width(70.);
    let p = c.para(0).unwrap();
    assert_eq!((p.x_left, p.text_width()), (46, 24));
}
