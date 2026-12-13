//! Milestone 2B canvas editor: interactive tables and inline images on the headless `CanvasApp`.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bitefoundry_docx::{
    BodyBlock, DocEdit, DocxDocument, InlineSegment, ParagraphAlign, StyledRunInput,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use cosmic_text::SwashCache;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use docx_cli::canvas::image::{blit, decode, ImageItem, EMU_PER_PX};
use docx_cli::canvas::layout::{
    diff_blocks, diff_to_edits, BaselineBlock, BaselineCell, BaselineCellPara, BaselinePara,
    BaselineRow, BaselineTable, BlockId, BlockView, SavedBaseline,
};
use docx_cli::canvas::render::paint_canvas;
use docx_cli::canvas::undo::{UndoBlockData, UndoCell, UndoCellPara, UndoRow};
use docx_cli::canvas::{CanvasApp, CanvasExit, CanvasLaunch, Focus, Prompt};
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};

const NONE: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const BORDER: [u8; 4] = [0xD8, 0xDF, 0xE8, 0xFF];
const HEADER: [u8; 4] = [0xF8, 0xFA, 0xFC, 0xFF];
const FOCUS_BLUE: [u8; 4] = [0x25, 0x63, 0xEB, 0xFF];

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn sixel() -> TerminalGraphicsCaps {
    TerminalGraphicsCaps {
        protocol: TerminalImageProtocol::Sixel,
        cell_px: (10, 20),
        cell_px_exact: true,
    }
}

fn launch(doc: DocxDocument, path: Option<PathBuf>, pending_edits: Vec<DocEdit>) -> CanvasApp {
    let launch = CanvasLaunch {
        path,
        author: "tester".to_string(),
        caps: sixel(),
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

/// The fixture has three paragraphs, a 1x2 table with a 3000 / 6000 grid, and a paragraph.
fn contract() -> CanvasApp {
    let path = fixture("contract_kr.docx");
    launch(DocxDocument::open(&path).unwrap(), Some(path), Vec::new())
}

fn press(app: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
}

fn type_str(app: &mut CanvasApp, text: &str) {
    for ch in text.chars() {
        let mods = if ch.is_uppercase() {
            KeyModifiers::SHIFT
        } else {
            NONE
        };
        press(app, KeyCode::Char(ch), mods);
    }
}

fn alt(app: &mut CanvasApp, ch: char) {
    press(app, KeyCode::Char(ch), ALT);
}

/// `Alt+T` in a paragraph, then the size (blank for the default) and Enter.
fn insert_table(app: &mut CanvasApp, size: &str) {
    alt(app, 't');
    assert_eq!(app.prompt, Some(Prompt::Table(String::new())));
    type_str(app, size);
    press(app, KeyCode::Enter, NONE);
}

/// `Alt+T` inside a table, then one key of its menu.
fn table_key(app: &mut CanvasApp, key: char) {
    alt(app, 't');
    assert_eq!(app.prompt, Some(Prompt::TableAction));
    press(app, KeyCode::Char(key), NONE);
}

/// Left click on the terminal cell that shows document point `(x, y)`.
fn click(app: &mut CanvasApp, x: i32, y: i32) {
    let (column, row) = app.vt.doc_to_cell(x, y).expect("the point is on screen");
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: NONE,
        });
    }
}

fn paint(app: &mut CanvasApp) -> Vec<u8> {
    let (vt, focus) = (app.vt, app.focus());
    let mut rgba = Vec::new();
    paint_canvas(
        &mut app.doc,
        &mut SwashCache::new(),
        &vt,
        focus,
        true,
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

fn table_index(app: &CanvasApp) -> usize {
    (0..app.doc.blocks.len())
        .find(|&i| app.doc.table(i).is_some())
        .expect("the document has a table")
}

/// `(rows, columns)` of the table at block `block`.
fn shape(app: &CanvasApp, block: usize) -> (usize, usize) {
    let table = app.doc.table(block).unwrap();
    (table.rows.len(), table.col_ids.len())
}

fn cell_text(app: &CanvasApp, block: usize, row: usize, col: usize) -> String {
    app.doc.table(block).unwrap().rows[row].cells[col].paras[0].text()
}

fn cell(block: usize, row: usize, col: usize) -> Focus {
    Focus::Cell {
        block,
        row,
        col,
        para: 0,
    }
}

fn run(text: &str) -> StyledRunInput {
    StyledRunInput {
        text: text.to_string(),
        ..StyledRunInput::default()
    }
}

fn set_cell(path: &str, text: &str) -> DocEdit {
    DocEdit::SetParagraph {
        path: path.to_string(),
        runs: vec![run(text)],
        align: None,
        spacing: None,
        indent: None,
        page_break_before: None,
        preserve_base_style: true,
        edit_hyperlinks: false,
    }
}

/// Text of every cell of every table in the file: table, row, cell.
fn file_tables(path: &Path) -> Vec<Vec<Vec<String>>> {
    let cell_text = |blocks: &[BodyBlock]| {
        let texts = blocks.iter().filter_map(|b| match b {
            BodyBlock::Paragraph(p) => Some(p.text.clone()),
            BodyBlock::Table(_) => None,
        });
        texts.collect::<Vec<_>>().join("\n")
    };
    DocxDocument::open(path)
        .unwrap()
        .blocks()
        .iter()
        .filter_map(|b| match b {
            BodyBlock::Table(t) => Some(
                t.rows
                    .iter()
                    .map(|row| row.cells.iter().map(|c| cell_text(&c.blocks)).collect())
                    .collect(),
            ),
            BodyBlock::Paragraph(_) => None,
        })
        .collect()
}

/// Number of inline images in each body paragraph of the file.
fn file_images(path: &Path) -> Vec<usize> {
    let is_image = |seg: &&InlineSegment| matches!(seg, InlineSegment::Image { .. });
    DocxDocument::open(path)
        .unwrap()
        .blocks()
        .iter()
        .filter_map(|b| match b {
            BodyBlock::Paragraph(p) => Some(p.segments.iter().filter(is_image).count()),
            BodyBlock::Table(_) => None,
        })
        .collect()
}

/// A 64x48 image, red on its left half and blue on its right, encoded as `format`.
fn image_bytes(format: ImageFormat) -> Vec<u8> {
    let picture = RgbImage::from_fn(64, 48, |x, _| {
        if x < 32 {
            Rgb([220, 30, 30])
        } else {
            Rgb([30, 30, 220])
        }
    });
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::ImageRgb8(picture)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

const FORMATS: [(ImageFormat, &str); 4] = [
    (ImageFormat::Png, "png"),
    (ImageFormat::Jpeg, "jpg"),
    (ImageFormat::Bmp, "bmp"),
    (ImageFormat::WebP, "webp"),
];

fn reddish(px: &[u8]) -> bool {
    px[0] > 170 && px[1] < 90 && px[2] < 90
}

fn bluish(px: &[u8]) -> bool {
    px[0] < 90 && px[1] < 90 && px[2] > 170
}

/// `Alt+I`, the path, Enter.
fn insert_image(app: &mut CanvasApp, path: &Path) {
    alt(app, 'i');
    assert_eq!(app.prompt, Some(Prompt::Image(String::new())));
    type_str(app, &path.display().to_string());
    press(app, KeyCode::Enter, NONE);
}

// ---- tables -----------------------------------------------------------------------------------

#[test]
fn table_columns_follow_the_saved_grid_and_a_click_puts_the_caret_in_the_cell() {
    let mut app = contract();
    let block = table_index(&app);
    let table = app.doc.table(block).unwrap();
    assert_eq!(table.grid_cols_dxa, [3000, 6000]);
    assert!(!table.has_merged_cells);
    let text_w = app.vt.text_w as i32;
    assert_eq!(table.col_xs, [0, text_w / 3]);
    assert_eq!(table.col_ws, [text_w / 3, text_w - text_w / 3]);
    assert_eq!((table.row_ys.as_slice(), table.rows.len()), (&[0][..], 1));
    let tallest = table.rows[0]
        .cells
        .iter()
        .map(|c| c.paras[0].height)
        .max()
        .unwrap();
    assert_eq!(table.row_hs[0], tallest);
    assert_eq!(table.height, tallest + 1);
    let (top, second, row_h) = (table.y_top, table.col_xs[1], table.row_hs[0]);
    assert_eq!(cell_text(&app, block, 0, 0), "대표자");

    // Without a usable grid the columns share the width.
    let mut even = blank();
    insert_table(&mut even, "2x4");
    let table = even.doc.table(1).unwrap();
    assert!(table.grid_cols_dxa.is_empty());
    assert_eq!(table.col_ws, [text_w / 4; 4]);

    click(&mut app, second + 40, top + row_h / 2);
    assert_eq!(app.focus(), cell(block, 0, 1));
    // The hardware (IME) cursor sits on the caret inside that cell.
    let (col, row) = app.caret_cell().unwrap();
    let (x, y) = app.vt.cell_to_doc(col, row).unwrap();
    assert!((second..text_w).contains(&x), "{x}");
    assert!((top..top + row_h).contains(&y), "{y}");
    let mut frame = Vec::new();
    app.emit_frame(&mut frame).unwrap();
    let cursor = format!("\x1b[{};{}H\x1b[?25h", row + 1, col + 1);
    assert!(String::from_utf8_lossy(&frame).ends_with(&cursor));

    let rgba = paint(&mut app);
    assert_eq!(pixel(&app, &rgba, 0, top), BORDER);
    assert_eq!(pixel(&app, &rgba, 3, top + 3), HEADER);
    assert_eq!(pixel(&app, &rgba, second, top), FOCUS_BLUE);
    assert_eq!(pixel(&app, &rgba, second + 1, top + row_h - 1), FOCUS_BLUE);

    click(&mut app, 20, top + row_h / 2);
    assert_eq!(app.focus(), cell(block, 0, 0));
    // A click on a paragraph leaves the table.
    let first = app.doc.blocks[0].y_top() + 4;
    click(&mut app, 200, first);
    assert_eq!(app.focus(), Focus::Paragraph(0));
}

#[test]
fn cells_take_text_and_formatting_and_tab_walks_them_adding_a_row_at_the_end() {
    let mut app = blank();
    type_str(&mut app, "intro");
    insert_table(&mut app, "");
    assert_eq!(shape(&app, 1), (2, 3));
    assert_eq!(app.focus(), cell(1, 0, 0));

    type_str(&mut app, "name");
    press(&mut app, KeyCode::Backspace, NONE);
    press(&mut app, KeyCode::Home, NONE);
    press(&mut app, KeyCode::Delete, NONE);
    assert_eq!(cell_text(&app, 1, 0, 0), "am");
    press(&mut app, KeyCode::Char('a'), CTRL);
    press(&mut app, KeyCode::Char('b'), CTRL);
    press(&mut app, KeyCode::Char('i'), CTRL);
    press(&mut app, KeyCode::Char('u'), CTRL);
    press(&mut app, KeyCode::F(4), NONE);
    alt(&mut app, 'k');
    let styled = &app.doc.table(1).unwrap().rows[0].cells[0].paras[0].runs[0];
    assert!(styled.bold && styled.italic && styled.underline);
    assert_eq!(styled.font_size_half_pt, Some(24));
    assert!(styled.color.is_some());
    press(&mut app, KeyCode::Char('b'), CTRL);
    press(&mut app, KeyCode::Char('i'), CTRL);
    press(&mut app, KeyCode::Char('u'), CTRL);

    press(&mut app, KeyCode::Tab, NONE);
    assert_eq!(app.focus(), cell(1, 0, 1));
    press(&mut app, KeyCode::F(2), NONE);
    type_str(&mut app, "gks");
    assert_eq!(cell_text(&app, 1, 0, 1), "한");
    press(&mut app, KeyCode::F(2), NONE);
    // Enter stays inside the cell, where it starts a second paragraph.
    press(&mut app, KeyCode::Enter, NONE);
    type_str(&mut app, "x");
    assert_eq!(cell_text(&app, 1, 0, 1), "한");
    let second = &app.doc.table(1).unwrap().rows[0].cells[1].paras[1];
    assert_eq!(second.text(), "x");
    assert_eq!(app.doc.blocks.len(), 2);

    press(&mut app, KeyCode::Tab, NONE);
    press(&mut app, KeyCode::Tab, NONE);
    assert_eq!(app.focus(), cell(1, 1, 0));
    press(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(app.focus(), cell(1, 0, 2));
    for _ in 0..3 {
        press(&mut app, KeyCode::Tab, NONE);
    }
    assert_eq!(app.focus(), cell(1, 1, 2));
    type_str(&mut app, "last");
    press(&mut app, KeyCode::Tab, NONE);
    assert_eq!(shape(&app, 1), (3, 3));
    assert_eq!(app.focus(), cell(1, 2, 0));
    type_str(&mut app, "new");
    assert_eq!(cell_text(&app, 1, 2, 0), "new");
    assert_eq!(cell_text(&app, 1, 1, 2), "last");

    // Arrow keys leave the table at its edges and come back into it.
    press(&mut app, KeyCode::Up, NONE);
    assert_eq!(app.focus(), cell(1, 1, 0));
    press(&mut app, KeyCode::Up, NONE);
    press(&mut app, KeyCode::Up, NONE);
    assert_eq!(app.focus(), Focus::Paragraph(0));
    press(&mut app, KeyCode::Down, NONE);
    assert_eq!(app.focus(), cell(1, 0, 0));

    let edits = diff_to_edits(&app.baseline, &app.doc);
    assert_eq!(
        edits[1],
        DocEdit::InsertTable {
            after_path: Some("/body/p[1]".to_string()),
            rows: 3,
            cols: 3,
        }
    );
    let paths: Vec<&str> = edits[2..]
        .iter()
        .map(|edit| match edit {
            DocEdit::SetParagraph { path, .. } => path.as_str(),
            // The second paragraph of a cell goes in after its first.
            DocEdit::InsertParagraphAfter {
                after_path: Some(path),
                ..
            } => path.as_str(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        paths,
        [
            "/body/tbl[1]/tr[1]/tc[1]/p[1]",
            "/body/tbl[1]/tr[1]/tc[2]/p[1]",
            "/body/tbl[1]/tr[1]/tc[2]/p[1]",
            "/body/tbl[1]/tr[2]/tc[3]/p[1]",
            "/body/tbl[1]/tr[3]/tc[1]/p[1]",
        ]
    );
}

#[test]
fn row_inserted_above_an_edited_cell_shifts_the_cell_path_in_the_diff() {
    let id = BlockId;
    let saved_cell = |n: u64, text: &str| BaselineCell {
        id: id(n),
        paras: vec![BaselineCellPara {
            id: id(n + 100),
            path: String::new(),
            runs: vec![run(text)],
            align: ParagraphAlign::Left,
            has_revisions: false,
            comment_ids: Vec::new(),
            props: Default::default(),
        }],
    };
    let baseline = SavedBaseline {
        blocks: vec![BaselineBlock {
            id: id(1),
            path: "/body/tbl[1]".to_string(),
            para: None,
            table: Some(BaselineTable {
                cols: vec![id(10), id(11)],
                rows: vec![
                    BaselineRow {
                        id: id(20),
                        cells: vec![saved_cell(30, "one"), saved_cell(31, "two")],
                    },
                    BaselineRow {
                        id: id(21),
                        cells: vec![saved_cell(32, "three"), saved_cell(33, "four")],
                    },
                ],
            }),
        }],
    };
    let now_cell = |n: u64, text: &str| UndoCell {
        id: id(n),
        grid_span: 1,
        v_merge: None,
        paras: vec![UndoCellPara {
            heading_level: None,
            images: Vec::new(),
            id: id(n + 100),
            runs: if text.is_empty() {
                Vec::new()
            } else {
                vec![run(text)]
            },
            align: ParagraphAlign::Left,
            props: Default::default(),
        }],
    };
    let table = |rows: Vec<UndoRow>, col_ids: Vec<BlockId>| UndoBlockData::Table {
        id: id(1),
        grid_cols_dxa: Vec::new(),
        col_ids,
        has_merged_cells: false,
        rows,
    };
    let diff = |blocks: &[UndoBlockData]| {
        let views: Vec<BlockView<'_>> = blocks.iter().map(BlockView::from).collect();
        diff_blocks(&baseline, &views)
    };
    let add_row = |at: usize| DocEdit::TableAddRow {
        table_path: "/body/tbl[1]".to_string(),
        at_row: Some(at),
        cells: Vec::new(),
    };

    // A new row above row 1, and the original row 1 cell 1 edited.
    let current = [table(
        vec![
            UndoRow {
                id: id(22),
                cells: vec![now_cell(34, ""), now_cell(35, "")],
            },
            UndoRow {
                id: id(20),
                cells: vec![now_cell(30, "one edited"), now_cell(31, "two")],
            },
            UndoRow {
                id: id(21),
                cells: vec![now_cell(32, "three"), now_cell(33, "four")],
            },
        ],
        vec![id(10), id(11)],
    )];
    assert_eq!(
        diff(&current),
        [
            add_row(1),
            set_cell("/body/tbl[1]/tr[2]/tc[1]/p[1]", "one edited"),
        ]
    );

    // Row 1 and column 1 deleted, a row appended, a column added on the left, "four" edited:
    // rows and columns are added first, and every index is the one at that moment.
    let current = [table(
        vec![
            UndoRow {
                id: id(21),
                cells: vec![now_cell(36, "left"), now_cell(33, "4")],
            },
            UndoRow {
                id: id(23),
                cells: vec![now_cell(37, ""), now_cell(38, "tail")],
            },
        ],
        vec![id(12), id(11)],
    )];
    let table_path = || "/body/tbl[1]".to_string();
    assert_eq!(
        diff(&current),
        [
            add_row(3),
            DocEdit::TableAddCol {
                table_path: table_path(),
                at_col: Some(1),
            },
            DocEdit::TableDeleteRow {
                table_path: table_path(),
                row: 1,
            },
            DocEdit::TableDeleteCol {
                table_path: table_path(),
                col: 2,
            },
            set_cell("/body/tbl[1]/tr[1]/tc[1]/p[1]", "left"),
            set_cell("/body/tbl[1]/tr[1]/tc[2]/p[1]", "4"),
            set_cell("/body/tbl[1]/tr[2]/tc[2]/p[1]", "tail"),
        ]
    );

    // The table gone: its rows are deleted one by one, which removes it from the file.
    let delete_first = DocEdit::TableDeleteRow {
        table_path: table_path(),
        row: 1,
    };
    assert_eq!(diff(&[]), [delete_first.clone(), delete_first]);
}

#[test]
fn row_inserted_above_an_edited_cell_reaches_the_original_cell_in_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("contract.docx");
    std::fs::copy(fixture("contract_kr.docx"), &path).unwrap();
    let mut app = launch(
        DocxDocument::open(&path).unwrap(),
        Some(path.clone()),
        vec![],
    );
    let block = table_index(&app);
    let ids_before: Vec<BlockId> = app.doc.table(block).unwrap().rows[0]
        .cells
        .iter()
        .map(|c| c.id)
        .collect();

    app.doc.table_add_row(block, 0);
    let table = app.doc.table(block).unwrap();
    let (top, row_h) = (table.y_top + table.row_ys[1], table.row_hs[1]);
    click(&mut app, 20, top + row_h / 2);
    assert_eq!(app.focus(), cell(block, 1, 0));
    press(&mut app, KeyCode::End, NONE);
    type_str(&mut app, " (edited)");

    let edits = diff_to_edits(&app.baseline, &app.doc);
    let [DocEdit::TableAddRow {
        table_path,
        at_row: Some(1),
        cells,
    }, DocEdit::SetParagraph {
        path: cell_path,
        runs,
        ..
    }] = edits.as_slice()
    else {
        panic!("{edits:?}");
    };
    assert_eq!(table_path, "/body/tbl[1]");
    assert!(cells.is_empty());
    assert_eq!(cell_path, "/body/tbl[1]/tr[2]/tc[1]/p[1]");
    let text: String = runs.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(text, "대표자 (edited)");

    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    assert!(!app.dirty());
    let tables = file_tables(&path);
    assert_eq!(tables[0][0], ["", ""]);
    assert_eq!(tables[0][1][0], "대표자 (edited)");
    // The saved cells kept their identity, so undo still reaches back past the save.
    let ids_after: Vec<BlockId> = app.doc.table(block).unwrap().rows[1]
        .cells
        .iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(ids_after, ids_before);
    assert_eq!(app.focus(), cell(block, 1, 0));
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert!(app.dirty());
}

#[test]
fn alt_t_inserts_tables_and_edits_rows_and_columns_with_undo_and_redo() {
    let mut app = blank();
    insert_table(&mut app, "nonsense");
    assert!(app.status.starts_with("Table size"), "{}", app.status);
    assert_eq!(app.doc.blocks.len(), 1);

    insert_table(&mut app, "3x2");
    assert_eq!(shape(&app, 1), (3, 2));
    type_str(&mut app, "a");
    table_key(&mut app, 'r');
    assert_eq!((shape(&app, 1), app.focus()), ((4, 2), cell(1, 1, 0)));
    type_str(&mut app, "b");
    table_key(&mut app, 'c');
    assert_eq!((shape(&app, 1), app.focus()), ((4, 3), cell(1, 1, 1)));
    type_str(&mut app, "c");
    table_key(&mut app, 'd');
    assert_eq!(shape(&app, 1), (3, 3));
    assert_eq!(cell_text(&app, 1, 0, 0), "a");
    table_key(&mut app, 'x');
    assert_eq!(shape(&app, 1), (3, 2));
    // Any other key keeps the menu open; Esc closes it.
    table_key(&mut app, 'q');
    assert_eq!(app.prompt, Some(Prompt::TableAction));
    press(&mut app, KeyCode::Esc, NONE);
    assert_eq!(app.prompt, None);

    // Undo walks back through column delete, row delete, "c", column add, "b", row add, "a".
    let mut shapes = Vec::new();
    for _ in 0..7 {
        press(&mut app, KeyCode::Char('z'), CTRL);
        shapes.push(shape(&app, 1));
    }
    assert_eq!(
        shapes,
        [(3, 3), (4, 3), (4, 3), (4, 2), (4, 2), (3, 2), (3, 2)]
    );
    assert_eq!(cell_text(&app, 1, 0, 0), "");
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(app.doc.blocks.len(), 1);
    assert!(!app.dirty());
    for _ in 0..8 {
        press(&mut app, KeyCode::Char('y'), CTRL);
    }
    assert_eq!(shape(&app, 1), (3, 2));
    assert_eq!(cell_text(&app, 1, 0, 0), "a");
    assert_eq!(cell_text(&app, 1, 1, 0), "");

    // A second table right after the first.
    click_cell(&mut app, 1, 0, 0);
    table_key(&mut app, 'n');
    type_str(&mut app, "1x1");
    press(&mut app, KeyCode::Enter, NONE);
    assert_eq!((shape(&app, 2), app.focus()), ((1, 1), cell(2, 0, 0)));
    let edits = diff_to_edits(&app.baseline, &app.doc);
    assert_eq!(
        edits[2],
        DocEdit::InsertTable {
            after_path: Some("/body/tbl[1]".to_string()),
            rows: 1,
            cols: 1,
        }
    );
    // Deleting its only column removes it; deleting every row removes the other one.
    table_key(&mut app, 'x');
    assert_eq!(app.doc.blocks.len(), 2);
    click_cell(&mut app, 1, 0, 0);
    for _ in 0..3 {
        table_key(&mut app, 'd');
    }
    assert_eq!(app.doc.blocks.len(), 1);
    assert_eq!(app.focus(), Focus::Paragraph(0));
    assert!(!app.dirty());

    // Grid boundaries remain editable in a table marked as merged.
    let mut app = contract();
    let block = table_index(&app);
    click_cell(&mut app, block, 0, 1);
    if let Some(docx_cli::canvas::layout::CanvasBlock::Table(t)) = app.doc.blocks.get_mut(block) {
        t.has_merged_cells = true;
    }
    table_key(&mut app, 'c');
    assert_eq!(shape(&app, block), (1, 3), "{}", app.status);
    app.handle_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL));
    assert_eq!(shape(&app, block), (1, 2));
    assert!(!app.dirty());
}

/// Clicks the middle of cell `(row, col)` of the table at `block`.
fn click_cell(app: &mut CanvasApp, block: usize, row: usize, col: usize) {
    let table = app.doc.table(block).unwrap();
    let (x, w) = table.cell_span(row, col);
    let y = table.y_top + table.row_ys[row] + table.row_hs[row] / 2;
    click(app, x + w / 2, y);
    assert_eq!(app.focus(), cell(block, row, col));
}

#[test]
fn table_edits_round_trip_through_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tables.docx");
    let mut app = blank();
    type_str(&mut app, "intro");
    insert_table(&mut app, "2x2");
    type_str(&mut app, "a1");
    press(&mut app, KeyCode::Tab, NONE);
    type_str(&mut app, "b1");
    press(&mut app, KeyCode::Tab, NONE);
    type_str(&mut app, "a2");
    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    assert!(!app.dirty());
    assert_eq!(file_tables(&path), [[["a1", "b1"], ["a2", ""]]]);
    assert_eq!(app.focus(), cell(1, 1, 0));
    // The file records the widths of the new table; the canvas picks them up.
    assert_eq!(app.doc.table(1).unwrap().grid_cols_dxa.len(), 2);

    // Row below, column right, text in the new cells, then the first row and column go.
    table_key(&mut app, 'r');
    type_str(&mut app, "a3");
    table_key(&mut app, 'c');
    type_str(&mut app, "x3");
    click_cell(&mut app, 1, 0, 0);
    table_key(&mut app, 'd');
    table_key(&mut app, 'x');
    assert_eq!(shape(&app, 1), (2, 2));
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    assert!(!app.dirty());
    assert_eq!(file_tables(&path), [[["", ""], ["x3", ""]]]);

    // Undo past the save brings the deleted column back as an added one.
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(shape(&app, 1), (2, 3));
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    assert_eq!(file_tables(&path), [[["a2", "", ""], ["a3", "x3", ""]]]);

    // Deleting every row removes the table from the file.
    click_cell(&mut app, 1, 0, 0);
    table_key(&mut app, 'd');
    table_key(&mut app, 'd');
    assert_eq!(app.doc.blocks.len(), 1);
    let edits = diff_to_edits(&app.baseline, &app.doc);
    let delete_first = DocEdit::TableDeleteRow {
        table_path: "/body/tbl[1]".to_string(),
        row: 1,
    };
    assert_eq!(edits, [delete_first.clone(), delete_first]);
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    assert!(file_tables(&path).is_empty());
}

#[test]
fn unsaved_table_and_image_edits_survive_the_text_viewer_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let picture = dir.path().join("pic.png");
    std::fs::write(&picture, image_bytes(ImageFormat::Png)).unwrap();
    let mut app = contract();
    let block = table_index(&app);
    click_cell(&mut app, block, 0, 1);
    table_key(&mut app, 'r');
    type_str(&mut app, "below");
    table_key(&mut app, 'c');
    table_key(&mut app, 'n');
    type_str(&mut app, "1x2");
    press(&mut app, KeyCode::Enter, NONE);
    type_str(&mut app, "fresh");
    insert_image(&mut app, &picture);
    press(&mut app, KeyCode::F(6), NONE);

    let CanvasExit::SwitchToText {
        doc,
        path,
        pending_edits,
        dirty,
        ..
    } = app.into_exit()
    else {
        panic!("F6 switches to the text viewer");
    };
    assert!(dirty);
    let back = launch(doc, path, pending_edits.clone());
    assert_eq!(shape(&back, block), (2, 3));
    assert_eq!(cell_text(&back, block, 1, 1), "below");
    assert_eq!(cell_text(&back, block + 1, 0, 0), "fresh");
    assert_eq!(back.doc.para(block + 2).unwrap().images.len(), 1);
    assert_eq!(diff_to_edits(&back.baseline, &back.doc), pending_edits);
}

// ---- images -----------------------------------------------------------------------------------

#[test]
fn png_jpeg_bmp_and_webp_decode_once_and_blit_scaled() {
    for (format, extension) in FORMATS {
        let bytes = image_bytes(format);
        let (decoded, found) = decode(&bytes).unwrap();
        assert_eq!(found, extension);
        assert_eq!((decoded.width, decoded.height), (64, 48));
        assert_eq!(decoded.rgba.len(), 64 * 48 * 4);
        assert!(reddish(&decoded.rgba[..4]), "{extension}");

        // Twice the size onto a 120x120 white canvas at (10, 5); the last 18 columns clip.
        let (w, h) = (120, 120);
        let mut canvas = vec![255u8; w * h * 4];
        blit(&mut canvas, w as i32, h as i32, (10, 5, 128, 96), &decoded);
        let at = |x: usize, y: usize| &canvas[(y * w + x) * 4..(y * w + x) * 4 + 4];
        assert!(reddish(at(10, 5)) && reddish(at(70, 100)), "{extension}");
        assert!(bluish(at(78, 5)) && bluish(at(119, 100)), "{extension}");
        assert_eq!(at(9, 5), [255; 4]);
        assert_eq!(at(10, 4), [255; 4]);
        assert_eq!(at(10, 101), [255; 4]);

        let item = ImageItem::from_bytes(BlockId(1), bytes, None, None).unwrap();
        assert_eq!(
            (item.width_emu, item.height_emu),
            (64 * EMU_PER_PX, 48 * EMU_PER_PX)
        );
        assert_eq!(item.size_px(792), (64, 48));
        // Wider than the text column: fitted, keeping the aspect ratio.
        assert_eq!(item.size_px(32), (32, 24));
    }
    assert!(decode(b"not an image").is_err());
    assert!(ImageItem::from_bytes(BlockId(1), b"GIF89a".to_vec(), None, None).is_err());
}

#[test]
fn alt_i_inserts_each_format_and_the_image_is_painted_selected_and_saved() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = blank();
    type_str(&mut app, "intro");

    insert_image(&mut app, &dir.path().join("missing.png"));
    assert!(
        app.status.starts_with("Image not inserted"),
        "{}",
        app.status
    );
    let text_file = dir.path().join("notes.png");
    std::fs::write(&text_file, "plain text").unwrap();
    insert_image(&mut app, &text_file);
    assert!(
        app.status.starts_with("Image not inserted"),
        "{}",
        app.status
    );
    assert_eq!(app.doc.blocks.len(), 1);

    for (i, (format, extension)) in FORMATS.into_iter().enumerate() {
        let file = dir.path().join(format!("pic{i}.{extension}"));
        std::fs::write(&file, image_bytes(format)).unwrap();
        insert_image(&mut app, &file);
        assert!(app.status.starts_with("Inserted image"), "{}", app.status);
        let block = i + 1;
        assert_eq!(
            app.focus(),
            Focus::Image {
                block,
                image_idx: 0
            }
        );
        let p = app.doc.para(block).unwrap();
        let (ix, iy, iw, ih) = p.images[0].rect;
        assert_eq!((ix, iw, ih), (0, 64, 48));
        let (left, top) = (p.x_left + ix, p.y_top + iy);
        let rgba = paint(&mut app);
        assert!(
            reddish(&pixel(&app, &rgba, left + 4, top + 24)),
            "{extension}"
        );
        assert!(
            bluish(&pixel(&app, &rgba, left + 60, top + 24)),
            "{extension}"
        );
        // The selected image has a 2px blue outline around it.
        assert_eq!(pixel(&app, &rgba, left - 2, top - 2), FOCUS_BLUE);
        assert_eq!(pixel(&app, &rgba, left + 65, top + 49), FOCUS_BLUE);
        assert_ne!(pixel(&app, &rgba, left - 3, top - 3), FOCUS_BLUE);
    }
    assert_eq!(app.doc.blocks.len(), 5);

    let edits = diff_to_edits(&app.baseline, &app.doc);
    assert_eq!(edits.len(), 5);
    for (i, (format, extension)) in FORMATS.into_iter().enumerate() {
        assert_eq!(
            edits[i + 1],
            DocEdit::InsertImage {
                after_path: Some(format!("/body/p[{}]", i + 1)),
                image_bytes: image_bytes(format),
                extension: extension.to_string(),
                width_emu: Some(64 * EMU_PER_PX),
                height_emu: Some(48 * EMU_PER_PX),
                alt_name: Some(format!("pic{i}")),
            }
        );
    }

    let path = dir.path().join("images.docx");
    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    assert!(!app.dirty());
    assert_eq!(file_images(&path), [0, 1, 1, 1, 1]);
}

#[test]
fn a_clicked_image_is_deleted_with_delete_and_undo_and_redo_bring_it_back_and_away() {
    let dir = tempfile::tempdir().unwrap();
    let picture = dir.path().join("pic.png");
    std::fs::write(&picture, image_bytes(ImageFormat::Png)).unwrap();
    let mut app = blank();
    type_str(&mut app, "intro");
    insert_image(&mut app, &picture);
    let pixels = app.doc.para(1).unwrap().images[0].pixels.clone().unwrap();

    // Undo and redo of the insertion hand the same decoded pixels back.
    press(&mut app, KeyCode::Char('z'), CTRL);
    assert_eq!(app.doc.blocks.len(), 1);
    press(&mut app, KeyCode::Char('y'), CTRL);
    let restored = app.doc.para(1).unwrap().images[0].pixels.clone().unwrap();
    assert!(Arc::ptr_eq(&pixels, &restored));

    let path = dir.path().join("image.docx");
    app.save(path.clone());
    assert_eq!(app.status, "Saved");
    assert_eq!(file_images(&path), [0, 1]);
    // The reload after the save kept the pixels instead of decoding the file again.
    let reloaded = app.doc.para(1).unwrap().images[0].pixels.clone().unwrap();
    assert!(Arc::ptr_eq(&pixels, &reloaded));

    press(&mut app, KeyCode::Home, CTRL);
    assert_eq!(app.focus(), Focus::Paragraph(0));
    let p = app.doc.para(1).unwrap();
    let (ix, iy, iw, ih) = p.images[0].rect;
    let (x, y) = (p.x_left + ix + iw / 2, p.y_top + iy + ih / 2);
    click(&mut app, x, y);
    let selected = Focus::Image {
        block: 1,
        image_idx: 0,
    };
    assert_eq!(app.focus(), selected);
    let rgba = paint(&mut app);
    assert_eq!(pixel(&app, &rgba, x - iw / 2 - 1, y), FOCUS_BLUE);

    press(&mut app, KeyCode::Delete, NONE);
    assert!(app.doc.para(1).unwrap().images.is_empty());
    let delete = DocEdit::DeleteImage {
        path: "/body/p[2]".to_string(),
        drawing_index: 0,
    };
    assert_eq!(
        diff_to_edits(&app.baseline, &app.doc),
        std::slice::from_ref(&delete)
    );
    let rgba = paint(&mut app);
    assert!(!reddish(&pixel(&app, &rgba, x - 20, y)));

    press(&mut app, KeyCode::Char('z'), CTRL);
    let restored = app.doc.para(1).unwrap().images[0].pixels.clone().unwrap();
    assert!(Arc::ptr_eq(&pixels, &restored));
    assert!(!app.dirty());
    press(&mut app, KeyCode::Char('y'), CTRL);
    assert_eq!(diff_to_edits(&app.baseline, &app.doc), [delete]);

    // Backspace deletes a selected image too.
    press(&mut app, KeyCode::Char('z'), CTRL);
    click(&mut app, x + 10, y);
    assert_eq!(app.focus(), selected);
    press(&mut app, KeyCode::Backspace, NONE);
    assert!(app.doc.para(1).unwrap().images.is_empty());

    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    assert_eq!(file_images(&path), [0, 0]);

    // Undo past that save: the image comes back as a paragraph of its own after its old one.
    press(&mut app, KeyCode::Char('z'), CTRL);
    let edits = diff_to_edits(&app.baseline, &app.doc);
    assert!(
        matches!(
            edits.as_slice(),
            [DocEdit::InsertImage { after_path: Some(after), .. }] if after == "/body/p[2]"
        ),
        "{edits:?}"
    );
    press(&mut app, KeyCode::Char('s'), CTRL);
    assert_eq!(app.status, "Saved");
    assert_eq!(file_images(&path), [0, 0, 1]);
}

#[test]
fn deleting_several_drawings_of_one_paragraph_shifts_the_later_indexes() {
    let image = |id: u64, drawing_index: usize| {
        ImageItem::from_part(BlockId(id), drawing_index, None, (0, 0), None, None)
    };
    let baseline = SavedBaseline {
        blocks: vec![BaselineBlock {
            id: BlockId(1),
            path: "/body/p[1]".to_string(),
            para: Some(BaselinePara {
                runs: vec![run("text")],
                align: ParagraphAlign::Left,
                spacing: None,
                indent: None,
                heading_level: None,
                has_revisions: false,
                comment_ids: Vec::new(),
                // Drawing 1 is a shape, not a picture, so the pictures are 0, 2 and 3.
                images: vec![(BlockId(10), 0), (BlockId(11), 2), (BlockId(12), 3)],
                props: Default::default(),
            }),
            table: None,
        }],
    };
    let current = [UndoBlockData::Paragraph {
        id: BlockId(1),
        runs: vec![run("text")],
        align: ParagraphAlign::Left,
        spacing: None,
        indent: None,
        heading_level: None,
        images: vec![image(11, 2)],
        list: None,
        page_break_before: false,
        props: Default::default(),
    }];
    let views: Vec<BlockView<'_>> = current.iter().map(BlockView::from).collect();
    let delete = |drawing_index: usize| DocEdit::DeleteImage {
        path: "/body/p[1]".to_string(),
        drawing_index,
    };
    assert_eq!(diff_blocks(&baseline, &views), [delete(0), delete(2)]);
}

#[test]
fn an_image_that_cannot_be_decoded_is_a_labelled_box() {
    let mut app = blank();
    let broken = ImageItem::from_part(
        BlockId(900),
        0,
        Some("logo".to_string()),
        (200 * EMU_PER_PX, 80 * EMU_PER_PX),
        Some("word/media/image1.png"),
        Some(b"garbage".to_vec()),
    );
    assert!(broken.pixels.is_none());
    assert_eq!(broken.label(), "[Image: logo]");
    let missing = ImageItem::from_part(BlockId(901), 1, None, (0, 0), None, None);
    assert_eq!(missing.size_px(792), (160, 48));
    app.doc.para_mut(0).unwrap().images = vec![broken, missing];
    app.doc.layout();

    let p = app.doc.para(0).unwrap();
    let (ix, iy, iw, ih) = p.images[0].rect;
    assert_eq!((iw, ih), (200, 80));
    let (left, top) = (p.x_left + ix, p.y_top + iy);
    let rgba = paint(&mut app);
    assert_eq!(pixel(&app, &rgba, left, top), BORDER);
    assert_eq!(
        pixel(&app, &rgba, left + 150, top + 60),
        [0xF1, 0xF5, 0xF9, 0xFF]
    );
    // The label is drawn in ink somewhere on its first line.
    let inked = (left + 6..left + 110)
        .any(|x| (top + 4..top + 22).any(|y| pixel(&app, &rgba, x, y)[0] < 0x80));
    assert!(inked);
}
