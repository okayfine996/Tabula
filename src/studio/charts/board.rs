//! Refresh a dashboard atomically. Graphs from the same table share a single
//! sample within a refresh, including graphs with different sample limits.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use chrono::{Local, NaiveDate};
use serde::{Deserialize, Serialize};
use tokio::task::spawn_blocking;
use tokio_util::sync::CancellationToken;

use super::{
    Graph, Origin,
    filter::{Binding, Filter, MAX_FILTERS},
    note::Note,
    slicer::{MAX_SLICERS, Slicer, evaluate},
};
use crate::{
    i18n::{tf, tr},
    studio::{Sample, Source, check_cancel},
};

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) slicers: Vec<Slicer>,
    #[serde(default, skip_serializing_if = "Note::is_empty")]
    pub(crate) note: Note,
}

impl Page {
    pub(crate) fn fields(&self) -> Vec<String> {
        self.charts
            .iter()
            .filter(|g| g.live())
            .flat_map(|graph| &graph.fields)
            .filter(|name| (1..=512).contains(&name.len()) && !name.chars().any(char::is_control))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .cloned()
            .collect()
    }

    pub(crate) fn matches_field(&self, field: &str) -> usize {
        self.charts
            .iter()
            .filter(|graph| graph.live() && graph.fields.iter().any(|name| name == field))
            .count()
    }

    pub(crate) fn linked(&self, graph: &Graph) -> usize {
        if !graph.live() {
            return 0;
        }
        self.filters
            .iter()
            .map(|f| &f.field)
            .chain(
                self.slicers
                    .iter()
                    .filter(|s| !s.selected.is_empty())
                    .map(|s| &s.field),
            )
            .filter(|field| graph.fields.contains(*field))
            .count()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty()
                && self.name.len() <= 192
                && self.name.chars().count() <= 48,
            tr("页面名需要 1 至 48 个字符")
        );
        ensure!(
            self.charts.len() <= MAX_CHARTS,
            tr("每页最多放置 24 幅图表")
        );
        self.validate_controls()?;
        for g in &self.charts {
            g.validate()?;
            ensure!(
                !g.points.is_empty() || self.linked(g) > 0,
                tr("图表缺少汇总结果")
            );
        }
        Ok(())
    }

    fn validate_controls(&self) -> Result<()> {
        ensure!(
            self.filters.len() <= MAX_FILTERS,
            tf!(
                "每页最多设置 {MAX_FILTERS} 个条件",
                "At most {MAX_FILTERS} filters per page"
            )
        );
        ensure!(
            self.slicers.len() <= MAX_SLICERS,
            tf!(
                "每页最多设置 {MAX_SLICERS} 个切片器",
                "At most {MAX_SLICERS} slicers per page"
            )
        );
        let mut seen = BTreeSet::new();
        for slicer in &self.slicers {
            slicer.validate()?;
            ensure!(seen.insert(&slicer.field), tr("切片字段重复"));
            ensure!(
                self.matches_field(&slicer.field) > 0,
                tf!(
                    "找不到可切片的字段 {}",
                    "Column {} to slice was not found",
                    slicer.field
                )
            );
        }
        for (i, rule) in self.filters.iter().enumerate() {
            rule.validate()?;
            ensure!(
                self.matches_field(&rule.field) > 0,
                tf!(
                    "找不到可筛选的字段 {}",
                    "Column {} to filter was not found",
                    rule.field
                )
            );
            ensure!(
                !self.filters.iter().take(i).any(|r| r == rule),
                tr("筛选条件重复")
            );
        }
        Ok(())
    }

    fn regroup(
        &mut self,
        origin: &Origin,
        sample: &Sample,
        today: NaiveDate,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let fields = sample
            .set
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>();
        let bindings = Binding::bind(&self.filters, &fields, today)?;
        let mask = evaluate(&mut self.slicers, &bindings, &fields, sample, cancel)?;
        for graph in self
            .charts
            .iter_mut()
            .filter(|g| g.origin().as_ref() == Some(origin))
        {
            check_cancel(cancel)?;
            ensure!(
                graph.fields == fields,
                tf!(
                    "{} 的字段已经变化，请重新创建此图表",
                    "The columns of {} changed. Create this chart again",
                    origin.label()
                )
            );
            let mut selected = sample.clone();
            selected.len = selected.len.min(graph.limit);
            let identity = graph.identity;
            *graph = graph
                .spec
                .aggregate(
                    &selected,
                    Some(origin.clone()),
                    graph.limit,
                    &graph.title,
                    mask.as_deref(),
                    cancel,
                )
                .with_context(|| {
                    tf!(
                        "刷新图表“{}”失败",
                        "Could not refresh chart \"{}\"",
                        graph.title
                    )
                })?;
            graph.identity = identity;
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
        self.configured(filters, self.slicers.clone(), source, objects, cancel)
            .await
    }

    pub(crate) async fn configured(
        &self,
        filters: Vec<Filter>,
        slicers: Vec<Slicer>,
        source: &Source,
        objects: &[String],
        cancel: &CancellationToken,
    ) -> Result<(Self, usize)> {
        check_cancel(cancel)?;
        self.validate()?;
        let mut staged = self.clone();
        staged.filters = filters;
        staged.slicers = slicers;
        staged.validate_controls()?;
        for slicer in &mut staged.slicers {
            slicer.reset();
        }
        let mut origins = BTreeMap::<Origin, usize>::new();
        let mut count = 0;
        for graph in &staged.charts {
            if let Some(origin) = graph.origin() {
                if let Origin::Table(table) = &origin {
                    ensure!(
                        objects.contains(table),
                        tf!(
                            "数据源 {table} 不存在，请先刷新对象列表",
                            "Data source {table} does not exist. Refresh the object list first"
                        )
                    );
                }
                let requested = origins.entry(origin).or_default();
                *requested = (*requested).max(graph.limit);
                count += 1;
            }
        }
        let today = Local::now().date_naive();
        for (origin, limit) in origins {
            check_cancel(cancel)?;
            let sample = origin.sample(source, limit).await?;
            check_cancel(cancel)?;
            let token = cancel.clone();
            staged = spawn_blocking(move || {
                staged.regroup(&origin, &sample, today, &token)?;
                Ok::<_, anyhow::Error>(staged)
            })
            .await
            .context(tr("汇总看板数据失败"))??;
        }
        check_cancel(cancel)?;
        staged.validate()?;
        Ok((staged, count))
    }
}

impl Board {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.pages.len() <= MAX_PAGES,
            tr("每个连接最多保存 30 页看板")
        );
        let mut names = BTreeSet::new();
        for page in &self.pages {
            ensure!(names.insert(&page.name), tr("页面名重复"));
            page.validate()?;
        }
        Ok(())
    }

    pub fn add(&mut self, name: &str, mut graph: Graph) -> Result<usize> {
        let name = name.trim();
        graph.validate()?;
        graph.identity = super::next_chart_id();
        if let Some((index, page)) = self
            .pages
            .iter_mut()
            .enumerate()
            .find(|(_, p)| p.name == name)
        {
            ensure!(page.charts.len() < MAX_CHARTS, tr("每页最多放置 24 幅图表"));
            page.charts.push(graph);
            Ok(index)
        } else {
            ensure!(
                self.pages.len() < MAX_PAGES,
                tr("每个连接最多保存 30 页看板")
            );
            let page = Page {
                name: name.to_owned(),
                charts: vec![graph],
                ..Default::default()
            };
            page.validate()?;
            let index = self.pages.len();
            self.pages.push(page);
            Ok(index)
        }
    }

    /// Puts the filters of one page on every other page that has the field, where they replace a
    /// filter on the same field with the same operator. Returns the number of pages that changed.
    ///
    /// # Errors
    /// Returns an error, and changes nothing, when a page cannot be refreshed.
    pub(crate) async fn share_filters(
        &mut self,
        page: usize,
        source: &Source,
        objects: &[String],
        cancel: &CancellationToken,
    ) -> Result<usize> {
        let shared = self
            .pages
            .get(page)
            .context(tr("看板页面不存在"))?
            .filters
            .clone();
        let mut staged = vec![];
        for (index, target) in self.pages.iter().enumerate() {
            let mut filters = target.filters.clone();
            for rule in &shared {
                if index == page || target.matches_field(&rule.field) == 0 {
                    continue;
                }
                let same = |f: &Filter| f.field == rule.field && f.operator == rule.operator;
                match filters.iter_mut().find(|f| same(f)) {
                    Some(old) => old.clone_from(rule),
                    None => filters.push(rule.clone()),
                }
            }
            if filters != target.filters {
                let (next, _) = target
                    .filtered(filters, source, objects, cancel)
                    .await
                    .with_context(|| tf!("页面「{}」", "Page \"{}\"", target.name))?;
                staged.push((index, next));
            }
        }
        let changed = staged.len();
        for (index, next) in staged {
            if let Some(target) = self.pages.get_mut(index) {
                *target = next;
            }
        }
        Ok(changed)
    }

    pub async fn refresh(
        &mut self,
        page: usize,
        source: &Source,
        objects: &[String],
        cancel: &CancellationToken,
    ) -> Result<usize> {
        let current = self.pages.get_mut(page).context(tr("看板页面不存在"))?;
        let (staged, count) = current
            .filtered(current.filters.clone(), source, objects, cancel)
            .await?;
        *current = staged;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result, ensure};
    use tokio_util::sync::CancellationToken;

    use super::{Board, Filter, Page, Slicer};
    use crate::studio::{
        Source,
        charts::{Kind, Metric, Origin, Spec, filter::Operator},
        checks::{named, scratch},
        demo, number,
    };

    fn rule(field: &str, operator: Operator, value: &str, end: &str) -> Filter {
        Filter {
            field: field.into(),
            operator,
            value: value.into(),
            end: end.into(),
        }
    }

    #[tokio::test]
    async fn test_should_apply_dashboard_filters_before_aggregation_and_keep_query_snapshots()
    -> Result<()> {
        exercise(&demo().await?).await
    }

    #[tokio::test]
    #[ignore = "requires an empty disposable database from make test-docker"]
    async fn test_should_match_live_dashboard_with_grouped_sql() -> Result<()> {
        exercise(&scratch("TABULA_TEST_STUDIO_URI").await?).await
    }

    async fn exercise(db: &Source) -> Result<()> {
        db.driver
            .execute_sql(&named(
                &db.kind,
                "CREATE TABLE qa_dashboard (id INT PRIMARY KEY, city VARCHAR(16), amount INT, \
                 booked VARCHAR(24), status VARCHAR(12))",
            ))
            .await?;
        db.driver
            .execute_sql(&named(
                &db.kind,
                "INSERT INTO qa_dashboard VALUES \
                 (1,'A',10,'2026-05-01','paid'),(2,'A',30,'2026-05-10','paid'),(3,'B',20,'\
                 2026-05-12','paid'),(4,'B',50,'2026-05-25','open'),(5,'C',99,'2026-06-01','paid'\
                 ),(6,'B',25,'2026-05-01',NULL)",
            ))
            .await?;
        let rows = db.sample("qa_dashboard", 100).await?;
        let mut spec = Spec::suggest(&rows);
        spec.group = 1;
        spec.measure = 2;
        spec.metric = Metric::Sum;
        spec.kind = Kind::Columns;
        let table = Some("qa_dashboard".into());
        let snapshot = spec.plot(&rows, None, 100, "Snapshot")?;
        let mut board = Board::default();
        board.add("Test", spec.plot(&rows, table.clone(), 100, "Sales")?)?;
        spec.metric = Metric::Count;
        board.add("Test", spec.plot(&rows, table, 200, "Orders")?)?;
        board.add("Test", snapshot.clone())?;
        let objects = vec!["qa_dashboard".to_owned()];
        let cancel = CancellationToken::new();
        let page = board.pages.first().context("missing dashboard")?;
        verify_slicers(db, page, &objects, &cancel).await?;
        let rules = vec![
            rule("amount", Operator::NumberRange, "10", "40"),
            rule("status", Operator::Equal, "paid", ""),
            rule("booked", Operator::DateRange, "2026-05-01", "2026-05-31"),
        ];
        let mut computed = Board::default();
        let calculation = spec.with_formula("amount * 2".into(), &snapshot.fields)?;
        computed.add(
            "Net",
            calculation.plot(&rows, Some("qa_dashboard".into()), 100, "")?,
        )?;
        let initial = computed.pages.first_mut().context("missing formula page")?;
        *initial = initial
            .filtered(rules.clone(), db, &objects, &cancel)
            .await?
            .0;
        let mut computed: Board = serde_json::from_slice(&serde_json::to_vec(&computed)?)?;
        let (view, live) = page.filtered(rules, db, &objects, &cancel).await?;
        assert_eq!(live, 2);
        assert_eq!(view.matches_field("amount"), 2);
        assert_eq!(view.linked(&snapshot), 0);
        assert_eq!(page.filters.len(), 0);
        let direct = db
            .rows(&named(
                &db.kind,
                "SELECT city,SUM(amount),COUNT(*) FROM qa_dashboard WHERE amount BETWEEN 10 AND \
                 40 AND status='paid' AND booked BETWEEN '2026-05-01' AND '2026-05-31' GROUP BY \
                 city",
            ))
            .await?;
        for (index, graph) in view.charts.iter().take(live).enumerate() {
            assert_eq!(graph.used, 3);
            assert_eq!(graph.points.len(), direct.rows.len());
            for row in direct.rows.iter() {
                let name = row.first().context("missing group")?.display();
                let datum = graph
                    .points
                    .iter()
                    .find(|p| p.label == name)
                    .context("missing group in dashboard")?;
                let n = row
                    .get(index + 1)
                    .and_then(number)
                    .context("missing aggregate")?;
                ensure!(
                    (datum.value - n).abs() < 1e-8,
                    "SQL and dashboard disagree on {name}"
                );
            }
        }
        assert_eq!(
            serde_json::to_string(&view.charts.last())?,
            serde_json::to_string(&snapshot)?
        );
        let (empty, _) = view
            .filtered(
                vec![rule("status", Operator::Equal, "<script>test", "")],
                db,
                &objects,
                &cancel,
            )
            .await?;
        assert!(
            empty
                .charts
                .iter()
                .take(2)
                .all(|g| g.used == 0 && g.points.is_empty())
        );
        assert!(
            empty.html().contains("&lt;script&gt;test")
                && empty.html().contains("没有符合筛选条件的数据")
        );
        assert!(!empty.html().contains("<script>test"));
        let (cleared, _) = empty.filtered(vec![], db, &objects, &cancel).await?;
        assert_eq!(cleared.charts.first().map(|g| g.used), Some(6));
        *board.pages.first_mut().context("missing dashboard")? = view;
        let mut saved: Board = serde_json::from_slice(&serde_json::to_vec(&board)?)?;
        db.driver
            .execute_sql(&named(
                &db.kind,
                "UPDATE qa_dashboard SET status='paid' WHERE id=6",
            ))
            .await?;
        computed.refresh(0, db, &objects, &cancel).await?;
        let first = computed
            .pages
            .first()
            .and_then(|page| page.charts.first())
            .and_then(|g| g.points.first())
            .context("missing recalculated group")?;
        assert_eq!((first.label.as_str(), first.value), ("B", 90.));
        saved.refresh(0, db, &objects, &cancel).await?;
        assert_eq!(
            saved
                .pages
                .first()
                .and_then(|p| p.charts.first())
                .map(|g| g.used),
            Some(4)
        );
        verify_queries(db, &objects, &cancel).await?;
        let before = serde_json::to_string(&saved)?;
        db.driver
            .execute_sql(&named(
                &db.kind,
                "ALTER TABLE qa_dashboard ADD COLUMN new_field INT",
            ))
            .await?;
        assert!(saved.refresh(0, db, &objects, &cancel).await.is_err());
        assert_eq!(before, serde_json::to_string(&saved)?);
        db.driver
            .execute_sql(&named(&db.kind, "DROP TABLE qa_dashboard"))
            .await?;
        Ok(())
    }

    /// Charts on a query refresh from the server, and filters reach the other pages.
    async fn verify_queries(
        db: &Source,
        objects: &[String],
        cancel: &CancellationToken,
    ) -> Result<()> {
        let sql = named(
            &db.kind,
            "SELECT city, SUM(amount) AS total FROM qa_dashboard GROUP BY city ORDER BY city;",
        );
        let sample = db.query_sample(&sql, 100).await?;
        let mut spec = Spec::suggest(&sample);
        (spec.group, spec.measure, spec.metric) = (0, 1, Metric::Sum);
        let origin = Some(Origin::Query(sql));
        let mut board = Board::default();
        board.add("One", spec.plot(&sample, origin.clone(), 100, "")?)?;
        board.add("Two", spec.plot(&sample, origin, 100, "")?)?;
        let mut board: Board = serde_json::from_slice(&serde_json::to_vec(&board)?)?;
        let total = |board: &Board, page: usize| -> f64 {
            let points = board.pages.get(page).and_then(|p| p.charts.first());
            points.map_or(0., |g| g.points.iter().map(|p| p.value).sum())
        };
        let start = total(&board, 0);
        let change = |amount: i32| {
            let sql = format!("UPDATE qa_dashboard SET amount = amount + ({amount}) WHERE id = 1");
            named(&db.kind, &sql)
        };
        db.driver.execute_sql(&change(5)).await?;
        assert_eq!(board.refresh(0, db, objects, cancel).await?, 1);
        assert!((total(&board, 0) - start - 5.).abs() < 1e-8);
        db.driver.execute_sql(&change(-5)).await?;

        let field = sample
            .set
            .columns
            .first()
            .context("no column")?
            .name
            .clone();
        let first = board.pages.first_mut().context("no page")?;
        first.filters = vec![rule(&field, Operator::Equal, "B", "")];
        assert_eq!(board.share_filters(0, db, objects, cancel).await?, 1);
        assert_eq!(board.share_filters(0, db, objects, cancel).await?, 0);
        let second = board.pages.get(1).context("no page")?;
        assert_eq!(second.charts.first().map(|g| g.points.len()), Some(1));
        for refused in [
            "DELETE FROM qa_dashboard",
            "SELECT 1; SELECT 2",
            "SELECT * INTO copied FROM qa_dashboard",
            "WITH gone AS (DELETE FROM qa_dashboard RETURNING id) SELECT * FROM gone",
        ] {
            assert!(db.query_sample(refused, 10).await.is_err(), "{refused}");
        }
        Ok(())
    }

    async fn verify_slicers(
        db: &Source,
        page: &Page,
        objects: &[String],
        cancel: &CancellationToken,
    ) -> Result<()> {
        let city = Slicer {
            field: "city".into(),
            selected: [Some("B".to_owned())].into(),
            ..Default::default()
        };
        let status = Slicer {
            field: "status".into(),
            selected: [None, Some("open".to_owned())].into(),
            ..Default::default()
        };
        let controls = vec![city.clone(), status.clone()];
        let (sliced, _) = page
            .configured(vec![], controls.clone(), db, objects, cancel)
            .await?;
        assert_eq!(
            sliced.charts.iter().map(|g| g.used).collect::<Vec<_>>(),
            [2, 2, 6]
        );
        let grouped = db
            .rows(&named(
                &db.kind,
                "SELECT SUM(amount) FROM qa_dashboard WHERE city='B' AND (status='open' OR status \
                 IS NULL)",
            ))
            .await?;
        assert_eq!(
            sliced
                .charts
                .first()
                .and_then(|g| g.points.first())
                .map(|p| p.value),
            grouped
                .rows
                .first()
                .and_then(|r| r.first())
                .and_then(number)
        );
        let counter = |page: &Page, field: &str, value: Option<&str>| {
            page.slicers
                .iter()
                .find(|s| s.field == field)?
                .choices
                .as_ref()?
                .get(&value.map(str::to_owned))
                .copied()
        };
        assert_eq!(counter(&sliced, "city", Some("B")), Some(2));
        assert_eq!(counter(&sliced, "city", Some("A")), Some(0));
        assert_eq!(counter(&sliced, "status", Some("paid")), Some(1));
        assert_eq!(counter(&sliced, "status", None), Some(1));
        assert!(sliced.html().contains("（NULL）"));
        assert!(sliced.svg().contains("status 属于"));
        let saved: Page = serde_json::from_slice(&serde_json::to_vec(&sliced)?)?;
        assert!(saved.slicers.iter().all(|s| s.choices.is_none()));
        let (view, _) = saved
            .filtered(
                vec![rule("amount", Operator::AtMost, "30", "")],
                db,
                objects,
                cancel,
            )
            .await?;
        assert_eq!(counter(&view, "status", Some("open")), Some(0));
        assert_eq!(counter(&view, "status", None), Some(1));
        assert_eq!(view.charts.first().map(|g| g.used), Some(1));
        let empty_city = Slicer {
            field: "city".into(),
            selected: [Some("<x>".to_owned())].into(),
            ..Default::default()
        };
        let (empty, _) = view
            .configured(vec![], vec![empty_city, status], db, objects, cancel)
            .await?;
        assert_eq!(empty.charts.first().map(|g| g.used), Some(0));
        assert_eq!(counter(&empty, "city", Some("<x>")), Some(0));
        assert_eq!(counter(&empty, "city", Some("B")), Some(2));
        assert!(empty.html().contains("&lt;x&gt;"));
        let (all, _) = empty
            .configured(vec![], vec![], db, objects, cancel)
            .await?;
        assert_eq!(all.charts.first().map(|g| g.used), Some(6));
        assert!(
            all.configured(vec![], vec![city.clone(), city], db, objects, cancel)
                .await
                .is_err()
        );
        let cancelled = cancel.child_token();
        cancelled.cancel();
        assert!(
            all.configured(vec![], controls, db, objects, &cancelled)
                .await
                .is_err()
        );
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
