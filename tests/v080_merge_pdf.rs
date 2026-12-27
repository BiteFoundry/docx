//! v0.8.0 mail merge to PDF: `merge --pdf` writes each record as a document and a PDF,
//! `--pdf-only` the PDFs alone, with `--markup` for tracked changes, the same over CLI, MCP and
//! HTTP, with `--read-only` and `--root` enforced. The template and records are ASCII, so
//! every glyph is there whatever fonts the host has.

use std::{
    fs,
    path::Path,
    process::{Command as Process, Output},
};

use axum::{
    body::Body,
    http::{header, Request, StatusCode},
    Router,
};
use bitefoundry_mcp::handle_json_line;
use bitefoundry_serve::{harden_router, HardenedServeConfig, ServeOptions};
use docx_cli::{
    mcp::{self, DocxMcp},
    ops::{self, PathScope},
    serve,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

#[path = "support/mcp.rs"]
mod mcp_support;
use mcp_support::mcp_request;

// ------------------------------------------------------------------ helpers

fn docx(args: &[&str]) -> Output {
    Process::new(env!("CARGO_BIN_EXE_docx"))
        .args(args)
        .output()
        .unwrap()
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

async fn mcp_call(handler: &DocxMcp, read_only: bool, name: &str, args: Value) -> Value {
    let line = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": mcp_request(name, args)
    })
    .to_string();
    let reply = handle_json_line(&line, &mcp::config(read_only), handler)
        .await
        .unwrap();
    serde_json::from_str(&reply).unwrap()
}

async fn mcp_ok(handler: &DocxMcp, name: &str, args: Value) -> Value {
    let reply = mcp_call(handler, false, name, args).await;
    assert!(!tool_failed(&reply), "{name}: {reply}");
    reply["result"]["structuredContent"].clone()
}

fn tool_failed(reply: &Value) -> bool {
    reply["error"].is_object() || reply["result"]["isError"] == true
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

fn request(method: &str, uri: &str, token: &str, body: Option<Value>) -> Request<Body> {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8788")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    match body {
        Some(body) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => builder.body(Body::empty()),
    }
    .unwrap()
}

async fn post(app: &Router, token: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    send(app, request("POST", uri, token, Some(body))).await
}

fn hardened(root: &Path, read_only: bool) -> (Router, String) {
    let (_addr, config) = HardenedServeConfig::from_options(&ServeOptions::loopback(8788)).unwrap();
    let token = config.auth.auth.token().unwrap().to_string();
    let scope = PathScope::new(Some(root)).unwrap();
    (
        harden_router(serve::build_router(scope, read_only), &config),
        token,
    )
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

struct Huffman {
    count: [u16; 16],
    symbols: Vec<u16>,
}

fn huffman(lengths: &[u8]) -> Huffman {
    let mut count = [0u16; 16];
    for &len in lengths {
        count[usize::from(len)] += 1;
    }
    count[0] = 0;
    let mut symbols: Vec<u16> = (0..lengths.len() as u16).collect();
    symbols.retain(|&s| lengths[usize::from(s)] != 0);
    symbols.sort_by_key(|&s| lengths[usize::from(s)]);
    Huffman { count, symbols }
}

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn take(&mut self, n: usize) -> usize {
        let mut value = 0;
        for i in 0..n {
            value |= usize::from(self.data[self.pos / 8] >> (self.pos % 8) & 1) << i;
            self.pos += 1;
        }
        value
    }

    fn symbol(&mut self, codes: &Huffman) -> usize {
        let (mut code, mut first, mut index) = (0, 0, 0);
        for len in 1..16 {
            code |= self.take(1);
            let count = usize::from(codes.count[len]);
            if code < first + count {
                return usize::from(codes.symbols[index + code - first]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        panic!("not a Huffman code");
    }
}

/// Inflates a zlib stream (RFC 1950 / 1951): the tests have no decompressor to call.
fn inflate(zlib: &[u8]) -> Vec<u8> {
    const LENGTHS: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const DISTANCES: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut bits = Bits {
        data: &zlib[2..],
        pos: 0,
    };
    let mut out = Vec::new();
    loop {
        let last = bits.take(1) == 1;
        let (literals, distances) = match bits.take(2) {
            0 => {
                let at = bits.pos.div_ceil(8);
                let len = usize::from(u16::from_le_bytes([bits.data[at], bits.data[at + 1]]));
                out.extend(&bits.data[at + 4..at + 4 + len]);
                bits.pos = (at + 4 + len) * 8;
                if last {
                    return out;
                }
                continue;
            }
            1 => {
                let mut fixed = [8u8; 288];
                fixed[144..256].fill(9);
                fixed[256..280].fill(7);
                (huffman(&fixed), huffman(&[5; 30]))
            }
            _ => {
                let (literals, distances) = (bits.take(5) + 257, bits.take(5) + 1);
                let mut lengths = [0u8; 19];
                for &at in &ORDER[..bits.take(4) + 4] {
                    lengths[at] = bits.take(3) as u8;
                }
                let codes = huffman(&lengths);
                let mut lengths = Vec::new();
                while lengths.len() < literals + distances {
                    let (len, times) = match bits.symbol(&codes) {
                        16 => (*lengths.last().unwrap(), 3 + bits.take(2)),
                        17 => (0, 3 + bits.take(3)),
                        18 => (0, 11 + bits.take(7)),
                        len => (len as u8, 1),
                    };
                    lengths.extend(vec![len; times]);
                }
                (huffman(&lengths[..literals]), huffman(&lengths[literals..]))
            }
        };
        loop {
            match bits.symbol(&literals) {
                256 => break,
                byte if byte < 256 => out.push(byte as u8),
                symbol => {
                    let symbol = symbol - 257;
                    let extra = if symbol < 8 || symbol == 28 {
                        0
                    } else {
                        (symbol - 4) / 4
                    };
                    let len = LENGTHS[symbol] + bits.take(extra);
                    let symbol = bits.symbol(&distances);
                    let extra = if symbol < 4 { 0 } else { (symbol - 2) / 2 };
                    let from = out.len() - DISTANCES[symbol] - bits.take(extra);
                    for i in 0..len {
                        out.push(out[from + i]);
                    }
                }
            }
        }
        if last {
            return out;
        }
    }
}

/// The deflated page contents and character maps of `pdf`, inflated, as text.
fn streams(pdf: &[u8]) -> Vec<String> {
    let (mut out, mut rest) = (Vec::new(), pdf);
    while let Some(at) = find(rest, b"stream\n") {
        let (dict, body) = (&rest[..at], &rest[at + 7..]);
        let end = find(body, b"endstream").unwrap();
        let dict = dict.rsplit(|&b| b == b'\n').nth(1).unwrap();
        if find(dict, b"FlateDecode").is_some()
            && (find(dict, b"/Type").is_none() || find(dict, b"/Type/CMap").is_some())
        {
            out.push(String::from_utf8_lossy(&inflate(&body[..end])).into_owned());
        }
        rest = &body[end + 9..];
    }
    out
}

/// The characters the fonts of `pdf` map their glyphs back to: the text that can be found in it.
fn pdf_chars(pdf: &[u8]) -> String {
    assert!(pdf.starts_with(b"%PDF-"));
    let maps = streams(pdf);
    let maps = maps.iter().filter(|map| map.contains("beginbfchar"));
    let pairs = maps.flat_map(|map| map.lines()).filter_map(|line| {
        let code = line.strip_prefix('<')?.split_once("> <")?.1;
        char::from_u32(u32::from_str_radix(code.strip_suffix('>')?, 16).ok()?)
    });
    pairs.collect()
}

/// File names in `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A root holding a one-line letter and two records whose names share no capital letter.
fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    ops::import_md_str("Dear {{name}}\n", &dir.path().join("letter.docx")).unwrap();
    let people = json!([{ "name": "Quincy" }, { "name": "Zelda" }]);
    fs::write(dir.path().join("people.json"), people.to_string()).unwrap();
    dir
}

/// `0001.pdf` and `0002.pdf` of `dir` are PDFs that hold the name of their own record and not
/// the other one's.
fn assert_pdfs(dir: &Path) {
    let first = pdf_chars(&fs::read(dir.join("0001.pdf")).unwrap());
    let second = pdf_chars(&fs::read(dir.join("0002.pdf")).unwrap());
    assert!("DearQuincy".chars().all(|c| first.contains(c)), "{first}");
    assert!("DearZelda".chars().all(|c| second.contains(c)), "{second}");
    assert!(!first.contains('Z') && !second.contains('Q'));
}

/// What each record of a merge reply says of its PDF, the paths left out.
fn pdf_pages(reply: &Value) -> Vec<Value> {
    let outputs = reply["outputs"].as_array().unwrap().iter();
    outputs.map(|o| o["pdf"]["pages"].clone()).collect()
}

/// Runs `docx merge` of the letter and its records into `<root>/<out>` with `extra` flags.
fn merge(root: &Path, out: &str, extra: &[&str]) -> Output {
    let (letter, people) = (root.join("letter.docx"), root.join("people.json"));
    let out = root.join(out);
    let mut args = vec![
        "merge",
        s(&letter),
        "--data",
        s(&people),
        "--out-dir",
        s(&out),
    ];
    args.extend(extra);
    docx(&args)
}

fn merge_json(root: &Path, out: &str, extra: &[&str]) -> Value {
    let run = merge(root, out, &[extra, &["--json"]].concat());
    let text = String::from_utf8(run.stdout).unwrap();
    let err = String::from_utf8_lossy(&run.stderr);
    assert!(run.status.success(), "{out}: {text} {err}");
    serde_json::from_str(&text).unwrap()
}

// ------------------------------------------------------------------ CLI

#[test]
fn merge_pdf_writes_a_document_and_a_pdf_of_its_own_text_per_record() {
    let dir = workspace();
    let root = dir.path();
    let reply = merge_json(root, "both", &["--pdf"]);
    let out = root.join("both");
    assert_eq!(
        names(&out),
        ["0001.docx", "0001.pdf", "0002.docx", "0002.pdf"]
    );
    assert_pdfs(&out);
    let outputs = reply["outputs"].as_array().unwrap();
    assert_eq!(outputs.len(), 2);
    for (record, stem) in outputs.iter().zip(["0001", "0002"]) {
        let (docx, pdf) = (
            out.join(format!("{stem}.docx")),
            out.join(format!("{stem}.pdf")),
        );
        assert_eq!(Path::new(record["output"].as_str().unwrap()), docx);
        assert_eq!(Path::new(record["pdf"]["output"].as_str().unwrap()), pdf);
        assert_eq!(record["pdf"]["pages"], 1);
        let written = fs::metadata(&pdf).unwrap().len();
        assert_eq!(record["pdf"]["bytes_written"].as_u64(), Some(written));
        assert_eq!(record["placeholder_replacements"], 1);
    }

    // without --json each file written is a line of its own
    let plain = merge(root, "marked", &["--pdf", "--markup", "all"]);
    let text = String::from_utf8_lossy(&plain.stdout);
    assert!(plain.status.success(), "{text}");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 5, "{text}");
    for (line, name) in lines.iter().zip(names(&root.join("marked"))) {
        assert!(line.ends_with(&name), "{line} {name}");
    }
    assert!(lines[4].starts_with("Merged 2 documents"));
    assert_pdfs(&root.join("marked"));
}

#[test]
fn merge_pdf_only_writes_the_pdfs_alone() {
    let dir = workspace();
    let root = dir.path();
    let reply = merge_json(root, "only", &["--pdf-only"]);
    assert_eq!(names(&root.join("only")), ["0001.pdf", "0002.pdf"]);
    assert_pdfs(&root.join("only"));
    for record in reply["outputs"].as_array().unwrap() {
        let fields = record.as_object().unwrap();
        assert!(!fields.contains_key("output"), "{record}");
        assert_eq!(record["pdf"]["pages"], 1);
    }
    assert_eq!(reply["total_placeholders"], 2);

    let plain = merge(root, "simple", &["--pdf-only", "--markup", "simple"]);
    let text = String::from_utf8_lossy(&plain.stdout);
    assert!(plain.status.success(), "{text}");
    assert_eq!(names(&root.join("simple")), ["0001.pdf", "0002.pdf"]);
    assert!(
        text.contains("0001.pdf") && !text.contains(".docx"),
        "{text}"
    );
}

#[test]
fn merge_refuses_markup_without_pdf_and_an_unknown_markup_before_writing() {
    let dir = workspace();
    let root = dir.path();
    let alone = merge(root, "out", &["--markup", "all"]);
    assert!(!alone.status.success());
    let err = String::from_utf8_lossy(&alone.stderr);
    assert!(err.contains("markup goes with pdf"), "{err}");
    for flag in ["--pdf", "--pdf-only"] {
        assert!(!merge(root, "out", &[flag, "--markup", "red"])
            .status
            .success());
    }
    assert!(!root.join("out").exists());
}

// ------------------------------------------------------------------ MCP and HTTP

#[tokio::test]
async fn merge_to_pdf_is_the_same_over_cli_mcp_and_http() {
    let dir = workspace();
    let root = dir.path();
    let cli = merge_json(root, "cli", &["--pdf", "--markup", "all"]);
    let handler = DocxMcp::new(PathScope::new(Some(root)).unwrap());
    let (app, token) = hardened(root, false);
    let args = |out: &str, extra: Value| {
        let mut args = json!({ "path": "letter.docx", "data_path": "people.json", "out_dir": out });
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };

    let both = json!({ "pdf": true, "markup": "all" });
    let mcp = mcp_ok(&handler, "edit/merge", args("mcp", both.clone())).await;
    let (status, http) = post(&app, &token, "/api/merge", args("http", both)).await;
    assert_eq!(status, StatusCode::OK, "{http}");
    for (reply, out) in [(&mcp, "mcp"), (&http, "http")] {
        assert_eq!(names(&root.join(out)), names(&root.join("cli")));
        assert_pdfs(&root.join(out));
        assert_eq!(pdf_pages(reply), pdf_pages(&cli));
        assert!(reply["outputs"][1]["output"].is_string(), "{reply}");
    }

    let only = json!({ "pdf_only": true, "markup": "simple" });
    let mcp = mcp_ok(&handler, "edit/merge", args("mcp-only", only.clone())).await;
    let (status, http) = post(&app, &token, "/api/merge", args("http-only", only)).await;
    assert_eq!(status, StatusCode::OK, "{http}");
    for (reply, out) in [(&mcp, "mcp-only"), (&http, "http-only")] {
        assert_eq!(names(&root.join(out)), ["0001.pdf", "0002.pdf"]);
        assert_pdfs(&root.join(out));
        assert_eq!(pdf_pages(reply), pdf_pages(&cli));
        assert!(reply["outputs"][0].get("output").is_none(), "{reply}");
    }

    // markup without a PDF to print it in, and a markup that is not one
    let refused = [
        (
            json!({ "markup": "all" }),
            "markup goes with pdf",
            "markup goes with pdf",
        ),
        (
            json!({ "pdf": true, "markup": "red" }),
            "params.markup: ",
            "is not none, simple or all",
        ),
    ];
    for (extra, said, why) in refused {
        let reply = mcp_call(&handler, false, "edit/merge", args("bad", extra.clone())).await;
        assert!(reply.to_string().contains(said), "{reply}");
        let (status, body) = post(&app, &token, "/api/merge", args("bad", extra)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.to_string().contains(why), "{body}");
    }
    assert!(!root.join("bad").exists());
}

#[tokio::test]
async fn read_only_and_root_hold_for_a_merge_to_pdf() {
    let dir = workspace();
    let root = dir.path().join("root");
    fs::create_dir(&root).unwrap();
    for name in ["letter.docx", "people.json"] {
        fs::copy(dir.path().join(name), root.join(name)).unwrap();
    }
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let inside = json!({ "path": "letter.docx", "data_path": "people.json", "out_dir": "out", "pdf_only": true });
    let blocked = mcp_call(&handler, true, "edit/merge", inside.clone()).await;
    assert!(tool_failed(&blocked), "{blocked}");
    let (app, token) = hardened(&root, true);
    let (status, body) = post(&app, &token, "/api/merge", inside.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!root.join("out").exists());

    let mut outside = inside;
    outside["out_dir"] = json!("../out");
    let escaped = mcp_call(&handler, false, "edit/merge", outside.clone()).await;
    assert!(escaped.to_string().contains("outside --root"), "{escaped}");
    let (app, token) = hardened(&root, false);
    let (status, body) = post(&app, &token, "/api/merge", outside).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!dir.path().join("out").exists());
}
