//! Milestone 2A canvas editor: headless `CanvasApp` driven with key and mouse events.

use std::path::{Path, PathBuf};
use std::time::Instant;

use bitefoundry_docx::{BodyBlock, DocEdit, DocxDocument, ParagraphAlign, StyledRunInput};
use bitefoundry_media::{
    compute_dirty_sixel_strip, emit_sixel_strip, encode_iterm2_rgba, encode_kitty_band_rgba,
    sixel_band_rows, TerminalGraphicsCaps, TerminalImageProtocol, KITTY_BAND_ID_BASE,
};
use bitefoundry_tui_chrome::HangulComposer;
use cosmic_text::SwashCache;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::layout::{
    diff_blocks, diff_to_edits, BaselineBlock, BaselinePara, BlockId, BlockView, SavedBaseline,
};
use docx_cli::canvas::picker::{filter_families, STAPLES};
use docx_cli::canvas::render::{paint_canvas, ViewportTransform};
use docx_cli::canvas::undo::{UndoBlockData, UndoSnapshot, UndoStack, UNDO_LIMIT};
use docx_cli::canvas::{CanvasApp, CanvasExit, CanvasLaunch, ExitRequest, Panel};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn caps(protocol: TerminalImageProtocol, cell_h: u16) -> TerminalGraphicsCaps {
    TerminalGraphicsCaps {
        protocol,
        cell_px: (10, cell_h),
        cell_px_exact: true,
    }
}

fn launch(doc: DocxDocument, path: Option<PathBuf>, caps: TerminalGraphicsCaps) -> CanvasApp {
    let launch = CanvasLaunch {
        path,
        author: "tester".to_string(),
        caps,
        pending_edits: Vec::new(),
        hangul_mode: false,
        dirty: false,
        view_state: Some(docx_cli::canvas::CanvasViewState {
            view_mode: docx_cli::canvas::ViewMode::Continuous,
            ..Default::default()
        }),
    };
    CanvasApp::new(doc, launch, (110, 32))
}

fn blank() -> CanvasApp {
    let doc = DocxDocument::create_blank().unwrap();
    launch(doc, None, caps(TerminalImageProtocol::Sixel, 20))
}

fn contract() -> CanvasApp {
    let path = fixture("contract_kr.docx");
    let doc = DocxDocument::open(&path).unwrap();
    launch(doc, Some(path), caps(TerminalImageProtocol::Sixel, 20))
}

fn press(app: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
}

fn type_str(app: &mut CanvasApp, text: &str) {
    for ch in text.chars() {
        let mods = if ch.is_uppercase() {
            KeyModifiers::SHIFT
        } else {
            NONE
        };
        press(app, KeyCode::Char(ch), mods);
    }
}

fn texts(app: &CanvasApp) -> Vec<String> {
    (0..app.doc.blocks.len())
        .filter_map(|i| app.doc.para(i).map(|p| p.text()))
        .collect()
}

fn file_texts(path: &Path) -> Vec<String> {
    DocxDocument::open(path)
        .unwrap()
        .blocks()
        .iter()
        .filter_map(|b| match b {
            BodyBlock::Paragraph(p) => Some(p.text.clone()),
            BodyBlock::Table(_) => None,
        })
        .collect()
}

fn run(text: &str) -> StyledRunInput {
    StyledRunInput {
        text: text.to_string(),
        ..StyledRunInput::default()
    }
}

fn para(id: u64, text: &str) -> UndoBlockData {
    UndoBlockData::Paragraph {
        id: BlockId(id),
        runs: vec![run(text)],
        align: ParagraphAlign::Left,
        spacing: None,
        indent: None,
        heading_level: None,
        images: Vec::new(),
        list: None,
        page_break_before: false,
        props: Default::default(),
    }
}

fn baseline_abc() -> SavedBaseline {
    SavedBaseline {
        blocks: ["A", "B", "C"]
            .iter()
            .enumerate()
            .map(|(i, text)| BaselineBlock {
                id: BlockId(i as u64 + 1),
                path: format!("/body/p[{}]", i + 1),
                para: Some(BaselinePara {
                    runs: vec![run(text)],
                    align: ParagraphAlign::Left,
                    spacing: None,
                    indent: None,
                    heading_level: None,
                    has_revisions: false,
                    comment_ids: Vec::new(),
                    images: Vec::new(),
                    props: Default::default(),
                }),
                table: None,
            })
            .collect(),
    }
}

fn diff(baseline: &SavedBaseline, blocks: &[UndoBlockData]) -> Vec<DocEdit> {
    let views: Vec<BlockView<'_>> = blocks.iter().map(BlockView::from).collect();
    diff_blocks(baseline, &views)
}

/// Types three paragraphs into a blank document and saves them to a new file.
fn saved_abc(dir: &Path) -> (CanvasApp, PathBuf) {
    let mut app = blank();
    type_str(&mut app, "AAA");
    press(&mut app, KeyCode::Enter, NONE);
    type_str(&mut app, "BBB");
    press(&mut app, KeyCode::Enter, NONE);
    type_str(&mut app, "CCC");
    let path = dir.join("abc.docx");
    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    assert!(!app.dirty());
    (app, path)
}

/// Removes paragraph A (empties it, then forward-deletes its end) and types `x` into B.
fn delete_a_edit_b(app: &mut CanvasApp) {
    press(app, KeyCode::Home, CTRL);
    // `Ctrl+A` selects the whole body since v0.2.2; `Shift+End` selects paragraph A alone.
    press(app, KeyCode::End, KeyModifiers::SHIFT);
    press(app, KeyCode::Backspace, NONE);
    press(app, KeyCode::Delete, NONE);
    type_str(app, "x");
}

#[test]
fn diff_delete_a_then_edit_b_targets_original_b_and_undo_is_clean() {
    let baseline = baseline_abc();
    let original = vec![para(1, "A"), para(2, "B"), para(3, "C")];
    let mut undo = UndoStack::default();
    undo.record(UndoSnapshot {
        blocks: original.clone(),
        caret: (BlockId(1), 0),
        working_doc: None,
        working_epoch: 0,
        baseline: None,
    });
    let edited = vec![para(2, "B edited"), para(3, "C")];

    assert_eq!(
        diff(&baseline, &edited),
        vec![
            DocEdit::DeleteParagraph {
                path: "/body/p[1]".to_string()
            },
            DocEdit::SetParagraph {
                path: "/body/p[1]".to_string(),
                runs: vec![run("B edited")],
                align: None,
                spacing: None,
                indent: None,
                page_break_before: None,
                preserve_base_style: true,
                edit_hyperlinks: false,
            },
        ]
    );

    let restored = undo
        .undo(UndoSnapshot {
            blocks: edited,
            caret: (BlockId(2), 0),
            working_doc: None,
            working_epoch: 0,
            baseline: None,
        })
        .unwrap();
    assert_eq!(restored.blocks, original);
    assert!(diff(&baseline, &restored.blocks).is_empty());
}

#[test]
fn diff_inserts_use_the_path_at_the_time_of_each_edit() {
    let baseline = baseline_abc();
    // A removed, new paragraph before B, another new one after C.
    let current = vec![
        para(10, "new1"),
        para(2, "B"),
        para(3, "C"),
        para(11, "new2"),
    ];
    assert_eq!(
        diff(&baseline, &current),
        vec![
            DocEdit::DeleteParagraph {
                path: "/body/p[1]".to_string()
            },
            DocEdit::InsertParagraphAfter {
                after_path: None,
                runs: vec![run("new1")],
                heading_level: None,
                align: None,
                style_id: None,
                list: None,
            },
            DocEdit::InsertParagraphAfter {
                after_path: Some("/body/p[3]".to_string()),
                runs: vec![run("new2")],
                heading_level: None,
                align: None,
                style_id: None,
                list: None,
            },
        ]
    );
}

#[test]
fn undo_history_is_bounded() {
    let mut undo = UndoStack::default();
    for i in 0..UNDO_LIMIT + 50 {
        undo.record(UndoSnapshot {
            blocks: vec![para(1, &i.to_string())],
            caret: (BlockId(1), 0),
            working_doc: None,
            working_epoch: 0,
            baseline: None,
        });
    }
    assert_eq!(undo.len(), UNDO_LIMIT);
}

#[test]
fn canvas_delete_a_edit_b_save_undo_save_round_trips_through_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = saved_abc(dir.path());
    assert_eq!(file_texts(&path), ["AAA", "BBB", "CCC"]);

    delete_a_edit_b(&mut app);
    assert_eq!(texts(&app), ["xBBB", "CCC"]);
    let edits = diff_to_edits(&app.baseline, &app.doc);
    assert!(
        matches!(
            edits.as_slice(),
            [DocEdit::DeleteParagraph { path: deleted }, DocEdit::SetParagraph { path: set, .. }]
                if deleted == "/body/p[1]" && set == "/body/p[1]"
        ),
        "{edits:?}"
    );

    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    assert!(!app.dirty());
    assert_eq!(file_texts(&path), ["xBBB", "CCC"]);

    // Undo past the save: the removed paragraph comes back as an insert against the new file.
    for _ in 0..3 {
        press(&mut app, KeyCode::Char('z'), CTRL);
    }
    assert_eq!(texts(&app), ["AAA", "BBB", "CCC"]);
    assert!(app.dirty());
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    assert_eq!(file_texts(&path), ["AAA", "BBB", "CCC"]);
}

#[test]
fn undo_before_saving_leaves_nothing_to_save() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _path) = saved_abc(dir.path());
    delete_a_edit_b(&mut app);
    assert!(app.dirty());
    for _ in 0..3 {
        press(&mut app, KeyCode::Char('z'), CTRL);
    }
    assert_eq!(texts(&app), ["AAA", "BBB", "CCC"]);
    assert!(diff_to_edits(&app.baseline, &app.doc).is_empty());
}

#[test]
fn failed_save_keeps_edits_and_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, _path) = saved_abc(dir.path());
    type_str(&mut app, "more");
    let before = app.baseline.clone();
    app.save(dir.path().join("no-such-dir").join("out.docx"));
    assert!(app.status.starts_with("Save failed"), "{}", app.status);
    assert_eq!(app.baseline, before);
    assert!(app.dirty());
    assert_eq!(texts(&app)[2], "CCCmore");
}

#[test]
fn saving_a_signed_document_reports_the_removed_signature() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("signed.docx");
    std::fs::copy(fixture("signed_doc.docx"), &path).unwrap();
    let doc = DocxDocument::open(&path).unwrap();
    let mut app = launch(
        doc,
        Some(path.clone()),
        caps(TerminalImageProtocol::Sixel, 20),
    );
    type_str(&mut app, "edit ");
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(
        app.form_dialog.as_ref().unwrap().kind,
        docx_cli::canvas::dialog::DialogKind::SignedSave
    );
    press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.status, "Saved (removed digital signature)");
    assert!(!app.dirty());
    assert!(file_texts(&path)[0].starts_with("edit "));
}

#[test]
fn formatting_only_edit_is_saved_as_set_paragraph() {
    let mut app = contract();
    let before = texts(&app);
    assert!(!before[0].is_empty());
    // `Ctrl+A` selects the whole body since v0.2.2; this selects the first paragraph alone.
    press(&mut app, KeyCode::Home, CTRL);
    press(&mut app, KeyCode::Down, KeyModifiers::SHIFT);
    press(&mut app, KeyCode::Char('b'), CTRL);
    assert_eq!(texts(&app), before);
    let edits = diff_to_edits(&app.baseline, &app.doc);
    let [DocEdit::SetParagraph { path, runs, .. }] = edits.as_slice() else {
        panic!("{edits:?}");
    };
    assert_eq!(path, "/body/p[1]");
    assert_eq!(
        runs.iter().map(|r| r.text.as_str()).collect::<String>(),
        before[0]
    );
    assert!(runs.iter().all(|r| r.bold == runs[0].bold));
}

#[test]
fn deleted_revision_text_is_never_loaded_into_the_editor() {
    let app = contract();
    let doc = DocxDocument::open(fixture("contract_kr.docx")).unwrap();
    let visible: Vec<String> = doc
        .blocks()
        .iter()
        .filter_map(|b| match b {
            BodyBlock::Paragraph(p) => Some(p.text.clone()),
            BodyBlock::Table(_) => None,
        })
        .collect();
    assert!(!doc.revisions().is_empty());
    assert_eq!(texts(&app), visible);
    assert!(!app.dirty());
    // Tables stay in the document as their own blocks.
    assert_eq!(app.doc.blocks.len(), doc.blocks().len());
}

#[test]
fn viewport_maps_cells_exactly_with_sidebar_open_and_scrolled() {
    for sidebar in [false, true] {
        let vt = ViewportTransform::new((110, 32), (10, 20), sidebar, 137);
        assert_eq!(vt.sidebar_w, if sidebar { 32 } else { 0 });
        assert_eq!(vt.canvas_col0 + vt.canvas_cols, 110);
        for row in 1..=vt.canvas_rows {
            for col in vt.canvas_col0..vt.term_w {
                let (x, y) = vt.cell_to_doc(col, row).unwrap();
                assert_eq!(vt.doc_to_cell(x, y), Some((col, row)));
            }
        }
        // Chrome rows and the sidebar are not canvas.
        assert_eq!(vt.cell_to_doc(vt.canvas_col0, 0), None);
        assert_eq!(vt.cell_to_doc(vt.canvas_col0, 31), None);
        if sidebar {
            assert_eq!(vt.cell_to_doc(31, 5), None);
        }
    }
    assert_eq!(
        ViewportTransform::new((29, 32), (10, 20), true, 0).sidebar_w,
        0
    );
    assert_eq!(
        ViewportTransform::new((60, 32), (10, 20), true, 0).sidebar_w,
        20
    );
}

#[test]
fn click_and_ime_cursor_agree_with_sidebar_open_and_scrolled() {
    let mut app = contract();
    // The fixture fits on one screen; add enough paragraphs to scroll.
    press(&mut app, KeyCode::End, CTRL);
    for _ in 0..40 {
        press(&mut app, KeyCode::Enter, NONE);
        type_str(&mut app, "line");
    }
    press(&mut app, KeyCode::Char('o'), ALT);
    assert_eq!(app.panel, Some(Panel::Outline));
    assert_eq!(app.vt.sidebar_w, 24);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: 60,
        row: 10,
        modifiers: NONE,
    });
    assert!(app.vt.scroll_y_px > 0);

    // Click the start of the text column, several rows down.
    let col = app.vt.canvas_col0 + (app.vt.text_x as u32 / app.vt.cell_w) as u16 + 1;
    let row = 9;
    let (_, doc_y) = app.vt.cell_to_doc(col, row).unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: NONE,
    });
    let block = &app.doc.blocks[app.active];
    assert!(
        (block.y_top()..block.y_top() + block.height() + 8).contains(&doc_y),
        "clicked y {doc_y} is outside the focused block"
    );
    let (caret_col, caret_row) = app.caret_cell().unwrap();
    assert!(caret_col >= app.vt.sidebar_w);
    assert!(caret_col.abs_diff(col) <= 2, "{caret_col} vs {col}");
    assert!(caret_row.abs_diff(row) <= 1, "{caret_row} vs {row}");

    let mut frame = Vec::new();
    app.emit_frame(&mut frame).unwrap();
    let frame = String::from_utf8_lossy(&frame);
    assert!(frame.ends_with(&format!(
        "\x1b[{};{}H\x1b[?25h",
        caret_row + 1,
        caret_col + 1
    )));

    // Find owns the final hardware cursor.
    press(&mut app, KeyCode::Char('f'), CTRL);
    let mut frame = Vec::new();
    app.emit_frame(&mut frame).unwrap();
    let find = app.chrome_summary().find.as_ref().unwrap();
    let (x, y) = find.cursor.unwrap();
    assert!(find.rect.contains((x, y).into()));
    assert!(String::from_utf8_lossy(&frame).ends_with(&format!(
        "\x1b[{};{}H\x1b[?25h",
        y + 1,
        x + 1
    )));
}

#[test]
fn sidebar_click_jumps_to_the_heading() {
    let mut app = contract();
    let Some(heading) = (0..app.doc.blocks.len())
        .rev()
        .find(|&i| app.doc.para(i).is_some_and(|p| p.heading_level.is_some()))
    else {
        return;
    };
    let headings_before = (0..heading)
        .filter(|&i| app.doc.para(i).is_some_and(|p| p.heading_level.is_some()))
        .count();
    press(&mut app, KeyCode::Char('o'), ALT);
    app.chrome();
    let heading_row = app
        .hits
        .find_rect(|h| {
            *h == docx_cli::canvas::chrome_contract::ChromeHit::DrawerItem(headings_before)
        })
        .unwrap();
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: heading_row.x,
        row: heading_row.y,
        modifiers: NONE,
    });
    assert_eq!(app.active, heading);
    let max = app.vt.max_scroll(app.doc.height);
    assert_eq!(app.vt.scroll_y_px, app.doc.blocks[heading].y_top().min(max));
}

#[test]
fn enter_splits_backspace_merges_and_undo_redo_follow() {
    let mut app = blank();
    type_str(&mut app, "AAABBB");
    for _ in 0..3 {
        press(&mut app, KeyCode::Left, NONE);
    }
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(texts(&app), ["AAA", "BBB"]);
    assert_eq!((app.active, app.caret()), (1, 0));

    press(&mut app, KeyCode::Backspace, NONE);
    assert_eq!(texts(&app), ["AAABBB"]);
    assert_eq!((app.active, app.caret()), (0, 3));

    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(texts(&app), ["AAA", "BBB"]);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(texts(&app), ["AAABBB"]);
    press(&mut app, KeyCode::Char('y'), CTRL);
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(texts(&app), ["AAABBB"]);
    assert_eq!(app.doc.blocks.len(), 1);
}

#[test]
fn arrows_cross_paragraph_boundaries() {
    let mut app = blank();
    type_str(&mut app, "AAA");
    press(&mut app, KeyCode::Enter, NONE);
    type_str(&mut app, "BBB");
    press(&mut app, KeyCode::Up, NONE);
    assert_eq!(app.active, 0);
    press(&mut app, KeyCode::Down, NONE);
    assert_eq!(app.active, 1);
    press(&mut app, KeyCode::Home, NONE);
    press(&mut app, KeyCode::Left, NONE);
    assert_eq!((app.active, app.caret()), (0, 3));
    press(&mut app, KeyCode::Right, NONE);
    assert_eq!((app.active, app.caret()), (1, 0));
}

#[test]
fn backspace_does_not_merge_into_a_revised_paragraph_or_table() {
    let mut app = contract();
    let Some(revised) =
        (0..app.doc.blocks.len()).find(|&i| app.doc.para(i).is_some_and(|p| p.has_revisions))
    else {
        panic!("fixture has a paragraph with tracked changes");
    };
    let before = texts(&app);
    assert!(app.doc.merge_with_prev(revised).is_none());
    assert!(app.doc.merge_with_prev(revised + 1).is_none());
    assert_eq!(texts(&app), before);
}

#[test]
fn f2_two_beolsik_composes_hangul_with_jamo_backspace() {
    let mut composer = HangulComposer::default();
    let mut out = String::new();
    for ch in "gksrmf".chars() {
        out.push_str(&composer.push_ascii(ch).unwrap().committed);
    }
    out.extend(composer.flush());
    assert_eq!(out, "한글");

    let mut app = blank();
    press(&mut app, KeyCode::F(2), NONE);
    assert!(app.hangul_mode);
    type_str(&mut app, "gksrmf");
    assert_eq!(texts(&app), ["한글"]);
    assert_eq!(app.doc.para(0).unwrap().preedit, Some((3, 6)));
    // Backspace takes one jamo off the syllable being composed.
    press(&mut app, KeyCode::Backspace, NONE);
    assert_eq!(texts(&app), ["한그"]);
    press(&mut app, KeyCode::F(2), NONE);
    assert_eq!(app.doc.para(0).unwrap().preedit, None);
    type_str(&mut app, "ok");
    assert_eq!(texts(&app), ["한그ok"]);
}

#[test]
fn f5_font_picker_filters_installed_families_and_applies_one() {
    let mut app = blank();
    assert!(!app.families.is_empty());
    let pinned: Vec<&str> = STAPLES
        .iter()
        .copied()
        .filter(|s| app.families.iter().any(|f| f == s))
        .collect();
    assert!(app
        .families
        .iter()
        .map(String::as_str)
        .take(pinned.len())
        .eq(pinned.iter().copied()));
    let mut sorted = app.families.clone();
    sorted.dedup();
    assert_eq!(sorted.len(), app.families.len());

    type_str(&mut app, "hello");
    press(&mut app, KeyCode::Char('a'), CTRL);
    press(&mut app, KeyCode::F(5), NONE);
    assert!(matches!(app.panel, Some(Panel::Fonts(_))));
    let target = app.families.last().unwrap().clone();
    let query: String = target.chars().take(4).collect::<String>().to_lowercase();
    type_str(&mut app, &query);
    let matches = filter_families(&app.families, &query);
    assert!(!matches.is_empty() && matches.len() < app.families.len());
    assert!(matches.iter().all(|m| m.to_lowercase().contains(&query)));
    let expected = matches[0].to_string();

    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.panel, None);
    assert_eq!(texts(&app), ["hello"]);
    let runs = &app.doc.para(0).unwrap().runs;
    assert_eq!(runs[0].font.as_deref(), Some(expected.as_str()));
    let edits = diff_to_edits(&app.baseline, &app.doc);
    assert!(
        matches!(edits.as_slice(), [DocEdit::SetParagraph { .. }]),
        "{edits:?}"
    );
}

#[test]
fn f6_hands_unsaved_edits_to_the_text_viewer_and_back() {
    let mut app = contract();
    let original = texts(&app);
    type_str(&mut app, "draft ");
    press(&mut app, KeyCode::Enter, NONE);
    press(&mut app, KeyCode::F(6), NONE);
    assert_eq!(app.exit, Some(ExitRequest::SwitchToText));
    let edited = texts(&app);

    let before_focus = app.focus();
    let before_caret = app.caret();
    let CanvasExit::SwitchToText {
        doc,
        path,
        pending_edits,
        dirty,
        view_state,
    } = app.into_exit()
    else {
        panic!("F6 switches to the text viewer");
    };
    assert!(dirty);
    assert_eq!(pending_edits.len(), 2);
    assert_eq!(path, Some(fixture("contract_kr.docx")));
    assert_eq!(view_state.focus, before_focus);
    assert_eq!(view_state.caret, before_caret);

    // Coming back with the same document and edits restores the unsaved state and view state.
    let launch = CanvasLaunch {
        path,
        author: "tester".to_string(),
        caps: caps(TerminalImageProtocol::Sixel, 20),
        pending_edits: pending_edits.clone(),
        hangul_mode: false,
        dirty,
        view_state: Some(view_state),
    };
    let back = CanvasApp::new(doc, launch, (110, 32));
    assert_eq!(texts(&back), edited);
    assert_ne!(edited, original);
    assert_eq!(back.focus(), before_focus);
    assert_eq!(back.caret(), before_caret);
    assert_eq!(diff_to_edits(&back.baseline, &back.doc), pending_edits);
}

#[test]
fn ctrl_q_asks_before_discarding_unsaved_edits() {
    let mut app = blank();
    type_str(&mut app, "x");
    press(&mut app, KeyCode::Char('q'), CTRL);
    assert_eq!(app.exit, None);
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!((app.exit, app.prompt.clone()), (None, None));
    press(&mut app, KeyCode::Char('q'), CTRL);
    press(&mut app, KeyCode::Char('d'), NONE);
    assert_eq!(app.exit, Some(ExitRequest::Quit));
}

#[test]
fn ctrl_s_on_untitled_prompts_for_a_path_and_find_jumps_between_matches() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = blank();
    type_str(&mut app, "alpha");
    press(&mut app, KeyCode::Enter, NONE);
    type_str(&mut app, "beta alpha");
    press(&mut app, KeyCode::Char('s'), CTRL);
    let path = dir.path().join("named.docx");
    type_str(&mut app, &path.display().to_string());
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.status, "Saved");
    assert_eq!(app.path.as_deref(), Some(path.as_path()));
    assert_eq!(file_texts(&path), ["alpha", "beta alpha"]);

    press(&mut app, KeyCode::Char('f'), CTRL);
    type_str(&mut app, "ALPHA");
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.active, 0);
    assert_eq!(app.doc.para(0).unwrap().selection(), Some((0, 5)));
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.active, 1);
    assert_eq!(app.doc.para(1).unwrap().selection(), Some((5, 10)));
    press(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
    assert_eq!(app.active, 0);
}

#[test]
fn copy_cut_paste_stay_in_session_and_reach_the_terminal_clipboard() {
    let mut app = blank();
    type_str(&mut app, "copy me");
    press(&mut app, KeyCode::Char('a'), CTRL);
    press(&mut app, KeyCode::Char('x'), CTRL);
    assert_eq!(texts(&app), [""]);
    let mut frame = Vec::new();
    app.emit_frame(&mut frame).unwrap();
    // "copy me" in base64, as an OSC 52 clipboard write.
    assert!(String::from_utf8_lossy(&frame).contains("\x1b]52;c;Y29weSBtZQ==\x07"));
    press(&mut app, KeyCode::Char('v'), CTRL);
    press(&mut app, KeyCode::Char('v'), CTRL);
    assert_eq!(texts(&app), ["copy mecopy me"]);
    app.paste("\r\nsecond");
    assert_eq!(texts(&app), ["copy mecopy me", "second"]);
}

#[test]
fn sixel_dirty_strip_is_band_aligned_and_valid() {
    for cell_h in [16u16, 18, 20, 24] {
        let band = sixel_band_rows(cell_h);
        assert_eq!(band, [3, 1, 3, 1][usize::from((cell_h - 16) / 2).min(3)]);
        assert_eq!((u32::from(band) * u32::from(cell_h)) % 6, 0);

        let doc = DocxDocument::open(fixture("contract_kr.docx")).unwrap();
        let mut app = launch(doc, None, caps(TerminalImageProtocol::Sixel, cell_h));
        let vt = app.vt;
        let mut swash = SwashCache::new();
        let (mut cur, mut prev, mut out) = (Vec::new(), Vec::new(), Vec::new());

        paint_canvas(&mut app.doc, &mut swash, &vt, app.active, true, &mut cur);
        let full = compute_dirty_sixel_strip(&cur, &prev, vt.band_geom())
            .unwrap()
            .unwrap();
        assert_eq!((full.row0, full.rows), (0, vt.canvas_rows));
        assert_eq!(full.px_h % 6, 0);
        emit_sixel_strip(&mut out, &cur, &mut prev, vt.band_geom(), full).unwrap();
        assert_eq!(
            compute_dirty_sixel_strip(&cur, &prev, vt.band_geom()).unwrap(),
            None
        );

        type_str(&mut app, "A");
        let started = Instant::now();
        paint_canvas(&mut app.doc, &mut swash, &vt, app.active, true, &mut cur);
        let render_ms = started.elapsed().as_secs_f32() * 1000.0;
        let strip = compute_dirty_sixel_strip(&cur, &prev, vt.band_geom())
            .unwrap()
            .unwrap();
        assert!(
            strip.rows < vt.canvas_rows,
            "one keystroke repaints a strip, not the canvas"
        );
        assert_eq!(strip.row0 % band, 0);
        assert_eq!(strip.rows % band, 0);
        assert_eq!(strip.px_h, u32::from(strip.rows) * vt.cell_h);
        assert_eq!(strip.px_h % 6, 0);

        out.clear();
        let started = Instant::now();
        let bytes = emit_sixel_strip(&mut out, &cur, &mut prev, vt.band_geom(), strip).unwrap();
        let sixel_ms = started.elapsed().as_secs_f32() * 1000.0;
        let text = String::from_utf8(out.clone()).unwrap();
        let at = format!(
            "\x1b[{};{}H\x1bP",
            strip.row0 + vt.band_geom().origin_row + 1,
            vt.canvas_col0 + 1
        );
        assert!(
            text.starts_with(&at) && text.ends_with("\x1b\\"),
            "{:?}",
            &text[..24]
        );
        assert_eq!(
            compute_dirty_sixel_strip(&cur, &prev, vt.band_geom()).unwrap(),
            None
        );
        eprintln!(
            "BENCH cell_h={cell_h} blocks={} strip_rows={} ({}x{}px) render={render_ms:.2}ms \
             sixel={sixel_ms:.2}ms bytes={bytes}",
            app.doc.blocks.len(),
            strip.rows,
            vt.px_w,
            strip.px_h,
        );
    }
}

#[test]
fn sixel_frame_through_the_app_repaints_only_after_a_change() {
    let mut app = contract();
    let geom = app.vt.band_geom();
    assert!(
        matches!(geom.origin_row, 6 | 7),
        "unexpected canvas origin row: {}",
        geom.origin_row
    );
    let row = geom.origin_row + 1;
    let mut first = Vec::new();
    app.emit_frame(&mut first).unwrap();
    assert!(String::from_utf8_lossy(&first).contains(&format!("\x1b[{row};6H\x1bP")));
    let mut idle = Vec::new();
    app.emit_frame(&mut idle).unwrap();
    assert!(!String::from_utf8_lossy(&idle).contains("\x1bP"));
    // Opening the sidebar moves the canvas: the old region is cleared before repaint at column 30.
    press(&mut app, KeyCode::Char('c'), ALT);
    let mut moved = Vec::new();
    app.emit_frame(&mut moved).unwrap();
    let moved = String::from_utf8_lossy(&moved);
    assert!(
        moved.contains(&format!("\x1b[{row};6H\x1b[105X"))
            && moved.contains(&format!("\x1b[{row};30H\x1bP"))
    );
}

#[test]
fn kitty_and_iterm2_emit_a_full_png_frame() {
    for (protocol, marker) in [
        (TerminalImageProtocol::Kitty, "\x1b_G"),
        (TerminalImageProtocol::ITerm2, "\x1b]1337;File="),
    ] {
        let doc = DocxDocument::open(fixture("contract_kr.docx")).unwrap();
        let caps = caps(protocol, 20);
        let mut app = launch(doc, None, caps);
        let vt = app.vt;
        let geom = vt.band_geom();
        assert!(
            matches!(geom.origin_row, 6 | 7),
            "unexpected canvas origin row: {}",
            geom.origin_row
        );
        let row = geom.origin_row + 1;
        let mut rgba = Vec::new();
        paint_canvas(
            &mut app.doc,
            &mut SwashCache::new(),
            &vt,
            0,
            true,
            &mut rgba,
        );
        let payload = if protocol == TerminalImageProtocol::Kitty {
            encode_kitty_band_rgba(
                &rgba,
                vt.px_w,
                vt.px_h,
                vt.canvas_cols,
                vt.canvas_rows,
                KITTY_BAND_ID_BASE,
            )
        } else {
            encode_iterm2_rgba(&rgba, vt.px_w, vt.px_h, vt.canvas_cols, vt.canvas_rows)
        }
        .unwrap();
        assert!(
            payload.len() > 1000 && payload.contains(marker),
            "{protocol:?}"
        );

        let mut frame = Vec::new();
        app.emit_frame(&mut frame).unwrap();
        let frame = String::from_utf8_lossy(&frame);
        assert!(
            frame.contains(&format!("\x1b[{row};6H{marker}")),
            "{protocol:?}"
        );
        let mut idle = Vec::new();
        app.emit_frame(&mut idle).unwrap();
        assert!(!String::from_utf8_lossy(&idle).contains(marker));

        let mut bye = Vec::new();
        app.leave(&mut bye).unwrap();
        // The media crate remembers Kitty use process-wide, so only the Kitty case is certain.
        if protocol == TerminalImageProtocol::Kitty {
            assert!(!bye.is_empty());
        }
    }
}

#[test]
fn prompt_composition_flushes_when_switching_keyboards() {
    let mut app = blank();
    press(&mut app, KeyCode::Char('f'), CTRL);
    press(&mut app, KeyCode::F(2), NONE);
    type_str(&mut app, "gksrmf");
    press(&mut app, KeyCode::Backspace, NONE);
    assert_eq!(app.find_bar.as_ref().unwrap().query, "한그");
    press(&mut app, KeyCode::Char(' '), KeyModifiers::SHIFT);
    type_str(&mut app, "X");
    press(&mut app, KeyCode::F(2), NONE);
    type_str(&mut app, "rk");
    assert_eq!(app.find_bar.as_ref().unwrap().query, "한그X가");
}

#[test]
fn pixel_frames_start_below_the_toolbar_and_after_the_sidebar() {
    for (protocol, marker) in [
        (TerminalImageProtocol::Sixel, "\x1bP"),
        (TerminalImageProtocol::Kitty, "\x1b_Gf=100,a=T,q=2,i=4300,"),
        (TerminalImageProtocol::ITerm2, "\x1b]1337;File="),
    ] {
        let mut app = launch(
            DocxDocument::create_blank().unwrap(),
            None,
            caps(protocol, 20),
        );
        type_str(&mut app, "copy me");
        press(&mut app, KeyCode::Char('a'), CTRL);
        press(&mut app, KeyCode::Char('c'), CTRL);
        press(&mut app, KeyCode::Char('o'), ALT);
        let geom = app.vt.band_geom();
        assert_eq!(geom.origin_col, 29);
        assert_eq!(geom.origin_row, 6);
        let mut out = Vec::new();
        app.emit_frame(&mut out).unwrap();
        let frame = String::from_utf8_lossy(&out);
        assert!(
            frame.contains(&format!("\x1b[7;{}H{marker}", geom.origin_col + 1)),
            "{protocol:?}"
        );
        let osc = bitefoundry_tui_mouse::encode_osc52("copy me");
        assert_eq!(frame.matches(&osc).count(), 1);
        out.clear();
        app.emit_frame(&mut out).unwrap();
        let idle = String::from_utf8_lossy(&out);
        assert!(!idle.contains(marker) && !idle.contains(&osc));
    }
}
