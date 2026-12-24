//! Aggregations shared by the chart editor, refreshes and saved dashboards.
//! A candlestick keeps only its extrema and the first and last observations.
//! Axis values are computed independently so a missing value never becomes a zero.
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashSet},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{Datum, Graph, Kind, Metric, Order, Spec, formula::Formula, key, number};
use crate::{
    db::value::DbValue,
    i18n::{tf, tr},
};

pub(super) const MAX_SERIES: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Axis {
    pub(crate) metric: Metric,
    pub(crate) measure: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Ohlc {
    pub(crate) open: usize,
    pub(crate) high: usize,
    pub(crate) low: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Detail {
    #[default]
    Scalar,
    Dual {
        value: Option<f64>,
        count: usize,
    },
    BoxPlot {
        min: f64,
        q1: f64,
        q3: f64,
        max: f64,
    },
    Candle {
        open: f64,
        high: f64,
        low: f64,
    },
}

fn bounded(value: f64) -> bool {
    value.is_finite() && value.abs() <= 1e30
}

impl Detail {
    pub(super) fn is_scalar(&self) -> bool {
        matches!(self, Self::Scalar)
    }

    pub(super) fn valid(self, kind: Kind, primary: f64, limit: usize) -> bool {
        if !bounded(primary) {
            return false;
        }
        match (kind, self) {
            (Kind::DualAxis, Self::Dual { value, count }) => {
                count <= limit && (count == 0) == value.is_none() && value.is_none_or(bounded)
            }
            (Kind::BoxPlot, Self::BoxPlot { min, q1, q3, max }) => {
                [min, q1, q3, max].into_iter().all(bounded)
                    && min <= q1
                    && q1 <= primary
                    && primary <= q3
                    && q3 <= max
            }
            (Kind::Candlestick, Self::Candle { open, high, low }) => {
                [open, high, low].into_iter().all(bounded)
                    && low <= open.min(primary)
                    && open.max(primary) <= high
            }
            (Kind::DualAxis | Kind::BoxPlot | Kind::Candlestick, _) => false,
            (_, Self::Scalar) => true,
            _ => false,
        }
    }
}

impl Spec {
    pub(crate) fn with_formula(&self, formula: String, fields: &[String]) -> Result<Self> {
        let mut spec = self.clone();
        if !formula.is_empty() && spec.metric == Metric::Count {
            spec.metric = Metric::Sum;
        }
        spec.formula = formula;
        spec.prepare(fields)?;
        Ok(spec)
    }

    pub(crate) fn secondary_axis(&self) -> Axis {
        self.secondary.unwrap_or(Axis {
            metric: Metric::Count,
            measure: self.measure,
        })
    }

    pub(crate) fn set_kind(&mut self, kind: Kind, fields: &[String]) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.secondary = None;
        self.ohlc = None;
        self.sequence = None;
        self.split = None;
        if kind.uses_series() {
            self.split = self.suggest_series(fields);
            if kind == Kind::Stacked && !matches!(self.metric, Metric::Sum | Metric::Count) {
                self.metric = Metric::Sum;
            }
        }
        match kind {
            Kind::Pareto => self.order = Order::Desc,
            Kind::Candlestick => {
                self.formula.clear();
                self.order = Order::Label;
                let find = |names: &[&str]| {
                    names
                        .iter()
                        .find_map(|n| fields.iter().position(|s| s.eq_ignore_ascii_case(n)))
                };
                if let Some(group) =
                    find(&["day", "date", "time", "timestamp", tr("日期"), tr("时间")])
                {
                    self.group = group;
                    self.bucket = super::Bucket::Category;
                }
                if let (Some(open), Some(high), Some(low), Some(close)) = (
                    find(&["open", tr("开盘"), tr("开盘价")]),
                    find(&["high", tr("最高"), tr("最高价")]),
                    find(&["low", tr("最低"), tr("最低价")]),
                    find(&["close", tr("收盘"), tr("收盘价")]),
                ) {
                    self.measure = close;
                    self.ohlc = Some(Ohlc { open, high, low });
                }
            }
            _ => {}
        }
    }

    pub(crate) fn suggest_series(&self, fields: &[String]) -> Option<usize> {
        let preferred = [
            "channel",
            "status",
            "type",
            "category",
            "region",
            "city",
            tr("渠道"),
            tr("分类"),
            tr("区域"),
            tr("状态"),
        ];
        let options = || {
            fields
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != self.group && *i != self.measure)
        };
        options()
            .find(|(_, name)| preferred.iter().any(|n| name.eq_ignore_ascii_case(n)))
            .or_else(|| options().find(|(_, name)| !name.eq_ignore_ascii_case("id")))
            .or_else(|| options().next())
            .map(|(i, _)| i)
            .or_else(|| (self.measure != self.group).then_some(self.measure))
    }

    pub(super) fn prepare(&self, fields: &[String]) -> Result<Option<Formula>> {
        ensure!(fields.get(self.group).is_some(), tr("请选择分组字段"));
        ensure!(fields.get(self.measure).is_some(), tr("请选择指标字段"));
        ensure!(
            self.kind.uses_series() == self.split.is_some(),
            tr("请选择一个系列字段")
        );
        if let Some(index) = self.split {
            ensure!(
                index != self.group && index < fields.len(),
                tr("系列字段和分组字段需要分别选择")
            );
        }
        ensure!(
            self.kind != Kind::Stacked || matches!(self.metric, Metric::Sum | Metric::Count),
            tr("堆叠图只支持求和或行数")
        );
        if let Some(axis) = self.secondary {
            ensure!(
                self.kind == Kind::DualAxis && fields.get(axis.measure).is_some(),
                tr("请检查右轴字段")
            );
        }
        if let Some(ohlc) = self.ohlc {
            let indices = [ohlc.open, ohlc.high, ohlc.low, self.measure];
            ensure!(
                self.kind == Kind::Candlestick
                    && indices.iter().all(|&i| fields.get(i).is_some())
                    && indices
                        .iter()
                        .enumerate()
                        .all(|(i, a)| indices.iter().take(i).all(|b| a != b)),
                tr("开盘、最高、最低和收盘需要四个不同的数值字段。")
            );
        }
        if let Some(ix) = self.sequence {
            ensure!(
                self.kind == Kind::Candlestick && fields.get(ix).is_some(),
                tr("请检查行情排序字段")
            );
        }
        ensure!(
            (1..=100).contains(&self.limit),
            tr("分组上限必须在 1 到 100 之间")
        );
        ensure!(self.filter.len() <= 4096, tr("分组筛选内容过长"));
        if self.formula.is_empty() {
            return Ok(None);
        }
        ensure!(
            self.kind != Kind::Candlestick
                && (self.metric != Metric::Count || self.kind == Kind::BoxPlot),
            tr("当前统计方式不支持计算字段")
        );
        Formula::parse(&self.formula, fields).map(Some)
    }
}

#[derive(Default)]
struct Summary {
    count: usize,
    values: Vec<f64>,
    distinct: HashSet<String>,
}

fn numeric(value: &DbValue, fields: &[String], ix: usize) -> Result<f64> {
    let name = fields.get(ix).context(tr("数值字段不存在"))?;
    number(value).filter(|n| bounded(*n)).with_context(|| {
        tf!(
            "字段 {name} 需要绝对值不超过 10³⁰ 的有限数值。",
            "Column {name} needs finite numbers with an absolute value of at most 10³⁰."
        )
    })
}

impl Summary {
    fn push(
        &mut self,
        row: &[DbValue],
        fields: &[String],
        axis: Axis,
        computed: Option<&DbValue>,
    ) -> Result<()> {
        let v = computed
            .or_else(|| row.get(axis.measure))
            .context(tr("记录缺少指标字段"))?;
        match axis.metric {
            Metric::Count => {}
            Metric::Distinct => {
                if !matches!(v, DbValue::Null) {
                    self.distinct.insert(key(v)?);
                }
            }
            _ if matches!(v, DbValue::Null) => return Ok(()),
            _ => self.values.push(numeric(v, fields, axis.measure)?),
        }
        self.count = self.count.saturating_add(1);
        Ok(())
    }

    fn value(&mut self, metric: Metric) -> Result<Option<f64>> {
        if self.count == 0 {
            return Ok(None);
        }
        let result = match metric {
            Metric::Count => self.count as f64,
            Metric::Distinct => self.distinct.len() as f64,
            Metric::Sum => self.values.iter().sum(),
            Metric::Average => self.values.iter().sum::<f64>() / self.count as f64,
            Metric::Min => self
                .values
                .iter()
                .copied()
                .reduce(f64::min)
                .context(tr("缺少最小值"))?,
            Metric::Max => self
                .values
                .iter()
                .copied()
                .reduce(f64::max)
                .context(tr("缺少最大值"))?,
            Metric::Median => {
                self.values.sort_unstable_by(f64::total_cmp);
                quartile(&self.values, 2)?
            }
        };
        ensure!(bounded(result), tr("汇总数值过大，请缩小数值范围"));
        Ok(Some(result))
    }
}

/// Continuous quartiles interpolate at (n - 1) * k / 4, matching percentile_cont.
fn quartile(sorted: &[f64], k: usize) -> Result<f64> {
    let scaled = sorted.len().saturating_sub(1).saturating_mul(k);
    let low = *sorted.get(scaled / 4).context(tr("无法计算分位数"))?;
    let high = *sorted
        .get(scaled.div_ceil(4))
        .context(tr("无法计算分位数"))?;
    Ok(match scaled % 4 {
        1 => low.midpoint(low.midpoint(high)),
        2 => low.midpoint(high),
        3 => high.midpoint(low.midpoint(high)),
        _ => low,
    })
}

#[derive(Clone, Copy)]
enum Sequence<'a> {
    Input,
    Integer(i64),
    Number(f64),
    Text(&'a str),
}

impl<'a> Sequence<'a> {
    fn read(row: &'a [DbValue], ix: Option<usize>) -> Result<Self> {
        let Some(ix) = ix else { return Ok(Self::Input) };
        match row.get(ix) {
            Some(DbValue::Int(n)) => Ok(Self::Integer(*n)),
            Some(DbValue::Float(n)) if n.is_finite() => Ok(Self::Number(*n)),
            Some(DbValue::Text(s) | DbValue::DateTime(s)) if (1..=512).contains(&s.len()) => {
                Ok(Self::Text(s))
            }
            _ => bail!(tr("行情排序字段需要非空的时间、数字或短文本。")),
        }
    }

    fn compare(self, other: Self) -> Result<Ordering> {
        Ok(match (self, other) {
            (Self::Input, Self::Input) => Ordering::Equal,
            (Self::Integer(a), Self::Integer(b)) => a.cmp(&b),
            (Self::Number(a), Self::Number(b)) => a.total_cmp(&b),
            (Self::Text(a), Self::Text(b)) => a.cmp(b),
            _ => bail!(tr("同一分组的行情排序值类型不一致。")),
        })
    }
}

struct Candle<'a> {
    first: Sequence<'a>,
    last: Sequence<'a>,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
}

impl<'a> Candle<'a> {
    fn read(spec: &Spec, row: &'a [DbValue], fields: &[String]) -> Result<Option<Self>> {
        let price = |ix: usize| match row.get(ix).context(tr("记录缺少价格字段"))? {
            DbValue::Null => Ok(None),
            v => numeric(v, fields, ix).map(Some),
        };
        let close = price(spec.measure)?;
        let (open, high, low) = if let Some(cols) = spec.ohlc {
            (price(cols.open)?, price(cols.high)?, price(cols.low)?)
        } else {
            (close, close, close)
        };
        if [open, high, low, close].iter().all(Option::is_none) {
            return Ok(None);
        }
        let (Some(open), Some(high), Some(low), Some(close)) = (open, high, low, close) else {
            bail!(tr("一条行情的开盘、最高、最低和收盘价不完整。"));
        };
        ensure!(
            low <= open.min(close) && high >= open.max(close),
            tr("最高价或最低价超出合理范围，请检查四个价格字段的对应关系。")
        );
        let first = Sequence::read(row, spec.sequence)?;
        Ok(Some(Self {
            first,
            last: first,
            open,
            high,
            low,
            close,
        }))
    }

    fn combine(&mut self, next: Self) -> Result<()> {
        if next.first.compare(self.first)?.is_lt() {
            self.first = next.first;
            self.open = next.open;
        }
        if !next.last.compare(self.last)?.is_lt() {
            self.last = next.last;
            self.close = next.close;
        }
        self.low = self.low.min(next.low);
        self.high = self.high.max(next.high);
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Group<'a> {
    label: String,
    primary: Summary,
    secondary: Summary,
    cells: BTreeMap<usize, Summary>,
    candle: Option<Candle<'a>>,
}

impl<'a> Group<'a> {
    pub(super) fn new(label: String) -> Self {
        Self {
            label,
            ..Self::default()
        }
    }

    pub(super) fn push(
        &mut self,
        spec: &Spec,
        fields: &[String],
        row: &'a [DbValue],
        series: Option<usize>,
        computed: Option<&DbValue>,
    ) -> Result<()> {
        if spec.kind == Kind::Candlestick {
            if let Some(observation) = Candle::read(spec, row, fields)? {
                if let Some(candle) = self.candle.as_mut() {
                    candle.combine(observation)?;
                } else {
                    self.candle = Some(observation);
                }
                self.primary.count = self.primary.count.saturating_add(1);
            }
            return Ok(());
        }
        let axis = Axis {
            metric: if spec.kind == Kind::BoxPlot {
                Metric::Median
            } else {
                spec.metric
            },
            measure: spec.measure,
        };
        self.primary.push(row, fields, axis, computed)?;
        if let Some(id) = series {
            self.cells
                .entry(id)
                .or_default()
                .push(row, fields, axis, computed)?;
        }
        if spec.kind == Kind::DualAxis {
            self.secondary
                .push(row, fields, spec.secondary_axis(), None)?;
        }
        Ok(())
    }

    pub(super) fn finish(mut self, spec: &Spec, ids: &[usize]) -> Result<Option<Datum>> {
        let count = self.primary.count;
        if count == 0 {
            return Ok(None);
        }
        let (value, detail) = match spec.kind {
            Kind::Candlestick => {
                let c = self.candle.context(tr("行情数据不完整"))?;
                (
                    c.close,
                    Detail::Candle {
                        open: c.open,
                        high: c.high,
                        low: c.low,
                    },
                )
            }
            Kind::BoxPlot => {
                let median = self
                    .primary
                    .value(Metric::Median)?
                    .context(tr("没有可用数值"))?;
                let sorted = &self.primary.values;
                (
                    median,
                    Detail::BoxPlot {
                        min: quartile(sorted, 0)?,
                        q1: quartile(sorted, 1)?,
                        q3: quartile(sorted, 3)?,
                        max: quartile(sorted, 4)?,
                    },
                )
            }
            _ => {
                let Some(value) = self.primary.value(spec.metric)? else {
                    return Ok(None);
                };
                let detail = if spec.kind == Kind::DualAxis {
                    Detail::Dual {
                        value: self.secondary.value(spec.secondary_axis().metric)?,
                        count: self.secondary.count,
                    }
                } else {
                    Detail::Scalar
                };
                (value, detail)
            }
        };
        let cells = ids
            .iter()
            .map(|id| match self.cells.get_mut(id) {
                Some(summary) => summary.value(spec.metric),
                None => Ok(None),
            })
            .collect::<Result<Vec<_>>>()?;
        let cell_counts = ids
            .iter()
            .map(|id| self.cells.get(id).map_or(0, |s| s.count))
            .collect();
        Ok(Some(Datum {
            cell_counts,
            cells,
            label: self.label,
            value,
            count,
            rank: 0,
            detail,
        }))
    }
}

impl Graph {
    pub(super) fn validate_series(&self) -> Result<()> {
        let n = self.series.len();
        ensure!(
            n <= MAX_SERIES
                && self.series.iter().all(|s| !s.is_empty() && s.len() <= 2060)
                && self
                    .series
                    .windows(2)
                    .all(|pair| matches!(pair,[a,b] if a < b)),
            tr("系列名称无效或重复")
        );
        let split = self.spec.kind.uses_series();
        ensure!(
            if split {
                self.points.is_empty() || n > 0
            } else {
                n == 0
            },
            tr("系列字段和图表类型不匹配")
        );
        ensure!(
            self.rollup.is_some() == (split && !self.points.is_empty()),
            tr("缺少系列汇总")
        );
        if let Some(total) = &self.rollup {
            ensure!(
                total.count == self.used
                    && total.label == "全部分组"
                    && total.rank == 0
                    && total.detail.is_scalar()
                    && bounded(total.value),
                tr("系列汇总数值无效")
            );
        }
        for p in self.points.iter().chain(&self.rollup) {
            ensure!(
                p.cells.len() == n
                    && p.cell_counts.len() == n
                    && (!split
                        || p.cell_counts
                            .iter()
                            .try_fold(0usize, |a, &b| a.checked_add(b))
                            == Some(p.count))
                    && p.cells
                        .iter()
                        .zip(&p.cell_counts)
                        .all(|(v, &n)| v.is_some() == (n > 0))
                    && p.cells.iter().flatten().all(|v| bounded(*v))
                    && (!split || p.cells.iter().any(Option::is_some)),
                tr("系列缺少数据或包含无效值")
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::{
        DatabaseKind, Sample, Source,
        charts::{
            filter::{Filter, Operator},
            scene::Hit,
        },
        checks::scratch,
        demo,
    };

    #[tokio::test]
    async fn test_should_aggregate_independent_axes_quartiles_and_prices() -> Result<()> {
        exercise(&demo().await?).await
    }

    #[tokio::test]
    #[ignore = "uses a disposable server started by make test-docker"]
    async fn test_should_match_advanced_charts_to_live_sql() -> Result<()> {
        exercise(&scratch("TABULA_TEST_STUDIO_URI").await?).await
    }

    async fn exercise(db: &Source) -> Result<()> {
        // SQL Server rounds the average of integers toward zero.
        let price = if db.kind == DatabaseKind::SqlServer {
            "FLOAT"
        } else {
            "INT"
        };
        db.driver
            .execute_sql(&format!(
                "CREATE TABLE qa_chart_ticks (id INT PRIMARY KEY, venue VARCHAR(20), price \
                 {price}, lots INT)"
            ))
            .await?;
        db.driver
            .execute_sql(
                "INSERT INTO qa_chart_ticks VALUES \
                 (1,'A',9,30),(2,'A',3,10),(3,'A',5,NULL),(4,'A',11,26),(5,'A',NULL,14),(6,'B',-8,\
                 NULL)",
            )
            .await?;
        let rows = db
            .rows("SELECT * FROM qa_chart_ticks ORDER BY id DESC")
            .await?;
        let sample = Sample::new("ticks".into(), rows, 100);
        let mut spec = Spec::suggest(&sample);
        spec.group = 1;
        spec.measure = 2;
        spec.metric = Metric::Average;
        let plot = |spec: &Spec| -> Result<Graph> {
            let chart = spec.plot(&sample, Some("qa_chart_ticks".into()), 100, "")?;
            chart.validate()?;
            let encoded = serde_json::to_vec(&chart)?;
            let restored: Graph = serde_json::from_slice(&encoded)?;
            restored.validate()?;
            assert_eq!(chart.csv()?, restored.csv()?);
            Ok(restored)
        };
        let fields = plot(&spec)?.fields;
        let computed = spec.with_formula("price * COALESCE(lots, 1)".into(), &fields)?;
        let derived = plot(&computed)?;
        let expected = db
            .rows("SELECT AVG(price * COALESCE(lots,1)) FROM qa_chart_ticks WHERE venue='A'")
            .await?;
        assert_eq!(
            derived.points.first().map(|p| p.value),
            expected
                .rows
                .first()
                .and_then(|r| r.first())
                .and_then(number)
        );
        assert!(derived.csv()?.contains("price * COALESCE(lots, 1)"));
        assert!(
            spec.with_formula("price + missing".into(), &fields)
                .is_err()
        );
        spec.set_kind(Kind::DualAxis, &fields);
        spec.secondary = Some(Axis {
            metric: Metric::Sum,
            measure: 3,
        });
        let dual = plot(&spec)?;
        let row = db
            .rows(
                "SELECT AVG(price), SUM(lots), COUNT(price), COUNT(lots) FROM qa_chart_ticks \
                 WHERE venue='A'",
            )
            .await?;
        let metrics = row
            .rows
            .first()
            .context("SQL aggregate missing")?
            .iter()
            .filter_map(number)
            .collect::<Vec<_>>();
        assert_eq!(metrics, [7., 80., 4., 4.]);
        let p = dual.points.first().context("first venue")?;
        assert_eq!(p.value, metrics[0]);
        assert_eq!(p.count, 4);
        assert_eq!(
            p.detail,
            Detail::Dual {
                value: Some(metrics[1]),
                count: 4
            }
        );
        assert_eq!(
            dual.points[1].detail,
            Detail::Dual {
                value: None,
                count: 0
            }
        );
        assert!(dual.csv()?.contains("B,-8,,0,1"));
        spec.set_kind(Kind::BoxPlot, &fields);
        let mut boxes = plot(&spec)?;
        assert_eq!(boxes.points[0].values(true), ["3", "4.5", "7", "9.5", "11"]);
        assert_eq!(boxes.points[1].values(true), ["-8"; 5]);
        boxes.points[0].value = 19.;
        assert!(boxes.validate().is_err());
        spec.set_kind(Kind::Candlestick, &fields);
        spec.sequence = Some(0);
        let candle = plot(&spec)?;
        assert_eq!(candle.points[0].values(true), ["9", "11", "3", "11"]);
        spec.sequence = None;
        let reversed = plot(&spec)?;
        assert_eq!(reversed.points[0].values(true), ["11", "11", "3", "9"]);
        spec.sequence = Some(8);
        assert!(plot(&spec).is_err());
        verify_series(db).await?;
        db.driver.execute_sql("DROP TABLE qa_chart_ticks").await?;
        Ok(())
    }

    async fn verify_series(db: &Source) -> Result<()> {
        let rows = db
            .rows(
                "SELECT venue,price,CASE WHEN lots < 20 THEN 'Small' WHEN lots >= 20 THEN 'Large' \
                 ELSE NULL END AS category FROM qa_chart_ticks ORDER BY id",
            )
            .await?;
        let sample = Sample::new("ticks".into(), rows, 100);
        let fields = sample
            .set
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>();
        let mut spec = Spec::suggest(&sample);
        spec.group = 0;
        spec.measure = 1;
        spec.metric = Metric::Average;
        spec.set_kind(Kind::Pivot, &fields);
        assert_eq!(spec.split, Some(2));
        let plot = |spec: &Spec| spec.plot(&sample, Some("ticks".into()), 100, "");
        let pivot = plot(&spec)?;
        pivot.validate()?;
        assert_eq!(pivot.series, ["Large", "Small", "（NULL）"]);
        let sql = db
            .rows(
                "SELECT venue,AVG(CASE WHEN lots>=20 THEN price END),AVG(CASE WHEN lots<20 THEN \
                 price END),AVG(CASE WHEN lots IS NULL THEN price END),AVG(price) FROM \
                 qa_chart_ticks GROUP BY venue ORDER BY venue",
            )
            .await?;
        assert_eq!(pivot.points.len(), sql.rows.len());
        for (p, r) in pivot.points.iter().zip(sql.rows.iter()) {
            assert_eq!(
                Some(p.label.as_str()),
                r.first().map(DbValue::display).as_deref()
            );
            assert_eq!(
                p.cells,
                r.iter().skip(1).take(3).map(number).collect::<Vec<_>>()
            );
            assert_eq!(Some(p.value), r.last().and_then(number));
        }
        let total_sql = db
            .rows(
                "SELECT AVG(price),AVG(CASE WHEN lots IS NULL THEN price END) FROM qa_chart_ticks",
            )
            .await?;
        let total = pivot.rollup.as_ref().context("missing total")?;
        let grand = total_sql.rows.first().context("missing SQL total")?;
        assert_eq!(Some(total.value), grand.first().and_then(number));
        assert_eq!(
            total.cells.last().copied().flatten(),
            grand.last().and_then(number)
        );
        assert_eq!(total.value, 4.);
        assert_eq!(total.cell_counts, [2, 1, 2]);
        assert!(pivot.csv()?.contains("B,,,-8,-8,1"));
        let hit = Hit {
            rank: 1,
            series: Some(2),
        };
        let filters = Filter::for_hit(&pivot, hit)?;
        assert_eq!(filters.len(), 2);
        assert_eq!(filters.last().map(|f| f.operator), Some(Operator::Null));
        assert!(
            Filter::for_hit(
                &pivot,
                Hit {
                    rank: 1,
                    series: Some(0)
                }
            )
            .is_err()
        );
        for kind in [
            Kind::Pivot,
            Kind::Matrix,
            Kind::MultiLine,
            Kind::Clustered,
            Kind::Stacked,
        ] {
            spec.set_kind(kind, &fields);
            let graph = plot(&spec)?;
            graph.validate()?;
            let scene = graph.scene();
            let path = scene
                .paths
                .iter()
                .find(|path| path.datum == Some(hit))
                .context("missing marker")?;
            let n = path.points.len() as f32;
            let (x, y) = path
                .points
                .iter()
                .fold((0., 0.), |(x, y), p| (x + p.0, y + p.1));
            assert_eq!(scene.datum_at((x / n, y / n)), Some(hit));
            let mut restored: Graph = serde_json::from_slice(&serde_json::to_vec(&graph)?)?;
            restored.validate()?;
            restored.series.pop();
            assert!(restored.validate().is_err());
        }
        spec.set_kind(Kind::Pivot, &fields);
        spec.metric = Metric::Distinct;
        spec.measure = 0;
        spec.limit = 1;
        let distinct = plot(&spec)?;
        assert_eq!(distinct.points.len(), 1);
        assert_eq!(distinct.rollup.as_ref().map(|d| d.value), Some(2.));
        spec.split = Some(0);
        assert!(plot(&spec).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_should_map_ohlc_and_reject_partial_or_impossible_candles() -> Result<()> {
        let db = demo().await?;
        let fields = ["day", "open", "high", "low", "close"].map(str::to_owned);
        for (price, valid) in [("9", true), ("6", false), ("12", false), ("NULL", false)] {
            let sql = format!(
                "SELECT '2026-10-01' AS day, 8 AS open, 11 AS high, 7 AS low, {price} AS close"
            );
            let sample = Sample::new("prices".into(), db.rows(&sql).await?, 10);
            let mut spec = Spec::suggest(&sample);
            spec.set_kind(Kind::Candlestick, &fields);
            assert!(spec.ohlc.is_some());
            let graph = spec.plot(&sample, None, 10, "");
            assert_eq!(graph.is_ok(), valid);
            if valid {
                let mut graph = graph?;
                assert_eq!(graph.points[0].values(false), ["8", "11", "7", "9"]);
                graph.spec.measure = 2;
                assert!(graph.validate().is_err());
                graph.spec.measure = 4;
                graph.spec.kind = Kind::Columns;
                assert!(graph.validate().is_err());
            }
        }
        Ok(())
    }
}
