#![forbid(unsafe_code)]
use bitefoundry_docx::{
    types::{CoreProperties, SdtInsertKind},
    ListKind, PropChange, ProtectionKind, TabAlign,
};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use bitefoundry_tui_chrome::frame::FrameStyles;
use bitefoundry_tui_mouse::HitMap;
use crossterm::event::{
    KeyCode,
    KeyCode::*,
    KeyEvent, KeyModifiers,
    MouseButton::Left as Button,
    MouseEvent, MouseEventKind,
    MouseEventKind::{Down as Press, Drag, Moved, Up as Release},
};
use docx_cli::canvas::{
    chrome_contract::{ChromeHit, OverflowEntry, RibbonCommand, ZoomMode},
    dialog::{
        Destination, DialogHit, DialogKind as Kind, DialogOutcome, DialogResult as Result,
        FormDialog, Paper, SignedSaveChoice,
    },
    layout::{MarkupView, HIGHLIGHTS},
    popover::{PopoverChoice as Pick, PopoverKind::*, PopoverOutcome::*, *},
};
use ratatui::{buffer::Buffer, layout::Rect, style::Color};
const AREA: Rect = Rect::new(0, 0, 120, 36);
const ANCHOR: Rect = Rect::new(10, 1, 5, 1);
const VERBATIM: &str = "Spring; Summer = 2026";

fn styles() -> FrameStyles {
    FrameStyles::from_semantic(&SemanticStyles::new(editorial_dark()))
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
fn pop(kind: PopoverKind) -> Popover {
    Popover::new(ANCHOR, kind)
}
fn render(p: &mut Popover) -> (Buffer, HitMap<ChromeHit>) {
    let mut buf = Buffer::empty(AREA);
    let mut hits = HitMap::new();
    let rect = p.render(&mut buf, AREA, &styles(), &mut hits);
    assert!(!rect.is_empty());
    assert_eq!(rect, p.rect);
    assert!(hits
        .entries()
        .iter()
        .all(|(r, _)| r.intersection(rect) == *r));
    (buf, hits)
}
fn item(hits: &HitMap<ChromeHit>, index: usize) -> Rect {
    hits.find_rect(|v| *v == ChromeHit::PopoverItem(index))
        .unwrap()
}
fn click_item(p: &mut Popover, i: usize) -> PopoverOutcome {
    let (_, hits) = render(p);
    let r = item(&hits, i);
    p.handle_mouse(mouse(Press(Button), r.x, r.y))
}
fn draw(d: &mut FormDialog, w: u16, h: u16) -> Buffer {
    let area = Rect::new(0, 0, w, h);
    let mut buf = Buffer::empty(area);
    let r = d.render(&mut buf, area, &styles());
    assert_eq!(r, r.intersection(area));
    assert!(d
        .hits
        .entries()
        .iter()
        .all(|(a, _)| a.intersection(r) == *a));
    buf
}
fn target(d: &FormDialog, hit: DialogHit) -> Rect {
    d.hits
        .find_rect(|h| *h == hit)
        .unwrap_or_else(|| panic!("{:?} {hit:?}", d.kind))
}
fn submit(d: &mut FormDialog) -> Result {
    let DialogOutcome::Submitted(result) =
        d.handle_key(KeyEvent::new(Enter, KeyModifiers::CONTROL))
    else {
        panic!("{:?}", d.fields)
    };
    *result
}
fn choose(d: &mut FormDialog, label: &str, n: usize) {
    let index = d.fields.iter().position(|f| f.label == label).unwrap();
    d.focus_field(index);
    for _ in 0..n {
        d.handle_key(key(Right));
    }
}
#[test]
fn placement_prefers_below_flips_clamps_and_caps() {
    let area = Rect::new(5, 4, 80, 20);
    for (a, expected) in [
        (Rect::new(6, 5, 2, 1), Rect::new(6, 6, 30, 12)),
        (Rect::new(80, 20, 2, 1), Rect::new(55, 8, 30, 12)),
        (Rect::new(1, 5, 2, 1), Rect::new(5, 6, 30, 12)),
        (Rect::new(5, 14, 2, 1), Rect::new(5, 4, 30, 10)),
        (Rect::new(6, 13, 2, 1), Rect::new(6, 14, 30, 10)),
    ] {
        assert_eq!(place_popover(area, a, 30, 12), expected)
    }
    assert_eq!(
        place_popover(area, Rect::new(20, 20, 2, 1), 120, 40),
        Rect::new(5, 4, 80, 16)
    );
    assert_eq!(place_popover(Rect::ZERO, ANCHOR, 10, 10), Rect::ZERO);
}

#[test]
fn all_table_cells_hover_drag_release_and_cancel() {
    let mut p = pop(PopoverKind::table());
    let (_, hits) = render(&mut p);
    let r = item(&hits, 0);
    assert_eq!(hits.len(), 80);
    for dy in 0..8 {
        for dx in 0..30 {
            assert_eq!(p.handle_mouse(mouse(Moved, r.x + dx, r.y + dy)), Pending);
            assert!(
                matches!(p.kind,TableGrid{hover_cols,hover_rows,..} if hover_cols==dx/3+1&&hover_rows==dy+1)
            );
        }
    }
    let four = Selected(Pick::InsertTable { rows: 3, cols: 4 });
    assert_eq!(p.handle_mouse(mouse(Press(Button), r.x, r.y)), Pending);
    p.handle_mouse(mouse(Drag(Button), r.x + 10, r.y + 2));
    assert!(matches!(
        p.kind,
        TableGrid {
            hover_cols: 4,
            hover_rows: 3,
            dragging: true,
            ..
        }
    ));
    let (buf, _) = render(&mut p);
    assert_eq!(buf[(r.x + 10, r.y + 2)].symbol(), "█");
    assert_eq!(buf[(r.x + 12, r.y + 2)].symbol(), "·");
    assert_eq!(buf[(r.x + 9, r.y + 3)].symbol(), "·");
    assert_eq!(
        p.handle_mouse(mouse(Release(Button), r.x + 10, r.y + 2)),
        four
    );
    p.handle_mouse(mouse(Press(Button), r.x + 10, r.y + 2));
    assert_eq!(p.handle_mouse(mouse(Release(Button), 0, 0)), Cancelled);
    p.handle_mouse(mouse(Press(Button), r.x + 10, r.y + 2));
    assert_eq!(
        p.handle_mouse(mouse(Release(Button), r.x + 10, r.y + 2)),
        four
    );
    let mut p = pop(PopoverKind::table());
    for code in [Right, Right, Right, KeyCode::Down, KeyCode::Down] {
        p.handle_key(key(code));
    }
    assert_eq!(p.handle_key(key(Enter)), four);
    p.handle_key(key(Tab));
    p.handle_paste("12");
    p.handle_key(key(Tab));
    p.handle_paste("34");
    assert_eq!(
        p.handle_key(key(Enter)),
        Selected(Pick::InsertTable { rows: 34, cols: 12 })
    );
}

#[test]
fn file_and_overflow_use_shared_enabled_commands() {
    for title in ["File", "More"] {
        let entries = [RibbonCommand::Save, RibbonCommand::Properties]
            .into_iter()
            .enumerate()
            .map(|(i, command)| OverflowEntry {
                command,
                label: format!("{command:?}"),
                enabled: i == 1,
                group: "File",
                active: false,
                shortcut: Some("Ctrl+S".into()),
                has_dropdown: i == 1,
            })
            .collect();
        let mut p = pop(PopoverKind::Menu {
            title: title.into(),
            entries,
            selected: 0,
            scroll: 0,
        });
        assert_eq!(click_item(&mut p, 0), Pending);
        assert_eq!(
            click_item(&mut p, 1),
            Selected(Pick::Command(RibbonCommand::Properties))
        );
        assert_eq!(p.handle_mouse(mouse(Press(Button), 0, 0)), Cancelled);
        assert_eq!(p.handle_key(key(Esc)), Cancelled);
    }
}

#[test]
fn live_font_filter_target_and_fixed_search() {
    let mut p = pop(Font {
        target: FontTarget::Latin,
        query: String::new(),
        installed: (0..50).map(|n| format!("Gothic {n}")).collect(),
        recent: vec!["Gothic 4".into()],
        current: Some("Missing".into()),
        selected: 0,
        scroll: 0,
    });
    let area = Rect::new(0, 0, 80, 12);
    let mut buf = Buffer::empty(area);
    let mut hits = HitMap::new();
    let r = p.render(&mut buf, area, &styles(), &mut hits);
    assert_eq!(r.height, 10);
    assert_eq!(
        p.handle_key(key(Enter)),
        Selected(Pick::Font {
            target: FontTarget::Latin,
            family: Some("Gothic 4".into())
        })
    );
    for _ in 0..49 {
        p.handle_key(key(KeyCode::Down));
    }
    hits.clear();
    p.render(&mut buf, area, &styles(), &mut hits);
    assert_eq!(item(&hits, 49).y, r.bottom() - 2);
    assert_eq!(buf[(r.x + 1, r.y + 1)].symbol(), "S");
    p.handle_key(key(Tab));
    p.handle_paste("gOtHiC 42");
    assert_eq!(
        p.handle_key(key(Enter)),
        Selected(Pick::Font {
            target: FontTarget::EastAsia,
            family: Some("Gothic 42".into())
        })
    );
    p.handle_key(key(Tab));
    p.handle_paste("x");
    assert_eq!(p.handle_key(key(Enter)), Pending);
    p.handle_key(key(Backspace));
    assert_eq!(
        p.handle_key(key(Enter)),
        Selected(Pick::Font {
            target: FontTarget::Both,
            family: Some("Gothic 42".into())
        })
    );
}
#[test]
fn half_point_presets_and_validation() {
    let size = || {
        pop(FontSize {
            current_half_pt: Some(217),
            custom: String::new(),
            selected: 0,
        })
    };
    assert_eq!(click_item(&mut size(), 3), Selected(Pick::FontSize(21)));
    for (value, expected) in [
        ("1", 2),
        ("12.5", 25),
        ("1600", 3200),
        ("0.5", 0),
        ("10.25", 0),
        ("1600.5", 0),
    ] {
        let mut p = size();
        p.handle_paste(value);
        let outcome = p.handle_key(key(Enter));
        if expected == 0 {
            assert_eq!(outcome, Pending);
            assert!(p.error.is_some())
        } else {
            assert_eq!(outcome, Selected(Pick::FontSize(expected)))
        }
    }
}

#[test]
fn style_tabs_search_and_footer() {
    let entries: Vec<_> = [false, true]
        .into_iter()
        .map(|character| StyleGalleryItem {
            character,
            id: if character { "em" } else { "h1" }.into(),
            name: if character { "Emphasis" } else { "Title" }.into(),
            heading_level: (!character).then_some(1),
        })
        .collect();
    let mut p = pop(Styles {
        tab: StyleGalleryTab::Paragraph,
        query: String::new(),
        entries: entries.clone(),
        selected: 0,
        scroll: 0,
    });
    assert_eq!(
        click_item(&mut p, 0),
        Selected(Pick::Style(entries[0].clone()))
    );
    p.handle_key(key(Tab));
    p.handle_paste("phas");
    assert_eq!(
        click_item(&mut p, 0),
        Selected(Pick::Style(entries[1].clone()))
    );
    for (x, choice) in [
        (1, Pick::Command(RibbonCommand::NewStyle)),
        (10, Pick::EditStyle(entries[1].clone())),
        (18, Pick::Command(RibbonCommand::Defaults)),
    ] {
        assert_eq!(
            p.handle_mouse(mouse(Press(Button), p.rect.x + x, p.rect.bottom() - 2)),
            Selected(choice)
        )
    }
}
#[test]
fn palette_highlights_patterns_and_numbering() {
    for target in [
        ColorTarget::Text,
        ColorTarget::Shading,
        ColorTarget::PageBg,
        ColorTarget::Border,
    ] {
        let mut p = pop(ColorSwatch {
            target,
            current_hex: None,
            recent: vec!["#AA0011".into()],
            custom_hex: String::new(),
            selected: 0,
        });
        assert_eq!(
            click_item(&mut p, 32),
            Selected(Pick::Color(target, Ink::Rgb("AA0011".into())))
        );
        for (x, ink) in [(1, Ink::Auto), (9, Ink::Clear)] {
            assert_eq!(
                p.handle_mouse(mouse(Press(Button), p.rect.x + x, p.rect.bottom() - 2)),
                Selected(Pick::Color(target, ink))
            )
        }
        p.handle_paste("#ab1234");
        assert_eq!(
            p.handle_key(key(Enter)),
            Selected(Pick::Color(target, Ink::Rgb("AB1234".into())))
        );
    }
    let mut p = pop(HighlightSwatch {
        current: None,
        selected: 0,
    });
    let (buf, hits) = render(&mut p);
    for (i, &(name, [r, g, b, _])) in HIGHLIGHTS.iter().enumerate() {
        let c = item(&hits, i);
        assert_eq!(c.y, item(&hits, 0).y + (i / 4) as u16);
        assert_eq!(buf[(c.x, c.y)].bg, Color::Rgb(r, g, b));
        assert_eq!(
            click_item(&mut p, i),
            Selected(Pick::Highlight(name.into()))
        );
    }
    assert_eq!(
        click_item(&mut p, 16),
        Selected(Pick::Highlight("none".into()))
    );
    let mut p = pop(UnderlineStyle {
        current: None,
        selected: 0,
    });
    for (n, name) in [
        "single", "double", "dotted", "dash", "wave", "thick", "words", "none",
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(
            click_item(&mut p, n),
            Selected(Pick::Underline((*name).into()))
        )
    }
    let mut p = pop(ListGallery {
        current: None,
        selected: 0,
    });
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
        assert_eq!(click_item(&mut p, i), Selected(Pick::List(Some(kind))))
    }
    assert_eq!(click_item(&mut p, 10), Selected(Pick::List(None)));
    assert_eq!(
        click_item(&mut p, 11),
        Selected(Pick::Command(RibbonCommand::RestartList))
    );
}
#[test]
fn zoom_markup_and_quick_menus() {
    let mut p = pop(ZoomMenu {
        mode: ZoomMode::FitWidth,
        current_pct: 123,
        custom: String::new(),
        selected: 0,
    });
    assert_eq!(
        click_item(&mut p, 10),
        Selected(Pick::Zoom(ZoomMode::FitWidth))
    );
    assert_eq!(
        click_item(&mut p, 11),
        Selected(Pick::Zoom(ZoomMode::FitPage))
    );
    p.handle_paste("137");
    assert_eq!(
        p.handle_key(key(Enter)),
        Selected(Pick::Zoom(ZoomMode::Manual(137)))
    );
    let mut p = pop(MarkupMenu {
        current: MarkupView::All,
        selected: 0,
    });
    for (i, m) in [
        MarkupView::Simple,
        MarkupView::All,
        MarkupView::NoMarkup,
        MarkupView::Original,
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(click_item(&mut p, i), Selected(Pick::Markup(m)))
    }
    use QuickMenu as Q;
    for (menu, choice) in [
        (Q::Margins, Pick::Margins([25.4; 4])),
        (Q::Paper, Pick::Paper(Paper::A4)),
        (Q::Orientation, Pick::Landscape(false)),
        (Q::Columns, Pick::Columns(1)),
        (Q::Breaks, Pick::Command(RibbonCommand::PageBreak)),
        (Q::LineSpacing, Pick::LineSpacing(240)),
        (
            Q::PageNumber,
            Pick::PageNumber(bitefoundry_docx::PageNumberStyle::PlainCenter),
        ),
        (Q::PasteSpecial, Pick::Command(RibbonCommand::Paste)),
        (
            Q::HeaderFooterSlot,
            Pick::Slot(bitefoundry_docx::HeaderFooterSlot::Default),
        ),
        (
            Q::Protection,
            Pick::Protection(Some(ProtectionKind::ReadOnly)),
        ),
        (Q::TabAlign, Pick::Tab(TabAlign::Left)),
    ] {
        assert_eq!(click_item(&mut pop(menu.menu()), 0), Selected(choice));
    }
}

#[test]
fn properties_preserve_delimiters_keep_clear_and_cancel() {
    let source = CoreProperties {
        creator: Some("작가".into()),
        subject: Some("Unchanged".into()),
        ..Default::default()
    };
    let mut d = FormDialog::properties(&source);
    d.handle_paste(VERBATIM);
    draw(&mut d, 80, 24);
    let clear = target(&d, DialogHit::Clear(1));
    d.handle_mouse(mouse(Press(Button), clear.x, clear.y));
    assert_eq!(d.focus, 1);
    assert_eq!(
        d.handle_mouse(mouse(Press(Button), 0, 0)),
        DialogOutcome::Pending
    );
    let Result::Properties(changes) = submit(&mut d) else {
        panic!()
    };
    assert_eq!(changes["title"], PropChange::Set(VERBATIM.into()));
    assert_eq!(changes["creator"], PropChange::Clear);
    assert_eq!(changes["subject"], PropChange::Keep);
    assert_eq!(changes.len(), 11);
    d.handle_mouse(mouse(Press(Button), clear.x, clear.y));
    let draft = d.fields[1].value.clone();
    assert_eq!(d.handle_key(key(Esc)), DialogOutcome::Cancelled);
    assert_eq!(d.fields[1].value, draft);
    assert_eq!(source.creator.as_deref(), Some("작가"));
    assert_eq!(source.title, None);
}

#[test]
fn mid_line_ime_backspace_click_and_focus_flush() {
    let mut d = FormDialog::new(Kind::DocumentProperties);
    d.handle_paste("가\r\nZ");
    draw(&mut d, 80, 24);
    let r = target(&d, DialogHit::Field(0));
    d.handle_mouse(mouse(Press(Button), r.x + 1, r.y));
    assert_eq!(d.editor.caret, "가".len());
    for k in [F(2), Char('g'), Char('k'), Char('s')] {
        d.handle_key(key(k));
    }
    assert_eq!(d.fields[0].value, "가한Z");
    assert!(d.editor.composing());
    d.handle_key(key(Backspace));
    assert_eq!(d.fields[0].value, "가하Z");
    d.handle_key(key(Char('s')));
    d.handle_key(key(Tab));
    assert!(!d.editor.composing());
    d.handle_key(key(Char('r')));
    d.handle_key(key(Char('k')));
    assert_eq!(d.fields[1].value, "가");
    d.handle_key(key(BackTab));
    assert_eq!(d.editor.caret, "가한".len());
    assert_eq!(d.fields[0].value, "가한Z");
    d.handle_paste("봄");
    assert_eq!(d.fields[0].value, "가한봄Z");
}

#[test]
fn multiline_wrap_click_paste_and_ctrl_enter() {
    let mut d = FormDialog::new(Kind::Textbox);
    d.handle_paste("가나다\r\nA; B = C");
    assert_eq!(d.handle_key(key(Enter)), DialogOutcome::Pending);
    d.handle_paste("Last");
    draw(&mut d, 80, 24);
    let r = target(&d, DialogHit::Field(0));
    d.handle_mouse(mouse(Press(Button), r.x + 1, r.y + 1));
    d.handle_key(key(Up));
    assert_eq!(d.editor.caret, "가".len());
    d.handle_key(key(Down));
    d.handle_paste("X");
    let Result::Textbox { text, .. } = submit(&mut d) else {
        panic!()
    };
    assert_eq!(text, "가나다\nA;X B = C\nLast");
    let mut d = FormDialog::new(Kind::Comment);
    draw(&mut d, 45, 18);
    let r = target(&d, DialogHit::Field(0));
    let prefix = "x".repeat(r.width as usize);
    d.handle_paste(&format!("{prefix}한끝"));
    draw(&mut d, 45, 18);
    d.handle_mouse(mouse(Press(Button), r.x + 1, r.y + 1));
    d.handle_paste("!");
    assert!(matches!(submit(&mut d),Result::Comment{text,..} if text.ends_with("한!끝")));
}

#[test]
fn protection_and_three_signed_save_choices() {
    let mut d = FormDialog::new(Kind::Protection);
    choose(&mut d, "Restriction", 1);
    assert_eq!(
        submit(&mut d),
        Result::Protection {
            kind: Some(ProtectionKind::Comments),
            force_unprotect: false
        }
    );
    choose(&mut d, "Restriction", 3);
    d.handle_key(key(Tab));
    d.handle_key(key(Char(' ')));
    assert_eq!(
        submit(&mut d),
        Result::Protection {
            kind: None,
            force_unprotect: true
        }
    );
    for (i, choice) in [
        SignedSaveChoice::SaveUnsignedCopy,
        SignedSaveChoice::OverwriteOriginal,
        SignedSaveChoice::Cancel,
    ]
    .into_iter()
    .enumerate()
    {
        let mut d = FormDialog::new(Kind::SignedSave);
        draw(&mut d, 80, 24);
        let r = target(&d, DialogHit::Choice(i));
        assert_eq!(
            d.handle_mouse(mouse(Press(Button), r.x, r.y)),
            DialogOutcome::Submitted(Box::new(Result::SignedSave(choice)))
        );
        let mut d = FormDialog::new(Kind::SignedSave);
        for _ in 0..i {
            d.handle_key(key(Right));
        }
        assert_eq!(submit(&mut d), Result::SignedSave(choice));
    }
}
#[test]
fn responsive_page_preview_scroll_inline_error_and_fixed_buttons() {
    let mut d = FormDialog::new(Kind::PageSetup);
    draw(&mut d, 81, 24);
    assert_eq!(d.columns(81), 2);
    assert_eq!(
        target(&d, DialogHit::Field(0)).y,
        target(&d, DialogHit::Field(1)).y
    );
    draw(&mut d, 80, 24);
    assert_eq!(d.columns(80), 1);
    assert_ne!(
        target(&d, DialogHit::Field(0)).y,
        target(&d, DialogHit::Field(1)).y
    );
    let apply = target(&d, DialogHit::Apply);
    let portrait = d.page_preview();
    choose(&mut d, "Orientation", 1);
    let landscape = d.page_preview();
    assert_ne!(portrait, landscape);
    d.field_mut("Columns").value = "3".into();
    assert_ne!(landscape, d.page_preview());
    d.field_mut("Section").value = "2".into();
    d.field_mut("Page background").value = "bad".into();
    assert_eq!(d.submit(), DialogOutcome::Pending);
    assert_eq!(d.fields[d.focus].label, "Page background");
    assert!(d.fields[d.focus].error.is_some());
    let buf = draw(&mut d, 80, 24);
    assert!(d.scroll > 0);
    assert_eq!(apply, target(&d, DialogHit::Apply));
    let r = target(&d, DialogHit::Field(d.focus));
    assert_eq!(buf[(r.x, r.y + 1)].symbol(), "U");
    d.field_mut("Page background").value = "#FEE101".into();
    assert!(
        matches!(submit(&mut d),Result::PageSetup{section_index:1,landscape:true,columns:3,page_bg:PropChange::Set(ref v),..} if v=="FEE101")
    );
}

#[test]
fn table_row_cell_and_watermark_fields() {
    let mut d = FormDialog::new(Kind::TableProps);
    choose(&mut d, "Alignment", 2);
    d.field_mut("Width").value = "120.5".into();
    d.field_mut("Borders").clear = true;
    assert!(matches!(
        submit(&mut d),
        Result::TableProps {
            align: PropChange::Set(bitefoundry_docx::ParagraphAlign::Center),
            width_mm: PropChange::Set(120.5),
            borders: PropChange::Clear,
            ..
        }
    ));
    let mut d = FormDialog::new(Kind::RowProps);
    d.handle_paste("7");
    choose(&mut d, "Rule", 2);
    choose(&mut d, "Repeat header", 1);
    assert!(matches!(
        submit(&mut d),
        Result::RowProps {
            height_mm: PropChange::Set(7.),
            repeat: Some(true),
            ..
        }
    ));
    let mut d = FormDialog::new(Kind::CellProps);
    choose(&mut d, "Direction", 1);
    d.field_mut("Left").value = "2.5".into();
    assert!(matches!(
        submit(&mut d),
        Result::CellProps {
            margins_mm: [
                PropChange::Keep,
                PropChange::Keep,
                PropChange::Keep,
                PropChange::Set(2.5)
            ],
            direction: PropChange::Set(_),
            ..
        }
    ));
    let mut d = FormDialog::new(Kind::Watermark);
    d.handle_paste(VERBATIM);
    choose(&mut d, "Scope", 1);
    assert!(
        matches!(submit(&mut d),Result::Watermark{section_index:None,text,diagonal:true,semitransparent:true,..} if text==VERBATIM)
    );
}
#[test]
fn styles_and_defaults_keep_independent_fields() {
    let mut d = FormDialog::new(Kind::StyleEditor);
    d.handle_paste("A1");
    d.field_mut("Name").value = VERBATIM.into();
    d.field_mut("Size").value = "10.25".into();
    assert_eq!(d.submit(), DialogOutcome::Pending);
    assert_eq!(d.fields[d.focus].label, "Size");
    d.field_mut("Size").value = "10.5".into();
    choose(&mut d, "Kind", 1);
    assert!(
        matches!(submit(&mut d),Result::UpsertStyle{name:Some(name),settings,is_character:true,next:None,..} if name==VERBATIM&&settings.font_size_half_pt==Some(21))
    );
    let mut d = FormDialog::new(Kind::DocDefaults);
    d.handle_paste("My Font");
    d.handle_key(key(Tab));
    d.handle_paste("서체");
    assert!(
        matches!(submit(&mut d),Result::SetDocDefaults(v) if v.font.as_deref()==Some("My Font")&&v.east_asia_font.as_deref()==Some("서체"))
    );
}
#[test]
fn chart_grid_tsv_blank_points_and_workbook_mode() {
    let mut d = FormDialog::new(Kind::ChartData);
    d.handle_paste(VERBATIM);
    d.handle_key(key(Tab));
    d.handle_key(key(Up));
    d.handle_paste("Category\tEast\tWest\r\nJan\t21\t\r\nFeb\t\t32\r\n");
    draw(&mut d, 80, 24);
    let c = target(&d, DialogHit::Cell(1, 1));
    d.handle_mouse(mouse(Press(Button), c.x, c.y));
    d.handle_key(key(Char('x')));
    assert_eq!(d.submit(), DialogOutcome::Pending);
    assert!(d.field("Data").error.is_some());
    d.handle_key(key(Backspace));
    let Result::ChartData {
        title,
        categories,
        series,
        replace_workbook,
        ..
    } = submit(&mut d)
    else {
        panic!()
    };
    assert_eq!(title, VERBATIM);
    assert_eq!(categories, ["Jan", "Feb"]);
    assert_eq!(series[0].name.as_deref(), Some("East"));
    assert_eq!(series[0].values, ["21", ""]);
    assert_eq!(series[1].values, ["", "32"]);
    assert!(!replace_workbook);
    choose(&mut d, "Update", 1);
    assert_eq!(d.submit(), DialogOutcome::Pending);
    d.handle_paste("a; b.xlsx");
    assert!(
        matches!(submit(&mut d),Result::ChartData{replace_workbook:true,workbook:Some(s),..} if s=="a; b.xlsx")
    );
}
#[test]
fn equation_chips_links_bookmarks_and_fields() {
    let mut d = FormDialog::new(Kind::Equation);
    draw(&mut d, 80, 24);
    for i in 0..5 {
        target(&d, DialogHit::Chip(i));
    }
    let r = target(&d, DialogHit::Chip(1));
    d.handle_mouse(mouse(Press(Button), r.x, r.y));
    d.handle_paste("x");
    assert_eq!(
        submit(&mut d),
        Result::Equation {
            latex: r"\sqrt{x}".into(),
            display: false
        }
    );
    let mut d = FormDialog::new(Kind::Hyperlink);
    d.handle_paste(VERBATIM);
    choose(&mut d, "Kind", 2);
    d.handle_key(key(Tab));
    d.handle_paste("Here");
    assert_eq!(
        submit(&mut d),
        Result::Hyperlink {
            display: VERBATIM.into(),
            target: "#Here".into(),
            remove: false
        }
    );
    let mut d = FormDialog::new(Kind::Bookmark);
    d.handle_paste("Here");
    assert_eq!(submit(&mut d), Result::Bookmark("Here".into()));
    let mut d = FormDialog::new(Kind::InsertField);
    d.bookmarks(vec!["A".into(), "B".into()]);
    choose(&mut d, "Field", 1);
    choose(&mut d, "Bookmark", 1);
    d.field_mut("Cached text").value = VERBATIM.into();
    assert_eq!(
        submit(&mut d),
        Result::InsertField {
            instruction: "REF B".into(),
            cached: VERBATIM.into()
        }
    );
}
#[test]
fn images_notes_controls_and_preferences() {
    let mut d = FormDialog::new(Kind::InsertImage);
    d.handle_paste("semi;colon.png");
    d.handle_key(key(Tab));
    d.handle_paste(VERBATIM);
    assert!(
        matches!(submit(&mut d),Result::InsertImage{alt,path,lock_aspect:true,..} if alt==VERBATIM&&path=="semi;colon.png")
    );
    let mut d = FormDialog::new(Kind::ResizeImage);
    d.field_mut("Width").value = "25.4".into();
    assert!(matches!(
        submit(&mut d),
        Result::ResizeImage { width_mm: 25.4, .. }
    ));
    let mut d = FormDialog::new(Kind::Note);
    d.handle_paste("한글\nsecond");
    d.handle_key(key(Tab));
    d.handle_key(key(Tab));
    d.handle_key(key(Char(' ')));
    assert!(matches!(submit(&mut d),Result::Note{rich_story:true,text,..} if text=="한글\nsecond"));
    let mut d = FormDialog::new(Kind::ContentControl);
    choose(&mut d, "Kind", 3);
    d.focus_field(5);
    d.handle_paste("a;b\nc=d");
    assert!(
        matches!(submit(&mut d),Result::InsertSdt{kind:SdtInsertKind::Dropdown{options,..},..} if options[0].value=="a;b"&&options[1].value=="c=d")
    );
    let mut d = FormDialog::new(Kind::Preferences);
    choose(&mut d, "Ruler", 1);
    d.handle_key(key(Tab));
    d.handle_key(key(Char(' ')));
    assert!(matches!(
        submit(&mut d),
        Result::Preferences {
            show_mini_bar: false,
            ruler_unit: docx_cli::canvas::chrome_contract::RulerUnit::Inch,
            ..
        }
    ));
}
#[test]
fn restart_spacing_and_jump() {
    let mut d = FormDialog::new(Kind::RestartList);
    d.fields[0].value = "-1".into();
    assert_eq!(d.submit(), DialogOutcome::Pending);
    d.fields[0].value = "0".into();
    assert_eq!(submit(&mut d), Result::RestartList { start: 0 });
    let mut d = FormDialog::new(Kind::LetterSpacing);
    assert_eq!(submit(&mut d), Result::LetterSpacing(PropChange::Keep));
    d.handle_paste("-10");
    assert_eq!(submit(&mut d), Result::LetterSpacing(PropChange::Set(-10)));
    d.handle_key(KeyEvent::new(Delete, KeyModifiers::CONTROL));
    assert_eq!(submit(&mut d), Result::LetterSpacing(PropChange::Clear));
    let mut d = FormDialog::new(Kind::GoTo);
    assert_eq!(submit(&mut d), Result::GoTo(Destination::Page(1)));
    choose(&mut d, "Kind", 1);
    assert_eq!(submit(&mut d), Result::GoTo(Destination::Section(0)));
    d.bookmarks(vec!["Here".into()]);
    choose(&mut d, "Kind", 1);
    assert_eq!(
        submit(&mut d),
        Result::GoTo(Destination::Bookmark("Here".into()))
    );
}

#[test]
fn find_non_modal_counter_replace_keyboard_mouse_and_ime() {
    let mut bar = FindBar::default();
    bar.current = 2;
    bar.total = 9;
    bar.handle_paste("가Z");
    let mut buf = Buffer::empty(AREA);
    let mut hits = HitMap::new();
    let r = bar.render(&mut buf, AREA, &styles(), &mut hits);
    assert_eq!(r.right(), AREA.right());
    assert_eq!(r.height, 1);
    let field = hits
        .find_rect(|h| *h == ChromeHit::FindControl("find"))
        .unwrap();
    bar.click("find", field.x + 1, field.y);
    for k in [F(2), Char('g'), Char('k'), Char('s')] {
        bar.handle_key(key(k));
    }
    assert_eq!(bar.query, "가한Z");
    assert_eq!(bar.handle_key(key(Enter)), FindAction::Next);
    assert_eq!(
        bar.handle_key(KeyEvent::new(Enter, KeyModifiers::SHIFT)),
        FindAction::Previous
    );
    bar.handle_key(key(Tab));
    bar.handle_paste("new");
    assert_eq!(bar.replacement, "new");
    assert_eq!(bar.render(&mut buf, AREA, &styles(), &mut hits).height, 2);
    assert_eq!(bar.handle_key(key(Enter)), FindAction::Replace);
    assert_eq!(
        bar.handle_key(KeyEvent::new(Char('a'), KeyModifiers::ALT)),
        FindAction::ReplaceAll
    );
    for control in ["case", "word"] {
        let r = hits
            .find_rect(|h| *h == ChromeHit::FindControl(control))
            .unwrap();
        assert_eq!(bar.click(control, r.x, r.y), FindAction::Changed);
    }
    assert!(bar.case_sensitive && bar.whole_word);
    assert_eq!(bar.handle_key(key(Esc)), FindAction::Close)
}
#[test]
fn mini_bar_survives_formatting_and_hides_for_overlap_top_or_typing() {
    let mut bar = SelectionMiniBar::default();
    let mut buf = Buffer::empty(AREA);
    let mut hits = HitMap::new();
    bar.show(Rect::new(110, 10, 5, 2));
    let r = bar.render(&mut buf, AREA, &styles(), &mut hits, &[]);
    assert_eq!(r.y, 9);
    assert_eq!(r.right(), AREA.right());
    assert_eq!(hits.len(), 9);
    assert_eq!(
        hits.hit_ref(r.x, r.y),
        Some(&ChromeHit::MiniBar(RibbonCommand::Bold))
    );
    assert_eq!(bar.render(&mut buf, AREA, &styles(), &mut hits, &[]), r);
    assert_eq!(
        bar.render(&mut buf, AREA, &styles(), &mut hits, &[r]),
        Rect::ZERO
    );
    bar.show(Rect::new(0, 0, 2, 2));
    assert_eq!(bar.render(&mut buf, AREA, &styles(), &mut hits, &[]).y, 2);
    for k in [Esc, Char('a')] {
        bar.show(Rect::new(1, 1, 3, 1));
        bar.handle_key(key(k));
        assert_eq!(
            bar.render(&mut buf, AREA, &styles(), &mut hits, &[]),
            Rect::ZERO
        );
    }
    bar.show(Rect::ZERO);
    assert_eq!(
        bar.render(&mut buf, AREA, &styles(), &mut hits, &[]),
        Rect::ZERO
    );
}

#[test]
fn existing_chart_preserves_series_and_decimal_spelling() {
    use bitefoundry_docx::types::{ChartSeries, ChartSummary};
    let chart = ChartSummary {
        title: Some(VERBATIM.into()),
        categories: vec!["First".into(), String::new(), "Last".into()],
        series: vec![ChartSeries {
            name: None,
            values: vec!["1.00000000000000001".into(), String::new(), "2".into()],
        }],
        ..Default::default()
    };
    let mut d = FormDialog::chart(&chart);
    d.handle_key(key(Tab));
    d.handle_paste("First\t1\t2");
    assert!(d.field("Data").error.is_some());
    let Result::ChartData {
        title,
        categories,
        series,
        ..
    } = submit(&mut d)
    else {
        panic!()
    };
    assert_eq!(title, VERBATIM);
    assert_eq!(series.len(), 1);
    assert_eq!(categories, chart.categories);
    assert_eq!(series[0].name, None);
    assert_eq!(series[0].values, chart.series[0].values);
}

#[test]
fn all_dialogs_clip_to_the_viewport_and_cancel_without_applying() {
    use Kind::*;
    for kind in [
        DocumentProperties,
        Protection,
        SignedSave,
        PageSetup,
        TableProps,
        RowProps,
        CellProps,
        Watermark,
        StyleEditor,
        DocDefaults,
        ChartData,
        Equation,
        Hyperlink,
        Bookmark,
        InsertField,
        Textbox,
        InsertImage,
        ResizeImage,
        Comment,
        Note,
        ContentControl,
        RestartList,
        LetterSpacing,
        GoTo,
        Preferences,
    ] {
        let mut d = FormDialog::new(kind);
        for (w, h) in [(160, 45), (120, 36), (80, 24), (70, 20), (120, 12)] {
            draw(&mut d, w, h);
            assert!(!d.rect.is_empty());
            assert!(!d.hits.is_empty());
            let before = d
                .fields
                .iter()
                .map(|f| (f.kind.clone(), f.value.clone()))
                .collect::<Vec<_>>();
            assert_eq!(d.handle_key(key(Esc)), DialogOutcome::Cancelled);
            for (field, (k, v)) in d.fields.iter().zip(before) {
                assert_eq!(field.kind, k);
                assert_eq!(field.value, v)
            }
        }
    }
}
#[test]
fn long_text_click_uses_the_rendered_column_when_scrolled() {
    let mut bar = FindBar::default();
    let mut buf = Buffer::empty(AREA);
    let mut hits = HitMap::new();
    bar.handle_paste(&"A".repeat(100));
    bar.handle_key(key(Home));
    bar.render(&mut buf, AREA, &styles(), &mut hits);
    let field = hits
        .find_rect(|h| *h == ChromeHit::FindControl("find"))
        .unwrap();
    bar.click("find", field.x + 2, field.y);
    assert_eq!(bar.editor.caret, 2);
    bar.handle_key(key(End));
    bar.render(&mut buf, AREA, &styles(), &mut hits);
    bar.click("find", field.right() - 2, field.y);
    assert_eq!(bar.editor.caret, 99);
}
