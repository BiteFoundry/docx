//! v0.6.1 regression tests for C2 (Hangul mid-sentence preedit crash), C3a (click-path P1/P2
//! fixes) and C3b (dogfood fixes: non-TTY guard, ST_Border validation, export-pdf alias, MCP
//! destructive hints & --max-output-chars).

use docx_cli::canvas::chrome_contract::ChromeHit;
use std::{
    fs,
    process::{Command as Process, Stdio},
};

use bitefoundry_docx::{DocEdit, DocxDocument, EditOptions, OpcConfig, StyledRunInput};
use bitefoundry_mcp::{handle_json_line, McpHandler};
use bitefoundry_media::{TerminalGraphicsCaps, TerminalImageProtocol};
use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use docx_cli::{
    canvas::{CanvasApp, CanvasLaunch, Panel, Prompt},
    mcp::{self, DocxMcp},
    ops::PathScope,
};
use serde_json::{json, Value};

const NONE: KeyModifiers = KeyModifiers::NONE;
const ALT: KeyModifiers = KeyModifiers::ALT;

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn press(app: &mut CanvasApp, code: KeyCode, modifiers: KeyModifiers) {
    app.handle_key(key(code, modifiers));
}

fn sixel_app(doc: DocxDocument, term: (u16, u16)) -> CanvasApp {
    let launch = CanvasLaunch {
        path: None,
        author: "tester".to_string(),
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
    CanvasApp::new(doc, launch, term)
}

fn doc_with_text(text: &str) -> DocxDocument {
    let blank = DocxDocument::create_blank().unwrap();
    let bytes = blank
        .apply_edits_bytes(
            &[DocEdit::SetParagraph {
                path: "/body/p[1]".to_string(),
                edit_hyperlinks: false,
                runs: vec![StyledRunInput {
                    text: text.to_string(),
                    ..StyledRunInput::default()
                }],
                align: None,
                spacing: None,
                indent: None,
                page_break_before: None,
                preserve_base_style: false,
            }],
            &EditOptions::default(),
        )
        .unwrap()
        .0;
    DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap()
}

fn run_docx(args: &[&str]) -> std::process::Output {
    Process::new(env!("CARGO_BIN_EXE_docx"))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn hangul_composition_before_space_in_korean_sentence_never_panics() {
    for paginated in [false, true] {
        let mut app = sixel_app(doc_with_text("가나 공급자 테스트"), (100, 30));
        if !paginated {
            press(&mut app, KeyCode::Char('v'), ALT);
            app.paint();
        }
        // Move right onto the space between '나' and '공', then compose '한' (g, k, s).
        press(&mut app, KeyCode::Right, NONE);
        press(&mut app, KeyCode::Right, NONE);
        press(&mut app, KeyCode::F(2), NONE);
        for ch in ['g', 'k', 's'] {
            press(&mut app, KeyCode::Char(ch), NONE);
            app.paint();
        }
        press(&mut app, KeyCode::F(2), NONE);
        let text = app.doc.para(0).unwrap().text();
        assert_eq!(text, "가나한 공급자 테스트", "paginated={paginated}");
    }
}

#[test]
fn bracketed_paste_routes_into_prompt_and_picker_without_touching_body() {
    let mut app = sixel_app(doc_with_text("Original body"), (100, 30));

    // Open Watermark prompt and send a multi-line terminal paste.
    press(&mut app, KeyCode::Char('2'), ALT);
    assert!(matches!(app.prompt, Some(Prompt::Watermark(_))));
    app.handle_event(Event::Paste("DRAFT\nsecond line".to_string()));
    assert_eq!(app.prompt, Some(Prompt::Watermark("DRAFT".to_string())));
    assert_eq!(app.doc.para(0).unwrap().text(), "Original body");
    press(&mut app, KeyCode::Esc, NONE);

    // Open Font picker (F5) and paste into query.
    press(&mut app, KeyCode::F(5), NONE);
    assert!(matches!(app.panel, Some(Panel::Fonts(_))));
    app.handle_event(Event::Paste("Malgun\nextra".to_string()));
    assert_eq!(app.doc.para(0).unwrap().text(), "Original body");
    press(&mut app, KeyCode::Esc, NONE);
}

#[test]
fn help_sidebar_scrolls_and_narrow_80x24_shows_status_prompt_and_paint_badge() {
    let mut app = sixel_app(doc_with_text("Hello world"), (80, 24));
    press(&mut app, KeyCode::F(1), NONE);
    assert_eq!(app.panel, Some(Panel::Help));

    let mut frame_top = Vec::new();
    app.emit_frame(&mut frame_top).unwrap();
    assert!(!frame_top.is_empty());
    let top_text = app.chrome_summary().drawer.visible_items.join("\n");
    assert!(top_text.contains("Ctrl+S"), "top help lines should appear");

    // Scroll Help sidebar to the bottom via Alt+PageDown twice and mouse wheel over sidebar.
    press(&mut app, KeyCode::PageDown, ALT);
    press(&mut app, KeyCode::PageDown, ALT);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: app.layout.drawer.x + 2,
        row: 5,
        modifiers: NONE,
    });
    let mut frame_scrolled = Vec::new();
    app.emit_frame(&mut frame_scrolled).unwrap();
    assert!(!frame_scrolled.is_empty());
    let scrolled_text = app.chrome_summary().drawer.visible_items.join("\n");
    assert_ne!(top_text, scrolled_text, "Help panel must scroll");
    assert!(
        scrolled_text.contains("Alt+Q")
            || scrolled_text.contains("Alt+4")
            || scrolled_text.contains("Ctrl+Q"),
        "scrolled Help should expose later v0.5/v0.6 shortcuts"
    );
    press(&mut app, KeyCode::Esc, NONE);

    // The narrow pixel status gives the active format painter priority.
    press(&mut app, KeyCode::Char('f'), ALT);
    app.chrome();
    assert!(app.hits.find_rect(|h| *h == ChromeHit::Title).is_some());
    assert!(
        app.chrome_summary()
            .bars
            .status
            .visible_labels
            .iter()
            .any(|s| s == "PAINT")
            && app.ribbon_snapshot().format_painter
    );
    let status = app.status_text();
    let msg_pos = status
        .find("Format painter")
        .expect("status message missing");
    assert!(
        msg_pos < 30,
        "status message must precede perf stats: {status}"
    );
    press(&mut app, KeyCode::Esc, NONE);

    // Prompt input precedes usage hint so typed text stays visible at 60-80 cols.
    press(&mut app, KeyCode::Char('b'), ALT);
    press(&mut app, KeyCode::Char('b'), NONE);
    press(&mut app, KeyCode::Char('o'), NONE);
    press(&mut app, KeyCode::Char('x'), NONE);
    let prompt_bar = app.status_text();
    assert!(
        prompt_bar.starts_with(" Box: box_"),
        "typed prompt text must come before hint: {prompt_bar}"
    );
    press(&mut app, KeyCode::Esc, NONE);

    // Empty Alt+Q gives visible feedback instead of silent no-op.
    press(&mut app, KeyCode::Char('q'), ALT);
    press(&mut app, KeyCode::Enter, NONE);
    assert!(app.status.contains("LaTeX"), "{}", app.status);
}

#[test]
fn mouse_click_on_canvas_is_ignored_while_prompt_is_open() {
    let mut app = sixel_app(doc_with_text("Body line"), (100, 30));
    press(&mut app, KeyCode::Char('2'), ALT);
    press(&mut app, KeyCode::Char('X'), NONE);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: 30,
        row: app.layout.doc.y + 1,
        modifiers: NONE,
    });
    assert_eq!(app.prompt, Some(Prompt::Watermark("X".to_string())));
}

#[test]
fn non_tty_interactive_launches_exit_immediately_without_ansi_escapes() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sample.docx");
    let created = run_docx(&["new", file.to_str().unwrap(), "--no-open"]);
    assert!(created.status.success());

    for args in [
        vec![file.to_str().unwrap()],
        vec!["--text-ui", file.to_str().unwrap()],
        vec!["open", file.to_str().unwrap()],
    ] {
        let out = run_docx(&args);
        assert!(!out.status.success(), "{args:?} must fail without a TTY");
        assert!(
            !out.stdout.contains(&0x1b),
            "{args:?} leaked ANSI escapes on stdout"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("TTY"), "{args:?} stderr: {stderr}");
    }
}

#[test]
fn invalid_border_styles_fail_cleanly_and_export_pdf_alias_works() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("doc.docx");
    let pdf = dir.path().join("doc.pdf");
    assert!(run_docx(&["new", file.to_str().unwrap(), "--no-open"])
        .status
        .success());
    assert!(run_docx(&[
        "set",
        file.to_str().unwrap(),
        "/body/p[1]",
        "--text",
        "Hello PDF"
    ])
    .status
    .success());
    assert!(run_docx(&[
        "table",
        file.to_str().unwrap(),
        "insert",
        "--after",
        "/body/p[1]",
        "--rows",
        "1",
        "--cols",
        "1"
    ])
    .status
    .success());

    let before = fs::read(&file).unwrap();
    let bad_para = run_docx(&[
        "set",
        file.to_str().unwrap(),
        "/body/p[1]",
        "--border-box",
        "bogus",
    ]);
    assert!(!bad_para.status.success());
    assert_eq!(fs::read(&file).unwrap(), before);

    let bad_cell = run_docx(&[
        "table",
        file.to_str().unwrap(),
        "style-cell",
        "/body/tbl[1]/tr[1]/tc[1]",
        "--border-style",
        "bogus",
    ]);
    assert!(!bad_cell.status.success());
    assert_eq!(fs::read(&file).unwrap(), before);

    // export-pdf alias produces a valid PDF.
    let exported = run_docx(&[
        "export-pdf",
        file.to_str().unwrap(),
        "-o",
        pdf.to_str().unwrap(),
    ]);
    assert!(
        exported.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let bytes = fs::read(&pdf).unwrap();
    assert!(bytes.starts_with(b"%PDF-"));
}

#[tokio::test]
async fn mcp_respects_max_output_chars_and_cli_flag() {
    use clap::Parser;
    use docx_cli::cli::{Cli, Command};

    let cli = Cli::try_parse_from(["docx", "mcp", "--max-output-chars", "400"]).unwrap();
    assert!(matches!(
        cli.command,
        Some(Command::Mcp {
            max_output_chars: Some(400),
            ..
        })
    ));

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("big.docx");
    assert!(run_docx(&["new", file.to_str().unwrap(), "--no-open"])
        .status
        .success());
    let long_text = "Alpha beta gamma delta ".repeat(60);
    assert!(run_docx(&[
        "set",
        file.to_str().unwrap(),
        "/body/p[1]",
        "--text",
        &long_text
    ])
    .status
    .success());

    let handler = DocxMcp::new(PathScope::new(Some(dir.path())).unwrap());
    assert_eq!(handler.tools().len(), 58);

    let req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "docx_get", "arguments": { "path": "big.docx" } }
    })
    .to_string();
    let reply = handle_json_line(&req, &mcp::config_with(false, Some(400)), &handler)
        .await
        .unwrap();
    let parsed: Value = serde_json::from_str(&reply).unwrap();
    let text = parsed["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.len() <= 550,
        "expected truncated content, got {} chars",
        text.len()
    );
}
