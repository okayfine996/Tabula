//! Local chart aggregation and saved dashboard snapshots. A saved graph
//! contains aggregates, not raw rows, SQL text or database credentials.
use std::{
    collections::{BTreeMap, HashMap},
    sync::atomic::{AtomicUsize, Ordering},
};

use anyhow::{Context, Result, ensure};
pub(crate) use measure::{Axis, Detail, Ohlc};
use measure::{Group, MAX_SERIES};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::{Sample, decimal, number, short_value};
use crate::{
    db::value::DbValue,
    i18n::{count_text, tf, tr},
};

pub mod board;
mod export;
pub(crate) mod filter;
mod formula;
mod measure;
pub(crate) mod note;
pub mod scene;
pub(crate) mod slicer;
mod table;

macro_rules! choices{
    ($name:ident,$($item:ident => $label:literal),+ $(,)?)=>{
        #[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize,Deserialize)]
        pub enum $name{$($item),+}
        impl $name {
            pub const ALL:&'static [Self]=&[$(Self::$item),+];
            pub fn label(self)->&'static str{match self{$(Self::$item=>tr($label)),+}}
            pub fn labels()->Vec<String>{Self::ALL.iter().map(|o|o.label().to_owned()).collect()}
        }
    }
}
choices!(Kind,
    Columns=>"柱状图",
    DualAxis=>"双轴图",
    BoxPlot=>"箱线图",
    Candlestick=>"K 线图",
    Clustered=>"分组柱状图",
    Stacked=>"堆叠柱状图",
    MultiLine=>"多系列折线",
    Matrix=>"二维热力图",
    Pivot=>"数据透视表",
    Bars=>"条形图",
    Line=>"折线图",
    Step=>"阶梯图",
    Area=>"面积图",
    Pie=>"饼图",
    Ring=>"环形图",
    Radar=>"雷达图",
    Funnel=>"漏斗图",
    Heat=>"热力图",
    Waterfall=>"瀑布图",
    Scatter=>"散点图",
    Bubble=>"气泡图",
    Lollipop=>"棒棒糖图",
    Pareto=>"帕累托图",
    Polar=>"玫瑰图",
    Treemap=>"矩形树图",
    Gauge=>"占比仪表",
    Pyramid=>"金字塔图",
    Score=>"指标卡",
    Table=>"汇总表",
);
choices!(Metric, Count=>"行数",Sum=>"求和",Average=>"平均值",Min=>"最小值",Max=>"最大值",Median=>"中位数",Distinct=>"去重计数");
choices!(Order, Desc=>"指标降序",Asc=>"指标升序",Label=>"分组顺序",Input=>"原始顺序");
choices!(Bucket, Category=>"原始值",Day=>"按日期",Week=>"按周",Month=>"按月",Year=>"按年");

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Spec {
    pub kind: Kind,
    pub group: usize,
    pub measure: usize,
    pub metric: Metric,
    pub bucket: Bucket,
    pub order: Order,
    pub limit: usize,
    pub filter: String,
    pub exclude_null: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) secondary: Option<Axis>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ohlc: Option<Ohlc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) sequence: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) split: Option<usize>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) formula: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Datum {
    pub label: String,
    pub value: f64,
    pub count: usize,
    pub rank: usize,
    #[serde(default, skip_serializing_if = "Detail::is_scalar")]
    pub(crate) detail: Detail,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) cells: Vec<Option<f64>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) cell_counts: Vec<usize>,
}
fn next_chart_id() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Where a chart reads its rows. A chart without an origin is a snapshot.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
    Table(String),
    /// One `SELECT` statement.
    Query(String),
}

impl From<&str> for Origin {
    fn from(table: &str) -> Self {
        Self::Table(table.into())
    }
}

impl Origin {
    pub(crate) async fn sample(&self, source: &super::Source, limit: usize) -> Result<Sample> {
        match self {
            Self::Table(name) => source.sample(name, limit).await,
            Self::Query(sql) => source.query_sample(sql, limit).await,
        }
    }

    pub(crate) fn label(&self) -> &str {
        match self {
            Self::Table(name) => name,
            Self::Query(_) => tr("自定义查询"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Graph {
    /// A process-local view key retained across reorders and refreshes.
    #[serde(skip, default = "next_chart_id")]
    pub(crate) identity: usize,
    pub title: String,
    pub spec: Spec,
    pub points: Vec<Datum>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) series: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) rollup: Option<Datum>,
    pub fields: Vec<String>,
    pub source: String,
    pub limit: usize,
    pub table: Option<String>,
    /// The query that supplies the rows, when they do not come from a table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) query: Option<String>,
    pub total_groups: usize,
    pub used: usize,
    pub updated: String,
}

fn key(v: &DbValue) -> Result<String> {
    Ok(match v {
        DbValue::Null => "（NULL）".into(),
        DbValue::Bytes(_) => anyhow::bail!(tr("请使用非二进制字段")),
        DbValue::Text(t) if t.is_empty() => "（空文本）".into(),
        DbValue::Text(t) | DbValue::Json(t) if t.chars().count() > 512 => {
            anyhow::bail!(tr("分组字段含超过 512 个字符的长文本，请改用其他字段"))
        }
        DbValue::Text(t) if t == "（NULL）" || t == "（空文本）" || t.starts_with('\\') => {
            format!("\\{t}")
        }
        _ => v.display(),
    })
}
fn group_label(v: &DbValue, bucket: Bucket) -> Result<String> {
    if bucket == Bucket::Category || matches!(v, DbValue::Null) {
        return key(v);
    }
    let raw = v.display();
    let date = chrono::NaiveDate::parse_from_str(raw.get(..10).unwrap_or(&raw), "%Y-%m-%d")
        .with_context(|| {
            tf!(
                "{} 无法按日期分组，需要 YYYY-MM-DD",
                "{} cannot be grouped by date. It needs YYYY-MM-DD",
                short_value(v)
            )
        })?;
    Ok(date
        .format(match bucket {
            Bucket::Category | Bucket::Day => "%Y-%m-%d",
            Bucket::Week => "%G-W%V",
            Bucket::Month => "%Y-%m",
            Bucket::Year => "%Y",
        })
        .to_string())
}

impl Spec {
    pub(crate) fn latest(&self) -> bool {
        self.kind == Kind::Candlestick && self.order == Order::Label
    }

    pub fn suggest(sample: &Sample) -> Self {
        let names = sample
            .set
            .columns
            .iter()
            .map(|c| c.name.to_lowercase())
            .collect::<Vec<_>>();
        let pick = |options: &[&str]| {
            options
                .iter()
                .find_map(|name| names.iter().position(|n| n == name))
        };
        let group = pick(&[
            "status",
            "city",
            "category",
            "region",
            "type",
            "name",
            tr("地区"),
            tr("分类"),
            tr("状态"),
        ])
        .or_else(|| {
            (0..names.len()).find(|&i| {
                sample
                    .rows()
                    .iter()
                    .take(16)
                    .any(|r| matches!(r.get(i), Some(DbValue::Text(_))))
            })
        })
        .unwrap_or_default();
        let measure = pick(&[
            "amount",
            "total",
            "price",
            "revenue",
            "sales",
            "value",
            tr("金额"),
            tr("数量"),
        ])
        .or_else(|| {
            (0..names.len()).find(|&i| {
                i != group
                    && names[i] != "id"
                    && !names[i].ends_with("_id")
                    && sample
                        .rows()
                        .iter()
                        .take(16)
                        .any(|r| r.get(i).and_then(number).is_some())
            })
        });
        Self {
            kind: Kind::Columns,
            group,
            measure: measure.unwrap_or_default(),
            metric: if measure.is_some() {
                Metric::Sum
            } else {
                Metric::Count
            },
            bucket: Bucket::Category,
            order: Order::Desc,
            limit: 12,
            filter: String::new(),
            exclude_null: false,
            secondary: None,
            ohlc: None,
            sequence: None,
            split: None,
            formula: String::new(),
        }
    }
    pub fn plot(
        &self,
        sample: &Sample,
        origin: Option<Origin>,
        limit: usize,
        title: &str,
    ) -> Result<Graph> {
        self.aggregate(
            sample,
            origin,
            limit,
            title,
            None,
            &CancellationToken::new(),
        )
    }

    fn aggregate(
        &self,
        sample: &Sample,
        origin: Option<Origin>,
        limit: usize,
        title: &str,
        mask: Option<&[bool]>,
        cancel: &CancellationToken,
    ) -> Result<Graph> {
        let fields = sample
            .set
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>();
        let formula = self.prepare(&fields)?;
        let mut groups = Vec::<Group>::new();
        let mut series = BTreeMap::<String, usize>::new();
        let mut rollup = Group::new("全部分组".to_owned());
        let mut labels = HashMap::new();
        let query = self.filter.trim().to_lowercase();

        for (index, row) in sample.rows().iter().enumerate() {
            if index.is_multiple_of(256) {
                super::check_cancel(cancel)?;
            }
            if let Some(mask) = mask
                && !*mask.get(index).context(tr("筛选范围与样本不一致"))?
            {
                continue;
            }
            let value = row.get(self.group).unwrap_or(&DbValue::Null);
            if self.exclude_null && matches!(value, DbValue::Null) {
                continue;
            }
            let label = group_label(value, self.bucket)?;
            if !query.is_empty() && !label.to_lowercase().contains(&query) {
                continue;
            }
            let computed = formula
                .as_ref()
                .map(|calc| calc.evaluate(row))
                .transpose()
                .with_context(|| {
                    tf!(
                        "第 {} 行计算失败",
                        "Could not compute row {}",
                        index.saturating_add(1)
                    )
                })?;
            let series_id = if let Some(index) = self.split {
                let cell = row.get(index).context(tr("记录缺少系列字段"))?;
                if self.exclude_null && matches!(cell, DbValue::Null) {
                    continue;
                }
                let next = series.len();
                let id = *series.entry(key(cell)?).or_insert(next);
                ensure!(
                    id < MAX_SERIES,
                    tf!(
                        "系列数超过 {MAX_SERIES}，请改选类别较少的字段或先在查询中筛选",
                        "There are more than {MAX_SERIES} series. Use a column with fewer \
                         categories or filter the query first"
                    )
                );
                rollup.push(self, &fields, row, Some(id), computed.as_ref())?;
                Some(id)
            } else {
                None
            };
            let ix = *labels.entry(label.clone()).or_insert_with(|| {
                let ix = groups.len();
                groups.push(Group::new(label));
                ix
            });
            let entry = groups.get_mut(ix).context(tr("图表分组不存在"))?;
            entry
                .push(self, &fields, row, series_id, computed.as_ref())
                .with_context(|| tf!("第 {} 行", "Row {}", index.saturating_add(1)))?;
        }
        let (series, ids): (Vec<_>, Vec<_>) = series.into_iter().unzip();
        let rollup = rollup.finish(self, &ids)?;
        let mut points = Vec::new();
        let mut used = 0usize;
        for group in groups {
            if let Some(point) = group.finish(self, &ids)? {
                used = used.saturating_add(point.count);
                points.push(point);
            }
        }
        ensure!(
            !points.is_empty() || origin.is_some() && mask.is_some(),
            tr("没有符合条件的记录")
        );
        match self.order {
            Order::Desc => points.sort_by(|a, b| b.value.total_cmp(&a.value)),
            Order::Asc => points.sort_by(|a, b| a.value.total_cmp(&b.value)),
            Order::Label => {
                if points
                    .iter()
                    .all(|p| p.label.parse::<f64>().is_ok_and(f64::is_finite))
                {
                    points.sort_by(
                        |a, b| match (a.label.parse::<f64>(), b.label.parse::<f64>()) {
                            (Ok(x), Ok(y)) => x.total_cmp(&y),
                            _ => a.label.cmp(&b.label),
                        },
                    );
                } else {
                    points.sort_by(|a, b| a.label.cmp(&b.label));
                }
            }
            Order::Input => {}
        }
        if self.kind == Kind::Pareto {
            points.sort_by(|a, b| b.value.total_cmp(&a.value));
        }
        let total_groups = points.len();
        if self.latest() && total_groups > self.limit {
            points.drain(..total_groups.saturating_sub(self.limit));
        } else {
            points.truncate(self.limit);
        }
        for (i, p) in points.iter_mut().enumerate() {
            p.rank = i;
        }
        if !points.is_empty() {
            self.kind.check(&points)?;
        }
        let title = if title.trim().is_empty() {
            self.auto_title(&fields).chars().take(96).collect()
        } else {
            title.trim().chars().take(96).collect()
        };
        let (table, query) = match origin {
            None => (None, None),
            Some(Origin::Table(name)) => (Some(name), None),
            Some(Origin::Query(sql)) => (None, Some(sql)),
        };
        Ok(Graph {
            identity: next_chart_id(),
            title,
            spec: self.clone(),
            fields,
            source: sample.summary(),
            table,
            query,
            limit,
            total_groups,
            used,
            points,
            series,
            rollup,
            updated: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        })
    }
}
impl Kind {
    pub(crate) fn uses_series(self) -> bool {
        matches!(
            self,
            Self::Clustered | Self::Stacked | Self::MultiLine | Self::Matrix | Self::Pivot
        )
    }

    fn check(self, points: &[Datum]) -> Result<()> {
        ensure!(
            !points.is_empty() && points.len() <= 100,
            tr("分组数量超出范围")
        );
        match self {
            Kind::Radar
            | Kind::Pie
            | Kind::Ring
            | Kind::Funnel
            | Kind::Pareto
            | Kind::Polar
            | Kind::Treemap
            | Kind::Gauge
            | Kind::Pyramid => {
                ensure!(
                    points.iter().all(|p| p.value >= 0.) && points.iter().any(|p| p.value > 0.),
                    tf!(
                        "{} 仅支持非负且总和大于零的指标",
                        "{} supports only non-negative metrics with a sum above zero",
                        self.label()
                    )
                );
                ensure!(
                    self != Kind::Radar || points.len() >= 3,
                    tr("雷达图至少需要 3 个分组")
                );
            }
            Kind::Scatter | Kind::Bubble => ensure!(
                points.iter().all(|d| d
                    .label
                    .parse::<f64>()
                    .is_ok_and(|x| x.is_finite() && x.abs() <= 1e30)),
                tf!(
                    "{}需要数值型分组字段",
                    "{} needs a numeric group column",
                    self.label()
                )
            ),
            _ => {}
        }
        Ok(())
    }
}
impl Graph {
    pub(crate) fn origin(&self) -> Option<Origin> {
        match (&self.table, &self.query) {
            (Some(name), _) => Some(Origin::Table(name.clone())),
            (None, Some(sql)) => Some(Origin::Query(sql.clone())),
            (None, None) => None,
        }
    }

    /// Whether the chart can be refreshed from the database.
    pub(crate) fn live(&self) -> bool {
        self.table.is_some() || self.query.is_some()
    }

    pub fn validate(&self) -> Result<()> {
        self.spec.prepare(&self.fields)?;
        self.validate_series()?;
        ensure!(
            self.title.len() <= 4096
                && self.fields.len() <= 4096
                && self.fields.iter().all(|field| field.len() <= 4096)
                && self.source.len() <= 8192
                && self.updated.len() <= 128
                && self
                    .table
                    .as_ref()
                    .is_none_or(|name| (1..=1024).contains(&name.len()))
                && self
                    .query
                    .as_ref()
                    .is_none_or(|sql| (1..=super::MAX_QUERY).contains(&sql.len()))
                && (1..=50000).contains(&self.limit)
                && self.used <= self.limit
                && self.total_groups <= self.used
                && self.points.len() <= self.spec.limit
                && self.total_groups >= self.points.len()
                && self.points.iter().enumerate().all(|(i, p)| p.rank == i
                    && p.detail.valid(self.spec.kind, p.value, self.limit)
                    && p.count > 0
                    && p.count <= self.limit
                    && p.label.len() <= 2060),
            tr("图表数据不完整，请检查本地看板文件")
        );
        if self.live() && self.used == 0 && self.points.is_empty() && self.total_groups == 0 {
            return Ok(());
        }
        self.spec.kind.check(&self.points)
    }
    pub fn annotation(&self) -> String {
        tf!(
            "{} · {} 行参与 · 显示 {} / {} 组",
            "{} · Rows used: {} · Groups: {} / {}",
            self.source,
            count_text(self.used),
            count_text(self.points.len()),
            count_text(self.total_groups)
        )
    }
}

#[cfg(test)]
mod tests {
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::studio::demo;
    #[tokio::test]
    async fn chart_aggregation_matches_sql_and_uses_iso_weeks() -> Result<()> {
        let db = demo().await?;
        let sample = db.sample("orders", 1000).await?;
        let mut spec = Spec::suggest(&sample);
        let sum = spec.plot(&sample, Some("orders".into()), 1000, "")?;
        assert_eq!(sum.points.len(), 5);
        assert_eq!(sum.used, 425);
        for (p, row) in sum.points.iter().zip(
            db.rows(
                "SELECT status,SUM(amount),COUNT(*) FROM orders GROUP BY status ORDER BY 2 DESC",
            )
            .await?
            .rows
            .iter(),
        ) {
            assert_eq!(p.label, row[0].display());
            assert!((p.value - number(&row[1]).unwrap()).abs() < 0.00001);
            assert_eq!(p.count, number(&row[2]).unwrap() as usize);
        }
        let sql = "SELECT '2021-01-01' AS day, 3 AS amount UNION ALL SELECT '2020-12-30', 5 UNION \
                   ALL SELECT '2021-01-02', NULL UNION ALL SELECT NULL, 9";
        let sample = Sample::new("custom".into(), db.rows(sql).await?, 100);
        spec.group = 0;
        spec.measure = 1;
        spec.metric = Metric::Median;
        spec.bucket = Bucket::Week;
        spec.exclude_null = true;
        let median = spec.plot(&sample, None, 100, "")?;
        assert_eq!(median.used, 2);
        assert_eq!(median.points[0].value, 4.);
        assert_eq!(median.points[0].label, "2020-W53");
        spec.metric = Metric::Distinct;
        assert_eq!(spec.plot(&sample, None, 100, "")?.points[0].value, 2.);
        spec.filter = "abc".into();
        assert!(spec.plot(&sample, None, 100, "").is_err());
        Ok(())
    }
    #[tokio::test]
    async fn all_chart_kinds_render_finite_and_escaped_svg() -> Result<()> {
        let db = demo().await?;
        for sql in [
            "SELECT customer_id AS category,amount,status FROM orders",
            "SELECT 5 AS category, 0 AS amount",
            "SELECT 2 AS category, -42 AS amount UNION ALL SELECT 4,44",
            "SELECT 1 AS category, 42 AS amount",
            "SELECT 2 AS category, NULL AS amount",
        ] {
            let sample = Sample::new("data".into(), db.rows(sql).await?, 1000);
            let mut spec = Spec::suggest(&sample);
            for &kind in Kind::ALL {
                let fields = sample
                    .set
                    .columns
                    .iter()
                    .map(|c| c.name.clone())
                    .collect::<Vec<_>>();
                if sql.contains("FROM orders") {
                    spec.group = 0;
                }
                spec.set_kind(kind, &fields);
                let plotted = spec.plot(&sample, None, 1000, "<script>x&y</script>");
                if sql.contains("FROM orders") {
                    assert!(plotted.is_ok(), "{kind:?}")
                }
                if let Ok(graph) = plotted {
                    graph.validate()?;
                    let scene = graph.scene();
                    assert!(
                        scene
                            .paths
                            .iter()
                            .flat_map(|p| p.points.iter())
                            .all(|(x, y)| x.is_finite() && y.is_finite())
                    );
                    let svg = graph.svg();
                    assert!(
                        svg.contains("&lt;script&gt;")
                            && !svg.contains("<script>")
                            && !svg.contains("NaN")
                    );
                }
            }
        }
        Ok(())
    }
    #[tokio::test]
    async fn pages_preserve_result_snapshots_and_refresh_only_table_graphs() -> Result<()> {
        let source = demo().await?;
        let sample = source.sample("orders", 100).await?;
        let mut board = board::Board::default();
        let spec = Spec::suggest(&sample);
        let live = spec.plot(&sample, Some("orders".into()), 100, "orders")?;
        let snapshot = spec.plot(&sample, None, 100, "<q>")?;
        board.add("销售", live)?;
        board.add("销售", snapshot)?;
        board.validate()?;
        let page = &board.pages[0];
        assert!(page.html().contains("&lt;q&gt;"));
        let mut copied: board::Board = serde_json::from_slice(&serde_json::to_vec(&board)?)?;
        let cancel = CancellationToken::new();
        let objects = ["orders".to_string()];
        source
            .rows("UPDATE orders SET amount=1 WHERE id>0 RETURNING id")
            .await?;
        let n = copied.refresh(0, &source, &objects, &cancel).await?;
        assert_eq!(n, 1);
        let plots = &copied.pages[0].charts;
        assert_ne!(plots[0].points[0].value, plots[1].points[0].value);
        assert!(copied.refresh(0, &source, &[], &cancel).await.is_err());
        cancel.cancel();
        assert!(copied.refresh(0, &source, &objects, &cancel).await.is_err());
        Ok(())
    }
}
