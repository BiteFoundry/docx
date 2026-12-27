//! Story and object geometry at 96 dpi, including changes of width within one paragraph.
use bitefoundry_docx::DocxDocument;
use cosmic_text::FontSystem;
use docx_cli::canvas::{
    layout::{line_offset, CanvasDoc, MarkupView},
    paginate::{paginate, PageLayout, PageSliceKind, StoryBlock},
};

const NS: &str = concat!(
    r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
    r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
    r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" "#,
    r#"xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" "#,
    r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#,
);
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const PAGE: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;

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
fn picture(attrs: &str, wrap: &str) -> String {
    format!(
        r#"<w:r><w:drawing><wp:anchor {attrs}><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH><wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV><wp:extent cx="914400" cy="457200"/>{wrap}<wp:docPr id="1" name="Picture 1"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:blipFill><a:blip r:embed="rId5"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:anchor></w:drawing></w:r>"#
    )
}

const EMPTY: &str = "<w:p/>";
const TEXT: &str = "<w:p><w:r><w:t>Body</w:t></w:r></w:p>";

fn pages(body: &str, header: &str, page: &str) -> PageLayout {
    let types = format!(
        r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/><Override PartName="/word/header.xml" ContentType="{WML}.header+xml"/></Types>"#
    );
    let root = format!(
        r#"<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
    );
    let rels = format!(
        r#"<Relationships xmlns="{RELS_NS}">
        <Relationship Id="rId1" Type="{REL}/header" Target="header.xml"/>
        <Relationship Id="rId2" Type="{REL}/chart" Target="chart.xml"/>
        <Relationship Id="rId5" Type="{REL}/image" Target="picture.png"/>
        </Relationships>"#
    );
    let main = format!(
        r#"<w:document {NS} xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
        <w:body>{body}<w:sectPr><w:headerReference w:type="default" r:id="rId1"/>{page}</w:sectPr></w:body></w:document>"#
    );
    let header = format!("<w:hdr {NS}>{header}</w:hdr>");
    let chart = format!("<c:chartSpace {NS}><c:chart><c:plotArea><c:bar3DChart><c:ser/><c:ser/><c:ser/></c:bar3DChart></c:plotArea></c:chart></c:chartSpace>");
    let mut image = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(2, 1)
        .write_to(&mut image, image::ImageFormat::Png)
        .unwrap();
    let bytes = zip(&[
        ("[Content_Types].xml", types.into_bytes()),
        ("_rels/.rels", root.into_bytes()),
        ("word/_rels/document.xml.rels", rels.into_bytes()),
        ("word/document.xml", main.into_bytes()),
        ("word/header.xml", header.into_bytes()),
        ("word/chart.xml", chart.into_bytes()),
        ("word/picture.png", image.into_inner()),
    ]);
    let docx = DocxDocument::from_bytes(bytes, Default::default()).unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.);
    paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup)
}

#[test]
fn tabbed_header_uses_its_stop_and_one_line() {
    let header = r#"<w:p><w:pPr><w:tabs><w:tab w:val="right" w:pos="8700"/></w:tabs>
        <w:spacing w:before="60" w:after="90" w:line="300" w:lineRule="exact"/>
        <w:ind w:left="300"/></w:pPr><w:r><w:t>Report</w:t><w:tab/><w:t>End</w:t></w:r></w:p>"#;
    let layout = pages(TEXT, header, PAGE);
    let page = &layout.pages[0];
    let head = page.header.as_ref().unwrap();
    let p = head.paragraphs().next().unwrap();
    assert_eq!(
        (p.y_offset_px, head.rect_px.3, page.content_rect_px.1),
        (4, 30, 96)
    );
    assert_eq!(p.buffer.layout_runs().count(), 1);
    let last = p
        .buffer
        .layout_runs()
        .next()
        .unwrap()
        .glyphs
        .last()
        .unwrap();
    assert_eq!(line_offset(&p.buffer, 0), 20);
    assert_eq!((last.x + last.w).round() as i32 + 20, 580);
}

#[test]
fn only_a_lone_empty_header_takes_no_room() {
    let page = PAGE.replace("top=\"1440\"", "top=\"720\"");
    let layout = pages(TEXT, EMPTY, &page);
    let first = &layout.pages[0];
    assert_eq!(first.header.as_ref().unwrap().rect_px.3, 0);
    assert_eq!(first.slices[0].y_px, 48);
    let two = pages(TEXT, "<w:p/><w:p/>", &page);
    assert!(two.pages[0].slices[0].y_px > 48);
}

#[test]
fn story_table_keeps_row_height_and_cell_margins() {
    let header = format!(
        r#"<w:tbl><w:tblPr><w:tblCellMar><w:left w:type="dxa" w:w="180"/></w:tblCellMar></w:tblPr>
        <w:tblGrid><w:gridCol w:w="9026"/></w:tblGrid><w:tr><w:trPr><w:trHeight w:val="1200" w:hRule="exact"/></w:trPr>
        <w:tc><w:tcPr><w:tcMar><w:top w:type="dxa" w:w="135"/><w:right w:type="dxa" w:w="240"/></w:tcMar>
        <w:shd w:fill="CCFFFF"/></w:tcPr>{TEXT}</w:tc></w:tr></w:tbl>"#
    );
    let layout = pages(TEXT, &header, PAGE);
    let page = &layout.pages[0];
    let head = page.header.as_ref().unwrap();
    let StoryBlock::Table { shaped, source, .. } = &head.blocks[0] else {
        panic!("missing story table")
    };
    assert_eq!(shaped.row_hs, [80]);
    assert_eq!(shaped.padding[0][0], (12, 16));
    assert_eq!(shaped.cells[0][0][0].y_offset_px, 9);
    assert_eq!(source.rows[0].cells[0].shading.as_deref(), Some("CCFFFF"));
    assert_eq!(page.slices[0].y_px, 48 + shaped.total_h_px);
}

#[test]
fn a_chart_card_uses_both_extents_and_consumes_its_hit_height() {
    for (cx, w, h) in [(1828800, 192, 96), (11468100, 602, 48)] {
        let body = format!(
            r#"<w:p><w:r><w:t>Figure</w:t><w:drawing><wp:inline><wp:extent cx="{cx}" cy="914400"/>
            <wp:docPr id="2" name="Chart"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart">
            <c:chart r:id="rId2"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>{TEXT}"#
        );
        let layout = pages(&body, EMPTY, PAGE);
        let page = &layout.pages[0];
        let chart = &page.charts[0];
        assert_eq!((chart.rect_px.2, chart.rect_px.3), (w, h));
        assert_eq!(chart.rect_px, chart.hit.rect_doc_px);
        assert_eq!(chart.paras.len(), 4);
        if h == 48 {
            assert!(chart.paras[0].runs[0].font_size_half_pt.unwrap() < 22);
        }
        assert_eq!(chart.rect_px.1 + h, page.slices[1].y_px);
        assert!(chart
            .paras
            .iter()
            .all(|p| p.y_offset_px + p.height_px + 12 <= h));
    }
}

#[test]
fn nested_anchor_follows_its_table_to_page_two_once() {
    let pic = picture(r#"behindDoc="0""#, "<wp:wrapNone/>");
    let row = format!("<w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:tbl><w:tr><w:tc>{TEXT}<w:p>{pic}</w:p></w:tc></w:tr></w:tbl>{EMPTY}</w:tc></w:tr>");
    let rows = format!("<w:tr><w:tc>{TEXT}</w:tc></w:tr>").repeat(60);
    let body = format!(
        r#"<w:p><w:r><w:t>First</w:t><w:br w:type="page"/></w:r></w:p><w:tbl>{row}{rows}</w:tbl>"#
    );
    let layout = pages(&body, EMPTY, PAGE);
    assert!(layout.pages.len() >= 3);
    assert!(layout.pages[0].floats.is_empty());
    assert_eq!(
        layout.pages.iter().map(|p| p.floats.len()).sum::<usize>(),
        1
    );
    let page = &layout.pages[1];
    let table = &layout.tables[&1];
    let (dy, nested) = &table.nested_tables[0][0][0];
    let y = page.slices[0].y_px + dy + nested.cells[0][0][1].y_offset_px;
    assert_eq!(page.floats[0].rect_px, (96, y, 96, 48));
    assert_eq!(page.floats[0].hit.drawing_index, Some(0));
}

#[test]
fn leaving_a_float_or_narrow_column_keeps_the_prefix_and_rewraps_the_suffix() {
    let text = "one two three four five six seven eight nine ten ".repeat(6);
    let picture = picture(r#"behindDoc="0""#, r#"<wp:wrapSquare wrapText="right"/>"#)
        .replace("914400", "3829050");
    let narrow = PAGE.replace("11906", "5880");
    let columns = PAGE.replace("16838", "3780")
        + r#"<w:cols w:num="2" w:equalWidth="0"><w:col w:w="3000" w:space="600"/><w:col w:w="5430"/></w:cols>"#;
    for align in ["both", "right"] {
        let body = |object: &str| {
            format!(
                r#"<w:p><w:pPr><w:jc w:val="{align}"/><w:spacing w:line="300" w:lineRule="exact"/><w:widowControl w:val="0"/></w:pPr>{object}<w:r><w:t xml:space="preserve">{text}</w:t></w:r></w:p>"#
            )
        };
        let fixed = pages(&body(""), EMPTY, &narrow);
        let old = &fixed.paras[&0];
        for (layout, wide) in [
            (pages(&body(&picture), EMPTY, PAGE), 602),
            (pages(&body(""), EMPTY, &columns), 362),
        ] {
            let para = &layout.paras[&0];
            let slices = &layout.pages[0].slices;
            assert_eq!((slices[0].w_px, slices[1].w_px), (200, wide));
            let PageSliceKind::Paragraph { line_end, .. } = slices[0].kind else {
                panic!("expected text")
            };
            assert_eq!(line_end, 3);
            assert_eq!(para.lines[..3], old.lines[..3]);
            let before = old.buffer.layout_runs().nth(2).unwrap();
            let after = para.buffer.layout_runs().nth(2).unwrap();
            assert!(after.glyphs.len() >= before.glyphs.len());
            for (a, b) in before.glyphs.iter().zip(after.glyphs) {
                assert_eq!(a.start, b.start);
                assert!(
                    (a.x - b.x).abs() < 0.001,
                    "{align} at {}: {} vs {}",
                    a.start,
                    a.x,
                    b.x
                );
            }
            assert!(para.lines[3].byte_end > old.lines[3].byte_end);
            assert_eq!(para.text, text);
            assert_eq!(
                para.buffer
                    .lines
                    .iter()
                    .map(|l| l.text())
                    .collect::<String>(),
                text
            );
            assert_eq!(para.lines.last().unwrap().byte_end, text.len());
            assert!(para
                .lines
                .windows(2)
                .all(|pair| pair[0].byte_end == pair[1].byte_start));
            assert_eq!(para.buffer.layout_runs().count(), para.lines.len());
        }
    }
}

#[test]
fn a_column_break_keeps_the_feed_and_refits_tabs_without_first_line_indent() {
    let columns = PAGE.to_string()
        + r#"<w:cols w:num="2" w:equalWidth="0"><w:col w:w="3000" w:space="600"/><w:col w:w="5430"/></w:cols>"#;
    let body = r#"<w:p><w:pPr><w:ind w:firstLine="300"/><w:tabs><w:tab w:val="right" w:pos="4800"/></w:tabs></w:pPr>
        <w:r><w:t>First</w:t><w:br w:type="column"/><w:t>Second</w:t><w:tab/><w:t>End</w:t></w:r></w:p>"#;
    let layout = pages(body, EMPTY, &columns);
    let para = &layout.paras[&0];
    assert_eq!(para.text, "First\nSecond End");
    assert_eq!(para.lines.len(), 2);
    assert_eq!(
        (para.lines[0].x_offset_px, para.lines[1].x_offset_px),
        (20, 0)
    );
    assert_eq!(para.lines[1].byte_start, 6);
    let second = para.buffer.layout_runs().nth(1).unwrap();
    let last = second.glyphs.last().unwrap();
    assert_eq!((last.x + last.w).round() as i32, 320);
}

#[test]
fn column_relative_table_anchor_tracks_the_final_balanced_slice() {
    let pic = picture(r#"behindDoc="0""#, "<wp:wrapNone/>");
    let body = format!(
        "{}<w:tbl><w:tr><w:tc><w:p>{pic}</w:p></w:tc></w:tr></w:tbl>",
        TEXT.repeat(5)
    );
    let columns = PAGE.to_string() + r#"<w:cols w:num="2" w:space="720"/>"#;
    let layout = pages(&body, EMPTY, &columns);
    let page = &layout.pages[0];
    let table = page.slices.last().unwrap();
    assert!(table.x_px > 96);
    let y = table.y_px + layout.tables[&5].cells[0][0][0].y_offset_px;
    assert_eq!(page.floats[0].rect_px, (table.x_px, y, 96, 48));
}
