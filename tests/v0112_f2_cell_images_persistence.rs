//! v0.11.2 F2.3a: the inline images of table cells. They are shown from the file's own media,
//! stay in the file through text saves, paragraph joins and the undo of a deleted row, break
//! between pages before a picture or are cropped where a page ends, and are drawn once for each
//! place they show in the PNG and in the PDF.

use std::path::{Path, PathBuf};
use std::{fs, io::Cursor};

use bitefoundry_docx::{BodyBlock, DocxDocument, InlineSegment, OpcConfig};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use cosmic_text::{FontSystem, SwashCache};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::image::ImageItem;
use docx_cli::canvas::layout::{diff_to_edits, CanvasDoc, Focus, MarkupView};
use docx_cli::canvas::paginate::{
    paginate, PageLayout, PageSliceKind, PaginatedCellPara, CELL_PAD_X_PX,
};
use docx_cli::canvas::render::paint_canvas;
use docx_cli::canvas::table::TableBlock;
use docx_cli::canvas::{CanvasApp, CanvasLaunch, Prompt};
use docx_cli::ops;
use image::RgbaImage;

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture""#;
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const RELS_NS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const CT: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
/// A4 with one inch margins: 794 x 1123 px, of which 602 x 931 px from (96, 96) hold the body.
const A4: &str = r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#;
const BODY: (i32, i32, i32, i32) = (96, 96, 602, 931);
const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const GREEN: [u8; 4] = [0, 160, 0, 255];
const ORANGE: [u8; 4] = [255, 128, 0, 255];
const PAPER: [u8; 4] = [255, 255, 255, 255];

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

/// An opaque PNG, 4 x 4 px: its upper half of colour `top`, its lower half of colour `bottom`.
fn png(top: [u8; 4], bottom: [u8; 4]) -> Vec<u8> {
    let pixels = RgbaImage::from_fn(4, 4, |_, y| image::Rgba(if y < 2 { top } else { bottom }));
    let mut out = Cursor::new(Vec::new());
    pixels.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}

fn plain(color: [u8; 4]) -> Vec<u8> {
    png(color, color)
}

/// A document whose body is `body` on A4 pages; `media[i]` is the picture `rId{i + 1}` of the main
/// part. Written as an uncompressed zip.
fn package(body: &str, media: &[Vec<u8>]) -> Vec<u8> {
    let rels: String = (1..=media.len())
        .map(|i| {
            format!(r#"<Relationship Id="rId{i}" Type="{REL}/image" Target="media/image{i}.png"/>"#)
        })
        .collect();
    let types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="{CT}.document.main+xml"/></Types>"#
    );
    let root = format!(
        r#"{HEAD}<Relationships xmlns="{RELS_NS}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
    );
    let rels = format!(r#"{HEAD}<Relationships xmlns="{RELS_NS}">{rels}</Relationships>"#);
    let main = format!("{HEAD}<w:document {NS}><w:body>{body}{A4}</w:body></w:document>");
    let mut parts: Vec<(String, Vec<u8>)> = vec![
        ("[Content_Types].xml".to_string(), types.into_bytes()),
        ("_rels/.rels".to_string(), root.into_bytes()),
        (
            "word/_rels/document.xml.rels".to_string(),
            rels.into_bytes(),
        ),
        ("word/document.xml".to_string(), main.into_bytes()),
    ];
    for (i, bytes) in media.iter().enumerate() {
        parts.push((format!("word/media/image{}.png", i + 1), bytes.clone()));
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

fn opened(package: &[u8]) -> DocxDocument {
    DocxDocument::from_bytes(package.to_vec(), OpcConfig::default()).unwrap()
}

fn run(text: &str) -> String {
    format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

fn para(inner: &str) -> String {
    format!("<w:p>{inner}</w:p>")
}

const GRAPHIC: &str = r#"<a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="1" name="pic.png"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="rIdN"/></pic:blipFill><pic:spPr/></pic:pic></a:graphicData></a:graphic>"#;

/// The inline picture `rId{id}`, `w` x `h` px.
fn picture(id: usize, w: u32, h: u32) -> String {
    let (cx, cy) = (w * 9525, h * 9525);
    let graphic = GRAPHIC.replace("rIdN", &format!("rId{id}"));
    format!(
        r#"<w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="{cx}" cy="{cy}"/><wp:docPr id="{id}" name="pic"/>{graphic}</wp:inline></w:drawing></w:r>"#
    )
}

/// The picture `rId{id}` floating over the text at the top-left of its column, `w` x `h` px.
fn floating(id: usize, w: u32, h: u32) -> String {
    let (cx, cy) = (w * 9525, h * 9525);
    let graphic = GRAPHIC.replace("rIdN", &format!("rId{id}"));
    format!(
        r#"<w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1"><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH><wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV><wp:extent cx="{cx}" cy="{cy}"/><wp:wrapNone/><wp:docPr id="{id}" name="pic"/>{graphic}</wp:anchor></w:drawing></w:r>"#
    )
}

fn cell(inner: &str) -> String {
    format!("<w:tc><w:tcPr><w:tcW w:w=\"0\" w:type=\"auto\"/></w:tcPr>{inner}</w:tc>")
}

fn row(cells: &[String]) -> String {
    format!("<w:tr>{}</w:tr>", cells.concat())
}

/// A row that repeats at the top of every page of its table.
fn header_row(cells: &[String]) -> String {
    format!(
        "<w:tr><w:trPr><w:tblHeader/></w:trPr>{}</w:tr>",
        cells.concat()
    )
}

/// A table of `cols` equal columns that fills the text width.
fn table(cols: usize, rows: &[String]) -> String {
    let grid: String = (0..cols)
        .map(|_| format!(r#"<w:gridCol w:w="{}"/>"#, 9000 / cols))
        .collect();
    format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="5000" w:type="pct"/></w:tblPr><w:tblGrid>{grid}</w:tblGrid>{}</w:tbl>"#,
        rows.concat()
    )
}

/// A drawing of a file: the paragraph that owns it, its media part, its extent in EMU and the
/// bytes of that part.
type Drawing = (String, Option<String>, (u64, u64), Vec<u8>);

/// Every drawing of `docx`, those of its tables and of the tables nested in them too.
fn drawings(docx: &DocxDocument) -> Vec<Drawing> {
    fn walk(docx: &DocxDocument, blocks: &[BodyBlock], out: &mut Vec<Drawing>) {
        for block in blocks {
            match block {
                BodyBlock::Paragraph(p) => {
                    for seg in &p.segments {
                        let InlineSegment::Image {
                            part_path,
                            width_emu,
                            height_emu,
                            ..
                        } = seg
                        else {
                            continue;
                        };
                        let bytes = part_path
                            .as_deref()
                            .map(|part| docx.read_part_bytes(part).unwrap());
                        out.push((
                            p.path.clone(),
                            part_path.clone(),
                            (*width_emu, *height_emu),
                            bytes.unwrap_or_default(),
                        ));
                    }
                }
                BodyBlock::Table(t) => {
                    let cells = t.rows.iter().flat_map(|row| &row.cells);
                    cells.for_each(|cell| walk(docx, &cell.blocks, out));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(docx, docx.blocks(), &mut out);
    out
}

// ---- the canvas -------------------------------------------------------------------------------

/// `package` written to `dir` and opened from there in the canvas.
fn on_disk(dir: &Path, package: &[u8]) -> (CanvasApp, PathBuf) {
    let path = dir.join("doc.docx");
    fs::write(&path, package).unwrap();
    let launch = CanvasLaunch {
        path: Some(path.clone()),
        author: "tester".to_string(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Sixel,
            cell_px: (10, 20),
            cell_px_exact: true,
        },
        pending_edits: Vec::new(),
        hangul_mode: false,
        dirty: false,
        view_state: Some(docx_cli::canvas::CanvasViewState {
            view_mode: docx_cli::canvas::ViewMode::Continuous,
            ..Default::default()
        }),
    };
    let app = CanvasApp::new(DocxDocument::open(&path).unwrap(), launch, (110, 32));
    (app, path)
}

fn press(app: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
}

fn type_str(app: &mut CanvasApp, text: &str) {
    for ch in text.chars() {
        press(app, KeyCode::Char(ch), NONE);
    }
}

/// `Alt+T` in a cell, then the key of the menu.
fn table_key(app: &mut CanvasApp, key: char) {
    press(app, KeyCode::Char('t'), ALT);
    assert_eq!(app.prompt, Some(Prompt::TableAction));
    press(app, KeyCode::Char(key), NONE);
}

/// Clicks into paragraph `para` of cell `(row, col)` of the table, block 1.
fn click_cell(app: &mut CanvasApp, row: usize, col: usize, para: usize) {
    let at = Focus::Cell {
        block: 1,
        row,
        col,
        para,
    };
    let p = app.doc.para_at(at).unwrap();
    let (x, y) = (p.x_left, p.y_top);
    // A terminal cell is 20 px tall: the one that shows the top of a paragraph may start in
    // the paragraph above it, and then the cell below is clicked.
    for dy in [3, 19] {
        let (column, line) = app.vt.doc_to_cell(x, y + dy).unwrap();
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            app.handle_mouse(MouseEvent {
                kind,
                column,
                row: line,
                modifiers: NONE,
            });
        }
        if app.focus() == at {
            return;
        }
    }
    panic!("{:?} is not {at:?}", app.focus());
}

/// Pixels of `color` on the canvas.
fn painted(app: &mut CanvasApp, color: [u8; 4]) -> usize {
    let (vt, focus) = (app.vt, app.focus());
    let (mut swash, mut rgba) = (SwashCache::new(), Vec::new());
    paint_canvas(&mut app.doc, &mut swash, &vt, focus, false, &mut rgba);
    let pixels = rgba.as_chunks::<4>().0.iter();
    pixels.filter(|px| **px == color).count()
}

fn the_table(app: &CanvasApp) -> &TableBlock {
    app.doc.table(1).unwrap()
}

/// The images of paragraph `para` of cell `(row, col)`.
fn cell_images(table: &TableBlock, (row, col, para): (usize, usize, usize)) -> &[ImageItem] {
    &table.rows[row].cells[col].paras[para].images
}

fn color_of(image: &ImageItem) -> [u8; 4] {
    let pixels = image.pixels.as_ref().expect("the image is decoded");
    pixels.rgba[..4].try_into().unwrap()
}

fn save(app: &mut CanvasApp, path: &Path) -> DocxDocument {
    app.save(path.to_path_buf());
    assert_eq!(app.status, "Saved");
    DocxDocument::open(path).unwrap()
}

/// "intro", a table and "outro". The table: a caption with a red picture beside an empty
/// paragraph over an orange one; a blue picture beside a nested table that holds a green one;
/// "tail" over a second, smaller place of the red picture beside "end".
fn album() -> Vec<u8> {
    let nested = table(1, &[row(&[cell(&para(&picture(4, 40, 30)))])]);
    let rows = [
        row(&[
            cell(&para(&[run("caption"), picture(1, 40, 30)].concat())),
            cell(&[para(""), para(&picture(2, 40, 30))].concat()),
        ]),
        row(&[
            cell(&para(&picture(3, 40, 30))),
            cell(&[nested, para("")].concat()),
        ]),
        row(&[
            cell(&[para(&run("tail")), para(&picture(1, 30, 45))].concat()),
            cell(&para(&run("end"))),
        ]),
    ];
    // Leave the two-pixel focus border outside the pictures even after a join or undo.
    let margins = r#"<w:tblCellMar><w:top w:w="30" w:type="dxa"/><w:bottom w:w="30" w:type="dxa"/></w:tblCellMar>"#;
    let album = table(2, &rows).replacen("</w:tblPr>", &format!("{margins}</w:tblPr>"), 1);
    let body = [para(&run("intro")), album, para(&run("outro"))];
    let media = [plain(RED), plain(ORANGE), plain(BLUE), plain(GREEN)];
    package(&body.concat(), &media)
}

const T: &str = "/body/tbl[1]";

#[test]
fn cell_drawings_are_shown_and_stay_in_the_file_through_text_saves_and_joins() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = on_disk(dir.path(), &album());
    let original = drawings(app.docx());
    let owners: Vec<&str> = original.iter().map(|d| d.0.as_str()).collect();
    assert_eq!(
        owners,
        [
            format!("{T}/tr[1]/tc[1]/p[1]"),
            format!("{T}/tr[1]/tc[2]/p[2]"),
            format!("{T}/tr[2]/tc[1]/p[1]"),
            format!("{T}/tr[2]/tc[2]/tbl[1]/tr[1]/tc[1]/p[1]"),
            format!("{T}/tr[3]/tc[1]/p[2]"),
        ]
    );
    assert_eq!(original[4].2, (30 * 9525, 45 * 9525));
    assert_eq!(original[2].3, plain(BLUE));

    // Opening changes nothing, and every picture is on the canvas at its own size.
    assert_eq!(diff_to_edits(&app.baseline, &app.doc), []);
    let table = the_table(&app);
    let shown = [(0, 0, 0), (0, 1, 1), (1, 0, 0), (2, 0, 1)].map(|at| {
        let [image] = cell_images(table, at) else {
            panic!("{at:?}");
        };
        (color_of(image), image.rect.2, image.rect.3)
    });
    assert_eq!(
        shown,
        [
            (RED, 40, 30),
            (ORANGE, 40, 30),
            (BLUE, 40, 30),
            (RED, 30, 45)
        ]
    );
    // A paragraph of a picture alone has no empty line above the picture.
    assert_eq!(cell_images(table, (1, 0, 0))[0].rect.1, 0);
    assert!(cell_images(table, (0, 0, 0))[0].rect.1 > 0);
    // Both places of the red picture are one decoded picture.
    let red = |at| cell_images(table, at)[0].pixels.clone().unwrap();
    assert!(std::sync::Arc::ptr_eq(&red((0, 0, 0)), &red((2, 0, 1))));
    let nested = &table.rows[1].cells[1].nested_tables[0];
    assert_eq!(color_of(&cell_images(nested, (0, 0, 0))[0]), GREEN);
    for color in [RED, ORANGE, BLUE, GREEN] {
        assert!(painted(&mut app, color) >= 40 * 30, "{color:?}");
    }

    // Text typed in the body leaves the drawings as they are.
    type_str(&mut app, "an ");
    assert_eq!(drawings(&save(&mut app, &path)), original);

    // Text typed in the paragraph of a drawing keeps the drawing in that paragraph.
    click_cell(&mut app, 0, 0, 0);
    type_str(&mut app, "new ");
    let saved = save(&mut app, &path);
    assert_eq!(drawings(&saved), original);
    let table = the_table(&app);
    assert_eq!(table.rows[0].cells[0].paras[0].text(), "new caption");
    assert_eq!(color_of(&cell_images(table, (0, 0, 0))[0]), RED);

    // Backspace before a picture below an empty paragraph removes the empty one.
    click_cell(&mut app, 0, 1, 1);
    press(&mut app, KeyCode::Backspace, NONE);
    let table = the_table(&app);
    assert_eq!(table.rows[0].cells[1].paras.len(), 1);
    assert_eq!(color_of(&cell_images(table, (0, 1, 0))[0]), ORANGE);
    let mut joined = original.clone();
    joined[1].0 = format!("{T}/tr[1]/tc[2]/p[1]");
    assert_eq!(drawings(&save(&mut app, &path)), joined);
    assert!(painted(&mut app, ORANGE) >= 40 * 30);

    // Delete at the end of text above a picture joins nothing: the picture keeps its paragraph.
    click_cell(&mut app, 2, 0, 0);
    press(&mut app, KeyCode::End, NONE);
    press(&mut app, KeyCode::Delete, NONE);
    click_cell(&mut app, 2, 0, 1);
    press(&mut app, KeyCode::Backspace, NONE);
    let table = the_table(&app);
    assert_eq!(table.rows[2].cells[0].paras.len(), 2);
    assert_eq!(cell_images(table, (2, 0, 1)).len(), 1);
    assert_eq!(drawings(&save(&mut app, &path)), joined);
}

#[test]
fn a_deleted_row_of_drawings_comes_back_with_undo_before_and_after_a_save() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = on_disk(dir.path(), &album());
    let original = drawings(app.docx());
    // Without its second row the table holds the third one as its second.
    let mut left: Vec<Drawing> = [0, 1, 4].iter().map(|&i| original[i].clone()).collect();
    left[2].0 = format!("{T}/tr[2]/tc[1]/p[2]");
    // The row is back with its pictures, the one in the nested table too.
    let whole = |app: &mut CanvasApp| {
        let table = the_table(app);
        assert_eq!(table.rows.len(), 3);
        assert_eq!(color_of(&cell_images(table, (1, 0, 0))[0]), BLUE);
        let nested = &table.rows[1].cells[1].nested_tables[0];
        assert_eq!(color_of(&cell_images(nested, (0, 0, 0))[0]), GREEN);
        for color in [RED, ORANGE, BLUE, GREEN] {
            assert!(painted(app, color) >= 40 * 30, "{color:?}");
        }
    };

    // Deleted and brought back before any save.
    click_cell(&mut app, 1, 0, 0);
    table_key(&mut app, 'd');
    assert_eq!(the_table(&app).rows.len(), 2);
    assert_eq!(drawings(app.docx()), left);
    assert_eq!((painted(&mut app, BLUE), painted(&mut app, GREEN)), (0, 0));
    press(&mut app, KeyCode::Char('z'), CTRL);
    whole(&mut app);
    assert_eq!(drawings(&save(&mut app, &path)), original);

    // Deleted, saved, and brought back after that save.
    click_cell(&mut app, 1, 0, 0);
    table_key(&mut app, 'd');
    assert_eq!(drawings(&save(&mut app, &path)), left);
    press(&mut app, KeyCode::Char('z'), CTRL);
    whole(&mut app);
    assert_eq!(drawings(&save(&mut app, &path)), original);
    // Redo deletes the row in the file again.
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(the_table(&app).rows.len(), 2);
    assert_eq!(drawings(&save(&mut app, &path)), left);
}

#[test]
fn a_reload_reads_each_picture_from_the_package_it_loads() {
    // Two files of one shape whose picture part has the same name and other bytes.
    let build = |color: [u8; 4]| {
        let body = table(1, &[row(&[cell(&para(&picture(1, 40, 30)))])]);
        opened(&package(&body, &[plain(color)]))
    };
    let (red, blue) = (build(RED), build(BLUE));
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &red, 600.0);
    let image = |doc: &CanvasDoc| cell_images(doc.table(0).unwrap(), (0, 0, 0))[0].clone();
    let before = image(&doc);
    assert_eq!(color_of(&before), RED);
    let (_, ids_kept) = doc.rebase(&blue);
    assert!(ids_kept);
    let after = image(&doc);
    assert_eq!((after.id, color_of(&after)), (before.id, BLUE));
    // The same bytes again are not decoded again.
    doc.rebase(&blue);
    let again = image(&doc).pixels.unwrap();
    assert!(std::sync::Arc::ptr_eq(&again, &after.pixels.unwrap()));
}

// ---- the pages --------------------------------------------------------------------------------

struct Huffman {
    count: [u16; 16],
    symbols: Vec<u16>,
}

fn huffman(lengths: &[u8]) -> Huffman {
    let mut count = [0u16; 16];
    for &len in lengths {
        count[usize::from(len)] += 1;
    }
    count[0] = 0;
    let mut symbols: Vec<u16> = (0..lengths.len() as u16).collect();
    symbols.retain(|&s| lengths[usize::from(s)] != 0);
    symbols.sort_by_key(|&s| lengths[usize::from(s)]);
    Huffman { count, symbols }
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn take(&mut self, n: usize) -> usize {
        let mut value = 0;
        for i in 0..n {
            value |= usize::from(self.data[self.pos / 8] >> (self.pos % 8) & 1) << i;
            self.pos += 1;
        }
        value
    }

    fn symbol(&mut self, codes: &Huffman) -> usize {
        let (mut code, mut first, mut index) = (0, 0, 0);
        for len in 1..16 {
            code |= self.take(1);
            let count = usize::from(codes.count[len]);
            if code < first + count {
                return usize::from(codes.symbols[index + code - first]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        panic!("not a Huffman code");
    }
}

/// Inflates a zlib stream (RFC 1950 / 1951): the tests have no decompressor to call.
fn inflate(zlib: &[u8]) -> Vec<u8> {
    const LENGTHS: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const DISTANCES: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut bits = Bits {
        data: &zlib[2..],
        pos: 0,
    };
    let mut out = Vec::new();
    loop {
        let last = bits.take(1) == 1;
        let (literals, distances) = match bits.take(2) {
            0 => {
                let at = bits.pos.div_ceil(8);
                let len = usize::from(u16::from_le_bytes([bits.data[at], bits.data[at + 1]]));
                out.extend(&bits.data[at + 4..at + 4 + len]);
                bits.pos = (at + 4 + len) * 8;
                if last {
                    return out;
                }
                continue;
            }
            1 => {
                let mut fixed = [8u8; 288];
                fixed[144..256].fill(9);
                fixed[256..280].fill(7);
                (huffman(&fixed), huffman(&[5; 30]))
            }
            _ => {
                let (literals, distances) = (bits.take(5) + 257, bits.take(5) + 1);
                let mut lengths = [0u8; 19];
                for &at in &ORDER[..bits.take(4) + 4] {
                    lengths[at] = bits.take(3) as u8;
                }
                let codes = huffman(&lengths);
                let mut lengths = Vec::new();
                while lengths.len() < literals + distances {
                    let (len, times) = match bits.symbol(&codes) {
                        16 => (*lengths.last().unwrap(), 3 + bits.take(2)),
                        17 => (0, 3 + bits.take(3)),
                        18 => (0, 11 + bits.take(7)),
                        len => (len as u8, 1),
                    };
                    lengths.extend(vec![len; times]);
                }
                (huffman(&lengths[..literals]), huffman(&lengths[literals..]))
            }
        };
        loop {
            match bits.symbol(&literals) {
                256 => break,
                byte if byte < 256 => out.push(byte as u8),
                symbol => {
                    let symbol = symbol - 257;
                    let extra = if symbol < 8 || symbol == 28 {
                        0
                    } else {
                        (symbol - 4) / 4
                    };
                    let len = LENGTHS[symbol] + bits.take(extra);
                    let symbol = bits.symbol(&distances);
                    let extra = if symbol < 4 { 0 } else { (symbol - 2) / 2 };
                    let from = out.len() - DISTANCES[symbol] - bits.take(extra);
                    for i in 0..len {
                        out.push(out[from + i]);
                    }
                }
            }
        }
        if last {
            return out;
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The deflated page contents and character maps of `pdf`, inflated, as text.
fn streams(pdf: &[u8]) -> Vec<String> {
    let (mut out, mut rest) = (Vec::new(), pdf);
    while let Some(at) = find(rest, b"stream\n") {
        let (dict, body) = (&rest[..at], &rest[at + 7..]);
        let end = find(body, b"endstream").unwrap();
        let dict = dict.rsplit(|&b| b == b'\n').nth(1).unwrap();
        if find(dict, b"FlateDecode").is_some()
            && (find(dict, b"/Type").is_none() || find(dict, b"/Type/CMap").is_some())
        {
            out.push(String::from_utf8_lossy(&inflate(&body[..end])).into_owned());
        }
        rest = &body[end + 9..];
    }
    out
}

/// What the pages of `package` show: their layout, their PNGs, and for each page of the PDF
/// that draws a picture how often it draws one.
fn printed(package: &[u8]) -> (PageLayout, CanvasDoc, Vec<RgbaImage>, Vec<usize>) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.docx");
    fs::write(&file, package).unwrap();
    let docx = opened(package);
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.0);
    let layout = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup);
    let out = dir.path().join("pages");
    ops::render_pages(&file, &out, None, MarkupView::NoMarkup).unwrap();
    let shot = |nth: usize| {
        let page = image::open(out.join(format!("page-{:03}.png", nth + 1))).unwrap();
        page.to_rgba8()
    };
    let shots = (0..layout.pages.len()).map(shot).collect();
    let pdf = dir.path().join("doc.pdf");
    ops::export_pdf(&file, &pdf).unwrap();
    let draws = streams(&fs::read(&pdf).unwrap());
    let draws = draws.iter().map(|s| s.matches(" Do").count());
    (layout, doc, shots, draws.filter(|n| *n > 0).collect())
}

/// The parts of row `row` of the table, block `idx`, as `(page, top of the part on the sheet,
/// height of the part, how far below the top of the row it starts)`.
fn row_parts(layout: &PageLayout, idx: usize, row: usize) -> Vec<(usize, i32, i32, i32)> {
    let mut parts = Vec::new();
    for (nth, page) in layout.pages.iter().enumerate() {
        for slice in &page.slices {
            let PageSliceKind::Table {
                block_idx, rows, ..
            } = &slice.kind
            else {
                continue;
            };
            for r in rows
                .iter()
                .filter(|r| *block_idx == idx && r.row_idx == row)
            {
                let top = slice.y_px + r.slice_y_offset;
                parts.push((nth, top, r.clip_y_end - r.clip_y_start, r.clip_y_start));
            }
        }
    }
    parts
}

fn pixel(shot: &RgbaImage, x: i32, y: i32) -> [u8; 4] {
    shot.get_pixel(x as u32, y as u32).0
}

fn painted_on(shot: &RgbaImage, color: [u8; 4]) -> usize {
    shot.pixels().filter(|px| px.0 == color).count()
}

/// Left edge on the sheet of the picture of `para`, a paragraph of the first column of a
/// table at the left margin, and its top below the top of the row.
fn first_image(para: &PaginatedCellPara, row_y: i32) -> (i32, i32) {
    let rect = para.image_rects[0];
    let x = BODY.0 + CELL_PAD_X_PX + para.left_indent_px + rect.0;
    (x, para.y_offset_px + rect.1 - row_y)
}

#[test]
fn a_row_breaks_before_a_cell_picture_that_is_then_whole_on_the_next_page() {
    // A table 700 px down the page: the row's text fits there, its 300 px picture does not.
    let filler = para(&picture(1, 80, 700));
    let below = [para(&run("above")), para(&picture(2, 100, 300))].concat();
    let body = [filler.clone(), table(1, &[row(&[cell(&below)])])].concat();
    let (layout, _, shots, draws) = printed(&package(&body, &[plain(ORANGE), plain(BLUE)]));
    assert_eq!(layout.pages.len(), 2);
    let t = &layout.tables[&1];
    let picture_para = &t.cells[0][0][1];
    // The picture stands at the top of its paragraph, as wide and tall as the file says.
    assert_eq!(picture_para.image_rects, [(0, 0, 100, 300)]);
    let (x, top) = first_image(picture_para, 0);
    let parts = row_parts(&layout, 1, 0);
    let [(0, _, first_h, 0), (1, second_top, second_h, from)] = parts[..] else {
        panic!("{parts:?}");
    };
    // The row is cut between the text and the picture.
    assert!(
        0 < first_h && first_h <= top && from == first_h,
        "{parts:?}"
    );
    assert_eq!(second_top, BODY.1);
    assert_eq!(first_h + second_h, t.row_hs[0]);
    let y = second_top - from + top;
    for (px, py) in [(x, y), (x + 99, y + 299), (x + 50, y + 150)] {
        assert_eq!(pixel(&shots[1], px, py), BLUE, "{px} {py}");
    }
    assert_eq!(pixel(&shots[1], x + 100, y + 150), PAPER);
    assert_eq!(painted_on(&shots[0], BLUE), 0);
    assert_eq!(painted_on(&shots[1], BLUE), 100 * 300);
    // One draw of the filler on the first page, one of the cell picture on the second.
    assert_eq!(draws, [1, 1]);

    // A row taller than a page that starts with the picture: it waits for the next page, where
    // the picture is whole, instead of being cut where the first page ends.
    let lines: String = (0..60).map(|i| para(&run(&format!("line {i}")))).collect();
    let tall = [para(&picture(2, 100, 300)), lines].concat();
    let body = [filler, table(1, &[row(&[cell(&tall)])])].concat();
    let (layout, _, shots, draws) = printed(&package(&body, &[plain(ORANGE), plain(BLUE)]));
    let t = &layout.tables[&1];
    assert!(t.row_hs[0] > BODY.3, "{}", t.row_hs[0]);
    let (x, top) = first_image(&t.cells[0][0][0], 0);
    let parts = row_parts(&layout, 1, 0);
    assert!(parts.len() >= 2, "{parts:?}");
    let (page, part_top, part_h, from) = parts[0];
    assert_eq!((page, part_top, from), (1, BODY.1, 0));
    assert!(part_h >= top + 300, "{parts:?}");
    assert_eq!(pixel(&shots[1], x, part_top + top), BLUE);
    assert_eq!(pixel(&shots[1], x + 99, part_top + top + 299), BLUE);
    assert_eq!(painted_on(&shots[1], BLUE), 100 * 300);
    assert_eq!(draws[..2], [1, 1]);
}

/// A picture 100 x 1600 px, red over blue, alone in the one cell of a table, or of a table
/// nested in that cell: taller than a page, it is cropped where each page ends.
fn cropped(nested: bool, padded: bool) {
    let inner = para(&picture(1, 100, 1600));
    let held = match nested {
        true => [table(1, &[row(&[cell(&inner)])]), para("")].concat(),
        false => inner,
    };
    let mut body = table(1, &[row(&[cell(&held)])]);
    if padded {
        body = body.replace(
            "</w:tblPr>",
            r#"<w:tblCellMar><w:bottom w:w="75" w:type="dxa"/></w:tblCellMar></w:tblPr>"#,
        );
    }
    let (layout, _, shots, draws) = printed(&package(&body, &[png(RED, BLUE)]));
    assert_eq!(layout.pages.len(), 2);
    let t = &layout.tables[&0];
    let (x, top) = match nested {
        true => {
            let (y, inner) = &t.nested_tables[0][0][0];
            let (x, top) = first_image(&inner.cells[0][0][0], 0);
            (x + CELL_PAD_X_PX, y + top)
        }
        false => first_image(&t.cells[0][0][0], 0),
    };
    let parts = row_parts(&layout, 0, 0);
    let [(0, first_top, first_h, 0), (1, second_top, second_h, from)] = parts[..] else {
        panic!("{parts:?}");
    };
    assert_eq!((first_top, first_h, second_top), (BODY.1, BODY.3, BODY.1));
    assert_eq!(from, first_h);
    let column = |shot: &RgbaImage, from: i32, to: i32| -> Vec<[u8; 4]> {
        (from..to).map(|y| pixel(shot, x + 50, y)).collect()
    };
    // The first page: all of the red half, then blue down to the end of the page. Scaled into
    // what the page holds of it, the picture would turn blue half way down instead.
    let y = first_top + top;
    let end = first_top + first_h;
    // Bilinear upsampling blends the two source bands around their original midpoint.
    for dx in 0..100 {
        for dy in 0..end - y {
            let [r, g, b, a] = pixel(&shots[0], x + dx, y + dy);
            assert_eq!((g, a), (0, 255));
            assert!(r.abs_diff(255 - b) <= 1);
            assert!(if dy < 800 { r >= b } else { b >= r }, "{dx} {dy} {r} {b}");
        }
    }
    assert_eq!(pixel(&shots[0], x, y), RED);
    assert!(pixel(&shots[0], x, end - 1)[2] > 128);
    // Nothing of it is painted in the bottom margin.
    assert!(column(&shots[0], end + 1, end + 90)
        .iter()
        .all(|c| *c == PAPER));
    let painted = |shot: &RgbaImage| {
        shot.pixels()
            .filter(|p| p[1] == 0 && p[0].abs_diff(255 - p[2]) <= 1)
            .count()
    };
    assert_eq!(painted(&shots[0]), 100 * (end - y) as usize);
    // The second page: the rest of the blue half from the top of the page, and no red.
    let rest = top + 1600 - from;
    assert!(rest > 0);
    if nested || padded {
        assert!(rest < second_h, "{rest} {second_h}");
    } else {
        assert_eq!(rest, second_h);
    }
    for dx in 0..100 {
        for dy in 0..rest {
            let [r, g, b, a] = pixel(&shots[1], x + dx, second_top + dy);
            assert_eq!((g, a), (0, 255));
            assert!(b > r && r.abs_diff(255 - b) <= 1);
        }
    }
    assert_eq!(pixel(&shots[1], x, second_top + rest - 1), BLUE);
    assert!(column(&shots[1], second_top - 90, second_top)
        .iter()
        .all(|c| *c == PAPER));
    assert_ne!(pixel(&shots[1], x + 50, second_top + rest), BLUE);
    assert_eq!(painted(&shots[1]), 100 * rest as usize);
    assert_eq!(painted_on(&shots[1], RED), 0);
    // The PDF draws the picture once on each page, under the clip of that page's part.
    assert_eq!(draws, [1, 1]);
}

#[test]
fn a_cell_picture_taller_than_a_page_is_cropped_not_scaled_on_each_page() {
    cropped(false, true);
    cropped(false, false);
}

#[test]
fn a_picture_in_a_nested_table_is_cropped_by_the_part_of_the_row_that_holds_it() {
    cropped(true, false);
}

#[test]
fn a_picture_in_a_repeated_header_row_is_drawn_with_every_repeat() {
    let head = header_row(&[cell(&para(&picture(1, 60, 40)))]);
    let rows = (0..80).map(|i| {
        let cell = cell(&para(&run(&format!("row {i}"))));
        format!(
            r#"<w:tr><w:trPr><w:trHeight w:val="450" w:hRule="atLeast"/></w:trPr>{cell}</w:tr>"#
        )
    });
    let rows: Vec<String> = [head].into_iter().chain(rows).collect();
    let (layout, _, shots, draws) = printed(&package(&table(1, &rows), &[plain(GREEN)]));
    let pages = layout.pages.len();
    assert!(pages >= 3, "{pages}");
    let (x, top) = first_image(&layout.tables[&0].cells[0][0][0], 0);
    for shot in &shots {
        assert_eq!(pixel(shot, x, BODY.1 + top), GREEN);
        assert_eq!(pixel(shot, x + 59, BODY.1 + top + 39), GREEN);
        assert_eq!(painted_on(shot, GREEN), 60 * 40);
    }
    assert_eq!(draws, vec![1; pages]);
}

#[test]
fn a_floating_drawing_in_a_cell_is_not_also_an_inline_picture_of_the_cell() {
    let build = |drawing: String| {
        let held = para(&[run("text"), drawing].concat());
        package(&table(1, &[row(&[cell(&held)])]), &[plain(ORANGE)])
    };
    let (inline, _, _, draws) = printed(&build(picture(1, 96, 200)));
    let t = &inline.tables[&0];
    assert_eq!(t.cells[0][0][0].image_rects[0].2, 96);
    assert!(t.row_hs[0] > 200);
    assert_eq!(draws, [1]);

    let (layout, doc, shots, draws) = printed(&build(floating(1, 96, 200)));
    // The canvas knows the drawing, and the pages give it no room in the cell.
    assert_eq!(cell_images(doc.table(0).unwrap(), (0, 0, 0)).len(), 1);
    let t = &layout.tables[&0];
    assert_eq!(t.cells[0][0][0].image_rects, [(0, 0, 0, 0)]);
    assert!(t.row_hs[0] < 60, "{}", t.row_hs[0]);
    assert_eq!(layout.pages[0].floats.len(), 1);
    // It is drawn at most once, with the floating drawings of its page, never in the cell too.
    assert!(painted_on(&shots[0], ORANGE) <= 96 * 200);
    assert!(draws.iter().sum::<usize>() <= 1, "{draws:?}");
}
