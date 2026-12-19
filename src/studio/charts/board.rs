//! Refresh a dashboard atomically. Graphs from the same table share a single
//! sample within a refresh, including graphs with different sample limits.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use chrono::{Local, NaiveDate};
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;
use tokio_util::sync::CancellationToken;

use super::{Graph, filter::{Binding, Filter, MAX_FILTERS}};
use crate::studio::{Sample, Source, check_cancel};

const MAX_PAGES: usize = 30;
const MAX_CHARTS: usize = 24;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Board {
    pub pages: Vec<Page>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Page {
    pub name: String,
    pub charts: Vec<Graph>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) filters: Vec<Filter>,
}

impl Page {
    pub(crate) fn fields(&self) -> Vec<String> {
        self.charts.iter().filter(|g| g.table.is_some())
            .flat_map(|graph| &graph.fields)
            .filter(|name| (1..=512).contains(&name.len()) && !name.chars().any(char::is_control))
            .collect::<BTreeSet<_>>().into_iter().cloned().collect()
    }

    pub(crate) fn matches_field(&self, field: &str) -> usize {
        self.charts.iter().filter(|graph| graph.table.is_some() && graph.fields.iter().any(|name| name == field)).count()
    }

    pub(crate) fn linked(&self, graph: &Graph) -> usize {
        if graph.table.is_none() { return 0; }
        self.filters.iter().filter(|f| graph.fields.contains(&f.field)).count()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(!self.name.trim().is_empty() && self.name.len() <= 192 && self.name.chars().count() <= 48, "页面名需要 1 至 48 个字符");
        ensure!(self.charts.len() <= MAX_CHARTS, "每页最多放置 24 幅图表");
        ensure!(self.filters.len() <= MAX_FILTERS, "每页最多设置 {MAX_FILTERS} 个条件");
        for g in &self.charts {
            g.validate()?;
            ensure!(!g.points.is_empty() || self.linked(g) > 0, "图表缺少汇总结果");
        }
        for (i, rule) in self.filters.iter().enumerate() {
            rule.validate()?;
            ensure!(self.matches_field(&rule.field) > 0, "找不到可筛选的字段 {}", rule.field);
            ensure!(!self.filters.iter().take(i).any(|r| r == rule), "筛选条件重复");
        }
        Ok(())
    }

    fn regroup(&mut self, table: &str, sample: &Sample, today: NaiveDate, cancel: &CancellationToken) -> Result<()> {
        let fields = sample.set.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        let bindings = Binding::bind(&self.filters, &fields, today)?;
        for graph in self.charts.iter_mut().filter(|g| g.table.as_deref() == Some(table)) {
            check_cancel(cancel)?;
            ensure!(graph.fields == fields, "{table} 的字段已经变化，请重新创建此图表");
            let mut selected = sample.clone();
            selected.len = selected.len.min(graph.limit);
            *graph = graph.spec.aggregate(
                &selected, graph.table.clone(), graph.limit, &graph.title, &bindings, cancel
            ).with_context(|| format!("刷新图表“{}”失败", graph.title))?;
        }
        Ok(())
    }

    pub(crate) async fn filtered(
        &self,
        filters: Vec<Filter>,
        source: &Source,
        objects: &[String],
        cancel: &CancellationToken,
    ) -> Result<(Self, usize)> {
        check_cancel(cancel)?;
        self.validate()?;
        ensure!(filters.len() <= MAX_FILTERS, "每页最多设置 {MAX_FILTERS} 个条件");
        let mut staged = self.clone();
        for rule in &filters {
            rule.validate()?;
            ensure!(self.matches_field(&rule.field) > 0, "找不到可筛选的字段 {}", rule.field);
        }
        staged.filters = filters;
        let mut tables = BTreeMap::<String, usize>::new();
        let mut count = 0;
        for graph in &staged.charts {
            if let Some(table) = &graph.table {
                ensure!(objects.contains(table), "数据源 {table} 不存在，请先刷新对象列表");
                let requested = tables.entry(table.to_owned()).or_default();
                *requested = (*requested).max(graph.limit);
                count += 1;
            }
        }
        let today = Local::now().date_naive();
        for (name, limit) in tables {
            check_cancel(cancel)?;
            let sample = source.sample(&name, limit).await?;
            check_cancel(cancel)?;
            let token = cancel.clone();
            staged = spawn_blocking(move || {
                staged.regroup(&name, &sample, today, &token)?;
                Ok::<_, anyhow::Error>(staged)
            }).await.context("汇总看板数据失败")??;
        }
        check_cancel(cancel)?;
        staged.validate()?;
        Ok((staged, count))
    }
}

impl Board {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.pages.len() <= MAX_PAGES, "每个连接最多保存 30 页看板");
        let mut names = BTreeSet::new();
        for page in &self.pages {
            ensure!(names.insert(&page.name), "页面名重复");
            page.validate()?;
        }
        Ok(())
    }

    pub fn add(&mut self, name: &str, graph: Graph) -> Result<usize> {
        let name = name.trim();
        graph.validate()?;
        if let Some((index, page)) = self.pages.iter_mut().enumerate().find(|(_, p)| p.name == name) {
            ensure!(page.charts.len() < MAX_CHARTS, "每页最多放置 24 幅图表");
            page.charts.push(graph);
            Ok(index)
        } else {
            ensure!(self.pages.len() < MAX_PAGES, "每个连接最多保存 30 页看板");
            let page = Page { name: name.to_owned(), charts: vec![graph], filters: Vec::new() };
            page.validate()?;
            let index = self.pages.len();
            self.pages.push(page);
            Ok(index)
        }
    }

    pub async fn refresh(
        &mut self,
        page: usize,
        source: &Source,
        objects: &[String],
        cancel: &CancellationToken,
    ) -> Result<usize> {
        let current = self.pages.get_mut(page).context("看板页面不存在")?;
        let (staged, count) = current.filtered(current.filters.clone(), source, objects, cancel).await?;
        *current = staged;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result, ensure};
    use tokio_util::sync::CancellationToken;

    use super::{Board, Filter, Page};
    use crate::studio::{
        Source, charts::{Kind, Metric, Spec, filter::Operator}, checks::scratch, demo, number,
    };

    fn rule(field: &str, operator: Operator, value: &str, end: &str) -> Filter {
        Filter { field: field.into(), operator, value: value.into(), end: end.into() }
    }

    #[tokio::test]
    async fn test_should_apply_dashboard_filters_before_aggregation_and_keep_query_snapshots() -> Result<()> {
        exercise(&demo().await?).await
    }

    #[tokio::test]
    #[ignore = "requires an empty disposable database from make test-docker"]
    async fn test_should_match_live_dashboard_with_grouped_sql() -> Result<()> {
        exercise(&scratch("TABULA_TEST_STUDIO_URI").await?).await
    }

    async fn exercise(db: &Source) -> Result<()> {
        db.driver.execute_sql(
            "CREATE TABLE qa_dashboard (id INT PRIMARY KEY, city VARCHAR(16), amount INT, booked VARCHAR(24), status VARCHAR(12))"
        ).await?;
        db.driver.execute_sql(
            "INSERT INTO qa_dashboard VALUES (1,'A',10,'2026-05-01','paid'),(2,'A',30,'2026-05-10','paid'),(3,'B',20,'2026-05-12','paid'),(4,'B',50,'2026-05-25','open'),(5,'C',99,'2026-06-01','paid'),(6,'B',25,'2026-05-01',NULL)"
        ).await?;
        let rows = db.sample("qa_dashboard", 100).await?;
        let mut spec = Spec::suggest(&rows);
        spec.group = 1;
        spec.measure = 2;
        spec.metric = Metric::Sum;
        spec.kind = Kind::Columns;
        let table = Some("qa_dashboard".to_owned());
        let snapshot = spec.plot(&rows, None, 100, "Snapshot")?;
        let mut board = Board::default();
        board.add("Test", spec.plot(&rows, table.clone(), 100, "Sales")?)?;
        spec.metric = Metric::Count;
        board.add("Test", spec.plot(&rows, table, 200, "Orders")?)?;
        board.add("Test", snapshot.clone())?;
        let objects = vec!["qa_dashboard".to_owned()];
        let cancel = CancellationToken::new();
        let page = board.pages.first().context("missing dashboard")?;
        let rules = vec![
            rule("amount", Operator::NumberRange, "10", "40"),
            rule("status", Operator::Equal, "paid", ""),
            rule("booked", Operator::DateRange, "2026-05-01", "2026-05-31"),
        ];
        let (view, live) = page.filtered(rules, db, &objects, &cancel).await?;
        assert_eq!(live, 2);
        assert_eq!(view.matches_field("amount"), 2);
        assert_eq!(view.linked(&snapshot), 0);
        assert_eq!(page.filters.len(), 0);
        let direct = db.rows(
            "SELECT city,SUM(amount),COUNT(*) FROM qa_dashboard WHERE amount BETWEEN 10 AND 40 AND status='paid' AND booked BETWEEN '2026-05-01' AND '2026-05-31' GROUP BY city"
        ).await?;
        for (index, graph) in view.charts.iter().take(live).enumerate() {
            assert_eq!(graph.used, 3);
            assert_eq!(graph.points.len(), direct.rows.len());
            for row in direct.rows.iter() {
                let name = row.first().context("missing group")?.display();
                let datum = graph.points.iter().find(|p| p.label == name).context("missing group in dashboard")?;
                let n = row.get(index + 1).and_then(number).context("missing aggregate")?;
                ensure!((datum.value - n).abs() < 1e-8, "SQL and dashboard disagree on {name}");
            }
        }
        assert_eq!(serde_json::to_string(&view.charts.last())?, serde_json::to_string(&snapshot)?);
        let (empty, _) = view.filtered(vec![rule("status", Operator::Equal, "<script>test", "")], db, &objects, &cancel).await?;
        assert!(empty.charts.iter().take(2).all(|g| g.used == 0 && g.points.is_empty()));
        assert!(empty.html().contains("&lt;script&gt;test") && empty.html().contains("没有符合筛选条件的数据"));
        assert!(!empty.html().contains("<script>test"));
        let (cleared, _) = empty.filtered(vec![], db, &objects, &cancel).await?;
        assert_eq!(cleared.charts.first().map(|g| g.used), Some(6));
        *board.pages.first_mut().context("missing dashboard")? = view;
        let mut saved: Board = serde_json::from_slice(&serde_json::to_vec(&board)?)?;
        db.driver.execute_sql("UPDATE qa_dashboard SET status='paid' WHERE id=6").await?;
        saved.refresh(0, db, &objects, &cancel).await?;
        assert_eq!(saved.pages.first().and_then(|p| p.charts.first()).map(|g| g.used), Some(4));
        let before = serde_json::to_string(&saved)?;
        db.driver.execute_sql("ALTER TABLE qa_dashboard ADD COLUMN new_field INT").await?;
        assert!(saved.refresh(0, db, &objects, &cancel).await.is_err());
        assert_eq!(before, serde_json::to_string(&saved)?);
        db.driver.execute_sql("DROP TABLE qa_dashboard").await?;
        Ok(())
    }

    #[test]
    fn test_should_reject_bad_filters_and_read_existing_pages() -> Result<()> {
        let legacy: Page = serde_json::from_str(r#"{"name":"Orders","charts":[]}"#)?;
        assert!(legacy.filters.is_empty());
        for bad in [
            rule("status", Operator::OneOf, "a,,b", ""),
            rule("amount", Operator::AtLeast, "NaN", ""),
            rule("amount", Operator::NumberRange, "40", "10"),
            rule("created", Operator::DateRange, "2026-02-29", "2026-10-01"),
            rule("created", Operator::RecentDays, "0", ""),
            rule("city", Operator::Equal, &"字".repeat(342), ""),
        ] {
            assert!(bad.validate().is_err());
        }
        Ok(())
    }
}
