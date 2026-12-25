//! Shared scale and categorical geometry for columns, ranges and dual axes.
use super::{Datum, Graph, Ink, Scene, WIDTH, columns, extent, group_name, short, tick};
use crate::{
    i18n::{tf, tr},
    studio::charts::{Detail, Kind},
};

const BOTTOM: f32 = 260.;
const LEFT: f32 = 72.;

#[derive(Clone, Copy)]
pub(super) struct Scale {
    pub low: f64,
    pub high: f64,
    pub steps: usize,
}

impl Scale {
    pub(super) fn new(mut low: f64, mut high: f64, zero: bool) -> Self {
        if !low.is_finite() || !high.is_finite() || low > high {
            return Self {
                low: 0.,
                high: 1.,
                steps: 4,
            };
        }
        if zero {
            low = low.min(0.);
            high = high.max(0.);
        }
        if low == high {
            let padding = if low == 0. { 1. } else { low.abs() * 0.1 };
            if !zero {
                low -= padding;
            }
            high += padding;
        }
        // Pad very narrow ranges before rounding the tick bounds. This also
        // avoids overflow in floor(low / step) for near-identical values.
        let pad = low.abs().max(high.abs()).max(1e-240) * 1e-10;
        if high - low < pad {
            low -= pad;
            high += pad;
        }
        let raw = (high - low) / 5.;
        let magnitude = 10_f64.powf(raw.log10().floor());
        let multiple = [1., 2., 2.5, 5., 10.]
            .into_iter()
            .find(|&m| magnitude * m >= raw)
            .unwrap_or(10.);
        let width = magnitude * multiple;
        let first = (low / width).floor();
        let last = (high / width).ceil();
        Self {
            low: first * width,
            high: last * width,
            steps: ((last - first) as usize).clamp(1, 8),
        }
    }

    /// A scale from zero with four round steps, level with the quarters of a percentage axis.
    pub(super) fn quarters(high: f64) -> Self {
        let raw = high / 4.;
        if !raw.is_normal() || raw < 0. {
            return Self::new(0., 1., true);
        }
        let magnitude = 10_f64.powf(raw.log10().floor());
        let multiple = [1., 1.2, 1.5, 2., 2.5, 3., 4., 5., 6., 8.]
            .into_iter()
            .find(|&m| magnitude * m >= raw)
            .unwrap_or(10.);
        Self {
            low: 0.,
            high: magnitude * multiple * 4.,
            steps: 4,
        }
    }

    pub(super) fn y(self, value: f64, top: f32) -> f32 {
        BOTTOM - (BOTTOM - top) * ((value - self.low) / (self.high - self.low)).clamp(0., 1.) as f32
    }

    pub(super) fn at(self, index: usize) -> f64 {
        let range = self.high - self.low;
        let v = self.low + range * index as f64 / self.steps as f64;
        if v.abs() < range * 1e-12 { 0. } else { v }
    }
}

impl Scene {
    pub(super) fn categories(&mut self, data: &[Datum], left: f32, right: f32) -> f32 {
        let step = (right - left) / data.len().max(1) as f32;
        // Short names are all shown. Longer ones are thinned out until about seven are left.
        let widest = data
            .iter()
            .map(|p| columns(group_name(&p.label)))
            .max()
            .unwrap_or_default();
        let room = (widest + 1) as f32 * 7.5;
        let sparse = data.len().div_ceil(7).max(1);
        let stride = ((room / step).ceil() as usize).clamp(1, sparse);
        let limit = (step * stride as f32 / 7.5).floor() as usize;
        for (i, p) in data.iter().enumerate().step_by(stride) {
            let x = left + step * (i as f32 + 0.5);
            let at = (x.clamp(left + 12., WIDTH - 35.), 282.);
            let max = limit.clamp(4, 20);
            if limit < 10
                && p.label.len() == 10
                && p.label.as_bytes().get(4) == Some(&b'-')
                && p.label.as_bytes().get(7) == Some(&b'-')
                && p.label.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            {
                let day = p.label.get(5..).unwrap_or_default();
                self.label(at, day, 12., Ink::Label, 0.5);
            } else {
                let room = (step * stride as f32 - 8.).min(2. * (WIDTH - at.0));
                self.name(at, &p.label, (max, room), 12., Ink::Label, 0.5);
            }
        }
        step
    }

    pub(super) fn ranges(&mut self, graph: &Graph) {
        let data = &graph.points;
        let dual = graph.spec.kind == Kind::DualAxis;
        let right = if dual { WIDTH - LEFT } else { WIDTH - 16. };
        let top = 44.;
        let (low, high) = extent(data.iter().flat_map(|p| match p.detail {
            Detail::BoxPlot { min, max, .. } => [min, max],
            Detail::Candle { low, high, .. } => [low, high],
            _ => [p.value, p.value],
        }));
        let axis = Scale::new(low, high, dual);
        let y = |v| axis.y(v, top);
        let step = self.categories(data, LEFT, right);
        let x = |i: usize| LEFT + step * (i as f32 + 0.5);
        for i in 0..=axis.steps {
            let v = axis.at(i);
            self.line((LEFT, y(v)), (right, y(v)), Ink::Grid, 1.);
            self.label(
                (LEFT - 9., y(v)),
                tick(v),
                12.,
                if dual { Ink::Series(0) } else { Ink::Label },
                1.,
            );
        }
        if axis.low < 0. && axis.high > 0. {
            self.line((LEFT, y(0.)), (right, y(0.)), Ink::Label, 1.);
        }
        match graph.spec.kind {
            Kind::DualAxis => {
                let (a, b) = graph.axis_labels();
                self.label(
                    (LEFT, 14.),
                    tf!("左轴 · {}", "Left axis · {}", short(&a, 26)),
                    12.,
                    Ink::Series(0),
                    0.,
                );
                self.label(
                    (right, 14.),
                    tf!("右轴 · {}", "Right axis · {}", short(&b, 26)),
                    12.,
                    Ink::Series(3),
                    1.,
                );
            }
            Kind::BoxPlot => self.label(
                (LEFT, 14.),
                tr("须线 · 最小值与最大值      箱体 · 中间 50%      横线 · 中位数"),
                12.,
                Ink::Label,
                0.,
            ),
            _ => self.label(
                (LEFT, 14.),
                tr("空心 · 上涨      实心 · 下跌      横线 · 平盘"),
                12.,
                Ink::Label,
                0.,
            ),
        }
        let width = (step * 0.56).clamp(2., 48.);
        for (i, d) in data.iter().enumerate() {
            let mid = x(i);
            let line = |s: &mut Scene, a, b, color, weight| {
                s.draw(vec![a, b], color, weight, 1., Some(d.rank))
            };
            let start = mid - width * 0.5;
            let end = mid + width * 0.5;
            match d.detail {
                Detail::Dual { .. } => {
                    let h = (y(0.) - y(d.value)).abs();
                    self.rect(
                        (start, y(0.).min(y(d.value))),
                        (width, h.max(1.)),
                        Ink::Series(0),
                        0.84,
                        d,
                    );
                }
                Detail::Candle { open, high, low } => {
                    let tint = if d.value < open {
                        Ink::Negative
                    } else {
                        Ink::Series(0)
                    };
                    let a = y(open.max(d.value));
                    let b = y(open.min(d.value));
                    line(self, (mid, y(high)), (mid, a), tint, 1.5);
                    line(self, (mid, b), (mid, y(low)), tint, 1.5);
                    if (b - a).abs() < 1. {
                        line(self, (start, a), (end, a), tint, 2.);
                    } else if d.value < open {
                        self.rect((start, a), (width, b - a), tint, 0.95, d);
                    } else {
                        self.outline_box(d, (start, a), (end, b), tint, 0.06);
                    }
                }
                Detail::BoxPlot { min, q1, q3, max } => {
                    let tint = Ink::Series(0);
                    for (edge, quartile) in [(min, q1), (max, q3)] {
                        let cap = width * 0.26;
                        line(self, (mid, y(edge)), (mid, y(quartile)), tint, 1.5);
                        line(self, (mid - cap, y(edge)), (mid + cap, y(edge)), tint, 1.6);
                    }
                    self.outline_box(d, (start, y(q3)), (end, y(q1)), tint, 0.18);
                    line(self, (start, y(d.value)), (end, y(d.value)), Ink::Text, 2.);
                }
                Detail::Scalar => {}
            }
        }
        if dual {
            self.secondary(data, right, top, x);
        }
    }

    fn outline_box(
        &mut self,
        d: &Datum,
        (l, t): (f32, f32),
        (r, b): (f32, f32),
        ink: Ink,
        opacity: f32,
    ) {
        self.rect((l, t), (r - l, b - t), ink, opacity, d);
        self.draw(
            vec![(l, t), (r, t), (r, b), (l, b), (l, t)],
            ink,
            1.7,
            1.,
            Some(d.rank),
        );
    }

    fn secondary(&mut self, data: &[Datum], right: f32, top: f32, x: impl Fn(usize) -> f32) {
        let value = |d: &Datum| match d.detail {
            Detail::Dual { value, .. } => value,
            _ => None,
        };
        let (low, high) = extent(data.iter().filter_map(value));
        let ink = Ink::Series(3);
        if !low.is_finite() {
            self.label((right + 8., top), tr("无数值"), 12., Ink::Label, 0.);
            return;
        }
        let axis = Scale::new(low, high, false);
        for i in 0..=axis.steps {
            let v = axis.at(i);
            let y = axis.y(v, top);
            self.line((right, y), (right + 4., y), ink, 1.);
            self.label((right + 9., y), tick(v), 12., ink, 0.);
        }
        let mut prev = None;
        for (i, d) in data.iter().enumerate() {
            let at = value(d).map(|v| (x(i), axis.y(v, top)));
            if let (Some(a), Some(b)) = (prev, at) {
                self.line(a, b, ink, 2.6);
            }
            prev = at;
        }
        for (i, d) in data.iter().enumerate() {
            if let Some(v) = value(d) {
                self.dot(
                    (x(i), axis.y(v, top)),
                    if data.len() > 35 { 2.2 } else { 4.3 },
                    ink,
                    1.,
                    d,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_name_every_category_that_has_room() {
        let shown = |names: Vec<String>| {
            let data = names
                .into_iter()
                .map(|label| Datum {
                    label,
                    value: 1.,
                    count: 1,
                    rank: 1,
                    detail: Detail::Scalar,
                    cells: Vec::new(),
                    cell_counts: Vec::new(),
                })
                .collect::<Vec<_>>();
            let mut scene = Scene::default();
            scene.categories(&data, LEFT, WIDTH - 16.);
            scene.labels.len()
        };
        assert_eq!(shown((1..=12).map(|i| i.to_string()).collect()), 12);
        assert_eq!(
            shown((1..=12).map(|i| format!("2026-12-{i:02}")).collect()),
            6
        );
        assert!(shown((1..=100).map(|i| i.to_string()).collect()) >= 7);
        assert_eq!(shown(Vec::new()), 0);
    }

    #[test]
    fn test_should_cover_data_with_finite_monotone_ticks() {
        for (min, max) in [
            (0., 0.),
            (-4., -4.),
            (-98., 39.),
            (0., 78_020.),
            (1e-310, 1e-300),
            (1e30, 1e30),
        ] {
            for zero in [false, true] {
                let axis = Scale::new(min, max, zero);
                assert!(axis.low <= min && max <= axis.high);
                assert!(axis.y(max, 30.).is_finite());
                assert!(axis.y(min, 30.) >= axis.y(max, 30.));
                assert!((1..=8).contains(&axis.steps));
                if zero {
                    assert!(axis.low <= 0. && axis.high >= 0.);
                }
                for i in 1..=axis.steps {
                    assert!(axis.at(i) > axis.at(i - 1));
                }
            }
        }
        let axis = Scale::new(0., 78_020., true);
        assert_eq!(axis.at(1), 20_000.);
        assert_eq!(axis.high, 80_000.);
    }

    #[test]
    fn test_should_give_a_percentage_axis_round_steps_that_cover_the_data() {
        let scale = Scale::quarters(45_948.5);
        assert_eq!((scale.low, scale.high, scale.steps), (0., 48_000., 4));
        assert_eq!(scale.at(1), 12_000.);
        for high in [0.003, 1., 7.9, 99.5, 1e12] {
            let scale = Scale::quarters(high);
            assert!(scale.high >= high && scale.high <= high * 1.3, "{high}");
        }
        assert!(Scale::quarters(0.).high > 0.);
    }
}
