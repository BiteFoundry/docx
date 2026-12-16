//! Pixel-native Studio contracts, independent of the CanvasApp event loop.
use bitefoundry_media::{
    compute_sixel_safe_pixel_height, encode_sixel_rgba, PixelLayerTracker,
    TerminalImageProtocol as Protocol,
};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::{Attrs, FontSystem, SwashCache, SwashContent};
use docx_cli::canvas::{
    chrome_contract::{
        is_drawer_overlay, CanvasLayoutRects as Layout, ChromeHit, StatusControl, ToolbarMode,
    },
    dialog::Editor,
    pixel_compositor::{
        PixelCompositor,
        RegionId::{self, *},
    },
    pixel_icons::{draw_icon, IconId},
    pixel_ui::{DrawCtx, PixelHitCollector, PixelOverlayRect, PixelSurface, StudioPalette},
    ruler::{RulerHits, RulerMarker::*},
};
use ratatui::{layout::Rect, style::Color};
use Protocol::{ITerm2, Kitty, Sixel};

const LIGHT: StudioPalette = StudioPalette::LIGHT;
const PROTOCOLS: [Protocol; 3] = [Kitty, Sixel, ITerm2];
const DCS: &str = "\x1bP0;1;q\"1;1;";
const OSC: &str = "\x1b]1337;File=inline=1;";
const KITTY: &str = "\x1b_Gf=100,a=T,q=2,";

#[test]
fn studio_breakpoints_and_docked_divider() {
    assert_eq!(ToolbarMode::default(), ToolbarMode::Compact);
    for (w, h, bar, ruler, status, rail, drawer, doc_h) in [
        (160, 45, 2, 2, 2, 5, 28, 37),
        (120, 36, 2, 2, 2, 5, 24, 28),
        (80, 24, 2, 1, 1, 4, 26, 18),
        (70, 20, 1, 1, 1, 4, 24, 16),
        (120, 12, 1, 0, 1, 5, 24, 9),
    ] {
        let l = Layout::compute_pixel(w, h, true, true, false, None);
        assert_eq!(l.tab_bar, Rect::new(0, 0, w, bar));
        assert_eq!(l.ribbon, Rect::new(0, bar, w, bar));
        assert_eq!(l.ruler.height, ruler);
        assert_eq!(l.status, Rect::new(0, h - status, w, status));
        assert_eq!(l.doc, Rect::new(rail, 2 * bar + ruler, w - rail, doc_h));
        assert_eq!(l.corner, l.h_scroll.intersection(l.v_scroll));
        assert!(l.doc.contains((w - 1, h - status - 1).into()));
        let open = Layout::compute_pixel(w, h, true, true, true, None);
        assert_eq!(open.drawer.width, drawer);
        assert_eq!(open.drawer_overlay, w < 100 || h < 18);
        if open.drawer_overlay {
            assert_eq!(open.doc, l.doc);
        } else {
            assert_eq!(open.drawer_divider.right(), open.drawer.right());
            assert_eq!(open.doc.x, rail + drawer);
        }
    }
    assert!(!is_drawer_overlay(100, 18, 5, 42));
    assert!(is_drawer_overlay(100, 18, 5, 43));
}

#[test]
fn regions_tile_the_screen_down_to_five_rows() {
    for h in 5..=80 {
        for expanded in [false, true] {
            for show in [false, true] {
                let l = Layout::compute_pixel(110, h, expanded, show, true, Some(30));
                assert!(l.doc.height >= 2);
                assert_eq!(l.ruler.is_empty(), !show || h < 18);
                assert_eq!(l.ribbon.is_empty(), !expanded);
                let mut c = PixelCompositor::default();
                c.layout(&l, (1, 1), &LIGHT);
                let rects = RegionId::ALL.map(|id| c.region(id).rect);
                for (i, r) in rects.iter().enumerate() {
                    assert!(rects[..i]
                        .iter()
                        .all(|other| r.intersection(*other).is_empty()));
                }
                assert_eq!(
                    rects.iter().map(|r| r.area()).sum::<u32>(),
                    110 * u32::from(h)
                );
            }
        }
    }
}

#[test]
fn ruler_separates_all_handles_at_shared_columns() {
    let r = Rect::new(5, 4, 115, 2);
    let targets = [
        (9, 0, FirstLineIndent),
        (9, 1, HangingIndent),
        (10, 1, LeftIndentBox),
        (8, 0, LeftMargin),
        (95, 0, RightMargin),
        (95, 1, RightIndent),
        (32, 1, TabStop(1)),
    ];
    let hits = RulerHits::from_pixel(r, targets);
    assert_eq!(hits.markers.len(), 7);
    for (x, y, m) in targets {
        assert_eq!(
            hits.hit(r.x + x as u16, r.y + y),
            Some((ChromeHit::RulerTrack, Some(m)))
        );
    }
    for y in r.y..r.bottom() {
        assert_eq!(hits.hit(6, y), Some((ChromeHit::RulerUnitToggle, None)));
        assert_eq!(hits.hit(7, y), Some((ChromeHit::RulerTabAlign, None)));
        assert_eq!(hits.hit(10, y), Some((ChromeHit::RulerTrack, None)));
    }
    assert_eq!(hits.hit(14, r.bottom()), None);
    assert_eq!(hits.hit(37, r.y), Some((ChromeHit::RulerTrack, None)));
}

#[test]
fn clipped_half_open_budgets_and_overlay_placement() {
    let mut hits = HitMap::new();
    let mut h = PixelHitCollector {
        area: Rect::new(5, 2, 10, 2),
        hits: &mut hits,
    };
    let slider = ChromeHit::Status(StatusControl::ZoomSlider);
    assert_eq!(h.register(2, 9, slider.clone()), Rect::new(5, 2, 4, 2));
    assert_eq!(
        h.register(9, 20, ChromeHit::ToolbarModeToggle),
        Rect::new(9, 2, 6, 2)
    );
    h.register(15, 15, ChromeHit::Title);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits.hit_ref(8, 3), Some(&slider));
    assert_eq!(hits.hit_ref(9, 2), Some(&ChromeHit::ToolbarModeToggle));
    assert_eq!(hits.hit_ref(15, 2), None);
    let area = Rect::new(0, 0, 120, 12);
    assert_eq!(
        PixelOverlayRect::place(area, Rect::new(113, 11, 6, 1), 24, 10).rect,
        Rect::new(96, 1, 24, 10)
    );
    assert_eq!(
        PixelOverlayRect::place(area, Rect::new(2, 1, 3, 1), 24, 10).rect,
        Rect::new(2, 2, 24, 10)
    );
}

#[test]
fn semantic_colors_keep_translucency_and_paper_polarity() {
    let mut t = editorial_dark();
    t.accent = Color::Rgb(1, 2, 3);
    let p = StudioPalette::from_semantic(&SemanticStyles::new(t), false);
    assert_eq!(p.accent, [1, 2, 3, 255]);
    assert_eq!(p.accent_soft, [1, 2, 3, 41]);
    assert_eq!(p.paper_bg, LIGHT.paper_bg);
    assert_eq!(LIGHT.chrome_bg, [248, 250, 252, 255]);
    assert_eq!(StudioPalette::DARK.popover_bg, [24, 29, 40, 247]);
}

#[test]
fn opaque_alpha_and_single_pass_mask_coverage() {
    let mut data = [0; 12];
    let mut s = PixelSurface::new(&mut data, 3, 1);
    s.clear([255, 255, 255, 0]);
    s.blend_mask(0, 0, [0, 0, 0, 128], 255);
    s.blend_mask(1, 0, [0, 0, 0, 128], 128);
    assert_eq!(
        data,
        [127, 127, 127, 255, 191, 191, 191, 255, 255, 255, 255, 255]
    );
}

#[test]
fn glyphs_are_antialiased_clipped_and_color_bitmaps_keep_their_own_rgb() {
    let mut data = vec![255; 120 * 32 * 4];
    let mut fonts = FontSystem::new();
    let mut swash = SwashCache::new();
    let mut s = PixelSurface::new(&mut data, 120, 32);
    let mut ctx = DrawCtx {
        surf: &mut s,
        palette: &LIGHT,
        fonts: &mut fonts,
        swash: &mut swash,
    };
    let text = "한글 타이포그래피";
    assert!(ctx.measure_text(text, 20., Attrs::new()) > 64.);
    ctx.draw_text(text, [4., 0., 64., 32.], 20., [0, 0, 0, 128], Attrs::new());
    assert!(data
        .as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[0] > 127 && p[0] < 255));
    for (n, p) in data.as_chunks::<4>().0.iter().enumerate() {
        assert_eq!(p[3], 255);
        if !(4..68).contains(&(n % 120)) {
            assert_eq!(p, &[255; 4]);
        }
    }

    // Feed a known straight RGBA bitmap through the same SwashCache lookup.
    swash.image_cache.clear();
    for pass in 0..2 {
        data.fill(255);
        let mut surf = PixelSurface::new(&mut data, 120, 32);
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &LIGHT,
            fonts: &mut fonts,
            swash: &mut swash,
        };
        ctx.draw_text("A", [0., 0., 32., 32.], 20., [0, 0, 0, 255], Attrs::new());
        if pass == 0 {
            let glyph = swash.image_cache.values_mut().flatten().next().unwrap();
            glyph.content = SwashContent::Color;
            glyph.data =
                [240, 80, 0, 128].repeat((glyph.placement.width * glyph.placement.height) as usize);
        }
    }
    assert!(data.as_chunks::<4>().0.contains(&[247, 167, 127, 255]));
}

#[test]
#[cfg(windows)]
fn color_outline_keeps_premultiplied_edges_over_black() {
    let mut data = vec![0; 64 * 64 * 4];
    let mut surf = PixelSurface::new(&mut data, 64, 64);
    surf.clear([0; 4]);
    let mut swash = SwashCache::new();
    let mut ctx = DrawCtx {
        surf: &mut surf,
        palette: &LIGHT,
        fonts: &mut FontSystem::new(),
        swash: &mut swash,
    };
    ctx.draw_text(
        "😀",
        [10., 0., 52., 64.],
        32.,
        LIGHT.ink,
        Attrs::new().family(cosmic_text::Family::Name("Segoe UI Emoji")),
    );
    let bitmap = swash
        .image_cache
        .values()
        .flatten()
        .find(|img| img.content == SwashContent::Color)
        .unwrap();
    let edge = bitmap
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .find(|p| (50..180).contains(&p[3]) && p[0] > 40)
        .unwrap();
    assert!(data
        .as_chunks::<4>()
        .0
        .contains(&[edge[0], edge[1], edge[2], 255]));
}

#[test]
fn scrolled_input_reports_an_absolute_cursor_at_the_byte_caret() {
    let mut data = vec![255; 96 * 32 * 4];
    let mut surf = PixelSurface::new(&mut data, 96, 32);
    let mut editor = Editor::default();
    let mut ctx = DrawCtx {
        surf: &mut surf,
        palette: &LIGHT,
        fonts: &mut FontSystem::new(),
        swash: &mut SwashCache::new(),
    };
    let origin = Rect::new(40, 3, 12, 2);
    let field = Rect::new(42, 4, 6, 1);
    // A two-cell skip lands in the second half of 한. Editor::click rounds past it.
    for (prefix, col) in [("A한", 45), ("A한BC글", 46), ("A한BC글X", 47)] {
        editor.caret = prefix.len();
        assert_eq!(
            ctx.input_strip(&mut editor, "A한BC글XY", field, origin, (8, 16), true),
            Some((col, 4))
        );
        assert_eq!(editor.cursor, Some((col, 4)));
    }
    assert!(data.as_chunks::<4>().0.iter().any(|p| p[0] < 255));
}

#[test]
fn every_icon_has_a_visible_compact_and_full_size_path() {
    use IconId::*;
    let icons: [IconId; 38] = [
        OpenFile,
        Undo,
        Redo,
        Save,
        Print,
        Search,
        Lock,
        Pin,
        ChevronDown,
        ChevronUp,
        More,
        Bold,
        Italic,
        Underline,
        Strike,
        TextColor,
        Highlight,
        AlignLeft,
        AlignCenter,
        AlignRight,
        Justify,
        LineSpacing,
        Table,
        AddComment,
        Files,
        Outline,
        Comments,
        Revisions,
        Notes,
        Bookmarks,
        Stats,
        Page,
        Web,
        Minus,
        Plus,
        FitWidth,
        Check,
        Close,
    ];
    for size in [12, 17] {
        for icon in icons {
            let mut data = vec![255; 24 * 24 * 4];
            let mut surf = PixelSurface::new(&mut data, 24, 24);
            draw_icon(&mut surf, icon, 2., 2., size as f32, LIGHT.ink);
            assert!(
                data.as_chunks::<4>().0.iter().any(|p| p[0] < 150),
                "{icon:?} {size}"
            );
            assert!(data.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        }
    }
}

fn screen(w: u16, h: u16, cell: (u16, u16)) -> PixelCompositor {
    let mut c = PixelCompositor::default();
    c.layout(
        &Layout::compute_pixel(w, h, true, true, false, None),
        cell,
        &LIGHT,
    );
    c
}

fn emit(c: &mut PixelCompositor, p: Protocol, cuts: &[Rect]) -> String {
    let mut out = Vec::new();
    let mut tracker = PixelLayerTracker::new();
    c.emit(&mut out, p, &mut tracker, cuts).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(tracker.was_kitty_used(), text.contains(KITTY));
    text
}

fn delete(id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
}

#[test]
fn overlay_can_paint_text_with_shared_fonts_and_swashes() {
    let mut c = screen(80, 24, (8, 16));
    let mut fonts = FontSystem::new();
    let mut swash = SwashCache::new();
    c.composite_overlay(Rect::new(5, 4, 12, 2), |surface| {
        let mut surf = surface;
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &LIGHT,
            fonts: &mut fonts,
            swash: &mut swash,
        };
        ctx.draw_text("Hello", [0., 0., 96., 32.], 16., LIGHT.ink, Attrs::new());
    });
    for id in [Ruler, Doc] {
        assert_ne!(c.region(id).present_rgba(), c.region(id).base_rgba);
    }
}

#[test]
fn stacked_overlays_clip_across_regions_and_restore_every_byte() {
    let mut c = screen(80, 24, (8, 16));
    let base = RegionId::ALL.map(|id| c.region(id).base_rgba.clone());
    for _ in 0..3 {
        let card = Rect::new(2, 3, 12, 4);
        c.composite_overlay(card, |mut s| {
            s.shadow([8., 8., 80., 48.], 6.);
            s.fill_rounded_rect([8., 8., 80., 48.], 6., LIGHT.popover_bg);
            s.stroke_rounded_rect([8., 8., 80., 48.], 6., 1., LIGHT.popover_border);
        });
        let first = c.region(Doc).present_rgba().to_vec();
        c.composite_overlay(Rect::new(5, 5, 4, 1), |mut s| {
            s.fill_circle(6., 6., 5., LIGHT.accent);
            s.draw_dashed_vline(24., 0., 16., LIGHT.ink);
            s.draw_line([1., 8.], [5., 8.], 1., LIGHT.muted);
        });
        assert_ne!(first, c.region(Doc).present_rgba());
        for id in RegionId::ALL {
            let r = c.region(id);
            assert_eq!(r.base_rgba, base[id as usize]);
            assert_eq!(r.present_rgba() != r.base_rgba, id != Status);
            assert!(r
                .present_rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[3] == 255));
        }
        assert_eq!(
            &c.region(Doc).present_rgba()[80 * 4..84 * 4],
            &base[Doc as usize][80 * 4..84 * 4]
        );
        c.reset_overlays();
        for id in RegionId::ALL {
            assert_eq!(c.region(id).present_rgba(), base[id as usize]);
        }
    }
}

#[test]
fn top_and_status_only_never_resend_document() {
    for p in PROTOCOLS {
        let mut c = screen(120, 36, (8, 16));
        emit(&mut c, p, &[]);
        assert_eq!(emit(&mut c, p, &[]), "");
        for id in [Top, Status] {
            let r = c.region_mut(id);
            let y = if id == Top { 32. } else { 0. };
            r.surface().fill_rect([4., y, 12., 20.], LIGHT.accent);
        }
        let frame = emit(&mut c, p, &[]);
        assert!(!frame.contains("\x1b[7;6H"));
        match p {
            Kitty => {
                assert_eq!(frame.matches(KITTY).count(), 2);
                for (row, id) in [(1, 15000), (35, 15600)] {
                    assert!(frame.contains(&format!("\x1b[{row};1H{KITTY}i={id},")));
                }
            }
            Sixel => {
                assert_eq!(frame.matches(DCS).count(), 2);
                for (row, h) in [(1, 60), (35, 30)] {
                    assert!(frame.contains(&format!("\x1b[{row};1H{DCS}960;{h}#")));
                }
            }
            _ => assert_eq!(frame.matches(OSC).count(), 2),
        }
        assert_eq!(emit(&mut c, p, &[]), "");
    }
}

#[test]
fn sixel_tail_is_cleared_before_local_aligned_strip_even_for_tail_only_changes() {
    for ch in [16, 18, 19, 20] {
        let mut c = screen(80, 24, (8, ch));
        emit(&mut c, Sixel, &[]);
        let r = c.region_mut(Status);
        assert_eq!(r.safe_height(ITerm2), u32::from(ch));
        let safe = compute_sixel_safe_pixel_height(1, ch);
        assert_eq!(r.safe_height(Sixel), safe);
        let last = r.base_rgba.len() - 4;
        r.base_rgba[last] = 0;
        let full = encode_sixel_rgba(&r.base_rgba, 640, u32::from(ch));
        assert!(full.starts_with(&format!("{DCS}640;{ch}#")));
        let frame = emit(&mut c, Sixel, &[]);
        let clear = "\x1b[24;1H\x1b[48;2;248;250;252m\x1b[80X\x1b[0m";
        assert_eq!(frame.starts_with(clear), ch % 6 != 0);
        assert!(frame.contains(&format!("\x1b[24;1H{DCS}640;{safe}#")));
        assert_eq!(emit(&mut c, Sixel, &[]), "");
    }
    let mut c = screen(120, 36, (8, 16));
    emit(&mut c, Sixel, &[]);
    c.region_mut(Doc).base_rgba[4 * 16 * 920 * 4] = 0;
    let frame = emit(&mut c, Sixel, &[]);
    assert!(frame.starts_with(&format!("\x1b[10;6H{DCS}920;48#")));
}

#[test]
fn kitty_deletes_changed_placements_even_when_band_count_is_unchanged() {
    let mut c = PixelCompositor::default();
    let mut l = Layout::compute_pixel(120, 36, true, true, true, None);
    c.layout(&l, (8, 16), &LIGHT);
    assert_eq!(
        RegionId::ALL.map(RegionId::kitty_base),
        [15000, 15200, 15400, 4300, 15600]
    );
    emit(&mut c, Kitty, &[]);
    assert_eq!(c.region(Left).placed_bands(), 8);
    l = Layout::compute_pixel(120, 36, false, false, false, None);
    c.layout(&l, (8, 16), &LIGHT);
    let frame = emit(&mut c, Kitty, &[]);
    for id in [15000, 15400, 15200, 15207, 4300, 4306] {
        assert!(frame.contains(&delete(id)));
    }
    assert!(!frame.contains(&delete(15600)));
    assert!(frame.contains(&format!("\x1b[1;1H{KITTY}i=15000,c=120,r=2,")));
    assert_eq!(c.region(Ruler).placed_bands(), 0);
    c.layout(
        &Layout::compute_pixel(120, 12, false, false, false, None),
        (8, 16),
        &LIGHT,
    );
    let shrink = emit(&mut c, Kitty, &[]);
    assert!(shrink.contains(&delete(4307)));
    assert!(shrink.contains(&delete(15207)));
    assert_eq!(c.region(Doc).placed_bands(), 3);
    c.layout(
        &Layout::compute_pixel(120, 12, false, false, false, None),
        (9, 19),
        &LIGHT,
    );
    assert!(emit(&mut c, Kitty, &[]).contains(&delete(4300)));
}

#[test]
fn kitty_moves_to_the_dirty_band_once_and_chains_its_chunks() {
    let mut c = screen(80, 24, (8, 16));
    emit(&mut c, Kitty, &[]);
    let data = &mut c.region_mut(Doc).base_rgba;
    let start = 4 * 16 * 76 * 8 * 4;
    let mut seed = 7u32;
    for px in data[start..2 * start].as_chunks_mut::<4>().0 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        px[..3].copy_from_slice(&seed.to_be_bytes()[..3]);
    }
    let frame = emit(&mut c, Kitty, &[]);
    // One image, the second band of the document, placed by a single CUP at its first row.
    assert_eq!(frame.matches(KITTY).count(), 1);
    assert!(frame.starts_with(&format!("\x1b[10;5H{KITTY}i=4301,c=76,r=4,")));
    assert_eq!(frame.matches("\x1b[").count(), 1);
    let chunks: Vec<_> = frame.split_terminator("\x1b\\").collect();
    assert!(chunks.len() > 1 && frame.ends_with("\x1b\\"));
    for (i, chunk) in chunks.iter().enumerate() {
        if i > 0 {
            assert!(chunk.starts_with("\x1b_Gq=2,m="));
        }
        let more = if i + 1 < chunks.len() { "m=1;" } else { "m=0;" };
        assert!(chunk.contains(more), "chunk {i}");
    }
    assert_eq!(emit(&mut c, Kitty, &[]), "");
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

fn check_iterm(frame: &str, rects: &[Rect], (cw, ch): (u16, u16)) {
    let mut images = 0;
    for r in rects {
        let mut y = r.y;
        while y < r.bottom() {
            let head = format!("\x1b[{};{}H{OSC}width={};height=", y + 1, r.x + 1, r.width);
            let (_, rest) = frame.split_once(&head).unwrap();
            let rows = rest.split_once(';').unwrap().0.parse::<u16>().unwrap();
            assert!(rows > 0 && rows <= r.bottom() - y);
            let (_, png) = rest.split_once(':').unwrap();
            assert_eq!(
                png_size(png),
                (
                    u32::from(r.width) * u32::from(cw),
                    u32::from(rows) * u32::from(ch)
                )
            );
            y += rows;
            images += 1;
        }
    }
    assert_eq!(frame.matches(OSC).count(), images);
}

#[test]
fn iterm_uses_independent_absolute_cups_and_full_png_heights() {
    for cell in [(8, 16), (9, 19), (10, 20)] {
        let mut c = screen(120, 36, cell);
        let frame = emit(&mut c, ITerm2, &[]);
        check_iterm(
            &frame,
            &[
                Rect::new(0, 0, 120, 4),
                Rect::new(0, 4, 5, 30),
                Rect::new(5, 4, 115, 2),
                Rect::new(5, 6, 115, 28),
                Rect::new(0, 34, 120, 2),
            ],
            cell,
        );
    }
}

#[test]
fn page_setup_cuts_all_five_regions_and_restores_every_placement() {
    let page = Rect::new(3, 0, 74, 24);
    let pieces = [
        Rect::new(0, 0, 3, 4),
        Rect::new(77, 0, 3, 4),
        Rect::new(0, 4, 3, 19),
        Rect::new(77, 4, 3, 1),
        Rect::new(77, 5, 3, 18),
        Rect::new(0, 23, 3, 1),
        Rect::new(77, 23, 3, 1),
    ];
    for p in PROTOCOLS {
        let mut c = screen(80, 24, (8, 16));
        let original = emit(&mut c, p, &[]);
        let frame = emit(&mut c, p, &[page]);
        assert_eq!(emit(&mut c, p, &[page]), "");
        match p {
            Kitty => {
                for id in RegionId::ALL {
                    assert!(frame.contains(&delete(id.kitty_base())));
                    assert_eq!(c.region(id).placed_bands(), 0);
                }
                assert_eq!(c.piece_count(), 7);
                for (n, r) in pieces.iter().enumerate() {
                    assert!(frame.contains(&format!(
                        "\x1b[{};{}H{KITTY}i={},c={},r={},",
                        r.y + 1,
                        r.x + 1,
                        14300 + n,
                        r.width,
                        r.height
                    )));
                }
            }
            Sixel => {
                assert_eq!(frame.matches(DCS).count(), 7);
                assert!(frame.contains("\x1b[5;78H\x1b[48;2;241;245;249m\x1b[3X\x1b[0m"));
                for r in pieces {
                    let h = compute_sixel_safe_pixel_height(r.height, 16);
                    assert!(frame.contains(&format!("\x1b[{};{}H{DCS}24;{h}#", r.y + 1, r.x + 1)));
                }
            }
            _ => check_iterm(&frame, &pieces, (8, 16)),
        }
        let close = emit(&mut c, p, &[]);
        assert!(close.ends_with(&original));
        assert_eq!(c.piece_count(), 0);
        if p == Kitty {
            for i in 14300..14307 {
                assert!(close.contains(&delete(i)));
            }
        } else {
            assert!(close.contains("\x1b[6;5H\x1b[76X"));
        }
        assert_eq!(emit(&mut c, p, &[]), "");
    }
}

#[test]
fn modal_move_reclaims_old_pieces_and_repaints_old_and_new_regions() {
    for p in PROTOCOLS {
        let mut c = screen(80, 24, (8, 16));
        emit(&mut c, p, &[]);
        emit(&mut c, p, &[Rect::new(3, 0, 74, 24)]);
        let cut = Rect::new(4, 5, 74, 18);
        let moved = emit(&mut c, p, &[cut]);
        if p == Kitty {
            assert_eq!(c.piece_count(), 1);
            for i in 14300..14307 {
                assert!(moved.contains(&delete(i)));
            }
            assert!(moved.contains(&format!("\x1b[6;79H{KITTY}i=14300,c=2,r=18,")));
            assert!(moved.contains(&format!("{KITTY}i=15400,")));
        } else {
            assert!(moved.contains("\x1b[1;1H\x1b[80X"));
            assert!(moved.contains("\x1b[6;79H"));
        }
        let restored = emit(&mut c, p, &[]);
        assert!(restored.contains("\x1b[6;5H"));
        assert!(!restored.contains("\x1b[1;1H"));
    }
}
