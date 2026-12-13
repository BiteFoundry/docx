//! Fractional 96 dpi visual runs and the editor's shared integer endpoints.
use bitefoundry_docx::{DocxDocument, ParagraphSpacing, StyledRunInput, VertAlign};
use cosmic_text::{
    skrifa::{raw::TableProvider, FontRef},
    Edit, FontSystem,
};
use docx_cli::canvas::layout::CanvasDoc;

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
