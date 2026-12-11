//! v0.11.2 F2.2: the inline images of a header or footer painted on the PNG and in the PDF from
//! the story's own relationships, and the room each page keeps for the header and footer it shows.

use std::{fs, io::Cursor, sync::Arc};

use bitefoundry_docx::{DocxDocument, HeaderFooterSlot, OpcConfig};
use cosmic_text::FontSystem;
use docx_cli::canvas::image::IMAGE_GAP;
use docx_cli::canvas::layout::{runs_text, CanvasDoc, MarkupView};
use docx_cli::canvas::paginate::{
    paginate, PageHeaderFooter, PageLayout, PageSheet, PageSliceKind,
};
use docx_cli::ops;

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const A4_SIZE: &str = r#"<w:pgSz w:w="11906" w:h="16838"/>"#;
/// A4 with one inch margins: 794 x 1123 px, of which 602 x 931 px from (96, 96) hold the body.
const A4: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
const BODY: (i32, i32, i32, i32) = (96, 96, 602, 931);
const BLUE: [u8; 4] = [0, 0, 255, 255];
const GREEN: [u8; 4] = [0, 160, 0, 255];
const ORANGE: [u8; 4] = [255, 128, 0, 255];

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

/// An opaque PNG of one colour.
fn png(size: (u32, u32), color: [u8; 4]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(size.0, size.1, image::Rgba(color))
        .write_to(&mut out, image::ImageFormat::Png)
        .unwrap();
    out.into_inner()
}

/// The relationships part that gives the picture of a story as its `rId1`.
fn picture_rels(target: &str) -> Vec<u8> {
    format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/image" Target="{target}"/></Relationships>"#).into_bytes()
}

/// A document whose body is `body` (its last `<w:sectPr>` included), with the XML parts `stories`
/// of `word/`, each related to the main part as `rId{10 + index}`, and the entries `raw` of `word/`
/// as they are. `picture` is the target of `rId1` of the main part. Written as an uncompressed zip.
fn package(
    body: &str,
    stories: &[(&str, String)],
    raw: &[(&str, Vec<u8>)],
    picture: Option<&str>,
) -> Vec<u8> {
    let (mut overrides, mut rels) = (String::new(), String::new());
    if let Some(target) = picture {
        rels += &format!(r#"<Relationship Id="rId1" Type="{REL}/image" Target="{target}"/>"#);
    }
    for (i, (name, _)) in stories.iter().enumerate() {
        let (stem, id) = (name.trim_end_matches(".xml"), i + 10);
        let kind = stem.trim_end_matches(|c: char| c.is_ascii_digit());
        overrides +=
            &format!(r#"<Override PartName="/word/{name}" ContentType="{CT}.{kind}+xml"/>"#);
        rels += &format!(r#"<Relationship Id="rId{id}" Type="{REL}/{kind}" Target="{name}"/>"#);
    }
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="{CT}.document.main+xml"/>{overrides}</Types>"#
    );
    let root = format!(
        r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
    );
    let rels = format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}">{rels}</Relationships>"#);
    let main = format!("{HEAD}<w:document {NS}><w:body>{body}</w:body></w:document>");
    let mut parts: Vec<(String, Vec<u8>)> = vec![
        ("[Content_Types].xml".to_string(), types.into_bytes()),
        ("_rels/.rels".to_string(), root.into_bytes()),
        (
            "word/_rels/document.xml.rels".to_string(),
            rels.into_bytes(),
        ),
        ("word/document.xml".to_string(), main.into_bytes()),
    ];
    for (name, xml) in stories {
        parts.push((format!("word/{name}"), xml.clone().into_bytes()));
    }
    for (name, bytes) in raw {
        parts.push((format!("word/{name}"), bytes.clone()));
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
    zip
}

fn run(text: &str) -> String {
    format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

fn para(inner: &str) -> String {
    format!("<w:p>{inner}</w:p>")
}

/// A paragraph that starts a page.
fn page_para(text: &str) -> String {
    format!(
        "<w:p><w:pPr><w:pageBreakBefore/></w:pPr>{}</w:p>",
        run(text)
    )
}

fn field(name: &str) -> String {
    format!(r#"<w:fldSimple w:instr=" {name} "><w:r><w:t>0</w:t></w:r></w:fldSimple>"#)
}

/// The inline picture `rId1` of its story, `w` x `h` px.
fn picture(w: u32, h: u32) -> String {
    let (cx, cy) = (w * 9525, h * 9525);
    format!(
        r#"<w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="{cx}" cy="{cy}"/><wp:docPr id="1" name="logo"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="1" name="logo.png"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="rId1"/></pic:blipFill><pic:spPr/></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r>"#
    )
}

fn hdr(inner: &str) -> String {
    format!("{HEAD}<w:hdr {NS}>{inner}</w:hdr>")
}

fn ftr(inner: &str) -> String {
    format!("{HEAD}<w:ftr {NS}>{inner}</w:ftr>")
}

/// References to the stories `rId{id}` of a section, as `(header or footer, slot, id)`.
fn refs(all: &[(&str, &str, usize)]) -> String {
    let one = |(kind, slot, id): &(&str, &str, usize)| {
        format!(r#"<w:{kind}Reference w:type="{slot}" r:id="rId{id}"/>"#)
    };
    all.iter().map(one).collect()
}

fn paged(package: &[u8]) -> PageLayout {
    let docx = DocxDocument::from_bytes(package.to_vec(), OpcConfig::default()).unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.0);
    paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup)
}

fn story_text(story: &PageHeaderFooter) -> String {
    let texts = story.paragraphs().map(|p| runs_text(&p.runs));
    texts.collect::<Vec<String>>().join("|")
}

/// Sheet rect of each image of `story`.
fn story_images(story: &PageHeaderFooter) -> Vec<(i32, i32, i32, i32)> {
    let (x, y) = (story.rect_px.0, story.rect_px.1);
    let paras = story.paragraphs();
    paras
        .flat_map(|p| {
            let at = move |r: (i32, i32, i32, i32)| (x + r.0, y + p.y_offset_px + r.1, r.2, r.3);
            p.images.iter().map(move |i| at(i.rect))
        })
        .collect()
}

fn bottom(story: &PageHeaderFooter) -> i32 {
    story.rect_px.1 + story.rect_px.3
}

/// Top of the first body slice of `page` and bottom of its last.
fn body_span(page: &PageSheet) -> (i32, i32) {
    let tops = page.slices.iter().map(|s| s.y_px);
    let bottoms = page.slices.iter().map(|s| s.y_px + s.h_px);
    (tops.min().unwrap(), bottoms.max().unwrap())
}

/// A header and a footer that are a logo alone, and a body picture: all three are `rId1` of
/// their own part. The header shows its logo twice, at two sizes.
fn logos() -> Vec<u8> {
    let header = hdr(&[para(&picture(100, 33)), para(&picture(50, 50))].concat());
    let footer = ftr(&para(&picture(60, 20)));
    let body = [
        para(&picture(80, 40)),
        para(&run("Body text")),
        page_para("Second page"),
        format!(
            "<w:sectPr>{}{A4}</w:sectPr>",
            refs(&[("header", "default", 10), ("footer", "default", 11)])
        ),
    ];
    package(
        &body.concat(),
        &[("header1.xml", header), ("footer1.xml", footer)],
        &[
            ("_rels/header1.xml.rels", picture_rels("media/blue.png")),
            ("_rels/footer1.xml.rels", picture_rels("media/green.png")),
            ("media/blue.png", png((5, 3), BLUE)),
            ("media/green.png", png((7, 2), GREEN)),
            ("media/orange.png", png((9, 4), ORANGE)),
        ],
        Some("media/orange.png"),
    )
}

#[test]
fn story_logos_are_laid_out_from_their_own_part_and_share_one_decoded_picture() {
    let layout = paged(&logos());
    assert_eq!(layout.pages.len(), 2);
    let page = &layout.pages[0];
    let (header, footer) = (page.header.as_ref().unwrap(), page.footer.as_ref().unwrap());
    // A paragraph of a logo alone has no empty text line above the logo.
    assert_eq!(story_images(header), [(96, 48, 100, 33), (96, 81, 50, 50)]);
    assert_eq!(header.rect_px, (96, 48, 602, 83));
    assert_eq!(story_images(footer), [(96, 1055, 60, 20)]);
    // The body starts below the header, which is taller than the top margin.
    assert_eq!(page.content_rect_px, (96, 131, 602, 896));
    assert_eq!(body_span(page).0, 131);

    let pixels = |page: &PageSheet| {
        let paras = page.header.as_ref().unwrap().paragraphs();
        let images = paras.flat_map(|p| &p.images);
        images
            .map(|i| i.pixels.clone().unwrap())
            .collect::<Vec<_>>()
    };
    let (first, second) = (pixels(page), pixels(&layout.pages[1]));
    assert_eq!((first[0].width, first[0].height), (5, 3));
    assert!(first.iter().all(|p| p.rgba[..4] == BLUE));
    // Both sizes on both pages are one decoded picture.
    assert!(first
        .iter()
        .chain(&second)
        .all(|p| Arc::ptr_eq(p, &first[0])));
    let footer = &footer.paragraphs().next().unwrap().images[0];
    assert_eq!(footer.pixels.as_ref().unwrap().rgba[..4], GREEN);
}

#[test]
fn story_logos_keep_their_colours_in_the_png_and_are_three_pictures_in_the_pdf() {
    let dir = tempfile::tempdir().unwrap();
    let doc = dir.path().join("logos.docx");
    fs::write(&doc, logos()).unwrap();
    let layout = paged(&logos());

    let out = dir.path().join("pages");
    ops::render_pages(&doc, &out, None, MarkupView::NoMarkup).unwrap();
    for (nth, page) in layout.pages.iter().enumerate() {
        let shot = image::open(out.join(format!("page-{:03}.png", nth + 1))).unwrap();
        let shot = shot.to_rgba8();
        let filled = |rect: (i32, i32, i32, i32), color: [u8; 4]| {
            let (x, y, w, h) = rect;
            // Every corner and the middle: the picture is not washed out or clipped.
            for (px, py) in [(x, y), (x + w - 1, y + h - 1), (x + w / 2, y + h / 2)] {
                assert_eq!(shot.get_pixel(px as u32, py as u32).0, color, "{rect:?}");
            }
        };
        let header = story_images(page.header.as_ref().unwrap());
        assert_eq!(header.len(), 2);
        header.iter().for_each(|rect| filled(*rect, BLUE));
        filled(story_images(page.footer.as_ref().unwrap())[0], GREEN);
        // Right of the smaller header logo the paper shows.
        assert_eq!(shot.get_pixel(96 + 60, 100).0, [255, 255, 255, 255]);
    }
    // The body picture is the main part's `rId1`, not the header's.
    let page = &layout.pages[0];
    let slice = &page.slices[0];
    let PageSliceKind::Paragraph {
        block_idx,
        src_y_px,
        ..
    } = &slice.kind
    else {
        panic!("{:?}", slice.kind);
    };
    let rect = layout.paras[block_idx].image_rects[0];
    assert_eq!((rect.2, rect.3), (80, 40));
    let at = (
        slice.x_px + rect.0 + 40,
        slice.y_px - src_y_px + rect.1 + 20,
    );
    let shot = image::open(out.join("page-001.png")).unwrap().to_rgba8();
    assert_eq!(shot.get_pixel(at.0 as u32, at.1 as u32).0, ORANGE);

    let pdf = dir.path().join("logos.pdf");
    ops::export_pdf(&doc, &pdf).unwrap();
    let pdf = String::from_utf8_lossy(&fs::read(&pdf).unwrap()).into_owned();
    // The size of each embedded picture: one each of the header, the footer and the body.
    let number = |key: &str, from: usize| {
        let at = from + pdf[from..].find(key)? + key.len();
        let digits = pdf[at..].trim_start();
        let end = digits.find(|c: char| !c.is_ascii_digit())?;
        digits[..end].parse::<u32>().ok()
    };
    let mut sizes: Vec<(u32, u32)> = pdf
        .match_indices("/Subtype/Image")
        .filter_map(|(at, _)| {
            let start = pdf[..at].rfind("<<")?;
            Some((number("/Width", start)?, number("/Height", start)?))
        })
        .collect();
    sizes.sort_unstable();
    sizes.dedup();
    assert_eq!(sizes, [(5, 3), (7, 2), (9, 4)]);
}

/// A section of `margins` (the attributes of its `<w:pgMar>`) with `sect` before them.
fn sect(sect: &str, margins: &str) -> String {
    format!(
        r#"<w:sectPr>{sect}{A4_SIZE}<w:pgMar {margins} w:right="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#
    )
}

/// Entries of `word/` by name.
type RawParts = Vec<(String, Vec<u8>)>;

/// A header or footer part `name` that is a 100 x 200 px picture under a line of text, taller
/// than a one inch margin, and the entries that give it the picture.
fn letterhead(name: &'static str, text: &str) -> ((&'static str, String), RawParts) {
    let inner = para(&[run(text), picture(100, 200)].concat());
    let story = if name.starts_with("footer") {
        ftr(&inner)
    } else {
        hdr(&inner)
    };
    let raw = vec![
        (format!("_rels/{name}.rels"), picture_rels("media/blue.png")),
        ("media/blue.png".to_string(), png((5, 3), BLUE)),
    ];
    ((name, story), raw)
}

fn raw_parts(raw: &[(String, Vec<u8>)]) -> Vec<(&str, Vec<u8>)> {
    raw.iter().map(|(n, b)| (n.as_str(), b.clone())).collect()
}

#[test]
fn a_tall_first_page_header_takes_room_on_its_own_page_alone() {
    let (first, raw) = letterhead("header1.xml", "Letterhead");
    let stories = [
        first,
        ("header2.xml", hdr(&para(&run("even")))),
        ("header3.xml", hdr(&para(&run("default")))),
        (
            "settings.xml",
            format!(
                r#"{HEAD}<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:evenAndOddHeaders/></w:settings>"#
            ),
        ),
    ];
    let lines: String = (0..150).map(|i| para(&run(&format!("line {i}")))).collect();
    let slots = refs(&[
        ("header", "first", 10),
        ("header", "even", 11),
        ("header", "default", 12),
    ]);
    let body = format!("{lines}<w:sectPr>{slots}<w:titlePg/>{A4}</w:sectPr>");
    let layout = paged(&package(&body, &stories, &raw_parts(&raw), None));
    assert!(layout.pages.len() >= 3);

    let slot = |page: &PageSheet| page.header.as_ref().unwrap().slot;
    let seen: Vec<HeaderFooterSlot> = layout.pages[..3].iter().map(slot).collect();
    assert_eq!(
        seen,
        [
            HeaderFooterSlot::First,
            HeaderFooterSlot::Even,
            HeaderFooterSlot::Default
        ]
    );
    // The first page: the body starts where the letterhead ends, and ends at the bottom margin.
    let page = &layout.pages[0];
    let header = page.header.as_ref().unwrap();
    let para = header.paragraphs().next().unwrap();
    // The picture stands below the text of its paragraph.
    let picture = para.images[0].rect;
    assert!(picture.1 > IMAGE_GAP, "{picture:?}");
    assert_eq!(para.height_px, picture.1 + 200);
    let top = bottom(header);
    assert_eq!(top, 48 + para.height_px);
    assert!(top > 96 + 150, "{top}");
    assert_eq!(page.content_rect_px, (96, top, 602, 1123 - top - 96));
    let (from, to) = body_span(page);
    assert_eq!(from, top);
    assert!(to <= 1027, "{to}");
    // The pages after it have the whole body box again, and fill it.
    for page in &layout.pages[1..3] {
        assert_eq!(page.content_rect_px, BODY);
        let (from, to) = body_span(page);
        assert_eq!(from, 96);
        assert!((1027 - 40..=1027).contains(&to), "{to}");
    }
    // A line each: the first page holds fewer of them.
    let lines: Vec<usize> = layout.pages[..3].iter().map(|p| p.slices.len()).collect();
    assert!(lines[0] + 5 < lines[1] && lines[1] == lines[2], "{lines:?}");
}

#[test]
fn a_restarted_first_page_and_a_footer_above_footnotes_take_their_room() {
    // A second section that starts at page 5 with a letterhead on its first page.
    let (first, raw) = letterhead("header1.xml", "Part two");
    let stories = [
        first,
        (
            "header2.xml",
            hdr(&para(&[run("p"), field("PAGE")].concat())),
        ),
    ];
    let slots = refs(&[("header", "first", 10), ("header", "default", 11)]);
    let body = [
        format!(
            "<w:p><w:pPr><w:sectPr>{A4}</w:sectPr></w:pPr>{}</w:p>",
            run("one")
        ),
        para(&run("five")),
        page_para("six"),
        format!(r#"<w:sectPr>{slots}<w:titlePg/>{A4}<w:pgNumType w:start="5"/></w:sectPr>"#),
    ];
    let layout = paged(&package(&body.concat(), &stories, &raw_parts(&raw), None));
    let nums: Vec<u32> = layout.pages.iter().map(|p| p.display_page_num).collect();
    assert_eq!(nums, [1, 5, 6]);
    assert!(layout.pages[0].header.is_none());
    assert_eq!(layout.pages[0].content_rect_px, BODY);
    let page = &layout.pages[1];
    let header = page.header.as_ref().unwrap();
    assert_eq!(header.slot, HeaderFooterSlot::First);
    assert!(bottom(header) > 96);
    assert_eq!(page.content_rect_px.1, bottom(header));
    assert_eq!(body_span(page).0, bottom(header));
    let page = &layout.pages[2];
    assert_eq!(story_text(page.header.as_ref().unwrap()), "p6");
    assert_eq!(page.content_rect_px, BODY);

    // A footer taller than the bottom margin: the footnotes stand on it, not in it.
    let (footer, raw) = letterhead("footer1.xml", "Footer");
    let note = format!(
        r#"{HEAD}<w:footnotes {NS}><w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote><w:footnote w:type="continuationSeparator" w:id="0"><w:p><w:r><w:continuationSeparator/></w:r></w:p></w:footnote><w:footnote w:id="1"><w:p><w:r><w:footnoteRef/></w:r>{}</w:p></w:footnote></w:footnotes>"#,
        run(" a note")
    );
    let body = [
        para(
            &[
                run("Noted"),
                r#"<w:r><w:footnoteReference w:id="1"/></w:r>"#.to_string(),
            ]
            .concat(),
        ),
        format!(
            "<w:sectPr>{}{A4}</w:sectPr>",
            refs(&[("footer", "default", 10)])
        ),
    ];
    let stories = [footer, ("footnotes.xml", note)];
    let layout = paged(&package(&body.concat(), &stories, &raw_parts(&raw), None));
    let page = &layout.pages[0];
    let footer = page.footer.as_ref().unwrap();
    assert_eq!(bottom(footer), 1123 - 48);
    assert!(footer.rect_px.3 > 200);
    let (_, top, _, h) = page.content_rect_px;
    assert_eq!((top, top + h), (96, footer.rect_px.1));
    let note = &page.footnotes[0];
    assert_eq!(note.rect_px.1 + note.rect_px.3, footer.rect_px.1);
}

#[test]
fn a_negative_margin_is_kept_and_a_zero_margin_makes_room() {
    let (header, mut all) = letterhead("header1.xml", "Letterhead");
    let (footer, more) = letterhead("footer1.xml", "Footer");
    // The picture itself is in the package once.
    all.push(more[0].clone());
    let slots = refs(&[("header", "default", 10), ("footer", "default", 11)]);
    let build = |margins: &str| {
        let body = [para(&run("Body")), sect(&slots, margins)].concat();
        let stories = [header.clone(), footer.clone()];
        paged(&package(&body, &stories, &raw_parts(&all), None))
    };

    // Margins written below zero hold the body where they say, under the stories.
    let fixed = build(r#"w:top="-1440" w:bottom="-1440""#);
    let page = &fixed.pages[0];
    assert_eq!(page.content_rect_px, BODY);
    assert_eq!(body_span(page).0, 96);
    assert!(bottom(page.header.as_ref().unwrap()) > 96);
    assert!(page.footer.as_ref().unwrap().rect_px.1 < 1027);

    // Margins of zero are not: the body starts below the header and ends above the footer.
    let flexible = build(r#"w:top="0" w:bottom="0""#);
    let page = &flexible.pages[0];
    let (header, footer) = (page.header.as_ref().unwrap(), page.footer.as_ref().unwrap());
    let (_, top, _, h) = page.content_rect_px;
    assert_eq!((top, top + h), (bottom(header), footer.rect_px.1));
    assert_eq!(body_span(page).0, bottom(header));
    assert!(top > 248, "{top}");
}

#[test]
fn a_header_that_grows_with_the_page_count_keeps_its_room_on_every_page() {
    // Thirty page counts on a narrow page: with two digits each they take more lines than with
    // one, the count there is while the first pages are filled.
    let counts: String = (0..30)
        .map(|_| [field("NUMPAGES"), run(" ")].concat())
        .collect();
    let header = hdr(&para(&[field("PAGE"), run(": "), counts].concat()));
    let pages: String = (1..=12).map(|i| page_para(&format!("page {i}"))).collect();
    let body = format!(
        r#"{pages}<w:sectPr>{}<w:pgSz w:w="3000" w:h="16838"/><w:pgMar w:top="400" w:right="600" w:bottom="1440" w:left="600" w:header="200" w:footer="720" w:gutter="0"/></w:sectPr>"#,
        refs(&[("header", "default", 10)])
    );
    let layout = paged(&package(&body, &[("header1.xml", header)], &[], None));
    assert_eq!(layout.pages.len(), 12);
    for (nth, page) in layout.pages.iter().enumerate() {
        let header = page.header.as_ref().unwrap();
        let text = story_text(header);
        assert!(text.starts_with(&format!("{}: 12 12 ", nth + 1)), "{text}");
        // The body starts where the header that is painted ends.
        assert_eq!(page.content_rect_px.1, bottom(header), "page {}", nth + 1);
        assert_eq!(body_span(page).0, bottom(header), "page {}", nth + 1);
    }
}
