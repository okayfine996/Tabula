//! Categorical series in scene coordinates. Never connect across a missing
//! measurement. Stacked columns have separate positive and negative baselines.
use super::{
    Datum, Graph, Hit, Ink, Kind, MATRIX_ROWS, Scale, Scene, WIDTH, columns, extent, group_name,
    label_len, short, tick,
};
use crate::i18n::{tf, tr};

const LEFT: f32 = 72.;
const RIGHT: f32 = WIDTH - 16.;
/// The mark before a name in the legend and the space around it.
const LEGEND_MARK: f32 = 26.;

fn stack_bounds(point: &Datum) -> (f64, f64) {
    point
        .cells
        .iter()
        .flatten()
        .fold((0., 0.), |(low, high), v| {
            (low + v.min(0.), high + v.max(0.))
        })
}

fn cell_text(n: f64, max: usize) -> String {
    let text = tick(n);
    if label_len(&text) <= max {
        text
    } else {
        format!("{n:.1e}")
    }
}

/// Where the names of a legend start if they all fit on one line. Each takes the room of its own
/// text, so that a long name does not touch the next one, and the rest is shared between them.
/// Empty if the names need more than a line, which puts them in equal columns instead.
fn legend_starts(labels: &[String]) -> Vec<f32> {
    // A small plot scales down more than its text, which then takes more of the scene.
    const LETTER: f32 = 10.;
    let widths = labels
        .iter()
        .map(|name| LEGEND_MARK + columns(group_name(name)).min(46) as f32 * LETTER)
        .collect::<Vec<_>>();
    let spare = RIGHT - LEFT - widths.iter().sum::<f32>();
    if labels.len() > 5 || spare < 0. {
        return Vec::new();
    }
    let gap = spare / labels.len().max(1) as f32;
    widths
        .iter()
        .scan(LEFT, |next, width| {
            let start = *next;
            *next += width + gap;
            Some(start)
        })
        .collect()
}

impl Scene {
    fn last_series(&mut self, d: &Datum, col: usize) {
        if let Some(path) = self.paths.last_mut() {
            path.datum = Some(Hit {
                rank: d.rank,
                series: Some(col),
            });
        }
    }

    fn series_legend(&mut self, labels: &[String]) -> f32 {
        let cols = labels.len().clamp(1, 5);
        let step = (RIGHT - LEFT) / cols as f32;
        let limit = ((step - LEGEND_MARK) / 7.) as usize;
        let fitted = legend_starts(labels);
        for (i, name) in labels.iter().enumerate() {
            let (x, limit) = match fitted.get(i) {
                Some(&x) => (x, 46),
                None => (LEFT + (i % cols) as f32 * step, limit.min(46)),
            };
            let y = 14. + (i / cols) as f32 * 19.;
            self.line((x, y), (x + 12., y), Ink::Series(i), 5.);
            self.label((x + 18., y), short(name, limit), 12., Ink::Text, 0.);
        }
        if labels.len() > 5 { 56. } else { 36. }
    }

    pub(super) fn multi(&mut self, graph: &Graph) {
        let data = &graph.points;
        let kind = graph.spec.kind;
        let top = self.series_legend(&graph.series);
        let (lo, hi) = if kind == Kind::Stacked {
            extent(data.iter().flat_map(|p| {
                let (a, b) = stack_bounds(p);
                [a, b]
            }))
        } else {
            extent(data.iter().flat_map(|p| p.cells.iter().flatten().copied()))
        };
        let scale = Scale::new(lo, hi, kind != Kind::MultiLine);
        let step = self.categories(data, LEFT, RIGHT);
        let middle = |i: usize| LEFT + (i as f32 + 0.5) * step;
        let y = |v: f64| scale.y(v, top);
        for i in 0..=scale.steps {
            let v = scale.at(i);
            self.line(
                (LEFT, y(v)),
                (RIGHT, y(v)),
                if v == 0. { Ink::Label } else { Ink::Grid },
                1.,
            );
            self.label((LEFT - 8., y(v)), tick(v), 12., Ink::Label, 1.);
        }
        if kind == Kind::MultiLine {
            for col in 0..graph.series.len() {
                let mut previous = None;
                for p in data {
                    let Some(v) = p.cells.get(col).copied().flatten() else {
                        previous = None;
                        continue;
                    };
                    let at = (middle(p.rank), y(v));
                    let ink = Ink::Series(col);
                    if let Some(start) = previous {
                        self.line(start, at, ink, 2.3);
                    }
                    self.dot(at, (step * 0.21).clamp(2., 4.4), ink, 1., p);
                    self.last_series(p, col);
                    previous = Some(at);
                }
            }
            return;
        }
        let grouped = kind == Kind::Clustered;
        let width = (step * 0.78).min(if grouped { 150. } else { 64. });
        let bar = if grouped {
            width / graph.series.len().max(1) as f32
        } else {
            width
        };
        let gap = if grouped { (bar * 0.08).min(2.) } else { 0. };
        for p in data {
            let (mut pos, mut neg) = (0., 0.);
            for (col, cell) in p.cells.iter().enumerate() {
                let Some(v) = *cell else { continue };
                let base = if grouped {
                    0.
                } else {
                    let target = if v < 0. { &mut neg } else { &mut pos };
                    let start = *target;
                    *target += v;
                    start
                };
                let x = middle(p.rank) - width / 2. + if grouped { col as f32 * bar } else { 0. };
                let (a, b) = (y(base), y(base + v));
                if v == 0. && !grouped {
                    continue;
                }
                self.rect(
                    (x + gap * 0.5, a.min(b)),
                    (bar - gap, (a - b).abs().max(1.)),
                    Ink::Series(col),
                    0.94,
                    p,
                );
                self.last_series(p, col);
            }
        }
    }

    pub(super) fn matrix(&mut self, graph: &Graph) {
        let pivot = graph.spec.kind == Kind::Pivot;
        let rows = graph.points.len().min(if pivot { 10 } else { MATRIX_ROWS });
        let columns = graph.series.len() + usize::from(pivot);
        let width = (RIGHT - 114.) / columns.max(1) as f32;
        let height = (246. / (rows + usize::from(pivot)).max(1) as f32).min(71.);
        let left = |n: usize| 114. + width * n as f32;
        let limit = ((width - 9.) / 7.).max(3.) as usize;
        let label = if rows < graph.points.len() {
            tf!(
                "前 {rows} / {} 组",
                "First {rows} / {} groups",
                graph.points.len()
            )
        } else {
            graph
                .fields
                .get(graph.spec.group)
                .map_or_else(String::new, |s| short(s, 13))
        };
        self.label((103., 19.), label, 12., Ink::Label, 1.);
        for (i, item) in graph.series.iter().enumerate() {
            self.name(
                (left(i) + width / 2., 19.),
                item,
                (limit, width - 6.),
                12.,
                Ink::Text,
                0.5,
            );
        }
        if pivot {
            self.label(
                (RIGHT - width / 2., 19.),
                tr("汇总"),
                12.,
                Ink::Series(0),
                0.5,
            );
        }
        let (base, peak) = extent(
            graph
                .points
                .iter()
                .take(rows)
                .flat_map(|d| d.cells.iter().flatten())
                .map(|v| v.abs()),
        );
        let totals = graph.rollup.iter().filter(|_| pivot);
        for (ix, p) in graph.points.iter().take(rows).chain(totals).enumerate() {
            let top = 34. + height * ix as f32;
            let total = ix == rows;
            self.name(
                (103., top + height / 2.),
                &p.label,
                (13, 98.),
                12.,
                if total { Ink::Series(0) } else { Ink::Text },
                1.,
            );
            for col in 0..columns {
                let x = left(col);
                let summary = col == graph.series.len();
                let cell = if summary {
                    Some(p.value)
                } else {
                    p.cells.get(col).copied().flatten()
                };
                let color = if cell.is_some_and(|v| v < 0.) {
                    Ink::Negative
                } else {
                    Ink::Series(0)
                };
                let weight = if peak > base {
                    cell.map_or(0., |v| {
                        ((v.abs() - base) / (peak - base)).clamp(0., 1.) as f32
                    })
                } else {
                    0.5
                };
                let opacity = if !pivot {
                    0.08 + 0.46 * weight
                } else if summary || total {
                    0.11
                } else {
                    0.03
                };
                self.rect(
                    (x, top),
                    (width - 2., height - 2.),
                    if cell.is_some() { color } else { Ink::Grid },
                    if cell.is_none() { 0.28 } else { opacity },
                    p,
                );
                if total || cell.is_none() {
                    if let Some(path) = self.paths.last_mut() {
                        path.datum = None;
                    }
                } else if !summary {
                    self.last_series(p, col);
                }
                let text = cell.map_or_else(|| "—".to_owned(), |n| cell_text(n, limit));
                self.label(
                    (x + width / 2. - 1., top + height / 2. - 1.),
                    text,
                    if width < 62. { 10. } else { 12. },
                    if cell.is_none() {
                        Ink::Label
                    } else {
                        Ink::Text
                    },
                    0.5,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_should_give_each_legend_name_the_room_of_its_text() {
        let names = |names: &[&str]| names.iter().map(|&n| n.to_owned()).collect::<Vec<_>>();
        let starts = legend_starts(&names(&["Completed", "Paid", "Pending"]));
        assert_eq!(starts.len(), 3);
        assert_eq!(starts[0], LEFT);
        assert!(starts[1] - starts[0] > starts[2] - starts[1]);
        // Equal names stay in equal columns.
        let even = legend_starts(&names(&["2024", "2025"]));
        assert_eq!(even[1] - even[0], (RIGHT - LEFT) / 2.);
        // Too long for one line, or too many.
        assert!(
            legend_starts(&names(&["a name that is long enough to fill the line"; 3])).is_empty()
        );
        assert!(legend_starts(&names(&["a"; 6])).is_empty());
        assert!(legend_starts(&[]).is_empty());
    }
}
