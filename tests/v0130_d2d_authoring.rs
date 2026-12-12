//! Drive the authoring commands through the same keyboard and mouse paths as Canvas.
use bitefoundry_docx::{types::*, DocxDocument, OpcConfig};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use crossterm::event::{
    KeyCode::*, KeyEvent, KeyModifiers as Mods, MouseButton, MouseEvent, MouseEventKind,
};
use docx_cli::canvas::{
    layout::{runs_from_paragraph, CanvasBlock},
    CanvasApp, CanvasExit, CanvasLaunch, MarkupView, Panel, Prompt,
};
use std::path::Path;

const P: &str = "/body/p[1]";
const P2: &str = "/body/p[2]";

fn launch(doc: DocxDocument) -> CanvasApp {
    CanvasApp::new(
        doc,
        CanvasLaunch {
            path: None,
            author: "author".into(),
            caps: TerminalGraphicsCaps {
                protocol: TerminalImageProtocol::Sixel,
                cell_px: (10, 20),
                cell_px_exact: true,
            },
            pending_edits: vec![],
            hangul_mode: false,
            dirty: false,
            view_state: None,
        },
        (130, 35),
    )
}

fn run(text: &str) -> StyledRunInput {
    StyledRunInput {
        text: text.into(),
        ..Default::default()
    }
}

fn set(path: &str, runs: Vec<StyledRunInput>) -> DocEdit {
    DocEdit::SetParagraph {
        path: path.into(),
        runs,
        align: None,
        spacing: None,
        indent: None,
        page_break_before: None,
        preserve_base_style: false,
        edit_hyperlinks: true,
    }
}
fn after(path: &str, text: &str) -> DocEdit {
    DocEdit::InsertParagraphAfter {
        after_path: Some(path.into()),
        runs: vec![run(text)],
        heading_level: None,
        align: None,
        style_id: None,
        list: None,
    }
}
fn make(edits: &[DocEdit]) -> CanvasApp {
    let blank = DocxDocument::create_blank().unwrap();
    let (bytes, _) = blank
        .apply_edits_bytes(edits, &EditOptions::default())
        .unwrap();
    launch(DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap())
}
fn app() -> CanvasApp {
    make(&[set(P, vec![run("한😀글abc")])])
}
fn key(a: &mut CanvasApp, k: crossterm::event::KeyCode) {
    a.handle_key(KeyEvent::from(k));
}
fn alt(a: &mut CanvasApp, ch: char) {
    a.handle_key(KeyEvent::new(Char(ch), Mods::ALT))
}
fn ctrl(a: &mut CanvasApp, ch: char) {
    a.handle_key(KeyEvent::new(Char(ch), Mods::CONTROL))
}
fn command(a: &mut CanvasApp, name: &str) {
    a.status.clear();
    key(a, F(9));
    assert!(matches!(a.panel, Some(Panel::Palette(_))));
    a.paste(name);
    a.handle_key(KeyEvent::new(Enter, Mods::SHIFT));
    assert!(a.panel.is_none(), "{name}");
}
fn submit(a: &mut CanvasApp, s: &str) {
    assert!(a.prompt.is_some(), "{}", a.status);
    a.paste(s);
    key(a, Enter);
    assert!(!a.status.contains("failed"), "{s}: {}", a.status);
}
fn edit(a: &mut CanvasApp, name: &str, s: &str) {
    command(a, name);
    submit(a, s);
}
fn click(a: &mut CanvasApp, column: u16, row: u16) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        a.handle_mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: Mods::NONE,
        });
    }
}
fn saved(a: &mut CanvasApp) -> DocxDocument {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("saved.docx");
    a.save(path.clone());
    assert!(!a.dirty(), "{}", a.status);
    DocxDocument::open(path).unwrap()
}
fn pick(a: &mut CanvasApp, name: &str) {
    key(a, F(7));
    a.paste(name);
    key(a, Enter);
}
#[test]
fn styles_apply_at_the_caret_and_over_a_selection_in_one_step() {
    let mut a = make(&[set(
        P,
        vec![
            run("one"),
            StyledRunInput {
                italic: true,
                ..run("two")
            },
        ],
    )]);
    edit(
        &mut a,
        "Upsert Style",
        "Accent; Emphasis; character; bold color=123456",
    );
    key(&mut a, F(7));
    let Some(Panel::Styles(picker)) = &a.panel else {
        panic!()
    };
    assert!(picker.entries.iter().any(|e| e.label().starts_with("[P]")));
    assert!(picker
        .entries
        .iter()
        .any(|e| e.label().starts_with("[C] Emphasis")));
    key(&mut a, Esc);
    key(&mut a, End);
    pick(&mut a, "Accent");
    let runs = &a.doc.para(0).unwrap().runs;
    assert_eq!(runs[0].char_style, None);
    assert_eq!(runs[1].char_style.as_deref(), Some("Accent"));
    ctrl(&mut a, 'z');
    assert!(a
        .doc
        .para(0)
        .unwrap()
        .runs
        .iter()
        .all(|r| r.char_style.is_none()));
    ctrl(&mut a, 'a');
    pick(&mut a, "Emphasis");
    assert!(a
        .doc
        .para(0)
        .unwrap()
        .runs
        .iter()
        .all(|r| r.char_style.as_deref() == Some("Accent")));
    pick(&mut a, "Clear character");
    assert!(a
        .doc
        .para(0)
        .unwrap()
        .runs
        .iter()
        .all(|r| r.char_style.is_none()));
    ctrl(&mut a, 'z');
    pick(&mut a, "Quote");
    let doc = saved(&mut a);
    let BodyBlock::Paragraph(p) = &doc.blocks()[0] else {
        panic!()
    };
    assert_eq!(p.style.as_deref(), Some("Quote"));
    assert!(runs_from_paragraph(p)
        .iter()
        .all(|r| r.char_style.as_deref() == Some("Accent")));
}

#[test]
fn typography_and_document_defaults_keep_explicit_values() {
    let mut a = app();
    ctrl(&mut a, 'a');
    for value in [true, false] {
        command(&mut a, "이중 취소선");
        assert_eq!(a.doc.para(0).unwrap().runs[0].double_strike, Some(value));
    }
    for v in [
        "single", "double", "dotted", "dash", "wave", "thick", "words", "none",
    ] {
        command(&mut a, "Underline Style");
        assert_eq!(
            a.doc.para(0).unwrap().runs[0].underline_style.as_deref(),
            Some(v)
        );
    }
    ctrl(&mut a, 'u');
    assert_eq!(
        a.doc.para(0).unwrap().runs[0].underline_style.as_deref(),
        Some("single")
    );
    ctrl(&mut a, 'u');
    assert_eq!(
        a.doc.para(0).unwrap().runs[0].underline_style.as_deref(),
        Some("none")
    );
    command(&mut a, "Clear Highlight");
    edit(&mut a, "Letter Spacing", "12");
    edit(&mut a, "자간", "clear");
    edit(&mut a, "East Asian Font", "Gulim");
    assert_eq!(
        a.doc.para(0).unwrap().runs[0].east_asia_font.as_deref(),
        Some("Gulim")
    );
    edit(&mut a, "East Asian Font", "clear");
    let r = &a.doc.para(0).unwrap().runs[0];
    assert_eq!(r.east_asia_font, None);
    assert_eq!(r.highlight.as_deref(), Some("none"));
    assert_eq!(r.letter_spacing_twips, Some(0));
    edit(
        &mut a,
        "Set Document Defaults",
        "font=Arial; ea=Malgun Gothic; size=28; line=300",
    );
    let d = a.docx().doc_defaults();
    assert_eq!(d.font.as_deref(), Some("Arial"));
    assert_eq!(d.east_asia_font.as_deref(), Some("Malgun Gothic"));
    assert_eq!(d.font_size_half_pt, Some(28));
    assert_eq!(d.spacing.as_ref().unwrap().line, Some(300));
}

#[test]
fn lists_and_reserved_keys() {
    let mut a = app();
    for kind in [Some(ListKind::Decimal), Some(ListKind::Ganada), None] {
        alt(&mut a, '1');
        assert_eq!(a.doc.para(0).unwrap().list.as_ref().map(|l| l.kind), kind);
    }
    for (i, kind) in [
        ListKind::Bullet,
        ListKind::Decimal,
        ListKind::Ganada,
        ListKind::LowerLetter,
        ListKind::UpperLetter,
        ListKind::LowerRoman,
        ListKind::UpperRoman,
        ListKind::Chosung,
        ListKind::KoreanCounting,
        ListKind::DecimalEnclosedCircle,
    ]
    .into_iter()
    .enumerate()
    {
        command(&mut a, "List Picker");
        for _ in 0..i {
            key(&mut a, Down)
        }
        key(&mut a, Enter);
        assert_eq!(a.doc.para(0).unwrap().list.as_ref().unwrap().kind, kind);
    }
    edit(&mut a, "List Picker", "Decimal");
    edit(&mut a, "Restart List", "0");
    assert_eq!(a.doc.para(0).unwrap().list.as_ref().unwrap().marker, "0.");
    alt(&mut a, 'p');
    assert!(a.doc.para(0).unwrap().page_break_before);
    ctrl(&mut a, 'p');
    assert!(matches!(a.prompt, Some(Prompt::ExportPdf(_))));
    key(&mut a, Esc);
    a.handle_key(KeyEvent::new(Char('P'), Mods::ALT | Mods::SHIFT));
    assert!(a.status.starts_with("Print PDF:"), "{}", a.status);
    assert!(a.doc.para(0).unwrap().page_break_before);
}

#[test]
fn tracked_delete_then_bookmark_uses_physical_paragraph_and_scalar_range() {
    let mut a = make(&[set(P, vec![run("gone")]), after(P, "한😀글abc")]);
    a.track_all_changes = true;
    a.doc.blocks.remove(0);
    a.doc
        .para_mut(0)
        .unwrap()
        .select("한😀".len(), "한😀글".len());
    edit(&mut a, "Add Bookmark", "Here");
    let b = &a.docx().bookmarks()[0];
    assert_eq!(b.start_path.as_deref(), Some(P2));
    assert_eq!(b.text, "글");
    ctrl(&mut a, 'z');
    assert!(a.docx().bookmarks().is_empty());
    assert_eq!(a.doc.blocks.len(), 1);
    ctrl(&mut a, 'y');
    edit(&mut a, "Delete Bookmark", "Here");
    assert!(a.docx().bookmarks().is_empty());
}

#[test]
fn tracked_cell_delete_and_row_delete_preserve_physical_targets() {
    let first = "/body/tbl[1]/tr[2]/tc[1]/p[1]";
    let mut a = make(&[
        DocEdit::InsertTable {
            after_path: Some(P.into()),
            rows: 2,
            cols: 1,
        },
        set(first, vec![run("gone")]),
        after(first, "kept"),
    ]);
    a.track_all_changes = true;
    a.doc.table_delete_row(1, 0);
    let CanvasBlock::Table(table) = &mut a.doc.blocks[1] else {
        panic!()
    };
    let cell = &mut table.rows[0].cells[0];
    cell.paras.remove(0);
    cell.order.pop();
    a.active = 1;
    edit(&mut a, "Add Bookmark", "Cell");
    assert_eq!(
        a.docx().bookmarks()[0].start_path.as_deref(),
        Some("/body/tbl[1]/tr[2]/tc[1]/p[2]")
    );
}

#[test]
fn refresh_uses_unsaved_text_and_roundtrips_undo_redo_f6_save() {
    let mut a = make(&[set(P, vec![run("source")]), after(P, "Ref: ")]);
    a.doc.para_mut(0).unwrap().select(0, 6);
    edit(&mut a, "Add Bookmark", "Source");
    a.active = 1;
    key(&mut a, End);
    edit(&mut a, "Insert Field", "REF Source; stale");
    a.active = 0;
    a.doc.para_mut(0).unwrap().set_caret(3);
    key(&mut a, Char('X'));
    command(&mut a, "Refresh Fields");
    assert_eq!(
        a.docx().fields()[0].cached_result,
        "souXrce",
        "{}",
        a.status
    );
    ctrl(&mut a, 'z');
    assert_eq!(a.docx().fields()[0].cached_result, "stale");
    assert_eq!(a.doc.para(0).unwrap().text(), "souXrce");
    ctrl(&mut a, 'y');
    key(&mut a, F(6));
    let CanvasExit::SwitchToText {
        doc,
        pending_edits,
        dirty,
        view_state,
        ..
    } = a.into_exit()
    else {
        panic!()
    };
    assert!(dirty && pending_edits.is_empty());
    let mut a = CanvasApp::new(
        doc,
        CanvasLaunch {
            path: None,
            author: "test".into(),
            caps: TerminalGraphicsCaps {
                protocol: TerminalImageProtocol::Sixel,
                cell_px: (10, 20),
                cell_px_exact: true,
            },
            pending_edits,
            hangul_mode: false,
            dirty,
            view_state: Some(view_state),
        },
        (130, 35),
    );
    assert_eq!(saved(&mut a).fields()[0].cached_result, "souXrce");
}

#[test]
fn protection_requires_explicit_force_and_failed_refresh_keeps_undo() {
    let mut a = app();
    edit(&mut a, "Protection", "readonly");
    assert_eq!(
        a.docx().protection().unwrap().kind,
        ProtectionKind::ReadOnly
    );
    let bytes = a.docx().source_bytes().to_vec();
    command(&mut a, "Refresh Fields");
    assert!(a.status.to_lowercase().contains("protect"), "{}", a.status);
    assert_eq!(bytes, a.docx().source_bytes());
    command(&mut a, "Protection");
    a.paste("clear");
    key(&mut a, Enter);
    assert!(a.status.contains("force_unprotect"));
    assert_eq!(bytes, a.docx().source_bytes());
    ctrl(&mut a, 'z');
    assert!(!a.dirty());
    ctrl(&mut a, 'y');
    edit(&mut a, "Protection", "clear force_unprotect");
    assert!(a.docx().protection().is_none());
}

#[test]
fn properties_are_partial_and_file_tracking_is_distinct_from_session() {
    let mut a = app();
    edit(
        &mut a,
        "Document Properties",
        "title=Old; author=writer; subject=Sample; created=2024-01-02T00:00:00Z",
    );
    edit(&mut a, "Document Properties", "title=New; clear subject");
    command(&mut a, "File Track");
    assert!(a.docx().track_revisions() && !a.track_all_changes);
    let props = saved(&mut a).core_properties();
    assert_eq!(props.title.as_deref(), Some("New"));
    assert_eq!(props.creator.as_deref(), Some("writer"));
    assert_eq!(props.created.as_deref(), Some("2024-01-02T00:00:00Z"));
    assert_eq!(props.subject, None);
}

#[test]
fn table_row_and_cell_properties_survive_reopen() {
    let mut a = app();
    alt(&mut a, 't');
    submit(&mut a, "2x2");
    edit(
        &mut a,
        "Table Properties",
        "align=center; indent=120; look=first_row,last_column; margins=80; shading=ABCDEF",
    );
    for (v, rule) in [
        ("auto", RowHeightRule::Auto),
        ("at_least 280", RowHeightRule::AtLeast),
        ("exact 360", RowHeightRule::Exact),
    ] {
        edit(&mut a, "Row Height", v);
        assert_eq!(
            a.docx().table_format("/body/tbl[1]").unwrap().rows[0]
                .height
                .unwrap()
                .rule,
            rule
        );
    }
    edit(&mut a, "Cell Margins", "margins=0,20,30,40; nowrap=true");
    let f = saved(&mut a).table_format("/body/tbl[1]").unwrap();
    assert_eq!(f.align, Some(ParagraphAlign::Center));
    assert_eq!(f.indent_dxa, Some(120));
    assert_eq!(f.shading.as_deref(), Some("ABCDEF"));
    assert!(f.look.unwrap().last_column);
    assert_eq!(f.cell_margins.unwrap().top, Some(80));
    assert_eq!(f.rows[0].height.unwrap().val_twips, 360);
    let cell = &f.rows[0].cells[0];
    assert!(cell.no_wrap);
    assert_eq!(cell.margins.unwrap().top, Some(0));
    assert_eq!(cell.margins.unwrap().left, Some(40));
}

fn picture(path: &Path, r: u8) {
    image::RgbaImage::from_pixel(6, 4, image::Rgba([r, 30, 20, 255]))
        .save(path)
        .unwrap();
}

#[test]
fn deleting_the_first_picture_then_replacing_the_second_uses_surviving_drawing() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = app();
    for (i, file) in ["first.gif", "second.png", "third.bmp"].iter().enumerate() {
        let path = dir.path().join(file);
        picture(&path, 10 + i as u8 * 60);
        a.doc
            .para_mut(0)
            .unwrap()
            .set_caret(["한", "한😀", "한😀글"][i].len());
        edit(&mut a, "Insert Inline Image", path.to_str().unwrap());
    }
    let p = a.doc.para(0).unwrap();
    assert_eq!(p.images.len(), 3);
    assert_eq!(p.images[0].source.as_ref().unwrap().1, "gif");
    let third = p.images[2].source.clone();
    a.image = Some(0);
    key(&mut a, Delete);
    assert_eq!(a.doc.para(0).unwrap().images[0].drawing_index, 1);
    a.image = Some(0);
    let new = dir.path().join("replacement.webp");
    picture(&new, 255);
    edit(&mut a, "Replace Selected Image", new.to_str().unwrap());
    let p = a.doc.para(0).unwrap();
    assert_eq!(p.images.len(), 2);
    assert_eq!(p.images[0].pixels.as_ref().unwrap().rgba[0], 255);
    assert_eq!(p.images[1].source, third);
    ctrl(&mut a, 'z');
    assert_eq!(
        a.doc.para(0).unwrap().images[0]
            .pixels
            .as_ref()
            .unwrap()
            .rgba[0],
        70
    );
    ctrl(&mut a, 'y');
    let doc = saved(&mut a);
    let BodyBlock::Paragraph(p) = &doc.blocks()[0] else {
        panic!()
    };
    let mut before = String::new();
    for s in &p.segments {
        match s {
            InlineSegment::Text { text, .. } => before.push_str(text),
            InlineSegment::Image { .. } => break,
            _ => {}
        }
    }
    assert_eq!(before, "한😀");
}

#[test]
fn sections_decorations_and_original_edit_notice() {
    let mut a = make(&[set(P, vec![run("head")]), after(P, "next")]);
    a.doc.set_markup(MarkupView::Original);
    key(&mut a, Char('x'));
    assert_eq!(a.doc.markup, MarkupView::Simple);
    assert!(a.status.contains("Simple"));
    edit(&mut a, "Insert Section Break", "continuous");
    assert_eq!(a.docx().sections().len(), 2);
    edit(
        &mut a,
        "Page Decorations",
        "background=#ABCDEF; border=112233; align=bottom; lines=2; section=1",
    );
    assert_eq!(a.docx().page_background(), Some("ABCDEF"));
    let s = &a.docx().sections()[0];
    assert_eq!(s.vertical_align, Some(PageVerticalAlign::Bottom));
    assert_eq!(s.line_numbering.as_ref().unwrap().count_by, Some(2));
    assert_eq!(
        s.page_borders
            .as_ref()
            .unwrap()
            .top
            .as_ref()
            .unwrap()
            .color
            .as_deref(),
        Some("112233")
    );
    edit(&mut a, "Page Decorations", "background=clear");
    assert_eq!(a.docx().page_background(), None);
    edit(&mut a, "Delete Section Break", "");
    assert_eq!(saved(&mut a).sections().len(), 1);
}

#[test]
fn textbox_and_equation_pickers_use_live_targets() {
    let mut a = make(&[set(P, vec![run("remove")]), after(P, "body")]);
    a.active = 1;
    edit(&mut a, "Insert Textbox", "one");
    edit(&mut a, "Insert Textbox", "two");
    assert_eq!(a.docx().textboxes()[1].anchor_path, P2);
    a.doc.blocks.remove(0);
    a.active = 0;
    command(&mut a, "Edit Textbox");
    key(&mut a, Down);
    assert!(a.status_text().contains(P), "{}", a.status_text());
    submit(&mut a, "new|text");
    assert_eq!(a.docx().textboxes()[1].paragraphs, ["new", "text"]);
    edit(&mut a, "Delete Textbox", "");
    assert_eq!(a.docx().textboxes().len(), 1);
    assert_eq!(a.docx().textboxes()[0].paragraphs, ["new", "text"]);
    alt(&mut a, 'q');
    submit(&mut a, "x");
    alt(&mut a, 'q');
    submit(&mut a, "y");
    command(&mut a, "Delete Equation");
    key(&mut a, Down);
    submit(&mut a, "");
    assert_eq!(a.docx().equations().len(), 1);
    assert_eq!(a.docx().equations()[0].latex, "x");
}

#[test]
fn rich_header_edits_keep_logo_watermark_fields_and_sibling_runs() {
    let temp = tempfile::tempdir().unwrap();
    let logo = temp.path().join("logo.png");
    picture(&logo, 80);
    let mut a = make(&[
        DocEdit::SetHeaderFooter {
            section_index: None,
            kind: HeaderFooterKind::Header,
            slot: HeaderFooterSlot::Default,
            action: HeaderFooterAction::Set {
                text_runs: vec![
                    StyledRunInput {
                        bold: true,
                        ..run("old")
                    },
                    run(" kept"),
                ],
                align: None,
                page_numbers: None,
            },
        },
        DocEdit::EditHeaderFooter {
            section_index: None,
            kind: HeaderFooterKind::Header,
            slot: HeaderFooterSlot::Default,
            edits: vec![
                DocEdit::InsertInlineImage {
                    path: "/hdr/p[1]".into(),
                    at_char: None,
                    image_bytes: std::fs::read(logo).unwrap(),
                    extension: "png".into(),
                    width_emu: None,
                    height_emu: None,
                    alt_name: Some("logo".into()),
                },
                after("/hdr/p[1]", "Extra"),
                DocEdit::InsertField {
                    path: "/hdr/p[1]".into(),
                    at_char: None,
                    instruction: "PAGE".into(),
                    cached_result: Some("1".into()),
                },
            ],
        },
        DocEdit::SetWatermark {
            section_index: None,
            action: WatermarkAction::Set(WatermarkSpec {
                text: "Private".into(),
                ..Default::default()
            }),
        },
    ]);
    alt(&mut a, 'e');
    submit(&mut a, "header rich");
    assert!(a.status_text().contains("old"), "{}", a.status_text());
    key(&mut a, Down);
    key(&mut a, Down);
    assert!(a.status_text().contains("Extra"), "{}", a.status_text());
    key(&mut a, Esc);
    assert!(!a.dirty());
    alt(&mut a, 'e');
    submit(&mut a, "header rich");
    submit(&mut a, "new");
    let doc = saved(&mut a);
    let story = &doc.sections()[0].header_refs[0];
    let BodyBlock::Paragraph(p) = &story.blocks[0] else {
        panic!()
    };
    let runs = runs_from_paragraph(p);
    assert_eq!(runs[0].text, "new");
    assert!(runs[0].bold);
    assert_eq!(runs[1].text, " kept");
    assert!(p
        .segments
        .iter()
        .any(|s| matches!(s,InlineSegment::Image{name:Some(n),..} if n=="logo")));
    assert_eq!(doc.watermark().unwrap().text, "Private");
    assert!(doc.fields().iter().any(|f| f.raw_instr.trim() == "PAGE"));
}

#[test]
fn notes_panel_rich_edit_preserves_runs_and_siblings() {
    let note = |at, text: &str| DocEdit::AddNote {
        kind: NoteKind::Footnote,
        path: P.into(),
        at_char: Some(at),
        text: text.into(),
    };
    let mut a = make(&[set(P, vec![run("abc")]), note(1, "old"), note(2, "sibling")]);
    let id = a.docx().notes()[0].id;
    a.apply_semantic_edit(DocEdit::EditNoteStory {
        kind: NoteKind::Footnote,
        id,
        edits: vec![set(
            "/footnote/p[1]",
            vec![
                StyledRunInput {
                    italic: true,
                    ..run("old")
                },
                run(" rest"),
            ],
        )],
    })
    .unwrap();
    a.handle_key(KeyEvent::new(Char('n'), Mods::ALT | Mods::SHIFT));
    a.chrome();
    let r = a
        .hits
        .find_rect(|h| {
            *h == docx_cli::canvas::chrome_contract::ChromeHit::DrawerAction("Rich".into())
        })
        .unwrap();
    click(&mut a, r.x, r.y);
    assert!(a.status_text().contains("old"), "{}", a.status_text());
    submit(&mut a, "new");
    let doc = saved(&mut a);
    let notes = doc.notes();
    assert_eq!(notes[0].text.trim(), "new rest");
    assert_eq!(notes[1].text.trim(), "sibling");
    let BodyBlock::Paragraph(p) = &notes[0].blocks[0] else {
        panic!()
    };
    assert!(runs_from_paragraph(p)[0].italic);
    assert_eq!(notes[0].anchor_path.as_deref(), Some(P));
    a.chrome();
    let r = a
        .hits
        .find_rect(|h| {
            *h == docx_cli::canvas::chrome_contract::ChromeHit::DrawerAction("Edit".into())
        })
        .unwrap();
    click(&mut a, r.x, r.y);
    assert!(matches!(a.prompt, Some(Prompt::EditNote { .. })));
    submit(&mut a, " plain");
    assert!(a.docx().notes()[0].text.ends_with(" plain"));
}

#[test]
fn escape_from_authoring_prompts_preserves_draft_and_undo() {
    let mut a = app();
    let bytes = a.docx().source_bytes().to_vec();
    for name in [
        "Letter Spacing",
        "East Asian Font",
        "Upsert Style",
        "Set Document Defaults",
        "List Picker",
        "Restart List",
        "Document Properties",
        "Protection",
        "Insert Section Break",
        "Page Decorations",
        "Add Bookmark",
        "Delete Bookmark",
        "Insert Field",
        "Insert Inline Image",
        "Insert Textbox",
    ] {
        command(&mut a, name);
        assert!(a.prompt.is_some(), "{name}: {}", a.status);
        a.paste("ignore");
        key(&mut a, Esc);
        assert!(!a.dirty());
        assert_eq!(a.docx().source_bytes(), bytes);
    }
    key(&mut a, Char('x'));
    command(&mut a, "Document Properties");
    a.paste("title=discard");
    key(&mut a, Esc);
    ctrl(&mut a, 'z');
    assert!(!a.dirty());
    assert_eq!(a.doc.para(0).unwrap().text(), "한😀글abc");
}

#[test]
fn refresh_retains_a_scalar_caret_when_a_cache_changes_to_korean() {
    let mut a = make(&[
        set(P, vec![run("한😀글")]),
        after(P, ""),
        DocEdit::AddBookmark {
            name: "Source".into(),
            start_path: P.into(),
            start_char: Some(0),
            end_path: None,
            end_char: Some(3),
        },
        DocEdit::InsertField {
            path: P2.into(),
            at_char: Some(0),
            instruction: "REF Source".into(),
            cached_result: Some("old".into()),
        },
    ]);
    a.active = 1;
    a.doc.para_mut(1).unwrap().set_caret(1);
    command(&mut a, "Refresh Fields");
    assert_eq!(a.docx().fields()[0].cached_result, "한😀글");
    assert_eq!(a.caret(), "한".len());
}

#[test]
fn clear_after_reopen_resets_inherited_character_formatting() {
    let mut a = app();
    edit(&mut a, "Upsert Style", "Accent; Accent; character; bold");
    ctrl(&mut a, 'a');
    pick(&mut a, "Accent");
    edit(&mut a, "East Asian Font", "Gulim");
    let mut a = launch(saved(&mut a));
    assert_eq!(
        a.doc.para(0).unwrap().runs[0].char_style.as_deref(),
        Some("Accent")
    );
    ctrl(&mut a, 'a');
    pick(&mut a, "Clear character");
    ctrl(&mut a, 'z');
    assert_eq!(
        a.doc.para(0).unwrap().runs[0].char_style.as_deref(),
        Some("Accent")
    );
    ctrl(&mut a, 'y');
    ctrl(&mut a, 'a');
    edit(&mut a, "East Asian Font", "clear");
    let doc = saved(&mut a);
    let BodyBlock::Paragraph(p) = &doc.blocks()[0] else {
        panic!()
    };
    let runs = runs_from_paragraph(p);
    assert_eq!(runs[0].char_style.as_deref(), Some("DefaultParagraphFont"));
    assert_eq!(runs[0].font, doc.doc_defaults().east_asia_font);
}

#[test]
fn field_insertion_and_failed_refresh_keep_unicode_draft_and_history() {
    let mut a = app();
    a.doc.para_mut(0).unwrap().set_caret("한😀".len());
    edit(&mut a, "Insert Field", "DATE; date");
    assert_eq!(a.doc.para(0).unwrap().text(), "한😀date글abc");
    // An invalid XML character cannot be serialized by the engine.
    a.paste("\u{1}");
    let before = a.doc.para(0).unwrap().text();
    let bytes = a.docx().source_bytes().to_vec();
    command(&mut a, "Refresh Fields");
    assert!(a.status.contains("U+0001"), "{}", a.status);
    assert_eq!(a.doc.para(0).unwrap().text(), before);
    assert_eq!(a.docx().source_bytes(), bytes);
    ctrl(&mut a, 'z');
    assert_eq!(a.doc.para(0).unwrap().text(), "한😀date글abc");
    ctrl(&mut a, 'z');
    assert!(!a.dirty());
}

#[test]
fn footer_picker_edits_the_selected_paragraph_only() {
    let mut a = app();
    alt(&mut a, 'e');
    submit(&mut a, "footer first line");
    a.apply_semantic_edit(DocEdit::EditHeaderFooter {
        section_index: None,
        kind: HeaderFooterKind::Footer,
        slot: HeaderFooterSlot::First,
        edits: vec![after("/ftr/p[1]", "old second")],
    })
    .unwrap();
    alt(&mut a, 'e');
    submit(&mut a, "footer first rich");
    key(&mut a, Down);
    assert!(
        a.status_text().contains("old second"),
        "{}",
        a.status_text()
    );
    submit(&mut a, "new second");
    let doc = saved(&mut a);
    let story = doc.sections()[0]
        .footer_refs
        .iter()
        .find(|r| r.slot == HeaderFooterSlot::First)
        .unwrap();
    let paragraphs: Vec<_> = story
        .blocks
        .iter()
        .filter_map(|block| match block {
            BodyBlock::Paragraph(p) => Some(p.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(paragraphs, ["line", "new second"]);
}
