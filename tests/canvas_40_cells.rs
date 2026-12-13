//! Canvas v0.4.0 cells: several paragraphs per table cell, cell markup and sidebar jumps,
//! render-only table styles, image resizing and inline anchors, driven through a headless
//! `CanvasApp` with key and mouse events.

use std::path::{Path, PathBuf};

use bitefoundry_docx::{
    BodyBlock, DocEdit, DocTarget, DocxDocument, EditOptions, GetContent, InlineSegment, NoteKind,
    OpcConfig, RevisionKind, StyledRunInput,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use cosmic_text::SwashCache;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::layout::{diff_to_edits, Focus, InlineAnchor, InlineAnchorKind};
use docx_cli::canvas::render::paint_canvas;
use docx_cli::canvas::{CanvasApp, CanvasExit, CanvasLaunch, MarkupView, Panel};
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

const BLUE: [u8; 4] = [0x1D, 0x4E, 0xD8, 0xFF];
const CRIMSON: [u8; 4] = [0xB9, 0x1C, 0x1C, 0xFF];
const NAVY: [u8; 4] = [0x1F, 0x4E, 0x79, 0xFF];

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const TABLE: &str = "/body/tbl[1]";

fn launch_with(
    doc: DocxDocument,
    path: Option<PathBuf>,
    edits: Vec<DocEdit>,
    dirty: bool,
) -> CanvasApp {
    let launch = CanvasLaunch {
        path,
        author: "tester".to_string(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Sixel,
            cell_px: (10, 20),
            cell_px_exact: true,
        },
        pending_edits: edits,
        hangul_mode: false,
        dirty,
        view_state: Some(docx_cli::canvas::CanvasViewState {
            view_mode: docx_cli::canvas::ViewMode::Continuous,
            ..Default::default()
        }),
    };
    CanvasApp::new(doc, launch, (110, 32))
}

/// `doc` written to `dir` and opened from there, so that `Ctrl+S` has a file to save to.
fn on_disk(dir: &Path, doc: &DocxDocument) -> (CanvasApp, PathBuf) {
    let path = dir.join("doc.docx");
    std::fs::write(&path, doc.source_bytes()).unwrap();
    let app = launch_with(
        DocxDocument::open(&path).unwrap(),
        Some(path.clone()),
        Vec::new(),
        false,
    );
    (app, path)
}

fn edited(doc: &DocxDocument, edits: &[DocEdit], track_all_changes: bool) -> DocxDocument {
    let opts = EditOptions {
        author: "tester".to_string(),
        timestamp_utc: None,
        strip_signatures: true,
        force_unprotect: false,
        track_all_changes,
    };
    let (bytes, _) = doc.apply_edits_bytes(edits, &opts).unwrap();
    DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap()
}

fn set(path: &str, text: &str) -> DocEdit {
    DocEdit::SetParagraph {
        path: path.to_string(),
        runs: vec![StyledRunInput {
            text: text.to_string(),
            ..StyledRunInput::default()
        }],
        align: None,
        spacing: None,
        indent: None,
        page_break_before: None,
        preserve_base_style: true,
        edit_hyperlinks: true,
    }
}

/// A blank document with a 2x2 table after its first paragraph, then `edits`.
fn table_doc(edits: &[DocEdit]) -> DocxDocument {
    let table = DocEdit::InsertTable {
        after_path: Some("/body/p[1]".to_string()),
        rows: 2,
        cols: 2,
    };
    let doc = edited(&DocxDocument::create_blank().unwrap(), &[table], false);
    edited(&doc, edits, false)
}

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

/// The blank document with `word/styles.xml` and `word/document.xml` replaced, as an
/// uncompressed zip: the canvas crate has no access to the package writer.
fn raw_doc(table_styles: &str, body: &str) -> DocxDocument {
    let blank = DocxDocument::create_blank().unwrap();
    let part = |name: &str| blank.read_part_bytes(name).unwrap();
    let styles = String::from_utf8(part("word/styles.xml")).unwrap();
    let styles = styles.replace("</w:styles>", &format!("{table_styles}</w:styles>"));
    let document =
        format!("{HEAD}<w:document {NS}><w:body>{body}<w:sectPr/></w:body></w:document>");
    let kept = [
        "[Content_Types].xml",
        "_rels/.rels",
        "word/_rels/document.xml.rels",
    ];
    let mut parts: Vec<(&str, Vec<u8>)> = kept.iter().map(|&name| (name, part(name))).collect();
    parts.push(("word/styles.xml", styles.into_bytes()));
    parts.push(("word/document.xml", document.into_bytes()));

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

fn press(app: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
}

fn type_str(app: &mut CanvasApp, text: &str) {
    for ch in text.chars() {
        let mods = if ch.is_uppercase() { SHIFT } else { NONE };
        press(app, KeyCode::Char(ch), mods);
    }
}

fn click(app: &mut CanvasApp, column: u16, row: u16) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: NONE,
        });
    }
}

fn table_index(app: &CanvasApp) -> usize {
    (0..app.doc.blocks.len())
        .find(|&i| app.doc.table(i).is_some())
        .expect("the document has a table")
}

fn cell(app: &CanvasApp, row: usize, col: usize, para: usize) -> Focus {
    Focus::Cell {
        block: table_index(app),
        row,
        col,
        para,
    }
}

/// Clicks into paragraph `para` of cell `(row, col)` and checks that the focus is there.
fn click_cell(app: &mut CanvasApp, row: usize, col: usize, para: usize) {
    let at = cell(app, row, col, para);
    let p = app.doc.para_at(at).unwrap();
    let (column, line) = app
        .vt
        .doc_to_cell(p.x_left + 3, p.y_top + p.height / 2)
        .unwrap();
    click(app, column, line);
    assert_eq!(app.focus(), at);
}

fn cell_texts(app: &CanvasApp, row: usize, col: usize) -> Vec<String> {
    let table = app.doc.table(table_index(app)).unwrap();
    let paras = table.rows[row].cells[col].paras.iter();
    paras.map(|p| p.text()).collect()
}

fn paint(app: &mut CanvasApp) -> Vec<u8> {
    let (vt, focus) = (app.vt, app.focus());
    let (mut swash, mut rgba) = (SwashCache::new(), Vec::new());
    paint_canvas(&mut app.doc, &mut swash, &vt, focus, false, &mut rgba);
    rgba
}

/// Pixels of `color` after painting without a caret.
fn painted(app: &mut CanvasApp, color: [u8; 4]) -> usize {
    let rgba = paint(app);
    let pixels = rgba.as_chunks::<4>().0.iter();
    pixels.filter(|px| **px == color).count()
}

/// Leaves through `F6` and comes back the way the text viewer relaunches the canvas.
fn round_trip(mut app: CanvasApp) -> CanvasApp {
    press(&mut app, KeyCode::F(6), NONE);
    let CanvasExit::SwitchToText {
        doc,
        path,
        pending_edits,
        dirty,
        ..
    } = app.into_exit()
    else {
        panic!("F6 switches to the text viewer");
    };
    assert!(dirty);
    let back = launch_with(doc, path, pending_edits.clone(), dirty);
    assert_eq!(diff_to_edits(&back.baseline, &back.doc), pending_edits);
    back
}

#[test]
fn a_merged_cell_keeps_two_paragraphs_through_f6_undo_and_save() {
    let dir = tempfile::tempdir().unwrap();
    let merge = DocEdit::TableMergeCells {
        table_path: TABLE.to_string(),
        start_row: 1,
        start_col: 1,
        end_row: 1,
        end_col: 2,
    };
    let (mut app, path) = on_disk(dir.path(), &table_doc(&[merge]));
    click_cell(&mut app, 0, 0, 0);
    type_str(&mut app, "first");
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.focus(), cell(&app, 0, 0, 1));
    type_str(&mut app, "둘째 문단");
    assert_eq!(cell_texts(&app, 0, 0), ["first", "둘째 문단"]);

    let mut app = round_trip(app);
    assert_eq!(cell_texts(&app, 0, 0), ["first", "둘째 문단"]);
    click_cell(&mut app, 0, 0, 1);
    press(&mut app, KeyCode::End, NONE);
    type_str(&mut app, "!");

    let mut app = round_trip(app);
    assert_eq!(cell_texts(&app, 0, 0), ["first", "둘째 문단!"]);
    click_cell(&mut app, 0, 0, 1);
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(cell_texts(&app, 0, 0).len(), 3);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(cell_texts(&app, 0, 0), ["first", "둘째 문단!"]);
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(cell_texts(&app, 0, 0).len(), 3);
    press(&mut app, KeyCode::Char('z'), CTRL);

    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    let saved = DocxDocument::open(&path).unwrap();
    let merged = DocTarget::parse("/body/tbl[1]/tr[1]/tc[1]").unwrap();
    let GetContent::Cell(merged) = saved.get(&merged).unwrap() else {
        panic!("the path is a cell");
    };
    assert_eq!(merged.grid_span, 2);
    let reopened = launch_with(saved, Some(path), Vec::new(), false);
    assert_eq!(cell_texts(&reopened, 0, 0), ["first", "둘째 문단!"]);
    let table = reopened.doc.table(table_index(&reopened)).unwrap();
    let paths = table.rows[0].cells[0]
        .paras
        .iter()
        .map(|p| p.orig_path.as_deref());
    assert_eq!(
        paths.collect::<Vec<_>>(),
        [
            Some("/body/tbl[1]/tr[1]/tc[1]/p[1]"),
            Some("/body/tbl[1]/tr[1]/tc[1]/p[2]")
        ]
    );
}

#[test]
fn backspace_and_delete_join_cell_paragraphs_and_a_cell_never_runs_out_of_them() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = on_disk(dir.path(), &table_doc(&[]));
    click_cell(&mut app, 0, 0, 0);
    type_str(&mut app, "ab");
    press(&mut app, KeyCode::Left, NONE);
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(cell_texts(&app, 0, 0), ["a", "b"]);
    assert_eq!(app.focus(), cell(&app, 0, 0, 1));

    // Backspace at the start joins onto the paragraph above, with the caret at the join.
    press(&mut app, KeyCode::Backspace, NONE);
    assert_eq!(cell_texts(&app, 0, 0), ["ab"]);
    assert_eq!(app.focus(), cell(&app, 0, 0, 0));
    type_str(&mut app, "x");
    assert_eq!(cell_texts(&app, 0, 0), ["axb"]);

    // Left walks back into the paragraph above, where Delete at its end pulls the next one up.
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(cell_texts(&app, 0, 0), ["ax", "b"]);
    press(&mut app, KeyCode::Left, NONE);
    assert_eq!(app.focus(), cell(&app, 0, 0, 0));
    press(&mut app, KeyCode::Delete, NONE);
    assert_eq!(cell_texts(&app, 0, 0), ["axb"]);

    press(&mut app, KeyCode::End, NONE);
    for _ in 0..6 {
        press(&mut app, KeyCode::Backspace, NONE);
    }
    assert_eq!(cell_texts(&app, 0, 0), [""]);
    assert_eq!(app.focus(), cell(&app, 0, 0, 0));

    // Two paragraphs saved, then emptied again: the file keeps one paragraph in the cell.
    type_str(&mut app, "a");
    press(&mut app, KeyCode::Enter, NONE);
    type_str(&mut app, "b");
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace, NONE);
    }
    assert_eq!(cell_texts(&app, 0, 0), [""]);
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    let reopened = launch_with(DocxDocument::open(&path).unwrap(), None, Vec::new(), false);
    assert_eq!(cell_texts(&reopened, 0, 0), [""]);
}

#[test]
fn all_markup_draws_cell_revisions_and_the_review_panels_jump_into_the_cell() {
    let second = "/body/tbl[1]/tr[1]/tc[2]/p[2]";
    let first = "/body/tbl[1]/tr[1]/tc[2]/p[1]".to_string();
    let below = DocEdit::InsertParagraphAfter {
        after_path: Some(first.clone()),
        runs: Vec::new(),
        heading_level: None,
        align: None,
        style_id: None,
        list: None,
    };
    let doc = table_doc(&[set(&first, "one"), below, set(second, "old text")]);
    let doc = edited(&doc, &[set(second, "new text")], true);
    let comment = DocEdit::AddComment {
        start_path: second.to_string(),
        start_char: Some(0),
        end_path: None,
        end_char: Some(3),
        text: "check".to_string(),
    };
    let doc = edited(&doc, &[comment], false);
    let kinds: Vec<RevisionKind> = doc.revisions().iter().map(|r| r.kind).collect();
    assert!(kinds.contains(&RevisionKind::Insert) && kinds.contains(&RevisionKind::Delete));

    let mut app = launch_with(doc, None, Vec::new(), false);
    let target = cell(&app, 0, 1, 1);
    let p = app.doc.para_at(target).unwrap();
    assert!(p.has_revisions && !p.comment_ids.is_empty());
    assert_eq!(app.doc.markup, MarkupView::Simple);
    // Simple: only the bar beside the paragraph, inside the cell.
    let bar = painted(&mut app, CRIMSON);
    assert!(bar > 0);
    assert_eq!(painted(&mut app, BLUE), 0);

    press(&mut app, KeyCode::Char('m'), ALT);
    assert_eq!(app.doc.markup, MarkupView::All);
    assert!(painted(&mut app, BLUE) > 0, "insertions are underlined");
    assert!(painted(&mut app, CRIMSON) > bar, "deletions are struck");
    assert_eq!(cell_texts(&app, 0, 1), ["one", "new text"]);
    assert!(!app.dirty());

    press(&mut app, KeyCode::Char('m'), ALT);
    assert_eq!(painted(&mut app, CRIMSON), 0);

    for (key, panel) in [('c', Panel::Comments), ('r', Panel::Revisions)] {
        press(&mut app, KeyCode::Home, CTRL);
        assert_eq!(app.focus(), Focus::Paragraph(0));
        press(&mut app, KeyCode::Char(key), ALT);
        assert_eq!(app.panel, Some(panel));
        // Row 3 holds the buttons; the first comment or revision is below it.
        app.chrome();
        let r = app
            .hits
            .find_rect(|h| *h == docx_cli::canvas::chrome_contract::ChromeHit::DrawerItem(0))
            .unwrap();
        click(&mut app, r.x, r.y);
        assert_eq!(app.focus(), target);
        press(&mut app, KeyCode::Char(key), ALT);
        assert_eq!(app.panel, None);
    }
}

#[test]
fn a_table_style_is_painted_but_never_written_into_the_cells() {
    let border = |side: &str| format!(r#"<w:{side} w:val="single" w:sz="4" w:color="000000"/>"#);
    let borders = ["top", "left", "bottom", "right", "insideH", "insideV"].map(border);
    let style = format!(
        r#"<w:style w:type="table" w:styleId="Navy"><w:name w:val="Navy"/><w:tblPr><w:tblBorders>{}</w:tblBorders></w:tblPr><w:tblStylePr w:type="firstRow"><w:rPr><w:b/><w:color w:val="FFFFFF"/></w:rPr><w:tcPr><w:shd w:val="clear" w:color="auto" w:fill="1F4E79"/></w:tcPr></w:tblStylePr></w:style>"#,
        borders.concat()
    );
    let tc = r#"<w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>칸</w:t></w:r></w:p></w:tc>"#;
    let body = format!(
        r#"<w:p/><w:tbl><w:tblPr><w:tblStyle w:val="Navy"/><w:tblW w:w="0" w:type="auto"/><w:tblLook w:val="04A0"/></w:tblPr><w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid><w:tr>{tc}{tc}</w:tr><w:tr>{tc}{tc}</w:tr></w:tbl><w:p/>"#
    );
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = on_disk(dir.path(), &raw_doc(&style, &body));

    // The header row is navy up to its right edge; the row below is not.
    let table = app.doc.table(table_index(&app)).unwrap();
    let x = table.col_xs[1] + table.col_ws[1] - 8;
    let rows = [0, 1].map(|r| table.y_top + table.row_ys[r] + table.row_hs[r] / 2);
    let rgba = paint(&mut app);
    let pixel = |y: i32| -> [u8; 4] {
        let (px, py) = app.vt.doc_to_canvas(x, y);
        let at = (py as usize * app.vt.px_w as usize + px as usize) * 4;
        rgba[at..at + 4].try_into().unwrap()
    };
    assert_eq!(pixel(rows[0]), NAVY);
    assert_ne!(pixel(rows[1]), NAVY);

    click_cell(&mut app, 0, 0, 0);
    type_str(&mut app, "x");
    let edits = diff_to_edits(&app.baseline, &app.doc);
    let [DocEdit::SetParagraph { path: at, runs, .. }] = edits.as_slice() else {
        panic!("one paragraph changed: {edits:?}");
    };
    assert_eq!(at, "/body/tbl[1]/tr[1]/tc[1]/p[1]");
    assert!(
        runs.iter().all(|r| !r.bold && r.color.is_none()),
        "{runs:?}"
    );

    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    let saved = DocxDocument::open(&path).unwrap();
    let xml = String::from_utf8(saved.read_part_bytes("word/document.xml").unwrap()).unwrap();
    assert!(xml.contains("<w:tblStyle"));
    for direct in ["<w:shd", "<w:tcBorders", "<w:b/>", "<w:b ", "<w:color"] {
        assert!(!xml.contains(direct), "{direct} in {xml}");
    }
}

#[test]
fn ctrl_arrows_resize_the_selected_image_in_proportion() {
    let dir = tempfile::tempdir().unwrap();
    let picture = dir.path().join("pic.png");
    DynamicImage::ImageRgb8(RgbImage::from_pixel(64, 48, Rgb([220, 30, 30])))
        .save_with_format(&picture, ImageFormat::Png)
        .unwrap();
    let (mut app, path) = on_disk(dir.path(), &DocxDocument::create_blank().unwrap());
    press(&mut app, KeyCode::Char('i'), ALT);
    type_str(&mut app, &picture.display().to_string());
    press(&mut app, KeyCode::Enter, NONE);
    let selected = app.focus();
    let Focus::Image { block, image_idx } = selected else {
        panic!("the inserted image is selected: {selected:?}");
    };
    let extents = |app: &CanvasApp| {
        let image = &app.doc.para(block).unwrap().images[image_idx];
        assert!(image.pixels.is_some());
        (image.width_emu, image.height_emu)
    };

    let mut sizes = vec![extents(&app)];
    for (key, factor) in [
        (KeyCode::Right, 1.1),
        (KeyCode::Right, 1.1),
        (KeyCode::Left, 0.9),
    ] {
        let (w, h) = sizes[sizes.len() - 1];
        press(&mut app, key, CTRL);
        assert_eq!(app.focus(), selected);
        assert!(app.status.starts_with("Image resized"), "{}", app.status);
        let width = (w as f64 * factor).round() as u64;
        let height = (u128::from(width) * u128::from(h) / u128::from(w)) as u64;
        assert_eq!(extents(&app), (width, height));
        sizes.push((width, height));
    }
    assert!(sizes[1] > sizes[0] && sizes[2] > sizes[3]);

    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(extents(&app), sizes[2]);
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(extents(&app), sizes[3]);

    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    let saved = DocxDocument::open(&path).unwrap();
    let on_file: Vec<(u64, u64)> = saved
        .blocks()
        .iter()
        .filter_map(|b| match b {
            BodyBlock::Paragraph(p) => Some(&p.segments),
            BodyBlock::Table(_) => None,
        })
        .flatten()
        .filter_map(|segment| match segment {
            InlineSegment::Image {
                width_emu,
                height_emu,
                ..
            } => Some((*width_emu, *height_emu)),
            _ => None,
        })
        .collect();
    assert_eq!(on_file, [sizes[3]]);
}

#[test]
fn inline_anchors_keep_their_order_and_byte_offsets_out_of_the_text() {
    let body = r#"<w:p><w:r><w:t>가</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r><w:r><w:br w:type="page"/></w:r><w:r><w:t>나</w:t></w:r></w:p>"#;
    let app = launch_with(raw_doc("", body), None, Vec::new(), false);
    let p = app.doc.para(0).unwrap();
    assert_eq!(p.text(), "가나");
    let at = "가".len();
    assert_eq!(
        p.inline_anchors,
        [
            InlineAnchor {
                byte_offset: at,
                kind: InlineAnchorKind::NoteRef {
                    kind: NoteKind::Footnote,
                    id: 1,
                    display_mark: "1".to_string(),
                },
            },
            InlineAnchor {
                byte_offset: at,
                kind: InlineAnchorKind::PageBreak,
            },
        ]
    );
}
