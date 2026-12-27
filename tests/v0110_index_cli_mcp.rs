use std::{fs, path::Path, process::Command};

use axum::{body::Body, http::Request};
use docx_cli::{
    index::{default_db_path, DocIndex, MatchKind},
    mcp,
    ops::{self, PathScope},
    serve,
};
use http_body_util::BodyExt;
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::tempdir;
use tower::ServiceExt;
use unicode_normalization::UnicodeNormalization;

#[path = "support/mcp.rs"]
mod mcp_support;
use mcp_support::mcp_request;

fn write_doc(path: &Path, text: &str) {
    ops::import_md_str(text, path).unwrap();
}

fn counts(conn: &Connection) -> (i64, i64) {
    conn.query_row(
        "SELECT (SELECT count(*) FROM docs),(SELECT count(*) FROM docs_fts)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

#[test]
fn scan_updates_content_atomically_and_preserves_history_and_overlapping_roots() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("index.db");
    let root = temp.path().join("documents");
    let child = root.join("sub");
    fs::create_dir_all(&child).unwrap();
    let p = child.join("paper.docx");
    write_doc(&p, "zebracrossings");
    let index = DocIndex::open(&db).unwrap();
    index.record_open(&p).unwrap();
    let conn = Connection::open(&db).unwrap();
    let history = || {
        conn.query_row("SELECT id,open_count,last_opened_ms FROM docs", [], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .unwrap()
    };
    let before = history();
    index.record_open(&p).unwrap();
    let opened = history();
    assert_eq!((before.0, before.1 + 1), (opened.0, opened.1));
    write_doc(&p, "# Butterscotch\n\n| col |\n|--|\n| persimmon |");
    assert_eq!(index.scan_root(&root, None).unwrap().indexed, 1);
    let heading = index.search("Butterscotch", None, 10).unwrap();
    assert_eq!(heading.len(), 1);
    assert_eq!(heading[0].match_kind, MatchKind::Heading);
    assert!(heading[0].snippet.contains("Butterscotch"));
    assert_eq!(
        index.search("persimmon", None, 1).unwrap()[0].match_kind,
        MatchKind::Body
    );
    assert!(index.search("zebracrossings", None, 10).unwrap().is_empty());
    assert_eq!(history(), opened);
    assert_eq!(index.scan_root(&child, None).unwrap().unchanged, 1);
    index.scan_root(&root, Some(1)).unwrap();
    assert_eq!(index.status().unwrap().root_count, 2);
    assert_eq!(counts(&conn), (1, 1));
    fs::remove_file(&p).unwrap();
    index.scan_root(&root, Some(1)).unwrap();
    assert_eq!(counts(&conn), (1, 1));
    assert_eq!(index.scan_root(&child, None).unwrap().removed, 1);
    assert_eq!(counts(&conn), (0, 0));
    write_doc(&p, "second document");
    index.upsert_file(&p).unwrap();
    write_doc(&root.join("outside-child.docx"), "third document");
    index.scan_root(&root, None).unwrap();
    assert_eq!(index.clear(Some(&child)).unwrap(), 1);
    assert_eq!(counts(&conn), (1, 1));
    assert_eq!(index.status().unwrap().root_count, 1);
    index.clear(None).unwrap();
    assert_eq!(counts(&conn), (0, 0));
    assert_eq!(index.status().unwrap().root_count, 0);
}

#[test]
fn native_spelling_korean_fuzzy_retry_and_ignore_rules() {
    let temp = tempdir().unwrap();
    let index = DocIndex::open_in_memory().unwrap();
    let nfd = "한글보고서.DOCM".nfd().collect::<String>();
    let p = temp.path().join(nfd);
    write_doc(&p, "budget");
    write_doc(&temp.path().join("Q4 Launch Plan.docx"), "quarter");
    fs::write(temp.path().join("broken.docx"), "incomplete").unwrap();
    fs::write(temp.path().join("~$lock.docx"), "").unwrap();
    fs::write(temp.path().join(".gitignore"), "skip.docx\n").unwrap();
    fs::write(temp.path().join("skip.docx"), "").unwrap();
    assert_eq!(index.scan_root(temp.path(), None).unwrap().indexed, 3);
    for query in ["한글보고서", "한", "글보", "q4", "q4 la"] {
        let hit = &index.search(query, None, 1).unwrap()[0];
        assert_eq!(hit.match_kind, MatchKind::Name);
        ops::open(&hit.path).unwrap();
    }
    assert_eq!(
        index.search("한글보고서", None, 1).unwrap()[0].path,
        p.canonicalize().unwrap()
    );
    for q in ["lanuch", "q4lp"] {
        let hit = &index.search(q, None, 1).unwrap()[0];
        assert_eq!(hit.file_name, "Q4 Launch Plan.docx");
        assert_eq!(hit.match_kind, MatchKind::Fuzzy);
    }
    assert_eq!(
        index.search("broken", None, 1).unwrap()[0].file_name,
        "broken.docx"
    );
    assert_eq!(index.scan_root(temp.path(), None).unwrap().indexed, 1);
    write_doc(&temp.path().join("broken.docx"), "retried successfully");
    index.scan_root(temp.path(), None).unwrap();
    assert_eq!(
        index.search("retried", None, 1).unwrap()[0].match_kind,
        MatchKind::Body
    );
}

#[test]
fn read_only_open_leaves_invalid_and_missing_databases_alone() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("index.db");
    assert!(DocIndex::open_readonly(&db).unwrap().is_none());
    fs::write(&db, b"this file is not a sqlite database").unwrap();
    assert!(DocIndex::open_readonly(&db).is_err());
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
    assert_eq!(
        fs::read(&db).unwrap(),
        b"this file is not a sqlite database"
    );
    let index = DocIndex::open(&db).unwrap();
    assert_eq!(index.status().unwrap().doc_count, 0);
    assert!(fs::read_dir(temp.path())
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().contains(".corrupt-")));
}

#[test]
fn cli_search_quarantines_corruption_after_directory_validation() {
    let data = tempdir().unwrap();
    let db = data.path().join("index.db");
    drop(DocIndex::open(&db).unwrap());
    let mut bytes = fs::read(&db).unwrap();
    bytes[..4096].fill(0);
    fs::write(&db, &bytes).unwrap();
    let search = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_docx"))
            .env("DOCX_DATA_DIR", data.path())
            .args(["search", "한글", "--json"])
            .args(args)
            .output()
            .unwrap()
    };
    assert!(!search(&["--dir", db.to_str().unwrap()]).status.success());
    assert_eq!(fs::read(&db).unwrap(), bytes);
    let out = search(&[]);
    assert!(out.status.success(), "{:?}", out);
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!([])
    );
    assert!(!db.exists());
    let saved = fs::read_dir(data.path())
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
        .unwrap();
    assert_eq!(fs::read(saved.path()).unwrap(), bytes);
    assert!(String::from_utf8_lossy(&out.stderr).contains(saved.file_name().to_str().unwrap()));
}

#[test]
fn search_json_strips_drive_and_unc_prefixes() {
    for (path, expected) in [
        (r"\\?\C:\foo\a.docx", r"C:\foo\a.docx"),
        (r"\\?\UNC\srv\share\a.docx", r"\\srv\share\a.docx"),
    ] {
        let hit = docx_cli::index::SearchHit {
            path: path.into(),
            file_name: "a.docx".into(),
            title: String::new(),
            snippet: String::new(),
            match_kind: MatchKind::Name,
        };
        assert_eq!(json!(hit)["path"], expected);
    }
}

#[test]
fn cli_search_status_scoped_clear_and_missing_index() {
    let tmp = tempdir().unwrap();
    let data = tmp.path().join("local-data");
    let root = tmp.path().join("root");
    let sibling = tmp.path().join("sibling");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&sibling).unwrap();
    write_doc(&root.join("contract.docx"), "witness");
    write_doc(&sibling.join("sibling.docx"), "witness");
    let cli = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_docx"))
            .args(args)
            .arg("--json")
            .env("DOCX_DATA_DIR", &data)
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{} {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    assert_eq!(cli(&["search", "witness"]), json!([]));
    assert!(!data.exists());
    assert_eq!(cli(&["index", "--depth", "1"])["indexed"], 1);
    assert_eq!(cli(&["index", sibling.to_str().unwrap()])["indexed"], 1);
    assert_eq!(
        cli(&["search", "witness", "--dir", ".", "--limit", "1"])[0]["file_name"],
        "contract.docx"
    );
    assert_eq!(cli(&["index", "--status"])["doc_count"], 2);
    assert_eq!(cli(&["index", "--clear"])["removed"], 1);
    assert_eq!(cli(&["search", "witness"])[0]["file_name"], "sibling.docx");
    assert_eq!(cli(&["index", "--clear", "--all"])["removed"], 1);
}

// A child gets an isolated data directory even when cargo test runs this binary's tests in parallel.
#[tokio::test]
async fn scoped_readonly_transports() {
    if std::env::var_os("DOCX_SCOPED_SEARCH_CHILD").is_some() {
        return scoped_search_child().await;
    }
    let temp = tempdir().unwrap();
    let out = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "scoped_readonly_transports", "--nocapture"])
        .env("DOCX_SCOPED_SEARCH_CHILD", "1")
        .env("DOCX_DATA_DIR", temp.path().join("private-local-data"))
        .current_dir(temp.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
fn link_dir(link: &Path, dest: &Path) {
    std::os::unix::fs::symlink(dest, link).unwrap();
}

#[cfg(windows)]
fn link_dir(link: &Path, dest: &Path) {
    let out = Command::new("powershell").args(["-NoProfile","-NonInteractive","-Command",
        "New-Item -ItemType Junction -Path $env:TEST_JUNCTION -Target $env:TEST_TARGET -ErrorAction Stop"])
        .env("TEST_JUNCTION",link).env("TEST_TARGET",dest).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn scoped_search_child() {
    let base = std::env::current_dir().unwrap();
    assert_eq!(default_db_path(), base.join("private-local-data/index.db"));
    let root = base.join("foo");
    let sub = root.join("sub");
    let changed = sub.join("moved");
    let outside = base.join("foobar");
    fs::create_dir_all(&changed).unwrap();
    fs::create_dir(&outside).unwrap();
    let app = serve::build_router(PathScope::new(Some(&root)).unwrap(), true);

    let search = |query: &'static str, dir: Option<&'static str>, expected: u16| {
        let app = app.clone();
        async move {
            let mut uri = format!("/api/search?q={query}&limit=1");
            let mut args = json!({"query":query,"limit":1});
            if let Some(dir) = dir {
                uri += &format!("&dir={dir}");
                args["dir"] = dir.into();
            }
            let rpc = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":mcp_request("inspect/search", args)});
            let rest = Request::get(uri).body(Body::empty()).unwrap();
            let mcp = Request::post("/mcp")
                .header("content-type", "application/json")
                .body(Body::from(rpc.to_string()))
                .unwrap();
            let mut answers = Vec::new();
            for (is_rpc, request) in [(false, rest), (true, mcp)] {
                let res = app.clone().oneshot(request).await.unwrap();
                let status = res.status().as_u16();
                let bytes = res.into_body().collect().await.unwrap().to_bytes();
                let envelope: Value = serde_json::from_slice(&bytes).unwrap();
                let text = envelope.to_string();
                for private in [
                    "foobar",
                    "OUTSIDE_SECRET",
                    "private-local-data",
                    "stale-file",
                ] {
                    assert!(!text.contains(private), "{text}");
                }
                if !is_rpc {
                    assert_eq!(status, expected, "{envelope}");
                }
                if expected == 200 {
                    let hits = if is_rpc {
                        &envelope["result"]["structuredContent"]["hits"]
                    } else {
                        &envelope
                    };
                    answers.push(hits.as_array().unwrap().clone());
                } else if is_rpc {
                    assert!(
                        envelope["error"].is_object() || envelope["result"]["isError"] == true,
                        "{envelope}"
                    );
                }
            }
            if expected == 200 {
                assert_eq!(answers[0], answers[1]);
                answers.remove(0)
            } else {
                Vec::new()
            }
        }
    };
    assert!(search("", None, 200).await.is_empty());
    assert!(!default_db_path().exists());
    search("x", Some("../foobar"), 403).await;
    let good = sub.join("launch-good.docx");
    let stale = changed.join("stale-file.docx");
    let secret = outside.join("stale-file.docx");
    let deleted = sub.join("deleted.docx");
    for p in [&good, &stale, &secret, &deleted] {
        write_doc(p, "searchable launch");
    }
    write_doc(&secret, "OUTSIDE_SECRET searchable launch");
    {
        let index = DocIndex::open_default().unwrap();
        index.scan_root(&root, None).unwrap();
        index.scan_root(&outside, None).unwrap();
        for p in [&deleted, &stale, &secret] {
            index.record_open(p).unwrap();
        }
    }
    fs::remove_file(&deleted).unwrap();
    fs::rename(&changed, base.join("previous")).unwrap();
    link_dir(&changed, &outside);
    for q in ["", "searchable", "la", "lanuch"] {
        for dir in [None, Some("sub")] {
            let hits = search(q, dir, 200).await;
            assert_eq!(hits.len(), 1, "{q} {dir:?}");
            assert_eq!(hits[0]["file_name"], "launch-good.docx", "{hits:?}");
        }
    }
    search("la", Some("missing-dir"), 400).await;
    let conn = Connection::open(default_db_path()).unwrap();
    let opens: i64 = conn
        .query_row("SELECT sum(open_count) FROM docs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(opens, 3);
    drop(conn);
    fs::write(default_db_path(), "bad database").unwrap();
    search("", None, 400).await;
}

/// `docx_inspect` search with `--read-only` over stdio, then over HTTP.
async fn read_only_hits(root: &Path, query: &str) -> [Value; 2] {
    let scope = PathScope::new(Some(root)).unwrap();
    let request = mcp_request("inspect/search", json!({ "query": query }));
    let line = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": request });
    let line = line.to_string();
    let handler = mcp::DocxMcp::new(scope.clone());
    let config = mcp::config(true);
    let stdio = bitefoundry_mcp::handle_json_line(&line, &config, &handler).await;
    let stdio = stdio.unwrap();
    let post = Request::post("/mcp")
        .header("content-type", "application/json")
        .body(Body::from(line))
        .unwrap();
    let response = serve::build_router(scope, true).oneshot(post).await;
    let http = response.unwrap().into_body().collect().await;
    let http = http.unwrap().to_bytes();
    [stdio.as_bytes(), &http[..]].map(|reply| {
        let reply: Value = serde_json::from_slice(reply).unwrap();
        reply["result"]["structuredContent"]["hits"].clone()
    })
}

#[tokio::test]
async fn read_only_search_adds_no_files_and_reads_an_active_wal() {
    if std::env::var_os("DOCX_READ_ONLY_CHILD").is_none() {
        let temp = tempdir().unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "read_only_search_adds_no_files_and_reads_an_active_wal",
                "--nocapture",
            ])
            .env("DOCX_READ_ONLY_CHILD", "1")
            // A name the database URI has to escape.
            .env("DOCX_DATA_DIR", temp.path().join("data 100%?#한글"))
            .current_dir(temp.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        return;
    }
    let base = std::env::current_dir().unwrap();
    let root = base.join("docs");
    fs::create_dir(&root).unwrap();
    write_doc(&root.join("first.docx"), "persimmon");
    let db = default_db_path();
    let data = db.parent().unwrap().to_owned();
    let files = || {
        let entries = fs::read_dir(&data).unwrap();
        let mut names: Vec<_> = entries.map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };

    // No index: no hits, and nothing is made.
    assert_eq!(
        read_only_hits(&root, "persimmon").await,
        [json!([]), json!([])]
    );
    assert!(!data.exists());

    // Closed index: found, with the directory and the database as they were.
    drop({
        let index = DocIndex::open_default().unwrap();
        index.scan_root(&root, None).unwrap();
        index
    });
    let (before, bytes) = (files(), fs::read(&db).unwrap());
    assert_eq!(before, ["index.db"]);
    for hits in read_only_hits(&root, "persimmon").await {
        assert_eq!(hits[0]["file_name"], "first.docx", "{hits}");
    }
    assert_eq!(files(), before);
    assert_eq!(fs::read(&db).unwrap(), bytes);

    // Open index: what was committed to its WAL is found, and neither file changes.
    let index = DocIndex::open_default().unwrap();
    write_doc(&root.join("second.docx"), "butterscotch");
    index.upsert_file(&root.join("second.docx")).unwrap();
    let wal = data.join("index.db-wal");
    let bytes = (fs::read(&db).unwrap(), fs::read(&wal).unwrap());
    assert!(!bytes.1.is_empty());
    for hits in read_only_hits(&root, "butterscotch").await {
        assert_eq!(hits[0]["file_name"], "second.docx", "{hits}");
    }
    assert_eq!((fs::read(&db).unwrap(), fs::read(&wal).unwrap()), bytes);
    drop(index);
}

#[test]
fn scan_and_editor_can_update_one_index_concurrently() {
    use std::sync::Barrier;
    let temp = tempdir().unwrap();
    let db = temp.path().join("index.db");
    let path = temp.path().join("report.docx");
    write_doc(&path, "original contents");
    for i in 0..48 {
        fs::copy(&path, temp.path().join(format!("other-{i}.docx"))).unwrap();
    }
    let scanner = DocIndex::open(&db).unwrap();
    let editor = DocIndex::open(&db).unwrap();
    let start = Barrier::new(2);
    std::thread::scope(|threads| {
        let scan = threads.spawn(|| {
            start.wait();
            scanner.scan_root(temp.path(), None).unwrap();
        });
        start.wait();
        write_doc(&path, "updated manuscript with a different length");
        editor.upsert_file(&path).unwrap();
        editor.record_open(&path).unwrap();
        scan.join().unwrap();
    });
    let hits = scanner.search("manuscript", None, 2).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, path.canonicalize().unwrap());
    let conn = Connection::open(db).unwrap();
    assert_eq!(counts(&conn), (49, 49));
    let count: i64 = conn
        .query_row(
            "SELECT open_count FROM docs WHERE file_name='report.docx'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn unicode61_readonly_uses_literal_multifield_like_and_honors_the_body_budget() {
    let temp = tempdir().unwrap();
    let db = temp.path().join("index.db");
    let doc = temp.path().join("100%_report.docx");
    let body = format!("persimmon {} excludedmarker", "글".repeat(128_000));
    write_doc(&doc, &body);
    let index = DocIndex::open(&db).unwrap();
    index.upsert_file(&doc).unwrap();
    drop(index);
    let conn = Connection::open(&db).unwrap();
    let n: i64 = conn
        .query_row("SELECT length(body_text) FROM docs_fts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 128_000);
    conn.execute_batch("BEGIN;
        CREATE TEMP TABLE saved AS SELECT rowid AS id,* FROM docs_fts;
        DROP TABLE docs_fts;
        CREATE VIRTUAL TABLE docs_fts USING fts5(file_name,dir_path,title,headings,body_text,tokenize='unicode61');
        INSERT INTO docs_fts(rowid,file_name,dir_path,title,headings,body_text) SELECT * FROM saved;
        COMMIT;").unwrap();
    let index = DocIndex::open_readonly(&db).unwrap().unwrap();
    for q in ["%_ simmon", "10 pe", "sim\0mon"] {
        assert_eq!(
            index.search(q, None, 1).unwrap()[0].path,
            doc.canonicalize().unwrap()
        );
    }
    assert!(index.search("excludedmarker", None, 1).unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn native_non_unicode_names_reopen_without_colliding() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let temp = tempdir().unwrap();
    let dir = temp.path().join(OsString::from_vec(b"a\xff".to_vec()));
    fs::create_dir(&dir).unwrap();
    let index = DocIndex::open_in_memory().unwrap();
    for (byte, text) in [(0xfe, "first manuscript"), (0xff, "second draft")] {
        let mut name = vec![byte];
        name.extend_from_slice(b".docx");
        write_doc(&dir.join(OsString::from_vec(name)), text);
    }
    index.scan_root(temp.path(), None).unwrap();
    assert_eq!(index.status().unwrap().doc_count, 2);
    for q in ["manuscript", "draft"] {
        let hits = index.search(q, Some(&dir), 2).unwrap();
        assert_eq!(hits.len(), 1);
        ops::open(&hits[0].path).unwrap();
        serde_json::to_value(&hits).unwrap();
    }
}
