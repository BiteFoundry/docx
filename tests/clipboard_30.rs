//! v0.3.0 rich clipboard: HTML round-trip, real-world paste samples and the headless fallback.

use bitefoundry_docx::{StyledRunInput, VertAlign};
use docx_cli::canvas::clipboard::{html_to_runs, runs_to_html, RichClip, RichClipboard};

fn run(text: &str) -> StyledRunInput {
    StyledRunInput {
        text: text.to_string(),
        ..StyledRunInput::default()
    }
}

fn styled_paras() -> Vec<Vec<StyledRunInput>> {
    vec![
        vec![
            run("안녕하세요, "),
            StyledRunInput {
                bold: true,
                ..run("굵게 bold")
            },
            StyledRunInput {
                italic: true,
                underline: true,
                ..run(" 기울임 & <밑줄>")
            },
            StyledRunInput {
                strike: true,
                ..run("취소선 \"strike\"")
            },
            StyledRunInput {
                vert_align: Some(VertAlign::Superscript),
                ..run("위")
            },
            StyledRunInput {
                vert_align: Some(VertAlign::Subscript),
                ..run("아래")
            },
        ],
        Vec::new(),
        vec![
            StyledRunInput {
                font: Some("맑은 고딕".to_string()),
                font_size_half_pt: Some(21),
                color: Some("1F4E79".to_string()),
                highlight: Some("yellow".to_string()),
                ..run("  글꼴  크기\n색 \t강조 ")
            },
            StyledRunInput {
                hyperlink: Some("https://example.com/?a=1&b=\"한\"".to_string()),
                underline: true,
                color: Some("0000FF".to_string()),
                ..run("링크 link")
            },
            StyledRunInput {
                highlight: Some("darkCyan".to_string()),
                ..run("끝\n")
            },
        ],
    ]
}

#[test]
fn styled_korean_and_english_paragraphs_round_trip_through_html() {
    let paras = styled_paras();
    let html = runs_to_html(&paras);
    assert_eq!(html_to_runs(&html), paras, "{html}");
}

#[test]
fn html_output_uses_the_bounded_vocabulary_and_escapes_text_and_urls() {
    let html = runs_to_html(&[vec![
        StyledRunInput {
            bold: true,
            italic: true,
            ..run("a<b>&\"c\"\nd")
        },
        StyledRunInput {
            hyperlink: Some("https://x.test/?q=\"1\"&r=<2>".to_string()),
            font: Some("Arial".to_string()),
            font_size_half_pt: Some(24),
            color: Some("FF0000".to_string()),
            highlight: Some("green".to_string()),
            ..run("link")
        },
    ]]);
    assert_eq!(
        html,
        "<p><b><i>a&lt;b&gt;&amp;&quot;c&quot;<br>d</i></b>\
         <a href=\"https://x.test/?q=&quot;1&quot;&amp;r=&lt;2&gt;\">\
         <span style=\"color:#FF0000;background-color:#00FF00;font-family:'Arial';font-size:12pt;\">\
         link</span></a></p>"
    );
}

#[test]
fn word_cf_html_fragment_keeps_hangul_and_styles() {
    let html = "Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:0000001200\r\n\
        StartFragment:0000000600\r\nEndFragment:0000001160\r\n\
        <html xmlns:o=\"urn:schemas-microsoft-com:office:office\">\r\n<head>\r\n\
        <meta http-equiv=Content-Type content=\"text/html; charset=windows-1252\">\r\n\
        <meta charset=windows-1252>\r\n\
        <style>\r\n<!--\r\n p.MsoNormal {margin:0cm; font-size:10.0pt;}\r\n-->\r\n</style>\r\n\
        </head>\r\n<body lang=KO>\r\n<!--StartFragment-->\r\n\
        <p class=MsoNormal><b><span lang=KO style='font-size:14.0pt;\r\n\
        font-family:\"맑은 고딕\";color:red'>회의록 제목</span></b><span\r\n\
        style='background:yellow;mso-highlight:yellow'> 본문 &amp; text</span><o:p></o:p></p>\r\n\
        <p class=MsoNormal><o:p>&nbsp;</o:p></p>\r\n\
        <p class=MsoNormal><a href=\"https://example.com/doc?id=1&amp;v=2\"><span\r\n\
        style='color:#0563C1;text-decoration:underline'>링크</span></a></p>\r\n\
        <!--EndFragment-->\r\n</body>\r\n</html>";
    assert_eq!(
        html_to_runs(html),
        vec![
            vec![
                StyledRunInput {
                    bold: true,
                    font: Some("맑은 고딕".to_string()),
                    font_size_half_pt: Some(28),
                    color: Some("FF0000".to_string()),
                    ..run("회의록 제목")
                },
                StyledRunInput {
                    highlight: Some("yellow".to_string()),
                    ..run(" 본문 & text")
                },
            ],
            Vec::new(),
            vec![StyledRunInput {
                hyperlink: Some("https://example.com/doc?id=1&v=2".to_string()),
                color: Some("0563C1".to_string()),
                underline: true,
                ..run("링크")
            }],
        ]
    );
}

#[test]
fn macos_full_document_drops_head_style_and_script() {
    let html = "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.01//EN\">\n<html>\n<head>\n\
        <meta http-equiv=\"Content-Type\" content=\"text/html; charset=utf-8\">\n\
        <title>제목 없음</title>\n<style type=\"text/css\">\n\
        p.p1 {margin: 0.0px; font: 12.0px 'Helvetica Neue'}\n</style>\n</head>\n<body>\n\
        <p class=\"p1\">Hello <b>굵은</b> 세계</p>\n\
        <p class=\"p1\"><i>second</i><br>\nline</p>\n\
        <script>document.write(\"<p>no</p>\");</script>\n</body>\n</html>\n";
    assert_eq!(
        html_to_runs(html),
        vec![
            vec![
                run("Hello "),
                StyledRunInput {
                    bold: true,
                    ..run("굵은")
                },
                run(" 세계"),
            ],
            vec![
                StyledRunInput {
                    italic: true,
                    ..run("second")
                },
                run("\nline"),
            ],
        ]
    );
}

#[test]
fn chrome_and_teams_inline_css_and_tables() {
    let html = "<meta charset='utf-8'><span style=\"font-weight: 700; color: rgb(31, 78, 121); \
        background-color: rgb(255, 255, 255); font-family: &quot;Segoe UI&quot;, sans-serif; \
        font-size: 16px; font-style: italic; text-decoration: underline line-through;\">\
        팀즈 Teams</span>\
        <table><tbody>\n<tr><td>A</td><td>B</td></tr>\n\
        <tr><th><p>가</p></th><th><p>나</p></th></tr>\n</tbody></table>";
    assert_eq!(
        html_to_runs(html),
        vec![
            vec![StyledRunInput {
                bold: true,
                italic: true,
                underline: true,
                strike: true,
                color: Some("1F4E79".to_string()),
                font: Some("Segoe UI".to_string()),
                font_size_half_pt: Some(24),
                ..run("팀즈 Teams")
            }],
            vec![run("A\tB")],
            vec![run("가\t나")],
        ]
    );
}

#[test]
fn blocks_entities_and_css_variants() {
    let html = "<h1>제목</h1><div>&lt;a&gt; &#54620;&#xAE00; &apos;q&apos; &unknown;</div>\
        <ul><li><p>하나</p></li><li>둘</li></ul>\
        <b style=\"font-weight:normal\"><span style=\"font-weight:400\">plain</span>\
        <strong>S</strong><em>E</em><del>D</del>\
        <span style=\"background-color:#fefa10;color:#abc\">near</span></b>";
    assert_eq!(
        html_to_runs(html),
        vec![
            vec![run("제목")],
            vec![run("<a> 한글 'q' &unknown;")],
            vec![run("하나")],
            vec![run("둘")],
            vec![
                run("plain"),
                StyledRunInput {
                    bold: true,
                    ..run("S")
                },
                StyledRunInput {
                    italic: true,
                    ..run("E")
                },
                StyledRunInput {
                    strike: true,
                    ..run("D")
                },
                StyledRunInput {
                    highlight: Some("yellow".to_string()),
                    color: Some("AABBCC".to_string()),
                    ..run("near")
                },
            ],
        ]
    );
}

#[test]
fn html_without_visible_text_is_empty() {
    assert!(html_to_runs("").is_empty());
    let html =
        "<html><head><title>x</title><style>p{}</style></head><body> <p> </p><!-- c --></body></html>";
    assert!(html_to_runs(html).is_empty());
}

#[test]
fn headless_copy_returns_plain_text_for_osc52_and_pastes_rich_or_plain() {
    let clip = RichClip {
        paras: styled_paras(),
    };
    let plain = clip.to_plain();
    let mut clipboard = RichClipboard::new_headless();
    assert_eq!(clipboard.paste(false), None);

    assert_eq!(clipboard.copy(clip.clone()), Some(plain.clone()));
    assert_eq!(clipboard.paste(false), Some(clip));

    let stripped = clipboard.paste(true).expect("plain paste");
    assert_eq!(stripped.to_plain(), plain);
    assert!(stripped.paras.iter().flatten().all(|r| *r == run(&r.text)));
}
