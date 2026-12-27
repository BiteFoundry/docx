//! Fonts, page previews, charts, field refresh and audit, as the CLI and MCP give them.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::{Command as Process, Output},
};

use axum::{
    body::Body,
    http::{header, Request},
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bitefoundry_docx::{ChartKind, DocEdit, DocxDocument, EditOptions, FieldKind};
use bitefoundry_mcp::handle_json_line;
use cosmic_text::{fontdb, FontSystem};
use docx_cli::{
    canvas::{
        layout::{CanvasDoc, MarkupView},
        paginate::{paginate, PageLayout},
    },
    field_refresh::refreshed,
    mcp::{self, DocxMcp},
    ops::PathScope,
    serve,
};
use http_body_util::BodyExt;
use image::RgbaImage;
use ratatui::layout::Rect;
use serde_json::{json, Value};
use tower::ServiceExt;

const NS: &str = concat!(
    r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
    r#"xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" "#,
    r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" "#,
    r#"xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture" "#,
    r#"xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" "#,
    r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
    r#"xmlns:cx="http://schemas.microsoft.com/office/drawing/2014/chartex" "#,
    r#"xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#,
);
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PKG: &str = "http://schemas.openxmlformats.org/package/2006";
const WML: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml";
const A4: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;

// ------------------------------------------------------------------ helpers

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// A ZIP archive of uncompressed entries.
fn zip(parts: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for (name, data) in parts {
        let offset = out.len() as u32;
        // version, flags, method (stored), time, date, crc, sizes, name length, extra length
        let mut entry = Vec::new();
        for field in [20u16, 0, 0, 0, 0x21] {
            entry.extend(field.to_le_bytes());
        }
        entry.extend(crc32(data).to_le_bytes());
        entry.extend((data.len() as u32).to_le_bytes());
        entry.extend((data.len() as u32).to_le_bytes());
        entry.extend((name.len() as u16).to_le_bytes());
        entry.extend(0u16.to_le_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&entry);
        out.extend(name.as_bytes());
        out.extend(data);
        dir.extend(b"PK\x01\x02");
        dir.extend(20u16.to_le_bytes());
        dir.extend(&entry);
        dir.extend([0u8; 10]);
        dir.extend(offset.to_le_bytes());
        dir.extend(name.as_bytes());
    }
    let (start, count) = (out.len() as u32, parts.len() as u16);
    out.extend(&dir);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend(count.to_le_bytes());
    out.extend(count.to_le_bytes());
    out.extend((dir.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

/// A document of `body` (with its section properties), `styles` and a header holding `head`.
/// `rId2` is a picture, `rId3` a 3D chart and `rId4` a ChartEx one.
fn package(body: &str, styles: &str, head: &str) -> Vec<u8> {
    let types = format!(
        r#"<Types xmlns="{PKG}/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Override PartName="/word/document.xml" ContentType="{WML}.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="{WML}.styles+xml"/><Override PartName="/word/header1.xml" ContentType="{WML}.header+xml"/></Types>"#
    );
    let root = format!(
        r#"<Relationships xmlns="{PKG}/relationships"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="word/document.xml"/></Relationships>"#
    );
    let rels = format!(
        r#"<Relationships xmlns="{PKG}/relationships"><Relationship Id="rId1" Type="{REL}/header" Target="header1.xml"/><Relationship Id="rId2" Type="{REL}/image" Target="picture.png"/><Relationship Id="rId3" Type="{REL}/chart" Target="charts/chart1.xml"/><Relationship Id="rId4" Type="http://schemas.microsoft.com/office/2014/relationships/chartEx" Target="charts/chartEx1.xml"/><Relationship Id="rId9" Type="{REL}/styles" Target="styles.xml"/></Relationships>"#
    );
    let solid = format!(
        r#"<c:chartSpace {NS}><c:chart><c:plotArea><c:bar3DChart><c:barDir val="col"/><c:ser/></c:bar3DChart></c:plotArea></c:chart></c:chartSpace>"#
    );
    let ex = format!(
        r#"<cx:chartSpace {NS}><cx:chart><cx:plotArea><cx:plotAreaRegion><cx:series layoutId="waterfall"/></cx:plotAreaRegion></cx:plotArea></cx:chart></cx:chartSpace>"#
    );
    let mut picture = std::io::Cursor::new(Vec::new());
    image::RgbImage::new(2, 1)
        .write_to(&mut picture, image::ImageFormat::Png)
        .unwrap();
    zip(&[
        ("[Content_Types].xml", types.into_bytes()),
        ("_rels/.rels", root.into_bytes()),
        ("word/_rels/document.xml.rels", rels.into_bytes()),
        (
            "word/document.xml",
            format!("<w:document {NS}><w:body>{body}</w:body></w:document>").into_bytes(),
        ),
        (
            "word/styles.xml",
            format!("<w:styles {NS}>{styles}</w:styles>").into_bytes(),
        ),
        (
            "word/header1.xml",
            format!("<w:hdr {NS}>{head}</w:hdr>").into_bytes(),
        ),
        ("word/charts/chart1.xml", solid.into_bytes()),
        ("word/charts/chartEx1.xml", ex.into_bytes()),
        ("word/picture.png", picture.into_inner()),
    ])
}

fn plain(body: &str) -> Vec<u8> {
    package(&format!("{body}<w:sectPr>{A4}</w:sectPr>"), "", "<w:p/>")
}

fn para(text: &str) -> String {
    format!(r#"<w:p><w:r><w:t xml:space="preserve">{text}</w:t></w:r></w:p>"#)
}

fn field(instr: &str, cached: &str) -> String {
    format!(
        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> {instr} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>{cached}</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#
    )
}

const BREAK: &str = r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#;

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn docx(args: &[&str]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_docx"))
        .args(args)
        .output()
        .unwrap()
}

fn stdout_json(out: &Output) -> Value {
    let err = String::from_utf8_lossy(&out.stderr);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{text} {err}");
    serde_json::from_slice(&out.stdout).unwrap()
}

fn rpc(tool: &str, args: Value) -> String {
    json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } })
        .to_string()
}

async fn stdio(root: &Path, read_only: bool, tool: &str, args: Value) -> Value {
    let handler = DocxMcp::new(PathScope::new(Some(root)).unwrap());
    let reply = handle_json_line(&rpc(tool, args), &mcp::config(read_only), &handler).await;
    serde_json::from_str(&reply.unwrap()).unwrap()
}

async fn http(root: &Path, read_only: bool, tool: &str, args: Value) -> Value {
    let app = serve::build_router(PathScope::new(Some(root)).unwrap(), read_only);
    let post = Request::post("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(rpc(tool, args)))
        .unwrap();
    let body = app.oneshot(post).await.unwrap().into_body();
    serde_json::from_slice(&body.collect().await.unwrap().to_bytes()).unwrap()
}

fn preview(params: Value) -> Value {
    json!({ "path": "a.docx", "op": "preview", "params": params })
}

fn failed(reply: &Value) -> bool {
    reply["error"].is_object() || reply["result"]["isError"] == true
}

/// The images of a reply, decoded, each of them a whole PNG.
fn images(reply: &Value) -> Vec<RgbaImage> {
    assert!(!failed(reply), "{reply}");
    let content = reply["result"]["content"].as_array().unwrap();
    let images = content.iter().filter(|c| c["type"] == "image").map(|c| {
        assert_eq!(c["mimeType"], "image/png");
        let png = BASE64.decode(c["data"].as_str().unwrap()).unwrap();
        image::load_from_memory(&png).unwrap().to_rgba8()
    });
    images.collect()
}

fn pages(bytes: Vec<u8>) -> PageLayout {
    let docx = DocxDocument::from_bytes(bytes, Default::default()).unwrap();
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, 600.0);
    paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup)
}

// ------------------------------------------------------------------ fonts

/// `docx` on a host with no fonts of its own.
#[cfg(target_os = "linux")]
fn bare_host(home: &Path, args: &[&str], font_env: Option<&Path>) -> Output {
    let (conf, empty) = (home.join("fonts.conf"), home.join("none"));
    fs::create_dir_all(&empty).unwrap();
    fs::write(
        &conf,
        format!("<fontconfig><dir>{}</dir></fontconfig>", s(&empty)),
    )
    .unwrap();
    let mut run = Process::new(env!("CARGO_BIN_EXE_docx"));
    run.env("FONTCONFIG_FILE", &conf).env("HOME", home);
    run.env("XDG_DATA_HOME", &empty)
        .env_remove("BITEFOUNDRY_FONT_DIR");
    if let Some(dir) = font_env {
        run.env("BITEFOUNDRY_FONT_DIR", dir);
    }
    run.args(args).output().unwrap()
}

/// A directory with one font of the host that has Latin letters and no Hangul.
#[cfg(target_os = "linux")]
fn latin_font(dir: &Path) -> PathBuf {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let has = |id: fontdb::ID, c: char| {
        let found = db.with_face_data(id, |data, index| {
            use cosmic_text::skrifa::{FontRef, MetadataProvider};
            let font = FontRef::from_index(data, index).ok()?;
            font.charmap().map(c)
        });
        found.flatten().is_some()
    };
    let face = db.faces().find(|f| has(f.id, 'a') && !has(f.id, '가'));
    let fontdb::Source::File(path) = &face.expect("a Latin font").source else {
        panic!("a font file")
    };
    let out = dir.join("fonts");
    fs::create_dir_all(&out).unwrap();
    fs::copy(path, out.join(path.file_name().unwrap())).unwrap();
    out
}

#[test]
#[cfg(target_os = "linux")]
fn the_font_directory_feeds_every_export_and_missing_glyphs_are_told_once() {
    let dir = tempfile::tempdir().unwrap();
    let fonts = latin_font(dir.path());
    let body = [para("Hello 가나"), BREAK.to_string(), para("가 again")].concat();
    let file = write(dir.path(), "a.docx", &plain(&body));
    let (pdf, png) = (dir.path().join("a.pdf"), dir.path().join("png"));
    let export = ["export", s(&file), "-o", s(&pdf), "--json"];
    let render = ["render", s(&file), "--out-dir", s(&png), "--json"];

    for run in [&export[..], &render[..]] {
        let out = bare_host(dir.path(), run, None);
        let told = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success());
        assert!(told.contains("--font-dir"), "{told}");
    }
    assert!(!pdf.exists() && !png.exists());

    for run in [&export[..], &render[..]] {
        let with_flag = [run, &["--font-dir", s(&fonts)]].concat();
        let leading = [&["--font-dir", s(&fonts)], run].concat();
        let by_flag = stdout_json(&bare_host(dir.path(), &with_flag, None));
        let by_env = stdout_json(&bare_host(dir.path(), run, Some(&fonts)));
        let by_leading = stdout_json(&bare_host(dir.path(), &leading, None));
        let [warning] = &by_flag["warnings"].as_array().unwrap()[..] else {
            panic!("one warning: {by_flag}")
        };
        assert_eq!(by_flag["warnings"], by_env["warnings"]);
        assert_eq!(by_flag["warnings"], by_leading["warnings"]);
        assert_eq!(warning["code"], "missing_glyphs");
        assert_eq!(warning["count"], 3);
        assert_eq!(warning["scripts"], json!(["Hangul"]));
        let sample: BTreeSet<char> = warning["sample_chars"].as_str().unwrap().chars().collect();
        assert_eq!(sample, BTreeSet::from(['가', '나']));
        assert!(warning["hint"].as_str().unwrap().contains("--font-dir"));
    }
    // Only the pages that are written count.
    let first = [&export[..], &["--pages", "2", "--font-dir", s(&fonts)]].concat();
    let first = stdout_json(&bare_host(dir.path(), &first, None));
    assert_eq!(first["warnings"][0]["count"], 1, "{first}");

    let missing = dir.path().join("nowhere");
    let args = [&export[..], &["--font-dir", s(&missing)]].concat();
    assert!(!bare_host(dir.path(), &args, None).status.success());
}

// ------------------------------------------------------------------ preview

#[tokio::test]
async fn a_preview_shows_the_pages_in_the_order_asked_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let body = [
        para("first"),
        BREAK.into(),
        para("second"),
        BREAK.into(),
        para("third"),
    ];
    write(dir.path(), "a.docx", &plain(&body.concat()));
    let (root, tool) = (dir.path(), "docx_inspect");

    let told = stdio(root, true, tool, preview(json!({}))).await;
    assert!(images(&told).is_empty());
    let told = &told["result"]["structuredContent"];
    assert_eq!(
        (&told["total_pages"], &told["dpi"]),
        (&json!(3), &json!(150))
    );

    let params = json!({ "pages": "3,1-2", "inline_image": true });
    let from_stdio = stdio(root, true, tool, preview(params.clone())).await;
    let from_http = http(root, true, tool, preview(params)).await;
    let shown = images(&from_stdio);
    assert_eq!(shown, images(&from_http));
    let listed = from_stdio["result"]["structuredContent"]["pages"]
        .as_array()
        .unwrap();
    let listed: Vec<&Value> = listed.iter().map(|p| &p["page"]).collect();
    assert_eq!(listed, [3, 1, 2]);
    assert_eq!(shown[0].dimensions(), (1241, 1755));
    let one = stdio(
        root,
        true,
        tool,
        preview(json!({ "page": 3, "inline_image": true })),
    )
    .await;
    assert_eq!(images(&one)[0], shown[0]);

    let sheet = stdio(root, true, tool, preview(json!({ "grid": 2 }))).await;
    let [sheet] = &images(&sheet)[..] else {
        panic!("one sheet")
    };
    assert!(sheet.width() > 2 * 1241 && sheet.height() > 2 * 1755);
    assert_eq!(
        images(&stdio(root, true, tool, preview(json!({ "grid": "auto" }))).await).len(),
        1
    );
    for wrong in [
        json!({ "page": 1, "pages": "1" }),
        json!({ "grid": 0 }),
        json!({ "grid": "2" }),
        json!({ "pages": "9" }),
    ] {
        assert!(
            failed(&stdio(root, true, tool, preview(wrong.clone())).await),
            "{wrong}"
        );
    }
    let names = fs::read_dir(root).unwrap().map(|e| e.unwrap().file_name());
    assert_eq!(names.collect::<Vec<_>>(), ["a.docx"]);
}

/// The columns of `image` that hold one dark line from `rows.start` to `rows.end`, with no gap.
fn solid_columns(image: &RgbaImage, rows: std::ops::Range<u32>) -> usize {
    let dark = |x: u32, y: u32| image.get_pixel(x, y).0[0] < 0x80;
    let middle = (rows.start + rows.end) / 2;
    let lines = (0..image.width()).filter(|&x| dark(x, middle));
    lines.filter(|&x| rows.clone().all(|y| dark(x, y))).count()
}

#[tokio::test]
async fn large_pages_and_sheets_are_one_png_without_seams() {
    let dir = tempfile::tempdir().unwrap();
    let table = r#"<w:tbl><w:tblPr><w:tblBorders><w:left w:val="single" w:sz="8" w:color="000000"/><w:right w:val="single" w:sz="8" w:color="000000"/></w:tblBorders></w:tblPr><w:tblGrid><w:gridCol w:w="9000"/></w:tblGrid><w:tr><w:trPr><w:trHeight w:val="13000" w:hRule="exact"/></w:trPr><w:tc><w:p><w:r><w:t>tall</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;
    let body = [table, BREAK, table].concat();
    write(dir.path(), "a.docx", &plain(&body));
    let page = preview(json!({ "page": 1, "dpi": 600, "inline_image": true }));
    let reply = stdio(dir.path(), true, "docx_inspect", page).await;
    let page = images(&reply).remove(0);
    assert_eq!(page.dimensions(), (4963, 7019));
    // The borders of the row: 1 to 10 inches down the page.
    assert!(solid_columns(&page, 700..5900) == 2 * 6);

    let sheet = preview(json!({ "pages": "1-2", "dpi": 600, "grid": 2 }));
    let reply = http(dir.path(), true, "docx_inspect", sheet).await;
    let sheet = images(&reply).remove(0);
    assert!(sheet.width() >= 2 * 4963 && sheet.height() >= 7019);
    assert!(solid_columns(&sheet, 800..5900) == 4 * 6);
}

#[tokio::test]
async fn a_grid_export_writes_one_png_and_never_through_a_link_or_over_the_document() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = plain(&[para("one"), BREAK.into(), para("two")].concat());
    let file = write(dir.path(), "a.docx", &bytes);
    let export = |to: &str| json!({ "path": "a.docx", "format": "png", "output_path": to, "grid": 2, "inline_image": true });
    let root = dir.path();
    let reply = stdio(root, false, "docx_export", export("sheet.png")).await;
    let [inline] = &images(&reply)[..] else {
        panic!("one image")
    };
    assert_eq!(
        *inline,
        image::open(root.join("sheet.png")).unwrap().to_rgba8()
    );
    let told = &reply["result"]["structuredContent"];
    assert!(
        told["output"].as_str().unwrap().ends_with("sheet.png"),
        "{told}"
    );
    assert_eq!(told["grid"]["cols"], 2);

    assert!(failed(
        &stdio(root, false, "docx_export", export("a.docx")).await
    ));
    // The same values as for a preview, and nothing is written for any other.
    let wrong = [
        json!(null),
        json!("2"),
        json!("AUTO"),
        json!(0),
        json!(-1),
        json!(2.0),
        json!(true),
    ];
    for grid in wrong {
        let mut args = export("wrong");
        args["grid"] = grid.clone();
        for reply in [
            stdio(root, false, "docx_export", args.clone()).await,
            http(root, false, "docx_export", args).await,
        ] {
            let told = &reply["result"]["content"][0]["text"];
            assert!(failed(&reply), "{grid}: {reply}");
            assert!(told.as_str().unwrap().starts_with("invalid params: grid"));
        }
        assert!(!root.join("wrong").exists());
    }
    let mut auto = export("auto.png");
    auto["grid"] = json!("auto");
    assert!(!failed(&stdio(root, false, "docx_export", auto).await));
    let mut wrong = export("b.pdf");
    wrong["format"] = json!("pdf");
    assert!(failed(&stdio(root, false, "docx_export", wrong).await));
    #[cfg(unix)]
    {
        let target = write(root, "target.png", b"kept");
        std::os::unix::fs::symlink(&target, root.join("link.png")).unwrap();
        assert!(failed(
            &stdio(root, false, "docx_export", export("link.png")).await
        ));
        assert_eq!(fs::read(&target).unwrap(), b"kept");
    }
    assert_eq!(fs::read(&file).unwrap(), bytes);
    assert!(!root.join("b.pdf").exists());
}

// ------------------------------------------------------------------ charts

const BLUE: [u8; 4] = [0x44, 0x72, 0xC4, 0xFF];

#[tokio::test]
async fn six_kinds_of_chart_are_inserted_and_drawn_on_pages_and_in_cells() {
    let dir = tempfile::tempdir().unwrap();
    let cell = format!("<w:tbl><w:tr><w:tc>{}</w:tc></w:tr></w:tbl>", para("cell"));
    let body = para("host").repeat(6) + &cell + &para("end");
    let file = write(dir.path(), "a.docx", &plain(&body));
    let insert = |kind: &str, target: String| {
        let mut params = json!({
            "target": target, "kind": kind, "title": "Sales", "show_legend": true,
            "show_data_labels": true, "width_emu": 3_657_600, "height_emu": 1_828_800,
            "series": [{ "name": "North", "categories": ["Q1", "Q2", "Q3"], "values": ["3", "7", "5"] }]
        });
        if kind == "scatter" {
            params["series"] = json!([{ "name": "North", "x_values": ["1", "2", "4"], "values": ["3", "7", "5"] }]);
        }
        json!({ "op": "chart", "action": "insert", "params": params })
    };
    let kinds = ChartKind::ALL.map(ChartKind::as_str);
    let mut ops: Vec<Value> = (1..)
        .zip(kinds)
        .map(|(n, k)| insert(k, format!("/body/p[{n}]")))
        .collect();
    let in_cell = "/body/tbl[1]/tr[1]/tc[1]/p[1]";
    ops.push(insert("column", in_cell.into()));
    let edit = json!({ "path": "a.docx", "ops": ops });
    let reply = stdio(dir.path(), false, "docx_edit", edit).await;
    assert!(!failed(&reply), "{reply}");

    let bytes = fs::read(&file).unwrap();
    let docx = DocxDocument::from_bytes(bytes.clone(), Default::default()).unwrap();
    let details = docx.chart_details().unwrap();
    let read: Vec<&str> = details.iter().map(|c| c.plots[0].kind.as_str()).collect();
    assert_eq!(read, [&kinds[..], &["column"]].concat());
    let layout = pages(bytes);
    let body_charts = layout.pages.iter().flat_map(|p| &p.charts);
    assert!(body_charts
        .clone()
        .all(|c| c.figure.is_some() && c.paras.is_empty()));
    assert_eq!(body_charts.count(), 6);

    let png = dir.path().join("png");
    let render = docx_ok(&["render", s(&file), "--out-dir", s(&png)]);
    assert!(
        render.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&render.stderr)
    );
    let mut drawn = Vec::new();
    for (n, page) in layout.pages.iter().enumerate() {
        let shown = image::open(png.join(format!("page-{:03}.png", n + 1)))
            .unwrap()
            .to_rgba8();
        for hit in &page.objects {
            let (x, y, w, h) = hit.rect_doc_px;
            assert_eq!((w, h), (384, 192));
            let y = y - page.sheet_y_px;
            let inside = (y..y + h).flat_map(|y| (x..x + w).map(move |x| (x as u32, y as u32)));
            let pixels: Vec<[u8; 4]> = inside.map(|(x, y)| shown.get_pixel(x, y).0).collect();
            let blue = pixels.iter().filter(|p| **p == BLUE).count();
            let ink = pixels
                .iter()
                .filter(|p| p[..3].iter().all(|c| *c < 0x60))
                .count();
            assert!(
                blue > 15 && ink > 100,
                "{}: {blue} {ink}",
                hit.engine_target
            );
            drawn.push(hit.engine_target.clone());
        }
    }
    let mut targets: Vec<String> = docx.charts().iter().map(|c| c.target.clone()).collect();
    drawn.sort();
    targets.sort();
    assert_eq!(drawn, targets);

    let pdf = dir.path().join("a.pdf");
    docx_ok(&["export", s(&file), "-o", s(&pdf)]);
    // Vectors all through: no picture in the file.
    let pdf = fs::read(&pdf).unwrap();
    assert!(!pdf.windows(14).any(|w| w == b"/Subtype/Image"));

    // The CLI inserts the same chart.
    let series = r#"[{"name":"North","categories":["Q1"],"values":["3"]}]"#;
    let target = "/body/p[7]";
    let args = [
        "charts",
        "insert",
        s(&file),
        "--target",
        target,
        "--kind",
        "pie",
        "--series",
        series,
    ];
    docx_ok(&args);
    let docx = DocxDocument::open(&file).unwrap();
    assert_eq!(docx.charts().last().unwrap().para_path, target);
}

fn docx_ok(args: &[&str]) -> Output {
    let out = docx(args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test]
fn the_studio_draws_charts_in_both_views_and_tells_missing_glyphs_last() {
    use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
    use docx_cli::canvas::{chrome_contract::RibbonCommand, CanvasApp, CanvasLaunch};

    // No font has a glyph for the last private-use character.
    let doc = DocxDocument::from_bytes(plain(&para("a\u{10FFFD}")), Default::default()).unwrap();
    let insert = DocEdit::InsertChart {
        target: "/body/p[1]".into(),
        position: None,
        spec: serde_json::from_value(json!({
            "kind": "column", "width_emu": 2_743_200, "height_emu": 1_371_600,
            "series": [{ "name": "S", "categories": ["a"], "values": ["5"] }]
        }))
        .unwrap(),
    };
    let (bytes, _) = doc
        .apply_edits_bytes(&[insert], &EditOptions::default())
        .unwrap();
    let doc = DocxDocument::from_bytes(bytes, Default::default()).unwrap();
    let launch = CanvasLaunch {
        path: None,
        author: "tester".into(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Kitty,
            cell_px: (8, 16),
            cell_px_exact: true,
        },
        pending_edits: vec![],
        hangul_mode: false,
        dirty: false,
        view_state: None,
    };
    let mut app = CanvasApp::new(doc, launch, (150, 60));
    for _ in 0..2 {
        let blue = app.paint().chunks(4).filter(|p| **p == BLUE).count();
        assert!(blue > 1000, "{:?}: {blue}", app.view_mode);
        app.dispatch_command(RibbonCommand::ToggleView);
    }
    app.status.clear();
    let told = app.ribbon_snapshot();
    assert_eq!(told.status_notice, None);
    let banner = told.banner.unwrap();
    assert!(
        banner.contains("--font-dir") && !banner.contains('\n'),
        "{banner}"
    );
    // It has a row of its own under the bars, above everything else.
    let at = app.layout;
    let bars = at.tab_bar.height + at.ribbon.height;
    assert_eq!(at.banner, Rect::new(0, bars, 150, 1));
    assert_eq!((at.rail.y, at.ruler.y), (bars + 1, bars + 1));
    assert_eq!((at.doc.bottom(), at.status.bottom()), (at.status.y, 60));

    // The status bar keeps its controls and says what it has to say.
    app.status = "Unsaved changes".into();
    app.chrome();
    let shown = &app.chrome_summary().bars;
    let begins = |labels: &[String], text: &str| labels.iter().any(|l| l.starts_with(text));
    assert!(begins(&shown.top.visible_labels, &banner[..20]));
    assert!(shown.status.zoom_slider_rect.is_some());
    for label in ["Unsaved changes", "Page 1 / 1", "Fit", "Track", "100%"] {
        assert!(begins(&shown.status.visible_labels, label), "{label}");
    }
    assert!(!begins(&shown.status.visible_labels, &banner[..20]));

    // A document that changed on disk goes first.
    let dir = tempfile::tempdir().unwrap();
    app.path = Some(write(dir.path(), "a.docx", b"changed"));
    assert!(app.disk_changed());
    assert_eq!(app.ribbon_snapshot().banner, None);
    assert_eq!(app.layout.banner, Rect::ZERO);
    assert_eq!(app.layout.rail.y, bars);
}

#[test]
fn a_chart_label_too_long_for_its_room_is_cut_once() {
    use docx_cli::canvas::math_layout::MathDraw;
    for (title, width) in [
        ("Sales… ".repeat(400), 2_743_200),
        ("W".repeat(90), 200_000),
    ] {
        let doc = DocxDocument::from_bytes(plain(&para("a")), Default::default()).unwrap();
        let insert = DocEdit::InsertChart {
            target: "/body/p[1]".into(),
            position: None,
            spec: serde_json::from_value(json!({
                "kind": "column", "title": title, "width_emu": width, "height_emu": 1_371_600,
                "series": [{ "name": title, "categories": [title], "values": ["5"] }]
            }))
            .unwrap(),
        };
        let edited = doc.apply_edits_bytes(&[insert], &EditOptions::default());
        let layout = pages(edited.unwrap().0);
        let figure = layout.pages[0].charts[0].figure.as_ref().unwrap();
        let cut = figure.text.items.iter().filter(|item| {
            matches!(item, MathDraw::Text { text, .. }
                if text.ends_with('…') && !text.ends_with("……") && text.len() < title.len())
        });
        assert!(cut.count() > 0 || width == 200_000);
    }
}

// ------------------------------------------------------------------ refresh

fn cached(docx: &DocxDocument, story: &str) -> Vec<String> {
    let fields = docx.fields().iter().filter(|f| f.story == story);
    let own = fields.filter(|f| !matches!(f.kind, FieldKind::Toc { .. }));
    own.map(|f| f.cached_result.clone()).collect()
}

#[tokio::test]
async fn a_refresh_stores_the_numbers_of_the_pages_in_every_field() {
    let dir = tempfile::tempdir().unwrap();
    let locked = format!(
        r#"<w:p><w:sdt><w:sdtPr><w:lock w:val="contentLocked"/></w:sdtPr><w:sdtContent>{}</w:sdtContent></w:sdt></w:p>"#,
        field("PAGE", "77")
    );
    let toc = r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-1" \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>old</w:t></w:r></w:p><w:p><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#;
    let roman = format!(
        r#"<w:p><w:pPr><w:sectPr><w:headerReference w:type="default" r:id="rId1"/>{A4}<w:pgNumType w:fmt="lowerRoman" w:start="4"/></w:sectPr></w:pPr></w:p>"#
    );
    let cell = format!(
        "<w:tbl><w:tr><w:tc><w:p>{}</w:p></w:tc></w:tr></w:tbl>",
        field("PAGE", "?")
    );
    let body = [
        toc.into(),
        format!("<w:p>{}{}</w:p>", field("PAGE", "?"), field("NUMPAGES", "?")),
        BREAK.into(),
        format!("<w:p>{}{}</w:p>", field("PAGE", ""), field(r"PAGE \* Arabic", "?")),
        roman,
        locked,
        cell,
        format!("<w:p>{}{}</w:p>", field("SEQ Figure", "9"), field("SEQ Figure", "9")),
        BREAK.into(),
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:bookmarkStart w:id="1" w:name="goal"/><w:r><w:t>Goal</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#.into(),
        format!("<w:p>{}{}</w:p>", field("PAGEREF goal", "?"), field("SECTIONPAGES", "?")),
        format!(r#"<w:sectPr>{A4}<w:pgNumType w:start="8"/></w:sectPr>"#),
    ];
    let styles = r#"<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#;
    let head = format!(
        "<w:p>{}{}</w:p>",
        field("PAGE", "?"),
        field("NUMPAGES", "?")
    );
    let bytes = package(&body.concat(), styles, &head);
    let file = write(dir.path(), "a.docx", &bytes);

    let ops = json!([{ "op": "fields", "action": "refresh", "params": {} }]);
    let edit = json!({ "path": "a.docx", "output_path": "b.docx", "ops": ops });
    let reply = stdio(dir.path(), false, "docx_edit", edit.clone()).await;
    assert!(!failed(&reply), "{reply}");
    let result = &reply["result"]["structuredContent"]["results"][0];
    assert_eq!(
        (&result["locked"], &result["toc_entries"]),
        (&json!(1), &json!(1)),
        "{result}"
    );
    assert_eq!(fs::read(&file).unwrap(), bytes);

    let docx = DocxDocument::open(dir.path().join("b.docx")).unwrap();
    let shown = cached(&docx, "word/document.xml");
    // The first field is the page number of the entry in the table of contents.
    let expected = ["9", "iv", "4", "v", "5", "77", "8", "1", "2", "9", "2"];
    assert_eq!(shown, expected);
    // The header stores what the first page that shows it needs.
    assert_eq!(cached(&docx, "word/header1.xml"), ["iv", "4"]);

    // The CLI writes the same, and a second run finds nothing to change.
    let out = docx_ok(&["refresh", s(&file), "--json"]);
    assert_eq!(stdout_json(&out)["toc_entries"], 1);
    assert_eq!(
        cached(&DocxDocument::open(&file).unwrap(), "word/document.xml"),
        expected
    );
    let again = stdout_json(&docx_ok(&["refresh", s(&file), "--json"]));
    assert_eq!(again["updated"], 0, "{again}");

    let mut tracked = edit;
    tracked["track_changes"] = json!(true);
    assert!(failed(
        &stdio(dir.path(), false, "docx_edit", tracked).await
    ));
}

fn refreshed_fields(bytes: Vec<u8>) -> Vec<String> {
    let docx = DocxDocument::from_bytes(bytes, Default::default()).unwrap();
    let (fresh, _) = refreshed(&docx, &EditOptions::default()).unwrap();
    cached(&fresh, "word/document.xml")
}

const TURN: &str = r#"<w:r><w:br w:type="page"/></w:r>"#;

fn run(text: &str) -> String {
    format!(r#"<w:r><w:t xml:space="preserve">{text}</w:t></w:r>"#)
}

fn mark(held: &str) -> String {
    format!(r#"<w:bookmarkStart w:id="1" w:name="goal"/>{held}<w:bookmarkEnd w:id="1"/>"#)
}

#[test]
fn page_fields_beside_a_page_break_keep_their_own_pages() {
    let page = field("PAGE", "9");
    let body = format!("<w:p>{page}{TURN}{page}</w:p>");
    assert_eq!(refreshed_fields(plain(&body)), ["1", "2"]);
    let none = field("PAGE", "");
    let body = format!("<w:p>{page}{page}{TURN}{none}{TURN}{page}</w:p>");
    assert_eq!(refreshed_fields(plain(&body)), ["1", "1", "2", "3"]);
}

#[test]
fn a_page_reference_gives_the_page_its_bookmark_starts_on() {
    let page_of = |held: &str| {
        let body = format!("<w:p>{held}</w:p><w:p>{}</w:p>", field("PAGEREF goal", "9"));
        let shown = refreshed_fields(plain(&body));
        shown.last().unwrap().clone()
    };
    let (one, two, point) = (run("same"), run("same"), mark(""));
    let page = field("PAGE", "9");
    let inline = [
        (format!("{}{TURN}{two}", mark(&one)), "1"),
        (format!("{one}{TURN}{}", mark(&two)), "2"),
        (format!("{TURN}{}", mark(&two)), "2"),
        (format!("{one}{TURN}{point}{two}"), "2"),
        (format!("{one}{}", mark(&format!("{TURN}{two}"))), "1"),
        (format!("{point}{one}{TURN}{two}"), "1"),
        (format!("{one}{TURN}{two}{TURN}{}", mark(&one)), "3"),
        (format!("{page}{TURN}{}{page}", point), "2"),
        (format!("{}{TURN}{page}", mark(&page)), "1"),
        // An empty one right before a break and right behind it.
        (format!("{one}{point}{TURN}{two}"), "1"),
        (format!("{point}{TURN}{two}"), "1"),
        (format!("{page}{point}{TURN}{page}"), "1"),
        (format!("{one}{TURN}{point}{TURN}{two}"), "2"),
        (format!("{one}{TURN}{two}{point}{TURN}{one}"), "2"),
        (format!("{one}{TURN}{TURN}{point}{two}"), "3"),
    ];
    for (held, page) in &inline {
        assert_eq!(page_of(held), *page, "{held}");
    }

    // One paragraph over several pages: the number of the page beside the bookmark is the
    // number the reference to it gives, whatever the text around it says.
    let words = |n: usize| run(&"word ".repeat(n));
    let beside = field("PAGE", "9");
    let behind = format!("<w:p>{}</w:p>", field("PAGEREF goal", "9"));
    let mut spilled_para = false;
    let mut spilled_cell = false;
    let mut spilled_after_break = false;
    for before in [0, 400, 800, 1200, 1690] {
        for goal in [mark("") + &beside, mark(&beside)] {
            let long = [words(before), goal.clone(), words(1700 - before)];
            let long = format!("<w:p>{}</w:p>", long.concat());
            let cell = format!("<w:tbl><w:tr><w:tc>{long}</w:tc></w:tr></w:tbl>");
            for (is_cell, shown) in [(false, long), (true, cell)] {
                let shown = refreshed_fields(plain(&(shown + &behind)));
                assert_eq!(shown[0], shown[1], "{before} {goal}");
                if before == 0 {
                    assert_eq!(shown[0], "1", "{before}: {shown:?}");
                } else if shown[0] != "1" {
                    if is_cell {
                        spilled_cell = true;
                    } else {
                        spilled_para = true;
                    }
                }
            }
        }
        // The same behind a page break and page fields.
        let head = [field("PAGE", "9"), field("NUMPAGES", "99999"), TURN.into()].concat();
        let long = [
            head,
            words(before),
            mark("") + &beside,
            words(1700 - before),
        ];
        let long = format!("<w:p>{}</w:p>", long.concat());
        let shown = refreshed_fields(plain(&(long + &behind)));
        assert_eq!(shown[2], shown[3], "{before}: {shown:?}");
        if before == 0 {
            assert_eq!(shown[2], "2", "{before}: {shown:?}");
        } else if shown[2] != "2" {
            spilled_after_break = true;
        }
    }
    assert!(spilled_para, "long paragraph never moved past page 1");
    assert!(spilled_cell, "long table cell never moved past page 1");
    assert!(
        spilled_after_break,
        "long paragraph after page break never moved past page 2"
    );
}

#[test]
fn an_empty_bookmark_beside_a_trailing_page_break_keeps_its_side() {
    let (one, point) = (run("same"), mark(""));
    let section = format!(
        "<w:p><w:pPr><w:sectPr>{A4}</w:sectPr></w:pPr></w:p>{}",
        para("x")
    );
    let continuous = r#"<w:type w:val="continuous"/>"#;
    for (held, page) in [
        (format!("{one}{TURN}{point}"), 2),
        (format!("{TURN}{point}"), 2),
        (format!("{one}{TURN}{TURN}{point}"), 3),
        (format!("{TURN}{TURN}{point}"), 3),
        (format!("{one}{point}{TURN}"), 1),
        (format!("{point}{TURN}"), 1),
        (format!("{one}{TURN}{point}{TURN}"), 2),
    ] {
        for (behind, kind) in [
            (para("next"), ""),
            (section.clone(), ""),
            (section.clone(), continuous),
            (String::new(), ""),
        ] {
            let bytes = |cached: &str| {
                let reference = field("PAGEREF goal", cached);
                let body = format!("<w:p>{reference}</w:p><w:p>{held}</w:p>{behind}");
                let body = format!("{body}<w:sectPr>{kind}{A4}</w:sectPr>");
                package(&body, "", "<w:p/>")
            };
            let page = page.to_string();
            assert_eq!(field_findings(bytes(&page)), [], "{held}{behind}{kind}");
            assert_eq!(refreshed_fields(bytes("9")), [page], "{held}{behind}{kind}");
        }
    }

    // The target is the top of the page, where the text of the next paragraph is.
    let layout = pages(plain(&format!(
        "<w:p>{one}{TURN}{point}</w:p>{}",
        para("next")
    )));
    let next = &layout.pages[1].slices[0];
    let top = (1, next.x_px as f32 * 0.75, next.y_px as f32 * 0.75);
    assert_eq!(layout.bookmark_targets["goal"], top);
    // At the end of the document only a reference opens the page.
    let last = format!("<w:p>{one}{TURN}{point}</w:p>");
    assert_eq!(pages(plain(&last)).pages.len(), 1);
    let referred = format!("<w:p>{}</w:p>{last}", field("PAGEREF goal", "2"));
    assert_eq!(pages(plain(&referred)).pages.len(), 2);
}

const HEADED: &str = r#"<w:style w:type="paragraph" w:styleId="H1"><w:name w:val="heading 1"/><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:style>"#;

fn contents(entries: &str, behind: &str) -> String {
    format!(
        r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> TOC \o "1-1" \h </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r>{entries}<w:r><w:fldChar w:fldCharType="end"/></w:r>{behind}</w:p>"#
    )
}

#[test]
fn a_refreshed_table_of_contents_shows_the_refreshed_headings() {
    let headed = |held: &str| format!(r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr>{held}</w:p>"#);
    let body = [
        contents(&run("old"), ""),
        headed(&format!("{}{}", run("Item "), field("SEQ Item", "9"))),
        BREAK.into(),
        headed(&field("SEQ Item", "")),
        format!("<w:sectPr>{A4}</w:sectPr>"),
    ];
    let bytes = package(&body.concat(), HEADED, "<w:p/>");
    let docx = DocxDocument::from_bytes(bytes, Default::default()).unwrap();
    let (fresh, told) = refreshed(&docx, &EditOptions::default()).unwrap();
    assert_eq!(told.fields.toc_entries, Some(2));
    let toc = |docx: &DocxDocument| docx.fields()[0].cached_result.clone();
    assert_eq!(toc(&fresh), "Item 1\t1\n2\t2");
    let (again, told) = refreshed(&fresh, &EditOptions::default()).unwrap();
    assert_eq!((toc(&again), told.fields.updated), (toc(&fresh), 0));
}

/// A page with room for ten lines and a paragraph with two of them left: as long as its second
/// line is one line the third pulls it to the next page, and a wider page number there takes a
/// fourth line, which lets the second go back. The paragraph ends with `behind`.
fn restless(words: usize, behind: &str) -> Vec<u8> {
    let line = r#"<w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="exact"/>"#;
    let filler = format!("<w:p><w:pPr>{line}</w:pPr><w:r><w:t>x</w:t></w:r></w:p>").repeat(8);
    let number = field("PAGE", "9");
    let text = "i".repeat(words);
    let body = format!(
        r#"{filler}<w:p><w:pPr><w:widowControl/>{line}</w:pPr><w:r><w:t>one</w:t><w:br/></w:r>{number}<w:r><w:t xml:space="preserve"> {text}</w:t><w:br/><w:t>three</w:t></w:r>{behind}</w:p><w:sectPr><w:pgSz w:w="6000" w:h="4400"/><w:pgMar w:top="1000" w:right="1000" w:bottom="1000" w:left="1000" w:header="0" w:footer="0" w:gutter="0"/><w:pgNumType w:start="9"/></w:sectPr>"#
    );
    package(&body, "", "<w:p/>")
}

#[test]
fn a_refresh_that_does_not_settle_fails_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let found = (20..140).map(|words| restless(words, "")).find(|bytes| {
        let docx = DocxDocument::from_bytes(bytes.clone(), Default::default()).unwrap();
        refreshed(&docx, &EditOptions::default()).is_err()
    });
    let bytes = found.expect("a document whose page number moves itself");
    let file = write(dir.path(), "a.docx", &bytes);
    let copy = dir.path().join("b.docx");
    let out = docx(&["refresh", s(&file), "-o", s(&copy)]);
    assert!(!out.status.success());
    let told = String::from_utf8_lossy(&out.stderr);
    assert!(told.contains("did not settle in 5 passes"), "{told}");
    assert!(!docx(&["refresh", s(&file)]).status.success());
    assert_eq!(fs::read(&file).unwrap(), bytes);
    assert!(!copy.exists());
}

#[test]
fn a_wider_page_number_takes_its_room_on_the_line() {
    let lines = |cached: &str| {
        let number = field("NUMPAGES", cached);
        let text = "word ".repeat(17);
        let body =
            format!(r#"<w:p>{number}<w:r><w:t xml:space="preserve">{text}</w:t></w:r></w:p>"#);
        pages(plain(&body)).paras[&0].lines.len()
    };
    assert!(lines(&"9".repeat(200)) > lines("9"));
}

// ------------------------------------------------------------------ audit

fn picture(name: &str, descr: &str) -> String {
    format!(
        r#"<w:r><w:drawing><wp:inline><wp:extent cx="914400" cy="914400"/><wp:docPr id="1" name="{name}"{descr}/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:blipFill><a:blip r:embed="rId2"/></pic:blipFill></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r>"#
    )
}

fn heading(level: u8, text: &str) -> String {
    format!(r#"<w:p><w:pPr><w:pStyle w:val="H{level}"/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"#)
}

#[tokio::test]
async fn an_audit_finds_what_is_wrong_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let solid = r#"<w:p><w:r><w:drawing><wp:inline><wp:extent cx="914400" cy="914400"/><wp:docPr id="7" name="c"/><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/chart"><c:chart r:id="rId3"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#;
    let ex = r#"<w:p><w:r><mc:AlternateContent><mc:Choice Requires="cx1"><w:drawing><wp:inline><wp:extent cx="914400" cy="914400"/><wp:docPr id="8" name="x"/><a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/drawing/2014/chartex"><cx:chart r:id="rId4"/></a:graphicData></a:graphic></wp:inline></w:drawing></mc:Choice><mc:Fallback><w:pict/></mc:Fallback></mc:AlternateContent></w:r></w:p>"#;
    let exact = r#"<w:pPr><w:spacing w:line="240" w:lineRule="exact"/></w:pPr>"#;
    let body = [
        heading(1, "Top"),
        "<w:p/><w:p/><w:p/>".into(),
        heading(3, "Deep"),
        "<w:p/>".into(),
        format!(
            "<w:p>{exact}{}</w:p>",
            picture("clipped", r#" descr="A square""#)
        ),
        format!("<w:p>{}</w:p>", picture("silent", "")),
        para("Dear {{name}}, &lt;TODO&gt; and Lorem ipsum"),
        format!("<w:p>{}{}</w:p>", field("PAGE", ""), field("NUMPAGES", "9")),
        format!("<w:p>{}</w:p>", field("NUMPAGES", "1")),
        solid.into(),
        ex.into(),
        "<w:p/>".into(),
        format!(r#"<w:sectPr><w:headerReference w:type="default" r:id="rId1"/>{A4}</w:sectPr>"#),
    ];
    let style = |id: &str, base: &str, more: &str| {
        format!(
            r#"<w:style w:type="paragraph" w:styleId="{id}"><w:name w:val="{id}"/>{base}{more}</w:style>"#
        )
    };
    let level = |n: u8| format!(r#"<w:pPr><w:outlineLvl w:val="{}"/></w:pPr>"#, n - 1);
    let styles = [
        style("H1", "", &level(1)),
        style("H3", "", &level(3)),
        style("Lost", r#"<w:basedOn w:val="Gone"/>"#, ""),
        style("Ring", r#"<w:basedOn w:val="Rung"/>"#, ""),
        style("Rung", r#"<w:basedOn w:val="Ring"/>"#, ""),
    ];
    let head = para("{{head}}");
    let bytes = package(&body.concat(), &styles.concat(), &head);
    let file = write(dir.path(), "a.docx", &bytes);

    let report = stdout_json(&docx_ok(&["audit", s(&file), "--json"]));
    let findings = report["findings"].as_array().unwrap().iter();
    let found: Vec<(&str, &str)> = findings
        .filter(|f| f["code"] != "missing_glyphs")
        .map(|f| {
            (
                f["code"].as_str().unwrap(),
                f["target"].as_str().unwrap_or("-"),
            )
        })
        .collect();
    let expected = [
        ("consecutive_empty_paragraphs", "/body/p[2]"),
        ("unresolved_placeholder", "/body/p[9]"),
        ("unresolved_placeholder", "/body/p[9]"),
        ("unresolved_placeholder", "/body/p[9]"),
        ("unresolved_placeholder", "/hdr/p[1]"),
        ("skipped_heading_level", "/body/p[5]"),
        ("style_base_missing", "Lost"),
        ("style_base_cycle", "Ring"),
        ("style_base_cycle", "Rung"),
        ("picture_clipped_by_line_spacing", "/body/p[7]"),
        ("image_without_alt_text", "/body/p[8]"),
        ("field_not_evaluated", "/body/p[10]"),
        ("field_cache_stale", "/body/p[10]"),
        ("fallback_element", "/body/p[12]/chart[1]"),
        ("fallback_element", "/body/p[13]"),
    ];
    assert_eq!(found, expected);
    assert_eq!(report["pages"], 1);
    let fill = &report["page_fill"];
    assert_eq!(fill["cover"], fill["last_page"]);
    assert!(
        (0.3..0.9).contains(&fill["cover"].as_f64().unwrap()),
        "{fill}"
    );

    let ask = json!({ "path": "a.docx", "op": "audit", "params": {} });
    let reply = stdio(dir.path(), true, "docx_inspect", ask).await;
    assert_eq!(reply["result"]["structuredContent"], report);
    assert_eq!(fs::read(&file).unwrap(), bytes);

    // Both fallbacks are cards on the page.
    let layout = pages(bytes);
    let cards = layout.pages[0].charts.iter();
    let drawn: Vec<bool> = cards
        .map(|c| c.figure.is_some() || c.paras.is_empty())
        .collect();
    assert_eq!(drawn, [false, false]);

    let clean = write(dir.path(), "clean.docx", &plain(&para("All good")));
    let report = stdout_json(&docx_ok(&["audit", s(&clean), "--json"]));
    assert_eq!(report["findings"], json!([]));
}

/// The code, target and message of each finding about a field of `bytes`.
fn field_findings(bytes: Vec<u8>) -> Vec<(&'static str, String, String)> {
    let docx = DocxDocument::from_bytes(bytes, Default::default()).unwrap();
    let findings = docx_cli::audit::audit(&docx).unwrap().findings.into_iter();
    let own = findings.filter(|f| f.code.starts_with("field_"));
    own.map(|f| (f.code, f.target.unwrap_or_default(), f.message))
        .collect()
}

#[test]
fn only_a_field_that_would_show_something_else_is_stale() {
    let dirty = |instr: &str, cached: &str| {
        let field = field(instr, cached);
        field.replacen(r#""begin""#, r#""begin" w:dirty="true""#, 1)
    };
    let body = format!(
        "<w:p>{}{}{}</w:p>",
        dirty("PAGE", "1"),
        dirty("MERGEFIELD Name", "Ann"),
        dirty("NUMPAGES", "7")
    );
    let [(code, _, message)] = &field_findings(plain(&body))[..] else {
        panic!("one finding")
    };
    assert_eq!(*code, "field_cache_stale");
    assert_eq!(message, "NUMPAGES stores 7, now 1");

    // Page numbers that do not settle leave nothing to compare with, but an empty result shows.
    let unsettled = |behind: &str| {
        let mut all = (20..140).map(|words| restless(words, behind));
        let found = all.find(|bytes| {
            let docx = DocxDocument::from_bytes(bytes.clone(), Default::default()).unwrap();
            refreshed(&docx, &EditOptions::default()).is_err()
        });
        field_findings(found.expect("a document whose page number moves itself"))
    };
    assert_eq!(unsettled(""), []);
    let [(code, target, message)] = &unsettled(&field("MERGEFIELD Name", ""))[..] else {
        panic!("one finding")
    };
    assert_eq!(
        (*code, target.as_str()),
        ("field_not_evaluated", "/body/p[9]")
    );
    assert_eq!(message, "MERGEFIELD Name has no stored result");
}

#[test]
fn fields_behind_a_table_of_contents_in_its_last_paragraph_are_audited() {
    let entry = format!("{}{}", run("Top"), field(r"PAGEREF _Toc1 \h", "8"));
    let behind = format!("{}{}", field("SEQ Figure", "4"), field("NUMPAGES", "9"));
    let top = r#"<w:p><w:pPr><w:pStyle w:val="H1"/></w:pPr><w:bookmarkStart w:id="1" w:name="_Toc1"/><w:r><w:t>Top</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#;
    let one = contents(&entry, &behind);
    let own_end = one.replacen(
        r#"</w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ"#,
        r#"</w:r></w:p><w:p><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> SEQ"#,
        1,
    );
    assert_ne!(one, own_end);
    let control = format!("<w:sdt><w:sdtContent>{one}</w:sdtContent></w:sdt>");
    for toc in [one, own_end, control] {
        let body = format!("{toc}{top}<w:sectPr>{A4}</w:sectPr>");
        let found = field_findings(package(&body, HEADED, "<w:p/>"));
        let told: Vec<&str> = found.iter().map(|f| f.2.as_str()).collect();
        let [toc, seq, count] = told[..] else {
            panic!("{told:?}")
        };
        assert!(toc.starts_with("TOC") && toc.contains("no longer matches"));
        assert_eq!(seq, "SEQ Figure stores 4, now 1");
        assert_eq!(count, "NUMPAGES stores 9, now 1");
    }
}

#[test]
fn a_locked_control_behind_a_table_of_contents_hides_no_field_before_it() {
    let locked = format!(
        r#"<w:sdt><w:sdtPr><w:lock w:val="contentLocked"/></w:sdtPr><w:sdtContent>{}</w:sdtContent></w:sdt>"#,
        field("PAGE", "1")
    );
    let stale = [("PAGE", "7"), ("NUMPAGES", "8"), ("SEQ Figure", "9")];
    let behind = stale.map(|(instr, cached)| field(instr, cached)).concat() + &locked;
    let entry = format!("{}{}", run("Top"), field(r"PAGEREF _Toc1 \h", "8"));
    let body = format!("{}<w:sectPr>{A4}</w:sectPr>", contents(&entry, &behind));
    let found = field_findings(package(&body, HEADED, "<w:p/>"));
    let told: Vec<&str> = found.iter().map(|f| f.2.as_str()).collect();
    for (instr, cached) in stale {
        let message = format!("{instr} stores {cached}, now 1");
        assert!(told.contains(&message.as_str()), "{message}: {told:?}");
    }
}

#[test]
fn a_blank_last_page_is_empty_whatever_its_paragraph_shows_before() {
    let last_page = |held: &str| {
        let docx = DocxDocument::from_bytes(plain(held), Default::default()).unwrap();
        let report = docx_cli::audit::audit(&docx).unwrap();
        assert_eq!(report.pages, 2);
        report.page_fill.last_page
    };
    let blank = "<w:r><w:br/></w:r>".repeat(20);
    for first in [field("PAGE", "1"), run("text"), String::new()] {
        let held = format!("<w:p>{first}{TURN}{blank}</w:p>");
        assert_eq!(last_page(&held), 0., "{first}");
    }
    let shown = format!("<w:p>{TURN}{blank}{}</w:p>", field("PAGE", "2"));
    assert!(last_page(&shown) > 0.3);
}

#[test]
fn a_page_of_page_numbers_is_as_full_as_one_of_the_same_text() {
    let fill = |held: &str| {
        let bytes = plain(&format!("<w:p>{held}</w:p>").repeat(30));
        let docx = DocxDocument::from_bytes(bytes, Default::default()).unwrap();
        docx_cli::audit::audit(&docx).unwrap().page_fill.cover
    };
    let literal = fill(&run("1"));
    assert!(literal > 0.3, "{literal}");
    for instr in ["PAGE", "NUMPAGES", "SEQ A", "PAGEREF x"] {
        assert_eq!(fill(&field(instr, "1")), literal, "{instr}");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn an_audit_names_the_characters_without_a_glyph() {
    let dir = tempfile::tempdir().unwrap();
    let fonts = latin_font(dir.path());
    let file = write(dir.path(), "a.docx", &plain(&para("가")));
    let args = ["audit", s(&file), "--json", "--font-dir", s(&fonts)];
    let report = stdout_json(&bare_host(dir.path(), &args, None));
    let [finding] = &report["findings"].as_array().unwrap()[..] else {
        panic!("{report}")
    };
    assert_eq!(finding["code"], "missing_glyphs");
    assert!(
        finding["message"].as_str().unwrap().contains("Hangul"),
        "{finding}"
    );
}
