//! Pixel chrome contracts at the same cell boundaries used for pointer input.
use bitefoundry_docx::{TabAlign, TabStop};
use bitefoundry_media::compute_sixel_safe_pixel_height;
use bitefoundry_tui_mouse::{HitMap, HorizontalScrollbarGeom, ScrollbarGeom};
use cosmic_text::{FontSystem, SwashCache};
use docx_cli::canvas::{
    chrome_contract::{
        CanvasLayoutRects as Layout, CanvasProjection, ChromeHit as Hit, RailItem, RulerUnit,
    },
    picker::FileEntry,
    pixel_compositor::{PixelCompositor, RegionId},
    pixel_rail_ruler::*,
    pixel_ui::{DrawCtx, PixelSurface, Rgba, StudioPalette},
    rail::DrawerView,
    ribbon::RibbonSnapshot,
    ruler::{RulerMarker as Marker, RulerSnapshot},
};
use ratatui::layout::Rect;

const LIGHT: StudioPalette = StudioPalette::LIGHT;
const CELL: (u16, u16) = (8, 16);

fn render<T>(
    area: Rect,
    cell: (u16, u16),
    paint: impl FnOnce(&mut DrawCtx<'_>) -> T,
) -> (Vec<Rgba>, T) {
    let width = u32::from(area.width) * u32::from(cell.0);
    let height = u32::from(area.height) * u32::from(cell.1);
    let mut data = vec![255; (width * height * 4) as usize];
    let mut surf = PixelSurface::new(&mut data, width, height);
    let result = paint(&mut DrawCtx {
        surf: &mut surf,
        palette: &LIGHT,
        fonts: &mut FontSystem::new(),
        swash: &mut SwashCache::new(),
    });
    (data.as_chunks::<4>().0.to_vec(), result)
}

fn ruler(unit: RulerUnit) -> RulerSnapshot {
    let tabs = [
        TabAlign::Clear,
        TabAlign::Left,
        TabAlign::Center,
        TabAlign::Right,
        TabAlign::Decimal,
    ]
    .into_iter()
    .enumerate()
    .map(|(i, align)| TabStop {
        pos_twips: i as i32 * 480,
        align,
        leader: Default::default(),
    })
    .collect();
    RulerSnapshot {
        unit,
        active_tab_align: TabAlign::Decimal,
        page_left_doc_x: 0.,
        page_right_doc_x: 400.,
        text_left_doc_x: 48.,
        text_right_doc_x: 352.,
        first_line_px: 0.,
        left_indent_px: 0.,
        right_indent_px: 0.,
        tabs,
        is_paginated: true,
    }
}

#[test]
fn projected_bands_and_handles_share_physical_x_but_have_distinct_hits() {
    use Marker::*;
    for (w, h) in [(160, 45), (80, 24), (70, 20)] {
        let area = Layout::compute_pixel(w, h, true, true, false, None).ruler;
        let width = usize::from(area.width) * 8;
        let view = CanvasProjection::new([width as f64, 200.], [400., 500.], 1.125, [0.; 2]);
        let snap = ruler(RulerUnit::Cm);
        let safe = compute_sixel_safe_pixel_height(area.height, 16);
        let mut map = HitMap::new();
        let (pixels, hits) = render(area, CELL, |ctx| {
            paint_pixel_ruler(
                ctx,
                RulerInput {
                    area,
                    cell: CELL,
                    safe_height: safe,
                    snapshot: &snap,
                    view: &view,
                    preview: None,
                    hover: None,
                },
                &mut map,
            )
        });
        for row in area.y..area.bottom() {
            for col in 0..area.width {
                let expected = match col {
                    0..2 => Hit::RulerUnitToggle,
                    2..5 => Hit::RulerTabAlign,
                    _ => Hit::RulerTrack,
                };
                assert_eq!(map.hit_ref(area.x + col, row), Some(&expected));
                assert_eq!(hits.hit(area.x + col, row).unwrap().0, expected);
            }
        }
        let x = view.screen([48., 0.])[0] as usize;
        assert_eq!(pixels[x - 28], LIGHT.ruler_margin);
        assert_eq!(pixels[x + 24], LIGHT.ruler_active);
        assert!(pixels[(safe as usize - 1) * width..safe as usize * width]
            .iter()
            .all(|p| *p == LIGHT.hairline));
        assert_eq!(hits.markers.len(), 10);
        for marker in [
            FirstLineIndent,
            HangingIndent,
            LeftIndentBox,
            RightIndent,
            LeftMargin,
            RightMargin,
            TabStop(1),
            TabStop(2),
            TabStop(3),
            TabStop(4),
        ] {
            let row = if matches!(marker, FirstLineIndent | LeftMargin | RightMargin) {
                area.y
            } else {
                area.bottom() - 1
            };
            let col = hits.markers.iter().find(|m| m.1 == marker).unwrap().0 as u16;
            assert_eq!(
                hits.hit(area.x + col, row),
                Some((Hit::RulerTrack, Some(marker)))
            );
            let px = usize::from(col) * 8;
            let row_pixels = pixels
                .chunks_exact(width)
                .skip(usize::from(row - area.y) * 16)
                .take(16);
            assert!(
                row_pixels.flat_map(|line| &line[px..px + 8]).any(|p| {
                    if matches!(marker, TabStop(_)) {
                        p[2] > p[0].saturating_add(40)
                    } else {
                        *p == LIGHT.ruler_marker
                    }
                }),
                "{marker:?} at {w}x{h}"
            );
        }
        if area.height == 2 {
            let left = area.x + (x / 8) as u16;
            for (col, row, marker) in [
                (left, area.y, FirstLineIndent),
                (left, area.y + 1, HangingIndent),
                (left + 1, area.y + 1, LeftIndentBox),
                (left - 1, area.y, LeftMargin),
            ] {
                assert_eq!(hits.hit(col, row).unwrap().1, Some(marker));
            }
        }
    }
}

#[test]
fn scrolled_ruler_uses_preview_coordinates_and_paints_unit_ticks_and_readout() {
    let area = Rect::new(5, 4, 60, 2);
    let mut snap = ruler(RulerUnit::Inch);
    snap.tabs.clear();
    let view = CanvasProjection::new([480., 250.], [600., 500.], 1.25, [24., 0.]);
    let left = snap.marker_x(Marker::LeftMargin, &view);
    let drag = snap.drag(Marker::FirstLineIndent, left + 4., &view, false);
    let (screen_x, _) = drag.preview(&view, left + 64., true, false);
    let preview = Some(RulerDragPreview {
        marker: drag.marker,
        screen_x,
    });
    let paint = |preview| {
        render(area, CELL, |ctx| {
            paint_pixel_ruler(
                ctx,
                RulerInput {
                    area,
                    cell: CELL,
                    safe_height: 32,
                    snapshot: &snap,
                    view: &view,
                    preview,
                    hover: None,
                },
                &mut HitMap::new(),
            )
        })
    };
    let (pixels, _) = paint(None);
    let tick = |i: usize| {
        pixels
            .as_chunks::<480>()
            .0
            .iter()
            .filter(|line| line[left as usize + 15 * i] == LIGHT.ruler_tick)
            .count()
    };
    assert!(tick(8) > tick(4) && tick(4) > tick(1) && tick(1) > 0);
    let (pixels, hits) = paint(preview);
    let col = (screen_x / 8.) as u16;
    assert_eq!(
        hits.hit(area.x + col, area.y).unwrap().1,
        Some(Marker::FirstLineIndent)
    );
    assert_eq!(pixels[2 * 480 + usize::from(col) * 8 + 4], LIGHT.accent);
    let pill_x0 = screen_x as usize + 16;
    let pill_x1 = screen_x as usize + 64;
    let pill = &pixels[16 * 480 + pill_x0..16 * 480 + pill_x1];
    assert!(pill.contains(&LIGHT.accent));
    assert!(
        (13..21).any(|y| pixels[y * 480 + pill_x0..y * 480 + pill_x1]
            .iter()
            .any(|p| p[0] > 80))
    );
}

#[test]
fn rail_icons_and_badges_fit_regular_and_compact_cells_and_tooltip_is_an_overlay() {
    use RailItem::*;
    let snap = RibbonSnapshot {
        active_rail: Some(Outline),
        unread_comments: 2,
        unread_revisions: 12,
        ..Default::default()
    };
    for (w, h) in [(160, 45), (120, 36), (80, 24), (70, 20), (120, 12)] {
        let l = Layout::compute_pixel(w, h, true, true, false, None);
        let rail = l.rail;
        let mut hits = HitMap::new();
        let (pixels, tip) = render(rail, CELL, |ctx| {
            paint_pixel_rail(
                ctx,
                RailInput {
                    layout: &l,
                    cell: CELL,
                    safe_height: compute_sixel_safe_pixel_height(rail.height, 16),
                    snapshot: &snap,
                    hover: Some(&Hit::Rail(Comments)),
                },
                &mut hits,
            )
        });
        let rows = if h == 12 { 1 } else { 2 };
        let width = usize::from(rail.width) * 8;
        assert_eq!(hits.len(), 7);
        for (i, item) in [Files, Outline, Comments, Revisions, Notes, Bookmarks, Stats]
            .into_iter()
            .enumerate()
        {
            let y = if item == Stats {
                rail.bottom() - rows
            } else {
                rail.y + i as u16 * rows
            };
            for row in y..y + rows {
                for col in rail.x..rail.right() {
                    assert_eq!(hits.hit_ref(col, row), Some(&Hit::Rail(item)));
                }
            }
            let start = usize::from(y - rail.y) * 16 * width;
            let slot = &pixels[start..start + usize::from(rows) * 16 * width];
            assert!(
                slot.chunks_exact(width)
                    .any(|line| line[width / 4..width * 3 / 4].iter().any(|p| p[0] < 185)),
                "{item:?}"
            );
            match item {
                Comments => assert!(slot.contains(&LIGHT.badge_blue)),
                Revisions => assert!(slot.contains(&LIGHT.badge_amber)),
                Outline => assert!(slot.chunks_exact(width).any(|line| line[0] == LIGHT.accent)),
                _ => {}
            }
        }
        let tip = tip.unwrap();
        assert_eq!(tip.label, "Comments (Alt+C)");
        let mut compositor = PixelCompositor::default();
        compositor.layout(&l, CELL, &LIGHT);
        compositor.composite_overlay(tip.area, |surface| {
            let mut surf = surface;
            paint_rail_tooltip(
                &mut DrawCtx {
                    surf: &mut surf,
                    palette: &LIGHT,
                    fonts: &mut FontSystem::new(),
                    swash: &mut SwashCache::new(),
                },
                &tip,
            );
        });
        let doc = compositor.region(RegionId::Doc);
        assert!(doc.present_rgba().as_chunks::<4>().0.contains(&LIGHT.ink));
        assert!(!doc.base_rgba.as_chunks::<4>().0.contains(&LIGHT.ink));
    }
}

#[test]
fn docked_and_overlay_drawers_keep_absolute_cursor_wrapped_actions_and_item_indices() {
    let labels: Vec<_> = (0..48).map(|i| format!("Item {i}")).collect();
    for (w, h) in [(120, 36), (80, 24), (120, 12)] {
        let l = Layout::compute_pixel(w, h, true, true, true, None);
        let d = l.drawer;
        let mut hits = HitMap::new();
        let view = DrawerView {
            title: "Comments",
            query: Some("A한B"),
            items: &labels,
            offset: 6,
            actions: &["New comment", "Resolve thread"],
            selected: Some(7),
            dragging: true,
            ..Default::default()
        };
        let safe_height = compute_sixel_safe_pixel_height(d.height, 16);
        let input = DrawerPaintInput {
            layout: &l,
            cell: CELL,
            safe_height,
            view: &view,
            files: &[],
            hover: Some(&Hit::DrawerItem(6)),
            composing: true,
        };
        let area = input.surface_area();
        let (pixels, result) = render(area, CELL, |ctx| {
            if !l.drawer_overlay {
                let tip = paint_pixel_rail(
                    ctx,
                    RailInput {
                        layout: &l,
                        cell: CELL,
                        safe_height,
                        snapshot: &RibbonSnapshot::default(),
                        hover: Some(&Hit::Rail(RailItem::Files)),
                    },
                    &mut hits,
                );
                assert!(tip.is_none());
            }
            paint_pixel_drawer(ctx, input, &mut hits)
        });
        assert_eq!(result.cursor, Some((d.x + 6, d.y + 1)));
        assert_eq!(hits.hit_ref(d.right() - 2, d.y), Some(&Hit::DrawerClose));
        for (i, label) in ["Search", "New comment", "Resolve thread"]
            .iter()
            .enumerate()
        {
            assert_eq!(
                hits.hit_ref(d.x + 1, d.y + i as u16 + 1),
                Some(&Hit::DrawerAction(label.to_string()))
            );
        }
        assert_eq!(result.offset, 6);
        assert_eq!(
            result.visible_items,
            labels[6..6 + usize::from(d.height - 4)]
        );
        for i in 0..d.height - 4 {
            assert_eq!(
                hits.hit_ref(d.x + 2, d.y + 4 + i),
                Some(&Hit::DrawerItem(6 + i as usize))
            );
        }
        let width = usize::from(area.width) * 8;
        let x = usize::from(d.x - area.x) * 8;
        let y = usize::from(d.y - area.y) * 16;
        let sample = |row: usize| pixels[(y + row * 16 + 8) * width + x + 5];
        assert_ne!(sample(4), sample(5));
        assert_ne!(sample(5), sample(6));
        if l.drawer_overlay {
            assert_eq!(d.x, l.rail.right());
            assert_ne!(hits.hit_ref(d.right() - 1, d.y), Some(&Hit::DrawerDivider));
            assert_ne!(pixels[(y + 40) * width + x - 2], [255; 4], "left shadow");
            assert_ne!(
                pixels[(y + 40) * width + x + usize::from(d.width) * 8 + 2],
                [255; 4],
                "right shadow"
            );
        } else {
            for row in d.y..d.bottom() {
                assert_eq!(hits.hit_ref(d.right() - 1, row), Some(&Hit::DrawerDivider));
            }
            assert_eq!(pixels[width * 2 - 1], LIGHT.accent);
            assert_eq!(pixels[width * 2 - 2], LIGHT.chrome_drawer);
        }
    }
}

#[test]
fn long_search_scrolls_to_a_whole_glyph_and_empty_action_remains_clickable() {
    let l = Layout::compute_pixel(120, 36, true, true, true, None);
    let d = l.drawer;
    let mut hits = HitMap::new();
    let query = "한".repeat(30);
    let view = DrawerView {
        title: "Files",
        query: Some(&query),
        empty_message: "No matches",
        empty_action: Some("Browse"),
        ..Default::default()
    };
    let input = DrawerPaintInput {
        layout: &l,
        cell: CELL,
        safe_height: u32::from(d.height) * 16,
        view: &view,
        files: &[],
        hover: None,
        composing: true,
    };
    let area = input.surface_area();
    let (pixels, r) = render(area, CELL, |ctx| paint_pixel_drawer(ctx, input, &mut hits));
    // 24 columns less divider, search icon (2) and right padding (1) leaves
    // 20 cells. Nine two-cell glyphs fit with room for the caret.
    assert_eq!(r.cursor, Some((d.x + 2 + 18, d.y + 1)));
    assert!(r.visible_items.is_empty());
    assert_eq!(
        hits.hit_ref(d.x, d.y + 3),
        Some(&Hit::DrawerAction("Browse".into()))
    );
    let underline = 30 * usize::from(area.width) * 8 + usize::from(d.x + 18) * 8;
    assert!(pixels[underline..underline + 16]
        .iter()
        .all(|p| *p == LIGHT.accent));
}

#[test]
fn file_cards_scroll_selection_and_use_the_same_index_on_both_lines() {
    let l = Layout::compute_pixel(120, 12, true, true, true, None);
    let file = FileEntry {
        name: "A".into(),
        path: "a.docx".into(),
        is_dir: false,
        subtitle: Some("Title".into()),
        snippet: Some("Match".into()),
    };
    let labels = vec![file.name.clone(); 12];
    let files = vec![&file; labels.len()];
    let mut hits = HitMap::new();
    let view = DrawerView {
        title: "Files",
        items: &labels,
        selected: Some(11),
        ..Default::default()
    };
    let input = DrawerPaintInput {
        layout: &l,
        cell: CELL,
        safe_height: 144,
        view: &view,
        files: &files,
        hover: None,
        composing: false,
    };
    let area = input.surface_area();
    let (pixels, result) = render(area, CELL, |ctx| paint_pixel_drawer(ctx, input, &mut hits));
    assert_eq!(result.cursor, None);
    assert_eq!(result.offset, 8);
    assert_eq!(result.visible_items.len(), 4);
    for y in l.drawer.bottom() - 2..l.drawer.bottom() {
        assert_eq!(hits.hit_ref(l.drawer.x + 1, y), Some(&Hit::DrawerItem(11)));
    }
    let detail = usize::from(l.drawer.y + 2 - area.y) * 16;
    assert!(pixels
        .chunks_exact(usize::from(area.width) * 8)
        .skip(detail)
        .take(16)
        .flatten()
        .any(|p| p[0] < 180));
}

#[test]
fn scroll_thumbs_use_absolute_geometry_only_on_scrollable_axes_and_stay_above_sixel_tail() {
    let l = Layout::compute_pixel(120, 36, true, true, true, None);
    let cell = (9, 19);
    let width = usize::from(l.doc.width) * 9;
    let safe = compute_sixel_safe_pixel_height(l.doc.height, 19);
    let bottom = safe as usize;
    assert!(bottom < usize::from(l.doc.height) * 19);
    let v = ScrollbarGeom::new(l.v_scroll, 300, 100, 200);
    let h = HorizontalScrollbarGeom::new(l.h_scroll, 400, 100, 100);
    let paint = |vertical, horizontal, hover, drag| {
        render(l.doc, cell, |ctx| {
            paint_overlay_scrollbars(
                ctx,
                OverlayScrollInput {
                    doc: l.doc,
                    cell,
                    safe_height: safe,
                    v_geom: if vertical {
                        v
                    } else {
                        ScrollbarGeom::new(l.v_scroll, 100, 100, 0)
                    },
                    h_geom: if horizontal {
                        h
                    } else {
                        HorizontalScrollbarGeom::new(l.h_scroll, 80, 100, 0)
                    },
                    hover,
                    drag,
                },
            );
        })
        .0
    };
    assert!(paint(false, false, None, None)
        .iter()
        .all(|p| *p == [255; 4]));
    let y = usize::from(v.thumb_top - l.doc.y) * 19;
    let x = usize::from(h.thumb_left - l.doc.x) * 9;
    let vertical = paint(true, false, None, None);
    let horizontal = paint(false, true, None, None);
    let active = paint(true, true, Some(&Hit::VScroll), Some(&Hit::HScroll));
    let vi = (y + 6) * width + width - 4;
    let hi = (bottom - 4) * width + x + 6;
    assert_eq!(vertical[hi], [255; 4]);
    assert_eq!(horizontal[vi], [255; 4]);
    assert!(active[vi][0] < vertical[vi][0] && vertical[vi][0] < 255);
    assert!(active[hi][0] < horizontal[hi][0] && horizontal[hi][0] < 255);
    assert!(active[bottom * width..].iter().all(|p| *p == [255; 4]));
    for (i, p) in active.iter().enumerate().filter(|(_, p)| **p != [255; 4]) {
        let (col, row) = (i % width, i / width);
        assert!(
            p[3] == 255
                && ((row >= y && col >= width - 9)
                    || (row >= bottom - 9 && (x..x + usize::from(h.thumb_len) * 9).contains(&col)))
        );
    }
}
