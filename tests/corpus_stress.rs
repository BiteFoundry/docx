//! Scaled corporate perf harness and stress corpus for the canvas: Korean corporate contracts of
//! about 10, 30 and 50 pages built in memory, next to the Word-authored `contract_kr.docx`.
//! The regular test checks correctness and that an idle frame sends no pixels; the ignored one
//! prints the timings of every stage:
//! `cargo test --release --locked --test corpus_stress -- --ignored --nocapture`.

use std::time::Instant;

use bitefoundry_docx::{
    DocEdit, DocxDocument, EditOptions, HeaderFooterAction, HeaderFooterKind, HeaderFooterSlot,
    ListKind, ListSpec, OpcConfig, PageNumberStyle, StyledRunInput, WatermarkAction, WatermarkSpec,
};
use bitefoundry_media::{
    compute_dirty_sixel_strip, emit_kitty_dirty_bands, emit_sixel_strip, encode_kitty_band_rgba,
    TerminalGraphicsCaps, TerminalImageProtocol, KITTY_BAND_ID_BASE,
};
use cosmic_text::FontSystem;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use docx_cli::canvas::layout::{CanvasDoc, MarkupView};
use docx_cli::canvas::paginate::paginate;
use docx_cli::canvas::render::ViewportTransform;
use docx_cli::canvas::{CanvasApp, CanvasLaunch, ViewMode};

const NONE: KeyModifiers = KeyModifiers::NONE;
const ALT: KeyModifiers = KeyModifiers::ALT;
const VIEWPORT: (u16, u16) = (120, 36);
const CELL_PX: (u16, u16) = (10, 20);
/// Warm frames measured after the cold one.
const WARM: usize = 9;
/// A dirty strip is to be on the terminal within this many milliseconds.
const STRIP_TARGET_MS: f64 = 5.0;
const CONTRACT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/contract_kr.docx"
);
const ACTIONS: [&str; 5] = [
    "idle_frame",
    "caret_move",
    "korean_syllable",
    "full_theme_toggle",
    "scroll",
];
/// The stages timed for every action; `layout_paginate` is timed once a document.
const STAGES: [&str; 4] = ["pixel_paint", "dirty_diff", "sixel_encode", "end_to_end"];

// ------------------------------------------------------------------ fixtures

const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;
const A4: &str = r#"<w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#;
/// Articles that fill ten A4 pages.
const ARTICLES_PER_10_PAGES: usize = 32;
const PROSE: [&str; 4] = [
    "공급자는 본 계약에서 정한 사양과 납기에 따라 계약 물품을 제조하여 구매자가 지정한 장소에 인도하여야 하며, 구매자는 인도일로부터 십 영업일 이내에 검수를 완료하고 그 결과를 서면으로 통지한다.",
    "당사자는 본 계약의 체결 및 이행 과정에서 알게 된 상대방의 영업비밀과 기술 정보를 계약 기간은 물론 계약 종료 후 삼 년 동안 제삼자에게 누설하거나 본 계약의 목적 외로 사용하지 아니한다.",
    "천재지변, 전쟁, 법령의 개정 그 밖에 당사자가 통제할 수 없는 사유로 계약상 의무를 이행할 수 없게 된 때에는 그 사유가 지속되는 기간 동안 이행 지체의 책임을 지지 아니하며 지체 없이 상대방에게 알린다.",
    "대금은 매월 말일을 기준으로 정산하여 익월 십 일까지 세금계산서를 발행하고, 구매자는 세금계산서를 받은 날부터 삼십 일 이내에 공급자가 지정한 계좌로 현금 지급한다.",
];
const TITLES: [&str; 6] = [
    "목적",
    "납품 및 검수",
    "대금의 지급",
    "비밀 유지",
    "손해 배상",
    "계약의 해지",
];

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// The blank document with `table_styles` added to its styles and its body replaced by `body`,
/// written as an uncompressed zip: the canvas crate has no access to the package writer.
fn raw_doc(table_styles: &str, body: &str) -> DocxDocument {
    let blank = DocxDocument::create_blank().unwrap();
    let part = |name: &str| blank.read_part_bytes(name).unwrap();
    let styles = String::from_utf8(part("word/styles.xml")).unwrap();
    let styles = styles.replace("</w:styles>", &format!("{table_styles}</w:styles>"));
    let document = format!("{HEAD}<w:document {NS}><w:body>{body}</w:body></w:document>");
    let kept = [
        "[Content_Types].xml",
        "_rels/.rels",
        "word/_rels/document.xml.rels",
    ];
    let mut parts: Vec<(&str, Vec<u8>)> = kept.iter().map(|&name| (name, part(name))).collect();
    parts.push(("word/styles.xml", styles.into_bytes()));
    parts.push(("word/document.xml", document.into_bytes()));

    let (mut zip, mut central) = (Vec::new(), Vec::new());
    for (name, data) in &parts {
        let offset = zip.len() as u32;
        // Version 2.0, no flags, stored, 1980-01-01, then checksum, sizes and name length.
        let mut fields: Vec<u8> = [20u16, 0, 0, 0, 0x21]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        for v in [crc32(data), data.len() as u32, data.len() as u32] {
            fields.extend(v.to_le_bytes());
        }
        fields.extend((name.len() as u16).to_le_bytes());
        fields.extend([0, 0]);
        zip.extend(b"PK\x03\x04");
        zip.extend(&fields);
        zip.extend(name.as_bytes());
        zip.extend(data);
        central.extend(b"PK\x01\x02\x14\x00");
        central.extend(&fields);
        central.extend([0; 10]);
        central.extend(offset.to_le_bytes());
        central.extend(name.as_bytes());
    }
    let (count, directory) = (parts.len() as u16, zip.len() as u32);
    zip.extend(&central);
    zip.extend(b"PK\x05\x06\x00\x00\x00\x00");
    zip.extend([count.to_le_bytes(), count.to_le_bytes()].concat());
    zip.extend((central.len() as u32).to_le_bytes());
    zip.extend(directory.to_le_bytes());
    zip.extend([0, 0]);
    DocxDocument::from_bytes(zip, OpcConfig::default()).unwrap()
}

fn para(props: &str, text: &str) -> String {
    format!(r#"<w:p><w:pPr>{props}</w:pPr><w:r><w:t xml:space="preserve">{text}</w:t></w:r></w:p>"#)
}

/// A `TableGrid` table of four columns: a header row and three rows of terms.
fn terms_table(article: usize) -> String {
    let row = |cells: [String; 4]| {
        let cells = cells.map(|text| {
            format!(
                r#"<w:tc><w:tcPr><w:tcW w:w="2250" w:type="dxa"/></w:tcPr>{}</w:tc>"#,
                para("", &text)
            )
        });
        format!("<w:tr>{}</w:tr>", cells.concat())
    };
    let head = row(["품목", "수량", "단가(원)", "납기"].map(String::from));
    let rows = (1..=3).map(|n| {
        row([
            format!("제어 모듈 {article}-{n}형"),
            format!("{} 대", n * 120),
            format!("{},500,000", article + n),
            format!("발주 후 {} 일", n * 15),
        ])
    });
    format!(
        r#"<w:tbl><w:tblPr><w:tblStyle w:val="TableGrid"/><w:tblW w:w="0" w:type="auto"/><w:tblLook w:val="04A0"/></w:tblPr><w:tblGrid>{}</w:tblGrid>{head}{}</w:tbl>"#,
        r#"<w:gridCol w:w="2250"/>"#.repeat(4),
        rows.collect::<String>()
    )
}

/// A Korean corporate contract of about `target_pages` A4 pages: chapters (`Heading1`), numbered
/// articles (`Heading2`, `제N조`), prose, a list under each article, `TableGrid` tables of four
/// columns, lines with a right tab stop led by dots, a header, a footer of `PAGE` / `NUMPAGES`
/// and a watermark. The same `target_pages` always builds the same bytes.
fn build_korean_corporate_doc(target_pages: usize) -> DocxDocument {
    let edge =
        |side: &str| format!(r#"<w:{side} w:val="single" w:sz="4" w:space="0" w:color="auto"/>"#);
    let grid = format!(
        r#"<w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/><w:tblPr><w:tblBorders>{}</w:tblBorders></w:tblPr></w:style>"#,
        ["top", "left", "bottom", "right", "insideH", "insideV"]
            .map(edge)
            .concat()
    );
    let heading =
        |level: u8, text: &str| para(&format!(r#"<w:pStyle w:val="Heading{level}"/>"#), text);
    // The body, its paragraphs so far (the `/body/p[N]` of the last one) and the list edits.
    let (mut body, mut paras, mut edits) = (String::new(), 0usize, Vec::new());
    let mut push = |body: &mut String, xml: String| {
        body.push_str(&xml);
        paras += 1;
        paras
    };
    push(&mut body, heading(1, "물품 공급 및 용역 제공 기본계약서"));
    for article in 1..=target_pages * ARTICLES_PER_10_PAGES / 10 {
        if article % 6 == 1 {
            let chapter = format!("제{}장 일반 조건 및 이행", article / 6 + 1);
            push(&mut body, heading(1, &chapter));
        }
        let title = format!("제{article}조 ({})", TITLES[article % TITLES.len()]);
        push(&mut body, heading(2, &title));
        for n in 0..2 {
            let text = format!("제{}항 {}", n + 1, PROSE[(article + n) % PROSE.len()]);
            push(&mut body, para(r#"<w:jc w:val="both"/>"#, &text));
        }
        for item in ["납품 일정의 준수", "품질 기준의 충족", "하자 보증의 이행"]
        {
            let at = push(&mut body, para("", &format!("{item} (제{article}조 관련)")));
            edits.push(DocEdit::SetParagraphList {
                path: format!("/body/p[{at}]"),
                list: Some(ListSpec {
                    start_override: None,
                    kind: ListKind::Decimal,
                    level: 0,
                    // One list an article: its numbers start again at 1.
                    num_id: Some(-(article as i32)),
                }),
            });
        }
        if article % 3 == 0 {
            body.push_str(&terms_table(article));
            let tab = r#"<w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9000"/></w:tabs>"#;
            let line = format!(
                r#"<w:p><w:pPr>{tab}</w:pPr><w:r><w:t>별첨 {article}. 납품 명세서</w:t><w:tab/><w:t>{} 부</w:t></w:r></w:p>"#,
                article % 4 + 1
            );
            push(&mut body, line);
        }
    }
    body.push_str(&format!("<w:sectPr>{A4}</w:sectPr>"));

    let story = |kind, text: &str, page_numbers| DocEdit::SetHeaderFooter {
        section_index: None,
        kind,
        slot: HeaderFooterSlot::Default,
        action: HeaderFooterAction::Set {
            text_runs: vec![StyledRunInput {
                text: text.to_string(),
                ..StyledRunInput::default()
            }],
            align: None,
            page_numbers,
        },
    };
    edits.extend([
        story(
            HeaderFooterKind::Header,
            "주식회사 바이트파운드리 · 기본계약서",
            None,
        ),
        story(
            HeaderFooterKind::Footer,
            "",
            Some(PageNumberStyle::PageOfTotal),
        ),
        DocEdit::SetWatermark {
            section_index: None,
            action: WatermarkAction::Set(WatermarkSpec {
                text: "대외비".to_string(),
                ..WatermarkSpec::default()
            }),
        },
    ]);
    let opts = EditOptions {
        author: "tester".to_string(),
        timestamp_utc: None,
        strip_signatures: true,
        force_unprotect: false,
        track_all_changes: false,
    };
    let doc = raw_doc(&grid, &body);
    let (bytes, _) = doc.apply_edits_bytes(&edits, &opts).unwrap();
    DocxDocument::from_bytes(bytes, OpcConfig::default()).unwrap()
}

// ------------------------------------------------------------------ harness

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

fn open(bytes: &[u8]) -> DocxDocument {
    DocxDocument::from_bytes(bytes.to_vec(), OpcConfig::default()).unwrap()
}

/// `layout_paginate`: loads `bytes`, lays the document out and paginates it. Returns the pages,
/// the milliseconds of it all and those of `paginate()` alone.
fn layout_paginate(bytes: &[u8]) -> (usize, f64, f64) {
    let text_w = ViewportTransform::new(VIEWPORT, CELL_PX, false, 0).text_w;
    let started = Instant::now();
    let docx = open(bytes);
    let (mut doc, _) = CanvasDoc::from_docx(FontSystem::new(), &docx, text_w);
    let paging = Instant::now();
    let layout = paginate(&mut doc.fonts, &doc.blocks, &docx, MarkupView::NoMarkup);
    (layout.pages.len(), ms(started), ms(paging))
}

fn press(app: &mut CanvasApp, code: KeyCode, mods: KeyModifiers) {
    app.handle_key(KeyEvent::new(code, mods));
}

fn launch(bytes: &[u8], view: ViewMode) -> CanvasApp {
    let launch = CanvasLaunch {
        path: None,
        author: "tester".to_string(),
        caps: TerminalGraphicsCaps {
            protocol: TerminalImageProtocol::Sixel,
            cell_px: CELL_PX,
            cell_px_exact: true,
        },
        pending_edits: Vec::new(),
        hangul_mode: false,
        dirty: false,
        view_state: None,
    };
    let mut app = CanvasApp::new(open(bytes), launch, VIEWPORT);
    if view == ViewMode::Continuous {
        press(&mut app, KeyCode::Char('v'), ALT);
    }
    assert_eq!(app.view_mode, view);
    app
}

/// Bytes of the Sixel images in `frame`: from the first `ESC P` to the end of the last string
/// terminator.
fn sixel_bytes(frame: &[u8]) -> usize {
    let start = frame.windows(2).position(|w| w == b"\x1bP");
    let end = frame.windows(2).rposition(|w| w == b"\x1b\\");
    start.map_or(0, |start| end.map_or(frame.len(), |end| end + 2) - start)
}

/// How often the syllable 한 is in the document.
fn han(app: &CanvasApp) -> usize {
    let paras = app.doc.para_focuses().into_iter();
    paras
        .map(|at| app.doc.para_at(at).unwrap().text().matches('한').count())
        .sum()
}

/// The keys of the `nth` time `action` is done.
fn act(app: &mut CanvasApp, action: &str, nth: usize) {
    match action {
        "caret_move" => press(app, KeyCode::Right, NONE),
        // 2-beolsik: g, k and s are the jamo of 한.
        "korean_syllable" => "gks"
            .chars()
            .for_each(|ch| press(app, KeyCode::Char(ch), NONE)),
        "scroll" if nth.is_multiple_of(2) => press(app, KeyCode::PageDown, NONE),
        "scroll" => press(app, KeyCode::PageUp, NONE),
        "full_theme_toggle" => press(app, KeyCode::Char('d'), ALT),
        _ => {}
    }
}

/// What one action took: the Sixel bytes of each of its frames and the milliseconds of each of
/// [`STAGES`], the cold frame first.
struct ActionRun {
    action: &'static str,
    bytes: Vec<usize>,
    stages: [Vec<f64>; 4],
}

/// Does every action of [`ACTIONS`] `frames` times. `end_to_end` is the keys and `emit_frame`;
/// with `stages` the frame is then painted, compared and encoded once more, each timed on its
/// own against a copy of what the terminal shows.
fn run_actions(app: &mut CanvasApp, frames: usize, stages: bool) -> Vec<ActionRun> {
    let (mut out, mut sink) = (Vec::new(), Vec::new());
    app.emit_frame(&mut out).unwrap();
    let mut shown = app.paint().to_vec();
    let runs = ACTIONS.map(|action| {
        let mut run = ActionRun {
            action,
            bytes: Vec::new(),
            stages: Default::default(),
        };
        if action == "korean_syllable" {
            press(app, KeyCode::F(2), NONE);
            assert!(app.hangul_mode);
        }
        for nth in 0..frames {
            out.clear();
            let started = Instant::now();
            act(app, action, nth);
            app.emit_frame(&mut out).unwrap();
            run.stages[3].push(ms(started));
            run.bytes.push(sixel_bytes(&out));
            if !stages {
                continue;
            }
            let started = Instant::now();
            let frame = app.paint();
            run.stages[0].push(ms(started));
            let (cur, vt) = (frame.to_vec(), app.vt);
            let started = Instant::now();
            let strip = compute_dirty_sixel_strip(&cur, &shown, vt.band_geom()).unwrap();
            run.stages[1].push(ms(started));
            sink.clear();
            let started = Instant::now();
            if let Some(strip) = strip {
                emit_sixel_strip(&mut sink, &cur, &mut shown, vt.band_geom(), strip).unwrap();
            }
            run.stages[2].push(ms(started));
        }
        if action == "korean_syllable" {
            press(app, KeyCode::F(2), NONE);
        }
        run
    });
    runs.into()
}

/// One frame of [`kitty_bands`]: the canvas rows sent, the bytes written and the milliseconds of
/// `emit_kitty_dirty_bands` (PNG, base64 and the write), then the bytes and milliseconds of the same
/// frame as the single whole-canvas image that was sent before there were bands.
type BandFrame = (u16, usize, f64, usize, f64);

/// Does `action` `frames` times and sends each frame as Kitty bands, the cold frame first.
fn kitty_bands(app: &mut CanvasApp, action: &str, frames: usize) -> Vec<BandFrame> {
    let (mut out, vt) = (Vec::new(), app.vt);
    let mut shown = app.paint().to_vec();
    let frames = (0..frames).map(|nth| {
        match action {
            "single_char_edit" => press(app, KeyCode::Char('x'), NONE),
            _ => act(app, action, nth),
        }
        let cur = app.paint().to_vec();
        out.clear();
        let started = Instant::now();
        let (rows, bytes) =
            emit_kitty_dirty_bands(&mut out, &cur, &mut shown, vt.band_geom()).unwrap();
        let bands_ms = ms(started);
        let started = Instant::now();
        let whole = encode_kitty_band_rgba(
            &cur,
            vt.px_w,
            vt.px_h,
            vt.canvas_cols,
            vt.canvas_rows,
            KITTY_BAND_ID_BASE,
        )
        .unwrap()
        .len();
        (rows, bytes, bands_ms, whole, ms(started))
    });
    frames.collect()
}

/// Median and 95th percentile (nearest rank) of `samples`.
fn median_p95(samples: &[f64]) -> (f64, f64) {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = (sorted.len() * 95).div_ceil(100).max(1);
    (sorted[sorted.len() / 2], sorted[rank - 1])
}

/// `cold / median / p95` of `samples`, whose first is the cold one.
fn cell(samples: &[f64]) -> String {
    let (median, p95) = median_p95(&samples[1..]);
    format!("{:.2} / {median:.2} / {p95:.2}", samples[0])
}

// ------------------------------------------------------------------ tests

#[test]
fn stress_corpus_10p_and_contract_kr_correctness_and_idle_zero_bytes() {
    let corporate = build_korean_corporate_doc(10);
    let mark = corporate.watermark().map(|mark| mark.text.as_str());
    assert_eq!(mark, Some("대외비"));
    let contract = std::fs::read(CONTRACT).unwrap();
    assert!(!open(&contract).blocks().is_empty());

    let check = |name: &str, bytes: &[u8], view: ViewMode| {
        let mut app = launch(bytes, view);
        let before = han(&app);
        // Twice each: the second `Alt+D` repaints the whole canvas on light paper again.
        let runs = run_actions(&mut app, 2, false);
        let sent = |action: &str| {
            let run = runs.iter().find(|run| run.action == action).unwrap();
            (run.bytes[0], run.bytes[1])
        };
        let at = format!("{name} {view:?}");
        assert_eq!(
            sent("idle_frame"),
            (0, 0),
            "{at}: an idle frame sends no pixels"
        );
        assert_eq!(han(&app), before + 2, "{at}: gks composes 한");
        assert!(!app.dark_paper && app.view_mode == view, "{at}");
        let (dark, full) = sent("full_theme_toggle");
        assert!(dark > 0, "{at}: dark paper is painted");
        for action in ["caret_move", "korean_syllable"] {
            let (first, second) = sent(action);
            assert!(
                0 < first.min(second) && first.max(second) < full,
                "{at}: {action} sends {first} and {second} bytes, the whole canvas {full}"
            );
        }
        if name == "corporate" {
            assert!(sent("scroll").0 > 0, "{at}: the pages scroll");
        }
        if let Some((layout, _)) = app.page_view().filter(|_| name == "corporate") {
            let pages = layout.pages.len();
            assert!(pages >= 8, "the 10-page fixture has {pages} pages");
        }
    };
    // Each document in each view on a thread of its own: a debug build paints slowly.
    let (check, corporate, contract) = (&check, corporate.source_bytes(), &contract[..]);
    std::thread::scope(|scope| {
        for view in [ViewMode::Continuous, ViewMode::Paginated] {
            scope.spawn(move || check("corporate", corporate, view));
            scope.spawn(move || check("contract_kr", contract, view));
        }
    });
}

#[test]
#[ignore = "benchmark: cargo test --release --locked --test corpus_stress -- --ignored --nocapture"]
fn stress_corpus_release_benchmark_10_30_50_pages() {
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let mut fixtures: Vec<(String, usize, Vec<u8>)> = [10, 30, 50]
        .iter()
        .map(|&pages| {
            let doc = build_korean_corporate_doc(pages);
            let again = build_korean_corporate_doc(pages);
            assert_eq!(doc.source_bytes(), again.source_bytes());
            let name = format!("corporate_{pages}p");
            (name, pages, doc.source_bytes().to_vec())
        })
        .collect();
    let contract = std::fs::read(CONTRACT).unwrap();
    fixtures.push(("contract_kr.docx".to_string(), 0, contract));

    println!("\n## Corpus stress benchmark\n");
    println!(
        "- os/arch: {}/{} · profile: {profile} · viewport: {}x{} cells · cell_px: {}x{} · warm \
         frames: {WARM}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        VIEWPORT.0,
        VIEWPORT.1,
        CELL_PX.0,
        CELL_PX.1
    );
    println!("- every time is cold / warm median / warm p95, in ms\n");
    println!("| fixture | pages | docx bytes | layout_paginate | paginate() alone |");
    println!("|---|---:|---:|---:|---:|");
    for (name, target, bytes) in &fixtures {
        let runs: Vec<_> = (0..=WARM).map(|_| layout_paginate(bytes)).collect();
        let all: Vec<f64> = runs.iter().map(|run| run.1).collect();
        let paging: Vec<f64> = runs.iter().map(|run| run.2).collect();
        let (pages, size) = (runs[0].0, bytes.len());
        println!(
            "| {name} | {pages} | {size} | {} | {} |",
            cell(&all),
            cell(&paging)
        );
        // Within a fifth of the pages asked for.
        assert!(
            *target == 0 || pages.abs_diff(*target) * 5 <= *target,
            "{name} has {pages} pages"
        );
    }

    println!(
        "\n| fixture | view | action | sixel bytes | {} |",
        STAGES.join(" | ")
    );
    println!("|---|---|---|---:|---:|---:|---:|---:|");
    let mut strips = Vec::new();
    for (name, _, bytes) in &fixtures {
        for view in [ViewMode::Continuous, ViewMode::Paginated] {
            let mut app = launch(bytes, view);
            for run in run_actions(&mut app, WARM + 1, true) {
                let mut sent = run.bytes[1..].to_vec();
                sent.sort_unstable();
                let cells = run.stages.each_ref().map(|samples| cell(samples));
                println!(
                    "| {name} | {view:?} | {} | {} | {} |",
                    run.action,
                    sent[sent.len() / 2],
                    cells.join(" | ")
                );
                if run.action == "idle_frame" {
                    assert!(run.bytes.iter().all(|&bytes| bytes == 0));
                }
                if matches!(run.action, "caret_move" | "korean_syllable") {
                    let encode = median_p95(&run.stages[2][1..]);
                    let total = median_p95(&run.stages[3][1..]);
                    let verdict = if total.0 > STRIP_TARGET_MS {
                        "OVER"
                    } else {
                        "ok"
                    };
                    strips.push(format!(
                        "| {name} | {view:?} | {} | {:.2} / {:.2} | {:.2} / {:.2} | {verdict} |",
                        run.action, encode.0, encode.1, total.0, total.1
                    ));
                }
            }
        }
    }
    println!("\n### Kitty bands: a single-character edit against a full-frame scroll\n");
    println!(
        "| fixture | view | action | rows sent | band bytes | kitty_bands ms | whole-frame bytes \
         | whole-frame ms |"
    );
    println!("|---|---|---|---:|---:|---:|---:|---:|");
    for (name, _, bytes) in &fixtures {
        for view in [ViewMode::Continuous, ViewMode::Paginated] {
            let mut app = launch(bytes, view);
            for action in ["single_char_edit", "scroll"] {
                let mut frames = kitty_bands(&mut app, action, WARM + 1);
                let bands: Vec<f64> = frames.iter().map(|frame| frame.2).collect();
                let whole: Vec<f64> = frames.iter().map(|frame| frame.4).collect();
                frames.sort_unstable_by_key(|frame| frame.1);
                let (rows, sent, _, whole_bytes, _) = frames[frames.len() / 2];
                println!(
                    "| {name} | {view:?} | {action} | {rows} | {sent} | {} | {whole_bytes} | {} |",
                    cell(&bands),
                    cell(&whole)
                );
            }
        }
    }
    println!("\n### Dirty strip against the {STRIP_TARGET_MS} ms target (warm median / p95)\n");
    println!("| fixture | view | action | sixel_encode | end_to_end | end_to_end median |");
    println!("|---|---|---|---:|---:|---|");
    println!("{}", strips.join("\n"));
}
