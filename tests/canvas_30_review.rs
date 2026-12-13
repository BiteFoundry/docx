//! Canvas v0.3.0 review: markup view, revisions panel, comment threads and the rich clipboard,
//! driven through a headless `CanvasApp` with key and mouse events.

use std::path::{Path, PathBuf};

use bitefoundry_docx::{
    DocEdit, DocxDocument, EditOptions, OpcConfig, RevisionKind, StyledRunInput,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use cosmic_text::{Action, SwashCache};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::layout::Focus;
use docx_cli::canvas::render::paint_canvas;
use docx_cli::canvas::{CanvasApp, CanvasExit, CanvasLaunch, MarkupView, Panel, Prompt};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

const BLUE: [u8; 4] = [0x1D, 0x4E, 0xD8, 0xFF];
const CRIMSON: [u8; 4] = [0xB9, 0x1C, 0x1C, 0xFF];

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

/// The contract fixture copied into `dir`: insertion #20 "15일" and deletion #21 "30일" in
/// paragraph 2, insertion #22 in paragraph 3, and comment 30 (without a `w14:paraId`) on
/// paragraph 2.
fn contract(dir: &Path) -> CanvasApp {
    let path = dir.join("contract.docx");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/contract_kr.docx");
    std::fs::copy(fixture, &path).unwrap();
    launch_with(
        DocxDocument::open(&path).unwrap(),
        Some(path),
        Vec::new(),
        false,
    )
}

fn opts(track_all_changes: bool) -> EditOptions {
    EditOptions {
        author: "tester".to_string(),
        timestamp_utc: None,
        strip_signatures: true,
        force_unprotect: false,
        track_all_changes,
    }
}

fn edited(doc: &DocxDocument, edits: &[DocEdit], track: bool) -> DocxDocument {
    let (bytes, _) = doc.apply_edits_bytes(edits, &opts(track)).unwrap();
    DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap()
}

fn run(text: &str) -> StyledRunInput {
    StyledRunInput {
        text: text.to_string(),
        ..StyledRunInput::default()
    }
}

/// A blank document whose body is one paragraph per entry of `paras`.
fn doc_of(paras: &[Vec<StyledRunInput>]) -> DocxDocument {
    let mut edits = vec![DocEdit::SetParagraph {
        path: "/body/p[1]".to_string(),
        runs: paras[0].clone(),
        align: None,
        spacing: None,
        indent: None,
        page_break_before: None,
        preserve_base_style: true,
        edit_hyperlinks: true,
    }];
    for (i, runs) in paras.iter().enumerate().skip(1) {
        edits.push(DocEdit::InsertParagraphAfter {
            after_path: Some(format!("/body/p[{i}]")),
            runs: Vec::new(),
            heading_level: None,
            align: None,
            style_id: None,
            list: None,
        });
        edits.push(DocEdit::SetParagraph {
            path: format!("/body/p[{}]", i + 1),
            runs: runs.clone(),
            align: None,
            spacing: None,
            indent: None,
            page_break_before: None,
            preserve_base_style: true,
            edit_hyperlinks: true,
        });
    }
    edited(&DocxDocument::create_blank().unwrap(), &edits, false)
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

fn click(app: &mut CanvasApp, hit: docx_cli::canvas::chrome_contract::ChromeHit) {
    app.chrome();
    let r = app.hits.find_rect(|h| *h == hit).unwrap();
    let (column, row) = (r.x, r.y);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: NONE,
    });
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Up(MouseButton::Left),
        column,
        row,
        modifiers: NONE,
    });
}

fn click_button(app: &mut CanvasApp, button: &str) {
    click(
        app,
        docx_cli::canvas::chrome_contract::ChromeHit::DrawerAction(button.into()),
    );
}

fn visible(app: &mut CanvasApp) -> String {
    app.chrome();
    let summary = app.chrome_summary();
    format!(
        "{}\n{}",
        summary.drawer_title,
        summary.drawer.visible_items.join("\n")
    )
}

fn frame(app: &mut CanvasApp) -> String {
    let mut out = Vec::new();
    app.emit_frame(&mut out).unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

fn texts(app: &CanvasApp) -> Vec<String> {
    (0..app.doc.blocks.len())
        .filter_map(|i| app.doc.para(i).map(|p| p.text()))
        .collect()
}

fn revision_ids(doc: &DocxDocument) -> Vec<&str> {
    doc.revisions().iter().map(|r| r.id.as_str()).collect()
}

fn comment_texts(doc: &DocxDocument) -> Vec<&str> {
    doc.comments().iter().map(|c| c.text.as_str()).collect()
}

/// Adds a comment with `text` on the current selection through `Alt+Shift+C`.
fn add_comment(app: &mut CanvasApp, text: &str) {
    press(app, KeyCode::Char('C'), ALT | SHIFT);
    assert_eq!(app.prompt, Some(Prompt::Comment(String::new())));
    type_str(app, text);
    press(app, KeyCode::Enter, NONE);
    assert_eq!(app.status, "Comment added");
}

/// Pixels of `color` at or right of canvas column `from_x` after painting without a caret.
fn painted(app: &mut CanvasApp, color: [u8; 4], from_x: i32) -> usize {
    let (vt, focus) = (app.vt, app.focus());
    let (mut swash, mut rgba) = (SwashCache::new(), Vec::new());
    paint_canvas(&mut app.doc, &mut swash, &vt, focus, false, &mut rgba);
    let w = vt.px_w as usize;
    let right = |(i, _): &(usize, &[u8; 4])| (i % w) as i32 >= from_x;
    let pixels = rgba.as_chunks::<4>().0.iter().enumerate().filter(right);
    pixels.filter(|(_, px)| **px == color).count()
}

/// 첫째 / 둘째 / 셋째, where only the paragraph mark of 둘째 is a tracked deletion.
fn mark_deletion_doc() -> DocxDocument {
    let doc = doc_of(&[vec![run("첫째")], vec![run("둘째")], vec![run("셋째")]]);
    let delete = DocEdit::DeleteParagraph {
        path: "/body/p[2]".to_string(),
    };
    let doc = edited(&doc, &[delete], true);
    let text = doc
        .revisions()
        .iter()
        .find(|r| r.kind == RevisionKind::Delete);
    let keep_text = DocEdit::RejectRevision {
        id: text.unwrap().id.clone(),
    };
    edited(&doc, &[keep_text], false)
}

#[test]
fn typing_a_comment_and_an_accepted_paragraph_mark_undo_redo_switch_and_save_as_one_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("marks.docx");
    let mut app = launch_with(mark_deletion_doc(), Some(path.clone()), Vec::new(), false);
    assert_eq!(texts(&app), ["첫째", "둘째", "셋째"]);
    let kinds: Vec<_> = app.docx().revisions().iter().map(|r| r.kind).collect();
    assert_eq!(kinds, [RevisionKind::ParagraphMarkDelete]);

    type_str(&mut app, "A");
    add_comment(&mut app, "note");
    assert_eq!(comment_texts(app.docx()), ["note"]);
    press(&mut app, KeyCode::Char('A'), ALT | SHIFT);
    assert!(
        app.status.starts_with("Accepted revision #"),
        "{}",
        app.status
    );
    let merged = ["A첫째", "둘째셋째"];
    assert_eq!(texts(&app), merged);
    assert!(app.docx().revisions().is_empty());

    // Undo the accept: three paragraphs again, the comment stays.
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(texts(&app), ["A첫째", "둘째", "셋째"]);
    assert_eq!(app.docx().revisions().len(), 1);
    assert_eq!(comment_texts(app.docx()), ["note"]);
    // Undo the comment: the typed text stays and is unsaved.
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert!(app.docx().comments().is_empty());
    assert_eq!(texts(&app)[0], "A첫째");
    assert!(app.dirty());
    // Undo the typing.
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(texts(&app), ["첫째", "둘째", "셋째"]);
    assert!(!app.dirty());

    for _ in 0..3 {
        press(&mut app, KeyCode::Char('y'), CTRL);
    }
    assert_eq!(texts(&app), merged);
    assert_eq!(comment_texts(app.docx()), ["note"]);
    assert!(app.docx().revisions().is_empty());

    press(&mut app, KeyCode::F(6), NONE);
    let CanvasExit::SwitchToText {
        doc,
        path: kept,
        pending_edits,
        dirty,
        ..
    } = app.into_exit()
    else {
        panic!("F6 switches to the text viewer");
    };
    assert!(dirty);
    assert_eq!(comment_texts(&doc), ["note"]);
    assert!(doc.revisions().is_empty());

    let mut app = launch_with(doc, kept, pending_edits, dirty);
    assert!(app.dirty());
    assert_eq!(texts(&app), merged);
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    assert!(!app.dirty());

    let saved = DocxDocument::open(&path).unwrap();
    assert_eq!(comment_texts(&saved), ["note"]);
    assert!(saved.revisions().is_empty());
    let reopened = launch_with(saved, Some(path), Vec::new(), false);
    assert_eq!(texts(&reopened), merged);
    assert!(!reopened.dirty());
}

#[test]
fn comments_anchor_to_the_selection_and_threads_reply_resolve_delete_undo_and_save() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = contract(dir.path());
    let first = texts(&app)[0].clone();
    assert_eq!(first, "본 계약은 {{회사명}}과(와) 체결합니다.");

    // A selection inside one paragraph: byte offsets become character offsets.
    let at = first.find("계약").unwrap();
    app.doc.para_mut(0).unwrap().select(at, at + "계약".len());
    add_comment(&mut app, "용어 확인");
    let hangul = app.docx().comments().iter().find(|c| c.text == "용어 확인");
    let hangul = hangul.unwrap().clone();
    assert_eq!(hangul.quoted_text.as_deref(), Some("계약"));
    assert_eq!(hangul.anchor_path.as_deref(), Some("/body/p[1]"));

    // A selection from the middle of paragraph 1 to the middle of paragraph 2.
    app.doc.para_mut(0).unwrap().set_caret(at);
    press(&mut app, KeyCode::Down, SHIFT);
    press(&mut app, KeyCode::End, SHIFT);
    add_comment(&mut app, "두 문단");
    let across = app.docx().comments().iter().find(|c| c.text == "두 문단");
    let quoted = across.unwrap().quoted_text.clone().unwrap();
    assert_eq!(
        quoted,
        "계약은 {{회사명}}과(와) 체결합니다.
지급 기한은 15일 이내입니다."
    );

    // No selection: the comment is on the whole paragraph.
    press(&mut app, KeyCode::Esc, NONE);
    add_comment(&mut app, "문단 전체");
    let whole = app.docx().comments().iter().find(|c| c.text == "문단 전체");
    assert_eq!(whole.unwrap().anchor_path.as_deref(), Some("/body/p[2]"));

    // The panel lists the threads; the fixture's comment 30 has no `w14:paraId` yet.
    press(&mut app, KeyCode::Char('c'), ALT);
    assert_eq!(app.panel, Some(Panel::Comments));
    let shown = visible(&mut app);
    assert!(
        shown.contains(" Comments (4)")
            && ["+Add", "Reply", "Resolve", "Del", "Edit"]
                .iter()
                .all(|x| app
                    .hits
                    .find_rect(|h| *h
                        == docx_cli::canvas::chrome_contract::ChromeHit::DrawerAction((*x).into()))
                    .is_some()),
        "{shown}"
    );
    let order: Vec<String> = comment_texts(app.docx())
        .iter()
        .map(|t| t.to_string())
        .collect();
    let legacy = order.iter().position(|t| t == "재무팀 승인 완료").unwrap();
    click(
        &mut app,
        docx_cli::canvas::chrome_contract::ChromeHit::DrawerItem(legacy),
    );
    click_button(&mut app, "Reply");
    let reply_prompt = Prompt::CommentReply {
        parent_id: "30".to_string(),
        text: String::new(),
    };
    assert_eq!(app.prompt, Some(reply_prompt));
    type_str(&mut app, "네, 확인했습니다");
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.status, "Reply added");
    let reply = app
        .docx()
        .comments()
        .iter()
        .find(|c| c.text == "네, 확인했습니다");
    assert_eq!(reply.unwrap().parent_id.as_deref(), Some("30"));
    // The reply is listed right under its thread.
    let shown = visible(&mut app);
    let (root_at, reply_at) = (shown.find("재무팀 승인 완료"), shown.find("  ↳ tester: 네"));
    assert!(root_at.is_some() && root_at < reply_at, "{shown}");

    // Resolving with the reply picked resolves its thread, and toggles back.
    click(
        &mut app,
        docx_cli::canvas::chrome_contract::ChromeHit::DrawerItem(legacy + 1),
    );
    let resolved = |app: &CanvasApp| {
        app.docx()
            .comments()
            .iter()
            .find(|c| c.id == "30")
            .unwrap()
            .resolved
    };
    click_button(&mut app, "Resolve");
    assert_eq!(app.status, "Comment resolved");
    assert!(resolved(&app));
    assert!(visible(&mut app).contains("[✓] 박PM: 재무팀 승인 완료"));
    click_button(&mut app, "Resolve");
    assert!(!resolved(&app));
    assert!(!visible(&mut app).contains("[✓]"));
    click_button(&mut app, "Resolve");

    // Deleting the top-level comment takes its reply along; undo and redo restore and repeat.
    click(
        &mut app,
        docx_cli::canvas::chrome_contract::ChromeHit::DrawerItem(legacy),
    );
    click_button(&mut app, "Del");
    assert_eq!(app.status, "Comment deleted");
    let left = ["용어 확인", "두 문단", "문단 전체"];
    let mut now = comment_texts(app.docx());
    now.sort_unstable();
    let mut want = left;
    want.sort_unstable();
    assert_eq!(now, want);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(app.docx().comments().len(), 5);
    assert!(resolved(&app));
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(app.docx().comments().len(), 3);

    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    let saved = DocxDocument::open(app.path.as_ref().unwrap()).unwrap();
    let mut on_disk = comment_texts(&saved);
    on_disk.sort_unstable();
    assert_eq!(on_disk, want);
    let kept = saved
        .comments()
        .iter()
        .find(|c| c.text == "용어 확인")
        .unwrap();
    assert_eq!(kept.quoted_text.as_deref(), Some("계약"));
}

#[test]
fn comment_prompts_compose_hangul_and_alt_c_still_toggles_the_panel() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = contract(dir.path());
    press(&mut app, KeyCode::F(2), NONE);
    press(&mut app, KeyCode::Char('C'), ALT | SHIFT);
    // 2-beolsik `gks` composes 한.
    type_str(&mut app, "gks");
    assert_eq!(app.prompt, Some(Prompt::Comment("한".to_string())));
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(comment_texts(app.docx()).last(), Some(&"한"));

    press(&mut app, KeyCode::Char('c'), ALT);
    assert_eq!(app.panel, Some(Panel::Comments));
    click_button(&mut app, "+Add");
    assert!(
        matches!(app.form_dialog.as_ref(),Some(d) if d.kind==docx_cli::canvas::dialog::DialogKind::Comment && d.field("Text").value.is_empty())
    );
    press(&mut app, KeyCode::Esc, NONE);
    click_button(&mut app, "Reply");
    type_str(&mut app, "sp");
    assert!(matches!(&app.prompt, Some(Prompt::CommentReply { text, .. }) if text == "네"));
    press(&mut app, KeyCode::Esc, NONE);
    press(&mut app, KeyCode::Char('c'), ALT);
    assert_eq!(app.panel, None);
}

#[test]
fn markup_view_cycles_and_all_markup_draws_tracked_changes_without_editing_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = contract(dir.path());
    let text_x = app.vt.doc_to_canvas(0, 0).0;
    assert_eq!(app.doc.markup, MarkupView::Simple);
    // Simple: the bar left of the text, and no change drawn in the text.
    assert!(painted(&mut app, CRIMSON, 0) > 0);
    assert_eq!(painted(&mut app, CRIMSON, text_x), 0);
    assert_eq!(painted(&mut app, BLUE, text_x), 0);

    press(&mut app, KeyCode::Char('m'), ALT);
    assert_eq!(
        (app.doc.markup, app.status.as_str()),
        (MarkupView::All, "Markup: All")
    );
    assert!(
        painted(&mut app, BLUE, text_x) > 0,
        "insertions are underlined in blue"
    );
    assert!(
        painted(&mut app, CRIMSON, text_x) > 0,
        "deletions are struck in crimson"
    );
    assert!(painted(&mut app, CRIMSON, 0) > painted(&mut app, CRIMSON, text_x));
    // The deleted "30일" is drawn only: no paragraph holds it, and nothing is unsaved.
    assert!(texts(&app).iter().all(|t| !t.contains("30")));
    assert_eq!(texts(&app)[1], "지급 기한은 15일 이내입니다.");
    assert!(!app.dirty());

    press(&mut app, KeyCode::Char('m'), ALT);
    assert_eq!(
        (app.doc.markup, app.status.as_str()),
        (MarkupView::NoMarkup, "Markup: No Markup")
    );
    assert_eq!(painted(&mut app, CRIMSON, 0), 0);
    assert_eq!(painted(&mut app, BLUE, text_x), 0);

    press(&mut app, KeyCode::Char('m'), ALT);
    assert_eq!(
        (app.doc.markup, app.status.as_str()),
        (MarkupView::Original, "Markup: Original")
    );

    press(&mut app, KeyCode::Char('m'), ALT);
    assert_eq!(
        (app.doc.markup, app.status.as_str()),
        (MarkupView::Simple, "Markup: Simple")
    );
}

#[test]
fn all_markup_puts_the_caret_and_clicks_past_the_deleted_text() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = contract(dir.path());
    press(&mut app, KeyCode::Down, NONE);
    press(&mut app, KeyCode::End, NONE);
    let end = app.caret();
    assert_eq!(end, "지급 기한은 15일 이내입니다.".len());
    let plain_x = app.doc.para(1).unwrap().caret_rect().0;

    press(&mut app, KeyCode::Char('m'), ALT);
    let (x, y, h) = app.doc.para(1).unwrap().caret_rect();
    assert!(x > plain_x, "the deleted text takes room: {x} > {plain_x}");
    // A click where the end of the line is drawn lands at the end of the editable text.
    press(&mut app, KeyCode::Home, NONE);
    assert_eq!(app.caret(), 0);
    app.doc
        .act(Focus::Paragraph(1), Action::Click { x, y: y + h / 2 });
    assert_eq!(app.caret(), end);
    // Typing ends the projection for this paragraph and never brings the deletion in.
    type_str(&mut app, "!");
    assert_eq!(texts(&app)[1], "지급 기한은 15일 이내입니다.!");
    let text_x = app.vt.doc_to_canvas(0, 0).0;
    assert_eq!(painted(&mut app, CRIMSON, text_x), 0);
}

#[test]
fn revisions_panel_accepts_rejects_one_or_all_with_undo_and_redo() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = contract(dir.path());
    press(&mut app, KeyCode::Char('r'), ALT);
    assert_eq!(app.panel, Some(Panel::Revisions));
    let shown = visible(&mut app);
    assert!(
        shown.contains(" Revisions (3)")
            && ["Acc", "Rej", "All✓", "All✗"].iter().all(|x| app
                .hits
                .find_rect(|h| *h
                    == docx_cli::canvas::chrome_contract::ChromeHit::DrawerAction((*x).into()))
                .is_some()),
        "{shown}"
    );
    assert!(
        shown.contains("#20 + ") && shown.contains("#21 - "),
        "{shown}"
    );
    assert_eq!(revision_ids(app.docx()), ["21", "20", "22"]);

    // Picking a row jumps to its paragraph; `[Reject]` brings the deleted text back.
    click(
        &mut app,
        docx_cli::canvas::chrome_contract::ChromeHit::DrawerItem(2),
    );
    assert_eq!(app.active, 2);
    click(
        &mut app,
        docx_cli::canvas::chrome_contract::ChromeHit::DrawerItem(0),
    );
    assert_eq!(app.active, 1);
    click_button(&mut app, "Rej");
    assert_eq!(app.status, "Rejected revision #21");
    assert_eq!(revision_ids(app.docx()), ["20", "22"]);
    assert_eq!(texts(&app)[1], "지급 기한은 30일15일 이내입니다.");
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(revision_ids(app.docx()), ["21", "20", "22"]);
    assert_eq!(texts(&app)[1], "지급 기한은 15일 이내입니다.");
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(revision_ids(app.docx()), ["20", "22"]);

    click(
        &mut app,
        docx_cli::canvas::chrome_contract::ChromeHit::DrawerItem(0),
    );
    click_button(&mut app, "Acc");
    assert_eq!(app.status, "Accepted revision #20");
    assert_eq!(revision_ids(app.docx()), ["22"]);

    click_button(&mut app, "All✗");
    assert_eq!(app.status, "Rejected all revisions");
    assert!(app.docx().revisions().is_empty());
    assert!(visible(&mut app).contains(" Revisions (0)"));
    // Undo brings back the paragraph's mark and what all markup draws, not only the list.
    let marked = |app: &CanvasApp| {
        let p = app.doc.para(2).unwrap();
        (p.has_revisions, !p.revision_segments.is_empty())
    };
    assert_eq!(marked(&app), (false, false));
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(revision_ids(app.docx()), ["22"]);
    assert_eq!(marked(&app), (true, true));
    click_button(&mut app, "All✓");
    assert_eq!(app.status, "Accepted all revisions");
    assert!(app.docx().revisions().is_empty());
    click_button(&mut app, "Acc");
    assert_eq!(app.status, "No revisions");

    press(&mut app, KeyCode::Char('s'), CTRL);
    let saved = DocxDocument::open(app.path.as_ref().unwrap()).unwrap();
    assert!(saved.revisions().is_empty());
}

#[test]
fn accept_and_reject_keys_take_the_revision_of_the_active_paragraph() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = contract(dir.path());
    // Paragraph 3 holds revision #22; with the panel closed it comes before the file's first.
    press(&mut app, KeyCode::Down, NONE);
    press(&mut app, KeyCode::Down, NONE);
    assert_eq!(app.active, 2);
    press(&mut app, KeyCode::Char('R'), ALT | SHIFT);
    assert_eq!(app.status, "Rejected revision #22");
    // No revision is left there: the first of the file is next.
    press(&mut app, KeyCode::Char('A'), ALT | SHIFT);
    assert_eq!(app.status, "Accepted revision #21");
    assert_eq!(revision_ids(app.docx()), ["20"]);
}

#[test]
fn copy_keeps_the_formatting_of_each_paragraph_and_plain_paste_drops_it() {
    let styled = StyledRunInput {
        bold: true,
        color: Some("1F4E79".to_string()),
        ..run("굵은 남색")
    };
    let link = StyledRunInput {
        italic: true,
        hyperlink: Some("https://example.com/".to_string()),
        ..run("기울인 링크")
    };
    let mut app = launch_with(
        doc_of(&[vec![styled, run(" plain")], vec![link]]),
        None,
        Vec::new(),
        false,
    );
    let runs = |app: &CanvasApp, idx: usize| app.doc.para(idx).unwrap().runs.clone();
    // As loaded, each run also names the font and size of the file's default style.
    let paras = [runs(&app, 0), runs(&app, 1)];
    assert!(paras[0][0].bold && paras[0][0].color.as_deref() == Some("1F4E79"));
    assert!(!paras[0][1].bold && paras[0][1].color.is_none());
    let linked = paras[1][0].hyperlink.as_deref() == Some("https://example.com/");
    assert!(paras[1][0].italic && linked);

    press(&mut app, KeyCode::Char('a'), CTRL);
    press(&mut app, KeyCode::Char('c'), CTRL);
    assert_eq!(app.status, "Copied 18 characters");
    // Without an OS clipboard the text goes to the terminal's, as an OSC 52 write.
    assert!(frame(&mut app).contains("\x1b]52;c;"));
    assert!(!frame(&mut app).contains("\x1b]52;c;"));

    press(&mut app, KeyCode::End, CTRL);
    press(&mut app, KeyCode::Enter, NONE);
    press(&mut app, KeyCode::Char('v'), CTRL);
    assert_eq!(texts(&app).len(), 4);
    assert_eq!(
        (runs(&app, 2), runs(&app, 3)),
        (paras[0].clone(), paras[1].clone())
    );
    // One undo step takes the whole paste back.
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(texts(&app).len(), 3);
    press(&mut app, KeyCode::Char('y'), CTRL);

    press(&mut app, KeyCode::Enter, NONE);
    press(&mut app, KeyCode::Char(' '), CTRL);
    press(&mut app, KeyCode::Char('V'), CTRL | SHIFT);
    assert_eq!(texts(&app)[4..], ["굵은 남색 plain", "기울인 링크"]);
    assert_eq!(runs(&app, 4), [run("굵은 남색 plain")]);
    assert_eq!(runs(&app, 5), [run("기울인 링크")]);

    // A paste replaces the selection, and a part of a run keeps that run's style.
    press(&mut app, KeyCode::Home, CTRL);
    app.doc.para_mut(0).unwrap().select(0, "굵은".len());
    press(&mut app, KeyCode::Char('c'), CTRL);
    app.doc.para_mut(5).unwrap().select(0, "기울인".len());
    app.active = 5;
    press(&mut app, KeyCode::Char('v'), CTRL);
    assert_eq!(texts(&app)[5], "굵은 링크");
    assert!(runs(&app, 5)[0].bold && runs(&app, 5)[0].color.as_deref() == Some("1F4E79"));
}

#[test]
fn a_failed_semantic_edit_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = contract(dir.path());
    type_str(&mut app, "X");
    let before = (
        texts(&app),
        app.docx().revisions().to_vec(),
        app.docx().comments().to_vec(),
    );
    let missing = DocEdit::AcceptRevision {
        id: "99999".to_string(),
    };
    assert!(app.apply_semantic_edit(missing).is_err());
    let after = (
        texts(&app),
        app.docx().revisions().to_vec(),
        app.docx().comments().to_vec(),
    );
    assert_eq!(before, after);
    assert!(app.dirty());
    // The undo history still holds the typing alone: one step back is the opened file.
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert!(!app.dirty());
    assert!(!texts(&app)[0].starts_with('X'));
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert!(!app.dirty());
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert!(app.dirty() && texts(&app)[0].starts_with('X'));
}
