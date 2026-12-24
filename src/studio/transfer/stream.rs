//! Keyset copy for tables too large to hold in a single review. Preflight
//! keeps one page for review and one digest per batch. A write re-reads
//! and validates every batch before opening its destination transaction.
//! No source values are persisted to disk, including resume positions.
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{
    Destination, Layout, Method, Plan, Request, Source, check_cancel, index, primary_key_names,
};
use crate::{
    config::connection::DatabaseKind,
    db::{PageQueryRequest, QueryResultSet, quote_identifier, schema::TableSchema, value::DbValue},
    engine::TableData,
    i18n::{tf, tr},
    import::stored_literal,
};

const MAX_BATCHES: u64 = 200_000;
const MAX_ROWS: u64 = 100_000_000;
const MAX_KEY_BYTES: usize = 16 * 1024;
const MAX_INSERT_BYTES: usize = 1024 * 1024;

pub(crate) struct Stream {
    pub first: Arc<Plan>,
    pub rows: u64,
    scan: Scan,
    proofs: Vec<[u8; 32]>,
}

struct Scan {
    request: Request,
    source: Source,
    layout: Layout,
    destination: Destination,
    keys: Vec<String>,
    batch: u32,
}

#[derive(Clone, Default)]
pub(crate) struct Checkpoint {
    next: usize,
    after: Vec<DbValue>,
    committed: u64,
    target: Option<TableSchema>,
    target_rows: Option<u64>,
}

impl Checkpoint {
    pub fn committed(&self) -> u64 {
        self.committed
    }
}

pub(crate) enum Outcome {
    Complete,
    Paused(Checkpoint),
}

#[derive(Default)]
pub(crate) struct Progress {
    completed: AtomicU64,
    total: AtomicU64,
}
impl Progress {
    pub fn status(&self) -> (u64, u64) {
        (
            self.completed.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }
}

fn supported(kind: &DatabaseKind) -> bool {
    kind.engine()
        .data()
        .is_some_and(|data| data.rules().streams)
}

fn key_literal(kind: &DatabaseKind, value: &DbValue) -> Result<String> {
    match value {
        DbValue::Null => bail!(tr("源主键含 NULL，无法安全分批读取")),
        DbValue::Float(v) if !v.is_finite() => bail!(tr("不支持非有限浮点主键")),
        DbValue::Text(s) | DbValue::DateTime(s) | DbValue::Json(s) => {
            ensure!(s.len() <= MAX_KEY_BYTES, tr("主键文本过长"))
        }
        DbValue::Bytes(b) => ensure!(b.len() <= MAX_KEY_BYTES, tr("主键二进制值过长")),
        _ => {}
    }
    Ok(stored_literal(value, kind))
}

fn seek(kind: &DatabaseKind, keys: &[String], after: &[DbValue]) -> Result<Option<String>> {
    if after.is_empty() {
        return Ok(None);
    }
    ensure!(
        after.len() == keys.len() && keys.len() <= 32,
        tr("分页主键不匹配")
    );
    // A nested disjunction is portable to SQL Server, which lacks row
    // comparisons. The database applies each key's native collation.
    let mut condition = String::new();
    for (key, value) in keys.iter().zip(after).rev() {
        let name = quote_identifier(kind, key);
        let literal = key_literal(kind, value)?;
        let gt = format!("{name} > {literal}");
        condition = if condition.is_empty() {
            gt
        } else {
            format!("({gt} OR ({name} = {literal} AND {condition}))")
        };
        ensure!(condition.len() <= 256 * 1024, tr("分页主键过大"));
    }
    Ok(Some(condition))
}

fn fingerprint(plan: &Plan) -> [u8; 32] {
    let mut digest = Sha256::new();
    for sql in &plan.statements {
        digest.update(sql.len().to_le_bytes());
        digest.update(sql.as_bytes());
    }
    digest.finalize().into()
}

struct Page {
    plan: Plan,
    last: Vec<DbValue>,
}

impl Scan {
    async fn read(&self, after: &[DbValue], cancel: &CancellationToken) -> Result<Page> {
        check_cancel(cancel)?;
        let set = self
            .source
            .driver
            .query_page(PageQueryRequest {
                table: self.request.from.clone(),
                schema: (!self.source.namespace.is_empty()).then(|| self.source.namespace.clone()),
                offset: 0,
                limit: self.batch,
                order_by: self.keys.iter().map(|k| (k.clone(), false)).collect(),
                where_clause: seek(&self.source.kind, &self.keys, after)?,
            })
            .await?;
        check_cancel(cancel)?;
        ensure!(
            set.rows.len() <= usize::try_from(self.batch)?,
            tr("服务器未按批次大小返回数据")
        );
        let last = self.next_key(&set)?;
        ensure!(
            last.is_empty() || last != after,
            tr("主键分页未前进，已停止")
        );
        let create = after.is_empty().then(|| self.layout.ddl.clone()).flatten();
        let mut plan = Plan::new(self.destination.clone(), self.layout.table.clone(), create);
        if !set.rows.is_empty() {
            self.request
                .compare(&mut plan, &set, None, &self.layout.mapping, cancel)?;
            ensure!(plan.inserts == set.rows.len(), tr("分批预览与源行数不符"));
        }
        Ok(Page { plan, last })
    }

    fn next_key(&self, set: &QueryResultSet) -> Result<Vec<DbValue>> {
        let Some(last) = set.rows.last() else {
            return Ok(Vec::new());
        };
        self.keys
            .iter()
            .map(|field| {
                let position = index(set, field)?;
                ensure!(
                    set.rows
                        .iter()
                        .all(|r| !matches!(r.get(position), None | Some(DbValue::Null))),
                    tf!(
                        "源主键「{field}」含 NULL",
                        "Source primary key \"{field}\" has NULLs"
                    )
                );
                let value = last.get(position).context(tr("源记录缺少主键"))?;
                key_literal(&self.source.kind, value)?;
                Ok(value.clone())
            })
            .collect()
    }

    async fn count(&self) -> Result<u64> {
        self.source
            .driver
            .count_rows(&self.request.from, None)
            .await
            .context(tr("无法统计源表行数"))
    }

    async fn verify_source(&self, expected: u64) -> Result<()> {
        let latest = self.source.schema(&self.request.from).await?;
        ensure!(
            latest.columns == self.layout.source.columns && self.count().await? == expected,
            tr("源表结构或行数已改变，请重新预览")
        );
        Ok(())
    }

    fn batch_inserts(&self, plan: &mut Plan) -> Result<()> {
        let data = self.destination.db.kind.data()?;
        if !data.rules().multiple_rows {
            self.batch_statements(plan, data);
            return Ok(());
        }
        let names = self
            .layout
            .mapping
            .iter()
            .filter(|m| m.source.is_some())
            .map(|m| quote_identifier(&self.destination.db.kind, &m.target))
            .collect::<Vec<_>>()
            .join(", ");
        let head = format!(
            "INSERT INTO {} ({names}) VALUES ",
            self.destination.db.object(&plan.table.name)
        );
        let mut batch = String::new();
        let mut statements = Vec::new();
        for (i, stmt) in plan.statements.drain(..).enumerate() {
            let values = stmt
                .strip_prefix(&head)
                .context(tr("批量写入的表或字段不一致"))?;
            if !batch.is_empty()
                && (i % 250 == 0 || batch.len().saturating_add(values.len()) >= MAX_INSERT_BYTES)
            {
                statements.push(std::mem::take(&mut batch));
            }
            batch.push_str(if batch.is_empty() { &head } else { "," });
            batch.push_str(values);
        }
        if !batch.is_empty() {
            statements.push(batch);
        }
        plan.statements = statements;
        Ok(())
    }
}

/// Oracle allows 999 columns in all rows of one `INSERT ALL`.
const MAX_JOINED_CELLS: usize = 900;

impl Scan {
    fn batch_statements(&self, plan: &mut Plan, data: &dyn TableData) {
        let filled = |name: &str| {
            self.layout
                .mapping
                .iter()
                .any(|m| m.source.is_some() && m.target == name)
        };
        // A sequence advances once per statement, so its rows would get the same number.
        if plan
            .table
            .columns
            .iter()
            .any(|c| !filled(&c.name) && (!c.extra.is_empty() || c.default_value.is_some()))
        {
            return;
        }
        let rows = (MAX_JOINED_CELLS / self.layout.mapping.len().max(1)).max(1);
        let mut statements = Vec::new();
        let mut batch = Vec::new();
        let mut size = 0_usize;
        let flush = |batch: &mut Vec<String>, statements: &mut Vec<String>| {
            if batch.len() == 1 {
                statements.append(batch);
            } else if !batch.is_empty() {
                match data.insert_all(batch) {
                    Some(statement) => {
                        statements.push(statement);
                        batch.clear();
                    }
                    None => statements.append(batch),
                }
            }
        };
        for statement in plan.statements.drain(..) {
            // A statement with its own declarations cannot join others.
            let alone = !statement.starts_with("INSERT INTO ");
            if alone
                || batch.len() >= rows
                || size.saturating_add(statement.len()) > MAX_INSERT_BYTES
            {
                flush(&mut batch, &mut statements);
                size = 0;
            }
            if alone {
                statements.push(statement);
            } else {
                size = size.saturating_add(statement.len());
                batch.push(statement);
            }
        }
        flush(&mut batch, &mut statements);
        plan.statements = statements;
    }
}

/// Whether a table can be copied in batches between these engines.
pub fn pageable(from: &DatabaseKind, to: &DatabaseKind, schema: &TableSchema) -> bool {
    supported(from) && supported(to) && (1..=32).contains(&primary_key_names(schema).len())
}

impl Request {
    pub(crate) async fn prepare_stream(
        self,
        source: Source,
        destination: Destination,
        batch: u32,
        progress: &Progress,
        cancel: &CancellationToken,
    ) -> Result<Stream> {
        ensure!(
            self.method != Method::Sync && !self.delete,
            tr("分批复制不能比较、更新或删除目标行")
        );
        ensure!((1..=5000).contains(&batch), tr("每批需 1 到 5000 行"));
        ensure!(
            supported(&source.kind) && supported(&destination.db.kind),
            tr("该数据库不支持按主键分批传输")
        );
        let layout = self.layout(&source, &destination, cancel).await?;
        let keys = primary_key_names(&layout.source);
        ensure!(
            (1..=32).contains(&keys.len()),
            tr("源表需要 1 至 32 个主键字段，请改用完整预览或文件导出")
        );
        let scan = Scan {
            request: self,
            source,
            layout,
            destination,
            keys,
            batch,
        };
        let expected = scan.count().await?;
        ensure!(
            expected <= MAX_ROWS && expected.div_ceil(u64::from(batch)) <= MAX_BATCHES,
            tr("分批传输最多 1 亿行或 20 万批，请调整批次大小")
        );
        progress.total.store(expected, Ordering::Relaxed);
        let mut proofs = Vec::new();
        let mut after = Vec::new();
        let mut rows = 0_u64;
        let mut first = None;
        loop {
            let page = scan.read(&after, cancel).await.with_context(|| {
                tf!(
                    "预览第 {} 批失败",
                    "Could not preview batch {}",
                    proofs.len().saturating_add(1)
                )
            })?;
            let count = u64::try_from(page.plan.inserts)?;
            rows = rows.checked_add(count).context(tr("行数超出范围"))?;
            ensure!(
                rows <= expected && (count != 0 || expected == 0),
                tr("源表行数已改变，无法完成预览")
            );
            proofs.push(fingerprint(&page.plan));
            if first.is_none() {
                first = Some(Arc::new(page.plan));
            }
            progress.completed.store(rows, Ordering::Relaxed);
            if rows == expected {
                break;
            }
            ensure!(
                count == u64::from(batch),
                tr("主键分页提前结束，请检查源表")
            );
            after = page.last;
        }
        check_cancel(cancel)?;
        scan.verify_source(expected).await?;
        Ok(Stream {
            first: first.context(tr("未读取首批数据"))?,
            scan,
            proofs,
            rows,
        })
    }
}

impl Stream {
    pub fn batch(&self) -> u32 {
        self.scan.batch
    }
    pub fn keys(&self) -> String {
        self.scan.keys.join(", ")
    }
    pub fn batches(&self) -> usize {
        self.proofs.len()
    }

    pub async fn apply(
        &self,
        checkpoint: Option<Checkpoint>,
        progress: &Progress,
        cancel: &CancellationToken,
    ) -> Result<Outcome> {
        let mut state = checkpoint.unwrap_or_default();
        progress.total.store(self.rows, Ordering::Relaxed);
        progress.completed.store(state.committed, Ordering::Relaxed);
        let result = self.write(&mut state, progress, cancel).await;
        if let Err(error) = result {
            return Err(error.context(tf!(
                "分批传输已停止 · 已确认提交 {} 行，未自动重试，请核对目标表",
                "The transfer stopped · {} rows confirmed as committed. It was not retried. Check \
                 the target table",
                state.committed
            )));
        }
        if state.next < self.proofs.len() {
            if state.committed > 0 {
                state.target_rows = Some(self.target_count().await.with_context(|| {
                    tf!(
                        "已提交 {} 行，暂停时无法核对目标表，继续前请检查数据",
                        "{} rows committed. The target table could not be checked when pausing. \
                         Check the data before you continue",
                        state.committed
                    )
                })?);
            }
            return Ok(Outcome::Paused(state));
        }
        ensure!(state.committed == self.rows, tr("提交行数与预览不一致"));
        Ok(Outcome::Complete)
    }

    async fn target_count(&self) -> Result<u64> {
        self.first
            .target
            .db
            .driver
            .count_rows(&self.first.table.name, None)
            .await
    }

    async fn write(
        &self,
        state: &mut Checkpoint,
        progress: &Progress,
        cancel: &CancellationToken,
    ) -> Result<()> {
        ensure!(!self.first.target.read_only, tr("目标为只读连接"));
        self.scan.verify_source(self.rows).await?;
        if let Some(rows) = state.target_rows {
            ensure!(
                self.target_count().await? == rows,
                tr("暂停后目标表行数已改变，不能继续")
            );
        }
        for (index, expected) in self.proofs.iter().enumerate().skip(state.next) {
            if cancel.is_cancelled() {
                break;
            }
            let number = index.saturating_add(1);
            let page = self.scan.read(&state.after, cancel).await;
            if cancel.is_cancelled() {
                break;
            }
            let Page { mut plan, last } = page
                .with_context(|| tf!("读取第 {number} 批失败", "Could not read batch {number}"))?;
            ensure!(
                fingerprint(&plan) == *expected,
                tf!(
                    "第 {number} 批源数据在预览后发生变化",
                    "The source data of batch {number} changed after the preview"
                )
            );
            if let Some(table) = &state.target {
                plan.table = table.clone();
            }
            self.scan.batch_inserts(&mut plan)?;
            if cancel.is_cancelled() {
                break;
            }
            // Never drop an in-flight commit. Only advance the cursor after
            // the driver has acknowledged this transaction.
            let count = plan
                .apply()
                .await
                .with_context(|| tf!("第 {number} 批写入失败", "Could not write batch {number}"))?;
            let inserted = u64::try_from(plan.inserts)?;
            ensure!(
                count == inserted,
                tf!(
                    "第 {number} 批提交返回 {count} 行，预期 {inserted} 行，需检查触发器或写入规则",
                    "Batch {number} committed {count} rows instead of {inserted}. Check the \
                     triggers or write rules"
                )
            );
            state.next = number;
            state.committed = state.committed.saturating_add(inserted);
            state.after = last;
            progress.completed.store(state.committed, Ordering::Relaxed);
            if plan.create.is_some() && number < self.proofs.len() {
                let actual = plan.target.db.schema(&plan.table.name).await?;
                ensure!(
                    actual
                        .columns
                        .iter()
                        .map(|c| (&c.name, c.primary_key))
                        .eq(plan.table.columns.iter().map(|c| (&c.name, c.primary_key))),
                    tr("建表后列名或主键与预览不一致")
                );
                state.target = Some(actual);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use tokio::{sync::watch, time::timeout};

    use super::*;
    use crate::{
        export::{SqlDumpMode, dump_database_sql},
        restore::restore_sql_file,
        studio::{
            checks::{named, scratch},
            demo, listed_name,
            transfer::free_name,
        },
    };

    fn request() -> Request {
        Request {
            from: "stream_from".into(),
            to: "stream_copy".into(),
            method: Method::Create,
            mapping: Vec::new(),
            insert: true,
            update: false,
            delete: false,
            limit: 1000,
        }
    }

    fn destination(db: &Source) -> Destination {
        Destination {
            db: db.clone(),
            read_only: false,
            label: "sandbox".into(),
        }
    }

    #[tokio::test]
    async fn test_should_stop_on_changed_batches_before_inserting_unreviewed_rows() -> Result<()> {
        let source = demo().await?;
        source
            .driver
            .execute_sql(
                "CREATE TABLE stream_from(region TEXT, id INTEGER, note TEXT, PRIMARY \
                 KEY(region,id));
        INSERT INTO stream_from VALUES('a''b',1,'A'),('a''b',2,'B'),('b',1,'C'),('c',2,'D')",
            )
            .await?;
        let target = demo().await?;
        let progress = Progress::default();
        let cancel = CancellationToken::new();
        let stream = request()
            .prepare_stream(source.clone(), destination(&target), 2, &progress, &cancel)
            .await?;
        assert_eq!(progress.status(), (4, 4));
        source
            .driver
            .execute_sql("UPDATE stream_from SET note='changed' WHERE region='b'")
            .await?;
        let error = stream
            .apply(None, &progress, &cancel)
            .await
            .err()
            .context("stale insert should fail")?;
        assert!(format!("{error:#}").contains("第 2 批源数据"), "{error:#}");
        assert_eq!(progress.status(), (2, 4));
        assert_eq!(target.driver.count_rows("stream_copy", None).await?, 2);
        Ok(())
    }

    #[tokio::test]
    async fn test_should_require_a_non_null_key_and_never_delete_by_partial_page() -> Result<()> {
        let from = demo().await?;
        let to = demo().await?;
        let progress = Progress::default();
        let cancel = CancellationToken::new();
        from.driver
            .execute_sql("CREATE TABLE stream_from(pk TEXT)")
            .await?;
        assert!(
            request()
                .prepare_stream(from.clone(), destination(&to), 100, &progress, &cancel)
                .await
                .is_err()
        );
        from.driver
            .execute_sql(
                "DROP TABLE stream_from;CREATE TABLE stream_from(pk TEXT PRIMARY KEY);
            INSERT INTO stream_from VALUES(NULL),('x')",
            )
            .await?;
        for req in [
            request(),
            Request {
                method: Method::Sync,
                ..request()
            },
            Request {
                delete: true,
                ..request()
            },
        ] {
            assert!(
                req.prepare_stream(from.clone(), destination(&to), 100, &progress, &cancel)
                    .await
                    .is_err()
            );
        }
        assert!(
            !to.driver
                .list_tables(&to.namespace)
                .await?
                .contains(&"stream_copy".to_owned())
        );
        Ok(())
    }

    #[tokio::test]
    async fn test_should_pause_after_a_committed_page_and_resume_on_a_composite_key() -> Result<()>
    {
        let source = demo().await?;
        let target = demo().await?;
        source
            .driver
            .execute_sql(
                "CREATE TABLE stream_from(region TEXT NOT NULL, id INTEGER, note TEXT, PRIMARY \
                 KEY(region,id));
             WITH RECURSIVE d(n) AS(SELECT 1 UNION ALL SELECT n+1 FROM d WHERE n<751)
             INSERT INTO stream_from SELECT CASE WHEN n%2=0 THEN 'O''Neil' ELSE '西部' END, n, 'a; \
                 b' FROM d;",
            )
            .await?;
        let progress = Progress::default();
        let cancel = CancellationToken::new();
        let stream = request()
            .prepare_stream(
                source,
                destination(&target),
                25,
                &Progress::default(),
                &cancel,
            )
            .await?;
        assert_eq!(
            (stream.rows, stream.batches(), stream.batch()),
            (751, 31, 25)
        );
        let pause = async {
            while progress.status().0 < 25 {
                tokio::task::yield_now().await;
            }
            cancel.cancel()
        };
        let (result, stop) = tokio::join!(
            stream.apply(None, &progress, &cancel),
            timeout(Duration::from_secs(5), pause)
        );
        stop?;
        let Outcome::Paused(position) = result? else {
            bail!("copy did not pause")
        };
        assert!(position.committed() >= 25 && position.committed() < stream.rows);
        assert_eq!(
            target.driver.count_rows("stream_copy", None).await?,
            position.committed()
        );
        let done = stream
            .apply(Some(position), &progress, &CancellationToken::new())
            .await?;
        assert!(matches!(done, Outcome::Complete));
        assert_eq!(target.driver.count_rows("stream_copy", None).await?, 751);
        assert_eq!(progress.status(), (751, 751));
        Ok(())
    }

    #[tokio::test]
    async fn test_should_roll_back_only_the_failing_append_batch_and_refuse_read_only_writes()
    -> Result<()> {
        use super::super::by_name;
        let source = demo().await?;
        let target = demo().await?;
        source
            .driver
            .execute_sql(
                "CREATE TABLE stream_from(id INTEGER PRIMARY KEY, note TEXT);
            INSERT INTO stream_from VALUES(1,'A'),(2,'B'),(3,'C'),(4,'D')",
            )
            .await?;
        target
            .driver
            .execute_sql(
                "CREATE TABLE stream_copy(id INTEGER PRIMARY KEY, note TEXT);
            INSERT INTO stream_copy VALUES(4,'original')",
            )
            .await?;
        let progress = Progress::default();
        let cancel = CancellationToken::new();
        let mapping = by_name(
            &source.schema("stream_from").await?,
            &target.schema("stream_copy").await?,
            &target.kind,
        );
        let req = Request {
            method: Method::Append,
            mapping,
            ..request()
        };
        let blocked = req
            .clone()
            .prepare_stream(
                source.clone(),
                Destination {
                    read_only: true,
                    ..destination(&target)
                },
                2,
                &progress,
                &cancel,
            )
            .await?;
        assert!(blocked.apply(None, &progress, &cancel).await.is_err());
        assert_eq!(target.driver.count_rows("stream_copy", None).await?, 1);
        let stream = req
            .prepare_stream(source, destination(&target), 2, &progress, &cancel)
            .await?;
        let error = stream
            .apply(None, &progress, &cancel)
            .await
            .err()
            .context("key conflict should fail")?;
        assert!(
            format!("{error:#}").contains("已确认提交 2 行"),
            "{error:#}"
        );
        assert_eq!(target.driver.count_rows("stream_copy", None).await?, 3);
        assert_eq!(
            target
                .driver
                .count_rows("stream_copy", Some("id=3"))
                .await?,
            0
        );
        let original = target
            .rows("SELECT note FROM stream_copy WHERE id=4")
            .await?;
        assert_eq!(original.rows[0][0].display(), "original");
        Ok(())
    }

    /// Declarations and values that a portable type would widen or turn into text.
    fn native_columns(kind: &DatabaseKind) -> Vec<(&'static str, &'static str)> {
        if *kind == DatabaseKind::Postgres {
            return vec![
                ("smallint", "-7"),
                ("integer", "42"),
                ("real", "1.5"),
                ("numeric(12,2)", "10.50"),
                ("boolean", "true"),
                ("uuid", "'3f1c9b1e-6f0f-4a55-9d10-0f3b7f1f2a01'"),
                ("jsonb", "'{\"a\": [1, null, \"it''s\"]}'"),
                ("json", "'{\"b\":2}'"),
                ("bytea", "'\\x00ff27'"),
                ("date", "'2024-02-29'"),
                ("date", "'infinity'"),
                ("date", "'0044-03-15 BC'"),
                ("time without time zone", "'08:09:10'"),
                ("time with time zone", "'08:09:10+05:30'"),
                ("timestamp without time zone", "'-infinity'"),
                (
                    "timestamp with time zone",
                    "'2024-02-29 08:09:10.123456+00'",
                ),
                ("interval", "'1 day 02:03:04'"),
                ("inet", "'10.0.0.1'"),
                ("bit varying(8)", "B'1010'"),
                ("integer[]", "'{1,NULL,3}'"),
                ("text[]", "'{a,\"b,c\"}'"),
                ("int4range", "'[1,5)'"),
                ("point", "'(1,2)'"),
            ];
        }
        let mut columns = vec![
            ("smallint", "-7"),
            ("int unsigned", "4294967295"),
            ("bigint unsigned", "18446744073709551615"),
            ("tinyint(1)", "1"),
            ("tinyint(1)", "5"),
            ("float", "1.1"),
            ("decimal(12,2)", "10.50"),
            ("enum('a','b')", "'b'"),
            ("set('x','y')", "'x,y'"),
            ("year", "2024"),
            ("date", "'2024-02-29'"),
            ("time", "'08:09:10'"),
            ("time(3)", "'-100:09:10.125'"),
            ("timestamp(3)", "'2024-02-29 08:09:10.120'"),
            ("datetime(6)", "'2024-02-29 08:09:10.123456'"),
            ("varbinary(8)", "X'00ff27'"),
            ("mediumblob", "X'00ff27'"),
            ("tinytext", "'it''s'"),
            ("bit(1)", "b'1'"),
            ("bit(8)", "b'10100101'"),
            ("point", "ST_GeomFromText('POINT(1 2)')"),
        ];
        // MariaDB stores JSON as LONGTEXT, and the default mode of MySQL refuses a zero date.
        if *kind == DatabaseKind::Mysql {
            columns.push(("json", "'{\"a\": [1, null]}'"));
        } else {
            columns.extend([
                ("date", "'0000-00-00'"),
                ("datetime(3)", "'0000-00-00 00:00:00'"),
            ]);
        }
        columns
    }

    #[tokio::test]
    #[ignore = "a disposable PostgreSQL, MySQL or MariaDB server launched by \
                scripts/docker-tests.py"]
    async fn live_copy_in_the_same_engine_keeps_types_and_values() -> Result<()> {
        let db = scratch("TABULA_TEST_STUDIO_URI").await?;
        let (progress, cancel) = (Progress::default(), CancellationToken::new());
        let (mut fields, mut values, mut nulls) = (vec![], vec![], vec![]);
        for (index, (declared, value)) in native_columns(&db.kind).into_iter().enumerate() {
            fields.push(format!("c{index} {declared} NULL"));
            values.push(value);
            nulls.push("NULL");
        }
        let statements = [
            format!(
                "CREATE TABLE typed(id INTEGER PRIMARY KEY, {})",
                fields.join(", ")
            ),
            format!("INSERT INTO typed VALUES (1, {})", values.join(", ")),
            format!("INSERT INTO typed VALUES (2, {})", nulls.join(", ")),
        ];
        for sql in &statements {
            db.driver.execute_sql(sql).await?;
        }
        let folder = tempfile::tempdir()?;
        let (dump, ..) = dump_database_sql(
            db.driver.as_ref(),
            db.kind.clone(),
            &db.namespace,
            SqlDumpMode::StructureAndData,
            folder.path().join("typed.sql"),
            cancel.clone(),
            Arc::default(),
        )
        .await?;
        db.driver.execute_sql("DROP TABLE typed").await?;
        let (sent, _) = watch::channel(0);
        restore_sql_file(
            dump,
            db.driver.clone(),
            db.kind.clone(),
            sent,
            cancel.clone(),
            false,
        )
        .await?;
        db.driver
            .execute_sql("ALTER TABLE typed RENAME TO typed_dump")
            .await?;
        if db.kind == DatabaseKind::Postgres {
            // The index of the key keeps its name.
            db.driver
                .execute_sql("ALTER INDEX typed_pkey RENAME TO typed_dump_pkey")
                .await?;
        }
        for sql in &statements {
            db.driver.execute_sql(sql).await?;
        }
        Request::copy("typed".into(), "typed_stream".into())
            .prepare_stream(db.clone(), destination(&db), 1, &progress, &cancel)
            .await?
            .apply(None, &progress, &cancel)
            .await?;
        Request::copy("typed".into(), "typed_plan".into())
            .prepare(&db, destination(&db), &cancel)
            .await?
            .apply()
            .await?;
        let types = |table: &TableSchema| {
            let columns = table.columns.iter();
            columns.map(|c| c.data_type.clone()).collect::<Vec<_>>()
        };
        let expected = types(&db.schema("typed").await?);
        for copy in ["typed_dump", "typed_stream", "typed_plan"] {
            assert_eq!(types(&db.schema(copy).await?), expected, "{copy}");
            assert_eq!(db.driver.count_rows(copy, None).await?, 2);
            // The server compares, because a wrong reader would hide its own mistake.
            for (index, declared) in expected.iter().enumerate().skip(1) {
                let name = format!("c{}", index - 1);
                let same = if db.kind == DatabaseKind::Postgres {
                    format!("a.{name}::text IS NOT DISTINCT FROM b.{name}::text")
                } else {
                    format!("a.{name} <=> b.{name}")
                };
                let sql = format!(
                    "SELECT a.id FROM typed a JOIN {copy} b ON a.id=b.id WHERE NOT ({same})"
                );
                let differs = db.rows(&sql).await?.rows;
                assert!(
                    differs.is_empty(),
                    "{copy}: {declared} differs in {differs:?}"
                );
            }
        }
        for table in ["typed_dump", "typed_stream", "typed_plan", "typed"] {
            db.driver
                .execute_sql(&format!("DROP TABLE {table}"))
                .await?;
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "a pair of disposable servers launched by scripts/docker-tests.py"]
    async fn live_paste_picks_a_free_name_and_keeps_every_row() -> Result<()> {
        let from = scratch("TABULA_TEST_STUDIO_URI").await?;
        let to = scratch("TABULA_TEST_DESTINATION_URI").await?;
        let (progress, cancel) = (Progress::default(), CancellationToken::new());
        for (key, paged) in [(" PRIMARY KEY", true), ("", false)] {
            for sql in [
                format!("CREATE TABLE pasted(id INT NOT NULL{key}, label VARCHAR(40))"),
                "INSERT INTO pasted VALUES (1,'O''Neil'),(2,NULL),(3,'汇总')".into(),
            ] {
                from.driver.execute_sql(&named(&from.kind, &sql)).await?;
            }
            let schema = from.schema("pasted").await?;
            assert_eq!(pageable(&from.kind, &to.kind, &schema), paged);
            for expected in ["pasted", "pasted_copy", "pasted_copy2"] {
                let name = free_name(&from.kind, &to, "pasted").await?;
                assert_eq!(name, listed_name(&to.kind, expected));
                let request = Request::copy("pasted".into(), name);
                if paged {
                    let stream = request
                        .prepare_stream(from.clone(), destination(&to), 2, &progress, &cancel)
                        .await?;
                    let done = stream.apply(None, &progress, &cancel).await?;
                    assert!(matches!(done, Outcome::Complete));
                } else {
                    request
                        .prepare(&from, destination(&to), &cancel)
                        .await?
                        .apply()
                        .await?;
                }
                assert_eq!(to.driver.count_rows(expected, None).await?, 3);
            }
            for name in ["pasted", "pasted_copy", "pasted_copy2"] {
                to.driver
                    .execute_sql(&named(&to.kind, &format!("DROP TABLE {name}")))
                    .await?;
            }
            from.driver
                .execute_sql(&named(&from.kind, "DROP TABLE pasted"))
                .await?;
        }
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires two separate disposable relational Docker databases"]
    async fn test_should_stream_large_cross_engine_copy() -> Result<()> {
        let from = scratch("TABULA_TEST_STUDIO_URI").await?;
        let to = scratch("TABULA_TEST_DESTINATION_URI").await?;
        ensure!(
            std::env::var("TABULA_TEST_STUDIO_URI")?
                != std::env::var("TABULA_TEST_DESTINATION_URI")?
        );
        from.driver
            .execute_sql(&named(
                &from.kind,
                "CREATE TABLE stream_from(part INT NOT NULL, seq BIGINT NOT NULL, label \
                 VARCHAR(64),PRIMARY KEY(part,seq))",
            ))
            .await?;
        let nums = if from.kind == DatabaseKind::Postgres {
            "SELECT generate_series(0,100002) AS n".to_owned()
        } else if from.kind == DatabaseKind::Oracle {
            "SELECT LEVEL-1 AS n FROM DUAL CONNECT BY LEVEL<=100003".to_owned()
        } else {
            let digits = "(SELECT 0 d UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 \
                          UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL \
                          SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9)";
            format!(
                "SELECT a.d+b.d*10+c.d*100+e.d*1000+f.d*10000+g.d*100000 n FROM {digits} a CROSS \
                 JOIN {digits} b CROSS JOIN {digits} c CROSS JOIN {digits} e CROSS JOIN {digits} \
                 f CROSS JOIN (SELECT 0 d UNION ALL SELECT 1) g"
            )
        };
        let part = if from.kind == DatabaseKind::SqlServer {
            "n % 17"
        } else {
            "MOD(n,17)"
        };
        from.driver
            .execute_sql(&named(
                &from.kind,
                &format!(
                    "INSERT INTO stream_from SELECT {part},n,CASE WHEN n=100002 THEN \
                     '汇总·O''Neil' ELSE NULL END FROM ({nums}) numbers WHERE n<=100002"
                ),
            ))
            .await?;
        let progress = Progress::default();
        let cancel = CancellationToken::new();
        let stream = request()
            .prepare_stream(from.clone(), destination(&to), 2000, &progress, &cancel)
            .await?;
        assert_eq!(
            (stream.batches(), stream.rows, stream.first.inserts),
            (51, 100003, 2000)
        );
        assert!(to.driver.list_tables(&to.namespace).await?.is_empty());
        let done = stream.apply(None, &progress, &cancel).await?;
        assert!(matches!(done, Outcome::Complete));
        assert_eq!(progress.status(), (100003, 100003));
        let actual = to
            .rows(&named(
                &to.kind,
                "SELECT COUNT(*),SUM(seq),MAX(label) FROM stream_copy",
            ))
            .await?;
        assert_eq!(actual.rows[0][0].display(), "100003");
        assert_eq!(actual.rows[0][1].display(), "5000250003");
        assert_eq!(actual.rows[0][2].display(), "汇总·O'Neil");
        to.driver
            .execute_sql(&named(&to.kind, "DROP TABLE stream_copy"))
            .await?;
        from.driver
            .execute_sql(&named(&from.kind, "DROP TABLE stream_from"))
            .await?;
        Ok(())
    }
}
