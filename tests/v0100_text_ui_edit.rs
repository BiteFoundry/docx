//! `--text-ui` paragraph editing: cursor, footer prompt, insert / delete, undo / redo, track
//! changes, save, quit guard and the `F6` hand-over, driven through a headless `App`.

use std::time::SystemTime;

use bitefoundry_docx::{
    tui::{DocHit, RevisionViewMode},
    BodyBlock, DocEdit, DocxDocument, NoteKind, OpcConfig, ParagraphData, StyledRunInput,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use docx_cli::{
    canvas::{
        layout::runs_from_paragraph, CanvasApp, CanvasExit, CanvasLaunch, CanvasViewState,
        ExitRequest,
    },
    tui::{apply_text_return_to_view_state, materialize_for_text, App, Drawer},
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
    package(&body, protection, &[], "")
}

fn package(body: &str, protection: &str, extras: &[(&str, String)], links: &str) -> DocxDocument {
    let mut overrides = String::new();
    let mut rels = String::new();
    for (path, _) in extras {
        let name = path.strip_prefix("word/").unwrap();
        let kind = name.strip_suffix(".xml").unwrap();
        overrides += &format!(r#"<Override PartName="/{path}" ContentType="{WML}.{kind}+xml"/>"#);
        rels += &format!(r#"<Relationship Id="{kind}" Type="{REL}/{kind}" Target="{name}"/>"#);
    }
    let mut parts = vec![
        (
            "[Content_Types].xml",
            format!(
                r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/><Override PartName="/word/settings.xml" ContentType="{WML}.settings+xml"/>{overrides}</Types>"#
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
                r#"{HEAD}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId2" Type="{REL}/settings" Target="settings.xml"/>{rels}{links}</Relationships>"#
            ),
        ),
        (
            "word/document.xml",
            format!("{HEAD}<w:document {W} xmlns:r=\"{REL}\"><w:body>{body}</w:body></w:document>"),
        ),
        (
            "word/settings.xml",
            format!(r#"{HEAD}<w:settings {W}><w:zoom w:percent="100"/>{protection}</w:settings>"#),
        ),
    ];
    parts.extend_from_slice(extras);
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

    let stamp = Some(bitefoundry_runtime::watch::FileStamp {
        modified: Some(SystemTime::UNIX_EPOCH),
        len: 7,
    });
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

#[test]
fn comments_use_the_selected_paragraph_and_drawer_entry() {
    let mut app = app_of(doc(""));
    press(&mut app, 'j');
    press(&mut app, 'c');
    for ch in ['e', 'i', 'r', 'x', 'd'] {
        press(&mut app, ch);
        assert!(app.prompt_text().is_none());
    }
    for text in ["   ", "review"] {
        press(&mut app, 'a');
        app.paste(text);
        enter(&mut app);
        assert_eq!(app.is_dirty(), !text.trim().is_empty());
    }
    let root = &app.doc().comments()[0];
    assert_eq!(root.anchor_path.as_deref(), Some("/body/p[2]"));
    assert_eq!(root.text, "review");
    let id = root.id.clone();
    for text in [" ", "done"] {
        press(&mut app, 'r');
        app.paste(text);
        enter(&mut app);
    }
    assert_eq!(app.doc().comments().len(), 2);
    let reply = &app.doc().comments()[1];
    assert_eq!(reply.parent_id.as_deref(), Some(id.as_str()));
    assert_eq!(reply.text, "done");
    let screen_text = screen(&mut app, 120, 12).0;
    assert!(screen_text.lines().nth(3).unwrap().starts_with("   #"));
    for resolved in [true, false] {
        press(&mut app, 'x');
        assert_eq!(app.doc().comments()[0].resolved, resolved);
        assert_eq!(screen(&mut app, 120, 12).0.contains("[resolved]"), resolved);
    }
    app.handle_key(key(KeyCode::Down));
    press(&mut app, 'd');
    assert_eq!(app.doc().comments().len(), 1);
    assert_eq!(app.selected, 0);
    press(&mut app, 'd');
    assert!(app.doc().comments().is_empty());
    assert_eq!(text_at(app.doc(), "/body/p[2]"), "Second paragraph");
    press(&mut app, 'u');
    assert_eq!(app.doc().comments().len(), 1);
}

#[test]
fn revisions_show_the_change_jump_and_review_one_or_all() {
    let tracked =
        || materialize_for_text(&doc(""), &[set_text("/body/p[2]", "XYZ")], "Sam", true).unwrap();
    for (one, all, expected) in [('a', 'A', "XYZ"), ('x', 'X', "Second paragraph")] {
        let mut app = app_of(tracked());
        press(&mut app, 'ㅍ');
        let shown = screen(&mut app, 120, 12).0;
        assert!(
            shown.contains("ins Sam: XYZ") && shown.contains("del Sam: Second paragraph"),
            "{shown}"
        );
        app.handle_key(key(KeyCode::Down));
        enter(&mut app);
        assert_eq!(app.cursor_path(), Some("/body/p[2]"));
        let id = app.doc().revisions()[1].id.clone();
        press(&mut app, one);
        assert!(app.is_dirty());
        assert_eq!(app.selected, 0);
        assert_eq!(app.doc().revisions().len(), 1);
        assert_ne!(app.doc().revisions()[0].id, id);
        press(&mut app, 'u');
        assert_eq!(app.doc().revisions().len(), 2);
        press(&mut app, all);
        assert!(app.doc().revisions().is_empty());
        assert_eq!(text_at(app.doc(), "/body/p[2]"), expected);
    }
}

fn file_app() -> (tempfile::TempDir, std::path::PathBuf, App) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("review.docx");
    std::fs::write(&path, doc("").source_bytes()).unwrap();
    let app = App::open(&path, SemanticStyles::new(editorial_dark())).unwrap();
    (dir, path, app)
}

#[test]
fn read_only_canvas_visit_keeps_review_items_and_dirty_edits() {
    let (_dir, path, mut app) = file_app();
    press(&mut app, 't');
    press(&mut app, 'e');
    press(&mut app, '!');
    enter(&mut app);
    press(&mut app, 'c');
    press(&mut app, 'a');
    app.paste("check");
    enter(&mut app);
    assert!(!app.doc().revisions().is_empty());
    let before = app.doc().source_bytes().to_vec();
    app.set_read_only("pending canvas edits");
    for ch in "arxdvaxAX".chars() {
        press(&mut app, ch);
        assert!(app.prompt_text().is_none());
    }
    std::fs::write(path, DocxDocument::create_blank().unwrap().source_bytes()).unwrap();
    app.handle_key(key(KeyCode::F(10)));
    press(&mut app, 'y');
    assert_eq!(app.doc().source_bytes(), before);
    assert!(app.is_dirty());
}

#[test]
fn disk_change_notifies_once_and_clean_reload_clamps_the_cursor() {
    let (_dir, path, mut app) = file_app();
    press(&mut app, 'j');
    assert!(!app.check_external_change());
    let external = DocxDocument::create_blank().unwrap();
    std::fs::write(&path, external.source_bytes()).unwrap();
    assert!(app.check_external_change());
    assert!(screen(&mut app, 120, 8)
        .0
        .contains("File changed on disk — F10 reloads"));
    assert!(!app.check_external_change());
    app.handle_key(key(KeyCode::F(10)));
    assert_eq!(app.doc().source_bytes(), external.source_bytes());
    assert_eq!(
        app.cursor_path(),
        paras(&external).last().map(|p| p.path.as_str())
    );
    assert!(!app.is_dirty() && !app.check_external_change());
    assert!(screen(&mut app, 120, 8).0.contains("Reloaded"));
    std::fs::write(&path, b"invalid file").unwrap();
    app.handle_key(key(KeyCode::F(10)));
    assert_eq!(app.doc().source_bytes(), external.source_bytes());
    assert!(screen(&mut app, 120, 8).0.contains("Reload failed"));
}

#[test]
fn external_save_can_cancel_reload_or_overwrite() {
    let (_dir, path, mut app) = file_app();
    let external = DocxDocument::create_blank().unwrap();
    press(&mut app, 'd');
    let local = app.doc().source_bytes().to_vec();
    std::fs::write(&path, external.source_bytes()).unwrap();
    for cancel in [KeyCode::Esc, KeyCode::Char('q')] {
        ctrl(&mut app, 's');
        assert!(screen(&mut app, 120, 8)
            .0
            .contains("o overwrite, F10 reload, Esc cancel"));
        app.handle_key(key(cancel));
        assert_eq!(std::fs::read(&path).unwrap(), external.source_bytes());
        app.handle_key(key(KeyCode::F(10)));
        assert!(screen(&mut app, 120, 8).0.contains("press y to reload"));
        app.handle_key(key(cancel));
        assert_eq!(app.doc().source_bytes(), local);
        assert!(app.is_dirty() && !app.quit);
    }
    ctrl(&mut app, 's');
    press(&mut app, 'o');
    assert_eq!(std::fs::read(&path).unwrap(), local);
    assert!(!app.is_dirty() && !app.check_external_change());
    press(&mut app, 'd');
    std::fs::write(&path, external.source_bytes()).unwrap();
    ctrl(&mut app, 's');
    app.handle_key(key(KeyCode::F(10)));
    assert!(screen(&mut app, 120, 8).0.contains("press y to reload"));
    press(&mut app, 'Y');
    assert_eq!(app.doc().source_bytes(), external.source_bytes());
    press(&mut app, 'u');
    assert!(!app.is_dirty() && screen(&mut app, 120, 8).0.contains("Nothing to undo"));
}

#[test]
fn f6_preserves_a_disk_change_even_before_the_canvas_polls() {
    for poll in [false, true] {
        let (_dir, path, _) = file_app();
        let mut canvas = CanvasApp::new(
            DocxDocument::open(&path).unwrap(),
            CanvasLaunch {
                path: Some(path.clone()),
                author: "Sam".into(),
                caps: TerminalGraphicsCaps {
                    protocol: TerminalImageProtocol::Sixel,
                    cell_px: (10, 20),
                    cell_px_exact: true,
                },
                pending_edits: vec![],
                hangul_mode: false,
                dirty: false,
                view_state: None,
            },
            (110, 32),
        );
        let external = DocxDocument::create_blank().unwrap();
        std::fs::write(&path, external.source_bytes()).unwrap();
        if poll {
            assert!(canvas.disk_changed());
        }
        canvas.handle_key(key(KeyCode::F(6)));
        let CanvasExit::SwitchToText {
            doc,
            path: returned,
            view_state,
            ..
        } = canvas.into_exit()
        else {
            panic!("F6 should switch to text")
        };
        let mut app = app_of(doc);
        app.apply_view_state(returned, Some(&view_state));
        ctrl(&mut app, 's');
        assert!(screen(&mut app, 120, 8).0.contains("o overwrite"));
        assert_eq!(std::fs::read(&path).unwrap(), external.source_bytes());
        app.handle_key(key(KeyCode::F(10)));
        assert_eq!(app.doc().source_bytes(), external.source_bytes());
    }
}

#[test]
fn missing_file_during_replacement_keeps_the_f6_stamp_without_an_alert() {
    let (_dir, path, mut app) = file_app();
    let old = bitefoundry_runtime::watch::FileStamp::capture(&path).unwrap();
    let tmp = path.with_extension("tmp");
    std::fs::rename(&path, &tmp).unwrap();
    assert!(!app.check_external_change());
    let mut view = None;
    apply_text_return_to_view_state(&mut view, &app);
    assert_eq!(view.as_ref().unwrap().disk_stamp, Some(old));
    assert!(!view.as_ref().unwrap().external_change);
    std::fs::rename(tmp, &path).unwrap();
    assert!(!app.check_external_change());
    std::fs::write(&path, DocxDocument::create_blank().unwrap().source_bytes()).unwrap();
    assert!(app.check_external_change());
    assert!(!app.check_external_change());
    apply_text_return_to_view_state(&mut view, &app);
    let view = view.unwrap();
    assert!(view.external_change);
    assert_eq!(
        view.disk_stamp,
        bitefoundry_runtime::watch::FileStamp::capture(&path)
    );
}

#[test]
fn search_counts_occurrences_through_wrap_resize_and_revision_modes() {
    let mut app = app_of(package(
        "<w:p><w:r><w:t>needle_needle_1234567890123456789needle</w:t></w:r></w:p>",
        "",
        &[],
        "",
    ));
    type_str(&mut app, "/needle");
    screen(&mut app, 90, 10);
    assert_eq!(app.state.search_match_lines.len(), 1);
    enter(&mut app);
    assert!(screen(&mut app, 90, 10).0.contains("1/3 matches"));
    press(&mut app, 'n');
    assert!(screen(&mut app, 90, 10).0.contains("2/3 matches"));
    press(&mut app, 'n');
    let (wrapped, _) = screen(&mut app, 36, 10);
    assert!(wrapped.contains("3/3 matches"), "{wrapped}");
    assert!(wrapped.contains("nee\ndle"), "{wrapped}");
    assert_eq!(app.state.search_match_lines.len(), 2);
    assert!(screen(&mut app, 110, 10).0.contains("3/3 matches"));
    press(&mut app, 'm');
    assert!(screen(&mut app, 90, 10).0.contains("[final]"));
    press(&mut app, 'N');
    assert!(screen(&mut app, 90, 10).0.contains("2/3 matches"));
    app.state.set_search_query("901");
    assert!(screen(&mut app, 90, 10).0.contains(" /901  1 matches"));
    app.state.set_search_query("missing");
    assert!(screen(&mut app, 90, 10).0.contains("0 matches"));
}

fn click_hit(app: &mut App, target: DocHit) {
    let (text, _) = screen(app, 120, 26);
    let (column, row) = (1..25)
        .flat_map(|y| (0..120).map(move |x| (x, y)))
        .find(|&(x, y)| app.state.hit_test(x, y) == Some(&target))
        .unwrap_or_else(|| panic!("missing {target:?} in {text}"));
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
}

#[test]
fn revision_modes_and_clicks_review_the_real_span_and_deleted_row_ids() {
    let mut app = app_of(package(
        r#"<w:p><w:del w:id="41" w:author="Sam"><w:r><w:delText>before</w:delText></w:r></w:del><w:ins w:id="42" w:author="Sam"><w:r><w:t>after</w:t></w:r></w:ins></w:p>
    <w:tbl><w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid><w:tr><w:trPr><w:del w:id="59" w:author="Sam"/></w:trPr><w:tc><w:p><w:r><w:t>remove</w:t></w:r></w:p></w:tc></w:tr>
    <w:tr><w:tc><w:p><w:r><w:t>keep</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
        "",
        &[],
        "",
    ));
    assert_eq!(app.revision_mode, RevisionViewMode::AllMarkup);
    press(&mut app, 'm');
    let text = screen(&mut app, 110, 12).0;
    assert!(
        text.contains("[final]") && text.contains("after") && !text.contains("before"),
        "{text}"
    );
    press(&mut app, 'm');
    let text = screen(&mut app, 110, 12).0;
    assert!(
        text.contains("[original]") && text.contains("before") && !text.contains("after"),
        "{text}"
    );
    press(&mut app, 'm');
    assert_eq!(app.revision_mode, RevisionViewMode::AllMarkup);
    assert!(screen(&mut app, 110, 12)
        .0
        .contains("Revisions: all markup"));
    for (target, id) in [("42", "42"), ("/body/tbl[1]/tr[1]", "59")] {
        click_hit(&mut app, DocHit::Revision(target.into()));
        assert_eq!(app.drawer, Some(Drawer::Revisions));
        assert_eq!(app.doc().revisions()[app.selected].id, id);
        press(&mut app, 'a');
        assert!(!app.doc().revisions().iter().any(|r| r.id == id));
    }
    assert_eq!(app.doc().revisions()[0].id, "41");
}

#[test]
fn notes_and_hyperlinks_jump_or_show_their_targets() {
    let body = r#"<w:p><w:bookmarkStart w:id="3" w:name="Top"/><w:r><w:t>home</w:t></w:r><w:bookmarkEnd w:id="3"/></w:p>
        <w:p><w:r><w:footnoteReference w:id="1"/></w:r></w:p>
        <w:p><w:hyperlink w:anchor="Top"><w:r><w:t>go</w:t></w:r></w:hyperlink>
        <w:hyperlink w:anchor="Missing"><w:r><w:t>missing</w:t></w:r></w:hyperlink>
        <w:hyperlink r:id="url"><w:r><w:t>site</w:t></w:r></w:hyperlink></w:p>"#;
    let notes = format!(
        r#"<w:footnotes {W}><w:footnote w:id="1"><w:p><w:r><w:t>attached</w:t></w:r></w:p></w:footnote><w:footnote w:id="2"><w:p><w:r><w:t>detached</w:t></w:r></w:p></w:footnote></w:footnotes>"#
    );
    let url = "https://example.org/";
    let link = format!(
        r#"<Relationship Id="url" Type="{REL}/hyperlink" TargetMode="External" Target="{url}"/>"#
    );
    let mut app = app_of(package(body, "", &[("word/footnotes.xml", notes)], &link));
    let note = |id| DocHit::Note {
        kind: NoteKind::Footnote,
        id,
    };
    click_hit(&mut app, note(1));
    assert_eq!(app.cursor_path(), Some("/body/p[2]"));
    click_hit(&mut app, note(2));
    assert!(screen(&mut app, 100, 12)
        .0
        .lines()
        .last()
        .unwrap()
        .contains("detached"));
    click_hit(&mut app, DocHit::Hyperlink("#Top".into()));
    assert_eq!(app.cursor_path(), Some("/body/p[1]"));
    for (target, status) in [("#Missing", "Bookmark not found: #Missing"), (url, url)] {
        click_hit(&mut app, DocHit::Hyperlink(target.into()));
        assert!(screen(&mut app, 100, 12)
            .0
            .lines()
            .last()
            .unwrap()
            .contains(status));
        assert_eq!(app.cursor_path(), Some("/body/p[1]"));
    }
}

fn canvas_of(doc: DocxDocument, view_state: Option<CanvasViewState>) -> CanvasApp {
    CanvasApp::new(
        doc,
        CanvasLaunch {
            path: None,
            author: "Sam".into(),
            caps: TerminalGraphicsCaps {
                protocol: TerminalImageProtocol::Kitty,
                cell_px: (10, 20),
                cell_px_exact: true,
            },
            pending_edits: vec![],
            hangul_mode: false,
            dirty: false,
            view_state,
        },
        (110, 32),
    )
}

#[test]
fn loaded_list_markers_survive_layout_history_and_f6_without_list_edits() {
    use docx_cli::canvas::layout::diff_to_edits;
    let mut body = String::from("<w:p><w:r><w:t>intro</w:t></w:r></w:p>");
    let mut defs = String::new();
    let mut nums = String::new();
    for (id, fmt, start, label) in [
        (1, "upperRoman", 1, "%1."),
        (2, "upperLetter", 9, "%1."),
        (3, "chosung", 2, "%1."),
        (4, "koreanCounting", 4, "%1."),
        (5, "decimalEnclosedCircle", 8, "%1"),
        (6, "decimal", 37, "Section %1:"),
    ] {
        defs += &format!(
            r#"<w:abstractNum w:abstractNumId="{id}"><w:lvl w:ilvl="0"><w:start w:val="{start}"/><w:numFmt w:val="{fmt}"/><w:lvlText w:val="{label}"/></w:lvl></w:abstractNum>"#
        );
        nums += &format!(r#"<w:num w:numId="{id}"><w:abstractNumId w:val="{id}"/></w:num>"#);
        body += &format!(
            r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="{id}"/></w:numPr></w:pPr><w:r><w:t>item</w:t></w:r></w:p>"#
        );
    }
    let numbering = format!("<w:numbering {W}>{defs}{nums}</w:numbering>");
    let doc = package(&body, "", &[("word/numbering.xml", numbering)], "");
    let mut app = canvas_of(doc, None);
    let check = |app: &CanvasApp| {
        for (i, expected) in ["I.", "I.", "ㄴ.", "사.", "⑧", "Section 37:"]
            .into_iter()
            .enumerate()
        {
            let list = app.doc.para(i + 1).unwrap().list.as_ref().unwrap();
            assert_eq!(list.marker, expected);
            assert_eq!(list.num_id, Some((i + 1) as i32));
        }
        assert!(!diff_to_edits(&app.baseline, &app.doc)
            .iter()
            .any(|e| matches!(e, DocEdit::SetParagraphList { .. })));
    };
    check(&app);
    app.handle_key(key(KeyCode::Char('x')));
    app.resize(73, 25);
    check(&app);
    for ch in ['z', 'y'] {
        app.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL));
        check(&app);
    }
    app.handle_key(key(KeyCode::F(6)));
    let CanvasExit::SwitchToText {
        doc,
        pending_edits,
        view_state,
        ..
    } = app.into_exit()
    else {
        panic!()
    };
    assert!(matches!(
        pending_edits.as_slice(),
        [DocEdit::SetParagraph { .. }]
    ));
    let mut text = app_of(materialize_for_text(&doc, &pending_edits, "Sam", false).unwrap());
    text.apply_view_state(None, Some(&view_state));
    text.handle_key(key(KeyCode::F(6)));
    let mut view = Some(view_state);
    apply_text_return_to_view_state(&mut view, &text);
    let back =
        DocxDocument::from_bytes(text.doc().source_bytes().to_vec(), OpcConfig::default()).unwrap();
    check(&canvas_of(back, view));
}

#[test]
fn canvas_edit_and_f6_keep_runs_differing_only_in_one_new_property() {
    let styles = format!(
        r#"<w:styles {W}><w:style w:type="character" w:styleId="A"><w:name w:val="A"/></w:style><w:style w:type="character" w:styleId="B"><w:name w:val="B"/></w:style></w:styles>"#
    );
    let mut body = String::from("<w:p>");
    for prop in [
        r#"<w:dstrike/>"#,
        r#"<w:dstrike w:val="0"/>"#,
        r#"<w:u w:val="wave"/>"#,
        r#"<w:u w:val="double"/>"#,
        r#"<w:spacing w:val="-5"/>"#,
        r#"<w:spacing w:val="20"/>"#,
        r#"<w:rFonts w:ascii="Serif" w:eastAsia="Batang"/>"#,
        r#"<w:rFonts w:ascii="Serif" w:eastAsia="Gulim"/>"#,
        r#"<w:rStyle w:val="A"/>"#,
        r#"<w:rStyle w:val="B"/>"#,
    ] {
        body += &format!("<w:r><w:rPr>{prop}</w:rPr><w:t>x</w:t></w:r>");
    }
    body += "</w:p>";
    let mut app = canvas_of(package(&body, "", &[("word/styles.xml", styles)], ""), None);
    let check = |runs: &[StyledRunInput]| {
        assert_eq!(runs.len(), 10, "{runs:?}");
        assert_eq!(
            (runs[0].double_strike, runs[1].double_strike),
            (Some(true), None)
        );
        assert_eq!(
            (
                runs[2].underline_style.as_deref(),
                runs[3].underline_style.as_deref()
            ),
            (Some("wave"), Some("double"))
        );
        assert_eq!(
            (runs[4].letter_spacing_twips, runs[5].letter_spacing_twips),
            (Some(-5), Some(20))
        );
        assert_eq!(
            (
                runs[6].east_asia_font.as_deref(),
                runs[7].east_asia_font.as_deref()
            ),
            (Some("Batang"), Some("Gulim"))
        );
        assert_eq!(
            (runs[8].char_style.as_deref(), runs[9].char_style.as_deref()),
            (Some("A"), Some("B"))
        );
    };
    check(&app.doc.para(0).unwrap().runs);
    app.handle_key(key(KeyCode::Char('Z')));
    app.doc.layout();
    check(&app.doc.para(0).unwrap().runs);
    app.handle_key(key(KeyCode::F(6)));
    let CanvasExit::SwitchToText {
        doc, pending_edits, ..
    } = app.into_exit()
    else {
        panic!()
    };
    let [DocEdit::SetParagraph { runs, .. }] = pending_edits.as_slice() else {
        panic!()
    };
    check(runs);
    let saved = materialize_for_text(&doc, &pending_edits, "Sam", false).unwrap();
    check(&runs_at(&saved, "/body/p[1]"));
}
