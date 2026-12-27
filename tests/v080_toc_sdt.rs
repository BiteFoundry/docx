//! v0.8.0 authoring: `toc insert` adds a table of contents whose page numbers are those of the
//! document that holds it, and `sdt insert` adds a content control in a paragraph of its own or
//! among the text of one, the same over CLI, MCP and HTTP, with `--read-only` and `--root`
//! enforced.

use std::{
    fs,
    path::{Path, PathBuf},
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

fn ok(args: &[&str]) -> String {
    let out = docx(args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn ok_json(args: &[&str]) -> Value {
    serde_json::from_str(&ok(&[args, &["--json"]].concat())).unwrap()
}

/// The error a failing command prints.
fn err(args: &[&str]) -> String {
    let out = docx(args);
    assert!(!out.status.success(), "{args:?} succeeded");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// `Intro` on the first page, then the headings `Alpha`, `Beta` and `Gamma`, each starting a
/// page of its own: no digit anywhere.
fn chapters(dir: &Path, name: &str) -> PathBuf {
    let doc = dir.join(name);
    ok(&["new", s(&doc), "--no-open"]);
    ok(&["set", s(&doc), "/body/p[1]", "--text", "Intro"]);
    for (i, title) in ["Alpha", "Beta", "Gamma"].iter().enumerate() {
        let (after, made) = (format!("/body/p[{}]", i + 1), format!("/body/p[{}]", i + 2));
        let heading = ["--text", title, "--heading", "1"];
        ok(&[&["insert", s(&doc), "--after", &after], &heading[..]].concat());
        ok(&["set", s(&doc), &made, "--page-break-before", "true"]);
    }
    doc
}

/// The text of each paragraph of the body, tabs as spaces.
fn texts(doc: &Path) -> Vec<String> {
    let body = serde_json::to_value(ops::get(doc, None).unwrap()).unwrap();
    let blocks = body["blocks"].as_array().unwrap().iter();
    blocks
        .map(|b| b["text"].as_str().unwrap().replace('\t', " "))
        .collect()
}

fn sdts(doc: &Path) -> Vec<Value> {
    let list = serde_json::to_value(ops::sdts(doc).unwrap()).unwrap();
    list["sdts"].as_array().unwrap().clone()
}

/// The control at `target`, as `docx sdt list --json` gives it.
fn sdt(doc: &Path, target: &str) -> Value {
    let found = sdts(doc).into_iter().find(|c| c["target"] == target);
    found.unwrap_or_else(|| panic!("no control at {target}"))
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

async fn post(app: &Router, token: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::HOST, "127.0.0.1:8788")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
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

fn with(path: &str, mut args: Value) -> Value {
    args["path"] = json!(path);
    args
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

// ------------------------------------------------------------------ toc insert

const TOC: [&str; 8] = [
    "Intro", "Alpha 2", "Beta 3", "Gamma 4", "", "Alpha", "Beta", "Gamma",
];

/// The table of contents takes the rest of the first page, so the chapters are on pages 2, 3
/// and 4: the numbers of the document without it (1, 2 and 3 if it took no room) are wrong.
#[tokio::test]
async fn toc_insert_writes_the_page_each_heading_is_on_the_same_on_cli_mcp_and_http() {
    let dir = tempfile::tempdir().unwrap();
    let [cli, by_mcp, by_http] =
        ["cli.docx", "mcp.docx", "http.docx"].map(|n| chapters(dir.path(), n));
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path(), false);
    let args = json!({ "after": "/body/p[1]" });

    let made = ok_json(&["toc", "insert", s(&cli), "--after", "/body/p[1]"]);
    let by_tool = mcp_ok(&handler, "edit/toc_insert", with("mcp.docx", args.clone())).await;
    let (status, by_route) = post(&app, &token, "/api/toc/insert", with("http.docx", args)).await;
    assert_eq!(status, StatusCode::OK, "{by_route}");
    let toc = &by_tool["results"][0];
    for (reply, toc, doc) in [
        (&made, &made, &cli),
        (&by_tool, toc, &by_mcp),
        (&by_route, &by_route, &by_http),
    ] {
        assert_eq!(Path::new(reply["output"].as_str().unwrap()), doc.as_path());
        assert_eq!(toc["created_path"], "/body/p[2]", "{reply}");
        assert_eq!(toc["entries"], 3, "{reply}");
        assert_eq!(toc["converged"], true, "{reply}");
        assert_eq!(reply["signature_stripped"], false, "{reply}");
        assert_eq!(texts(doc), TOC);
        let fields = serde_json::to_value(ops::fields(doc).unwrap()).unwrap();
        assert_eq!(fields["toc"]["existing_entries"], 3, "{fields}");
        assert_eq!(
            fields["fields"][0]["cached_result"],
            "Alpha\t2\nBeta\t3\nGamma\t4"
        );
    }
    assert_eq!(made["iterations"], toc["iterations"]);
    assert_eq!(by_tool["created_paths"], json!(["/body/p[2]"]));
    assert_eq!(made["iterations"], by_route["iterations"]);
    assert!(ok(&["get", s(&cli), "/body"]).contains("Beta 3"));

    // the PDF prints the same pages: four of them, and the only digits are the page numbers
    let pdf = dir.path().join("cli.pdf");
    let exported = ok_json(&["export", s(&cli), "-o", s(&pdf)]);
    assert_eq!(exported["pages"], 4, "{exported}");
    let chars = pdf_chars(&fs::read(&pdf).unwrap());
    let mut digits: Vec<char> = chars.chars().filter(char::is_ascii_digit).collect();
    digits.sort_unstable();
    digits.dedup();
    assert_eq!(digits, ['2', '3', '4'], "{chars}");

    // a second table of contents is refused, and nothing is written
    let before = fs::read(&cli).unwrap();
    let again = json!({ "path": "cli.docx" });
    assert!(err(&["toc", "insert", s(&cli)]).contains("already has a TOC field"));
    let reply = mcp_call(&handler, false, "edit/toc_insert", again.clone()).await;
    assert!(tool_failed(&reply), "{reply}");
    assert!(reply.to_string().contains("already has a TOC field"));
    let (status, reply) = post(&app, &token, "/api/toc/insert", again).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(fs::read(&cli).unwrap(), before);
    // which toc update still rebuilds to the same numbers
    ok(&["toc", "update", s(&cli)]);
    assert_eq!(texts(&cli), TOC);
}

#[test]
fn toc_insert_takes_levels_and_plain_entries_and_goes_first_by_default() {
    let dir = tempfile::tempdir().unwrap();
    let doc = chapters(dir.path(), "a.docx");
    let sub = ["--after", "/body/p[2]", "--text", "Sub", "--heading", "2"];
    ok(&[&["insert", s(&doc)], &sub[..]].concat());
    let (copy, before) = (dir.path().join("copy.docx"), fs::read(&doc).unwrap());

    let levels = ["--max-level", "1", "--no-hyperlinks", "-o", s(&copy)];
    let made = ok_json(&[&["toc", "insert", s(&doc)], &levels[..]].concat());
    assert_eq!(made["created_path"], "/body/p[1]");
    assert_eq!(made["entries"], 3, "Sub is a level 2 heading: {made}");
    assert_eq!(fs::read(&doc).unwrap(), before);
    assert_eq!(texts(&copy)[..4], ["Alpha 2", "Beta 3", "Gamma 4", ""]);
    let fields = serde_json::to_value(ops::fields(&copy).unwrap()).unwrap();
    let switches = fields["toc"]["switches"].as_str().unwrap();
    assert!(
        switches.contains(r#"\o "1-1""#) && !switches.contains("\\h"),
        "{switches}"
    );

    // every level: the sub-heading is listed on the page of its chapter
    let all = ok_json(&["toc", "insert", s(&doc), "--max-level", "2"]);
    assert_eq!(all["entries"], 4, "{all}");
    assert_eq!(texts(&doc)[..4], ["Alpha 2", "Sub 2", "Beta 3", "Gamma 4"]);

    let levels = err(&[
        "toc",
        "insert",
        s(&copy),
        "--min-level",
        "3",
        "--max-level",
        "2",
    ]);
    assert!(!levels.is_empty());
    assert!(err(&["toc", "insert", s(&doc), "--title", "Contents"]).contains("--title"));
}

// ------------------------------------------------------------------ sdt insert

/// A document whose one paragraph is `one`.
fn one(dir: &Path, name: &str) -> PathBuf {
    let doc = dir.join(name);
    ok(&["new", s(&doc), "--no-open"]);
    ok(&["set", s(&doc), "/body/p[1]", "--text", "one"]);
    doc
}

fn insert_sdt(doc: &Path, args: &[&str]) -> String {
    let made = ok_json(&[&["sdt", s(doc), "insert"], args].concat());
    assert_eq!(made["created_paths"].as_array().unwrap().len(), 1, "{made}");
    made["created_paths"][0].as_str().unwrap().to_string()
}

#[test]
fn sdt_insert_makes_each_kind_of_control_that_list_get_and_set_then_see() {
    let dir = tempfile::tempdir().unwrap();
    let doc = one(dir.path(), "a.docx");
    let after = ["--after", "/body/p[1]"];
    let put = |args: &[&str]| insert_sdt(&doc, &[args, &after[..]].concat());

    // each in a paragraph of its own right after `one`, so the last made comes first
    let checkbox = ["--kind", "checkbox", "--checked", "true", "--tag", "agree"];
    assert_eq!(put(&checkbox), "/body/p[2]/sdt[1]");
    let colors = ["--option", "Red=r", "--option", "Blue", "--alias", "Color"];
    put(&[&["--kind", "dropdown", "--dropdown", "Blue"], &colors[..]].concat());
    put(&[
        "--kind",
        "combobox",
        "--option",
        "Small",
        "--dropdown",
        "Huge",
    ]);
    let slashes = ["--date-format", "yyyy/MM/dd", "--lock", "sdt"];
    put(&[&["--kind", "date", "--date", "2026-03-04"], &slashes[..]].concat());
    put(&["--kind", "plain-text", "--placeholder", "Your name"]);
    put(&["--kind", "rich_text", "--text", "Rich"]);
    assert_eq!(
        texts(&doc),
        [
            "one",
            "Rich",
            "Your name",
            "2026/03/04",
            "Huge",
            "Blue",
            "☑"
        ]
    );

    let at = |p: usize| sdt(&doc, &format!("/body/p[{p}]/sdt[1]"));
    assert_eq!(at(2)["kind"], "rich_text");
    assert_eq!(at(3)["kind"], "plain_text");
    assert_eq!(at(3)["showing_placeholder"], true);
    let date = at(4);
    assert_eq!(date["kind"]["date"]["full_date"], "2026-03-04T00:00:00Z");
    assert_eq!(date["kind"]["date"]["format"], "yyyy/MM/dd");
    assert_eq!(date["lock"], "sdt_locked");
    assert_eq!(at(5)["kind"]["dropdown"]["options"][0]["value"], "Small");
    let list = at(6);
    assert_eq!(list["alias"], "Color");
    assert_eq!(list["kind"]["dropdown"]["selected_value"], "Blue");
    assert_eq!(
        list["kind"]["dropdown"]["options"],
        json!([
            { "display_text": "Red", "value": "r" },
            { "display_text": "Blue", "value": "Blue" }
        ])
    );
    assert_eq!(at(7)["tag"], "agree");
    assert_eq!(at(7)["kind"]["checkbox"]["checked"], true);
    let listed = ok(&["sdt", s(&doc), "list"]);
    assert_eq!(listed.lines().count(), 6, "{listed}");
    assert!(
        listed.contains("/body/p[6]/sdt[1]\tdropdown\tColor\tBlue"),
        "{listed}"
    );

    // among the text of a paragraph: before a character, and at the end
    let inside = ["--kind", "plain_text", "--in", "/body/p[1]"];
    let middle = insert_sdt(
        &doc,
        &[&inside[..], &["--at-char", "1", "--text", "X"]].concat(),
    );
    assert_eq!(middle, "/body/p[1]/sdt[1]");
    assert_eq!(texts(&doc)[0], "oXne");
    let end = insert_sdt(&doc, &["--kind", "checkbox", "--in", "/body/p[1]"]);
    assert_eq!(end, "/body/p[1]/sdt[2]");
    assert_eq!(texts(&doc)[0], "oXne☐");
    assert_eq!(texts(&doc).len(), 7);

    // every one of them takes a new value
    for (target, flag, value, shown) in [
        ("/body/p[1]/sdt[1]", "--text", "Y", "Y"),
        ("/body/p[1]/sdt[2]", "--checked", "true", "☑"),
        ("/body/p[2]/sdt[1]", "--text", "Richer", "Richer"),
        ("/body/p[3]/sdt[1]", "--text", "Kim", "Kim"),
        ("/body/p[4]/sdt[1]", "--date", "2027-01-02", "2027/01/02"),
        ("/body/p[5]/sdt[1]", "--dropdown", "Small", "Small"),
        ("/body/p[6]/sdt[1]", "--dropdown", "r", "Red"),
        ("tag:agree", "--checked", "false", "☐"),
    ] {
        ok(&["sdt", s(&doc), "set", target, flag, value]);
        let target = target.replace("tag:agree", "/body/p[7]/sdt[1]");
        assert_eq!(sdt(&doc, &target)["text"], shown, "{target}");
    }
    assert_eq!(
        texts(&doc),
        ["oYne☑", "Richer", "Kim", "2027/01/02", "Small", "Red", "☐"]
    );
}

#[test]
fn sdt_insert_refuses_bad_input_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let doc = one(dir.path(), "a.docx");
    let before = fs::read(&doc).unwrap();
    let bad = |args: &[&str]| err(&[&["sdt", s(&doc), "insert"], args].concat());
    let both = [
        "--kind",
        "checkbox",
        "--after",
        "/body/p[1]",
        "--in",
        "/body/p[1]",
    ];
    for (args, says) in [
        (&["--kind", "picture"][..], "is not checkbox, dropdown"),
        (&both[..], "cannot be used with"),
        (&["--kind", "checkbox", "--at-char", "1"], "--in"),
        (&["--kind", "checkbox", "--lock", "all"], "--lock"),
        (
            &["--kind", "checkbox", "--checked", "true", "--text", "x"],
            "only one of",
        ),
        (&["--kind", "date", "--display-text", "soon"], "--date"),
        (&["--kind", "date", "--date", "tomorrow"], "date"),
        (
            &["--kind", "dropdown", "--option", "A", "--dropdown", "B"],
            "\"B\"",
        ),
        (
            &["--kind", "checkbox", "--in", "/body/p[1]", "--at-char", "9"],
            "9",
        ),
        (
            &["--kind", "checkbox", "--after", "/body/p[5]"],
            "/body/p[5]",
        ),
        (&["--kind", "checkbox", "--block"], "--block"),
    ] {
        let message = bad(args);
        assert!(message.contains(says), "{args:?}: {message}");
    }
    assert_eq!(fs::read(&doc).unwrap(), before);
    // sdt set still wants a value
    let made = insert_sdt(&doc, &["--kind", "checkbox"]);
    assert!(err(&["sdt", s(&doc), "set", &made]).contains("required"));
}

#[tokio::test]
async fn sdt_insert_is_the_same_on_cli_mcp_and_http() {
    let dir = tempfile::tempdir().unwrap();
    let [cli, by_mcp, by_http] = ["cli.docx", "mcp.docx", "http.docx"].map(|n| one(dir.path(), n));
    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    let (app, token) = hardened(dir.path(), false);

    let flags: [&[&str]; 3] = [
        &[
            "--kind",
            "combobox",
            "--after",
            "/body/p[1]",
            "--option",
            "Red=r",
            "--option",
            "Blue",
            "--dropdown",
            "Blue",
            "--alias",
            "Color",
            "--tag",
            "color",
            "--lock",
            "sdt",
        ],
        &[
            "--kind",
            "date",
            "--in",
            "/body/p[1]",
            "--at-char",
            "2",
            "--date",
            "2026-03-04",
            "--display-text",
            "March 4",
            "--date-format",
            "MMMM d",
        ],
        &["--kind", "plain-text", "--placeholder", "Name"],
    ];
    let calls = [
        json!({
            "kind": "combobox", "after": "/body/p[1]", "dropdown": "Blue", "alias": "Color",
            "tag": "color", "lock": "sdt", "options": [
                { "display_text": "Red", "value": "r" }, { "display_text": "Blue", "value": "Blue" }
            ]
        }),
        json!({
            "kind": "date", "in_paragraph": "/body/p[1]", "at_char": 2, "date": "2026-03-04",
            "display_text": "March 4", "date_format": "MMMM d"
        }),
        json!({ "kind": "plain_text", "placeholder": "Name" }),
    ];
    let created = [
        "/body/p[2]/sdt[1]",
        "/body/p[1]/sdt[1]",
        "/body/p[1]/sdt[1]",
    ];
    for ((flags, call), created) in flags.iter().zip(&calls).zip(created) {
        assert_eq!(insert_sdt(&cli, flags), created);
        let made = mcp_ok(&handler, "edit/sdt_insert", with("mcp.docx", call.clone())).await;
        assert_eq!(made["created_paths"], json!([created]), "{made}");
        let (status, made) = post(
            &app,
            &token,
            "/api/sdt/insert",
            with("http.docx", call.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{made}");
        assert_eq!(made["created_paths"], json!([created]), "{made}");
    }
    assert_eq!(texts(&cli), ["Name", "onMarch 4e", "Blue"]);
    for doc in [&by_mcp, &by_http] {
        assert_eq!(texts(doc), texts(&cli));
        assert_eq!(sdts(doc), sdts(&cli));
    }

    // an argument the tool does not take, two places at once and a kind it does not make
    let before = fs::read(&by_mcp).unwrap();
    for args in [
        json!({ "kind": "checkbox", "block": true }),
        json!({ "kind": "checkbox", "after": "/body/p[1]", "in_paragraph": "/body/p[1]" }),
        json!({ "kind": "checkbox", "at_char": 1 }),
        json!({ "kind": "picture" }),
        json!({}),
    ] {
        let args = with("mcp.docx", args);
        let reply = mcp_call(&handler, false, "edit/sdt_insert", args.clone()).await;
        assert!(tool_failed(&reply), "{args}: {reply}");
    }
    let unknown = with("mcp.docx", json!({ "title": "Contents" }));
    let reply = mcp_call(&handler, false, "edit/toc_insert", unknown).await;
    assert!(tool_failed(&reply), "{reply}");
    assert_eq!(fs::read(&by_mcp).unwrap(), before);
}

#[tokio::test]
async fn toc_insert_and_sdt_insert_respect_read_only_and_root() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("root");
    fs::create_dir(&root).unwrap();
    let doc = chapters(&root, "a.docx");
    let outside = chapters(outer.path(), "outside.docx");
    let (before, before_outside) = (fs::read(&doc).unwrap(), fs::read(&outside).unwrap());
    let handler = DocxMcp::new(PathScope::new(Some(&root)).unwrap());
    let calls = [
        ("edit/toc_insert", "/api/toc/insert", json!({})),
        (
            "edit/sdt_insert",
            "/api/sdt/insert",
            json!({ "kind": "checkbox" }),
        ),
    ];

    let (read_only, token) = hardened(&root, true);
    for (tool, route, args) in &calls {
        let args = with("a.docx", args.clone());
        let (status, reply) = post(&read_only, &token, route, args.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{route}");
        assert!(reply.to_string().contains("--read-only"), "{reply}");
        assert!(
            tool_failed(&mcp_call(&handler, true, tool, args).await),
            "{tool}"
        );
    }

    let (app, token) = hardened(&root, false);
    for (tool, route, args) in &calls {
        for (path, output) in [("../outside.docx", None), ("a.docx", Some("../out.docx"))] {
            let mut args = with(path, args.clone());
            if let Some(output) = output {
                args["output_path"] = json!(output);
            }
            let (status, reply) = post(&app, &token, route, args.clone()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{route}: {reply}");
            let reply = mcp_call(&handler, false, tool, args).await;
            assert!(tool_failed(&reply), "{tool}");
            assert!(reply.to_string().contains("outside --root"), "{reply}");
        }
        let (status, _) = post(&app, &token, route, with("missing.docx", args.clone())).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{route}");
    }
    assert_eq!(fs::read(&doc).unwrap(), before);
    assert_eq!(fs::read(&outside).unwrap(), before_outside);
    assert!(!outer.path().join("out.docx").exists());

    // inside the root both write, to output_path when given
    for (tool, route, args) in &calls {
        let mut args = with("a.docx", args.clone());
        let output = format!("{}.docx", tool.replace('/', "-"));
        args["output_path"] = json!(output);
        mcp_ok(&handler, tool, args.clone()).await;
        let (status, reply) = post(&app, &token, route, args).await;
        assert_eq!(status, StatusCode::OK, "{reply}");
        assert!(root.join(output).exists());
    }
    assert_eq!(fs::read(&doc).unwrap(), before);
}
