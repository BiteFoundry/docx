//! v0.12.0 Canvas tracked save: a block, row or cell paragraph deleted with tracking on stays in
//! the file, so every later edit of the same save is addressed past it. Also paragraph-property
//! edits that leave the runs alone, comment threads, and the revisions panel on a deleted row.

use std::path::{Path, PathBuf};

use bitefoundry_docx::{
    BodyBlock, CommentItem, DocEdit, DocxDocument, EditOptions, ListKind, ListSpec, OpcConfig,
    ParagraphAlign, ParagraphSpacing, RevisionKind, StyledRunInput,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::layout::{diff_to_edits_with, CanvasBlock, Focus};
use docx_cli::canvas::{thread_order, CanvasApp, CanvasLaunch, Panel};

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

fn run(text: &str) -> StyledRunInput {
    StyledRunInput {
        text: text.to_string(),
        ..StyledRunInput::default()
    }
}

fn set(path: &str, text: &str) -> DocEdit {
    DocEdit::SetParagraph {
        path: path.to_string(),
        runs: vec![run(text)],
        align: None,
        spacing: None,
        indent: None,
        page_break_before: None,
        preserve_base_style: true,
        edit_hyperlinks: true,
    }
}

fn para_after(path: &str, text: &str) -> DocEdit {
    DocEdit::InsertParagraphAfter {
        after_path: Some(path.to_string()),
        runs: vec![run(text)],
        heading_level: None,
        align: None,
        style_id: None,
        list: None,
    }
}

fn table_after(path: &str, rows: usize) -> DocEdit {
    DocEdit::InsertTable {
        after_path: Some(path.to_string()),
        rows,
        cols: 1,
    }
}

/// `doc` written into `dir` and opened in a canvas that tracks every change.
fn tracked(dir: &Path, doc: &DocxDocument) -> (CanvasApp, PathBuf) {
    let path = dir.join("doc.docx");
    std::fs::write(&path, doc.source_bytes()).unwrap();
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
        view_state: None,
    };
    let mut app = CanvasApp::new(DocxDocument::open(&path).unwrap(), launch, (110, 32));
    app.track_all_changes = true;
    (app, path)
}

fn type_at(app: &mut CanvasApp, at: Focus, text: &str) {
    app.doc.insert(at, 0, text, &StyledRunInput::default());
}

/// Saves and returns the file with its revisions as `(kind, path)`.
fn save(app: &mut CanvasApp, path: &Path) -> (DocxDocument, Vec<(RevisionKind, String)>) {
    app.save(path.to_path_buf());
    assert_eq!(app.status, "Saved");
    let doc = DocxDocument::open(path).unwrap();
    let revisions = doc.revisions().iter().map(|r| (r.kind, r.path.clone()));
    let revisions = revisions.collect();
    (doc, revisions)
}

fn at(path: &str, kind: RevisionKind) -> (RevisionKind, String) {
    (kind, path.to_string())
}

#[test]
fn a_tracked_body_paragraph_delete_leaves_the_later_edit_on_its_own_paragraph() {
    let dir = tempfile::tempdir().unwrap();
    let doc = edited(
        &DocxDocument::create_blank().unwrap(),
        &[
            set("/body/p[1]", "one"),
            para_after("/body/p[1]", "two"),
            para_after("/body/p[2]", "three"),
        ],
        false,
    );
    let (mut app, path) = tracked(dir.path(), &doc);
    app.doc.blocks.remove(1);
    type_at(&mut app, Focus::Paragraph(1), "X");

    let (_, revisions) = save(&mut app, &path);
    assert_eq!(
        revisions,
        [
            at("/body/p[2]", RevisionKind::ParagraphMarkDelete),
            at("/body/p[2]", RevisionKind::Delete),
            at("/body/p[3]", RevisionKind::Insert),
        ]
    );
    // The file still has three paragraphs, so the canvas continues from a reload.
    let texts: Vec<String> = (0..3).map(|i| app.doc.para(i).unwrap().text()).collect();
    assert_eq!(texts[2], "Xthree", "{texts:?}");
}

fn cell(block: usize, row: usize, para: usize) -> Focus {
    Focus::Cell {
        block,
        row,
        col: 0,
        para,
    }
}

fn press(app: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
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
            modifiers: KeyModifiers::NONE,
        });
    }
}

fn document_xml(doc: &DocxDocument) -> String {
    String::from_utf8(doc.read_part_bytes("word/document.xml").unwrap()).unwrap()
}

#[test]
fn a_tracked_cell_paragraph_delete_leaves_the_later_edit_on_its_own_paragraph() {
    let dir = tempfile::tempdir().unwrap();
    let first = "/body/tbl[1]/tr[1]/tc[1]/p[1]";
    let second = "/body/tbl[1]/tr[1]/tc[1]/p[2]";
    let doc = edited(
        &DocxDocument::create_blank().unwrap(),
        &[
            table_after("/body/p[1]", 1),
            set(first, "a"),
            para_after(first, "b"),
        ],
        false,
    );
    let (mut app, path) = tracked(dir.path(), &doc);
    let CanvasBlock::Table(table) = &mut app.doc.blocks[1] else {
        panic!("block 2 is the table");
    };
    let only = &mut table.rows[0].cells[0];
    only.paras.remove(0);
    only.order.pop();
    type_at(&mut app, cell(1, 0, 0), "X");

    let (_, revisions) = save(&mut app, &path);
    assert_eq!(
        revisions,
        [
            at(first, RevisionKind::ParagraphMarkDelete),
            at(first, RevisionKind::Delete),
            at(second, RevisionKind::Insert),
        ]
    );
    assert_eq!(app.doc.para_at(cell(1, 0, 1)).unwrap().text(), "Xb");
}

#[test]
fn tracked_row_deletes_above_an_edited_row_mark_those_rows_and_edit_the_third() {
    let dir = tempfile::tempdir().unwrap();
    let row = |n: usize| format!("/body/tbl[1]/tr[{n}]");
    let text = |n: usize| format!("{}/tc[1]/p[1]", row(n));
    let doc = edited(
        &DocxDocument::create_blank().unwrap(),
        &[
            table_after("/body/p[1]", 3),
            set(&text(1), "r1"),
            set(&text(2), "r2"),
            set(&text(3), "r3"),
        ],
        false,
    );
    let (mut app, path) = tracked(dir.path(), &doc);
    app.doc.table_delete_row(1, 0);
    app.doc.table_delete_row(1, 0);
    type_at(&mut app, cell(1, 0, 0), "X");

    let (saved, revisions) = save(&mut app, &path);
    assert_eq!(
        revisions,
        [
            at(&row(1), RevisionKind::TableRowDelete),
            at(&row(2), RevisionKind::TableRowDelete),
            at(&text(3), RevisionKind::Insert),
        ]
    );
    assert_eq!(document_xml(&saved).matches("<w:trPr><w:del ").count(), 2);
    assert_eq!(app.doc.para_at(cell(1, 2, 0)).unwrap().text(), "Xr3");
}

#[test]
fn a_tracked_table_delete_is_one_edit_and_the_next_table_keeps_its_path() {
    let dir = tempfile::tempdir().unwrap();
    let doc = edited(
        &DocxDocument::create_blank().unwrap(),
        &[
            para_after("/body/p[1]", "between"),
            table_after("/body/p[2]", 1),
            table_after("/body/p[1]", 2),
            set("/body/tbl[2]/tr[1]/tc[1]/p[1]", "b"),
        ],
        false,
    );
    let (mut app, path) = tracked(dir.path(), &doc);
    app.doc.blocks.remove(1);
    type_at(&mut app, cell(2, 0, 0), "X");

    let edits = diff_to_edits_with(&app.baseline, &app.doc, true);
    let delete = DocEdit::DeleteTable {
        path: "/body/tbl[1]".to_string(),
    };
    assert_eq!(edits.len(), 2, "{edits:?}");
    assert_eq!(edits[0], delete);

    let (_, revisions) = save(&mut app, &path);
    assert_eq!(
        revisions,
        [
            at("/body/tbl[1]/tr[1]", RevisionKind::TableRowDelete),
            at("/body/tbl[1]/tr[2]", RevisionKind::TableRowDelete),
            at("/body/tbl[2]/tr[1]/tc[1]/p[1]", RevisionKind::Insert),
        ]
    );
    assert_eq!(app.doc.para_at(cell(3, 0, 0)).unwrap().text(), "Xb");
}

#[test]
fn a_paragraph_property_edit_leaves_the_runs_alone_and_is_one_tracked_change() {
    let dir = tempfile::tempdir().unwrap();
    let in_cell = "/body/tbl[1]/tr[1]/tc[1]/p[1]";
    let doc = edited(
        &DocxDocument::create_blank().unwrap(),
        &[
            set("/body/p[1]", "body"),
            table_after("/body/p[1]", 1),
            set(in_cell, "cell"),
        ],
        false,
    );
    let (mut app, path) = tracked(dir.path(), &doc);
    // Alignment and spacing are one edit and the shading another, on the same paragraph.
    app.doc
        .set_align(Focus::Paragraph(0), ParagraphAlign::Center);
    app.doc.format_para(0, |p| {
        p.spacing = Some(ParagraphSpacing {
            line: Some(360),
            line_rule: Some("auto".to_string()),
            ..ParagraphSpacing::default()
        });
        p.shading = Some("FFFF00".to_string());
    });
    app.doc.set_align(cell(1, 0, 0), ParagraphAlign::Right);

    let edits = diff_to_edits_with(&app.baseline, &app.doc, true);
    let paths: Vec<&str> = edits
        .iter()
        .map(|edit| match edit {
            DocEdit::SetParagraphProps { path, .. } => path.as_str(),
            other => panic!("the runs are not rewritten: {other:?}"),
        })
        .collect();
    assert_eq!(paths, ["/body/p[1]", "/body/p[1]", in_cell]);

    let (saved, revisions) = save(&mut app, &path);
    assert_eq!(
        revisions,
        [
            at("/body/p[1]", RevisionKind::ParagraphPropsChange),
            at(in_cell, RevisionKind::ParagraphPropsChange),
        ]
    );
    // Both edits of the body paragraph share one record, which holds what the file had.
    let xml = document_xml(&saved);
    assert_eq!(xml.matches("<w:pPrChange ").count(), 2, "{xml}");
    assert_eq!(xml.matches("<w:pPr/></w:pPrChange>").count(), 2, "{xml}");
    assert_eq!(xml.matches("<w:rPrChange ").count(), 0, "{xml}");
    assert!(
        xml.contains(r#"<w:shd "#) && xml.contains(r#"<w:jc w:val="center"/>"#),
        "{xml}"
    );
}

#[test]
fn a_tracked_save_leaves_an_untouched_list_paragraph_without_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let item = DocEdit::InsertParagraphAfter {
        after_path: Some("/body/p[1]".to_string()),
        runs: vec![run("item")],
        heading_level: None,
        align: None,
        style_id: None,
        list: Some(ListSpec {
            start_override: None,
            kind: ListKind::Bullet,
            level: 0,
            num_id: None,
        }),
    };
    let doc = edited(
        &DocxDocument::create_blank().unwrap(),
        &[set("/body/p[1]", "intro"), item],
        false,
    );
    let (mut app, path) = tracked(dir.path(), &doc);
    assert!(app.doc.para(1).unwrap().list.is_some());
    assert!(diff_to_edits_with(&app.baseline, &app.doc, true).is_empty());
    let (_, revisions) = save(&mut app, &path);
    assert!(revisions.is_empty(), "{revisions:?}");

    type_at(&mut app, Focus::Paragraph(0), "X");
    let (saved, revisions) = save(&mut app, &path);
    assert_eq!(revisions, [at("/body/p[1]", RevisionKind::Insert)]);
    let BodyBlock::Paragraph(list_item) = &saved.blocks()[1] else {
        panic!("block 2 is the list item");
    };
    assert!(list_item.list.is_some());
}

#[test]
fn threads_show_replies_of_replies_and_keep_a_reply_without_its_parent() {
    let comment = |text: &str| DocEdit::AddComment {
        start_path: "/body/p[1]".to_string(),
        start_char: None,
        end_path: None,
        end_char: None,
        text: text.to_string(),
    };
    let id_of = |doc: &DocxDocument, text: &str| {
        let found = doc.comments().iter().find(|c| c.text == text);
        found.unwrap().id.clone()
    };
    let reply = |doc: &DocxDocument, to: &str, text: &str| {
        let reply = DocEdit::ReplyComment {
            parent_id: id_of(doc, to),
            text: text.to_string(),
        };
        edited(doc, &[reply], false)
    };
    let doc = edited(
        &DocxDocument::create_blank().unwrap(),
        &[set("/body/p[1]", "text"), comment("alpha"), comment("beta")],
        false,
    );
    let doc = reply(&reply(&doc, "alpha", "first"), "first", "second");
    let texts = |order: Vec<&CommentItem>| -> Vec<String> {
        order.iter().map(|c| c.text.clone()).collect()
    };
    let threaded = ["alpha", "first", "second", "beta"];
    assert_eq!(texts(thread_order(doc.comments())), threaded);
    let second = doc.comments().iter().find(|c| c.text == "second").unwrap();
    assert_eq!(second.parent_id, Some(id_of(&doc, "first")));

    // A reply to a comment that is not there, and parents that loop, are still listed.
    let mut loose = doc.comments().to_vec();
    for c in &mut loose {
        match c.text.as_str() {
            "beta" => c.parent_id = Some("gone".to_string()),
            "alpha" => c.parent_id = Some(id_of(&doc, "second")),
            _ => {}
        }
    }
    let mut listed = texts(thread_order(&loose));
    listed.sort();
    assert_eq!(listed, ["alpha", "beta", "first", "second"]);
    let beta = loose.iter().find(|c| c.text == "beta").unwrap();
    assert_eq!(beta.parent_id.as_deref(), Some("gone"));

    // The panel lists the whole thread under its first comment.
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _) = tracked(dir.path(), &doc);
    press(&mut app, KeyCode::Char('c'), KeyModifiers::ALT);
    assert_eq!(app.panel, Some(Panel::Comments));
    let mut out = Vec::new();
    app.emit_frame(&mut out).unwrap();
    assert!(!out.is_empty());
    let shown = app.chrome_summary().drawer.visible_items.join("\n");
    let rows: Vec<Option<usize>> = threaded
        .iter()
        .map(|t| shown.find(&format!(": {t}")))
        .collect();
    assert!(rows[0].is_some() && rows.is_sorted(), "{rows:?} {shown}");
}

#[test]
fn the_revisions_panel_jumps_from_a_deleted_row_to_its_first_cell_paragraph() {
    let doc = edited(
        &DocxDocument::create_blank().unwrap(),
        &[table_after("/body/p[1]", 2)],
        false,
    );
    let delete = DocEdit::TableDeleteRow {
        table_path: "/body/tbl[1]".to_string(),
        row: 2,
    };
    let doc = edited(&doc, &[delete], true);
    let revisions: Vec<_> = doc
        .revisions()
        .iter()
        .map(|r| (r.kind, r.path.clone()))
        .collect();
    assert_eq!(
        revisions,
        [at("/body/tbl[1]/tr[2]", RevisionKind::TableRowDelete)]
    );

    let dir = tempfile::tempdir().unwrap();
    let (mut app, _) = tracked(dir.path(), &doc);
    assert_eq!(app.focus(), Focus::Paragraph(0));
    press(&mut app, KeyCode::Char('r'), KeyModifiers::ALT);
    assert_eq!(app.panel, Some(Panel::Revisions));
    app.chrome();
    let r = app
        .hits
        .find_rect(|h| *h == docx_cli::canvas::chrome_contract::ChromeHit::DrawerItem(0))
        .unwrap();
    click(&mut app, r.x, r.y);
    assert_eq!(app.focus(), cell(1, 1, 0));
}
