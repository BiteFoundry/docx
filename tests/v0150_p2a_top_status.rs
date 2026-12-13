//! Exercise the P2a painters on real compositor surfaces and absolute terminal hits.
use bitefoundry_media::TerminalImageProtocol::{self as Protocol, Kitty, Sixel};
use bitefoundry_tui_mouse::HitMap;
use cosmic_text::{FontSystem, SwashCache};
use crossterm::event::{KeyCode, KeyEvent};
use docx_cli::canvas::{
    chrome_contract::{
        CanvasLayoutRects as Layout, ChromeHit as Hit,
        RibbonCommand::{self as Cmd, *},
        RibbonTab as Tab, StatusControl as S,
        ToolbarMode::{self, Compact, FullRibbon},
    },
    dialog::Editor,
    layout::HIGHLIGHTS,
    pixel_compositor::{
        PixelCompositor,
        RegionId::{self, Status, Top},
    },
    pixel_top_status::*,
    pixel_ui::{DrawCtx, Rgba, StudioPalette},
    ribbon::{command_meta, FocusContext as Focus, RibbonSnapshot, RibbonState, TriState},
};
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

const SIZES: [(u16, u16); 5] = [(160, 45), (120, 36), (80, 24), (70, 20), (120, 12)];
const LIGHT: StudioPalette = StudioPalette::LIGHT;

struct Studio {
    fonts: FontSystem,
    cache: SwashCache,
    comp: PixelCompositor,
    hits: HitMap<Hit>,
    snap: RibbonSnapshot,
    state: RibbonState,
    mode: ToolbarMode,
    cell: (u16, u16),
    palette: StudioPalette,
    protocol: Protocol,
}

impl Studio {
    fn new() -> Self {
        Self {
            fonts: FontSystem::new(),
            cache: SwashCache::new(),
            comp: PixelCompositor::default(),
            hits: HitMap::new(),
            snap: RibbonSnapshot::default(),
            state: RibbonState::default(),
            mode: Compact,
            cell: (8, 16),
            palette: LIGHT,
            protocol: Kitty,
        }
    }

    fn draw(
        &mut self,
        (w, h): (u16, u16),
        hover: Option<&Hit>,
        prompt: Option<StatusPrompt>,
        alert: Option<&str>,
    ) -> TopStatusSummary {
        self.hits.clear();
        let layout = Layout::compute_pixel(w, h, self.state.expanded, true, false, None);
        self.comp.layout(&layout, self.cell, &self.palette);
        let top = self.comp.region_mut(Top);
        let safe_height = top.safe_height(self.protocol);
        let mut surf = top.surface();
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &self.palette,
            fonts: &mut self.fonts,
            swash: &mut self.cache,
        };
        let top = paint_top(
            &mut ctx,
            &mut self.hits,
            TopChromeInput {
                layout,
                cell: self.cell,
                safe_height,
                snapshot: &self.snap,
                state: &self.state,
                mode: self.mode,
                hover,
            },
        );
        let status = self.comp.region_mut(Status);
        let safe_height = status.safe_height(self.protocol);
        let mut surf = status.surface();
        let mut ctx = DrawCtx {
            surf: &mut surf,
            palette: &self.palette,
            fonts: &mut self.fonts,
            swash: &mut self.cache,
        };
        let status = paint_status(
            &mut ctx,
            &mut self.hits,
            StatusBarInput {
                area: layout.status,
                cell: self.cell,
                safe_height,
                snapshot: &self.snap,
                hover,
                prompt,
                alert,
            },
        );
        TopStatusSummary { top, status }
    }

    fn rect(&self, hit: Hit) -> Rect {
        self.hits
            .find_rect(|x| *x == hit)
            .unwrap_or_else(|| panic!("missing {hit:?}"))
    }

    fn has(&self, hit: Hit) -> bool {
        self.hits.find_rect(|x| *x == hit).is_some()
    }

    fn pixels(&self, id: RegionId, r: Rect) -> Vec<Rgba> {
        let region = self.comp.region(id);
        let (cw, ch) = (self.cell.0 as usize, self.cell.1 as usize);
        let mut pixels = vec![];
        for y in (r.y - region.rect.y) as usize * ch..(r.bottom() - region.rect.y) as usize * ch {
            let start = (y * region.rect.width as usize + r.x as usize) * cw * 4;
            let end = start + r.width as usize * cw * 4;
            pixels.extend_from_slice(region.base_rgba[start..end].as_chunks::<4>().0);
        }
        pixels
    }

    fn check_hits(&self) {
        for (i, (r, h)) in self.hits.entries().iter().enumerate() {
            assert!(
                self.hits.entries()[..i]
                    .iter()
                    .all(|(other, _)| other.intersection(*r).is_empty()),
                "{h:?}"
            );
            assert_eq!(self.hits.hit_ref(r.x, r.y), Some(h));
            assert_eq!(self.hits.hit_ref(r.right() - 1, r.bottom() - 1), Some(h));
            let id = if matches!(h, Hit::Status(_)) {
                Status
            } else {
                Top
            };
            assert_eq!(*r, self.comp.region(id).rect.intersection(*r));
            if let Hit::Button(cmd) = *h {
                if command_meta(cmd, false).has_dropdown {
                    let arrow = self.rect(Hit::SplitArrow(cmd));
                    assert_eq!(r.right(), arrow.x);
                    assert!(arrow.width >= 2);
                }
            }
        }
    }
}

#[test]
fn compact_groups_fit_and_leave_real_non_hit_gaps() {
    let mut ui = Studio::new();
    for size @ (w, h) in SIZES {
        let TopStatusSummary { top, .. } = ui.draw(size, None, None, None);
        ui.check_hits();
        let row = Layout::compute_pixel(w, h, true, true, false, None).ribbon;
        assert_eq!(ui.rect(Hit::Qat(OpenFile)).y, 0);
        assert_eq!(ui.rect(Hit::Title).y, 0);
        assert_eq!(ui.rect(Hit::FileMenu).height, row.height);
        for c in [Undo, Redo, Save, CommandPalette] {
            ui.rect(Hit::Qat(c));
        }
        assert_eq!(ui.has(Hit::Qat(Print)), w >= 100);
        assert_eq!(ui.has(Hit::ToolbarModeToggle), w >= 120);
        assert!(top.visible_labels.iter().any(|s| s == "F9"));
        assert_eq!(
            top.visible_labels.join(" ").contains("Commands F9"),
            w >= 144
        );
        assert!(!top.visible_labels.join(" ").contains("Ctrl+K"));
        assert_eq!(ui.rect(Hit::CollapseToggle).right(), w);
        assert_eq!(ui.rect(Hit::Overflow).right(), w - 4);
        for (c, cols) in [StylePicker, FontPicker, FontSize]
            .into_iter()
            .zip(if w < 100 { [6, 9, 5] } else { [10, 13, 6] })
        {
            assert_eq!(
                ui.rect(Hit::SplitArrow(c)).right() - ui.rect(Hit::Button(c)).x,
                cols
            );
        }
        let mut gaps = vec![
            (Hit::SplitArrow(FontSize), Bold),
            (Hit::Button(Strikethrough), TextColor),
        ];
        if w >= 80 {
            gaps.push((Hit::SplitArrow(Highlight), AlignLeft));
        }
        if w >= 100 {
            gaps.push((Hit::Button(Justify), LineSpacing));
        }
        for (left, right) in gaps {
            let x = ui.rect(left).right();
            assert_eq!(ui.rect(Hit::Button(right)).x, x + 1);
            for y in row.y..row.bottom() {
                assert_eq!(ui.hits.hit_ref(x, y), None);
            }
            assert!(ui
                .pixels(Top, Rect::new(x, row.y, 1, row.height))
                .contains(&LIGHT.border_strong));
        }
        for (c, min) in [
            (AlignLeft, 80),
            (Justify, 80),
            (InsertTable, 100),
            (LineSpacing, 100),
            (AddComment, 100),
        ] {
            assert_eq!(ui.has(Hit::Button(c)), w >= min);
            assert_eq!(top.overflow.iter().any(|e| e.command == c), w < min);
        }
        if w >= 100 {
            let center =
                ui.rect(Hit::Button(StylePicker)).x + ui.rect(Hit::Button(AddComment)).right();
            assert!(center.abs_diff(w) <= 1);
        }
        assert!(top.overflow.iter().any(|e| e.command == Copy && !e.enabled));
    }
}

fn reachable(ui: &Studio, top: &TopPaintResult) -> Vec<Cmd> {
    ui.hits
        .entries()
        .iter()
        .filter_map(|(_, h)| match *h {
            Hit::Button(c) => Some(c),
            _ => None,
        })
        .chain(
            top.overflow
                .iter()
                .map(|e| e.command)
                .filter(|c| !matches!(c, SelectTab(_))),
        )
        .collect()
}

#[test]
fn all_tab_commands_remain_reachable_in_both_modes() {
    let mut ui = Studio::new();
    ui.cell = (9, 19);
    ui.palette = StudioPalette::DARK;
    for (tab, focus) in [
        (Tab::Home, Focus::Body),
        (Tab::Insert, Focus::Body),
        (Tab::Layout, Focus::Body),
        (Tab::Review, Focus::Body),
        (Tab::View, Focus::Body),
        (Tab::TableLayout, Focus::Table),
        (Tab::TableDesign, Focus::Table),
        (Tab::Picture, Focus::Picture),
        (Tab::Object, Focus::Chart),
        (Tab::HeaderFooter, Focus::HeaderFooter),
    ] {
        ui.snap.focus_context = focus;
        ui.state.select_tab(tab);
        ui.mode = FullRibbon;
        // Use the unspilled ribbon as the reference instead of a second command catalog.
        let full = ui.draw((1000, 12), None, None, None).top;
        assert!(full.overflow.is_empty() && !ui.has(Hit::Overflow));
        let reference = reachable(&ui, &full);
        assert!(!reference.is_empty());
        for mode in [Compact, FullRibbon] {
            ui.mode = mode;
            for size in SIZES {
                let top = ui.draw(size, None, None, None).top;
                ui.check_hits();
                assert_eq!(ui.has(Hit::Overflow), !top.overflow.is_empty());
                let commands = reachable(&ui, &top);
                for c in &reference {
                    assert_eq!(
                        commands.iter().filter(|&other| other == c).count(),
                        1,
                        "{tab:?} {size:?} {mode:?} {c:?}"
                    );
                }
                assert!(top.active.contains(&Hit::Tab(tab)));
                for t in [Tab::Home, Tab::Insert, Tab::Layout, Tab::Review, Tab::View] {
                    assert!(
                        ui.has(Hit::Tab(t))
                            || top.overflow.iter().any(|e| e.command == SelectTab(t))
                    );
                }
                if focus != Focus::Body {
                    assert!(ui
                        .pixels(Top, ui.rect(Hit::Tab(tab)))
                        .contains(&ui.palette.ctx_accent));
                }
            }
        }
    }
}

#[test]
fn title_is_calm_and_keeps_save_and_protection_indicators() {
    let mut ui = Studio::new();
    ui.snap.title = format!("Report-{}-rev.docx", "한글".repeat(40));
    ui.snap.lock_badge = Some("LOCK:RO".into());
    for size in SIZES {
        let top = ui.draw(size, None, None, None).top;
        let title = ui.rect(Hit::Title);
        let pixels = ui.pixels(Top, title);
        assert!(
            top.visible_labels
                .iter()
                .any(|s| s.starts_with("Rep") && s.contains('…') && s.ends_with("docx")),
            "{:?}",
            top.visible_labels
        );
        assert!(top.visible_labels.iter().any(|s| s == "LOCK:RO"));
        assert!(pixels.contains(&LIGHT.saved_dot));
        let result = ui.draw(size, Some(&Hit::Button(Bold)), None, None);
        assert_eq!(pixels, ui.pixels(Top, title));
        assert_eq!(top.visible_labels, result.top.visible_labels);
        assert_eq!(
            size.0 >= 100,
            result
                .status
                .visible_labels
                .iter()
                .any(|s| s.contains("Ctrl+B"))
        );
        ui.snap.dirty = true;
        let dirty = ui.draw(size, None, None, None).top;
        assert!(ui.pixels(Top, title).contains(&LIGHT.dirty_dot));
        assert!(dirty.active.contains(&Hit::Qat(Save)));
        ui.snap.dirty = false;
    }
}

#[test]
fn collapsed_and_transient_keep_pin_and_open() {
    let mut ui = Studio::new();
    for size in SIZES {
        ui.state.set_pinned(false);
        ui.draw(size, None, None, None);
        ui.check_hits();
        ui.rect(Hit::PinToggle);
        ui.rect(Hit::Qat(OpenFile));
        assert!(!ui.has(Hit::CollapseToggle));
        ui.state.select_tab(Tab::Home);
        ui.draw(size, None, None, None);
        ui.check_hits();
        assert!(ui.state.transient_open);
        ui.rect(Hit::PinToggle);
        ui.rect(Hit::CollapseToggle);
        ui.state.set_pinned(true);
        ui.draw(size, None, None, None);
        assert!(!ui.has(Hit::PinToggle));
    }
}

#[test]
fn live_swatch_mixed_dash_and_f12_choices_are_painted() {
    let mut ui = Studio::new();
    ui.snap.text_color = Some("AB127F".into());
    ui.snap.highlight = Some("green".into());
    ui.snap.bold = TriState::On;
    ui.snap.italic = TriState::Mixed;
    let size = SIZES[0];
    let result = ui.draw(size, None, None, None);
    assert!(result.top.active.contains(&Hit::Button(Bold)));
    assert_eq!(result.top.mixed, vec![Hit::Button(Italic)]);
    assert!(!result.top.visible_labels.join("").contains('✓'));
    let mixed = ui.rect(Hit::Button(Italic));
    let pixels = ui.pixels(Top, mixed);
    ui.snap.italic = TriState::On;
    ui.draw(size, None, None, None);
    let plain = ui.pixels(Top, mixed);
    assert!(pixels
        .iter()
        .zip(plain)
        .any(|(a, b)| *a == LIGHT.accent && b != *a));
    for (c, color) in [
        (TextColor, [0xab, 0x12, 0x7f, 255]),
        (Highlight, HIGHLIGHTS[1].1),
    ] {
        assert!(ui.pixels(Top, ui.rect(Hit::Button(c))).contains(&color));
        assert!(!ui.pixels(Top, ui.rect(Hit::SplitArrow(c))).contains(&color));
    }
    let hits = ui.hits.clone();
    let tab = ui.rect(Hit::Tab(Tab::Home));
    let before = ui.pixels(Top, tab);
    ui.state
        .handle_keytip(KeyEvent::from(KeyCode::F(12)), &ui.snap);
    let tips = ui.draw(size, None, None, None);
    assert!(tips.top.visible_labels.iter().any(|s| s == "Q02"));
    assert_ne!(before, ui.pixels(Top, tab));
    for ch in "H06".chars() {
        ui.state
            .handle_keytip(KeyEvent::from(KeyCode::Char(ch)), &ui.snap);
    }
    let choices = ui.draw(size, None, None, None);
    assert_eq!(
        choices
            .top
            .visible_labels
            .iter()
            .filter(|s| s.as_str() == "H06")
            .count(),
        4
    );
    assert_eq!(hits, ui.hits);
    let bold = ui.rect(Hit::Button(Bold));
    let focused = ui.pixels(Top, bold);
    ui.state
        .handle_keytip(KeyEvent::from(KeyCode::Right), &ui.snap);
    ui.draw(size, None, None, None);
    assert_ne!(focused, ui.pixels(Top, bold));
}

#[test]
fn status_controls_hints_and_slider_endpoints() {
    let mut ui = Studio::new();
    ui.snap.track_session = true;
    ui.snap.page_cur = 3;
    ui.snap.page_total = 12;
    ui.snap.words = 231;
    ui.snap.chars = 1500;
    for size in SIZES.into_iter().chain([(100, 30), (143, 32), (144, 32)]) {
        let status = ui.draw(size, None, None, None).status;
        ui.check_hits();
        for c in [
            S::PageJump,
            S::MarkupMenu,
            S::TrackToggle,
            S::HangulToggle,
            S::ViewPaginated,
            S::ViewContinuous,
            S::ZoomIn,
            S::ZoomOut,
            S::ZoomMenu,
            S::FitWidth,
        ] {
            assert_eq!(ui.rect(Hit::Status(c)).bottom(), size.1);
        }
        for label in ["Page 3 / 12", "EN", "Page", "Web", "100%", "Fit"] {
            assert!(
                status.visible_labels.iter().any(|s| s == label),
                "{size:?} {:?}",
                status.visible_labels
            );
        }
        if size.0 >= 120 {
            for label in ["Simple Markup", "Track Changes"] {
                assert!(
                    status.visible_labels.iter().any(|s| s == label),
                    "{size:?} {:?}",
                    status.visible_labels
                );
            }
        }
        assert!(status.active.contains(&Hit::Status(S::TrackToggle)));
        assert_eq!(ui.has(Hit::Status(S::Stats)), size.0 >= 100);
        for label in ["Ready", "231 words · 1500 chars"] {
            assert_eq!(
                status.visible_labels.iter().any(|s| s == label),
                size.0 >= 100
            );
        }
        assert_eq!(status.zoom_slider_rect.is_some(), size.0 >= 144);
        assert_eq!(ui.has(Hit::Status(S::ZoomSlider)), size.0 >= 144);
    }
    ui.snap.hangul = true;
    ui.snap.paginated = false;
    let mut prev = Vec::new();
    for zoom in [50, 100, 200] {
        ui.snap.zoom_pct = zoom;
        let status = ui.draw(SIZES[0], None, None, None).status;
        assert!(status.active.contains(&Hit::Status(S::ViewContinuous)));
        assert!(status.visible_labels.iter().any(|s| s == "한"));
        let track = status.zoom_slider_rect.unwrap();
        assert_eq!(track, ui.rect(Hit::Status(S::ZoomSlider)));
        assert_eq!(zoom_at(track, 0), 50);
        assert_eq!(zoom_at(track, track.x), 50);
        assert_eq!(zoom_at(track, track.right() - 1), 200);
        assert_eq!(zoom_at(track, u16::MAX), 200);
        assert!((track.x..track.right()).any(|x| zoom_at(track, x) == zoom));
        let pixels = ui.pixels(Status, track);
        assert_ne!(prev, pixels);
        prev = pixels;
    }
}

#[test]
fn prompt_and_disk_or_protection_alerts_preempt_hover_at_all_sizes() {
    let mut ui = Studio::new();
    ui.snap.status_notice = Some("Changed on disk".into());
    let mut editor = Editor::default();
    let hover = Some(&Hit::Button(Bold));
    for size in SIZES {
        for alert in [None, Some("Protected"), Some("Save failed")] {
            let status = ui.draw(size, hover, None, alert).status;
            assert!(status
                .visible_labels
                .iter()
                .any(|s| s == alert.unwrap_or("Changed on disk")));
            assert!(!status
                .visible_labels
                .iter()
                .any(|s| s.contains("Bold") || s == "Ready"));
            assert!(status.prompt_cursor.is_none());
        }
        for label in ["Save As", "Hyperlink", "Table", "Comment"] {
            let text = "한글_a_b_끝";
            let prefix = "한글_a_";
            editor.caret = prefix.len();
            let prompt = StatusPrompt {
                editor: &mut editor,
                label,
                text,
            };
            let status = ui.draw(size, hover, Some(prompt), Some("Protected")).status;
            let field = status.prompt_rect.unwrap();
            assert_eq!(status.visible_labels, [label, text]);
            assert_eq!(
                status.prompt_cursor,
                Some((field.x + prefix.width() as u16, field.y))
            );
            assert_eq!(status.prompt_cursor, editor.cursor);
            assert_eq!(field.bottom(), size.1);
            assert!(!ui.has(Hit::Status(S::PageJump)));
        }
        let text = format!("{}_한글.docx", "long_".repeat(50));
        editor.caret = text.len();
        let prompt = StatusPrompt {
            editor: &mut editor,
            label: "Save As",
            text: &text,
        };
        let status = ui.draw(size, hover, Some(prompt), None).status;
        let field = status.prompt_rect.unwrap();
        assert_eq!(status.prompt_cursor, Some((field.right() - 1, field.y)));
        assert!(status.visible_labels[1].ends_with("_한글.docx"));
        assert_eq!(
            status.visible_labels[1].width(),
            usize::from(field.width) - 1
        );
    }
}

#[test]
fn sixel_tail_stays_clear_on_short_and_tall_bars() {
    let mut ui = Studio::new();
    ui.protocol = Sixel;
    for cell in [(8, 16), (9, 19), (12, 24)] {
        ui.cell = cell;
        for size in SIZES {
            for prompt in [false, true] {
                let mut editor = Editor::default();
                let input = prompt.then_some(StatusPrompt {
                    label: "Comment",
                    text: "한글",
                    editor: &mut editor,
                });
                ui.draw(size, None, input, None);
                for id in [Top, Status] {
                    let region = ui.comp.region(id);
                    let end =
                        region.safe_height(Sixel) as usize * size.0 as usize * cell.0 as usize * 4;
                    assert!(
                        region.base_rgba[end..]
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .all(|c| *c == region.background),
                        "{size:?} {cell:?} {id:?}"
                    );
                    assert!(region.base_rgba[..end]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|c| *c != region.background));
                }
            }
        }
    }
}
