//! v0.17.2 Wave 1 P0: the RTF export, a tracked hand-off to the text view and back, and the canvas
//! paths that now redo only what an edit, undo, save, key, resize or frame changed.

use super::layout::BlockId;
use super::*;
use bitefoundry_docx::{
    BodyBlock, HeaderFooterAction, HeaderFooterKind, HeaderFooterSlot, OpcConfig,
};
use crossterm::event::KeyEventKind;

pub(super) fn launch(docx: DocxDocument, pending_edits: Vec<DocEdit>, track: bool) -> CanvasApp {
    let caps = TerminalGraphicsCaps {
        protocol: TerminalImageProtocol::Kitty,
        cell_px: (8, 16),
        cell_px_exact: true,
    };
    let view_state = track.then(|| CanvasViewState {
        track_all_changes: true,
        ..Default::default()
    });
    let launch = CanvasLaunch {
        path: None,
        author: "tester".into(),
        caps,
        pending_edits,
        hangul_mode: false,
        dirty: false,
        view_state,
    };
    CanvasApp::new(docx, launch, (80, 28))
}

fn run(text: &str) -> StyledRunInput {
    StyledRunInput {
        text: text.into(),
        ..Default::default()
    }
}

/// `doc` with `edits` applied, as a file opens.
pub(super) fn edited(
    doc: &DocxDocument,
    edits: &[DocEdit],
    track_all_changes: bool,
) -> DocxDocument {
    let opts = EditOptions {
        author: "tester".into(),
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
        path: path.into(),
        runs: vec![run(text)],
        align: None,
        spacing: None,
        indent: None,
        page_break_before: None,
        preserve_base_style: true,
        edit_hyperlinks: true,
    }
}

/// Paragraphs `texts`, then a table of `rows` rows.
fn file(texts: &[&str], rows: usize) -> DocxDocument {
    let mut edits = vec![set("/body/p[1]", texts[0])];
    for (n, text) in texts.iter().enumerate().skip(1) {
        edits.push(DocEdit::InsertParagraphAfter {
            after_path: Some(format!("/body/p[{n}]")),
            runs: vec![run(text)],
            heading_level: None,
            align: None,
            style_id: None,
            list: None,
        });
    }
    if rows > 0 {
        edits.push(DocEdit::InsertTable {
            after_path: Some(format!("/body/p[{}]", texts.len())),
            rows,
            cols: 2,
        });
    }
    edited(&DocxDocument::create_blank().unwrap(), &edits, false)
}

fn blocks(a: &CanvasApp) -> Vec<String> {
    let text = |b: &CanvasBlock| match b {
        CanvasBlock::Paragraph(p) => p.text(),
        CanvasBlock::Table(_) => "table".into(),
    };
    a.doc.blocks.iter().map(text).collect()
}

pub(super) fn key(a: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    a.handle_key(KeyEvent::new(code, mods));
}

pub(super) fn frame(a: &mut CanvasApp) -> String {
    let mut out = vec![];
    a.emit_frame(&mut out).unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

#[test]
fn rtf_export_writes_the_rtf_it_returns_and_never_over_the_document() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("rows.docx");
    let delete_row = DocEdit::TableDeleteRow {
        table_path: "/body/tbl[1]".into(),
        row: 2,
    };
    let doc = edited(&file(&["A"], 3), &[delete_row], true);
    std::fs::write(&src, doc.source_bytes()).unwrap();
    let bytes = std::fs::read(&src).unwrap();
    let returned = crate::ops::export_rtf(&src, None).unwrap().content.unwrap();
    let dst = dir.path().join("rows.rtf");
    std::fs::write(&dst, "old").unwrap();
    let written = crate::ops::export_rtf(&src, Some(&dst)).unwrap();
    assert_eq!(std::fs::read_to_string(&dst).unwrap(), returned);
    assert_eq!(written.bytes, returned.len());
    let err = crate::ops::export_rtf(&src, Some(&src)).unwrap_err();
    assert!(err.to_string().contains("is the document itself"), "{err}");
    assert_eq!(std::fs::read(&src).unwrap(), bytes);
}

#[test]
fn tracked_deletes_of_one_batch_name_the_blocks_the_file_still_holds() {
    let doc = file(&["A", "B", "C"], 1);
    let deletes = vec![
        DocEdit::DeleteParagraph {
            path: "/body/p[1]".into(),
        },
        DocEdit::DeleteParagraph {
            path: "/body/p[2]".into(),
        },
        DocEdit::DeleteTable {
            path: "/body/tbl[1]".into(),
        },
    ];
    assert_eq!(blocks(&launch(doc.clone(), deletes.clone(), true)), ["C"]);
    assert_eq!(blocks(&launch(doc, deletes, false)), ["B"]);
}

#[test]
fn a_tracked_hand_off_to_the_text_view_comes_back_as_it_left() {
    let mut a = launch(file(&["A", "B", "C"], 0), vec![], true);
    // Paragraph A goes, then B is typed into.
    key(&mut a, KeyCode::Home, KeyModifiers::CONTROL);
    key(&mut a, KeyCode::End, KeyModifiers::SHIFT);
    key(&mut a, KeyCode::Backspace, KeyModifiers::NONE);
    key(&mut a, KeyCode::Delete, KeyModifiers::NONE);
    key(&mut a, KeyCode::Char('x'), KeyModifiers::NONE);
    let left = blocks(&a);
    assert_eq!(left, ["xB", "C"]);
    a.exit = Some(ExitRequest::SwitchToText);
    let CanvasExit::SwitchToText {
        doc, pending_edits, ..
    } = a.into_exit()
    else {
        panic!("expected the text view");
    };
    // The text view could not take them, so the same edits come back to a new canvas.
    let b = launch(doc, pending_edits.clone(), true);
    assert_eq!(blocks(&b), left);
    assert_eq!(diff_to_edits_with(&b.baseline, &b.doc, true), pending_edits);
}

#[test]
fn a_header_edit_keeps_the_body_blocks_and_their_baseline() {
    let add = DocEdit::SetHeaderFooter {
        section_index: Some(0),
        kind: HeaderFooterKind::Header,
        slot: HeaderFooterSlot::Default,
        action: HeaderFooterAction::Set {
            text_runs: vec![run("one")],
            align: None,
            page_numbers: None,
        },
    };
    let mut a = launch(edited(&file(&["A"], 1), &[add], false), vec![], false);
    let header_texts = |a: &CanvasApp| -> Vec<(String, String)> {
        let blocks = &a.docx.sections()[0].header_refs[0].blocks;
        let para = |b: &BodyBlock| match b {
            BodyBlock::Paragraph(p) => Some((p.path.clone(), p.text.clone())),
            BodyBlock::Table(_) => None,
        };
        blocks.iter().filter_map(para).collect()
    };
    let path = header_texts(&a)[0].0.clone();
    let header = |text: &str| DocEdit::EditHeaderFooter {
        section_index: Some(0),
        kind: HeaderFooterKind::Header,
        slot: HeaderFooterSlot::Default,
        edits: vec![set(&path, text)],
    };
    key(&mut a, KeyCode::Char('x'), KeyModifiers::NONE);
    let opts = a.edit_options();
    // With the body typed into, the body is saved too and the baseline is new.
    a.apply_edits_with_options(&[header("two")], opts.clone())
        .unwrap();
    let baseline = a.baseline_arc.clone().unwrap();
    let ids: Vec<BlockId> = a.doc.blocks.iter().map(CanvasBlock::id).collect();
    a.view_mode = ViewMode::Paginated;
    a.ensure_paginated();
    // The continuous view builds no pages of its own, so the header ones are seen dropped.
    a.view_mode = ViewMode::Continuous;
    assert!(a.paginated.is_some() && opts.strip_signatures);
    a.apply_edits_with_options(&[header("three")], opts)
        .unwrap();
    assert!(Arc::ptr_eq(a.baseline_arc.as_ref().unwrap(), &baseline));
    assert_eq!(
        a.doc.blocks.iter().map(CanvasBlock::id).collect::<Vec<_>>(),
        ids
    );
    assert_eq!(blocks(&a), ["xA", "table"]);
    assert!(a.paginated.is_none() && a.doc.table_format_error.is_none());
    assert_eq!(header_texts(&a), [(path, "three".to_string())]);
}

#[test]
fn typing_in_a_cell_reshapes_its_page_lines_until_the_cell_grows() {
    let mut a = launch(file(&["A"], 2), vec![], false);
    let at = Focus::Cell {
        block: 1,
        row: 0,
        col: 0,
        para: 0,
    };
    a.view_mode = ViewMode::Paginated;
    a.ensure_paginated();
    // The continuous view leaves the pages to what typing keeps of them.
    a.view_mode = ViewMode::Continuous;
    a.place(at);
    key(&mut a, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!(a.para().map(ParaBlock::text).as_deref(), Some("x"));
    assert!(a.paginated.is_some());
    for ch in " wide".repeat(30).chars() {
        key(&mut a, KeyCode::Char(ch), KeyModifiers::NONE);
    }
    assert!(a.paginated.is_none());
}

#[test]
fn a_save_with_nothing_new_keeps_the_package_and_a_failed_one_keeps_everything() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.docx");
    let mut a = launch(DocxDocument::create_blank().unwrap(), vec![], false);
    a.paste("A");
    a.save(path.clone());
    assert!(!a.dirty());
    let epoch = a.working_epoch;
    a.save(path.clone());
    assert_eq!(a.status, "Saved");
    assert_eq!((a.dirty_cache.get(), a.working_epoch), (None, epoch));
    assert!(!a.docx.has_overlay());
    a.paste("B");
    let saved_epoch = a.saved_epoch;
    let missing = dir.path().join("missing");
    a.save(missing.join("b.docx"));
    assert!(a.status.starts_with("Save failed"), "{}", a.status);
    assert_eq!(
        (a.path.as_deref(), a.saved_epoch),
        (Some(&*path), saved_epoch)
    );
    assert!(a.dirty() && !missing.exists());
}

#[test]
fn undoing_typing_lays_out_one_paragraph_and_keeps_the_pages() {
    let mut a = launch(file(&["A", "B"], 0), vec![], false);
    a.view_mode = ViewMode::Paginated;
    a.ensure_paginated();
    // The continuous view builds no pages of its own, so a dropped layout stays dropped.
    a.view_mode = ViewMode::Continuous;
    frame(&mut a);
    // Nothing to undo or redo leaves the pages and the screen alone, including via key shortcuts.
    for (ch, mods) in [
        ('z', KeyModifiers::CONTROL),
        ('y', KeyModifiers::CONTROL),
        ('z', KeyModifiers::CONTROL | KeyModifiers::SHIFT),
    ] {
        key(&mut a, KeyCode::Char(ch), mods);
        assert!(a.paginated.is_some() && !a.doc_dirty && !a.chrome_dirty && !a.overlay_dirty);
    }
    // Dismissing KeyTips on empty Ctrl+Z still marks chrome dirty so the hints erase.
    key(&mut a, KeyCode::F(12), KeyModifiers::NONE);
    assert!(a.ribbon.keytips.is_some());
    frame(&mut a);
    key(&mut a, KeyCode::Char('z'), KeyModifiers::CONTROL);
    assert!(a.ribbon.keytips.is_none() && a.chrome_dirty);
    let before = a.snapshot();
    key(&mut a, KeyCode::Char('x'), KeyModifiers::NONE);
    assert!(a.paginated.is_some());
    a.undo();
    assert_eq!(blocks(&a), ["A", "B"]);
    assert!(a.paginated.is_some());
    let typed = {
        a.redo();
        a.snapshot()
    };
    let (baseline, docx) = (&a.baseline, &a.docx);
    let single = RestoreDelta::Single(Focus::Paragraph(0));
    assert_eq!(
        a.doc.restore_with(&before.blocks, baseline, docx, false),
        single
    );
    assert_eq!(
        a.doc.restore_with(&typed.blocks, baseline, docx, true),
        RestoreDelta::Full
    );
    // A mark the file does not have goes, with the whole document laid out again.
    a.doc.para_mut(0).unwrap().has_revisions = true;
    let delta = a.doc.restore_with(&typed.blocks, baseline, docx, false);
    assert_eq!(delta, RestoreDelta::Full);
    assert!(!a.doc.para(0).unwrap().has_revisions);
}

#[test]
fn a_key_release_leaves_the_typing_run_and_the_screen_alone() {
    let mut a = launch(DocxDocument::create_blank().unwrap(), vec![], false);
    frame(&mut a);
    a.story_typing = true;
    let release = KeyEvent::new_with_kind(
        KeyCode::Char('x'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    a.handle_key(release);
    assert!(a.story_typing && !a.needs_frame());
    assert_eq!(blocks(&a), [""]);
}

#[test]
fn a_caret_move_in_plain_text_leaves_the_page_raster_alone() {
    let mut a = launch(file(&["AB"], 1), vec![], false);
    frame(&mut a);
    key(&mut a, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(a.caret(), 1);
    assert!(!a.doc_dirty);
    a.input(|a| {
        a.place(Focus::Cell {
            block: 1,
            row: 0,
            col: 0,
            para: 0,
        })
    });
    assert!(a.doc_dirty);
}

#[test]
fn a_resize_to_the_same_screen_keeps_its_targets_and_pages_keep_the_text_width() {
    let mut a = launch(DocxDocument::create_blank().unwrap(), vec![], false);
    frame(&mut a);
    let hits = a.hits.entries().len();
    assert!(hits > 0);
    a.handle_event(Event::Resize(80, 28));
    assert!(a.resize_probe_due.is_some());
    assert_eq!(a.hits.entries().len(), hits);
    assert!(!a.needs_frame());
    a.view_mode = ViewMode::Paginated;
    let width = a.doc.text_w;
    a.resize(100, 28);
    assert_eq!(a.doc.text_w, width);
    assert_ne!(a.vt.text_w, width);
    a.toggle_view();
    assert_eq!(a.view_mode, ViewMode::Continuous);
    assert_eq!(a.doc.text_w, a.vt.text_w);
}

#[test]
fn the_chrome_draws_text_cells_only_for_a_dialog_and_erases_them_after() {
    let mut a = launch(DocxDocument::create_blank().unwrap(), vec![], false);
    let (buf, cuts) = a.build_chrome();
    assert!(buf.is_none() && cuts.is_empty());
    assert_eq!(a.chrome(), Buffer::empty(a.menu_area()));
    // The palette and the theme picker composite their cards alone.
    a.dispatch_command(Cmd::CommandPalette);
    let (buf, cuts) = a.build_chrome();
    assert!(buf.is_none() && cuts.is_empty() && a.summary.palette.is_some());
    a.handle_key(KeyCode::Esc.into());
    // A copy toast is never left to a repaint of the bars alone.
    frame(&mut a);
    a.copy_toast = true;
    a.chrome_dirty = true;
    frame(&mut a);
    assert!(a.summary.toast.is_some() && !a.copy_toast);
    a.prompt = Some(Prompt::ReloadConfirm);
    a.overlay_dirty = true;
    frame(&mut a);
    let cuts = a.last_overlay_rects.clone();
    assert!(!cuts.is_empty() && a.chrome.area == a.menu_area());
    a.prompt = None;
    a.overlay_dirty = true;
    let out = frame(&mut a);
    let r = cuts[0];
    let erase = format!("\x1b[{};{}H\x1b[{}X", r.y + 1, r.x + 1, r.width);
    assert!(out.contains(&erase));
    assert!(a.last_overlay_rects.is_empty() && a.chrome.area.is_empty());
    // A repaint of the bars alone still moves the caret of the prompt.
    key(&mut a, KeyCode::Char('s'), KeyModifiers::CONTROL);
    frame(&mut a);
    let (x, y) = a.summary.cursor.unwrap();
    a.prompt.as_mut().and_then(Prompt::field).unwrap().push('x');
    a.chrome_dirty = true;
    frame(&mut a);
    assert_eq!(a.summary.cursor, Some((x + 1, y)));
}

#[test]
fn a_theme_card_with_no_room_is_drawn_in_text_cells() {
    let mut a = launch(DocxDocument::create_blank().unwrap(), vec![], false);
    a.dispatch_command(Cmd::Theme);
    a.resize(4, 28);
    let (buf, cuts) = a.build_chrome();
    assert!(buf.is_some() && cuts == [a.theme_rect]);
}
