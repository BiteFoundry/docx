//! Requests to the six MCP tools, built from the flat arguments that `/api/*` takes, so that one
//! value can drive both and their results can be compared.

use serde_json::{json, Map, Value};

/// The keys `docx_edit` takes beside `ops`.
const ROOT: [&str; 8] = [
    "path",
    "dir",
    "output_path",
    "track_changes",
    "author",
    "strip_signatures",
    "force_unprotect",
    "allow_macro_loss",
];

/// `{op, action?, params}` from the flat `{action?, ...params}`.
fn item(op: &str, mut flat: Map<String, Value>) -> Value {
    let mut item = json!({ "op": op });
    if let Some(action) = flat.remove("action") {
        item["action"] = action;
    } else if matches!(op, "sdt_set" | "textbox_set") {
        item["action"] = json!("set");
    }
    if let Some(Value::Array(edits)) = flat.get_mut("edits") {
        edits.iter_mut().for_each(tagged);
    }
    item["params"] = Value::Object(flat);
    item
}

/// Turns a flat `{op, ...}` step into an item of `ops` or `edits`.
fn tagged(step: &mut Value) {
    let Value::Object(mut flat) = step.take() else {
        panic!("a step is an object");
    };
    let op = flat.remove("op").unwrap_or_default();
    *step = item(op.as_str().unwrap_or_default(), flat);
}

/// The `params` of `tools/call` for `name`: `get`, `new`, `inspect/<op>`, `edit/<op>`,
/// `edit/batch` with flat `ops`, or `export/<format>`. `edit/image` and `edit/bookmark` are the op
/// their `action` stands for in `/api/image` and `/api/bookmarks`.
pub fn mcp_request(name: &str, args: Value) -> Value {
    let Value::Object(mut flat) = args else {
        panic!("arguments are an object");
    };
    let Some((tool, op)) = name.split_once('/') else {
        return json!({ "name": format!("docx_{name}"), "arguments": flat });
    };
    if tool == "export" {
        flat.insert("format".into(), json!(op));
        if let Some(dir) = flat.remove("out_dir") {
            flat.insert("output_path".into(), dir);
        }
        return json!({ "name": "docx_export", "arguments": flat });
    }
    let action = flat.get("action").and_then(Value::as_str);
    let op = match (op, action) {
        ("image", None | Some("insert")) => "insert_image",
        ("image", Some("inline")) => "insert_inline_image",
        ("image", Some("replace")) => "replace_image",
        ("image", Some("resize")) => "resize_image",
        ("image", Some("delete")) => "delete_image",
        ("bookmark", Some("add")) => "add_bookmark",
        ("bookmark", Some("delete")) => "delete_bookmark",
        _ => op,
    };
    if op.ends_with("_image") || op.ends_with("_bookmark") {
        flat.remove("action");
    }
    let mut root = Map::new();
    for key in ROOT {
        // The `author` of `properties_set` is that of the document.
        if key != "author" || op != "properties_set" {
            root.extend(flat.remove(key).map(|value| (key.to_owned(), value)));
        }
    }
    if tool == "inspect" {
        root.extend([("op".into(), json!(op)), ("params".into(), json!(flat))]);
    } else if op == "batch" {
        let mut ops = flat.remove("ops").unwrap_or_default();
        ops.as_array_mut().into_iter().flatten().for_each(tagged);
        root.insert("ops".into(), ops);
        root.extend(flat);
    } else {
        if op == "sanitize" {
            root.insert("confirm".into(), json!(true));
        }
        root.insert("ops".into(), json!([item(op, flat)]));
    }
    json!({ "name": format!("docx_{tool}"), "arguments": root })
}
