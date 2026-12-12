//! The paragraph style picker (`F7`), the paragraph box and tab prompt (`Alt+B`) and the live
//! enforcement of `<w:documentProtection>`, driven through a headless `CanvasApp` with key events.

use std::path::Path;

use bitefoundry_docx::{DocEdit, DocxDocument, OpcConfig, TabAlign, TabLeader, TabStop};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use docx_cli::canvas::layout::Focus;
use docx_cli::canvas::{CanvasApp, CanvasExit, CanvasLaunch, ExitRequest, Panel, Prompt};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
/// The run of the heading, which a style change must leave as it is.
const HEADING_RUN: &str =
    r#"<w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">Chapter one</w:t></w:r>"#;
const CELL: Focus = Focus::Cell {
    block: 2,
    row: 0,
    col: 0,
    para: 0,
};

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

/// An uncompressed zip of `parts`: the canvas crate has no access to the package writer.
fn zip(parts: &[(&str, String)]) -> Vec<u8> {
    let (mut zip, mut central) = (Vec::new(), Vec::new());
    for (name, data) in parts {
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

/// A heading, a plain paragraph and a table whose first cell holds a heading too, in a package
/// whose settings part has `protection` (a `<w:documentProtection>` or nothing). The styles are
/// `Normal` and a `Heading1` with the localized name `제목 1`.
fn doc(protection: &str) -> DocxDocument {
    let heading = format!(r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr>{HEADING_RUN}</w:p>"#);
    let cell = |inner: &str| {
        format!(r#"<w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr>{inner}</w:tc>"#)
    };
    let table = format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/></w:tblPr><w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid><w:tr>{}{}</w:tr></w:tbl>"#,
        cell(&heading.replace("Chapter one", "Cell head")),
        cell("<w:p><w:r><w:t>plain cell</w:t></w:r></w:p>"),
    );
    let body = format!(
        r#"{heading}<w:p><w:r><w:t xml:space="preserve">Body text of the contract</w:t></w:r></w:p>{table}<w:p><w:r><w:t>the end</w:t></w:r></w:p><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#
    );
    let styles = r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style><w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="제목 1"/><w:basedOn w:val="Normal"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:b/><w:sz w:val="32"/></w:rPr></w:style>"#;
    let parts = [
        (
            "[Content_Types].xml",
            format!(
                r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="{WML}.styles+xml"/><Override PartName="/word/settings.xml" ContentType="{WML}.settings+xml"/></Types>"#
            ),
        ),
        (
            "_rels/.rels",
            format!(
                r#"{HEAD}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
            ),
        ),
        (
            "word/_rels/document.xml.rels",
            format!(
                r#"{HEAD}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{REL}/styles" Target="styles.xml"/><Relationship Id="rId2" Type="{REL}/settings" Target="settings.xml"/></Relationships>"#
            ),
        ),
        (
            "word/document.xml",
            format!("{HEAD}<w:document {W}><w:body>{body}</w:body></w:document>"),
        ),
        (
            "word/styles.xml",
            format!("{HEAD}<w:styles {W}>{styles}</w:styles>"),
        ),
        (
            "word/settings.xml",
            format!(r#"{HEAD}<w:settings {W}><w:zoom w:percent="100"/>{protection}</w:settings>"#),
        ),
    ];
    DocxDocument::from_bytes(zip(&parts), OpcConfig::default()).unwrap()
}

/// A document under an enforced `w:edit` restriction.
fn protected(edit: &str) -> DocxDocument {
    doc(&format!(
        r#"<w:documentProtection w:edit="{edit}" w:enforcement="1"/>"#
    ))
}

fn launch_with(doc: DocxDocument, pending_edits: Vec<DocEdit>) -> CanvasApp {
    let launch = CanvasLaunch {
        path: None,
        author: "tester".to_string(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Sixel,
            cell_px: (10, 20),
            cell_px_exact: true,
        },
        dirty: !pending_edits.is_empty(),
        pending_edits,
        hangul_mode: false,
        view_state: None,
    };
    CanvasApp::new(doc, launch, (110, 32))
}

fn launch(doc: DocxDocument) -> CanvasApp {
    launch_with(doc, Vec::new())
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

fn text(app: &CanvasApp, at: Focus) -> String {
    app.doc.para_at(at).unwrap().text()
}

fn style(app: &CanvasApp, at: Focus) -> Option<String> {
    app.doc.para_at(at).unwrap().style_id.clone()
}

fn part(doc: &DocxDocument, name: &str) -> String {
    String::from_utf8(doc.read_part_bytes(name).unwrap()).unwrap()
}

/// Saves to `path` and returns the main part of the file.
fn save(app: &mut CanvasApp, path: &Path) -> String {
    app.save(path.to_path_buf());
    assert!(app.status.starts_with("Saved"), "{}", app.status);
    assert!(!app.dirty());
    part(&DocxDocument::open(path).unwrap(), "word/document.xml")
}

/// Opens the style picker, filters it down to `Quote` and applies it.
fn pick_quote(app: &mut CanvasApp) {
    press(app, KeyCode::F(7), NONE);
    type_str(app, "quo");
    let Some(Panel::Styles(picker)) = &app.panel else {
        panic!("F7 opens the styles, not {:?}", app.panel);
    };
    let found: Vec<&str> = picker.matches().iter().map(|e| e.id.as_str()).collect();
    assert_eq!(found, ["Quote"]);
    press(app, KeyCode::Enter, NONE);
    assert_eq!(app.panel, None);
    assert_eq!(app.status, "Style: Quote");
}

/// Runs an `Alt+B` command.
fn para_box(app: &mut CanvasApp, command: &str) {
    press(app, KeyCode::Char('b'), ALT);
    assert_eq!(app.prompt, Some(Prompt::ParagraphBox(String::new())));
    type_str(app, command);
    press(app, KeyCode::Enter, NONE);
    assert_eq!(app.prompt, None);
}

/// Leaves through `F6` and comes back with the unsaved edits, as the text viewer relaunches the
/// canvas.
fn round_trip(mut app: CanvasApp) -> (CanvasApp, Vec<DocEdit>) {
    press(&mut app, KeyCode::F(6), NONE);
    assert_eq!(app.exit, Some(ExitRequest::SwitchToText));
    let CanvasExit::SwitchToText {
        doc,
        dirty,
        pending_edits,
        ..
    } = app.into_exit()
    else {
        panic!("F6 switches to the text viewer");
    };
    assert!(dirty);
    (launch_with(doc, pending_edits.clone()), pending_edits)
}

#[test]
fn f7_lists_the_styles_of_the_document_first_and_picks_the_current_one() {
    let mut app = launch(doc(""));
    press(&mut app, KeyCode::F(7), NONE);
    let Some(Panel::Styles(picker)) = app.panel.clone() else {
        panic!("F7 opens the styles, not {:?}", app.panel);
    };
    let ids: Vec<&str> = picker.entries.iter().map(|e| e.id.as_str()).collect();
    // The document's own two, then the built-in ones it lacks: its Heading1 is not repeated.
    assert_eq!(&ids[..4], ["Normal", "Heading1", "Heading2", "Heading3"]);
    assert_eq!(ids.iter().filter(|id| **id == "Heading1").count(), 1);
    assert!(ids.contains(&"Title") && ids.contains(&"Subtitle") && ids.contains(&"Quote"));
    assert_eq!(picker.entries[1].name, "제목 1");
    assert_eq!(picker.entries[picker.selected].id, "Heading1");
    assert!(!app.dirty());

    // The filter reads the localized name as well as the id; arrows stay inside the matches.
    type_str(&mut app, "heading");
    press(&mut app, KeyCode::Down, NONE);
    press(&mut app, KeyCode::Up, NONE);
    press(&mut app, KeyCode::Up, NONE);
    let Some(Panel::Styles(picker)) = &app.panel else {
        panic!("typing filters the styles");
    };
    assert_eq!((picker.matches().len(), picker.selected), (6, 0));
    press(&mut app, KeyCode::F(7), NONE);
    assert_eq!(app.panel, None);
    assert!(!app.dirty());
    assert_eq!(text(&app, Focus::Paragraph(0)), "Chapter one");
    assert!(
        app.ribbon_snapshot()
            .tooltip(docx_cli::canvas::chrome_contract::RibbonCommand::TextViewer)
            .contains("F6")
            && app.ribbon_snapshot().lock_badge.is_none()
    );
}

#[test]
fn f7_applies_quote_to_a_heading_with_undo_f6_replay_and_a_style_only_save() {
    let mut app = launch(doc(""));
    let at = Focus::Paragraph(0);
    let runs = app.doc.para_at(at).unwrap().runs.clone();
    pick_quote(&mut app);
    let quoted = |app: &CanvasApp| {
        let p = app.doc.para_at(at).unwrap();
        (p.style_id.clone(), p.heading_level, p.runs.clone())
    };
    assert_eq!(
        quoted(&app),
        (Some("Quote".to_string()), None, runs.clone())
    );
    assert!(app.dirty());

    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(
        quoted(&app),
        (Some("Heading1".to_string()), Some(1), runs.clone())
    );
    assert!(!app.dirty());
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(
        quoted(&app),
        (Some("Quote".to_string()), None, runs.clone())
    );

    let (mut app, pending) = round_trip(app);
    let style_only = DocEdit::SetParagraphStyle {
        path: "/body/p[1]".to_string(),
        style_id: "Quote".to_string(),
    };
    assert_eq!(pending, [style_only]);
    assert_eq!(quoted(&app), (Some("Quote".to_string()), None, runs));
    assert!(app.dirty());

    let dir = tempfile::tempdir().unwrap();
    let saved = save(&mut app, &dir.path().join("quote.docx"));
    let quote = format!(r#"<w:p><w:pPr><w:pStyle w:val="Quote"/></w:pPr>{HEADING_RUN}</w:p>"#);
    assert!(saved.contains(&quote), "{saved}");
    assert!(part(app.docx(), "word/styles.xml").contains(r#"w:styleId="Quote""#));
    assert_eq!(style(&app, at).as_deref(), Some("Quote"));
}

#[test]
fn f7_applies_quote_to_a_heading_in_a_table_cell() {
    let mut app = launch(doc(""));
    (app.active, app.cell) = (2, (0, 0, 0));
    assert_eq!(app.focus(), CELL);
    assert_eq!(style(&app, CELL).as_deref(), Some("Heading1"));
    pick_quote(&mut app);
    assert_eq!(style(&app, CELL).as_deref(), Some("Quote"));
    assert_eq!(
        style(&app, Focus::Paragraph(0)).as_deref(),
        Some("Heading1")
    );
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(style(&app, CELL).as_deref(), Some("Heading1"));
    press(&mut app, KeyCode::Char('y'), CTRL);

    let (mut app, pending) = round_trip(app);
    let style_only = DocEdit::SetParagraphStyle {
        path: "/body/tbl[1]/tr[1]/tc[1]/p[1]".to_string(),
        style_id: "Quote".to_string(),
    };
    assert_eq!(pending, [style_only]);
    assert_eq!(style(&app, CELL).as_deref(), Some("Quote"));

    let dir = tempfile::tempdir().unwrap();
    let saved = save(&mut app, &dir.path().join("cell.docx"));
    let run = HEADING_RUN.replace("Chapter one", "Cell head");
    let quote = format!(r#"<w:p><w:pPr><w:pStyle w:val="Quote"/></w:pPr>{run}</w:p>"#);
    assert!(saved.contains(&quote), "{saved}");
    assert_eq!(text(&app, CELL), "Cell head");
}

#[test]
fn alt_b_sets_a_box_shading_and_a_tab_stop_and_clears_them() {
    let mut app = launch(doc(""));
    let at = Focus::Paragraph(1);
    app.active = 1;
    let boxed = |app: &CanvasApp| {
        let p = app.doc.para_at(at).unwrap();
        let line = p.borders.as_ref().and_then(|b| b.top.clone());
        let line = line.map(|l| (l.style, l.size_eighths_pt, l.color));
        (line, p.shading.clone(), p.tabs.clone())
    };
    let navy = |color: &str| Some(("single".to_string(), Some(6), Some(color.to_string())));
    // 120 mm in twips.
    let stop = TabStop {
        pos_twips: 6803,
        align: TabAlign::Right,
        leader: TabLeader::Dot,
    };
    let plain = (None, None, Vec::new());
    assert_eq!(boxed(&app), plain);

    para_box(&mut app, "sideways");
    assert!(
        app.status.starts_with("Paragraph box: box [RRGGBB]"),
        "{}",
        app.status
    );
    para_box(&mut app, "clear");
    assert_eq!(app.status, "Paragraph box unchanged");
    assert!(!app.dirty());

    para_box(&mut app, "box");
    let borders = app.doc.para_at(at).unwrap().borders.clone().unwrap();
    let sides = [
        &borders.bottom,
        &borders.left,
        &borders.right,
        &borders.between,
    ];
    assert!(sides.iter().all(|side| **side == borders.top));
    assert_eq!(boxed(&app), (navy("1F4E79"), None, Vec::new()));
    para_box(&mut app, "Shade f1f5f9");
    para_box(&mut app, "TAB 120 right dot");
    let full = (
        navy("1F4E79"),
        Some("F1F5F9".to_string()),
        vec![stop.clone()],
    );
    assert_eq!(boxed(&app), full);
    assert_eq!(text(&app, at), "Body text of the contract");

    // Each command is one undo step.
    for _ in 0..3 {
        press(&mut app, KeyCode::Char('z'), CTRL);
    }
    assert_eq!(boxed(&app), plain);
    assert!(!app.dirty());
    for _ in 0..3 {
        press(&mut app, KeyCode::Char('y'), CTRL);
    }
    assert_eq!(boxed(&app), full);

    // The same position again moves the stop instead of adding one; a colour of its own.
    para_box(&mut app, "tab 120mm center");
    para_box(&mut app, "tab 120 right dot");
    para_box(&mut app, "box C00000");
    let full = (navy("C00000"), full.1, full.2);
    assert_eq!(boxed(&app), full);

    let dir = tempfile::tempdir().unwrap();
    let saved = save(&mut app, &dir.path().join("box.docx"));
    assert!(
        saved.contains("<w:pBdr>") && saved.contains(r#"w:fill="F1F5F9""#),
        "{saved}"
    );
    assert!(saved.contains(r#"w:pos="6803""#), "{saved}");
    let reopened = launch(DocxDocument::open(dir.path().join("box.docx")).unwrap());
    assert_eq!(boxed(&reopened), full);

    para_box(&mut app, "clear tabs");
    assert_eq!(boxed(&app), (full.0.clone(), full.1.clone(), Vec::new()));
    para_box(&mut app, "clear shade");
    para_box(&mut app, "clear borders");
    assert_eq!(boxed(&app), plain);
    press(&mut app, KeyCode::Char('z'), CTRL);
    press(&mut app, KeyCode::Char('z'), CTRL);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(boxed(&app), full);
    para_box(&mut app, "clear");
    assert_eq!(boxed(&app), plain);
    let saved = save(&mut app, &dir.path().join("clear.docx"));
    assert!(
        !saved.contains("<w:pBdr>") && !saved.contains("<w:tabs>"),
        "{saved}"
    );
    let reopened = launch(DocxDocument::open(dir.path().join("clear.docx")).unwrap());
    assert_eq!(boxed(&reopened), plain);
}

/// Every paragraph of the canvas, to see that nothing changed.
fn all_text(app: &CanvasApp) -> Vec<String> {
    let paras = app.doc.para_focuses().into_iter();
    paras.map(|at| text(app, at)).collect()
}

fn assert_blocked(app: &CanvasApp, kind: &str, before: &[String]) {
    let wanted = format!("Protected document ({kind}): editing blocked");
    assert_eq!(app.status, wanted);
    assert_eq!((&app.prompt, &app.panel), (&None, &None));
    assert_eq!(all_text(app), before);
    assert!(!app.dirty());
}

#[test]
fn a_read_only_document_refuses_every_edit_up_front_and_still_exports() {
    let mut app = launch(protected("readOnly"));
    let (before, style) = (all_text(&app), app.style.clone());
    assert!(
        app.ribbon_snapshot().lock_badge.as_deref() == Some("LOCK:RO")
            && app
                .ribbon_snapshot()
                .tooltip(docx_cli::canvas::chrome_contract::RibbonCommand::TextViewer)
                .contains("F6")
    );
    let keys = [
        (KeyCode::Char('x'), NONE),
        (KeyCode::Backspace, NONE),
        (KeyCode::Delete, NONE),
        (KeyCode::Enter, NONE),
        (KeyCode::Tab, NONE),
        (KeyCode::Char('b'), CTRL),
        (KeyCode::Char('e'), CTRL),
        (KeyCode::Char('x'), CTRL),
        (KeyCode::Char('h'), CTRL),
        (KeyCode::F(4), NONE),
        (KeyCode::F(5), NONE),
        (KeyCode::F(7), NONE),
        (KeyCode::Char('C'), ALT | SHIFT),
        (KeyCode::Char('Y'), ALT | SHIFT),
        (KeyCode::Char('b'), ALT),
        (KeyCode::Char('g'), ALT),
        (KeyCode::Char('e'), ALT),
        (KeyCode::Char('n'), ALT),
        (KeyCode::Char('t'), ALT),
        (KeyCode::Char('i'), ALT),
        (KeyCode::Char('u'), ALT),
        (KeyCode::Char('f'), ALT),
    ];
    for (code, mods) in keys {
        app.status.clear();
        press(&mut app, code, mods);
        assert_blocked(&app, "readOnly", &before);
        assert!(app.style == style && app.format_painter.is_none());
    }
    app.status.clear();
    app.handle_event(Event::Paste("pasted".to_string()));
    assert_blocked(&app, "readOnly", &before);

    // Moving about, the panels and the PDF of the document as it is all still work.
    press(&mut app, KeyCode::Down, NONE);
    assert_eq!(app.focus(), Focus::Paragraph(1));
    press(&mut app, KeyCode::Char('o'), ALT);
    assert_eq!(app.panel, Some(Panel::Outline));
    press(&mut app, KeyCode::Esc, NONE);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("original.pdf");
    press(&mut app, KeyCode::Char('p'), CTRL);
    let Some(Prompt::ExportPdf(offered)) = app.prompt.clone() else {
        panic!("Ctrl+P asks for a path, not {:?}", app.prompt);
    };
    for _ in offered.chars() {
        press(&mut app, KeyCode::Backspace, NONE);
    }
    type_str(&mut app, &out.display().to_string());
    press(&mut app, KeyCode::Enter, NONE);
    assert!(app.status.starts_with("Exported PDF: "), "{}", app.status);
    assert!(std::fs::read(&out).unwrap().starts_with(b"%PDF"));
    assert_eq!(all_text(&app), before);
    assert!(!app.dirty());
}

#[test]
fn a_forms_document_refuses_typing() {
    let mut app = launch(protected("forms"));
    let before = all_text(&app);
    assert!(app.ribbon_snapshot().lock_badge.as_deref() == Some("LOCK:FORM"));
    type_str(&mut app, "x");
    assert_blocked(&app, "forms", &before);
    press(&mut app, KeyCode::Char('C'), ALT | SHIFT);
    assert_blocked(&app, "forms", &before);
}

#[test]
fn a_comments_document_takes_comments_and_nothing_else() {
    let mut app = launch(protected("comments"));
    let before = all_text(&app);
    assert!(app.ribbon_snapshot().lock_badge.as_deref() == Some("LOCK:CMT"));
    for (code, mods) in [
        (KeyCode::Char('x'), NONE),
        (KeyCode::F(7), NONE),
        (KeyCode::Char('b'), CTRL),
        (KeyCode::Char('b'), ALT),
        (KeyCode::Char('g'), ALT),
        (KeyCode::Char('A'), ALT | SHIFT),
    ] {
        app.status.clear();
        press(&mut app, code, mods);
        assert_blocked(&app, "comments", &before);
    }

    press(&mut app, KeyCode::Char('C'), ALT | SHIFT);
    assert_eq!(app.prompt, Some(Prompt::Comment(String::new())));
    type_str(&mut app, "check the price");
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.status, "Comment added");
    assert_eq!(app.docx().comments().len(), 1);
    assert_eq!(all_text(&app), before);
    assert!(app.dirty());

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("commented.docx");
    save(&mut app, &path);
    let saved = DocxDocument::open(&path).unwrap();
    assert!(
        part(&saved, "word/settings.xml").contains(r#"<w:documentProtection w:edit="comments""#)
    );
    assert_eq!(saved.comments()[0].text, "check the price");
    assert!(app.ribbon_snapshot().lock_badge.as_deref() == Some("LOCK:CMT"));

    // The comments panel still resolves and deletes.
    press(&mut app, KeyCode::Char('c'), ALT);
    assert_eq!(app.panel, Some(Panel::Comments));
}

#[test]
fn a_tracked_changes_document_tracks_typing_and_refuses_what_cannot_be_tracked() {
    let mut app = launch(protected("trackedChanges"));
    assert!(app.track_all_changes);
    assert!(
        app.ribbon_snapshot().track_session
            && app.ribbon_snapshot().lock_badge.as_deref() == Some("LOCK:TRK")
    );
    press(&mut app, KeyCode::Char('E'), CTRL | SHIFT);
    assert!(app.track_all_changes);
    assert_eq!(
        app.status,
        "Protected (trackedChanges): tracking cannot be disabled"
    );

    let before = all_text(&app);
    let refused = "Protected document (trackedChanges): untracked changes blocked";
    for (code, mods) in [
        (KeyCode::Char('Y'), ALT | SHIFT),
        (KeyCode::Char('A'), ALT | SHIFT),
        (KeyCode::Char('g'), ALT),
        (KeyCode::Char('e'), ALT),
        (KeyCode::Char('n'), ALT),
        (KeyCode::Char('t'), ALT),
        (KeyCode::Char('i'), ALT),
        (KeyCode::Char('b'), ALT),
        (KeyCode::Char('u'), ALT),
        (KeyCode::F(7), NONE),
    ] {
        app.status.clear();
        press(&mut app, code, mods);
        assert_eq!(app.status, refused);
        assert_eq!((&app.prompt, &app.panel), (&None, &None));
        assert_eq!(all_text(&app), before);
        assert!(!app.dirty());
    }

    app.active = 1;
    press(&mut app, KeyCode::Home, NONE);
    type_str(&mut app, "new ");
    assert_eq!(
        text(&app, Focus::Paragraph(1)),
        "new Body text of the contract"
    );
    press(&mut app, KeyCode::Char('C'), ALT | SHIFT);
    assert_eq!(app.prompt, Some(Prompt::Comment(String::new())));
    press(&mut app, KeyCode::Esc, NONE);

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tracked.docx");
    let saved = save(&mut app, &path);
    assert!(
        saved.contains("<w:ins ") && saved.contains("new "),
        "{saved}"
    );
    let settings = part(&DocxDocument::open(&path).unwrap(), "word/settings.xml");
    assert!(settings.contains(r#"w:edit="trackedChanges""#));
    assert!(app.track_all_changes);
}

#[test]
fn a_formatting_lock_refuses_formatting_and_lets_plain_text_through() {
    let mut app = launch(doc(
        r#"<w:documentProtection w:edit="none" w:formatting="1" w:enforcement="1"/>"#,
    ));
    let before = all_text(&app);
    assert!(app.ribbon_snapshot().lock_badge.as_deref() == Some("LOCK:FMT"));
    press(&mut app, KeyCode::Down, NONE);
    let style = app.style.clone();
    for (code, mods) in [
        (KeyCode::Char('b'), CTRL),
        (KeyCode::Char('i'), CTRL),
        (KeyCode::Char('u'), CTRL),
        (KeyCode::Char('l'), CTRL),
        (KeyCode::Char('e'), CTRL),
        (KeyCode::Char('r'), CTRL),
        (KeyCode::Char('j'), CTRL),
        (KeyCode::F(3), NONE),
        (KeyCode::F(4), NONE),
        (KeyCode::F(5), NONE),
        (KeyCode::F(7), NONE),
        (KeyCode::Char('b'), ALT),
        (KeyCode::Char('f'), ALT),
        (KeyCode::Char('h'), ALT),
        (KeyCode::Char('k'), ALT),
        (KeyCode::Char('l'), ALT),
        (KeyCode::Char('u'), ALT),
        (KeyCode::Char('1'), ALT),
        (KeyCode::Char('['), ALT),
        (KeyCode::Char(']'), ALT),
    ] {
        app.status.clear();
        press(&mut app, code, mods);
        assert_eq!(
            app.status,
            "Protected document (formatting): formatting blocked"
        );
        assert_eq!((&app.prompt, &app.panel), (&None, &None));
        assert_eq!(all_text(&app), before);
        assert!(!app.dirty(), "{code:?}");
    }
    assert_eq!(app.style, style);

    press(&mut app, KeyCode::End, NONE);
    type_str(&mut app, " as agreed");
    assert_eq!(
        text(&app, Focus::Paragraph(1)),
        "Body text of the contract as agreed"
    );
    let dir = tempfile::tempdir().unwrap();
    let saved = save(&mut app, &dir.path().join("plain.docx"));
    assert!(
        saved.contains("as agreed") && !saved.contains("<w:ins "),
        "{saved}"
    );
}

#[test]
fn an_unenforced_protection_locks_nothing() {
    let mut app = launch(doc(
        r#"<w:documentProtection w:edit="readOnly" w:enforcement="0"/>"#,
    ));
    assert!(app.ribbon_snapshot().lock_badge.is_none());
    type_str(&mut app, "x");
    assert_eq!(text(&app, Focus::Paragraph(0)), "xChapter one");
    assert!(app.dirty() && !app.track_all_changes);
}
