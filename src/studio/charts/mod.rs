//! Local chart aggregation and saved dashboard snapshots. A saved graph
//! contains aggregates, not raw rows, SQL text or database credentials.
use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use filter::Binding;

use super::{Sample, decimal, number, short_value};
use crate::db::value::DbValue;

pub mod board;
mod export;
pub(crate) mod filter;
pub mod scene;

macro_rules! choices{
    ($name:ident,$($item:ident => $label:literal),+ $(,)?)=>{
        #[derive(Clone,Copy,Debug,PartialEq,Eq,Serialize,Deserialize)]
        pub enum $name{$($item),+}
        impl $name {
            pub const ALL:&'static [Self]=&[$(Self::$item),+];
            pub fn label(self)->&'static str{match self{$(Self::$item=>$label),+}}
            pub fn labels()->Vec<String>{Self::ALL.iter().map(|o|o.label().to_owned()).collect()}
        }
    }
}
choices!(Kind, Columns=>"柱状图",Bars=>"条形图",Line=>"折线图",Step=>"阶梯图",Area=>"面积图",Pie=>"饼图",Ring=>"环形图",Radar=>"雷达图",Funnel=>"漏斗图",Heat=>"热力图",Waterfall=>"瀑布图",Scatter=>"散点图",Bubble=>"气泡图",Lollipop=>"棒棒糖图",Pareto=>"帕累托图",Polar=>"玫瑰图",Treemap=>"矩形树图",Gauge=>"占比仪表",Pyramid=>"金字塔图",Score=>"指标卡",Table=>"汇总表");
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
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Datum {
    pub label: String,
    pub value: f64,
    pub count: usize,
    pub rank: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Graph {
    pub title: String,
    pub spec: Spec,
    pub points: Vec<Datum>,
    pub fields: Vec<String>,
    pub source: String,
    pub limit: usize,
    pub table: Option<String>,
    pub total_groups: usize,
    pub used: usize,
    pub updated: String,
}

#[derive(Default)]
struct Group {
    label: String,
    count: usize,
    values: Vec<f64>,
    distinct: HashSet<String>,
}
fn key(v: &DbValue) -> Result<String> {
    Ok(match v {
        DbValue::Null => "（NULL）".into(),
        DbValue::Bytes(_) => anyhow::bail!("请使用非二进制字段"),
        DbValue::Text(t) if t.is_empty() => "（空文本）".into(),
        DbValue::Text(t) | DbValue::Json(t) if t.chars().count() > 512 => {
            anyhow::bail!("分组字段含超过 512 个字符的长文本，请改用其他字段")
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
        .with_context(|| format!("{} 无法按日期分组，需要 YYYY-MM-DD", short_value(v)))?;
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
            "status", "city", "category", "region", "type", "name", "地区", "分类", "状态",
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
            "amount", "total", "price", "revenue", "sales", "value", "金额", "数量",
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
        }
    }
    pub fn plot(
        &self,
        sample: &Sample,
        table: Option<String>,
        limit: usize,
        title: &str,
    ) -> Result<Graph> {
        self.aggregate(sample, table, limit, title, &[], &CancellationToken::new())
    }

    fn aggregate(
        &self,
        sample: &Sample,
        table: Option<String>,
        limit: usize,
        title: &str,
        filters: &[Binding],
        cancel: &CancellationToken,
    ) -> Result<Graph> {
        let fields = sample
            .set
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>();
        let dim = fields.get(self.group).context("请选择分组字段")?;
        let measure = fields.get(self.measure).context("请选择指标字段")?;
        ensure!(
            (1..=100).contains(&self.limit),
            "分组上限必须在 1 到 100 之间"
        );
        let mut groups = Vec::<Group>::new();
        let mut labels = HashMap::new();
        let query = self.filter.trim().to_lowercase();
        let mut used = 0;
        'rows: for (index, row) in sample.rows().iter().enumerate() {
            if index.is_multiple_of(256) { super::check_cancel(cancel)?; }
            for filter in filters {
                if !filter.matches(row)? { continue 'rows; }
            }
            let value = row.get(self.group).unwrap_or(&DbValue::Null);
            if self.exclude_null && matches!(value, DbValue::Null) {
                continue;
            }
            let label = group_label(value, self.bucket)?;
            if !query.is_empty() && !label.to_lowercase().contains(&query) {
                continue;
            }
            let idx = *labels.entry(label.clone()).or_insert_with(|| {
                groups.push(Group {
                    label,
                    ..Group::default()
                });
                groups.len() - 1
            });
            let entry = &mut groups[idx];
            let v = row.get(self.measure).unwrap_or(&DbValue::Null);
            match self.metric {
                Metric::Count => {}
                Metric::Distinct => {
                    if !matches!(v, DbValue::Null) {
                        entry.distinct.insert(key(v)?);
                    }
                }
                _ => {
                    if matches!(v, DbValue::Null) {
                        continue;
                    }
                    let n = number(v)
                        .with_context(|| format!("字段 {measure} 含非数值，试试行数或去重计数"))?;
                    entry.values.push(n);
                }
            }
            entry.count += 1;
            used += 1;
        }
        let mut points = Vec::new();
        for mut group in groups {
            if group.count == 0 {
                continue;
            }
            let value = match self.metric {
                Metric::Count => group.count as f64,
                Metric::Distinct => group.distinct.len() as f64,
                Metric::Sum => group.values.iter().sum(),
                Metric::Average => group.values.iter().sum::<f64>() / group.count as f64,
                Metric::Min => group
                    .values
                    .iter()
                    .copied()
                    .reduce(f64::min)
                    .context("分组中没有可计算的最小值")?,
                Metric::Max => group
                    .values
                    .iter()
                    .copied()
                    .reduce(f64::max)
                    .context("分组中没有可计算的最大值")?,
                Metric::Median => {
                    group.values.sort_unstable_by(f64::total_cmp);
                    let upper = group.values.get(group.count / 2).context("缺少中位数")?;
                    let lower = group
                        .values
                        .get(group.count.saturating_sub(1) / 2)
                        .context("缺少中位数")?;
                    lower.midpoint(*upper)
                }
            };
            ensure!(
                value.is_finite() && value.abs() <= 1e30,
                "汇总数值过大，请缩小数值范围"
            );
            points.push(Datum {
                label: group.label,
                value,
                count: group.count,
                rank: 0,
            });
        }
        ensure!(!points.is_empty() || table.is_some() && !filters.is_empty(), "没有符合条件的记录");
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
        points.truncate(self.limit);
        for (i, p) in points.iter_mut().enumerate() {
            p.rank = i;
        }
        if !points.is_empty() {
            self.kind.check(&points)?;
        }
        let title = if title.trim().is_empty() {
            if self.metric == Metric::Count {
                format!("按 {dim} 统计行数")
            } else {
                format!("{measure} {} · 按 {dim} 分组", self.metric.label())
            }
        } else {
            title.trim().chars().take(96).collect()
        };
        Ok(Graph {
            title,
            spec: self.clone(),
            fields,
            source: sample.summary(),
            table,
            limit,
            total_groups,
            used,
            points,
            updated: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        })
    }
}
impl Kind {
    fn check(self, points: &[Datum]) -> Result<()> {
        ensure!(
            !points.is_empty() && points.len() <= 100,
            "分组数量超出范围"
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
                    "{} 仅支持非负且总和大于零的指标",
                    self.label()
                );
                ensure!(
                    self != Kind::Radar || points.len() >= 3,
                    "雷达图至少需要 3 个分组"
                );
            }
            Kind::Scatter | Kind::Bubble => ensure!(
                points.iter().all(|d| d
                    .label
                    .parse::<f64>()
                    .is_ok_and(|x| x.is_finite() && x.abs() <= 1e30)),
                "散点图需要数值型分组字段"
            ),
            _ => {}
        }
        Ok(())
    }
}
impl Graph {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.title.len() <= 4096
                && self.fields.len() <= 4096
                && self.fields.iter().all(|field| field.len() <= 4096)
                && self.spec.filter.len() <= 4096
                && self.table.as_ref().is_none_or(|name| (1..=1024).contains(&name.len()))
                && self.fields.len() > self.spec.group
                && self.fields.len() > self.spec.measure
                && (1..=100).contains(&self.spec.limit)
                && (1..=50000).contains(&self.limit)
                && self.points.len() <= self.spec.limit
                && self.total_groups >= self.points.len()
                && self.points.iter().enumerate().all(|(i, p)| p.rank == i
                    && p.value.is_finite()
                    && p.value.abs() <= 1e30
                    && p.count > 0
                    && p.count <= self.limit
                    && p.label.len() <= 2060),
            "图表数据不完整，请检查本地看板文件"
        );
        if self.table.is_some() && self.used == 0 && self.points.is_empty() && self.total_groups == 0 {
            return Ok(());
        }
        self.spec.kind.check(&self.points)
    }
    pub fn annotation(&self) -> String {
        format!(
            "{} · {} 行参与 · 显示 {} / {} 组",
            self.source,
            self.used,
            self.points.len(),
            self.total_groups
        )
    }
    pub fn csv(&self) -> Result<String> {
        let mut out = csv::Writer::from_writer(Vec::new());
        out.write_record(["分组", "指标", "行数"])?;
        for p in &self.points {
            out.write_record([&p.label, &p.value.to_string(), &p.count.to_string()])?;
        }
        Ok(String::from_utf8(out.into_inner()?)?)
    }
    pub fn value_label(&self, point: &Datum) -> String {
        format!("{}  ·  {}", point.label, decimal(point.value))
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
            "SELECT customer_id AS category,amount FROM orders",
            "SELECT 5 AS category, 0 AS amount",
            "SELECT 2 AS category, -42 AS amount UNION ALL SELECT 4,44",
            "SELECT 1 AS category, 42 AS amount",
            "SELECT 2 AS category, NULL AS amount",
        ] {
            let sample = Sample::new("data".into(), db.rows(sql).await?, 1000);
            let mut spec = Spec::suggest(&sample);
            for &kind in Kind::ALL {
                spec.kind = kind;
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
