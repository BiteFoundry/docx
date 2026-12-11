use anyhow::bail;
use docx_cli::{
    ops,
    pdf::{export_docx_to_pdf, start_page, with_clip},
};
use krilla::{
    geom::{PathBuilder, Rect},
    Document,
};
use tempfile::tempdir;

#[test]
fn with_clip_pops_surface_stack_on_error_without_krilla_drop_panic() {
    let mut doc = Document::new();
    let mut page = start_page(&mut doc, 595.0, 842.0).unwrap();
    let mut pb = PathBuilder::new();
    pb.push_rect(Rect::from_xywh(10.0, 10.0, 100.0, 50.0).unwrap());
    let clip = pb.finish().unwrap();

    // Returning Err inside a nested clipped closure must still pop every push before Surface drops.
    let err = {
        let mut surface = page.surface();
        with_clip(&mut surface, &clip, |surface| {
            with_clip(surface, &clip, |_| bail!("simulated cell draw error"))
        })
    };
    assert!(err.is_err());
    assert!(err.unwrap_err().to_string().contains("simulated cell draw"));
    page.finish();
    assert!(doc.finish().is_ok());
}

#[test]
fn pdf_export_handles_unmapped_glyphs_and_emojis_inside_tables_without_panicking() {
    let tmp = tempdir().unwrap();
    let docx_path = tmp.path().join("symbols.docx");
    let pdf_path = tmp.path().join("symbols.pdf");

    // Private-Use-Area code point U+E000 has glyph_id == 0 on standard system fonts;
    // emojis like 🔴 also map to glyph_id == 0 on headless Linux without an emoji font.
    let md = "# Risk Matrix\n\n| Area | Status | Notes |\n|---|---|---|\n| Auth | \u{1F534} High | Unmapped \u{E000} marker |\n| PDF | \u{26A0}\u{FE0F} Check | Korean 한글 text |\n";

    ops::import_md_str(md, &docx_path).unwrap();
    let doc = ops::open(&docx_path).unwrap();
    let out = export_docx_to_pdf(&doc, Some(&docx_path), &pdf_path).unwrap();
    assert!(out.pages >= 1);
    assert!(out.bytes_written > 100);
    let pdf_bytes = std::fs::read(&pdf_path).unwrap();
    assert!(pdf_bytes.starts_with(b"%PDF-"));
}
