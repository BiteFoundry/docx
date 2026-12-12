//! Headless end-to-end input through both editors.
use bitefoundry_docx::{
    DocEdit, DocumentProtection, DocxDocument, EditOptions, HeaderFooterKind, HeaderFooterSlot,
    ProtectionKind, SdtInsertKind, SdtValue, SectionBreakType,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use crossterm::event::{
    Event,
    KeyCode::*,
    KeyEvent, KeyModifiers as Mods,
    MouseButton::Left as L,
    MouseEvent,
    MouseEventKind::{self, Down as Press, Drag, Up as Release},
};
use docx_cli::{
    canvas::{
        chrome_contract::RibbonCommand as Cmd,
        clipboard::{html_to_runs, runs_to_html, RichClip},
        dialog::DialogKind,
        edge_speed,
        ruler::RulerMarker,
        CanvasApp, CanvasExit, CanvasLaunch, MarkupView, ViewMode,
    },
    ops::{DraftOutput, PathScope},
    tui::{self, App},
};
use std::{fs, path::PathBuf};
#[path = "support/forms.rs"]
mod forms;

const P: &str = "/body/p[1]";
const TABLE: &str = "/body/tbl[1]";

fn canvas(doc: DocxDocument, path: Option<PathBuf>) -> CanvasApp {
    CanvasApp::new(
        doc,
        CanvasLaunch {
            path,
            author: "Sam".into(),
            caps: TerminalGraphicsCaps {
                protocol: TerminalImageProtocol::Kitty,
                cell_px: (8, 16),
                cell_px_exact: true,
            },
            pending_edits: vec![],
            dirty: false,
            hangul_mode: false,
            view_state: None,
        },
        (150, 66),
    )
}
fn fixture(edits: &[DocEdit]) -> DocxDocument {
    let (bytes, _) = DocxDocument::create_blank()
        .unwrap()
        .apply_edits_bytes(edits, &Default::default())
        .unwrap();
    DocxDocument::from_bytes(bytes, Default::default()).unwrap()
}
fn app(edits: &[DocEdit]) -> CanvasApp {
    canvas(fixture(edits), None)
}
fn mouse(a: &mut CanvasApp, kind: MouseEventKind, (column, row): (u16, u16)) {
    a.handle_mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: Mods::NONE,
    });
}
fn click(a: &mut CanvasApp, pt: (u16, u16)) {
    mouse(a, Press(L), pt);
    mouse(a, Release(L), pt);
}
fn cell(a: &CanvasApp, x: i32, y: i32) -> (u16, u16) {
    if let Some((_, v)) = a.page_view() {
        let (x, y) = v.to_canvas(x, y);
        a.vt.canvas_to_cell(x, y).unwrap()
    } else {
        a.vt.doc_to_cell(x, y).unwrap()
    }
}
fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(Char(c), Mods::CONTROL)
}
fn text(doc: DocxDocument) -> App {
    App::from_doc(
        "draft".into(),
        doc,
        SemanticStyles::new(editorial_dark()),
        true,
        false,
    )
}

#[test]
fn page_batch_retains_pending_text_on_undo_and_failure() {
    let mut a = app(&[DocEdit::InsertSectionBreak {
        after_path: P.into(),
        break_type: SectionBreakType::NextPage,
    }]);
    a.paste("draft");
    let before = a.docx().source_bytes().to_vec();
    a.dispatch_command(Cmd::PageSetup);
    forms::submit_form(
        &mut a,
        &[
            ("Scope", "All sections"),
            ("Columns", "2"),
            ("Page number format", "upperRoman"),
            ("Start page", "3"),
            ("Page background", "ABCDEF"),
            ("Line numbers", "true"),
        ],
    );
    assert_eq!(a.docx().sections().len(), 2);
    for s in a.docx().sections() {
        assert_eq!(s.columns.num, 2);
        assert_eq!(s.page_num_fmt.as_deref(), Some("upperRoman"));
        assert_eq!(s.page_num_start, Some(3));
        assert!(s.line_numbering.is_some());
    }
    assert_eq!(a.docx().page_background(), Some("ABCDEF"));
    a.dispatch_command(Cmd::Undo);
    assert_eq!(a.docx().source_bytes(), before);
    assert_eq!(a.doc.para(0).unwrap().text(), "draft");
    let bad = DocEdit::DeleteSectionBreak { section_index: 99 };
    assert!(a
        .apply_edits_with_options(
            &[DocEdit::SetTrackRevisions { enabled: true }, bad],
            EditOptions::default()
        )
        .is_err());
    assert!(!a.docx().track_revisions());
    assert_eq!(a.docx().source_bytes(), before);
    a.dispatch_command(Cmd::Undo);
    assert!(!a.dirty());
}

#[test]
fn restrictions_match_on_text_and_canvas() {
    for kind in [
        ProtectionKind::ReadOnly,
        ProtectionKind::Comments,
        ProtectionKind::Forms,
        ProtectionKind::TrackedChanges,
        ProtectionKind::None,
    ] {
        let edit = DocEdit::SetDocumentProtection {
            protection: Some(DocumentProtection {
                kind,
                formatting: kind == ProtectionKind::None,
                enforced: true,
            }),
        };
        let mut a = app(std::slice::from_ref(&edit));
        let mut t = text(fixture(&[edit]));
        a.paste("typed");
        t.handle_key(Char('e').into());
        t.paste("typed");
        t.handle_key(Enter.into());
        let allowed = matches!(kind, ProtectionKind::TrackedChanges | ProtectionKind::None);
        assert_eq!(a.dirty(), allowed, "{kind:?}");
        assert_eq!(t.is_dirty(), allowed, "{kind:?}");
        a.dispatch_command(Cmd::PageSetup);
        if a.form_dialog.is_some() {
            a.handle_key(Enter.into());
        }
        assert_eq!(a.docx().sections()[0].columns.num, 1);
        if kind == ProtectionKind::None {
            a.handle_key(Esc.into());
            a.dispatch_command(Cmd::Bold);
            assert!(!a.style.bold);
        }
    }
}

#[test]
fn signed_decisions_survive_text_return() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("signed.docx");
    let bytes = fs::read("tests/fixtures/signed_doc.docx").unwrap();
    fs::write(&path, &bytes).unwrap();
    let mut t = text(DocxDocument::open(&path).unwrap());
    t.apply_view_state(Some(path.clone()), None);
    t.handle_key(ctrl('s'));
    assert!(t.form_dialog.is_none());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let mut a = canvas(DocxDocument::open(&path).unwrap(), Some(path.clone()));
    a.handle_key(ctrl('s'));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    a.paste("unsaved");
    a.handle_key(ctrl('s'));
    assert_eq!(a.form_dialog.as_ref().unwrap().kind, DialogKind::SignedSave);
    a.handle_key(Esc.into());
    assert!(a.dirty());
    a.handle_key(ctrl('s'));
    a.handle_key(Enter.into());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let copy = DocxDocument::open(dir.path().join("signed-unsigned.docx")).unwrap();
    assert!(!copy.outline().digitally_signed);
    assert!(copy
        .to_clean_markdown(&Default::default())
        .contains("unsaved"));
    a.handle_key(F(6).into());
    let CanvasExit::SwitchToText {
        doc,
        pending_edits,
        view_state,
        dirty,
        ..
    } = a.into_exit()
    else {
        panic!()
    };
    let mut t = App::from_doc(
        "signed.docx".into(),
        tui::materialize_for_text(&doc, &pending_edits, "Sam", false).unwrap(),
        SemanticStyles::new(editorial_dark()),
        true,
        dirty,
    );
    t.apply_view_state(Some(path.clone()), Some(&view_state));
    let mut state = Some(view_state);
    tui::apply_text_return_to_view_state(&mut state, &t);
    assert!(state.unwrap().originally_signed);
    t.handle_key(ctrl('s'));
    assert_eq!(t.form_dialog.as_ref().unwrap().kind, DialogKind::SignedSave);
    t.handle_key(Right.into());
    t.handle_key(Enter.into());
    assert!(!t.is_dirty());
    assert!(
        !DocxDocument::open(&path)
            .unwrap()
            .outline()
            .digitally_signed
    );
}

#[test]
fn scoped_live_file_actions_and_text_menu() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = app(&[]);
    a.paste("live draft");
    for (cmd, name) in [
        (Cmd::SaveCopy, "copy.docx"),
        (Cmd::ExportMarkdown, "draft.md"),
        (Cmd::ExportRtf, "draft.rtf"),
        (Cmd::Sanitize, "clean.docx"),
        (Cmd::ExportPdf, "draft.pdf"),
    ] {
        a.dispatch_command(cmd);
        let path = dir.path().join(name);
        let mut fields = vec![("Output", path.to_str().unwrap())];
        if cmd == Cmd::ExportPdf {
            fields.extend([("Pages", "1"), ("Markup", "All")]);
        }
        forms::submit_form(&mut a, &fields);
        assert!(a.dirty() && a.path.is_none());
        if name.ends_with("docx") {
            assert!(DocxDocument::open(&path)
                .unwrap()
                .to_clean_markdown(&Default::default())
                .contains("live draft"));
        } else if cmd == Cmd::ExportPdf {
            assert!(fs::read(path).unwrap().starts_with(b"%PDF"));
        } else {
            assert!(fs::read_to_string(path).unwrap().contains("live"));
        }
    }
    let scope = PathScope::new(Some(dir.path())).unwrap();
    let doc = DocxDocument::open(dir.path().join("copy.docx")).unwrap();
    let mut req = DraftOutput {
        command: Cmd::Fill,
        input: Some("vars.json".into()),
        output: "filled.docx".into(),
        markup: MarkupView::Simple,
        pages: None,
    };
    fs::write(dir.path().join("vars.json"), r#"{"name":"Ada"}"#).unwrap();
    req.write(&doc, None, &scope).unwrap();
    a.paste(" {{name}}");
    for (cmd, name, data, file) in [
        (Cmd::Fill, "letter.docx", r#"{"name":"Ada"}"#, "letter.docx"),
        (
            Cmd::Merge,
            "letters",
            r#"[{"name":"Ada"}]"#,
            "letters/0001.docx",
        ),
    ] {
        let data_path = dir.path().join("data.json");
        fs::write(&data_path, data).unwrap();
        a.dispatch_command(cmd);
        forms::submit_form(
            &mut a,
            &[
                ("Input file", data_path.to_str().unwrap()),
                ("Output", dir.path().join(name).to_str().unwrap()),
            ],
        );
        let out = DocxDocument::open(dir.path().join(file)).unwrap();
        assert!(out
            .to_clean_markdown(&Default::default())
            .contains("live draft Ada"));
        assert!(a.dirty());
    }
    req.command = Cmd::Merge;
    req.output = "batch".into();
    fs::write(dir.path().join("vars.json"), r#"[{"name":"Ada"}]"#).unwrap();
    req.write(&doc, None, &scope).unwrap();
    assert!(dir.path().join("batch/0001.docx").exists());
    req.output = "../outside".into();
    assert!(req.write(&doc, None, &scope).is_err());
    req.output = "inside".into();
    req.input = Some("../private".into());
    assert!(req.write(&doc, None, &scope).is_err());
    let mut t = text(doc);
    t.handle_key(Char('b').into());
    assert_eq!(t.drawer, Some(tui::Drawer::Bookmarks));
    t.handle_key(Char('b').into());
    t.dispatch_command(Cmd::Theme);
    assert!(t.theme_picker.is_some());
    t.handle_key(Esc.into());
    t.handle_key(Char('e').into());
    t.paste("text changes");
    t.handle_key(Enter.into());
    let out = dir.path().join("text.md");
    t.dispatch_command(Cmd::ExportMarkdown);
    t.paste(out.to_str().unwrap());
    t.handle_key(Enter.into());
    assert!(fs::read_to_string(out).unwrap().contains("text changes"));
    assert!(t.is_dirty());
}

#[test]
fn inline_story_is_lazy_and_restores_continuous() {
    let mut a = app(&[]);
    a.dispatch_command(Cmd::ViewContinuous);
    a.paste("body");
    let before = (a.focus(), a.caret(), a.vt.scroll_y_px);
    a.dispatch_command(Cmd::Header);
    assert_eq!(a.view_mode, ViewMode::Paginated);
    assert_eq!(
        a.editing_story,
        Some((0, HeaderFooterKind::Header, HeaderFooterSlot::Default))
    );
    a.handle_key(Esc.into());
    assert_eq!(a.view_mode, ViewMode::Continuous);
    assert_eq!(before, (a.focus(), a.caret(), a.vt.scroll_y_px));
    assert!(a.docx().sections()[0].header_refs.is_empty());
    a.dispatch_command(Cmd::ViewPaginated);
    a.dispatch_command(Cmd::ScrollHome);
    a.paint();
    let p = &a.page_view().unwrap().0.pages[0];
    let pt = cell(&a, p.width_px / 2, p.sheet_y_px + 30);
    click(&mut a, pt);
    assert_eq!(a.editing_story, None);
    click(&mut a, pt);
    assert!(a.editing_story.is_some());
    a.paste("Header");
    assert!(a.status.contains("/hdr/p[1]"), "{}", a.status);
    a.dispatch_command(Cmd::SwitchStory);
    a.paste("Footer");
    assert!(a.status.contains("/ftr/p[1]"), "{}", a.status);
    a.dispatch_command(Cmd::CloseStory);
    assert_eq!(a.doc.para(0).unwrap().text(), "body");
}

#[test]
fn tsv_html_roundtrip_and_table_grid() {
    let clip = RichClip::from_plain("one\ttwo\n셋\tfour");
    let html = runs_to_html(&clip.paras);
    assert!(html.contains("<table><tr><td>"));
    assert_eq!(
        RichClip {
            paras: html_to_runs(&html)
        }
        .to_plain(),
        clip.to_plain()
    );
    let mut a = app(&[DocEdit::InsertTable {
        after_path: Some(P.into()),
        rows: 2,
        cols: 3,
    }]);
    a.active = 1;
    a.paste(&clip.to_plain());
    assert_eq!(
        a.doc.table(1).unwrap().rows[1].cells[0].paras[0].text(),
        "셋",
        "{}",
        a.status
    );
    a.dispatch_command(Cmd::SelectRow);
    a.dispatch_command(Cmd::CellFill);
    assert!(a.doc.table(1).unwrap().rows[0]
        .cells
        .iter()
        .all(|c| c.shading.is_some()));
    a.dispatch_command(Cmd::Undo);
    a.apply_semantic_edit(DocEdit::TableMergeCells {
        table_path: TABLE.into(),
        start_row: 1,
        start_col: 1,
        end_row: 1,
        end_col: 2,
    })
    .unwrap();
    a.active = 1;
    a.cell = (0, 0, 0);
    a.dispatch_command(Cmd::ColumnRight);
    assert_eq!(a.doc.table(1).unwrap().col_ws.len(), 4, "{}", a.status);
    a.dispatch_command(Cmd::Undo);
    assert_eq!(a.doc.table(1).unwrap().col_ws.len(), 3);
}

#[test]
fn ruler_guide_focus_loss_and_one_step_undo() {
    let mut a = app(&[]);
    a.chrome();
    let y = a.layout.ruler.y;
    let x = |a: &CanvasApp| {
        a.layout.ruler.x
            + a.ruler_hits
                .as_ref()
                .unwrap()
                .markers
                .iter()
                .find(|m| m.1 == RulerMarker::FirstLineIndent)
                .unwrap()
                .0 as u16
    };
    let at = (x(&a), y);
    let to = (at.0 + 6, y);
    mouse(&mut a, Press(L), at);
    mouse(&mut a, Drag(L), to);
    assert!(!a.dirty());
    a.handle_event(Event::FocusLost);
    mouse(&mut a, Release(L), to);
    assert!(!a.dirty());
    mouse(&mut a, Press(L), at);
    mouse(&mut a, Drag(L), to);
    mouse(&mut a, Release(L), to);
    assert!(a.dirty(), "{}", a.status);
    a.dispatch_command(Cmd::Undo);
    assert!(!a.dirty());
    for (p, s) in [(4, -3), (5, -2), (6, -1), (7, 0), (18, 1), (19, 2), (20, 3)] {
        assert_eq!(edge_speed(p, 5, 20), s);
    }
    assert!(!a.edge_tick());
}

#[test]
fn duplicate_inline_controls_are_edited_by_selector() {
    let mut a = app(&[]);
    a.paste("body");
    for i in [3, 1] {
        a.apply_semantic_edit(DocEdit::InsertSdt {
            after_path: None,
            in_paragraph: Some(P.into()),
            at_char: Some(i),
            kind: SdtInsertKind::PlainText,
            alias: None,
            tag: None,
            placeholder: None,
            lock: Default::default(),
            value: Some(SdtValue::Text("same".into())),
        })
        .unwrap();
    }
    a.handle_key(KeyEvent::new(Char('4'), Mods::ALT));
    a.handle_key(Tab.into());
    let idx = a.control_focus().unwrap();
    a.handle_key(Enter.into());
    a.paste("!");
    a.handle_key(Enter.into());
    assert_eq!(a.docx().sdts()[idx].text, "same!");
    assert_eq!(a.docx().sdts()[1 - idx].text, "same");
}

#[test]
fn image_handles_in_both_views_and_reset() {
    let mut png = std::io::Cursor::new(vec![]);
    image::RgbImage::new(100, 50)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    for view in [Cmd::ViewContinuous, Cmd::ViewPaginated] {
        let mut a = app(&[DocEdit::InsertInlineImage {
            path: P.into(),
            at_char: Some(0),
            image_bytes: png.get_ref().clone(),
            extension: "png".into(),
            width_emu: Some(200 * 9525),
            height_emu: Some(100 * 9525),
            alt_name: None,
        }]);
        a.dispatch_command(view);
        a.dispatch_command(Cmd::ScrollHome);
        a.paint();
        let hit = a
            .page_view()
            .map(|(l, _)| l.pages[0].objects[0].clone())
            .unwrap_or_else(|| a.doc.rendered_objects()[0].clone());
        let (x, y, w, h) = hit.rect_doc_px;
        let center = cell(&a, x + w / 2, y + h / 2);
        click(&mut a, center);
        assert_eq!(a.image, Some(0));
        let size = |a: &CanvasApp| a.doc.para(0).unwrap().images[0].width_emu;
        for (dx, dy) in [
            (0, 0),
            (1, 0),
            (2, 0),
            (0, 1),
            (2, 1),
            (0, 2),
            (1, 2),
            (2, 2),
        ] {
            let point = cell(&a, x + w * dx / 2, y + h * dy / 2);
            let to = (point.0 + 2, point.1 + 1);
            mouse(&mut a, Press(L), point);
            mouse(&mut a, Drag(L), to);
            a.paint();
            assert_eq!(size(&a), 200 * 9525);
            mouse(&mut a, Release(L), to);
            assert_ne!(size(&a), 200 * 9525, "{view:?} {dx},{dy} {}", a.status);
            a.dispatch_command(Cmd::Undo);
            assert_eq!(size(&a), 200 * 9525);
            a.image = Some(0);
            a.paint();
        }
        a.dispatch_command(Cmd::ResetImageSize);
        assert_eq!(size(&a), 100 * 9525);
    }
}

#[test]
fn table_drag_single_commit_and_cross_cell_copy() {
    let mut a = app(&[DocEdit::InsertTable {
        after_path: Some(P.into()),
        rows: 2,
        cols: 3,
    }]);
    a.dispatch_command(Cmd::ViewContinuous);
    a.active = 1;
    a.paste("alpha\tbeta\tgamma\n1\t2\t3");
    a.paint();
    let grid = a.doc.table(1).unwrap().geometry(1);
    let y = (grid.rows[0].1 + grid.rows[0].2) / 2;
    let at = cell(&a, grid.edges[1], y);
    let to = (at.0 + 3, at.1);
    let old = a.docx().source_bytes().to_vec();
    mouse(&mut a, Press(L), at);
    mouse(&mut a, Drag(L), to);
    assert_eq!(old, a.docx().source_bytes());
    mouse(&mut a, Release(L), to);
    assert!(old != a.docx().source_bytes(), "{}", a.status);
    a.dispatch_command(Cmd::Undo);
    assert_eq!(old, a.docx().source_bytes());
    let at = cell(&a, grid.edges[0] + 12, y);
    let end = cell(&a, grid.edges[1] + 90, y);
    mouse(&mut a, Press(L), at);
    mouse(&mut a, Drag(L), end);
    mouse(&mut a, Release(L), end);
    assert!(a.ribbon_snapshot().has_selection);
    a.dispatch_command(Cmd::Copy);
    a.active = 0;
    a.dispatch_command(Cmd::PasteText);
    assert!(a.doc.para(0).unwrap().text().contains('\t'));
}

#[test]
fn duplicate_equation_clicks_target_second_in_both_views() {
    let eq = DocEdit::InsertEquation {
        path: P.into(),
        latex: "x+1".into(),
        display: false,
    };
    for view in [Cmd::ViewPaginated, Cmd::ViewContinuous] {
        let mut a = app(&[eq.clone(), eq.clone()]);
        a.dispatch_command(view);
        a.dispatch_command(Cmd::ScrollHome);
        a.paint();
        let objects = a
            .page_view()
            .map(|(l, _)| l.pages[0].objects.clone())
            .unwrap_or_else(|| a.doc.rendered_objects());
        let (x, y, w, h) = objects[1].rect_doc_px;
        let pt = cell(&a, x + w / 2, y + h / 2);
        click(&mut a, pt);
        a.dispatch_command(Cmd::EditEquation);
        forms::submit_form(&mut a, &[("LaTeX", "y")]);
        assert_eq!(a.docx().equations()[1].latex, "y");
        assert_ne!(a.docx().equations()[0].latex, "y");
    }
}

fn drag(a: &mut CanvasApp, at: (u16, u16), to: (u16, u16)) {
    mouse(a, Press(L), at);
    mouse(a, Drag(L), to);
    mouse(a, Release(L), to);
}
fn marker(a: &mut CanvasApp, m: RulerMarker) -> (u16, u16) {
    a.chrome();
    let hits = &a.ruler_hits.as_ref().unwrap().markers;
    let offset = hits
        .iter()
        .find(|h| h.1 == m)
        .unwrap_or_else(|| panic!("{m:?} {hits:?}"))
        .0;
    (a.layout.ruler.x + offset as u16, a.layout.ruler.y)
}

#[test]
fn ruler_margins_indents_and_tab_lifecycle() {
    use RulerMarker::*;
    for m in [
        FirstLineIndent,
        LeftIndentBox,
        HangingIndent,
        RightIndent,
        LeftMargin,
        RightMargin,
    ] {
        let mut a = app(&[]);
        let at = marker(&mut a, m);
        let to = (
            if matches!(m, RightIndent | RightMargin) {
                at.0 - 5
            } else {
                at.0 + 5
            },
            at.1,
        );
        mouse(&mut a, Press(L), at);
        mouse(&mut a, Drag(L), to);
        a.handle_key(Esc.into());
        mouse(&mut a, Release(L), to);
        assert!(!a.dirty());
        let old = a.docx().source_bytes().to_vec();
        drag(&mut a, at, to);
        assert!(a.docx().source_bytes() != old, "{m:?} {}", a.status);
        a.dispatch_command(Cmd::Undo);
        assert_eq!(a.docx().source_bytes(), old);
        assert!(!a.dirty());
    }
    let mut a = app(&[]);
    let at = marker(&mut a, LeftIndentBox);
    click(&mut a, (at.0 + 19, at.1));
    let first = a.doc.para(0).unwrap().tabs.clone();
    assert_eq!(first.len(), 1, "{}", a.status);
    let pt = marker(&mut a, TabStop(0));
    drag(&mut a, pt, (pt.0 + 4, pt.1));
    let moved = a.doc.para(0).unwrap().tabs.clone();
    assert_ne!(first, moved);
    let pt = marker(&mut a, TabStop(0));
    drag(&mut a, pt, (pt.0, pt.1 + 2));
    assert!(a.doc.para(0).unwrap().tabs.is_empty(), "{}", a.status);
    a.dispatch_command(Cmd::Undo);
    assert_eq!(a.doc.para(0).unwrap().tabs, moved);
}

#[test]
fn engine_reports_legacy_horizontal_merge_without_writing() {
    let mut a = canvas(
        DocxDocument::open("tests/fixtures/n3b_hmerge.docx").unwrap(),
        None,
    );
    a.active = 1;
    for cmd in [Cmd::ColumnLeft, Cmd::ColumnRight, Cmd::DeleteColumn] {
        a.dispatch_command(cmd);
        assert!(a.status.contains("hMerge"), "{cmd:?} {}", a.status);
        assert!(!a.dirty());
    }
}

#[test]
fn rectangle_drag_merges_and_merged_column_deletes_one_grid_unit() {
    let mut a = app(&[DocEdit::InsertTable {
        after_path: Some(P.into()),
        rows: 2,
        cols: 3,
    }]);
    a.dispatch_command(Cmd::ViewContinuous);
    a.paint();
    let g = a.doc.table(1).unwrap().geometry(1);
    let y = (g.rows[0].1 + g.rows[0].2) / 2;
    let from = cell(&a, g.edges[0] + 4, y);
    let to = cell(&a, g.edges[1] + 20, y);
    drag(&mut a, from, to);
    a.paint();
    a.dispatch_command(Cmd::MergeCells);
    assert_eq!(
        a.doc.table(1).unwrap().footprint(0, 0).col_span,
        2,
        "{}",
        a.status
    );
    a.active = 1;
    a.cell = (0, 0, 0);
    a.dispatch_command(Cmd::DeleteColumn);
    assert_eq!(a.doc.table(1).unwrap().col_ws.len(), 2, "{}", a.status);
    a.dispatch_command(Cmd::Undo);
    assert_eq!(a.doc.table(1).unwrap().col_ws.len(), 3);
}

#[test]
fn unsaved_selected_tsv_conversion_and_case_change_are_reversible() {
    let mut a = app(&[]);
    a.paste("alpha\tbeta\ngamma\tdelta");
    a.dispatch_command(Cmd::SelectAll);
    a.dispatch_command(Cmd::ChangeCase);
    assert_eq!(a.doc.para(0).unwrap().text(), "ALPHA\tBETA");
    a.dispatch_command(Cmd::Undo);
    a.dispatch_command(Cmd::SelectAll);
    a.dispatch_command(Cmd::TextToTable);
    let t = (0..a.doc.blocks.len())
        .find_map(|i| a.doc.table(i))
        .unwrap_or_else(|| panic!("{}", a.status));
    assert_eq!(t.rows[1].cells[1].paras[0].text(), "delta");
    a.dispatch_command(Cmd::Undo);
    assert_eq!(a.doc.para(0).unwrap().text(), "alpha\tbeta");
}

#[test]
fn indented_first_glyph_click_is_at_the_rendered_caret() {
    use RulerMarker::*;
    for m in [FirstLineIndent, HangingIndent] {
        let mut a = app(&[]);
        a.paste(&"W".repeat(150));
        let pt = marker(&mut a, m);
        drag(&mut a, pt, (pt.0 + 8, pt.1));
        for view in [Cmd::ViewContinuous, Cmd::ViewPaginated] {
            a.dispatch_command(view);
            a.dispatch_command(Cmd::ScrollHome);
            a.doc.para_mut(0).unwrap().set_caret(0);
            a.paint();
            let origin = a.caret_cell().unwrap();
            a.doc.para_mut(0).unwrap().set_caret(30);
            click(&mut a, origin);
            assert!(a.caret() <= 1, "{view:?} {m:?} {}", a.caret());
            assert!(origin.0.abs_diff(a.caret_cell().unwrap().0) <= 2);
        }
    }
}

fn image_edit(path: &str, width: u64) -> DocEdit {
    let image_bytes = bitefoundry_media::encode_png_rgba_fast(&[128; 64], 4, 4).unwrap();
    DocEdit::InsertInlineImage {
        path: path.into(),
        at_char: None,
        image_bytes,
        extension: "png".into(),
        width_emu: Some(width * 9525),
        height_emu: Some(68 * 9525),
        alt_name: Some("logo".into()),
    }
}

#[test]
fn second_image_in_same_paragraph_and_clamped_resize() {
    for view in [Cmd::ViewContinuous, Cmd::ViewPaginated] {
        let mut a = app(&[image_edit(P, 140), image_edit(P, 180)]);
        a.dispatch_command(view);
        a.dispatch_command(Cmd::ScrollHome);
        a.paint();
        let hits = a
            .page_view()
            .map(|(l, _)| l.pages[0].objects.clone())
            .unwrap_or_else(|| a.doc.rendered_objects());
        assert_eq!(hits.len(), 2);
        let (x, y, w, h) = hits[1].rect_doc_px;
        let pt = cell(&a, x + w / 2, y + h / 2);
        click(&mut a, pt);
        assert_eq!(a.image, Some(1));
        a.dispatch_command(Cmd::DeleteImage);
        let images = &a.doc.para(0).unwrap().images;
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].width_emu, 140 * 9525);
        let mut a = app(&[image_edit(P, 1600)]);
        a.dispatch_command(view);
        a.dispatch_command(Cmd::ScrollHome);
        a.paint();
        let hit = a
            .page_view()
            .map(|(l, _)| l.pages[0].objects[0].clone())
            .unwrap_or_else(|| a.doc.rendered_objects()[0].clone());
        let (x, y, w, h) = hit.rect_doc_px;
        assert!(w < 1600);
        let center = cell(&a, x + w / 2, y + h / 2);
        click(&mut a, center);
        let corner = cell(&a, x + w, y + h);
        drag(&mut a, corner, (corner.0 - 4, corner.1));
        let width = a.doc.para(0).unwrap().images[0].width_emu;
        assert!(
            width < 1600 * 9525 && width > 1200 * 9525,
            "{width} {view:?} {}",
            a.status
        );
        a.dispatch_command(Cmd::Undo);
        assert_eq!(a.doc.para(0).unwrap().images[0].width_emu, 1600 * 9525);
    }
}

#[test]
fn header_edit_preserves_logo_watermark_and_sibling_section() {
    use bitefoundry_docx::{
        types::{BodyBlock, InlineSegment},
        HeaderFooterAction, StyledRunInput, WatermarkAction, WatermarkSpec,
    };
    let header = |i, s: &str| DocEdit::SetHeaderFooter {
        section_index: Some(i),
        kind: HeaderFooterKind::Header,
        slot: HeaderFooterSlot::Default,
        action: HeaderFooterAction::Set {
            text_runs: vec![StyledRunInput {
                text: s.into(),
                ..Default::default()
            }],
            align: None,
            page_numbers: None,
        },
    };
    let mut a = app(&[
        DocEdit::InsertSectionBreak {
            after_path: P.into(),
            break_type: SectionBreakType::NextPage,
        },
        header(0, "Initial"),
        header(1, "Sibling"),
        DocEdit::EditHeaderFooter {
            section_index: Some(0),
            kind: HeaderFooterKind::Header,
            slot: HeaderFooterSlot::Default,
            edits: vec![image_edit("/hdr/p[1]", 75)],
        },
        DocEdit::SetWatermark {
            section_index: Some(0),
            action: WatermarkAction::Set(WatermarkSpec {
                text: "Draft".into(),
                ..Default::default()
            }),
        },
    ]);
    a.dispatch_command(Cmd::Header);
    a.dispatch_command(Cmd::PreviousSection);
    a.handle_key(ctrl('a'));
    a.paste("Edited");
    a.paint();
    assert!(a.caret_cell().is_some());
    a.dispatch_command(Cmd::CloseStory);
    assert_eq!(a.docx().watermark().unwrap().text, "Draft");
    for (i, expected) in ["Edited", "Sibling"].iter().enumerate() {
        let story = &a.docx().sections()[i].header_refs[0];
        let BodyBlock::Paragraph(p) = &story.blocks[0] else {
            panic!()
        };
        assert!(p
            .segments
            .iter()
            .any(|s| matches!(s,InlineSegment::Text{text,..} if text==expected)));
        if i == 0 {
            assert!(p
                .segments
                .iter()
                .any(|s| matches!(s, InlineSegment::Image { .. })));
        }
    }
}

#[test]
fn indent_cover_and_story_property_forms() {
    let mut a = app(&[]);
    a.paste("Body");
    a.dispatch_command(Cmd::CoverPage);
    forms::submit_form(&mut a, &[("Text", "Annual")]);
    assert_eq!(a.doc.para(0).unwrap().text(), "Annual");
    assert_eq!(a.doc.para(1).unwrap().text(), "Body");
    assert!(a.doc.para(1).unwrap().page_break_before);
    a.dispatch_command(Cmd::Undo);
    a.dispatch_command(Cmd::Indents);
    forms::submit_form(&mut a, &[("Left", "12.7"), ("Hanging", "6.35")]);
    let i = a.doc.para(0).unwrap().indent.as_ref().unwrap();
    assert_eq!(i.left_twips, Some(720));
    assert_eq!(i.hanging_twips, Some(360));
    a.dispatch_command(Cmd::Header);
    a.paste("By ");
    a.dispatch_command(Cmd::StoryProperty);
    forms::submit_form(&mut a, &[("Field", "AUTHOR")]);
    assert!(a
        .docx()
        .fields()
        .iter()
        .any(|f| f.raw_instr.trim() == "AUTHOR"));
    a.dispatch_command(Cmd::CloseStory);
    assert_eq!(a.doc.para(0).unwrap().text(), "Body");
}

#[test]
fn table_hover_chips_insert_at_both_outer_boundaries() {
    let mut a = app(&[DocEdit::InsertTable {
        after_path: Some(P.into()),
        rows: 2,
        cols: 3,
    }]);
    a.dispatch_command(Cmd::ViewContinuous);
    a.paint();
    let g = a.doc.table(1).unwrap().geometry(1);
    for col in 0..=3 {
        let pt = cell(&a, g.edges[col], g.rows[0].1 - 16);
        mouse(&mut a, MouseEventKind::Moved, pt);
        a.paint();
        click(&mut a, pt);
        assert_eq!(
            a.doc.table(1).unwrap().col_ws.len(),
            4,
            "{col} {pt:?} {}",
            a.status
        );
        a.dispatch_command(Cmd::Undo);
        a.paint();
    }
    let pt = cell(&a, g.edges[0] - 15, g.rows[0].2);
    mouse(&mut a, MouseEventKind::Moved, pt);
    a.paint();
    click(&mut a, pt);
    assert_eq!(a.doc.table(1).unwrap().rows.len(), 3, "{}", a.status);
}

#[test]
fn range_handoffs_use_live_page_without_a_desktop() {
    let mut a = app(&[]);
    a.paste("draft print");
    for cmd in [Cmd::Print, Cmd::PrintPreview] {
        a.dispatch_command(cmd);
        forms::submit_form(&mut a, &[("Pages", "1"), ("Markup", "All")]);
        let path = a
            .status
            .strip_prefix("Print PDF: ")
            .unwrap_or_else(|| panic!("{}", a.status));
        assert!(fs::read(path).unwrap().starts_with(b"%PDF"));
        assert!(a.dirty());
    }
}
