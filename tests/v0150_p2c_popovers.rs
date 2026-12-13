//! Exercise the pixel painters through the same public event paths as CanvasApp.
use bitefoundry_tui_chrome::{ContextMenuItem, ContextMenuState};
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::{FontSystem, SwashCache};
use crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton::Left, MouseEvent, MouseEventKind,
};
use docx_cli::canvas::{
    chrome_contract::{ChromeHit, OverflowEntry, RibbonCommand as Cmd, ZoomMode},
    layout::MarkupView,
    picker::{palette_matches, PalettePicker},
    pixel_popovers::*,
    pixel_ui::{DrawCtx, PixelSurface, StudioPalette},
    popover::{PopoverChoice as Pick, PopoverKind::*, PopoverOutcome::*, *},
};
use ratatui::layout::Rect;

const AREA: Rect = Rect::new(4, 3, 120, 36);
const ANCHOR: Rect = Rect::new(16, 5, 4, 1);
const CELL: (u16, u16) = (8, 16);

fn surface(
    area: Rect,
    cell: (u16, u16),
    palette: &StudioPalette,
    paint: impl FnOnce(&mut DrawCtx<'_>),
) -> Vec<u8> {
    let (w, h) = (
        u32::from(area.width * cell.0),
        u32::from(area.height * cell.1),
    );
    let mut bytes = vec![255; (w * h * 4) as usize];
    let mut surf = PixelSurface::new(&mut bytes, w, h);
    surf.clear(palette.desk_bg);
    let mut ctx = DrawCtx {
        surf: &mut surf,
        palette,
        fonts: &mut FontSystem::new(),
        swash: &mut SwashCache::new(),
    };
    paint(&mut ctx);
    bytes
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn hit(hits: &HitMap<ChromeHit>, target: ChromeHit) -> Rect {
    hits.find_rect(|h| *h == target)
        .unwrap_or_else(|| panic!("missing {target:?}"))
}

fn draw(ctx: &mut DrawCtx<'_>, pop: &mut Popover) -> (PopoverPaintResult, HitMap<ChromeHit>) {
    let r = plan_popover_rect(AREA, CELL, pop);
    let mut hits = HitMap::new();
    let result = paint_pixel_popover(ctx, AREA, CELL, r, pop, &mut hits);
    assert_eq!(result.rect, r);
    assert_eq!(pop.rect, r);
    assert_eq!(pop.editor.cursor, result.cursor);
    (result, hits)
}

#[test]
fn table_grid_boundaries_drag_keyboard_and_custom_inputs() {
    use MouseEventKind::*;
    for (w, h, cell) in [
        (120, 12, CELL),
        (70, 20, (9, 19)),
        (80, 24, CELL),
        (120, 36, (9, 19)),
        (160, 45, CELL),
    ] {
        let area = Rect::new(2, 3, w, h);
        let anchor = Rect::new(area.right() - 4, area.bottom() - 1, 3, 1);
        let mut pop = Popover::new(anchor, PopoverKind::table());
        let r = plan_popover_rect(area, cell, &pop);
        assert_eq!(r.bottom(), anchor.y);
        assert_eq!(r.height, 10);
        assert_eq!(r.right(), area.right());
        let mut hits = HitMap::new();
        surface(r, cell, &StudioPalette::LIGHT, |ctx| {
            let result = paint_pixel_popover(ctx, r, cell, r, &mut pop, &mut hits);
            assert_eq!(result.cursor, None);
            assert_eq!(hits.len(), 80);
            for n in 0..80 {
                let target = ChromeHit::PopoverItem(n);
                let tile = hit(&hits, target.clone());
                assert_eq!(tile.y, r.y + 1 + n as u16 / 10);
                assert_eq!(tile.height, 1);
                assert!((2..=3).contains(&tile.width));
                if w < 100 || h < 18 {
                    assert_eq!(tile.width, 2);
                }
                if n % 10 != 9 {
                    assert_eq!(tile.right(), hit(&hits, ChromeHit::PopoverItem(n + 1)).x);
                }
                for x in [tile.x, tile.right() - 1] {
                    assert_eq!(hits.hit_ref(x, tile.y), Some(&target));
                    assert_eq!(pop.handle_mouse(mouse(Down(Left), x, tile.y)), Pending);
                    assert_eq!(
                        pop.handle_mouse(mouse(Up(Left), x, tile.y)),
                        Selected(Pick::InsertTable {
                            rows: n / 10 + 1,
                            cols: n % 10 + 1
                        })
                    );
                }
            }
            let a = hit(&hits, ChromeHit::PopoverItem(23));
            let b = hit(&hits, ChromeHit::PopoverItem(32));
            pop.handle_mouse(mouse(Down(Left), a.x, a.y));
            pop.handle_mouse(mouse(Drag(Left), b.x, b.y));
            hits.clear();
            let result = paint_pixel_popover(ctx, r, cell, r, &mut pop, &mut hits);
            assert_eq!(result.visible_labels[0], "3 × 4 Table");
            assert_eq!(
                pop.handle_mouse(mouse(Up(Left), b.x, b.y)),
                Selected(Pick::InsertTable { rows: 4, cols: 3 })
            );
            pop.handle_key(key(KeyCode::Up));
            pop.handle_key(key(KeyCode::Right));
            assert_eq!(
                pop.handle_key(key(KeyCode::Enter)),
                Selected(Pick::InsertTable { rows: 3, cols: 4 })
            );
            pop.handle_key(key(KeyCode::Tab));
            pop.handle_paste("12");
            let cols = paint_pixel_popover(ctx, r, cell, r, &mut pop, &mut hits)
                .cursor
                .unwrap();
            assert_eq!(cols, (r.x + 7, r.bottom() - 1));
            pop.handle_key(key(KeyCode::Tab));
            pop.handle_paste("9");
            let rows = paint_pixel_popover(ctx, r, cell, r, &mut pop, &mut hits)
                .cursor
                .unwrap();
            assert!(rows.0 > cols.0);
            assert_eq!(pop.handle_mouse(mouse(Down(Left), cols.0, cols.1)), Pending);
            assert_eq!(pop.editor.caret, 2);
            pop.handle_mouse(mouse(Down(Left), rows.0, rows.1));
            assert_eq!(pop.editor.caret, 1);
            assert_eq!(
                pop.handle_mouse(mouse(Down(Left), r.right() - 3, rows.1)),
                Selected(Pick::InsertTable { rows: 9, cols: 12 })
            );
        });
    }
}

#[test]
fn menu_scroll_disabled_and_close_use_original_indices() {
    let entries = (0..40)
        .map(|i| OverflowEntry {
            command: Cmd::Save,
            label: format!("Save {i}"),
            shortcut: Some("Ctrl+S".into()),
            active: i == 39,
            enabled: i != 38,
            has_dropdown: false,
            group: if i < 39 { "Document" } else { "Output" },
        })
        .collect();
    let mut pop = Popover::new(
        ANCHOR,
        Menu {
            title: "File".into(),
            entries,
            selected: 39,
            scroll: 0,
        },
    );
    surface(AREA, CELL, &StudioPalette::DARK, |ctx| {
        let (result, hits) = draw(ctx, &mut pop);
        assert!(result
            .visible_labels
            .iter()
            .any(|label| label.contains("Save 39")));
        assert!(hits
            .find_rect(|h| *h == ChromeHit::PopoverItem(0))
            .is_none());
        let disabled = hit(&hits, ChromeHit::PopoverItem(38));
        let enabled = hit(&hits, ChromeHit::PopoverItem(39));
        let down = MouseEventKind::Down(Left);
        assert_eq!(
            pop.handle_mouse(mouse(down, disabled.x, disabled.y)),
            Pending
        );
        assert_eq!(
            pop.handle_mouse(mouse(down, enabled.x, enabled.y)),
            Selected(Pick::Command(Cmd::Save))
        );
        assert_eq!(
            pop.handle_mouse(mouse(down, pop.rect.right() - 2, pop.rect.y)),
            Cancelled
        );
    });
}

#[test]
fn custom_values_and_gallery_actions() {
    let color = ColorSwatch {
        target: ColorTarget::Text,
        current_hex: Some("000000".into()),
        recent: vec![],
        custom_hex: String::new(),
        selected: 0,
    };
    surface(AREA, CELL, &StudioPalette::LIGHT, |ctx| {
        for (kind, value, pick) in [
            (
                FontSize {
                    current_half_pt: Some(24),
                    custom: String::new(),
                    selected: 0,
                },
                "12.5",
                Pick::FontSize(25),
            ),
            (
                ZoomMenu {
                    mode: ZoomMode::FitPage,
                    current_pct: 125,
                    custom: String::new(),
                    selected: 0,
                },
                "135",
                Pick::Zoom(ZoomMode::Manual(135)),
            ),
            (
                color.clone(),
                "#123456",
                Pick::Color(ColorTarget::Text, Ink::Rgb("123456".into())),
            ),
        ] {
            let mut pop = Popover::new(ANCHOR, kind);
            assert_eq!(draw(ctx, &mut pop).0.cursor, None);
            pop.handle_key(key(KeyCode::Tab));
            let (x, y) = draw(ctx, &mut pop).0.cursor.unwrap();
            pop.handle_paste(value);
            assert_eq!(
                draw(ctx, &mut pop).0.cursor,
                Some((x + value.len() as u16, y))
            );
            pop.handle_mouse(mouse(MouseEventKind::Down(Left), x + 1, y));
            assert_eq!(pop.editor.caret, 1);
            assert_eq!(
                pop.handle_mouse(mouse(MouseEventKind::Down(Left), pop.rect.right() - 4, y)),
                Selected(pick)
            );
            pop.handle_key(key(KeyCode::Tab));
            assert_eq!(draw(ctx, &mut pop).0.cursor, None);
        }
        let mut pop = Popover::new(ANCHOR, color);
        let (result, hits) = draw(ctx, &mut pop);
        assert_eq!(hits.len(), 32);
        for (dx, ink) in [(3, Ink::Auto), (9, Ink::Clear)] {
            assert_eq!(
                pop.handle_mouse(mouse(
                    MouseEventKind::Down(Left),
                    result.rect.x + dx,
                    result.rect.bottom() - 1
                )),
                Selected(Pick::Color(ColorTarget::Text, ink))
            );
        }
        for (kind, n, pick) in [
            (
                HighlightSwatch {
                    current: Some("yellow".into()),
                    selected: 0,
                },
                0,
                Pick::Highlight(docx_cli::canvas::layout::HIGHLIGHTS[0].0.into()),
            ),
            (
                UnderlineStyle {
                    current: Some("wave".into()),
                    selected: 0,
                },
                4,
                Pick::Underline("wave".into()),
            ),
            (
                ListGallery {
                    current: None,
                    selected: 0,
                },
                11,
                Pick::Command(Cmd::RestartList),
            ),
            (
                MarkupMenu {
                    current: MarkupView::Simple,
                    selected: 0,
                },
                1,
                Pick::Markup(MarkupView::All),
            ),
            (QuickMenu::Orientation.menu(), 1, Pick::Landscape(true)),
        ] {
            let mut pop = Popover::new(ANCHOR, kind);
            let (_, hits) = draw(ctx, &mut pop);
            let t = hit(&hits, ChromeHit::PopoverItem(n));
            assert_eq!(
                pop.handle_mouse(mouse(MouseEventKind::Down(Left), t.x, t.y)),
                Selected(pick)
            );
        }
    });
}

#[test]
fn font_families_are_shaped_and_search_uses_absolute_ime_cells() {
    surface(AREA, CELL, &StudioPalette::LIGHT, |ctx| {
        let names = docx_cli::canvas::picker::font_families(ctx.fonts.db());
        let name = names
            .iter()
            .find(|s| {
                matches!(
                    s.as_str(),
                    "Consolas" | "DejaVu Serif" | "Georgia" | "Menlo"
                )
            })
            .unwrap_or(&names[0])
            .clone();
        let mut pop = Popover::new(
            ANCHOR,
            Font {
                query: String::new(),
                target: FontTarget::Both,
                recent: vec![name.clone()],
                installed: vec![name.clone()],
                current: Some(name.clone()),
                selected: 0,
                scroll: 0,
            },
        );
        let (result, hits) = draw(ctx, &mut pop);
        assert_eq!(hits.len(), 1);
        assert!(ctx.swash.image_cache.keys().any(|k| ctx
            .fonts
            .db()
            .face(k.font_id)
            .is_some_and(|face| face.families.iter().any(|(family, _)| family == &name))));
        let (x, y) = result.cursor.unwrap();
        assert_eq!((x, y), (pop.rect.x + 4, pop.rect.y + 1));
        pop.handle_mouse(mouse(
            MouseEventKind::Down(Left),
            pop.rect.x + 20,
            pop.rect.y + 2,
        ));
        assert!(matches!(
            pop.kind,
            Font {
                target: FontTarget::EastAsia,
                ..
            }
        ));
        pop.handle_paste("가Z");
        pop.handle_mouse(mouse(MouseEventKind::Down(Left), x + 2, y));
        for code in [
            KeyCode::F(2),
            KeyCode::Char('g'),
            KeyCode::Char('k'),
            KeyCode::Char('s'),
        ] {
            pop.handle_key(key(code));
        }
        assert!(pop.editor.composing());
        assert_eq!(draw(ctx, &mut pop).0.cursor, Some((x + 4, y)));
        assert!(matches!(&pop.kind,Font{query,..} if query=="가한Z"));
        pop.handle_paste(&"a".repeat(80));
        let (frame, hits) = draw(ctx, &mut pop);
        assert!(hits.is_empty());
        assert_eq!(frame.cursor, Some((frame.rect.right() - 2, y)));
        pop.handle_mouse(mouse(MouseEventKind::Down(Left), frame.rect.right() - 3, y));
        assert_eq!(pop.editor.caret, "가한".len() + 79);
    });
}

#[test]
fn styles_tabs_search_and_footer_actions() {
    let style = StyleGalleryItem {
        character: false,
        id: "Heading1".into(),
        name: "Heading 1".into(),
        heading_level: Some(1),
    };
    let mut pop = Popover::new(
        ANCHOR,
        Styles {
            tab: StyleGalleryTab::Paragraph,
            query: "Head".into(),
            entries: vec![style.clone()],
            selected: 0,
            scroll: 0,
        },
    );
    surface(AREA, CELL, &StudioPalette::DARK, |ctx| {
        let (frame, hits) = draw(ctx, &mut pop);
        let r = frame.rect;
        assert_eq!(frame.cursor, Some((r.x + 8, r.y + 1)));
        assert_eq!(hits.len(), 1);
        for (dx, pick) in [
            (5, Pick::Command(Cmd::NewStyle)),
            (18, Pick::EditStyle(style)),
            (32, Pick::Command(Cmd::Defaults)),
        ] {
            assert_eq!(
                pop.handle_mouse(mouse(MouseEventKind::Down(Left), r.x + dx, r.bottom() - 1)),
                Selected(pick)
            );
        }
        pop.handle_mouse(mouse(MouseEventKind::Down(Left), r.x + 25, r.y + 2));
        assert!(draw(ctx, &mut pop).1.is_empty());
        assert!(matches!(
            pop.kind,
            Styles {
                tab: StyleGalleryTab::Character,
                ..
            }
        ));
    });
}

#[test]
fn find_and_replace_preserve_preedit_clicks_and_scrolled_caret() {
    let mut bar = FindBar::default();
    let mut hits = HitMap::new();
    let doc = Rect::new(9, 8, 76, 18);
    let mut underline = None;
    let pixels = surface(AREA, CELL, &StudioPalette::LIGHT, |ctx| {
        let first = paint_pixel_find_bar(ctx, AREA, CELL, doc, &mut bar, &mut hits);
        assert_eq!(first.rect.right(), doc.right());
        assert_eq!(first.rect.y, doc.y);
        assert_eq!(first.rect.height, 1);
        let field = hit(&hits, ChromeHit::FindControl("find"));
        bar.handle_paste(&"a".repeat(50));
        assert_eq!(
            paint_pixel_find_bar(ctx, AREA, CELL, doc, &mut bar, &mut hits).cursor,
            Some((field.right() - 1, field.y))
        );
        bar.click("find", field.right() - 2, field.y);
        assert_eq!(bar.editor.caret, 49);
        bar.click("more", 0, 0);
        bar.handle_paste("가Z");
        hits.clear();
        let frame = paint_pixel_find_bar(ctx, AREA, CELL, doc, &mut bar, &mut hits);
        assert_eq!(frame.rect.height, 2);
        for name in [
            "find", "with", "prev", "next", "case", "word", "more", "close", "replace", "all",
        ] {
            let r = hit(&hits, ChromeHit::FindControl(name));
            assert_eq!(r.intersection(frame.rect), r);
            assert_eq!(hits.hit_ref(r.x, r.y), Some(&ChromeHit::FindControl(name)));
        }
        let replace = hit(&hits, ChromeHit::FindControl("with"));
        bar.click("with", replace.x + 2, replace.y);
        for code in [
            KeyCode::F(2),
            KeyCode::Char('g'),
            KeyCode::Char('k'),
            KeyCode::Char('s'),
        ] {
            bar.handle_key(key(code));
        }
        let frame = paint_pixel_find_bar(ctx, AREA, CELL, doc, &mut bar, &mut hits);
        assert_eq!(bar.replacement, "가한Z");
        assert!(bar.editor.composing());
        assert_eq!(frame.cursor, Some((replace.x + 4, replace.y)));
        assert_eq!(frame.cursor, bar.editor.cursor);
        underline = Some((
            (replace.x + 2 - AREA.x) * CELL.0,
            (replace.y + 1 - AREA.y) * CELL.1 - 1,
        ));
    });
    let (x, y) = underline.unwrap();
    let offset = (usize::from(y) * usize::from(AREA.width * CELL.0) + usize::from(x)) * 4;
    assert_eq!(&pixels[offset..offset + 4], &StudioPalette::LIGHT.accent);
}

#[test]
fn context_menu_skips_separators_and_disabled_rows_without_renumbering() {
    let menu = ContextMenuState::new(
        "Selection",
        (122, 38),
        vec![
            ContextMenuItem::new("Copy", Some("Ctrl+C")),
            ContextMenuItem::separator(),
            ContextMenuItem::new("Cut", None).with_enabled(false),
            ContextMenuItem::new("Paste", Some("Ctrl+V")),
        ],
    );
    let rect = plan_context_menu_rect(AREA, &menu);
    surface(rect, CELL, &StudioPalette::DARK, |ctx| {
        let result = paint_pixel_context_menu(ctx, rect, CELL, AREA, &menu);
        assert_eq!(result.rect, rect);
        assert_eq!(
            result.item_hits,
            menu.item_hit_rects(AREA)
                .into_iter()
                .filter(|(_, i)| menu.items[*i].enabled)
                .collect::<Vec<_>>()
        );
        assert_eq!(result.item_hits[1].1, 3);
    });
}

#[test]
fn palette_scrim_centered_filtered_indices_and_outside_dismissal() {
    let palette = StudioPalette::LIGHT;
    let pixels = surface(AREA, CELL, &palette, |ctx| {
        let result = paint_pixel_command_palette(ctx, AREA, CELL, &PalettePicker::default(), false);
        let r = result.card_rect;
        assert_eq!(r.width, 49);
        assert_eq!(r.x, AREA.x + (AREA.width - r.width) / 2);
        assert_eq!(r.y, AREA.y + (AREA.height - r.height) / 2);
        assert!(result.dismisses(AREA.x, AREA.y));
        assert!(!result.dismisses(r.x, r.y));
        let (x, y) = result.cursor;
        let mut picker = PalettePicker {
            query: "a".into(),
            selected: 0,
        };
        let matches = palette_matches(&picker.query);
        picker.selected = matches.len() - 1;
        let filtered = paint_pixel_command_palette(ctx, AREA, CELL, &picker, false);
        assert_eq!(filtered.cursor, (x + 1, y));
        assert!(filtered.item_hits[0].1 > 0);
        assert_eq!(filtered.item_hits.last().unwrap().1, picker.selected);
        for ((row, index), label) in filtered.item_hits.iter().zip(&filtered.visible_labels) {
            assert_eq!(label, matches[*index].title);
            assert_eq!(row.intersection(r), *row);
        }
        picker.query = "한글".into();
        assert_eq!(
            paint_pixel_command_palette(ctx, AREA, CELL, &picker, true).cursor,
            (x + 4, y)
        );
        picker.query = "x".repeat(80);
        assert_eq!(
            paint_pixel_command_palette(ctx, AREA, CELL, &picker, false).cursor,
            (r.right() - 2, y)
        );
    });
    assert!(pixels[0] < palette.desk_bg[0]);
    assert_eq!(pixels[3], 255);
    let small = Rect::new(8, 4, 38, 12);
    assert_eq!(plan_command_palette_rect(small, CELL), small);
}

#[test]
fn selection_minibar_avoids_overlays_and_toast_is_bottom_centered() {
    let mut mini = SelectionMiniBar::default();
    assert!(plan_minibar_rect(AREA, &mini, &[]).is_empty());
    mini.show(Rect::new(35, 20, 10, 2));
    let r = plan_minibar_rect(AREA, &mini, &[]);
    assert_eq!(r.bottom(), 20);
    assert!(plan_minibar_rect(AREA, &mini, &[r]).is_empty());
    let mut hits = HitMap::new();
    let mut toast = Rect::ZERO;
    let pixels = surface(AREA, CELL, &StudioPalette::LIGHT, |ctx| {
        assert_eq!(paint_pixel_minibar(ctx, AREA, CELL, r, &mut hits), r);
        for cmd in [
            Cmd::Bold,
            Cmd::Italic,
            Cmd::UnderlineStyle,
            Cmd::Strikethrough,
            Cmd::TextColor,
            Cmd::Highlight,
            Cmd::AddComment,
            Cmd::Copy,
            Cmd::Cut,
            Cmd::Paste,
        ] {
            let button = hit(&hits, ChromeHit::MiniBar(cmd));
            assert_eq!(r.intersection(button), button);
        }
        toast = paint_pixel_toast(ctx, AREA, CELL, AREA, "Saved");
        assert_eq!(toast, plan_toast_rect(AREA, "Saved"));
        assert_eq!(toast.bottom(), AREA.bottom() - 1);
        assert_eq!(toast.x, AREA.x + (AREA.width - toast.width) / 2);
    });
    assert!(pixels
        .as_chunks::<4>()
        .0
        .contains(&StudioPalette::LIGHT.ink));
}
