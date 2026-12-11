//! `--text-ui` paragraph editing: cursor, footer prompt, insert / delete, undo / redo, track
//! changes, save, quit guard and the `F6` hand-over, driven through a headless `App`.

use std::time::SystemTime;

use bitefoundry_docx::{
    BodyBlock, DocEdit, DocxDocument, OpcConfig, ParagraphData, StyledRunInput,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use docx_cli::{
    canvas::{
        layout::runs_from_paragraph, CanvasApp, CanvasExit, CanvasLaunch, CanvasViewState,
        ExitRequest,
    },
    tui::{materialize_for_text, App},
};
use ratatui::{
    backend::TestBackend,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind},
    Terminal,
};

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const W: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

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

const RICH: &str = "Bold head\tmid\ndle italic tail";
const NESTED: &str = "/body/tbl[1]/tr[1]/tc[2]/tbl[1]/tr[1]/tc[1]/p[1]";

/// A centred paragraph of three runs (bold, plain with a tab and a line break, red italic), a
/// plain one, a table whose second cell holds a nested table, and a last paragraph.
fn doc(protection: &str) -> DocxDocument {
    let cell = |inner: &str| {
        format!(r#"<w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr>{inner}</w:tc>"#)
    };
    let tbl = |cells: &str| {
        format!(
            r#"<w:tbl><w:tblPr><w:tblW w:w="0" w:type="auto"/></w:tblPr><w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid><w:tr>{cells}</w:tr></w:tbl>"#
        )
    };
    let p = |t: &str| format!("<w:p><w:r><w:t xml:space=\"preserve\">{t}</w:t></w:r></w:p>");
    let nested = tbl(&format!(
        "{}{}",
        cell(&p("nested one")),
        cell(&p("nested two"))
    ));
    let table = tbl(&format!(
        "{}{}",
        cell(&p("cell one")),
        cell(&format!("{}{nested}{}", p("outer"), p("after nested")))
    ));
    let rich = r#"<w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">Bold head</w:t></w:r><w:r><w:tab/><w:t>mid</w:t><w:br/><w:t xml:space="preserve">dle </w:t></w:r><w:r><w:rPr><w:i/><w:color w:val="FF0000"/></w:rPr><w:t>italic tail</w:t></w:r></w:p>"#;
    let body = format!(
        r#"{rich}{}{table}{}<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>"#,
        p("Second paragraph"),
        p("the end")
    );
    let parts = [
        (
            "[Content_Types].xml",
            format!(
                r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/><Override PartName="/word/settings.xml" ContentType="{WML}.settings+xml"/></Types>"#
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
                r#"{HEAD}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Type="{REL}/settings" Target="settings.xml"/></Relationships>"#
            ),
        ),
        (
            "word/document.xml",
            format!("{HEAD}<w:document {W}><w:body>{body}</w:body></w:document>"),
        ),
        (
            "word/settings.xml",
            format!(r#"{HEAD}<w:settings {W}><w:zoom w:percent="100"/>{protection}</w:settings>"#),
        ),
    ];
    DocxDocument::from_bytes(zip(&parts), OpcConfig::default()).unwrap()
}

fn protected(edit: &str) -> DocxDocument {
    doc(&format!(
        r#"<w:documentProtection w:edit="{edit}" w:enforcement="1"/>"#
    ))
}

fn app_of(doc: DocxDocument) -> App {
    let styles = SemanticStyles::new(editorial_dark());
    App::from_doc("test.docx".to_string(), doc, styles, true, false)
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(app: &mut App, ch: char) {
    app.handle_key(key(KeyCode::Char(ch)));
}

fn ctrl(app: &mut App, ch: char) {
    app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL));
}

fn type_str(app: &mut App, text: &str) {
    text.chars().for_each(|ch| press(app, ch));
}

fn enter(app: &mut App) {
    app.handle_key(key(KeyCode::Enter));
}

fn screen(app: &mut App, width: u16, height: u16) -> (String, (u16, u16)) {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    let frame = terminal.draw(|f| app.draw(f)).unwrap();
    let mut out = String::new();
    for y in 0..height {
        for x in 0..width {
            out.push_str(frame.buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    let caret = terminal.get_cursor_position().unwrap();
    (out, (caret.x, caret.y))
}

fn paras(doc: &DocxDocument) -> Vec<&ParagraphData> {
    fn walk<'a>(blocks: &'a [BodyBlock], out: &mut Vec<&'a ParagraphData>) {
        for block in blocks {
            match block {
                BodyBlock::Paragraph(p) => out.push(p),
                BodyBlock::Table(t) => {
                    for cell in t.rows.iter().flat_map(|r| &r.cells) {
                        walk(&cell.blocks, out);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(doc.blocks(), &mut out);
    out
}

fn runs_at(doc: &DocxDocument, path: &str) -> Vec<StyledRunInput> {
    let para = paras(doc).into_iter().find(|p| p.path == path);
    runs_from_paragraph(para.unwrap_or_else(|| panic!("no paragraph at {path}")))
}

fn text_at(doc: &DocxDocument, path: &str) -> String {
    runs_at(doc, path).iter().map(|r| r.text.as_str()).collect()
}

fn set_text(path: &str, text: &str) -> DocEdit {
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
        edit_hyperlinks: false,
        preserve_base_style: true,
    }
}

#[test]
fn the_cursor_walks_body_cell_and_nested_cell_paragraphs_and_stays_in_view() {
    let mut app = app_of(doc(""));
    let expected: Vec<String> = paras(app.doc()).iter().map(|p| p.path.clone()).collect();
    assert_eq!(expected.len(), 8);
    assert!(expected.contains(&NESTED.to_string()));
    assert_eq!(app.cursor_path(), Some("/body/p[1]"));

    let mut walked = Vec::new();
    for (i, code) in [KeyCode::Char('j'), KeyCode::Down]
        .iter()
        .cycle()
        .enumerate()
    {
        walked.push(app.cursor_path().unwrap().to_string());
        if i == expected.len() {
            break;
        }
        app.handle_key(key(*code));
        screen(&mut app, 80, 6);
    }
    // One more step than there are paragraphs: the cursor stays on the last one.
    assert_eq!(walked[..expected.len()], expected[..]);
    assert_eq!(walked.last().map(String::as_str), Some("/body/p[3]"));
    // `reveal_selected` scrolled the short viewport down to the last paragraph.
    assert!(app.state.scroll > 0);
    let (text, _) = screen(&mut app, 80, 6);
    assert!(text.contains("the end"), "{text}");

    app.handle_key(key(KeyCode::Up));
    press(&mut app, 'k');
    assert_eq!(
        app.cursor_path(),
        Some(NESTED.replace("tc[1]", "tc[2]").as_str())
    );
    press(&mut app, 'g');
    assert_eq!(app.state.scroll, 0);

    // A click on the first body row puts the cursor back on that paragraph.
    screen(&mut app, 80, 20);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 30,
        row: 1,
        modifiers: KeyModifiers::NONE,
    });
    assert_eq!(app.cursor_path(), Some("/body/p[1]"));
}

#[test]
fn an_unchanged_edit_is_a_no_op_and_a_partial_edit_keeps_formatting_tabs_and_breaks() {
    let mut app = app_of(doc(""));
    let before = app.doc().source_bytes().to_vec();
    enter(&mut app);
    assert_eq!(app.prompt_text().as_deref(), Some(RICH));
    // A tab and a line break take one cell each, so the caret column is exact.
    let (text, caret) = screen(&mut app, 60, 6);
    assert!(
        text.contains("edit: Bold head→mid↵dle italic tail"),
        "{text}"
    );
    assert_eq!(
        caret,
        (" edit: ".len() as u16 + RICH.chars().count() as u16, 5)
    );
    // In a footer narrower than the text the window follows the caret.
    let (text, caret) = screen(&mut app, 20, 6);
    assert!(text.contains("italic tail") && caret.0 < 20, "{text}");
    enter(&mut app);
    assert!(app.prompt_text().is_none() && !app.is_dirty());
    assert_eq!(app.doc().source_bytes(), before);

    // Cancel once, then type inside the bold run.
    press(&mut app, 'e');
    press(&mut app, 'x');
    app.handle_key(key(KeyCode::Esc));
    assert!(app.prompt_text().is_none() && !app.is_dirty());
    press(&mut app, 'e');
    app.handle_key(key(KeyCode::Home));
    (0..5).for_each(|_| app.handle_key(key(KeyCode::Right)));
    type_str(&mut app, "new ");
    enter(&mut app);
    assert!(app.is_dirty());
    // Then replace two characters at the end of the plain run.
    press(&mut app, 'e');
    (0..12).for_each(|_| app.handle_key(key(KeyCode::Left)));
    app.handle_key(key(KeyCode::Backspace));
    app.handle_key(key(KeyCode::Delete));
    app.paste("E\r\n");
    assert_eq!(
        app.prompt_text().as_deref(),
        Some("Bold new head\tmid\ndlEitalic tail")
    );
    enter(&mut app);

    let runs = runs_at(app.doc(), "/body/p[1]");
    assert_eq!(
        text_at(app.doc(), "/body/p[1]"),
        "Bold new head\tmid\ndlEitalic tail"
    );
    // Each run keeps its own formatting. (The engine files the tab under the run before it.)
    let run_of = |word: &str| runs.iter().find(|r| r.text.contains(word)).unwrap();
    assert_eq!(runs.len(), 3, "{runs:?}");
    assert!(run_of("Bold new head").bold && !run_of("Bold new head").italic);
    assert!(!run_of("mid\ndlE").bold && !run_of("mid\ndlE").italic);
    let tail = run_of("italic tail");
    assert_eq!(tail.text, "italic tail");
    assert!(tail.italic && !tail.bold && tail.color.as_deref() == Some("FF0000"));
    let xml = String::from_utf8(app.doc().read_part_bytes("word/document.xml").unwrap()).unwrap();
    assert!(xml.contains("<w:tab/>") && xml.contains("<w:br/>"), "{xml}");
    assert!(xml.contains(r#"<w:jc w:val="center"/>"#), "{xml}");
}

#[test]
fn insert_delete_undo_and_redo() {
    let mut app = app_of(doc(""));
    press(&mut app, 'j');
    press(&mut app, 'i');
    type_str(&mut app, "Inserted");
    enter(&mut app);
    assert_eq!(app.cursor_path(), Some("/body/p[3]"));
    assert_eq!(text_at(app.doc(), "/body/p[3]"), "Inserted");
    assert_eq!(text_at(app.doc(), "/body/p[4]"), "the end");
    assert!(app.is_dirty());

    // In a nested cell too.
    (0..3).for_each(|_| press(&mut app, 'j'));
    assert_eq!(app.cursor_path(), Some(NESTED));
    press(&mut app, 'i');
    type_str(&mut app, "deep");
    enter(&mut app);
    let deep = NESTED.replace("p[1]", "p[2]");
    assert_eq!(app.cursor_path(), Some(deep.as_str()));
    assert_eq!(text_at(app.doc(), &deep), "deep");

    press(&mut app, 'u');
    assert_eq!(paras(app.doc()).len(), 9);
    // The undone paragraph is gone, so the cursor moves to one that exists.
    let cursor = app.cursor_path().unwrap().to_string();
    assert!(
        paras(app.doc()).iter().any(|p| p.path == cursor),
        "{cursor}"
    );
    ctrl(&mut app, 'z');
    assert_eq!(paras(app.doc()).len(), 8);
    assert_eq!(text_at(app.doc(), "/body/p[3]"), "the end");
    ctrl(&mut app, 'y');
    ctrl(&mut app, 'y');
    assert_eq!(text_at(app.doc(), &deep), "deep");
    ctrl(&mut app, 'y');
    let (text, _) = screen(&mut app, 80, 12);
    assert!(text.contains("Nothing to redo"), "{text}");

    // Delete a middle paragraph: the cursor stays on the one that took its place.
    (0..12).for_each(|_| press(&mut app, 'k'));
    press(&mut app, 'j');
    press(&mut app, 'd');
    assert_eq!(app.cursor_path(), Some("/body/p[2]"));
    assert_eq!(text_at(app.doc(), "/body/p[2]"), "Inserted");
    // Delete the last paragraph: the cursor lands on the one before it, in the table.
    (0..12).for_each(|_| press(&mut app, 'j'));
    assert_eq!(app.cursor_path(), Some("/body/p[3]"));
    press(&mut app, 'd');
    assert_eq!(app.cursor_path(), Some("/body/tbl[1]/tr[1]/tc[2]/p[2]"));
    assert_eq!(paras(app.doc()).len(), 8);
    press(&mut app, 'u');
    assert_eq!(text_at(app.doc(), "/body/p[3]"), "the end");
    // A new edit drops the redo history.
    press(&mut app, 'j');
    press(&mut app, 'i');
    enter(&mut app);
    ctrl(&mut app, 'y');
    assert_eq!(text_at(app.doc(), "/body/p[3]"), "the end");
    assert_eq!(paras(app.doc()).len(), 10);

    // With a drawer open the edit keys stay with the drawer.
    press(&mut app, 'o');
    press(&mut app, 'd');
    press(&mut app, 'i');
    assert!(app.prompt_text().is_none());
    assert_eq!(text_at(app.doc(), "/body/p[3]"), "the end");
}

#[test]
fn t_tracks_edits_and_an_enforced_tracked_changes_document_always_does() {
    let mut app = app_of(doc(""));
    assert!(!app.effective_track_changes());
    assert!(!screen(&mut app, 100, 8).0.contains("[track]"));
    press(&mut app, 't');
    assert!(app.effective_track_changes());
    assert!(screen(&mut app, 100, 8).0.contains("[track]"));
    press(&mut app, 'e');
    press(&mut app, '!');
    enter(&mut app);
    let tracked = app.doc().revisions().len();
    assert!(tracked > 0);
    press(&mut app, 't');
    assert!(!app.effective_track_changes());
    press(&mut app, 'j');
    press(&mut app, 'e');
    press(&mut app, '?');
    enter(&mut app);
    assert_eq!(app.doc().revisions().len(), tracked);
    assert_eq!(text_at(app.doc(), "/body/p[2]"), "Second paragraph?");

    let mut app = app_of(protected("trackedChanges"));
    assert!(app.effective_track_changes());
    press(&mut app, 't');
    assert!(app.effective_track_changes());
    let (text, _) = screen(&mut app, 100, 8);
    assert!(
        text.contains("[track]") && text.contains("enforced"),
        "{text}"
    );
    press(&mut app, 'd');
    assert!(app.is_dirty() && !app.doc().revisions().is_empty());
}

#[test]
fn ctrl_s_saves_in_place_and_asks_an_untitled_document_for_a_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saved.docx");
    std::fs::write(&path, doc("").source_bytes()).unwrap();
    let mut app = App::open(&path, SemanticStyles::new(editorial_dark())).unwrap();
    press(&mut app, 'e');
    type_str(&mut app, " kept");
    enter(&mut app);
    assert!(app.is_dirty());
    ctrl(&mut app, 's');
    assert!(!app.is_dirty());
    let (text, _) = screen(&mut app, 100, 8);
    assert!(
        text.contains("Saved") && !text.contains("[modified]"),
        "{text}"
    );
    let reopened = DocxDocument::open(&path).unwrap();
    assert_eq!(text_at(&reopened, "/body/p[1]"), format!("{RICH} kept"));
    let left: Vec<_> = std::fs::read_dir(dir.path()).unwrap().collect();
    assert_eq!(left.len(), 1, "the temp file is gone");

    let mut app = app_of(DocxDocument::create_blank().unwrap());
    press(&mut app, 'i');
    type_str(&mut app, "first words");
    enter(&mut app);
    ctrl(&mut app, 's');
    assert_eq!(app.prompt_text().as_deref(), Some(""));
    enter(&mut app);
    assert!(app.is_dirty(), "an empty name saves nothing");
    ctrl(&mut app, 's');
    let named = dir.path().join("named.docx");
    app.paste(&format!("{}\nignored", named.display()));
    assert!(screen(&mut app, 200, 8).0.contains("save as: "));
    enter(&mut app);
    assert!(!app.is_dirty());
    assert!(screen(&mut app, 100, 8).0.contains(" named.docx "));
    let reopened = DocxDocument::open(&named).unwrap();
    assert!(paras(&reopened)
        .iter()
        .any(|p| text_at(&reopened, &p.path) == "first words"));
    // The name is remembered: the next save does not ask.
    press(&mut app, 'd');
    ctrl(&mut app, 's');
    assert!(app.prompt_text().is_none() && !app.is_dirty());
}

#[test]
fn unsaved_edits_need_q_twice_and_esc_never_discards_them() {
    let mut app = app_of(doc(""));
    press(&mut app, 'd');
    assert!(app.is_dirty());
    app.handle_key(key(KeyCode::Esc));
    app.handle_key(key(KeyCode::Esc));
    assert!(!app.quit);
    press(&mut app, 'q');
    assert!(!app.quit);
    let (text, _) = screen(&mut app, 100, 8);
    assert!(text.contains("Unsaved edits: Ctrl+S saves"), "{text}");
    app.handle_key(key(KeyCode::Esc));
    press(&mut app, 'q');
    assert!(!app.quit, "Esc disarmed the quit");
    press(&mut app, 'q');
    assert!(app.quit);

    let mut app = app_of(doc(""));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.quit);
}

#[test]
fn f2_and_shift_space_compose_hangul_in_the_prompt() {
    let mut app = app_of(doc(""));
    press(&mut app, 'j');
    press(&mut app, 'e');
    app.handle_key(key(KeyCode::Home));
    app.handle_key(key(KeyCode::F(2)));
    // The wide glyph leaves a blank trailing cell in the test buffer.
    assert!(screen(&mut app, 80, 8)
        .0
        .replace(' ', "")
        .contains("한edit:"));
    type_str(&mut app, "gksrmf");
    assert_eq!(app.prompt_text().as_deref(), Some("한글Second paragraph"));
    // Backspace takes one jamo off the syllable being composed.
    app.handle_key(key(KeyCode::Backspace));
    assert_eq!(app.prompt_text().as_deref(), Some("한그Second paragraph"));
    press(&mut app, 'f');
    app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::SHIFT));
    type_str(&mut app, " gk ");
    enter(&mut app);
    assert_eq!(text_at(app.doc(), "/body/p[2]"), "한글 gk Second paragraph");
}

#[test]
fn the_engine_refuses_edits_of_a_protected_document_and_the_footer_says_why() {
    for (kind, why) in [
        ("readOnly", "read-only"),
        ("comments", "comments only"),
        ("forms", "form fields only"),
    ] {
        for action in ['e', 'i', 'd'] {
            let mut app = app_of(protected(kind));
            let before = app.doc().source_bytes().to_vec();
            press(&mut app, 'j');
            press(&mut app, action);
            if action != 'd' {
                press(&mut app, 'x');
                enter(&mut app);
            }
            let (text, _) = screen(&mut app, 100, 8);
            assert!(
                text.contains(&format!("document is protected ({why})")),
                "{kind} {action}: {text}"
            );
            assert!(!app.is_dirty(), "{kind} {action}");
            assert_eq!(app.doc().source_bytes(), before, "{kind} {action}");
            assert_eq!(app.cursor_path(), Some("/body/p[2]"), "{kind} {action}");
            ctrl(&mut app, 'z');
            assert_eq!(app.doc().source_bytes(), before, "nothing to undo");
        }
    }
    // Tracked-changes protection refuses nothing here: the engine records the same edits as
    // revisions, whether or not tracking was asked for.
    let tracked = protected("trackedChanges");
    let untracked = materialize_for_text(&tracked, &[set_text("/body/p[2]", "x")], "tester", false);
    assert!(untracked.is_ok_and(|doc| !doc.revisions().is_empty()));
    let mut app = app_of(tracked);
    press(&mut app, 'e');
    press(&mut app, 'x');
    enter(&mut app);
    assert!(app.is_dirty() && !app.doc().revisions().is_empty());
}

#[test]
fn f6_applies_canvas_edits_for_the_text_editor_or_opens_it_read_only() {
    // The canvas edits apply: the text editor continues from the edited document.
    let pending = vec![set_text("/body/p[2]", "from the canvas")];
    let applied = materialize_for_text(&doc(""), &pending, "tester", true).unwrap();
    assert!(text_at(&applied, "/body/p[2]").contains("from the canvas"));
    assert!(
        !applied.revisions().is_empty(),
        "the canvas track-changes state applies"
    );

    // They do not apply: the document and the edits stay as they are, and the visit is read-only.
    let locked = protected("readOnly");
    let before = locked.source_bytes().to_vec();
    let err = materialize_for_text(&locked, &pending, "tester", false)
        .err()
        .expect("a read-only document refuses the canvas edits");
    assert_eq!(locked.source_bytes(), before);
    let styles = SemanticStyles::new(editorial_dark());
    let mut app = App::from_doc("test.docx".to_string(), locked, styles, true, true);
    app.set_read_only(&err);
    let (text, _) = screen(&mut app, 200, 8);
    assert!(text.contains("document is protected (read-only)"), "{text}");
    assert!(text.contains("F6 returns to canvas"), "{text}");
    for action in ['e', 'i', 'd', 'u', 't'] {
        press(&mut app, action);
    }
    enter(&mut app);
    ctrl(&mut app, 's');
    ctrl(&mut app, 'z');
    assert!(app.prompt_text().is_none() && !app.effective_track_changes());
    assert_eq!(app.doc().source_bytes(), before);
    assert!(screen(&mut app, 200, 8).0.contains("F6 returns to canvas"));
    press(&mut app, 'q');
    assert!(
        !app.quit
            && screen(&mut app, 200, 8)
                .0
                .contains("Unsaved edits: F6 returns")
    );
    app.handle_key(key(KeyCode::F(6)));
    assert!(app.switch_to_canvas && !app.quit);
}

#[test]
fn the_canvas_view_state_carries_track_changes_and_the_disk_stamp() {
    let launch = |view_state: Option<CanvasViewState>| {
        let launch = CanvasLaunch {
            path: None,
            author: "tester".to_string(),
            caps: TerminalGraphicsCaps {
                protocol: TerminalImageProtocol::Sixel,
                cell_px: (10, 20),
                cell_px_exact: true,
            },
            pending_edits: Vec::new(),
            hangul_mode: false,
            dirty: false,
            view_state,
        };
        CanvasApp::new(doc(""), launch, (110, 32))
    };
    let exit_state = |mut app: CanvasApp| {
        app.exit = Some(ExitRequest::SwitchToText);
        match app.into_exit() {
            CanvasExit::SwitchToText { view_state, .. } => view_state,
            CanvasExit::Quit => panic!("F6 hands the document over"),
        }
    };

    let fresh = launch(None);
    assert!(!fresh.track_all_changes && !fresh.external_change);
    assert_eq!(exit_state(fresh), CanvasViewState::default());
    assert!(!launch(Some(CanvasViewState::default())).track_all_changes);

    let stamp = Some((SystemTime::UNIX_EPOCH, 7));
    let carried = CanvasViewState {
        track_all_changes: true,
        disk_stamp: stamp,
        external_change: true,
        ..CanvasViewState::default()
    };
    let app = launch(Some(carried.clone()));
    assert!(app.track_all_changes && app.external_change);
    assert_eq!(exit_state(app), carried);
}
