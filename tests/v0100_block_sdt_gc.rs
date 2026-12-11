//! v0.10.0 engine-integration verification (Pack D / D1):
//! - E1: SDT-wrapped TOC converges with real page numbers (`2`, `3`, `4`)
//! - E2: block-level `<w:sdt>` paragraphs and tables appear across `get`, `outline`, `stats`,
//!   `export_pdf`, `render_pages` and `CanvasDoc::from_docx`
//! - E3: `table del-row` and `table del-col` remove unreferenced media while keeping shared media
//! - P0-3: editing a paragraph inside a data-bound block `<w:sdt>` is refused cleanly

use std::{fs, path::Path};

use bitefoundry_docx::{BodyBlock, GetContent};
use cosmic_text::FontSystem;
use docx_cli::{
    canvas::layout::{CanvasDoc, MarkupView},
    ops::{self, SetParagraphParams, TableEditAction, TableEditParams},
};

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const R: &str = r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const WP: &str =
    r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing""#;
const A: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main""#;
const PIC: &str = r#"xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const A4: &str = r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#;
const STYLES: &str = r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#;

// Minimal valid 1x1 RGB PNG.
const PNG_1X1: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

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

fn write_zip(path: &Path, parts: &[(&str, &[u8])]) {
    let (mut zip, mut central) = (Vec::new(), Vec::new());
    for (name, data) in parts {
        let offset = zip.len() as u32;
        let crc = crc32(data);
        let len = data.len() as u32;
        let name_bytes = name.as_bytes();
        zip.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0x0021u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name_bytes);
        zip.extend_from_slice(data);

        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0x0021u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }
    let cd_offset = zip.len() as u32;
    let cd_len = central.len() as u32;
    let count = parts.len() as u16;
    zip.extend_from_slice(&central);
    zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&count.to_le_bytes());
    zip.extend_from_slice(&count.to_le_bytes());
    zip.extend_from_slice(&cd_len.to_le_bytes());
    zip.extend_from_slice(&cd_offset.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    fs::write(path, zip).unwrap();
}

fn write_docx(path: &Path, body: &str, extra_rels: &str, media: &[(&str, &[u8])]) {
    let png_ct = if media.is_empty() {
        ""
    } else {
        r#"<Default Extension="png" ContentType="image/png"/>"#
    };
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/>{png_ct}<Override PartName="/word/document.xml" ContentType="{CT}.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="{CT}.styles+xml"/></Types>"#
    );
    let root_rels = format!(
        r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
    );
    let doc_rels = format!(
        r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/styles" Target="styles.xml"/>{extra_rels}</Relationships>"#
    );
    let document = format!("{HEAD}<w:document {W} {R}><w:body>{body}{A4}</w:body></w:document>");
    let styles = format!("{HEAD}<w:styles {W}>{STYLES}</w:styles>");

    let mut owned: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", types.as_bytes()),
        ("_rels/.rels", root_rels.as_bytes()),
        ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
        ("word/document.xml", document.as_bytes()),
        ("word/styles.xml", styles.as_bytes()),
    ];
    owned.extend_from_slice(media);
    write_zip(path, &owned);
}

fn img_para(rid: &str, id: u32) -> String {
    format!(
        r#"<w:p><w:r><w:drawing><wp:inline {WP}><wp:extent cx="952500" cy="952500"/><wp:docPr id="{id}" name="Pic{id}"/><a:graphic {A}><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic {PIC}><pic:nvPicPr><pic:cNvPr id="{id}" name="Pic{id}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="952500" cy="952500"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#
    )
}

#[test]
fn sdt_wrapped_toc_converges_to_real_page_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let doc_path = dir.path().join("wrapped_toc.docx");
    let toc = r#"<w:sdt><w:sdtPr><w:docPartObj><w:docPartGallery w:val="Table of Contents"/><w:docPartUnique/></w:docPartObj></w:sdtPr><w:sdtContent><w:p><w:r><w:t>Contents</w:t></w:r></w:p><w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-3" \h \z \u </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Old</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p></w:sdtContent></w:sdt>"#;
    let mut body = toc.to_string();
    for title in ["Alpha", "Beta", "Gamma"] {
        body.push_str(&format!(
            r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:pageBreakBefore/></w:pPr><w:r><w:t>{title}</w:t></w:r></w:p><w:p><w:r><w:t>Body for {title}.</w:t></w:r></w:p>"#
        ));
    }
    write_docx(&doc_path, &body, "", &[]);

    let outcome = ops::toc_update(&doc_path, None, false, false).unwrap();
    assert!(outcome.converged);
    let toc_meta = ops::fields(&doc_path).unwrap().toc.unwrap();
    assert!(toc_meta.sdt_wrapped);
    assert_eq!(toc_meta.existing_entries, 3);

    let entries: Vec<String> = match ops::get(&doc_path, None).unwrap() {
        GetContent::Body { blocks } => blocks
            .into_iter()
            .filter_map(|b| match b {
                BodyBlock::Paragraph(p) if p.text.contains('\t') => Some(p.text),
                _ => None,
            })
            .collect(),
        other => panic!("expected Body, got {other:?}"),
    };
    assert_eq!(entries, ["Alpha\t2", "Beta\t3", "Gamma\t4"]);
}

#[test]
fn block_sdt_paragraphs_and_tables_appear_across_read_render_pdf_and_canvas() {
    let dir = tempfile::tempdir().unwrap();
    let doc_path = dir.path().join("block_sdt.docx");
    let body = concat!(
        r#"<w:p><w:r><w:t>Outside Intro</w:t></w:r></w:p>"#,
        r#"<w:sdt><w:sdtPr><w:tag w:val="section_wrap"/></w:sdtPr><w:sdtContent>"#,
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Wrapped Heading</w:t></w:r></w:p>"#,
        r#"<w:p><w:r><w:t>Wrapped Body Copy</w:t></w:r></w:p>"#,
        r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>Cell One</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Cell Two</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        r#"</w:sdtContent></w:sdt>"#,
    );
    write_docx(&doc_path, body, "", &[]);

    let outline = ops::outline(&doc_path).unwrap();
    assert_eq!(outline.body_paragraph_count, 3);
    assert_eq!(outline.table_count, 1);
    assert_eq!(outline.headings.len(), 1);
    assert_eq!(outline.headings[0].text, "Wrapped Heading");
    assert_eq!(outline.headings[0].path, "/body/p[2]");

    let stats = ops::stats(&doc_path).unwrap();
    assert!(stats.words >= 10, "expected wrapped words: {stats:?}");
    assert_eq!(stats.tables, 1);

    match ops::get(&doc_path, None).unwrap() {
        GetContent::Body { blocks } => {
            assert_eq!(blocks.len(), 4);
            assert!(matches!(&blocks[1], BodyBlock::Paragraph(p) if p.text == "Wrapped Heading"));
            assert!(matches!(&blocks[2], BodyBlock::Paragraph(p) if p.text == "Wrapped Body Copy"));
            assert!(matches!(&blocks[3], BodyBlock::Table(t) if t.path == "/body/tbl[1]"));
        }
        other => panic!("expected Body, got {other:?}"),
    }
    match ops::get(&doc_path, Some("/body/tbl[1]/tr[1]/tc[2]/p[1]")).unwrap() {
        GetContent::Paragraph(p) => assert_eq!(p.text, "Cell Two"),
        other => panic!("expected cell paragraph, got {other:?}"),
    }

    let opened = ops::open(&doc_path).unwrap();
    let (canvas_doc, _) = CanvasDoc::from_docx(FontSystem::new(), &opened, 600.0);
    assert_eq!(canvas_doc.blocks.len(), 4);

    let pdf_path = dir.path().join("block_sdt.pdf");
    let pdf_out = ops::export_pdf(&doc_path, &pdf_path).unwrap();
    assert_eq!(pdf_out.pages, 1);
    assert!(fs::metadata(&pdf_path).unwrap().len() > 100);

    let png_dir = dir.path().join("pages");
    let rendered = ops::render_pages(&doc_path, &png_dir, None, MarkupView::NoMarkup).unwrap();
    assert_eq!(rendered.pages.len(), 1);
    let png = fs::read(&rendered.pages[0].path).unwrap();
    assert!(png.starts_with(&[0x89, 0x50, 0x4E, 0x47]));
}

#[test]
fn table_row_and_col_deletion_reclaim_unique_media_and_keep_shared_media() {
    let dir = tempfile::tempdir().unwrap();
    let doc_path = dir.path().join("table_gc.docx");
    // Row 1: unique1 (rId2) | shared (rId4)
    // Row 2: shared (rId4)  | unique2 (rId3)
    let table = format!(
        "<w:tbl><w:tr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr><w:tr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr></w:tbl>",
        img_para("rId2", 1),
        img_para("rId4", 2),
        img_para("rId4", 3),
        img_para("rId3", 4),
    );
    let extra_rels = format!(
        r#"<Relationship Id="rId2" Type="{REL}/image" Target="media/unique1.png"/><Relationship Id="rId3" Type="{REL}/image" Target="media/unique2.png"/><Relationship Id="rId4" Type="{REL}/image" Target="media/shared.png"/>"#
    );
    let media: [(&str, &[u8]); 3] = [
        ("word/media/unique1.png", PNG_1X1),
        ("word/media/unique2.png", PNG_1X1),
        ("word/media/shared.png", PNG_1X1),
    ];
    write_docx(&doc_path, &table, &extra_rels, &media);

    // Delete row 1 -> unique1.png reclaimed, shared.png and unique2.png remain.
    ops::table_edit(
        &doc_path,
        None,
        TableEditParams {
            action: TableEditAction::DeleteRow,
            target: Some("/body/tbl[1]".into()),
            at: Some(1),
            ..TableEditParams::default()
        },
    )
    .unwrap();
    let after_row = ops::open(&doc_path).unwrap();
    assert!(after_row.read_part_bytes("word/media/unique1.png").is_err());
    assert!(after_row.read_part_bytes("word/media/unique2.png").is_ok());
    assert!(after_row.read_part_bytes("word/media/shared.png").is_ok());

    // Delete col 2 -> unique2.png reclaimed, shared.png still referenced by row 1 col 1.
    ops::table_edit(
        &doc_path,
        None,
        TableEditParams {
            action: TableEditAction::DeleteCol,
            target: Some("/body/tbl[1]".into()),
            at: Some(2),
            ..TableEditParams::default()
        },
    )
    .unwrap();
    let after_col = ops::open(&doc_path).unwrap();
    assert!(after_col.read_part_bytes("word/media/unique2.png").is_err());
    assert!(after_col.read_part_bytes("word/media/shared.png").is_ok());
}

#[test]
fn editing_paragraph_inside_data_bound_block_sdt_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let doc_path = dir.path().join("bound_sdt.docx");
    let body = concat!(
        r#"<w:p><w:r><w:t>Title</w:t></w:r></w:p>"#,
        r#"<w:sdt><w:sdtPr><w:tag w:val="customer"/><w:dataBinding w:xpath="/root/customer" w:storeItemID="{11111111-2222-3333-4444-555555555555}"/><w:text/></w:sdtPr>"#,
        r#"<w:sdtContent><w:p><w:r><w:t>Acme Corp</w:t></w:r></w:p></w:sdtContent></w:sdt>"#,
    );
    write_docx(&doc_path, body, "", &[]);
    let before = fs::read(&doc_path).unwrap();

    let err = ops::set_paragraph(
        &doc_path,
        None,
        SetParagraphParams {
            target: "/body/p[2]".into(),
            text: Some("Modified".into()),
            ..SetParagraphParams::default()
        },
    )
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("bound to custom XML data") && msg.contains("sdt set"),
        "unexpected error: {msg}"
    );
    assert_eq!(fs::read(&doc_path).unwrap(), before);
}
