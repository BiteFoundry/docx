//! v0.2.2 canvas editor: selection across paragraphs, word motion, alignment and the Word
//! formatting chords, the all-or-nothing style toggle and bold for fonts without a bold face.

use bitefoundry_docx::{
    BodyBlock, DocxDocument, InlineSegment, ParagraphAlign, StyledRunInput, VertAlign,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use cosmic_text::{Edit, SwashCache};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::chrome_contract::{ChromeHit, RibbonCommand as Cmd};
use docx_cli::canvas::render::paint_canvas;
use docx_cli::canvas::ribbon::TriState::{Off, On};
use docx_cli::canvas::{CanvasApp, CanvasLaunch, Focus, Panel};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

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
        view_state: Some(docx_cli::canvas::CanvasViewState {
            view_mode: docx_cli::canvas::ViewMode::Continuous,
            hangul_mode,
            ..Default::default()
        }),
    };
    CanvasApp::new(DocxDocument::create_blank().unwrap(), launch, (110, 32))
}

fn press(app: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
}

fn ctrl(app: &mut CanvasApp, ch: char) {
    press(app, KeyCode::Char(ch), CTRL);
}

fn type_str(app: &mut CanvasApp, text: &str) {
    for ch in text.chars() {
        press(app, KeyCode::Char(ch), NONE);
    }
}

/// A blank document with one typed paragraph per entry of `paragraphs`; the caret ends up at
/// the very end.
fn typed(paragraphs: &[&str]) -> CanvasApp {
    let mut app = launch(false);
    for (i, text) in paragraphs.iter().enumerate() {
        if i > 0 {
            press(&mut app, KeyCode::Enter, NONE);
        }
        type_str(&mut app, text);
    }
    app
}

fn mouse(app: &mut CanvasApp, kind: MouseEventKind, (column, row): (u16, u16)) {
    app.handle_mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: NONE,
    });
}

fn click_toolbar(app: &mut CanvasApp, cmd: Cmd) {
    app.chrome();
    let r = app
        .hits
        .find_rect(|h| *h == ChromeHit::Button(cmd))
        .unwrap();
    mouse(app, MouseEventKind::Down(MouseButton::Left), (r.x, r.y));
}
fn flags(app: &CanvasApp) -> [docx_cli::canvas::ribbon::TriState; 4] {
    let s = app.ribbon_snapshot();
    [s.bold, s.italic, s.underline, s.strike]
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

fn texts(app: &CanvasApp) -> Vec<String> {
    (0..app.doc.blocks.len())
        .filter_map(|i| app.doc.para(i).map(|p| p.text()))
        .collect()
}

fn runs(app: &CanvasApp, block: usize) -> Vec<StyledRunInput> {
    app.doc.para(block).expect("a body paragraph").runs.clone()
}

fn run_texts(app: &CanvasApp, block: usize) -> Vec<String> {
    runs(app, block).into_iter().map(|r| r.text).collect()
}

fn selection(app: &CanvasApp, block: usize) -> Option<(usize, usize)> {
    app.doc.para(block).expect("a body paragraph").selection()
}

fn aligns(app: &CanvasApp) -> Vec<ParagraphAlign> {
    (0..app.doc.blocks.len())
        .filter_map(|i| app.doc.para(i).map(|p| p.align))
        .collect()
}

/// `first` / `fi-second` / `third`, with `rst` of the first and `fi` of the second selected.
fn two_paragraph_selection() -> CanvasApp {
    let mut app = typed(&["first", "fi-second", "third"]);
    press(&mut app, KeyCode::Home, CTRL);
    press(&mut app, KeyCode::Right, NONE);
    press(&mut app, KeyCode::Right, NONE);
    // Down keeps the caret's x, which is after the same two letters in the next paragraph.
    press(&mut app, KeyCode::Down, SHIFT);
    assert_eq!(app.doc_anchor, Some((0, 2)));
    assert_eq!((app.active, app.caret()), (1, 2));
    assert_eq!(selection(&app, 0), Some((2, 5)));
    assert_eq!(selection(&app, 1), Some((0, 2)));
    assert_eq!(selection(&app, 2), None);
    app
}

#[test]
fn hangul_selection_takes_italic_and_bold_paints_slanted_and_survives_a_save() {
    let mut app = launch(true);
    type_str(&mut app, "dkssudgktpdy");
    assert_eq!(texts(&app), ["안녕하세요"]);
    for _ in 0..3 {
        press(&mut app, KeyCode::Left, SHIFT);
    }
    assert_eq!(selection(&app, 0), Some((6, 15)));

    let has_glyphs = |app: &CanvasApp, block: usize| -> bool {
        app.doc.para(block).is_some_and(|p| {
            p.editor.with_buffer(|b| {
                b.layout_runs()
                    .any(|r| r.glyphs.iter().any(|g| g.glyph_id != 0))
            })
        })
    };
    let upright = paint(&mut app);
    ctrl(&mut app, 'i');
    let italic = paint(&mut app);
    if has_glyphs(&app, 0) {
        assert!(upright != italic, "italic Hangul is painted slanted");
    }
    ctrl(&mut app, 'b');
    if has_glyphs(&app, 0) {
        assert!(italic != paint(&mut app), "bold Hangul is painted heavier");
    }

    // Minimal Linux CI images may omit Hangul fonts; always verify italic/bold pixels on ASCII too.
    let mut latin = typed(&["Hello"]);
    ctrl(&mut latin, 'a');
    let latin_upright = paint(&mut latin);
    ctrl(&mut latin, 'i');
    let latin_italic = paint(&mut latin);
    assert!(latin_upright != latin_italic, "italic ASCII paints slanted");
    ctrl(&mut latin, 'b');
    assert!(
        latin_italic != paint(&mut latin),
        "bold ASCII paints heavier"
    );

    let styled = runs(&app, 0);
    assert_eq!(run_texts(&app, 0), ["안녕", "하세요"]);
    assert!(!styled[0].bold && !styled[0].italic);
    assert!(styled[1].bold && styled[1].italic);
    assert_eq!(selection(&app, 0), Some((6, 15)), "the selection stays");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hangul.docx");
    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    let reopened = DocxDocument::open(&path).unwrap();
    let BodyBlock::Paragraph(p) = &reopened.blocks()[0] else {
        panic!("a paragraph");
    };
    let saved: Vec<(&str, bool, bool)> = p
        .segments
        .iter()
        .filter_map(|seg| match seg {
            InlineSegment::Text {
                text, bold, italic, ..
            } => Some((text.as_str(), *bold, *italic)),
            _ => None,
        })
        .collect();
    assert_eq!(saved, [("안녕", false, false), ("하세요", true, true)]);
}

#[test]
fn bold_is_thickened_when_the_font_has_no_bold_face() {
    let mut app = typed(&["바탕 Batang"]);
    ctrl(&mut app, 'a');
    press(&mut app, KeyCode::F(5), NONE);
    type_str(&mut app, "batang");
    press(&mut app, KeyCode::Enter, NONE);
    // Batang ships with Windows only, and there it has a regular face alone.
    if !runs(&app, 0)[0]
        .font
        .as_deref()
        .is_some_and(|f| f.contains("Batang"))
    {
        return;
    }
    let regular = paint(&mut app);
    ctrl(&mut app, 'b');
    assert!(runs(&app, 0)[0].bold);
    assert!(regular != paint(&mut app), "bold Batang is painted heavier");
}

#[test]
fn ctrl_l_e_r_j_align_the_paragraph_the_selection_or_every_selected_paragraph() {
    let mut app = typed(&["one", "two"]);
    let (left, center) = (ParagraphAlign::Left, ParagraphAlign::Center);
    ctrl(&mut app, 'e');
    assert_eq!(aligns(&app), [left, center]);
    assert!(app.ribbon_snapshot().align == Some(ParagraphAlign::Center));
    ctrl(&mut app, 'z');
    assert_eq!(aligns(&app), [left, left]);
    assert!(app.ribbon_snapshot().align == Some(ParagraphAlign::Left));

    press(&mut app, KeyCode::Left, SHIFT);
    press(&mut app, KeyCode::Left, SHIFT);
    for (key, align) in [
        ('r', ParagraphAlign::Right),
        ('j', ParagraphAlign::Justify),
        ('l', left),
    ] {
        ctrl(&mut app, key);
        assert_eq!(aligns(&app), [left, align]);
        assert_eq!(selection(&app, 1), Some((1, 3)), "the selection stays");
    }
    // `Ctrl+Shift+E` is still the Track Changes switch.
    press(&mut app, KeyCode::Char('E'), CTRL | SHIFT);
    assert!(app.track_all_changes);
    assert_eq!(aligns(&app), [left, left]);

    press(&mut app, KeyCode::Home, CTRL);
    press(&mut app, KeyCode::Down, SHIFT);
    ctrl(&mut app, 'e');
    assert_eq!(aligns(&app), [center, center]);
    assert_eq!(app.doc_anchor, Some((0, 0)));
    assert_eq!(selection(&app, 0), Some((0, 3)), "the selection stays");
    ctrl(&mut app, 'z');
    assert_eq!(aligns(&app), [left, left], "one undo step for both");

    // A table cell is aligned on its own.
    press(&mut app, KeyCode::Char('t'), ALT);
    press(&mut app, KeyCode::Enter, NONE);
    type_str(&mut app, "cell");
    ctrl(&mut app, 'r');
    let cell = app.doc.para_at(app.focus()).unwrap();
    assert!(matches!(app.focus(), Focus::Cell { .. }));
    assert_eq!(cell.align, ParagraphAlign::Right);
    assert_eq!(aligns(&app), [left, left]);
}

#[test]
fn ctrl_arrows_move_select_and_delete_by_word() {
    let mut app = typed(&["alpha beta gamma", "next"]);
    press(&mut app, KeyCode::Home, CTRL);
    press(&mut app, KeyCode::Right, CTRL);
    assert_eq!(app.caret(), 5);
    press(&mut app, KeyCode::Left, CTRL);
    assert_eq!(app.caret(), 0);

    press(&mut app, KeyCode::Right, CTRL | SHIFT);
    assert_eq!(selection(&app, 0), Some((0, 5)));
    ctrl(&mut app, 'b');
    assert_eq!(run_texts(&app, 0), ["alpha", " beta gamma"]);
    assert!(runs(&app, 0)[0].bold && !runs(&app, 0)[1].bold);

    press(&mut app, KeyCode::End, NONE);
    press(&mut app, KeyCode::Left, CTRL | SHIFT);
    assert_eq!(selection(&app, 0), Some((11, 16)));
    press(&mut app, KeyCode::End, NONE);
    press(&mut app, KeyCode::Backspace, CTRL);
    assert_eq!(texts(&app), ["alpha beta ", "next"]);
    press(&mut app, KeyCode::Home, NONE);
    press(&mut app, KeyCode::Delete, CTRL);
    assert_eq!(texts(&app), [" beta ", "next"]);
    ctrl(&mut app, 'z');
    assert_eq!(texts(&app), ["alpha beta ", "next"]);

    // At the start of a paragraph the word before the caret is the paragraph break.
    press(&mut app, KeyCode::End, CTRL);
    press(&mut app, KeyCode::Home, NONE);
    press(&mut app, KeyCode::Backspace, CTRL);
    assert_eq!(texts(&app), ["alpha beta next"]);
    assert_eq!((app.active, app.caret()), (0, 11));
}

#[test]
fn formatting_a_selection_across_paragraphs_covers_all_of_it_one_undo_step_each() {
    let mut app = two_paragraph_selection();
    ctrl(&mut app, 'i');
    ctrl(&mut app, 'u');
    press(&mut app, KeyCode::Char('X'), CTRL | SHIFT);
    ctrl(&mut app, ']');
    assert_eq!(app.doc_anchor, Some((0, 2)), "the selection stays");
    assert_eq!((app.active, app.caret()), (1, 2));
    assert_eq!(selection(&app, 0), Some((2, 5)));
    assert_eq!(selection(&app, 1), Some((0, 2)));

    press(&mut app, KeyCode::F(5), NONE);
    assert!(matches!(app.panel, Some(Panel::Fonts(_))));
    press(&mut app, KeyCode::Enter, NONE);
    let font = app.style.font.clone();
    assert!(font.is_some());

    assert_eq!(run_texts(&app, 0), ["fi", "rst"]);
    assert_eq!(run_texts(&app, 1), ["fi", "-second"]);
    let covered = |r: &StyledRunInput| {
        r.italic && r.underline && r.strike && r.font_size_half_pt == Some(24) && r.font == font
    };
    let plain = |r: &StyledRunInput| {
        *r == StyledRunInput {
            text: r.text.clone(),
            ..Default::default()
        }
    };
    assert!(plain(&runs(&app, 0)[0]) && covered(&runs(&app, 0)[1]));
    assert!(covered(&runs(&app, 1)[0]) && plain(&runs(&app, 1)[1]));
    assert!(runs(&app, 2).iter().all(plain));

    ctrl(&mut app, 'z');
    assert!(runs(&app, 0)[1].font.is_none() && runs(&app, 1)[0].font.is_none());
    assert!(runs(&app, 0)[1].strike && runs(&app, 1)[0].strike);
    for _ in 0..4 {
        ctrl(&mut app, 'z');
    }
    assert!((0..3).all(|i| runs(&app, i).iter().all(plain)));
    assert_eq!(texts(&app), ["first", "fi-second", "third"]);
}

#[test]
fn ctrl_a_selects_the_body_and_copy_cut_delete_and_typing_take_the_whole_range() {
    let mut app = typed(&["first", "second", "third"]);
    ctrl(&mut app, 'a');
    assert_eq!(app.doc_anchor, Some((0, 0)));
    assert_eq!((app.active, app.caret()), (2, 5));
    assert_eq!(
        [selection(&app, 0), selection(&app, 1), selection(&app, 2)],
        [Some((0, 5)), Some((0, 6)), Some((0, 5))]
    );
    // Every selected paragraph is painted selected.
    let selected = paint(&mut app);
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(app.doc_anchor, None);
    assert!((0..3).all(|i| selection(&app, i).is_none()));
    let bare = paint(&mut app);
    let (w, row_px) = (app.vt.px_w as usize * 4, |app: &CanvasApp, i: usize| {
        let p = app.doc.para(i).unwrap();
        app.vt.doc_to_canvas(0, p.y_top + p.height / 2).1 as usize
    });
    for i in 0..3 {
        let at = row_px(&app, i) * w;
        assert!(selected[at..at + w] != bare[at..at + w], "paragraph {i}");
    }

    ctrl(&mut app, 'a');
    ctrl(&mut app, 'c');
    assert_eq!(app.status, "Copied 18 characters");
    press(&mut app, KeyCode::End, CTRL);
    assert_eq!(
        app.doc_anchor, None,
        "moving without Shift drops the selection"
    );
    ctrl(&mut app, 'v');
    assert_eq!(
        texts(&app),
        ["first", "second", "thirdfirst", "second", "third"]
    );
    ctrl(&mut app, 'z');

    ctrl(&mut app, 'a');
    ctrl(&mut app, 'x');
    assert_eq!(texts(&app), [""]);
    ctrl(&mut app, 'v');
    assert_eq!(texts(&app), ["first", "second", "third"]);

    // Typing replaces the range and joins what is left of its two ends.
    let mut app = two_paragraph_selection();
    type_str(&mut app, "X");
    assert_eq!(texts(&app), ["fiX-second", "third"]);
    assert_eq!((app.active, app.caret(), app.doc_anchor), (0, 3, None));
    ctrl(&mut app, 'z');
    assert_eq!(texts(&app), ["first", "fi-second", "third"]);

    for key in [KeyCode::Backspace, KeyCode::Delete] {
        let mut app = two_paragraph_selection();
        press(&mut app, key, NONE);
        assert_eq!(texts(&app), ["fi-second", "third"]);
        assert_eq!((app.active, app.caret()), (0, 2));
    }

    // A paragraph with tracked changes loses its text and stays, so nothing joins across it.
    let mut app = typed(&["first", "second", "third"]);
    app.doc.para_mut(1).unwrap().has_revisions = true;
    press(&mut app, KeyCode::Home, CTRL);
    press(&mut app, KeyCode::Right, NONE);
    press(&mut app, KeyCode::Right, NONE);
    press(&mut app, KeyCode::End, CTRL | SHIFT);
    press(&mut app, KeyCode::Left, SHIFT);
    press(&mut app, KeyCode::Backspace, NONE);
    assert_eq!(texts(&app), ["fi", "", "d"]);
    assert_eq!((app.active, app.caret()), (0, 2));

    // `Ctrl+Shift+Home` selects back to the start of the document.
    let mut app = typed(&["first", "second"]);
    press(&mut app, KeyCode::Home, CTRL | SHIFT);
    assert_eq!(
        (app.doc_anchor, app.active, app.caret()),
        (Some((1, 6)), 0, 0)
    );
    assert_eq!(
        [selection(&app, 0), selection(&app, 1)],
        [Some((0, 5)), Some((0, 6))]
    );
}

#[test]
fn a_mouse_drag_selects_across_paragraphs() {
    let mut app = typed(&["first", "second", "third"]);
    let cell_of = |app: &CanvasApp, block: usize, x: i32| {
        let p = app.doc.para(block).unwrap();
        app.vt.doc_to_cell(x, p.y_top + p.height / 2).unwrap()
    };
    let (from, to) = (cell_of(&app, 0, -3), cell_of(&app, 2, 400));
    let all = [Some((0, 5)), Some((0, 6)), Some((0, 5))];
    let selected = |app: &CanvasApp| [0, 1, 2].map(|i| selection(app, i));
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), from);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), to);
    assert_eq!(
        (app.doc_anchor, app.active, app.caret()),
        (Some((0, 0)), 2, 5)
    );
    assert_eq!(selected(&app), all);

    // Dragging back into the first paragraph shrinks the selection to it.
    let back = cell_of(&app, 0, 400);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), back);
    assert_eq!((app.active, app.caret()), (0, 5));
    assert_eq!(selected(&app), [Some((0, 5)), None, None]);

    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), to);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), to);
    assert_eq!(selected(&app), all);
    ctrl(&mut app, 'i');
    assert!((0..3).all(|i| runs(&app, i).iter().all(|r| r.italic)));
    assert_eq!(selected(&app), all, "the selection stays");
}

#[test]
fn a_style_toggle_turns_mixed_text_on_and_uniform_text_off() {
    let mut app = launch(false);
    ctrl(&mut app, 'b');
    type_str(&mut app, "Bold");
    ctrl(&mut app, 'b');
    type_str(&mut app, " plain");
    assert_eq!(run_texts(&app, 0), ["Bold", " plain"]);

    ctrl(&mut app, 'a');
    ctrl(&mut app, 'b');
    assert_eq!(run_texts(&app, 0), ["Bold plain"]);
    assert!(runs(&app, 0)[0].bold && app.style.bold);
    assert!(flags(&app) == [On, Off, Off, Off]);
    ctrl(&mut app, 'b');
    assert_eq!(run_texts(&app, 0), ["Bold plain"]);
    assert!(!runs(&app, 0)[0].bold && !app.style.bold);

    // Across paragraphs too: one bold paragraph of two is mixed.
    let mut app = typed(&["one", "two"]);
    press(&mut app, KeyCode::Home, SHIFT);
    ctrl(&mut app, 'b');
    ctrl(&mut app, 'a');
    ctrl(&mut app, 'b');
    assert!(runs(&app, 0)[0].bold && runs(&app, 1)[0].bold);
    ctrl(&mut app, 'b');
    assert!(!runs(&app, 0)[0].bold && !runs(&app, 1)[0].bold);
}

#[test]
fn word_chords_for_strike_size_sub_super_and_clear_formatting() {
    let mut app = typed(&["text"]);
    ctrl(&mut app, 'a');
    let first = |app: &CanvasApp| runs(app, 0)[0].clone();

    press(&mut app, KeyCode::Char('x'), CTRL | SHIFT);
    assert!(first(&app).strike && flags(&app) == [Off, Off, Off, On]);
    press(&mut app, KeyCode::Char('s'), ALT);
    assert!(!first(&app).strike);
    assert_eq!(texts(&app), ["text"], "Ctrl+Shift+X does not cut");

    let size = |app: &CanvasApp| first(app).font_size_half_pt;
    press(&mut app, KeyCode::Char('>'), CTRL | SHIFT);
    assert_eq!(size(&app), Some(24));
    ctrl(&mut app, ']');
    assert_eq!(size(&app), Some(26));
    press(&mut app, KeyCode::Char('<'), CTRL | SHIFT);
    ctrl(&mut app, '[');
    press(&mut app, KeyCode::F(3), NONE);
    assert_eq!(size(&app), Some(20));
    press(&mut app, KeyCode::F(4), NONE);
    assert_eq!(size(&app), Some(22));

    app.legacy_ctrl_equals_subscript = true;
    ctrl(&mut app, '=');
    assert_eq!(first(&app).vert_align, Some(VertAlign::Subscript));
    press(&mut app, KeyCode::Char('='), CTRL | SHIFT);
    assert_eq!(first(&app).vert_align, Some(VertAlign::Superscript));
    press(&mut app, KeyCode::Char('+'), CTRL | SHIFT);
    assert_eq!(first(&app).vert_align, None);

    ctrl(&mut app, 'b');
    ctrl(&mut app, 'i');
    ctrl(&mut app, 'u');
    press(&mut app, KeyCode::Char('k'), ALT);
    press(&mut app, KeyCode::Char('h'), ALT);
    press(&mut app, KeyCode::Char('.'), ALT);
    assert!(first(&app).color.is_some() && first(&app).highlight.is_some());
    ctrl(&mut app, ' ');
    let cleared = StyledRunInput {
        text: "text".to_string(),
        ..StyledRunInput::default()
    };
    assert_eq!(runs(&app, 0), [cleared]);
    assert_eq!(app.style, StyledRunInput::default());
    assert_eq!(selection(&app, 0), Some((0, 4)), "the selection stays");

    // Without a selection the chords set the style of the text typed next.
    press(&mut app, KeyCode::End, NONE);
    press(&mut app, KeyCode::Char('x'), CTRL | SHIFT);
    type_str(&mut app, "s");
    assert_eq!(run_texts(&app, 0), ["text", "s"]);
    assert!(runs(&app, 0)[1].strike);
}

#[test]
fn ctrl_tab_is_italic_and_never_types_a_tab() {
    let mut app = typed(&["ab"]);
    press(&mut app, KeyCode::Left, SHIFT);
    press(&mut app, KeyCode::Tab, CTRL);
    assert_eq!(texts(&app), ["ab"]);
    assert_eq!(run_texts(&app, 0), ["a", "b"]);
    assert!(runs(&app, 0)[1].italic);
    // A plain Tab still types one.
    press(&mut app, KeyCode::Tab, NONE);
    assert_eq!(texts(&app), ["a\t"]);
}

#[test]
fn the_toolbar_flags_and_the_alignment_badge_are_clickable() {
    let mut app = typed(&["text"]);
    app.resize(350, 32);
    assert_eq!(flags(&app), [Off; 4]);
    assert_eq!(app.ribbon_snapshot().align, Some(ParagraphAlign::Left));
    for cmd in [Cmd::Bold, Cmd::Italic, Cmd::Underline, Cmd::Strikethrough] {
        click_toolbar(&mut app, cmd);
    }
    let style = &app.style;
    assert!(style.bold && style.italic && style.underline && style.strike);
    assert_eq!(flags(&app), [On; 4]);
    assert_eq!(app.ribbon_snapshot().align, Some(ParagraphAlign::Left));
    click_toolbar(&mut app, Cmd::Strikethrough);
    assert!(!app.style.strike);

    let expected = [
        (ParagraphAlign::Center, Cmd::AlignCenter),
        (ParagraphAlign::Right, Cmd::AlignRight),
        (ParagraphAlign::Justify, Cmd::Justify),
        (ParagraphAlign::Left, Cmd::AlignLeft),
    ];
    for (align, cmd) in expected {
        click_toolbar(&mut app, cmd);
        assert_eq!(aligns(&app), [align]);
        assert_eq!(flags(&app), [On, On, On, Off]);
        assert_eq!(app.ribbon_snapshot().align, Some(align));
    }
}
