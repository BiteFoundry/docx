//! Canvas editing polish: dark paper (`Alt+D`), the marks of what does not print (`F8`), the
//! format painter (`Alt+F`) and a click on a header or footer of the print view, driven through
//! a headless `CanvasApp` with key and mouse events.

use std::path::Path;

use bitefoundry_docx::{
    BodyBlock, DocEdit, DocxDocument, EditOptions, HeaderFooterAction, HeaderFooterKind,
    HeaderFooterSlot, OpcConfig, StyledRunInput,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::layout::Focus;
use docx_cli::canvas::render::PaperPalette;
use docx_cli::canvas::{
    CanvasApp, CanvasExit, CanvasLaunch, CanvasViewState, ExitRequest, Prompt, ViewMode,
};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
/// A4 with one inch margins.
const A4: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
const RED: [u8; 4] = [0xFF, 0x00, 0x00, 0xFF];
const NAVY: [u8; 4] = [0x1F, 0x4E, 0x79, 0xFF];
const WHITE: [u8; 4] = [0xFF; 4];
const CRIMSON: &str = "B91C1C";

fn launch(doc: DocxDocument, view_state: Option<CanvasViewState>) -> CanvasApp {
    let launch = CanvasLaunch {
        path: None,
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

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// The blank document with `table_styles` added to its styles and its body replaced by `body`,
/// which ends in its own `<w:sectPr>`. It is written as an uncompressed zip: the canvas crate
/// has no access to the package writer.
fn raw_doc(table_styles: &str, body: &str) -> DocxDocument {
    let blank = DocxDocument::create_blank().unwrap();
    let part = |name: &str| blank.read_part_bytes(name).unwrap();
    let styles = String::from_utf8(part("word/styles.xml")).unwrap();
    let styles = styles.replace("</w:styles>", &format!("{table_styles}</w:styles>"));
    let document = format!("{HEAD}<w:document {NS}><w:body>{body}</w:body></w:document>");
    let kept = [
        "[Content_Types].xml",
        "_rels/.rels",
        "word/_rels/document.xml.rels",
    ];
    let mut parts: Vec<(&str, Vec<u8>)> = kept.iter().map(|&name| (name, part(name))).collect();
    parts.push(("word/styles.xml", styles.into_bytes()));
    parts.push(("word/document.xml", document.into_bytes()));

    let (mut zip, mut central) = (Vec::new(), Vec::new());
    for (name, data) in &parts {
        let offset = zip.len() as u32;
        // Version 2.0, no flags, stored, 1980-01-01, then checksum, sizes and name length.
        let mut fields: Vec<u8> = [20u16, 0, 0, 0, 0x21]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        for v in [crc32(data), data.len() as u32, data.len() as u32] {
            fields.extend(v.to_le_bytes());
        }
        fields.extend((name.len() as u16).to_le_bytes());
        fields.extend([0, 0]);
        zip.extend(b"PK\x03\x04");
        zip.extend(&fields);
        zip.extend(name.as_bytes());
        zip.extend(data);
        central.extend(b"PK\x01\x02\x14\x00");
        central.extend(&fields);
        central.extend([0; 10]);
        central.extend(offset.to_le_bytes());
        central.extend(name.as_bytes());
    }
    let (count, directory) = (parts.len() as u16, zip.len() as u32);
    zip.extend(&central);
    zip.extend(b"PK\x05\x06\x00\x00\x00\x00");
    zip.extend([count.to_le_bytes(), count.to_le_bytes()].concat());
    zip.extend((central.len() as u32).to_le_bytes());
    zip.extend(directory.to_le_bytes());
    zip.extend([0, 0]);
    DocxDocument::from_bytes(zip, OpcConfig::default()).unwrap()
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

fn para(inner: &str) -> String {
    format!("<w:p>{inner}</w:p>")
}

fn text_run(props: &str, text: &str) -> String {
    format!(r#"<w:r><w:rPr>{props}</w:rPr><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

/// A table of one row with a cell for each of `cells`, in the table style `style`.
fn table(style: &str, cells: &[&str]) -> String {
    let cell = |text: &&str| {
        format!(
            r#"<w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr>{}</w:tc>"#,
            para(&text_run("", text))
        )
    };
    let (grid, row) = (
        r#"<w:gridCol w:w="3000"/>"#.repeat(cells.len()),
        cells.iter().map(cell).collect::<String>(),
    );
    format!(
        r#"<w:tbl><w:tblPr><w:tblStyle w:val="{style}"/><w:tblW w:w="0" w:type="auto"/><w:tblLook w:val="04A0"/></w:tblPr><w:tblGrid>{grid}</w:tblGrid><w:tr>{row}</w:tr></w:tbl>"#
    )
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

fn mouse(app: &mut CanvasApp, kind: MouseEventKind, (column, row): (u16, u16)) {
    app.handle_mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: NONE,
    });
}

fn click(app: &mut CanvasApp, at: (u16, u16)) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), at);
    mouse(app, MouseEventKind::Up(MouseButton::Left), at);
}

fn frame(app: &mut CanvasApp) -> String {
    let mut out = Vec::new();
    app.emit_frame(&mut out).unwrap();
    String::from_utf8_lossy(&out).into_owned()
}

/// Pixels of `color` on the canvas as it is painted now.
fn painted(app: &mut CanvasApp, color: [u8; 4]) -> usize {
    let pixels = app.paint().as_chunks::<4>().0.iter();
    pixels.filter(|px| **px == color).count()
}

/// The painted canvas pixel `(x, y)`.
fn pixel(app: &mut CanvasApp, x: i32, y: i32) -> [u8; 4] {
    let at = (y as usize * app.vt.px_w as usize + x as usize) * 4;
    app.paint()[at..at + 4].try_into().unwrap()
}

fn runs(app: &CanvasApp, at: Focus) -> Vec<StyledRunInput> {
    app.doc.para_at(at).unwrap().runs.clone()
}

fn all_runs(app: &CanvasApp) -> Vec<Vec<StyledRunInput>> {
    let paras = app.doc.para_focuses().into_iter();
    paras.map(|at| runs(app, at)).collect()
}

/// The terminal cell that shows byte `byte` of the paragraph `at`, in the view that is on.
fn cell_of(app: &mut CanvasApp, at: Focus, byte: usize) -> (u16, u16) {
    if app.view_mode == ViewMode::Paginated {
        app.paint();
        let (layout, view) = app.page_view().expect("the pages are laid out");
        let caret = layout.caret_in_pages(at, byte, &app.doc.blocks).unwrap();
        let sheet = &layout.pages[caret.page_index];
        let x = (layout.max_page_w_px - sheet.width_px) / 2 + caret.sheet_x_px + 2;
        let (px, py) = view.to_canvas(x, caret.doc_y_px + caret.height_px / 2);
        return app
            .vt
            .canvas_to_cell(px, py)
            .expect("the text is on screen");
    }
    let p = app.doc.para_at_mut(at).unwrap();
    p.set_caret(byte);
    let ((x, y, h), left, top) = (p.caret_rect(), p.x_left, p.y_top);
    let cell = app.vt.doc_to_cell(left + x + 2, top + y + h / 2);
    cell.expect("the text is on screen")
}

/// The cell that shows the middle of the first `word` of the paragraph `at`.
fn cell_of_word(app: &mut CanvasApp, at: Focus, word: &str) -> (u16, u16) {
    let text = app.doc.para_at(at).unwrap().text();
    let start = text.find(word).expect("the word is in the paragraph");
    cell_of(app, at, start + word.len() / 2)
}

/// Exports the draft as a PDF with `Ctrl+P` and returns the file.
fn pdf(app: &mut CanvasApp, path: &Path) -> Vec<u8> {
    press(app, KeyCode::Char('p'), CTRL);
    let Some(Prompt::ExportPdf(offered)) = app.prompt.clone() else {
        panic!("Ctrl+P asks for a path, not {:?}", app.prompt);
    };
    for _ in offered.chars() {
        press(app, KeyCode::Backspace, NONE);
    }
    type_str(app, &path.display().to_string());
    press(app, KeyCode::Enter, NONE);
    assert!(app.status.starts_with("Exported PDF: "), "{}", app.status);
    std::fs::read(path).unwrap()
}

/// Leaves through `F6` and comes back the way the text viewer relaunches the canvas.
fn round_trip(mut app: CanvasApp) -> CanvasApp {
    press(&mut app, KeyCode::F(6), NONE);
    assert_eq!(app.exit, Some(ExitRequest::SwitchToText));
    let CanvasExit::SwitchToText {
        doc, view_state, ..
    } = app.into_exit()
    else {
        panic!("F6 switches to the text viewer");
    };
    launch(doc, Some(view_state))
}

/// A plain paragraph, one with a red word, a table whose style paints its first row white on
/// navy, and a paragraph of a link.
fn colourful() -> DocxDocument {
    let style = r#"<w:style w:type="table" w:styleId="Navy"><w:name w:val="Navy"/><w:tblStylePr w:type="firstRow"><w:rPr><w:b/><w:color w:val="FFFFFF"/></w:rPr><w:tcPr><w:shd w:val="clear" w:color="auto" w:fill="1F4E79"/></w:tcPr></w:tblStylePr></w:style>"#;
    let body = [
        para(&text_run("", "plain ink on the paper")),
        para(&text_run(r#"<w:b/><w:color w:val="FF0000"/>"#, "RED WORDS")),
        table("Navy", &["WHITE ON NAVY", "HEAD"]),
        para(&text_run("", "the end")),
        format!("<w:sectPr>{A4}</w:sectPr>"),
    ];
    raw_doc(style, &body.concat())
}

#[test]
fn alt_d_paints_dark_paper_in_both_views_and_keeps_the_colours_of_the_document() {
    let (light, dark) = (PaperPalette::LIGHT, PaperPalette::DARK);
    let mut app = launch(colourful(), None);
    let runs_before = all_runs(&app);
    let paper = (app.vt.paper_x + 3, 20);
    let table = app.doc.table(2).expect("the third block is the table");
    let head = (
        table.col_xs[1] + table.col_ws[1] - 8,
        table.y_top + table.row_ys[0] + table.row_hs[0] / 2,
    );
    let head = app.vt.doc_to_canvas(head.0, head.1);

    assert_eq!(pixel(&mut app, 0, 0), light.desk);
    assert_eq!(pixel(&mut app, paper.0, paper.1), light.paper);
    assert_eq!(pixel(&mut app, head.0, head.1), NAVY);
    assert!(painted(&mut app, light.ink.as_rgba()) > 0);
    let red = painted(&mut app, RED);
    assert!(red > 0, "the red words are painted red");
    frame(&mut app);

    press(&mut app, KeyCode::Char('d'), ALT);
    assert!(app.dark_paper);
    assert_eq!(app.status, "Dark paper: on");
    // The whole canvas is sent once, and an idle frame after it sends nothing.
    let repainted = frame(&mut app);
    assert!(
        repainted.contains("\x1b[7;6H\x1bP"),
        "the canvas is repainted from its top"
    );
    assert!(
        !frame(&mut app).contains("\x1bP"),
        "an idle frame sends no pixels"
    );

    assert_eq!(pixel(&mut app, 0, 0), dark.desk);
    assert_eq!(pixel(&mut app, paper.0, paper.1), dark.paper);
    assert!(
        painted(&mut app, dark.ink.as_rgba()) > 0,
        "plain text is light"
    );
    assert_eq!(painted(&mut app, light.paper), painted(&mut app, WHITE));
    // A run's own colour, the fill of the table style and its white text stay.
    assert_eq!(painted(&mut app, RED), red);
    assert_eq!(pixel(&mut app, head.0, head.1), NAVY);
    assert!(
        painted(&mut app, WHITE) > 0,
        "the styled header text is white"
    );
    // Nothing of the paper reaches the document.
    assert!(!app.dirty());
    assert_eq!(all_runs(&app), runs_before);

    // The print view: the desk in the corner, the sheet's top margin under it.
    press(&mut app, KeyCode::Char('v'), ALT);
    let sheet = (app.vt.px_w as i32 / 2, 40);
    assert_eq!(pixel(&mut app, 0, 0), dark.desk);
    assert_eq!(pixel(&mut app, sheet.0, sheet.1), dark.paper);
    assert_eq!(painted(&mut app, RED), red);
    assert!(painted(&mut app, dark.ink.as_rgba()) > 0);
    assert!(painted(&mut app, NAVY) > 0);
    frame(&mut app);
    assert!(!frame(&mut app).contains("\x1bP"));

    // The paper survives the text viewer.
    let mut app = round_trip(app);
    assert!(app.dark_paper && app.view_mode == ViewMode::Paginated);
    assert_eq!(pixel(&mut app, sheet.0, sheet.1), dark.paper);
    press(&mut app, KeyCode::Char('d'), ALT);
    assert_eq!(app.status, "Dark paper: off");
    assert_eq!(pixel(&mut app, 0, 0), light.desk);
    assert_eq!(pixel(&mut app, sheet.0, sheet.1), light.paper);
    press(&mut app, KeyCode::Char('v'), ALT);
    assert_eq!(pixel(&mut app, paper.0, paper.1), light.paper);
    assert_eq!(painted(&mut app, RED), red);
}

/// What `F8` paints for the paragraphs of `app`: 4 pixels a space, 11 a tab, 14 a line break
/// and 24 the end of a paragraph.
fn mark_pixels(app: &CanvasApp) -> usize {
    let texts = app.doc.para_focuses().into_iter();
    let texts = texts.map(|at| app.doc.para_at(at).unwrap().text());
    let marks = texts.map(|text| {
        let count = |ch: char| text.matches(ch).count();
        count(' ') * 4 + count('\t') * 11 + count('\n') * 14 + 24
    });
    marks.sum()
}

#[test]
fn f8_marks_spaces_tabs_breaks_and_paragraph_ends_without_moving_the_text() {
    let body = [
        para(r#"<w:r><w:t xml:space="preserve">one two</w:t><w:br/><w:t>three</w:t></w:r>"#),
        table("TableGrid", &["in a cell", ""]),
        para(&text_run("", "last")),
        format!("<w:sectPr>{A4}</w:sectPr>"),
    ];
    let mut app = launch(raw_doc("", &body.concat()), None);
    let mark = PaperPalette::LIGHT.invisible;
    assert_eq!(app.doc.para(0).unwrap().text(), "one two\nthree");
    let shape = |app: &CanvasApp| {
        let paras = app.doc.para_focuses().into_iter();
        let heights: Vec<i32> = paras
            .map(|at| app.doc.para_at(at).unwrap().height)
            .collect();
        (heights, app.doc.height, app.caret(), app.caret_cell())
    };
    let before = shape(&app);
    assert_eq!(painted(&mut app, mark), 0);
    frame(&mut app);

    press(&mut app, KeyCode::F(8), NONE);
    assert!(app.show_invisibles);
    assert_eq!(app.status, "Invisibles: on");
    assert!(
        frame(&mut app).contains("\x1b[7;6H\x1bP"),
        "the canvas is repainted"
    );
    assert!(
        !frame(&mut app).contains("\x1bP"),
        "an idle frame sends no pixels"
    );
    // Three spaces, a line break and four paragraph ends, two of them in the cells.
    assert_eq!(mark_pixels(&app), 3 * 4 + 14 + 4 * 24);
    assert_eq!(painted(&mut app, mark), mark_pixels(&app));
    assert_eq!(shape(&app), before, "the marks take no room");
    assert!(!app.dirty());

    // Each kind of mark is its own: a space adds a dot, a tab an arrow, Enter a pilcrow.
    let mut expected = painted(&mut app, mark);
    for (key, pixels) in [
        (KeyCode::Char(' '), 4),
        (KeyCode::Tab, 11),
        (KeyCode::Enter, 24),
    ] {
        press(&mut app, key, NONE);
        expected += pixels;
        assert_eq!(painted(&mut app, mark), expected, "after {key:?}");
    }
    assert_eq!(painted(&mut app, mark), mark_pixels(&app));
    for _ in 0..3 {
        press(&mut app, KeyCode::Char('z'), CTRL);
    }
    assert_eq!(shape(&app), before);

    // The print view marks the same text, and the marks survive the text viewer.
    press(&mut app, KeyCode::Char('v'), ALT);
    assert_eq!(painted(&mut app, mark), mark_pixels(&app));
    let mut app = round_trip(app);
    assert!(app.show_invisibles);
    assert_eq!(painted(&mut app, mark), mark_pixels(&app));
    // On dark paper the marks are of its own muted colour (measure the F8 delta so
    // antialiased glyph edge pixels on any host font cannot alias the palette grays).
    press(&mut app, KeyCode::Char('d'), ALT);
    let dark_with_marks = painted(&mut app, PaperPalette::DARK.invisible);
    let light_with_marks = painted(&mut app, mark);

    press(&mut app, KeyCode::F(8), NONE);
    assert_eq!(app.status, "Invisibles: off");
    assert_eq!(
        painted(&mut app, mark),
        light_with_marks,
        "turning F8 off on dark paper removes no light-palette mark pixels"
    );
    assert_eq!(
        dark_with_marks - painted(&mut app, PaperPalette::DARK.invisible),
        mark_pixels(&app)
    );
}

#[test]
fn a_pdf_is_the_same_bytes_whatever_the_paper_and_the_marks() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = launch(colourful(), None);
    type_str(&mut app, "typed draft ");
    let print = pdf(&mut app, &dir.path().join("print.pdf"));
    assert!(print.starts_with(b"%PDF-"));

    press(&mut app, KeyCode::Char('d'), ALT);
    let dark = pdf(&mut app, &dir.path().join("dark.pdf"));
    assert!(dark == print, "dark paper never reaches the PDF");
    press(&mut app, KeyCode::Char('d'), ALT);

    press(&mut app, KeyCode::F(8), NONE);
    let marked = pdf(&mut app, &dir.path().join("marked.pdf"));
    assert!(marked == print, "the marks never reach the PDF");

    press(&mut app, KeyCode::Char('d'), ALT);
    press(&mut app, KeyCode::Char('v'), ALT);
    assert!(app.dark_paper && app.show_invisibles);
    let both = pdf(&mut app, &dir.path().join("both.pdf"));
    assert!(both == print, "neither does from the print view");
}

fn run(text: &str) -> StyledRunInput {
    StyledRunInput {
        text: text.to_string(),
        ..StyledRunInput::default()
    }
}

/// A paragraph that starts bold, italic and crimson, a plain one, one that starts with a bold
/// link, and a table with text in its first cell.
fn painter_doc() -> DocxDocument {
    let after = |path: &str, runs: Vec<StyledRunInput>| DocEdit::InsertParagraphAfter {
        after_path: Some(path.to_string()),
        runs,
        heading_level: None,
        align: None,
        style_id: None,
        list: None,
    };
    let styled = StyledRunInput {
        bold: true,
        italic: true,
        color: Some(CRIMSON.to_string()),
        ..run("styled")
    };
    let link = StyledRunInput {
        underline: true,
        hyperlink: Some("https://example.com/".to_string()),
        ..run("linked")
    };
    let edits = [
        after("/body/p[1]", vec![styled, run(" source words")]),
        after("/body/p[2]", vec![run("second paragraph of plain words")]),
        after("/body/p[3]", vec![link, run(" after the link")]),
        DocEdit::InsertTable {
            after_path: Some("/body/p[4]".to_string()),
            rows: 1,
            cols: 2,
        },
        DocEdit::SetParagraph {
            path: "/body/tbl[1]/tr[1]/tc[1]/p[1]".to_string(),
            runs: vec![run("cellular words here")],
            align: None,
            spacing: None,
            indent: None,
            page_break_before: None,
            preserve_base_style: true,
            edit_hyperlinks: false,
        },
    ];
    let doc = edited(&DocxDocument::create_blank().unwrap(), &edits);
    // The blank document's own first paragraph goes: the styled one is the first block.
    edited(
        &doc,
        &[DocEdit::DeleteParagraph {
            path: "/body/p[1]".to_string(),
        }],
    )
}

/// Bold, italic and crimson, as the painter's source is.
fn sampled(run: &StyledRunInput) -> bool {
    run.bold && run.italic && run.color.as_deref() == Some(CRIMSON)
}

/// Puts the caret in the styled word and arms the painter with `Alt+F`.
fn arm(app: &mut CanvasApp) {
    let source = cell_of_word(app, Focus::Paragraph(0), "styled");
    click(app, source);
    press(app, KeyCode::Char('f'), ALT);
    assert!(app.format_painter.is_some(), "{}", app.status);
    assert!(app.ribbon_snapshot().format_painter);
}

fn cell_focus(app: &CanvasApp) -> Focus {
    let block = (0..app.doc.blocks.len()).find(|&i| app.doc.table(i).is_some());
    Focus::Cell {
        block: block.expect("the document has a table"),
        row: 0,
        col: 0,
        para: 0,
    }
}

#[test]
fn alt_f_paints_the_format_on_a_clicked_word_and_a_dragged_selection_as_one_undo_step() {
    let mut app = launch(painter_doc(), None);
    let (second, third) = (Focus::Paragraph(1), Focus::Paragraph(2));
    let before = all_runs(&app);
    assert!(sampled(&before[0][0]) && !app.ribbon_snapshot().format_painter);

    // A click paints the word under it, once.
    arm(&mut app);
    let word = cell_of_word(&mut app, second, "paragraph");
    click(&mut app, word);
    assert!(app.format_painter.is_none(), "the painter lets go");
    assert!(!app.ribbon_snapshot().format_painter);
    let painted = runs(&app, second);
    let texts: Vec<&str> = painted.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(texts, ["second ", "paragraph", " of plain words"]);
    assert!(sampled(&painted[1]) && !sampled(&painted[0]) && !sampled(&painted[2]));
    assert_eq!(app.doc.para(1).unwrap().selection(), None);
    // Another click is a click again.
    let word = cell_of_word(&mut app, second, "plain");
    click(&mut app, word);
    assert_eq!(runs(&app, second), painted);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(all_runs(&app), before, "one undo step");
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(runs(&app, second), painted);
    press(&mut app, KeyCode::Char('z'), CTRL);

    // A drag from the second paragraph into the link of the third paints what it selects; the
    // link keeps its target and the painted text gets none.
    arm(&mut app);
    let from = cell_of_word(&mut app, second, "paragraph");
    let to = cell_of_word(&mut app, third, "after");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), from);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), to);
    let selected = [1, 2].map(|i| app.doc.para(i).unwrap().selection().unwrap());
    assert!(selected[0].0 > 0 && selected[1].0 == 0 && selected[1].1 > "linked".len());
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), to);
    assert!(app.format_painter.is_none());
    for (block, (start, end)) in [1, 2].into_iter().zip(selected) {
        let p = app.doc.para(block).unwrap();
        assert!(p.runs_in(start, end).iter().all(sampled), "block {block}");
        let rest = [p.runs_in(0, start), p.runs_in(end, p.text().len())].concat();
        assert!(!rest.iter().any(sampled), "block {block}");
        assert_eq!(
            p.text(),
            before[block]
                .iter()
                .map(|r| r.text.as_str())
                .collect::<String>()
        );
    }
    let linked = runs(&app, third);
    assert_eq!(linked[0].text, "linked");
    assert_eq!(linked[0].hyperlink.as_deref(), Some("https://example.com/"));
    assert!(linked[1..].iter().all(|r| r.hyperlink.is_none()));
    assert!(runs(&app, second).iter().all(|r| r.hyperlink.is_none()));
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(all_runs(&app), before, "one undo step for both paragraphs");

    // The format of a link is picked up without where it goes.
    let source = cell_of_word(&mut app, third, "linked");
    click(&mut app, source);
    assert!(app.style.hyperlink.is_some() && app.style.underline);
    press(&mut app, KeyCode::Char('f'), ALT);
    let word = cell_of_word(&mut app, second, "paragraph");
    click(&mut app, word);
    let painted = runs(&app, second);
    assert!(painted[1].underline && painted[1].hyperlink.is_none());
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(all_runs(&app), before);
}

#[test]
fn alt_f_paints_table_cells_in_both_views() {
    let mut app = launch(painter_doc(), None);
    let cell = cell_focus(&app);
    let before = all_runs(&app);

    arm(&mut app);
    let word = cell_of_word(&mut app, cell, "cellular");
    click(&mut app, word);
    let painted = runs(&app, cell);
    assert_eq!(painted[0].text, "cellular");
    assert!(sampled(&painted[0]) && !painted[1..].iter().any(sampled));
    assert_eq!(app.focus(), cell);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(all_runs(&app), before);

    // In the print view: a drag inside the cell, then a click on a word of the body.
    arm(&mut app);
    press(&mut app, KeyCode::Char('v'), ALT);
    assert!(
        app.format_painter.is_some(),
        "the painter stays armed across views"
    );
    let from = cell_of_word(&mut app, cell, "cellular");
    let to = cell_of_word(&mut app, cell, "here");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), from);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), to);
    let (start, end) = app.doc.para_at(cell).unwrap().selection().unwrap();
    assert!(start < "cellular".len() && end > "cellular words".len());
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), to);
    assert!(app.format_painter.is_none());
    let p = app.doc.para_at(cell).unwrap();
    assert!(p.runs_in(start, end).iter().all(sampled));
    assert!(!p.runs_in(0, start).iter().any(sampled));
    assert!(!p.runs_in(end, p.text().len()).iter().any(sampled));
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(all_runs(&app), before);

    arm(&mut app);
    let word = cell_of_word(&mut app, Focus::Paragraph(1), "paragraph");
    click(&mut app, word);
    assert!(sampled(&runs(&app, Focus::Paragraph(1))[1]));
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(all_runs(&app), before);
}

#[test]
fn alt_f_keeps_the_composed_syllable_and_lets_go_on_esc_f6_and_an_image() {
    // The syllable being composed is committed, not lost, and its format is what is picked up.
    let mut app = launch(DocxDocument::create_blank().unwrap(), None);
    press(&mut app, KeyCode::Char('b'), CTRL);
    press(&mut app, KeyCode::F(2), NONE);
    type_str(&mut app, "gks");
    assert_eq!(app.doc.para(0).unwrap().preedit, Some((0, 3)));
    press(&mut app, KeyCode::Char('f'), ALT);
    let composed = app.doc.para(0).unwrap();
    assert_eq!((composed.text().as_str(), composed.preedit), ("한", None));
    assert!(app.format_painter.is_some() && app.ribbon_snapshot().format_painter);
    // The next letter starts a new syllable.
    type_str(&mut app, "r");
    assert_eq!(app.doc.para(0).unwrap().text(), "한ㄱ");

    // Alt+F again and Esc let go; Esc leaves the text as it is.
    press(&mut app, KeyCode::Char('f'), ALT);
    assert!(app.format_painter.is_none());
    assert_eq!(app.status, "Format painter off");
    press(&mut app, KeyCode::Char('f'), ALT);
    assert!(app.format_painter.is_some());
    press(&mut app, KeyCode::Esc, NONE);
    assert!(app.format_painter.is_none() && !app.ribbon_snapshot().format_painter);
    assert_eq!(app.doc.para(0).unwrap().text(), "한ㄱ");

    // F6 lets go: the painter does not come back from the text viewer.
    let mut app = launch(painter_doc(), None);
    arm(&mut app);
    let mut app = round_trip(app);
    assert!(app.format_painter.is_none());
    let before = all_runs(&app);
    let word = cell_of_word(&mut app, Focus::Paragraph(1), "paragraph");
    click(&mut app, word);
    assert_eq!(all_runs(&app), before);

    // A click on an image selects it as ever, paints nothing and lets go.
    let dir = tempfile::tempdir().unwrap();
    let picture = dir.path().join("pic.png");
    let pixels = image::RgbImage::from_pixel(64, 48, image::Rgb([220, 30, 30]));
    pixels.save(&picture).unwrap();
    click(&mut app, word);
    press(&mut app, KeyCode::Char('i'), ALT);
    type_str(&mut app, &picture.display().to_string());
    press(&mut app, KeyCode::Enter, NONE);
    assert!(app.status.starts_with("Inserted image"), "{}", app.status);
    let host = (0..app.doc.blocks.len())
        .find(|&i| app.doc.para(i).is_some_and(|p| !p.images.is_empty()))
        .expect("a paragraph holds the image");
    let before = all_runs(&app);
    arm(&mut app);
    let p = app.doc.para(host).unwrap();
    let (x, y, w, h) = p.images[0].rect;
    let on_image = app
        .vt
        .doc_to_cell(p.x_left + x + w / 2, p.y_top + y + h / 2);
    click(&mut app, on_image.expect("the image is on screen"));
    assert!(app.format_painter.is_none());
    assert_eq!(app.status, "Format painter off");
    assert_eq!(
        app.focus(),
        Focus::Image {
            block: host,
            image_idx: 0
        }
    );
    assert_eq!(all_runs(&app), before);
    assert_eq!(app.doc.para(host).unwrap().images.len(), 1);
}

/// Two sections of one page each, with the headers "Chapter one" and "Chapter two".
fn two_sections() -> DocxDocument {
    let body = [
        para(&format!(
            "<w:pPr><w:sectPr>{A4}</w:sectPr></w:pPr>{}",
            text_run("", "the first section")
        )),
        para(&text_run("", "the second section")),
        format!("<w:sectPr>{A4}</w:sectPr>"),
    ];
    let header = |section: usize, text: &str| DocEdit::SetHeaderFooter {
        section_index: Some(section),
        kind: HeaderFooterKind::Header,
        slot: HeaderFooterSlot::Default,
        action: HeaderFooterAction::Set {
            text_runs: vec![run(text)],
            align: None,
            page_numbers: None,
        },
    };
    let edits = [header(0, "Chapter one"), header(1, "Chapter two")];
    edited(&raw_doc("", &body.concat()), &edits)
}

/// The text of the default header of each section.
fn headers(doc: &DocxDocument) -> Vec<String> {
    let text = |blocks: &[BodyBlock]| {
        let paras = blocks.iter().filter_map(|b| match b {
            BodyBlock::Paragraph(p) => Some(p.text.as_str()),
            _ => None,
        });
        paras.collect::<String>()
    };
    let of = |section: &bitefoundry_docx::SectionSetup| {
        let mut refs = section.header_refs.iter();
        let found = refs.find(|r| r.slot == HeaderFooterSlot::Default);
        found.map_or(String::new(), |r| text(&r.blocks))
    };
    doc.sections().iter().map(of).collect()
}

/// The terminal cells whose centre is on the first page, with the page point under each.
fn page_cells(app: &mut CanvasApp) -> Vec<((u16, u16), (i32, i32))> {
    app.paint();
    let (layout, view) = app.page_view().expect("the pages are laid out");
    let bottom = layout.pages[0].height_px;
    let mut cells = Vec::new();
    for row in app.layout.doc.y..app.layout.doc.bottom() {
        for column in app.layout.doc.x..app.layout.doc.right() {
            let (px, py) = app.vt.cell_to_canvas(column, row).unwrap();
            let (x, y) = view.to_doc(px, py);
            if (0..layout.max_page_w_px).contains(&x) && (0..bottom).contains(&y) {
                cells.push(((column, row), (x, y)));
            }
        }
    }
    cells
}

#[test]
fn a_click_on_a_header_of_the_print_view_edits_the_header_of_that_section() {
    let mut app = launch(two_sections(), None);
    assert_eq!(headers(app.docx()), ["Chapter one", "Chapter two"]);
    press(&mut app, KeyCode::Char('v'), ALT);
    app.dispatch_command(docx_cli::canvas::chrome_contract::RibbonCommand::ScrollHome);
    let cells = page_cells(&mut app);
    let (layout, _) = app.page_view().unwrap();
    assert_eq!(layout.pages.len(), 2);
    assert_eq!(
        layout
            .pages
            .iter()
            .map(|p| p.section_index)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    let (_, top, _, height) = layout.pages[0].header.as_ref().unwrap().rect_px;
    let story = (0, HeaderFooterKind::Header, HeaderFooterSlot::Default);
    let on_header = cells
        .iter()
        .find(|(_, (x, y))| layout.hit_test_header_footer(*x, *y) == Some(story));
    let (on_header, _) = *on_header.expect("a cell is on the header");
    // The margin above the header, and the band beside its text box.
    let beside = cells.iter().filter(|(_, (x, y))| {
        let in_band = (top..top + height).contains(y);
        (*y < top || in_band) && layout.hit_test_header_footer(*x, *y).is_none()
    });
    let beside: Vec<(u16, u16)> = beside.map(|(cell, _)| *cell).collect();
    let above = beside.iter().find(|cell| cell.1 < on_header.1);
    let above = *above.expect("a cell is on the margin above the header");
    let margin = beside.iter().find(|cell| cell.1 == on_header.1);
    let in_body = cell_of_word(&mut app, Focus::Paragraph(0), "section");

    click(&mut app, in_body);
    let caret = (app.focus(), app.caret());
    assert!(caret.0 == Focus::Paragraph(0) && caret.1 > 0);
    for outside in [Some(above), margin.copied()].into_iter().flatten() {
        click(&mut app, outside);
        assert_eq!(app.prompt, None, "click at {outside:?}");
        assert_eq!((app.focus(), app.caret()), caret, "click at {outside:?}");
    }

    click(&mut app, in_body);
    assert_eq!((app.focus(), app.caret()), caret);
    // The header opens its prompt; the body keeps its caret and no drag starts.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), on_header);
    assert_eq!(app.editing_story, None);
    click(&mut app, on_header);
    assert_eq!(app.editing_story, Some(story));
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), in_body);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), in_body);
    assert_eq!((app.focus(), app.caret()), caret);
    assert_eq!(app.doc.para(0).unwrap().selection(), None);

    press(&mut app, KeyCode::Char('a'), CTRL);
    app.paste("Edited one");
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(headers(app.docx()), ["Edited one", "Chapter two"]);
    assert_eq!((app.focus(), app.caret()), caret);

    // Alt+E still sets the header of the last section, also after a click that was cancelled.
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), on_header);
    assert_eq!(app.editing_story, None);
    click(&mut app, on_header);
    assert_eq!(app.editing_story, Some(story));
    press(&mut app, KeyCode::Esc, NONE);
    press(&mut app, KeyCode::Char('e'), ALT);
    app.dispatch_command(docx_cli::canvas::chrome_contract::RibbonCommand::NextSection);
    press(&mut app, KeyCode::Char('a'), CTRL);
    app.paste("Edited two");
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(headers(app.docx()), ["Edited one", "Edited two"]);

    // One undo step each.
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(headers(app.docx()), ["Edited one", "Chapter two"]);
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(headers(app.docx()), ["Chapter one", "Chapter two"]);
}
