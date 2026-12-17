//! Drive the text event loop and the real viewer without a terminal.
use bitefoundry_docx::{DocxDocument, OpcConfig};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use bitefoundry_tui_chrome::terminal::PasteBurstDetector;
use crossterm::event::{
    Event, KeyCode::*, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind::*,
};
use docx_cli::{md_import::parse_markdown, tui::App};
use ratatui::{backend::TestBackend, buffer::Buffer, Terminal};

fn app(md: &str) -> App {
    let bytes = DocxDocument::from_markdown_doc_bytes(&parse_markdown(md)).unwrap();
    let doc = DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap();
    App::from_doc(
        "test".into(),
        doc,
        SemanticStyles::new(editorial_dark()),
        true,
        false,
    )
}

fn draw(a: &mut App, w: u16, h: u16) -> Buffer {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| a.draw(f)).unwrap();
    t.backend().buffer().clone()
}

fn screen(a: &mut App) -> String {
    draw(a, 90, 8).content.iter().map(|c| c.symbol()).collect()
}

fn key(code: crossterm::event::KeyCode) -> Event {
    Event::Key(code.into())
}

fn mouse(kind: crossterm::event::MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn feed(a: &mut App, events: impl IntoIterator<Item = Event>) {
    let mut burst = PasteBurstDetector::new();
    for event in events {
        a.dispatch_unframed(&mut burst, Some(event));
    }
    a.dispatch_unframed(&mut burst, None);
}

#[test]
fn split_conpty_paste_keeps_newlines_tabs_altgr_and_command_letters() {
    let mut a = app("first\n\nsecond");
    let mut burst = PasteBurstDetector::new();
    for e in [key(Char('e')), key(Char('한')), key(Tab), key(Enter)] {
        a.dispatch_unframed(&mut burst, Some(e));
    }
    // A new read, with no quiet interval between packets.
    assert_eq!(burst.len(), 3);
    let release = KeyEvent::new_with_kind(Enter, KeyModifiers::NONE, KeyEventKind::Release);
    let repeat = KeyEvent::new_with_kind(Char('d'), KeyModifiers::NONE, KeyEventKind::Repeat);
    let altgr = KeyEvent::new(Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT);
    for e in [
        Event::Key(release),
        Event::Key(repeat),
        Event::Key(altgr),
        key(Enter),
        key(Char('d')),
    ] {
        a.dispatch_unframed(&mut burst, Some(e));
    }
    a.dispatch_unframed(&mut burst, None);
    assert_eq!(a.prompt_text().as_deref(), Some("first한\t\nd@\nd"));
    assert!(!a.is_dirty());
    feed(&mut a, [key(Enter)]);
    assert!(a.is_dirty() && a.prompt_text().is_none());
    assert_eq!(a.doc().outline().paragraph_count, 2);
    feed(&mut a, [key(Char('e'))]);
    assert_eq!(a.prompt_text().as_deref(), Some("first한\t\nd@\nd"));
}

#[test]
fn enter_and_d_only_become_commands_after_a_quiet_interval() {
    let mut a = app("first\n\nsecond");
    feed(&mut a, [key(Char('e')), key(Enter), key(Char('d'))]);
    assert_eq!(a.prompt_text().as_deref(), Some("first\nd"));
    assert!(!a.is_dirty());
    feed(&mut a, [key(Enter)]);
    assert!(a.prompt_text().is_none());
    assert_eq!(a.doc().outline().paragraph_count, 2);
    feed(&mut a, [key(Char('d'))]);
    assert_eq!(a.doc().outline().paragraph_count, 1);
    assert!(screen(&mut a).contains("second"));
}

#[test]
fn rapid_typing_and_non_candidates_replay_in_order() {
    let mut a = app(&"word\n\n".repeat(20));
    screen(&mut a);
    feed(
        &mut a,
        [
            key(Char('e')),
            key(F(2)),
            key(Char('r')),
            key(Char('k')),
            key(Tab),
            Event::Resize(90, 8),
            key(F(2)),
            key(Char('a')),
            key(Left),
            Event::Paste("A\tB\r\nd".into()),
            key(Char('z')),
        ],
    );
    assert_eq!(a.prompt_text().as_deref(), Some("word가\tA\tB\ndza"));
    feed(&mut a, [key(Enter), Event::Mouse(mouse(ScrollDown, 2, 2))]);
    assert_eq!(a.state.scroll, 3);
    assert!(a.prompt_text().is_none());
    feed(&mut a, [key(Char('q')), key(Char('q'))]);
    assert!(a.quit);
}

#[test]
fn filename_uses_only_first_line_and_lone_tab_is_a_key() {
    let mut a = app("hello");
    a.handle_key(KeyEvent::new(Char('s'), KeyModifiers::CONTROL));
    feed(&mut a, [key(Tab)]);
    assert_eq!(a.prompt_text().as_deref(), Some(""));
    feed(
        &mut a,
        [
            key(Char('가')),
            key(Enter),
            key(Char('d')),
            Event::Paste(".docx\nignored".into()),
        ],
    );
    assert_eq!(a.prompt_text().as_deref(), Some("가.docx"));
}

#[test]
fn scroll_selects_rendered_paragraph_before_edit_or_delete() {
    let mut a = app(&(1..=18).map(|i| format!("row{i}\n\n")).collect::<String>());
    screen(&mut a);
    for (code, n) in [
        (PageDown, 4),
        (PageDown, 6),
        (PageUp, 4),
        (Home, 1),
        (End, 18),
        (Char('g'), 1),
        (Char('G'), 18),
    ] {
        a.handle_key(code.into());
        let buf = draw(&mut a, 90, 8);
        // Top-level paragraphs have a blank separator line.
        let y = (1 + (n - 1) * 2 - a.state.scroll) as u16;
        assert_eq!(
            buf[(0, y)].bg,
            editorial_dark().selection_style().bg.unwrap()
        );
        a.handle_key(Char('e').into());
        assert_eq!(a.prompt_text(), Some(format!("row{n}")));
        a.handle_key(Esc.into());
    }
    a.handle_key(Char('d').into());
    let text = screen(&mut a);
    assert!(text.contains("row17") && !text.contains("row18"));
    a.handle_key(Home.into());
    screen(&mut a);
    a.handle_key(PageDown.into());
    screen(&mut a);
    a.handle_key(Char('d').into());
    let text = screen(&mut a);
    assert!(!text.contains("row4") && text.contains("row5"));
}

#[test]
fn wrapped_paragraph_stays_at_the_end_across_redraws() {
    let long = "wrap ".repeat(150) + "tail";
    let mut a = app(&format!("start\n\n{long}"));
    screen(&mut a);
    a.handle_key(End.into());
    for _ in 0..2 {
        draw(&mut a, 32, 6);
        assert_eq!(a.state.scroll, a.state.total_lines - 4);
        assert!(a.state.scroll > 1);
    }
    a.handle_key(Char('e').into());
    assert_eq!(a.prompt_text(), Some(long));
}

#[test]
fn end_selects_last_cell_above_table_border() {
    let mut a = app("start\n\n|A|B|\n|---|---|\n|C|D|\n|E|last|");
    draw(&mut a, 40, 5);
    // Remove the empty trailing paragraph added by Markdown import.
    a.handle_key(End.into());
    draw(&mut a, 40, 5);
    assert_eq!(a.cursor_path(), Some("/body/p[2]"));
    a.handle_key(Char('d').into());
    a.handle_key(Char('G').into());
    draw(&mut a, 40, 5);
    assert_eq!(a.cursor_path(), Some("/body/tbl[1]/tr[3]/tc[2]/p[1]"));
    a.handle_key(Char('e').into());
    assert_eq!(a.prompt_text().as_deref(), Some("last"));
}

#[test]
fn appendix_only_view_blocks_offscreen_edits() {
    let mut a = app(&format!("body[^1]\n\n[^1]: {}", "notes ".repeat(200)));
    screen(&mut a);
    a.handle_key(End.into());
    assert!(screen(&mut a).contains("notes"));
    assert_eq!(a.cursor_path(), None);
    for code in [Char('e'), Char('d'), Enter] {
        a.handle_key(code.into());
        assert!(screen(&mut a).contains("No editable paragraph in view"));
        assert!(!a.is_dirty() && a.prompt_text().is_none());
    }
}

#[test]
fn search_jumps_select_the_match_and_the_wheel_moves_the_cursor_with_the_view() {
    let body: String = (0..30).map(|i| format!("para{i}\n\n")).collect();
    let mut a = app(&format!("{body}needle"));
    screen(&mut a);
    a.handle_key(Char('/').into());
    for ch in "needle".chars() {
        a.handle_key(Char(ch).into());
    }
    screen(&mut a);
    a.handle_key(Enter.into());
    screen(&mut a);
    let needle = a.cursor_path().unwrap().to_owned();
    a.handle_key(Char('e').into());
    assert_eq!(a.prompt_text().as_deref(), Some("needle"));
    a.handle_key(Esc.into());
    // Wheeled away from the match, `d` would act on a paragraph in view, not on the match.
    for _ in 0..5 {
        a.handle_mouse(mouse(ScrollUp, 40, 3));
    }
    screen(&mut a);
    let cursor = a.cursor_path().unwrap().to_owned();
    assert_ne!(cursor, needle);
    a.handle_key(Char('e').into());
    assert!(a.prompt_text().unwrap().starts_with("para"));
    a.handle_key(Esc.into());
    a.handle_key(Char('n').into());
    assert_eq!(a.cursor_path(), Some(needle.as_str()));
}

#[test]
fn drawer_wheel_and_paging_follow_resized_inner_rect() {
    let mut a = app(&(0..12)
        .map(|i| format!("# title{i}\n\n"))
        .collect::<String>());
    a.handle_key(Char('o').into());
    screen(&mut a);
    a.handle_mouse(mouse(ScrollDown, 3, 2));
    assert_eq!(a.selected, 3);
    for (code, n) in [(PageDown, 8), (End, 11), (PageUp, 6), (Home, 0)] {
        a.handle_key(code.into());
        assert_eq!(a.selected, n);
        assert!(screen(&mut a).contains(&format!("title{n}")));
        assert_eq!(a.state.scroll, 0);
    }
    draw(&mut a, 40, 5);
    for (x, y) in [(3, 4), (19, 2), (22, 2)] {
        a.handle_mouse(mouse(ScrollDown, x, y));
        assert_eq!(a.selected, 0);
    }
    let scroll = a.state.scroll;
    a.handle_mouse(mouse(ScrollDown, 3, 2));
    let buf = draw(&mut a, 40, 5);
    let row: String = (0..19).map(|x| buf[(x, 3)].symbol()).collect();
    assert!(row.contains("title3"), "{row}");
    a.handle_mouse(mouse(ScrollUp, 3, 2));
    assert_eq!((a.selected, a.state.scroll), (0, scroll));
}

#[test]
fn wheel_clamps_empty_and_short_drawers_and_respects_inspector() {
    let mut a = app("# first\n\n# second");
    for (drawer, last) in [('c', 0), ('o', 1)] {
        a.handle_key(Char(drawer).into());
        screen(&mut a);
        a.handle_mouse(mouse(ScrollDown, 2, 2));
        assert_eq!(a.selected, last);
    }
    a.handle_key(Char('I').into());
    draw(&mut a, 90, 18);
    a.handle_mouse(mouse(ScrollUp, 2, 15));
    assert_eq!(a.selected, 1);
    a.handle_mouse(mouse(ScrollUp, 2, 2));
    assert_eq!(a.selected, 0);
}

#[test]
fn dirty_escape_disarms_quit_and_explains_both_choices() {
    let mut a = app("one\n\ntwo");
    a.handle_key(Char('d').into());
    for _ in 0..2 {
        a.handle_key(Esc.into());
        assert!(screen(&mut a).contains("Unsaved edits: Ctrl+S saves, press q twice to discard"));
        a.handle_key(Char('q').into());
        assert!(!a.quit && screen(&mut a).contains("q again discards"));
    }
    a.handle_key(Char('q').into());
    assert!(a.quit);
}
