//! Exercise cell controls and pixel output through the same CanvasApp event loop.
use bitefoundry_docx::{DocxDocument, TabAlign};
use bitefoundry_media::{
    TerminalGraphicsCaps,
    TerminalImageProtocol::{self, ITerm2, Kitty, Sixel},
};
use crossterm::event::{
    KeyCode::{self, *},
    KeyEvent, KeyModifiers as Mods,
    MouseButton::Left as Button,
    MouseEvent,
    MouseEventKind::{self, Down as Press, Drag, Moved, Up as Release},
};
use docx_cli::canvas::{
    chrome_contract::{
        ChromeHit as Hit, RailItem, RibbonCommand as Cmd, RibbonTab as Tab, RulerUnit,
        StatusControl as Status,
    },
    pixel_compositor::{PixelCompositor, RegionId},
    pixel_ui::StudioPalette,
    popover::PopoverKind,
    write_chrome, CanvasApp, CanvasLaunch, Panel,
};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier as M, Style},
};

fn app(protocol: TerminalImageProtocol, size: (u16, u16)) -> CanvasApp {
    CanvasApp::new(
        DocxDocument::create_blank().unwrap(),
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
        },
        size,
    )
}
fn frame(a: &mut CanvasApp) -> String {
    let mut out = vec![];
    a.emit_frame(&mut out).unwrap();
    String::from_utf8(out).unwrap()
}
fn key(a: &mut CanvasApp, k: KeyCode) {
    a.handle_key(KeyEvent::from(k));
}
fn ctrl(a: &mut CanvasApp, c: char) {
    a.handle_key(KeyEvent::new(Char(c), Mods::CONTROL));
}
fn mouse(a: &mut CanvasApp, kind: MouseEventKind, x: u16, y: u16) {
    a.handle_mouse(MouseEvent {
        kind,
        column: x,
        row: y,
        modifiers: Mods::NONE,
    });
}
fn rect(a: &mut CanvasApp, hit: Hit) -> Rect {
    a.chrome();
    a.hits
        .find_rect(|h| *h == hit)
        .unwrap_or_else(|| panic!("missing {hit:?} for {:?} ({})", a.layout, a.status))
}
fn click(a: &mut CanvasApp, hit: Hit) {
    let r = rect(a, hit);
    mouse(a, Press(Button), r.x, r.y);
    mouse(a, Release(Button), r.x, r.y);
}
#[test]
fn responsive_ribbon_rail_status_and_ruler() {
    for size in [(160, 45), (120, 36), (80, 24), (70, 20), (120, 12)] {
        let mut a = app(Kitty, size);
        let buf = a.chrome();
        assert_eq!(buf.area, Rect::new(0, 0, size.0, size.1));
        for (r, _) in a.hits.entries() {
            assert_eq!(*r, r.intersection(buf.area));
        }
        click(&mut a, Hit::Tab(Tab::Insert));
        assert_eq!(a.ribbon.active_tab, Tab::Insert);
        click(&mut a, Hit::Overflow);
        assert!(matches!(
            a.popover.as_ref().unwrap().kind,
            PopoverKind::Menu { .. }
        ));
        key(&mut a, Esc);
        click(&mut a, Hit::CollapseToggle);
        assert!(a.layout.ribbon.is_empty());
        click(&mut a, Hit::PinToggle);
        assert!(a.ribbon.pinned && !a.layout.ribbon.is_empty());
        click(&mut a, Hit::FileMenu);
        assert!(a.popover.is_some());
        key(&mut a, Esc);
        if size.1 >= 18 {
            click(&mut a, Hit::RulerUnitToggle);
            assert_eq!(a.ruler_unit, RulerUnit::Inch);
            click(&mut a, Hit::RulerTabAlign);
            assert_eq!(a.active_tab_align, TabAlign::Center);
        } else {
            assert!(a.layout.ruler.is_empty());
        }
        click(&mut a, Hit::Status(Status::HangulToggle));
        assert!(a.hangul_mode);
        a.paste("one");
        click(&mut a, Hit::Qat(Cmd::Undo));
        assert!(!a.dirty() && a.ribbon_snapshot().can_redo);
        click(&mut a, Hit::Qat(Cmd::Redo));
        assert!(a.dirty());
        for item in [
            RailItem::Files,
            RailItem::Outline,
            RailItem::Comments,
            RailItem::Revisions,
            RailItem::Notes,
            RailItem::Bookmarks,
            RailItem::Stats,
        ] {
            click(&mut a, Hit::Rail(item));
            assert_eq!(a.ribbon_snapshot().active_rail, Some(item));
        }
        click(&mut a, Hit::DrawerClose);
        assert!(a.panel.is_none());
    }
}

#[test]
fn bookmarks_and_drawer_resize_use_live_targets() {
    let mut a = app(Kitty, (160, 45));
    a.paste("one\ntwo");
    click(&mut a, Hit::Rail(RailItem::Bookmarks));
    let r = rect(&mut a, Hit::DrawerDivider);
    mouse(&mut a, Press(Button), r.x, r.y);
    mouse(&mut a, Drag(Button), r.x + 8, r.y);
    mouse(&mut a, Release(Button), r.x + 8, r.y);
    assert_eq!(a.layout.drawer.width, 36);
    click(&mut a, Hit::DrawerDivider);
    click(&mut a, Hit::DrawerDivider);
    assert_eq!(a.layout.drawer.width, 28);
    click(&mut a, Hit::DrawerAction("+Add".into()));
    a.paste("Second");
    key(&mut a, Enter);
    assert_eq!(a.docx().bookmarks()[0].name, "Second");
    for click_row in [false, true] {
        a.handle_key(KeyEvent::new(Home, Mods::CONTROL));
        assert_eq!(a.active, 0);
        if click_row {
            click(&mut a, Hit::DrawerItem(0));
        } else {
            key(&mut a, Enter);
        }
        assert_eq!(a.active, 1);
    }
    click(&mut a, Hit::DrawerAction("Del".into()));
    assert!(a.docx().bookmarks().is_empty());
}

#[test]
fn sgr_and_wide_tail_are_in_the_cell_diff() {
    let mut old = Buffer::empty(Rect::new(0, 0, 4, 1));
    let style = Style::new()
        .bg(Color::Rgb(3, 4, 5))
        .fg(Color::Rgb(8, 9, 10));
    old.set_string(0, 0, "한", style);
    let mut new = old.clone();
    new[(0, 0)].set_symbol("A").set_style(
        style.add_modifier(M::BOLD | M::DIM | M::ITALIC | M::UNDERLINED | M::CROSSED_OUT),
    );
    let mut out = vec![];
    write_chrome(&mut out, &new, Some(&old)).unwrap();
    let s = String::from_utf8(out).unwrap();
    for n in [1, 2, 3, 4, 9] {
        assert!(s.contains(&format!("\x1b[{n}m")));
    }
    assert!(s.contains("48;2;3;4;5m") && s.contains("38;2;8;9;10m"));
    assert!(s.contains("A\x1b[0m\x1b[1;2H") && s.ends_with(" \x1b[0m"));
    let mut out = vec![];
    write_chrome(&mut out, &old, Some(&new)).unwrap();
    assert!(String::from_utf8(out).unwrap().ends_with("한\x1b[0m"));
}

const PROTOCOLS: [(TerminalImageProtocol, &str); 3] = [
    (Kitty, "\x1b_Gf=100"),
    (Sixel, "\x1bP"),
    (ITerm2, "\x1b]1337;File="),
];
#[test]
fn chrome_hover_is_pixel_only_and_coalesces() {
    for (protocol, sig) in PROTOCOLS {
        let mut a = app(protocol, (160, 45));
        frame(&mut a);
        let paints = a.paint_count();
        for hit in [
            Hit::Button(Cmd::Bold),
            Hit::Button(Cmd::Italic),
            Hit::Qat(Cmd::Undo),
        ] {
            let r = rect(&mut a, hit);
            mouse(&mut a, Moved, r.x, r.y);
            let out = frame(&mut a);
            assert!(out.contains(sig) && !out.contains("\x1b[7;6H"));
            assert_eq!(a.paint_count(), paints);
            mouse(&mut a, Moved, r.right() - 1, r.y);
            assert!(frame(&mut a).is_empty());
            assert_eq!(a.paint_count(), paints);
        }
    }
}

// The first 32 base64 digits decode to the signature, IHDR tag and both dimensions.
fn png_size(b64: &str) -> (u32, u32) {
    let digits = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::new();
    for group in b64.as_bytes()[..32].as_chunks::<4>().0 {
        let value = group.iter().fold(0u32, |n, b| {
            n * 64 + digits.iter().position(|d| d == b).unwrap() as u32
        });
        bytes.extend_from_slice(&value.to_be_bytes()[1..]);
    }
    assert_eq!(&bytes[12..16], b"IHDR");
    (
        u32::from_be_bytes(bytes[16..20].try_into().unwrap()),
        u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
    )
}

/// Every iTerm2 image restores one whole 4-row band of a region, each band at most once.
fn check_iterm_bands(a: &CanvasApp, frame: &str) {
    let mut px = PixelCompositor::default();
    px.layout(&a.layout, (8, 16), &StudioPalette::LIGHT);
    let regions = RegionId::ALL.map(|id| px.region(id).rect);
    let mut sent = std::collections::HashSet::new();
    for part in frame
        .split("\x1b[")
        .filter(|p| p.contains("H\x1b]1337;File="))
    {
        let (cup, rest) = part.split_once('H').unwrap();
        let (row, col) = cup.split_once(';').unwrap();
        let (y, x) = (
            row.parse::<u16>().unwrap() - 1,
            col.parse::<u16>().unwrap() - 1,
        );
        let field = |name: &str| {
            let value = rest.split_once(&format!(";{name}=")).unwrap().1;
            value.split_once(';').unwrap().0.parse::<u16>().unwrap()
        };
        let (w, h) = (field("width"), field("height"));
        let r = regions
            .iter()
            .find(|r| r.x == x && r.width == w && (r.y..r.bottom()).contains(&y))
            .unwrap_or_else(|| panic!("no region holds the band at ({x}, {y})"));
        assert_eq!((y - r.y) % 4, 0, "band at ({x}, {y}) in {r:?}");
        assert_eq!(h, 4.min(r.bottom() - y));
        let png = rest.split_once(':').unwrap().1;
        assert_eq!(png_size(png), (u32::from(w) * 8, u32::from(h) * 16));
        assert!(sent.insert((x, y)), "band at ({x}, {y}) sent twice");
    }
    assert!(!sent.is_empty());
}

/// Present and base RGBA of pixel (dx, dy) inside cell (x, y).
fn rgba(a: &CanvasApp, x: u16, y: u16, dx: usize, dy: usize) -> ([u8; 4], [u8; 4]) {
    let r = RegionId::ALL
        .into_iter()
        .map(|id| a.pixels().region(id))
        .find(|r| r.rect.contains((x, y).into()))
        .unwrap_or_else(|| panic!("no region at ({x}, {y})"));
    let (cw, ch) = (usize::from(r.cell.0), usize::from(r.cell.1));
    let row = usize::from(y - r.rect.y) * ch + dy;
    let i = 4 * (row * usize::from(r.rect.width) * cw + usize::from(x - r.rect.x) * cw + dx);
    let at = |b: &[u8]| <[u8; 4]>::try_from(&b[i..i + 4]).unwrap();
    (at(r.present_rgba()), at(&r.base_rgba))
}

/// The pixel theme picker dims every region and paints an opaque card whose rows sit over the
/// dim, with only the selected row tinted. Returns the row hits as (rect, filtered index).
fn theme_card(a: &CanvasApp) -> Vec<(Rect, usize)> {
    let mut rows: Vec<(Rect, usize)> = a
        .hits
        .entries()
        .iter()
        .filter_map(|(r, h)| match h {
            Hit::PopoverItem(i) => Some((*r, *i)),
            _ => None,
        })
        .collect();
    rows.sort_by_key(|(r, _)| r.y);
    let (first, last) = (rows[0].0, rows[rows.len() - 1].0);
    for (k, (r, _)) in rows.iter().enumerate() {
        assert_eq!(
            (r.x, r.y, r.width),
            (first.x, first.y + k as u16, first.width)
        );
    }
    let at = |x, y, dx, dy| rgba(a, x, y, dx, dy);
    let dimmed = |(present, base): ([u8; 4], [u8; 4])| {
        (0..3).all(|c| (i32::from(present[c]) - i32::from(base[c]) * 115 / 255).abs() <= 2)
    };
    let near_card = Rect::new(
        first.x - 3,
        first.y - 4,
        first.width + 6,
        last.bottom() + 3 - (first.y - 4),
    );
    for id in RegionId::ALL {
        let r = a.pixels().region(id).rect;
        if !r.is_empty() {
            assert!(
                !near_card.contains(r.as_position()),
                "{id:?} corner under the card"
            );
            assert!(dimmed(at(r.x, r.y, 4, 8)), "{id:?} is not dimmed");
        }
    }
    let card = a.studio_palette().surface_elevated;
    let pad = at(first.x - 1, first.y, 4, 8);
    assert_eq!(pad.0, card);
    assert!(!dimmed(pad));
    // Left of the swatches, the row background shows; the selected row alone is tinted.
    let tinted = rows.iter().filter(|(r, _)| {
        let (bg, _) = at(r.right() - 7, r.y, 2, 1);
        let ink = (r.x..r.right()).any(|x| (0..16).any(|dy| at(x, r.y, 4, dy).0 != bg));
        assert!(ink, "row {r:?} has no label or swatches");
        bg != card
    });
    assert_eq!(tinted.count(), 1);
    rows
}

#[test]
fn overlays_cut_restore_and_consume_clicks_on_every_protocol() {
    for (protocol, sig) in PROTOCOLS {
        let mut a = app(protocol, (80, 24));
        a.paste("anchor");
        let before = (a.focus(), a.caret());
        frame(&mut a);
        for cmd in [
            Cmd::InsertTable,
            Cmd::TextColor,
            Cmd::FontPicker,
            Cmd::GoTo,
            Cmd::Watermark,
            Cmd::PageSetup,
            Cmd::Theme,
            Cmd::Find,
        ] {
            let doc_base = a.pixels().region(RegionId::Doc).base_rgba.clone();
            a.dispatch_command(cmd);
            let open = frame(&mut a);
            assert!(open.contains(sig), "{protocol:?} {cmd:?}");
            // The theme card is composited in pixels: nothing is cut out of the image.
            let heavy = a.form_dialog.is_some();
            if cmd == Cmd::Theme {
                assert!(!open.contains("Theme"), "{protocol:?}");
                theme_card(&a);
                assert!(a.pixels().region(RegionId::Doc).base_rgba == doc_base);
            }
            if protocol == Kitty {
                assert_eq!(open.contains("i=14300,"), heavy);
                assert_eq!(open.contains("i=4300,c="), !heavy);
            }
            if protocol == Sixel {
                assert_eq!(open.contains("\x1b[6;5H\x1b[76X"), heavy);
            }
            if cmd == Cmd::FontPicker {
                a.paste("font");
                assert!(
                    matches!(&a.popover.as_ref().unwrap().kind,PopoverKind::Font{query,..} if query=="font")
                );
                frame(&mut a);
            }
            if cmd == Cmd::Find {
                click(&mut a, Hit::FindControl("more"));
                assert!(frame(&mut a).contains(sig));
            }
            key(&mut a, Esc);
            let restored = frame(&mut a);
            assert!(restored.contains(sig), "{protocol:?} {cmd:?}");
            if protocol == Kitty {
                assert_eq!(restored.contains("d=I,i=14300,q=2"), heavy);
                assert!(restored.contains("i=4300,"));
            }
            if protocol == ITerm2 {
                check_iterm_bands(&a, &restored);
                assert!(!frame(&mut a).contains(sig), "{cmd:?} idle frame");
            }
            if cmd == Cmd::Theme {
                for id in RegionId::ALL {
                    let r = a.pixels().region(id).rect;
                    let (present, base) = rgba(&a, r.x, r.y, 4, 8);
                    assert_eq!(present, base, "{protocol:?} {id:?} still dim");
                }
            }
            assert_eq!((a.focus(), a.caret()), before);
        }
        click(&mut a, Hit::Rail(RailItem::Outline));
        assert!(a.layout.drawer_overlay);
        frame(&mut a);
        a.dispatch_command(Cmd::TextColor);
        assert!(frame(&mut a).contains(sig));
        mouse(&mut a, Press(Button), 75, 20);
        assert!(a.popover.is_none());
        assert_eq!(a.panel, Some(Panel::Outline));
        assert!(frame(&mut a).contains(sig));
        mouse(&mut a, Press(Button), 75, 20);
        assert!(a.panel.is_none());
        assert_eq!((a.focus(), a.caret()), before);
        assert!(frame(&mut a).contains(sig));
    }
}

#[test]
fn keytips_and_palette_use_the_same_command_as_clicks() {
    let mut a = app(Kitty, (160, 45));
    click(&mut a, Hit::Button(Cmd::Bold));
    assert!(a.style.bold);
    key(&mut a, F(12));
    for c in "H06 ".chars() {
        key(&mut a, Char(c));
    }
    assert!(!a.style.bold);
    for q in ["굵게", "Bold"] {
        let was = a.style.bold;
        key(&mut a, F(9));
        a.paste(q);
        key(&mut a, Enter);
        assert_ne!(a.style.bold, was);
    }
    key(&mut a, F(9));
    a.paste("눈금자");
    key(&mut a, Enter);
    assert!(!a.show_ruler);
    key(&mut a, F(9));
    a.paste("Theme");
    key(&mut a, Enter);
    frame(&mut a);
    assert_eq!(theme_card(&a).len(), 14);
    key(&mut a, Esc);
    key(&mut a, F(9));
    a.paste("Go To");
    key(&mut a, Enter);
    assert!(a.form_dialog.is_some());
}

#[test]
fn table_grid_and_context_tabs() {
    let mut a = app(Kitty, (160, 45));
    click(&mut a, Hit::Tab(Tab::Insert));
    click(&mut a, Hit::Button(Cmd::InsertTable));
    let r = rect(&mut a, Hit::PopoverItem(23));
    assert_eq!(
        a.hits
            .entries()
            .iter()
            .filter(|(_, h)| matches!(h, Hit::PopoverItem(_)))
            .count(),
        80
    );
    mouse(&mut a, Moved, r.x, r.y);
    assert!(matches!(
        a.popover.as_ref().unwrap().kind,
        PopoverKind::TableGrid {
            hover_cols: 4,
            hover_rows: 3,
            ..
        }
    ));
    click(&mut a, Hit::PopoverItem(23));
    let t = a.doc.table(a.active).unwrap();
    assert_eq!((t.rows.len(), t.col_ids.len()), (3, 4));
    click(&mut a, Hit::Tab(Tab::TableLayout));
    assert_eq!(a.ribbon.active_tab, Tab::TableLayout);
    let mut a = app(Kitty, (160, 45));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("image.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([0, 40, 80, 255]))
        .save(&path)
        .unwrap();
    a.dispatch_command(Cmd::InsertImage);
    a.paste(path.to_str().unwrap());
    key(&mut a, Enter);
    assert_eq!(
        a.doc.para(a.active).unwrap().images.len(),
        1,
        "{}",
        a.status
    );
    assert_eq!(a.image, Some(0));
    click(&mut a, Hit::Tab(Tab::Picture));
    assert_eq!(a.ribbon.active_tab, Tab::Picture);
}

#[test]
fn find_replace_minibar_and_theme_preview() {
    for (protocol, sig) in PROTOCOLS {
        let mut a = app(protocol, (120, 36));
        a.paste("One one ones");
        ctrl(&mut a, 'h');
        a.paste("one");
        assert_eq!(a.find_bar.as_ref().unwrap().total, 3);
        click(&mut a, Hit::FindControl("case"));
        click(&mut a, Hit::FindControl("word"));
        assert_eq!(a.find_bar.as_ref().unwrap().total, 1);
        click(&mut a, Hit::FindControl("next"));
        key(&mut a, Tab);
        a.paste("two");
        key(&mut a, Enter);
        assert_eq!(a.doc.para(0).unwrap().text(), "One two ones");
        key(&mut a, Esc);
        frame(&mut a);
        ctrl(&mut a, 'a');
        assert!(frame(&mut a).contains(sig));
        click(&mut a, Hit::MiniBar(Cmd::Bold));
        assert!(a.doc.para(0).unwrap().runs.iter().all(|r| r.bold));
        click(&mut a, Hit::MiniBar(Cmd::TextColor));
        assert!(frame(&mut a).contains(sig));
        click(&mut a, Hit::PopoverItem(2));
        assert!(a
            .doc
            .para(0)
            .unwrap()
            .runs
            .iter()
            .all(|r| r.color.as_deref() == Some("4472C4")));
        key(&mut a, Esc);
        assert!(frame(&mut a).contains(sig));
        a.dispatch_command(Cmd::Theme);
        let old = (a.theme_id.clone(), a.studio_palette(), a.dark_paper);
        assert_eq!(old.0, "editorial-light");
        key(&mut a, Up);
        let preview = (a.theme_id.clone(), a.studio_palette(), a.dark_paper);
        assert_ne!(preview.0, old.0);
        assert_ne!(preview.1.chrome_bg, old.1.chrome_bg);
        key(&mut a, Esc);
        assert_eq!((a.theme_id.clone(), a.studio_palette(), a.dark_paper), old);
        a.dispatch_command(Cmd::Theme);
        key(&mut a, Up);
        key(&mut a, Enter);
        assert_eq!(
            (a.theme_id.clone(), a.studio_palette(), a.dark_paper),
            preview
        );
        // The wheel previews and a click on the dimmed backdrop cancels.
        a.dispatch_command(Cmd::Theme);
        assert!(frame(&mut a).contains(sig));
        let (row, _) = theme_card(&a)[0];
        mouse(&mut a, MouseEventKind::ScrollDown, row.x, row.y);
        assert_ne!(a.theme_id, preview.0);
        let backdrop = a.layout.doc.y;
        mouse(&mut a, Press(Button), 0, backdrop);
        assert_eq!(
            (a.theme_id.clone(), a.studio_palette(), a.dark_paper),
            preview
        );
        // A pasted filter previews its match; Esc clears it, then restores.
        a.dispatch_command(Cmd::Theme);
        a.paste("nord");
        assert_eq!(a.theme_id, "nord");
        assert!(frame(&mut a).contains(sig));
        assert_eq!(theme_card(&a).len(), 1);
        key(&mut a, Esc);
        key(&mut a, Esc);
        assert_eq!(
            (a.theme_id.clone(), a.studio_palette(), a.dark_paper),
            preview
        );
        // A row click applies its theme and closes the card.
        a.dispatch_command(Cmd::Theme);
        assert!(frame(&mut a).contains(sig), "{protocol:?}");
        let entries = bitefoundry_theme::builtin_entries();
        let (row, i) = theme_card(&a)
            .into_iter()
            .find(|(_, i)| !entries[*i].id.starts_with("editorial"))
            .unwrap();
        mouse(&mut a, Press(Button), row.x, row.y);
        assert_eq!(a.theme_id, entries[i].id);
        assert_ne!(a.studio_palette(), preview.1);
        assert!(frame(&mut a).contains(sig), "{protocol:?}");
        assert!(!a
            .hits
            .entries()
            .iter()
            .any(|(_, h)| matches!(h, Hit::PopoverItem(_))));
    }
}

#[test]
fn form_submissions_modify_the_document_and_respect_protection() {
    let mut a = app(Kitty, (120, 36));
    a.dispatch_command(Cmd::Properties);
    a.paste("Demo");
    key(&mut a, Enter);
    assert_eq!(
        a.docx().core_properties().title.as_deref(),
        Some("Demo"),
        "{}",
        a.status
    );
    a.dispatch_command(Cmd::Watermark);
    a.paste("Draft");
    key(&mut a, Enter);
    assert_eq!(
        a.docx().watermark().map(|w| w.text.as_str()),
        Some("Draft"),
        "{}",
        a.status
    );
    a.dispatch_command(Cmd::PageSetup);
    a.form_dialog.as_mut().unwrap().preset("Columns", "2");
    key(&mut a, Enter);
    assert_eq!(a.docx().page_setup().columns.num, 2, "{}", a.status);
    a.dispatch_command(Cmd::Protection);
    click(&mut a, Hit::PopoverItem(0));
    key(&mut a, Enter);
    assert!(a.docx().protection().is_some(), "{}", a.status);
    a.dispatch_command(Cmd::InsertImage);
    assert!(a.form_dialog.is_none());
    assert!(a.status.contains("blocked"), "{}", a.status);
}

#[test]
fn mixed_selection_reports_and_toggles_all_runs() {
    use docx_cli::canvas::ribbon::TriState;
    let mut a = app(Kitty, (120, 36));
    a.paste("plain");
    ctrl(&mut a, 'b');
    key(&mut a, Char('B'));
    ctrl(&mut a, 'a');
    assert_eq!(a.ribbon_snapshot().bold, TriState::Mixed);
    a.dispatch_command(Cmd::Bold);
    assert_eq!(a.ribbon_snapshot().bold, TriState::On);
}

#[test]
fn switching_find_modes_preserves_query_and_replace_all_is_one_undo() {
    let mut a = app(Kitty, (120, 36));
    a.paste("One one ONE");
    ctrl(&mut a, 'f');
    a.paste("one");
    assert_eq!(a.find_bar.as_ref().unwrap().total, 3);
    ctrl(&mut a, 'h');
    assert!(a.find_bar.as_ref().unwrap().show_replace);
    key(&mut a, Tab);
    a.paste("two");
    a.handle_key(KeyEvent::new(Char('a'), Mods::ALT));
    assert_eq!(a.doc.para(0).unwrap().text(), "two two two");
    ctrl(&mut a, 'f');
    assert!(!a.find_bar.as_ref().unwrap().show_replace);
    key(&mut a, Esc);
    ctrl(&mut a, 'z');
    assert_eq!(a.doc.para(0).unwrap().text(), "One one ONE");
}
