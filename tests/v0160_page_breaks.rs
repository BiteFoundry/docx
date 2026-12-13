//! Flow boundaries use raw twips and the installed face, projected once at 96 dpi.
use bitefoundry_docx::{DocxDocument, OpcConfig};
use cosmic_text::{
    skrifa::{raw::TableProvider, FontRef},
    FontSystem,
};
use docx_cli::canvas::{
    image::ImageItem,
    layout::{BlockId, CanvasDoc, MarkupView},
    paginate::{paginate, PageLayout, PageSliceKind},
};

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
/// A4 with one inch margins.
const PAGE: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
const TWO: &str = r#"<w:cols w:num="2" w:space="720"/>"#;
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// A ZIP archive of uncompressed entries.
fn zip(parts: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for (name, data) in parts {
        let offset = out.len() as u32;
        // version, flags, method (stored), time, date, crc, sizes, name length, extra length
        let mut entry = Vec::new();
        for field in [20u16, 0, 0, 0, 0x21] {
            entry.extend(field.to_le_bytes());
        }
        entry.extend(crc32(data).to_le_bytes());
        entry.extend((data.len() as u32).to_le_bytes());
        entry.extend((data.len() as u32).to_le_bytes());
        entry.extend((name.len() as u16).to_le_bytes());
        entry.extend(0u16.to_le_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&entry);
        out.extend(name.as_bytes());
        out.extend(data);
        dir.extend(b"PK\x01\x02");
        dir.extend(20u16.to_le_bytes());
        dir.extend(&entry);
        dir.extend([0u8; 10]);
        dir.extend(offset.to_le_bytes());
        dir.extend(name.as_bytes());
    }
    let (start, count) = (out.len() as u32, parts.len() as u16);
    out.extend(&dir);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend((dir.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

fn document(body: &str, section: &str, compat: &str) -> DocxDocument {
    let w = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
    let rels = |kind: &str, target: &str| {
        format!(
            r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="r" Type="{REL}/{kind}" Target="{target}"/></Relationships>"#
        )
    };
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/><Override PartName="/word/settings.xml" ContentType="{WML}.settings+xml"/></Types>"#
    );
    let main = format!("{HEAD}<w:document {w}><w:body>{body}<w:sectPr>{PAGE}{section}</w:sectPr></w:body></w:document>");
    let settings = format!("<w:settings {w}><w:compat>{compat}</w:compat></w:settings>");
    let bytes = zip(&[
        ("[Content_Types].xml", types.into_bytes()),
        (
            "_rels/.rels",
            rels("officeDocument", "word/document.xml").into_bytes(),
        ),
        (
            "word/_rels/document.xml.rels",
            rels("settings", "settings.xml").into_bytes(),
        ),
        ("word/document.xml", main.into_bytes()),
        ("word/settings.xml", settings.into_bytes()),
    ]);
    DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap()
}

fn layout(body: &str, section: &str, compat: &str) -> (CanvasDoc, PageLayout) {
    let source = document(body, section, compat);
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &source, 600.);
    let pages = paginate(&mut doc.fonts, &doc.blocks, &source, MarkupView::NoMarkup);
    (doc, pages)
}

fn p(props: &str, text: &str) -> String {
    format!("<w:p><w:pPr>{props}</w:pPr><w:r>{text}</w:r></w:p>")
}

#[test]
fn fractional_line_boxes_determine_the_last_line_on_a4() {
    let body = (16838. - 2880.) / 15.;
    let calibri = 2500. / 2048. * 22. * 2. / 3.;
    assert!(51. * calibri <= body && body < 52. * calibri && 52. * calibri < 931.);
    for (family, size) in [("Calibri", 22), ("Malgun Gothic", 20)] {
        let text = format!(
            r#"<w:rPr><w:rFonts w:ascii="{family}" w:hAnsi="{family}"/><w:sz w:val="{size}"/></w:rPr><w:t>Ag</w:t>"#
        );
        let (doc, pages) = layout(&p("", &text).repeat(100), "", "");
        let glyph = &pages.paras[&0].buffer.layout_runs().next().unwrap().glyphs[0];
        let db = doc.fonts.db();
        let names = &db.face(glyph.font_id).unwrap().families;
        let korean = names.iter().any(|(name, _)| {
            matches!(
                name.as_str(),
                "Malgun Gothic" | "맑은 고딕" | "Batang" | "바탕" | "Gulim" | "굴림"
            )
        });
        let h = db
            .with_face_data(glyph.font_id, |data, index| {
                let face = FontRef::from_index(data, index).unwrap();
                let scale =
                    (size as f32 * 2. / 3.) / f32::from(face.head().unwrap().units_per_em());
                let hhea = face.hhea().unwrap();
                let advance = f32::from(hhea.ascender().to_i16())
                    - f32::from(hhea.descender().to_i16())
                    + f32::from(hhea.line_gap().to_i16());
                let Ok(os) = face.os2() else {
                    return f64::from(advance * scale);
                };
                let win = f32::from(os.us_win_ascent()) + f32::from(os.us_win_descent());
                let is_korean_face = db.face(glyph.font_id).is_some_and(|info| {
                    info.families.iter().any(|(name, _)| {
                        matches!(
                            name.as_str(),
                            "Malgun Gothic" | "Batang" | "Gulim" | "맑은 고딕" | "바탕" | "굴림"
                        )
                    })
                });
                let line = if korean
                    && is_korean_face
                    && os.ul_code_page_range_1().unwrap_or(0) & (1 << 19) != 0
                {
                    1.3 * (win * scale)
                } else {
                    (win * scale).max(advance * scale)
                };
                f64::from(line)
            })
            .unwrap();
        let capacity = (body / h).floor() as usize;
        let counts: Vec<_> = pages.pages.iter().map(|p| p.slices.len()).collect();
        let expected: Vec<_> = (0..100)
            .step_by(capacity)
            .map(|i| capacity.min(100 - i))
            .collect();
        assert_eq!(counts, expected, "{family} at {h}px");
        if (h - calibri).abs() < 1e-5 {
            assert_eq!(counts, [51, 49]);
            assert!(matches!(
                pages.pages[1].slices[0].kind,
                PageSliceKind::Paragraph { block_idx: 51, .. }
            ));
        }
        if (h - 23.0546875).abs() < 1e-5 {
            assert_eq!(counts, [40, 40, 20]);
        }
        for sheet in &pages.pages {
            assert_eq!(sheet.content_rect_px.3, 931);
            let y = |i: usize| 96 + (i as f64 * h).round() as i32;
            for (i, s) in sheet.slices.iter().enumerate() {
                assert_eq!((s.y_px, s.h_px), (y(i), y(i + 1) - y(i)));
            }
        }
    }
}

const BR: &str = r#"<w:br w:type="page"/>"#;
const A: &str = "<w:t>A</w:t>";
const B: &str = "<w:t>B</w:t>";

#[test]
fn page_anchors_leave_no_blank_lines_or_final_phantom_sheet() {
    for (body, expected) in [
        (p("", &format!("{A}{BR}{B}")), vec!["A", "B"]),
        (p("", &format!("{A}{BR}")), vec!["A"]),
        (p("", &format!("{A}{BR}")) + &p("", B), vec!["A", "B"]),
        (p("", &format!("{BR}<w:t>ABC</w:t>")), vec!["", "ABC"]),
        (p("", &format!("{A}{BR}{BR}{B}")), vec!["A", "", "B"]),
        (p("", &format!("{A}{BR}{BR}")), vec!["A", ""]),
        (p("", BR) + &p("", B), vec!["", "B"]),
    ] {
        let (_, pages) = layout(&body, "", "");
        assert_eq!(pages.pages.len(), expected.len(), "{body}");
        for (page, want) in pages.pages.iter().zip(expected) {
            assert_eq!(page.slices.len(), usize::from(!want.is_empty()), "{body}");
            for slice in &page.slices {
                assert_eq!(slice.y_px, 96);
                let PageSliceKind::Paragraph {
                    block_idx,
                    line_start,
                    line_end,
                    ..
                } = slice.kind
                else {
                    panic!()
                };
                let para = &pages.paras[&block_idx];
                assert_eq!(line_end, line_start + 1);
                let line = para.lines[line_start];
                assert_eq!(para.text[line.byte_start..line.byte_end].trim_end(), want);
                assert!(line.height_px > 0);
                for l in &para.lines {
                    if para.text[l.byte_start..l.byte_end].trim_end().is_empty() {
                        assert_eq!(l.height_px, 0, "{body}");
                    }
                }
            }
        }
    }
}

#[test]
fn split_mark_and_real_blank_lines_take_space() {
    let body = p("", &format!("{A}{BR}"));
    let (_, pages) = layout(&body, "", "<w:splitPgBreakAndParaMark/>");
    assert_eq!(pages.pages.len(), 2);
    assert!(pages.pages[1].slices[0].h_px > 0);
    let (_, pages) = layout(&(p("", &format!("{A}{BR}<w:br/>{B}")) + "<w:p/>"), "", "");
    let lines = &pages.paras[&0].lines;
    assert_eq!(lines.len(), 3);
    assert!(lines[1].height_px > 0);
    assert!(pages.pages[1].slices[1].h_px > 0);
}

#[test]
fn empty_section_marks_advance_to_next_column_then_next_sheet() {
    let next = format!(r#"<w:type w:val="nextColumn"/>{TWO}"#);
    let end = |cols: &str| format!("<w:p><w:pPr><w:sectPr>{PAGE}{cols}</w:sectPr></w:pPr></w:p>");
    let body = p("", A) + &end(TWO) + &p("", B) + &end(&next) + &p("", A);
    let (_, pages) = layout(&body, &next, "");
    assert_eq!(pages.pages.len(), 2);
    let first = &pages.pages[0];
    assert_eq!(first.slices.len(), 2);
    assert_eq!(first.sections.len(), 2);
    assert_eq!(first.slices[0].x_px, 96);
    assert_eq!(first.slices[1].x_px, 96 + (602 + 48) / 2);
    assert_eq!(first.slices[1].y_px, 96);
    let last = &pages.pages[1].slices;
    assert_eq!(last.len(), 1);
    assert_eq!((last[0].x_px, last[0].y_px), (96, 96));
}

#[test]
fn adjacent_spacing_collapses_and_context_requires_matching_styles() {
    let exact = r#"<w:spacing w:before="160" w:after="200" w:line="300" w:lineRule="exact"/>"#;
    let style = r#"<w:pStyle w:val="Body"/>"#;
    let ctx = "<w:contextualSpacing/>";
    for (a, b, second, gap) in [
        ("", "", style, 200),
        (ctx, "", style, 0),
        ("", ctx, style, 40),
        (ctx, ctx, style, 0),
        (ctx, ctx, r#"<w:pStyle w:val="Other"/>"#, 200),
    ] {
        let body = p(&format!("{style}{a}{exact}"), A) + &p(&format!("{second}{b}{exact}"), B);
        let (_, layout) = layout(&body, "", "");
        let slices = &layout.pages[0].slices;
        assert_eq!(slices[0].y_px, 107);
        assert_eq!(
            slices[1].y_px,
            116 + (f64::from(160 + gap) / 15.).round() as i32
        );
    }
}

#[test]
fn line_units_override_twips_and_follow_the_active_grid() {
    let one = r#"<w:spacing w:before="750" w:beforeLines="100" w:afterLines="50"/>"#;
    let two = r#"<w:spacing w:before="900" w:beforeLines="25"/>"#;
    for (grid, unit) in [
        ("", 16),
        (r#"<w:docGrid w:linePitch="600"/>"#, 16),
        (r#"<w:docGrid w:type="lines" w:linePitch="600"/>"#, 40),
        (
            r#"<w:docGrid w:type="linesAndChars" w:linePitch="600"/>"#,
            40,
        ),
    ] {
        let (_, pages) = layout(&(p(one, A) + &p(two, B)), grid, "");
        let s = &pages.pages[0].slices;
        assert_eq!(s[0].y_px, 96 + unit);
        assert_eq!(s[1].y_px, s[0].y_px + s[0].h_px + unit / 2);
        if unit == 40 {
            assert_eq!(s[0].h_px, 40);
        }
    }
}

#[test]
fn new_sheet_suppresses_the_boundary_including_page_break_before() {
    let before = r#"<w:spacing w:before="600"/>"#;
    for (props, forced) in [
        (r#"<w:spacing w:line="13500" w:lineRule="exact"/>"#, ""),
        ("", "<w:pageBreakBefore/>"),
    ] {
        let (_, pages) = layout(&(p(props, A) + &p(&format!("{forced}{before}"), B)), "", "");
        assert_eq!(pages.pages[1].slices[0].y_px, 96);
    }
}

#[test]
fn image_only_paragraph_starts_at_zero_and_consumes_just_the_picture() {
    let source = DocxDocument::create_blank().unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &source, 600.);
    doc.format_para(0, |p| {
        p.images.push(ImageItem::from_part(
            BlockId(10),
            1,
            None,
            (914400, 457200),
            None,
            None,
        ))
    });
    let pages = paginate(&mut doc.fonts, &doc.blocks, &source, MarkupView::NoMarkup);
    let para = &pages.paras[&0];
    assert_eq!(para.text_h_px, 0);
    assert_eq!(para.image_rects, [(0, 0, 96, 48)]);
    let slice = &pages.pages[0].slices[0];
    assert_eq!((slice.y_px, slice.h_px), (96, 48));
    assert!(matches!(
        slice.kind,
        PageSliceKind::Paragraph {
            src_y_px: 0,
            image_start: 0,
            image_end: 1,
            ..
        }
    ));
}

#[test]
fn hard_break_ends_the_group_that_must_fit_at_page_bottom() {
    let filler = p(r#"<w:spacing w:line="13500" w:lineRule="exact"/>"#, A);
    let broken = p(
        r#"<w:keepLines/><w:spacing w:line="300" w:lineRule="exact"/>"#,
        &format!("{A}{BR}{B}"),
    );
    let (_, pages) = layout(&(filler + &broken), "", "");
    assert_eq!(pages.pages.len(), 2);
    assert_eq!(pages.pages[0].slices[1].y_px, 996);
    assert_eq!(pages.pages[1].slices[0].y_px, 96);
}

#[test]
fn fast_edit_requires_the_same_line_break_positions() {
    let (mut doc, mut pages) = layout(&p("", &format!("{A}<w:br/>{B}")), "", "");
    for (replacement, expected) in [("C\nD", true), ("CD\nE", false)] {
        doc.format_para(0, |p| {
            p.runs.truncate(1);
            p.runs[0].text = replacement.into();
        });
        let docx_cli::canvas::layout::CanvasBlock::Paragraph(p) = &doc.blocks[0] else {
            panic!()
        };
        assert_eq!(
            pages.try_update_para(&mut doc.fonts, 0, p, MarkupView::NoMarkup),
            expected
        );
        assert_eq!(pages.paras[&0].text, "C\nD");
    }
}
