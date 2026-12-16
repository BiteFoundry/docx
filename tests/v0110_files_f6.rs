use docx_cli::canvas::chrome_contract::{ChromeHit, RibbonCommand as Cmd};
use std::{
    fs,
    path::{Path, PathBuf},
};

use bitefoundry_docx::{DocEdit, DocxDocument, OpcConfig};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use docx_cli::{
    canvas::{
        picker::FilePicker, CanvasApp, CanvasExit, CanvasLaunch, CanvasViewState, Focus, Panel,
        Prompt,
    },
    ops,
    tui::{apply_text_return_to_view_state, materialize_for_text, App, Drawer},
};
use ratatui::{backend::TestBackend, Terminal};
use unicode_width::UnicodeWidthStr;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}
fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}
fn click(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn file(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    ops::import_md_str(text, &path).unwrap();
    path
}

fn canvas(doc: DocxDocument, path: &Path, view_state: Option<CanvasViewState>) -> CanvasApp {
    CanvasApp::new(doc, launch(path, view_state), (120, 12))
}

fn launch(path: &Path, view_state: Option<CanvasViewState>) -> CanvasLaunch {
    CanvasLaunch {
        path: Some(path.into()),
        author: "tester".into(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Kitty,
            cell_px: (8, 16),
            cell_px_exact: true,
        },
        pending_edits: Vec::new(),
        hangul_mode: false,
        dirty: false,
        view_state,
    }
}

fn frame(app: &mut App, w: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, 12)).unwrap();
    let buffer = term.draw(|f| app.draw(f)).unwrap().buffer;
    (0..12)
        .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn open_canvas_query(app: &mut CanvasApp, name: &str) {
    app.handle_key(ctrl('o'));
    app.handle_event(Event::Paste(name.into()));
    app.handle_key(key(KeyCode::Enter));
}

fn text_click_entry(app: &mut App, name: &str) {
    let screen = frame(app, 120);
    let row = screen
        .lines()
        .position(|line| line.trim_start().starts_with(name))
        .unwrap_or_else(|| panic!("missing {name}: {screen}"));
    app.handle_mouse(click(1, row as u16));
}

#[test]
fn picker_lists_supported_documents_and_navigates_relative_and_inaccessible_directories() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for name in ["zoo", "Alpha", ".private"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    for name in ["b.docM", "A.DOCX", "~$lock.docx", ".draft.docm", "note.txt"] {
        fs::write(root.join(name), []).unwrap();
    }
    let mut p = FilePicker::for_path(Some(&root.join("current.docx")));
    let names = |p: &FilePicker| {
        p.matches()
            .iter()
            .map(|e| e.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&p), ["../", "Alpha/", "zoo/", "A.DOCX", "b.docM"]);
    assert_eq!(p.entries[0].path, root.parent().unwrap());
    p.query = "DOC".into();
    assert_eq!(names(&p), ["A.DOCX", "b.docM"]);
    p.selected = 99;
    p.clamp_selected();
    assert_eq!(p.selected, 1);
    p.query = ".".into();
    assert!(!names(&p).contains(&"../".to_string()));
    p.enter_dir(root.join("gone"));
    assert!(p.error.is_some());
    assert_eq!(names(&p), ["../"]);
    p.activate(0);
    assert_eq!(p.dir, root);
    assert!(p.error.is_none() && p.query.is_empty() && p.selected == 0);
    p.activate(1);
    assert_eq!(p.dir, root.join("Alpha"));
    p.up();
    assert_eq!(p.dir, root);
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(FilePicker::for_path(Some(Path::new("a.docx"))).dir, cwd);
    assert_eq!(
        FilePicker::for_path(Some(Path::new("tests/a.docx"))).dir,
        cwd.join("tests")
    );
}

#[test]
fn canvas_open_entry_points_share_the_picker_and_keep_paste_and_formatting_modal() {
    let tmp = tempfile::tempdir().unwrap();
    let a = file(tmp.path(), "한글.docx", "original");
    let b = file(tmp.path(), "b\u{202e}eta.docm", "replacement");
    let mut app = canvas(ops::open(&a).unwrap(), &a, None);
    app.handle_key(ctrl('o'));
    assert_eq!(app.panel, Some(Panel::Files));
    app.chrome();
    let open = app
        .hits
        .find_rect(|h| *h == ChromeHit::Qat(Cmd::OpenFile))
        .unwrap()
        .x;
    let title = app.hits.find_rect(|h| *h == ChromeHit::Title).unwrap().x;
    app.handle_mouse(click(open, 0));
    assert_eq!(app.panel, None);
    app.handle_mouse(click(open, 0));
    assert_eq!(app.panel, Some(Panel::Files));
    app.handle_mouse(click(title, 0));
    assert_eq!(app.panel, None);
    app.handle_mouse(click(title, 0));
    assert_eq!(app.panel, Some(Panel::Files));
    app.handle_key(key(KeyCode::Esc));
    app.handle_key(key(KeyCode::F(9)));
    app.handle_event(Event::Paste("Open File".into()));
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.panel, Some(Panel::Files));
    app.chrome();
    for hit in [
        ChromeHit::Button(Cmd::Bold),
        ChromeHit::Status(docx_cli::canvas::chrome_contract::StatusControl::HangulToggle),
    ] {
        let r = app.hits.find_rect(|h| *h == hit).unwrap();
        app.handle_mouse(click(r.x, r.y));
    }
    assert!(!app.hangul_mode && !app.style.bold);
    app.handle_event(Event::Paste("b\u{202e}\r\nunwanted".into()));
    let mut output = Vec::new();
    app.emit_frame(&mut output).unwrap();
    let screen = String::from_utf8_lossy(&output);
    assert!(!screen.is_empty());
    let summary = app.chrome_summary();
    assert_eq!(summary.drawer_title, "Files");
    assert_eq!(summary.drawer_query.as_deref(), Some("b"));
    assert_eq!(summary.drawer.visible_items[0], "beta.docm");
    assert!(summary.drawer.cursor.is_some());
    assert!(!screen.contains('\u{202e}') && !screen.contains("unwanted"));
    assert_eq!(app.doc.para(0).unwrap().text(), "original");
    assert_eq!(app.focus(), Focus::Paragraph(0));
    assert!(!app.dirty());
    let r = app
        .hits
        .find_rect(|h| *h == ChromeHit::DrawerItem(0))
        .unwrap();
    app.handle_mouse(click(r.x, r.y));
    assert_eq!(app.path.as_deref(), Some(b.as_path()));
    assert!(
        app.status_text().contains("beta.docm")
            && app.ribbon_snapshot().title.contains("beta.docm")
    );
    assert!(!app.status.contains('\u{202e}') && !app.ribbon_snapshot().title.contains('\u{202e}'));
}

#[test]
fn canvas_cancel_failed_open_and_confirm_keep_the_correct_draft_and_history() {
    let tmp = tempfile::tempdir().unwrap();
    let a = file(tmp.path(), "a.docx", "original");
    let b = file(tmp.path(), "b\u{202e}.docx", "replacement");
    fs::write(tmp.path().join("broken.docx"), []).unwrap();
    let mut app = canvas(ops::open(&a).unwrap(), &a, None);
    app.paste("draft ");
    let caret = app.caret();
    open_canvas_query(&mut app, "b\u{202e}.");
    assert_eq!(app.prompt, Some(Prompt::OpenConfirm(b.clone())));
    assert!(!app.status_text().contains('\u{202e}'));
    app.handle_mouse(click(1, 0));
    app.handle_event(Event::Paste("y".into()));
    assert_eq!(app.prompt, Some(Prompt::OpenConfirm(b.clone())));
    app.handle_key(key(KeyCode::F(2)));
    assert!(app.prompt.is_none() && !app.hangul_mode && app.dirty());
    open_canvas_query(&mut app, "broken");
    app.handle_key(key(KeyCode::Char('Y')));
    assert!(app.status.starts_with("Open failed:"));
    assert_eq!(app.path.as_deref(), Some(a.as_path()));
    assert_eq!(app.doc.para(0).unwrap().text(), "draft original");
    assert_eq!(app.caret(), caret);
    app.handle_key(ctrl('z'));
    assert_eq!(app.doc.para(0).unwrap().text(), "original");
    app.handle_key(ctrl('y'));
    app.show_invisibles = true;
    open_canvas_query(&mut app, "b\u{202e}.");
    app.handle_key(key(KeyCode::Char('y')));
    assert_eq!(app.path, Some(b));
    assert!(app.show_invisibles && !app.dirty() && !app.external_change);
    assert_eq!((app.caret(), app.vt.scroll_y_px), (0, 0));
    app.handle_key(ctrl('z'));
    assert_eq!(app.doc.para(0).unwrap().text(), "replacement");
}

#[test]
fn text_filename_uses_display_columns_and_files_escape_and_parent_navigation() {
    let tmp = tempfile::tempdir().unwrap();
    let a = file(tmp.path(), "한글보고서.docx", "original");
    fs::create_dir(tmp.path().join("sub")).unwrap();
    file(&tmp.path().join("sub"), "inside.docx", "inner");
    let mut app = App::open(&a, SemanticStyles::new(editorial_dark())).unwrap();
    frame(&mut app, 100);
    let end = " 한글보고서.docx ".width() as u16;
    app.handle_mouse(click(end, 0));
    assert_eq!(app.drawer, None);
    app.handle_mouse(click(end - 1, 0));
    assert_eq!(app.drawer, Some(Drawer::Files));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.drawer.is_none() && !app.quit);
    frame(&mut app, 10);
    app.handle_mouse(click(end - 1, 0));
    assert_eq!(app.drawer, None);
    app.handle_key(ctrl('o'));
    text_click_entry(&mut app, "sub/");
    assert!(frame(&mut app, 120).contains("inside.docx"));
    app.handle_key(key(KeyCode::Backspace));
    assert!(frame(&mut app, 120).contains("sub/"));
    app.handle_key(key(KeyCode::Char('j')));
    app.handle_key(key(KeyCode::Enter));
    text_click_entry(&mut app, "../");
    assert!(frame(&mut app, 120).contains("sub/"));
    app.handle_key(ctrl('o'));
    assert_eq!(app.drawer, None);
}

#[test]
fn text_dirty_open_confirmation_handles_cancel_error_and_replacement() {
    let tmp = tempfile::tempdir().unwrap();
    let a = file(tmp.path(), "a.docx", "original");
    let b = file(tmp.path(), "b.docx", "second");
    fs::write(tmp.path().join("broken.docx"), []).unwrap();
    let mut app = App::open(&a, SemanticStyles::new(editorial_dark())).unwrap();
    app.handle_key(key(KeyCode::Char('i')));
    app.paste("unsaved");
    app.handle_key(key(KeyCode::Enter));
    let draft = app.doc().source_bytes().to_vec();
    for (attempt, reply) in [("b.docx", 'n'), ("broken.docx", 'y'), ("b.docx", 'Y')] {
        app.handle_key(ctrl('o'));
        text_click_entry(&mut app, attempt);
        assert!(frame(&mut app, 120).contains("Unsaved edits"));
        app.handle_key(key(KeyCode::Char(reply)));
        if reply != 'Y' {
            assert_eq!(app.doc().source_bytes(), draft);
            assert!(app.is_dirty());
            if reply == 'y' {
                assert!(frame(&mut app, 120).contains("Open failed:"));
            }
        }
    }
    assert_eq!(app.doc().source_bytes(), fs::read(b).unwrap());
    assert_eq!(app.cursor_path(), Some("/body/p[1]"));
    assert!(!app.is_dirty() && app.drawer.is_none());
    app.handle_key(ctrl('z'));
    assert!(!app.is_dirty());
}

fn visit(mut app: CanvasApp) -> (App, Option<CanvasViewState>) {
    app.handle_key(key(KeyCode::F(6)));
    let CanvasExit::SwitchToText {
        doc,
        path,
        dirty,
        pending_edits,
        view_state,
    } = app.into_exit()
    else {
        panic!("F6 must switch to text")
    };
    let doc = if pending_edits.is_empty() && !doc.has_overlay() {
        doc
    } else {
        materialize_for_text(&doc, &pending_edits, "tester", view_state.track_all_changes).unwrap()
    };
    let mut text = App::from_doc(
        "visit.docx".into(),
        doc,
        SemanticStyles::new(editorial_dark()),
        true,
        dirty,
    );
    text.apply_view_state(path, Some(&view_state));
    (text, Some(view_state))
}

fn return_to_canvas(mut text: App, mut view: Option<CanvasViewState>, path: &Path) -> CanvasApp {
    text.handle_key(key(KeyCode::F(6)));
    assert!(text.switch_to_canvas);
    apply_text_return_to_view_state(&mut view, &text);
    let doc =
        DocxDocument::from_bytes(text.doc().source_bytes().to_vec(), OpcConfig::default()).unwrap();
    let mut launch = launch(path, view);
    launch.dirty = text.is_dirty();
    CanvasApp::new(doc, launch, (120, 12))
}

#[test]
fn f6_carries_a_semantic_canvas_edit_into_the_text_save_and_its_first_undo() {
    let tmp = tempfile::tempdir().unwrap();
    let path = file(tmp.path(), "tracked.docx", "first");
    let tracked = || {
        let mut app = canvas(ops::open(&path).unwrap(), &path, None);
        app.apply_semantic_edit(DocEdit::SetTrackRevisions { enabled: true })
            .unwrap();
        assert!(app.docx().has_overlay() && app.dirty());
        visit(app).0
    };
    let mut text = tracked();
    assert!(text.doc().track_revisions() && text.is_dirty());
    let seeded = text.doc().source_bytes().to_vec();
    text.handle_key(key(KeyCode::Char('i')));
    text.paste("typed ");
    text.handle_key(key(KeyCode::Enter));
    assert_ne!(text.doc().source_bytes(), seeded);
    text.handle_key(ctrl('z'));
    assert_eq!(text.doc().source_bytes(), seeded);
    assert!(text.doc().track_revisions());
    assert!(!ops::open(&path).unwrap().track_revisions());

    let mut text = tracked();
    text.handle_key(ctrl('s'));
    assert!(!text.is_dirty());
    assert!(ops::open(&path).unwrap().track_revisions());
}

#[test]
fn f6_syncs_body_and_cell_in_both_directions_and_lands_nested_text_in_its_outer_cell() {
    let tmp = tempfile::tempdir().unwrap();
    let path = file(tmp.path(), "tables.docx", "first\n\nsecond");
    let outer = "/body/tbl[1]/tr[1]/tc[2]/p[1]";
    for (after, cols) in [("/body/p[2]", 2), (outer, 1)] {
        ops::table_edit(
            &path,
            None,
            ops::TableEditParams {
                action: ops::TableEditAction::InsertTable,
                after: Some(after.into()),
                rows: Some(1),
                cols: Some(cols),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let make = || canvas(ops::open(&path).unwrap(), &path, None);
    let mut app = make();
    app.active = 1;
    let (mut text, view) = visit(app);
    assert_eq!(text.cursor_path(), Some("/body/p[2]"));
    text.handle_key(key(KeyCode::Up));
    assert_eq!(
        return_to_canvas(text, view, &path).focus(),
        Focus::Paragraph(0)
    );

    let mut app = make();
    app.active = 2;
    app.cell = (0, 1, 0);
    let outer_focus = app.focus();
    let (text, _) = visit(app);
    assert_eq!(text.cursor_path(), Some(outer));
    let (mut text, view) = visit(make());
    for _ in 0..4 {
        text.handle_key(key(KeyCode::Down));
    }
    assert_eq!(
        text.cursor_path(),
        Some("/body/tbl[1]/tr[1]/tc[2]/tbl[1]/tr[1]/tc[1]/p[1]")
    );
    let app = return_to_canvas(text, view, &path);
    assert_eq!(app.focus(), outer_focus);
    let (mut text, view) = visit(app);
    text.handle_key(key(KeyCode::Up));
    assert_eq!(text.cursor_path(), Some("/body/tbl[1]/tr[1]/tc[1]/p[1]"));
    assert_eq!(
        return_to_canvas(text, view, &path).focus(),
        Focus::Cell {
            block: 2,
            row: 0,
            col: 0,
            para: 0
        }
    );
}

#[test]
fn f6_after_splitting_or_joining_uses_the_live_path_and_keeps_exact_caret_and_scroll() {
    let tmp = tempfile::tempdir().unwrap();
    let path = file(tmp.path(), "long.docx", &"paragraph\n\n".repeat(50));
    for split in [true, false] {
        let mut app = canvas(ops::open(&path).unwrap(), &path, None);
        app.active = 4;
        if split {
            app.handle_key(key(KeyCode::Enter));
        } else {
            app.handle_key(key(KeyCode::Backspace));
        }
        app.handle_key(key(KeyCode::Right));
        let (focus, caret) = (app.focus(), app.caret());
        assert!(app.dirty() && caret > 0);
        app.vt.scroll_y_px = 51;
        let (text, view) = visit(app);
        assert_eq!(
            text.cursor_path(),
            Some(if split { "/body/p[6]" } else { "/body/p[4]" })
        );
        let back = return_to_canvas(text, view, &path);
        assert!(back.dirty());
        assert_eq!(
            (back.focus(), back.caret(), back.vt.scroll_y_px),
            (focus, caret, 51)
        );
    }
}

#[test]
fn unchanged_image_focus_and_refused_text_visits_preserve_canvas_state() {
    let tmp = tempfile::tempdir().unwrap();
    let path = file(tmp.path(), "illustrated.docx", &"paragraph\n\n".repeat(30));
    let png = tmp.path().join("image.png");
    image::RgbImage::new(16, 16).save(&png).unwrap();
    ops::insert_image(
        &path,
        &png,
        None,
        ops::InsertImageParams {
            after: Some("/body/p[4]".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let mut app = canvas(ops::open(&path).unwrap(), &path, None);
    app.active = 4;
    app.image = Some(0);
    app.vt.scroll_y_px = 47;
    let image = Focus::Image {
        block: 4,
        image_idx: 0,
    };
    let (text, view) = visit(app);
    assert_eq!(text.cursor_path(), Some("/body/p[5]"));
    let app = return_to_canvas(text, view, &path);
    assert_eq!((app.focus(), app.vt.scroll_y_px), (image, 47));
    let (mut text, mut view) = visit(app);
    let saved = view.clone();
    text.set_read_only("materialization refused");
    text.handle_key(key(KeyCode::Up));
    assert_ne!(text.cursor_path(), Some("/body/p[5]"));
    text.handle_key(ctrl('o'));
    frame(&mut text, 100);
    text.handle_mouse(click(2, 0));
    assert!(text.drawer.is_none());
    assert!(frame(&mut text, 100).contains("F6 returns to canvas"));
    text.handle_key(key(KeyCode::F(6)));
    assert!(text.switch_to_canvas);
    apply_text_return_to_view_state(&mut view, &text);
    assert_eq!(view, saved);
}

#[test]
fn opening_b_or_b_then_a_invalidates_canvas_position_and_carries_the_open_file_stamp() {
    let tmp = tempfile::tempdir().unwrap();
    let a = file(tmp.path(), "a.docx", &"a paragraph\n\n".repeat(40));
    let b = file(tmp.path(), "b.docm", "b first\n\nb second");
    for return_to_a in [false, true] {
        let mut app = canvas(ops::open(&a).unwrap(), &a, None);
        app.active = 9;
        app.handle_key(key(KeyCode::Right));
        app.vt.scroll_y_px = 90;
        app.set_zoom_mode(docx_cli::canvas::ZoomMode::Manual(125));
        app.dark_paper = true;
        app.show_invisibles = true;
        app.track_all_changes = true;
        let (mut text, mut view) = visit(app);
        text.handle_key(ctrl('o'));
        text_click_entry(&mut text, "b.docm");
        let selected = if return_to_a {
            text.handle_key(ctrl('o'));
            text_click_entry(&mut text, "a.docx");
            &a
        } else {
            &b
        };
        assert_eq!(text.cursor_path(), Some("/body/p[1]"));
        text.handle_key(key(KeyCode::Down));
        assert_eq!(text.doc().source_bytes(), fs::read(selected).unwrap());
        apply_text_return_to_view_state(&mut view, &text);
        let vs = view.as_ref().unwrap();
        assert_eq!(
            (vs.focus, vs.caret, vs.scroll_x_px, vs.scroll_y_px),
            (Focus::Paragraph(0), 0, 0, 0)
        );
        assert_eq!(vs.cursor_path.as_deref(), Some("/body/p[2]"));
        let md = fs::metadata(selected).unwrap();
        assert_eq!(
            vs.disk_stamp,
            Some(bitefoundry_runtime::watch::FileStamp {
                modified: Some(md.modified().unwrap()),
                len: md.len()
            })
        );
        assert!(
            !vs.external_change
                && vs.dark_paper
                && vs.show_invisibles
                && vs.track_all_changes
                && vs.zoom_mode == docx_cli::canvas::ZoomMode::Manual(125)
        );
        let back = return_to_canvas(text, view, selected);
        assert_eq!(back.focus(), Focus::Paragraph(1));
        assert_eq!(
            back.doc.para(1).unwrap().text(),
            if return_to_a {
                "a paragraph"
            } else {
                "b second"
            }
        );
    }
}
