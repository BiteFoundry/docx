//! Canvas v0.4.0 physical pagination: page breaks, sections and their headers, tables across
//! pages, footnotes at the page bottom, and the mapping between carets and page points.

use bitefoundry_docx::{DocxDocument, HeaderFooterSlot, NoteKind, OpcConfig};
use cosmic_text::FontSystem;
use docx_cli::canvas::layout::{runs_text, CanvasDoc, Focus, MarkupView};
use docx_cli::canvas::paginate::{
    format_page_number, paginate, PageFootnote, PageHeaderFooter, PageLayout, PageSheet,
    PageSliceKind, TableRowSlice, FOOTNOTE_RULE_GAP_PX,
};

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const R: &str = r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
/// A4 with one inch margins: 794 x 1123 px, of which 602 x 931 px hold the body.
const A4: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;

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

/// A document whose body is `body` (its last `<w:sectPr>` included) and which has the parts
/// `extra` of `word/`, each related to the main part as `rId{index + 1}`. It is written as an
/// uncompressed zip: the canvas crate has no access to the package writer.
fn doc(body: &str, extra: &[(&str, String)]) -> DocxDocument {
    let (mut overrides, mut rels) = (String::new(), String::new());
    for (i, (name, _)) in extra.iter().enumerate() {
        let (stem, id) = (name.trim_end_matches(".xml"), i + 1);
        let kind = stem.trim_end_matches(|c: char| c.is_ascii_digit());
        overrides +=
            &format!(r#"<Override PartName="/word/{name}" ContentType="{CT}.{kind}+xml"/>"#);
        rels += &format!(r#"<Relationship Id="rId{id}" Type="{REL}/{kind}" Target="{name}"/>"#);
    }
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{CT}.document.main+xml"/>{overrides}</Types>"#
    );
    let root = format!(
        r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
    );
    let rels = format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}">{rels}</Relationships>"#);
    let main = format!("{HEAD}<w:document {W} {R}><w:body>{body}</w:body></w:document>");
    let mut parts: Vec<(String, Vec<u8>)> = vec![
        ("[Content_Types].xml".to_string(), types.into_bytes()),
        ("_rels/.rels".to_string(), root.into_bytes()),
        (
            "word/_rels/document.xml.rels".to_string(),
            rels.into_bytes(),
        ),
        ("word/document.xml".to_string(), main.into_bytes()),
    ];
    for (name, xml) in extra {
        parts.push((format!("word/{name}"), xml.clone().into_bytes()));
    }

    let (mut zip, mut central) = (Vec::new(), Vec::new());
    for (name, data) in &parts {
        let offset = zip.len() as u32;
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
    DocxDocument::from_bytes(zip, OpcConfig::default()).unwrap()
}

fn para(text: &str) -> String {
    format!(r#"<w:p><w:r><w:t xml:space="preserve">{text}</w:t></w:r></w:p>"#)
}

/// A paragraph that starts a page.
fn page_para(text: &str) -> String {
    format!("<w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>")
}

/// The paragraph that ends a section set up by `sect`.
fn section_end(text: &str, sect: &str) -> String {
    format!("<w:p><w:pPr><w:sectPr>{sect}{A4}</w:sectPr></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>")
}

fn cell(inner: &str, props: &str) -> String {
    format!("<w:tc><w:tcPr>{props}</w:tcPr>{inner}</w:tc>")
}

fn table(rows: &str) -> String {
    format!(
        r#"<w:tbl><w:tblGrid><w:gridCol w:w="4500"/><w:gridCol w:w="4500"/></w:tblGrid>{rows}</w:tbl>"#
    )
}

fn footnote_ref(id: i32) -> String {
    format!(r#"<w:r><w:footnoteReference w:id="{id}"/></w:r>"#)
}

/// `word/footnotes.xml` with the two separators of every such part, then one note per text.
fn footnotes(texts: &[&str]) -> (&'static str, String) {
    let mut notes = String::new();
    for (kind, id) in [("separator", -1), ("continuationSeparator", 0)] {
        notes += &format!(
            r#"<w:footnote w:type="{kind}" w:id="{id}"><w:p><w:r><w:{kind}/></w:r></w:p></w:footnote>"#
        );
    }
    for (i, text) in texts.iter().enumerate() {
        let id = i + 1;
        notes += &format!(
            r#"<w:footnote w:id="{id}"><w:p><w:r><w:footnoteRef/></w:r><w:r><w:t xml:space="preserve"> {text}</w:t></w:r></w:p></w:footnote>"#
        );
    }
    (
        "footnotes.xml",
        format!("{HEAD}<w:footnotes {W}>{notes}</w:footnotes>"),
    )
}

fn paged(docx: &DocxDocument, text_w: f32) -> (CanvasDoc, PageLayout) {
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), docx, text_w);
    let layout = paginate(&mut doc.fonts, &doc.blocks, docx, MarkupView::NoMarkup);
    (doc, layout)
}

fn story_text(story: Option<&PageHeaderFooter>) -> Option<(HeaderFooterSlot, String)> {
    let story = story?;
    let texts: Vec<String> = story.paragraphs().map(|p| runs_text(&p.runs)).collect();
    Some((story.slot, texts.join("|")))
}

/// `(block, first line, line after the last)` of each paragraph slice of `page`.
fn para_slices(page: &PageSheet) -> Vec<(usize, usize, usize)> {
    let slices = page.slices.iter().filter_map(|s| match &s.kind {
        PageSliceKind::Paragraph {
            block_idx,
            line_start,
            line_end,
            ..
        } => Some((*block_idx, *line_start, *line_end)),
        PageSliceKind::Table { .. } => None,
    });
    slices.collect()
}

/// The repeated header rows and the row slices of the table slice of `page`.
fn table_slice(page: &PageSheet) -> (&[usize], &[TableRowSlice]) {
    let found = page.slices.iter().find_map(|s| match &s.kind {
        PageSliceKind::Table {
            repeated_header_rows,
            rows,
            ..
        } => Some((repeated_header_rows.as_slice(), rows.as_slice())),
        PageSliceKind::Paragraph { .. } => None,
    });
    found.expect("the page has a table slice")
}

fn bottom(page: &PageSheet) -> i32 {
    page.content_rect_px.1 + page.content_rect_px.3
}

#[test]
fn pages_are_the_same_at_any_canvas_width() {
    let mut body = String::new();
    for i in 0..40 {
        body += &para(&format!(
            "문단 {i}: 페이지 나눔은 화면 너비가 아니라 용지 너비로 정한다. The page width, not the terminal width, wraps this line of mixed 한글 and English text."
        ));
    }
    body += r#"<w:p><w:bookmarkStart w:id="1" w:name="target"/><w:bookmarkEnd w:id="1"/><w:r><w:t>Bookmarked 문단</w:t></w:r></w:p>"#;
    let docx = doc(&format!("{body}<w:sectPr>{A4}</w:sectPr>"), &[]);
    let (_, narrow) = paged(&docx, 320.0);
    let (_, wide) = paged(&docx, 1200.0);

    assert!(narrow.pages.len() >= 2);
    assert_eq!(narrow.pages.len(), wide.pages.len());
    for (a, b) in narrow.pages.iter().zip(&wide.pages) {
        assert_eq!(a.slices, b.slices);
        assert_eq!((a.width_pt, a.height_pt), (595.3, 841.9));
        assert_eq!((a.width_pt, a.height_pt), (b.width_pt, b.height_pt));
        assert_eq!(a.content_rect_px, (96, 96, 602, 931));
    }
    assert_eq!(narrow.bookmark_targets, wide.bookmark_targets);
    let (page, x_pt, y_pt) = narrow.bookmark_targets["target"];
    assert_eq!((page, x_pt), (narrow.pages.len() - 1, 72.0));
    assert!(y_pt >= 72.0);
    // Every line of every paragraph is on exactly one page.
    let slices = narrow.pages.iter().flat_map(para_slices);
    let mut placed = vec![0; 41];
    for (block, start, end) in slices {
        assert_eq!(placed[block], start);
        placed[block] = end;
    }
    let lines = |block: usize| narrow.paras[&block].lines.len();
    assert!((0..41).all(|block| placed[block] == lines(block)));
}

#[test]
fn sections_number_their_pages_and_choose_their_headers() {
    let field = |name: &str| {
        format!(r#"<w:fldSimple w:instr=" {name} "><w:r><w:t>0</w:t></w:r></w:fldSimple>"#)
    };
    let run = |text: &str| format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#);
    let header = |inner: &str| format!("{HEAD}<w:hdr {W} {R}><w:p>{inner}</w:p></w:hdr>");
    let numbered = format!(
        "{}{}{}{}{}{}",
        run("P"),
        field("PAGE"),
        run(" of "),
        field("NUMPAGES"),
        run(" sec "),
        field("SECTIONPAGES")
    );
    let parts = [
        ("header1.xml", header(&run("first"))),
        ("header2.xml", header(&run("default"))),
        ("header3.xml", header(&run("even"))),
        ("header4.xml", header(&numbered)),
        (
            "settings.xml",
            format!("{HEAD}<w:settings {W}><w:evenAndOddHeaders/></w:settings>"),
        ),
    ];
    let refs = |pairs: &[(&str, usize)]| {
        let one = |(slot, id): &(&str, usize)| {
            format!(r#"<w:headerReference w:type="{slot}" r:id="rId{id}"/>"#)
        };
        pairs.iter().map(one).collect::<String>()
    };
    // Three pages with a title page, three odd-page pages numbered from 5, then one more
    // odd-page section that numbers in roman.
    let body = [
        para("one"),
        page_para("two"),
        page_para("three"),
        section_end(
            "end of the first",
            &format!("{}<w:titlePg/>", refs(&[("first", 1), ("default", 2)])),
        ),
        para("five"),
        page_para("six"),
        page_para("seven"),
        section_end(
            "end of the second",
            &format!(
                r#"{}<w:type w:val="oddPage"/><w:pgNumType w:start="5"/>"#,
                refs(&[("even", 3), ("default", 4)])
            ),
        ),
        para("nine"),
        format!(
            r#"<w:sectPr><w:type w:val="oddPage"/>{A4}<w:pgNumType w:fmt="upperRoman"/></w:sectPr>"#
        ),
    ];
    let docx = doc(&body.concat(), &parts);
    assert!(docx.even_and_odd_headers());
    let (_, layout) = paged(&docx, 600.0);

    let seen: Vec<(usize, u32, u32)> = layout
        .pages
        .iter()
        .map(|p| (p.section_index, p.display_page_num, p.section_page_count))
        .collect();
    // Page 8 would be even, so the last odd-page section starts on 9.
    let expected = [
        (0, 1, 3),
        (0, 2, 3),
        (0, 3, 3),
        (1, 5, 3),
        (1, 6, 3),
        (1, 7, 3),
        (2, 9, 1),
    ];
    assert_eq!(seen, expected);

    let headers: Vec<Option<(HeaderFooterSlot, String)>> = layout
        .pages
        .iter()
        .map(|p| story_text(p.header.as_ref()))
        .collect();
    let some = |slot, text: &str| Some((slot, text.to_string()));
    let expected = [
        some(HeaderFooterSlot::First, "first"),
        // The first section has no even header, and the default one does not stand in.
        None,
        some(HeaderFooterSlot::Default, "default"),
        some(HeaderFooterSlot::Default, "P5 of 7 sec 3"),
        some(HeaderFooterSlot::Even, "even"),
        some(HeaderFooterSlot::Default, "P7 of 7 sec 3"),
        // The last section has no header of its own.
        some(HeaderFooterSlot::Default, "PIX of 7 sec 1"),
    ];
    assert_eq!(headers, expected);
    let header = layout.pages[0].header.as_ref().unwrap();
    assert_eq!(
        (header.rect_px.0, header.rect_px.1, header.rect_px.2),
        (96, 48, 602)
    );
    assert!(layout.pages.iter().all(|p| p.footer.is_none()));

    assert_eq!(format_page_number(4, None), "4");
    assert_eq!(format_page_number(4, Some("lowerRoman")), "iv");
    assert_eq!(format_page_number(4, Some("upperRoman")), "IV");
    assert_eq!(format_page_number(4, Some("lowerLetter")), "d");
    assert_eq!(PageLayout::format_page_number(4, Some("upperLetter")), "D");
}

#[test]
fn continuous_next_and_even_page_breaks_start_pages_as_word_does() {
    let kind = |val: &str| format!(r#"<w:type w:val="{val}"/>"#);
    let body = [
        section_end("a", ""),
        section_end("b", &kind("continuous")),
        section_end("c", &kind("evenPage")),
        section_end("d", &kind("evenPage")),
        para("e"),
        format!("<w:sectPr>{}{A4}</w:sectPr>", kind("nextPage")),
    ];
    let (_, layout) = paged(&doc(&body.concat(), &[]), 600.0);
    let seen: Vec<(usize, u32, Vec<usize>)> = layout
        .pages
        .iter()
        .map(|p| {
            let blocks = para_slices(p).iter().map(|s| s.0).collect();
            (p.section_index, p.display_page_num, blocks)
        })
        .collect();
    // The continuous section shares page 1; the second even-page section skips page 3.
    let expected = [
        (0, 1, vec![0, 1]),
        (2, 2, vec![2]),
        (3, 4, vec![3]),
        (4, 5, vec![4]),
    ];
    assert_eq!(seen, expected);
    let ys: Vec<i32> = layout.pages.iter().map(|p| p.sheet_y_px).collect();
    assert_eq!(ys, [0, 1147, 2294, 3441]);
    assert_eq!((layout.total_height_px, layout.max_page_w_px), (4564, 794));
    assert_eq!(
        [-5, 0, 1146, 1147, 4000].map(|y| layout.page_at_y(y)),
        [0, 0, 0, 1, 3]
    );
}

#[test]
fn a_table_repeats_its_header_rows_and_splits_a_row_taller_than_a_page() {
    let row = |props: &str, text: &str| {
        let cells = cell(&para(text), "") + &cell(&para("값"), "");
        format!(
            r#"<w:tr><w:trPr>{props}<w:trHeight w:val="450" w:hRule="atLeast"/></w:trPr>{cells}</w:tr>"#
        )
    };
    let mut rows = row("<w:tblHeader/>", "머리글");
    for i in 1..=40 {
        rows += &row("", &format!("row {i}"));
    }
    let docx = doc(&format!("{}<w:sectPr>{A4}</w:sectPr>", table(&rows)), &[]);
    let (_, layout) = paged(&docx, 600.0);
    assert_eq!(layout.pages.len(), 2);
    let (first_head, first_rows) = table_slice(&layout.pages[0]);
    let (next_head, next_rows) = table_slice(&layout.pages[1]);
    assert!(first_head.is_empty());
    assert_eq!(next_head, [0]);
    let placed = first_rows.iter().chain(next_rows).map(|r| r.row_idx);
    assert_eq!(placed.collect::<Vec<_>>(), (0..=40).collect::<Vec<_>>());
    // The rows of the second page start below the repeated header row.
    let t = &layout.tables[&0];
    assert_eq!(next_rows[0].slice_y_offset, t.row_hs[0]);
    assert!(next_rows[0].continued_vmerges.is_empty());
    let whole = |r: &TableRowSlice| (r.clip_y_start, r.clip_y_end) == (0, t.row_hs[r.row_idx]);
    assert!(first_rows.iter().chain(next_rows).all(whole));

    // A cell merged over three rows, with more text than one page holds.
    let tall: String = (0..70).map(|i| para(&format!("line {i}"))).collect();
    let merged = |inner: &str, v_merge: &str| {
        let cells = cell(inner, v_merge) + &cell(&para("옆"), "");
        format!("<w:tr>{cells}</w:tr>")
    };
    let rows = [
        merged(&tall, r#"<w:vMerge w:val="restart"/>"#),
        merged(&para(""), "<w:vMerge/>"),
        merged(&para(""), "<w:vMerge/>"),
    ];
    let docx = doc(
        &format!("{}<w:sectPr>{A4}</w:sectPr>", table(&rows.concat())),
        &[],
    );
    let (_, layout) = paged(&docx, 600.0);
    assert!(layout.pages.len() >= 2);
    let t = &layout.tables[&0];
    assert!(t.row_hs[2] > layout.pages[0].content_rect_px.3);
    let mut clip_end = 0;
    for (i, page) in layout.pages.iter().enumerate() {
        let (_, rows) = table_slice(page);
        let last = rows.last().unwrap();
        assert_eq!(last.row_idx, 2);
        assert_eq!(last.clip_y_start, clip_end);
        clip_end = last.clip_y_end;
        // The merged cell that began on the first page goes on in the first row of the others.
        let merges = &rows[0].continued_vmerges;
        assert_eq!(merges, if i == 0 { &[][..] } else { &[(0, 0)][..] });
        assert!(page
            .slices
            .iter()
            .all(|s| s.y_px + s.h_px <= bottom(page) + 1));
    }
    assert_eq!(clip_end, t.row_hs[2]);
}

#[test]
fn footnotes_stand_at_the_page_bottom_and_a_long_one_goes_on_overleaf() {
    let noted = format!(
        "<w:p><w:r><w:t>본문 one</w:t></w:r>{}<w:r><w:t> and two</w:t></w:r>{}</w:p>",
        footnote_ref(1),
        footnote_ref(2)
    );
    let body = format!("{noted}{}<w:sectPr>{A4}</w:sectPr>", para("after"));
    let docx = doc(&body, &[footnotes(&["첫 번째 각주", "second note"])]);
    let (_, layout) = paged(&docx, 600.0);
    assert_eq!(layout.pages.len(), 1);
    let page = &layout.pages[0];
    let seen = |n: &PageFootnote| (n.kind, n.id, n.display_mark.clone(), n.continued);
    let notes: Vec<_> = page.footnotes.iter().map(seen).collect();
    let note = |id, mark: &str| (NoteKind::Footnote, id, mark.to_string(), false);
    assert_eq!(notes, [note(1, "1"), note(2, "2")]);
    let text = runs_text(&page.footnotes[0].paragraphs[0].runs);
    assert_eq!(text, "1 첫 번째 각주");
    // The rule, the gap, the two notes, then the bottom margin.
    let (first, second) = (page.footnotes[0].rect_px, page.footnotes[1].rect_px);
    let rule = page.footnote_rule_y_px.unwrap();
    assert_eq!(first.1, rule + FOOTNOTE_RULE_GAP_PX);
    assert_eq!(second.1, first.1 + first.3);
    assert_eq!(second.1 + second.3, bottom(page));
    assert!(page.slices.iter().all(|s| s.y_px + s.h_px <= rule));

    let long = "아주 긴 각주는 다음 쪽으로 이어진다. ".repeat(260);
    let body = format!(
        "<w:p><w:r><w:t>본문</w:t></w:r>{}</w:p>{}<w:sectPr>{A4}</w:sectPr>",
        footnote_ref(1),
        para("after")
    );
    let (_, layout) = paged(&doc(&body, &[footnotes(&[&long])]), 600.0);
    assert!(layout.pages.len() >= 2);
    let parts: Vec<(i32, bool)> = layout
        .pages
        .iter()
        .flat_map(|p| p.footnotes.iter().map(|n| (n.id, n.continued)))
        .collect();
    assert_eq!(parts[..2], [(1, false), (1, true)]);
    assert!(parts[2..].iter().all(|part| *part == (1, true)));
    // All of the note is placed, in order, and nothing of it leaves its page.
    let placed: String = layout
        .pages
        .iter()
        .flat_map(|p| &p.footnotes)
        .flat_map(|n| n.paragraphs.iter().map(|p| runs_text(&p.runs)))
        .collect();
    assert_eq!(placed, format!("1 {long}"));
    for page in &layout.pages {
        let rule = page.footnote_rule_y_px.unwrap();
        assert!(page.slices.iter().all(|s| s.y_px + s.h_px <= rule));
        let last = page.footnotes.last().unwrap().rect_px;
        assert_eq!(last.1 + last.3, bottom(page));
        assert!(rule >= page.content_rect_px.1);
    }
    assert_eq!(para_slices(&layout.pages[0]), [(0, 0, 1)]);
}

#[test]
fn an_inline_page_break_and_a_page_break_before_start_pages() {
    let broken = r#"<w:p><w:r><w:t>앞 before</w:t></w:r><w:r><w:br w:type="page"/></w:r><w:r><w:t>after 뒤</w:t></w:r></w:p>"#;
    let body = format!("{broken}{}<w:sectPr>{A4}</w:sectPr>", page_para("third"));
    let (_, layout) = paged(&doc(&body, &[]), 600.0);
    let slices: Vec<_> = layout.pages.iter().map(para_slices).collect();
    assert_eq!(slices, [[(0, 0, 1)], [(0, 1, 2)], [(1, 0, 1)]]);
    let para = &layout.paras[&0];
    let at = "앞 before".len();
    assert_eq!(para.text, "앞 before\nafter 뒤");
    let ranges: Vec<(usize, usize)> = para
        .lines
        .iter()
        .map(|l| (l.byte_start, l.byte_end))
        .collect();
    assert_eq!(ranges, [(0, at + 1), (at + 1, para.text.len())]);
    let PageSliceKind::Paragraph {
        src_y_px, is_first, ..
    } = &layout.pages[1].slices[0].kind
    else {
        panic!("a paragraph slice");
    };
    assert_eq!((*src_y_px, *is_first), (para.lines[1].y_top_px, false));
    assert_eq!(layout.pages[1].slices[0].y_px, 96);
}

#[test]
fn a_caret_maps_to_a_page_point_and_back() {
    let story = |tag: &str, text: &str| format!("{HEAD}<w:{tag} {W} {R}>{}</w:{tag}>", para(text));
    let rows: String = (0..3)
        .map(|i| {
            let cells = cell(&para(&format!("left {i}")), "")
                + &cell(&(para(&format!("오른쪽 {i}")) + &para("둘째 문단")), "");
            format!("<w:tr>{cells}</w:tr>")
        })
        .collect();
    let body = [
        format!("<w:p><w:r><w:t>첫 쪽</w:t></w:r>{}</w:p>", footnote_ref(1)),
        page_para("둘째 쪽 paragraph"),
        table(&rows),
        para("끝"),
        format!(
            r#"<w:sectPr><w:headerReference w:type="default" r:id="rId1"/><w:footerReference w:type="default" r:id="rId2"/>{A4}</w:sectPr>"#
        ),
    ];
    let parts = [
        ("header1.xml", story("hdr", "머리글")),
        ("footer1.xml", story("ftr", "바닥글")),
        footnotes(&["각주"]),
    ];
    let (doc, layout) = paged(&doc(&body.concat(), &parts), 600.0);
    assert_eq!(layout.pages.len(), 2);
    let hit = |x: i32, y: i32| layout.hit_test_body(x, y, &doc.blocks);
    let first = &layout.pages[0];

    // The gap between the sheets, then the header, the footer and the footnote of page 1.
    assert_eq!(hit(200, first.height_px + 5), None);
    let header = first.header.as_ref().unwrap().rect_px;
    let footer = first.footer.as_ref().unwrap().rect_px;
    assert_eq!(footer.1 + footer.3, first.height_px - 48);
    let note = first.footnotes[0].rect_px;
    for rect in [header, footer, note] {
        assert_eq!(hit(rect.0 + 4, rect.1 + rect.3 / 2), None);
    }
    assert_eq!(hit(10, 200), None);
    let on_first = hit(100, 100).unwrap();
    assert_eq!(
        (on_first.page_index, on_first.focus),
        (0, Focus::Paragraph(0))
    );

    let cell = |row, para| Focus::Cell {
        block: 2,
        row,
        col: 1,
        para,
    };
    for (focus, caret) in [
        (Focus::Paragraph(1), "둘째 쪽".len()),
        (Focus::Paragraph(3), 0),
        (cell(0, 0), 3),
        (cell(2, 1), "둘째".len()),
    ] {
        let at = layout.caret_in_pages(focus, caret, &doc.blocks).unwrap();
        assert_eq!(at.page_index, 1);
        assert_eq!(at.doc_y_px, layout.pages[1].sheet_y_px + at.sheet_y_px);
        assert!(at.height_px > 0);
        let back = hit(at.sheet_x_px, at.doc_y_px + at.height_px / 2).unwrap();
        assert_eq!((back.page_index, back.focus), (1, focus));
        assert_eq!(back.image_idx, None);
    }
    // The caret moves right with the text before it, and down with the paragraphs of a cell.
    let x = |focus, caret| layout.caret_in_pages(focus, caret, &doc.blocks).unwrap();
    assert!(x(Focus::Paragraph(1), 9).sheet_x_px > x(Focus::Paragraph(1), 0).sheet_x_px);
    assert!(x(cell(1, 1), 0).sheet_y_px > x(cell(1, 0), 0).sheet_y_px);
    assert!(x(cell(1, 0), 0).sheet_x_px > 96 + 301);
}

#[test]
fn endnotes_follow_the_body_and_all_markup_shows_deleted_text() {
    let deleted = r#"<w:del w:id="7" w:author="a" w:date="2026-01-01T00:00:00Z"><w:r><w:delText xml:space="preserve">gone </w:delText></w:r></w:del>"#;
    let body = format!(
        r#"<w:p><w:r><w:t xml:space="preserve">kept </w:t></w:r>{deleted}<w:r><w:t>text</w:t></w:r><w:r><w:endnoteReference w:id="1"/></w:r></w:p><w:sectPr>{A4}</w:sectPr>"#
    );
    let note = r#"<w:endnote w:id="1"><w:p><w:r><w:endnoteRef/></w:r><w:r><w:t xml:space="preserve"> 미주</w:t></w:r></w:p></w:endnote>"#;
    let endnotes = format!("{HEAD}<w:endnotes {W}>{note}</w:endnotes>");
    let docx = doc(&body, &[("endnotes.xml", endnotes)]);
    let (mut doc, clean) = paged(&docx, 600.0);

    let page = &clean.pages[0];
    let body_end = page.slices[0].y_px + page.slices[0].h_px;
    assert_eq!(page.footnote_rule_y_px, Some(body_end));
    let note = &page.footnotes[0];
    assert_eq!(
        (note.kind, note.id, note.continued),
        (NoteKind::Endnote, 1, false)
    );
    assert_eq!(note.rect_px.1, body_end + FOOTNOTE_RULE_GAP_PX);
    assert_eq!(runs_text(&note.paragraphs[0].runs), "1 미주");
    assert_eq!(clean.paras[&0].text, "kept text");

    let marked = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::All);
    assert_eq!(marked.paras[&0].text, "kept gone text");
    // The caret after "kept " stands after the deleted text that follows it.
    let x = |layout: &PageLayout, caret| {
        let at = layout.caret_in_pages(Focus::Paragraph(0), caret, &doc.blocks);
        at.unwrap().sheet_x_px
    };
    assert_eq!(x(&marked, 0), x(&clean, 0));
    assert!(x(&marked, 5) > x(&clean, 5));
    assert!(x(&marked, 9) > x(&clean, 9));
}
