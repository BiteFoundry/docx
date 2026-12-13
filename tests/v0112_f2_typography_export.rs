//! v0.11.2 F2.1: "at least" line spacing, the style of an empty paragraph on a page, fonts
//! resolved to an installed family for text and labels, and a PNG that prints only the fills
//! and header colours the document gives.

use std::{fs, path::Path};

use bitefoundry_docx::{DocxDocument, EditOptions, OpcConfig};
use cosmic_text::{fontdb, Edit, Family, FontSystem};
use docx_cli::canvas::layout::{
    diff_to_edits, CanvasDoc, Focus, InstalledFonts, MarkupView, ParaBlock,
};
use docx_cli::canvas::paginate::{paginate, PageLayout, PageSliceKind};
use docx_cli::ops;

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
/// A4 with one inch margins: 794 x 1123 px, of which 602 x 931 px hold the body.
const PAGE: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
const NUMBERING: &str = r#"<w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>"#;
const GRID: &str = r#"<w:style w:type="table" w:styleId="Grid"><w:name w:val="Grid"/><w:tcPr><w:shd w:val="clear" w:fill="DDEBF7"/></w:tcPr></w:style>"#;
const BORDERS: &str = r#"<w:tblBorders><w:top w:val="single" w:sz="8" w:color="000000"/><w:left w:val="single" w:sz="8" w:color="000000"/><w:bottom w:val="single" w:sz="8" w:color="000000"/><w:right w:val="single" w:sz="8" w:color="000000"/><w:insideH w:val="single" w:sz="8" w:color="000000"/><w:insideV w:val="single" w:sz="8" w:color="000000"/></w:tblBorders>"#;

// ------------------------------------------------------------------ fixtures

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// A document with `body` on A4 and the parts `extra`: each `(kind, root element, content)` is
/// `word/{kind}.xml`, related to the document with the id `kind`.
fn package(body: &str, extra: &[(&str, &str, &str)]) -> Vec<u8> {
    let (mut overrides, mut rels, mut header) = (String::new(), String::new(), "");
    let mut parts: Vec<(String, String)> = Vec::new();
    for &(kind, root, content) in extra {
        overrides +=
            &format!(r#"<Override PartName="/word/{kind}.xml" ContentType="{WML}.{kind}+xml"/>"#);
        rels += &format!(r#"<Relationship Id="{kind}" Type="{REL}/{kind}" Target="{kind}.xml"/>"#);
        let part = format!("{HEAD}<w:{root} {NS}>{content}</w:{root}>");
        parts.push((format!("word/{kind}.xml"), part));
        if kind == "header" {
            header = r#"<w:headerReference w:type="default" r:id="header"/>"#;
        }
    }
    parts.extend([
        (
            "[Content_Types].xml".to_string(),
            format!(
                r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/>{overrides}</Types>"#
            ),
        ),
        (
            "_rels/.rels".to_string(),
            format!(
                r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
            ),
        ),
        (
            "word/_rels/document.xml.rels".to_string(),
            format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}">{rels}</Relationships>"#),
        ),
        (
            "word/document.xml".to_string(),
            format!(
                "{HEAD}<w:document {NS}><w:body>{body}<w:sectPr>{header}{PAGE}</w:sectPr></w:body></w:document>"
            ),
        ),
    ]);
    let (mut zip, mut central) = (Vec::new(), Vec::new());
    for (name, data) in &parts {
        let (data, offset) = (data.as_bytes(), zip.len() as u32);
        // Version 2.0, no flags, stored, 1980-01-01, then checksum, sizes and name length.
        let mut fields: Vec<u8> = [20u16, 0, 0, 0, 0x21]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        for v in [crc32(data), data.len() as u32, data.len() as u32] {
            fields.extend(v.to_le_bytes());
        }
        fields.extend((name.len() as u16).to_le_bytes());
        fields.extend([0, 0]);
        zip.extend(b"PK\x03\x04");
        zip.extend(&fields);
        zip.extend(name.as_bytes());
        zip.extend(data);
        central.extend(b"PK\x01\x02\x14\x00");
        central.extend(&fields);
        central.extend([0; 10]);
        central.extend(offset.to_le_bytes());
        central.extend(name.as_bytes());
    }
    let (count, directory) = (parts.len() as u16, zip.len() as u32);
    zip.extend(&central);
    zip.extend(b"PK\x05\x06\x00\x00\x00\x00");
    zip.extend([count.to_le_bytes(), count.to_le_bytes()].concat());
    zip.extend((central.len() as u32).to_le_bytes());
    zip.extend(directory.to_le_bytes());
    zip.extend([0, 0]);
    zip
}

/// A run of `text` with the run properties `rpr`.
fn run(rpr: &str, text: &str) -> String {
    format!(r#"<w:r><w:rPr>{rpr}</w:rPr><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

/// A paragraph of `runs` with line spacing `line` twips under `rule`, or its own with `""`.
fn spaced(rule: &str, line: u32, runs: &str) -> String {
    let spacing = match rule {
        "" => String::new(),
        rule => format!(r#"<w:spacing w:line="{line}" w:lineRule="{rule}"/>"#),
    };
    format!("<w:p><w:pPr>{spacing}</w:pPr>{runs}</w:p>")
}

fn font(name: &str) -> String {
    format!(r#"<w:rFonts w:ascii="{name}" w:hAnsi="{name}" w:eastAsia="{name}" w:cs="{name}"/>"#)
}

fn open(bytes: Vec<u8>) -> (DocxDocument, CanvasDoc, PageLayout) {
    let docx = DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.0);
    let layout = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup);
    (docx, doc, layout)
}

/// Height of each visual line of `p`.
fn line_heights(p: &ParaBlock) -> Vec<f32> {
    let mut heights = Vec::new();
    p.for_each_visual_run(|run| heights.push(run.line_height));
    heights
}

/// Independent single-spacing reference for a one-glyph paragraph on this host.
fn single_height(doc: &CanvasDoc, idx: usize) -> f32 {
    use cosmic_text::skrifa::{raw::TableProvider, FontRef};
    let (id, px) = doc.para(idx).unwrap().editor.with_buffer(|b| {
        let g = &b.layout_runs().next().unwrap().glyphs[0];
        (g.font_id, g.font_size)
    });
    let db = doc.fonts.db();
    let family = db.face(id).unwrap().families.iter().any(|(s, _)| {
        matches!(
            s.as_str(),
            "Malgun Gothic" | "맑은 고딕" | "Batang" | "바탕" | "Gulim" | "굴림"
        )
    });
    db.with_face_data(id, |bytes, index| {
        let font = FontRef::from_index(bytes, index).unwrap();
        let h = font.hhea().unwrap();
        let asc = f32::from(h.ascender().to_i16()) - f32::from(h.descender().to_i16());
        let advance = asc + f32::from(h.line_gap().to_i16());
        let units = match font.os2() {
            Ok(os) => {
                let win = f32::from(os.us_win_ascent()) + f32::from(os.us_win_descent());
                if family && os.ul_code_page_range_1().unwrap_or(0) & (1 << 19) != 0 {
                    win * 1.3
                } else {
                    win.max(advance)
                }
            }
            Err(_) => asc.max(advance),
        };
        px * units / f32::from(font.head().unwrap().units_per_em())
    })
    .unwrap()
}

/// `(page, y, height)` of the first slice of paragraph `block`.
fn placed(layout: &PageLayout, block: usize) -> (usize, i32, i32) {
    let slices = layout.pages.iter().flat_map(|page| {
        let on_page = page.slices.iter();
        on_page.map(move |slice| (page.page_index, slice))
    });
    let mut of_block = slices.filter(|(_, slice)| {
        matches!(slice.kind, PageSliceKind::Paragraph { block_idx, .. } if block_idx == block)
    });
    let (page, slice) = of_block.next().unwrap();
    (page, slice.y_px, slice.h_px)
}

/// Page 1 of the document `bytes` as the PNG export paints it.
fn png(dir: &Path, name: &str, bytes: &[u8]) -> image::RgbaImage {
    let doc = dir.join(format!("{name}.docx"));
    fs::write(&doc, bytes).unwrap();
    let out = dir.join(name);
    ops::render_pages(&doc, &out, Some("1"), MarkupView::NoMarkup).unwrap();
    image::open(out.join("page-001.png")).unwrap().to_rgba8()
}

/// The installed family that draws `name`, unless the host has only a generic one for it.
fn resolved(fonts: &FontSystem, name: Option<&str>) -> Option<&'static str> {
    match InstalledFonts::of(fonts).family(name) {
        Family::Name(family) => Some(family),
        _ => None,
    }
}

fn faces<'a>(fonts: &'a FontSystem, family: &str) -> Vec<&'a fontdb::FaceInfo> {
    let named = |face: &&fontdb::FaceInfo| face.families.iter().any(|(name, _)| name == family);
    fonts.db().faces().filter(named).collect()
}

/// Every other letter of `name` in the other case.
fn mixed(name: &str) -> String {
    let flip = |(i, c): (usize, char)| match i % 2 {
        0 => c.to_ascii_lowercase(),
        _ => c.to_ascii_uppercase(),
    };
    name.chars().enumerate().map(flip).collect()
}

// ------------------------------------------------------------------ line spacing

#[test]
fn at_least_spacing_is_a_floor_under_the_natural_height_of_each_line() {
    let big = run(r#"<w:sz w:val="96"/>"#, "B");
    let three = [
        &run("", "a"),
        "<w:r><w:br/></w:r>",
        &big,
        "<w:r><w:br/></w:r>",
        &run("", "c"),
    ];
    let body = [
        spaced("", 0, &run("", "x")),
        spaced("atLeast", 120, &run("", "x")),
        spaced("atLeast", 720, &run("", "x")),
        spaced("", 0, &big),
        spaced("atLeast", 360, &three.concat()),
        spaced("atLeast", 360, &run(r#"<w:sz w:val="12"/>"#, "x")),
    ];
    let (_, doc, _) = open(package(&body.concat(), &[]));
    let heights = |block| line_heights(doc.para(block).unwrap());
    let (natural, tall) = (heights(0)[0], heights(3)[0]);
    assert!((natural - single_height(&doc, 0)).abs() < 0.0001);
    assert!((tall - single_height(&doc, 3)).abs() < 0.0001 && tall > 48.);
    assert!(single_height(&doc, 5) < 24.);
    assert_eq!(heights(5), [24.]);
    // 120 twips are 8 px, below the natural height, which stays; 720 twips are 48 px.
    assert_eq!(heights(1), [natural]);
    assert_eq!(heights(2), [48.0]);
    let short = natural.max(24.);
    assert_eq!(heights(4), [short, tall, short]);
}

#[test]
fn an_emptied_paragraph_keeps_its_style_on_the_page() {
    let (docx, mut doc, _) = open(package(
        &spaced("", 0, &run(r#"<w:sz w:val="96"/>"#, "B")),
        &[],
    ));
    doc.split(0, 1);
    assert_eq!(doc.para(1).unwrap().text(), "");
    let layout = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup);
    assert!(layout.paras[&0].text_h_px > 48);
    assert_eq!(layout.paras[&1].text_h_px, layout.paras[&0].text_h_px);
}

#[test]
fn the_three_spacing_rules_take_their_own_height_at_a_page_end() {
    // 1500 twips are 100 px. Some number of them leaves room for the "auto" paragraph and not
    // for the 200 px of the "at least" one after it.
    let (_, control, _) = open(package(&spaced("", 0, &run("", "x")), &[]));
    let natural = single_height(&control, 0);
    assert!((line_heights(control.para(0).unwrap())[0] - natural).abs() < 0.0001);
    let at_page_end = (1..12).find_map(|fillers| {
        let mut body = spaced("exact", 1500, &run("", "x")).repeat(fillers);
        body += &spaced("auto", 480, &run("", "x"));
        body += &spaced("atLeast", 3000, &run("", "x"));
        body += &spaced("exact", 300, &run("", "x"));
        let (_, doc, layout) = open(package(&body, &[]));
        assert!((line_heights(doc.para(fillers).unwrap())[0] - 2. * natural).abs() < 0.0001);
        let at = [fillers, fillers + 1, fillers + 2].map(|block| placed(&layout, block));
        (at[0].0 != at[1].0).then_some(at)
    });
    let [auto, at_least, exact] = at_page_end.expect("no page end between the two");
    assert_eq!((auto.0, at_least.0, exact.0), (0, 1, 1));
    let end = (f64::from(auto.1) + 2. * f64::from(natural)).round() as i32;
    assert_eq!((auto.2, at_least.2, exact.2), (end - auto.1, 200, 20));
    assert_eq!(at_least.1, 96, "top of the second page");
    assert_eq!(exact.1, at_least.1 + at_least.2);
}

// ------------------------------------------------------------------ fonts

#[test]
fn a_font_resolves_to_the_installed_family_whatever_its_case() {
    let fonts = FontSystem::new();
    let known = InstalledFonts::of(&fonts);
    let names = fonts.db().faces().flat_map(|face| &face.families);
    let latin = |name: &&String| name.is_ascii() && name.chars().any(char::is_alphabetic);
    let own = names.map(|(name, _)| name).find(latin).unwrap();
    let got = resolved(&fonts, Some(&mixed(own))).unwrap();
    assert!(got.eq_ignore_ascii_case(own), "{got} for {own}");
    assert!(
        !faces(&fonts, got).is_empty(),
        "{got} is not installed as spelled"
    );

    // A font that is installed is itself; one that is not is an installed font or a generic.
    let classes = [
        "Calibri",
        "Cambria",
        "Arial",
        "Times New Roman",
        "Courier New",
        "Malgun Gothic",
    ];
    for name in classes {
        let family = known.family(Some(&name.to_uppercase()));
        let installed = !faces(&fonts, name).is_empty();
        match family {
            Family::Name(got) if installed => assert!(got.eq_ignore_ascii_case(name), "{got}"),
            Family::Name(got) => assert!(!faces(&fonts, got).is_empty(), "{name}: {got}"),
            Family::Monospace => assert_eq!(name, "Courier New"),
            other => assert_eq!(other, Family::SansSerif, "{name}"),
        }
    }
    // An unknown font and no font get the same proportional default.
    assert_eq!(known.family(Some("No Such Font 0112")), known.family(None));
    assert_ne!(known.family(None), Family::Monospace);
}

#[test]
fn text_is_shaped_in_the_resolved_family_and_keeps_the_font_as_written() {
    let written = mixed("Times New Roman");
    let body = [
        spaced("", 0, &run(&font(&written), "Latin")),
        spaced("", 0, &run("", "Latin")),
        spaced("", 0, &run("", "한글")),
    ];
    let docx =
        DocxDocument::from_bytes(package(&body.concat(), &[]), OpcConfig::default()).unwrap();
    let (mut doc, baseline) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.0);
    let glyph_faces = |block: usize| {
        let ids = doc.para(block).unwrap().editor.with_buffer(|b| {
            let glyphs = b.layout_runs().flat_map(|run| run.glyphs.iter());
            glyphs.map(|g| (g.font_id, g.glyph_id)).collect::<Vec<_>>()
        });
        assert!(!ids.is_empty());
        ids.into_iter()
            .map(|(id, glyph)| (doc.fonts.db().face(id).unwrap(), glyph))
            .collect::<Vec<_>>()
    };
    let in_family = |face: &fontdb::FaceInfo, family: &str| {
        face.families.iter().any(|(name, _)| name == family)
    };
    if let Some(serif) = resolved(&doc.fonts, Some("Times New Roman")) {
        for (face, _) in glyph_faces(0) {
            assert!(in_family(face, serif), "{:?} is not {serif}", face.families);
        }
    }
    let default = resolved(&doc.fonts, None);
    for (face, _) in glyph_faces(1) {
        assert!(!face.monospaced, "{:?}", face.families);
        if let Some(default) = default {
            assert!(
                in_family(face, default),
                "{:?} is not {default}",
                face.families
            );
        }
    }
    // Hangul is drawn by the default family where that is a Korean font, as on Windows.
    let korean = [
        "Malgun Gothic",
        "맑은 고딕",
        "Noto Sans CJK KR",
        "Apple SD Gothic Neo",
    ];
    if let Some(default) = default.filter(|name| korean.contains(name)) {
        for (face, glyph) in glyph_faces(2) {
            assert!(
                glyph != 0 && in_family(face, default),
                "{:?}",
                face.families
            );
        }
    }

    // The font as written is what the paragraph holds, and what a save writes.
    let style = doc.para(0).unwrap().style_at(5);
    assert_eq!(style.font.as_deref(), Some(written.as_str()));
    doc.insert(Focus::Paragraph(0), 5, " text", &style);
    let edits = diff_to_edits(&baseline, &doc);
    let (bytes, _) = docx
        .apply_edits_bytes(&edits, &EditOptions::default())
        .unwrap();
    let (_, saved, _) = open(bytes);
    let para = saved.para(0).unwrap();
    assert_eq!(para.text(), "Latin text");
    let fonts: Vec<_> = para.runs.iter().map(|run| run.font.as_deref()).collect();
    assert!(
        fonts.iter().all(|font| *font == Some(written.as_str())),
        "{fonts:?}"
    );
}

/// A numbered paragraph of `text` and a footnote reference, all set in `name`, and the footnote
/// in the same font.
fn labelled(name: &str, text: &str) -> Vec<u8> {
    let rpr = format!("<w:rPr>{}</w:rPr>", font(name));
    let body = format!(
        r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r>{rpr}<w:t>{text}</w:t></w:r><w:r>{rpr}<w:footnoteReference w:id="1"/></w:r></w:p>"#
    );
    let note = format!(
        r#"<w:footnote w:id="1"><w:p><w:r>{rpr}<w:footnoteRef/></w:r><w:r>{rpr}<w:t xml:space="preserve"> note</w:t></w:r></w:p></w:footnote>"#
    );
    let extra = [
        ("numbering", "numbering", NUMBERING),
        ("footnotes", "footnotes", &note),
    ];
    package(&body, &extra)
}

#[test]
fn a_list_marker_and_a_note_mark_are_set_in_the_font_of_their_text() {
    let fonts = FontSystem::new();
    let (serif, sans) = (
        resolved(&fonts, Some("Times New Roman")),
        resolved(&fonts, Some("Arial")),
    );
    let (Some(serif), Some(sans), Some(default)) = (serif, sans, resolved(&fonts, None)) else {
        return;
    };
    if serif == sans || serif == default {
        return;
    }
    let dir = tempfile::tempdir().unwrap();

    // PNG: the text is a zero-width space, so the page shows the marker left of the text and
    // the mark where the text starts. With only the font changed, both are drawn differently.
    let (a, b) = (
        png(
            dir.path(),
            "serif",
            &labelled("Times New Roman", "\u{200B}"),
        ),
        png(dir.path(), "sans", &labelled("Arial", "\u{200B}")),
    );
    let differs = |xs: std::ops::Range<u32>| {
        let mut at = xs.flat_map(|x| (90..130).map(move |y| (x, y)));
        at.any(|(x, y)| a.get_pixel(x, y) != b.get_pixel(x, y))
    };
    let ink = |image: &image::RgbaImage, xs: std::ops::Range<u32>| {
        let mut at = xs.flat_map(|x| (90..130).map(move |y| (x, y)));
        at.any(|(x, y)| image.get_pixel(x, y).0 != [0xFF; 4])
    };
    assert!(
        ink(&a, 96..120) && ink(&a, 120..400),
        "marker and mark are painted"
    );
    assert!(differs(96..120), "list marker");
    assert!(differs(120..400), "note mark");

    // PDF: every glyph is of the font written, so the default font is not in the file.
    let (doc, pdf) = (dir.path().join("text.docx"), dir.path().join("text.pdf"));
    fs::write(&doc, labelled("Times New Roman", "x")).unwrap();
    ops::export_pdf(&doc, &pdf).unwrap();
    let pdf = String::from_utf8_lossy(&fs::read(&pdf).unwrap()).into_owned();
    let embeds = |family: &str| {
        let faces = faces(&fonts, family);
        faces
            .iter()
            .any(|face| pdf.contains(&face.post_script_name))
    };
    assert!(embeds(serif), "{serif} is not embedded");
    assert!(!embeds(default), "{default} is embedded");
}

// ------------------------------------------------------------------ export

#[test]
fn a_png_has_the_fills_and_header_colours_of_the_document_alone() {
    let table = |props: &str, first: &str| {
        let cell = |props: &str| {
            format!(
                "<w:tc><w:tcPr>{props}</w:tcPr>{}</w:tc>",
                spaced("", 0, &run("", "a"))
            )
        };
        format!(
            r#"<w:tbl><w:tblPr>{props}{BORDERS}</w:tblPr><w:tblGrid><w:gridCol w:w="4500"/><w:gridCol w:w="4500"/></w:tblGrid><w:tr>{}{}</w:tr><w:tr>{}{}</w:tr></w:tbl>"#,
            cell(first),
            cell(""),
            cell(""),
            cell(""),
        )
    };
    let between = spaced("", 0, &run("", "between"));
    let body = [
        table("", ""),
        between.clone(),
        table("", r#"<w:shd w:val="clear" w:fill="FF0000"/>"#),
        between,
        table(r#"<w:tblStyle w:val="Grid"/>"#, ""),
    ];
    let header = format!(
        "<w:p>{}</w:p>",
        run(
            r#"<w:b/><w:color w:val="FF0000"/><w:sz w:val="40"/>"#,
            "HHHH"
        )
    );
    let extra = [("styles", "styles", GRID), ("header", "hdr", &header)];
    let bytes = package(&body.concat(), &extra);
    let dir = tempfile::tempdir().unwrap();
    let image = png(dir.path(), "fills", &bytes);
    let (_, _, layout) = open(bytes);
    // The pixel in the middle of the right half of the first cell of row `row` of table `block`:
    // away from its borders and from its one letter.
    let inside = |block: usize, row: usize| {
        let table = &layout.tables[&block];
        let is_it = |slice: &&docx_cli::canvas::paginate::PageSlice| matches!(slice.kind, PageSliceKind::Table { block_idx, .. } if block_idx == block);
        let slice = layout.pages[0].slices.iter().find(is_it).unwrap();
        let x = slice.x_px + table.col_xs[0] + table.col_ws[0] * 3 / 4;
        let y = slice.y_px + table.row_ys[row] + table.row_hs[row] / 2;
        image.get_pixel(x as u32, y as u32).0
    };
    assert_eq!(inside(0, 0), [0xFF; 4], "unshaded first row");
    assert_eq!(inside(0, 1), [0xFF; 4]);
    assert_eq!(inside(2, 0), [0xFF, 0, 0, 0xFF], "the cell's own shading");
    assert_eq!(inside(2, 1), [0xFF; 4]);
    assert_eq!(
        inside(4, 0),
        [0xDD, 0xEB, 0xF7, 0xFF],
        "the style's shading"
    );
    assert_eq!(inside(4, 1), [0xDD, 0xEB, 0xF7, 0xFF]);
    // The header is above the body, in the red its run sets.
    let above = image.enumerate_pixels().filter(|(_, y, _)| *y < 96);
    assert!(above.into_iter().any(|(.., p)| p.0 == [0xFF, 0, 0, 0xFF]));
}
