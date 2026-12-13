//! Rendering across the editable and printed representations of the same draft.
use bitefoundry_docx::{
    BorderSpec, CellMargins, DocEdit, DocxDocument, EditOptions, LineNumberRestart, LineNumbering,
    OpcConfig, PageBorderDisplay, PageBorderOffset, PageBorderZOrder, PageBorders,
    PageVerticalAlign, ParagraphAlign,
    PropChange::{Keep, Set},
    RowHeight, RowHeightRule, SectionBreakType, StyledRunInput, TableLook, TableWidth,
};
use cosmic_text::{Edit, FontSystem, SwashCache};
use docx_cli::{
    canvas::{
        image::decode,
        layout::{CanvasDoc, Focus, MarkupView, META_TAB},
        paginate::{paginate, PageLayout},
        render::{paint_canvas, paint_page_rgba, ViewportTransform},
    },
    pdf::export_docx_to_pdf_with_markup,
    render_png::render_pages,
};

const P: &str = "/body/p[1]";
const T: &str = "/body/tbl[1]";
const CELL: &str = "/body/tbl[1]/tr[1]/tc[1]";
const CP: &str = "/body/tbl[1]/tr[1]/tc[1]/p[1]";

fn apply(doc: &DocxDocument, edits: &[DocEdit], track: bool) -> DocxDocument {
    let opts = EditOptions {
        track_all_changes: track,
        ..Default::default()
    };
    let (bytes, _) = doc.apply_edits_bytes(edits, &opts).unwrap();
    DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap()
}

fn make(edits: &[DocEdit]) -> DocxDocument {
    apply(&DocxDocument::create_blank().unwrap(), edits, false)
}

fn run(text: &str) -> StyledRunInput {
    StyledRunInput {
        text: text.into(),
        ..Default::default()
    }
}
fn set(path: &str, runs: Vec<StyledRunInput>) -> DocEdit {
    DocEdit::SetParagraph {
        path: path.into(),
        runs,
        align: None,
        spacing: None,
        indent: None,
        page_break_before: None,
        preserve_base_style: false,
        edit_hyperlinks: true,
    }
}
fn after(path: &str, text: &str) -> DocEdit {
    DocEdit::InsertParagraphAfter {
        after_path: Some(path.into()),
        runs: vec![run(text)],
        heading_level: None,
        align: None,
        style_id: None,
        list: None,
    }
}
fn bookmark(path: &str, name: &str) -> DocEdit {
    DocEdit::AddBookmark {
        name: name.into(),
        start_path: path.into(),
        start_char: None,
        end_path: None,
        end_char: None,
    }
}
fn table(rows: usize, cols: usize) -> DocEdit {
    DocEdit::InsertTable {
        after_path: Some(P.into()),
        rows,
        cols,
    }
}

fn pages(doc: &DocxDocument, markup: MarkupView) -> (CanvasDoc, PageLayout) {
    let (mut canvas, _) = CanvasDoc::from_docx(FontSystem::new(), doc, 602.);
    assert!(canvas.table_format_error.is_none());
    canvas.set_markup(markup);
    let layout = paginate(&mut canvas.fonts, &canvas.blocks, doc, markup);
    (canvas, layout)
}

fn continuous(canvas: &mut CanvasDoc) -> Vec<u8> {
    let vt = ViewportTransform::new((110, 40), (10, 20), false, 0);
    let mut rgba = Vec::new();
    paint_canvas(canvas, &mut SwashCache::new(), &vt, 0, false, &mut rgba);
    rgba
}
fn print(doc: &DocxDocument, mode: MarkupView) -> (Vec<u8>, Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.pdf");
    export_docx_to_pdf_with_markup(doc, None, &path, mode).unwrap();
    let pdf = std::fs::read(path).unwrap();
    assert!(pdf.starts_with(b"%PDF-"));
    let info = render_pages(doc, dir.path(), Some("1"), mode).unwrap();
    let png = image::open(&info.pages[0].path)
        .unwrap()
        .into_rgba8()
        .into_raw();
    (png, pdf)
}
fn count(rgba: &[u8], rgb: [u8; 3]) -> usize {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[..3] == rgb)
        .count()
}

#[test]
fn original_replaces_equal_utf8_ranges_projects_selections_and_returns_to_editing() {
    let before = make(&[set(P, vec![run("A가B")])]);
    let doc = apply(&before, &[set(P, vec![run("A나B")])], true);
    let (mut canvas, layout) = pages(&doc, MarkupView::Original);
    let focus = Focus::Paragraph(0);
    assert_eq!(canvas.para(0).unwrap().text(), "A나B");
    assert_eq!(layout.paras[&0].text, "A가B");
    let page = &layout.pages[0];
    for at in [0, 1, 4, 5] {
        let caret = layout.caret_in_pages(focus, at, &canvas.blocks).unwrap();
        let hit = layout
            .hit_test_body(caret.sheet_x_px, caret.doc_y_px + 4, &canvas.blocks)
            .unwrap();
        assert_eq!(layout.hit_to_caret_offset(hit, &canvas.blocks), Some(at));
        let p = canvas.para_at_mut(focus).unwrap();
        p.set_caret(at);
        assert_eq!(caret.sheet_x_px - page.slices[0].x_px, p.caret_rect().0);
    }
    let pixels = continuous(&mut canvas);
    let rejected = apply(&doc, &[DocEdit::RejectAllRevisions], false);
    assert!(pixels == continuous(&mut pages(&rejected, MarkupView::NoMarkup).0));
    canvas.para_at_mut(focus).unwrap().select(0, 5);
    assert!(pixels != continuous(&mut canvas));
    assert!(print(&doc, MarkupView::Original).0 == print(&rejected, MarkupView::NoMarkup).0);
    canvas.insert(focus, 5, "!", &run(""));
    assert_eq!(canvas.markup, MarkupView::Simple);
    assert_eq!(canvas.para(0).unwrap().text(), "A나B!");
}

#[test]
fn row_visibility_preserves_physical_paths_and_original_exports() {
    let before = make(&[
        table(2, 1),
        set(CP, vec![run("DELETED")]),
        set("/body/tbl[1]/tr[2]/tc[1]/p[1]", vec![run("KEPT")]),
    ]);
    let doc = apply(
        &before,
        &[
            DocEdit::TableDeleteRow {
                table_path: T.into(),
                row: 1,
            },
            DocEdit::TableAddRow {
                table_path: T.into(),
                at_row: None,
                cells: vec!["INSERTED".into()],
            },
        ],
        true,
    );
    for (view, hidden) in [(MarkupView::Original, 2), (MarkupView::NoMarkup, 0)] {
        let (mut canvas, layout) = pages(&doc, view);
        let t = canvas.table(1).unwrap();
        assert_eq!(t.rows.len(), 3);
        assert!(t.rows[0].deleted && t.rows[2].inserted);
        assert_eq!(t.row_hs[hidden], 0);
        assert_eq!(layout.tables[&1].row_hs[hidden], 0);
        assert_eq!(t.row_hs.iter().filter(|&&h| h > 0).count(), 2);
        assert_eq!(count(&continuous(&mut canvas), [185, 28, 28]), 0);
        let (png, _) = print(&doc, view);
        assert_eq!(count(&png, [185, 28, 28]), 0);
        if view == MarkupView::Original {
            assert!(png == print(&before, MarkupView::NoMarkup).0);
        }
        let focus = Focus::Cell {
            block: 1,
            row: 1,
            col: 0,
            para: 0,
        };
        let c = layout.caret_in_pages(focus, 0, &canvas.blocks).unwrap();
        let hit = layout
            .hit_test_body(c.sheet_x_px, c.doc_y_px + 5, &canvas.blocks)
            .unwrap();
        assert_eq!(hit.focus, focus);
        assert_eq!(
            canvas.para_at(focus).unwrap().orig_path.as_deref(),
            Some("/body/tbl[1]/tr[2]/tc[1]/p[1]")
        );
    }
}

fn height(row: usize, rule: RowHeightRule, val_twips: u32) -> DocEdit {
    DocEdit::SetTableRowProps {
        table_path: T.into(),
        row,
        cant_split: None,
        tbl_header: None,
        height: Some(Set(RowHeight { val_twips, rule })),
    }
}
fn format_table(align: ParagraphAlign, fixed: bool) -> DocEdit {
    DocEdit::SetTableProps {
        table_path: T.into(),
        tbl_style: None,
        tbl_look: Some(TableLook::default()),
        borders: None,
        shading: Some(Set("E5AD61".into())),
        align: Some(Set(align)),
        indent_dxa: Some(Set(300)),
        cell_margins: Some(Set(CellMargins {
            left: Some(300),
            top: Some(150),
            right: Some(210),
            bottom: Some(120),
        })),
        layout_fixed: Some(fixed),
    }
}
fn style_cell() -> DocEdit {
    DocEdit::TableStyleCell {
        cell_path: CELL.into(),
        shading: Set("228833".into()),
        v_align: Keep,
        borders: None,
        margins: Some(Set(CellMargins {
            left: Some(0),
            top: Some(0),
            ..Default::default()
        })),
        text_direction: None,
        no_wrap: Some(true),
    }
}

#[test]
fn table_origin_margins_row_heights_and_undo_are_physical() {
    for (align, left) in [
        (ParagraphAlign::Left, 20),
        (ParagraphAlign::Center, 150),
        (ParagraphAlign::Right, 301),
    ] {
        let doc = make(&[
            table(3, 2),
            set(CP, vec![run("Cell")]),
            bookmark(CP, "cell"),
            DocEdit::SetTableLayout {
                table_path: T.into(),
                width: Some(TableWidth::Pct(2500)),
                col_widths_dxa: None,
            },
            format_table(align, true),
            style_cell(),
            height(1, RowHeightRule::AtLeast, 1200),
            height(2, RowHeightRule::Auto, 2400),
            height(3, RowHeightRule::Exact, 120),
        ]);
        let (mut canvas, baseline) = CanvasDoc::from_docx(FontSystem::new(), &doc, 602.);
        let t = canvas.table(1).unwrap();
        assert_eq!(t.col_xs[0], left);
        assert_eq!(t.row_hs[0], 80);
        assert!(t.row_hs[1] < 160);
        assert_eq!(t.row_hs[2], 8);
        let first = &t.rows[0].cells[0].paras[0];
        assert_eq!((first.x_left, first.y_top), (left, t.y_top));
        let other = &t.rows[0].cells[1].paras[0];
        assert_eq!(
            (other.x_left, other.y_top),
            (t.col_xs[1] + 20, t.y_top + 10)
        );
        let focus = Focus::Cell {
            block: 1,
            row: 0,
            col: 0,
            para: 0,
        };
        assert_eq!(canvas.focus_at(1, left + 4, t.y_top + 5), focus);
        let layout = paginate(&mut canvas.fonts, &canvas.blocks, &doc, MarkupView::Simple);
        let c = layout.caret_in_pages(focus, 0, &canvas.blocks).unwrap();
        assert_eq!(c.sheet_x_px, layout.pages[0].content_rect_px.0 + left);
        assert_eq!(
            layout.bookmark_targets["cell"],
            (0, c.sheet_x_px as f32 * 0.75, c.sheet_y_px as f32 * 0.75)
        );
        let hit = layout
            .hit_test_body(c.sheet_x_px + 1, c.doc_y_px + 5, &canvas.blocks)
            .unwrap();
        assert_eq!(hit.focus, focus);
        let saved = canvas.snapshot();
        canvas.table_add_row(1, 0);
        canvas.table_add_col(1, 0);
        let t = canvas.table(1).unwrap();
        assert_eq!(t.row_hs[1], 80);
        assert!(t.rows[1].cells[1].format.no_wrap);
        canvas.restore(&saved, &baseline, &doc);
        let t = canvas.table(1).unwrap();
        assert_eq!(t.row_hs[0], 80);
        assert!(t.rows[0].cells[0].format.no_wrap);
        let (png, _) = print(&doc, MarkupView::Simple);
        assert!(count(&png, [34, 136, 51]) > 100);
        assert!(count(&png, [229, 173, 97]) > 100);
    }
}

fn decorations(
    sec: Option<usize>,
    align: PageVerticalAlign,
    restart: LineNumberRestart,
) -> DocEdit {
    DocEdit::SetPageDecorations {
        section_index: sec,
        vertical_align: Set(align),
        page_background: Set("111111".into()),
        page_borders: Set(PageBorders {
            offset_from: PageBorderOffset::Page,
            display: PageBorderDisplay::FirstPage,
            z_order: PageBorderZOrder::Back,
            top: Some(BorderSpec {
                style: "single".into(),
                size_eighths_pt: Some(12),
                color: Some("EE5522".into()),
            }),
            ..Default::default()
        }),
        line_numbering: Set(LineNumbering {
            count_by: Some(1),
            start: Some(7),
            distance_twips: Some(450),
            restart: Some(restart),
        }),
    }
}

#[test]
fn section_alignment_moves_bookmarks_labels_and_carets_before_export() {
    for align in [
        PageVerticalAlign::Center,
        PageVerticalAlign::Bottom,
        PageVerticalAlign::Both,
    ] {
        let doc = make(&[
            set(
                P,
                vec![StyledRunInput {
                    hyperlink: Some("#last".into()),
                    ..run("First")
                }],
            ),
            after(P, "Second"),
            bookmark("/body/p[2]", "last"),
            decorations(None, align, LineNumberRestart::NewPage),
        ]);
        let (mut canvas, layout) = pages(&doc, MarkupView::Simple);
        let page = &layout.pages[0];
        let (x, y, _, h) = page.content_rect_px;
        let (a, b) = (&page.slices[0], &page.slices[1]);
        let slack = h - a.h_px - b.h_px;
        match align {
            PageVerticalAlign::Center => assert_eq!(a.y_px, y + slack / 2),
            PageVerticalAlign::Both => assert_eq!(a.y_px, y),
            _ => assert_eq!(a.y_px, y + slack),
        }
        if align != PageVerticalAlign::Center {
            assert_eq!(b.y_px + b.h_px, y + h);
        }
        assert_eq!(page.line_labels.len(), 2);
        assert_eq!(
            (
                page.line_labels[1].number,
                page.line_labels[1].x,
                page.line_labels[1].y
            ),
            (8, x - 30, b.y_px)
        );
        let c = layout
            .caret_in_pages(Focus::Paragraph(1), 0, &canvas.blocks)
            .unwrap();
        assert_eq!(c.sheet_y_px, b.y_px);
        assert_eq!(
            layout.bookmark_targets["last"],
            (0, x as f32 * 0.75, b.y_px as f32 * 0.75)
        );
        let hit = layout
            .hit_test_body(x, c.doc_y_px + 5, &canvas.blocks)
            .unwrap();
        assert_eq!(hit.focus, Focus::Paragraph(1));
        assert_eq!(layout.hit_to_caret_offset(hit, &canvas.blocks), Some(0));
        assert_eq!(page.borders.lines[0].0 .1, 32);
        assert!(page.borders_behind);
        let (_, _, raw) = paint_page_rgba(&layout, 0, &mut canvas, &mut SwashCache::new(), None);
        assert_eq!(&raw[..4], &[17, 17, 17, 255]);
        assert!(count(&raw, [238, 85, 34]) > 600);
        assert!(raw
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[..3].iter().all(|&c| c > 160)));
        let (png, pdf) = print(&doc, MarkupView::Simple);
        assert!(raw == png);
        let text = String::from_utf8_lossy(&pdf);
        let mut xyz = text.split_once("/XYZ ").unwrap().1.split_whitespace();
        let mut point = || xyz.next().unwrap().parse::<f32>().unwrap();
        assert_eq!(point(), c.sheet_x_px as f32 * 0.75);
        assert!((point() - (page.height_pt - c.sheet_y_px as f32 * 0.75)).abs() < 0.01);
    }
}

#[test]
fn line_restarts_track_sections_independently_of_sheet_numbers() {
    for (kind, restart, want) in [
        (SectionBreakType::Continuous, LineNumberRestart::NewPage, 8),
        (
            SectionBreakType::Continuous,
            LineNumberRestart::NewSection,
            7,
        ),
        (SectionBreakType::NextPage, LineNumberRestart::Continuous, 8),
        (SectionBreakType::NextPage, LineNumberRestart::NewPage, 7),
    ] {
        let doc = make(&[
            set(P, vec![run("One")]),
            after(P, "Two"),
            DocEdit::InsertSectionBreak {
                after_path: P.into(),
                break_type: kind,
            },
            decorations(Some(0), PageVerticalAlign::Top, restart),
            decorations(Some(1), PageVerticalAlign::Bottom, restart),
        ]);
        let (_, layout) = pages(&doc, MarkupView::Simple);
        let labels: Vec<_> = layout
            .pages
            .iter()
            .flat_map(|p| p.line_labels.iter().map(|l| l.number))
            .collect();
        assert_eq!(labels, [7, want], "{kind:?} {restart:?}");
        let last = layout.pages.last().unwrap();
        if kind == SectionBreakType::Continuous {
            assert_eq!(layout.pages.len(), 1);
            assert_eq!(last.sections.len(), 2);
            assert_eq!(last.sections[1].slices, 1..2);
        } else {
            assert_eq!(layout.pages.len(), 2);
            assert!(
                last.first_in_section
                    && last.display_page_num != 1
                    && !last.borders.lines.is_empty()
            );
        }
        let s = last.slices.last().unwrap();
        assert_eq!(
            s.y_px + s.h_px,
            last.content_rect_px.1 + last.content_rect_px.3
        );
    }
}

#[test]
fn table_nowrap_redistributes_only_the_available_width_and_exact_height_clips() {
    let mut widths = Vec::new();
    for fixed in [false, true] {
        let doc = make(&[
            table(2, 2),
            format_table(ParagraphAlign::Left, fixed),
            style_cell(),
            set(CP, vec![run(&"Wide ".repeat(12))]),
            height(1, RowHeightRule::Exact, 300),
        ]);
        let (canvas, layout) = pages(&doc, MarkupView::Simple);
        let t = canvas.table(1).unwrap();
        widths.push(t.col_ws[0]);
        assert_eq!(t.col_ws.iter().sum::<i32>(), 582);
        assert_eq!(t.row_hs[0], 20);
        assert_eq!(layout.tables[&1].row_hs[0], 20);
    }
    assert!(widths[0] > widths[1], "{widths:?}");

    let build = |second: &str| {
        make(&[
            table(2, 1),
            height(1, RowHeightRule::Exact, 300),
            set(CP, vec![run(&format!("Visible\n{second}"))]),
        ])
    };
    let (a, b) = (build("HIDDEN"), build("DIFFERENT"));
    let view = MarkupView::NoMarkup;
    let (mut canvas, layout) = pages(&a, view);
    let visible = &layout.tables[&1].cells[0][0][0];
    assert_eq!(visible.lines(0).count(), 1);
    assert_eq!(visible.buffer.layout_runs().count(), 2);
    assert!(continuous(&mut canvas) == continuous(&mut pages(&b, view).0));
    let (png, pdf) = print(&a, view);
    let (expected, reference) = print(&b, view);
    assert!(png == expected);
    assert!(
        pdf == reference,
        "a clipped second line must not enter PDF text or its font subset"
    );
}

#[test]
fn gif_first_frame_renders_in_both_painters() {
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
        for pixel in [[255, 0, 0, 255], [0, 255, 0, 255]] {
            let frame = image::RgbaImage::from_pixel(24, 17, image::Rgba(pixel));
            encoder.encode_frame(image::Frame::new(frame)).unwrap();
        }
    }
    let (pixels, ext) = decode(&bytes).unwrap();
    assert_eq!((pixels.width, pixels.height, ext), (24, 17, "gif"));
    assert_eq!(count(&pixels.rgba, [255, 0, 0]), 24 * 17);
    let image = docx_cli::pdf::krilla_image(
        Some((&bytes, ext)),
        Some((&pixels.rgba, pixels.width, pixels.height)),
    )
    .unwrap();
    let expected = krilla::image::Image::from_rgba8([255, 0, 0, 255].repeat(24 * 17), 24, 17);
    assert_eq!(image, expected);
    let doc = make(&[DocEdit::InsertImage {
        after_path: Some(P.into()),
        image_bytes: bytes,
        extension: "gif".into(),
        width_emu: Some(24 * 9525),
        height_emu: Some(17 * 9525),
        alt_name: None,
    }]);
    let mode = MarkupView::NoMarkup;
    let (mut canvas, _) = pages(&doc, mode);
    let (png, pdf) = print(&doc, mode);
    assert_eq!(count(&continuous(&mut canvas), [255, 0, 0]), 24 * 17);
    assert_eq!(count(&png, [255, 0, 0]), 24 * 17);
    let dict = String::from_utf8_lossy(&pdf);
    assert!(dict.contains("/Width 24") && dict.contains("/Height 17"));
}

#[test]
fn mixed_fonts_small_caps_spacing_tabs_and_preedit_preserve_clusters() {
    let text = "aA한글カ漢Ｂ\t한";
    let style = |spacing| StyledRunInput {
        font: Some("Arial".into()),
        east_asia_font: Some("Malgun Gothic".into()),
        letter_spacing_twips: Some(spacing),
        small_caps: true,
        ..run(text)
    };
    let mut widths = Vec::new();
    for spacing in [0, 30] {
        let doc = make(&[set(P, vec![style(spacing)])]);
        let (mut canvas, _) = pages(&doc, MarkupView::Simple);
        canvas.set_preedit(Focus::Paragraph(0), Some((text.len() - 3, text.len())));
        let layout = paginate(&mut canvas.fonts, &canvas.blocks, &doc, MarkupView::Simple);
        let p = canvas.para(0).unwrap();
        assert_eq!(p.text(), text);
        assert_eq!(p.font_at(2), Some("Malgun Gothic"));
        assert_eq!(p.caret(), text.len());
        let g = layout.paras[&0].buffer.layout_runs().next().unwrap().glyphs;
        assert!(g[0].font_size < g[1].font_size);
        assert!(g.iter().any(|g| g.metadata & META_TAB != 0));
        assert_eq!(g.last().unwrap().end, text.len());
        p.editor.with_buffer(|b| {
            let other = b.layout_runs().next().unwrap().glyphs;
            assert_eq!(other.len(), g.len());
            for (a, b) in other.iter().zip(g) {
                assert_eq!((a.x, a.w, a.font_id), (b.x, b.w, b.font_id));
            }
        });
        widths.push([g[0].w, g[1].w, g.last().unwrap().x]);
        print(&doc, MarkupView::Simple);
    }
    for i in 0..2 {
        assert!(
            (widths[1][i] - widths[0][i] - 2.).abs() < 0.05,
            "{widths:?}"
        );
    }
}

#[test]
fn eight_styles_have_distinct_strokes_in_canvas_png_and_pdf() {
    let mut continuous_pixels = Vec::new();
    let mut sheets = Vec::new();
    let mut pdfs = Vec::new();
    for style in [
        "single", "double", "dotted", "dash", "wave", "thick", "words", "none",
    ] {
        let doc = make(&[set(
            P,
            vec![StyledRunInput {
                underline_style: Some(style.into()),
                underline: true,
                ..run("ABC    XYZ")
            }],
        )]);
        let (mut canvas, layout) = pages(&doc, MarkupView::NoMarkup);
        let pixels = continuous(&mut canvas);
        let (png, pdf) = print(&doc, MarkupView::NoMarkup);
        assert!(png == paint_page_rgba(&layout, 0, &mut canvas, &mut SwashCache::new(), None).2);
        assert!(!continuous_pixels.contains(&pixels), "continuous {style}");
        assert!(!sheets.contains(&png), "sheet {style}");
        assert!(!pdfs.contains(&pdf), "PDF {style}");
        continuous_pixels.push(pixels);
        sheets.push(png);
        pdfs.push(pdf);
    }
    let plain = make(&[set(P, vec![run("ABC    XYZ")])]);
    assert!(print(&plain, MarkupView::NoMarkup).0 == sheets[7]);
}

#[test]
fn page_border_text_offset_and_layers_are_shared_across_png_and_pdf() {
    use bitefoundry_docx::FloatingWrap;
    let fixture = |wrap, order| {
        make(&[
            set(P, vec![run("MMMMMMMMMMMM")]),
            DocEdit::InsertTextbox {
                path: P.into(),
                paragraphs: vec![String::new()],
                width_emu: 160 * 9525,
                height_emu: 50 * 9525,
                x_emu: 0,
                y_emu: -10 * 9525,
                wrap,
                fill_color: Some("F0A080".into()),
                border_color: None,
            },
            DocEdit::SetPageDecorations {
                section_index: None,
                page_background: Keep,
                vertical_align: Keep,
                line_numbering: Keep,
                page_borders: Set(PageBorders {
                    offset_from: PageBorderOffset::Text,
                    z_order: order,
                    space_pt: Some(3),
                    top: Some(BorderSpec {
                        style: "single".into(),
                        size_eighths_pt: Some(12),
                        color: Some("1122DD".into()),
                    }),
                    ..Default::default()
                }),
            },
        ])
    };
    let mut results = Vec::new();
    for (wrap, order) in [
        (FloatingWrap::BehindText, PageBorderZOrder::Back),
        (FloatingWrap::None, PageBorderZOrder::Back),
        (FloatingWrap::None, PageBorderZOrder::Front),
    ] {
        let doc = fixture(wrap, order);
        let (_, layout) = pages(&doc, MarkupView::NoMarkup);
        let sheet = &layout.pages[0];
        let (x, y, _, _) = sheet.content_rect_px;
        let (border, _) = sheet.borders.lines[0];
        assert_eq!((border.0, border.1), (x - 4, y - 4));
        let (png, pdf) = print(&doc, MarkupView::NoMarkup);
        let at = ((y - 4) * sheet.width_px + x + 8) as usize * 4;
        let expected = if order == PageBorderZOrder::Front {
            [17, 34, 221]
        } else {
            [240, 160, 128]
        };
        assert_eq!(&png[at..at + 3], &expected);
        results.push((count(&png, [240, 160, 128]), pdf));
    }
    assert!(results[0].0 < results[1].0);
    assert!(results[0].1 != results[1].1 && results[1].1 != results[2].1);
}

#[test]
fn split_exact_rows_hide_overflow_on_every_page_and_exclude_it_from_pdf() {
    let build = |tail: &str| {
        make(&[
            table(1, 1),
            height(1, RowHeightRule::Exact, 18_000),
            set(CP, vec![run(&format!("{}\n{tail}", "shown\n".repeat(90)))]),
        ])
    };
    let mode = MarkupView::NoMarkup;
    let (first, other) = (build("clipped text"), build("other invisible words"));
    let (mut a, layout) = pages(&first, mode);
    let (mut b, reference) = pages(&other, mode);
    assert_eq!(layout.tables[&1].row_hs, [1200]);
    assert_eq!(layout.pages.len(), 2);
    for i in 0..2 {
        let mut swash = SwashCache::new();
        let left = paint_page_rgba(&layout, i, &mut a, &mut swash, None);
        let right = paint_page_rgba(&reference, i, &mut b, &mut SwashCache::new(), None);
        assert!(left == right);
    }
    assert!(print(&first, mode).1 == print(&other, mode).1);
}

#[test]
fn direct_style_and_table_shading_precede_the_optional_header_tint() {
    use docx_cli::canvas::layout::CanvasBlock;
    use docx_cli::canvas::render::PaperPalette;
    let doc = make(&[
        table(1, 1),
        format_table(ParagraphAlign::Left, false),
        style_cell(),
    ]);
    let (mut canvas, _) = pages(&doc, MarkupView::Simple);
    let header = PaperPalette::LIGHT.header[..3].try_into().unwrap();
    for (i, color) in [
        Some([34, 136, 51]),
        Some([99, 102, 241]),
        Some([229, 173, 97]),
        None,
        Some(header),
    ]
    .into_iter()
    .enumerate()
    {
        let CanvasBlock::Table(t) = &mut canvas.blocks[1] else {
            unreachable!()
        };
        let cell = &mut t.rows[0].cells[0];
        let format = std::sync::Arc::make_mut(&mut t.format);
        match i {
            0 => {
                cell.resolved_style = Some(bitefoundry_docx::TableCellResolvedStyle {
                    shading: Some("6366F1".into()),
                    ..Default::default()
                })
            }
            1 => cell.shading = None,
            2 => cell.resolved_style = None,
            3 => format.shading = None,
            _ => format.look = None,
        }
        let rgba = continuous(&mut canvas);
        if let Some(rgb) = color {
            assert!(count(&rgba, rgb) > 100, "{i}");
        } else {
            assert_eq!(count(&rgba, header), 0);
        }
    }
}

#[test]
fn incremental_reshaping_refreshes_number_positions_and_invalidates_a_changed_view() {
    let doc = make(&[
        set(P, vec![run("one\ntwo")]),
        decorations(
            None,
            PageVerticalAlign::Center,
            LineNumberRestart::NewSection,
        ),
    ]);
    let (mut canvas, mut layout) = pages(&doc, MarkupView::Simple);
    layout.pages[0].line_labels[1].y = 0;
    let p = match &canvas.blocks[0] {
        docx_cli::canvas::layout::CanvasBlock::Paragraph(p) => p,
        _ => unreachable!(),
    };
    assert!(layout.try_update_para(&mut canvas.fonts, 0, p, MarkupView::Simple));
    assert_eq!(
        layout.pages[0].line_labels[1].y,
        layout.pages[0].slices[0].y_px + layout.paras[&0].lines[1].y_top_px
    );
    assert!(!layout.try_update_para(&mut canvas.fonts, 0, p, MarkupView::Original));
}
