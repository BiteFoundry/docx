//! The command palette (`Ctrl+Shift+P` / `F9`), which replays the shortcut of the picked command,
//! and a file that another program changes on disk: the banner, the reload (`F10`) and the
//! question before `Ctrl+S` writes over it. Driven through a headless `CanvasApp`.

use std::fs;
use std::path::{Path, PathBuf};

use bitefoundry_docx::DocxDocument;
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use docx_cli::canvas::picker::{filter_commands, PalettePicker, COMMANDS};
use docx_cli::canvas::{CanvasApp, CanvasLaunch, Panel, Prompt};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const BANNER: &str = "File changed on disk — F10 reload │ ";

fn launch(doc: DocxDocument, path: Option<PathBuf>) -> CanvasApp {
    let launch = CanvasLaunch {
        path,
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
    CanvasApp::new(doc, launch, (110, 32))
}

fn blank() -> CanvasApp {
    launch(DocxDocument::create_blank().unwrap(), None)
}

fn press(app: &mut CanvasApp, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, modifiers));
}

fn type_str(app: &mut CanvasApp, text: &str) {
    for ch in text.chars() {
        press(app, KeyCode::Char(ch), NONE);
    }
}

fn text(app: &CanvasApp) -> String {
    let paras = (0..app.doc.blocks.len()).filter_map(|i| app.doc.para(i));
    paras.map(|p| p.text()).collect::<Vec<_>>().join("\n")
}

fn palette_open(app: &CanvasApp) -> bool {
    matches!(app.panel, Some(Panel::Palette(_)))
}

/// Opens the palette, types `query` and picks the first match.
fn run_command(app: &mut CanvasApp, query: &str) {
    press(app, KeyCode::F(9), NONE);
    type_str(app, query);
    press(app, KeyCode::Enter, NONE);
    assert_eq!(app.panel, None, "picking closes the palette");
}

fn titles(query: &str) -> Vec<&'static str> {
    filter_commands(query).iter().map(|e| e.title).collect()
}

/// A document saved as `mine`, open in the canvas, and its file.
fn saved(dir: &Path) -> (CanvasApp, PathBuf) {
    let mut app = blank();
    type_str(&mut app, "mine");
    let path = dir.join("shared.docx");
    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    (app, path)
}

/// Another program types `agent ` at the start of the file and saves it; returns the new bytes.
fn change_on_disk(path: &Path) -> Vec<u8> {
    let mut other = launch(DocxDocument::open(path).unwrap(), Some(path.to_path_buf()));
    type_str(&mut other, "agent ");
    other.save(path.to_path_buf());
    assert_eq!(other.status, "Saved");
    fs::read(path).unwrap()
}

#[test]
fn f9_and_ctrl_shift_p_open_the_palette_and_ctrl_p_still_exports() {
    let mut app = blank();
    press(&mut app, KeyCode::F(9), NONE);
    assert!(palette_open(&app));
    press(&mut app, KeyCode::F(9), NONE);
    assert_eq!(app.panel, None);

    press(&mut app, KeyCode::Char('p'), CTRL | KeyModifiers::SHIFT);
    assert!(palette_open(&app));
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(app.panel, None);

    press(&mut app, KeyCode::Char('p'), CTRL);
    assert!(matches!(app.prompt, Some(Prompt::ExportPdf(_))));
    assert_eq!(app.panel, None);
}

/// The Kitty keyboard protocol sends the shifted letter and no Shift modifier.
#[cfg(unix)]
#[test]
fn kitty_ctrl_shift_p_opens_the_palette() {
    let mut app = blank();
    press(&mut app, KeyCode::Char('P'), CTRL);
    assert!(palette_open(&app));
    assert_eq!(app.prompt, None);
}

#[test]
fn commands_are_found_by_english_and_korean_words() {
    assert_eq!(titles("").len(), COMMANDS.len());
    assert_eq!(titles("수식"), ["Equation"]);
    assert_eq!(titles("DARK"), ["Dark Paper"]);
    assert_eq!(titles("워터"), ["Watermark"]);
    assert_eq!(titles("다크"), ["Dark Paper"]);
    assert_eq!(titles("다시불러오기"), ["Reload from disk"]);
    assert_eq!(titles("표")[0], "Table");
    // Every word has to match, in any order, and a shortcut is searched too.
    assert_eq!(titles("설정 page"), ["Page Setup"]);
    assert_eq!(titles("ctrl+shift+x"), ["Strikethrough"]);
    assert!(titles("page nothing-like-this").is_empty());
}

#[test]
fn a_picked_command_replays_its_shortcut() {
    let mut app = blank();
    run_command(&mut app, "dark");
    assert!(app.dark_paper);
    assert_eq!(app.status, "Dark paper: on");

    run_command(&mut app, "워터");
    assert!(matches!(
        app.form_dialog.as_ref().map(|d| d.kind),
        Some(docx_cli::canvas::dialog::DialogKind::Watermark)
    ));
    press(&mut app, KeyCode::Esc, NONE);

    // A paste goes into the filter, and Down moves the picked row.
    press(&mut app, KeyCode::F(9), NONE);
    app.handle_event(Event::Paste("zoom".to_string()));
    let typed = PalettePicker {
        query: "zoom".to_string(),
        selected: 0,
    };
    assert_eq!(app.panel, Some(Panel::Palette(typed)));
    press(&mut app, KeyCode::Down, NONE);
    press(&mut app, KeyCode::Down, NONE);
    assert!(docx_cli::canvas::picker::palette_matches("zoom").len() > 3);
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.status, "Zoom: 100%", "the third zoom command");

    // Pick the first filtered command from the centered palette.
    press(&mut app, KeyCode::F(9), NONE);
    type_str(&mut app, "invis");
    app.chrome();
    let (r, index) = app.chrome_summary().palette.as_ref().unwrap().item_hits[0];
    assert_eq!(index, 0);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: r.x,
        row: r.y,
        modifiers: NONE,
    });
    assert_eq!(app.panel, None);
    assert!(app.show_invisibles);
}

#[test]
fn a_change_on_disk_is_reported_once_and_its_banner_stays() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = saved(dir.path());
    assert!(!app.disk_changed(), "its own save is not a change");
    assert!(!app.status_text().contains(BANNER));

    change_on_disk(&path);
    assert!(app.disk_changed());
    assert!(app.external_change);
    assert!(app.status_text().contains(BANNER));
    assert!(
        !app.disk_changed(),
        "an idle second after it repaints nothing"
    );

    // What is said next does not take the banner away.
    press(&mut app, KeyCode::Char('d'), ALT);
    let status = app.status_text();
    assert!(
        status.contains(BANNER) && status.contains("Dark paper: on"),
        "{status}"
    );

    // A file that cannot be read for a moment is not a change.
    fs::remove_file(&path).unwrap();
    assert!(!app.disk_changed());
}

#[test]
fn f10_reloads_a_clean_document_and_keeps_the_view() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = saved(dir.path());
    press(&mut app, KeyCode::Char('d'), ALT);
    change_on_disk(&path);
    assert!(app.disk_changed());

    press(&mut app, KeyCode::F(10), NONE);
    assert_eq!(text(&app), "agent mine");
    assert_eq!(app.status, "Reloaded from disk");
    assert!(!app.external_change);
    assert!(!app.status_text().contains(BANNER));
    assert!(!app.dirty());
    assert!(app.dark_paper);
    assert!(!app.disk_changed());

    // The palette entry is the same key.
    change_on_disk(&path);
    run_command(&mut app, "reload");
    assert_eq!(text(&app), "agent agent mine");

    // A file that does not open leaves the document as it is.
    fs::write(&path, b"not a docx").unwrap();
    press(&mut app, KeyCode::F(10), NONE);
    assert!(app.status.starts_with("Reload failed: "), "{}", app.status);
    assert_eq!(text(&app), "agent agent mine");
}

#[test]
fn f10_asks_before_it_drops_unsaved_edits() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = saved(dir.path());
    change_on_disk(&path);
    type_str(&mut app, "!");
    assert!(app.dirty());

    press(&mut app, KeyCode::F(10), NONE);
    assert_eq!(app.prompt, Some(Prompt::ReloadConfirm));
    assert!(app.status_text().contains("press y to reload from disk"));
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(app.prompt, None);
    assert_eq!(text(&app), "mine!");

    press(&mut app, KeyCode::F(10), NONE);
    press(&mut app, KeyCode::Char('n'), NONE);
    assert_eq!(
        (app.prompt.clone(), text(&app)),
        (None, "mine!".to_string())
    );

    press(&mut app, KeyCode::F(10), NONE);
    press(&mut app, KeyCode::Char('y'), NONE);
    assert_eq!(text(&app), "agent mine");
    assert!(!app.dirty());
}

#[test]
fn ctrl_s_asks_before_it_writes_over_a_change_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = saved(dir.path());
    let theirs = change_on_disk(&path);
    type_str(&mut app, "!");

    // No idle second has passed: the save looks at the file itself.
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.prompt, Some(Prompt::OverwriteExternal));
    assert!(app
        .status_text()
        .contains("o overwrite, F10 reload, Esc cancel"));
    assert_eq!(fs::read(&path).unwrap(), theirs);

    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(app.prompt, None);
    assert!(app.external_change && app.dirty());
    assert_eq!(fs::read(&path).unwrap(), theirs);

    // `F10` in the prompt goes on to the reload, which asks about the unsaved edits.
    press(&mut app, KeyCode::Char('s'), CTRL);
    press(&mut app, KeyCode::F(10), NONE);
    assert_eq!(app.prompt, Some(Prompt::ReloadConfirm));
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(fs::read(&path).unwrap(), theirs);

    press(&mut app, KeyCode::Char('s'), CTRL);
    press(&mut app, KeyCode::Char('o'), NONE);
    assert_eq!(app.status, "Saved");
    assert!(!app.external_change && !app.dirty());
    assert!(!app.disk_changed());
    assert_ne!(fs::read(&path).unwrap(), theirs);
    let on_disk = launch(DocxDocument::open(&path).unwrap(), None);
    assert_eq!(text(&on_disk), "mine!");

    // With nothing changed on disk a save asks nothing.
    type_str(&mut app, "?");
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!((app.prompt.clone(), app.status.as_str()), (None, "Saved"));
}

#[test]
fn saving_from_the_quit_prompt_asks_too() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = saved(dir.path());
    let theirs = change_on_disk(&path);
    type_str(&mut app, "!");

    press(&mut app, KeyCode::Char('q'), CTRL);
    press(&mut app, KeyCode::Char('s'), NONE);
    assert_eq!(app.prompt, Some(Prompt::OverwriteExternal));
    assert_eq!(app.exit, None);
    assert_eq!(fs::read(&path).unwrap(), theirs);
    press(&mut app, KeyCode::Char('o'), NONE);
    assert!(app.exit.is_some());
    assert_ne!(fs::read(&path).unwrap(), theirs);
}
