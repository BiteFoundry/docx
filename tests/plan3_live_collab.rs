//! A file that changes on disk while a Studio has it open, and the loopback bridge that shows an
//! agent the selection and lets it move the cursor. The event loops are driven by
//! `LiveStudio::tick`, which they call whenever no terminal input is waiting.

use std::{
    cell::RefCell,
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard},
    thread,
    time::{Duration, Instant},
};

use axum::{body::Body, http::Request};
use bitefoundry_docx::{tui::RevisionViewMode, BodyBlock, DocEdit, DocxDocument};
use bitefoundry_mcp::handle_json_line;
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use bitefoundry_serve::studio_bridge::{fetch_selection, post_goto, StudioClientError};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use bitefoundry_tui_chrome::terminal::PasteBurstDetector;
use clap::Parser;
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use docx_cli::{
    canvas::{
        chrome_contract::RibbonCommand as Cmd, dialog::FormDialog, layout::diff_to_edits,
        pixel_compositor::RegionId, CanvasApp, CanvasExit, CanvasLaunch, Panel, Prompt, ViewMode,
        ZoomMode,
    },
    cli::{Cli, Command},
    mcp::{self, DocxMcp},
    ops::{self, PathScope},
    serve,
    studio_collab::{DiskTracker, LiveStudio, Studio},
    tui::{apply_text_return_to_view_state, App, Drawer},
};
use http_body_util::BodyExt;
use ratatui::{backend::TestBackend, Terminal};
use serde_json::{json, Value};
use tower::ServiceExt;

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const BODY: &str = "one\n\ntwo\n\n| a | b |\n|---|---|\n| c | d |\n\nlast";

static TURNS: RwLock<()> = RwLock::new(());
thread_local! {
    /// What the test on this thread holds of [`TURNS`] until it ends.
    static TURN: RefCell<Option<Turn>> = const { RefCell::new(None) };
}
enum Turn {
    Shared(#[allow(dead_code)] RwLockReadGuard<'static, ()>),
    Alone(#[allow(dead_code)] RwLockWriteGuard<'static, ()>),
}

/// Keeps the tests that open a file from running beside one that measures time.
fn alone() {
    let turn = Turn::Alone(TURNS.write().unwrap_or_else(PoisonError::into_inner));
    TURN.set(Some(turn));
}

fn beside_others() {
    if TURN.with_borrow(Option::is_none) {
        let turn = Turn::Shared(TURNS.read().unwrap_or_else(PoisonError::into_inner));
        TURN.set(Some(turn));
    }
}

/// The private folder the Studios of this test run register in.
fn registry() -> PathBuf {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", dir.path());
        dir
    });
    dir.path().join("bitefoundry")
}

fn live() -> LiveStudio {
    registry();
    let mut live = LiveStudio::new(true);
    live.enter();
    live
}

fn bytes(markdown: &str) -> Vec<u8> {
    beside_others();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("made.docx");
    ops::create_from_markdown(markdown, None, &path).unwrap();
    fs::read(path).unwrap()
}

fn file(dir: &tempfile::TempDir, name: &str, markdown: &str) -> PathBuf {
    let path = dir.path().join(name);
    fs::write(&path, bytes(markdown)).unwrap();
    path
}

/// Saves as other programs do: a new file renamed over the old one.
fn replace(path: &Path, markdown: &str) {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes(markdown)).unwrap();
    fs::rename(tmp, path).unwrap();
}

fn launch(path: &Path) -> CanvasLaunch {
    CanvasLaunch {
        path: Some(path.to_path_buf()),
        author: "tester".into(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Sixel,
            cell_px: (10, 20),
            cell_px_exact: true,
        },
        pending_edits: Vec::new(),
        hangul_mode: false,
        dirty: false,
        view_state: None,
    }
}

fn canvas(path: &Path) -> CanvasApp {
    beside_others();
    CanvasApp::new(DocxDocument::open(path).unwrap(), launch(path), (120, 40))
}

fn text_app(path: &Path) -> App {
    App::open(path, SemanticStyles::new(editorial_dark())).unwrap()
}

fn screen(app: &mut App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(200, 20)).unwrap();
    let frame = terminal.draw(|f| app.draw(f)).unwrap();
    frame.buffer.content.iter().map(|c| c.symbol()).collect()
}

/// The text of the document on screen.
trait Shown: Studio {
    fn shown(&self) -> String;
    fn key(&mut self, code: KeyCode, modifiers: KeyModifiers);
    fn active(&self) -> bool;
}

fn body(doc: &DocxDocument) -> String {
    let texts = doc.blocks().iter().filter_map(|b| match b {
        BodyBlock::Paragraph(p) => Some(p.text.clone()),
        _ => None,
    });
    texts.collect::<Vec<_>>().join("|")
}

impl Shown for CanvasApp {
    fn shown(&self) -> String {
        let paras = (0..self.doc.blocks.len()).filter_map(|i| self.doc.para(i));
        paras.map(|p| p.text()).collect::<Vec<_>>().join("|")
    }
    fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        self.handle_key(KeyEvent::new(code, modifiers));
    }
    fn active(&self) -> bool {
        self.has_active_interaction()
    }
}

impl Shown for App {
    fn shown(&self) -> String {
        body(self.doc())
    }
    fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) {
        self.handle_key(KeyEvent::new(code, modifiers));
    }
    fn active(&self) -> bool {
        self.has_active_interaction()
    }
}

fn typed(app: &mut impl Shown, text: &str) {
    for ch in text.chars() {
        app.key(KeyCode::Char(ch), NONE);
    }
}

/// Ticks as an idle event loop does until `done`, and says how long that took.
fn until<A: Shown>(live: &mut LiveStudio, app: &mut A, done: impl Fn(&A) -> bool) -> Duration {
    let started = Instant::now();
    while !done(app) {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{}",
            app.shown()
        );
        thread::sleep(Duration::from_millis(10));
        live.tick(app);
    }
    started.elapsed()
}

/// Ticks until the watcher has reported everything so far.
fn settle(live: &mut LiveStudio, app: &mut impl Shown) {
    for _ in 0..40 {
        thread::sleep(Duration::from_millis(10));
        live.tick(app);
    }
}

/// `POST /api/goto` while the event loop runs.
fn goto(live: &mut LiveStudio, app: &mut impl Shown, target: Value) -> Result<String, String> {
    let path = app.file().unwrap().to_path_buf();
    let call = thread::spawn(move || post_goto("docx", &path, &json!({ "target": target })));
    while !call.is_finished() {
        thread::sleep(Duration::from_millis(5));
        live.tick(app);
    }
    match call.join().unwrap() {
        Ok(at) => Ok(at["target"].as_str().unwrap().to_owned()),
        Err(StudioClientError::Rejected { code, .. }) => Err(code),
        Err(other) => panic!("{other}"),
    }
}

fn selection(path: &Path) -> Value {
    json!(fetch_selection("docx", path).unwrap())
}

fn no_studio(path: &Path) -> bool {
    matches!(
        fetch_selection("docx", path),
        Err(StudioClientError::NoActiveStudio { .. })
    )
}

/// The registration that the Studio with `path` open left in the private folder.
fn registration(path: &Path) -> Option<Value> {
    let path = fs::canonicalize(path).unwrap();
    let files = fs::read_dir(registry()).unwrap().flatten();
    let mut found = files.filter_map(|f| serde_json::from_slice(&fs::read(f.path()).ok()?).ok());
    found.find(|r: &Value| r["file_path"] == *path.to_string_lossy())
}

fn mouse(kind: MouseEventKind, (column, row): (u16, u16)) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: NONE,
    }
}
const DOWN: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
const UP: MouseEventKind = MouseEventKind::Up(MouseButton::Left);

/// The terminal cell `dx` pixels right of the start of the paragraph at `path`.
fn cell_at(app: &mut CanvasApp, path: &str, dx: i32) -> (u16, u16) {
    app.paint();
    let at = app
        .doc
        .find_para(|p| p.orig_path.as_deref() == Some(path))
        .unwrap();
    let (layout, view) = app.page_view().unwrap();
    let caret = layout.caret_in_pages(at, 0, &app.doc.blocks).unwrap();
    let sheet = &layout.pages[caret.page_index];
    let x = (layout.max_page_w_px - sheet.width_px) / 2 + caret.sheet_x_px + dx;
    let (px, py) = view.to_canvas(x, caret.doc_y_px + caret.height_px / 2);
    app.vt.canvas_to_cell(px, py).unwrap()
}

// ---------------------------------------------------------------- reload

#[test]
fn an_idle_canvas_reloads_and_keeps_its_view_and_read_mode() {
    let dir = tempfile::tempdir().unwrap();
    let long: Vec<String> = (0..150).map(|i| format!("paragraph {i}")).collect();
    let long = long.join("\n\n");
    for (i, (view, zoom)) in [
        (ViewMode::Paginated, ZoomMode::Manual(150)),
        (ViewMode::Paginated, ZoomMode::FitWidth),
        (ViewMode::Paginated, ZoomMode::FitPage),
        (ViewMode::Continuous, ZoomMode::Manual(75)),
    ]
    .into_iter()
    .enumerate()
    {
        let path = file(&dir, &format!("{i}.docx"), &long);
        let (mut app, mut live) = (canvas(&path), live());
        if view == ViewMode::Continuous {
            app.dispatch_command(Cmd::ViewContinuous);
        }
        app.set_zoom_mode(zoom);
        for _ in 0..12 {
            let at = (app.layout.doc.x + 30, app.layout.doc.y + 10);
            app.handle_mouse(mouse(MouseEventKind::ScrollDown, at));
        }
        app.dispatch_command(Cmd::ReadMode);
        live.tick(&mut app);
        let before = (
            app.view_mode,
            app.zoom_mode,
            app.vt.scroll_y_px,
            app.focus(),
        );
        assert!(before.2 > 0);

        replace(&path, &format!("{long}\n\nfrom the agent"));
        let took = until(&mut live, &mut app, |a| {
            a.shown().ends_with("from the agent")
        });
        println!("{view:?} {zoom:?}: {took:?}");
        let after = (
            app.view_mode,
            app.zoom_mode,
            app.vt.scroll_y_px,
            app.focus(),
        );
        assert_eq!(after, before, "{zoom:?}");
        assert!(!app.external_change && !app.dirty());

        // Read Mode still refuses to type until it is left.
        typed(&mut app, "x");
        assert_eq!(app.status, "Exit Read Mode to edit");
        app.dispatch_command(Cmd::ReadMode);
        typed(&mut app, "x");
        assert!(app.dirty());
    }
}

#[test]
fn an_idle_text_editor_reloads_and_keeps_its_scroll_and_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let long: Vec<String> = (0..80).map(|i| format!("paragraph {i}")).collect();
    let long = long.join("\n\n");
    let path = file(&dir, "a.docx", &long);
    let (mut app, mut live) = (text_app(&path), live());
    typed(&mut app, "jjo");
    screen(&mut app);
    app.state.scroll = 30;
    screen(&mut app);
    live.tick(&mut app);

    replace(&path, &format!("{long}\n\nfrom the agent"));
    until(&mut live, &mut app, |a| {
        a.shown().ends_with("from the agent")
    });
    screen(&mut app);
    assert_eq!(app.state.scroll, 30);
    assert_eq!(app.cursor_path(), Some("/body/p[3]"));
    assert_eq!(app.drawer, Some(Drawer::Outline), "an open drawer is idle");
}

#[test]
fn a_file_that_does_not_open_leaves_the_document_until_it_does() {
    fn check<A: Shown>(mut app: A, path: &Path, status: impl Fn(&mut A) -> String) {
        let mut live = live();
        live.tick(&mut app);
        let before = app.shown();
        fs::write(path, b"half a file").unwrap();
        until(&mut live, &mut app, |a| a.changed_on_disk());
        assert_eq!(app.shown(), before);
        assert!(status(&mut app).contains("Reload failed"));
        assert_eq!(
            goto(&mut live, &mut app, json!("/body/p[1]")),
            Err("reload_failed".into())
        );
        replace(path, "whole");
        until(&mut live, &mut app, |a| a.shown() == "whole");
        assert!(!app.changed_on_disk());
    }
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "canvas.docx", BODY);
    check(canvas(&path), &path, |a| a.status_text());
    let path = file(&dir, "text.docx", BODY);
    check(text_app(&path), &path, screen);
}

#[test]
fn the_canvas_conflict_keeps_or_reloads_and_never_takes_a_typed_letter() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", "mine");
    let (mut app, mut live) = (canvas(&path), live());
    live.tick(&mut app);
    typed(&mut app, "x");

    replace(&path, "agent 1");
    let agent = fs::read(&path).unwrap();
    until(&mut live, &mut app, |a| a.external_change);
    typed(&mut app, "rkRK");
    settle(&mut live, &mut app);
    assert_eq!(app.shown(), "xrkRKmine");
    let notice = app.status_text();
    assert!(
        notice.contains("[R] Reload") && notice.contains("[K] Keep"),
        "{notice}"
    );

    // Keep: no notice for this version, but a save still asks.
    app.key(KeyCode::F(10), NONE);
    assert!(app.status_text().contains("[K] Keep my edits"));
    app.key(KeyCode::Char('k'), NONE);
    assert_eq!((app.prompt.clone(), app.external_change), (None, false));
    settle(&mut live, &mut app);
    assert!(!app.external_change);
    app.key(KeyCode::Char('s'), CTRL);
    assert_eq!(app.prompt, Some(Prompt::OverwriteExternal));
    app.key(KeyCode::Esc, NONE);
    assert_eq!(fs::read(&path).unwrap(), agent, "not overwritten");
    assert_eq!(app.shown(), "xrkRKmine");

    // A newer version is reported again, and one that does not open drops nothing.
    fs::write(&path, b"broken").unwrap();
    until(&mut live, &mut app, |a| a.external_change);
    app.key(KeyCode::F(10), NONE);
    app.key(KeyCode::Char('r'), NONE);
    assert!(app.status.starts_with("Reload failed"), "{}", app.status);
    assert!(app.dirty() && app.shown() == "xrkRKmine");
    app.key(KeyCode::Char('z'), CTRL);
    assert_ne!(app.shown(), "xrkRKmine", "undo is still there");
    app.key(KeyCode::Char('y'), CTRL);

    replace(&path, "agent 2");
    settle(&mut live, &mut app);
    app.key(KeyCode::F(10), NONE);
    app.key(KeyCode::Char('R'), NONE);
    assert_eq!(app.shown(), "agent 2");
    assert!(!app.dirty() && !app.external_change);
}

#[test]
fn the_text_editor_conflict_keeps_or_reloads_and_leaves_small_letters_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", "one\n\ntwo\n\nthree");
    let (mut app, mut live) = (text_app(&path), live());
    live.tick(&mut app);
    typed(&mut app, "jd");
    assert_eq!(app.shown(), "one|three");

    replace(&path, "agent 1");
    until(&mut live, &mut app, |a| a.changed_on_disk());
    typed(&mut app, "k");
    assert_eq!(app.cursor_path(), Some("/body/p[1]"));
    assert!(screen(&mut app).contains("[R] Reload · [K] Keep my edits"));
    // In a prompt the capitals are text.
    typed(&mut app, "eRK");
    assert_eq!(app.prompt_text().unwrap(), "oneRK");
    app.key(KeyCode::Esc, NONE);

    typed(&mut app, "K");
    assert!(!app.changed_on_disk());
    settle(&mut live, &mut app);
    assert!(!app.changed_on_disk() && app.shown() == "one|three");
    app.key(KeyCode::Char('s'), CTRL);
    assert!(screen(&mut app).contains("o overwrite"));
    app.key(KeyCode::Esc, NONE);

    fs::write(&path, b"broken").unwrap();
    until(&mut live, &mut app, |a| a.changed_on_disk());
    typed(&mut app, "Rr");
    assert!(screen(&mut app).contains("Reload failed"));
    assert!(app.is_dirty() && app.shown() == "one|three");

    replace(&path, "agent 2");
    settle(&mut live, &mut app);
    typed(&mut app, "R");
    assert_eq!(app.shown(), "one|three", "unsaved edits are asked about");
    typed(&mut app, "y");
    assert_eq!(app.shown(), "agent 2");
}

// ---------------------------------------------------------------- interactions

/// While `start` is under way a change on disk and a goto wait; after `stop` both go on at once.
fn holds<A: Shown>(mut app: A, what: &str, start: impl Fn(&mut A), stop: impl Fn(&mut A)) {
    let path = app.file().unwrap().to_path_buf();
    let mut live = live();
    live.tick(&mut app);
    let before = app.shown();
    start(&mut app);
    assert!(app.active(), "{what}");
    replace(&path, &format!("{BODY}\n\nagent"));
    until(&mut live, &mut app, |a| a.changed_on_disk());
    let busy = goto(&mut live, &mut app, json!("/body/p[2]"));
    assert_eq!(busy, Err("active_interaction".into()), "{what}");
    assert!(app.active() && app.shown() == before, "{what}");

    stop(&mut app);
    assert!(!app.active(), "{what}");
    live.tick(&mut app);
    assert!(app.shown().ends_with("agent"), "{what}: {}", app.shown());
    let at = goto(&mut live, &mut app, json!("/body/p[2]"));
    assert_eq!(at, Ok("/body/p[2]".into()), "{what}");
}

fn esc(app: &mut impl Shown) {
    app.key(KeyCode::Esc, NONE);
}

#[test]
fn canvas_interactions_hold_the_document_and_let_go_when_they_end() {
    let dir = tempfile::tempdir().unwrap();
    let open = |name: &str| canvas(&file(&dir, &format!("{name}.docx"), BODY));
    let press = |code, modifiers| move |a: &mut CanvasApp| a.key(code, modifiers);
    holds(open("find"), "find", press(KeyCode::Char('f'), CTRL), esc);
    holds(open("palette"), "palette", press(KeyCode::F(9), NONE), esc);
    holds(open("fonts"), "fonts", press(KeyCode::F(5), NONE), esc);
    holds(open("keytips"), "keytips", press(KeyCode::F(12), NONE), esc);
    let painter = press(KeyCode::Char('f'), ALT);
    holds(open("painter"), "format painter", painter, painter);
    let bookmarks = |a: &mut CanvasApp| {
        a.dispatch_command(Cmd::Bookmarks);
        assert_eq!(a.panel, Some(Panel::Bookmarks));
    };
    holds(open("bookmarks"), "bookmarks", bookmarks, esc);
    let click_body = |a: &mut CanvasApp| {
        let at = cell_at(a, "/body/p[1]", 4);
        a.handle_mouse(mouse(DOWN, at));
        a.handle_mouse(mouse(UP, at));
    };
    holds(open("clicked"), "bookmarks, click", bookmarks, click_body);

    // A press in the left margin of a table cell is over with the release.
    for dx in [-7, -4, -1] {
        let press = |a: &mut CanvasApp| {
            let at = cell_at(a, "/body/tbl[1]/tr[1]/tc[1]/p[1]", dx);
            a.handle_mouse(mouse(DOWN, at));
        };
        let release = |a: &mut CanvasApp| {
            let at = cell_at(a, "/body/tbl[1]/tr[1]/tc[1]/p[1]", dx);
            a.handle_mouse(mouse(UP, at));
        };
        holds(open(&format!("margin{dx}")), "margin", press, release);
    }
    // So is a drag when the terminal loses the focus.
    let press = |a: &mut CanvasApp| {
        let at = cell_at(a, "/body/p[1]", 4);
        a.handle_mouse(mouse(DOWN, at));
    };
    let lost = |a: &mut CanvasApp| a.handle_event(Event::FocusLost);
    holds(open("lost"), "focus lost", press, lost);
}

#[test]
fn a_focused_content_control_holds_the_document() {
    let dir = tempfile::tempdir().unwrap();
    let task = |name: &str| {
        let path = file(&dir, name, BODY);
        let checkbox = json!({ "in_paragraph": "/body/p[1]", "kind": "checkbox", "tag": "agree" });
        ops::sdt_insert(&path, None, serde_json::from_value(checkbox).unwrap()).unwrap();
        canvas(&path)
    };
    let focus = |a: &mut CanvasApp| {
        a.key(KeyCode::Char('4'), ALT);
        assert_eq!(a.control_focus(), Some(0));
    };
    holds(task("esc.docx"), "control", focus, esc);
    let click = |a: &mut CanvasApp| {
        let at = cell_at(a, "/body/p[2]", 4);
        a.handle_mouse(mouse(DOWN, at));
        a.handle_mouse(mouse(UP, at));
    };
    holds(task("click.docx"), "control, click", focus, click);
}

#[test]
fn an_idle_canvas_panel_does_not_hold_the_document() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (canvas(&path), live());
    app.key(KeyCode::Char('o'), ALT);
    assert_eq!(app.panel, Some(Panel::Outline));
    app.key(KeyCode::Char('a'), CTRL);
    app.key(KeyCode::Char('c'), CTRL);
    live.tick(&mut app);
    replace(&path, "agent");
    until(&mut live, &mut app, |a| a.shown() == "agent");
    assert_eq!(app.panel, Some(Panel::Outline));
}

#[test]
fn text_editor_interactions_hold_the_document_and_let_go_when_they_end() {
    let dir = tempfile::tempdir().unwrap();
    let open = |name: &str| {
        let mut app = text_app(&file(&dir, &format!("{name}.docx"), BODY));
        screen(&mut app);
        app
    };
    let press = |ch| move |a: &mut App| a.key(KeyCode::Char(ch), NONE);
    holds(open("help"), "help", press('?'), esc);
    holds(open("search"), "search", press('/'), esc);
    holds(open("prompt"), "prompt", press('e'), esc);
    holds(open("menu"), "menu", |a| a.key(KeyCode::F(9), NONE), esc);
    holds(
        open("theme"),
        "theme",
        |a| a.dispatch_command(Cmd::Theme),
        esc,
    );
    holds(
        open("form"),
        "form",
        |a| {
            a.dispatch_command(Cmd::Protection);
            assert!(matches!(a.form_dialog, Some(FormDialog { .. })));
        },
        esc,
    );
    // The file list keeps its own r and k.
    let files = |a: &mut App| {
        a.key(KeyCode::Char('o'), CTRL);
        typed(a, "kj");
        assert_eq!(a.drawer, Some(Drawer::Files));
    };
    holds(open("files"), "files", files, esc);

    // The edge of the outline is let go when the terminal loses the focus mid-drag.
    let drag = |a: &mut App| {
        typed(a, "o");
        screen(a);
        let edge = (0..100).find(|&x| {
            a.handle_mouse(mouse(DOWN, (x, 5)));
            a.has_active_interaction()
        });
        edge.expect("the drawer has an edge to drag");
    };
    let lost = |a: &mut App| {
        let mut burst = PasteBurstDetector::new();
        a.dispatch_unframed(&mut burst, Some(Event::FocusLost));
        a.dispatch_unframed(&mut burst, Some(Event::FocusGained));
    };
    holds(open("divider"), "divider", drag, lost);
}

#[test]
fn a_header_being_edited_shows_no_selection_and_takes_no_goto() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (canvas(&path), live());
    app.key(KeyCode::Char('e'), ALT);
    assert!(app.editing_story.is_some());
    live.tick(&mut app);
    assert_eq!(
        selection(&path)["selection"],
        json!({ "kind": "none", "reason": "editing_story" })
    );
    assert_eq!(
        goto(&mut live, &mut app, json!("/body/p[2]")),
        Err("editing_story".into())
    );
    replace(&path, "agent");
    until(&mut live, &mut app, |a| a.external_change);
    assert_ne!(app.shown(), "agent");
    esc(&mut app);
    live.tick(&mut app);
    assert_eq!(app.shown(), "agent");
    assert_eq!(selection(&path)["selection"]["kind"], "docx_range");
}

// ---------------------------------------------------------------- bridge

#[test]
fn an_agent_reads_the_selection_and_moves_the_canvas_caret() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", &format!("가나다 text\n\n{BODY}"));
    let (mut app, mut live) = (canvas(&path), live());
    live.tick(&mut app);
    let caret = selection(&path);
    assert_eq!(
        (&caret["app"], &caret["dirty"]),
        (&json!("docx"), &json!(false))
    );
    assert_eq!(
        caret["selection"],
        json!({
            "kind": "docx_range",
            "ranges": [{ "target": "/body/p[1]", "start_char": 0, "end_char": 0 }],
            "text_preview": ""
        })
    );

    // Characters, not bytes, over two paragraphs.
    let select = |app: &mut CanvasApp, live: &mut LiveStudio, code| {
        let event = Event::Key(KeyEvent::new(code, KeyModifiers::SHIFT));
        live.observe(&event);
        app.handle_event(event);
        live.tick(app);
    };
    select(&mut app, &mut live, KeyCode::Right);
    select(&mut app, &mut live, KeyCode::Right);
    let two = &selection(&path)["selection"];
    assert_eq!(two["ranges"][0]["end_char"], 2);
    assert_eq!(two["text_preview"], "가나");
    select(&mut app, &mut live, KeyCode::End);
    select(&mut app, &mut live, KeyCode::Right);
    select(&mut app, &mut live, KeyCode::Right);
    assert_eq!(
        selection(&path)["selection"],
        json!({
            "kind": "docx_range",
            "ranges": [
                { "target": "/body/p[1]", "start_char": 0, "end_char": 8 },
                { "target": "/body/p[2]", "start_char": 0, "end_char": 1 }
            ],
            "text_preview": "가나다 text\no"
        })
    );

    // The path is one of the file as it is now, before the watcher has said anything.
    let cell = "/body/tbl[1]/tr[2]/tc[2]/p[1]";
    replace(&path, &format!("agent\n\n{BODY}"));
    assert_eq!(goto(&mut live, &mut app, json!(cell)), Ok(cell.into()));
    assert!(app.shown().starts_with("agent"));
    assert_eq!(app.doc.para_at(app.focus()).unwrap().text(), "d");
    assert!(app.caret_cell().is_some(), "the caret is in view");
    assert_eq!(selection(&path)["selection"]["ranges"][0]["target"], cell);
    let first = goto(&mut live, &mut app, json!("/body/tbl[1]"));
    assert_eq!(first, Ok("/body/tbl[1]/tr[1]/tc[1]/p[1]".into()));

    let at = app.focus();
    for (target, reason) in [
        (json!("/body/p[99]"), "not_found"),
        (json!("nowhere"), "invalid_target"),
        (json!(3), "invalid_target"),
    ] {
        assert_eq!(goto(&mut live, &mut app, target), Err(reason.into()));
    }
    typed(&mut app, "x");
    let dirty = goto(&mut live, &mut app, json!("/body/p[1]"));
    assert_eq!(dirty, Err("dirty".into()));
    assert_eq!(app.focus(), at);
}

#[test]
fn an_agent_reads_and_moves_the_cursor_of_the_text_editor() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (text_app(&path), live());
    live.tick(&mut app);
    let first = json!({ "target": "/body/p[1]", "start_char": 0, "end_char": 3 });
    let shown = &selection(&path)["selection"];
    assert_eq!(
        (&shown["ranges"][0], &shown["text_preview"]),
        (&first, &json!("one"))
    );

    let cell = "/body/tbl[1]/tr[2]/tc[2]/p[1]";
    replace(&path, &format!("agent\n\n{BODY}"));
    assert_eq!(goto(&mut live, &mut app, json!(cell)), Ok(cell.into()));
    assert_eq!(app.cursor_path(), Some(cell));
    assert!(app.shown().starts_with("agent"));
    assert_eq!(selection(&path)["selection"]["text_preview"], "d");
    let missing = goto(&mut live, &mut app, json!("/body/tbl[7]"));
    assert_eq!(missing, Err("not_found".into()));
    assert_eq!(app.cursor_path(), Some(cell));
    typed(&mut app, "d");
    let dirty = goto(&mut live, &mut app, json!("/body/p[1]"));
    assert_eq!(dirty, Err("dirty".into()));
}

#[test]
fn a_request_that_expired_moves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (canvas(&path), live());
    live.tick(&mut app);
    let asked = path.clone();
    let call = thread::spawn(move || post_goto("docx", &asked, &json!({ "target": "/body/p[2]" })));
    thread::sleep(Duration::from_millis(300));
    // The document changes hands before the request is looked at.
    app.path = Some(file(&dir, "b.docx", BODY));
    live.tick(&mut app);
    assert!(call.join().unwrap().is_err());
    assert_eq!(app.focus(), docx_cli::canvas::Focus::Paragraph(0));
}

#[test]
fn the_token_goes_with_the_document() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (canvas(&path), live());
    live.tick(&mut app);
    let first = registration(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for entry in fs::read_dir(registry()).unwrap().flatten() {
            if let Ok(meta) = entry.metadata() {
                assert_eq!(meta.permissions().mode() & 0o777, 0o600);
            }
        }
    }

    // A save in place and a new document that is refused leave the registration alone.
    typed(&mut app, "x");
    app.dispatch_command(Cmd::NewDocument);
    assert!(app.dirty() && app.status.starts_with("Save the current draft"));
    live.tick(&mut app);
    assert_eq!(registration(&path).unwrap(), first);
    app.key(KeyCode::Char('s'), CTRL);
    settle(&mut live, &mut app);
    assert_eq!(registration(&path).unwrap(), first);
    assert!(!app.external_change, "its own save is not a change");

    // Save As moves it, with another token.
    let other = dir.path().join("b.docx");
    app.save(other.clone());
    live.tick(&mut app);
    assert!(registration(&path).is_none() && no_studio(&path));
    let second = registration(&other).unwrap();
    assert_ne!(second["token"], first["token"]);
    replace(&other, "agent");
    until(&mut live, &mut app, |a| a.shown() == "agent");

    // F6 there and back keeps it.
    app.key(KeyCode::F(6), NONE);
    let CanvasExit::SwitchToText {
        doc,
        path: at,
        view_state,
        dirty,
        ..
    } = app.into_exit()
    else {
        panic!("F6 switches to the text editor")
    };
    let styles = SemanticStyles::new(editorial_dark());
    let mut text = App::from_doc("b.docx".into(), doc, styles, true, dirty);
    text.apply_view_state(at, Some(&view_state));
    live.enter();
    live.tick(&mut text);
    assert_eq!(registration(&other).unwrap(), second);
    assert_eq!(selection(&other)["selection"]["text_preview"], "agent");
    // What the text editor dismissed stays dismissed in the canvas.
    typed(&mut text, "d");
    replace(&other, "agent 2");
    until(&mut live, &mut text, |a| a.changed_on_disk());
    typed(&mut text, "K");
    let mut view = Some(view_state);
    apply_text_return_to_view_state(&mut view, &text);
    let doc = DocxDocument::from_bytes(text.doc().source_bytes().to_vec(), Default::default());
    let back = CanvasLaunch {
        dirty: true,
        view_state: view,
        ..launch(&other)
    };
    let mut app = CanvasApp::new(doc.unwrap(), back, (120, 40));
    live.enter();
    settle(&mut live, &mut app);
    assert!(!app.external_change);
    assert_eq!(registration(&other).unwrap(), second);
    app.key(KeyCode::Char('s'), CTRL);
    assert_eq!(app.prompt, Some(Prompt::OverwriteExternal));
    app.key(KeyCode::Char('o'), NONE);
    assert!(!app.dirty(), "{}", app.status);

    // A new document has no file, so nothing to find; its first save registers it.
    app.dispatch_command(Cmd::NewDocument);
    assert_eq!(app.path, None);
    live.tick(&mut app);
    assert!(registration(&other).is_none() && no_studio(&other));
    let third = dir.path().join("c.docx");
    app.save(third.clone());
    live.tick(&mut app);
    assert_ne!(registration(&third).unwrap()["token"], second["token"]);
    let third_token = registration(&third).unwrap()["token"].clone();

    // Opening another file moves it as well, and that file is the one followed from then on.
    typed(&mut app, "x");
    app.prompt = Some(Prompt::OpenConfirm(path.clone()));
    app.key(KeyCode::Char('y'), NONE);
    live.tick(&mut app);
    assert!(no_studio(&third));
    let reopened = registration(&path).unwrap()["token"].clone();
    assert!(reopened != third_token && reopened != first["token"]);
    replace(&path, "agent 3");
    until(&mut live, &mut app, |a| a.shown() == "agent 3");
    drop(live);
    assert!(no_studio(&path));
}

#[test]
fn no_bridge_keeps_the_reload() {
    for args in [
        &["docx", "--no-bridge", "a.docx"][..],
        &["docx", "a.docx", "--no-bridge"],
    ] {
        assert!(Cli::try_parse_from(args).unwrap().no_bridge);
    }
    let open = Cli::try_parse_from(["docx", "open", "a.docx", "--no-bridge"]).unwrap();
    assert!(matches!(
        open.command,
        Some(Command::Open {
            no_bridge: true,
            ..
        })
    ));

    registry();
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (canvas(&path), LiveStudio::new(false));
    live.tick(&mut app);
    assert!(no_studio(&path));
    replace(&path, "agent");
    until(&mut live, &mut app, |a| a.shown() == "agent");
}

// ---------------------------------------------------------------- review regressions

fn drag_to(at: (u16, u16)) -> MouseEvent {
    mouse(MouseEventKind::Drag(MouseButton::Left), at)
}

/// The path of the paragraph of `doc` that reads `text`, in a table or not.
fn path_of(doc: &DocxDocument, text: &str) -> String {
    fn find(blocks: &[BodyBlock], text: &str) -> Option<String> {
        blocks.iter().find_map(|block| match block {
            BodyBlock::Paragraph(p) => (p.text == text).then(|| p.path.clone()),
            BodyBlock::Table(t) => {
                let mut cells = t.rows.iter().flat_map(|row| &row.cells);
                cells.find_map(|cell| find(&cell.blocks, text))
            }
        })
    }
    find(doc.blocks(), text).unwrap()
}

/// What an agent sees of the first range: its path, its ends and its text.
fn range(path: &Path) -> (Value, u64, u64, Value) {
    let selection = selection(path)["selection"].clone();
    let first = &selection["ranges"][0];
    (
        first["target"].clone(),
        first["start_char"].as_u64().unwrap(),
        first["end_char"].as_u64().unwrap(),
        selection["text_preview"].clone(),
    )
}

fn shift_right(app: &mut CanvasApp, times: usize) {
    for _ in 0..times {
        app.key(KeyCode::Right, KeyModifiers::SHIFT);
    }
}

fn review_fixture(dir: &tempfile::TempDir) -> PathBuf {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fidelity/fixture_01_review_comments.docx");
    let path = dir.path().join("review.docx");
    fs::copy(fixture, &path).unwrap();
    path
}

#[test]
fn a_goto_into_a_nested_table_never_lands_in_the_outer_cell() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let outer = "/body/tbl[1]/tr[2]/tc[1]/p[1]";
    let nested = DocEdit::InsertTable {
        after_path: Some(outer.into()),
        rows: 1,
        cols: 2,
    };
    let doc = DocxDocument::open(&path).unwrap();
    let (with_table, _) = doc
        .apply_edits_bytes(&[nested], &Default::default())
        .unwrap();
    fs::write(&path, with_table).unwrap();
    let target = "/body/tbl[1]/tr[2]/tc[1]/tbl[1]/tr[1]/tc[2]/p[1]";

    // The canvas draws a nested table but has no caret in it.
    let (mut app, mut live) = (canvas(&path), live());
    shift_right(&mut app, 2);
    live.tick(&mut app);
    let before = (app.focus(), range(&path), app.vt.scroll_y_px);
    assert_eq!(before.1 .3, "on");
    let refused = goto(&mut live, &mut app, json!(target));
    assert_eq!(refused, Err("not_found".into()));
    assert_eq!((app.focus(), range(&path), app.vt.scroll_y_px), before);
    assert_eq!(goto(&mut live, &mut app, json!(outer)), Ok(outer.into()));
    drop(live);

    // The text editor has one, and goes there exactly.
    let (mut app, mut live) = (text_app(&path), self::live());
    live.tick(&mut app);
    assert_eq!(goto(&mut live, &mut app, json!(target)), Ok(target.into()));
    assert_eq!(app.cursor_path(), Some(target));
}

#[test]
fn a_canvas_goto_shows_the_caret_or_leaves_everything_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let wide = "one\n\n| a | b | c | d | e |\n|---|---|---|---|---|\n| f | g | h | i | j |";
    let path = file(&dir, "wide.docx", wide);
    let (mut app, mut live) = (canvas(&path), live());
    app.dispatch_command(Cmd::ViewContinuous);
    app.set_zoom_mode(ZoomMode::Manual(200));
    live.tick(&mut app);
    for (col, text) in [(5, "j"), (1, "f"), (5, "j")] {
        let cell = format!("/body/tbl[1]/tr[2]/tc[{col}]/p[1]");
        assert_eq!(goto(&mut live, &mut app, json!(cell)), Ok(cell));
        assert_eq!(app.doc.para_at(app.focus()).unwrap().text(), text);
        assert!(app.caret_cell().is_some(), "{text}");
        assert!(col == 1 || app.scroll_x_px > 0, "it is off to the right");
    }

    // Without markup a deleted row is not drawn.
    let path = review_fixture(&dir);
    let mut app = canvas(&path);
    let deleted = path_of(app.docx(), "Old rate");
    shift_right(&mut app, 3);
    live.tick(&mut app);
    let shown = goto(&mut live, &mut app, json!(deleted));
    assert_eq!(shown, Ok(deleted.clone()));
    goto(&mut live, &mut app, json!("/body/p[2]")).unwrap();
    shift_right(&mut app, 3);
    app.key(KeyCode::Char('m'), ALT);
    app.key(KeyCode::Char('m'), ALT);
    assert_eq!(app.status, "Markup: No Markup");
    live.enter();
    live.tick(&mut app);
    let before = (app.focus(), range(&path), app.vt.scroll_y_px);
    assert_eq!(before.1 .2, 3);
    let hidden = goto(&mut live, &mut app, json!(deleted));
    assert_eq!(hidden, Err("not_found".into()));
    assert_eq!((app.focus(), range(&path), app.vt.scroll_y_px), before);
}

#[test]
fn a_text_editor_goto_refuses_what_the_final_view_leaves_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = review_fixture(&dir);
    let (mut app, mut live) = (text_app(&path), live());
    let deleted = path_of(app.doc(), "Old rate");
    let kept = path_of(app.doc(), "Measure");
    screen(&mut app);
    live.tick(&mut app);
    let shown = goto(&mut live, &mut app, json!(deleted));
    assert_eq!(shown, Ok(deleted.clone()), "struck, but on screen");

    typed(&mut app, "m");
    assert_eq!(app.revision_mode, RevisionViewMode::Final);
    assert_eq!(goto(&mut live, &mut app, json!(kept)), Ok(kept.clone()));
    let hidden = goto(&mut live, &mut app, json!(deleted));
    assert_eq!(hidden, Err("not_found".into()));
    assert_eq!(app.cursor_path(), Some(kept.as_str()));
    assert!(!screen(&mut app).contains("Old rate"));
}

#[test]
fn a_change_on_disk_leaves_a_text_drag_and_its_banner_row_alone() {
    let dir = tempfile::tempdir().unwrap();
    // No font has a glyph for the last private-use character.
    let path = file(&dir, "a.docx", "some text\u{10FFFD}\n\ntwo");
    let (mut app, mut live) = (canvas(&path), live());
    // Lines taller than a cell, so that the middle of the cell is on the text.
    app.set_zoom_mode(ZoomMode::Manual(200));
    live.tick(&mut app);
    let layout = app.layout;
    assert!(!layout.banner.is_empty(), "the notice of missing glyphs");
    let before = app.shown();

    let (from, to) = (
        cell_at(&mut app, "/body/p[1]", 0),
        cell_at(&mut app, "/body/p[1]", 40),
    );
    app.handle_mouse(mouse(DOWN, from));
    app.handle_mouse(drag_to((to.0 - 1, to.1)));
    replace(&path, "agent\n\ntwo");
    until(&mut live, &mut app, |a| a.external_change);
    settle(&mut live, &mut app);
    assert!(app.active() && app.shown() == before);
    assert_eq!(app.layout, layout);
    // The same drag goes on.
    app.handle_mouse(drag_to(to));
    live.enter();
    live.tick(&mut app);
    let held = range(&path);
    assert!(held.2 > held.1, "{held:?}");
    app.handle_mouse(mouse(UP, to));
    live.tick(&mut app);
    assert_eq!(app.shown(), "agent|two");
    assert!(app.layout.banner.is_empty());

    // With unsaved edits the row goes once the drag has ended.
    let path = file(&dir, "b.docx", "some text\u{10FFFD}\n\ntwo");
    let mut app = canvas(&path);
    typed(&mut app, "x");
    live.tick(&mut app);
    let from = cell_at(&mut app, "/body/p[1]", 0);
    app.handle_mouse(mouse(DOWN, from));
    replace(&path, "agent");
    until(&mut live, &mut app, |a| a.external_change);
    settle(&mut live, &mut app);
    assert!(app.active() && !app.layout.banner.is_empty());
    app.handle_mouse(mouse(UP, from));
    assert!(live.tick(&mut app), "drawn again");
    assert!(app.layout.banner.is_empty() && app.dirty());
}

#[test]
fn a_selection_outlives_the_reload_of_a_refused_goto() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", "가나다 selected\n\ntwo\n\nlast");
    let (mut app, mut live) = (canvas(&path), live());
    app.key(KeyCode::Right, NONE);
    shift_right(&mut app, 8);
    live.tick(&mut app);
    let eight = (json!("/body/p[1]"), 1, 9, json!("나다 selec"));
    assert_eq!(range(&path), eight);
    let missing = |live: &mut LiveStudio, app: &mut CanvasApp| {
        let refused = goto(live, app, json!("/body/p[99]"));
        assert_eq!(refused, Err("not_found".into()));
    };
    missing(&mut live, &mut app);
    assert_eq!(range(&path), eight);

    replace(&path, "가나다 selected\n\nagent\n\nlast");
    missing(&mut live, &mut app);
    assert!(app.shown().contains("agent"));
    assert_eq!(range(&path), eight);

    // It follows its paragraph when others come above and below it.
    replace(&path, "new\n\n가나다 selected\n\nagent\n\nlast\n\nend");
    missing(&mut live, &mut app);
    assert_eq!(range(&path), (json!("/body/p[2]"), 1, 9, eight.3.clone()));
    // Growing it goes on from the same end.
    shift_right(&mut app, 1);
    live.enter();
    live.tick(&mut app);
    assert_eq!(range(&path).2, 10);

    // One over several paragraphs stays as well.
    app.key(KeyCode::Down, KeyModifiers::SHIFT);
    live.enter();
    live.tick(&mut app);
    let both = selection(&path)["selection"].clone();
    assert_eq!(both["ranges"].as_array().unwrap().len(), 2);
    replace(&path, "new\n\n가나다 selected\n\nagent\n\nlast");
    missing(&mut live, &mut app);
    assert_eq!(selection(&path)["selection"], both);

    // It goes when its own text has changed.
    replace(&path, "new\n\nother words\n\nagent\n\nlast");
    missing(&mut live, &mut app);
    let (_, start, end, _) = range(&path);
    assert_eq!(start, end);
}

#[test]
fn a_selection_never_moves_to_text_that_only_reads_the_same() {
    for (before, after) in [
        ("same\n\nother\n\nsame", "edited\n\nother\n\nsame"),
        (
            "same\n\nother\n\nsame\n\nend",
            "edited\n\nother\n\nsame\n\nEND",
        ),
        ("same\n\nother\n\nlast", "edited\n\nother\n\nlast\n\nsame"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.docx", before);
        let (mut app, mut live) = (canvas(&path), live());
        shift_right(&mut app, 4);
        live.tick(&mut app);
        assert_eq!(range(&path).3, "same");
        replace(&path, after);
        let refused = goto(&mut live, &mut app, json!("/body/p[99]"));
        assert_eq!(refused, Err("not_found".into()));
        let (at, start, end, _) = range(&path);
        assert_eq!((at, start), (json!("/body/p[1]"), end), "{after}");
        typed(&mut app, "x");
        assert_eq!(app.shown().matches("same").count(), 1, "{}", app.shown());
        assert!(app.doc.para(0).unwrap().text().contains('x'));
    }

    // Text that came inside the selection was never selected.
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", "one\n\ntwo\n\nthree");
    let (mut app, mut live) = (canvas(&path), live());
    app.key(KeyCode::Down, KeyModifiers::SHIFT);
    replace(&path, "one\n\nagent\n\ntwo\n\nthree");
    live.enter();
    live.tick(&mut app);
    until(&mut live, &mut app, |a| a.shown().contains("agent"));
    let (_, start, end, _) = range(&path);
    assert_eq!(start, end);
}

/// Saves `path` with `edits` made to it, as an agent does.
fn edit_file(path: &Path, edits: Value) {
    let edits: Vec<DocEdit> = serde_json::from_value(edits).unwrap();
    let docx = DocxDocument::open(path).unwrap();
    let made = docx.apply_edits_bytes(&edits, &Default::default()).unwrap();
    fs::write(path, made.0).unwrap();
}

fn set_text(nth: usize, text: &str) -> Value {
    json!({ "op": "set_paragraph", "path": format!("/body/p[{nth}]"), "runs": [{ "text": text }] })
}

#[test]
fn a_selection_in_an_edited_heading_does_not_jump_to_a_paragraph_that_reads_the_same() {
    // With as many blocks as before, and with one more at the end.
    for more in ["", "\n\nmore"] {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.docx", "# Draft\n\nnotes\n\nDraft");
        let (mut app, mut live) = (canvas(&path), live());
        shift_right(&mut app, 3);
        live.tick(&mut app);
        assert_eq!(range(&path), (json!("/body/p[1]"), 0, 3, json!("Dra")));
        if more.is_empty() {
            edit_file(&path, json!([set_text(1, "Final"), set_text(2, "Draft")]));
        } else {
            replace(&path, &format!("# Final\n\nDraft\n\nDraft{more}"));
        }
        let refused = goto(&mut live, &mut app, json!("/body/p[99]"));
        assert_eq!(refused, Err("not_found".into()));
        let (at, start, end, _) = range(&path);
        assert_eq!((at, start), (json!("/body/p[1]"), end));
        app.key(KeyCode::Char('X'), KeyModifiers::SHIFT);
        let shown = app.shown();
        let (first, rest) = shown.split_once('|').unwrap();
        assert_eq!(first.replacen('X', "", 1), "Final", "{shown}");
        assert_eq!(rest, format!("Draft|Draft{}", more.replace("\n\n", "|")));
    }

    // A heading does not become the body text that took its words when blocks came or went.
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", "# Draft\n\nnotes");
    let (mut app, mut live) = (canvas(&path), live());
    shift_right(&mut app, 3);
    live.tick(&mut app);
    replace(&path, "# Final\n\nDraft\n\nmore");
    let refused = goto(&mut live, &mut app, json!("/body/p[99]"));
    assert_eq!(refused, Err("not_found".into()));
    let (at, start, end, _) = range(&path);
    assert_eq!((at, start), (json!("/body/p[1]"), end));
}

#[test]
fn a_selection_in_an_edited_paragraph_does_not_jump_when_another_comes_at_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", "Draft\n\nnotes\n\nDraft");
    let (mut app, mut live) = (canvas(&path), live());
    shift_right(&mut app, 3);
    live.tick(&mut app);
    assert_eq!(range(&path), (json!("/body/p[1]"), 0, 3, json!("Dra")));
    replace(&path, "Final\n\nDraft\n\nDraft\n\nmore");
    let refused = goto(&mut live, &mut app, json!("/body/p[99]"));
    assert_eq!(refused, Err("not_found".into()));
    let (at, start, end, _) = range(&path);
    assert_eq!((at, start), (json!("/body/p[1]"), end));
    app.key(KeyCode::Char('X'), KeyModifiers::SHIFT);
    let shown = app.shown();
    let (first, rest) = shown.split_once('|').unwrap();
    assert_eq!(first.replacen('X', "", 1), "Final", "{shown}");
    assert_eq!(rest, "Draft|Draft|more");
}

#[test]
fn a_selection_in_a_paragraph_edited_in_place_does_not_follow_its_words_down() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", "Draft\n\nnotes\n\nreview\n\nDraft");
    let (mut app, mut live) = (canvas(&path), live());
    shift_right(&mut app, 3);
    live.tick(&mut app);
    assert_eq!(range(&path), (json!("/body/p[1]"), 0, 3, json!("Dra")));
    let texts = [
        set_text(1, "Final"),
        set_text(2, "Draft"),
        set_text(3, "notes"),
    ];
    edit_file(&path, json!(texts));
    let refused = goto(&mut live, &mut app, json!("/body/p[99]"));
    assert_eq!(refused, Err("not_found".into()));
    let (at, start, end, _) = range(&path);
    assert_eq!((at, start), (json!("/body/p[1]"), end));
    app.key(KeyCode::Char('X'), KeyModifiers::SHIFT);
    let shown = app.shown();
    let (first, rest) = shown.split_once('|').unwrap();
    assert_eq!(first.replacen('X', "", 1), "Final", "{shown}");
    assert_eq!(rest, "Draft|notes|Draft");
}

#[test]
fn a_selection_in_a_long_document_outlives_edits_at_both_ends() {
    let long: Vec<String> = (1..=501).map(|i| format!("Paragraph {i}")).collect();
    // The paragraph selected, what the first two are then, and what comes at the end.
    let kept = (json!("/body/p[250]"), 0, 3, json!("Par"));
    for (nth, second, more) in [
        (250, "Paragraph 2", None),
        (250, "Paragraph 2", Some("Appended")),
        // The next paragraph takes the words of the one selected.
        (1, "Paragraph 1", Some("Appended")),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.docx", &long.join("\n\n"));
        let (mut app, mut live) = (canvas(&path), live());
        live.tick(&mut app);
        let here = json!(format!("/body/p[{nth}]"));
        goto(&mut live, &mut app, here.clone()).unwrap();
        app.key(KeyCode::Home, NONE);
        shift_right(&mut app, 3);
        live.enter();
        live.tick(&mut app);
        assert_eq!(range(&path), (here.clone(), 0, 3, json!("Par")));
        let mut after = long.clone();
        after[0] = "First".into();
        after[1] = second.into();
        after[500] = "Last".into();
        after.extend(more.map(String::from));
        replace(&path, &after.join("\n\n"));
        let refused = goto(&mut live, &mut app, json!("/body/p[999]"));
        assert_eq!(refused, Err("not_found".into()));
        assert_eq!(app.shown(), after.join("|"));
        let now = range(&path);
        if nth == 250 {
            assert_eq!(now, kept, "{more:?}");
        } else {
            assert_eq!((now.0, now.1), (here, now.2), "{more:?}");
        }
    }
}

#[test]
fn a_selection_in_a_long_document_stays_among_edits_around_it() {
    let rest: Vec<String> = (7..=501).map(|i| format!("Paragraph {i}")).collect();
    let rest = rest.join("\n\n");
    let spaced: Vec<String> = (1..=300).map(|i| format!("Part {i}\n\nsame")).collect();
    let spaced = spaced.join("\n\n");
    // Before and after, the paragraph selected, and where it is then.
    for (before, after, nth, then) in [
        // Two that moved alike, with other text between them, are no neighbours.
        (
            format!("Draft\n\nnotes\n\nPending\n\nPending\n\nAgenda\n\ndetails\n\n{rest}"),
            format!("Final\n\nDraft\n\nPending\n\nPending\n\nSchedule\n\nAgenda\n\n{rest}\n\nmore"),
            3,
            3,
        ),
        // Two with the same text between them are.
        (spaced.clone(), format!("new\n\n{spaced}\n\nmore"), 299, 300),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.docx", &before);
        let (mut app, mut live) = (canvas(&path), live());
        live.tick(&mut app);
        let here = |nth: usize| json!(format!("/body/p[{nth}]"));
        goto(&mut live, &mut app, here(nth)).unwrap();
        app.key(KeyCode::Home, NONE);
        shift_right(&mut app, 3);
        live.enter();
        live.tick(&mut app);
        let was = range(&path);
        assert_eq!((&was.0, was.1, was.2), (&here(nth), 0, 3));
        replace(&path, &after);
        let refused = goto(&mut live, &mut app, json!("/body/p[999]"));
        assert_eq!(refused, Err("not_found".into()));
        assert_eq!(range(&path), (here(then), 0, 3, was.3));
        app.key(KeyCode::Char('X'), KeyModifiers::SHIFT);
        let mut typed: Vec<&str> = after.split("\n\n").collect();
        let changed = format!("X{}", &typed[then - 1][3..]);
        typed[then - 1] = &changed;
        assert_eq!(app.shown(), typed.join("|"));
    }
}

#[test]
fn a_selection_stays_on_a_paragraph_that_only_changed_its_style() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", "Intro\n\nselected\n\nlast");
    let (mut app, mut live) = (canvas(&path), live());
    app.key(KeyCode::Down, NONE);
    app.key(KeyCode::Home, NONE);
    shift_right(&mut app, 3);
    live.tick(&mut app);
    let selected = (json!("/body/p[2]"), 0, 3, json!("sel"));
    assert_eq!(range(&path), selected);
    let style =
        json!({ "op": "set_paragraph_style", "path": "/body/p[2]", "style_id": "Heading1" });
    edit_file(&path, json!([style]));
    let refused = goto(&mut live, &mut app, json!("/body/p[99]"));
    assert_eq!(refused, Err("not_found".into()));
    let style = app.doc.para(1).unwrap().style_id.clone();
    assert_eq!(style.as_deref(), Some("Heading1"));
    assert_eq!(range(&path), selected);
}

#[test]
fn a_cell_selection_follows_the_row_and_the_table_with_the_most_in_common() {
    let table = |rows: &[&str]| {
        let rows: String = rows.iter().map(|row| format!("| {row} |\n")).collect();
        format!("| No | Item | Price |\n|---|---|---|\n{rows}\nlast")
    };
    let cases = [
        // Another row takes its number.
        (
            "1 | Table | 2",
            table(&["1 | Chair | 2", "2 | Table | 2"]),
            (1, 3),
            "1 | Chair | 2, 2 | Xable | 2",
        ),
        // Blank cells do not make a row alike.
        (
            " | Table | ",
            table(&[" | Chair | ", "1 | Table | 2"]),
            (1, 3),
            " | Chair | , 1 | Xable | 2",
        ),
        // A table like it comes above.
        (
            "1 | Table | 2",
            table(&["1 | Chair | 2"]) + "\n\n" + &table(&["2 | Table | 2"]),
            (2, 2),
            "1 | Chair | 2, 2 | Xable | 2",
        ),
        // Another row takes its letter.
        (
            "A | Table | 2",
            table(&["A | Chair | 2", "B | Table | 2"]),
            (1, 3),
            "A | Chair | 2, B | Xable | 2",
        ),
        (
            "A | Table | 2",
            table(&["A | Chair | 2"]) + "\n\n" + &table(&["B | Table | 2"]),
            (2, 2),
            "A | Chair | 2, B | Xable | 2",
        ),
        // The first of two words decides between tables as well.
        (
            "1 | Table | mahogany",
            table(&["2 | Chair | mahogany"]) + "\n\n" + &table(&["2 | Table | oak"]),
            (2, 2),
            "2 | Chair | mahogany, 2 | Xable | oak",
        ),
    ];
    for (before, after, (tbl, tr), typed) in cases {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.docx", &table(&[before]));
        let (mut app, mut live) = (canvas(&path), live());
        live.tick(&mut app);
        let cell = |tbl, tr| json!(format!("/body/tbl[{tbl}]/tr[{tr}]/tc[2]/p[1]"));
        goto(&mut live, &mut app, cell(1, 2)).unwrap();
        app.key(KeyCode::Home, NONE);
        shift_right(&mut app, 1);
        live.enter();
        live.tick(&mut app);
        assert_eq!(range(&path), (cell(1, 2), 0, 1, json!("T")));
        replace(&path, &after);
        let refused = goto(&mut live, &mut app, json!("/body/p[99]"));
        assert_eq!(refused, Err("not_found".into()));
        assert_eq!(range(&path), (cell(tbl, tr), 0, 1, json!("T")), "{after}");
        app.key(KeyCode::Char('X'), KeyModifiers::SHIFT);
        let tables = (0..app.doc.blocks.len()).filter_map(|block| app.doc.table(block));
        let rows = tables.flat_map(|table| &table.rows[1..]).map(|row| {
            let cells = row.cells.iter().map(|cell| cell.paras[0].text());
            cells.collect::<Vec<_>>().join(" | ")
        });
        assert_eq!(rows.collect::<Vec<_>>().join(", "), typed);
    }
}

#[test]
fn a_selection_stays_on_one_of_several_paragraphs_that_read_the_same() {
    // The blocks around them change, and more or fewer come above.
    for (after, at) in [
        ("INTRO\n\nsame\n\nsame\n\nLAST", 2),
        ("INTRO\n\nnew\n\nsame\n\nsame\n\nLAST", 3),
        ("same\n\nsame\n\nLAST", 1),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.docx", "intro\n\nsame\n\nsame\n\nlast");
        let (mut app, mut live) = (canvas(&path), live());
        app.key(KeyCode::Down, NONE);
        app.key(KeyCode::Home, NONE);
        shift_right(&mut app, 4);
        live.tick(&mut app);
        assert_eq!(range(&path), (json!("/body/p[2]"), 0, 4, json!("same")));
        if at == 2 {
            edit_file(&path, json!([set_text(1, "INTRO"), set_text(4, "LAST")]));
        } else {
            replace(&path, after);
        }
        let refused = goto(&mut live, &mut app, json!("/body/p[99]"));
        assert_eq!(refused, Err("not_found".into()));
        assert_eq!(app.shown(), after.replace("\n\n", "|"));
        let here = json!(format!("/body/p[{at}]"));
        assert_eq!(range(&path), (here, 0, 4, json!("same")), "{after}");
    }
}

#[test]
fn a_cell_selection_follows_its_row_when_another_cell_of_it_changes() {
    let table = |rows: &[&str]| {
        let rows: String = rows.iter().map(|row| format!("| {row} |\n")).collect();
        format!("| Item | Price |\n|---|---|\n{rows}\nlast")
    };
    // The rows before and after, the cell selected, and the row it is in then, if it is.
    type Rows = &'static [&'static str];
    let cases: [(Rows, Rows, usize, usize, Option<usize>); 6] = [
        (&["Table | 2"], &["Chair | 1", "Table | 3"], 2, 1, Some(3)),
        (&["Table | 2"], &["Chair | 2", "Table | 3"], 2, 1, Some(3)),
        (
            &["Table | 2", "Lamp | 2"],
            &["Table | 3", "Lamp | 2"],
            2,
            1,
            Some(2),
        ),
        // The price itself changed: another row with the old one is not it.
        (&["Table | 2"], &["Chair | 2", "Table | 3"], 2, 2, None),
        (
            &["Table | 2", "Lamp | 5"],
            &["Table | 3", "Lamp | 2"],
            2,
            2,
            None,
        ),
        (
            &["Lamp | 5", "Table | 2"],
            &["Lamp | 2", "Desk | 2", "Table | 3"],
            3,
            2,
            None,
        ),
    ];
    for (before, after, row, col, then) in cases {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.docx", &table(before));
        let (mut app, mut live) = (canvas(&path), live());
        live.tick(&mut app);
        let cell = |row| json!(format!("/body/tbl[1]/tr[{row}]/tc[{col}]/p[1]"));
        goto(&mut live, &mut app, cell(row)).unwrap();
        app.key(KeyCode::Home, NONE);
        shift_right(&mut app, if col == 1 { 3 } else { 1 });
        live.enter();
        live.tick(&mut app);
        let was = range(&path);
        assert_eq!(was.3, if col == 1 { "Tab" } else { "2" });
        replace(&path, &table(after));
        let refused = goto(&mut live, &mut app, json!("/body/p[99]"));
        assert_eq!(refused, Err("not_found".into()));
        let now = range(&path);
        match then {
            Some(row) => assert_eq!(now, (cell(row), was.1, was.2, was.3), "{after:?}"),
            None => assert_eq!(now.1, now.2, "{after:?}"),
        }
    }
}

#[test]
fn a_cell_selection_follows_the_name_of_its_row_and_not_a_longer_price() {
    let table = |rows: &[&str]| {
        let rows: String = rows.iter().map(|row| format!("| {row} |\n")).collect();
        format!("| Item | Price |\n|---|---|\n{rows}\nlast")
    };
    for (before, after, typed) in [
        (
            "Table | 129.00",
            ["Chair | 129.00", "Table | 139.00"],
            "Xable | 139.00",
        ),
        // Two words count alike, and the first column decides.
        (
            "Table | mahogany",
            ["Chair | mahogany", "Table | oak"],
            "Xable | oak",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = file(&dir, "a.docx", &table(&[before]));
        let (mut app, mut live) = (canvas(&path), live());
        live.tick(&mut app);
        let cell = |row| json!(format!("/body/tbl[1]/tr[{row}]/tc[1]/p[1]"));
        goto(&mut live, &mut app, cell(2)).unwrap();
        app.key(KeyCode::Home, NONE);
        shift_right(&mut app, 1);
        live.enter();
        live.tick(&mut app);
        assert_eq!(range(&path), (cell(2), 0, 1, json!("T")));
        replace(&path, &table(&after));
        let refused = goto(&mut live, &mut app, json!("/body/p[99]"));
        assert_eq!(refused, Err("not_found".into()));
        assert_eq!(range(&path), (cell(3), 0, 1, json!("T")), "{after:?}");
        app.key(KeyCode::Char('X'), KeyModifiers::SHIFT);
        let rows = (0..app.doc.blocks.len()).find_map(|block| app.doc.table(block));
        let rows = rows.unwrap().rows[1..].iter().map(|row| {
            let cells = row.cells.iter().map(|cell| cell.paras[0].text());
            cells.collect::<Vec<_>>().join(" | ")
        });
        assert_eq!(rows.collect::<Vec<_>>(), [after[0], typed]);
    }
}

#[test]
fn a_cell_selection_follows_its_row() {
    let table = |rows: &[&str]| {
        let rows: String = rows.iter().map(|row| format!("| {row} | z |\n")).collect();
        format!("top\n\n| a | b |\n|---|---|\n{rows}\nlast")
    };
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", &table(&["one", "two", "three"]));
    let (mut app, mut live) = (canvas(&path), live());
    live.tick(&mut app);
    let cell = |row| json!(format!("/body/tbl[1]/tr[{row}]/tc[1]/p[1]"));
    goto(&mut live, &mut app, cell(3)).unwrap();
    app.dispatch_command(Cmd::SelectCell);
    live.enter();
    live.tick(&mut app);
    assert_eq!(range(&path), (cell(3), 0, 3, json!("two")));
    let missing = |live: &mut LiveStudio, app: &mut CanvasApp, markdown: &str| {
        replace(&path, markdown);
        let refused = goto(live, app, json!("/body/p[99]"));
        assert_eq!(refused, Err("not_found".into()));
    };
    // A row above it, then a paragraph above the table and another row, one below as well.
    missing(&mut live, &mut app, &table(&["new", "one", "two", "three"]));
    assert_eq!(range(&path), (cell(4), 0, 3, json!("two")));
    let more = table(&["new", "newer", "one", "two", "three", "four"]);
    missing(&mut live, &mut app, &format!("agent\n\n{more}"));
    assert_eq!(range(&path), (cell(5), 0, 3, json!("two")));
    // Another cell of its row changes, and then its own text while a copy comes below.
    missing(&mut live, &mut app, &more.replace("two | z", "two | y"));
    assert_eq!(range(&path), (cell(5), 0, 3, json!("two")));
    let edited = table(&["new", "newer", "one", "2", "three", "four", "two"]);
    missing(&mut live, &mut app, &edited);
    let (at, start, end, _) = range(&path);
    assert_eq!((at, start), (cell(5), end));
}

#[test]
fn a_goto_reads_the_file_that_keep_dismissed_once_the_edits_are_undone() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (canvas(&path), live());
    live.tick(&mut app);
    typed(&mut app, "x");
    replace(&path, "solo");
    until(&mut live, &mut app, |a| a.external_change);
    app.key(KeyCode::F(10), NONE);
    app.key(KeyCode::Char('k'), NONE);
    app.key(KeyCode::Char('z'), CTRL);
    settle(&mut live, &mut app);
    assert!(!app.dirty() && !app.external_change);
    assert_ne!(app.shown(), "solo");

    let gone = goto(&mut live, &mut app, json!("/body/p[2]"));
    assert_eq!(gone, Err("not_found".into()));
    assert_eq!(app.shown(), "solo");
    let there = goto(&mut live, &mut app, json!("/body/p[1]"));
    assert_eq!(there, Ok("/body/p[1]".into()));
}

/// A canvas that takes its time to redraw.
struct Slow(CanvasApp);

impl Studio for Slow {
    fn file(&self) -> Option<&Path> {
        self.0.file()
    }
    fn unsaved(&self) -> bool {
        self.0.unsaved()
    }
    fn busy(&self) -> Option<&'static str> {
        self.0.busy()
    }
    fn selection(&self) -> Value {
        self.0.selection()
    }
    fn check_file(&mut self) -> bool {
        self.0.check_file()
    }
    fn changed_on_disk(&self) -> bool {
        self.0.changed_on_disk()
    }
    fn disk(&mut self) -> &mut DiskTracker {
        self.0.disk()
    }
    fn reload_file(&mut self) -> bool {
        self.0.reload_file()
    }
    fn go_to(&mut self, target: &str) -> Result<String, &'static str> {
        self.0.go_to(target)
    }
    fn say(&mut self, status: String) {
        self.0.say(status);
    }
    fn refresh(&mut self) {
        thread::sleep(Duration::from_millis(200));
        self.0.refresh();
    }
}

#[test]
fn the_selection_is_the_new_one_as_soon_as_a_goto_is_answered() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (Slow(canvas(&path)), live());
    live.tick(&mut app);
    let asked = path.clone();
    let call = thread::spawn(move || {
        post_goto("docx", &asked, &json!({ "target": "/body/p[2]" })).unwrap();
        range(&asked)
    });
    while !call.is_finished() {
        thread::sleep(Duration::from_millis(5));
        live.tick(&mut app);
    }
    assert_eq!(call.join().unwrap().0, "/body/p[2]");
}

#[test]
fn a_key_does_not_compare_the_whole_document_for_the_selection() {
    let dir = tempfile::tempdir().unwrap();
    let long: Vec<String> = (0..3000).map(|i| format!("paragraph {i}")).collect();
    let path = file(&dir, "a.docx", &long.join("\n\n"));
    let (mut app, mut live) = (canvas(&path), live());
    app.key(KeyCode::End, CTRL);
    live.tick(&mut app);
    let started = Instant::now();
    assert!(diff_to_edits(&app.baseline, &app.doc).is_empty());
    let whole = started.elapsed();

    let mut press = |code, modifiers| {
        let event = Event::Key(KeyEvent::new(code, modifiers));
        live.observe(&event);
        app.handle_event(event);
        let started = Instant::now();
        live.tick(&mut app);
        started.elapsed()
    };
    let mut fastest = |code, modifiers| (0..5).map(|_| press(code, modifiers)).min().unwrap();
    let moved = fastest(KeyCode::Left, NONE);
    let selected = fastest(KeyCode::Left, KeyModifiers::SHIFT);
    let written = fastest(KeyCode::Char('x'), NONE);
    println!(
        "3000 paragraphs: compare {whole:?}, move {moved:?}, select {selected:?}, type {written:?}"
    );
    for took in [moved, selected, written] {
        assert!(took * 4 < whole, "{took:?} of {whole:?}");
    }

    // The paths still follow what is added.
    app.key(KeyCode::Home, CTRL);
    app.key(KeyCode::Enter, NONE);
    app.key(KeyCode::End, CTRL);
    live.enter();
    live.tick(&mut app);
    assert_eq!(range(&path).0, "/body/p[3001]");
    app.key(KeyCode::Char('z'), CTRL);
    app.key(KeyCode::End, CTRL);
    live.enter();
    live.tick(&mut app);
    assert_eq!(range(&path).0, "/body/p[3000]");
}

#[test]
fn typing_in_a_new_paragraph_does_not_compare_the_whole_document() {
    let dir = tempfile::tempdir().unwrap();
    let long: Vec<String> = (0..3000).map(|i| format!("paragraph {i}")).collect();
    let long = long.join("\n\n");
    let path = file(
        &dir,
        "a.docx",
        &format!("{long}\n\n| a | b |\n|---|---|\n| c | d |"),
    );
    let mut app = canvas(&path);
    let started = Instant::now();
    assert!(diff_to_edits(&app.baseline, &app.doc).is_empty());
    let whole = started.elapsed();

    for (what, at) in [
        ("body", "/body/p[2]"),
        ("cell", "/body/tbl[1]/tr[2]/tc[2]/p[1]"),
    ] {
        app.go_to(at).unwrap();
        app.key(KeyCode::End, NONE);
        app.key(KeyCode::Enter, NONE);
        let asked = |app: &mut CanvasApp| {
            app.key(KeyCode::Char('x'), NONE);
            let started = Instant::now();
            assert!(app.dirty() && app.unsaved());
            started.elapsed()
        };
        let fastest = (0..5).map(|_| asked(&mut app)).min().unwrap();
        println!("3000 paragraphs, new {what} paragraph: compare {whole:?}, dirty {fastest:?}");
        assert_eq!(app.doc.para_at(app.focus()).unwrap().text(), "xxxxx");
        assert!(fastest * 10 < whole, "{what}: {fastest:?} of {whole:?}");
        app.save(path.clone());
        assert!(!app.dirty(), "{}", app.status);
    }
}

#[test]
fn a_text_editor_goto_waits_for_room_to_show_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (text_app(&path), live());
    let draw = |app: &mut App, height| {
        let mut terminal = Terminal::new(TestBackend::new(80, height)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
    };
    draw(&mut app, 24);
    live.tick(&mut app);
    let two = "/body/p[2]";
    let before = app.cursor_path().map(str::to_owned);
    assert_ne!(before.as_deref(), Some(two));
    draw(&mut app, 2);
    assert!(goto(&mut live, &mut app, json!(two)).is_err());
    assert_eq!(app.cursor_path(), before.as_deref());
    draw(&mut app, 24);
    assert_eq!(goto(&mut live, &mut app, json!(two)), Ok(two.into()));
    assert_eq!(app.cursor_path(), Some(two));
}

#[test]
fn the_text_editor_conflict_keys_wait_for_a_divider_drag() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (text_app(&path), live());
    typed(&mut app, "o");
    screen(&mut app);
    live.tick(&mut app);
    let before = app.shown();
    let edge = (0..100).find(|&x| {
        app.handle_mouse(mouse(DOWN, (x, 5)));
        app.active()
    });
    let edge = edge.unwrap();
    replace(&path, "agent");
    until(&mut live, &mut app, |a| a.changed_on_disk());
    typed(&mut app, "RK");
    assert!(app.active() && app.changed_on_disk());
    assert_eq!(app.shown(), before);
    app.handle_mouse(mouse(UP, (edge, 5)));
    live.tick(&mut app);
    assert_eq!(app.shown(), "agent");
}

/// The status of `GET /api/selection` on the Studio of `at` with `token`.
fn status_with(at: &Value, token: &Value) -> String {
    let mut stream =
        TcpStream::connect(("127.0.0.1", at["port"].as_u64().unwrap() as u16)).unwrap();
    let token = token.as_str().unwrap();
    write!(
        stream,
        "GET /api/selection HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\n\
         Connection: close\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).unwrap();
    answer.split(' ').nth(1).unwrap().to_owned()
}

#[test]
fn opening_the_same_file_again_changes_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let mut live = live();
    fn again<A: Shown>(live: &mut LiveStudio, app: &mut A, reopen: impl Fn(&mut A)) {
        let path = app.file().unwrap().to_path_buf();
        live.tick(app);
        let old = registration(&path).unwrap();
        assert_eq!(status_with(&old, &old["token"]), "200");
        reopen(app);
        live.tick(app);
        assert_eq!(app.file(), Some(path.as_path()));
        let new = registration(&path).unwrap();
        assert_ne!(new["token"], old["token"]);
        assert_eq!(status_with(&new, &old["token"]), "401");
        assert_eq!(status_with(&new, &new["token"]), "200");
        // Only once.
        live.tick(app);
        assert_eq!(registration(&path).unwrap(), new);
        assert_eq!(selection(&path)["dirty"], app.unsaved());
    }
    let mut app = canvas(&path);
    let picked = path.clone();
    again(&mut live, &mut app, |a| {
        typed(a, "x");
        a.prompt = Some(Prompt::OpenConfirm(picked.clone()));
        a.key(KeyCode::Char('y'), NONE);
        assert!(!a.dirty() && a.status.starts_with("Opened"));
    });
    // Save As to the file that is open is no different.
    let named = path.to_string_lossy().into_owned();
    again(&mut live, &mut app, |a| {
        typed(a, "x");
        a.prompt = Some(Prompt::SaveAs(named.clone()));
        a.key(KeyCode::Enter, NONE);
        assert!(!a.dirty(), "{}", a.status);
    });

    let mut app = text_app(&path);
    live.enter();
    again(&mut live, &mut app, |a| {
        typed(a, "d");
        a.key(KeyCode::Char('o'), CTRL);
        for _ in 0..3 {
            if a.drawer == Some(Drawer::Files) {
                a.key(KeyCode::Down, NONE);
                a.key(KeyCode::Enter, NONE);
            }
        }
        typed(a, "y");
        assert!(!a.is_dirty(), "{}", screen(a));
    });
}

#[test]
fn save_as_to_the_open_file_changes_the_token_once_it_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (canvas(&path), live());
    let name = path.to_string_lossy().into_owned();
    let save_as = |app: &mut CanvasApp| {
        app.prompt = Some(Prompt::SaveAs(name.clone()));
        app.key(KeyCode::Enter, NONE);
    };
    let token = |live: &mut LiveStudio, app: &mut CanvasApp| {
        live.tick(app);
        registration(&path).unwrap()["token"].clone()
    };
    let changed = |live: &mut LiveStudio, app: &mut CanvasApp, markdown: &str| {
        typed(app, "x");
        replace(&path, markdown);
        until(live, app, |a| a.external_change);
    };
    let first = token(&mut live, &mut app);
    changed(&mut live, &mut app, "agent");
    for no in [KeyCode::Esc, KeyCode::Char('n')] {
        save_as(&mut app);
        assert_eq!(app.prompt, Some(Prompt::OverwriteExternal));
        assert_eq!(token(&mut live, &mut app), first, "only asked");
        app.key(no, NONE);
        assert!(app.prompt.is_none() && app.dirty());
        assert_eq!(token(&mut live, &mut app), first, "nothing was written");
    }
    // A plain save after that is no Save As.
    app.key(KeyCode::Char('s'), CTRL);
    app.key(KeyCode::Char('o'), NONE);
    assert!(!app.dirty(), "{}", app.status);
    assert_eq!(token(&mut live, &mut app), first);

    changed(&mut live, &mut app, "agent 2");
    save_as(&mut app);
    app.key(KeyCode::Char('o'), NONE);
    assert!(!app.dirty(), "{}", app.status);
    let second = token(&mut live, &mut app);
    assert_ne!(second, first);
    assert_eq!(token(&mut live, &mut app), second, "only once");

    // The question about a signed document is no different.
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/signed_doc.docx"),
        &path,
    )
    .unwrap();
    let mut app = canvas(&path);
    typed(&mut app, "x");
    save_as(&mut app);
    assert!(app.form_dialog.is_some());
    app.key(KeyCode::Esc, NONE);
    assert!(app.form_dialog.is_none() && app.dirty());
    assert_eq!(token(&mut live, &mut app), second);
    save_as(&mut app);
    app.key(KeyCode::Right, NONE);
    app.key(KeyCode::Enter, NONE);
    assert!(!app.dirty(), "{}", app.status);
    assert_ne!(token(&mut live, &mut app), second);
}

#[test]
fn a_reloaded_file_is_on_the_screen_in_time() {
    reloads_in_time(["one", "agent", "another agent", "the last agent"].map(String::from));
}

#[test]
fn a_reloaded_file_of_many_pages_is_on_the_screen_in_time() {
    // The first page changes, so that there is something new to see.
    let pages = ["one", "agent", "another agent", "the last agent"].map(|word| {
        let para = |i| match i {
            1 => format!("What the {word} wrote."),
            _ => format!("Paragraph {i} of a document that goes on for page after page, long enough that its text wraps on to a second line."),
        };
        (0..150).map(para).collect::<Vec<_>>().join("\n\n")
    });
    reloads_in_time(pages);
}

/// Every reload, from the write to the frame, takes less than 300 ms, also in a debug build.
fn reloads_in_time([first, rest @ ..]: [String; 4]) {
    alone();
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", &first);
    let (mut app, mut live) = (canvas(&path), live());
    let mut out = Vec::new();
    live.tick(&mut app);
    app.emit_frame(&mut out).unwrap();
    let full = out.len();
    let mut times = Vec::new();
    for text in &rest {
        let old = app.paint().to_vec();
        out.clear();
        let bytes = bytes(text);
        let started = Instant::now();
        fs::write(&path, bytes).unwrap();
        // As the event loop does: wait for a wakeup, act on it, draw.
        while !live.tick(&mut app) || app.external_change {
            live.wait(Duration::from_millis(50), |step| {
                thread::sleep(step);
                Ok(false)
            })
            .unwrap();
        }
        app.emit_frame(&mut out).unwrap();
        times.push(started.elapsed());

        assert_eq!(app.shown(), text.replace("\n\n", "|"));
        let seen = app.paint().to_vec();
        assert_ne!(seen, old);
        let mut fresh = canvas(&path);
        fresh.set_zoom_mode(app.zoom_mode);
        fresh.vt.scroll_y_px = app.vt.scroll_y_px;
        assert!(seen == fresh.paint(), "{text}: the page of the new file");
        fresh.emit_frame(&mut Vec::new()).unwrap();
        for id in [RegionId::Top, RegionId::Left, RegionId::Ruler] {
            let drawn = |app: &CanvasApp| app.pixels().region(id).base_rgba.clone();
            assert!(drawn(&app) == drawn(&fresh), "{id:?}");
        }
        // The bars and the ruler are up already and are not sent again.
        assert!(
            (1..full / 2).contains(&out.len()),
            "{} of {full}",
            out.len()
        );
    }
    let paras = app.doc.blocks.len();
    println!("{paras} paragraphs, written to drawn: {times:?}");
    let best = *times.iter().min().unwrap();
    let most = if cfg!(debug_assertions) && std::env::var_os("CI").is_some() {
        Duration::from_millis(1_500)
    } else {
        Duration::from_millis(300)
    };
    assert!(best < most, "best {best:?} >= {most:?} ({times:?})");
}

#[test]
fn the_top_bar_kept_over_a_reload_is_drawn_again_when_it_has_to_be() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", "one");
    let mut app = canvas(&path);
    let top = |app: &mut CanvasApp| {
        app.emit_frame(&mut Vec::new()).unwrap();
        app.pixels().region(RegionId::Top).base_rgba.clone()
    };
    let shown = top(&mut app);
    fs::write(&path, bytes("two")).unwrap();
    assert!(app.reload_file());
    assert!(top(&mut app) == shown, "kept");
    // It can still be pointed at.
    let mut fresh = canvas(&path);
    top(&mut fresh);
    let mut lit = 0;
    for column in (0..120).step_by(6) {
        let over = MouseEvent {
            kind: MouseEventKind::Moved,
            column,
            row: 1,
            modifiers: NONE,
        };
        app.handle_mouse(over);
        fresh.handle_mouse(over);
        let now = top(&mut app);
        assert!(now == top(&mut fresh), "column {column}");
        lit += usize::from(now != shown);
    }
    assert!(lit > 0);
    let mut app = canvas(&path);
    top(&mut app);
    for small in [(120, 1), (120, 0), (4, 2)] {
        app.handle_event(Event::Resize(small.0, small.1));
        top(&mut app);
        app.handle_event(Event::Resize(120, 40));
        assert!(top(&mut app) == shown, "after {small:?}");
    }
    app.dispatch_command(Cmd::FocusMode);
    top(&mut app);
    app.dispatch_command(Cmd::FocusMode);
    assert!(top(&mut app) == shown, "after the focus mode");
}

#[test]
fn a_reload_draws_what_opening_the_file_does() {
    let dir = tempfile::tempdir().unwrap();
    let long: Vec<String> = (0..40).map(|i| format!("Filler {i}")).collect();
    let long = long.join("\n\n");
    let body = |top: &str, item: &str, cell: &str| {
        format!(
            "{top}# Title\n\nSome **bold** and *slanted* text\n\n1. first\n{item}2. second\n\n\
             | a | b |\n|---|---|\n| {cell} | d |\n\n{long}\n\nsame\n\nsame\n\n## End\n\nlast"
        )
    };
    let versions = [
        body("", "", "c"),
        body("new\n\n", "", "c"),
        body("new\n\n", "2. between\n", "other"),
        body("", "", "c").replace("same\n\nsame", "same"),
        "short".into(),
        body("", "", "c"),
    ];
    let path = dir.path().join("a.docx");
    let review = fs::read(review_fixture(&dir)).unwrap();
    let mut files: Vec<Vec<u8>> = versions.iter().map(|v| bytes(v)).collect();
    // Tracked changes, and a footer whose page count lays the pages out twice.
    files.insert(3, review);
    let footer = DocEdit::SetHeaderFooter {
        section_index: None,
        kind: bitefoundry_docx::HeaderFooterKind::Footer,
        slot: bitefoundry_docx::HeaderFooterSlot::Default,
        action: bitefoundry_docx::HeaderFooterAction::Set {
            text_runs: Vec::new(),
            align: None,
            page_numbers: Some(bitefoundry_docx::PageNumberStyle::PageOfTotal),
        },
    };
    let counted = DocxDocument::from_bytes(files[0].clone(), Default::default()).unwrap();
    let counted = counted.apply_edits_bytes(&[footer], &Default::default());
    files.push(counted.unwrap().0);
    files.push(files[1].clone());
    // The same text, looking different.
    let plain = files.len();
    let looks = [
        json!({ "op": "set_doc_defaults", "font": "DejaVu Serif" }),
        json!({ "op": "set_doc_defaults", "font_size_half_pt": 31 }),
        json!({ "op": "set_doc_defaults", "color": "C00000" }),
        json!({ "op": "set_doc_defaults", "spacing": { "line": 480, "after_twips": 300 } }),
        json!({ "op": "set_doc_defaults", "align": "right" }),
        json!({ "op": "upsert_style", "style_id": "Normal", "name": "Normal", "is_default": true,
            "para_props": { "indent": { "left_twips": 900 } },
            "run_props": { "text": "", "italic": true } }),
        json!({ "op": "set_paragraph_props", "path": "/body/p[2]",
            "indent": { "first_line_twips": 700 }, "spacing": { "before_twips": 500 } }),
        json!({ "op": "set_page_setup", "margin_left_twips": 3000 }),
    ];
    for look in looks {
        let look = serde_json::from_value(look).unwrap();
        let docx = DocxDocument::from_bytes(files.last().unwrap().clone(), Default::default());
        let made = docx
            .unwrap()
            .apply_edits_bytes(&[look], &Default::default());
        files.push(made.unwrap().0);
    }
    for view in [Cmd::ViewPaginated, Cmd::ViewContinuous] {
        fs::write(&path, &files[0]).unwrap();
        let mut app = canvas(&path);
        app.dispatch_command(view);
        for (nth, file) in files.iter().enumerate().skip(1) {
            app.vt.scroll_y_px = 0;
            let old = app.paint().to_vec();
            fs::write(&path, file).unwrap();
            assert!(app.reload_file());
            // Only pages have margins.
            let same = view == Cmd::ViewContinuous && nth + 1 == files.len();
            assert!(
                nth < plain || same || old != app.paint(),
                "{view:?}, version {nth} looks different"
            );
            let mut fresh = canvas(&path);
            fresh.dispatch_command(view);
            fresh.set_zoom_mode(app.zoom_mode);
            for y in (0..6000).step_by(750) {
                (app.vt.scroll_y_px, fresh.vt.scroll_y_px) = (y, y);
                assert!(
                    app.paint() == fresh.paint(),
                    "{view:?}, version {nth} at {y}"
                );
            }
            app.vt.scroll_y_px = 0;
        }
    }
}

#[test]
fn opening_a_file_again_shows_it_with_the_markup_it_reports() {
    let dir = tempfile::tempdir().unwrap();
    let path = review_fixture(&dir);
    for view in [Cmd::ViewPaginated, Cmd::ViewContinuous] {
        for markup in [Cmd::OriginalMarkup, Cmd::AllMarkup, Cmd::NoMarkup] {
            let mut app = canvas(&path);
            app.dispatch_command(view);
            app.dispatch_command(markup);
            let other = app.paint().to_vec();
            // A reload keeps the markup, and opening goes back to the first one.
            assert!(app.reload_file());
            assert!(app.paint() == other, "{view:?}, {markup:?}: reloaded");
            app.prompt = Some(Prompt::OpenConfirm(path.clone()));
            app.key(KeyCode::Char('y'), NONE);
            assert!(app.status.starts_with("Opened"), "{}", app.status);
            let mut fresh = canvas(&path);
            assert_eq!(app.doc.markup, fresh.doc.markup);
            fresh.dispatch_command(view);
            fresh.set_zoom_mode(app.zoom_mode);
            fresh.vt.scroll_y_px = app.vt.scroll_y_px;
            let shown = app.paint().to_vec();
            assert!(shown == fresh.paint(), "{view:?}, {markup:?}: opened");
            assert!(markup != Cmd::OriginalMarkup || shown != other);
        }
    }
}

// ---------------------------------------------------------------- MCP

/// One tool call over stdio, or over HTTP `/mcp`, and the length of its text.
fn call(root: &Path, limit: Option<usize>, http: bool, tool: &str, args: Value) -> (Value, usize) {
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": tool, "arguments": args }
    })
    .to_string();
    let scope = PathScope::new(Some(root)).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let reply: Value = runtime.block_on(async {
        if http {
            let post = Request::post("/mcp")
                .header("content-type", "application/json")
                .body(Body::from(request))
                .unwrap();
            let response = serve::build_router(scope, false).oneshot(post).await;
            let body = response.unwrap().into_body().collect().await.unwrap();
            serde_json::from_slice(&body.to_bytes()).unwrap()
        } else {
            let config = mcp::config_with(false, limit);
            let handler = DocxMcp::new(scope).with_max_output_chars(config.max_output_chars);
            let reply = handle_json_line(&request, &config, &handler).await;
            serde_json::from_str(&reply.unwrap()).unwrap()
        }
    });
    let text = reply["result"]["content"][0]["text"].as_str();
    let chars = text.map_or(0, |t| t.chars().count());
    (reply, chars)
}

#[test]
fn mcp_inspect_returns_the_selection_and_cuts_only_its_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(
        &dir,
        "a.docx",
        &format!("{}\n\n", "가 \"quoted\" text ".repeat(36)).repeat(70),
    );
    let ask = json!({ "op": "selection", "path": "a.docx" });
    let (none, _) = call(dir.path(), None, false, "docx_inspect", ask.clone());
    assert_eq!(none["result"]["isError"], true);
    let message = none["result"]["structuredContent"]["error"]["message"].clone();
    let message = message.as_str().unwrap();
    assert!(
        message.starts_with("no_active_studio") && !message.contains('\n'),
        "{message}"
    );

    let (mut app, mut live) = (canvas(&path), live());
    app.key(KeyCode::Char('a'), CTRL);
    live.tick(&mut app);
    let whole = selection(&path);
    for (limit, http) in [(Some(6_000), false), (None, false), (None, true)] {
        let (reply, chars) = call(dir.path(), limit, http, "docx_inspect", ask.clone());
        let got = &reply["result"]["structuredContent"];
        let most = limit.unwrap_or(32_000);
        assert!(chars <= most && chars + 6 > most, "{chars} of {most}");
        assert_eq!(got["selection"]["ranges"], whole["selection"]["ranges"]);
        let preview = got["selection"]["text_preview"].as_str().unwrap();
        assert!(preview.ends_with('…'));
        let full = whole["selection"]["text_preview"].as_str().unwrap();
        assert!(full.starts_with(preview.trim_end_matches('…')));
        assert!(got.get("truncated").is_none(), "{got}");
    }

    for (tool, args) in [
        (
            "docx_inspect",
            json!({ "op": "selection", "path": "../a.docx" }),
        ),
        (
            "docx_edit",
            json!({ "path": "../a.docx", "ops": [{ "op": "goto", "params": { "target": "/body/p[1]" } }] }),
        ),
    ] {
        let (outside, _) = call(dir.path(), None, false, tool, args);
        assert!(outside.to_string().contains("outside"), "{outside}");
    }
}

#[test]
fn mcp_edit_moves_the_cursor_alone_and_never_when_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, "a.docx", BODY);
    let (mut app, mut live) = (canvas(&path), live());
    live.tick(&mut app);
    let before = (
        fs::read(&path).unwrap(),
        fs::metadata(&path).unwrap().modified().unwrap(),
    );
    let go = |target: &str| json!({ "op": "goto", "params": { "target": target } });
    let mut edit = |ops: Value, http: bool| {
        let root = Arc::new(dir.path().to_path_buf());
        let args = json!({ "path": "a.docx", "ops": ops });
        let call = thread::spawn(move || call(&root, None, http, "docx_edit", args).0);
        while !call.is_finished() {
            thread::sleep(Duration::from_millis(5));
            live.tick(&mut app);
        }
        let focus = app.focus();
        (call.join().unwrap(), app.doc.para_at(focus).unwrap().text())
    };
    for (target, text, http) in [("/body/p[2]", "two", false), ("/body/p[3]", "last", true)] {
        let (moved, at) = edit(json!([go(target)]), http);
        assert_eq!(moved["result"]["structuredContent"]["target"], target);
        assert_eq!(at, text);
    }
    let (missing, _) = edit(json!([go("/body/p[9]")]), false);
    assert!(missing.to_string().contains("not_found"), "{missing}");
    let delete = json!({ "op": "delete_block", "params": { "target": "/body/p[1]" } });
    let (mixed, at) = edit(json!([go("/body/p[1]"), delete]), false);
    assert!(mixed.to_string().contains("must be the only item"));
    assert_eq!(at, "last");
    let after = (
        fs::read(&path).unwrap(),
        fs::metadata(&path).unwrap().modified().unwrap(),
    );
    assert!(before == after, "goto writes nothing");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let handler = DocxMcp::new(PathScope::default());
    let ask = |method: &str, params: Value| {
        let line = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let config = mcp::config(true);
        let line = line.to_string();
        let reply = handle_json_line(&line, &config, &handler);
        runtime.block_on(reply).unwrap()
    };
    let list = ask("tools/list", json!({}));
    assert!(
        list.contains("\"selection\"") && !list.contains("goto"),
        "{list}"
    );
    let args = json!({ "path": path, "ops": [go("/body/p[1]")] });
    let refused = ask(
        "tools/call",
        json!({ "name": "docx_edit", "arguments": args }),
    );
    assert!(refused.contains("read-only"), "{refused}");
}
