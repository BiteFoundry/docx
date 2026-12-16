//! Wave 4 (N4) release QA: responsive viewport matrix, unified zoom, 3-protocol hover/typing/overlay
//! stress, and end-to-end first-run + signed-original preservation journey.
use std::fs;
use std::path::PathBuf;

use bitefoundry_docx::{DocEdit, DocxDocument, SectionBreakType, SectionColumns, StyledRunInput};
use bitefoundry_media::{
    TerminalGraphicsCaps,
    TerminalImageProtocol::{self, ITerm2, Kitty, Sixel},
};
use crossterm::event::{
    KeyCode::{self, *},
    KeyEvent, KeyModifiers as Mods,
    MouseButton::Left as L,
    MouseEvent,
    MouseEventKind::{self, Down as Press, Drag, Moved, ScrollDown, ScrollUp, Up as Release},
};
use docx_cli::{
    canvas::{
        chrome_contract::{
            ChromeHit as Hit, RailItem, RibbonCommand as Cmd, RibbonTab as Tab, ZoomMode,
        },
        dialog::DialogKind,
        popover::PopoverKind,
        ruler::RulerMarker,
        CanvasApp, CanvasLaunch, MarkupView, ViewMode,
    },
    ops,
};
use ratatui::layout::Rect;

const PROTOCOLS: [(TerminalImageProtocol, &str); 3] = [
    (Kitty, "\x1b_Gf=100"),
    (Sixel, "\x1bP"),
    (ITerm2, "\x1b]1337;File="),
];

fn make_app(
    doc: DocxDocument,
    path: Option<PathBuf>,
    protocol: TerminalImageProtocol,
    cell_px: (u16, u16),
    size: (u16, u16),
) -> CanvasApp {
    CanvasApp::new(
        doc,
        CanvasLaunch {
            path,
            author: "release-qa".into(),
            caps: TerminalGraphicsCaps {
                protocol,
                cell_px,
                cell_px_exact: true,
            },
            pending_edits: vec![],
            hangul_mode: false,
            dirty: false,
            view_state: None,
        },
        size,
    )
}

fn frame(a: &mut CanvasApp) -> String {
    let mut out = Vec::new();
    a.emit_frame(&mut out).unwrap();
    String::from_utf8(out).unwrap()
}

fn key(a: &mut CanvasApp, code: KeyCode) {
    a.handle_key(KeyEvent::from(code));
}

fn ctrl(a: &mut CanvasApp, ch: char) {
    a.handle_key(KeyEvent::new(Char(ch), Mods::CONTROL));
}

fn mouse(a: &mut CanvasApp, kind: MouseEventKind, col: u16, row: u16, modifiers: Mods) {
    a.handle_mouse(MouseEvent {
        kind,
        column: col,
        row,
        modifiers,
    });
}

fn hit_rect(a: &mut CanvasApp, hit: Hit) -> Rect {
    a.chrome();
    a.hits
        .find_rect(|h| *h == hit)
        .unwrap_or_else(|| panic!("missing {hit:?} at {:?} ({})", a.layout, a.status))
}

fn click_hit(a: &mut CanvasApp, hit: Hit) {
    let r = hit_rect(a, hit);
    mouse(a, Press(L), r.x, r.y, Mods::NONE);
    mouse(a, Release(L), r.x, r.y, Mods::NONE);
}

#[test]
fn responsive_matrix_all_sizes_views_drawers_ribbons_korean_titles_and_hit_edges() {
    let long_title =
        PathBuf::from("2026년_하반기_전사_문서편집기_네이티브UX_완성검증보고서_최종본_v2.docx");
    let sizes = [(160, 45), (120, 36), (80, 24), (70, 20), (120, 12)];

    for size in sizes {
        let mut a = make_app(
            DocxDocument::create_blank().unwrap(),
            Some(long_title.clone()),
            Kitty,
            (8, 16),
            size,
        );
        a.paste("반응형 레이아웃 검증 문단입니다.");

        for view_cmd in [Cmd::ViewPaginated, Cmd::ViewContinuous] {
            a.dispatch_command(view_cmd);
            let expected_view = if view_cmd == Cmd::ViewPaginated {
                ViewMode::Paginated
            } else {
                ViewMode::Continuous
            };
            assert_eq!(a.view_mode, expected_view);

            for drawer_open in [false, true] {
                if drawer_open {
                    click_hit(&mut a, Hit::Rail(RailItem::Outline));
                    assert!(a.panel.is_some());
                    assert_eq!(a.layout.drawer_overlay, size.0 < 100 || size.1 < 18);
                } else if a.panel.is_some() {
                    click_hit(&mut a, Hit::DrawerClose);
                    assert!(a.panel.is_none());
                }

                for ribbon_expanded in [true, false] {
                    if ribbon_expanded && !a.ribbon.expanded {
                        click_hit(&mut a, Hit::Tab(Tab::Home));
                        click_hit(&mut a, Hit::PinToggle);
                    } else if !ribbon_expanded && a.ribbon.expanded {
                        click_hit(&mut a, Hit::CollapseToggle);
                    }
                    assert_eq!(a.ribbon.expanded, ribbon_expanded);

                    let buf = a.chrome();
                    assert_eq!(buf.area, Rect::new(0, 0, size.0, size.1));
                    assert_eq!(a.layout.ruler.is_empty(), size.1 < 18);
                    if size == (120, 12) && ribbon_expanded {
                        assert_eq!(a.layout.doc.height, 9);
                    }

                    // Every hit target stays inside the terminal bounds.
                    for (r, _) in a.hits.entries() {
                        assert_eq!(*r, r.intersection(buf.area), "out-of-bounds hit {r:?}");
                    }
                    // No two hit targets overlap inside the top bars or status bar.
                    for bar in [a.layout.tab_bar, a.layout.ribbon, a.layout.status] {
                        let row_hits: Vec<Rect> = a
                            .hits
                            .entries()
                            .iter()
                            .filter(|(r, _)| !r.is_empty() && r.intersects(bar))
                            .map(|(r, _)| *r)
                            .collect();
                        for (i, r1) in row_hits.iter().enumerate() {
                            for r2 in &row_hits[i + 1..] {
                                assert!(
                                    r1.intersection(*r2).is_empty(),
                                    "overlap {r1:?} vs {r2:?} in {bar:?} at {size:?}"
                                );
                            }
                        }
                    }

                    // Button edge hits (leftmost and rightmost cell) trigger reliably.
                    if ribbon_expanded {
                        let bold_r = hit_rect(&mut a, Hit::Button(Cmd::Bold));
                        let was_bold = a.style.bold;
                        mouse(&mut a, Press(L), bold_r.x, bold_r.y, Mods::NONE);
                        mouse(&mut a, Release(L), bold_r.x, bold_r.y, Mods::NONE);
                        assert_ne!(a.style.bold, was_bold);
                        mouse(&mut a, Press(L), bold_r.right() - 1, bold_r.y, Mods::NONE);
                        mouse(&mut a, Release(L), bold_r.right() - 1, bold_r.y, Mods::NONE);
                        assert_eq!(a.style.bold, was_bold);

                        // Clicking a group separator gap does not mutate formatting.
                        let ribbon_y = a.layout.ribbon.y;
                        let gap_x = (0..size.0)
                            .find(|&x| a.hits.hit_ref(x, ribbon_y).is_none())
                            .expect("ribbon gap");
                        {
                            let before_bold = a.style.bold;
                            mouse(&mut a, Press(L), gap_x, ribbon_y, Mods::NONE);
                            mouse(&mut a, Release(L), gap_x, ribbon_y, Mods::NONE);
                            assert_eq!(a.style.bold, before_bold);
                        }
                    }

                    // Emitting a full frame succeeds cleanly for every state in the matrix.
                    let out = frame(&mut a);
                    assert!(!out.is_empty());
                }
            }
        }
    }
}

#[test]
fn zoom_matrix_manual_fit_cells_mixed_paper_and_ctrl_wheel_journey() {
    // Mixed paper & columns: Section 1 A4 Portrait 1-col, Section 2 A4 Landscape 2-col.
    let (bytes, _) = DocxDocument::create_blank()
        .unwrap()
        .apply_edits_bytes(
            &[
                DocEdit::SetParagraph {
                    path: "/body/p[1]".into(),
                    runs: vec![StyledRunInput {
                        text: "Section one portrait text".into(),
                        ..Default::default()
                    }],
                    align: None,
                    spacing: None,
                    indent: None,
                    page_break_before: None,
                    preserve_base_style: false,
                    edit_hyperlinks: false,
                },
                DocEdit::InsertSectionBreak {
                    after_path: "/body/p[1]".into(),
                    break_type: SectionBreakType::NextPage,
                },
                DocEdit::SetPageSetup {
                    section_index: Some(1),
                    width_twips: Some(16_838),
                    height_twips: Some(11_906),
                    landscape: Some(true),
                    margin_top_twips: None,
                    margin_right_twips: None,
                    margin_bottom_twips: None,
                    margin_left_twips: None,
                    margin_header_twips: None,
                    margin_footer_twips: None,
                    margin_gutter_twips: None,
                    different_first_page: None,
                    page_num_start: bitefoundry_docx::PropChange::Keep,
                    page_num_fmt: bitefoundry_docx::PropChange::Keep,
                },
                DocEdit::SetSectionColumns {
                    section_index: Some(1),
                    columns: SectionColumns {
                        num: 2,
                        equal_width: true,
                        space_twips: 720,
                        sep: true,
                        cols: vec![],
                    },
                },
            ],
            &Default::default(),
        )
        .unwrap();

    for cell_px in [(8, 16), (9, 19)] {
        for view_cmd in [Cmd::ViewPaginated, Cmd::ViewContinuous] {
            let doc = DocxDocument::from_bytes(bytes.clone(), Default::default()).unwrap();
            let mut a = make_app(doc, None, Kitty, cell_px, (120, 36));
            a.dispatch_command(view_cmd);

            for pct in [50, 75, 100, 125, 200] {
                a.set_zoom_mode(ZoomMode::Manual(pct));
                assert_eq!(a.zoom_pct(), pct);
                let proj = a.projection();
                assert!((proj.scale - f64::from(pct) / 100.0).abs() < 1e-6);
                let _ = frame(&mut a);
            }

            a.set_zoom_mode(ZoomMode::FitWidth);
            assert!(a.zoom_pct() >= 10);
            let fit_w_scale = a.projection().scale;
            assert!(fit_w_scale > 0.0);

            a.set_zoom_mode(ZoomMode::FitPage);
            assert!(a.zoom_pct() >= 10);
            let fit_p_scale = a.projection().scale;
            assert!(fit_p_scale > 0.0);

            // Explicit 100% -> 110% -> 125% Ctrl+Wheel journey inside doc viewport.
            a.set_zoom_mode(ZoomMode::Manual(100));
            assert_eq!(a.zoom_pct(), 100);
            let cx = a.layout.doc.x + a.layout.doc.width / 2;
            let cy = a.layout.doc.y + a.layout.doc.height / 2;
            mouse(&mut a, ScrollUp, cx, cy, Mods::CONTROL);
            assert_eq!(a.zoom_pct(), 110, "{cell_px:?} {view_cmd:?}");
            mouse(&mut a, ScrollUp, cx, cy, Mods::CONTROL);
            assert_eq!(a.zoom_pct(), 125, "{cell_px:?} {view_cmd:?}");
            mouse(&mut a, ScrollDown, cx, cy, Mods::CONTROL);
            assert_eq!(a.zoom_pct(), 110);
            ctrl(&mut a, '0');
            assert_eq!(a.zoom_pct(), 100);
        }
    }
}

#[test]
fn three_protocol_1000_hovers_200_keystrokes_and_overlay_zero_ghost() {
    for (protocol, sig) in PROTOCOLS {
        let mut a = make_app(
            DocxDocument::create_blank().unwrap(),
            None,
            protocol,
            (8, 16),
            (120, 36),
        );
        let first = frame(&mut a);
        assert!(first.contains(sig), "{protocol:?} initial emit");

        // 1,000 hover moves across chrome buttons: 0 bytes on same target, 0 document bytes & 0 paint() across buttons.
        let targets = [
            hit_rect(&mut a, Hit::Button(Cmd::Bold)),
            hit_rect(&mut a, Hit::Button(Cmd::Italic)),
            hit_rect(&mut a, Hit::Button(Cmd::Underline)),
            hit_rect(&mut a, Hit::Qat(Cmd::Save)),
            hit_rect(&mut a, Hit::Tab(Tab::Insert)),
        ];
        let baseline_paints = a.paint_count();
        let mut last_idx = usize::MAX;
        for step in 0..1_000usize {
            let idx = (step / 2) % targets.len();
            let r = targets[idx];
            let col = if step % 2 == 0 {
                r.x
            } else {
                r.right().saturating_sub(1)
            };
            mouse(&mut a, Moved, col, r.y, Mods::NONE);
            let out = frame(&mut a);
            assert_eq!(
                a.paint_count(),
                baseline_paints,
                "{protocol:?} hover triggered paint at step {step}"
            );
            assert!(!out.contains(&format!("\x1b[7;6H{sig}")));
            assert_eq!(out.contains(sig), idx != last_idx);
            if idx == last_idx {
                assert!(
                    out.is_empty(),
                    "{protocol:?} identical-target hover was not 0 bytes at step {step}"
                );
            }
            last_idx = idx;
        }

        // 200-keystroke typing stress test.
        for i in 0..200u32 {
            let ch = char::from(b'a' + (i % 26) as u8);
            key(&mut a, Char(ch));
            if i % 20 == 19 {
                let out = frame(&mut a);
                assert!(!out.is_empty());
            }
        }
        let _ = frame(&mut a);
        assert_eq!(a.doc.para(0).unwrap().text().chars().count(), 200);

        // Overlay open / move / resize / close zero-ghost verification.
        let before_pos = (a.focus(), a.caret());
        for cmd in [Cmd::InsertTable, Cmd::PageSetup, Cmd::Find] {
            a.dispatch_command(cmd);
            let open = frame(&mut a);
            assert!(open.contains(sig), "{protocol:?} open {cmd:?}");
            if protocol == Kitty {
                assert_eq!(open.contains("i=14300,"), cmd == Cmd::PageSetup);
            }
            mouse(&mut a, Moved, 40, 10, Mods::NONE);
            let _ = frame(&mut a);
            a.resize(80, 24);
            let resized = frame(&mut a);
            assert!(resized.contains(sig), "{protocol:?} resize {cmd:?}");
            a.resize(120, 36);
            let _ = frame(&mut a);
            key(&mut a, Esc);
            let closed = frame(&mut a);
            assert!(closed.contains(sig), "{protocol:?} close {cmd:?}");
            if protocol == Kitty {
                assert_eq!(closed.contains("d=I,i=14300,q=2"), cmd == Cmd::PageSetup);
                assert!(closed.contains("i=4300,"));
            }
            if protocol == ITerm2 {
                // kit v0.15.0 restores the damaged area as 4-row bands, each at most once.
                let cups: Vec<_> = closed.split("\x1b[").filter(|p| p.contains(sig)).collect();
                let unique: std::collections::HashSet<_> =
                    cups.iter().map(|p| p.split_once('H').unwrap().0).collect();
                assert!(!cups.is_empty() && unique.len() == cups.len());
                let height = |p: &str| -> u16 {
                    let rest = p.split_once(";height=").unwrap().1;
                    rest.split_once(';').unwrap().0.parse().unwrap()
                };
                assert!(cups.iter().all(|p| (1..=4).contains(&height(p))));
            }
            assert!(a.popover.is_none() && a.form_dialog.is_none() && a.find_bar.is_none());
            assert_eq!((a.focus(), a.caret()), before_pos);
        }
    }
}

#[test]
fn first_run_30s_journey_and_signed_original_preservation() {
    let dir = tempfile::tempdir().unwrap();
    let saved_path = dir.path().join("plan.docx");

    // 1. Blank A4 starts in Paginated mode with immediate valid caret_cell().
    let mut a = make_app(
        DocxDocument::create_blank().unwrap(),
        None,
        Kitty,
        (8, 16),
        (120, 36),
    );
    assert_eq!(a.view_mode, ViewMode::Paginated);
    assert!(a.caret_cell().is_some());
    let _ = frame(&mut a);

    // 2. Apply Heading 1 via visual Style Gallery popover and enter Korean title.
    a.dispatch_command(Cmd::StylePicker);
    a.paste("Heading1");
    key(&mut a, Enter);
    a.paste("분기 제품 기획서");
    assert_eq!(a.doc.para(0).unwrap().heading_level, Some(1));
    assert_eq!(a.doc.para(0).unwrap().text(), "분기 제품 기획서");

    // 3. Insert -> Table -> 4x3 visual hover grid (4 rows x 3 cols -> index 3*10 + 2 = 32).
    key(&mut a, Enter);
    click_hit(&mut a, Hit::Tab(Tab::Insert));
    click_hit(&mut a, Hit::Button(Cmd::InsertTable));
    let cell_4x3 = hit_rect(&mut a, Hit::PopoverItem(32));
    mouse(&mut a, Moved, cell_4x3.x, cell_4x3.y, Mods::NONE);
    assert!(matches!(
        a.popover.as_ref().unwrap().kind,
        PopoverKind::TableGrid {
            hover_rows: 4,
            hover_cols: 3,
            ..
        }
    ));
    click_hit(&mut a, Hit::PopoverItem(32));
    let tbl_idx = a.active;
    let tbl = a.doc.table(tbl_idx).unwrap();
    assert_eq!((tbl.rows.len(), tbl.col_ids.len()), (4, 3));

    // 4. Edit table cells.
    a.paste("항목");
    key(&mut a, Tab);
    a.paste("담당");
    key(&mut a, Tab);
    a.paste("완료");

    // 5. Ctrl+Wheel zoom journey (100% -> 110% -> 125%) and back to 100%.
    a.set_zoom_mode(ZoomMode::Manual(100));
    let cx = a.layout.doc.x + a.layout.doc.width / 2;
    let cy = a.layout.doc.y + a.layout.doc.height / 2;
    mouse(&mut a, ScrollUp, cx, cy, Mods::CONTROL);
    assert_eq!(a.zoom_pct(), 110);
    mouse(&mut a, ScrollUp, cx, cy, Mods::CONTROL);
    assert_eq!(a.zoom_pct(), 125);
    ctrl(&mut a, '0');
    assert_eq!(a.zoom_pct(), 100);

    // 6. Drag Ruler FirstLineIndent on title paragraph -> Undo cleanly restores indent.
    a.active = 0;
    let _ = frame(&mut a);
    let _ = a.chrome();
    let fl_offset = a
        .ruler_hits
        .as_ref()
        .unwrap()
        .markers
        .iter()
        .find(|(_, m)| *m == RulerMarker::FirstLineIndent)
        .expect("FirstLineIndent marker on ruler")
        .0;
    let start_col = a.layout.ruler.x + fl_offset as u16;
    let ruler_y = a.layout.ruler.y;
    let before_indent = a.doc.para(0).unwrap().indent.clone();
    mouse(&mut a, Press(L), start_col, ruler_y, Mods::NONE);
    mouse(&mut a, Drag(L), start_col + 5, ruler_y, Mods::NONE);
    mouse(&mut a, Release(L), start_col + 5, ruler_y, Mods::NONE);
    assert_ne!(a.doc.para(0).unwrap().indent, before_indent);
    ctrl(&mut a, 'z');
    assert_eq!(a.doc.para(0).unwrap().indent, before_indent);

    // 7. Save, reopen, and verify PNG + PDF export content & non-empty geometry.
    a.save(saved_path.clone());
    assert!(!a.dirty());
    let reopened = DocxDocument::open(&saved_path).unwrap();
    let md = reopened.to_clean_markdown(&Default::default());
    assert!(md.contains("분기 제품 기획서"));
    assert!(md.contains("항목") && md.contains("담당") && md.contains("완료"));

    let png_dir = dir.path().join("png");
    let png_out = ops::render_pages(&saved_path, &png_dir, Some("1"), MarkupView::Simple).unwrap();
    assert_eq!(png_out.pages.len(), 1);
    let img = image::open(&png_out.pages[0].path).unwrap();
    assert!(img.width() > 200 && img.height() > 200);

    let pdf_path = dir.path().join("plan.pdf");
    let pdf_out = ops::export_pdf(&saved_path, &pdf_path).unwrap();
    assert!(pdf_out.pages >= 1);
    let pdf_bytes = fs::read(&pdf_path).unwrap();
    assert!(pdf_bytes.starts_with(b"%PDF"));
    assert!(pdf_bytes.len() > 500);

    // 8. Signed original byte preservation on untouched save and Save Unsigned Copy.
    let signed_path = dir.path().join("signed.docx");
    let orig_bytes = fs::read("tests/fixtures/signed_doc.docx").unwrap();
    fs::write(&signed_path, &orig_bytes).unwrap();

    let mut signed_app = make_app(
        DocxDocument::open(&signed_path).unwrap(),
        Some(signed_path.clone()),
        Kitty,
        (8, 16),
        (120, 36),
    );
    ctrl(&mut signed_app, 's');
    assert!(signed_app.form_dialog.is_none());
    assert_eq!(fs::read(&signed_path).unwrap(), orig_bytes);

    signed_app.paste("추가 문구");
    ctrl(&mut signed_app, 's');
    assert_eq!(
        signed_app.form_dialog.as_ref().unwrap().kind,
        DialogKind::SignedSave
    );
    // Default choice 0: Save Unsigned Copy -> leaves signed original byte-for-byte intact.
    key(&mut signed_app, Enter);
    assert_eq!(fs::read(&signed_path).unwrap(), orig_bytes);
    let unsigned_copy = DocxDocument::open(dir.path().join("signed-unsigned.docx")).unwrap();
    assert!(!unsigned_copy.outline().digitally_signed);
    assert!(unsigned_copy
        .to_clean_markdown(&Default::default())
        .contains("추가 문구"));
}
