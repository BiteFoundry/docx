//! Cross-track v0.16.0 verification: layout invariance across zoom/DPI targets, vertical body clip
//! with preserved full-width table right border, and studio chrome / Sixel tail-band behavior.
use bitefoundry_docx::{
    DocEdit, DocxDocument, EditOptions, HeaderFooterAction, HeaderFooterKind, HeaderFooterSlot,
    NoteKind, OpcConfig, StyledRunInput,
};
use bitefoundry_media::{
    TerminalGraphicsCaps,
    TerminalImageProtocol::{self as Protocol, Kitty, Sixel},
};
use cosmic_text::SwashCache;
use crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers,
    MouseButton::Left,
    MouseEvent,
    MouseEventKind::{Down as Press, Moved, Up as Release},
};
use docx_cli::canvas::{
    chrome_contract::{CanvasProjection, ChromeHit as Hit, RibbonCommand as Cmd},
    layout::Focus,
    paginate::PageSliceKind,
    render::{paint_paginated_canvas, CanvasLook, PageMarks, PageView},
    CanvasApp, CanvasLaunch, CanvasViewState, ViewMode, ZoomMode,
};

fn rich_doc_bytes() -> Vec<u8> {
    let run = |text: &str| StyledRunInput {
        text: text.to_string(),
        ..Default::default()
    };
    let edits = vec![
        DocEdit::SetHeaderFooter {
            section_index: None,
            kind: HeaderFooterKind::Header,
            slot: HeaderFooterSlot::Default,
            action: HeaderFooterAction::Set {
                text_runs: vec![run("Header Left\tHeader Right")],
                align: None,
                page_numbers: None,
            },
        },
        DocEdit::SetParagraph {
            path: "/body/p[1]".into(),
            runs: vec![
                StyledRunInput {
                    text: "한글 Ag 123 ".into(),
                    bold: true,
                    ..Default::default()
                },
                run("mixed body paragraph with note"),
            ],
            align: None,
            spacing: None,
            indent: None,
            page_break_before: None,
            preserve_base_style: true,
            edit_hyperlinks: false,
        },
        DocEdit::AddNote {
            kind: NoteKind::Footnote,
            path: "/body/p[1]".into(),
            at_char: None,
            text: "Footnote kept below separator rule.".into(),
        },
        DocEdit::InsertTable {
            after_path: Some("/body/p[1]".into()),
            rows: 2,
            cols: 2,
        },
        DocEdit::SetParagraph {
            path: "/body/tbl[1]/tr[1]/tc[1]/p[1]".into(),
            runs: vec![run("Cell A1")],
            align: None,
            spacing: None,
            indent: None,
            page_break_before: None,
            preserve_base_style: true,
            edit_hyperlinks: false,
        },
        DocEdit::SetParagraph {
            path: "/body/tbl[1]/tr[1]/tc[2]/p[1]".into(),
            runs: vec![run("Cell B1")],
            align: None,
            spacing: None,
            indent: None,
            page_break_before: None,
            preserve_base_style: true,
            edit_hyperlinks: false,
        },
    ];
    let (bytes, _) = DocxDocument::create_blank()
        .unwrap()
        .apply_edits_bytes(&edits, &EditOptions::default())
        .unwrap();
    bytes
}

fn launch(bytes: &[u8], protocol: Protocol, cell_px: (u16, u16), size: (u16, u16)) -> CanvasApp {
    let doc = DocxDocument::from_bytes(bytes.to_vec(), OpcConfig::default()).unwrap();
    CanvasApp::new(
        doc,
        CanvasLaunch {
            path: None,
            author: "tester".into(),
            caps: TerminalGraphicsCaps {
                protocol,
                cell_px,
                cell_px_exact: true,
            },
            pending_edits: vec![],
            hangul_mode: false,
            dirty: false,
            view_state: Some(CanvasViewState {
                view_mode: ViewMode::Paginated,
                zoom_mode: ZoomMode::Manual(100),
                ..Default::default()
            }),
        },
        size,
    )
}

fn emit(app: &mut CanvasApp) -> String {
    let mut out = Vec::new();
    app.emit_frame(&mut out).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn same_layout_all_targets() {
    let bytes = rich_doc_bytes();
    let baseline_app = launch(&bytes, Sixel, (10, 20), (120, 40));
    let (base_layout, _) = baseline_app.page_view().expect("paginated layout");
    let base_sig = (
        base_layout.pages.len(),
        base_layout.max_page_w_px,
        base_layout.total_height_px,
        base_layout
            .pages
            .iter()
            .map(|p| {
                (
                    p.width_px,
                    p.height_px,
                    p.content_rect_px,
                    p.footnote_rule_y_px,
                    p.slices.clone(),
                )
            })
            .collect::<Vec<_>>(),
    );

    let targets = [
        (Sixel, (8, 16)),
        (Sixel, (10, 20)),
        (Kitty, (9, 19)),
        (Kitty, (12, 24)),
        (Kitty, (15, 30)),
    ];
    let modes = [
        ZoomMode::Manual(50),
        ZoomMode::Manual(100),
        ZoomMode::Manual(125),
        ZoomMode::Manual(150),
        ZoomMode::Manual(200),
        ZoomMode::FitWidth,
        ZoomMode::FitPage,
    ];

    for (proto, cell) in targets {
        let mut app = launch(&bytes, proto, cell, (120, 40));
        for mode in modes {
            app.set_zoom_mode(mode);
            let (layout, _) = app.page_view().expect("paginated layout");
            let sig = (
                layout.pages.len(),
                layout.max_page_w_px,
                layout.total_height_px,
                layout
                    .pages
                    .iter()
                    .map(|p| {
                        (
                            p.width_px,
                            p.height_px,
                            p.content_rect_px,
                            p.footnote_rule_y_px,
                            p.slices.clone(),
                        )
                    })
                    .collect::<Vec<_>>(),
            );
            assert_eq!(
                sig, base_sig,
                "layout drifted at {proto:?} {cell:?} {mode:?}"
            );

            // Pointer screen <-> doc inverse stays exact within 0.5 output px.
            let proj = app.projection();
            let sample_doc = [240.0, 180.0];
            let scr = proj.screen(sample_doc);
            let back = proj.doc(scr);
            assert!(
                (back[0] - sample_doc[0]).abs() <= 0.5 && (back[1] - sample_doc[1]).abs() <= 0.5,
                "projection inverse drift at {proto:?} {cell:?} {mode:?}: {back:?}"
            );
        }
    }

    // Full-width table right border column (content_left + content_w) survives vertical body clip
    // while header and footnote stay painted in their bands.
    let mut app = launch(&bytes, Sixel, (10, 20), (120, 40));
    app.set_zoom_mode(ZoomMode::Manual(100));
    let proj = app.projection();
    let vt = app.vt;
    let layout = app.page_view().unwrap().0;
    let page = &layout.pages[0];
    let (cl, ct, cw, _) = page.content_rect_px;
    let table_slice = page
        .slices
        .iter()
        .find(|s| matches!(s.kind, PageSliceKind::Table { .. }))
        .expect("table slice on page 1")
        .clone();
    let sheet_left = (layout.max_page_w_px - page.width_px) / 2;
    let page_w = page.width_px;
    let sheet_y = page.sheet_y_px;
    let view = PageView::new(&vt, layout, 100, 0);
    let mut swash = SwashCache::new();
    let mut rgba = Vec::new();
    let (mut doc_copy, _) = docx_cli::canvas::layout::CanvasDoc::from_docx(
        cosmic_text::FontSystem::new(),
        &DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap(),
        600.0,
    );
    paint_paginated_canvas(
        layout,
        &mut doc_copy,
        &mut swash,
        &view,
        (Focus::Paragraph(0), false),
        (CanvasLook::default(), PageMarks::default()),
        &mut rgba,
    );
    let right_border_doc_x = sheet_left + cl + cw;
    let mid_table_doc_y = sheet_y + table_slice.y_px + table_slice.h_px / 2;
    let [bx, by] = proj.screen([right_border_doc_x as f64, mid_table_doc_y as f64]);
    let (bx, by) = (bx.round() as usize, by.round() as usize);
    let stride = vt.px_w as usize;
    let at = |x: usize, y: usize| -> [u8; 4] {
        let i = (y * stride + x) * 4;
        rgba[i..i + 4].try_into().unwrap()
    };
    let paper_bg = [255, 255, 255, 255];
    assert!(
        (bx.saturating_sub(1)..=(bx + 1).min(stride - 1)).any(|x| at(x, by) != paper_bg),
        "full-width table right border column at x={bx}, y={by} was clipped away"
    );

    // Header text still painted above content_top.
    let [hx0, hy0] = proj.screen([sheet_left as f64, sheet_y as f64]);
    let [hx1, hy1] = proj.screen([(sheet_left + page_w) as f64, (sheet_y + ct) as f64]);
    let header_ink = (hy0.max(0.0) as usize..(hy1.min(vt.px_h as f64) as usize)).any(|y| {
        (hx0.max(0.0) as usize..(hx1.min(vt.px_w as f64) as usize)).any(|x| {
            let p = at(x, y);
            p != paper_bg && p[0].min(p[1]).min(p[2]) < 220
        })
    });
    assert!(header_ink, "header text missing above body clip");
}

#[test]
fn studio_and_tail() {
    let bytes = rich_doc_bytes();
    let mut app = launch(&bytes, Sixel, (10, 20), (120, 36));
    let first = emit(&mut app);
    assert!(first.contains("\x1bP"), "initial Sixel frame emitted");

    // Idle frame sends zero bytes.
    let idle = emit(&mut app);
    assert!(idle.is_empty(), "idle frame must emit 0 bytes");

    // Hovering a chrome button updates Top+Status without repainting Doc.
    let save_rect = app
        .hits
        .find_rect(|h| *h == Hit::Qat(Cmd::Save))
        .expect("Save QAT hit");
    app.handle_mouse(MouseEvent {
        kind: Moved,
        column: save_rect.x,
        row: save_rect.y,
        modifiers: KeyModifiers::NONE,
    });
    let hover = emit(&mut app);
    assert!(!hover.is_empty(), "hover updates studio chrome");
    assert_eq!(app.vt.paint_h % 6, 0, "Sixel paint_h is 6-px aligned");

    // Opening and closing a popover restores the frame cleanly and returns to idle 0 bytes.
    let zoom_hit = app
        .hits
        .find_rect(|h| matches!(h, Hit::Status(_)))
        .expect("status bar hit");
    app.handle_mouse(MouseEvent {
        kind: Press(Left),
        column: zoom_hit.x,
        row: zoom_hit.y,
        modifiers: KeyModifiers::NONE,
    });
    app.handle_mouse(MouseEvent {
        kind: Release(Left),
        column: zoom_hit.x,
        row: zoom_hit.y,
        modifiers: KeyModifiers::NONE,
    });
    let _opened = emit(&mut app);
    app.handle_key(KeyEvent::from(KeyCode::Esc));
    let _closed = emit(&mut app);
    assert!(
        emit(&mut app).is_empty(),
        "post-close idle frame must emit 0 bytes"
    );

    // Density check: 15x30 Kitty reports 1.5x density while 10x20 Sixel reports 1.0x.
    assert_eq!(CanvasProjection::density((10, 20)), 1.0);
    assert!((CanvasProjection::density((15, 30)) - 1.5).abs() < 1e-6);
}
