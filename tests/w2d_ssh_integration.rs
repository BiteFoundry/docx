use bitefoundry_docx::{DocxDocument, OpcConfig};
use bitefoundry_media::{
    encode_iterm2_rgba, ImageProtocolPreference as Preference, PixelLayerTracker,
    TerminalGraphicsCaps,
    TerminalImageProtocol::{self as Protocol, Halfblock, ITerm2, Kitty, Sixel},
};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use clap::Parser;
use crossterm::event::{
    KeyCode::{Char, Enter, F},
    KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use docx_cli::{
    canvas::{
        chrome_contract::RibbonCommand as Cmd,
        dialog::FieldKind,
        pixel_compositor::{
            PixelCompositor,
            RegionId::{self, Doc, Top},
        },
        CanvasApp, CanvasLaunch,
    },
    cli::{Cli, Command},
    tui::{apply_text_return_to_view_state, App},
};
use ratatui::{backend::TestBackend, layout::Rect, Terminal};

#[path = "support/forms.rs"]
mod forms;
use forms::submit_form;

#[test]
fn interactive_commands_parse_protocol() {
    for args in [
        vec!["docx"],
        vec!["docx", "open", "a.docx"],
        vec!["docx", "new"],
    ] {
        let parse = |value: Option<&str>| {
            Cli::try_parse_from(
                args.iter()
                    .copied()
                    .chain(value.into_iter().flat_map(|v| ["--protocol", v])),
            )
            .map(|cli| match cli.command {
                None => cli.protocol,
                Some(Command::Open { protocol, .. }) => protocol,
                Some(Command::New(a)) => a.protocol,
                _ => unreachable!(),
            })
        };
        assert_eq!(parse(None).unwrap(), Preference::Auto);
        for value in ["auto", "kitty", "sixel", "iterm2", "halfblock"] {
            assert_eq!(parse(Some(value)).unwrap().as_str(), value);
        }
        assert!(parse(Some("bogus")).is_err());
    }
}

fn compositor(cols: u16, rows: u16, cell: (u16, u16)) -> PixelCompositor {
    let mut c = PixelCompositor::default();
    c.set_tmux_passthrough(true);
    let region = c.region_mut(Doc);
    region.resize(Rect::new(3, 5, cols, rows), cell, [255; 4]);
    let mut seed = 7u32;
    for b in &mut region.base_rgba {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        *b = (seed >> 24) as u8;
    }
    c
}

fn emit(c: &mut PixelCompositor, protocol: Protocol, cuts: &[Rect]) -> String {
    let mut out = Vec::new();
    c.emit(&mut out, protocol, &mut PixelLayerTracker::new(), cuts)
        .unwrap();
    String::from_utf8(out).unwrap()
}

const DCS: &str = "\x1bPtmux;";
const END: &str = "\x1b\\";
const CUP: &str = "\x1b[6;4H";

#[test]
fn kitty_positions_once_and_wraps_each_apc() {
    let frame = emit(&mut compositor(80, 2, (8, 16)), Kitty, &[]);
    let payloads = frame.strip_prefix(CUP).unwrap();
    assert!(payloads.starts_with(DCS));
    assert!(payloads.matches(DCS).count() > 1);
    for chunk in payloads.split(DCS).skip(1) {
        let apc = chunk
            .strip_prefix("\x1b\x1b_G")
            .unwrap()
            .strip_suffix("\x1b\x1b\\\x1b\\")
            .unwrap();
        assert!(!apc.contains('\x1b'));
    }
}

#[test]
fn iterm2_splits_wide_single_row_into_exact_column_tiles() {
    let mut c = compositor(1025, 1, (8, 16));
    let frame = emit(&mut c, ITerm2, &[]);
    let mut tiles = frame.split_terminator(END);
    for (x, w) in [(0, 512), (512, 513)] {
        let tile = tiles.next().unwrap();
        assert!(tile.len() + END.len() < 1024 * 1024);
        let osc = tile
            .strip_prefix(&format!("\x1b[6;{}H{DCS}\x1b", x + 4))
            .unwrap();
        assert!(osc.len() <= 512 * 1024);
        let rgba: Vec<_> = c
            .region(Doc)
            .base_rgba
            .as_chunks::<{ 1025 * 32 }>()
            .0
            .iter()
            .flat_map(|row| &row[x * 32..(x + w) * 32])
            .copied()
            .collect();
        assert_eq!(
            osc,
            encode_iterm2_rgba(&rgba, (w * 8) as u32, 16, w as u16, 1).unwrap()
        );
    }
    assert!(tiles.next().is_none());
}

#[test]
fn sixel_positions_outside_the_wrapped_strip() {
    let mut c = compositor(4, 2, (8, 12));
    let frame = emit(&mut c, Sixel, &[]);
    assert!(frame.starts_with(&format!("{CUP}{DCS}\x1b\x1bP0;1;q")));
    assert!(frame.ends_with("\x1b\x1b\\\x1b\\"));
    assert!(emit(&mut c, Sixel, &[]).is_empty());
}

fn deletion(id: u32) -> String {
    format!("{DCS}\x1b\x1b_Ga=d,d=I,i={id},q=2\x1b\x1b\\{END}")
}

#[test]
fn cleanup_deletes_only_owned_bands_and_pieces() {
    let mut c = compositor(8, 4, (8, 16));
    c.region_mut(Top)
        .resize(Rect::new(0, 0, 10, 5), (8, 16), [255; 4]);
    let cut = Rect::new(5, 5, 1, 4);
    emit(&mut c, Kitty, &[cut]);
    assert_eq!(c.piece_count(), 2);
    assert_eq!(c.region(Top).placed_bands(), 2);
    let mut out = Vec::new();
    c.delete_all_kitty(&mut out).unwrap();
    assert_eq!(
        String::from_utf8(out).unwrap(),
        [15000, 15001, 14300, 14301].map(deletion).concat()
    );
    assert_eq!(c.piece_count(), 0);
    assert_eq!(c.region(Top).placed_bands(), 0);
    assert!(emit(&mut c, Kitty, &[cut]).contains("\x1b\x1b_Gf="));
    let recut = emit(&mut c, Kitty, &[]);
    assert!(recut.starts_with(&(deletion(14300) + &deletion(14301))));
}

#[test]
fn oversized_surfaces_skip_allocation_and_recover() {
    let mut c = compositor(4, 4, (8, 16));
    let huge = Rect::new(0, 0, u16::MAX, u16::MAX);
    c.composite_overlay(huge, |_| panic!("oversized overlay drawn"));
    c.region_mut(Doc).resize(huge, (u16::MAX, u16::MAX), [0; 4]);
    assert!(c.region(Doc).base_rgba.is_empty());
    assert!(emit(&mut c, Kitty, &[]).is_empty());
    c.region_mut(Doc)
        .resize(Rect::new(1, 1, 2, 2), (8, 16), [0; 4]);
    assert!(!emit(&mut c, Kitty, &[]).is_empty());
}

fn canvas() -> CanvasApp {
    CanvasApp::new(
        DocxDocument::create_blank().unwrap(),
        CanvasLaunch {
            path: None,
            author: "test".into(),
            caps: TerminalGraphicsCaps {
                protocol: Kitty,
                cell_px: (8, 16),
                cell_px_exact: true,
            },
            pending_edits: vec![],
            hangul_mode: false,
            dirty: false,
            view_state: None,
        },
        (110, 32),
    )
}

#[test]
fn canvas_leave_in_tmux_never_deletes_other_panes() {
    let mut a = canvas();
    a.set_tmux_passthrough(true);
    let mut frame = Vec::new();
    a.emit_frame(&mut frame).unwrap();
    let frame = String::from_utf8(frame).unwrap();
    assert!(frame.contains(DCS) && !frame.contains("a=d,d=A"));
    let mut expected = String::new();
    for id in RegionId::ALL {
        for n in 0..a.pixels().region(id).placed_bands() {
            expected.push_str(&deletion(id.kitty_base() + u32::from(n)));
        }
    }
    assert!(!expected.is_empty());
    let mut out = Vec::new();
    a.leave(&mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), expected);
}

#[test]
fn editing_only_color_preserves_inheritance_and_undo_restores_source() {
    let mut a = canvas();
    a.dispatch_command(Cmd::UpsertStyle);
    submit_form(&mut a, &[("ID", "Normal"), ("Bold", "Yes")]);
    a.dispatch_command(Cmd::UpsertStyle);
    submit_form(
        &mut a,
        &[
            ("ID", "Pull"),
            ("Name", "Pull"),
            ("Based on", "Normal"),
            ("Underline", "Yes"),
        ],
    );
    let before = a.docx().to_zip_bytes().unwrap();
    a.dispatch_command(Cmd::StylePicker);
    a.popover.as_mut().unwrap().handle_paste("Pull");
    a.chrome();
    let r = a.popover.as_ref().unwrap().rect;
    a.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: r.x + r.width / 2,
        row: r.bottom() - 1,
        modifiers: KeyModifiers::NONE,
    });
    let d = a.form_dialog.as_ref().unwrap();
    assert_eq!(d.field("ID").value, "Pull");
    for (label, expected) in [("Bold", "Keep"), ("Underline", "Yes")] {
        let FieldKind::Select { options, selected } = &d.field(label).kind else {
            panic!()
        };
        assert_eq!(options[*selected], expected);
    }
    submit_form(&mut a, &[("Color", "123456")]);
    let reopened =
        DocxDocument::from_bytes(a.docx().to_zip_bytes().unwrap(), OpcConfig::default()).unwrap();
    let own = reopened.style_own_run_props("Pull", false).unwrap();
    assert_eq!(own.bold, None);
    assert_eq!(own.underline, Some(true));
    assert_eq!(own.color.as_deref(), Some("123456"));
    assert!(
        reopened
            .styles()
            .iter()
            .find(|s| s.id == "Pull")
            .unwrap()
            .bold
    );
    a.handle_key(KeyEvent::new(Char('z'), KeyModifiers::CONTROL));
    assert_eq!(a.docx().to_zip_bytes().unwrap(), before);
}

fn screen(a: &mut App) -> String {
    let mut t = Terminal::new(TestBackend::new(110, 10)).unwrap();
    t.draw(|f| a.draw(f)).unwrap();
    t.backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect()
}

#[test]
fn f6_failure_preserves_the_editor_and_success_returns_its_cursor() {
    let mut a = App::from_doc(
        "test".into(),
        DocxDocument::create_blank().unwrap(),
        SemanticStyles::new(editorial_dark()),
        true,
        false,
    );
    let original = a.doc().source_bytes().to_vec();
    for k in [Char('i'), Char('x'), Enter] {
        a.handle_key(k.into());
    }
    let edited = a.doc().source_bytes().to_vec();
    assert!(edited != original && a.is_dirty());
    let cursor = a.cursor_path().unwrap().to_owned();
    a.state.set_search_query("x");
    let scroll = a.state.scroll;
    a.handle_key(F(6).into());
    assert!(a.switch_to_canvas);
    assert!(!a.retry_canvas(|| Halfblock));
    assert!(!a.switch_to_canvas && a.is_dirty());
    assert_eq!(a.cursor_path(), Some(cursor.as_str()));
    assert_eq!(a.doc().source_bytes(), edited);
    assert_eq!(a.state.search_query, "x");
    assert_eq!(a.state.scroll, scroll);
    assert!(screen(&mut a).contains("No pixel graphics detected. F6"));
    a.handle_key(Char('u').into());
    assert_eq!(a.doc().source_bytes(), original);
    a.handle_key(F(6).into());
    assert!(a.retry_canvas(|| Kitty));
    let mut view = None;
    apply_text_return_to_view_state(&mut view, &a);
    assert_eq!(view.unwrap().cursor_path.as_deref(), a.cursor_path());

    a.set_read_only("unapplied edits");
    a.handle_key(F(6).into());
    assert!(!a.retry_canvas(|| Halfblock));
    a.handle_key(Char('e').into());
    assert!(a.prompt_text().is_none());
    assert!(screen(&mut a).contains("unapplied edits"));
}
