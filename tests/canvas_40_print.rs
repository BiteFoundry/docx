//! Canvas v0.4.0 print view: the paginated view with its zoom and pan, the page setup, header,
//! footer and note prompts, the notes panel and the PDF export of the live draft, driven through
//! a headless `CanvasApp` with key and mouse events.

use std::path::{Path, PathBuf};

use bitefoundry_docx::{
    DocEdit, DocxDocument, EditOptions, HeaderFooterAction, HeaderFooterKind, HeaderFooterSlot,
    NoteKind, OpcConfig, StyledRunInput, VertAlign,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::layout::Focus;
use docx_cli::canvas::{
    CanvasApp, CanvasExit, CanvasLaunch, CanvasViewState, ExitRequest, Panel, Prompt, ViewMode,
};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

fn launch(
    doc: DocxDocument,
    path: Option<PathBuf>,
    view_state: Option<CanvasViewState>,
) -> CanvasApp {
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
        view_state: view_state.or(Some(docx_cli::canvas::CanvasViewState {
            view_mode: docx_cli::canvas::ViewMode::Continuous,
            ..Default::default()
        })),
    };
    CanvasApp::new(doc, launch, (110, 32))
}

fn run(text: &str) -> Vec<StyledRunInput> {
    vec![StyledRunInput {
        text: text.to_string(),
        ..StyledRunInput::default()
    }]
}

fn edited(doc: &DocxDocument, edits: &[DocEdit]) -> DocxDocument {
    let opts = EditOptions {
        author: "tester".to_string(),
        timestamp_utc: None,
        strip_signatures: true,
        force_unprotect: false,
        track_all_changes: false,
    };
    let (bytes, _) = doc.apply_edits_bytes(edits, &opts).unwrap();
    DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap()
}

/// Two pages: three paragraphs, the third starting the second page, with a header, a footer of
/// page numbers and a footnote in the first paragraph.
fn two_pages() -> DocxDocument {
    let after = |path: &str, text: &str| DocEdit::InsertParagraphAfter {
        after_path: Some(path.to_string()),
        runs: run(text),
        heading_level: None,
        align: None,
        style_id: None,
        list: None,
    };
    let story = |kind, action| DocEdit::SetHeaderFooter {
        section_index: None,
        kind,
        slot: HeaderFooterSlot::Default,
        action,
    };
    let header = HeaderFooterAction::Set {
        text_runs: run("Quarterly report"),
        align: None,
        page_numbers: None,
    };
    let footer = HeaderFooterAction::Set {
        text_runs: Vec::new(),
        align: None,
        page_numbers: Some(bitefoundry_docx::PageNumberStyle::PageOfTotal),
    };
    let edits = [
        after("/body/p[1]", "First page, first paragraph."),
        after("/body/p[2]", "First page, second paragraph."),
        after("/body/p[3]", "Second page."),
        DocEdit::SetParagraphProps {
            path: "/body/p[4]".to_string(),
            align: None,
            spacing: None,
            indent: None,
            page_break_before: Some(true),
            keep_next: None,
            keep_lines: None,
            widow_control: None,
            tabs: bitefoundry_docx::PropChange::Keep,
            borders: bitefoundry_docx::PropChange::Keep,
            shading: bitefoundry_docx::PropChange::Keep,
        },
        story(HeaderFooterKind::Header, header),
        story(HeaderFooterKind::Footer, footer),
        DocEdit::AddNote {
            kind: NoteKind::Footnote,
            path: "/body/p[2]".to_string(),
            at_char: Some(5),
            text: "A note at the foot of the page.".to_string(),
        },
    ];
    edited(&DocxDocument::create_blank().unwrap(), &edits)
}

/// `doc` written to `dir` and opened from there, so that `Ctrl+S` has a file to save to.
fn on_disk(dir: &Path, doc: &DocxDocument) -> (CanvasApp, PathBuf) {
    let path = dir.join("doc.docx");
    std::fs::write(&path, doc.source_bytes()).unwrap();
    let app = launch(DocxDocument::open(&path).unwrap(), Some(path.clone()), None);
    (app, path)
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

fn mouse(app: &mut CanvasApp, kind: MouseEventKind, column: u16, row: u16) {
    app.handle_mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: NONE,
    });
}

fn click(app: &mut CanvasApp, column: u16, row: u16) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), column, row);
    mouse(app, MouseEventKind::Up(MouseButton::Left), column, row);
}

fn click_button(app: &mut CanvasApp, button: &str) {
    app.chrome();
    let r = app
        .hits
        .find_rect(|h| {
            *h == docx_cli::canvas::chrome_contract::ChromeHit::DrawerAction(
                button.trim_matches(['[', ']']).into(),
            )
        })
        .unwrap();
    click(app, r.x, r.y);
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

fn note_texts(doc: &DocxDocument) -> Vec<(NoteKind, &str)> {
    doc.notes()
        .iter()
        .map(|n| (n.kind, n.text.as_str()))
        .collect()
}

/// The plain text of the header or footer `kind` in slot `slot` of the last section.
fn story(doc: &DocxDocument, kind: HeaderFooterKind, slot: HeaderFooterSlot) -> Option<String> {
    let setup = doc.page_setup();
    let refs = match kind {
        HeaderFooterKind::Header => &setup.header_refs,
        HeaderFooterKind::Footer => &setup.footer_refs,
    };
    let found = refs.iter().find(|r| r.slot == slot)?;
    Some(
        doc.read_part_bytes(&found.part_path)
            .map_or(String::new(), |xml| {
                let xml = String::from_utf8_lossy(&xml).into_owned();
                let texts = xml.split("<w:t").skip(1).filter_map(|t| {
                    let t = &t[t.find('>')? + 1..];
                    Some(t[..t.find("</w:t>")?].to_string())
                });
                texts.collect()
            }),
    )
}

/// Presses `Ctrl+P` and replaces the offered path with `path`.
fn export_to(app: &mut CanvasApp, path: &Path) {
    press(app, KeyCode::Char('p'), CTRL);
    let Some(Prompt::ExportPdf(offered)) = app.prompt.clone() else {
        panic!("Ctrl+P asks for a path, not {:?}", app.prompt);
    };
    for _ in offered.chars() {
        press(app, KeyCode::Backspace, NONE);
    }
    type_str(app, &path.display().to_string());
    press(app, KeyCode::Enter, NONE);
}

#[test]
fn the_print_view_its_zoom_and_its_scroll_survive_a_switch_to_the_text_view() {
    let mut app = launch(two_pages(), None, None);
    assert_eq!((app.view_mode, app.zoom_pct()), (ViewMode::Continuous, 100));

    press(&mut app, KeyCode::Char('v'), ALT);
    assert_eq!(app.view_mode, ViewMode::Paginated);
    assert_eq!(app.status, "View: Paginated (2 pages)");
    assert!(
        {
            let s = app.ribbon_snapshot();
            (s.page_cur, s.page_total, s.zoom_pct) == (1, 2, 100)
        },
        "{}",
        app.status_text()
    );

    press(&mut app, KeyCode::Char('='), ALT);
    press(&mut app, KeyCode::Char('='), ALT);
    press(&mut app, KeyCode::Char('+'), ALT | SHIFT);
    assert_eq!(app.zoom_pct(), 150);
    // At 150 % the page is wider than the canvas, so it pans; and the view follows the caret to
    // page two.
    press(&mut app, KeyCode::End, CTRL);
    press(&mut app, KeyCode::Right, ALT);
    press(&mut app, KeyCode::Right, ALT);
    assert!(app.scroll_x_px > 0 && app.vt.scroll_y_px > 0);
    assert!(app.caret_cell().is_some(), "the caret is in view");
    assert!(
        {
            let s = app.ribbon_snapshot();
            (s.page_total, s.zoom_pct) == (2, 150)
        },
        "{}",
        app.status_text()
    );
    let before = (
        app.focus(),
        app.caret(),
        app.scroll_x_px,
        app.vt.scroll_y_px,
    );

    press(&mut app, KeyCode::F(6), NONE);
    assert_eq!(app.exit, Some(ExitRequest::SwitchToText));
    let CanvasExit::SwitchToText {
        doc,
        path,
        view_state,
        ..
    } = app.into_exit()
    else {
        panic!("F6 switches to the text view");
    };
    let app = launch(doc, path, Some(view_state));
    assert_eq!((app.view_mode, app.zoom_pct()), (ViewMode::Paginated, 150));
    let after = (
        app.focus(),
        app.caret(),
        app.scroll_x_px,
        app.vt.scroll_y_px,
    );
    assert_eq!(after, before);

    press_toggle_back(app);
}

/// `Alt+V` again shows the continuous sheet.
fn press_toggle_back(mut app: CanvasApp) {
    press(&mut app, KeyCode::Char('V'), ALT | SHIFT);
    assert_eq!(app.view_mode, ViewMode::Continuous);
    assert_eq!(app.status, "View: Continuous");
}

#[test]
fn zoom_stops_at_its_ends_and_resets_and_legacy_ctrl_equals_is_subscript() {
    let mut app = launch(two_pages(), None, None);
    press(&mut app, KeyCode::Char('v'), ALT);
    let mut seen = Vec::new();
    for _ in 0..6 {
        press(&mut app, KeyCode::Char('-'), ALT);
        seen.push(app.zoom_pct());
    }
    assert_eq!(seen, [90, 75, 67, 50, 50, 50]);
    seen.clear();
    for _ in 0..11 {
        press(&mut app, KeyCode::Char('='), ALT);
        seen.push(app.zoom_pct());
    }
    assert_eq!(seen, [67, 75, 90, 100, 110, 125, 150, 175, 200, 200, 200]);

    // The page is wider than the canvas: it pans, but no further than its right edge.
    for _ in 0..200 {
        press(&mut app, KeyCode::Right, ALT);
    }
    // 794 px at 200 % and 16 px on each side, in a canvas 1100 px wide.
    assert_eq!(app.scroll_x_px, 794 * 2 + 32 - app.vt.px_w as i32);
    press(&mut app, KeyCode::Left, ALT);
    assert_eq!(app.scroll_x_px, 794 * 2 + 32 - app.vt.px_w as i32 - 40);

    press(&mut app, KeyCode::Char('0'), ALT);
    assert_eq!((app.zoom_pct(), app.scroll_x_px), (100, 0));
    // A page that fits is centred and does not pan.
    press(&mut app, KeyCode::Right, ALT);
    assert_eq!(app.scroll_x_px, 0);

    app.legacy_ctrl_equals_subscript = true;
    press(&mut app, KeyCode::Char('='), CTRL);
    assert_eq!(app.style.vert_align, Some(VertAlign::Subscript));
    assert_eq!(app.zoom_pct(), 100);
}

#[test]
fn page_clicks_distinguish_blank_paper_from_desk() {
    let mut app = launch(two_pages(), None, None);
    let continuous = frame(&mut app);
    press(&mut app, KeyCode::Char('v'), ALT);
    let paged = frame(&mut app);
    assert!(paged.contains("\x1bP"), "the pages are sent as Sixel");
    assert_ne!(paged, continuous);
    for zoom in ['=', '-', '-', '-'] {
        press(&mut app, KeyCode::Char(zoom), ALT);
        assert!(!frame(&mut app).is_empty());
    }
    press(&mut app, KeyCode::Char('0'), ALT);
    // An idle frame repaints nothing.
    frame(&mut app);
    assert!(
        !frame(&mut app).contains("\x1bP"),
        "an unchanged view sends no pixels"
    );

    app.dispatch_command(docx_cli::canvas::chrome_contract::RibbonCommand::ScrollHome);
    assert_eq!(app.vt.scroll_y_px, 0);
    let cell = |x, y| app.vt.canvas_to_cell(x, y).unwrap();
    let p_mid_y = |idx: usize| {
        let p = app.page_view().unwrap().0;
        let page = &p.pages[0];
        let s = page
            .slices
            .iter()
            .find(|s| {
                matches!(
                    s.kind,
                    docx_cli::canvas::paginate::PageSliceKind::Paragraph { block_idx, .. }
                        if block_idx == idx
                )
            })
            .unwrap();
        let [_, cy] = app
            .projection()
            .screen([0.0, (page.sheet_y_px + s.y_px + s.h_px / 2) as f64]);
        cy.round() as i32
    };
    let y1 = p_mid_y(1);
    let y2 = p_mid_y(2);
    let start = cell(275, y1);
    let third_start = cell(275, y2);
    let end = cell(315, y2);
    let margin = cell(145, y1);
    let gap = cell(455, 10);
    let desk = cell(25, y2);
    let header = cell(365, 50);
    click(&mut app, start.0, start.1);
    let second = (app.focus(), app.caret());
    assert_eq!(second.0, Focus::Paragraph(1));
    assert!(second.1 > 0, "the click put the caret in the text");
    click(&mut app, third_start.0, third_start.1);
    let third = (app.focus(), app.caret());
    assert_eq!(third.0, Focus::Paragraph(2));

    // The gap above the page, the desk beside it, the header and the left margin.
    for (column, row) in [gap, desk] {
        click(&mut app, column, row);
        assert_eq!((app.focus(), app.caret()), third, "click at {column},{row}");
    }

    let unchanged = texts(&app);
    click(&mut app, header.0, header.1);
    assert_eq!((app.focus(), app.caret()), third);
    assert_eq!(app.editing_story, None);
    click(&mut app, margin.0, margin.1);
    assert_eq!((app.focus(), app.caret()), (Focus::Paragraph(1), 0));
    assert_eq!(texts(&app), unchanged);
    // A drag from the second paragraph into the third selects across them.
    click(&mut app, end.0, end.1);
    assert_eq!(app.focus(), Focus::Paragraph(2));
    let end_offset = app.caret();
    let before = texts(&app);
    assert!(second.1 > 0 && second.1 < before[1].len());
    assert!(end_offset > 0 && end_offset < before[2].len());
    let expected = format!("{}x{}", &before[1][..second.1], &before[2][end_offset..]);
    mouse(
        &mut app,
        MouseEventKind::Down(MouseButton::Left),
        start.0,
        start.1,
    );
    mouse(
        &mut app,
        MouseEventKind::Drag(MouseButton::Left),
        end.0,
        end.1,
    );
    mouse(
        &mut app,
        MouseEventKind::Up(MouseButton::Left),
        end.0,
        end.1,
    );
    press(&mut app, KeyCode::Char('x'), NONE);
    let joined = texts(&app);
    assert_eq!(joined.len(), 3, "{joined:?}");
    assert_eq!(joined[1], expected);
    assert!(!frame(&mut app).is_empty());
}

#[test]
fn page_setup_headers_and_notes_are_set_undone_redone_and_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = on_disk(dir.path(), &DocxDocument::create_blank().unwrap());
    type_str(&mut app, "Body text");
    press(&mut app, KeyCode::Char('v'), ALT);
    let pages_w = |app: &CanvasApp| {
        let setup = app.docx().page_setup();
        (setup.landscape, setup.width_twips, setup.margins.left_twips)
    };
    let portrait = pages_w(&app);
    assert!(!portrait.0);

    // Page setup.
    press(&mut app, KeyCode::Char('g'), ALT);
    type_str(&mut app, "a4 landscape 20mm");
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.status, "Page setup updated");
    assert_eq!(pages_w(&app), (true, 16838, 1134));
    assert_eq!(app.docx().page_setup().margins.top_twips, 1134);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(pages_w(&app), portrait);
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(pages_w(&app), (true, 16838, 1134));
    assert!(!frame(&mut app).is_empty());
    press(&mut app, KeyCode::Char('g'), ALT);
    type_str(&mut app, "a3");
    press(&mut app, KeyCode::Enter, NONE);
    assert!(app.status.contains("\"a3\""), "{}", app.status);
    assert_eq!(pages_w(&app), (true, 16838, 1134));

    // Header and footer; plain text is a header, and it composes Hangul.
    let header = |app: &CanvasApp, slot| story(app.docx(), HeaderFooterKind::Header, slot);
    let footer = |app: &CanvasApp| {
        story(
            app.docx(),
            HeaderFooterKind::Footer,
            HeaderFooterSlot::Default,
        )
    };
    press(&mut app, KeyCode::F(2), NONE);
    press(&mut app, KeyCode::Char('e'), ALT);
    type_str(&mut app, "gksrmf");
    assert!(app.status_text().contains("한글"));
    press(&mut app, KeyCode::Esc, NONE);
    press(&mut app, KeyCode::F(2), NONE);
    use docx_cli::canvas::chrome_contract::RibbonCommand::*;
    assert_eq!(
        header(&app, HeaderFooterSlot::Default).as_deref(),
        Some("한글")
    );
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(header(&app, HeaderFooterSlot::Default), None);
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(
        header(&app, HeaderFooterSlot::Default).as_deref(),
        Some("한글")
    );

    app.dispatch_command(Header);
    app.dispatch_command(FirstSlot);
    app.paste("Cover");
    app.dispatch_command(Footer);
    app.dispatch_command(DefaultSlot);
    app.dispatch_command(PageCount);
    app.dispatch_command(CloseStory);
    assert_eq!(
        header(&app, HeaderFooterSlot::First).as_deref(),
        Some("Cover")
    );
    assert!(footer(&app).is_some());
    press(&mut app, KeyCode::Char('e'), ALT);
    app.dispatch_command(FirstSlot);
    app.dispatch_command(RemoveStory);
    app.dispatch_command(CloseStory);
    assert_eq!(header(&app, HeaderFooterSlot::First), None);
    assert_eq!(
        header(&app, HeaderFooterSlot::Default).as_deref(),
        Some("한글")
    );

    // A footnote at the caret, then the notes panel.
    press(&mut app, KeyCode::Char('n'), ALT);
    press(&mut app, KeyCode::F(2), NONE);
    type_str(&mut app, "gks");
    press(&mut app, KeyCode::F(2), NONE);
    assert_eq!(app.prompt, Some(Prompt::Footnote("한".to_string())));
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.status, "Footnote added");
    assert_eq!(note_texts(app.docx()), [(NoteKind::Footnote, "한")]);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert!(app.docx().notes().is_empty());
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(note_texts(app.docx()), [(NoteKind::Footnote, "한")]);

    press(&mut app, KeyCode::Char('N'), ALT | SHIFT);
    assert_eq!(app.panel, Some(Panel::Notes));
    assert!(!frame(&mut app).is_empty());
    assert!(app
        .chrome_summary()
        .drawer
        .visible_items
        .iter()
        .any(|s| s.contains("[fn1] 한")));
    click_button(&mut app, "[+En]");
    app.paste("At the end");
    press(&mut app, KeyCode::Enter, CTRL);
    assert_eq!(app.status, "Endnote added");
    assert_eq!(app.docx().notes().len(), 2);
    assert!(!frame(&mut app).is_empty());
    assert!(app
        .chrome_summary()
        .drawer
        .visible_items
        .iter()
        .any(|s| s.contains("[en1] At the end")));

    // The second row of the list is the endnote: edit it, then delete it.
    app.chrome();
    let r = app
        .hits
        .find_rect(|h| *h == docx_cli::canvas::chrome_contract::ChromeHit::DrawerItem(1))
        .unwrap();
    click(&mut app, r.x, r.y);
    click_button(&mut app, "[Edit]");
    assert!(matches!(&app.prompt, Some(Prompt::EditNote { text, .. }) if text == "At the end"));
    type_str(&mut app, ", again");
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(app.status, "Note updated");
    assert_eq!(
        note_texts(app.docx())[1],
        (NoteKind::Endnote, "At the end, again")
    );
    app.chrome();
    let r = app
        .hits
        .find_rect(|h| *h == docx_cli::canvas::chrome_contract::ChromeHit::DrawerItem(1))
        .unwrap();
    click(&mut app, r.x, r.y);
    click_button(&mut app, "[Del]");
    assert_eq!(note_texts(app.docx()), [(NoteKind::Footnote, "한")]);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(app.docx().notes().len(), 2);
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(app.docx().notes().len(), 1);
    assert!(!frame(&mut app).is_empty());

    assert!(app.dirty());
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert!(!app.dirty(), "{}", app.status);
    let saved = DocxDocument::open(&path).unwrap();
    let setup = saved.page_setup();
    assert_eq!((setup.landscape, setup.margins.right_twips), (true, 1134));
    assert_eq!(
        story(&saved, HeaderFooterKind::Header, HeaderFooterSlot::Default).as_deref(),
        Some("한글")
    );
    assert_eq!(note_texts(&saved), [(NoteKind::Footnote, "한")]);
}

fn host_has_hangul_font() -> bool {
    let mut fonts = cosmic_text::FontSystem::new();
    let mut buf = cosmic_text::Buffer::new(&mut fonts, cosmic_text::Metrics::new(16.0, 22.0));
    buf.set_text(
        "한",
        &cosmic_text::Attrs::new().family(cosmic_text::Family::SansSerif),
        cosmic_text::Shaping::Advanced,
        None,
    );
    buf.shape_until_scroll(&mut fonts, false);
    buf.layout_runs()
        .any(|run| run.glyphs.iter().any(|g| g.glyph_id != 0))
}

#[test]
fn ctrl_p_exports_the_live_draft_and_leaves_the_document_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    let (mut app, path) = on_disk(dir.path(), &two_pages());
    let pdf = dir.path().join("doc.pdf");

    // The offered path is the document's, as a PDF.
    press(&mut app, KeyCode::Char('p'), CTRL);
    assert_eq!(
        app.prompt,
        Some(Prompt::ExportPdf(pdf.display().to_string()))
    );
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!(
        app.status,
        format!("Exported PDF: {} (2 pages)", pdf.display())
    );
    assert!(!app.dirty());
    let clean = std::fs::read(&pdf).unwrap();
    assert!(clean.starts_with(b"%PDF-"));

    let sample = if host_has_hangul_font() {
        "미저장 초안"
    } else {
        "unsaved draft"
    };
    type_str(&mut app, sample);
    assert!(app.dirty());
    let typed = texts(&app);
    assert!(typed[0].contains(sample));
    let draft = dir.path().join("draft.pdf");
    export_to(&mut app, &draft);
    assert!(app.status.starts_with("Exported PDF: "), "{}", app.status);
    let exported = std::fs::read(&draft).unwrap();
    assert!(exported.starts_with(b"%PDF-"));
    assert_ne!(exported, clean, "the unsaved text is in the PDF");
    assert!(app.dirty());
    assert_eq!(texts(&app), typed);

    // The source document is never the output.
    let source = std::fs::read(&path).unwrap();
    export_to(&mut app, &path);
    assert!(
        app.status.starts_with("PDF export failed: "),
        "{}",
        app.status
    );
    assert_eq!(std::fs::read(&path).unwrap(), source);
    assert!(app.dirty());
    assert_eq!(texts(&app), typed);

    // The words and the space between them were typed as three steps.
    for _ in 0..3 {
        press(&mut app, KeyCode::Char('z'), CTRL);
    }
    assert_eq!(texts(&app)[0], "");
    assert!(!app.dirty());
}

#[test]
fn an_untitled_document_offers_document_pdf() {
    let mut app = launch(DocxDocument::create_blank().unwrap(), None, None);
    press(&mut app, KeyCode::Char('p'), CTRL);
    assert_eq!(
        app.prompt,
        Some(Prompt::ExportPdf("document.pdf".to_string()))
    );
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(app.prompt, None);
}
