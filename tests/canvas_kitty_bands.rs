//! Kitty graphics: the canvas goes out as 4-row image bands and only the changed ones are sent.

use bitefoundry_docx::DocxDocument;
use bitefoundry_media::{emit_kitty_dirty_bands, KITTY_BAND_ROWS};
use bitefoundry_media::{kitty_cleanup_sequence, TerminalGraphicsCaps, TerminalImageProtocol};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use docx_cli::canvas::render::ViewportTransform;
use docx_cli::canvas::{CanvasApp, CanvasLaunch};

/// 41 canvas rows: ten bands of four and a last one of a single row.
const TERM: (u16, u16) = (110, 43);
const CELL_PX: (u16, u16) = (10, 20);
const HEAD: &str = "\x1b_Gf=100,a=T,q=2,";
const DELETE_ALL: &str = "\x1b_Ga=d,d=A,q=2\x1b\\";

fn vt() -> ViewportTransform {
    let vt = ViewportTransform::new(TERM, CELL_PX, false, 0);
    assert_eq!((vt.canvas_rows, vt.canvas_rows % KITTY_BAND_ROWS), (41, 1));
    vt
}

/// A white canvas, the terminal that shows it and the bytes that put it there.
fn shown(vt: &ViewportTransform) -> (Vec<u8>, Vec<u8>, String) {
    let cur = vec![0xFF; (vt.px_w * vt.px_h * 4) as usize];
    let (mut prev, mut out) = (Vec::new(), Vec::new());
    let sent = emit_kitty_dirty_bands(&mut out, &cur, &mut prev, vt.band_geom()).unwrap();
    assert_eq!(sent, (41, out.len()));
    (cur, prev, String::from_utf8(out).unwrap())
}

/// Sets one pixel of canvas row `row` and sends what changed.
fn touch(row: usize, vt: &ViewportTransform) -> (u16, String) {
    let (mut cur, mut prev, _) = shown(vt);
    cur[row * (vt.px_w * vt.cell_h * 4) as usize + 8] = 0;
    let mut out = Vec::new();
    let (rows, bytes) = emit_kitty_dirty_bands(&mut out, &cur, &mut prev, vt.band_geom()).unwrap();
    assert_eq!((bytes, &prev), (out.len(), &cur));
    (rows, String::from_utf8(out).unwrap())
}

fn base64_decode(text: &str) -> Vec<u8> {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let sextets = text
        .bytes()
        .filter_map(|b| TABLE.iter().position(|&t| t == b));
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0);
    for sextet in sextets {
        acc = (acc << 6) | sextet as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

#[test]
fn first_frame_sends_every_band_and_the_last_one_has_the_rows_left() {
    let vt = vt();
    let (cur, mut prev, out) = shown(&vt);
    assert_eq!(out.matches(HEAD).count(), 11);
    for band in 0..10 {
        let at = format!(
            "\x1b[{};1H{HEAD}i={},c=110,r=4,C=1,m=",
            band * 4 + 2,
            4300 + band
        );
        assert!(out.contains(&at), "band {band}");
    }
    assert!(out.contains(&format!("\x1b[42;1H{HEAD}i=4310,c=110,r=1,C=1,m=")));
    // The same frame again sends nothing.
    let mut idle = Vec::new();
    let sent = emit_kitty_dirty_bands(&mut idle, &cur, &mut prev, vt.band_geom()).unwrap();
    assert_eq!((sent, idle.len()), ((0, 0), 0));
}

#[test]
fn one_changed_row_sends_one_band() {
    let vt = vt();
    let (rows, out) = touch(5, &vt);
    assert_eq!((rows, out.matches("i=43").count()), (4, 1));
    assert!(out.starts_with(&format!("\x1b[6;1H{HEAD}i=4301,c=110,r=4,C=1,m=")));

    let (rows, out) = touch(40, &vt);
    assert_eq!((rows, out.matches("i=43").count()), (1, 1));
    assert!(out.starts_with(&format!("\x1b[42;1H{HEAD}i=4310,c=110,r=1,C=1,m=")));
}

#[test]
fn a_band_is_a_png_of_its_rows_in_chunks_of_4096() {
    let vt = vt();
    let (mut cur, mut prev, _) = shown(&vt);
    // Noise in rows 4..8 that does not compress into one chunk.
    let row_bytes = (vt.px_w * vt.cell_h * 4) as usize;
    let mut seed = 1u32;
    for byte in &mut cur[4 * row_bytes..8 * row_bytes] {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *byte = (seed >> 24) as u8;
    }
    let mut out = Vec::new();
    emit_kitty_dirty_bands(&mut out, &cur, &mut prev, vt.band_geom()).unwrap();
    let out = String::from_utf8(out).unwrap();
    let chunks: Vec<(&str, &str)> = out
        .split("\x1b_G")
        .skip(1)
        .map(|apc| apc.strip_suffix("\x1b\\").unwrap().split_once(';').unwrap())
        .collect();
    assert!(chunks.len() > 2);
    let last = chunks.len() - 1;
    for (n, (keys, data)) in chunks.iter().enumerate() {
        let more = u8::from(n < last);
        if n == 0 {
            assert_eq!(
                *keys,
                format!("f=100,a=T,q=2,i=4301,c=110,r=4,C=1,m={more}")
            );
        } else {
            assert_eq!(*keys, format!("q=2,m={more}"));
        }
        assert!(data.len() == 4096 || (n == last && data.len() <= 4096));
    }
    let data: String = chunks.iter().map(|(_, data)| *data).collect();
    let band = image::load_from_memory(&base64_decode(&data))
        .unwrap()
        .into_rgba8();
    assert_eq!((band.width(), band.height()), (vt.px_w, 4 * vt.cell_h));
    assert_eq!(band.as_raw()[..], cur[4 * row_bytes..8 * row_bytes]);
}

#[test]
fn the_app_sends_changed_bands_and_deletes_them_on_resize_and_on_leaving() {
    let launch = CanvasLaunch {
        path: None,
        author: "tester".to_string(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Kitty,
            cell_px: CELL_PX,
            cell_px_exact: true,
        },
        pending_edits: Vec::new(),
        hangul_mode: false,
        dirty: false,
        view_state: None,
    };
    let mut app = CanvasApp::new(DocxDocument::create_blank().unwrap(), launch, TERM);
    let frame = |app: &mut CanvasApp| {
        let mut out = Vec::new();
        app.emit_frame(&mut out).unwrap();
        String::from_utf8_lossy(&out).into_owned()
    };
    let first = frame(&mut app);
    assert_eq!(first.matches(HEAD).count(), 22);
    for (base, count, last) in [
        (4300, 9, 3),
        (15000, 1, 4),
        (15200, 10, 1),
        (15400, 1, 2),
        (15600, 1, 2),
    ] {
        for i in 0..count {
            let band = first
                .split_once(&format!("{HEAD}i={},", base + i))
                .unwrap()
                .1;
            assert!(band
                .split_once(';')
                .unwrap()
                .0
                .contains(&format!(",r={},", if i + 1 == count { last } else { 4 })));
        }
    }
    assert!(!first.contains(DELETE_ALL), "nothing to delete yet");
    assert!(frame(&mut app).is_empty(), "an idle frame");

    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    let typed = frame(&mut app).matches(&format!("{HEAD}i=43")).count();
    assert!((1..9).contains(&typed), "typing sent {typed} bands");

    // A width-only resize keeps the ten unchanged rail bands.
    app.resize(100, 43);
    let resized = frame(&mut app);
    let deleted = resized
        .find("d=I,i=4300,q=2")
        .expect("the bands are deleted");
    assert!(deleted < resized.find(HEAD).unwrap());
    assert_eq!(resized.matches(HEAD).count(), 12);
    assert!(resized.contains("i=4308,c=95,r=3,C=1,"));

    let mut bye = Vec::new();
    app.leave(&mut bye).unwrap();
    assert_eq!(bye, kitty_cleanup_sequence());
}
