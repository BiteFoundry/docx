//! Canvas chrome can be exercised without a terminal, pixel protocol or document.
use bitefoundry_theme::{editorial_dark, SemanticStyles, TerminalColorTier};
use bitefoundry_tui_mouse::{HitMap, PaneDividerDrag};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use docx_cli::canvas::{
    chrome_contract::{ChromeHit as Hit, RibbonCommand::*, RibbonTab as Tab, *},
    picker::COMMANDS,
    rail::*,
    ribbon::*,
};
use ratatui::{buffer::Buffer, layout::Rect, style::Modifier};

const SIZES: [(u16, u16); 4] = [(160, 45), (120, 36), (80, 24), (70, 20)];

struct Screen {
    buf: Buffer,
    hits: HitMap<Hit>,
    layout: CanvasLayoutRects,
}
impl Screen {
    fn render(
        size: (u16, u16),
        state: &mut RibbonState,
        snap: &RibbonSnapshot,
        hover: Option<&Hit>,
        drawer: Option<&DrawerView<'_>>,
    ) -> Self {
        let (w, h) = size;
        let layout = CanvasLayoutRects::compute(w, h, state.expanded, true, drawer.is_some(), None);
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        let mut hits = HitMap::new();
        let mut ctx = ChromeRenderCtx::new(
            &mut buf,
            &mut hits,
            layout,
            &SemanticStyles::new(editorial_dark()),
            TerminalColorTier::Ansi16,
            hover,
        );
        render_top_chrome(&mut ctx, state, snap);
        render_status_bar(&mut ctx, snap);
        render_rail(&mut ctx, snap);
        if let Some(view) = drawer {
            render_drawer(&mut ctx, view);
        }
        for (i, (rect, hit)) in hits.entries().iter().enumerate() {
            assert_eq!(rect.intersection(buf.area), *rect, "{hit:?}");
            assert_eq!(hits.hit_ref(rect.x, rect.y), Some(hit));
            for (prior, other) in &hits.entries()[..i] {
                assert!(
                    !prior.intersects(*rect),
                    "{size:?} {hit:?} overlaps {other:?}"
                );
            }
        }
        Self { buf, hits, layout }
    }
    fn rect(&self, hit: Hit) -> Rect {
        self.hits
            .find_rect(|h| h == &hit)
            .unwrap_or_else(|| panic!("Missing {hit:?} in {:?}", self.buf))
    }
    fn text(&self, r: Rect) -> String {
        (r.x..r.right())
            .map(|x| self.buf[(x, r.y)].symbol())
            .collect()
    }
}

#[test]
fn responsive_home_status_and_split_controls() {
    let snap = RibbonSnapshot {
        title: "첫번째 문서 이름이 아주 길어서 가운데를 줄여야 합니다.보고서.docx".repeat(3),
        dirty: true,
        font_name: "맑은 고딕".into(),
        font_size_half_pt: 23,
        active_style: "제목 1".into(),
        page_cur: 2,
        page_total: 3,
        track_session: true,
        words: 150,
        chars: 622,
        hangul: true,
        ..Default::default()
    };
    for size in SIZES {
        let mut state = RibbonState::default();
        let screen = Screen::render(size, &mut state, &snap, None, None);
        assert!(screen.text(screen.rect(Hit::Title)).ends_with('*'));
        assert!(screen.text(screen.rect(Hit::Title)).contains('…'));
        for t in [Tab::Home, Tab::Insert, Tab::Layout, Tab::Review, Tab::View] {
            screen.rect(Hit::Tab(t));
        }
        for hit in [
            Hit::FileMenu,
            Hit::Qat(Save),
            Hit::CollapseToggle,
            Hit::Overflow,
        ] {
            screen.rect(hit);
        }
        for (cmd, letter) in [
            (Bold, "B"),
            (Italic, "I"),
            (Underline, "U"),
            (Strikethrough, "S"),
        ] {
            assert_eq!(screen.text(screen.rect(Hit::Button(cmd))).trim(), letter);
        }
        let arrow = screen.rect(Hit::SplitArrow(Underline));
        assert_eq!(screen.rect(Hit::Button(Underline)).right(), arrow.x);
        assert_eq!(screen.text(arrow).trim(), "▾");
        assert!(screen.text(screen.layout.ribbon).contains("11.5"));
        assert!(screen.text(screen.layout.ribbon).contains("»"));
        if size.0 >= 80 {
            for cmd in [
                FontPicker,
                FontSize,
                ListPicker,
                AlignLeft,
                AlignRight,
                Justify,
                StylePicker,
            ] {
                screen.rect(Hit::Button(cmd));
            }
        }
        if size.0 < 100 {
            assert!(state.overflow.iter().any(|x| x.command == Print));
        }
        for c in [
            StatusControl::PageJump,
            StatusControl::Stats,
            StatusControl::MarkupMenu,
            StatusControl::TrackToggle,
            StatusControl::HangulToggle,
            StatusControl::ViewPaginated,
            StatusControl::ViewContinuous,
            StatusControl::ZoomOut,
            StatusControl::ZoomMenu,
            StatusControl::ZoomIn,
            StatusControl::FitWidth,
            StatusControl::FitPage,
        ] {
            assert_eq!(screen.rect(Hit::Status(c)).y, size.1 - 1);
        }
        let bar = screen.text(screen.layout.status);
        assert!(bar.contains("한") && bar.contains("100%") && bar.contains("TRK"));
    }
}

// In picker::COMMANDS order. Shared controls use their primary code here.
const LEGACY: [(RibbonCommand, &str); 84] = [
    (Save, "Q04"),
    (SaveAs, "F03"),
    (OpenFile, "Q03"),
    (ExportPdf, "F05"),
    (Reload, "F04"),
    (Find, "H21"),
    (Replace, "H21"),
    (Undo, "Q05"),
    (Redo, "Q05"),
    (Bold, "H06"),
    (Italic, "H06"),
    (Underline, "H06"),
    (Strikethrough, "H06"),
    (AlignLeft, "H12"),
    (AlignCenter, "H12"),
    (AlignRight, "H12"),
    (Justify, "H12"),
    (ClearFormatting, "H11"),
    (StylePicker, "H19"),
    (FontPicker, "H04"),
    (FormatPainter, "H03"),
    (TextColor, "H09"),
    (Highlight, "H09"),
    (LineSpacing, "H16"),
    (ParagraphBox, "H17"),
    (Bullets, "H13"),
    (Numbering, "H13"),
    (InsertTable, "I02"),
    (InsertImage, "I03"),
    (Hyperlink, "I07"),
    (PageBreak, "I01"),
    (DarkPaper, "V08"),
    (ToggleView, "V01"),
    (ZoomIn, "V05"),
    (ZoomOut, "V05"),
    (ZoomReset, "V05"),
    (ShowInvisibles, "V07"),
    (PageSetup, "L01"),
    (HeaderFooter, "I10"),
    (Footnote, "I11"),
    (Notes, "I11"),
    (Watermark, "L07"),
    (InsertEquation, "I06"),
    (SetSdtValue, "I15"),
    (TrackChanges, "R04"),
    (Revisions, "R06"),
    (MarkupMenu, "R05"),
    (Outline, "V10"),
    (Comments, "R01"),
    (AddComment, "R01"),
    (Stats, "V03"),
    (HangulToggle, "V04"),
    (TextViewer, "V08"),
    (Help, "V09"),
    (DoubleStrike, "H07"),
    (UnderlineStyle, "H07"),
    (ClearHighlight, "H09"),
    (LetterSpacing, "H10"),
    (EastAsianFont, "H04"),
    (UpsertStyle, "H20"),
    (Defaults, "H20"),
    (ListPicker, "H13"),
    (RestartList, "H14"),
    (TableProperties, "T06"),
    (RowHeight, "T05"),
    (CellMargins, "T08"),
    (Properties, "F08"),
    (Protection, "F09"),
    (TrackFile, "R04"),
    (InsertSection, "L04"),
    (DeleteSection, "L04"),
    (PageDecorations, "L06"),
    (AddBookmark, "I08"),
    (DeleteBookmark, "I08"),
    (InsertField, "I09"),
    (RefreshFields, "I09"),
    (InlineImage, "I03"),
    (ReplaceImage, "P02"),
    (InsertTextbox, "I05"),
    (EditTextbox, "O03"),
    (DeleteTextbox, "O05"),
    (DeleteEquation, "O05"),
    (UpdateChart, "O01"),
    (DeleteChart, "O05"),
];

#[test]
fn all_commands_are_reachable_at_each_width() {
    let tabs = [
        (Tab::Home, FocusContext::Body),
        (Tab::Insert, FocusContext::Body),
        (Tab::Layout, FocusContext::Body),
        (Tab::Review, FocusContext::Body),
        (Tab::View, FocusContext::Body),
        (Tab::TableLayout, FocusContext::Table),
        (Tab::TableDesign, FocusContext::Table),
        (Tab::Picture, FocusContext::Picture),
        (Tab::Object, FocusContext::Chart),
        (Tab::Object, FocusContext::Textbox),
        (Tab::Object, FocusContext::Equation),
        (Tab::HeaderFooter, FocusContext::HeaderFooter),
    ];
    for size in SIZES {
        let mut reachable = vec![];
        let mut state = RibbonState::default();
        for (tab, context) in tabs {
            let snap = RibbonSnapshot {
                focus_context: context,
                can_undo: true,
                can_redo: true,
                untitled: false,
                has_selection: true,
                ..Default::default()
            };
            state.sync_focus_context(context, true);
            state.select_tab(tab);
            let screen = Screen::render(size, &mut state, &snap, None, None);
            screen.rect(Hit::Tab(tab));
            for (r, hit) in screen.hits.entries() {
                match *hit {
                    Hit::Button(c) | Hit::Qat(c) => {
                        reachable.push(c);
                        if command_meta(c, false).has_dropdown {
                            assert_eq!(r.right(), screen.rect(Hit::SplitArrow(c)).x);
                        }
                    }
                    Hit::Title => {
                        reachable.push(Title);
                        reachable.extend(title_menu_entries(&snap).iter().map(|e| e.command));
                    }
                    Hit::FileMenu => {
                        reachable.push(FileMenu);
                        reachable.extend(file_menu_entries(&snap).iter().map(|e| e.command));
                    }
                    Hit::CollapseToggle => reachable.push(CollapseToggle),
                    Hit::Overflow => reachable.push(Overflow),
                    _ => {}
                }
            }
            assert_eq!(
                !state.overflow.is_empty(),
                screen.hits.find_rect(|h| h == &Hit::Overflow).is_some()
            );
            for (i, entry) in state.overflow.iter().enumerate() {
                assert!(!state.overflow[..i]
                    .iter()
                    .any(|e| e.command == entry.command));
                reachable.push(entry.command);
            }
        }
        state.set_pinned(false);
        let collapsed = Screen::render(size, &mut state, &RibbonSnapshot::default(), None, None);
        collapsed.rect(Hit::PinToggle);
        reachable.push(PinToggle);
        for (entry, (command, code)) in COMMANDS.iter().zip(LEGACY) {
            assert!(reachable.contains(&command), "{}", entry.title);
            let m = command_meta(command, false);
            assert_eq!(m.code, code);
            if !entry.shortcut.is_empty() {
                assert!(m.shortcut.contains(entry.shortcut), "{}", entry.title)
            }
        }
        let mut distinct = vec![];
        for c in reachable {
            let m = command_meta(c, false);
            assert!(
                !m.label.is_empty()
                    && !m.short_label.is_empty()
                    && !m.description.is_empty()
                    && !m.group.is_empty()
            );
            if !distinct.contains(&c) {
                distinct.push(c)
            }
        }
        // All fieldless N1 variants. The ten SelectTab payloads are checked above.
        assert_eq!(distinct.len(), 295, "{size:?}");
    }
}

#[test]
fn focus_memory_collapse_and_transient_pin() {
    let mut state = RibbonState::default();
    state.select_tab(Tab::Review);
    state.sync_focus_context(FocusContext::Table, false);
    assert_eq!(state.active_tab, Tab::Review);
    state.sync_focus_context(FocusContext::Table, true);
    assert_eq!(state.active_tab, Tab::TableLayout);
    state.select_tab(Tab::TableDesign);
    state.sync_focus_context(FocusContext::Table, true);
    assert_eq!(state.active_tab, Tab::TableDesign);
    state.sync_focus_context(FocusContext::Body, false);
    assert_eq!(state.active_tab, Tab::Review);
    state.double_click_tab(Tab::Review);
    assert!(!state.expanded && !state.pinned);
    state.select_tab(Tab::Insert);
    assert!(state.transient_open && state.expanded);
    state.close_transient();
    assert!(!state.expanded);
    state.double_click_tab(Tab::Insert);
    assert!(state.expanded && state.pinned && !state.transient_open);
}

#[test]
fn feedback_toggles_and_legacy_shortcuts() {
    let snap = RibbonSnapshot {
        bold: TriState::On,
        italic: TriState::Mixed,
        disabled_commands: vec![(Underline, "Locked range".into())],
        ..Default::default()
    };
    let mut state = RibbonState::default();
    let screen = Screen::render(
        SIZES[0],
        &mut state,
        &snap,
        Some(&Hit::SplitArrow(Underline)),
        None,
    );
    assert!(screen.text(screen.layout.tab_bar).contains("Locked range"));
    assert!(screen.text(screen.layout.ribbon).contains("✓B"));
    assert!(screen.text(screen.layout.ribbon).contains("—I"));
    let u = screen.rect(Hit::Button(Underline));
    assert!(screen.buf[(u.x, u.y)].modifier.contains(Modifier::DIM));
    assert!(
        !file_menu_entries(&snap)
            .iter()
            .find(|x| x.command == Reload)
            .unwrap()
            .enabled
    );
    for legacy in [true, false] {
        assert_eq!(
            command_meta(Subscript, legacy).shortcut.contains("Ctrl+="),
            legacy
        );
        assert_eq!(
            command_meta(ZoomIn, legacy).shortcut.contains("Ctrl+="),
            !legacy
        );
    }
}

#[test]
fn keytips_navigation_group_codes_and_escape() {
    use KeyCode::{BackTab, Char, Down, Enter, Esc, Right, Tab as TabKey, F};
    use KeyTipOutcome::*;
    let mut state = RibbonState::default();
    let snap = RibbonSnapshot {
        in_table: true,
        ..Default::default()
    };
    Screen::render(SIZES[1], &mut state, &snap, None, None);
    let press = |st: &mut RibbonState, code| {
        st.handle_keytip(KeyEvent::new(code, KeyModifiers::NONE), &snap)
    };
    let type_code = |st: &mut RibbonState, s: &str| {
        assert_eq!(press(st, F(12)), Active);
        s.chars().map(|c| press(st, Char(c))).last().unwrap()
    };
    assert_eq!(type_code(&mut state, "h03"), Execute(FormatPainter));
    assert_eq!(type_code(&mut state, "F12"), Execute(Preferences));
    assert_eq!(type_code(&mut state, "Q01"), OpenFileMenu);
    assert_eq!(type_code(&mut state, "T02"), Active);
    assert_eq!(press(&mut state, Right), Active);
    assert_eq!(press(&mut state, Enter), Execute(RowBelow));
    assert_eq!(type_code(&mut state, "Q07"), Active);
    assert_eq!(press(&mut state, Enter), OpenOverflow);
    assert_eq!(type_code(&mut state, "H06"), Active);
    assert_eq!(press(&mut state, Char(' ')), Execute(Bold));
    press(&mut state, F(12));
    press(&mut state, TabKey);
    assert_eq!(state.keytips.as_ref().unwrap().focused, OpenFile);
    press(&mut state, BackTab);
    assert_eq!(
        state.keytips.as_ref().unwrap().focused,
        SelectTab(Tab::TableDesign)
    );
    press(&mut state, Down);
    assert_eq!(state.active_tab, Tab::TableDesign);
    assert_eq!(press(&mut state, Esc), Closed);
    assert_eq!(type_code(&mut state, "H0"), Active);
    assert_eq!(press(&mut state, Esc), Active);
    assert_eq!(press(&mut state, Esc), Closed);
    assert!(state.keytips.is_none());
}

#[test]
fn drawer_scroll_actions_overlay_and_divider() {
    let items = (0..80)
        .map(|i| format!("문서 제목 {i} {}", "한글".repeat(40)))
        .collect::<Vec<_>>();
    let snap = RibbonSnapshot {
        active_rail: Some(RailItem::Comments),
        unread_comments: 3,
        ..Default::default()
    };
    for size in SIZES {
        let view = DrawerView {
            title: "Comments",
            query: Some("한글"),
            actions: &["Reply", "Resolve"],
            items: &items,
            selected: Some(57),
            ..Default::default()
        };
        let screen = Screen::render(size, &mut RibbonState::default(), &snap, None, Some(&view));
        let layout = screen.layout;
        assert_eq!(layout.drawer.width, default_drawer_width(size.0));
        assert_eq!(layout.drawer_overlay, size.0 < 100);
        for item in [
            RailItem::Files,
            RailItem::Outline,
            RailItem::Comments,
            RailItem::Revisions,
            RailItem::Notes,
            RailItem::Bookmarks,
            RailItem::Stats,
        ] {
            assert_eq!(screen.rect(Hit::Rail(item)).width, layout.rail.width);
        }
        let active = screen.text(screen.rect(Hit::Rail(RailItem::Comments)));
        assert!(active.starts_with(">C"));
        if size.0 == 160 {
            assert!(active.contains('3'));
        }
        screen.rect(Hit::DrawerClose);
        screen.rect(Hit::DrawerAction("Search".into()));
        screen.rect(Hit::DrawerAction("Reply".into()));
        let selected = screen.rect(Hit::DrawerItem(57));
        assert!(screen.text(selected).contains('…'));
        let mut drag = PaneDividerDrag::new();
        start_drawer_resize(&mut drag, &layout, layout.drawer.right());
        if layout.drawer_overlay {
            assert!(!drag.is_dragging());
            assert!(screen
                .hits
                .find_rect(|h| h == &Hit::DrawerDivider)
                .is_none());
            assert_eq!(screen.buf[(layout.drawer.x, layout.drawer.y)].symbol(), "┌");
            assert!(selected.right() < layout.drawer.right());
        } else {
            assert_eq!(screen.rect(Hit::DrawerDivider), layout.drawer_divider);
            assert_eq!(
                drag.update(layout.drawer.right() + 4, 1, size.0),
                Some(layout.drawer.width + 4)
            );
        }
        let empty = DrawerView {
            empty_message: "No comments yet",
            empty_action: Some("+ Add Comment"),
            ..Default::default()
        };
        let screen = Screen::render(size, &mut RibbonState::default(), &snap, None, Some(&empty));
        screen.rect(Hit::DrawerAction("+ Add Comment".into()));
    }
}

#[test]
fn resizing_removes_empty_overflow_and_reflows_tooltips() {
    let snap = RibbonSnapshot {
        focus_context: FocusContext::Picture,
        status_notice: Some("Saved".into()),
        ..Default::default()
    };
    let mut state = RibbonState::default();
    state.sync_focus_context(FocusContext::Picture, true);
    let narrow = Screen::render(SIZES[3], &mut state, &snap, None, None);
    narrow.rect(Hit::Overflow);
    let wide = Screen::render(SIZES[0], &mut state, &snap, None, None);
    assert!(wide.text(wide.layout.tab_bar).ends_with("Saved"));
    assert!(state.overflow.is_empty());
    assert!(wide.hits.find_rect(|h| h == &Hit::Overflow).is_none());
    let hover = Screen::render(SIZES[0], &mut state, &snap, Some(&Hit::Qat(Save)), None);
    assert!(hover.text(hover.layout.tab_bar).contains("Ctrl+S"));
    assert_eq!(hover.rect(Hit::Qat(Save)), wide.rect(Hit::Qat(Save)));
}

#[test]
fn keytips_reach_each_supported_row_and_respect_disabled_commands() {
    let mut state = RibbonState::default();
    for (prefix, last, context) in [
        ('Q', 8, FocusContext::Body),
        ('F', 12, FocusContext::Body),
        ('H', 22, FocusContext::Body),
        ('I', 16, FocusContext::Body),
        ('L', 11, FocusContext::Body),
        ('R', 12, FocusContext::Body),
        ('V', 15, FocusContext::Body),
        ('T', 11, FocusContext::Table),
        ('P', 4, FocusContext::Picture),
        ('O', 5, FocusContext::Chart),
        ('S', 6, FocusContext::HeaderFooter),
    ] {
        let snap = RibbonSnapshot {
            focus_context: context,
            disabled_commands: vec![(FormatPainter, "Read only".into())],
            ..Default::default()
        };
        state.sync_focus_context(context, true);
        let press = |st: &mut RibbonState, code| {
            st.handle_keytip(KeyEvent::new(code, KeyModifiers::NONE), &snap)
        };
        for i in 1..=last {
            let code = format!("{prefix}{i:02}");
            // Expansion rows without command identities in chrome_contract.
            if matches!(code.as_str(), "I14" | "R11" | "P03" | "O02") {
                continue;
            }
            assert_eq!(press(&mut state, KeyCode::F(12)), KeyTipOutcome::Active);
            let result = code
                .chars()
                .map(|c| press(&mut state, KeyCode::Char(c)))
                .last()
                .unwrap();
            if code == "H03" {
                assert_eq!(result, KeyTipOutcome::Active);
            }
            if let Some(tips) = &state.keytips {
                assert_eq!(tips.prefix, code);
                press(&mut state, KeyCode::F(12));
            } else {
                assert_ne!(result, KeyTipOutcome::Closed);
            }
        }
    }
}
