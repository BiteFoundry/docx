use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use docx_cli::{
    canvas::{
        picker::{FilePicker, FilePickerMode},
        CanvasApp, CanvasLaunch, Panel,
    },
    index::DocIndex,
    ops,
    tui::{App, Drawer},
};
use ratatui::{backend::TestBackend, Terminal};
use rusqlite::Connection;
use tempfile::tempdir;
use unicode_width::UnicodeWidthStr;

fn doc(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    ops::import_md_str(body, &path).unwrap();
    path
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn wait_for_scan(mut poll: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !poll() {
        assert!(Instant::now() < deadline, "scan did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn frame(app: &mut App) -> String {
    let mut term = Terminal::new(TestBackend::new(120, 14)).unwrap();
    let buffer = term.draw(|f| app.draw(f)).unwrap().buffer;
    (0..14)
        .map(|y| {
            let mut row = String::new();
            let mut x = 0;
            while x < 120 {
                let symbol = buffer[(x, y)].symbol();
                row.push_str(symbol);
                x += symbol.width().max(1) as u16;
            }
            row
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn open_count(db: &Path, file: &str) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row(
            "SELECT open_count FROM docs WHERE file_name=?1",
            [file],
            |r| r.get(0),
        )
        .unwrap()
}

#[test]
fn cold_picker_indexes_once_and_searches_body_korean_and_misspelled_names() {
    let tmp = tempdir().unwrap();
    let path = doc(tmp.path(), "Q4 Launch Plan.docx", "quarterly 재무 검토");
    let index = DocIndex::open_in_memory().unwrap();
    let mut p = FilePicker::for_path_with_index(Some(&path), Some(index.clone()));
    assert_eq!(p.mode, FilePickerMode::Browse);
    assert!(p.is_scanning());
    p.trigger_index_dir();
    wait_for_scan(|| {
        p.poll_scan()
            .is_some_and(|s| s == "Indexed 1 docs (0 unchanged)")
    });
    assert!(!p.is_scanning());
    assert!(p.poll_scan().is_none());

    p.selected = 99;
    p.toggle_mode();
    assert_eq!((p.mode, p.selected), (FilePickerMode::Search, 0));
    for query in ["quarterly", "재무", "lanuch"] {
        p.query = query.into();
        p.refresh_search();
        assert_eq!(p.matches()[0].name, "Q4 Launch Plan.docx");
        assert_eq!(p.activate(0), Some(path.canonicalize().unwrap()));
        let preview = p.selected_preview().unwrap();
        assert!(preview.contains(tmp.path().file_name().unwrap().to_str().unwrap()));
        if query != "lanuch" {
            assert!(preview.contains(query));
        }
    }
    p.toggle_mode();
    assert!(p.matches().is_empty());
    let mut warm = FilePicker::for_path_with_index(Some(&path), Some(index));
    assert_eq!(warm.mode, FilePickerMode::Search);
    assert_eq!(warm.matches()[0].name, "Q4 Launch Plan.docx");
    wait_for_scan(|| warm.poll_scan().is_some());
}

#[test]
fn unavailable_index_leaves_browsing_usable() {
    let tmp = tempdir().unwrap();
    let path = doc(tmp.path(), "letter.docx", "body");
    let mut p = FilePicker::for_path(Some(&path));
    p.toggle_mode();
    assert_eq!(p.mode, FilePickerMode::Browse);
    assert!(p
        .selected_preview()
        .unwrap()
        .contains("Local document index is unavailable"));
    p.query = "letter".into();
    assert_eq!(p.activate(0).as_ref(), Some(&path));
    assert!(!p.is_scanning());

    let mut app = App::open(&path, SemanticStyles::new(editorial_dark())).unwrap();
    app.handle_key(ctrl('o'));
    app.handle_key(key(KeyCode::Char('/')));
    app.paste("letter");
    app.handle_key(key(KeyCode::Enter));
    assert!(frame(&mut app).contains("Files 1"));
    app.handle_key(key(KeyCode::Enter));
    assert!(app.drawer.is_none() && frame(&mut app).contains("Opened"));
}

#[test]
fn canvas_search_refresh_open_save_and_reload_share_the_index() {
    let tmp = tempdir().unwrap();
    let a = doc(tmp.path(), "original.docx", "original");
    let db = tmp.path().join("index.db");
    let index = DocIndex::open(&db).unwrap();
    index.upsert_file(&a).unwrap();
    let mut app = CanvasApp::new(
        ops::open(&a).unwrap(),
        CanvasLaunch {
            path: Some(a),
            author: "tester".into(),
            caps: TerminalGraphicsCaps {
                protocol: TerminalImageProtocol::Kitty,
                cell_px: (8, 16),
                cell_px_exact: true,
            },
            pending_edits: vec![],
            hangul_mode: false,
            dirty: false,
            view_state: None,
        },
        (120, 14),
    );
    app.set_index(Some(index.clone()));
    app.handle_key(ctrl('o'));
    assert_eq!(app.panel, Some(Panel::Files));
    wait_for_scan(|| app.poll_file_scan());
    app.handle_key(key(KeyCode::Tab));
    assert!(app
        .status_text()
        .contains(tmp.path().file_name().unwrap().to_str().unwrap()));
    let mut output = Vec::new();
    app.emit_frame(&mut output).unwrap();
    assert!(!output.is_empty());
    assert_eq!(app.chrome_summary().drawer_title, "Open [Tab:Search]");
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Backspace));
    app.handle_key(key(KeyCode::Char('q')));
    app.handle_event(Event::Paste("uarterly\nignored".into()));
    assert!(app.status_text().contains("No matching files"));
    doc(tmp.path(), "minutes.docx", "quarterly \u{202e}재무 review");
    app.handle_key(ctrl('r'));
    assert!(app.file_scan_active());
    wait_for_scan(|| app.poll_file_scan());
    let preview = app.status_text();
    assert!(preview.contains("quarterly") && preview.contains("재무"));
    assert!(!preview.contains('\u{202e}') && !app.dirty());
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(open_count(&db, "minutes.docx"), 1);
    app.paste("newsearchterm ");
    app.handle_key(ctrl('s'));
    assert_eq!(
        index.search("newsearchterm", None, 1).unwrap()[0].file_name,
        "minutes.docx"
    );
    app.handle_key(key(KeyCode::F(10)));
    app.handle_key(ctrl('o'));
    assert!(app.file_scan_active());
    app.paste("newsearchterm");
    assert!(app.status_text().contains("newsearchterm"));
    assert_eq!(open_count(&db, "minutes.docx"), 1);
    wait_for_scan(|| app.poll_file_scan());
}

#[test]
fn text_drawer_search_composes_pastes_rescans_and_preserves_open_count_on_save() {
    let tmp = tempdir().unwrap();
    let a = doc(tmp.path(), "original.docx", "한옥");
    let db = tmp.path().join("index.db");
    let index = DocIndex::open(&db).unwrap();
    let mut app = App::open(&a, SemanticStyles::new(editorial_dark())).unwrap();
    app.set_index(Some(index.clone()));
    app.handle_key(ctrl('o'));
    assert_eq!(app.drawer, Some(Drawer::Files));
    wait_for_scan(|| app.poll_file_scan());
    app.handle_key(key(KeyCode::Tab));
    assert!(frame(&mut app).contains("Search 1"));
    app.handle_key(key(KeyCode::Tab));
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::F(2)));
    for c in "gks".chars() {
        app.handle_key(key(KeyCode::Char(c)));
    }
    let screen = frame(&mut app);
    assert!(
        screen.contains("Search 1") && screen.contains("file search: 한"),
        "{screen}"
    );
    app.handle_key(key(KeyCode::Tab));
    app.paste("\t글X\nignored");
    app.handle_key(key(KeyCode::Backspace));
    let screen = frame(&mut app);
    assert!(
        screen.contains("Search 0") && screen.contains("file search: 한글"),
        "{screen}"
    );
    assert!(!screen.contains("ignored") && !screen.contains('→'));
    app.paste("\u{202e}");
    assert!(!frame(&mut app).contains('\u{202e}'));
    app.handle_key(key(KeyCode::Backspace));
    app.handle_key(key(KeyCode::Enter));
    doc(tmp.path(), "minutes.docx", "한글 \u{202e}검토");
    app.handle_key(key(KeyCode::Char('r')));
    assert!(app.file_scan_active());
    wait_for_scan(|| app.poll_file_scan());
    app.handle_key(key(KeyCode::Backspace));
    let screen = frame(&mut app);
    assert!(screen.contains("Search 1") && screen.contains("minutes.docx"));
    assert!(screen.contains("검토") && !screen.contains('\u{202e}'));
    app.handle_key(key(KeyCode::Char('/')));
    assert!(frame(&mut app).contains("file search: 한글"));
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.drawer, Some(Drawer::Files));
    app.handle_key(key(KeyCode::Esc));
    assert!(app.drawer.is_none() && !app.quit);
    app.handle_key(ctrl('o'));
    wait_for_scan(|| app.poll_file_scan());
    app.handle_key(key(KeyCode::Char('/')));
    app.paste("검토");
    assert!(frame(&mut app).contains("Search 1"));
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(open_count(&db, "minutes.docx"), 1);
    app.handle_key(key(KeyCode::Char('i')));
    app.paste("searchaftersave");
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(ctrl('s'));
    assert_eq!(
        index.search("searchaftersave", None, 1).unwrap()[0].file_name,
        "minutes.docx"
    );
    assert_eq!(open_count(&db, "minutes.docx"), 1);
}
