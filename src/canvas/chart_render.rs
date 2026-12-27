//! The six 2D chart kinds as vector shapes and text, laid out once in 96 dpi px and painted alike
//! on the canvas, on printed pages and in a PDF.

use bitefoundry_docx::{ChartDetails, ChartKind, ChartPlot, ChartPlotSeries};
use cosmic_text::FontSystem;
use tiny_skia::{
    FillRule, Paint, Path, PathBuilder, PathSegment, PixmapMut, Rect, Stroke, Transform,
};

use super::math_layout::{shape, MathBox, MathDraw};

/// The accent colours a chart with no colours of its own takes from the default theme.
const PALETTE: [[u8; 3]; 6] = [
    [0x44, 0x72, 0xC4],
    [0xED, 0x7D, 0x31],
    [0xA5, 0xA5, 0xA5],
    [0xFF, 0xC0, 0x00],
    [0x5B, 0x9B, 0xD5],
    [0x70, 0xAD, 0x47],
];
const GRID: [u8; 3] = [0xD9, 0xD9, 0xD9];
const AXIS: [u8; 3] = [0x8C, 0x8C, 0x8C];
const WHITE: [u8; 3] = [0xFF; 3];
const PAD: f32 = 8.;

#[derive(Debug, Clone, PartialEq)]
pub struct ChartShape {
    pub path: Path,
    pub color: [u8; 3],
    /// Width of the line along the path; without one the path is filled.
    pub stroke_px: Option<f32>,
}

/// A chart laid out in a box of its own: its shapes, then its text over them, with offsets from
/// the top-left corner of the box.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChartFigure {
    pub shapes: Vec<ChartShape>,
    pub text: MathBox,
}

#[derive(Clone, Copy)]
struct Area {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

/// Which point of a label stands at its position.
#[derive(Clone, Copy)]
enum At {
    Left,
    Center,
    Right,
}

/// A linear scale and its ticks.
struct Scale {
    low: f64,
    high: f64,
    step: f64,
    percent: bool,
}

impl Scale {
    fn of(values: impl Iterator<Item = f64>, from_zero: bool, percent: bool) -> Self {
        let bounds = values.fold(None, |b: Option<(f64, f64)>, v| {
            Some(b.map_or((v, v), |(lo, hi)| (lo.min(v), hi.max(v))))
        });
        let (mut low, mut high) = bounds.unwrap_or((0., 1.));
        // Far from zero, a small spread shows better without it.
        if from_zero || high - low > high.abs().max(low.abs()) / 6. || high == low {
            (low, high) = (low.min(0.), high.max(0.));
        }
        if high == low {
            high = low + 1.;
        }
        let rough = high / 5. - low / 5.;
        let unit = 10f64.powf(rough.log10().floor());
        let steps = [1., 2., 5., 10.].map(|n| n * unit);
        let step = steps.into_iter().find(|s| *s >= rough * 0.999);
        let step = step.unwrap_or(rough);
        Self {
            low: (low / step).floor() * step,
            high: (high / step).ceil() * step,
            step,
            percent,
        }
    }

    fn part(&self, value: f64) -> f32 {
        ((value / 2. - self.low / 2.) / (self.high / 2. - self.low / 2.)) as f32
    }

    fn ticks(&self) -> Vec<(f64, String)> {
        let count = ((self.high / self.step - self.low / self.step).round() as usize).min(20);
        let digits = (-self.step.log10().floor()).clamp(0., 12.) as usize;
        let ticks = (0..=count).map(|i| {
            let value = self.low + i as f64 * self.step;
            let text = match (self.percent, value.abs() >= 1e15 || self.step < 1e-9) {
                (true, _) => format!("{value:.0}%"),
                (_, true) => format!("{value:.2e}"),
                _ => format!("{:.digits$}", value + 0.),
            };
            (value, text)
        });
        ticks.collect()
    }
}

/// A value next to its point.
fn number(value: f64) -> String {
    match value.abs() {
        a if a >= 1e15 || (a > 0. && a < 1e-6) => format!("{value:.3e}"),
        _ => ((value * 1e6).round() / 1e6).to_string(),
    }
}

/// Where the mark of each point of each series starts and ends on the value axis.
type Spans = Vec<Vec<Option<(f64, f64)>>>;

fn spans(kind: ChartKind, plot: &ChartPlot) -> Spans {
    let finite = |v: &Option<f64>| v.filter(|v| v.is_finite());
    let grouping = plot.grouping.as_deref().unwrap_or_default();
    let percent = grouping == "percentStacked";
    if kind == ChartKind::Scatter || !(percent || grouping == "stacked") {
        let own = |s: &ChartPlotSeries| {
            let span = |v| finite(v).map(|v| (0., v));
            s.values.iter().map(span).collect()
        };
        return plot.series.iter().map(own).collect();
    }
    let count = plot
        .series
        .iter()
        .map(|s| s.values.len())
        .max()
        .unwrap_or(0);
    let mut totals = vec![0.; count];
    for s in &plot.series {
        for (total, v) in totals.iter_mut().zip(&s.values) {
            *total += finite(v).unwrap_or(0.).abs();
        }
    }
    // Bars below zero stack on their own side of the axis.
    let mut tops = vec![[0f64; 2]; count];
    let stacked = |s: &ChartPlotSeries| {
        let point = |(i, v): (usize, &Option<f64>)| {
            let v = finite(v)?;
            let v = match percent {
                true if totals[i] > 0. => v / totals[i] * 100.,
                _ => v,
            };
            let bars = matches!(kind, ChartKind::Bar | ChartKind::Col);
            let top = &mut tops[i][usize::from(bars && v < 0.)];
            let from = *top;
            *top += v;
            Some((from, *top))
        };
        s.values.iter().enumerate().map(point).collect()
    };
    plot.series.iter().map(stacked).collect()
}

struct Sketch<'a> {
    fonts: &'a mut FontSystem,
    out: ChartFigure,
    /// Size of the labels.
    px: f32,
}

impl Sketch<'_> {
    fn push(&mut self, path: Option<Path>, color: [u8; 3], stroke_px: Option<f32>) {
        self.out.shapes.extend(path.map(|path| ChartShape {
            path,
            color,
            stroke_px,
        }));
    }

    fn rect(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), color: [u8; 3]) {
        let rect = Rect::from_ltrb(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
        self.push(rect.map(PathBuilder::from_rect), color, None);
    }

    fn line(&mut self, from: (f32, f32), to: (f32, f32), color: [u8; 3]) {
        let mut path = PathBuilder::new();
        path.move_to(from.0, from.1);
        path.line_to(to.0, to.1);
        self.push(path.finish(), color, Some(1.));
    }

    fn dot(&mut self, (x, y): (f32, f32), radius: f32, color: [u8; 3]) {
        self.push(PathBuilder::from_circle(x, y, radius), color, None);
    }

    fn width(&mut self, text: &str, px: f32) -> f32 {
        let buffer = shape(self.fonts, text, px);
        let lines = buffer.layout_runs().map(|run| run.line_w);
        lines.fold(0., f32::max)
    }

    fn widest<'t>(&mut self, texts: impl IntoIterator<Item = &'t str>) -> f32 {
        let px = self.px;
        let widths = texts.into_iter().map(|t| self.width(t, px));
        widths.fold(0., f32::max)
    }

    /// Writes `text` centred on the height `y`, cut to `room` px.
    fn label(&mut self, text: &str, px: f32, (x, y): (f32, f32), at: At, room: f32) {
        let mut text = text.replace(['\r', '\n'], " ");
        let mut width = self.width(&text, px);
        if width > room {
            let kept = |end: usize| text[..end].trim_end_matches(['…', ' ']);
            let ends: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
            let fit = ends.partition_point(|&end| {
                let cut = format!("{}…", kept(end));
                self.width(&cut, px) <= room
            });
            let kept = fit.checked_sub(1).map_or("", |last| kept(ends[last]));
            if kept.is_empty() {
                return;
            }
            text = format!("{kept}…");
            width = self.width(&text, px);
        }
        let x = match at {
            At::Left => x,
            At::Center => x - width / 2.,
            At::Right => x - width,
        };
        self.out.text.items.push(MathDraw::Text {
            x,
            y_baseline: y + px * 0.35,
            font_size_px: px,
            text,
        });
    }

    /// The key to the colours, on the side `position` of `area`, which shrinks by it.
    fn legend(&mut self, position: &str, entries: &[String], area: &mut Area) {
        let (row, swatch, px) = (self.px * 1.5, self.px * 0.7, self.px);
        let key = |sketch: &mut Self, i: usize, (x, y): (f32, f32), room: f32| {
            let half = swatch / 2.;
            let color = PALETTE[i % PALETTE.len()];
            sketch.rect((x, y - half), (x + swatch, y + half), color);
            sketch.label(&entries[i], px, (x + swatch * 1.6, y), At::Left, room);
        };
        let across = area.right - area.left;
        if matches!(position, "t" | "b") {
            let mut rows: Vec<Vec<(usize, f32)>> = vec![vec![]];
            let mut used = 0.;
            for (i, entry) in entries.iter().enumerate() {
                let w = (self.width(entry, px) + swatch * 1.6 + px).min(across);
                if used + w > across && used > 0. {
                    rows.push(vec![]);
                    used = 0.;
                }
                used += w;
                rows.last_mut().unwrap().push((i, w));
            }
            let fits = ((area.bottom - area.top) * 0.35 / row).floor().max(1.);
            rows.truncate(fits as usize);
            let height = rows.len() as f32 * row;
            let mut y = match position {
                "t" => area.top,
                _ => area.bottom - height,
            } + row / 2.;
            for entries in rows {
                let total: f32 = entries.iter().map(|e| e.1).sum();
                let mut x = area.left + (across - total) / 2.;
                for (i, w) in entries {
                    key(self, i, (x, y), w - swatch * 1.6);
                    x += w;
                }
                y += row;
            }
            match position {
                "t" => area.top += height + PAD / 2.,
                _ => area.bottom -= height + PAD / 2.,
            }
            return;
        }
        let text = self.widest(entries.iter().map(String::as_str));
        let width = (text + swatch * 1.6 + 1.).min(across * 0.35);
        let x = match position {
            "l" => area.left,
            _ => area.right - width,
        };
        let shown = (((area.bottom - area.top) / row) as usize).min(entries.len());
        let top = (area.top + area.bottom - shown as f32 * row) / 2.;
        for i in 0..shown {
            let y = top + (i as f32 + 0.5) * row;
            key(self, i, (x, y), width - swatch * 1.6);
        }
        match position {
            "l" => area.left += width + PAD,
            _ => area.right -= width + PAD,
        }
    }

    fn pie(&mut self, series: &ChartPlotSeries, area: Area) {
        let value = |v: &Option<f64>| v.filter(|v| v.is_finite()).unwrap_or(0.).abs();
        let total: f64 = series.values.iter().map(value).sum();
        let (cx, cy) = ((area.left + area.right) / 2., (area.top + area.bottom) / 2.);
        let room = if series.data_labels {
            self.px * 1.6
        } else {
            0.
        };
        let r = (area.right - area.left).min(area.bottom - area.top) / 2. - room;
        if total <= 0. || r <= 0. {
            return;
        }
        let at = |angle: f64, r: f32| (cx + r * angle.sin() as f32, cy - r * angle.cos() as f32);
        let mut from = 0f64;
        for (i, v) in series.values.iter().enumerate() {
            let sweep = value(v) / total * std::f64::consts::TAU;
            if sweep == 0. {
                continue;
            }
            let mut path = PathBuilder::new();
            path.move_to(cx, cy);
            let start = at(from, r);
            path.line_to(start.0, start.1);
            // A cubic curve follows a quarter of a circle closely.
            let parts = (sweep / std::f64::consts::FRAC_PI_2).ceil() as usize;
            let turn = sweep / parts as f64;
            let k = (4. / 3. * (turn / 4.).tan()) as f32 * r;
            for part in 0..parts {
                let (a, b) = (from + turn * part as f64, from + turn * (part + 1) as f64);
                let ((x0, y0), (x1, y1)) = (at(a, r), at(b, r));
                let (da, db) = (
                    (a.cos() as f32, a.sin() as f32),
                    (b.cos() as f32, b.sin() as f32),
                );
                path.cubic_to(
                    x0 + k * da.0,
                    y0 + k * da.1,
                    x1 - k * db.0,
                    y1 - k * db.1,
                    x1,
                    y1,
                );
            }
            path.close();
            let path = path.finish();
            self.push(path.clone(), PALETTE[i % PALETTE.len()], None);
            self.push(path, WHITE, Some(1.));
            if let Some(v) = v.filter(|_| series.data_labels) {
                let spot = at(from + sweep / 2., r + self.px * 0.9);
                self.label(&number(v), self.px, spot, At::Center, f32::MAX);
            }
            from += sweep;
        }
    }

    /// The plots that share a pair of axes. The value axis runs across for horizontal bars.
    fn axes(&mut self, chart: &ChartDetails, plots: &[(ChartKind, &ChartPlot)], mut area: Area) {
        let px = self.px;
        let across = plots[0].0 == ChartKind::Bar;
        let scatter = plots[0].0 == ChartKind::Scatter;
        let spans: Vec<Spans> = plots
            .iter()
            .map(|(kind, plot)| spans(*kind, plot))
            .collect();
        let ends = spans.iter().flatten().flatten().flatten();
        let ends = ends.flat_map(|(a, b)| [*a, *b]);
        let lines = |kind| matches!(kind, ChartKind::Line | ChartKind::Scatter);
        let plain = plots.iter().all(|(kind, _)| lines(*kind));
        let percent = plots
            .iter()
            .all(|(_, p)| p.grouping.as_deref() == Some("percentStacked"));
        let values = match plain && !percent {
            true => Scale::of(
                spans.iter().flatten().flatten().flatten().map(|s| s.1),
                false,
                false,
            ),
            false => Scale::of(ends, true, percent),
        };

        let series = || plots.iter().flat_map(|(_, plot)| &plot.series);
        let x_of = |s: &ChartPlotSeries, i: usize| match s.x_values.get(i) {
            Some(x) => x.filter(|x| x.is_finite()),
            None => Some(i as f64 + 1.),
        };
        let xs = scatter.then(|| {
            let xs = series().flat_map(|s| (0..s.values.len()).filter_map(|i| x_of(s, i)));
            Scale::of(xs, false, false)
        });
        let count = series().map(|s| s.values.len().max(s.categories.len()));
        let count = count.max().unwrap_or(0).max(1);
        let named = series().map(|s| &s.categories).find(|c| !c.is_empty());
        let categories: Vec<String> = (0..count)
            .map(|i| match named {
                Some(names) => names.get(i).cloned().unwrap_or_default(),
                None => (i + 1).to_string(),
            })
            .collect();

        // Titles of the axes: the one beside the plot stands above it, to read level.
        let (below, beside) = match across {
            true => (&chart.y_axis_title, &chart.x_axis_title),
            false => (&chart.x_axis_title, &chart.y_axis_title),
        };
        let row = px * 1.5;
        let room = area.right - area.left;
        if let Some(title) = beside.as_deref().filter(|t| !t.is_empty()) {
            self.label(title, px, (area.left, area.top + px / 2.), At::Left, room);
            area.top += row;
        }
        if let Some(title) = below.as_deref().filter(|t| !t.is_empty()) {
            let at = ((area.left + area.right) / 2., area.bottom - px / 2.);
            self.label(title, px, at, At::Center, room);
            area.bottom -= row;
        }
        let ticks = values.ticks();
        let side = match across {
            true => self.widest(categories.iter().map(String::as_str)),
            false => self.widest(ticks.iter().map(|t| t.1.as_str())),
        };
        let side = side.min(room * 0.35);
        area.left += side + px * 0.6;
        area.bottom -= row;
        area.top += px * 0.6;
        area.right -= px;
        let (w, h) = (area.right - area.left, area.bottom - area.top);
        if w <= 1. || h <= 1. {
            return;
        }
        // From the part of the way along the category and the value axis to a point.
        let point = |along: f32, value: f32| match across {
            true => (area.left + value * w, area.bottom - along * h),
            false => (area.left + along * w, area.bottom - value * h),
        };

        let last = ticks.last().map(|t| t.1.clone()).unwrap_or_default();
        let every = |need: f32, slot: f32| (need / slot.max(0.01)).ceil().max(1.) as usize;
        let need = if across {
            self.width(&last, px) + px
        } else {
            row
        };
        let skip = every(need, if across { w } else { h } / ticks.len() as f32);
        for (value, text) in ticks.iter().step_by(skip) {
            let part = values.part(*value);
            self.line(point(0., part), point(1., part), GRID);
            let (x, y) = point(0., part);
            match across {
                true => self.label(text, px, (x, y + row / 2.), At::Center, f32::MAX),
                false => self.label(text, px, (x - px * 0.4, y), At::Right, side),
            }
        }
        let slot = 1. / count as f32;
        if let Some(xs) = &xs {
            let ticks = xs.ticks();
            let need = self.widest(ticks.iter().map(|t| t.1.as_str())) + px;
            let skip = every(need, w / ticks.len() as f32);
            for (value, text) in ticks.iter().step_by(skip) {
                let (x, y) = point(xs.part(*value), 0.);
                self.line((x, y), (x, area.top), GRID);
                self.label(text, px, (x, y + row / 2.), At::Center, f32::MAX);
            }
        } else {
            let need = match across {
                true => row,
                false => {
                    self.widest(categories.iter().map(String::as_str))
                        .min(px * 8.)
                        + px / 2.
                }
            };
            let size = slot * if across { h } else { w };
            let skip = every(need, size);
            for (i, text) in categories.iter().enumerate().step_by(skip) {
                let (x, y) = point((i as f32 + 0.5) * slot, 0.);
                match across {
                    true => self.label(text, px, (x - px * 0.4, y), At::Right, side),
                    false => {
                        let room = size * skip as f32 - px / 4.;
                        self.label(text, px, (x, y + row / 2.), At::Center, room);
                    }
                }
            }
        }

        let zero = values.part(0f64.clamp(values.low, values.high));
        let mut nth = 0;
        for ((kind, plot), spans) in plots.iter().zip(&spans) {
            let stacked = matches!(plot.grouping.as_deref(), Some("stacked" | "percentStacked"));
            let bars = if stacked { 1 } else { plot.series.len() };
            let bar = slot / (bars as f32 + 1.5);
            for (s, (series, spans)) in plot.series.iter().zip(spans).enumerate() {
                let color = PALETTE[nth % PALETTE.len()];
                nth += 1;
                let middle = |i: usize| (i as f32 + 0.5) * slot;
                let mut labels = Vec::new();
                match kind {
                    ChartKind::Bar | ChartKind::Col => {
                        let place = if stacked { 0 } else { s };
                        for (i, span) in spans.iter().enumerate() {
                            let Some((from, to)) = *span else { continue };
                            let start = (i as f32) * slot + (place as f32 + 0.75) * bar;
                            let (from, to) = (values.part(from), values.part(to));
                            self.rect(point(start, from), point(start + bar, to), color);
                            let (x, y) = point(start + bar / 2., to);
                            let end = point(start + bar / 2., (from + to) / 2.);
                            let out = if to < from { -1. } else { 1. };
                            labels.push(match (stacked, across) {
                                (true, _) => (i, end, At::Center),
                                (_, true) if to < from => (i, (x - px / 3., y), At::Right),
                                (_, true) => (i, (x + px / 3., y), At::Left),
                                _ => (i, (x, y - out * px * 0.7), At::Center),
                            });
                        }
                    }
                    ChartKind::Line | ChartKind::Scatter => {
                        let mut path = PathBuilder::new();
                        let mut open = false;
                        for (i, span) in spans.iter().enumerate() {
                            let along = match &xs {
                                Some(xs) => x_of(series, i).map(|x| xs.part(x)),
                                None => Some(middle(i)),
                            };
                            let (Some((_, to)), Some(along)) = (*span, along) else {
                                open = false;
                                continue;
                            };
                            let (x, y) = point(along, values.part(to));
                            match open {
                                true => path.line_to(x, y),
                                false => path.move_to(x, y),
                            }
                            open = true;
                            self.dot((x, y), if scatter { 3.5 } else { 2.5 }, color);
                            labels.push((i, (x, y - px * 0.9), At::Center));
                        }
                        if !scatter {
                            self.push(path.finish(), color, Some(2.25));
                        }
                    }
                    // A pie does not share axes.
                    ChartKind::Area | ChartKind::Pie => {
                        // A gap counts as zero, as nothing can be filled over it.
                        let ends = |i: usize| spans[i].unwrap_or((0., 0.));
                        let tops = (0..spans.len()).map(|i| (i, ends(i).1));
                        let bases = (0..spans.len()).rev().map(|i| (i, ends(i).0));
                        let mut path = PathBuilder::new();
                        for (at, (i, v)) in tops.chain(bases).enumerate() {
                            let v = v.clamp(values.low, values.high);
                            let (x, y) = point(middle(i), values.part(v));
                            match at {
                                0 => path.move_to(x, y),
                                _ => path.line_to(x, y),
                            }
                            if at < spans.len() && spans[i].is_some() {
                                labels.push((i, (x, y - px * 0.7), At::Center));
                            }
                        }
                        path.close();
                        self.push(path.finish(), color, None);
                    }
                }
                for (i, spot, at) in labels.into_iter().filter(|_| series.data_labels) {
                    if let Some(v) = series.values[i] {
                        self.label(&number(v), px, spot, at, f32::MAX);
                    }
                }
            }
        }
        self.line(point(0., zero), point(1., zero), AXIS);
        if scatter {
            self.line(point(0., 0.), point(0., 1.), AXIS);
        }
    }
}

/// The plots of a chart whose every plot is of a 2D family.
fn drawn_plots(chart: &ChartDetails) -> Option<Vec<(ChartKind, &ChartPlot)>> {
    let plots = chart.plots.iter().map(|p| Some((p.kind_2d()?, p)));
    let plots = plots.collect::<Option<Vec<_>>>()?;
    Some(plots).filter(|p| !p.is_empty() && !chart.is_chart_ex)
}

/// `chart` is drawn; any other one shows as a card.
pub fn is_drawn(chart: &ChartDetails) -> bool {
    drawn_plots(chart).is_some()
}

/// `chart` drawn in a box of `w` x `h` px; `None` for a 3D chart, a ChartEx one and any other kind
/// the six 2D families do not cover.
pub(super) fn chart_figure(
    fonts: &mut FontSystem,
    chart: &ChartDetails,
    (w, h): (i32, i32),
) -> Option<ChartFigure> {
    let plots = drawn_plots(chart)?;
    let &(first, plot) = plots.first()?;
    let (w, h) = (w as f32, h as f32);
    let fit = (w / 320.).min(h / 200.).clamp(0.4, 1.);
    let mut sketch = Sketch {
        fonts,
        out: ChartFigure::default(),
        px: 12. * fit,
    };
    let mut area = Area {
        left: PAD,
        top: PAD,
        right: w - PAD,
        bottom: h - PAD,
    };
    if let Some(title) = chart.title.as_deref().filter(|t| !t.is_empty()) {
        let px = 18. * fit;
        let at = (w / 2., area.top + px / 2.);
        sketch.label(title, px, at, At::Center, w - 2. * PAD);
        area.top += px * 1.5;
    }
    let pie = first == ChartKind::Pie;
    if let Some(position) = &chart.legend {
        let entries: Vec<String> = match pie {
            true => {
                let slices = plot.series.first();
                let slices = slices.into_iter().flat_map(|s| {
                    let name = |i| s.categories.get(i).cloned();
                    (0..s.values.len()).map(move |i| name(i).unwrap_or_else(|| (i + 1).to_string()))
                });
                slices.collect()
            }
            false => {
                let series = plots.iter().flat_map(|(_, plot)| &plot.series);
                let name = |(i, s): (usize, &ChartPlotSeries)| {
                    s.name
                        .clone()
                        .unwrap_or_else(|| format!("Series {}", i + 1))
                };
                series.enumerate().map(name).collect()
            }
        };
        sketch.legend(position, &entries, &mut area);
    }
    match (pie, plot.series.first()) {
        (true, Some(series)) => sketch.pie(series, area),
        (true, None) => {}
        _ => sketch.axes(chart, &plots, area),
    }
    Some(sketch.out)
}

impl ChartFigure {
    /// Paints the shapes, their top-left corner at `at` px of `pixels`, `scale` times their size.
    pub(super) fn paint(&self, pixels: &mut PixmapMut<'_>, at: (f32, f32), scale: f32) {
        let transform = Transform::from_scale(scale, scale).post_translate(at.0, at.1);
        for shape in &self.shapes {
            let mut paint = Paint::default();
            let [r, g, b] = shape.color;
            paint.set_color_rgba8(r, g, b, 0xFF);
            match shape.stroke_px {
                Some(width) => {
                    let stroke = Stroke {
                        width,
                        ..Stroke::default()
                    };
                    pixels.stroke_path(&shape.path, &paint, &stroke, transform, None);
                }
                None => {
                    pixels.fill_path(&shape.path, &paint, FillRule::Winding, transform, None);
                }
            }
        }
    }
}

impl ChartShape {
    /// The path for a PDF page, with `(x, y)` px as its origin.
    pub(crate) fn pdf_path(&self, (x, y): (f32, f32), scale: f32) -> Option<krilla::geom::Path> {
        let at = |p: tiny_skia::Point| ((x + p.x) * scale, (y + p.y) * scale);
        let mut path = krilla::geom::PathBuilder::new();
        for segment in self.path.segments() {
            match segment {
                PathSegment::MoveTo(p) => {
                    let p = at(p);
                    path.move_to(p.0, p.1);
                }
                PathSegment::LineTo(p) => {
                    let p = at(p);
                    path.line_to(p.0, p.1);
                }
                PathSegment::QuadTo(a, p) => {
                    let (a, p) = (at(a), at(p));
                    path.quad_to(a.0, a.1, p.0, p.1);
                }
                PathSegment::CubicTo(a, b, p) => {
                    let (a, b, p) = (at(a), at(b), at(p));
                    path.cubic_to(a.0, a.1, b.0, b.1, p.0, p.1);
                }
                PathSegment::Close => path.close(),
            }
        }
        path.finish()
    }
}
