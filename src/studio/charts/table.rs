//! Tabular data, tooltips and file exports use the same ordered measures.
use anyhow::Result;

use super::{Axis, Datum, Detail, Graph, Kind, Metric, Spec, decimal, scene::group_name};
use crate::i18n::{tf, tr};

fn field(fields: &[String], ix: usize) -> &str {
    fields.get(ix).map_or("—", String::as_str)
}

/// Names a statistic of one measure in the word order of the interface language.
fn measured(measure: &str, metric: Metric) -> String {
    tf!("{measure} {}", "{} of {measure}", metric.label())
}

impl Axis {
    fn title(self, fields: &[String]) -> String {
        match self.metric {
            Metric::Count => self.metric.label().to_owned(),
            metric => measured(field(fields, self.measure), metric),
        }
    }
}

impl Spec {
    fn primary(&self, fields: &[String]) -> String {
        if !self.formula.is_empty() {
            return measured(&self.formula, self.metric);
        }
        Axis {
            metric: self.metric,
            measure: self.measure,
        }
        .title(fields)
    }

    pub(super) fn auto_title(&self, fields: &[String]) -> String {
        let dim = field(fields, self.group);
        let measure = if self.formula.is_empty() {
            field(fields, self.measure)
        } else {
            &self.formula
        };
        if let Some(ix) = self.split {
            return format!("{} · {dim} × {}", self.primary(fields), field(fields, ix));
        }
        match self.kind {
            Kind::BoxPlot => tf!(
                "{measure} 分布 · 按 {dim} 分组",
                "Distribution of {measure} · by {dim}"
            ),
            Kind::Candlestick if self.ohlc.is_some() => tf!(
                "开高低收 · 按 {dim} 分组",
                "Open, high, low, close · by {dim}"
            ),
            Kind::Candlestick => tf!(
                "{measure} 行情 · 按 {dim} 分组",
                "{measure} prices · by {dim}"
            ),
            Kind::DualAxis => tf!(
                "{} 与 {} · 按 {dim} 分组",
                "{} and {} · by {dim}",
                self.primary(fields),
                self.secondary_axis().title(fields)
            ),
            _ if self.metric == Metric::Count => tf!("按 {dim} 统计行数", "Row count by {dim}"),
            _ => tf!("{} · 按 {dim} 分组", "{} · by {dim}", self.primary(fields)),
        }
    }
}

impl Graph {
    pub(crate) fn metrics(&self) -> Vec<String> {
        if !self.series.is_empty() {
            let mut labels = self
                .series
                .iter()
                .map(|name| group_name(name).to_owned())
                .collect::<Vec<_>>();
            labels.push(tf!(
                "汇总 · {}",
                "Summary · {}",
                self.spec.primary(&self.fields)
            ));
            return labels;
        }
        match self.spec.kind {
            Kind::Candlestick => [tr("开盘"), tr("最高"), tr("最低"), tr("收盘")]
                .map(str::to_owned)
                .to_vec(),
            Kind::BoxPlot => [
                tr("最小值"),
                tr("下四分位"),
                tr("中位数"),
                tr("上四分位"),
                tr("最大值"),
            ]
            .map(str::to_owned)
            .to_vec(),
            Kind::DualAxis => vec![
                tf!("左 · {}", "Left · {}", self.spec.primary(&self.fields)),
                tf!(
                    "右 · {}",
                    "Right · {}",
                    self.spec.secondary_axis().title(&self.fields)
                ),
                tr("右轴行数").into(),
            ],
            _ => vec![self.spec.primary(&self.fields)],
        }
    }

    pub(crate) fn axis_labels(&self) -> (String, String) {
        (
            self.spec.primary(&self.fields),
            self.spec.secondary_axis().title(&self.fields),
        )
    }

    pub(super) fn column_titles(&self) -> Vec<String> {
        let mut titles = vec![field(&self.fields, self.spec.group).to_owned()];
        titles.extend(self.metrics());
        titles.push(
            if self.spec.kind == Kind::DualAxis {
                tr("左轴行数")
            } else {
                tr("参与行数")
            }
            .to_owned(),
        );
        titles
    }

    pub(crate) fn csv(&self) -> Result<String> {
        self.validate()?;
        let mut out = csv::Writer::from_writer(Vec::new());
        out.write_record(self.column_titles())?;
        for p in self.points.iter().chain(&self.rollup) {
            out.write_record(p.record(false))?;
        }
        Ok(String::from_utf8(out.into_inner()?)?)
    }

    pub(crate) fn value_label(&self, point: &Datum) -> String {
        let fields = self
            .metrics()
            .into_iter()
            .zip(point.values(true))
            .map(|(name, value)| format!("{name} {value}"))
            .collect::<Vec<_>>()
            .join("  ·  ");
        format!("{}  ·  {fields}", group_name(&point.label))
    }
}

impl Datum {
    pub(crate) fn values(&self, display: bool) -> Vec<String> {
        let fmt = |n: f64| if display { decimal(n) } else { n.to_string() };
        if !self.cells.is_empty() {
            let mut values = self
                .cells
                .iter()
                .map(|cell| {
                    cell.map_or_else(
                        || {
                            if display {
                                "—".to_owned()
                            } else {
                                String::new()
                            }
                        },
                        fmt,
                    )
                })
                .collect::<Vec<_>>();
            values.push(fmt(self.value));
            return values;
        }
        match self.detail {
            Detail::Scalar => vec![fmt(self.value)],
            Detail::Dual { value, count } => vec![
                fmt(self.value),
                value.map_or_else(|| if display { "—".into() } else { String::new() }, fmt),
                count.to_string(),
            ],
            Detail::BoxPlot { min, q1, q3, max } => {
                vec![fmt(min), fmt(q1), fmt(self.value), fmt(q3), fmt(max)]
            }
            Detail::Candle { open, high, low } => {
                vec![fmt(open), fmt(high), fmt(low), fmt(self.value)]
            }
        }
    }

    pub(super) fn record(&self, display: bool) -> Vec<String> {
        let mut values = vec![group_name(&self.label).to_owned()];
        values.extend(self.values(display));
        values.push(self.count.to_string());
        values
    }
}
