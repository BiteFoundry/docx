//! v0.3.0 canvas editor: lists, rich tables (shading, vertical alignment, merged cells),
//! hyperlinks with bookmarks, and page breaks.

use docx_cli::canvas::chrome_contract::{ChromeHit, RibbonCommand as Cmd};
use std::path::{Path, PathBuf};

use bitefoundry_docx::{
    BodyBlock, CellVAlign, DocEdit, DocxDocument, EditOptions, InlineSegment, ListKind, OpcConfig,
    ParagraphData, PropChange, StyledRunInput, TableData, VMerge,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use cosmic_text::SwashCache;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::layout::{diff_to_edits, LIST_INDENT, PAGE_BREAK_H};
use docx_cli::canvas::render::paint_canvas;
use docx_cli::canvas::{CanvasApp, CanvasExit, CanvasLaunch, Focus, Prompt};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
const BORDER: [u8; 4] = [0x94, 0xA3, 0xB8, 0xFF];
const LINK_BLUE: [u8; 4] = [0x1D, 0x4E, 0xD8, 0xFF];

fn launch(doc: DocxDocument, path: Option<PathBuf>, pending_edits: Vec<DocEdit>) -> CanvasApp {
    let launch = CanvasLaunch {
        path,
        author: "tester".to_string(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Sixel,
            cell_px: (10, 20),
            cell_px_exact: true,
        },
        pending_edits,
        hangul_mode: false,
        dirty: false,
        view_state: Some(docx_cli::canvas::CanvasViewState {
            view_mode: docx_cli::canvas::ViewMode::Continuous,
            ..Default::default()
        }),
    };
    CanvasApp::new(doc, launch, (110, 32))
}

fn blank() -> CanvasApp {
    launch(DocxDocument::create_blank().unwrap(), None, Vec::new())
}

/// The fixture has three paragraphs (the first holds the bookmark `bm_client`), a table and a
/// last paragraph.
fn contract() -> CanvasApp {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/contract_kr.docx");
    launch(DocxDocument::open(&path).unwrap(), Some(path), Vec::new())
}

fn press(app: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
}

fn type_str(app: &mut CanvasApp, text: &str) {
    for ch in text.chars() {
        press(app, KeyCode::Char(ch), NONE);
    }
}

fn enter(app: &mut CanvasApp) {
    press(app, KeyCode::Enter, NONE);
}

fn alt(app: &mut CanvasApp, ch: char) {
    press(app, KeyCode::Char(ch), ALT);
}

fn ctrl(app: &mut CanvasApp, ch: char) {
    press(app, KeyCode::Char(ch), CTRL);
}

/// `Alt+T` inside a table, then one key of its menu.
fn table_key(app: &mut CanvasApp, key: char) {
    alt(app, 't');
    assert_eq!(app.prompt, Some(Prompt::TableAction));
    press(app, KeyCode::Char(key), NONE);
}

/// Left click, with `mods` held, on the terminal cell that shows document point `(x, y)`.
fn click(app: &mut CanvasApp, (x, y): (i32, i32), mods: KeyModifiers) {
    let (column, row) = app.vt.doc_to_cell(x, y).expect("the point is on screen");
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: mods,
        });
    }
}

fn click_cell(app: &mut CanvasApp, column: usize, row: u16) {
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: column as u16,
        row,
        modifiers: NONE,
    });
}

/// The canvas without the caret, whose colour is the link colour.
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

/// Painted pixel at document point `(x, y)`.
fn pixel(app: &CanvasApp, rgba: &[u8], x: i32, y: i32) -> [u8; 4] {
    let (px, py) = app.vt.doc_to_canvas(x, y);
    let at = (py as usize * app.vt.px_w as usize + px as usize) * 4;
    rgba[at..at + 4].try_into().unwrap()
}

/// `(kind, level, marker)` of body paragraph `idx`, if it is a list item.
fn list(app: &CanvasApp, idx: usize) -> Option<(ListKind, u8, String)> {
    let list = app.doc.para(idx)?.list.as_ref()?;
    Some((list.kind, list.level, list.marker.clone()))
}

fn markers(app: &CanvasApp) -> Vec<String> {
    let marker = |idx| list(app, idx).map_or(String::new(), |l| l.2);
    (0..app.doc.blocks.len()).map(marker).collect()
}

fn body_paragraphs(doc: &DocxDocument) -> Vec<&ParagraphData> {
    fn paragraph(b: &BodyBlock) -> Option<&ParagraphData> {
        match b {
            BodyBlock::Paragraph(p) => Some(p),
            BodyBlock::Table(_) => None,
        }
    }
    doc.blocks().iter().filter_map(paragraph).collect()
}

fn first_table(doc: &DocxDocument) -> &TableData {
    fn table(b: &BodyBlock) -> Option<&TableData> {
        match b {
            BodyBlock::Table(t) => Some(t),
            BodyBlock::Paragraph(_) => None,
        }
    }
    doc.blocks().iter().find_map(table).expect("a table")
}

fn document_xml(path: &Path) -> String {
    let doc = DocxDocument::open(path).unwrap();
    String::from_utf8(doc.read_part_bytes("word/document.xml").unwrap()).unwrap()
}

/// Leaves through `F6` and comes back with the unsaved edits.
fn through_text_viewer(mut app: CanvasApp) -> CanvasApp {
    press(&mut app, KeyCode::F(6), NONE);
    let CanvasExit::SwitchToText {
        doc,
        path,
        pending_edits,
        ..
    } = app.into_exit()
    else {
        panic!("F6 switches to the text viewer");
    };
    let back = launch(doc, path, pending_edits.clone());
    assert_eq!(diff_to_edits(&back.baseline, &back.doc), pending_edits);
    back
}

// ---- lists --------------------------------------------------------------------------------

#[test]
fn alt_u_and_alt_1_toggle_and_cycle_lists_with_undo_and_redo() {
    let mut app = blank();
    type_str(&mut app, "one");
    let plain_x = app.doc.para(0).unwrap().x_left;

    alt(&mut app, 'u');
    assert_eq!(list(&app, 0), Some((ListKind::Bullet, 0, "•".to_string())));
    // The text moves right by the hanging indent, and the caret with it.
    assert_eq!(app.doc.para(0).unwrap().x_left, plain_x + LIST_INDENT);
    assert_eq!(app.caret(), 3);
    ctrl(&mut app, 'z');
    assert_eq!(list(&app, 0), None);
    ctrl(&mut app, 'y');
    assert_eq!(list(&app, 0), Some((ListKind::Bullet, 0, "•".to_string())));
    alt(&mut app, 'u');
    assert_eq!(list(&app, 0), None);

    alt(&mut app, '1');
    assert_eq!(
        list(&app, 0),
        Some((ListKind::Decimal, 0, "1.".to_string()))
    );
    alt(&mut app, '1');
    assert_eq!(
        list(&app, 0),
        Some((ListKind::Ganada, 0, "가.".to_string()))
    );
    alt(&mut app, '1');
    assert_eq!(list(&app, 0), None);
    assert_eq!(app.doc.para(0).unwrap().x_left, plain_x);
}

#[test]
fn enter_continues_a_list_and_leaves_it_from_an_empty_item() {
    let mut app = blank();
    type_str(&mut app, "one");
    alt(&mut app, '1');
    enter(&mut app);
    type_str(&mut app, "two");
    enter(&mut app);
    type_str(&mut app, "three");
    assert_eq!(markers(&app), ["1.", "2.", "3."]);
    let id = |idx: usize| app.doc.para(idx).unwrap().list.as_ref().unwrap().num_id;
    assert!(
        id(0).is_some_and(|n| n < 0),
        "an unsaved list has a group id"
    );
    assert_eq!((id(0), id(0)), (id(1), id(2)));

    // An empty item ends the list instead of adding one more number.
    enter(&mut app);
    assert_eq!(markers(&app), ["1.", "2.", "3.", "4."]);
    enter(&mut app);
    assert_eq!(markers(&app), ["1.", "2.", "3.", ""]);
    assert_eq!((app.doc.blocks.len(), app.active), (4, 3));

    // The same for a Korean list, which starts counting on its own.
    type_str(&mut app, "ga");
    alt(&mut app, '1');
    alt(&mut app, '1');
    enter(&mut app);
    type_str(&mut app, "na");
    assert_eq!(markers(&app), ["1.", "2.", "3.", "가.", "나."]);
    ctrl(&mut app, 'z');
    ctrl(&mut app, 'z');
    assert_eq!(markers(&app), ["1.", "2.", "3.", "가."]);
    // Redoing the Enter brings the next item back.
    ctrl(&mut app, 'y');
    assert_eq!(markers(&app), ["1.", "2.", "3.", "가.", "나."]);
}

#[test]
fn tab_and_shift_tab_change_the_level_of_a_list_item_only() {
    let mut app = blank();
    type_str(&mut app, "one");
    alt(&mut app, '1');
    enter(&mut app);
    type_str(&mut app, "two");
    let level0_x = app.doc.para(1).unwrap().x_left;

    press(&mut app, KeyCode::Tab, NONE);
    assert_eq!(
        list(&app, 1),
        Some((ListKind::Decimal, 1, "1.1.".to_string()))
    );
    assert_eq!(app.doc.para(1).unwrap().x_left, level0_x + LIST_INDENT);
    assert_eq!(app.doc.para(1).unwrap().text(), "two");
    for _ in 0..12 {
        press(&mut app, KeyCode::Tab, NONE);
    }
    assert_eq!(list(&app, 1).map(|l| l.1), Some(8));
    for _ in 0..8 {
        press(&mut app, KeyCode::BackTab, SHIFT);
    }
    assert_eq!(
        list(&app, 1),
        Some((ListKind::Decimal, 0, "2.".to_string()))
    );
    // Back from the first level leaves the list.
    press(&mut app, KeyCode::BackTab, SHIFT);
    assert_eq!(list(&app, 1), None);
    // Outside a list Tab is a tab character again.
    press(&mut app, KeyCode::Tab, NONE);
    assert_eq!(app.doc.para(1).unwrap().text(), "two\t");
}

#[test]
fn the_toolbar_list_badges_are_clickable_and_a_selection_lists_every_paragraph() {
    let mut app = blank();
    type_str(&mut app, "one");
    enter(&mut app);
    type_str(&mut app, "two");
    app.resize(650, 32);
    for cmd in [Cmd::Bullets, Cmd::Numbering] {
        app.chrome();
        let i = app
            .ribbon
            .overflow
            .iter()
            .position(|e| e.command == cmd)
            .unwrap();
        let overflow = app.hits.find_rect(|h| *h == ChromeHit::Overflow).unwrap();
        click_cell(&mut app, overflow.x as usize, overflow.y);
        for _ in 0..i {
            press(&mut app, KeyCode::Down, NONE);
        }
        press(&mut app, KeyCode::Enter, NONE);
        assert_eq!(
            markers(&app),
            ["", if cmd == Cmd::Bullets { "•" } else { "1." }]
        );
        ctrl(&mut app, 'z');
    }
    app.dispatch_command(Cmd::CompactToolbar);
    let snap = app.ribbon_snapshot();
    assert_eq!(snap.align, Some(bitefoundry_docx::ParagraphAlign::Left));
    assert_eq!(
        [snap.bold, snap.italic, snap.underline, snap.strike],
        [docx_cli::canvas::ribbon::TriState::Off; 4]
    );
    for (cmd, label) in [
        (Cmd::Bullets, "•"),
        (Cmd::Numbering, "1."),
        (Cmd::Numbering, "가."),
    ] {
        app.chrome();
        let r = app
            .hits
            .find_rect(|h| *h == ChromeHit::Button(cmd))
            .unwrap();
        click_cell(&mut app, r.x as usize, r.y);
        assert_eq!(markers(&app), ["", label]);
    }
    ctrl(&mut app, 'a');
    alt(&mut app, 'u');
    assert_eq!(markers(&app), ["•", "•"]);
    ctrl(&mut app, 'z');
    assert_eq!(markers(&app), ["", "가."]);
}

#[test]
fn lists_are_saved_as_one_continuous_list_each_and_survive_the_text_viewer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lists.docx");
    let mut app = blank();
    type_str(&mut app, "one");
    alt(&mut app, '1');
    enter(&mut app);
    type_str(&mut app, "two");
    enter(&mut app);
    type_str(&mut app, "sub");
    press(&mut app, KeyCode::Tab, NONE);
    enter(&mut app);
    type_str(&mut app, "three");
    press(&mut app, KeyCode::BackTab, SHIFT);
    enter(&mut app);
    enter(&mut app);
    type_str(&mut app, "ga");
    alt(&mut app, '1');
    alt(&mut app, '1');
    enter(&mut app);
    type_str(&mut app, "na");
    enter(&mut app);
    enter(&mut app);
    type_str(&mut app, "dot");
    alt(&mut app, 'u');
    let expected = ["1.", "2.", "2.1.", "3.", "가.", "나.", "•"];
    assert_eq!(markers(&app), expected);

    let mut app = through_text_viewer(app);
    assert_eq!(markers(&app), expected);

    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    assert!(!app.dirty());
    // The canvas shows the saved lists exactly as it showed the unsaved ones.
    assert_eq!(markers(&app), expected);

    let reopened = DocxDocument::open(&path).unwrap();
    let paragraphs = body_paragraphs(&reopened);
    let saved: Vec<(&str, i32)> = paragraphs
        .iter()
        .filter_map(|p| p.list.as_ref())
        .map(|l| (l.marker.as_str(), l.num_id))
        .collect();
    let saved_markers: Vec<&str> = saved.iter().map(|s| s.0).collect();
    assert_eq!(saved_markers, expected);
    let ids: Vec<i32> = saved.iter().map(|s| s.1).collect();
    assert!(ids.iter().all(|&id| id > 0));
    assert!(ids[..4].iter().all(|&id| id == ids[0]), "one decimal list");
    assert_eq!(ids[4], ids[5], "one Korean list");
    assert!(ids[0] != ids[4] && ids[4] != ids[6] && ids[0] != ids[6]);

    // A new item of a saved list continues its numbering in the file too.
    press(&mut app, KeyCode::End, CTRL);
    press(&mut app, KeyCode::Up, NONE);
    press(&mut app, KeyCode::End, NONE);
    enter(&mut app);
    type_str(&mut app, "da");
    assert_eq!(markers(&app)[4..7], ["가.", "나.", "다."]);
    app.save(path.clone());
    let reopened = DocxDocument::open(&path).unwrap();
    let korean: Vec<String> = body_paragraphs(&reopened)
        .iter()
        .filter_map(|p| p.list.as_ref())
        .filter(|l| l.num_id == ids[4])
        .map(|l| l.marker.clone())
        .collect();
    assert_eq!(korean, ["가.", "나.", "다."]);
}

// ---- rich tables ----------------------------------------------------------------------------

fn cell_path(row: usize, col: usize) -> String {
    format!("/body/tbl[1]/tr[{row}]/tc[{col}]")
}

/// A 3x3 table after an empty paragraph. `a1` is merged down over two rows, shaded green and
/// centred vertically; `b1` is red and bottom-aligned next to the taller `c1`; `b3` is merged
/// right over two columns.
fn rich_table() -> DocxDocument {
    let text = |row: usize, col: usize, text: &str| DocEdit::SetParagraph {
        path: format!("{}/p[1]", cell_path(row, col)),
        runs: vec![StyledRunInput {
            text: text.to_string(),
            ..StyledRunInput::default()
        }],
        align: None,
        spacing: None,
        indent: None,
        page_break_before: None,
        preserve_base_style: true,
        edit_hyperlinks: false,
    };
    let style = |row: usize, col: usize, fill: &str, v_align: CellVAlign| DocEdit::TableStyleCell {
        margins: None,
        text_direction: None,
        no_wrap: None,
        cell_path: cell_path(row, col),
        shading: PropChange::Set(fill.to_string()),
        v_align: PropChange::Set(v_align),
        borders: None,
    };
    let merge = |rows: (usize, usize), cols: (usize, usize)| DocEdit::TableMergeCells {
        table_path: "/body/tbl[1]".to_string(),
        start_row: rows.0,
        start_col: cols.0,
        end_row: rows.1,
        end_col: cols.1,
    };
    let edits = [
        DocEdit::InsertTable {
            after_path: Some("/body/p[1]".to_string()),
            rows: 3,
            cols: 3,
        },
        text(1, 1, "M"),
        text(1, 2, "b1"),
        text(1, 3, "c1\nc1\nc1"),
        text(2, 2, "b2"),
        style(1, 1, "00FF00", CellVAlign::Center),
        style(1, 2, "FF0000", CellVAlign::Bottom),
        merge((1, 2), (1, 1)),
        merge((3, 3), (2, 3)),
    ];
    let opts = EditOptions {
        author: "tester".to_string(),
        timestamp_utc: None,
        strip_signatures: true,
        force_unprotect: false,
        track_all_changes: false,
    };
    let blank = DocxDocument::create_blank().unwrap();
    let (bytes, _) = blank.apply_edits_bytes(&edits, &opts).unwrap();
    DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap()
}

#[test]
fn a_loaded_table_paints_shading_and_merged_cells_and_aligns_text_vertically() {
    let mut app = launch(rich_table(), None, Vec::new());
    let rgba = paint(&mut app);
    let t = app.doc.table(1).unwrap();
    assert_eq!(t.rows[1].cells[0].v_merge, Some(VMerge::Continue));
    assert_eq!(t.rows[0].cells[0].shading.as_deref(), Some("00FF00"));
    assert_eq!(t.rows[0].cells[1].v_align, Some(CellVAlign::Bottom));

    // `a1` covers the first two rows of the first column, with no line where the rows meet.
    let a1 = t.footprint(0, 0);
    assert_eq!((a1.row_span, a1.col_span), (2, 1));
    let (x, y, w, h) = t.cell_rect(&a1);
    assert_eq!(h, t.row_hs[0] + t.row_hs[1]);
    let right = x + w - 6;
    for dy in [3, t.row_hs[0], h - 3] {
        assert_eq!(
            pixel(&app, &rgba, right, t.y_top + y + dy),
            [0, 0xFF, 0, 0xFF]
        );
    }
    // Its text is centred in the merged height, and the red cell's sits at the bottom.
    let m = &t.rows[0].cells[0].paras[0];
    assert_eq!(m.y_top - t.y_top - y, (h - m.height) / 2);
    let b1 = &t.rows[0].cells[1].paras[0];
    assert!(t.row_hs[0] > b1.height + 20, "c1 makes the first row tall");
    assert_eq!(t.row_hs[0], t.rows[0].cells[2].paras[0].height);
    assert_eq!(b1.y_top + b1.height, t.y_top + t.row_hs[0]);
    let (bx, bw) = t.cell_span(0, 1);
    assert_eq!(
        pixel(&app, &rgba, bx + bw - 6, t.y_top + 4),
        [0xFF, 0, 0, 0xFF]
    );
    // The first row keeps its tint where no shading is set, and the grid its lines.
    let (cx, cw) = t.cell_span(0, 2);
    assert_eq!(
        pixel(&app, &rgba, cx + cw - 6, t.y_top + 4),
        [0xF8, 0xFA, 0xFC, 0xFF]
    );
    assert_eq!(pixel(&app, &rgba, cx + 20, t.y_top + t.row_ys[1]), BORDER);

    // `b3` covers the last two columns of the last row.
    let b3 = t.footprint(2, 1);
    assert_eq!((b3.col_start, b3.col_span, b3.row_span), (1, 2, 1));
    assert_eq!(t.cell_rect(&b3).2, bw + cw);

    // A point in the lower half of `a1` is `a1`, by geometry and by mouse.
    assert_eq!(t.cell_at(x + 5, y + t.row_hs[0] + 5), Some((0, 0)));
    let lower_half = (x + w / 2, t.y_top + y + t.row_hs[0] + t.row_hs[1] / 2);
    click(&mut app, lower_half, NONE);
    assert_eq!(
        app.focus(),
        Focus::Cell {
            block: 1,
            row: 0,
            col: 0,
            para: 0
        }
    );
}

#[test]
fn tab_and_the_arrows_pass_over_the_cells_a_merge_continues_into() {
    let mut app = launch(rich_table(), None, Vec::new());
    let cell = |row, col| Focus::Cell {
        block: 1,
        row,
        col,
        para: 0,
    };
    press(&mut app, KeyCode::Down, NONE);
    assert_eq!(app.focus(), cell(0, 0));

    let mut walk = Vec::new();
    for _ in 0..6 {
        press(&mut app, KeyCode::Tab, NONE);
        let Focus::Cell { row, col, .. } = app.focus() else {
            panic!("Tab stays in the table");
        };
        walk.push((row, col));
    }
    // Row 2 starts at its second cell: the first belongs to `a1`.
    assert_eq!(walk, [(0, 1), (0, 2), (1, 1), (1, 2), (2, 0), (2, 1)]);
    for _ in 0..4 {
        press(&mut app, KeyCode::BackTab, SHIFT);
    }
    assert_eq!(app.focus(), cell(0, 2));
    press(&mut app, KeyCode::BackTab, SHIFT);
    press(&mut app, KeyCode::BackTab, SHIFT);
    assert_eq!(app.focus(), cell(0, 0));
    // Down from `a1` lands below the merge.
    press(&mut app, KeyCode::Down, NONE);
    assert_eq!(app.focus(), cell(2, 0));
    press(&mut app, KeyCode::Up, NONE);
    assert_eq!(app.focus(), cell(0, 0));
}

#[test]
fn alt_t_shades_aligns_merges_and_splits_cells_with_undo_redo_and_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rich.docx");
    let mut app = launch(rich_table(), None, Vec::new());
    alt(&mut app, 't');
    // A paragraph has no table menu; this one is for the cells.
    app.prompt = None;
    let b2 = Focus::Cell {
        block: 1,
        row: 1,
        col: 1,
        para: 0,
    };
    press(&mut app, KeyCode::Down, NONE);
    for _ in 0..3 {
        press(&mut app, KeyCode::Tab, NONE);
    }
    assert_eq!(app.focus(), b2);
    alt(&mut app, 't');
    assert!(app.status_text().contains("(H) shade · (V) align"));
    assert!(app.status_text().contains("(M) merge · (P) split"));
    assert!(app.status_text().contains("(R) row below · (D) delete row"));
    press(&mut app, KeyCode::Esc, NONE);

    let shading = |app: &CanvasApp| {
        let cell = &app.doc.table(1).unwrap().rows[1].cells[1];
        (cell.shading.clone(), cell.v_align)
    };
    // H: the fills in turn, then none.
    table_key(&mut app, 'h');
    assert_eq!(shading(&app).0.as_deref(), Some("E2E8F0"));
    assert_eq!(app.focus(), b2);
    assert_eq!(
        app.doc.table(1).unwrap().rows[1].cells[1].paras[0].text(),
        "b2"
    );
    let rgba = paint(&mut app);
    let t = app.doc.table(1).unwrap();
    let (x, y, w, _) = t.cell_rect(&t.footprint(1, 1));
    assert_eq!(
        pixel(&app, &rgba, x + w - 6, t.y_top + y + 4),
        [0xE2, 0xE8, 0xF0, 0xFF]
    );
    ctrl(&mut app, 'z');
    assert_eq!(shading(&app).0, None);
    ctrl(&mut app, 'y');
    assert_eq!(shading(&app).0.as_deref(), Some("E2E8F0"));
    for expected in [Some("FEF9C3"), Some("DCFCE7"), Some("DBEAFE"), None] {
        table_key(&mut app, 'h');
        assert_eq!(shading(&app).0.as_deref(), expected);
    }
    table_key(&mut app, 'h');

    // V: centre, bottom, top.
    for expected in [CellVAlign::Center, CellVAlign::Bottom, CellVAlign::Top] {
        table_key(&mut app, 'v');
        assert_eq!(shading(&app).1, Some(expected));
    }
    table_key(&mut app, 'v');
    assert_eq!(app.status, "Cell aligned: center");

    // M: `b2` takes `c2` in; P splits them again.
    table_key(&mut app, 'm');
    assert_eq!(app.status, "Cells merged");
    let merged = app.doc.table(1).unwrap().footprint(1, 1);
    assert_eq!((merged.col_start, merged.col_span), (1, 2));
    ctrl(&mut app, 'z');
    assert_eq!(app.doc.table(1).unwrap().footprint(1, 1).col_span, 1);
    assert_eq!(shading(&app).1, Some(CellVAlign::Center));
    ctrl(&mut app, 'y');
    assert_eq!(app.doc.table(1).unwrap().footprint(1, 1).col_span, 2);
    // Nothing is to the right of the merged cell.
    table_key(&mut app, 'm');
    assert_eq!(app.status, "No cell to the right to merge with");
    assert!(app.dirty());

    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    assert!(!app.dirty());
    let reopened = DocxDocument::open(&path).unwrap();
    let saved = first_table(&reopened);
    let cell = &saved.rows[1].cells[1];
    assert_eq!(cell.shading.as_deref(), Some("E2E8F0"));
    assert_eq!(cell.v_align, Some(CellVAlign::Center));
    assert_eq!(cell.grid_span, 2);
    let xml = document_xml(&path);
    assert!(xml.contains(r#"w:fill="E2E8F0""#) && xml.contains(r#"<w:vAlign w:val="center"/>"#));

    table_key(&mut app, 'p');
    assert_eq!(app.status, "Cell split");
    assert_eq!(app.doc.table(1).unwrap().footprint(1, 1).col_span, 1);
    // P on `a1` undoes the vertical merge the file came with.
    press(&mut app, KeyCode::Up, NONE);
    press(&mut app, KeyCode::BackTab, SHIFT);
    assert_eq!(
        app.focus(),
        Focus::Cell {
            block: 1,
            row: 0,
            col: 0,
            para: 0
        }
    );
    table_key(&mut app, 'p');
    assert_eq!(app.doc.table(1).unwrap().footprint(0, 0).row_span, 1);
    assert_eq!(app.doc.table(1).unwrap().master(1, 0), (1, 0));
    app.save(path.clone());
    let reopened = DocxDocument::open(&path).unwrap();
    let saved = first_table(&reopened);
    assert!(saved.rows[..2].iter().all(|row| row
        .cells
        .iter()
        .all(|c| c.grid_span == 1 && c.v_merge.is_none())));
    assert_eq!(saved.rows[0].cells[0].shading.as_deref(), Some("00FF00"));
}

// ---- hyperlinks and page breaks ---------------------------------------------------------------

/// Number of painted pixels of exactly `color`.
fn count(rgba: &[u8], color: [u8; 4]) -> usize {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|px| **px == color)
        .count()
}

/// Document point in the middle of the character at byte `offset` of body paragraph `idx`.
fn char_point(app: &mut CanvasApp, idx: usize, offset: usize) -> (i32, i32) {
    let p = app.doc.para_mut(idx).unwrap();
    let before = p.caret();
    p.set_caret(offset);
    let (x0, y, h) = p.caret_rect();
    p.set_caret(offset + 1);
    let (x1, ..) = p.caret_rect();
    p.set_caret(before);
    (p.x_left + (x0 + x1) / 2, p.y_top + y + h / 2)
}

fn link_of<'a>(app: &'a CanvasApp, idx: usize, text: &str) -> Option<&'a str> {
    let runs = &app.doc.para(idx).unwrap().runs;
    let run = runs
        .iter()
        .find(|r| r.text == text)
        .expect("a run of that text");
    run.hyperlink.as_deref()
}

#[test]
fn ctrl_k_links_the_selection_paints_it_blue_and_ctrl_click_shows_the_address() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("link.docx");
    let mut app = blank();
    type_str(&mut app, "see docs now");
    assert_eq!(count(&paint(&mut app), LINK_BLUE), 0);
    for _ in 0..4 {
        press(&mut app, KeyCode::Left, NONE);
    }
    for _ in 0..4 {
        press(&mut app, KeyCode::Left, SHIFT);
    }

    ctrl(&mut app, 'k');
    assert_eq!(app.prompt, Some(Prompt::Hyperlink(String::new())));
    // A link is typed as it is, also in Hangul mode.
    app.hangul_mode = true;
    type_str(&mut app, "https://example.com/rk");
    app.hangul_mode = false;
    enter(&mut app);
    assert_eq!(app.prompt, None);
    assert_eq!(app.status, "Link: https://example.com/rk");
    assert_eq!(link_of(&app, 0, "docs"), Some("https://example.com/rk"));
    assert_eq!(link_of(&app, 0, "see "), None);
    assert_eq!(app.doc.para(0).unwrap().selection(), Some((4, 8)));

    // Blue text with a blue underline, which is a row of blue as wide as the word.
    press(&mut app, KeyCode::End, NONE);
    let rgba = paint(&mut app);
    assert!(count(&rgba, LINK_BLUE) > 20);
    let from = char_point(&mut app, 0, 4).0;
    let to = char_point(&mut app, 0, 7).0;
    let p = app.doc.para(0).unwrap();
    let underlined = (p.y_top..p.y_top + p.height)
        .any(|y| (from..=to).all(|x| pixel(&app, &rgba, x, y) == LINK_BLUE));
    assert!(underlined);

    // Ctrl+Click on the link shows where it goes; on plain text it only moves the caret.
    app.status.clear();
    let on_plain = char_point(&mut app, 0, 1);
    click(&mut app, on_plain, CTRL);
    assert_eq!(app.status, "");
    let on_link = char_point(&mut app, 0, 5);
    click(&mut app, on_link, CTRL);
    assert_eq!(app.status, "Link: https://example.com/rk");
    click(&mut app, on_link, NONE);
    assert!((5..=6).contains(&app.caret()));

    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    let reopened = DocxDocument::open(&path).unwrap();
    let linked: Vec<(&str, Option<&str>)> = body_paragraphs(&reopened)[0]
        .segments
        .iter()
        .filter_map(|seg| match seg {
            InlineSegment::Text {
                text, hyperlink, ..
            } => Some((text.as_str(), hyperlink.as_deref())),
            _ => None,
        })
        .collect();
    assert!(linked.contains(&("docs", Some("https://example.com/rk"))));
    assert!(linked.iter().all(|l| l.0 == "docs" || l.1.is_none()));
    assert!(document_xml(&path).contains("<w:hyperlink "));
    assert_eq!(link_of(&app, 0, "docs"), Some("https://example.com/rk"));
    assert!(!app.dirty());

    // With the caret in the link, Ctrl+K shows its address; an empty one removes the link.
    ctrl(&mut app, 'k');
    let address = "https://example.com/rk";
    assert_eq!(app.prompt, Some(Prompt::Hyperlink(address.to_string())));
    for _ in 0..address.len() {
        press(&mut app, KeyCode::Backspace, NONE);
    }
    enter(&mut app);
    assert_eq!(app.status, "Link removed");
    assert_eq!(app.doc.para(0).unwrap().runs.len(), 1);
    assert_eq!(count(&paint(&mut app), LINK_BLUE), 0);
    ctrl(&mut app, 'z');
    assert_eq!(link_of(&app, 0, "docs"), Some(address));
    ctrl(&mut app, 'y');
    assert_eq!(app.doc.para(0).unwrap().runs.len(), 1);
    app.save(path.clone());
    assert!(!document_xml(&path).contains("<w:hyperlink"));
}

#[test]
fn a_bookmark_link_jumps_to_its_paragraph_and_the_outline_lists_bookmarks() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bookmark.docx");
    let mut app = contract();
    assert_eq!(app.doc.para(0).unwrap().bookmarks, ["bm_client"]);
    press(&mut app, KeyCode::End, CTRL);
    enter(&mut app);
    let last = app.active;
    type_str(&mut app, "back to top");
    for _ in 0..3 {
        press(&mut app, KeyCode::Left, SHIFT);
    }
    ctrl(&mut app, 'k');
    type_str(&mut app, "#bm_client");
    enter(&mut app);
    assert_eq!(link_of(&app, last, "top"), Some("#bm_client"));

    let on_link = char_point(&mut app, last, 9);
    click(&mut app, on_link, CTRL);
    assert_eq!(app.status, "Jumped to #bm_client");
    assert_eq!((app.active, app.caret()), (0, 0));

    // The outline lists the bookmark below the headings, and a click on it jumps there.
    press(&mut app, KeyCode::End, CTRL);
    assert_eq!(app.active, last);
    alt(&mut app, 'o');
    let headings = (0..app.doc.blocks.len())
        .filter(|&i| app.doc.para(i).is_some_and(|p| p.heading_level.is_some()))
        .count();
    let mut frame = Vec::new();
    app.emit_frame(&mut frame).unwrap();
    assert!(!frame.is_empty());
    assert!(app.chrome_summary().drawer.visible_items[headings].contains("#bm_client"));
    let r = app
        .hits
        .find_rect(|h| *h == ChromeHit::DrawerItem(headings))
        .unwrap();
    click_cell(&mut app, r.x as usize, r.y);
    assert_eq!(app.active, 0);

    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    let xml = document_xml(&path);
    assert!(xml.contains(r#"<w:hyperlink w:anchor="bm_client""#));
    assert!(xml.contains(r#"w:name="bm_client""#));
    // The saved link still jumps.
    let last = app.doc.blocks.len() - 1;
    let on_link = char_point(&mut app, last, 9);
    app.status.clear();
    click(&mut app, on_link, CTRL);
    assert_eq!(app.status, "Jumped to #bm_client");
}

#[test]
fn alt_p_and_ctrl_enter_toggle_a_page_break_that_is_painted_and_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("break.docx");
    let mut app = blank();
    type_str(&mut app, "one");
    enter(&mut app);
    type_str(&mut app, "two");
    let top = app.doc.para(1).unwrap().y_top;
    let dash = |app: &mut CanvasApp| {
        let rgba = paint(app);
        let (vt, y_top) = (app.vt, app.doc.para(1).unwrap().y_top);
        let (_, py) = vt.doc_to_canvas(0, y_top - PAGE_BREAK_H / 2);
        let row = (py as usize * vt.px_w as usize) * 4;
        let px = |x: i32| {
            rgba[row + x as usize * 4..][..4]
                == docx_cli::canvas::render::PaperPalette::LIGHT.border
        };
        // Dashes 5 pixels long, 8 apart, from 8 pixels inside the paper.
        (px(vt.paper_x + 8), px(vt.paper_x + 12), px(vt.paper_x + 14))
    };
    assert_eq!(dash(&mut app), (false, false, false));

    alt(&mut app, 'p');
    assert_eq!(app.status, "Page break before: ON");
    assert!(app.doc.para(1).unwrap().page_break_before);
    assert_eq!(app.doc.para(1).unwrap().y_top, top + PAGE_BREAK_H);
    assert_eq!(dash(&mut app), (true, true, false));
    // The label is painted in the gap in the middle of the line.
    let rgba = paint(&mut app);
    let (centre, strip) = (app.vt.text_w as i32 / 2, top..top + PAGE_BREAK_H);
    let inked = |x: i32, y: i32| pixel(&app, &rgba, x, y) != [0xFF, 0xFF, 0xFF, 0xFF];
    assert!(strip
        .clone()
        .any(|y| (centre - 30..centre + 30).any(|x| inked(x, y))));
    // A click on the text below the strip still lands in that text.
    let on_w = char_point(&mut app, 1, 1);
    press(&mut app, KeyCode::Up, NONE);
    click(&mut app, on_w, NONE);
    assert_eq!(app.active, 1);
    assert!((1..=2).contains(&app.caret()));

    press(&mut app, KeyCode::Enter, CTRL);
    assert_eq!(app.status, "Page break before: OFF");
    assert_eq!(app.doc.para(1).unwrap().y_top, top);
    assert_eq!(app.doc.blocks.len(), 2);
    assert!(!app.dirty() || app.doc.para(1).is_some_and(|p| !p.page_break_before));
    ctrl(&mut app, 'z');
    assert!(app.doc.para(1).unwrap().page_break_before);
    ctrl(&mut app, 'z');
    assert!(!app.doc.para(1).unwrap().page_break_before);
    ctrl(&mut app, 'y');
    assert!(app.doc.para(1).unwrap().page_break_before);

    let mut app = through_text_viewer(app);
    assert!(app.doc.para(1).unwrap().page_break_before);
    assert!(!app.doc.para(0).unwrap().page_break_before);

    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    assert!(!app.dirty());
    let reopened = DocxDocument::open(&path).unwrap();
    let breaks: Vec<bool> = body_paragraphs(&reopened)
        .iter()
        .map(|p| p.page_break_before)
        .collect();
    assert_eq!(breaks, [false, true]);
    assert!(document_xml(&path).contains("<w:pageBreakBefore/>"));

    // Taking the saved break off again reaches the file as well.
    press(&mut app, KeyCode::End, CTRL);
    alt(&mut app, 'p');
    assert!(app.dirty());
    app.save(path.clone());
    assert!(!document_xml(&path).contains("<w:pageBreakBefore"));
}

#[test]
fn restart_at_zero_is_emitted_once_and_continues_through_enter_and_f6() {
    let mut app = blank();
    type_str(&mut app, "one");
    enter(&mut app);
    type_str(&mut app, "two");
    ctrl(&mut app, 'a');
    app.set_list(Some(ListKind::Decimal), Some(0));
    assert_eq!(markers(&app), ["0.", "1."]);
    ctrl(&mut app, 'z');
    assert_eq!(markers(&app), ["", ""]);
    ctrl(&mut app, 'y');
    assert_eq!(markers(&app), ["0.", "1."]);
    press(&mut app, KeyCode::Home, CTRL);
    press(&mut app, KeyCode::End, NONE);
    enter(&mut app);
    type_str(&mut app, "middle");
    let app = through_text_viewer(app);
    assert_eq!(markers(&app), ["0.", "1.", "2."]);
    let edits = diff_to_edits(&app.baseline, &app.doc);
    let lists: Vec<_> = edits
        .iter()
        .filter_map(|e| match e {
            DocEdit::SetParagraphList {
                list: Some(spec), ..
            } => Some(spec),
            _ => None,
        })
        .collect();
    assert_eq!(lists.len(), 3);
    assert!(lists[0].num_id.is_some_and(|n| n < 0));
    assert_eq!(lists[0].start_override, Some(0));
    assert!(lists[1..]
        .iter()
        .all(|l| l.num_id == lists[0].num_id && l.start_override.is_none()));
    let saved = docx_cli::tui::materialize_for_text(app.docx(), &edits, "Sam", false).unwrap();
    let items = body_paragraphs(&saved)
        .into_iter()
        .map(|p| p.list.as_ref().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        items.iter().map(|l| l.marker.as_str()).collect::<Vec<_>>(),
        ["0.", "1.", "2."]
    );
    assert!(items.iter().all(|l| l.num_id == items[0].num_id));
}

#[test]
fn authored_list_templates_follow_the_engine_counter_formats() {
    let mut app = blank();
    type_str(&mut app, "item");
    for (kind, expected) in [
        (ListKind::UpperRoman, "IV."),
        (ListKind::LowerRoman, "iv."),
        (ListKind::LowerLetter, "d."),
        (ListKind::UpperLetter, "D."),
        (ListKind::Chosung, "ㄹ."),
        (ListKind::KoreanCounting, "사."),
        (ListKind::DecimalEnclosedCircle, "④"),
    ] {
        app.set_list(Some(kind), Some(4));
        assert_eq!(markers(&app), [expected]);
    }
}

#[test]
fn restart_in_a_new_paragraph_precedes_existing_members_of_the_selection() {
    let mut app = blank();
    type_str(&mut app, "intro");
    enter(&mut app);
    type_str(&mut app, "last");
    let dir = tempfile::tempdir().unwrap();
    app.save(dir.path().join("list.docx"));
    press(&mut app, KeyCode::Home, CTRL);
    press(&mut app, KeyCode::End, NONE);
    enter(&mut app);
    type_str(&mut app, "first");
    press(&mut app, KeyCode::Home, NONE);
    press(&mut app, KeyCode::End, CTRL | SHIFT);
    app.set_list(Some(ListKind::UpperRoman), Some(4));
    assert_eq!(markers(&app), ["", "IV.", "V."]);
    let edits = diff_to_edits(&app.baseline, &app.doc);
    let saved = docx_cli::tui::materialize_for_text(app.docx(), &edits, "Sam", false).unwrap();
    let items = body_paragraphs(&saved)
        .into_iter()
        .filter_map(|p| p.list.as_ref())
        .collect::<Vec<_>>();
    assert_eq!(items[0].marker, "IV.");
    assert_eq!(items[1].marker, "V.");
    assert_eq!(items[0].num_id, items[1].num_id);
}
