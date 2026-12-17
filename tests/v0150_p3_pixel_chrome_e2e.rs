//! Pixel chrome through the same input and output paths as the terminal session.
use bitefoundry_docx::{DocxDocument, OpcConfig};
use bitefoundry_media::{
    TerminalGraphicsCaps,
    TerminalImageProtocol::{self as Protocol, ITerm2, Kitty, Sixel},
};
use crossterm::event::{
    KeyCode::{self, *},
    KeyEvent, KeyModifiers,
    MouseButton::Left,
    MouseEvent,
    MouseEventKind::{self, Down as Press, Drag, Moved, Up as Release},
};
use docx_cli::canvas::{
    chrome_contract::{ChromeHit as Hit, RibbonCommand as Cmd, StatusControl},
    pixel_compositor::RegionId::{self, *},
    pixel_ui::StudioPalette,
    ruler::RulerMarker,
    CanvasApp, CanvasExit, CanvasLaunch,
    ToolbarMode::{Compact, FullRibbon},
    ZoomMode,
};
use ratatui::layout::Rect;
use std::time::Instant;

fn launch(protocol: Protocol) -> CanvasLaunch {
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
fn app(protocol: Protocol, size: (u16, u16)) -> CanvasApp {
    CanvasApp::new(
        DocxDocument::create_blank().unwrap(),
        launch(protocol),
        size,
    )
}
fn frame(a: &mut CanvasApp) -> String {
    let mut bytes = vec![];
    a.emit_frame(&mut bytes).unwrap();
    String::from_utf8(bytes).unwrap()
}
fn key(a: &mut CanvasApp, k: KeyCode) {
    a.handle_key(KeyEvent::from(k));
}
fn mouse(a: &mut CanvasApp, kind: MouseEventKind, (column, row): (u16, u16)) {
    a.handle_mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    });
}
fn hit(a: &CanvasApp, h: Hit) -> Rect {
    a.hits
        .find_rect(|v| *v == h)
        .unwrap_or_else(|| panic!("missing {h:?} at {:?}", a.layout))
}
fn click(a: &mut CanvasApp, h: Hit) {
    let r = hit(a, h);
    mouse(a, Press(Left), (r.x, r.y));
    mouse(a, Release(Left), (r.x, r.y));
}
fn expect_cursor(frame: &str, at: Option<(u16, u16)>) {
    assert_eq!(
        frame.matches("\x1b[?25h").count(),
        usize::from(at.is_some())
    );
    if let Some((x, y)) = at {
        assert!(
            frame.ends_with(&format!("\x1b[{};{}H\x1b[?25h", y + 1, x + 1)),
            "cursor {at:?}"
        );
    } else {
        assert!(frame.ends_with("\x1b[?25l"));
    }
}
fn timed(a: &mut CanvasApp, act: impl FnOnce(&mut CanvasApp)) -> (String, f64) {
    let t = Instant::now();
    act(a);
    let bytes = frame(a);
    (bytes, t.elapsed().as_secs_f64() * 1000.)
}
#[test]
fn viewport_protocol_theme_mode_matrix() {
    for (size, expected) in [
        ((160, 45), (155, 37)),
        ((120, 36), (115, 28)),
        ((80, 24), (76, 18)),
        ((70, 20), (66, 16)),
        ((120, 12), (115, 9)),
    ] {
        for protocol in [Kitty, Sixel, ITerm2] {
            for dark in [false, true] {
                for mode in [Compact, FullRibbon] {
                    let mut a = app(protocol, size);
                    if dark {
                        a.dispatch_command(Cmd::DarkPaper);
                    }
                    if mode == FullRibbon {
                        a.dispatch_command(Cmd::CompactToolbar);
                    }
                    let initial = frame(&mut a);
                    assert_eq!(a.toolbar_mode, mode);
                    assert_eq!(
                        a.studio_palette(),
                        if dark {
                            StudioPalette::DARK
                        } else {
                            StudioPalette::LIGHT
                        }
                    );
                    assert_eq!((a.layout.doc.width, a.layout.doc.height), expected);
                    assert_eq!(a.paint_count(), 1);
                    expect_cursor(&initial, a.caret_cell());
                    for id in RegionId::ALL {
                        let region = a.pixels().region(id);
                        assert_eq!(
                            region.base_rgba.len(),
                            region.rect.area() as usize * 8 * 16 * 4
                        );
                        if region.rect.is_empty() {
                            continue;
                        }
                        let marker = match protocol {
                            Kitty => format!("\x1b_Gf=100,a=T,q=2,i={},", id.kitty_base()),
                            Sixel => "\x1bP".into(),
                            _ => "\x1b]1337;File=".into(),
                        };
                        assert!(initial.contains(&format!(
                            "\x1b[{};{}H{marker}",
                            region.rect.y + 1,
                            region.rect.x + 1
                        )));
                    }
                    let title_len = size.0 as usize * 8 * 16 * 4 * a.layout.tab_bar.height as usize;
                    let title = a.pixels().region(Top).present_rgba()[..title_len].to_vec();
                    let doc = a.pixels().region(Doc).present_rgba().to_vec();
                    let r = hit(&a, Hit::Button(Cmd::Bold));
                    let (hover, hm) = timed(&mut a, |a| mouse(a, Moved, (r.x, r.y)));
                    assert!(!hover.is_empty() && !hover.contains("\x1b[2J"));
                    assert!(title == a.pixels().region(Top).present_rgba()[..title_len]);
                    assert!(doc == a.pixels().region(Doc).present_rgba());
                    assert!(!hover.contains("i=43"));
                    if protocol == Sixel && size.0 >= 120 {
                        assert_eq!(hover.matches("\x1bP").count(), 2, "{size:?}");
                        assert!(hover.contains(&format!("\x1b[{};1H\x1bP", a.layout.status.y + 1)));
                    }
                    mouse(&mut a, Moved, (r.right() - 1, r.y));
                    assert!(frame(&mut a).is_empty());
                    let (open, om) = timed(&mut a, |a| a.dispatch_command(Cmd::TextColor));
                    assert!(a.chrome_summary().popover.is_some());
                    let (close, cm) = timed(&mut a, |a| key(a, Esc));
                    for out in [&open, &close] {
                        assert!(
                            !out.is_empty()
                                && !out.contains("i=14300,")
                                && !out.contains("\x1b[2J")
                        );
                    }
                    assert_eq!(a.paint_count(), 1);
                    assert!(doc == a.pixels().region(Doc).present_rgba());
                    eprintln!(
                        "P3 {}x{} {protocol:?} {dark} {mode:?} {hm:.3} {} {om:.3} {} {cm:.3} {} {}",
                        size.0,
                        size.1,
                        hover.len(),
                        open.len(),
                        close.len(),
                        initial.len()
                    );
                }
            }
        }
    }
}

#[test]
fn page_setup_cuts_all_regions_then_restores_and_cleans_up() {
    for protocol in [Kitty, Sixel, ITerm2] {
        let mut a = app(protocol, (80, 24));
        frame(&mut a);
        let before = RegionId::ALL.map(|id| a.pixels().region(id).present_rgba().to_vec());
        a.dispatch_command(Cmd::PageSetup);
        let open = frame(&mut a);
        let modal = a.form_dialog.as_ref().unwrap();
        assert_eq!(modal.rect, Rect::new(3, 0, 74, 24));
        for id in RegionId::ALL {
            let region = a.pixels().region(id);
            assert!(region.rect.intersects(modal.rect));
            if protocol == Kitty {
                assert!(open.contains(&format!("d=I,i={},q=2", id.kitty_base())));
                assert_eq!(region.placed_bands(), 0);
            }
        }
        let pieces = a.pixels().piece_count();
        assert_eq!(pieces > 0, protocol == Kitty);
        expect_cursor(&open, modal.editor.cursor);
        key(&mut a, Esc);
        let close = frame(&mut a);
        assert_eq!(a.pixels().piece_count(), 0);
        for i in 0..pieces {
            assert!(close.contains(&format!("d=I,i={},q=2", 14300 + i)));
        }
        for (id, expected) in RegionId::ALL.into_iter().zip(before) {
            let r = a.pixels().region(id);
            assert!(r.present_rgba() == expected);
            assert!(close.contains(&format!("\x1b[{};{}H", r.rect.y + 1, r.rect.x + 1)));
            if protocol == Kitty {
                assert!(close.contains(&format!("i={},c=", id.kitty_base())));
            }
        }
        assert_eq!(a.paint_count(), 1);
        assert!(!close.contains("\x1b[2J"));
    }
}

#[test]
fn kitty_retires_hidden_shrunk_and_moved_images() {
    let mut a = app(Kitty, (160, 45));
    frame(&mut a);
    for (cmd, id) in [
        (Cmd::CollapseToggle, Top),
        (Cmd::ShowRuler, Ruler),
        (Cmd::Outline, RegionId::Left),
        (Cmd::DrawerClose, RegionId::Left),
    ] {
        a.dispatch_command(cmd);
        let out = frame(&mut a);
        let delete = out.find(&format!("d=I,i={},q=2", id.kitty_base())).unwrap();
        assert!(delete < out.find("\x1b_Gf=100").unwrap());
        if id == Ruler {
            assert_eq!(a.pixels().region(id).placed_bands(), 0);
        }
    }
    let old = a.pixels().region(Doc).placed_bands();
    a.resize(70, 20);
    let out = frame(&mut a);
    for i in a.pixels().region(Doc).placed_bands()..old {
        assert!(out.contains(&format!("d=I,i={},q=2", 4300 + i)));
        assert!(!out.contains(&format!("i={},c=", 4300 + i)));
    }
    let mut bye = vec![];
    a.leave(&mut bye).unwrap();
    assert_eq!(bye, bitefoundry_media::kitty_cleanup_sequence());
}

#[test]
fn centered_palette_clicks_and_overlay_drawer_preserve_the_page() {
    for size in [(80, 24), (160, 45)] {
        let mut a = app(Kitty, size);
        frame(&mut a);
        let doc = a.layout.doc;
        key(&mut a, F(9));
        a.paste("Compact Toolbar");
        let out = frame(&mut a);
        assert_eq!(doc, a.layout.doc);
        let palette = a.chrome_summary().palette.as_ref().unwrap();
        expect_cursor(&out, Some(palette.cursor));
        let (r, i) = palette.item_hits[0];
        assert_eq!(i, 0);
        assert_eq!(palette.visible_labels[0], "Compact Toolbar");
        mouse(&mut a, Press(Left), (r.x, r.y));
        frame(&mut a);
        assert_eq!(a.toolbar_mode, FullRibbon);
        key(&mut a, F(9));
        // Press before another frame. The new hit map must mask the File button.
        mouse(&mut a, Press(Left), (1, 0));
        frame(&mut a);
        assert!(a.panel.is_none() && a.popover.is_none());
        if size.0 < 100 {
            a.dispatch_command(Cmd::Outline);
            frame(&mut a);
            assert!(a.layout.drawer_overlay);
            mouse(&mut a, Press(Left), (70, 10));
            frame(&mut a);
            assert!(a.panel.is_none());
        } else {
            click(&mut a, Hit::ToolbarModeToggle);
            assert_eq!(a.toolbar_mode, Compact);
        }
        assert_eq!(a.paint_count(), 1);
        a.dispatch_command(Cmd::Outline);
        frame(&mut a);
        let before = (a.layout.doc, a.layout.drawer, a.paint_count());
        key(&mut a, F(9));
        frame(&mut a);
        assert_eq!((a.layout.doc, a.layout.drawer, a.paint_count()), before);
        key(&mut a, Esc);
        frame(&mut a);
        assert_eq!((a.layout.doc, a.layout.drawer, a.paint_count()), before);
        assert_eq!(a.panel, Some(docx_cli::canvas::Panel::Outline));
    }
}

#[test]
fn active_input_gets_one_final_absolute_cursor() {
    for protocol in [Kitty, Sixel, ITerm2] {
        let mut a = app(protocol, (80, 24));
        expect_cursor(&frame(&mut a), a.caret_cell());
        for cmd in [
            Cmd::FontPicker,
            Cmd::StylePicker,
            Cmd::FontSize,
            Cmd::TextColor,
            Cmd::ZoomMenu,
            Cmd::InsertTable,
        ] {
            a.dispatch_command(cmd);
            if !matches!(cmd, Cmd::FontPicker | Cmd::StylePicker) {
                key(&mut a, Tab);
            }
            let out = frame(&mut a);
            let pop = a.popover.as_ref().unwrap();
            let cursor = pop.editor.cursor.unwrap_or_else(|| panic!("{cmd:?}"));
            assert!(pop.rect.contains(cursor.into()));
            expect_cursor(&out, Some(cursor));
            if cmd == Cmd::InsertTable {
                key(&mut a, Tab);
                let out = frame(&mut a);
                let rows = a.popover.as_ref().unwrap().editor.cursor.unwrap();
                assert!(rows.0 > cursor.0);
                expect_cursor(&out, Some(rows));
            }
            key(&mut a, Esc);
            frame(&mut a);
        }
        a.dispatch_command(Cmd::Replace);
        a.paste("한글");
        let out = frame(&mut a);
        expect_cursor(&out, a.find_bar.as_ref().unwrap().editor.cursor);
        key(&mut a, Tab);
        a.paste(&"한글".repeat(30));
        let out = frame(&mut a);
        let field = hit(&a, Hit::FindControl("with"));
        let cursor = a.find_bar.as_ref().unwrap().editor.cursor.unwrap();
        assert!(field.contains(cursor.into()));
        expect_cursor(&out, Some(cursor));
        key(&mut a, Esc);
        for k in [F(5), F(7)] {
            key(&mut a, k);
            a.paste("한글");
            let out = frame(&mut a);
            let cursor = a.chrome_summary().drawer.cursor.unwrap();
            assert!(a.layout.drawer.contains(cursor.into()));
            expect_cursor(&out, Some(cursor));
            key(&mut a, Esc);
        }
        a.dispatch_command(Cmd::SaveAs);
        a.paste("보고서_");
        let out = frame(&mut a);
        let status = &a.chrome_summary().bars.status;
        assert!(status
            .prompt_rect
            .unwrap()
            .contains(status.prompt_cursor.unwrap().into()));
        expect_cursor(&out, status.prompt_cursor);
        key(&mut a, Esc);
        a.dispatch_command(Cmd::GoTo);
        expect_cursor(&frame(&mut a), None);
        key(&mut a, Tab);
        let out = frame(&mut a);
        let cursor = a.form_dialog.as_ref().unwrap().editor.cursor.unwrap();
        expect_cursor(&out, Some(cursor));
        key(&mut a, Esc);
        // The filter caret sits after "/ " and the query, on the row above the first theme row.
        a.dispatch_command(Cmd::Theme);
        expect_cursor(&frame(&mut a), None);
        let first_row = |a: &CanvasApp| {
            a.hits
                .entries()
                .iter()
                .filter(|(_, h)| matches!(h, Hit::PopoverItem(_)))
                .map(|(r, _)| *r)
                .min_by_key(|r| r.y)
                .unwrap()
        };
        key(&mut a, Char('/'));
        let out = frame(&mut a);
        let (row, slash) = (first_row(&a), a.chrome_summary().cursor.unwrap());
        assert_eq!(slash.1 + 1, row.y);
        assert!(
            (row.x + 1..=row.x + 2).contains(&slash.0),
            "{slash:?} {row:?}"
        );
        expect_cursor(&out, Some(slash));
        a.paste("dark");
        let out = frame(&mut a);
        let (moved, typed) = (first_row(&a), a.chrome_summary().cursor.unwrap());
        assert_eq!((typed.1 + 1, moved.x), (moved.y, row.x));
        assert!(typed.0 > slash.0 + 2, "{typed:?}");
        expect_cursor(&out, Some(typed));
        key(&mut a, Esc);
        key(&mut a, Esc);
        expect_cursor(&frame(&mut a), a.caret_cell());
    }
}

#[test]
fn slider_and_scrollbar_edges_follow_scrollability() {
    let mut a = app(Kitty, (160, 50));
    frame(&mut a);
    let track = hit(&a, Hit::Status(StatusControl::ZoomSlider));
    mouse(&mut a, Press(Left), (track.x, track.y));
    frame(&mut a);
    assert_eq!(a.zoom_mode, ZoomMode::Manual(50));
    let edge = (a.layout.doc.right() - 1, a.layout.doc.bottom() - 1);
    assert_eq!(a.hits.hit_ref(edge.0, edge.1), None);
    mouse(&mut a, Drag(Left), (track.right() - 1, track.y));
    frame(&mut a);
    assert_eq!(a.zoom_mode, ZoomMode::Manual(200));
    mouse(&mut a, Release(Left), (track.right() - 1, track.y));
    assert_eq!(a.hits.hit_ref(edge.0, edge.1), Some(&Hit::ScrollCorner));
    click(&mut a, Hit::ScrollCorner);
    assert_eq!((a.scroll_x_px, a.vt.scroll_y_px), (0, 0));
    a.set_zoom_mode(ZoomMode::FitWidth);
    frame(&mut a);
    assert_eq!(a.hits.hit_ref(edge.0, edge.1), Some(&Hit::VScroll));
    assert!(a.hits.hit_ref(edge.0 - 1, edge.1).is_none());
    let paints = a.paint_count();
    mouse(&mut a, Moved, edge);
    frame(&mut a);
    assert_eq!(a.paint_count(), paints);
    mouse(&mut a, MouseEventKind::ScrollDown, (edge.0 - 1, edge.1));
    frame(&mut a);
    assert!(a.vt.scroll_y_px > 0);
    assert_eq!(a.paint_count(), paints + 1);
}

#[test]
fn two_row_ruler_handles_keep_independent_targets() {
    use RulerMarker::*;
    let mut a = app(Kitty, (160, 45));
    let marker = |a: &CanvasApp, m| {
        let r = a.ruler_hits.as_ref().unwrap();
        let pt = a
            .layout
            .ruler
            .positions()
            .find(|p| matches!(r.hit(p.x,p.y),Some((Hit::RulerTrack,Some(h))) if h==m))
            .unwrap();
        (pt.x, pt.y)
    };
    let drag = |a: &mut CanvasApp, from, to| {
        mouse(a, Press(Left), from);
        mouse(a, Drag(Left), to);
        frame(a);
        mouse(a, Release(Left), to);
        frame(a);
    };
    frame(&mut a);
    let ruler = a.layout.ruler;
    assert_eq!(ruler.height, 2);
    for m in [FirstLineIndent, HangingIndent, LeftMargin] {
        let pt = marker(&a, m);
        drag(&mut a, pt, (pt.0 + 4, pt.1));
        assert!(a.dirty(), "{m:?}");
        a.dispatch_command(Cmd::Undo);
        frame(&mut a);
        assert!(!a.dirty());
    }
    let x = marker(&a, LeftIndentBox).0 + 17;
    let row = ruler.bottom() - 1;
    mouse(&mut a, Press(Left), (x, row));
    frame(&mut a);
    let initial = a.doc.para(0).unwrap().tabs.clone();
    let pt = marker(&a, TabStop(0));
    drag(&mut a, pt, (pt.0 + 5, row));
    assert_eq!(a.doc.para(0).unwrap().tabs.len(), 1);
    assert_ne!(a.doc.para(0).unwrap().tabs, initial);
    let pt = marker(&a, TabStop(0));
    drag(&mut a, pt, (pt.0, ruler.bottom()));
    assert!(a.doc.para(0).unwrap().tabs.is_empty());
}

#[test]
fn split_buttons_apply_and_open_separately() {
    let mut a = app(Kitty, (160, 45));
    frame(&mut a);
    // With no colour picked yet, the button opens the swatch instead of applying one.
    click(&mut a, Hit::Button(Cmd::TextColor));
    frame(&mut a);
    assert!(a.popover.is_some());
    assert_eq!(a.style.color, None);
    key(&mut a, Esc);
    frame(&mut a);
    assert!(a.popover.is_none());
    click(&mut a, Hit::Button(Cmd::Highlight));
    assert_eq!(a.style.highlight.as_deref(), Some("yellow"));
    click(&mut a, Hit::Button(Cmd::Highlight));
    assert_eq!(a.style.highlight.as_deref(), Some("none"));
    for h in [
        Hit::SplitArrow(Cmd::TextColor),
        Hit::SplitArrow(Cmd::Highlight),
        Hit::Button(Cmd::InsertTable),
        Hit::SplitArrow(Cmd::InsertTable),
    ] {
        click(&mut a, h);
        frame(&mut a);
        assert!(a.chrome_summary().popover.is_some());
        key(&mut a, Esc);
        frame(&mut a);
    }
}
#[test]
fn studio_and_toolbar_survive_the_text_editor() {
    let mut a = app(Kitty, (160, 45));
    a.dispatch_command(Cmd::DarkPaper);
    a.dispatch_command(Cmd::CompactToolbar);
    key(&mut a, F(6));
    let CanvasExit::SwitchToText {
        doc, view_state, ..
    } = a.into_exit()
    else {
        panic!()
    };
    let mut text = docx_cli::tui::App::from_doc(
        "file.docx".into(),
        doc,
        bitefoundry_theme::SemanticStyles::new(bitefoundry_theme::editorial_light()),
        true,
        false,
    );
    text.apply_view_state(None, Some(&view_state));
    let mut l = launch(Kitty);
    l.view_state = Some(view_state);
    text.handle_key(F(6).into());
    assert!(text.switch_to_canvas);
    docx_cli::tui::apply_text_return_to_view_state(&mut l.view_state, &text);
    let doc =
        DocxDocument::from_bytes(text.doc().source_bytes().to_vec(), OpcConfig::default()).unwrap();
    let mut a = CanvasApp::new(doc, l, (160, 45));
    assert_eq!(
        (a.toolbar_mode, a.theme_id.as_str(), a.dark_paper),
        (FullRibbon, "editorial-dark", true)
    );
    assert_eq!(a.studio_palette(), StudioPalette::DARK);
    a.dispatch_command(Cmd::CompactToolbar);
    assert_eq!(a.toolbar_mode, Compact);
    assert!(a.ribbon.pinned);
}

#[test]
fn large_iterm_images_split_on_cell_rows_only() {
    let mut a = app(ITerm2, (160, 45));
    a.dispatch_command(Cmd::ViewContinuous);
    a.dispatch_command(Cmd::DarkPaper);
    let mut noise = vec![0u8; 960 * 720 * 4];
    let mut seed = 1u32;
    for pixel in noise.as_chunks_mut::<4>().0 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        pixel.copy_from_slice(&seed.to_be_bytes());
        pixel[3] = 255;
    }
    let png = bitefoundry_media::encode_png_rgba_fast(&noise, 960, 720).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("noise.png");
    std::fs::write(&path, png).unwrap();
    a.handle_key(KeyEvent::new(Char('i'), KeyModifiers::ALT));
    a.paste(path.to_str().unwrap());
    key(&mut a, Enter);
    assert!(a.dirty(), "{}", a.status);
    let out = frame(&mut a);
    let doc = a.pixels().region(Doc);
    let unsplit = bitefoundry_media::encode_iterm2_rgba(
        doc.present_rgba(),
        a.vt.px_w,
        a.vt.px_h,
        doc.rect.width,
        doc.rect.height,
    )
    .unwrap();
    assert!(unsplit.len() > 1024 * 1024);
    let mut y = doc.rect.y;
    let mut largest = 0;
    let osc = "\x1b]1337;File=inline=1;";
    for part in out.split(osc).skip(1) {
        let payload = part.split_once('\x07').unwrap().0;
        largest = largest.max(osc.len() + payload.len() + 1);
        let prefix = format!("width={};height=", doc.rect.width);
        if let Some(tail) = payload.strip_prefix(&prefix) {
            let rows = tail.split_once(';').unwrap().0.parse::<u16>().unwrap();
            // Ruler has the same width but is above the page.
            if out.contains(&format!("\x1b[{};{}H{osc}{payload}", y + 1, doc.rect.x + 1)) {
                y += rows;
            }
        }
    }
    assert_eq!(y, doc.rect.bottom());
    assert!(largest <= 1024 * 1024);
    eprintln!(
        "iTerm2 image bytes {} largest band {largest}",
        unsplit.len()
    );
    assert!(frame(&mut a).is_empty());
}
