use std::{fs, io::Cursor, path::Path, process::Command, sync::Barrier};

use bitefoundry_docx::{DocEdit, DocxDocument, EditOptions, OpcConfig};
use clap::Parser;
use docx_cli::{
    canvas::{
        image::{decode, ImageItem},
        layout::{BlockId, MarkupView},
    },
    cli::Cli,
    index::DocIndex,
    ops::{self, PathScope},
    pdf, render_png,
};
use image::{ImageFormat, RgbaImage};
use serde_json::json;
use tempfile::tempdir;

#[path = "support/mcp.rs"]
mod mcp_support;
use mcp_support::mcp_request;

#[test]
fn only_one_creator_wins() {
    let dir = tempdir().unwrap();
    let dst = dir.path().join("blank.docx");
    let ready = Barrier::new(4);
    std::thread::scope(|s| {
        let writers: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    ready.wait();
                    ops::create_new(&dst).is_ok()
                })
            })
            .collect();
        assert_eq!(
            writers
                .into_iter()
                .map(|w| w.join().unwrap())
                .filter(|ok| *ok)
                .count(),
            1
        );
    });
    ops::open(&dst).unwrap();
}

fn link_dir(real: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(real, link).unwrap();
    #[cfg(windows)]
    assert!(Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "New-Item -ItemType Junction -Path $env:LINK -Target $env:REAL -ErrorAction Stop"
        ])
        .env("LINK", link)
        .env("REAL", real)
        .output()
        .unwrap()
        .status
        .success());
}

#[tokio::test]
async fn linked_ancestor_is_readable_but_not_writable() {
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let dir = tempdir().unwrap();
    let root = dir.path();
    let real = root.join("real");
    let link = root.join("alias");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("input"), "original").unwrap();
    link_dir(&real, &link);
    let scope = PathScope::new(Some(root)).unwrap();
    assert_eq!(
        fs::read(scope.resolve("alias/input").unwrap()).unwrap(),
        b"original"
    );
    for raw in [
        "alias/input",
        "alias/a/b/new",
        "real",
        "real/input/new",
        "../outside",
    ] {
        assert!(scope.resolve_write(raw).is_err(), "{raw}");
    }
    assert!(scope.resolve_write("real/a/b/new").is_ok());
    assert!(scope
        .resolve_write(link.join("missing/file").to_str().unwrap())
        .is_err());
    assert!(!real.join("a").exists());
    ops::create_new(&real.join("input.docx")).unwrap();
    let app = docx_cli::serve::build_router(scope, false);
    let args = json!({"path":"alias/input.docx","out_dir":"alias/"});
    let rpc = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":mcp_request("export/png", args.clone())});
    for (uri, body) in [("/api/render/png", args), ("/mcp", rpc)] {
        let req = Request::post(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        if uri != "/mcp" {
            assert_eq!(res.status(), 403);
        }
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&bytes).contains("refusing linked"));
    }
    assert!(!real.join("page-001.png").exists());
}

#[tokio::test]
async fn refused_paths_name_only_the_request() {
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;
    let dir = tempdir().unwrap();
    let root = dir.path().join("root");
    let outside = dir.path().join("outside");
    fs::create_dir_all(root.join("folder")).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("file"), "x").unwrap();
    link_dir(&outside, &root.join("out"));
    ops::create_new(&root.join("real.docx")).unwrap();
    let scope = PathScope::new(Some(&root)).unwrap();
    // Nothing behind a link out of the root is looked at: a file there reads as a missing one.
    for raw in ["out/file/x", "out/missing", "out/file"] {
        let refused = scope.resolve(raw);
        assert!(
            matches!(refused, Err(ops::ResolveError::OutsideRoot(_))),
            "{raw}"
        );
    }
    assert!(matches!(
        scope.resolve_write("real.docx/x"),
        Err(ops::ResolveError::InvalidInput(_))
    ));
    let app = docx_cli::serve::build_router(scope, false);
    let send = |req: Request<Body>| {
        let app = app.clone();
        async move {
            let res = app.oneshot(req).await.unwrap();
            let status = res.status().as_u16();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };
    let get = |path: &str| Request::get(format!("/api/outline?path={path}")).body(Body::empty());
    assert_eq!(send(get("missing.docx").unwrap()).await.0, 404);
    assert_eq!(send(get("folder").unwrap()).await.0, 400);
    assert_eq!(send(get("out/file/x").unwrap()).await.0, 403);
    let body = json!({"path": "real.docx", "out_dir": "real.docx"}).to_string();
    let render = Request::post("/api/render/png")
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap();
    let (status, message) = send(render).await;
    assert_eq!(status, 400, "{message}");
    assert!(message.contains("refusing invalid output"), "{message}");
    // The temporary folder's own name would be part of any absolute path in the message.
    let tmp = dir.path().file_name().unwrap().to_string_lossy();
    assert!(!message.contains(&*tmp), "{message}");
}

#[test]
fn linked_and_dangling_page_files_are_never_replaced() {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_file as symlink;
    let dir = tempdir().unwrap();
    let root = dir.path();
    let scope = PathScope::new(Some(root)).unwrap();
    let dst = root.join("page-001.png");
    let target = root.join("original");
    let junction = match symlink(&target, &dst) {
        // A junction works without the Windows symbolic-link privilege.
        #[cfg(windows)]
        Err(e) if e.raw_os_error() == Some(1314) => {
            fs::create_dir(&target).unwrap();
            link_dir(&target, &dst);
            fs::remove_dir(&target).unwrap();
            true
        }
        result => {
            result.unwrap();
            false
        }
    };
    assert!(scope.resolve_write("page-001.png").is_err());
    assert!(!target.exists());
    if junction {
        fs::create_dir(&target).unwrap();
    }
    let original = if junction {
        target.join("data")
    } else {
        target
    };
    fs::write(&original, "original").unwrap();
    assert!(scope.resolve_write("page-001.png").is_err());
    let doc = DocxDocument::create_blank().unwrap();
    assert!(render_png::render_pages(&doc, root, None, MarkupView::NoMarkup).is_err());
    assert!(fs::symlink_metadata(&dst).is_ok());
    assert_eq!(fs::read(original).unwrap(), b"original");
}

fn picture(format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::new(2, 3))
        .write_to(&mut out, format)
        .unwrap();
    out.into_inner()
}

fn with_images(parts: &[(&str, Vec<u8>)]) -> DocxDocument {
    let edits: Vec<_> = parts
        .iter()
        .map(|(ext, bytes)| DocEdit::InsertImage {
            after_path: Some("/body/p[1]".into()),
            image_bytes: bytes.clone(),
            extension: (*ext).into(),
            width_emu: Some(95_250),
            height_emu: Some(95_250),
            alt_name: None,
        })
        .collect();
    let (bytes, _) = DocxDocument::create_blank()
        .unwrap()
        .apply_edits_bytes(&edits, &EditOptions::default())
        .unwrap();
    DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap()
}

#[test]
fn oversized_header_fails_before_pdf_replacement() {
    let mut out = Cursor::new(Vec::new());
    RgbaImage::new(1, 1)
        .write_to(&mut out, ImageFormat::Png)
        .unwrap();
    let mut bytes = out.into_inner();
    // RGBA8 IHDR for 1,000,000 x 1,000,000 with its matching CRC.
    bytes[16..33].copy_from_slice(&[
        0, 15, 66, 64, 0, 15, 66, 64, 8, 6, 0, 0, 0, 92, 109, 56, 125,
    ]);
    assert!(decode(&bytes).is_err());
    assert!(pdf::krilla_image(Some((&bytes, "png")), None).is_err());
    assert!(pdf::krilla_image(Some((&bytes, "png")), Some((&[0; 4], 1, 1))).is_err());
    for (w, h) in [(0, 1), (8193, 1), (5000, 5000), (2, 3)] {
        assert!(pdf::krilla_image(None, Some((&[0; 4], w, h))).is_err());
    }
    let doc = with_images(&[("png", bytes)]);
    let dir = tempdir().unwrap();
    let dst = dir.path().join("existing.pdf");
    fs::write(&dst, "original").unwrap();
    let err = pdf::export_docx_to_pdf(&doc, None, &dst).unwrap_err();
    assert!(
        matches!(err.downcast_ref(), Some(image::ImageError::Limits(_))),
        "{err:#}"
    );
    assert_eq!(fs::read(&dst).unwrap(), b"original");
}

#[test]
fn valid_raw_images_and_proportional_display_survive_export() {
    let parts = [
        ("jpg", picture(ImageFormat::Jpeg)),
        ("png", picture(ImageFormat::Png)),
        ("webp", picture(ImageFormat::WebP)),
    ];
    for (ext, bytes) in &parts {
        pdf::krilla_image(Some((bytes, ext)), None).unwrap();
    }
    let dir = tempdir().unwrap();
    let dst = dir.path().join("sub/images.pdf");
    pdf::export_docx_to_pdf(&with_images(&parts[..2]), None, &dst).unwrap();
    let bytes = fs::read(dst).unwrap();
    let pdf = String::from_utf8_lossy(&bytes);
    assert!(pdf.contains("/DCTDecode") && pdf.matches("/Subtype/Image").count() >= 2);
    let item = ImageItem::from_bytes(
        BlockId(1),
        parts[0].1.clone(),
        None,
        Some((u64::MAX / 2, u64::MAX)),
    )
    .unwrap();
    assert_eq!(item.size_px(i32::MAX), (8192, 16384));
    assert_eq!(item.size_px(400), (400, 800));
}

#[test]
fn bounded_inputs_and_batch_sizes_fail_before_editing() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("file");
    assert!(ops::load_vars_file(dir.path()).is_err());
    let file = fs::File::create(&path).unwrap();
    file.set_len(16 * 1024 * 1024 + 1).unwrap();
    assert!(format!("{:#}", ops::load_vars_file(&path).unwrap_err()).contains("exceeds"));
    assert!(docx_cli::merge_cli::load_records(&path).is_err());
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    for (op, reason) in [
        (
            json!({"op":"table","action":"insert_table","cols":64,"rows":1}),
            "columns",
        ),
        (
            json!({"op":"table","action":"insert_table","cols":63,"rows":usize::MAX}),
            "cells",
        ),
        (
            json!({"op":"table","action":"set_widths","target":"/body/tbl[1]","col_widths_mm":[0.00001]}),
            "width",
        ),
        (
            json!({"op":"resize_image","target":"/body/p[1]","width_mm":1e30,"height_mm":10}),
            "size",
        ),
        (
            json!({"op":"insert_image","image_path":path,"height_mm":1e-10}),
            "size",
        ),
        (json!({"op":"insert_image","image_path":path}), "exceeds"),
    ] {
        let params = serde_json::from_value(json!({"ops":[op]})).unwrap();
        let err = ops::batch(Path::new("unused.docx"), None, params).unwrap_err();
        assert!(format!("{err:#}").contains(reason), "{err:#}");
    }
}

#[test]
fn like_keeps_all_terms_and_duplicate_weights_before_limiting() {
    let dir = tempdir().unwrap();
    let index = DocIndex::open_in_memory().unwrap();
    let common = ('a'..='w')
        .map(|i| format!("q{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    for (name, rest) in [("가각", "나낙"), ("나낙", "가각"), ("absent", "가각")] {
        let file = dir.path().join(format!("{name}.docx"));
        ops::import_md_str(&format!("{common} {rest}"), &file).unwrap();
        index.upsert_file(&file).unwrap();
    }
    let query = format!("{common} 가각 나낙");
    assert_eq!(index.search(&query, None, 10).unwrap().len(), 2);
    for word in ["가각", "나낙"] {
        let hits = index.search(&format!("{query} {word}"), None, 1).unwrap();
        assert_eq!(hits[0].file_name, format!("{word}.docx"));
    }
}

#[test]
fn cli_checks_tab_positions_and_cleans_quoted_text_before_truncating() {
    let parse = |tab| Cli::try_parse_from(["docx", "set", "doc.docx", "/body/p[1]", "--tab", tab]);
    assert!(parse("0:left").is_ok());
    for tab in ["NaN:left", "inf:left", "-1:left"] {
        assert!(parse(tab).is_err());
    }
    let dir = tempdir().unwrap();
    let doc = dir.path().join("comments.docx");
    let text = format!("{}{}", "\u{202e}".repeat(42), "visible");
    ops::import_md_str(&text, &doc).unwrap();
    let edit = DocEdit::AddComment {
        start_path: "/body/p[1]".into(),
        start_char: Some(0),
        end_path: None,
        end_char: Some(text.chars().count()),
        text: "review".into(),
    };
    ops::open(&doc)
        .unwrap()
        .apply_edits_save(&doc, &[edit], &EditOptions::default())
        .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_docx"))
        .arg("comments")
        .arg(doc)
        .arg("list")
        .output()
        .unwrap();
    let shown = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success() && shown.contains("quote:\"visible\""),
        "{shown:?}"
    );
}
