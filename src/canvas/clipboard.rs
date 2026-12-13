//! OS rich HTML/text clipboard (`arboard`) + internal styled `RichClip` + headless OSC 52 fallback.

use std::fmt::Write as _;

use bitefoundry_docx::{StyledRunInput, VertAlign};

use super::layout::normalize_runs;

const MAX_HTML_BYTES: usize = 8 * 1024 * 1024;
const MAX_DEPTH: usize = 256;

fn allowed_link(url: &str) -> bool {
    ["#", "https://", "http://", "mailto:"]
        .iter()
        .any(|prefix| {
            url.get(..prefix.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
        })
        && !url.chars().any(char::is_control)
}
/// Multi-paragraph styled text payload for copy/cut/paste inside Canvas and via OS HTML clipboard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RichClip {
    pub paras: Vec<Vec<StyledRunInput>>,
}

impl RichClip {
    pub fn from_plain(text: &str) -> Self {
        let normalized = text.replace("\r\n", "\n");
        let paras = normalized
            .split('\n')
            .map(|line| {
                if line.is_empty() {
                    Vec::new()
                } else {
                    vec![StyledRunInput {
                        text: line.to_string(),
                        ..StyledRunInput::default()
                    }]
                }
            })
            .collect();
        Self { paras }
    }

    pub fn is_grid(&self) -> bool {
        self.paras.iter().flatten().any(|r| r.text.contains('\t'))
    }
    pub fn grid(&self) -> Vec<Vec<Vec<StyledRunInput>>> {
        self.paras
            .iter()
            .map(|line| {
                let mut cells = vec![vec![]];
                for run in line {
                    for (i, text) in run.text.split('\t').enumerate() {
                        if i > 0 {
                            cells.push(vec![]);
                        }
                        if !text.is_empty() {
                            cells.last_mut().unwrap().push(StyledRunInput {
                                text: text.into(),
                                ..run.clone()
                            });
                        }
                    }
                }
                cells
            })
            .collect()
    }
    pub fn to_plain(&self) -> String {
        self.paras
            .iter()
            .map(|runs| runs.iter().map(|r| r.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn is_empty(&self) -> bool {
        self.paras.is_empty()
            || (self.paras.len() == 1 && self.paras[0].iter().all(|r| r.text.is_empty()))
    }
}

/// Persistent clipboard handle (keeps Linux X11 ownership alive) with headless fallback.
pub struct RichClipboard {
    native: Option<arboard::Clipboard>,
    internal: Option<RichClip>,
}

impl Default for RichClipboard {
    fn default() -> Self {
        Self::new()
    }
}

impl RichClipboard {
    pub fn new() -> Self {
        Self {
            native: arboard::Clipboard::new().ok(),
            internal: None,
        }
    }

    /// Headless clipboard for deterministic tests without touching the host OS clipboard.
    pub fn new_headless() -> Self {
        Self {
            native: None,
            internal: None,
        }
    }

    /// Writes HTML + plain text to the native OS clipboard when available. Returns `Some(plain)`
    /// for OSC 52 ONLY when the native clipboard is unavailable (so native HTML is never clobbered).
    pub fn copy(&mut self, mut clip: RichClip) -> Option<String> {
        for run in clip.paras.iter_mut().flatten() {
            run.hyperlink = run.hyperlink.take().filter(|url| allowed_link(url));
        }
        let plain = clip.to_plain();
        let html = runs_to_html(&clip.paras);
        self.internal = Some(clip);
        if let Some(cb) = &mut self.native {
            if cb.set().html(html, Some(plain.clone())).is_ok() {
                return None;
            }
        }
        Some(plain)
    }

    /// Reads native HTML (unless `plain_only`), then native plain text, falling back to the
    /// in-process styled clip when native clipboard access is unavailable.
    pub(super) fn image_file(&mut self) -> Option<std::path::PathBuf> {
        self.native
            .as_mut()?
            .get()
            .file_list()
            .ok()?
            .into_iter()
            .next()
    }
    pub fn paste(&mut self, plain_only: bool) -> Option<RichClip> {
        if let Some(cb) = &mut self.native {
            let mut had_html = false;
            if !plain_only {
                if let Ok(html) = cb.get().html() {
                    had_html = true;
                    let paras = html_to_runs(&html);
                    if !paras.is_empty() {
                        return Some(RichClip { paras });
                    }
                }
            }
            if let Ok(text) = cb.get_text() {
                if text.len() > MAX_HTML_BYTES {
                    return None;
                }
                if !text.is_empty() {
                    return Some(RichClip::from_plain(&text));
                }
            }
            if had_html {
                return None;
            }
        }
        self.internal.as_ref().map(|clip| {
            if plain_only {
                RichClip::from_plain(&clip.to_plain())
            } else {
                clip.clone()
            }
        })
    }
}

/// `w:highlight` names with their OOXML colours; also the CSS colour names understood on paste.
const HIGHLIGHTS: [(&str, [u8; 3]); 16] = [
    ("yellow", [0xFF, 0xFF, 0x00]),
    ("green", [0x00, 0xFF, 0x00]),
    ("cyan", [0x00, 0xFF, 0xFF]),
    ("magenta", [0xFF, 0x00, 0xFF]),
    ("blue", [0x00, 0x00, 0xFF]),
    ("red", [0xFF, 0x00, 0x00]),
    ("darkBlue", [0x00, 0x00, 0x80]),
    ("darkCyan", [0x00, 0x80, 0x80]),
    ("darkGreen", [0x00, 0x80, 0x00]),
    ("darkMagenta", [0x80, 0x00, 0x80]),
    ("darkRed", [0x80, 0x00, 0x00]),
    ("darkYellow", [0x80, 0x80, 0x00]),
    ("darkGray", [0x80, 0x80, 0x80]),
    ("lightGray", [0xC0, 0xC0, 0xC0]),
    ("black", [0x00, 0x00, 0x00]),
    ("white", [0xFF, 0xFF, 0xFF]),
];

fn escape(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

/// Writes the opening tags of a run's style and returns the matching closing tags.
fn open_tags(run: &StyledRunInput, out: &mut String) -> String {
    let mut close = String::new();
    if let Some(url) = run.hyperlink.as_deref().filter(|url| allowed_link(url)) {
        out.push_str("<a href=\"");
        escape(url, out);
        out.push_str("\">");
        close.insert_str(0, "</a>");
    }
    let mut css = String::new();
    if let Some(color) = run
        .color
        .as_deref()
        .filter(|c| parse_color(&format!("#{c}")).is_some())
    {
        let _ = write!(css, "color:#{color};");
    }
    let highlight = run.highlight.as_deref();
    if let Some((_, [r, g, b])) = HIGHLIGHTS.iter().find(|(name, _)| Some(*name) == highlight) {
        let _ = write!(css, "background-color:#{r:02X}{g:02X}{b:02X};");
    }
    if let Some(font) = &run.font {
        css.push_str("font-family:'");
        for ch in font.chars() {
            match ch {
                '\\' | '\'' => {
                    css.push('\\');
                    css.push(ch);
                }
                ';' | ',' | '\n' | '\r' | '\x0c' => {
                    let _ = write!(css, "\\{:x} ", ch as u32);
                }
                _ => css.push(ch),
            }
        }
        css.push_str("';");
    }
    if let Some(half_pt) = run.font_size_half_pt {
        let _ = write!(css, "font-size:{}pt;", f32::from(half_pt) / 2.0);
    }
    if !css.is_empty() {
        out.push_str("<span style=\"");
        escape(&css, out);
        out.push_str("\">");
        close.insert_str(0, "</span>");
    }
    for (on, tag) in [
        (run.bold, "b"),
        (run.italic, "i"),
        (run.underline, "u"),
        (run.strike, "s"),
        (run.vert_align == Some(VertAlign::Superscript), "sup"),
        (run.vert_align == Some(VertAlign::Subscript), "sub"),
    ] {
        if on {
            let _ = write!(out, "<{tag}>");
            close.insert_str(0, &format!("</{tag}>"));
        }
    }
    close
}

/// Serializes paragraphs of styled runs to UTF-8 HTML.
pub fn runs_to_html(paras: &[Vec<StyledRunInput>]) -> String {
    if !paras.is_empty()
        && paras
            .iter()
            .all(|p| p.iter().any(|r| r.text.contains('\t')))
    {
        let mut html = String::from("<table>");
        for row in (RichClip {
            paras: paras.to_vec(),
        })
        .grid()
        {
            html.push_str("<tr>");
            for cell in row {
                html.push_str("<td>");
                if !cell.is_empty() {
                    html.push_str(&runs_to_html(&[cell]));
                }
                html.push_str("</td>");
            }
            html.push_str("</tr>");
        }
        html.push_str("</table>");
        return html;
    }
    let edge = |ch: Option<&char>| matches!(ch, None | Some(' ' | '\n' | '\t'));
    let mut out = String::new();
    for runs in paras {
        out.push_str("<p>");
        let text: Vec<char> = runs.iter().flat_map(|r| r.text.chars()).collect();
        let mut at = 0;
        for run in runs.iter().filter(|r| !r.text.is_empty()) {
            let close = open_tags(run, &mut out);
            for ch in run.text.chars() {
                match ch {
                    '\n' => out.push_str("<br>"),
                    '\t' => out.push_str("&#9;"),
                    // A space HTML would collapse or trim travels as a non-breaking one.
                    ' ' if at == 0 || edge(text.get(at - 1)) || edge(text.get(at + 1)) => {
                        out.push_str("&nbsp;");
                    }
                    _ => escape(ch.encode_utf8(&mut [0; 4]), &mut out),
                }
                at += 1;
            }
            out.push_str(&close);
        }
        // HTML ignores a line break that ends a block, so an empty or `\n`-ended line needs one more.
        if text.last().is_none_or(|ch| *ch == '\n') {
            out.push_str("<br>");
        }
        out.push_str("</p>");
    }
    out
}

/// Decodes the entity at the start of `s` (which begins with `&`) and its byte length.
fn entity(s: &str) -> Option<(char, usize)> {
    let end = 1 + s.as_bytes()[1..].iter().take(10).position(|&b| b == b';')?;
    let ch = match &s[1..end] {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        name => {
            let num = name.strip_prefix('#')?;
            let code = match num.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16),
                None => num.parse(),
            };
            char::from_u32(code.ok()?)?
        }
    };
    Some((ch, end + 1))
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let (ch, len) = entity(&rest[at..]).unwrap_or(('&', 1));
        out.push(ch);
        rest = &rest[at + len..];
    }
    out + rest
}

/// Value of attribute `want` in the inside of a tag (`a href="..." class=x`).
fn attr(tag: &str, want: &str) -> Option<String> {
    let mut rest = tag.split_once(char::is_whitespace)?.1.trim_start();
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| c == '=' || c.is_whitespace())
            .unwrap_or(rest.len());
        let (name, after) = rest.split_at(end);
        let Some(value) = after.trim_start().strip_prefix('=') else {
            rest = after.trim_start();
            continue;
        };
        let value = value.trim_start();
        let (value, tail) = match value.chars().next() {
            Some(quote @ ('"' | '\'')) => {
                let inner = &value[1..];
                let close = inner.find(quote).unwrap_or(inner.len());
                (&inner[..close], inner.get(close + 1..).unwrap_or(""))
            }
            _ => value.split_at(value.find(char::is_whitespace).unwrap_or(value.len())),
        };
        if name.eq_ignore_ascii_case(want) {
            return Some(unescape(value));
        }
        rest = tail.trim_start();
    }
    None
}

/// Parses `#rgb`, `#rrggbb`, `rgb(r, g, b)`, `rgba(...)` and the highlight colour names.
fn parse_color(value: &str) -> Option<[u8; 3]> {
    if let Some(hex) = value.strip_prefix('#') {
        let hex: String = match hex.len() {
            3 => hex.chars().flat_map(|c| [c, c]).collect(),
            6 => hex.to_string(),
            _ => return None,
        };
        let n = u32::from_str_radix(&hex, 16).ok()?;
        return Some([(n >> 16) as u8, (n >> 8) as u8, n as u8]);
    }
    if let Some(args) = value.strip_prefix("rgb") {
        let nums: Vec<f32> = args
            .split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .filter_map(|n| n.parse().ok())
            .collect();
        // A fully transparent colour is no colour.
        if nums.len() < 3 || nums.get(3) == Some(&0.0) {
            return None;
        }
        return Some([nums[0] as u8, nums[1] as u8, nums[2] as u8]);
    }
    let named = HIGHLIGHTS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(value));
    named.map(|(_, rgb)| *rgb)
}

/// Closest `w:highlight` name; a white background is the page itself, so it is no highlight.
fn nearest_highlight(rgb: [u8; 3]) -> Option<String> {
    let distance = |other: &[u8; 3]| -> i32 {
        (0..3)
            .map(|i| (i32::from(rgb[i]) - i32::from(other[i])).pow(2))
            .sum()
    };
    let (name, _) = HIGHLIGHTS.iter().min_by_key(|(_, color)| distance(color))?;
    (*name != "white").then(|| name.to_string())
}

fn css_family(value: &str) -> String {
    let first = value.split(',').next().unwrap_or("").trim();
    let Some(quote @ ('\'' | '"')) = first.chars().next() else {
        return first.into();
    };
    let mut chars = value[1..].chars().peekable();
    let mut name = String::new();
    while let Some(ch) = chars.next() {
        if ch == quote {
            break;
        }
        if ch != '\\' {
            name.push(ch);
            continue;
        }
        let mut hex = String::new();
        while hex.len() < 6 && chars.peek().is_some_and(char::is_ascii_hexdigit) {
            hex.push(chars.next().unwrap());
        }
        if hex.is_empty() {
            name.extend(chars.next());
        } else {
            chars.next_if(|c| c.is_ascii_whitespace());
            name.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
        }
    }
    name
}

fn apply_css(style: &mut StyledRunInput, css: &str) {
    for decl in css.split(';') {
        let Some((prop, value)) = decl.split_once(':') else {
            continue;
        };
        let value = value.trim();
        let lower = value.to_ascii_lowercase();
        match prop.trim().to_ascii_lowercase().as_str() {
            "font-weight" => {
                style.bold =
                    lower.starts_with("bold") || lower.parse().is_ok_and(|w: u16| w >= 700);
            }
            "font-style" => style.italic = lower == "italic" || lower == "oblique",
            "text-decoration" | "text-decoration-line" => {
                style.underline |= lower.contains("underline");
                style.strike |= lower.contains("line-through");
            }
            "color" => {
                if let Some([r, g, b]) = parse_color(&lower) {
                    style.color = Some(format!("{r:02X}{g:02X}{b:02X}"));
                }
            }
            "background-color" | "background" => {
                if let Some(rgb) = parse_color(&lower) {
                    style.highlight = nearest_highlight(rgb);
                }
            }
            "font-family" => {
                let first = css_family(value);
                let generic = ["serif", "sans-serif", "monospace", "system-ui", "inherit"];
                if !first.is_empty()
                    && !first.starts_with('-')
                    && !generic.contains(&first.as_str())
                {
                    style.font = Some(first);
                }
            }
            "font-size" => {
                let half_pt = match (lower.strip_suffix("pt"), lower.strip_suffix("px")) {
                    (Some(pt), _) => pt.trim().parse::<f32>().ok().map(|pt| pt * 2.0),
                    (_, Some(px)) => px.trim().parse::<f32>().ok().map(|px| px * 1.5),
                    _ => None,
                };
                if let Some(half_pt) = half_pt.filter(|n| n.is_finite() && *n > 0.) {
                    style.font_size_half_pt = Some(half_pt.round().clamp(2., 3276.) as u16);
                }
            }
            _ => {}
        }
    }
}

/// Paragraphs under construction while walking the HTML.
struct HtmlParser {
    paras: Vec<Vec<StyledRunInput>>,
    runs: Vec<StyledRunInput>,
    /// Open elements with the style their content inherits; the first entry is the document.
    stack: Vec<(String, StyledRunInput)>,
    /// A paragraph was started (`<p>`, `<br>`) even if it holds no text yet.
    open: bool,
    /// The paragraph ends in whitespace, so further whitespace collapses away.
    last_ws: bool,
    /// Table cells seen in the current row.
    cells: usize,
    style_bytes: usize,
}

impl HtmlParser {
    // Charge inherited strings before cloning: a large font name can be repeated
    // by every child tag or run in an otherwise small fragment.
    fn inherited(&mut self) -> StyledRunInput {
        let style = &self.stack.last().unwrap().1;
        self.style_bytes += style.font.as_ref().map_or(0, String::len)
            + style.hyperlink.as_ref().map_or(0, String::len);
        style.clone()
    }

    fn push(&mut self, text: String) {
        if !text.is_empty() {
            let style = self.inherited();
            self.runs.push(StyledRunInput { text, ..style });
        }
    }

    fn text(&mut self, raw: &str) {
        let mut out = String::new();
        let mut rest = raw;
        while let Some(ch) = rest.chars().next() {
            let mut len = ch.len_utf8();
            if ch.is_ascii_whitespace() {
                if !self.last_ws {
                    out.push(' ');
                }
                self.last_ws = true;
            } else {
                let decoded = if ch == '&' { entity(rest) } else { None };
                if let Some((_, entity_len)) = decoded {
                    len = entity_len;
                }
                out.push(decoded.map_or(ch, |(ch, _)| ch));
                self.last_ws = false;
            }
            rest = &rest[len..];
        }
        self.push(out);
    }

    fn end_para(&mut self) {
        let mut runs = std::mem::take(&mut self.runs);
        normalize_runs(&mut runs);
        if let Some(last) = runs.last_mut() {
            // The line break closing a block and the space before it are not rendered.
            if last.text.ends_with('\n') {
                last.text.pop();
            }
            if last.text.ends_with(' ') {
                last.text.pop();
            }
            if last.text.is_empty() {
                runs.pop();
            }
        }
        // Word writes an empty paragraph as a lone `&nbsp;`.
        if runs.len() == 1 && runs[0].text == "\u{a0}" {
            runs.clear();
        }
        for run in &mut runs {
            run.text = run.text.replace('\u{a0}', " ");
        }
        self.paras.push(runs);
        self.open = false;
        self.last_ws = true;
        self.cells = 0;
    }

    fn tag(&mut self, tag: &str) {
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| !c.is_whitespace() && *c != '/')
            .collect();
        let name = name.to_ascii_lowercase();
        let in_cell = self
            .stack
            .iter()
            .any(|(open, _)| open == "td" || open == "th");
        let block = matches!(
            name.as_str(),
            "p" | "div" | "li" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
        );
        if name == "tr" || (block && !in_cell) {
            if !self.runs.is_empty() || (closing && self.open) {
                self.end_para();
            }
            self.open = !closing && block && name != "div";
        }
        if closing {
            if let Some(at) = self.stack.iter().rposition(|(open, _)| *open == name) {
                self.stack.truncate(at.max(1));
            }
            return;
        }
        let mut style = self.inherited();
        match name.as_str() {
            "br" => {
                self.push("\n".to_string());
                self.open = true;
                self.last_ws = true;
            }
            "td" | "th" => {
                if self.cells > 0 {
                    self.push("\t".to_string());
                }
                self.cells += 1;
                self.last_ws = true;
            }
            "b" | "strong" => style.bold = true,
            "i" | "em" => style.italic = true,
            "u" => style.underline = true,
            "s" | "del" | "strike" => style.strike = true,
            "sup" => style.vert_align = Some(VertAlign::Superscript),
            "sub" => style.vert_align = Some(VertAlign::Subscript),
            "a" => style.hyperlink = attr(tag, "href").filter(|url| allowed_link(url)),
            _ => {}
        }
        if let Some(css) = attr(tag, "style") {
            apply_css(&mut style, &css);
        }
        let void = matches!(
            name.as_str(),
            "br" | "img" | "meta" | "link" | "hr" | "input" | "col" | "wbr"
        );
        if !void && !tag.ends_with('/') && !name.starts_with(['!', '?']) {
            self.stack.push((name, style));
        }
    }
}

/// Parses bounded UTF-8 HTML fragments/documents into paragraphs of styled runs.
pub fn html_to_runs(html: &str) -> Vec<Vec<StyledRunInput>> {
    if html.len() > MAX_HTML_BYTES {
        return Vec::new();
    }
    let html = match html.split_once("<!--StartFragment-->") {
        Some((_, rest)) => rest
            .split_once("<!--EndFragment-->")
            .map_or(rest, |(frag, _)| frag),
        None => html,
    };
    let lower = html.to_ascii_lowercase();
    let mut parser = HtmlParser {
        paras: Vec::new(),
        runs: Vec::new(),
        stack: vec![(String::new(), StyledRunInput::default())],
        open: false,
        last_ws: true,
        cells: 0,
        style_bytes: 0,
    };
    let mut pos = 0;
    while pos < html.len() {
        let lt = html[pos..].find('<').map_or(html.len(), |at| pos + at);
        parser.text(&html[pos..lt]);
        if parser.style_bytes > MAX_HTML_BYTES {
            return Vec::new();
        }
        if lt == html.len() {
            break;
        }
        if html[lt..].starts_with("<!--") {
            pos = html[lt..].find("-->").map_or(html.len(), |at| lt + at + 3);
            continue;
        }
        let gt = html[lt..].find('>').map_or(html.len(), |at| lt + at);
        pos = (gt + 1).min(html.len());
        let skipped = ["head", "style", "script", "title"]
            .into_iter()
            .find(|name| {
                let rest = &lower[lt + 1..gt];
                rest.strip_prefix(name)
                    .is_some_and(|after| !after.starts_with(|c: char| c.is_ascii_alphanumeric()))
            });
        if let Some(name) = skipped {
            let end = lower[pos..].find(&format!("</{name}")).map(|at| pos + at);
            let end = end.and_then(|at| lower[at..].find('>').map(|gt| at + gt + 1));
            pos = end.unwrap_or(html.len());
            continue;
        }
        parser.tag(&html[lt + 1..gt]);
        if parser.stack.len() > MAX_DEPTH + 1 || parser.style_bytes > MAX_HTML_BYTES {
            return Vec::new();
        }
    }
    if parser.open || !parser.runs.is_empty() {
        parser.end_para();
    }
    let blank = |run: &StyledRunInput| run.text.trim().is_empty();
    if parser.paras.iter().flatten().all(blank) {
        return Vec::new();
    }
    parser.paras
}
