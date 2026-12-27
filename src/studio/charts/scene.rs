//! Shared native and SVG geometry. Labels have real text in both renderers.
use std::f32::consts::{FRAC_PI_2, PI, TAU};

use super::{Datum, Graph, Kind, decimal};
use crate::i18n::{tf, tr};
mod axis;
mod series;
use axis::Scale;
pub const WIDTH: f32 = 640.;
pub const HEIGHT: f32 = 300.;
/// The columns of a name shown whole. Nothing in a chart has room for more.
const LONGEST_NAME: usize = 48;
/// The most groups that a heatmap draws.
pub const MATRIX_ROWS: usize = 12;
pub type Point = (f32, f32);
#[derive(Clone, Copy, Debug)]
pub enum Ink {
    Series(usize),
    Grid,
    Label,
    Text,
    Negative,
}
impl Ink {
    pub fn color(self, dark: bool) -> u32 {
        const PALETTE: [(u32, u32); 10] = [
            (0x088675, 0x4fcbb5),
            (0x4474c6, 0x82acfa),
            (0xd18138, 0xf3b576),
            (0x8364be, 0xb7a1f6),
            (0xc25774, 0xf18ba6),
            (0x228ba7, 0x6acadf),
            (0x798d3a, 0xbacd74),
            (0x536695, 0x9aaee9),
            (0xc2653e, 0xf19c7a),
            (0x987a37, 0xe2c77d),
        ];
        let (day, night) = match self {
            Self::Series(i) => PALETTE[i % PALETTE.len()],
            Self::Grid => (0xe1e6eb, 0x373f49),
            Self::Label => (0x59687b, 0xa6b5c8),
            Self::Text => (0x243041, 0xe5eef7),
            Self::Negative => (0xc34551, 0xfe838f),
        };
        if dark { night } else { day }
    }
}
use Ink::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Hit {
    pub(crate) rank: usize,
    pub(crate) series: Option<usize>,
}

impl Hit {
    pub(crate) fn group(rank: usize) -> Self {
        Self { rank, series: None }
    }
}

pub struct Path {
    pub points: Vec<Point>,
    pub ink: Ink,
    pub stroke: f32,
    pub opacity: f32,
    pub datum: Option<Hit>,
    /// The center of a marker. A renderer that stretches the scene keeps the marker round here.
    pub center: Option<Point>,
}
pub struct Label {
    pub at: Point,
    pub text: String,
    pub ink: Ink,
    pub size: f32,
    pub anchor: f32,
    /// The whole name of a group and the width it may take. `text` is cut by an estimate. A
    /// renderer that measures text cuts the whole name to the width instead.
    pub whole: Option<(String, f32)>,
    /// The end of the bar that the text belongs to. A renderer that makes the scene lower than its
    /// text keeps the text clear of it.
    pub bar_end: Option<f32>,
}
#[derive(Default)]
pub struct Scene {
    pub paths: Vec<Path>,
    pub labels: Vec<Label>,
}

/// The name of a group as shown. Snapshots and filters keep the source text of these names.
pub(crate) fn group_name(label: &str) -> &str {
    match label {
        "（NULL）" | "（空文本）" | "全部分组" => tr(label),
        _ => label,
    }
}
pub fn short(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut n = 0;
    for ch in group_name(text).chars() {
        n += if ch.is_ascii() { 1 } else { 2 };
        if n > max {
            out.push('…');
            break;
        }
        out.push(if ch.is_control() { ' ' } else { ch });
    }
    out
}
/// The length of a number in digits. The commas between them take little room.
fn label_len(text: &str) -> usize {
    text.chars().filter(|c| *c != ',').count()
}
fn tick(value: f64) -> String {
    let s = decimal(value);
    if label_len(&s) <= 8 {
        s
    } else if value.abs() >= 1000. || value.abs() < 0.0001 {
        format!("{value:.1e}")
    } else {
        format!("{value:.3}")
    }
}
/// A mark on an axis of field values, which may be years or identifiers.
fn plain_tick(value: f64) -> String {
    tick(value).replace(',', "")
}
/// Two to seven marks at round values between `low` and `high`. Whole numbers get whole marks.
fn marks(low: f64, high: f64, whole: bool) -> Vec<f64> {
    let raw = (high - low) / 6.;
    if !raw.is_normal() || raw < 0. {
        return vec![low];
    }
    let power = if whole {
        raw.log10().floor().max(0.)
    } else {
        raw.log10().floor()
    };
    // Dividing by a whole power of ten gives 0.3, where a product with 0.1 gives
    // 0.30000000000000004.
    let scaled = |value: f64| {
        if power < 0. {
            value / 10_f64.powf(-power)
        } else {
            value * 10_f64.powf(power)
        }
    };
    let step = [1., 2., 2.5, 5., 10.]
        .into_iter()
        .find(|&step| scaled(step) >= raw && (!whole || scaled(step).fract() == 0.))
        .unwrap_or(10.);
    let first = (low / scaled(step)).ceil();
    (0..7)
        .map(|i| scaled((first + f64::from(i)) * step))
        .filter(|&mark| mark <= high)
        .collect()
}
/// The width of a text in half-width characters.
fn columns(text: &str) -> usize {
    text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
}
fn polar((x, y): Point, radius: f32, angle: f32) -> Point {
    (x + radius * angle.cos(), y + radius * angle.sin())
}
fn span(low: f64, high: f64) -> f64 {
    if low == high { 1. } else { high - low }
}
fn extent(items: impl Iterator<Item = f64>) -> (f64, f64) {
    items.fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| {
        (a.min(v), b.max(v))
    })
}

/// The columns of a heat map: near the shape of the plot, with the fewest empty cells at the end.
fn tile_columns(count: usize) -> usize {
    let near = (count as f32 * 1.88).sqrt().ceil() as usize;
    [near, near + 1, near.saturating_sub(1)]
        .into_iter()
        .filter(|cols| (1..=count).contains(cols))
        .min_by_key(|cols| count.div_ceil(*cols) * cols - count)
        .unwrap_or(1)
}
/// Splits a box into one part for each value, with its share of the area and close to a square.
/// Strips fill the shorter side of what is left, and take values while that improves their shape.
fn squares(
    values: &[f64],
    (mut x, mut y, mut w, mut h): (f32, f32, f32, f32),
) -> Vec<(f32, f32, f32, f32)> {
    let sum = values.iter().sum::<f64>();
    if sum <= 0. {
        return Vec::new();
    }
    let areas = values
        .iter()
        .map(|v| (v / sum) as f32 * w * h)
        .collect::<Vec<_>>();
    // The length to width of the worst part in a strip along `side`.
    let worst = |strip: &[f32], side: f32| {
        let total = strip.iter().sum::<f32>();
        strip
            .iter()
            .filter(|area| **area > 0.)
            .map(|area| {
                let ratio = side * side * area / (total * total);
                ratio.max(1. / ratio)
            })
            .fold(1., f32::max)
    };
    let mut parts = Vec::with_capacity(values.len());
    let mut rest = areas.as_slice();
    while !rest.is_empty() {
        let side = w.min(h);
        let mut count = 1;
        while count < rest.len() && worst(&rest[..=count], side) <= worst(&rest[..count], side) {
            count += 1;
        }
        let (strip, after) = rest.split_at(count);
        rest = after;
        let depth = if side > 0. {
            strip.iter().sum::<f32>() / side
        } else {
            0.
        };
        let mut along = 0.;
        for area in strip {
            let length = if depth > 0. { area / depth } else { 0. };
            parts.push(if w >= h {
                (x, y + along, depth, length)
            } else {
                (x + along, y, length, depth)
            });
            along += length;
        }
        if w >= h {
            x += depth;
            w = (w - depth).max(0.);
        } else {
            y += depth;
            h = (h - depth).max(0.);
        }
    }
    parts
}

impl Scene {
    /// Hit-test a coordinate in scene space (`WIDTH x HEIGHT`) returning the
    /// topmost datum rank whose fill polygon or marker contains the point.
    pub fn datum_at(&self, (px, py): Point) -> Option<Hit> {
        for path in self.paths.iter().rev() {
            let Some(rank) = path.datum else {
                continue;
            };
            if path.stroke <= 0. && path.points.len() >= 3 {
                if point_in_polygon((px, py), &path.points) {
                    return Some(rank);
                }
            } else if path.points.windows(2).any(|pair| {
                matches!(pair,
                    [a, b] if distance_to_segment((px,py),*a,*b) <= (path.stroke*0.5).max(4.)
                )
            }) {
                return Some(rank);
            }
        }
        None
    }
    fn draw(
        &mut self,
        points: Vec<Point>,
        ink: Ink,
        stroke: f32,
        opacity: f32,
        datum: Option<usize>,
    ) {
        self.paths.push(Path {
            points,
            ink,
            stroke,
            opacity,
            datum: datum.map(Hit::group),
            center: None,
        });
    }
    fn area(&mut self, points: Vec<Point>, ink: Ink, opacity: f32, d: &Datum) {
        self.draw(points, ink, 0., opacity, Some(d.rank))
    }
    fn line(&mut self, a: Point, b: Point, ink: Ink, w: f32) {
        self.draw(vec![a, b], ink, w, 1., None)
    }
    fn label(&mut self, at: Point, text: impl Into<String>, size: f32, ink: Ink, anchor: f32) {
        self.labels.push(Label {
            at,
            text: text.into(),
            size,
            ink,
            anchor,
            whole: None,
            bar_end: None,
        })
    }
    /// The name of a group. A renderer that cannot measure `room` shows about `max` columns.
    fn name(
        &mut self,
        at: Point,
        name: &str,
        (max, room): (usize, f32),
        size: f32,
        ink: Ink,
        anchor: f32,
    ) {
        let text = short(name, max);
        let whole = Some((short(name, LONGEST_NAME), room));
        self.labels.push(Label {
            at,
            text,
            ink,
            size,
            anchor,
            whole,
            bar_end: None,
        });
    }
    fn rect(&mut self, (x, y): Point, (w, h): Point, ink: Ink, opacity: f32, d: &Datum) {
        if w > 0. && h > 0. {
            self.area(
                vec![(x, y), (x + w, y), (x + w, y + h), (x, y + h)],
                ink,
                opacity,
                d,
            );
        }
    }
    fn sector(&mut self, c: Point, r: (f32, f32), a: (f32, f32), ink: Ink, d: Option<&Datum>) {
        let (a, b) = a;
        if a >= b || r.1 <= 0. {
            return;
        }
        let n = (((b - a) * r.1 / 3.).ceil() as usize).clamp(3, 256);
        let angle = |i: usize| a + (b - a) * i as f32 / n as f32;
        let mut points = (0..=n).map(|i| polar(c, r.1, angle(i))).collect::<Vec<_>>();
        if r.0 > 0. {
            points.extend((0..=n).rev().map(|i| polar(c, r.0, angle(i))))
        } else {
            points.push(c)
        }
        self.draw(points, ink, 0., 1., d.map(|p| p.rank));
    }
    fn dot(&mut self, c: Point, r: f32, ink: Ink, opacity: f32, d: &Datum) {
        self.area(
            (0..32).map(|i| polar(c, r, TAU * i as f32 / 32.)).collect(),
            ink,
            opacity,
            d,
        );
        if let Some(path) = self.paths.last_mut() {
            path.center = Some(c);
        }
    }
    fn legend(&mut self, data: &[Datum], share: bool) {
        let sum = data.iter().map(|d| d.value).sum::<f64>();
        for (i, d) in data.iter().take(10).enumerate() {
            let y = 148. + (i as f32 + 0.5 - data.len().min(10) as f32 * 0.5) * 25.;
            self.dot((347., y), 5., Series(i), 1., d);
            self.label((362., y), short(&d.label, 14), 15., Text, 0.);
            self.label(
                (if share { 550. } else { 619. }, y),
                tick(d.value),
                15.,
                Text,
                1.,
            );
            if share {
                self.label(
                    (625., y),
                    format!("{:.1}%", d.value / sum * 100.),
                    14.,
                    Label,
                    1.,
                )
            }
        }
        if data.len() > 10 {
            self.label(
                (361., 285.),
                tf!("另有 {} 组", "More groups: {}", data.len() - 10),
                13.,
                Label,
                0.,
            )
        }
    }
    fn radial(&mut self, data: &[Datum], kind: Kind) {
        let sum = data.iter().map(|p| p.value).sum::<f64>();
        let max = data.iter().map(|p| p.value).fold(0., f64::max);
        let c = (159., 150.);
        if kind == Kind::Gauge {
            let sweep = PI * (data[0].value / sum) as f32;
            self.sector((159., 184.), (101., 129.), (PI, TAU), Grid, None);
            self.sector(
                (159., 184.),
                (101., 129.),
                (PI, PI + sweep),
                Series(0),
                Some(&data[0]),
            );
            self.label(
                (159., 147.),
                format!("{:.1}%", data[0].value / sum * 100.),
                32.,
                Text,
                0.5,
            );
            self.label((159., 222.), short(&data[0].label, 24), 17., Label, 0.5);
        } else if kind == Kind::Radar {
            let vertex =
                |i: usize, r: f32| polar(c, r, TAU * i as f32 / data.len() as f32 - FRAC_PI_2);
            for radius in [28., 56., 84., 112.] {
                self.draw(
                    (0..=data.len()).map(|i| vertex(i, radius)).collect(),
                    Grid,
                    1.4,
                    1.,
                    None,
                );
            }
            let mut points = vec![];
            for (i, d) in data.iter().enumerate() {
                self.line(c, vertex(i, 112.), Grid, 1.);
                let p = vertex(i, (d.value / max) as f32 * 112.);
                points.push(p);
                self.dot(p, 4., Series(i), 1., d);
                if i % data.len().div_ceil(14) == 0 {
                    self.label(vertex(i, 130.), (i + 1).to_string(), 13., Label, 0.5)
                }
            }
            self.draw(points.clone(), Series(0), 0., 0.21, None);
            points.push(points[0]);
            self.draw(points, Series(0), 2., 1., None);
        } else {
            let inner = if kind == Kind::Ring { 78. } else { 0. };
            let mut start = -FRAC_PI_2;
            for (i, d) in data.iter().enumerate() {
                let (r, angle) = if kind == Kind::Polar {
                    (
                        127. * (d.value / max).sqrt() as f32,
                        TAU / data.len() as f32,
                    )
                } else {
                    (127., TAU * (d.value / sum) as f32)
                };
                let gap = if data.len() > 1 {
                    0.012_f32.min(angle / 4.)
                } else {
                    0.
                };
                self.sector(
                    c,
                    (inner, r),
                    (start + gap / 2., start + angle - gap / 2.),
                    Series(i),
                    Some(d),
                );
                start += angle;
            }
            if kind == Kind::Ring {
                self.label((159., 142.), tick(sum), 24., Text, 0.5);
                self.label((159., 170.), tr("所示指标合计"), 14., Label, 0.5);
            }
        }
        self.legend(data, matches!(kind, Kind::Pie | Kind::Ring | Kind::Gauge));
    }
    fn stacked(&mut self, data: &[Datum], kind: Kind) {
        let scale = data
            .iter()
            .map(|p| p.value.abs())
            .fold(0., f64::max)
            .max(f64::MIN_POSITIVE);
        let (low, high) = extent(data.iter().map(|p| p.value));
        let low = low.min(0.);
        let high = high.max(0.);
        let step = 268. / data.len() as f32;
        let x = |v: f64| 145. + 377. * ((v - low) / span(low, high)) as f32;
        for (i, d) in data.iter().enumerate() {
            let y = 16. + i as f32 * step;
            let h = (step * 0.7).min(42.);
            let cy = y + step * 0.5;
            match kind {
                Kind::Bars => {
                    self.rect(
                        (x(d.value).min(x(0.)), cy - h / 2.),
                        ((x(d.value) - x(0.)).abs(), h),
                        if d.value < 0. { Negative } else { Series(0) },
                        0.94,
                        d,
                    );
                    self.line((x(0.), y), (x(0.), y + step), Grid, 1.);
                }
                Kind::Table => {
                    self.line((10., y + step), (630., y + step), Grid, 1.);
                    self.rect(
                        (225., cy - h / 2.),
                        (178. * (d.value.abs() / scale) as f32, h),
                        Series(0),
                        0.18,
                        d,
                    );
                }
                _ => {
                    let a = (d.value / scale) as f32 * 179.;
                    let b = data
                        .get(i + 1)
                        .map(|d| (d.value / scale) as f32 * 179.)
                        .unwrap_or(0.);
                    let (a, b) = if kind == Kind::Pyramid {
                        (
                            if i == 0 {
                                0.
                            } else {
                                (data[i - 1].value / scale) as f32 * 179.
                            },
                            a,
                        )
                    } else {
                        (a, b)
                    };
                    let bottom = y + step * 0.95;
                    self.area(
                        vec![
                            (329. - a, y),
                            (329. + a, y),
                            (329. + b, bottom),
                            (329. - b, bottom),
                        ],
                        Series(i),
                        1.,
                        d,
                    );
                }
            }
            if i % data.len().div_ceil(13) == 0 {
                let limit = if kind == Kind::Table {
                    (23, 200.)
                } else {
                    (13, 122.)
                };
                self.name((12., cy), &d.label, limit, 15., Text, 0.);
                if kind == Kind::Table {
                    self.label(
                        (492., cy),
                        tf!("{} 行", "Rows: {}", d.count),
                        14.,
                        Label,
                        1.,
                    )
                }
                self.label((626., cy), tick(d.value), 15., Text, 1.);
            }
        }
    }
    fn tile(&mut self, d: &Datum, (x, y, w, h): (f32, f32, f32, f32), level: f32, ink: Ink) {
        self.rect((x, y), ((w - 3.).max(0.), (h - 3.).max(0.)), ink, level, d);
        if w > 45. && h > 23. {
            self.name(
                (x + w / 2., y + h / 2. - if h > 60. { 13. } else { 0. }),
                &d.label,
                (((w - 18.) / 9.) as usize, w - 12.),
                15.,
                Text,
                0.5,
            );
            if h > 60. && w > 96. {
                self.label(
                    (x + w / 2., y + h / 2. + 12.),
                    tick(d.value),
                    17.,
                    Text,
                    0.5,
                );
            }
        }
    }
    fn treemap(&mut self, data: &[Datum], bbox: (f32, f32, f32, f32)) {
        let values = data.iter().map(|d| d.value).collect::<Vec<_>>();
        for (d, place) in data.iter().zip(squares(&values, bbox)) {
            self.tile(d, place, 0.33, Series(d.rank));
        }
    }
    fn tiles(&mut self, data: &[Datum]) {
        let cols = tile_columns(data.len());
        let rows = data.len().div_ceil(cols);
        let w = 620. / cols as f32;
        let h = 278. / rows as f32;
        let peak = data
            .iter()
            .map(|d| d.value.abs())
            .fold(0., f64::max)
            .max(f64::MIN_POSITIVE);
        for (i, d) in data.iter().enumerate() {
            self.tile(
                d,
                (
                    10. + (i % cols) as f32 * w,
                    11. + (i / cols) as f32 * h,
                    w,
                    h,
                ),
                0.08 + 0.46 * (d.value.abs() / peak) as f32,
                if d.value < 0. { Negative } else { Series(0) },
            );
        }
    }

    fn cartesian(&mut self, data: &[Datum], kind: Kind) {
        let mut cumulative = 0.;
        let totals = data
            .iter()
            .map(|p| {
                cumulative += p.value;
                cumulative
            })
            .collect::<Vec<_>>();
        let (low, high) = if kind == Kind::Waterfall {
            extent(totals.iter().copied())
        } else {
            extent(data.iter().map(|d| d.value))
        };
        let axis = if kind == Kind::Pareto {
            Scale::quarters(high)
        } else {
            Scale::new(low, high, true)
        };
        let (low, high) = (axis.low, axis.high);
        let y = |v: f64| axis.y(v, 24.);
        let left = 72.;
        let right = if kind == Kind::Pareto { 578. } else { 624. };
        for i in 0..=axis.steps {
            let value = axis.at(i);
            let baseline = y(value);
            self.line((left, baseline), (right, baseline), Grid, 1.);
            self.label((left - 9., baseline), tick(value), 12., Label, 1.);
            if kind == Kind::Pareto {
                self.label(
                    (right + 9., baseline),
                    format!("{}%", i * 25),
                    12.,
                    Series(2),
                    0.,
                );
            }
        }
        if low < 0. && high > 0. {
            self.line((left, y(0.)), (right, y(0.)), Label, 1.)
        }
        if matches!(kind, Kind::Scatter | Kind::Bubble) {
            let xs = data
                .iter()
                .map(|d| d.label.parse::<f64>().unwrap_or_default())
                .collect::<Vec<_>>();
            let (a, b) = extent(xs.iter().copied());
            let most = data.iter().map(|d| d.count).max().unwrap_or(1);
            let place = |value: f64| {
                if a == b {
                    350.
                } else {
                    left + 14. + (right - left - 31.) * ((value - a) / (b - a)) as f32
                }
            };
            for mark in marks(a, b, xs.iter().all(|x| x.fract() == 0.)) {
                self.label((place(mark), 284.), plain_tick(mark), 14., Label, 0.5);
            }
            for (i, d) in data.iter().enumerate() {
                let x = place(xs[i]);
                let r = if kind == Kind::Bubble {
                    4. + (d.count as f32 / most as f32).sqrt() * 12.
                } else {
                    5.
                };
                self.dot((x, y(d.value)), r, Series(0), 0.68, d);
            }
            return;
        }
        let step = self.categories(data, left, right);
        let x = |i: usize| left + step * (i as f32 + 0.5);
        let width = (step * 0.57).min(46.);
        let mut series = Vec::with_capacity(data.len() * 2);
        for (i, d) in data.iter().enumerate() {
            let color = if d.value < 0. { Negative } else { Series(0) };
            let point = (x(i), y(d.value));
            match kind {
                Kind::Columns | Kind::Pareto | Kind::Waterfall => {
                    let (start, end) = if kind == Kind::Waterfall {
                        let start = if i == 0 { 0. } else { totals[i - 1] };
                        if i > 0 {
                            self.line(
                                (x(i - 1) + width / 2., y(start)),
                                (x(i) - width / 2., y(start)),
                                Label,
                                1.1,
                            )
                        }
                        (start, totals[i])
                    } else {
                        (0., d.value)
                    };
                    self.rect(
                        (x(i) - width / 2., y(start).min(y(end))),
                        (width, (y(start) - y(end)).abs()),
                        color,
                        0.94,
                        d,
                    );
                    if kind == Kind::Pareto {
                        series.push((x(i), 260. - 236. * (totals[i] / cumulative) as f32))
                    } else if kind == Kind::Columns && data.len() <= 9 {
                        let text = tick(d.value);
                        if label_len(&text) as f32 * 7. < step - 4. {
                            self.label(
                                (x(i), y(end) + if end < 0. { 11. } else { -11. }),
                                text,
                                12.,
                                Text,
                                0.5,
                            );
                            if let Some(label) = self.labels.last_mut() {
                                label.bar_end = Some(y(end));
                            }
                        }
                    }
                }
                Kind::Lollipop => {
                    self.line((x(i), y(0.)), point, color, 2.5);
                    self.dot(point, 6.5, color, 1., d)
                }
                _ => {
                    if i > 0 && kind == Kind::Step {
                        series.push((x(i), y(data[i - 1].value)))
                    }
                    series.push(point)
                }
            }
        }
        if !series.is_empty() {
            let ink = if kind == Kind::Pareto {
                Series(2)
            } else {
                Series(0)
            };
            if kind == Kind::Area {
                let mut area = series.clone();
                area.extend([(x(data.len() - 1), y(0.)), (x(0), y(0.))]);
                self.draw(area, ink, 0., 0.18, None);
            }
            if series.len() > 1 {
                self.draw(series.clone(), ink, 2.8, 1., None)
            }
            for (i, d) in data.iter().enumerate() {
                self.dot(
                    series[if kind == Kind::Step { i * 2 } else { i }],
                    if data.len() <= 32 { 4.8 } else { 2. },
                    ink,
                    1.,
                    d,
                );
            }
        }
    }
}
impl Graph {
    pub fn scene(&self) -> Scene {
        let mut s = Scene::default();
        let data = &self.points;
        let Some(peak) = data.first() else {
            s.label(
                (WIDTH / 2., HEIGHT / 2.),
                tr("没有符合筛选条件的数据"),
                18.,
                Ink::Label,
                0.5,
            );
            return s;
        };
        let kind = self.spec.kind;
        match kind {
            Kind::Pie | Kind::Ring | Kind::Polar | Kind::Gauge | Kind::Radar => {
                s.radial(data, kind)
            }
            Kind::Funnel | Kind::Bars | Kind::Pyramid | Kind::Table => s.stacked(data, kind),
            Kind::Treemap => s.treemap(data, (10., 10., 620., 280.)),
            Kind::Heat => s.tiles(data),
            Kind::Matrix | Kind::Pivot => s.matrix(self),
            Kind::Clustered | Kind::Stacked | Kind::MultiLine => s.multi(self),
            Kind::BoxPlot | Kind::Candlestick | Kind::DualAxis => s.ranges(self),
            Kind::Score => {
                s.label((161., 120.), tick(peak.value), 42., Series(0), 0.5);
                s.label((161., 174.), short(&peak.label, 23), 19., Text, 0.5);
                s.label(
                    (161., 207.),
                    tf!("首个分组 · {} 行", "First group · Rows: {}", peak.count),
                    15.,
                    Label,
                    0.5,
                );
                s.legend(data, false)
            }
            _ => s.cartesian(data, kind),
        }
        s
    }
}

fn distance_to_segment((x, y): Point, (ax, ay): Point, (bx, by): Point) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let len = dx * dx + dy * dy;
    let t = if len > 0. {
        (((x - ax) * dx + (y - ay) * dy) / len).clamp(0., 1.)
    } else {
        0.
    };
    (x - ax - t * dx).hypot(y - ay - t * dy)
}

fn point_in_polygon((px, py): Point, pts: &[Point]) -> bool {
    let mut inside = false;
    let mut j = pts.len() - 1;
    for i in 0..pts.len() {
        let (xi, yi) = pts[i];
        let (xj, yj) = pts[j];
        let crosses = (yi > py) != (yj > py);
        if crosses {
            let denom = yj - yi;
            if denom.abs() > f32::EPSILON && px < (xj - xi) * (py - yi) / denom + xi {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

#[cfg(test)]
mod hit_test_tests {
    use super::*;

    #[test]
    fn test_should_split_treemap_into_shares_close_to_squares() {
        let values = [45_948.5, 33_139.4, 30_136., 16_268.2, 15_565.2];
        let parts = squares(&values, (10., 10., 620., 280.));
        assert_eq!(parts.len(), values.len());
        let sum = values.iter().sum::<f64>();
        for (value, (x, y, w, h)) in values.iter().zip(&parts) {
            let share = (w * h / (620. * 280.)) as f64;
            assert!((share - value / sum).abs() < 0.001);
            assert!((w / h).max(h / w) < 2.2, "{w} x {h}");
            assert!(*x >= 9.9 && *y >= 9.9 && x + w < 630.1 && y + h < 290.1);
        }
        assert!(squares(&[0., 0.], (0., 0., 10., 10.)).is_empty());
        assert_eq!(squares(&[3., 0., 0.], (0., 0., 10., 10.)).len(), 3);
    }

    #[test]
    fn test_should_keep_the_whole_name_and_its_room_beside_a_cut_one() {
        let mut s = Scene::default();
        s.name((0., 0.), "Noah Walker", (9, 91.), 15., Ink::Text, 0.5);
        s.name((0., 0.), "Paid", (9, 91.), 15., Ink::Text, 0.5);
        assert_eq!(s.labels[0].text, "Noah Walk…");
        assert_eq!(s.labels[0].whole, Some(("Noah Walker".into(), 91.)));
        assert_eq!(s.labels[1].text, "Paid");
        assert_eq!(s.labels[1].whole, Some(("Paid".into(), 91.)));
    }

    #[test]
    fn test_should_leave_few_empty_cells_in_heat_map() {
        for (count, cols) in [(1, 1), (2, 2), (5, 5), (6, 3), (10, 5), (12, 6), (15, 5)] {
            assert_eq!(tile_columns(count), cols, "{count}");
        }
    }

    #[test]
    fn test_should_mark_whole_numbers_with_whole_numbers() {
        assert_eq!(marks(1., 13., true), [2., 4., 6., 8., 10., 12.]);
        assert_eq!(marks(1., 3., true), [1., 2., 3.]);
        assert_eq!(marks(2026., 2026., true), [2026.]);
        assert_eq!(marks(0., 2.5, false), [0., 0.5, 1., 1.5, 2., 2.5]);
    }

    #[test]
    fn test_should_mark_an_axis_at_round_values_within_the_data() {
        assert_eq!(
            marks(179., 1299., true),
            [200., 400., 600., 800., 1000., 1200.]
        );
        assert_eq!(marks(0.12, 0.61, false), [0.2, 0.3, 0.4, 0.5, 0.6]);
        assert_eq!(
            marks(-30., 30., true),
            [-30., -20., -10., 0., 10., 20., 30.]
        );
        for (low, high) in [
            (2019., 2026.),
            (0.001, 987.),
            (-1e9, 3.),
            (5., 6.),
            (1e-7, 3e-7),
        ] {
            let whole = f64::fract(low) == 0. && f64::fract(high) == 0.;
            let marks = marks(low, high, whole);
            assert!((2..=7).contains(&marks.len()), "{low} to {high}: {marks:?}");
            assert!(marks.iter().all(|mark| (low..=high).contains(mark)));
        }
    }

    #[test]
    fn test_should_hit_test_filled_bar_polygon_and_miss_empty_space() {
        let mut s = Scene::default();
        s.paths.push(Path {
            points: vec![(10., 10.), (50., 10.), (50., 60.), (10., 60.)],
            ink: Ink::Series(0),
            stroke: 0.,
            opacity: 1.,
            datum: Some(Hit::group(3)),
            center: None,
        });
        assert_eq!(s.datum_at((25., 35.)), Some(Hit::group(3)));
        assert_eq!(s.datum_at((200., 200.)), None);
        s.draw(vec![(60., 0.), (60., 200.)], Ink::Text, 1.5, 1., Some(2));
        assert_eq!(s.datum_at((61., 99.)), Some(Hit::group(2)));
        assert_eq!(s.datum_at((66., 99.)), None);
    }
}
