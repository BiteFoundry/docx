//! One-row ruler. Positions in a snapshot are logical document pixels.
//! F and L are distances from text left, the right indent from text right.
use super::chrome_contract::{CanvasProjection, ChromeHit, RulerUnit};
use bitefoundry_docx::{ParagraphIndent, TabAlign, TabStop};
use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style},
};

#[derive(Debug, Clone)]
pub struct RulerSnapshot {
    pub unit: RulerUnit,
    pub active_tab_align: TabAlign,
    pub page_left_doc_x: f64,
    pub text_left_doc_x: f64,
    pub text_right_doc_x: f64,
    pub page_right_doc_x: f64,
    pub first_line_px: f64,
    pub left_indent_px: f64,
    pub right_indent_px: f64,
    pub tabs: Vec<TabStop>,
    pub is_paginated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulerMarker {
    LeftMargin,
    RightMargin,
    FirstLineIndent,
    HangingIndent,
    LeftIndentBox,
    RightIndent,
    TabStop(usize),
}
use RulerMarker::{
    FirstLineIndent, HangingIndent, LeftIndentBox, LeftMargin, RightIndent, RightMargin,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulerCommit {
    Margins { left_twips: u32, right_twips: u32 },
    Indent(ParagraphIndent),
    Tabs(Vec<TabStop>),
    OpenPageSetup,
}

#[derive(Debug, Clone)]
pub struct RulerDragState {
    start: RulerSnapshot,
    pub marker: RulerMarker,
    grab_px: f64,
    pub inherited: bool,
}

fn twips(x: f64) -> i32 {
    (x * 15.).round() as i32
}

impl RulerSnapshot {
    pub(super) fn step(&self) -> (f64, i32) {
        match self.unit {
            RulerUnit::Cm => (96. / 25.4, 10),
            RulerUnit::Inch => (12., 8),
        }
    }
    fn snap(&self, x: f64, alt: bool) -> f64 {
        let (step, _) = self.step();
        if alt {
            x
        } else {
            (x / step).round() * step
        }
    }
    fn width(&self) -> f64 {
        self.text_right_doc_x - self.text_left_doc_x
    }

    pub fn marker_x(&self, marker: RulerMarker, view: &CanvasProjection) -> f64 {
        let x = match marker {
            LeftMargin => 0.,
            RightMargin => self.width(),
            FirstLineIndent => self.first_line_px,
            HangingIndent | LeftIndentBox => self.left_indent_px,
            RightIndent => self.width() - self.right_indent_px,
            RulerMarker::TabStop(i) => self.tabs[i].pos_twips as f64 / 15.,
        };
        view.screen([self.text_left_doc_x + x, 0.])[0]
    }

    /// Capture the pointer offset too, including when markers share a tick.
    pub fn drag(
        &self,
        marker: RulerMarker,
        x: f64,
        view: &CanvasProjection,
        inherited: bool,
    ) -> RulerDragState {
        RulerDragState {
            start: self.clone(),
            marker,
            grab_px: x - self.marker_x(marker, view),
            inherited,
        }
    }

    pub fn add_tab(&self, view: &CanvasProjection, x: f64, alt: bool) -> RulerCommit {
        let pos = self.snap(view.doc([x, 0.])[0] - self.text_left_doc_x, alt);
        let tab = TabStop {
            pos_twips: twips(pos),
            align: self.active_tab_align,
            leader: Default::default(),
        };
        self.edit_tabs(None, Some(tab), false)
    }

    fn edit_tabs(
        &self,
        index: Option<usize>,
        new: Option<TabStop>,
        inherited: bool,
    ) -> RulerCommit {
        let mut tabs = self.tabs.clone();
        if let Some(i) = index {
            let mut old = tabs.remove(i);
            if inherited {
                old.align = TabAlign::Clear;
                old.leader = Default::default();
                tabs.push(old);
            }
        }
        if let Some(tab) = new {
            tabs.retain(|t| t.pos_twips != tab.pos_twips);
            tabs.push(tab);
        }
        tabs.sort_by_key(|t| t.pos_twips);
        RulerCommit::Tabs(tabs)
    }

    /// Paint and return the exact hit cells. At a shared tick the adjoining
    /// cells carry the other handles, with no change to the drag origin.
    pub fn paint(
        &self,
        buf: &mut Buffer,
        area: Rect,
        view: &CanvasProjection,
        cell_w: f64,
    ) -> RulerHits {
        let mut hits = RulerHits {
            area,
            markers: Vec::new(),
            rows: Vec::new(),
        };
        if area.is_empty() {
            return hits;
        }
        let (step, major) = self.step();
        let width = i32::from(area.width);
        let col = |x: f64| (x / cell_w).floor() as i32;
        let at = |x: f64| col(view.screen([x, 0.])[0]);
        let text = Style::new().fg(Color::DarkGray).bg(Color::White);
        let margin = text.bg(Color::Gray);
        let accent = text.fg(Color::Blue);
        let mut put = |i: i32, label: &str, style| {
            if i >= 0 && i < width {
                buf.set_stringn(
                    area.x + i as u16,
                    area.y,
                    label,
                    (width - i) as usize,
                    style,
                );
            }
        };
        for i in 0..width {
            let x = view.doc([(i as f64 + 0.5) * cell_w, 0.])[0];
            let style = if (self.text_left_doc_x..self.text_right_doc_x).contains(&x) {
                text
            } else if (self.page_left_doc_x..self.page_right_doc_x).contains(&x) {
                margin
            } else {
                text.bg(Color::DarkGray)
            };
            put(i, " ", style);
        }
        let count = (self.width() / step).floor() as i32;
        for k in 0..=count {
            let i = at(self.text_left_doc_x + k as f64 * step);
            if i < 5 {
                continue;
            }
            if k % major == 0 {
                put(i, &(k / major).to_string(), text);
            } else if step * view.scale >= cell_w {
                put(i, if k * 2 % major == 0 { "┊" } else { "·" }, text);
            } else if k * 2 % major == 0 && step * view.scale * major as f64 >= 4. * cell_w {
                put(i, "·", text);
            }
        }
        let align = |a| match a {
            TabAlign::Left => "L",
            TabAlign::Right => "R",
            TabAlign::Center => "C",
            TabAlign::Decimal => ".",
            TabAlign::Clear => "",
        };
        put(
            0,
            match self.unit {
                RulerUnit::Cm => "cm",
                RulerUnit::Inch => "in",
            },
            accent,
        );
        put(2, &format!("[{}]", align(self.active_tab_align)), accent);
        let mut mark = |marker, label: &str| {
            let i = col(self.marker_x(marker, view));
            if !(5..width).contains(&i) {
                return;
            }
            let free =
                |j: &i32| (5..width).contains(j) && !hits.markers.iter().any(|(c, _)| c == j);
            if let Some(j) = [i, i + 1, i - 1, i + 2, i - 2, i + 3]
                .into_iter()
                .find(free)
            {
                put(j, label, accent);
                hits.markers.push((j, marker));
            }
        };
        mark(FirstLineIndent, "▾");
        mark(HangingIndent, "▴");
        mark(LeftIndentBox, "▪");
        mark(RightIndent, "▴");
        mark(LeftMargin, "│");
        mark(RightMargin, "│");
        for (i, t) in self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.align != TabAlign::Clear)
        {
            mark(RulerMarker::TabStop(i), align(t.align));
        }
        hits
    }
}

pub struct RulerHits {
    area: Rect,
    pub markers: Vec<(i32, RulerMarker)>,
    rows: Vec<u16>,
}
impl RulerHits {
    /// Marker targets are local (column, row, marker), independent of marker_x.
    pub fn from_pixel(
        area: Rect,
        markers_with_rows: impl IntoIterator<Item = (i32, u16, RulerMarker)>,
    ) -> Self {
        let (markers, rows) = markers_with_rows
            .into_iter()
            .map(|(x, y, marker)| ((x, marker), y))
            .unzip();
        Self {
            area,
            markers,
            rows,
        }
    }

    pub fn hit(&self, col: u16, row: u16) -> Option<(ChromeHit, Option<RulerMarker>)> {
        if !self.area.contains((col, row).into()) {
            return None;
        }
        let x = col - self.area.x;
        let hit = match x {
            0..2 => ChromeHit::RulerUnitToggle,
            2..5 => ChromeHit::RulerTabAlign,
            _ => ChromeHit::RulerTrack,
        };
        Some((
            hit,
            self.markers
                .iter()
                .enumerate()
                .find(|(i, m)| {
                    m.0 == i32::from(x) && self.rows.get(*i).is_none_or(|&y| y == row - self.area.y)
                })
                .map(|(_, m)| m.1),
        ))
    }
}

impl RulerDragState {
    /// The same snapped coordinate drives the vertical guide and the edit.
    pub fn preview(
        &self,
        view: &CanvasProjection,
        screen_x: f64,
        alt: bool,
        below: bool,
    ) -> (f64, RulerCommit) {
        let s = &self.start;
        let mut x = view.doc([screen_x - self.grab_px, 0.])[0];
        let (left, right) = (s.text_left_doc_x, s.text_right_doc_x);
        let (mut f, mut l, mut r) = (
            s.first_line_px,
            s.left_indent_px,
            s.width() - s.right_indent_px,
        );
        let commit = match self.marker {
            LeftMargin | RightMargin if !s.is_paginated => RulerCommit::OpenPageSetup,
            LeftMargin | RightMargin => {
                let (mut a, mut b) = (left - s.page_left_doc_x, s.page_right_doc_x - right);
                if self.marker == LeftMargin {
                    a = s
                        .snap(x - s.page_left_doc_x, alt)
                        .clamp(0., (right - s.page_left_doc_x - 24.).max(0.));
                    x = s.page_left_doc_x + a;
                } else {
                    b = s
                        .snap(s.page_right_doc_x - x, alt)
                        .clamp(0., (s.page_right_doc_x - left - 24.).max(0.));
                    x = s.page_right_doc_x - b;
                }
                RulerCommit::Margins {
                    left_twips: twips(a) as u32,
                    right_twips: twips(b) as u32,
                }
            }
            RulerMarker::TabStop(i) => {
                let mut tab = s.tabs[i].clone();
                x = left + s.snap(x - left, alt);
                tab.pos_twips = twips(x - left);
                s.edit_tabs(Some(i), (!below).then_some(tab), self.inherited)
            }
            marker => {
                let pos = s.snap(x - left, alt);
                let max = (r - 24.).max(0.);
                x = left
                    + match marker {
                        FirstLineIndent => {
                            f = pos.clamp(0., max);
                            f
                        }
                        HangingIndent => {
                            l = pos.clamp(0., max);
                            l
                        }
                        LeftIndentBox => {
                            let shift = (pos - l).clamp(-f.min(l), (max - f.max(l)).max(0.));
                            f += shift;
                            l += shift;
                            l
                        }
                        RightIndent => {
                            r = pos.clamp((l.max(f) + 24.).min(s.width()), s.width());
                            r
                        }
                        _ => unreachable!(),
                    };
                RulerCommit::Indent(ParagraphIndent {
                    left_twips: Some(twips(l)),
                    right_twips: Some(twips(s.width() - r)),
                    first_line_twips: Some(twips((f - l).max(0.)) as u32),
                    hanging_twips: Some(twips((l - f).max(0.)) as u32),
                })
            }
        };
        (view.screen([x, 0.])[0], commit)
    }
}
