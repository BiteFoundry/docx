//! v0.2.1 canvas editor: instant Hangul input, find and replace, live statistics, highlight,
//! super- and subscript, indent, line spacing and the track-changes switch.

use bitefoundry_docx::{DocEdit, DocxDocument, VertAlign};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use cosmic_text::SwashCache;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::chrome_contract::{ChromeHit, StatusControl};
use docx_cli::canvas::layout::diff_to_edits;
use docx_cli::canvas::picker::FontPicker;
use docx_cli::canvas::render::paint_canvas;
use docx_cli::canvas::{CanvasApp, CanvasLaunch, Focus, Panel};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
const YELLOW: [u8; 4] = [0xFE, 0xF0, 0x8A, 0xFF];

fn launch(hangul_mode: bool) -> CanvasApp {
    let launch = CanvasLaunch {
        path: None,
        author: "tester".to_string(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Sixel,
            cell_px: (10, 20),
            cell_px_exact: true,
        },
        pending_edits: Vec::new(),
        hangul_mode,
        dirty: false,
        view_state: None,
    };
    CanvasApp::new(DocxDocument::create_blank().unwrap(), launch, (110, 32))
}

fn press(app: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
}

fn type_str(app: &mut CanvasApp, text: &str) {
    for ch in text.chars() {
        press(app, KeyCode::Char(ch), NONE);
    }
}

fn alt(app: &mut CanvasApp, ch: char) {
    press(app, KeyCode::Char(ch), ALT);
}

fn click_cell(app: &mut CanvasApp, column: usize, row: u16) {
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row,
        modifiers: NONE,
    });
}

fn paint(app: &mut CanvasApp) -> Vec<u8> {
    let (vt, focus) = (app.vt, app.focus());
    let mut rgba = Vec::new();
    paint_canvas(
        &mut app.doc,
        &mut SwashCache::new(),
        &vt,
        focus,
        false,
        &mut rgba,
    );
    rgba
}

fn text_at(app: &CanvasApp, at: Focus) -> String {
    app.doc.para_at(at).expect("a paragraph").text()
}

/// A paragraph `foo bar foo` followed by a 2x3 table whose first cell holds `Foo`; the focus
/// is in that cell.
fn body_and_cell() -> (CanvasApp, Focus) {
    let mut app = launch(false);
    type_str(&mut app, "foo bar foo");
    alt(&mut app, 't');
    press(&mut app, KeyCode::Enter, NONE);
    type_str(&mut app, "Foo");
    let cell = Focus::Cell {
        block: 1,
        row: 0,
        col: 0,
        para: 0,
    };
    assert_eq!(app.focus(), cell);
    (app, cell)
}

#[test]
fn hangul_toggles_everywhere_and_composes_in_prompts_and_the_font_picker() {
    assert!(launch(true).hangul_mode, "--ko starts in Hangul mode");
    let mut app = launch(false);
    press(&mut app, KeyCode::Char(' '), SHIFT);
    assert!(app.hangul_mode);
    type_str(&mut app, "gks");
    assert_eq!(text_at(&app, Focus::Paragraph(0)), "한");
    press(&mut app, KeyCode::F(2), NONE);
    assert!(!app.hangul_mode);

    press(&mut app, KeyCode::Char('f'), CTRL);
    press(&mut app, KeyCode::Char(' '), SHIFT);
    assert!(app.hangul_mode);
    type_str(&mut app, "gksrmf");
    assert_eq!(app.find_bar.as_ref().unwrap().query, "한글");
    press(&mut app, KeyCode::Backspace, NONE);
    assert_eq!(app.find_bar.as_ref().unwrap().query, "한그");
    press(&mut app, KeyCode::Esc, NONE);

    press(&mut app, KeyCode::Char('h'), CTRL);
    press(&mut app, KeyCode::Char(' '), SHIFT);
    assert!(!app.hangul_mode);
    type_str(&mut app, "gks");
    press(&mut app, KeyCode::Tab, NONE);
    press(&mut app, KeyCode::Char(' '), SHIFT);
    type_str(&mut app, "rmf");
    let bar = app.find_bar.as_ref().unwrap();
    assert_eq!(
        (&*bar.query, &*bar.replacement, bar.in_replace),
        ("gks", "글", true)
    );
    app.chrome();
    let find = app.chrome_summary().find.as_ref().unwrap();
    let (x, y) = find.cursor.unwrap();
    assert_eq!(y, find.rect.y + 1);
    assert_eq!(app.find_bar.as_ref().unwrap().editor.cursor, Some((x, y)));
    assert!(find.rect.contains((x, y).into()));
    let doc = app
        .pixels()
        .region(docx_cli::canvas::pixel_compositor::RegionId::Doc);
    let pitch = app.vt.px_w as usize * app.vt.cell_h as usize * 4;
    for row in 0..2 {
        let band = row * pitch..(row + 1) * pitch;
        assert!(doc.present_rgba()[band.clone()] != doc.base_rgba[band]);
    }
    press(&mut app, KeyCode::Esc, NONE);

    press(&mut app, KeyCode::F(5), NONE);
    type_str(&mut app, "gks");
    let query = |app: &CanvasApp| match &app.panel {
        Some(Panel::Fonts(FontPicker { query, .. })) => query.clone(),
        other => panic!("the font picker is open: {other:?}"),
    };
    assert_eq!(query(&app), "한");
    press(&mut app, KeyCode::Char(' '), SHIFT);
    assert!(!app.hangul_mode);
    type_str(&mut app, "a");
    assert_eq!(query(&app), "한a");
    press(&mut app, KeyCode::Esc, NONE);

    app.chrome();
    let r = app
        .hits
        .find_rect(|h| *h == ChromeHit::Status(StatusControl::HangulToggle))
        .unwrap();
    assert!(app
        .chrome_summary()
        .bars
        .status
        .visible_labels
        .iter()
        .any(|s| s == "EN"));
    click_cell(&mut app, r.x as usize, r.y);
    assert!(app.hangul_mode);
    app.chrome();
    assert!(app
        .chrome_summary()
        .bars
        .status
        .visible_labels
        .iter()
        .any(|s| s == "한"));
    click_cell(&mut app, (r.right() - 1) as usize, r.y);
    assert!(!app.hangul_mode);

    // A syllable from the OS IME shows the tip once.
    type_str(&mut app, "한");
    assert_eq!(
        app.status,
        "Tip: F2 or Shift+Space for instant Hangul preview"
    );
    app.status = "later".to_string();
    type_str(&mut app, "글");
    assert_eq!(app.status, "later");
}

#[test]
fn ctrl_h_replaces_in_paragraphs_and_cells_and_replace_all_is_one_undo_step() {
    let (mut app, cell) = body_and_cell();
    let body = Focus::Paragraph(0);
    press(&mut app, KeyCode::Char('h'), CTRL);
    type_str(&mut app, "foo");
    press(&mut app, KeyCode::Tab, NONE);
    type_str(&mut app, "qux");

    // From the cell the search wraps round to the first match in the body.
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.focus(), body);
    assert_eq!(app.doc.para(0).unwrap().selection(), Some((0, 3)));
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(text_at(&app, body), "qux bar foo");
    assert_eq!(app.doc.para(0).unwrap().selection(), Some((8, 11)));

    alt(&mut app, 'a');
    assert_eq!(app.status, "Replaced 2 occurrences");
    assert_eq!(text_at(&app, body), "qux bar qux");
    assert_eq!(text_at(&app, cell), "qux");
    alt(&mut app, 'a');
    assert_eq!(app.status, "No match for \"foo\"");

    press(&mut app, KeyCode::Esc, NONE);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(text_at(&app, body), "qux bar foo");
    assert_eq!(text_at(&app, cell), "Foo");
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(text_at(&app, body), "qux bar qux");
    assert_eq!(text_at(&app, cell), "qux");

    // Ctrl+F starts at the caret, which the redo left in the cell, and wraps round the body.
    press(&mut app, KeyCode::Char('f'), CTRL);
    type_str(&mut app, "QUX");
    for expected in [(cell, 0), (body, 0), (body, 8), (cell, 0)] {
        press(&mut app, KeyCode::Enter, NONE);
        let start = app.doc.para_at(app.focus()).unwrap().selection().unwrap().0;
        assert_eq!((app.focus(), start), expected);
    }
}

#[test]
fn stats_count_body_and_cells_live_in_the_status_bar_and_the_panel() {
    let mut app = launch(false);
    type_str(&mut app, "한글 abc");
    press(&mut app, KeyCode::Enter, NONE);
    type_str(&mut app, "x y");
    alt(&mut app, 't');
    press(&mut app, KeyCode::Enter, NONE);
    type_str(&mut app, "셀");

    let stats = app.doc.stats();
    assert_eq!((stats.paragraphs, stats.tables, stats.words), (8, 1, 5));
    assert_eq!(
        (stats.chars_with_spaces, stats.chars_without_spaces),
        (10, 8)
    );
    assert_eq!(stats.hangul_chars, 3);
    app.chrome();
    let stats_hit = app
        .hits
        .find_rect(|h| *h == ChromeHit::Status(StatusControl::Stats))
        .unwrap();
    assert!(app
        .chrome_summary()
        .bars
        .status
        .visible_labels
        .iter()
        .any(|s| s == "5 words · 10 chars"));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stats.docx");
    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    assert_eq!(DocxDocument::open(&path).unwrap().stats(), stats);

    press(&mut app, KeyCode::Char('G'), CTRL | SHIFT);
    assert_eq!(app.panel, Some(Panel::Stats));
    let mut frame = Vec::new();
    app.emit_frame(&mut frame).unwrap();
    assert!(!frame.is_empty());
    let frame = app.chrome_summary().drawer.visible_items.join("\n");
    for line in [
        "Chars (incl. spaces): 10",
        "Chars (no spaces):    8",
        "Hangul chars:         3",
        "Words:                5",
        "Paragraphs:           8",
        "Tables:               1",
    ] {
        assert!(frame.contains(line), "{line}");
    }
    alt(&mut app, 'w');
    assert_eq!(app.panel, None);
    alt(&mut app, 'w');
    assert_eq!(app.panel, Some(Panel::Stats));
    press(&mut app, KeyCode::Esc, NONE);

    // The count on the status bar opens the panel; the rest of the bar does not.
    app.chrome();
    let other = app
        .hits
        .find_rect(|h| *h == ChromeHit::Status(StatusControl::FitWidth))
        .unwrap();
    click_cell(&mut app, other.x as usize, other.y);
    assert_eq!(app.panel, None);
    click_cell(&mut app, stats_hit.x as usize, stats_hit.y);
    assert_eq!(app.panel, Some(Panel::Stats));
}

#[test]
fn highlight_vert_align_indent_and_line_spacing_lay_out_paint_diff_and_undo() {
    let mut app = launch(false);
    type_str(&mut app, "abcdef");
    press(&mut app, KeyCode::Home, NONE);
    for _ in 0..3 {
        press(&mut app, KeyCode::Right, SHIFT);
    }
    let first = |app: &CanvasApp| app.doc.para(0).unwrap().runs[0].clone();
    for expected in [Some("yellow"), Some("green"), Some("cyan"), Some("magenta")] {
        alt(&mut app, 'h');
        assert_eq!(first(&app).highlight.as_deref(), expected);
        assert_eq!(first(&app).text, "abc");
    }
    alt(&mut app, 'h');
    assert_eq!(first(&app).highlight, None);
    alt(&mut app, 'h');

    let plain = paint(&mut app);
    alt(&mut app, '.');
    assert_eq!(first(&app).vert_align, Some(VertAlign::Superscript));
    let superscript = paint(&mut app);
    alt(&mut app, ',');
    assert_eq!(first(&app).vert_align, Some(VertAlign::Subscript));
    let subscript = paint(&mut app);
    assert!(plain != superscript && superscript != subscript && plain != subscript);
    // v0.2.2: `Ctrl+Shift+<` / `>` resize as in Word; `Ctrl+=` / `Ctrl+Shift+=` are sub / super.
    app.legacy_ctrl_equals_subscript = true;
    press(&mut app, KeyCode::Char('='), CTRL);
    assert_eq!(first(&app).vert_align, None);
    press(&mut app, KeyCode::Char('='), CTRL | SHIFT);
    assert_eq!(first(&app).vert_align, Some(VertAlign::Superscript));

    // Without the selection over it the highlight shows behind the glyphs.
    press(&mut app, KeyCode::End, NONE);
    let painted = paint(&mut app);
    assert!(painted.as_chunks::<4>().0.contains(&YELLOW));

    let para = |app: &CanvasApp| {
        let p = app.doc.para(0).unwrap();
        let left = p.indent.as_ref().and_then(|i| i.left_twips);
        let line = p.spacing.as_ref().and_then(|s| s.line);
        (left, p.x_left, line, p.text_height())
    };
    let (_, _, _, single) = para(&app);
    assert_eq!(para(&app), (None, 0, None, single));
    alt(&mut app, ']');
    alt(&mut app, ']');
    assert_eq!(para(&app), (Some(720), 48, None, single));
    alt(&mut app, '[');
    assert_eq!(para(&app), (Some(360), 24, None, single));
    alt(&mut app, 'l');
    alt(&mut app, 'l');
    let (.., one_and_a_half) = para(&app);
    assert_eq!(para(&app), (Some(360), 24, Some(360), one_and_a_half));
    assert!(one_and_a_half > single);
    assert_eq!(app.status, "Line spacing 1.5x");

    let edits = diff_to_edits(&app.baseline, &app.doc);
    let [DocEdit::SetParagraph {
        runs,
        spacing: Some(spacing),
        indent: Some(indent),
        ..
    }] = edits.as_slice()
    else {
        panic!("one paragraph edit with spacing and indent: {edits:?}");
    };
    assert_eq!(runs[0].highlight.as_deref(), Some("yellow"));
    assert_eq!(runs[0].vert_align, Some(VertAlign::Superscript));
    assert_eq!(
        (spacing.line, spacing.line_rule.as_deref()),
        (Some(360), Some("auto"))
    );
    assert_eq!(indent.left_twips, Some(360));

    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(para(&app).2, Some(276));
    press(&mut app, KeyCode::Char('z'), CTRL);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(para(&app), (Some(720), 48, None, single));
    for _ in 0..3 {
        press(&mut app, KeyCode::Char('y'), CTRL);
    }
    assert_eq!(para(&app), (Some(360), 24, Some(360), one_and_a_half));

    // The indent stops at the margin.
    alt(&mut app, '[');
    alt(&mut app, '[');
    assert_eq!(para(&app), (Some(0), 0, Some(360), one_and_a_half));
}

#[test]
fn ctrl_shift_e_and_the_toolbar_switch_track_changes() {
    let mut app = launch(false);
    assert!(!app.track_all_changes && !app.ribbon_snapshot().track_session);
    press(&mut app, KeyCode::Char('E'), CTRL | SHIFT);
    assert!(app.track_all_changes);
    assert_eq!(app.status, "Track Changes: ON");
    assert!(app.ribbon_snapshot().track_session);

    app.chrome();
    let span = app
        .hits
        .find_rect(|h| *h == ChromeHit::Status(StatusControl::TrackToggle))
        .unwrap();
    click_cell(&mut app, span.x as usize, span.y);
    assert!(!app.track_all_changes);
    assert_eq!(app.status, "Track Changes: OFF");
    app.chrome();
    let span = app
        .hits
        .find_rect(|h| *h == ChromeHit::Status(StatusControl::TrackToggle))
        .unwrap();
    click_cell(&mut app, span.right() as usize, span.y);
    assert!(!app.track_all_changes, "the separator is not the indicator");
    click_cell(&mut app, (span.right() - 1) as usize, span.y);
    assert!(app.track_all_changes);
}
