//! The shared viewport contract, independent of the Wave 2 widgets.
use bitefoundry_docx::{DocEdit, DocxDocument, SdtInsertKind, SdtValue, VertAlign};
use bitefoundry_media::{
    TerminalGraphicsCaps,
    TerminalImageProtocol::{self, ITerm2, Kitty, Sixel},
};
use crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers as Mods, MouseButton, MouseEvent,
    MouseEventKind::{self, *},
};
use docx_cli::canvas::{
    render::ViewportTransform, CanvasApp, CanvasExit, CanvasLaunch, CanvasLayoutRects as Layout,
    CanvasProjection as Projection, CanvasViewState, MarkupView, Panel, ViewMode, ZoomMode,
};
use ratatui::layout::Rect;

fn launch(protocol: TerminalImageProtocol) -> CanvasLaunch {
    CanvasLaunch {
        path: None,
        author: "tester".into(),
        caps: TerminalGraphicsCaps {
            protocol,
            cell_px: (8, 16),
            cell_px_exact: true,
        },
        pending_edits: vec![],
        hangul_mode: false,
        dirty: false,
        view_state: None,
    }
}
fn app(term: (u16, u16)) -> CanvasApp {
    CanvasApp::new(DocxDocument::create_blank().unwrap(), launch(Kitty), term)
}
fn mouse(a: &mut CanvasApp, kind: MouseEventKind, (column, row): (u16, u16), modifiers: Mods) {
    a.handle_mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers,
    });
}
fn key(a: &mut CanvasApp, ch: char, mods: Mods) {
    a.handle_key(KeyEvent::new(KeyCode::Char(ch), mods));
}
fn frame(a: &mut CanvasApp) -> String {
    let mut bytes = Vec::new();
    a.emit_frame(&mut bytes).unwrap();
    String::from_utf8(bytes).unwrap()
}
#[test]
fn reserved_tracks_and_overlay_do_not_consume_the_same_cells_twice() {
    let r = Rect::new;
    let layout = |w, h, open| Layout::compute(w, h, true, true, open, None);
    assert_eq!(
        layout(120, 36, false),
        Layout {
            tab_bar: r(0, 0, 120, 1),
            ribbon: r(0, 1, 120, 1),
            banner: Rect::ZERO,
            ruler: r(4, 2, 115, 1),
            rail: r(0, 2, 4, 32),
            drawer: Rect::ZERO,
            drawer_divider: Rect::ZERO,
            drawer_overlay: false,
            doc: r(4, 3, 115, 31),
            v_scroll: r(119, 3, 1, 31),
            h_scroll: r(4, 34, 115, 1),
            corner: r(119, 34, 1, 1),
            status: r(0, 35, 120, 1),
        }
    );
    let a = layout(120, 36, true);
    assert_eq!(
        [a.drawer, a.drawer_divider, a.doc, a.h_scroll],
        [
            r(4, 2, 28, 32),
            r(32, 2, 1, 32),
            r(33, 3, 86, 31),
            r(33, 34, 86, 1)
        ]
    );
    let b = layout(160, 45, true);
    assert_eq!(
        [
            b.rail,
            b.drawer,
            b.drawer_divider,
            b.doc,
            b.v_scroll,
            b.h_scroll,
            b.status
        ],
        [
            r(0, 2, 5, 41),
            r(5, 2, 32, 41),
            r(37, 2, 1, 41),
            r(38, 3, 121, 40),
            r(159, 3, 1, 40),
            r(38, 43, 121, 1),
            r(0, 44, 160, 1)
        ]
    );
    let c = layout(80, 24, true);
    assert!(c.drawer_overlay);
    assert_eq!(
        [c.rail, c.drawer, c.doc, c.v_scroll, c.h_scroll, c.status],
        [
            r(0, 2, 3, 20),
            r(3, 2, 24, 20),
            r(3, 3, 76, 19),
            r(79, 3, 1, 19),
            r(3, 22, 76, 1),
            r(0, 23, 80, 1)
        ]
    );
    let d = layout(120, 12, false);
    assert_eq!(
        [d.ruler, d.doc, d.h_scroll, d.status],
        [
            Rect::ZERO,
            r(4, 2, 115, 8),
            r(4, 10, 115, 1),
            r(0, 11, 120, 1)
        ]
    );
    assert_eq!(
        Layout::compute(120, 36, false, false, false, None).doc,
        r(4, 1, 115, 33)
    );
}

#[test]
fn cell_centres_fit_and_pointer_projection() {
    let vt = ViewportTransform::from_rect((80, 24), (9, 19), Rect::new(3, 3, 76, 19), 0);
    for (cell, expected) in [((3, 3), (4.5, 9.5)), ((78, 21), (679.5, 351.5))] {
        let p = vt.cell_to_canvas(cell.0, cell.1).unwrap();
        assert_eq!(p, expected);
        assert_eq!(vt.canvas_to_cell(p.0, p.1), Some(cell));
    }
    for (x, y) in [(2, 3), (3, 2), (79, 3), (3, 22)] {
        assert_eq!(vt.cell_to_canvas(x, y), None);
    }
    assert_eq!(vt.canvas_to_cell(684, 0), None);
    assert_eq!(vt.canvas_to_cell(0, 361), None);
    let p = Projection::new([608., 304.], [794., 1123.], 1., [60., 180.]);
    let anchor = [140., 236.];
    let q = p.zoom_preserving_anchor(1.25, anchor);
    assert_eq!(p.doc(anchor), [184., 400.]);
    assert_eq!(q.scroll, [106., 280.]);
    assert_eq!(q.screen(p.doc(anchor)), anchor);
    assert_eq!(q.doc(q.screen([310., 400.])), [310., 400.]);
    assert_eq!(q.limit, [416.5, 1131.75]);
    let mut a = app((80, 24));
    assert_eq!(a.view_mode, ViewMode::Paginated);
    assert!(a.caret_cell().is_some());
    assert_eq!(a.zoom_mode, ZoomMode::FitWidth);
    assert_eq!(a.projection().scale, 576. / 794.);
    assert_eq!(a.zoom_pct(), 72);
    a.set_zoom_mode(ZoomMode::FitPage);
    assert_eq!(a.projection().scale, 256. / 1123.);
    assert_eq!(a.zoom_pct(), 22);
    key(&mut a, '-', Mods::CONTROL);
    assert_eq!(a.zoom_mode, ZoomMode::Manual(50));
}

#[test]
fn zoom_and_scroll_inputs_preserve_document_layout() {
    for mode in [ViewMode::Paginated, ViewMode::Continuous] {
        let mut a = app((120, 36));
        assert_eq!(a.zoom_mode, ZoomMode::Manual(100));
        if mode == ViewMode::Continuous {
            key(&mut a, 'v', Mods::ALT);
        }
        a.paste(&"words to wrap across the document ".repeat(260));
        a.handle_key(KeyEvent::new(KeyCode::Home, Mods::CONTROL));
        let shape = |a: &CanvasApp| {
            (
                a.doc.height,
                a.doc.para(0).unwrap().text_width(),
                a.doc.para(0).unwrap().height,
            )
        };
        let before = shape(&a);
        let pixels = a.paint().to_vec();
        a.set_zoom_mode(ZoomMode::Manual(105));
        key(&mut a, '=', Mods::CONTROL);
        assert_eq!(a.zoom_pct(), 110);
        assert_eq!(a.style.vert_align, None);
        mouse(&mut a, ScrollDown, (61, 15), Mods::NONE);
        let p = a.projection();
        let doc = p.doc([452., 152.]);
        mouse(&mut a, ScrollUp, (61, 15), Mods::CONTROL);
        assert_eq!(a.zoom_pct(), 125);
        let [x, y] = a.projection().screen(doc);
        assert!((x - 452.).abs() <= 0.5 && (y - 152.).abs() <= 0.5);
        assert_ne!(a.paint(), pixels);
        assert_eq!(before, shape(&a));
        mouse(&mut a, Down(MouseButton::Left), (119, 33), Mods::NONE);
        assert_eq!((a.scroll_x_px, a.vt.scroll_y_px), (0, 0));
        mouse(&mut a, ScrollDown, (61, 15), Mods::SHIFT);
        assert_eq!(a.scroll_x_px, 24);
        key(&mut a, 'r', Mods::NONE);
        key(&mut a, '0', Mods::CONTROL);
        assert_eq!((a.zoom_pct(), a.scroll_x_px), (100, 0));
        a.legacy_ctrl_equals_subscript = true;
        key(&mut a, '=', Mods::CONTROL);
        assert_eq!(a.style.vert_align, Some(VertAlign::Subscript));
        assert_eq!(a.zoom_pct(), 100);
    }
}

#[test]
fn full_viewport_steps_and_corner() {
    let mut a = app((80, 24));
    a.set_zoom_mode(ZoomMode::Manual(200));
    let click = |a: &mut CanvasApp, pos| mouse(a, Down(MouseButton::Left), pos, Mods::NONE);
    click(&mut a, (79, 22));
    click(&mut a, (79, 21));
    click(&mut a, (78, 22));
    a.paint();
    assert_eq!((a.scroll_x_px, a.vt.scroll_y_px), (608, 288));
    click(&mut a, (79, 22));
    assert_eq!((a.scroll_x_px, a.vt.scroll_y_px), (0, 0));
    key(&mut a, 'o', Mods::ALT);
    assert!(a.layout.drawer_overlay);
    click(&mut a, (45, 14));
    assert!(a.panel.is_none());
    assert_eq!((a.scroll_x_px, a.vt.scroll_y_px), (0, 0));
}

#[test]
fn identical_target_is_silent_and_changed_target_only_sends_chrome() {
    for (protocol, sig) in [(Kitty, "\x1b_G"), (Sixel, "\x1bP"), (ITerm2, "\x1b]1337;")] {
        let mut a = CanvasApp::new(
            DocxDocument::create_blank().unwrap(),
            launch(protocol),
            (120, 36),
        );
        assert!(frame(&mut a).contains(&format!("\x1b[7;6H{sig}")));
        for (pos, changed) in [
            ((1, 0), true),
            ((2, 0), false),
            ((1, 35), true),
            ((1, 35), false),
        ] {
            mouse(&mut a, Moved, pos, Mods::NONE);
            let out = frame(&mut a);
            assert!(!out.contains(&format!("\x1b[7;6H{sig}")));
            if changed {
                assert!(out.contains(sig) && out.ends_with("\x1b[?25h"));
            } else {
                assert_eq!(out.len(), 0);
            }
        }
    }
}

#[test]
fn words_and_logical_paragraphs_in_both_views() {
    for mode in [ViewMode::Paginated, ViewMode::Continuous] {
        let mut a = app((120, 36));
        if mode == ViewMode::Continuous {
            key(&mut a, 'v', Mods::ALT);
        }
        let text = "hello world ".repeat(550);
        a.paste(&text);
        a.handle_key(KeyEvent::new(KeyCode::Home, Mods::CONTROL));
        if mode == ViewMode::Paginated {
            assert!(a.page_view().unwrap().0.pages.len() > 1);
        }
        let (x, y) = a.caret_cell().unwrap();
        for expected in [None, Some((0, 5)), Some((0, text.len())), None] {
            for kind in [Down(MouseButton::Left), Up(MouseButton::Left)] {
                mouse(&mut a, kind, (x + 1, y), Mods::NONE);
            }
            assert_eq!(a.doc.para(0).unwrap().selection(), expected);
        }
        assert_eq!(a.doc.para(0).unwrap().text(), text);
    }
}

#[test]
fn f6_preserves_full_view_and_input_state() {
    assert_eq!(CanvasViewState::default().view_mode, ViewMode::Paginated);
    let mut l = launch(Kitty);
    l.view_state = Some(CanvasViewState {
        view_mode: ViewMode::Continuous,
        zoom_mode: ZoomMode::Manual(105),
        markup: MarkupView::All,
        ribbon_expanded: false,
        show_ruler: false,
        drawer: Some(Panel::Outline),
        drawer_width: Some(31),
        originally_signed: true,
        hangul_mode: true,
        dark_paper: true,
        legacy_ctrl_equals_subscript: true,
        ..Default::default()
    });
    let mut a = CanvasApp::new(DocxDocument::create_blank().unwrap(), l, (120, 36));
    a.handle_key(KeyEvent::from(KeyCode::F(6)));
    let CanvasExit::SwitchToText {
        doc, view_state, ..
    } = a.into_exit()
    else {
        panic!()
    };
    assert!(view_state.originally_signed && view_state.hangul_mode && view_state.dark_paper);
    let mut text = docx_cli::tui::App::from_doc(
        "visit.docx".into(),
        doc,
        bitefoundry_theme::SemanticStyles::new(bitefoundry_theme::editorial_dark()),
        true,
        false,
    );
    text.apply_view_state(None, Some(&view_state));
    let mut l = launch(Kitty);
    l.view_state = Some(view_state);
    text.handle_key(KeyEvent::from(KeyCode::F(6)));
    assert!(text.switch_to_canvas);
    docx_cli::tui::apply_text_return_to_view_state(&mut l.view_state, &text);
    assert!(l.view_state.as_ref().unwrap().originally_signed);
    let returned = DocxDocument::from_bytes(
        text.doc().source_bytes().to_vec(),
        bitefoundry_docx::OpcConfig::default(),
    )
    .unwrap();
    let back = CanvasApp::new(returned, l, (120, 36));
    assert_eq!(back.view_mode, ViewMode::Continuous);
    assert_eq!(back.zoom_mode, ZoomMode::Manual(105));
    assert_eq!(back.doc.markup, MarkupView::All);
    assert_eq!(back.panel, Some(Panel::Outline));
    assert_eq!(back.layout.drawer.width, 31);
    assert!(back.layout.ribbon.is_empty() && back.layout.ruler.is_empty());
    assert!(back.hangul_mode && back.dark_paper && back.legacy_ctrl_equals_subscript);
}

#[test]
fn duplicate_inline_controls_have_distinct_selectors_and_identical_public_text() {
    let mut a = app((120, 36));
    a.paste("same same same");
    for at in [10, 5] {
        a.apply_semantic_edit(DocEdit::InsertSdt {
            after_path: None,
            in_paragraph: Some("/body/p[1]".into()),
            at_char: Some(at),
            kind: SdtInsertKind::PlainText,
            alias: None,
            tag: None,
            placeholder: None,
            lock: Default::default(),
            value: Some(SdtValue::Text("same".into())),
        })
        .unwrap();
    }
    let controls = a.docx().sdts();
    assert_eq!(controls.len(), 2);
    assert_eq!(controls[0].target, "/body/p[1]/sdt[1]");
    assert_eq!(controls[1].target, "/body/p[1]/sdt[2]");
    assert_eq!(controls[0].text, "same");
    assert_eq!(controls[1].text, "same");
    assert_eq!(a.doc.para(0).unwrap().text().matches("same").count(), 5);
    let second = controls[1].target.clone();
    a.apply_semantic_edit(DocEdit::SetSdtValue {
        selector: second,
        value: SdtValue::Text("changed".into()),
    })
    .unwrap();
    assert_eq!(a.docx().sdts()[0].text, "same");
    assert_eq!(a.docx().sdts()[1].text, "changed");
}

#[test]
fn page_fit_survives_resize_and_web_paper_extends_to_bottom() {
    let mut l = launch(Kitty);
    l.caps.cell_px = (9, 19);
    let mut a = CanvasApp::new(DocxDocument::create_blank().unwrap(), l, (80, 24));
    a.set_zoom_mode(ZoomMode::FitPage);
    assert_eq!(a.projection().scale, 310. / 1123.);
    assert_eq!(a.paint().len(), 684 * 342 * 4);
    a.resize(120, 5);
    assert_eq!(a.paint().len(), 115 * 9 * 19 * 2 * 4);
    a.resize(120, 12);
    assert_eq!(a.zoom_mode, ZoomMode::FitPage);
    assert_eq!(a.projection().scale, 139. / 1123.);
    key(&mut a, 'v', Mods::ALT);
    key(&mut a, '0', Mods::ALT);
    a.paste("small");
    let (w, h) = (a.vt.px_w as usize, a.vt.px_h as usize);
    let at = ((h - 1) * w + w / 2) * 4;
    assert_eq!(&a.paint()[at..at + 4], &[255; 4]);
    mouse(&mut a, Down(MouseButton::Left), (30, 9), Mods::NONE);
    assert_eq!(a.caret(), 5);
    assert_eq!(a.doc.para(0).unwrap().text(), "small");
}

#[test]
fn blank_sheet_moves_to_the_nearest_boundary_without_an_edit() {
    let mut a = app((120, 36));
    a.paste("first\nlast");
    let before = a.doc.para(1).unwrap().text();
    let click = |a: &mut CanvasApp, at| mouse(a, Down(MouseButton::Left), at, Mods::CONTROL);
    click(&mut a, (50, 7));
    assert_eq!((a.active, a.caret()), (0, 0));
    click(&mut a, (50, 30));
    assert_eq!((a.active, a.caret()), (1, before.len()));
    assert_eq!(a.doc.para(1).unwrap().text(), before);
    key(&mut a, 'z', Mods::CONTROL);
    assert_eq!(a.doc.blocks.len(), 1);
    assert!(!a.dirty());
}
