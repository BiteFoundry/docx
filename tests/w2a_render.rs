//! Office Wave 2A rendering: what the PDF and the pages draw of links, pictures, watermarks,
//! headings in tables and text boxes.

use std::{fs, path::Path};

use bitefoundry_docx::{DocEdit, DocxDocument, StyledRunInput};
use cosmic_text::FontSystem;
use docx_cli::{
    canvas::{
        layout::{CanvasBlock, CanvasDoc, Focus, MarkupView},
        paginate::paginate,
    },
    pdf::{export_canvas_draft_to_pdf, export_docx_to_pdf},
};
use image::{ImageFormat, Rgb, RgbImage};
use serde_json::{json, Value};

fn make(edits: &[Value]) -> DocxDocument {
    let edits: Vec<DocEdit> = edits
        .iter()
        .map(|e| serde_json::from_value(e.clone()).unwrap())
        .collect();
    let (bytes, _) = DocxDocument::create_blank()
        .unwrap()
        .apply_edits_bytes(&edits, &Default::default())
        .unwrap();
    DocxDocument::from_bytes(bytes, Default::default()).unwrap()
}

fn read_pdf(path: &Path) -> String {
    String::from_utf8_lossy(&fs::read(path).unwrap()).into_owned()
}

/// The deflated stream bodies of `pdf`, as written: what its pages draw and the fonts they draw
/// it with.
fn streams(pdf: &str) -> Vec<&str> {
    let objects = pdf
        .split("endstream")
        .filter_map(|s| s.rsplit_once(" obj\n"));
    let streams = objects.filter_map(|(_, object)| object.split_once("stream\n"));
    let deflated = streams.filter(|(dict, _)| dict.contains("FlateDecode"));
    deflated.map(|(_, body)| body).collect()
}

/// The PDF of a paragraph of two links, the first to a web page and the second to `second`.
fn two_links(second: &str) -> String {
    let doc = DocxDocument::create_blank().unwrap();
    let (mut canvas, _) = CanvasDoc::from_docx(FontSystem::new(), &doc, 600.);
    let link = |url: &str| StyledRunInput {
        hyperlink: Some(url.into()),
        ..Default::default()
    };
    let at = Focus::Paragraph(0);
    canvas.insert(at, 0, "Second", &link(second));
    canvas.insert(at, 0, "First ", &link("https://example.com/first"));
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("links.pdf");
    export_canvas_draft_to_pdf(&mut canvas.fonts, &canvas.blocks, &doc, None, &out).unwrap();
    read_pdf(&out)
}

#[test]
fn an_unsafe_link_target_gets_no_annotation_and_its_text_still_prints() {
    let safe = two_links("https://example.org/second");
    assert_eq!(safe.matches("/URI(").count(), 2, "{safe}");
    for unsafe_target in ["javascript:alert(1)", "file:///etc/passwd", "data:,x"] {
        let pdf = two_links(unsafe_target);
        assert_eq!(pdf.matches("/URI(").count(), 1, "{unsafe_target}");
        assert!(pdf.contains("/URI(https://example.com/first)"));
        // the same page and fonts as with a safe link: only the annotation is gone
        assert_eq!(streams(&pdf), streams(&safe));
    }
}

fn picture(shade: u8) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    RgbImage::from_pixel(3, 2, Rgb([shade, 0x40, 0x80]))
        .write_to(&mut out, ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

/// How many images the PDF of a document showing `pictures` one after another embeds.
fn embedded(pictures: &[Vec<u8>]) -> usize {
    let edits: Vec<Value> = pictures
        .iter()
        .map(|bytes| {
            json!({"op": "insert_image", "after_path": "/body/p[1]", "image_bytes": bytes,
                "extension": "png", "width_emu": 95250, "height_emu": 63500})
        })
        .collect();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("pictures.pdf");
    export_docx_to_pdf(&make(&edits), None, &out).unwrap();
    read_pdf(&out).matches("/Subtype/Image").count()
}

#[test]
fn a_picture_shown_twice_is_embedded_once() {
    assert_eq!(embedded(&[picture(0x10), picture(0x10)]), 1);
    assert_eq!(embedded(&[picture(0x10), picture(0x20)]), 2);
}

#[test]
fn each_page_carries_the_watermark_of_its_own_section() {
    let mark = |section: usize, text: &str| {
        let set = json!({"set": {"text": text}});
        json!({"op": "set_watermark", "section_index": section, "action": set})
    };
    let doc = make(&[
        json!({"op": "set_paragraph", "path": "/body/p[1]", "runs": [{"text": "One"}]}),
        json!({"op": "insert_paragraph_after", "after_path": "/body/p[1]", "runs": [{"text": "Two"}]}),
        json!({"op": "insert_section_break", "after_path": "/body/p[1]", "break_type": "next_page"}),
        mark(0, "FIRST"),
        mark(1, "SECOND"),
    ]);
    // the document as a whole knows only its first watermark
    assert_eq!(doc.watermark().unwrap().text, "FIRST");
    let (mut canvas, _) = CanvasDoc::from_docx(FontSystem::new(), &doc, 600.);
    let layout = paginate(
        &mut canvas.fonts,
        &canvas.blocks,
        &doc,
        MarkupView::NoMarkup,
    );
    let marks: Vec<_> = layout
        .pages
        .iter()
        .map(|page| page.watermark.as_ref().map(|m| m.text.as_str()))
        .collect();
    assert_eq!(marks, [Some("FIRST"), Some("SECOND")]);
}

#[test]
fn a_heading_in_a_table_cell_is_a_pdf_bookmark() {
    let doc = DocxDocument::create_blank().unwrap();
    let (mut canvas, _) = CanvasDoc::from_docx(FontSystem::new(), &doc, 600.);
    canvas.insert_table(0, 1, 2);
    let cell = Focus::Cell {
        block: 0,
        row: 0,
        col: 1,
        para: 0,
    };
    canvas.insert(cell, 0, "Inside Table", &StyledRunInput::default());
    let CanvasBlock::Table(table) = &mut canvas.blocks[0] else {
        unreachable!()
    };
    table.rows[0].cells[1].paras[0].heading_level = Some(1);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("outline.pdf");
    export_canvas_draft_to_pdf(&mut canvas.fonts, &canvas.blocks, &doc, None, &out).unwrap();
    let pdf = read_pdf(&out);
    assert!(pdf.contains("/Type/Outlines"), "no outline");
    assert_eq!(pdf.matches("/Title(Inside Table)").count(), 1);
}

/// The PDF of a text box filled with `fill`.
fn boxed(fill: Option<&str>) -> Vec<u8> {
    let doc = make(&[json!({"op": "insert_textbox", "path": "/body/p[1]",
        "paragraphs": ["Boxed"], "width_emu": 1828800, "height_emu": 914400, "x_emu": 0,
        "y_emu": 0, "fill_color": fill})]);
    assert_eq!(doc.textboxes().len(), 1);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("box.pdf");
    export_docx_to_pdf(&doc, None, &out).unwrap();
    fs::read(out).unwrap()
}

#[test]
fn a_text_box_without_fill_draws_no_background() {
    let white = boxed(Some("FFFFFF"));
    assert_eq!(white, boxed(Some("FFFFFF")));
    // without a fill the white the box used to get is not painted
    assert_ne!(boxed(None), white);
}
