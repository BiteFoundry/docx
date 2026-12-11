use bitefoundry_docx::{GetContent, InlineSegment};
use docx_cli::ops;
use std::{fs, path::Path};

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/fidelity")
        .join(format!("{name}.docx"))
}

#[test]
fn review_ranges_point_comment_reply_and_changes_open() {
    let doc = ops::open(&fixture("fixture_01_review_comments")).unwrap();
    assert_eq!(doc.outline().paragraph_count, 11);
    assert_eq!(doc.revisions().len(), 7);
    let comments = doc.comments();
    assert_eq!(comments.len(), 3);
    assert_eq!(comments[0].quoted_text.as_deref(), Some("delivery window"));
    assert_eq!(comments[1].anchor_path.as_deref(), Some("/body/p[3]"));
    assert!(comments[1].resolved && comments[1].quoted_text.is_none());
    assert_eq!(comments[2].parent_id.as_deref(), Some("1"));
    assert_eq!(doc.evaluate_ref("bm_clause").as_deref(), Some("Clause B"));
    assert_eq!(
        doc.evaluate_ref("bm_intro").as_deref(),
        Some("Check delivery window before issue.")
    );
}

#[test]
fn letterhead_keeps_two_images_and_adjacent_cell_text() {
    let path = fixture("fixture_02_letterhead_table_cjk_emoji");
    let doc = ops::open(&path).unwrap();
    let headers = &doc.sections()[0].header_refs;
    assert_eq!(headers.len(), 1);
    assert_eq!(headers[0].part_path, "word/header1.xml");
    let logo = doc.read_part_bytes("word/media/logo.png").unwrap();
    let mark = doc.read_part_bytes("word/media/mark.png").unwrap();
    assert_ne!(logo, mark);
    let GetContent::Paragraph(picture) = ops::get(&path, Some("/body/p[2]")).unwrap() else {
        panic!("missing inline picture")
    };
    assert!(
        matches!(&picture.segments[..], [InlineSegment::Image { rel_id, part_path: Some(part), .. }]
        if rel_id == "rId1" && part == "word/media/mark.png")
    );
    let header_rels = doc.read_part_bytes("word/_rels/header1.xml.rels").unwrap();
    let rels = String::from_utf8(header_rels).unwrap();
    assert!(rels.contains("Id=\"rId1\"") && rels.contains("Target=\"media/logo.png\""));
    for (target, text) in [
        ("/body/tbl[1]/tr[1]/tc[1]/p[1]", "2026 제품 사양서"),
        (
            "/body/tbl[1]/tr[2]/tc[1]/p[1]",
            "Signal \u{E123} \u{E000} 🔴",
        ),
        ("/body/tbl[1]/tr[2]/tc[2]/p[1]", "NEIGHBOR_CELL_OK"),
        ("/body/tbl[1]/tr[3]/tc[2]/p[1]", "검토 완료"),
    ] {
        let GetContent::Paragraph(p) = ops::get(&path, Some(target)).unwrap() else {
            panic!("expected paragraph at {target}")
        };
        assert_eq!(p.text, text);
    }
}

#[test]
fn flow_has_a_cached_toc_for_two_heading_levels() {
    let doc = ops::open(&fixture("fixture_03_flow_toc_multipage")).unwrap();
    assert_eq!(doc.outline().body_paragraph_count, 68);
    let levels: Vec<_> = doc.outline().headings.iter().map(|h| h.level).collect();
    assert_eq!(levels, [1, 2]);
    let toc = doc.inspect_toc().unwrap();
    assert_eq!((toc.min_level, toc.max_level), (1, 3));
    assert!(toc.use_hyperlinks && toc.existing_entries >= 1);
}

#[test]
fn edited_packages_preserve_other_parts_and_render_all_pages() {
    let samples: [(&str, &[&str], usize); 3] = [
        (
            "fixture_01_review_comments",
            &["word/comments.xml", "word/commentsExtended.xml"],
            1,
        ),
        (
            "fixture_02_letterhead_table_cjk_emoji",
            &[
                "word/header1.xml",
                "word/_rels/header1.xml.rels",
                "word/media/logo.png",
                "word/media/mark.png",
                "word/styles.xml",
            ],
            1,
        ),
        ("fixture_03_flow_toc_multipage", &["word/styles.xml"], 2),
    ];
    for (name, parts, min_pages) in samples {
        let path = fixture(name);
        let tmp = tempfile::tempdir().unwrap();
        let edited = tmp.path().join("edited.docx");
        let before = ops::open(&path).unwrap();
        assert_eq!(before.outline().table_count, 1);
        ops::set_paragraph(
            &path,
            Some(&edited),
            ops::SetParagraphParams {
                target: "/body/p[1]".into(),
                text: Some("Reissued".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let after = ops::open(&edited).unwrap();
        let GetContent::Paragraph(p) = ops::get(&edited, Some("/body/p[1]")).unwrap() else {
            panic!("missing edited paragraph")
        };
        assert_eq!(p.text, "Reissued");
        for part in [
            "[Content_Types].xml",
            "_rels/.rels",
            "word/_rels/document.xml.rels",
        ]
        .iter()
        .chain(parts)
        {
            assert_eq!(
                before.read_part_bytes(part).unwrap(),
                after.read_part_bytes(part).unwrap(),
                "{name}: {part}"
            );
        }
        let pdf = tmp.path().join("pages.pdf");
        let export = ops::export_pdf(&edited, &pdf).unwrap();
        let bytes = fs::read(pdf).unwrap();
        assert!(bytes.starts_with(b"%PDF-") && bytes.windows(5).any(|s| s == b"%%EOF"));
        assert!(export.pages >= min_pages);
        let png =
            ops::render_pages(&edited, tmp.path(), None, ops::markup_view(None).unwrap()).unwrap();
        assert_eq!(png.pages.len(), export.pages);
        for page in png.pages {
            let image = image::open(page.path).unwrap();
            assert_eq!(
                (image.width(), image.height()),
                (page.width_px, page.height_px)
            );
        }
    }
}
