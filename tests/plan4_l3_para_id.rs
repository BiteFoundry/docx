//! Raw parts, the structural check, edits of characters and `paraId` addresses, over MCP and in an
//! open Studio.

use std::{fs, path::Path, sync::OnceLock, thread, time::Duration};

use axum::{body::Body, http::Request};
use bitefoundry_docx::{BodyBlock, DocxDocument};
use bitefoundry_mcp::handle_json_line;
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use bitefoundry_serve::studio_bridge::{fetch_selection, post_goto, StudioClientError};
use bitefoundry_theme::{editorial_dark, SemanticStyles};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use docx_cli::{
    canvas::{CanvasApp, CanvasLaunch},
    mcp::{self, DocxMcp},
    ops::{self, PathScope},
    serve,
    studio_collab::{LiveStudio, Studio},
    tui::App,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const IMAGE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";

struct Server {
    dir: tempfile::TempDir,
    handler: DocxMcp,
    runtime: tokio::runtime::Runtime,
}

impl Server {
    /// Serves a folder with `a.docx`, made from `markdown`.
    fn new(markdown: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        ops::create_from_markdown(markdown, None, &dir.path().join("a.docx")).unwrap();
        let scope = PathScope::new(Some(dir.path())).unwrap();
        Self {
            dir,
            handler: DocxMcp::new(scope),
            runtime: tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        }
    }

    fn file(&self) -> std::path::PathBuf {
        self.dir.path().join("a.docx")
    }

    fn doc(&self) -> DocxDocument {
        DocxDocument::open(self.file()).unwrap()
    }

    fn bytes(&self) -> Vec<u8> {
        fs::read(self.file()).unwrap()
    }

    /// The reply as sent over stdio and over HTTP.
    fn both(&self, method: &str, params: Value, read_only: bool) -> (String, String) {
        let line = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let line = line.to_string();
        let config = mcp::config(read_only);
        let scope = PathScope::new(Some(self.dir.path())).unwrap();
        self.runtime.block_on(async {
            let stdio = handle_json_line(&line, &config, &self.handler).await;
            let post = Request::post("/mcp").header("content-type", "application/json");
            let post = post.body(Body::from(line)).unwrap();
            let reply = serve::build_router(scope, read_only).oneshot(post).await;
            let body = reply.unwrap().into_body().collect().await.unwrap();
            let http = String::from_utf8(body.to_bytes().to_vec()).unwrap();
            (stdio.unwrap(), http)
        })
    }

    fn call(&self, tool: &str, args: Value, read_only: bool, limit: Option<usize>) -> Value {
        let params = json!({ "name": tool, "arguments": args });
        let line = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
        let (line, config) = (line.to_string(), mcp::config_with(read_only, limit));
        let handler = self.handler.clone();
        let handler = handler.with_max_output_chars(config.max_output_chars);
        let reply = handle_json_line(&line, &config, &handler);
        serde_json::from_str(&self.runtime.block_on(reply).unwrap()).unwrap()
    }

    fn inspect(&self, op: &str, params: Value) -> Value {
        let args = json!({ "op": op, "path": "a.docx", "params": params });
        let reply = self.call("docx_inspect", args, true, None);
        assert_ne!(reply["result"]["isError"], true, "{reply}");
        reply["result"]["structuredContent"].clone()
    }

    fn get(&self, target: &str) -> Value {
        let args = json!({ "path": "a.docx", "target": target });
        self.call("docx_get", args, true, None)["result"]["structuredContent"].clone()
    }

    fn edit_with(&self, ops: Value, more: Value) -> Value {
        let mut args = json!({ "path": "a.docx", "ops": ops });
        let root = args.as_object_mut().unwrap();
        root.extend(more.as_object().unwrap().clone());
        self.call("docx_edit", args, false, None)["result"].clone()
    }

    fn edit(&self, ops: Value) -> Value {
        let done = self.edit_with(ops, json!({}));
        assert_ne!(done["isError"], true, "{done}");
        done["structuredContent"].clone()
    }

    /// The error of `ops`, which leave the file as it is and name op `index`.
    fn refused_with(&self, ops: Value, more: Value, index: usize) -> String {
        let before = self.bytes();
        let failed = self.edit_with(ops, more);
        assert_eq!(failed["isError"], true, "{failed}");
        let error = &failed["structuredContent"]["error"];
        assert_eq!(error["op_index"], index, "{failed}");
        assert!(before == self.bytes(), "nothing is written");
        error["message"].as_str().unwrap().to_owned()
    }

    fn refused(&self, ops: Value, index: usize) -> String {
        self.refused_with(ops, json!({}), index)
    }

    fn raw(&self, xpath: &str) -> String {
        let params = json!({ "part_path": "word/document.xml", "xpath": xpath });
        self.inspect("raw", params)["xml"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    fn texts(&self) -> Vec<String> {
        let doc = self.doc();
        let texts = doc.blocks().iter().filter_map(|b| match b {
            BodyBlock::Paragraph(p) => Some(p.text.clone()),
            _ => None,
        });
        texts.collect()
    }

    /// A paragraph with an id after the block at `after`, and its path by that id.
    fn insert(&self, after: &str, text: &str) -> String {
        let done = self.edit(json!([op(
            "insert_paragraph",
            json!({ "after": after, "text": text })
        )]));
        done["created_para_id_paths"][0]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// Embeds a picture after the first paragraph.
    fn picture(&self) {
        let png = self.dir.path().join("p.png");
        image::RgbaImage::new(4, 2).save(&png).unwrap();
        self.edit(json!([picture("/body/p[1]")]));
    }

    fn valid(&self) {
        let report = self.inspect("validate", json!({}));
        assert_eq!(report, json!({ "valid": true, "errors": [] }));
    }
}

fn op(name: &str, params: Value) -> Value {
    json!({ "op": name, "params": params })
}
fn picture(after: &str) -> Value {
    op(
        "insert_image",
        json!({ "image_path": "p.png", "after": after }),
    )
}
fn text(target: &str, text: &str) -> Value {
    op("set_paragraph", json!({ "target": target, "text": text }))
}
fn add_png(name: &str) -> Value {
    op(
        "add_part",
        json!({
            "parent_part": "word/document.xml", "part_path": name, "content_type": "image/png",
            "rel_type": IMAGE, "bytes_base64": PNG
        }),
    )
}
/// Shows the part op `from` added in the first picture.
fn embed(from: usize) -> Value {
    op(
        "raw_set",
        json!({
            "part_path": "word/document.xml", "xpath": "(//a:blip)[1]", "action": "set_attr",
            "attr_name": "r:embed", "attr_value_from_op": from
        }),
    )
}
/// The id in a path such as `/body/p[@paraId=1A2B3C4D]`.
fn id(path: &str) -> &str {
    path.split_once('=').unwrap().1.trim_end_matches(']')
}

#[test]
fn six_tools_within_the_budget_and_the_same_bytes_over_stdio_and_http() {
    let s = Server::new("one\n\ntwo");
    for (read_only, tools) in [(false, 6), (true, 3)] {
        let (stdio, http) = s.both("tools/list", json!({}), read_only);
        assert_eq!(stdio, http);
        let list: Value = serde_json::from_str(&stdio).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), tools);
        let chars = list["result"].to_string().chars().count();
        println!("read_only {read_only}: {tools} tools, {chars} chars");
        assert!(chars <= 6_900, "{chars}");
    }
    for args in [
        json!({ "op": "validate", "path": "a.docx" }),
        json!({ "op": "raw", "path": "a.docx", "params": { "part_path": "word/document.xml", "limit": 90 } }),
        json!({ "op": "raw", "path": "../a.docx", "params": { "part_path": "word/document.xml" } }),
        json!({ "op": "validate", "path": "../a.docx" }),
    ] {
        let outside = args["path"] == "../a.docx";
        let call = json!({ "name": "docx_inspect", "arguments": args });
        let (stdio, http) = s.both("tools/call", call, true);
        assert_eq!(stdio, http);
        assert_eq!(stdio.contains("outside --root"), outside, "{stdio}");
    }
    for edit in [
        add_png("word/media/x.png"),
        embed(0),
        op("replace", json!({ "find": "one", "replace": "1" })),
        op(
            "format_span",
            json!({ "target": "/body/p[1]", "find": "one", "style": { "bold": true } }),
        ),
    ] {
        let before = s.bytes();
        let args = json!({ "path": "a.docx", "ops": [edit] });
        let reply = s.call("docx_edit", args, true, None);
        assert!(reply.to_string().contains("read-only"), "{reply}");
        assert!(before == s.bytes());
    }
}

#[test]
fn raw_reads_a_part_piece_by_piece_within_the_output_limit() {
    let s = Server::new(&"some \"quoted\" text\n\n".repeat(200));
    let whole = s
        .doc()
        .raw_xml("word/document.xml", None, None, None)
        .unwrap()
        .xml;
    let (mut read, mut offset, mut calls) = (String::new(), 0, 0);
    loop {
        let params = json!({ "part_path": "word/document.xml", "offset": offset });
        let args = json!({ "op": "raw", "path": "a.docx", "params": params });
        let reply = s.call("docx_inspect", args, true, Some(4_000));
        let sent = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(sent.chars().count() <= 4_000 && !sent.contains("truncated"));
        let piece: Value = serde_json::from_str(sent).unwrap();
        assert_eq!(piece["total_chars"], whole.chars().count());
        read += piece["xml"].as_str().unwrap();
        calls += 1;
        match piece["next_offset"].as_u64() {
            Some(next) => offset = next,
            None => break,
        }
    }
    assert!(calls >= 5, "{calls}");
    assert!(read == whole);

    let params = json!({ "part_path": "word/document.xml", "xpath": "//w:body/w:p", "limit": 5 });
    let some = s.inspect("raw", params);
    assert_eq!(
        (&some["xml"], &some["next_offset"]),
        (&json!("<w:p>"), &json!(5))
    );
    assert_eq!(some["matches"], s.texts().len());
}

#[test]
fn validate_reports_on_files_that_do_not_open() {
    let s = Server::new("one");
    s.valid();
    let whole = s.bytes();
    fs::write(s.file(), &whole[..whole.len() / 2]).unwrap();
    assert!(DocxDocument::open(s.file()).is_err());
    let report = s.inspect("validate", json!({}));
    assert_eq!(report["valid"], false);
    assert_eq!(report["errors"][0]["code"], "invalid_zip", "{report}");
    assert!(report["errors"][0]["message"].is_string());
    assert!(report.get("warnings").is_none());
}

#[test]
fn the_help_example_of_add_part_and_raw_set_shows_the_new_picture() {
    let s = Server::new("one\n\ntwo");
    s.picture();
    for name in ["add_part", "raw_set"] {
        let help = s.call("docx_help", json!({ "op": name }), true, None);
        let spec = &help["result"]["structuredContent"]["specs"][0];
        let mut request = spec["full_request_example"].clone();
        assert_eq!(request["ops"][0]["params"]["bytes_base64"], PNG);
        let part = format!("word/media/{name}.png");
        request["path"] = json!("a.docx");
        request["ops"][0]["params"]["part_path"] = json!(part);
        let done = s.call("docx_edit", request, false, None)["result"]["structuredContent"].clone();
        let added = &done["added_parts"][0];
        assert_eq!(added["part_path"], part, "{done}");
        let rel = added["rel_id"].as_str().unwrap();
        assert!(s.raw("//a:blip").contains(&format!("r:embed=\"{rel}\"")));
        let stored = s.doc().read_part_bytes(&part).unwrap();
        assert!(image::load_from_memory(&stored).is_ok());
        s.valid();
    }
}

#[test]
fn raw_ops_compose_with_every_kind_of_op_around_them() {
    // attr_value_from_op counts ops: one of them makes several edits, and those that rewrite or
    // read the whole document split the engine's batch.
    let several = op(
        "set_paragraph",
        json!({ "target": "/body/p[1]", "text": "One", "keep_next": true, "style": "Normal" }),
    );
    let resize = op(
        "resize_image",
        json!({ "target": "/body/p[2]", "width_mm": 20 }),
    );
    for between in [
        json!([]),
        json!([op("properties_set", json!({ "title": "T" })), resize]),
        json!([op("fill", json!({ "vars": { "who": "Kim" } })), several]),
        json!([op("fields_update", json!({}))]),
    ] {
        let s = Server::new("one\n\ntwo {{who}}");
        s.picture();
        let mut ops = vec![several.clone(), add_png("word/media/first.png")];
        ops.extend(between.as_array().unwrap().clone());
        ops.push(add_png("/word/media/second.png"));
        ops.extend([embed(1), text("/body/p[1]", "last")]);
        let done = s.edit(json!(ops));
        let parts = done["added_parts"].as_array().unwrap();
        assert_eq!(parts.len(), 2, "{done}");
        assert_eq!(parts[0]["part_path"], "word/media/first.png");
        assert_eq!(parts[1]["part_path"], "word/media/second.png");
        let shown = format!("r:embed=\"{}\"", parts[0]["rel_id"].as_str().unwrap());
        assert!(s.raw("//a:blip").contains(&shown), "{between}");
        assert_eq!(s.texts()[0], "last");
        s.valid();

        ops.push(op("delete_block", json!({ "target": "/body/p[99]" })));
        for op in &mut ops {
            if op["op"] == "add_part" {
                let name = op["params"]["part_path"]
                    .as_str()
                    .unwrap()
                    .replace("media/", "media/n");
                op["params"]["part_path"] = json!(name);
            }
        }
        s.refused(json!(ops), ops.len() - 1);
    }
}

#[test]
fn a_part_that_is_not_there_any_more_or_not_valid_stops_the_batch() {
    let s = Server::new("one\n\ntwo");
    s.picture();
    let mut bad = add_png("word/media/x.png");
    bad["params"]["bytes_base64"] = json!("not base64!");
    let error = s.refused(json!([text("/body/p[1]", "x"), bad]), 1);
    assert!(
        error.contains("bytes_base64 is not valid base64"),
        "{error}"
    );
    let mut broken = add_png("word/custom.xml");
    broken["params"]["content_type"] = json!("application/xml");
    broken["params"]["bytes_base64"] = json!("PHJvb3Q+PGl0ZW0+PC9yb290Pg==");
    s.refused(json!([broken]), 0);

    // Shown and its picture deleted, which takes the part away, before another takes its place.
    let several = op(
        "set_paragraph",
        json!({ "target": "/body/p[1]", "text": "One", "keep_next": true }),
    );
    let mut ops = vec![several.clone(), add_png("word/media/image9.png")];
    ops.push(op("properties_set", json!({ "title": "T" })));
    ops.push(embed(1));
    ops.push(op("delete_image", json!({ "target": "/body/p[2]" })));
    ops.extend([picture("/body/p[1]"), embed(1)]);
    let error = s.refused(json!(ops), ops.len() - 1);
    assert!(error.contains("attr_value_from_op 1 is not"), "{error}");
    ops.pop();
    let done = s.edit(json!(ops));
    assert!(done.get("added_parts").is_none(), "{done}");
    s.valid();

    // Its relationship leads to another part: the op is named, not the edit of the engine.
    let rels = "word/_rels/document.xml.rels";
    let added = s.edit_with(
        json!([add_png("word/media/probe.png")]),
        json!({ "output_path": "probe.docx" }),
    );
    let rel = added["structuredContent"]["added_parts"][0]["rel_id"].clone();
    let xpath = format!("//rel:Relationship[@Id='{}']", rel.as_str().unwrap());
    let retarget = op(
        "raw_set",
        json!({ "part_path": rels, "xpath": xpath, "action": "set_attr", "attr_name": "Target", "attr_value": "styles.xml" }),
    );
    for split in [
        json!([]),
        json!([op("properties_set", json!({ "title": "U" }))]),
    ] {
        let mut ops = vec![several.clone(), add_png("word/media/x.png")];
        ops.extend(split.as_array().unwrap().clone());
        ops.extend([retarget.clone(), embed(1)]);
        let error = s.refused(json!(ops), ops.len() - 1);
        assert!(error.contains("attr_value_from_op 1 "), "{error}");
        assert!(!error.contains("(0-based)"), "{error}");
    }
    for ops in [
        json!([text("/body/p[1]", "x"), embed(0)]),
        json!([text("/body/p[1]", "x"), embed(1)]),
    ] {
        let error = s.refused(ops, 1);
        assert!(error.contains("is not an earlier add_part"), "{error}");
    }
    for split in [
        json!([]),
        json!([op("properties_set", json!({ "title": "T" }))]),
    ] {
        let mut ops = vec![add_png("word/media/x.png")];
        ops.extend(split.as_array().unwrap().clone());
        let mut elsewhere = embed(0);
        elsewhere["params"]["part_path"] = json!("word/styles.xml");
        ops.push(elsewhere);
        let error = s.refused(json!(ops), ops.len() - 1);
        assert!(error.contains("has a relationship of"), "{error}");
    }
}

#[test]
fn raw_ops_and_character_edits_ask_before_they_change_a_protected_document() {
    let s = Server::new("one\n\ntwo");
    s.picture();
    s.edit(json!([op(
        "protection_set",
        json!({ "kind": "read_only" })
    )]));
    let replace = op("replace", json!({ "find": "one", "replace": "1" }));
    let span = json!({ "target": "/body/p[1]", "start_char": 0, "end_char": 1, "style": { "bold": true } });
    for ops in [
        json!([add_png("word/media/x.png")]),
        json!([op(
            "raw_set",
            json!({ "part_path": "word/document.xml", "xpath": "//w:body/w:p[1]", "action": "remove" })
        )]),
        json!([replace]),
        json!([op("format_span", span)]),
    ] {
        let error = s.refused(ops, 0);
        assert!(error.contains("protect"), "{error}");
    }
    let ops = json!([add_png("word/media/x.png"), embed(0), replace]);
    let done = s.edit_with(ops, json!({ "force_unprotect": true }));
    assert_ne!(done["isError"], true, "{done}");
    assert_eq!(s.texts()[0], "1");
    assert!(s.doc().protection().is_none());
}

#[test]
fn replace_and_format_span_touch_only_the_characters_they_name() {
    let s = Server::new("margin **mar**gin Margin\n\nmargin\n\n| margin |\n|---|\n| x |");
    let p = "/body/p[1]";
    let second = json!({ "find": "margin", "replace": "edge", "scope_path": p, "match_index": 1 });
    s.edit(json!([op("replace", second)]));
    assert_eq!(s.texts(), ["margin edge Margin", "margin"]);
    let all = json!({ "find": "MARGIN", "replace": "rim", "case_sensitive": false });
    s.edit(json!([op("replace", all)]));
    assert_eq!(s.texts(), ["rim edge rim", "rim"]);
    let regex = json!({ "find": "(r)(im)$", "replace": "$2$1", "regex": true, "scope_path": p });
    s.edit(json!([op("replace", regex)]));
    assert_eq!(s.texts(), ["rim edge imr", "rim"]);

    let bold = |s: &Server, target: &str| {
        let got = s.get(target);
        let runs = got["segments"].as_array().unwrap().clone();
        let bold = runs.into_iter().filter(|r| r["bold"] == true);
        bold.map(|r| r["text"].as_str().unwrap().to_owned())
            .collect::<String>()
    };
    let s = Server::new("세율 rate 와 rate");
    let find = json!({ "target": p, "find": "rate", "match_index": 1, "style": { "bold": true } });
    s.edit(json!([op("format_span", find)]));
    assert_eq!(bold(&s, p), "rate");
    let xml = s.raw("//w:p[1]");
    assert!(
        xml.find("<w:b/>").unwrap() > xml.find("와").unwrap(),
        "{xml}"
    );

    let style = json!({ "italic": true });
    for (params, why) in [
        (
            json!({ "target": p, "style": style }),
            "either find or both",
        ),
        (
            json!({ "target": p, "style": style, "find": "a", "start_char": 0, "end_char": 1 }),
            "either find or both",
        ),
        (
            json!({ "target": p, "style": style, "start_char": 0 }),
            "either find or both",
        ),
        (
            json!({ "target": p, "style": style, "find": "rate", "match_index": 2 }),
            "match_index 2",
        ),
    ] {
        let error = s.refused(json!([op("format_span", params)]), 0);
        assert!(error.contains(why), "{error}");
    }

    let header = json!({ "kind": "header", "edits": [op("replace", json!({ "find": "old", "replace": "new" }))] });
    s.edit(json!([
        op(
            "header_footer",
            json!({ "kind": "header", "text": "old name" })
        ),
        op("header_footer", header)
    ]));
    let header = s.inspect(
        "raw",
        json!({ "part_path": "word/header1.xml", "xpath": "//w:t" }),
    );
    let header = header["xml"].as_str().unwrap().to_owned();
    assert!(
        header.contains("new") && !header.contains("old"),
        "{header}"
    );
}

#[test]
fn tracked_character_edits_can_be_rejected_and_locked_or_field_text_is_refused() {
    let s = Server::new("pay in 30 days\n\nlast");
    let edits = json!([
        op("replace", json!({ "find": "30", "replace": "45" })),
        op(
            "format_span",
            json!({ "target": "/body/p[2]", "find": "last", "style": { "bold": true } })
        ),
    ]);
    let done = s.edit_with(edits, json!({ "track_changes": true, "author": "Kim" }));
    assert_ne!(done["isError"], true, "{done}");
    let revisions = s.inspect("list_revisions", json!({}));
    let revisions = revisions["revisions"].as_array().unwrap();
    assert!(revisions.len() >= 3, "{revisions:?}");
    assert!(revisions.iter().all(|r| r["author"] == "Kim"));
    assert_eq!(s.texts()[0], "pay in 45 days");
    s.edit(json!([{ "op": "revisions_review", "action": "reject_all" }]));
    assert_eq!(s.texts()[0], "pay in 30 days");

    s.edit(json!([
        op(
            "insert_field",
            json!({ "target": "/body/p[2]", "instruction": "DATE", "cached_result": "77" })
        ),
        op(
            "sdt_insert",
            json!({ "kind": "plain_text", "after": "/body/p[2]", "text": "fixed", "lock": "both" })
        )
    ]));
    for (target, word) in [("/body/p[2]", "77"), ("/body/p[3]", "fixed")] {
        s.refused(
            json!([op("replace", json!({ "find": word, "replace": "x" }))]),
            0,
        );
        let span = json!({ "target": target, "find": word, "style": { "bold": true } });
        s.refused(json!([op("format_span", span)]), 0);
    }
}

#[test]
fn a_para_id_names_its_paragraph_in_every_op_wherever_it_moves() {
    let s = Server::new("one\n\ntwo\n\n| a |\n|---|\n| b |");
    let done = s.edit(json!([
        op(
            "insert_paragraph",
            json!({ "after": "/body/p[1]", "text": "mine" })
        ),
        op("properties_set", json!({ "title": "T" })),
        op(
            "insert_paragraph",
            json!({ "after": "/body/p[1]", "text": "other" })
        ),
    ]));
    assert_eq!(done["created_paths"], json!(["/body/p[2]", "/body/p[2]"]));
    let made = done["created_para_id_paths"].as_array().unwrap();
    assert_eq!(made.len(), 2);
    let mine = made[0].as_str().unwrap();
    let got = s.get(mine);
    assert_eq!(
        (&got["text"], &got["path"]),
        (&json!("mine"), &json!("/body/p[3]"))
    );
    assert_eq!(got["para_id"], id(mine));
    assert!(s.get("/body/p[1]").get("para_id").is_none());
    let quoted = format!("/body/p[@paraId='{}']", id(mine).to_lowercase());
    assert_eq!(s.get(&quoted)["text"], "mine");

    s.picture();
    s.edit(json!([
        op("delete_block", json!({ "target": "/body/p[1]" })),
        op("set_paragraph", json!({ "target": mine, "text": "changed", "align": "center" })),
        op("insert_paragraph", json!({ "after": mine, "text": "behind" })),
        op("insert_inline_image", json!({ "image_path": "p.png", "target": mine })),
        op("resize_image", json!({ "target": mine, "width_mm": 40 })),
        op("format_span", json!({ "target": mine, "find": "changed", "style": { "bold": true } })),
        { "op": "comments_edit", "action": "add", "params": { "target": mine, "text": "why" } },
        op("add_bookmark", json!({ "name": "here", "start_path": mine })),
        op("replace", json!({ "scope_path": mine, "find": "changed", "replace": "Changed" })),
    ]));
    let at = s.get(mine)["path"].as_str().unwrap().to_owned();
    assert_eq!(s.get(mine)["text"], "Changed");
    let after = s.texts().iter().position(|t| t == "behind").unwrap();
    assert_eq!(at, format!("/body/p[{after}]"));
    let comments = s.inspect("list_comments", json!({}));
    assert_eq!(comments["comments"][0]["anchor_path"], at);
    let args = json!({ "path": "a.docx", "target": mine, "format": "annotated_md" });
    let md = s.call("docx_get", args, true, None).to_string();
    assert!(md.contains("Changed") && !md.contains("behind"), "{md}");

    s.edit(json!([op("delete_block", json!({ "target": mine }))]));
    assert!(!s.texts().iter().any(|t| t == "Changed"));
    let error = s.refused(json!([text("/body/p[1]", "x"), text(mine, "x")]), 1);
    assert!(error.contains("not found"), "{error}");
    for bad in [
        "/body/p[@paraId=XYZ]",
        "/body/p[@id=1A2B3C4D]",
        "/body/p[@paraId=1A2B3C4D",
    ] {
        s.refused(json!([text(bad, "x")]), 0);
    }
    s.valid();
}

// ---- an open Studio ----------------------------------------------------------------------------

fn live() -> LiveStudio {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", dir.path());
        dir
    });
    let mut live = LiveStudio::new(true);
    live.enter();
    live
}

fn canvas(path: &Path) -> CanvasApp {
    let launch = CanvasLaunch {
        path: Some(path.to_path_buf()),
        author: "tester".into(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Sixel,
            cell_px: (10, 20),
            cell_px_exact: true,
        },
        pending_edits: Vec::new(),
        hangul_mode: false,
        dirty: false,
        view_state: None,
    };
    CanvasApp::new(DocxDocument::open(path).unwrap(), launch, (120, 40))
}

fn goto(live: &mut LiveStudio, app: &mut impl Studio, target: &str) -> Result<String, String> {
    let (path, body) = (
        app.file().unwrap().to_path_buf(),
        json!({ "target": target }),
    );
    let call = thread::spawn(move || post_goto("docx", &path, &body));
    while !call.is_finished() {
        thread::sleep(Duration::from_millis(5));
        live.tick(app);
    }
    match call.join().unwrap() {
        Ok(at) => Ok(at["target"].as_str().unwrap().to_owned()),
        Err(StudioClientError::Rejected { code, .. }) => Err(code),
        Err(other) => panic!("{other}"),
    }
}

fn selection(path: &Path) -> Value {
    json!(fetch_selection("docx", path).unwrap())["selection"].clone()
}

/// The selection names the paragraph by its id, `goto` finds it by that after it has moved, and
/// what the selection says goes into `format_span` as it is.
fn round_trip<A: Studio>(open: impl Fn(&Path) -> A) {
    let s = Server::new("one\n\ntwo\n\n| a |\n|---|\n| b |\n\nend");
    let (path, mine) = (s.file(), s.insert("/body/p[2]", "세율 mine"));
    let (mut app, mut live) = (open(&path), live());
    live.tick(&mut app);
    assert_eq!(
        goto(&mut live, &mut app, "/body/p[1]").unwrap(),
        "/body/p[1]"
    );
    assert!(selection(&path)["ranges"][0].get("para_id").is_none());

    assert_eq!(goto(&mut live, &mut app, &mine).unwrap(), "/body/p[3]");
    s.insert("/body/p[1]", "before");
    assert_eq!(
        goto(&mut live, &mut app, "/body/p[1]").unwrap(),
        "/body/p[1]"
    );
    assert_eq!(goto(&mut live, &mut app, &mine).unwrap(), "/body/p[4]");
    let shown = selection(&path);
    let range = &shown["ranges"][0];
    assert_eq!(
        (&range["para_id"], &range["target"]),
        (&json!(id(&mine)), &json!("/body/p[4]"))
    );
    let by_id = format!("/body/p[@paraId={}]", range["para_id"].as_str().unwrap());
    assert_eq!(goto(&mut live, &mut app, &by_id).unwrap(), "/body/p[4]");

    for (target, why) in [
        ("/body/p[@paraId=7ABCDEF0]", "not_found"),
        ("/body/p[@paraId=xyz]", "invalid_target"),
    ] {
        assert_eq!(goto(&mut live, &mut app, target).unwrap_err(), why);
        assert_eq!(selection(&path), shown, "the cursor stays");
    }
}

#[test]
fn the_canvas_and_the_text_editor_select_and_find_paragraphs_by_id() {
    round_trip(canvas);
    round_trip(|path| App::open(path, SemanticStyles::new(editorial_dark())).unwrap());
}

#[test]
fn a_selection_on_the_canvas_can_be_formatted_as_it_was_read() {
    let s = Server::new("one\n\ntwo");
    let (path, mine) = (s.file(), s.insert("/body/p[1]", "세율 rate rate"));
    let (mut app, mut live) = (canvas(&path), live());
    live.tick(&mut app);
    goto(&mut live, &mut app, &mine).unwrap();
    let press = |app: &mut CanvasApp, code, modifiers| {
        app.handle_key(KeyEvent::new(code, modifiers));
    };
    for _ in 0..3 {
        press(&mut app, KeyCode::Right, KeyModifiers::NONE);
    }
    for _ in 0..4 {
        press(&mut app, KeyCode::Right, KeyModifiers::SHIFT);
    }
    let range = app.selection()["ranges"][0].clone();
    assert_eq!(
        (&range["start_char"], &range["end_char"]),
        (&json!(3), &json!(7))
    );
    let target = format!("/body/p[@paraId={}]", range["para_id"].as_str().unwrap());
    s.edit(json!([
        op("insert_paragraph", json!({ "text": "first" })),
        op(
            "format_span",
            json!({
                "target": target, "start_char": range["start_char"], "end_char": range["end_char"],
                "style": { "bold": true }
            })
        )
    ]));
    let segments = s.get(&mine)["segments"].as_array().unwrap().clone();
    let bold: Vec<_> = segments.iter().filter(|r| r["bold"] == true).collect();
    assert_eq!(bold.len(), 1, "{segments:?}");
    assert_eq!(bold[0]["text"], "rate");
    assert_eq!(segments[0]["text"], "세율 ");

    // With unsaved paragraphs around it, the paragraph keeps its id and new ones have none.
    let mut app = canvas(&path);
    let id_at = |app: &CanvasApp| app.selection()["ranges"][0].clone();
    press(&mut app, KeyCode::Home, KeyModifiers::CONTROL);
    press(&mut app, KeyCode::End, KeyModifiers::NONE);
    press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(id_at(&app).get("para_id").is_none(), "{}", id_at(&app));
    for _ in 0..2 {
        press(&mut app, KeyCode::Down, KeyModifiers::NONE);
    }
    assert_eq!(id_at(&app)["target"], "/body/p[4]");
    assert_eq!(id_at(&app)["para_id"], id(&mine));
}

#[test]
fn the_id_of_a_deleted_paragraph_is_not_given_out_again_in_the_request() {
    let rewrites = [
        op("properties_set", json!({ "title": "T" })),
        op("fill", json!({ "vars": { "who": "Kim" } })),
        op("fields_update", json!({})),
        op("protection_set", json!({ "kind": "tracked_changes" })),
        op("toc_insert", json!({ "after": "/body/p[1]" })),
    ];
    let insert =
        |after: &str, text: &str| op("insert_paragraph", json!({ "after": after, "text": text }));
    for between in rewrites {
        for at in ["/body/p[1]", "/body/tbl[1]/tr[1]/tc[1]/p[1]"] {
            let s = Server::new("# one\n\ntwo {{who}}\n\n| a |\n|---|\n| b |");
            let made = s.edit(json!([insert(at, "mine")]));
            let mine = made["created_para_id_paths"][0].as_str().unwrap();
            let delete = op("delete_block", json!({ "target": mine }));
            let mut ops = vec![delete, between.clone(), insert(at, "Budget")];
            ops.push(text(mine, "wrong"));
            let error = s.refused(json!(ops), 3);
            assert!(error.contains(mine), "{error}");
            ops.pop();

            let done = s.edit(json!(ops));
            let new = done["created_para_id_paths"][0].as_str().unwrap();
            assert_ne!(new, mine, "{between}");
            assert_eq!(s.get(new)["text"], "Budget");
            assert!(!s.raw("/w:document").contains("gone"));
            s.valid();
            // the ids are kept back without a revision, and the protection stays
            let protects = between["op"] == "protection_set";
            assert_eq!(s.doc().protection().is_some(), protects);
            let revisions = s.inspect("list_revisions", json!({}));
            let revisions = revisions["revisions"].as_array().unwrap();
            assert_eq!(revisions.is_empty(), !protects, "{revisions:?}");
            let inserts = |r: &Value| r["kind"].as_str().unwrap().contains("insert");
            assert!(revisions.iter().all(inserts), "{revisions:?}");
        }
    }

    // made and deleted in one request, or written as raw XML
    let raw = json!({
        "part_path": "word/document.xml", "xpath": "//w:body/w:p[1]", "action": "insert_after",
        "xml_fragment": "<w:p w14:paraId=\"00000001\"/>"
    });
    let title = op("properties_set", json!({ "title": "T" }));
    let first = "/body/p[@paraId=00000001]";
    let delete = op("delete_block", json!({ "target": first }));
    let budget = insert("/body/p[1]", "Budget");
    for make in [insert("/body/p[1]", "mine"), op("raw_set", raw)] {
        let s = Server::new("one");
        s.refused(json!([make, delete, title, budget, text(first, "x")]), 4);
    }
    // a tracked deletion takes the paragraph away once it is accepted
    let s = Server::new("one\n\ntwo");
    let accept = json!({ "op": "revisions_review", "action": "accept_all" });
    let mut ops = vec![insert("/body/p[1]", "mine"), delete, accept, title.clone()];
    ops.extend([budget, text(first, "x")]);
    let tracked = json!({ "track_changes": true });
    s.refused_with(json!(ops), tracked.clone(), 5);
    ops.pop();
    s.edit_with(json!(ops), tracked);
    let revisions = s.inspect("list_revisions", json!({}));
    assert_eq!(
        revisions["revisions"].as_array().unwrap().len(),
        2,
        "{revisions}"
    );

    // a header has ids of its own
    let s = Server::new("one");
    let header = |edits: Value| op("header_footer", json!({ "kind": "header", "edits": edits }));
    let made = s.edit(json!([header(json!([insert("/hdr/p[1]", "mine")]))]));
    let mine = made["created_para_id_paths"][0].as_str().unwrap();
    let delete = header(json!([op("delete_block", json!({ "target": mine }))]));
    let again = header(json!([insert("/hdr/p[1]", "Budget")]));
    let done = s.edit(json!([delete, title, again]));
    assert_ne!(done["created_para_id_paths"][0], mine);
    s.valid();
}

#[test]
fn a_deleted_id_stays_retired_however_its_xml_spells_it() {
    const W14: &str = "http://schemas.microsoft.com/office/word/2010/wordml";
    let first = "/body/p[@paraId=00000001]";
    let add = |attrs: &str, text: &str| {
        let xml = format!("<w:p {attrs}><w:r><w:t>{text}</w:t></w:r></w:p>");
        op(
            "raw_set",
            json!({
                "part_path": "word/document.xml", "xpath": "//w:body/w:p[1]",
                "action": "insert_after", "xml_fragment": xml
            }),
        )
    };
    let delete = |target: &str| op("delete_block", json!({ "target": target }));
    let budget = op(
        "insert_paragraph",
        json!({ "after": "/body/p[1]", "text": "Budget" }),
    );
    let title = op("properties_set", json!({ "title": "T" }));
    let rewrites = [
        title.clone(),
        op("fill", json!({ "vars": { "who": "Kim" } })),
        op("protection_set", json!({ "kind": "tracked_changes" })),
    ];
    let spellings = [
        "w14:paraId = \"00000001\"".to_owned(),
        "w14:paraId\n=\t'00000001'".to_owned(),
        "w14:paraId=\"&#x30;0000001\"".to_owned(),
        "w14:paraId=\"&#48;0000001\"".to_owned(),
        format!("xmlns:m=\"{W14}\" m:paraId=\"00000001\""),
    ];
    for spelling in &spellings {
        for between in &rewrites {
            // in the file before the request, or written by it
            for in_file in [true, false] {
                let s = Server::new("one {{who}}");
                let mut ops = vec![add(spelling, "old")];
                if in_file {
                    s.edit(json!(ops));
                    assert!(s.raw("/w:document").contains(spelling));
                    assert_eq!(s.get(first)["text"], "old");
                    ops.clear();
                }
                ops.extend([delete(first), between.clone(), budget.clone()]);
                ops.push(text(first, "wrong"));
                let error = s.refused(json!(ops), ops.len() - 1);
                assert!(error.contains("not found"), "{spelling} {between}: {error}");
                ops.pop();
                let done = s.edit(json!(ops));
                let new = done["created_para_id_paths"][0].as_str().unwrap();
                assert_ne!(new, first, "{spelling} {between}");
                assert_eq!(s.get(new)["text"], "Budget");
                s.valid();
            }
        }
    }

    // what only looks like an id holds none back
    let s = Server::new("one");
    let other = "xmlns:o=\"urn:other\" o:paraId=\"00000007\"";
    s.edit(json!([add(
        other,
        "paraId=\"00000005\"<!-- w14:paraId=\"00000006\" -->"
    )]));
    let done = s.edit(json!([delete("/body/p[2]"), title, budget]));
    assert_eq!(done["created_para_id_paths"][0], first);
}

#[test]
fn raw_always_moves_on_or_says_that_the_limit_is_too_small() {
    let s = Server::new("say \"hi\"");
    let whole = s.doc().raw_xml("word/document.xml", None, None, None);
    let whole = whole.unwrap().xml;
    let quote = whole.chars().position(|c| c == '"').unwrap();
    let read = |cap: usize, params: Value| {
        let args = json!({ "op": "raw", "path": "a.docx", "params": params });
        s.call("docx_inspect", args, true, Some(cap))["result"].clone()
    };
    for (cap, offset, limit) in [
        (120, 0, 1),
        (120, 0, 500),
        (121, quote, 1),
        (121, quote, 500),
    ] {
        let part = "word/document.xml";
        let reply = read(
            cap,
            json!({ "part_path": part, "offset": offset, "limit": limit }),
        );
        let sent = reply["content"][0]["text"].as_str().unwrap();
        let piece: Value = serde_json::from_str(sent).unwrap();
        let xml = piece["xml"].as_str().unwrap();
        let next = offset + xml.chars().count();
        assert!(
            !xml.is_empty()
                && whole
                    .chars()
                    .skip(offset)
                    .collect::<String>()
                    .starts_with(xml)
        );
        assert_eq!(piece["next_offset"], next, "{piece}");
        // full to the last character, an escaped one taking two
        assert!(
            limit == 1 || (cap - 2..=cap).contains(&sent.chars().count()),
            "{sent}"
        );
    }

    let raw = |offset, limit, cap| {
        let part_path = "word/document.xml".to_owned();
        let params = ops::RawParams {
            part_path,
            xpath: None,
            offset: Some(offset),
            limit,
        };
        ops::raw(&s.file(), &params, cap)
    };
    // the least that holds one plain character has no room for an escaped one
    let least = (1..200)
        .find(|cap| raw(quote - 1, Some(1), *cap).is_ok())
        .unwrap();
    assert_eq!(
        raw(quote - 1, Some(1), least).unwrap().next_offset,
        Some(quote)
    );
    for (offset, limit, cap, why) in [
        (quote, None, least, "raise --max-output-chars"),
        (0, None, 0, "raise --max-output-chars"),
        (0, Some(0), 4_000, "limit must be at least 1"),
    ] {
        let error = raw(offset, limit, cap).unwrap_err().to_string();
        assert!(error.contains(why), "{error}");
    }
    let reply = read(40, json!({ "part_path": "word/document.xml" }));
    assert_eq!(reply["isError"], true, "{reply}");
}

#[test]
fn an_added_part_is_known_by_where_its_relationship_leads() {
    let s = Server::new("one\n\ntwo");
    s.picture();
    let probe = s.edit_with(
        json!([add_png("word/media/logo.png")]),
        json!({ "output_path": "probe.docx" }),
    );
    let rel = probe["structuredContent"]["added_parts"][0]["rel_id"].clone();
    let rel = rel.as_str().unwrap();
    let change = |action: &str, name: &str, value: &str| {
        let mut params = json!({
            "part_path": "word/_rels/document.xml.rels", "action": action,
            "xpath": format!("//rel:Relationship[@Id='{rel}']")
        });
        if action == "set_attr" {
            params["attr_name"] = json!(name);
            params["attr_value"] = json!(value);
        }
        op("raw_set", params)
    };
    // with and without an op between that reads the whole document
    let title = op("properties_set", json!({ "title": "T" }));
    let ops = |change: &Value| {
        let add = add_png("word/media/logo.png");
        [
            json!([add, change, embed(0)]),
            json!([add, title, change, embed(0)]),
        ]
    };
    let styles = IMAGE.replace("image", "styles");
    for broken in [
        change("remove", "", ""),
        change("set_attr", "Target", "styles.xml"),
        change("set_attr", "Target", "media/none.png"),
        change("set_attr", "TargetMode", "External"),
        change("set_attr", "Type", &styles),
    ] {
        for ops in ops(&broken) {
            let last = ops.as_array().unwrap().len() - 1;
            let error = s.refused(ops, last);
            assert!(error.contains("attr_value_from_op 0 "), "{error}");
        }
    }
    for target in ["/word/media/logo.png", "./media/logo.png"] {
        for ops in ops(&change("set_attr", "Target", target)) {
            let s = Server::new("one\n\ntwo");
            s.picture();
            let done = s.edit(ops);
            assert_eq!(done["added_parts"][0]["part_path"], "word/media/logo.png");
            assert!(s.raw("//a:blip").contains(&format!("r:embed=\"{rel}\"")));
            s.valid();
        }
    }
}

#[test]
fn tracked_character_edits_are_settled_in_the_body_and_in_every_story() {
    let tracked = json!({ "track_changes": true, "author": "Kim" });
    let edits = |p: &str| {
        let bold = json!({ "target": p, "find": "days", "style": { "bold": true } });
        json!([
            op("replace", json!({ "find": "30", "replace": "45" })),
            op("format_span", bold)
        ])
    };
    let is_bold = |xml: &str| xml.contains("<w:b/>") || xml.contains("<w:b ");
    let settled = |xml: &str| {
        let marks = ["<w:ins ", "<w:del ", "<w:rPrChange "];
        !marks.iter().any(|mark| xml.contains(mark))
    };

    for (action, text, bold) in [
        ("accept_all", "pay in 45 days", true),
        ("reject_all", "pay in 30 days", false),
    ] {
        let s = Server::new("pay in 30 days");
        let done = s.edit_with(edits("/body/p[1]"), tracked.clone());
        assert_ne!(done["isError"], true, "{done}");
        s.valid();
        let count = |s: &Server| {
            let listed = s.inspect("list_revisions", json!({}));
            listed["revisions"].as_array().unwrap().len()
        };
        assert_eq!(count(&s), 3);
        s.edit(json!([{ "op": "revisions_review", "action": action }]));
        assert_eq!(count(&s), 0);
        assert_eq!(s.texts(), [text]);
        let xml = s.raw("//w:body/w:p[1]");
        assert!(settled(&xml) && is_bold(&xml) == bold, "{xml}");
        s.valid();
    }

    let s = Server::new("body");
    let old = "pay in 30 days";
    let note = |kind: &str| json!({ "op": "notes_edit", "action": "add", "params": { "kind": kind, "target": "/body/p[1]", "text": old } });
    s.edit(json!([
        op("header_footer", json!({ "kind": "header", "text": old })),
        op("header_footer", json!({ "kind": "footer", "text": old })),
        note("footnote"),
        note("endnote"),
    ]));
    let notes = s.doc().notes().to_vec();
    let mut ops = vec![
        op(
            "header_footer",
            json!({ "kind": "header", "edits": edits("/hdr/p[1]") }),
        ),
        op(
            "header_footer",
            json!({ "kind": "footer", "edits": edits("/ftr/p[1]") }),
        ),
    ];
    for (kind, note) in ["footnote", "endnote"].iter().zip(&notes) {
        let edits = edits(&format!("/{kind}/p[1]"));
        let params = json!({ "kind": kind, "id": note.id, "edits": edits });
        ops.push(json!({ "op": "notes_edit", "action": "edit", "params": params }));
    }
    let done = s.edit_with(json!(ops), tracked);
    assert_ne!(done["isError"], true, "{done}");
    s.valid();
    let stories = |s: &Server| {
        ["header1", "footer1", "footnotes", "endnotes"].map(|name| {
            let xml = s
                .doc()
                .raw_xml(&format!("word/{name}.xml"), None, None, None);
            xml.unwrap().xml
        })
    };
    for xml in stories(&s) {
        for mark in ["<w:ins ", "<w:del ", "<w:rPrChange "] {
            assert!(xml.contains(mark), "{mark}: {xml}");
        }
    }
    let args = json!({ "path": "a.docx", "output_path": "clean.docx", "confirm": true, "ops": [{ "op": "sanitize" }] });
    let done = s.call("docx_edit", args, false, None);
    assert_ne!(done["result"]["isError"], true, "{done}");
    fs::rename(s.dir.path().join("clean.docx"), s.file()).unwrap();
    for xml in stories(&s) {
        assert!(settled(&xml) && is_bold(&xml), "{xml}");
        assert!(xml.contains("45") && !xml.contains("30"), "{xml}");
    }
    s.valid();
}
