//! Regression coverage for canvas layout, projection and clipboard boundaries.
use bitefoundry_docx::{
    DocEdit, DocxDocument, EditOptions, ListKind, MathNode, OpcConfig, ParagraphAlign,
    ParagraphIndent, ParagraphSpacing, StyledRunInput, TabLeader, WatermarkSpec,
};
use cosmic_text::{Color, Edit, FontSystem, LineEnding, SwashCache};
use docx_cli::canvas::{
    clipboard::{html_to_runs, runs_to_html, RichClip, RichClipboard},
    layout::{diff_to_edits, CanvasBlock, CanvasDoc, CanvasList, Focus, LeaderSpan, MarkupView},
    math_layout::{layout_equation, paint_math_box_rgba, MathBox, MathDraw},
    paginate::paginate,
    render::{
        fit_cols, paint_canvas, paint_page_rgba, write_cells, DirectOverlay, ViewportTransform,
    },
    table::{resized_columns, TableAffordance},
    undo::{UndoSnapshot, UndoStack},
    CanvasProjection,
};

const TABLE: &str = "/body/tbl[1]";
const CELL: &str = "/body/tbl[1]/tr[1]/tc[1]/p[1]";
const AT: Focus = Focus::Cell {
    block: 1,
    row: 0,
    col: 0,
    para: 0,
};

fn run(text: &str) -> StyledRunInput {
    StyledRunInput {
        text: text.into(),
        ..Default::default()
    }
}

fn apply(source: &DocxDocument, edits: &[DocEdit], track_all_changes: bool) -> DocxDocument {
    let opts = EditOptions {
        track_all_changes,
        ..Default::default()
    };
    let bytes = source.apply_edits_bytes(edits, &opts).unwrap().0;
    DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap()
}

fn table() -> DocxDocument {
    apply(
        &DocxDocument::create_blank().unwrap(),
        &[DocEdit::InsertTable {
            after_path: Some("/body/p[1]".into()),
            rows: 2,
            cols: 2,
        }],
        false,
    )
}

#[test]
fn auto_width_resize_boundaries_and_total() {
    assert!(resized_columns(&[], 0, 1.).is_empty());
    assert_eq!(resized_columns(&[0, 0], 0, 1.), [0, 0]);
    assert_eq!(resized_columns(&[0, 1], 0, 1.), [0, 1]);
    assert_eq!(resized_columns(&[0, 100], 0, -2.), [1, 99]);
    assert_eq!(resized_columns(&[0, 100], 0, 2.), [30, 70]);
    assert_eq!(resized_columns(&[0, 100], 1, 2.), [0, 130]);
    assert_eq!(resized_columns(&[0, 100], usize::MAX, 5.), [0, 100]);
    assert_eq!(resized_columns(&[2], 0, f64::MAX), [u32::MAX]);
    assert_eq!(resized_columns(&[u32::MAX, 2], 0, 5.), [u32::MAX, 2]);
}

#[test]
fn zero_indices_do_not_edit_and_merged_rows_keep_their_grid() {
    let source = table();
    let (mut doc, base) = CanvasDoc::try_from_docx(FontSystem::new(), &source, 500.).unwrap();
    doc.apply_edits(&[
        DocEdit::TableAddCol {
            table_path: TABLE.into(),
            at_col: Some(0),
        },
        DocEdit::TableDeleteCol {
            table_path: TABLE.into(),
            col: 0,
        },
        DocEdit::TableAddRow {
            table_path: TABLE.into(),
            at_row: Some(0),
            cells: vec![],
        },
        DocEdit::TableDeleteRow {
            table_path: TABLE.into(),
            row: 0,
        },
    ]);
    assert!(diff_to_edits(&base, &doc).is_empty());
    let CanvasBlock::Table(t) = &mut doc.blocks[1] else {
        panic!()
    };
    t.has_merged_cells = true;
    t.rows[0].deleted = true;
    t.rows[1].cells.remove(0);
    t.rows[1].grid_before = 1;
    doc.set_markup(MarkupView::NoMarkup);
    doc.table_add_row(1, usize::MAX);
    doc.table_delete_col(1, 0);
    let t = doc.table(1).unwrap();
    assert_eq!(t.col_ids.len(), 2);
    assert_eq!(t.rows[2].grid_before, 1);
    assert_eq!(t.rows[2].cells.len(), 1);
    assert_eq!(t.cell_at(0, -1), Some((1, 0)));
}

#[test]
fn cell_heading_undo_redo_does_not_add_a_body_heading() {
    let source = apply(
        &table(),
        &[DocEdit::SetParagraphStyle {
            path: CELL.into(),
            style_id: "Heading1".into(),
        }],
        false,
    );
    let (mut doc, base) = CanvasDoc::try_from_docx(FontSystem::new(), &source, 500.).unwrap();
    assert_eq!(doc.para_at(AT).unwrap().heading_level, Some(1));
    let snapshot = |doc: &CanvasDoc| UndoSnapshot {
        blocks: doc.snapshot(),
        caret: (doc.para_at(AT).unwrap().id, 0),
        working_epoch: 0,
        working_doc_bytes: None,
        baseline: None,
    };
    let mut stack = UndoStack::default();
    stack.record(snapshot(&doc));
    doc.active = AT;
    assert!(doc.set_active_style_id("Heading2".into(), Some(2)));
    for level in [1, 2] {
        let state = if level == 1 {
            stack.undo(snapshot(&doc))
        } else {
            stack.redo(snapshot(&doc))
        }
        .unwrap();
        doc.restore(&state.blocks, &base, &source);
        assert_eq!(doc.para_at(AT).unwrap().heading_level, Some(level));
        assert!(!doc
            .blocks
            .iter()
            .any(|b| matches!(b,CanvasBlock::Paragraph(p) if p.heading_level.is_some())));
    }
}

#[test]
fn projected_cell_keeps_all_wrapped_deleted_lines() {
    let set = |text: &str| DocEdit::SetParagraph {
        path: CELL.into(),
        runs: vec![run(text)],
        align: None,
        spacing: None,
        indent: None,
        page_break_before: None,
        preserve_base_style: false,
        edit_hyperlinks: true,
    };
    let source = apply(&table(), &[set(&"deleted words ".repeat(35))], false);
    let source = apply(&source, &[set("new")], true);
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &source, 500.);
    for mode in [MarkupView::Original, MarkupView::All] {
        doc.set_markup(mode);
        let pages = paginate(&mut doc.fonts, &doc.blocks, &source, mode);
        let cell = &pages.tables[&1].cells[0][0][0];
        assert!(cell.buffer.layout_runs().count() > 1);
        assert_eq!(cell.lines(0).count(), cell.buffer.layout_runs().count());
    }
}

#[test]
fn hard_breaks_across_runs_soft_wraps_and_utf8_carets() {
    let source = DocxDocument::create_blank().unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &source, 125.);
    for end in ["", "\n", "\r", "\n\r"] {
        let prefix = "abc def ghi jkl mno pqr stu vwx yz \r";
        let tail = format!("\n한글😀\n\rabc{end}");
        let text = format!("{prefix}{tail}");
        doc.format_para(0, |p| {
            p.align = ParagraphAlign::Justify;
            p.indent = Some(ParagraphIndent {
                first_line_twips: Some(240),
                ..Default::default()
            });
            p.runs = vec![
                run(prefix),
                StyledRunInput {
                    bold: true,
                    ..run(&tail)
                },
            ];
        });
        let p = doc.para_mut(0).unwrap();
        p.editor.with_buffer(|b| {
            assert_eq!(b.lines[0].ending(), LineEnding::None);
            assert_eq!(b.lines[0].layout_opt().unwrap().len(), 1);
            assert!(b.lines.iter().any(|l| l.ending() == LineEnding::CrLf));
            assert!(b.lines.iter().any(|l| l.ending() == LineEnding::LfCr));
        });
        for at in 0..=text.len() {
            let mut expected = text.floor_char_boundary(at);
            if matches!(
                text.as_bytes().get(expected.saturating_sub(1)..=expected),
                Some(b"\r\n" | b"\n\r")
            ) {
                expected -= 1;
            }
            p.set_caret(at);
            assert_eq!(p.caret(), expected, "{text:?} byte {at}");
        }
        let mid = text.find('😀').unwrap() + 1;
        assert_eq!(p.runs_in(mid, mid + 3)[0].text, "😀");
        let pages = paginate(&mut doc.fonts, &doc.blocks, &source, MarkupView::Simple);
        assert_eq!(pages.paras[&0].text, text);
        assert_eq!(pages.paras[&0].lines.last().unwrap().byte_end, text.len());
    }
}

#[test]
fn zero_size_and_auto_spacing_inherit_and_negative_tracking_survives() {
    let source = DocxDocument::create_blank().unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &source, 500.);
    doc.format_para(0, |p| p.runs = vec![run("abcdefgh")]);
    let metrics = |doc: &CanvasDoc| {
        doc.para(0).unwrap().editor.with_buffer(|b| {
            let line = b.layout_runs().next().unwrap();
            (line.glyphs[0].font_size, line.line_height, line.line_w)
        })
    };
    let normal = metrics(&doc);
    doc.format_para(0, |p| {
        p.runs[0].font_size_half_pt = Some(0);
        p.runs[0].letter_spacing_twips = Some(-10);
        p.spacing = Some(ParagraphSpacing {
            line: Some(0),
            ..Default::default()
        });
    });
    let condensed = metrics(&doc);
    assert_eq!((normal.0, normal.1), (condensed.0, condensed.1));
    assert!(condensed.2 < normal.2);
    doc.format_para(0, |p| {
        p.spacing.as_mut().unwrap().line_rule = Some("exact".into())
    });
    assert_eq!(metrics(&doc).1, 1.);
    doc.para_mut(0).unwrap().list = Some(CanvasList {
        kind: ListKind::Bullet,
        level: 0,
        num_id: Some(i32::MIN),
        start_override: None,
        marker: String::new(),
    });
    assert_eq!(doc.list_group(0, 0, ListKind::Decimal), -1);
}

#[test]
fn leaders_and_math_have_finite_work_without_enlarging_scripts() {
    let mut span = LeaderSpan {
        line_idx: 0,
        x0_px: 0.,
        x1_px: f32::MAX,
        baseline_y_px: 0.,
        leader: TabLeader::Dot,
        color: None,
        font_size_px: 0.,
    };
    assert!(span.marks().is_empty());
    span.font_size_px = 0.01;
    assert_eq!(span.marks().len(), 4096);
    span.font_size_px = f32::NAN;
    assert!(span.marks().is_empty());
    let mut fonts = FontSystem::new();
    let nodes = [MathNode::Sub {
        base: vec![MathNode::Run("X".into())],
        sub: vec![MathNode::Run("n".into())],
    }];
    let small = layout_equation(&mut fonts, &nodes, 6.);
    assert!(
        matches!(small.items[1],MathDraw::Text {font_size_px,..} if font_size_px>0. && font_size_px<5.)
    );
    for size in [f32::MAX, f32::NAN, 0., -5.] {
        let eq = layout_equation(&mut fonts, &nodes, size);
        assert!(eq.height_px().is_finite());
        assert!(eq.items.iter().all(|item| matches!(item,MathDraw::Text{font_size_px,..} if *font_size_px>0. && *font_size_px<=256.)));
    }
    let radical = MathBox {
        items: vec![MathDraw::Line {
            x0: 0.,
            y0: 0.,
            x1: 12000.,
            y1: 9000.,
            thickness: 1.,
        }],
        ..Default::default()
    };
    let mut points = Vec::new();
    paint_math_box_rgba(
        &mut fonts,
        &mut SwashCache::new(),
        &radical,
        (0., 0.),
        Color::rgb(0, 0, 0),
        &mut |x, y, _, _, _| points.push((x, y)),
    );
    assert!(points.len() <= 4097);
    assert_eq!(points.last(), Some(&(12000, 9000)));
}

#[test]
fn render_limits_reject_invalid_sizes_and_ignore_stale_grid_edges() {
    let source = table();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &source, 500.);
    let mut pages = paginate(&mut doc.fonts, &doc.blocks, &source, MarkupView::Simple);
    let mut cache = SwashCache::new();
    let mark = WatermarkSpec {
        text: "W".repeat(4097),
        ..Default::default()
    };
    let normal = paint_page_rgba(&pages, 0, &mut doc, &mut cache, None);
    assert!(normal.2 == paint_page_rgba(&pages, 0, &mut doc, &mut cache, Some(&mark)).2);
    for (w, h) in [(0, 1), (-1, 20), (i32::MAX, i32::MAX), (8192, 4097)] {
        pages.pages[0].width_px = w;
        pages.pages[0].height_px = h;
        assert_eq!(
            paint_page_rgba(&pages, 0, &mut doc, &mut cache, None),
            (0, 0, Vec::new())
        );
    }
    let mut vt = ViewportTransform::new((80, 24), (10, 20), false, 0);
    vt.px_w = 8192;
    vt.px_h = 4097;
    let mut rgba = vec![1; 16];
    paint_canvas(&mut doc, &mut cache, &vt, 0, false, &mut rgba);
    assert!(rgba.is_empty());
    let grid = doc.table(1).unwrap().geometry(1);
    let mut pixels = vec![0; 100 * 100 * 4];
    let mut overlay = DirectOverlay {
        rgba: &mut pixels,
        view: CanvasProjection::new([100.; 2], [100.; 2], 1., [0.; 2]),
        fonts: &mut doc.fonts,
        swash: &mut cache,
    };
    overlay.table(
        &grid,
        Some(TableAffordance::AddCol {
            block_idx: 1,
            boundary: usize::MAX,
            insert_before_col: None,
        }),
        false,
    );
    assert!(pixels.iter().all(|&v| v == 0));
}

#[test]
fn terminal_text_is_sanitized_before_fitting() {
    let raw = "가\u{202e}\x1b[2J\tA";
    let fitted = fit_cols(raw, 10);
    assert!(!fitted.contains(['\x1b', '\u{202e}', '\t']));
    assert_eq!(unicode_width::UnicodeWidthStr::width(fitted.as_str()), 10);
    let mut out = Vec::new();
    write_cells(
        &mut out,
        (u16::MAX, u16::MAX),
        10,
        ((0, 0, 0), (255, 255, 255)),
        raw,
    )
    .unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains(&fitted));
    assert!(!out.contains("\x1b[2J"));
}

#[test]
fn clipboard_css_escaping_and_links_round_trip_as_data() {
    let font = "O'Neil\\A\";color:red;\" & <test>, serif";
    for url in ["#here", "http://a", "HTTPS://a/?x=\"&\"", "mailto:a@b"] {
        let runs = vec![vec![StyledRunInput {
            font: Some(font.into()),
            hyperlink: Some(url.into()),
            ..run("link")
        }]];
        let html = runs_to_html(&runs);
        assert!(!html.contains(";color:red;"));
        assert_eq!(html_to_runs(&html), runs, "{html}");
    }
    let mut cb = RichClipboard::new_headless();
    let runs = vec![vec![StyledRunInput {
        hyperlink: Some("javascript:alert(1)".into()),
        ..run("label")
    }]];
    assert_eq!(runs_to_html(&runs), "<p>label</p>");
    cb.copy(RichClip { paras: runs });
    assert_eq!(cb.paste(false).unwrap(), RichClip::from_plain("label"));
    for url in [
        "jav&#x61;script:alert(1)",
        "file:/tmp/x",
        "data:,bad",
        "//example.org",
    ] {
        let html = format!("<a href='{url}'>label</a>");
        assert_eq!(html_to_runs(&html), [vec![run("label")]]);
    }
    for (size, expected) in [
        ("0px", 24),
        ("NaNpt", 24),
        ("-1pt", 24),
        ("1e39pt", 24),
        ("0.1pt", 2),
        ("20000px", 3276),
    ] {
        let html =
            format!("<span style='font-size:12pt'><span style='font-size:{size}'>x</span></span>");
        assert_eq!(html_to_runs(&html)[0][0].font_size_half_pt, Some(expected));
    }
}

#[test]
fn clipboard_bounded_scan_and_depth() {
    let mut raw = "&".repeat(8 * 1024 * 1024);
    assert!(html_to_runs(&raw)[0][0].text == raw);
    raw.push('x');
    assert!(html_to_runs(&raw).is_empty());
    assert_eq!(html_to_runs("&&&&&&&&&한&amp;")[0][0].text, "&&&&&&&&&한&");
    let nested = |n| format!("{}x{}", "<b>".repeat(n), "</b>".repeat(n));
    assert!(html_to_runs(&nested(256))[0][0].bold);
    assert!(html_to_runs(&nested(257)).is_empty());
}

#[test]
fn no_wrap_rebuild_keeps_reverse_selection_and_inherits_cell_font() {
    let source = table();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &source, 500.);
    doc.insert(
        AT,
        0,
        "a한😀",
        &StyledRunInput {
            font_size_half_pt: Some(0),
            ..Default::default()
        },
    );
    doc.para_at_mut(AT).unwrap().select(8, 1);
    let CanvasBlock::Table(t) = &mut doc.blocks[1] else {
        panic!()
    };
    let cell = &mut t.rows[0].cells[0];
    cell.format.no_wrap = true;
    cell.resolved_style = Some(bitefoundry_docx::TableCellResolvedStyle {
        font_size_half_pt: Some(30),
        ..Default::default()
    });
    doc.layout();
    let p = doc.para_at(AT).unwrap();
    assert_eq!((p.caret(), p.selection()), (1, Some((1, 8))));
    p.editor
        .with_buffer(|b| assert_eq!(b.layout_runs().next().unwrap().glyphs[0].font_size, 20.));
}

#[test]
fn keep_next_in_balanced_columns_keeps_the_whole_pair() {
    use bitefoundry_docx::SectionColumns;
    let source = apply(
        &DocxDocument::create_blank().unwrap(),
        &[DocEdit::SetSectionColumns {
            section_index: None,
            columns: SectionColumns {
                num: 2,
                ..Default::default()
            },
        }],
        false,
    );
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &source, 500.);
    for i in 0..4 {
        if i > 0 {
            doc.split(i - 1, 1);
        }
        doc.insert(Focus::Paragraph(i), 0, "a", &StyledRunInput::default());
        doc.para_mut(i).unwrap().flow.keep_next = i == 1;
    }
    let pages = paginate(&mut doc.fonts, &doc.blocks, &source, MarkupView::Simple);
    let s = &pages.pages[0].slices;
    assert_eq!(s.len(), 4);
    assert_eq!(s[1].x_px, s[2].x_px);
    assert_ne!(s[0].x_px, s[3].x_px);
}

#[test]
fn very_distant_tab_stop_does_not_extend_leaders_past_the_page() {
    use bitefoundry_docx::{TabAlign, TabStop};
    let source = DocxDocument::create_blank().unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &source, 500.);
    doc.format_para(0, |p| {
        p.tabs = vec![TabStop {
            pos_twips: i32::MAX,
            align: TabAlign::Left,
            leader: TabLeader::Dot,
        }];
        p.runs = vec![StyledRunInput {
            underline: true,
            ..run("x\ty")
        }];
    });
    doc.para(0).unwrap().editor.with_buffer(|b| {
        let spans = docx_cli::canvas::layout::leader_spans(b);
        assert_eq!(spans.len(), 1);
        assert!(spans[0].x1_px <= 2112.);
    });
}
