//! Wave 2A Studio UX: a drag a dialog interrupts, unframed paste bursts, the colour and theme
//! cards, the prompt caret, and a Save As that never follows a link or replaces a file unasked.

use super::v0172_p0::{edited, frame, key, launch};
use super::*;
use std::fs;

fn blank() -> CanvasApp {
    launch(DocxDocument::create_blank().unwrap(), vec![], false)
}

fn click(a: &mut CanvasApp, kind: MouseEventKind, (column, row): (u16, u16)) {
    a.handle_mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
}

fn field(a: &mut CanvasApp) -> String {
    a.prompt.as_mut().and_then(Prompt::field).cloned().unwrap()
}

#[test]
fn a_dialog_that_opens_mid_drag_ends_the_drag_without_painting() {
    let mut a = blank();
    a.dispatch_command(Cmd::FormatPainter);
    a.dragging = true;
    a.prompt = Some(Prompt::Quit);
    click(&mut a, MouseEventKind::Up(MouseButton::Left), (10, 10));
    assert!(!a.dragging && a.pointer_event.is_none());
    assert!(a.format_painter.is_some() && a.prompt.is_some());
    // With no dialog in the way the same release paints and lets the painter go.
    a.prompt = None;
    a.dragging = true;
    click(&mut a, MouseEventKind::Up(MouseButton::Left), (10, 10));
    assert!(!a.dragging && a.format_painter.is_none());
}

#[test]
fn an_unframed_burst_into_a_prompt_pastes_instead_of_submitting() {
    let mut a = blank();
    a.prompt = Some(Prompt::SaveAs(String::new()));
    let mut burst = terminal::PasteBurstDetector::new();
    for code in [KeyCode::Char('a'), KeyCode::Enter, KeyCode::Char('b')] {
        a.dispatch_unframed(&mut burst, Some(Event::Key(code.into())));
    }
    assert!(!burst.is_empty() && field(&mut a).is_empty());
    a.dispatch_unframed(&mut burst, None);
    assert!(burst.is_empty() && field(&mut a) == "a");
    // Typing into the page is not held back.
    a.prompt = None;
    a.dispatch_unframed(&mut burst, Some(Event::Key(KeyCode::Char('x').into())));
    assert!(burst.is_empty());
}

#[test]
fn colour_cards_mark_the_colour_they_change() {
    let page = DocEdit::SetPageDecorations {
        section_index: None,
        page_borders: PropChange::Keep,
        page_background: PropChange::Set("FF0000".into()),
        vertical_align: PropChange::Keep,
        line_numbering: PropChange::Keep,
    };
    let doc = edited(&DocxDocument::create_blank().unwrap(), &[page], false);
    let mut a = launch(doc, vec![], false);
    let current = |a: &CanvasApp| match a.popover.as_ref().map(|p| &p.kind) {
        Some(popover::PopoverKind::ColorSwatch { current_hex, .. }) => current_hex.clone(),
        _ => panic!("no colour card"),
    };
    a.dispatch_command(Cmd::PageColor);
    assert_eq!(current(&a).as_deref(), Some("FF0000"));
    key(&mut a, KeyCode::Esc, KeyModifiers::NONE);
    a.style.shading = Some("00FF00".into());
    a.dispatch_command(Cmd::TextShading);
    assert_eq!(current(&a).as_deref(), Some("00FF00"));
}

#[test]
fn the_theme_card_filters_on_a_click_and_a_backdrop_click_cancels() {
    let mut a = blank();
    a.dispatch_command(Cmd::Theme);
    frame(&mut a);
    let filter = a.theme_filter_rect;
    assert!(!filter.is_empty());
    click(
        &mut a,
        MouseEventKind::Down(MouseButton::Left),
        (filter.x + 1, filter.y),
    );
    assert!(a.theme_picker.as_ref().unwrap().filter_active);
    a.paste("zzzz");
    assert!(a.theme_picker.as_ref().unwrap().filtered.is_empty());
    // One click outside closes it, filter and all.
    click(&mut a, MouseEventKind::Down(MouseButton::Left), (0, 0));
    assert!(a.theme_picker.is_none());
}

#[test]
fn the_prompt_caret_moves_and_starts_at_the_end_when_a_prompt_opens() {
    let mut a = blank();
    key(&mut a, KeyCode::Char('s'), KeyModifiers::CONTROL);
    for c in "bc".chars() {
        key(&mut a, KeyCode::Char(c), KeyModifiers::NONE);
    }
    key(&mut a, KeyCode::Home, KeyModifiers::NONE);
    key(&mut a, KeyCode::Char('a'), KeyModifiers::NONE);
    key(&mut a, KeyCode::Delete, KeyModifiers::NONE);
    key(&mut a, KeyCode::End, KeyModifiers::NONE);
    key(&mut a, KeyCode::Left, KeyModifiers::NONE);
    key(&mut a, KeyCode::Char('d'), KeyModifiers::NONE);
    assert_eq!(field(&mut a), "adc");
    key(&mut a, KeyCode::Esc, KeyModifiers::NONE);
    a.prompt = Some(Prompt::SaveAs("name".into()));
    key(&mut a, KeyCode::Char('s'), KeyModifiers::NONE);
    assert_eq!(field(&mut a), "names");
}

fn save_as(a: &mut CanvasApp, path: &Path) {
    a.prompt = Some(Prompt::SaveAs(path.display().to_string()));
    key(a, KeyCode::Enter, KeyModifiers::NONE);
}

#[test]
fn save_as_refuses_links_asks_before_replacing_and_creates_only_new_files() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = blank();
    let new = dir.path().join("new.docx");
    save_as(&mut a, &new);
    assert!(a.prompt.is_none() && new.is_file() && a.path.as_deref() == Some(new.as_path()));
    // The document's own file is saved in place, with nothing to confirm.
    save_as(&mut a, &new);
    assert!(a.prompt.is_none() && a.status == "Saved");
    let other = dir.path().join("other.docx");
    fs::write(&other, b"keep").unwrap();
    save_as(&mut a, &other);
    assert!(matches!(a.prompt, Some(Prompt::OverwriteSaveAs(_))));
    key(&mut a, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(fs::read(&other).unwrap(), b"keep");
    save_as(&mut a, &other);
    key(&mut a, KeyCode::Char('y'), KeyModifiers::NONE);
    assert!(a.prompt.is_none() && fs::read(&other).unwrap() != b"keep");
    // A link that points nowhere is refused, not offered for replacement.
    let link = dir.path().join("link.docx");
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path().join("gone"), &link).unwrap();
    #[cfg(windows)]
    {
        let gone = dir.path().join("gone");
        fs::create_dir(&gone).unwrap();
        let made = std::process::Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg("New-Item -ItemType Junction -Path $env:LINK -Target $env:REAL -ErrorAction Stop")
            .env("LINK", &link)
            .env("REAL", &gone)
            .output()
            .unwrap();
        assert!(made.status.success());
        fs::remove_dir(&gone).unwrap();
    }
    save_as(&mut a, &link);
    assert!(a.prompt.is_none() && a.status.contains("refusing linked path"));
    assert!(fs::symlink_metadata(&link).is_ok());
}
