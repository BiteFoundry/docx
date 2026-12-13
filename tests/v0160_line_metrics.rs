//! Fractional 96 dpi visual runs and the editor's shared integer endpoints.
use bitefoundry_docx::{
    DocEdit, DocxDocument, EditOptions, InlineSegment, ListSpec, OpcConfig, ParagraphIndent,
    ParagraphSpacing, StyledRunInput, VertAlign,
};
use cosmic_text::{
    skrifa::{raw::TableProvider, FontRef},
    Edit, FontSystem,
};
use docx_cli::canvas::{
    image::{ImageItem, IMAGE_GAP},
    layout::{runs_from_segments, BlockId, CanvasDoc, InstalledFonts, MarkupView},
};

fn document() -> CanvasDoc {
    CanvasDoc::from_docx(
        FontSystem::new(),
        &DocxDocument::create_blank().unwrap(),
        500.,
    )
    .0
}

fn run(name: &str, size: u16, text: &str) -> StyledRunInput {
    StyledRunInput {
        text: text.into(),
        font: Some(name.into()),
        font_size_half_pt: Some(size),
        ..Default::default()
    }
}

fn lines(doc: &CanvasDoc) -> Vec<(f32, f32, f32)> {
    let mut lines = Vec::new();
    doc.para(0).unwrap().for_each_visual_run(|r| {
        lines.push((r.line_top, r.line_height, r.line_y));
    });
    lines
}

fn close(a: f32, b: f32) {
    assert!((a - b).abs() < 0.0001, "{a} vs {b}");
}

#[test]
fn actual_face_drives_each_line_and_only_endpoints_round() {
    let mut doc = document();
    for (name, size) in [("Calibri", 22), ("Malgun Gothic", 20), ("Arial", 22)] {
        let text = vec!["Ag"; 52].join("\n");
        doc.format_para(0, |p| p.runs = vec![run(name, size, &text)]);
        let p = doc.para(0).unwrap();
        let id = p
            .editor
            .with_buffer(|b| b.layout_runs().next().unwrap().glyphs[0].font_id);
        let db = doc.fonts.db();
        let families = &db.face(id).unwrap().families;
        let korean = families.iter().any(|(name, _)| {
            matches!(
                name.as_str(),
                "Malgun Gothic" | "맑은 고딕" | "Batang" | "바탕" | "Gulim" | "굴림"
            )
        });
        let (n, b) = db
            .with_face_data(id, |bytes, index| {
                let font = FontRef::from_index(bytes, index).unwrap();
                let h = font.hhea().unwrap();
                let scale =
                    f32::from(size) * 2. / 3. / f32::from(font.head().unwrap().units_per_em());
                let asc = f32::from(h.ascender().to_i16());
                let desc = -f32::from(h.descender().to_i16());
                let advance = asc + desc + f32::from(h.line_gap().to_i16());
                let mut a = asc;
                let mut d = desc;
                if let Ok(os) = font.os2() {
                    a = f32::from(os.us_win_ascent());
                    d = f32::from(os.us_win_descent());
                    if korean && os.ul_code_page_range_1().unwrap_or(0) & (1 << 19) != 0 {
                        return (1.3 * (a + d) * scale, (a + 0.15 * (a + d)) * scale);
                    }
                }
                let height = advance.max(a + d);
                (height * scale, (height - d) * scale)
            })
            .unwrap();
        let actual = lines(&doc);
        assert_eq!(actual.len(), 52);
        for (i, &(top, height, y)) in actual.iter().enumerate() {
            close(height, n);
            close(top, i as f32 * n);
            close(y - top, b);
        }
        let (last, height, _) = actual[51];
        if (n - 17.903646).abs() < 0.00001 {
            assert!(last < 930.5333 && last + height > 930.5333);
        }
        assert_eq!(p.text_height(), (52. * n).round() as i32);
        assert_eq!(p.text(), text);
    }
}

#[test]
fn auto_has_no_multiplier_limits_and_exact_has_a_pixel_floor() {
    let mut doc = document();
    doc.format_para(0, |p| p.runs = vec![run("Calibri", 22, "Ag")]);
    let (_, n, b) = lines(&doc)[0];
    for (rule, value, height, baseline) in [
        ("auto", 120, n / 2., b),
        ("auto", 276, n * 1.15, b),
        ("auto", 960, n * 4., b),
        ("atLeast", 360, n.max(24.), b + (24. - n).max(0.)),
        ("atLeast", 1200, 80., b + 80. - n),
        ("exact", 360, 24., 19.2),
        ("exact", 1, 1., 0.8),
    ] {
        doc.format_para(0, |p| {
            p.spacing = Some(ParagraphSpacing {
                line_rule: Some(rule.into()),
                line: Some(value),
                ..Default::default()
            });
        });
        let (top, h, y) = lines(&doc)[0];
        close(top, 0.);
        close(h, height);
        close(y, baseline);
    }
}

#[test]
fn wraps_and_scripts_use_the_base_size_of_their_own_line() {
    let mut doc = document();
    let body = run("Calibri", 22, "Ag");
    doc.format_para(0, |p| p.runs = vec![body.clone()]);
    let (_, n, b) = lines(&doc)[0];
    for script in [VertAlign::Superscript, VertAlign::Subscript] {
        let mut small = body.clone();
        small.vert_align = Some(script);
        small.text = "Ag ".repeat(80);
        doc.format_para(0, |p| p.runs = vec![small, run("Calibri", 60, "\nB")]);
        let mut actual = lines(&doc);
        assert!(actual.pop().unwrap().1 > n);
        assert!(actual.len() > 1);
        for (top, height, y) in actual {
            close(height, n);
            close(y - top, b);
        }
    }
}

#[test]
fn a_mixed_line_uses_the_largest_distances_on_each_side_of_the_baseline() {
    let mut doc = document();
    let latin = run("Calibri", 26, "Ag");
    let korean = run("Malgun Gothic", 20, "한글");
    doc.format_para(0, |p| p.runs = vec![latin.clone()]);
    let (_, n1, b1) = lines(&doc)[0];
    doc.format_para(0, |p| p.runs = vec![korean.clone()]);
    let (_, n2, b2) = lines(&doc)[0];
    doc.format_para(0, |p| p.runs = vec![latin, korean]);
    let (_, height, baseline) = lines(&doc)[0];
    close(baseline, b1.max(b2));
    close(height, b1.max(b2) + (n1 - b1).max(n2 - b2));
}

#[test]
fn mixed_insert_keeps_both_written_fonts_and_styles_each_script() {
    let mut doc = document();
    let segments = vec![InlineSegment::Inserted {
        id: "1".into(),
        author: None,
        date: None,
        text: "Ag한글".into(),
        font: Some("Aptos".into()),
        east_asia_font: Some("바탕".into()),
        font_size_half_pt: Some(36),
        bold: true,
        italic: true,
    }];
    doc.format_para(0, |p| {
        p.runs = runs_from_segments(&segments);
        p.has_revisions = true;
        p.revision_segments = segments;
    });
    let fonts = InstalledFonts::of(&doc.fonts);
    let p = doc.para(0).unwrap();
    assert_eq!(p.runs.len(), 1);
    assert_eq!(p.font_at(0), Some("Aptos"));
    assert_eq!(p.font_at(2), Some("바탕"));
    assert_eq!(p.runs[0].font_size_half_pt, Some(36));
    assert!(p.runs[0].bold && p.runs[0].italic);
    p.editor.with_buffer(|b| {
        let spans = b.lines[0].attrs_list();
        for (at, name) in [(0, "Aptos"), (2, "바탕")] {
            let attrs = spans.get_span(at);
            assert_eq!(attrs.family, fonts.family(Some(name)));
            assert_eq!(attrs.weight, cosmic_text::Weight::BOLD);
            assert_eq!(attrs.style, cosmic_text::Style::Italic);
        }
        close(b.metrics().font_size, 24.);
    });
    let height = p.text_height();
    doc.set_markup(MarkupView::All);
    assert_eq!(doc.para(0).unwrap().text_height(), height);
    doc.set_markup(MarkupView::Original);
    assert_eq!(doc.para(0).unwrap().runs[0].text, "Ag한글");
}

#[test]
fn numbering_reserves_the_marker_space_once_and_respects_explicit_zero() {
    let edit = DocEdit::SetParagraphList {
        path: "/body/p[1]".into(),
        list: Some(ListSpec::default()),
    };
    let (bytes, _) = DocxDocument::create_blank()
        .unwrap()
        .apply_edits_bytes(&[edit], &EditOptions::default())
        .unwrap();
    let source = DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap();
    let (mut doc, baseline) = CanvasDoc::from_docx(FontSystem::new(), &source, 500.);
    let position = |d: &CanvasDoc| {
        let p = d.para(0).unwrap();
        (p.x_left, p.first_line_offset())
    };
    let snapshot = doc.snapshot();
    assert_eq!(position(&doc), (48, 0));
    for left in [720, 0, 450] {
        doc.format_para(0, |p| {
            p.indent = Some(ParagraphIndent {
                left_twips: Some(left),
                hanging_twips: Some(360),
                ..Default::default()
            })
        });
        assert_eq!(position(&doc), (left / 15, 0));
    }
    doc.format_para(0, |p| p.list = None);
    assert_eq!(position(&doc), (30, -24));
    doc.blocks.clear();
    doc.restore(&snapshot, &baseline, &source);
    assert_eq!(position(&doc), (48, 0));
}

#[test]
fn body_images_start_at_zero_and_keep_gaps_and_drawing_indices() {
    let mut doc = document();
    doc.format_para(0, |p| {
        for i in [1, 3] {
            p.images.push(ImageItem::from_part(
                BlockId(10 + i as u64),
                i,
                None,
                (914400, 457200),
                None,
                None,
            ));
        }
    });
    let p = doc.para(0).unwrap();
    assert_eq!(p.text_height(), 0);
    assert_eq!(p.images[0].rect, (0, 0, 96, 48));
    assert_eq!(p.images[1].rect, (0, 48 + IMAGE_GAP, 96, 48));
    assert_eq!(p.height, 96 + IMAGE_GAP);
    assert_eq!(
        (p.images[0].drawing_index, p.images[1].drawing_index),
        (1, 3)
    );
    doc.format_para(0, |p| p.runs = vec![run("Calibri", 22, "caption")]);
    let p = doc.para(0).unwrap();
    assert_eq!(p.images[0].rect.1, p.text_height() + IMAGE_GAP);
    assert_eq!(p.height, p.text_height() + 96 + 2 * IMAGE_GAP);
}
