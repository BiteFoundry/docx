//! Canvas input and persistence regressions for Wave 1C.
use bitefoundry_docx::{
    DocEdit, DocxDocument, HeaderFooterAction, HeaderFooterKind, HeaderFooterSlot, StyledRunInput,
};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use crossterm::event::{
    KeyCode::{self, *},
    KeyEvent, KeyModifiers as Mods,
    MouseButton::Left as L,
    MouseEvent,
    MouseEventKind::{self, Down as Press, Drag, Up as Release},
};
use docx_cli::canvas::{
    chrome_contract::{ChromeHit as Hit, RibbonCommand as Cmd, RibbonTab},
    popover::PopoverKind,
    CanvasApp, CanvasLaunch, Panel, ZoomMode,
};
#[path = "support/forms.rs"]
mod forms;
use forms::submit_form;
const P: &str = "/body/p[1]";
fn app() -> CanvasApp {
    CanvasApp::new(
        DocxDocument::create_blank().unwrap(),
        CanvasLaunch {
            path: None,
            author: "Test".into(),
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
        (150, 55),
    )
}
fn key(a: &mut CanvasApp, k: KeyCode) {
    a.handle_key(k.into());
}
fn ctrl(a: &mut CanvasApp, c: char) {
    a.handle_key(KeyEvent::new(Char(c), Mods::CONTROL));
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
fn body(a: &mut CanvasApp) {
    a.chrome();
    let r = a.layout.doc;
    click(a, (r.x + r.width / 2, r.y + r.height / 2));
}
fn table() -> DocEdit {
    DocEdit::InsertTable {
        after_path: Some(P.into()),
        rows: 2,
        cols: 3,
    }
}

#[test]
fn saved_package_redo_and_fork_have_distinct_identities() {
    let mut a = app();
    let dir = tempfile::tempdir().unwrap();
    a.paste("한글");
    a.apply_semantic_edit(table()).unwrap();
    a.save(dir.path().join("a.docx"));
    assert!(!a.dirty());
    ctrl(&mut a, 'z');
    assert!(a.dirty() && a.doc.table(1).is_none());
    assert_eq!(a.doc.para(0).unwrap().text(), "한글");
    ctrl(&mut a, 'z');
    assert_eq!(a.doc.para(0).unwrap().text(), "");
    ctrl(&mut a, 'y');
    ctrl(&mut a, 'y');
    assert!(!a.dirty() && a.doc.table(1).is_some());
    ctrl(&mut a, 'z');
    a.apply_semantic_edit(DocEdit::InsertEquation {
        path: P.into(),
        latex: "x".into(),
        display: false,
    })
    .unwrap();
    assert!(a.dirty());
    key(&mut a, F(6));
    assert!(matches!(
        a.into_exit(),
        docx_cli::canvas::CanvasExit::SwitchToText { dirty: true, .. }
    ));
}

#[test]
fn bookmark_and_find_return_input_to_body() {
    let mut a = app();
    a.paste("one\ntwo");
    a.dispatch_command(Cmd::Bookmarks);
    body(&mut a);
    key(&mut a, Enter);
    assert_eq!(a.doc.blocks.len(), 3);
    a.dispatch_command(Cmd::DrawerClose);
    ctrl(&mut a, 'a');
    ctrl(&mut a, 'c');
    assert!(a
        .ribbon_snapshot()
        .status_notice
        .unwrap()
        .starts_with("Copied"));
    a.chrome();
    assert!(a.chrome_summary().toast.is_some());
    a.chrome();
    assert!(a.chrome_summary().toast.is_none());
    ctrl(&mut a, 'f');
    ctrl(&mut a, 'v');
    assert!(!a.find_bar.as_ref().unwrap().query.is_empty());
    body(&mut a);
    let query = a.find_bar.as_ref().unwrap().query.clone();
    a.paste("body");
    assert_eq!(a.find_bar.as_ref().unwrap().query, query);
    ctrl(&mut a, 'h');
    key(&mut a, Tab);
    a.paste("abc");
    assert_eq!(a.find_bar.as_ref().unwrap().replacement, "abc");
    ctrl(&mut a, 'z');
    assert_eq!(a.doc.blocks.len(), 3);
    key(&mut a, F(9));
    assert!(matches!(a.panel, Some(Panel::Palette(_))));
}

#[test]
fn rectangular_column_delete_and_row_drag_are_single_undo_steps() {
    for reverse in [false, true] {
        let mut a = app();
        a.apply_semantic_edit(table()).unwrap();
        a.dispatch_command(Cmd::ViewContinuous);
        a.active = 1;
        a.paste("alpha\tbeta\tgamma\n1\t2\t3");
        a.paint();
        let grid = a.doc.table(1).unwrap().geometry(1);
        let x = grid.edges[0] + 22;
        let mut at =
            a.vt.doc_to_cell(x, (grid.rows[0].1 + grid.rows[0].2) / 2)
                .unwrap();
        let mut to =
            a.vt.doc_to_cell(x, (grid.rows[1].1 + grid.rows[1].2) / 2)
                .unwrap();
        if reverse {
            std::mem::swap(&mut at, &mut to);
        }
        mouse(&mut a, Press(L), at);
        mouse(&mut a, Drag(L), to);
        mouse(&mut a, Release(L), to);
        assert!(
            a.ribbon_snapshot().has_selection,
            "{:?} {}",
            a.focus(),
            a.status
        );
        a.dispatch_command(Cmd::DeleteColumn);
        let t = a.doc.table(1).unwrap();
        assert_eq!(t.col_ids.len(), 2);
        assert_eq!(t.rows[0].cells[0].paras[0].text(), "beta");
        ctrl(&mut a, 'z');
        assert_eq!(a.doc.table(1).unwrap().col_ids.len(), 3);
        // Zoom so the row border occupies its own terminal row across all OS font metrics.
        a.set_zoom_mode(ZoomMode::Manual(200));
        a.paint();
        let grid = a.doc.table(1).unwrap().geometry(1);
        let at = a.vt.doc_to_cell(x, grid.rows[0].2).unwrap();
        let to = (at.0, at.1 + 2);
        let before = a.docx().to_zip_bytes().unwrap();
        for cancel in [true, false] {
            mouse(&mut a, Press(L), at);
            mouse(&mut a, Drag(L), to);
            assert_eq!(before, a.docx().to_zip_bytes().unwrap());
            if cancel {
                key(&mut a, Esc);
            }
            mouse(&mut a, Release(L), to);
            assert_eq!(
                before == a.docx().to_zip_bytes().unwrap(),
                cancel,
                "{}",
                a.status
            );
        }
        ctrl(&mut a, 'z');
        assert_eq!(before, a.docx().to_zip_bytes().unwrap());
    }
}

#[test]
fn story_commands_require_story_and_restore_active_run() {
    let mut a = app();
    a.paste("body");
    for cmd in [Cmd::PageCount, Cmd::StoryDate] {
        assert!(a.ribbon_snapshot().disabled_reason(cmd).is_some());
        a.dispatch_command(cmd);
        assert!(a.status.contains("header"));
    }
    a.dispatch_command(Cmd::Header);
    a.paste("hello");
    ctrl(&mut a, 'B');
    assert!(a.style.bold);
    ctrl(&mut a, 'Z');
    assert!(!a.style.bold);
    assert!(a.status.contains("hello"));
    ctrl(&mut a, 'A');
    key(&mut a, Delete);
    assert!(a.style.text.is_empty());
    key(&mut a, Down);
    key(&mut a, Enter);
    a.paste("next");
    assert!(a.status.contains("/p[2]"), "{}", a.status);
    key(&mut a, F(6));
    assert!(a.editing_story.is_none());
    assert_eq!(a.doc.para(0).unwrap().text(), "body");
}

#[test]
fn footer_total_displays_live_fields_and_preserves_existing_text() {
    for existing in [false, true] {
        let mut a = app();
        a.paste("one");
        for s in ["two", "three"] {
            key(&mut a, Enter);
            a.dispatch_command(Cmd::PageBreak);
            a.paste(s);
        }
        if existing {
            a.apply_semantic_edit(DocEdit::SetHeaderFooter {
                section_index: None,
                kind: HeaderFooterKind::Footer,
                slot: HeaderFooterSlot::Default,
                action: HeaderFooterAction::Set {
                    text_runs: vec![StyledRunInput {
                        text: "기존".into(),
                        bold: true,
                        ..Default::default()
                    }],
                    align: None,
                    page_numbers: None,
                },
            })
            .unwrap();
        }
        a.dispatch_command(Cmd::PageNumber);
        key(&mut a, Down);
        key(&mut a, Enter);
        let pages = &a.page_view().unwrap().0.pages;
        assert_eq!(pages.len(), 3, "{}", a.status);
        for (i, p) in pages.iter().enumerate() {
            let footer = p.footer.as_ref().unwrap_or_else(|| panic!("{}", a.status));
            let text: String = footer
                .paragraphs()
                .flat_map(|p| p.runs.iter().map(|r| r.text.as_str()))
                .collect();
            assert!(
                text.contains(&format!("Page {} of 3", i + 1)),
                "{text} {}",
                a.status
            );
            assert_eq!(text.contains("기존"), existing);
        }
        ctrl(&mut a, 'z');
        assert!(a.docx().fields().is_empty());
    }
}

#[test]
fn goto_section_and_page_change_edit_target() {
    let mut a = app();
    a.paste("one");
    key(&mut a, Enter);
    a.dispatch_command(Cmd::PageBreak);
    a.paste("two");
    a.dispatch_command(Cmd::PageJump);
    let d = a.form_dialog.as_ref().unwrap();
    assert_eq!(d.fields[d.focus].label, "Number");
    submit_form(&mut a, &[("Number", "1")]);
    assert_eq!((a.active, a.caret()), (0, 0));
    a.dispatch_command(Cmd::GoTo);
    submit_form(&mut a, &[("Number", "2")]);
    assert_eq!((a.active, a.caret()), (1, 0));
    a.dispatch_command(Cmd::GoTo);
    submit_form(&mut a, &[("Kind", "Section"), ("Number", "1")]);
    assert_eq!(a.active, 0);
}

#[test]
fn split_arrows_only_open_menus_and_corner_keeps_one_axis() {
    let mut a = app();
    a.apply_semantic_edit(table()).unwrap();
    a.active = 1;
    a.resize(250, 55);
    for (cmd, tab) in [
        (Cmd::DeleteRow, RibbonTab::TableLayout),
        (Cmd::Accept, RibbonTab::Review),
        (Cmd::Reject, RibbonTab::Review),
    ] {
        a.dispatch_command(Cmd::SelectTab(tab));
        a.chrome();
        {
            let rect = a
                .hits
                .find_rect(|h| *h == Hit::SplitArrow(cmd))
                .unwrap_or_else(|| panic!("Missing arrow {cmd:?}"));
            click(&mut a, (rect.x, rect.y));
            assert!(matches!(
                a.popover.as_ref().unwrap().kind,
                PopoverKind::Menu { .. }
            ));
            key(&mut a, Esc);
        }
        key(&mut a, F(12));
        a.ribbon.keytips.as_mut().unwrap().focused = cmd;
        key(&mut a, Down);
        assert!(matches!(
            a.popover.as_ref().unwrap().kind,
            PopoverKind::Menu { .. }
        ));
        key(&mut a, Esc);
        assert_eq!(a.doc.table(1).unwrap().rows.len(), 2);
    }
    a.resize(100, 35);
    a.set_zoom_mode(ZoomMode::Manual(200));
    a.chrome();
    let p = (a.layout.doc.right() - 1, a.layout.doc.bottom() - 1);
    assert_eq!(a.hits.hit_ref(p.0, p.1), Some(&Hit::ScrollCorner));
    a.set_zoom_mode(ZoomMode::FitWidth);
    a.chrome();
    assert_eq!(a.hits.hit_ref(p.0, p.1), Some(&Hit::VScroll));
}

#[test]
fn object_edit_fields_and_delete_keys_leave_body_intact() {
    let mut a = app();
    a.paste("keep");
    a.apply_semantic_edit(DocEdit::InsertEquation {
        path: P.into(),
        latex: "x".into(),
        display: false,
    })
    .unwrap();
    a.dispatch_command(Cmd::SelectObject);
    a.dispatch_command(Cmd::EditEquation);
    assert_eq!(a.form_dialog.as_ref().unwrap().fields.len(), 1);
    submit_form(&mut a, &[("LaTeX", "y")]);
    a.dispatch_command(Cmd::SelectObject);
    key(&mut a, Backspace);
    assert!(a.form_dialog.is_some());
    key(&mut a, Esc);
    key(&mut a, Delete);
    submit_form(&mut a, &[]);
    assert!(a.docx().equations().is_empty());
    assert_eq!(a.doc.para(0).unwrap().text(), "keep");
    a.dispatch_command(Cmd::InsertTextbox);
    submit_form(&mut a, &[("Text", "test")]);
    a.dispatch_command(Cmd::SelectObject);
    a.dispatch_command(Cmd::EditTextbox);
    assert_eq!(a.form_dialog.as_ref().unwrap().fields.len(), 1);
    submit_form(&mut a, &[("Text", "ok")]);
    assert_eq!(a.docx().textboxes()[0].paragraphs, ["ok"]);
}

#[test]
fn page_start_and_rich_note_submission() {
    let mut a = app();
    a.dispatch_command(Cmd::PageSetup);
    let f = a.form_dialog.as_ref().unwrap().field("Start page");
    assert!(f.value.is_empty());
    submit_form(&mut a, &[("Start page", "1")]);
    assert_eq!(a.docx().page_setup().page_num_start, Some(1));
    a.dispatch_command(Cmd::Footnote);
    submit_form(&mut a, &[("Text", "First"), ("Rich story", "true")]);
    assert!(a.prompt.is_some());
    key(&mut a, Esc);
    assert_eq!(a.docx().notes().len(), 1);
}

#[test]
fn view_preferences_and_ime_follow_focus() {
    let mut a = app();
    let ruler = a.show_ruler;
    a.dispatch_command(Cmd::FocusMode);
    assert!(a.ribbon_snapshot().focus_mode && !a.show_ruler);
    a.dispatch_command(Cmd::FocusMode);
    assert_eq!(a.show_ruler, ruler);
    assert!(a.ribbon_snapshot().show_resolved);
    a.dispatch_command(Cmd::ShowResolved);
    assert!(!a.ribbon_snapshot().show_resolved);
    a.dispatch_command(Cmd::DrawerClose);
    a.dispatch_command(Cmd::Properties);
    key(&mut a, F(2));
    key(&mut a, Esc);
    assert!(a.hangul_mode);
    a.chrome();
    a.dispatch_command(Cmd::FontPicker);
    key(&mut a, F(2));
    key(&mut a, Esc);
    assert!(!a.hangul_mode);
    a.dispatch_command(Cmd::ShowRuler);
    a.set_zoom_mode(ZoomMode::Manual(150));
    a.dispatch_command(Cmd::NewDocument);
    assert_eq!(a.zoom_mode, ZoomMode::Manual(150));
    assert_eq!(a.show_ruler, !ruler);
    assert!(a.ribbon_snapshot().show_resolved);
    for k in [5, 7] {
        key(&mut a, F(k));
        assert!(a.panel.is_some());
        body(&mut a);
        assert!(a.panel.is_none());
    }
}

#[test]
fn field_refresh_is_clean_and_read_mode_blocks_edits() {
    let mut a = app();
    a.dispatch_command(Cmd::RefreshFields);
    assert!(!a.dirty());
    a.dispatch_command(Cmd::ReadMode);
    a.dispatch_command(Cmd::RefreshFields);
    assert!(!a.dirty());
    assert!(a
        .ribbon_snapshot()
        .status_notice
        .unwrap()
        .to_lowercase()
        .contains("read mode"));
}

#[test]
fn browse_reuses_directory_and_copy_reports_the_path() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("middle").join("inner");
    std::fs::create_dir_all(&path).unwrap();
    let mut a = app();
    a.save(path.join("draft.docx"));
    a.dispatch_command(Cmd::CopyPath);
    assert!(a
        .ribbon_snapshot()
        .status_notice
        .unwrap()
        .contains("Copied"));
    a.dispatch_command(Cmd::BrowseFiles);
    a.dispatch_command(Cmd::ParentFolder);
    let parent = a.status_text();
    assert!(parent.ends_with("middle"), "{parent}");
    a.dispatch_command(Cmd::BrowseFiles);
    assert_eq!(parent, a.status_text());
    a.dispatch_command(Cmd::ParentFolder);
    assert_ne!(parent, a.status_text());
    body(&mut a);
    assert!(a.panel.is_none());
}

#[test]
fn rename_style_keeps_run_formatting() {
    let mut a = app();
    a.dispatch_command(Cmd::UpsertStyle);
    submit_form(
        &mut a,
        &[
            ("ID", "Custom"),
            ("Name", "Old"),
            ("Bold", "Yes"),
            ("Color", "123456"),
        ],
    );
    a.dispatch_command(Cmd::UpsertStyle);
    submit_form(&mut a, &[("ID", "Custom"), ("Name", "Renamed")]);
    let style = a.docx().styles().iter().find(|s| s.id == "Custom").unwrap();
    assert!(style.bold);
    assert_eq!(style.name, "Renamed");
    assert_eq!(style.color.as_deref(), Some("123456"));
}

#[test]
fn height_drives_aspect_and_replace_undo_restores_both_size_and_source() {
    let mut a = app();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("first.png");
    let path2 = temp.path().join("second.png");
    for (p, r) in [(&path, 10), (&path2, 90)] {
        image::RgbaImage::from_pixel(8, 4, image::Rgba([r, 1, 2, 255]))
            .save(p)
            .unwrap();
    }
    a.dispatch_command(Cmd::InlineImage);
    submit_form(
        &mut a,
        &[("Path", path.to_str().unwrap()), ("Height", "20")],
    );
    let size = |a: &CanvasApp| {
        let img = &a.doc.para(0).unwrap().images[0];
        (
            img.width_emu,
            img.height_emu,
            img.pixels.as_ref().unwrap().rgba[0],
        )
    };
    assert_eq!(size(&a), (1440000, 720000, 10));
    a.image = Some(0);
    a.dispatch_command(Cmd::ImageSize);
    assert!(!a
        .form_dialog
        .as_ref()
        .unwrap()
        .fields
        .iter()
        .any(|f| f.label == "Alt text"));
    submit_form(&mut a, &[("Height", "10")]);
    assert_eq!(size(&a), (720000, 360000, 10));
    a.dispatch_command(Cmd::ReplaceImage);
    submit_form(
        &mut a,
        &[
            ("Path", path2.to_str().unwrap()),
            ("Alt text", "changed"),
            ("Width", "30"),
        ],
    );
    assert_eq!(a.image, Some(0));
    assert_eq!(size(&a), (1080000, 540000, 90));
    ctrl(&mut a, 'z');
    assert_eq!(size(&a), (720000, 360000, 10));
}

#[test]
fn ribbon_reuses_last_color_and_comment_commands_are_idempotent() {
    let mut a = app();
    a.paste("content");
    a.chrome();
    let button = a
        .hits
        .find_rect(|h| *h == Hit::Button(Cmd::TextColor))
        .unwrap();
    a.dispatch_command(Cmd::TextColor);
    assert!(!a.popover.as_ref().unwrap().anchor.is_empty());
    a.chrome();
    let tile = a.hits.find_rect(|h| *h == Hit::PopoverItem(2)).unwrap();
    click(&mut a, (tile.x, tile.y));
    let color = a.style.color.clone().unwrap();
    a.style.color = None;
    a.chrome();
    click(&mut a, (button.x, button.y));
    assert_eq!(a.style.color, Some(color));
    a.apply_semantic_edit(DocEdit::AddComment {
        start_path: P.into(),
        start_char: Some(0),
        end_path: None,
        end_char: Some(3),
        text: "check".into(),
    })
    .unwrap();
    for cmd in [
        Cmd::ResolveComment,
        Cmd::ResolveComment,
        Cmd::ReopenComment,
        Cmd::ReopenComment,
    ] {
        a.dispatch_command(cmd);
        assert_eq!(a.docx().comments()[0].resolved, cmd == Cmd::ResolveComment);
    }
}

#[test]
fn reviewing_advances_to_the_remaining_revision() {
    for cmd in [Cmd::AcceptNext, Cmd::RejectNext] {
        let mut a = app();
        a.paste("a\nb");
        a.apply_semantic_edit(DocEdit::SetTrackRevisions { enabled: false })
            .unwrap();
        a.dispatch_command(Cmd::TrackChanges);
        a.handle_key(KeyEvent::new(Home, Mods::CONTROL));
        a.paste("first");
        a.handle_key(KeyEvent::new(End, Mods::CONTROL));
        a.paste("last");
        a.apply_semantic_edit(DocEdit::SetTrackRevisions { enabled: false })
            .unwrap();
        assert_eq!(a.docx().revisions().len(), 2);
        a.dispatch_command(Cmd::Revisions);
        a.dispatch_command(cmd);
        assert_eq!(a.docx().revisions().len(), 1, "{}", a.status);
        assert_eq!(a.active, 1);
    }
}

#[test]
fn large_table_and_formatting_protection_are_refused() {
    let mut a = app();
    for spec in ["1x64", "1000x51"] {
        a.handle_key(KeyEvent::new(Char('t'), Mods::ALT));
        a.paste(spec);
        key(&mut a, Enter);
        assert_eq!(a.doc.blocks.len(), 1);
        assert!(!a.dirty());
        assert!(a.status.contains("63"), "{}", a.status);
    }
    a.apply_semantic_edit(DocEdit::SetDocumentProtection {
        protection: Some(bitefoundry_docx::DocumentProtection {
            kind: bitefoundry_docx::ProtectionKind::None,
            formatting: true,
            enforced: true,
        }),
    })
    .unwrap();
    ctrl(&mut a, 'k');
    assert!(a.prompt.is_none());
    assert!(a
        .ribbon_snapshot()
        .status_notice
        .unwrap()
        .contains("formatting"));
}

#[test]
fn long_paragraph_page_jump_starts_at_the_continuation() {
    let mut a = app();
    a.paste(&"한글 word ".repeat(1400));
    a.dispatch_command(Cmd::ViewPaginated);
    a.paint();
    let layout = a.page_view().unwrap().0;
    let docx_cli::canvas::paginate::PageSliceKind::Paragraph {
        block_idx,
        line_start,
        ..
    } = layout.pages[1].slices[0].kind
    else {
        panic!()
    };
    let expected = layout.paras[&block_idx].lines[line_start].byte_start;
    assert!(expected > 0);
    a.dispatch_command(Cmd::PageJump);
    submit_form(&mut a, &[("Number", "2")]);
    assert_eq!((a.active, a.caret()), (0, expected));
}
