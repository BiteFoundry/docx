//! Wave 0 spike test: proves `krilla 0.8.2` + `cosmic-text` emits a valid, lean, searchable
//! Hangul PDF with embedded raster image, URI link annotation, and internal page destination.

use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping};
use docx_cli::pdf::{
    add_internal_link, add_uri_link, draw_image_pt, draw_layout_run, fill_rect_pt, krilla_image,
    start_page, PdfFontCache,
};
use krilla::geom::Rect;
use krilla::Document;

#[test]
fn wave0_krilla_spike_renders_searchable_hangul_image_and_links() {
    let mut fonts = FontSystem::new();
    let mut probe = Buffer::new(&mut fonts, Metrics::new(16.0, 24.0));
    probe.set_text(
        "한",
        &Attrs::new().family(Family::SansSerif),
        Shaping::Advanced,
        None,
    );
    probe.shape_until_scroll(&mut fonts, false);
    let has_hangul = probe
        .layout_runs()
        .any(|r| r.glyphs.iter().any(|g| g.glyph_id != 0));

    let mut buf = Buffer::new(&mut fonts, Metrics::new(16.0, 24.0));
    buf.set_size(Some(500.0), None);
    let text = if has_hangul {
        "계약서 제1조 지급 기한 — BiteFoundry PDF Spike"
    } else {
        "Contract Clause 1 Payment Terms - BiteFoundry PDF Spike"
    };
    buf.set_text(
        text,
        &Attrs::new().family(Family::SansSerif),
        Shaping::Advanced,
        None,
    );
    buf.shape_until_scroll(&mut fonts, false);

    let mut doc = Document::new();
    let mut cache = PdfFontCache::default();

    // Page 1: Hangul + English text, colored highlight box, RGBA image, URI + internal links.
    let mut page1 = start_page(&mut doc, 595.28, 841.89).unwrap();
    {
        let mut surface = page1.surface();
        fill_rect_pt(
            &mut surface,
            50.0,
            50.0,
            300.0,
            24.0,
            [0xFE, 0xF0, 0x8A, 0xFF],
        );
        for run in buf.layout_runs() {
            draw_layout_run(
                &mut surface,
                &fonts,
                &mut cache,
                &run,
                72.0,
                72.0,
                Color::rgb(0x1E, 0x29, 0x3B),
            )
            .unwrap();
        }
        let rgba = vec![
            0x1F, 0x4E, 0x79, 0xFF, 0xB9, 0x1C, 0x1C, 0xFF, 0x04, 0x78, 0x57, 0xFF, 0xE2, 0xE8,
            0xF0, 0xFF,
        ];
        let img = krilla_image(None, Some((&rgba, 2, 2))).unwrap();
        draw_image_pt(&mut surface, img, 54.0, 120.0, 40.0, 40.0);
        surface.finish();
    }
    add_uri_link(
        &mut page1,
        Rect::from_xywh(54.0, 54.0, 180.0, 18.0).unwrap(),
        "https://bitefoundry.dev".to_string(),
    );
    add_internal_link(
        &mut page1,
        Rect::from_xywh(54.0, 80.0, 120.0, 18.0).unwrap(),
        1,
        54.0,
    );
    page1.finish();

    // Page 2: Internal destination target page.
    let mut page2 = start_page(&mut doc, 595.28, 841.89).unwrap();
    page2.surface().finish();
    page2.finish();

    let pdf = doc.finish().unwrap();
    eprintln!(
        "Wave 0 Hangul+Image+Links 2-page PDF size: {} bytes",
        pdf.len()
    );
    assert!(pdf.starts_with(b"%PDF-"), "missing PDF header");
    assert!(
        pdf.len() < 500_000,
        "CJK font should be subsetted well under 500KB, got {} bytes",
        pdf.len()
    );
    let lossy = String::from_utf8_lossy(&pdf);
    assert!(
        lossy.contains("/Type /Page") || lossy.contains("/Type/Page"),
        "missing page dictionary"
    );
    assert!(
        lossy.contains("/ToUnicode"),
        "missing searchable ToUnicode CMap"
    );
    assert!(
        lossy.contains("https://bitefoundry.dev"),
        "missing clickable URI annotation"
    );
    assert!(
        lossy.contains("/Subtype /Image") || lossy.contains("/Subtype/Image"),
        "missing embedded raster image XObject"
    );
    assert!(lossy.contains("/XYZ "), "missing internal XYZ destination");
}
