//! SQLite table browsing, scripts and atomic staged edits on a dedicated connection.
pub mod snapshot;
mod worker;
use anyhow::{Context, Result};
use async_trait::async_trait;
use rusqlite::{Connection, types::Value};
use worker::Worker;

use crate::{
    db::{
        Column, DatabaseDriver, PageQueryRequest, QueryResultSet, ServerInfo, ensure_result_fits,
        schema::{ForeignKeySchema, IndexSchema, TableColumn, TableSchema},
        value::DbValue,
        writing::{Decision, Write, Written},
    },
    i18n::{tf, tr},
    state::RawQueryLogger,
};
pub struct SqliteDriver {
    worker: Worker,
    logger: Option<RawQueryLogger>,
}
impl SqliteDriver {
    pub fn open(path: &str) -> Result<Self> {
        Self::open_with_access(path, false)
    }

    pub fn open_with_access(path: &str, read_only: bool) -> Result<Self> {
        let conn = if path == ":memory:" {
            Connection::open_in_memory()?
        } else if read_only {
            use rusqlite::OpenFlags as Flags;
            Connection::open_with_flags(
                path,
                Flags::SQLITE_OPEN_READ_ONLY | Flags::SQLITE_OPEN_NO_MUTEX,
            )
            .context(tr("无法以只读方式打开 SQLite 文件，请检查路径与读取权限"))?
        } else {
            Connection::open(path)?
        };
        Ok(Self {
            worker: Worker::start(conn)?,
            logger: None,
        })
    }

    pub fn with_query_logger(mut self, logger: RawQueryLogger) -> Self {
        self.logger = Some(logger);
        self
    }

    fn log_query<T>(&self, sql: &str, started: std::time::Instant, rows: u64, result: &Result<T>) {
        if let Some(logger) = &self.logger {
            logger.record(
                sql,
                started.elapsed().as_millis() as u64,
                rows,
                result.as_ref().err().map(ToString::to_string),
            );
        }
    }
}
/// Runs one statement and keeps the change if `decision` wants that. Every statement of SQLite
/// either happens as a whole or not at all, also outside of a transaction.
fn write_one(c: &Connection, write: &Write, mut decision: Decision) -> Result<Written> {
    decision.ensure_wanted()?;
    anyhow::ensure!(c.is_autocommit(), tr("请先提交或回滚当前 SQL 事务"));
    if !write.transaction {
        let affected = affected_rows(c, &write.sql)?;
        return Ok(Written::Committed { affected });
    }
    c.execute_batch("BEGIN IMMEDIATE")?;
    let done = affected_rows(c, &write.sql).and_then(|affected| {
        if !decision.block(affected) {
            return Ok(Written::RolledBack { complete: true });
        }
        c.execute_batch("COMMIT")?;
        Ok(Written::Committed { affected })
    });
    // Some errors end the transaction, others leave it open.
    if !c.is_autocommit() {
        c.execute_batch("ROLLBACK")?;
    }
    done
}
fn affected_rows(c: &Connection, sql: &str) -> Result<u64> {
    let before = c.total_changes();
    let mut stmt = c.prepare(sql)?;
    let mut rows = stmt.query([])?;
    while rows.next()?.is_some() {}
    drop(rows);
    // sqlite3_changes() keeps the count of an earlier statement.
    Ok(if c.total_changes() == before {
        0
    } else {
        c.changes()
    })
}
/// Runs one statement that cannot write. SQLite also refuses writes itself then, but
/// `query_only` alone allows statements that write to another file, such as VACUUM INTO.
fn first_rows(c: &Connection, sql: &str, limit: usize) -> Result<(QueryResultSet, bool)> {
    let mut stmt = c.prepare(sql)?;
    anyhow::ensure!(stmt.readonly(), tr("SQLite 判断该语句会写入"));
    let columns = stmt
        .column_names()
        .map(|name| Column {
            name: name.to_string(),
        })
        .collect::<Vec<_>>();
    let mut found = stmt.query([])?;
    let mut rows = Vec::new();
    let mut more = false;
    while let Some(row) = found.next()? {
        if rows.len() >= limit {
            more = true;
            break;
        }
        rows.push(
            (0..columns.len())
                .map(|index| row.get(index).map(convert))
                .collect::<rusqlite::Result<Vec<_>>>()?,
        );
    }
    let set = QueryResultSet {
        columns,
        rows: std::sync::Arc::new(rows),
        affected_rows: 0,
    };
    Ok((set, more))
}
fn convert(v: Value) -> DbValue {
    match v {
        Value::Null => DbValue::Null,
        Value::Integer(x) => DbValue::Int(x),
        Value::Real(x) => DbValue::Float(x),
        Value::Text(x) => DbValue::Text(x),
        Value::Blob(x) => DbValue::Bytes(x),
    }
}
fn log_sql_result<E: ToString>(
    logger: Option<&RawQueryLogger>,
    sql: &str,
    started: std::time::Instant,
    rows: u64,
    error: Option<&E>,
) {
    if let Some(logger) = logger {
        logger.record(
            sql,
            started.elapsed().as_millis() as u64,
            rows,
            error.map(ToString::to_string),
        );
    }
}
#[async_trait]
impl DatabaseDriver for SqliteDriver {
    fn editor_transaction(&self) -> crate::db::Transaction {
        if self.worker.transaction_open() {
            crate::db::Transaction::Open
        } else {
            crate::db::Transaction::Idle
        }
    }
    fn ensure_can_reopen(&self) -> Result<()> {
        self.worker.check_idle()
    }

    async fn snapshot_sqlite(
        &self,
        destination: std::path::PathBuf,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<u64> {
        self.worker
            .exclusive(move |db| snapshot::save(db, &destination, &cancel))
            .await
    }
    async fn ping(&self) -> Result<ServerInfo> {
        let started = std::time::Instant::now();
        let result = self
            .worker
            .call(move |c| Ok(c.query_row("select sqlite_version()", [], |r| r.get(0))?))
            .await
            .map(|version| ServerInfo { version });
        self.log_query("select sqlite_version()", started, 1, &result);
        result
    }
    async fn list_databases(&self) -> Result<Vec<String>> {
        Ok(vec!["main".into()])
    }
    async fn list_tables(&self, _: &str) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let result = self
            .worker
            .call(move |c| {
                let mut s = c.prepare(
                    "select name from main.sqlite_master where type='table' and name not like \
                     'sqlite_%' order by name",
                )?;
                Ok::<_, anyhow::Error>(
                    s.query_map([], |r| r.get(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?,
                )
            })
            .await;
        self.log_query(
            "select name from main.sqlite_master where type='table' and name not like 'sqlite_%' \
             order by name",
            started,
            result.as_ref().map_or(0, |rows| rows.len() as u64),
            &result,
        );
        result
    }
    async fn list_views(&self, _: &str) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let result = self
            .worker
            .call(move |c| {
                let mut statement = c.prepare(
                    "select name from main.sqlite_master where type='view' order by name",
                )?;
                Ok::<_, anyhow::Error>(
                    statement
                        .query_map([], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?,
                )
            })
            .await;
        self.log_query(
            "select name from main.sqlite_master where type='view' order by name",
            started,
            result.as_ref().map_or(0, |rows| rows.len() as u64),
            &result,
        );
        result
    }
    async fn describe_view(&self, _: &str, view: &str) -> Result<String> {
        let started = std::time::Instant::now();
        let view = view.to_owned();
        let result = self
            .worker
            .call(move |c| {
                c.query_row(
                    "select sql from main.sqlite_master where type='view' and name=?1",
                    [view],
                    |row| row.get::<_, String>(0),
                )
                .map_err(Into::into)
            })
            .await;
        self.log_query(
            "select sql from main.sqlite_master where type='view' and name=?1",
            started,
            u64::from(result.is_ok()),
            &result,
        );
        result
    }
    async fn list_indexes(&self, _: &str) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let result = self
            .worker
            .call(move |c| {
                let mut statement = c.prepare(
                    "select name from main.sqlite_master where type='index' and sql is not null \
                     order by name",
                )?;
                Ok::<_, anyhow::Error>(
                    statement
                        .query_map([], |row| row.get(0))?
                        .collect::<rusqlite::Result<Vec<_>>>()?,
                )
            })
            .await;
        self.log_query(
            "select name from main.sqlite_master where type='index' and sql is not null order by \
             name",
            started,
            result.as_ref().map_or(0, |rows| rows.len() as u64),
            &result,
        );
        result
    }
    async fn describe_table(&self, _: &str, table: &str) -> Result<TableSchema> {
        let logger = self.logger.clone();
        let table = table.to_owned();
        self.worker.call(move |c| {
            let ddl_sql = "select sql from main.sqlite_master where type in ('table','view') and name=?1";
            let started = std::time::Instant::now();
            let ddl_result = c.query_row(ddl_sql, [table.as_str()], |r| r.get::<_, String>(0));
            log_sql_result(logger.as_ref(), ddl_sql, started, u64::from(ddl_result.is_ok()), ddl_result.as_ref().err());
            // sqlite_master strips the final separator. Keep every statement
            // independently executable when appending indexes or copying DDL.
            let mut ddl = ddl_result?;
            if !ddl.trim_end().ends_with(';') {
                ddl.push(';');
            }

            let columns_sql = "SELECT * FROM pragma_table_xinfo(?1, 'main') ORDER BY cid";
            let started = std::time::Instant::now();
            let columns_result = (|| -> rusqlite::Result<Vec<TableColumn>> {
                let mut stmt = c.prepare(columns_sql)?;
                stmt.query_map([&table], |r| {
                    Ok(TableColumn {
                        name: r.get(1)?,
                        data_type: r.get(2)?,
                        nullable: r.get::<_, i64>(3)? == 0,
                        default_value: r.get(4)?,
                        primary_key: r.get::<_, i64>(5)? > 0,
                        extra: match r.get::<_, i64>(6)? {
                            1 => "HIDDEN".into(),
                            2 => "GENERATED VIRTUAL".into(),
                            3 => "GENERATED STORED".into(),
                            _ => String::new(),
                        },
                        comment: None,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })();
            log_sql_result(logger.as_ref(), columns_sql, started, columns_result.as_ref().map_or(0, |rows| rows.len() as u64), columns_result.as_ref().err());
            let columns = columns_result?;

            let mut indexes = Vec::new();
            let indexes_sql = "SELECT * FROM pragma_index_list(?1, 'main') ORDER BY seq";
            let started = std::time::Instant::now();
            let index_rows_result = (|| -> rusqlite::Result<Vec<(String, bool, bool)>> {
                let mut list = c.prepare(indexes_sql)?;
                list.query_map([&table], |r| {
                    Ok((
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)? != 0,
                        r.get::<_, i64>(4)? != 0,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })();
            log_sql_result(logger.as_ref(), indexes_sql, started, index_rows_result.as_ref().map_or(0, |rows| rows.len() as u64), index_rows_result.as_ref().err());
            let index_rows = index_rows_result?;
            for (name, unique, partial) in index_rows {
                let mut simple = !partial;
                let info_sql = "SELECT * FROM pragma_index_xinfo(?1, 'main') ORDER BY seqno";
                let started = std::time::Instant::now();
                let info_result = (|| -> rusqlite::Result<Vec<String>> {
                    let mut info = c.prepare(info_sql)?;
                    let mut rows=info.query([&name])?;
                    let mut cols = Vec::new();
                    while let Some(r)=rows.next()? {
                        if !r.get::<_,bool>(5)? {continue;}
                        let column = r.get::<_, Option<String>>(2)?;
                        let ordinal = r.get::<_, i64>(0)?.saturating_add(1);
                        simple &= column.is_some() && !r.get::<_,bool>(3)? && r.get::<_,Option<String>>(4)?.is_some_and(|v|v.eq_ignore_ascii_case("binary"));
                        cols.push(column.unwrap_or_else(|| tf!("表达式 {ordinal}", "Expression {ordinal}")));
                    }
                    Ok(cols)
                })();
                log_sql_result(logger.as_ref(), info_sql, started, info_result.as_ref().map_or(0, |rows| rows.len() as u64), info_result.as_ref().err());
                let cols = info_result?;
                indexes.push(IndexSchema {
                    name,
                    columns: cols,
                    unique,
                    index_type: "BTREE".into(),
                    simple,
                    partial,
                });
            }
            // REFERENCES parent without an explicit column list refers to
            // the parent primary key, in declared key order (not table order).
            let foreign_keys_sql=r#"SELECT f.id,f.seq,f."table",f."from",
                COALESCE(f."to",(SELECT name FROM pragma_table_info(f."table",'main') AS p WHERE p.pk=f.seq+1),'主键'),
                f.on_update,f.on_delete FROM pragma_foreign_key_list(?1,'main') AS f ORDER BY f.id,f.seq"#;
            let started = std::time::Instant::now();
            let foreign_keys_result = (|| -> rusqlite::Result<Vec<ForeignKeySchema>> {
                let mut fk_stmt = c.prepare(foreign_keys_sql)?;
                fk_stmt.query_map([table.as_str()], |r| {
                    Ok(ForeignKeySchema {
                        name: format!("fk_{}_{}", table, r.get::<_, i64>(0)?),
                        referenced_table: r.get(2)?,
                        referenced_schema: None,
                        column: r.get(3)?,
                        referenced_column: r.get(4)?,
                        on_update: r.get(5)?,
                        on_delete: r.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })();
            log_sql_result(logger.as_ref(), foreign_keys_sql, started, foreign_keys_result.as_ref().map_or(0, |rows| rows.len() as u64), foreign_keys_result.as_ref().err());
            let foreign_keys = foreign_keys_result?;

            let index_ddl_sql = "select sql from main.sqlite_master where type='index' and tbl_name=?1 and sql is not null order by name";
            let started = std::time::Instant::now();
            let index_definitions_result = (|| -> rusqlite::Result<Vec<String>> {
                let mut index_ddl = c.prepare(index_ddl_sql)?;
                index_ddl
                    .query_map([table.as_str()], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()
            })();
            log_sql_result(logger.as_ref(), index_ddl_sql, started, index_definitions_result.as_ref().map_or(0, |rows| rows.len() as u64), index_definitions_result.as_ref().err());
            let index_definitions = index_definitions_result?;
            for definition in index_definitions {
                ddl.push('\n');
                ddl.push_str(&definition);
                ddl.push(';');
            }
            Ok::<_, anyhow::Error>(TableSchema {
                name: table,
                columns,
                indexes,
                foreign_keys,
                ddl,
            })
        })
        .await
    }
    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        let logger = self.logger.clone();
        let sql = sql.to_owned();
        self.worker
            .call(move |c| {
                let mut out = Vec::new();
                let statements = crate::db::sql_splitter::split_sql_with_kind(
                    &sql,
                    Some(&crate::config::connection::DatabaseKind::Sqlite),
                );
                let total = statements.len();
                for (index, statement) in statements.into_iter().enumerate() {
                    let started = std::time::Instant::now();
                    let result = (|| -> Result<QueryResultSet> {
                        let mut stmt = c.prepare(&statement)?;
                        let cols = stmt
                            .column_names()
                            .map(|n| Column {
                                name: n.to_string(),
                            })
                            .collect::<Vec<_>>();
                        let mut rows = Vec::new();
                        let affected = if !cols.is_empty() {
                            let mut q = stmt.query([])?;
                            while let Some(row) = q.next()? {
                                ensure_result_fits(rows.len(), cols.len())?;
                                let mut r = Vec::with_capacity(cols.len());
                                for i in 0..cols.len() {
                                    r.push(convert(row.get(i)?));
                                }
                                rows.push(r)
                            }
                            0
                        } else {
                            // sqlite3_changes() retains the preceding DML count across
                            // schema changes and transaction control statements.
                            let before = c.total_changes();
                            let rows = stmt.execute([])?;
                            if c.total_changes() == before {
                                0
                            } else {
                                rows as u64
                            }
                        };
                        Ok(QueryResultSet {
                            columns: cols,
                            rows: std::sync::Arc::new(rows),
                            affected_rows: affected,
                        })
                    })();
                    if let Some(logger) = &logger {
                        let rows = result.as_ref().map_or(0, |result| {
                            (result.rows.len() as u64).max(result.affected_rows)
                        });
                        logger.record(
                            &statement,
                            started.elapsed().as_millis() as u64,
                            rows,
                            result.as_ref().err().map(ToString::to_string),
                        );
                    }
                    out.push(crate::db::batch_step(result, index, total)?);
                }
                Ok::<_, anyhow::Error>(out)
            })
            .await
    }
    async fn read_only_query(&self, sql: &str, limit: usize) -> Result<(QueryResultSet, bool)> {
        let started = std::time::Instant::now();
        let text = sql.to_owned();
        let work = self.worker.call_or_interrupt(move |c| {
            let before: bool = c.pragma_query_value(None, "query_only", |row| row.get(0))?;
            c.pragma_update(None, "query_only", true)?;
            let result = first_rows(c, &text, limit);
            c.pragma_update(None, "query_only", before)?;
            result
        });
        let result = work.await;
        let rows = result.as_ref().map_or(0, |(set, _)| set.rows.len() as u64);
        self.log_query(sql, started, rows, &result);
        result
    }
    async fn write_statement(&self, write: Write, decision: Decision) -> Result<Written> {
        let started = std::time::Instant::now();
        let sql = write.sql.clone();
        let work = self
            .worker
            .call_or_interrupt(move |c| write_one(c, &write, decision));
        let result = work.await;
        let rows = match &result {
            Ok(Written::Committed { affected }) => *affected,
            _ => 0,
        };
        self.log_query(&sql, started, rows, &result);
        result
    }
    async fn execute_transaction(&self, statements: &[String]) -> Result<u64> {
        let logger = self.logger.clone();
        let statements = statements.to_vec();
        self.worker
            .call(move |conn| {
                let begin_started = std::time::Instant::now();
                let begin_result = conn.transaction();
                if let Some(logger) = &logger {
                    logger.record(
                        "BEGIN",
                        begin_started.elapsed().as_millis() as u64,
                        0,
                        begin_result.as_ref().err().map(ToString::to_string),
                    );
                }
                let transaction = begin_result?;
                let mut affected = 0_u64;
                let mut failure = None;
                for (index, statement) in statements.iter().enumerate() {
                    let started = std::time::Instant::now();
                    let before = transaction.total_changes();
                    let result = transaction
                        .execute(statement, [])
                        .map_err(anyhow::Error::from)
                        .and_then(|rows| {
                            let rows = if transaction.total_changes() == before {
                                0
                            } else {
                                rows
                            };
                            crate::db::ensure_staged_row_was_affected(statement, rows as u64)?;
                            Ok(rows)
                        });
                    if let Some(logger) = &logger {
                        logger.record(
                            statement,
                            started.elapsed().as_millis() as u64,
                            result.as_ref().copied().unwrap_or(0) as u64,
                            result.as_ref().err().map(ToString::to_string),
                        );
                    }
                    match result {
                        Ok(rows) => affected += rows as u64,
                        Err(error) => {
                            failure = Some(error.context(format!("IMPORT_ROW_INDEX={index}")));
                            break;
                        }
                    }
                }
                if let Some(error) = failure {
                    let rollback_started = std::time::Instant::now();
                    let rollback = transaction.rollback();
                    if let Some(logger) = &logger {
                        logger.record(
                            "ROLLBACK",
                            rollback_started.elapsed().as_millis() as u64,
                            0,
                            rollback.as_ref().err().map(ToString::to_string),
                        );
                    }
                    return match rollback {
                        Ok(()) => Err(error),
                        Err(rollback_error) => Err(error.context(format!(
                            "transaction rollback also failed: {rollback_error}"
                        ))),
                    };
                }
                let commit_started = std::time::Instant::now();
                let commit_result = transaction.commit();
                if let Some(logger) = &logger {
                    logger.record(
                        "COMMIT",
                        commit_started.elapsed().as_millis() as u64,
                        0,
                        commit_result.as_ref().err().map(ToString::to_string),
                    );
                }
                commit_result
                    .context("transaction commit failed; database outcome may be uncertain")?;
                Ok::<_, anyhow::Error>(affected)
            })
            .await
    }
    async fn query_page(&self, req: PageQueryRequest) -> Result<QueryResultSet> {
        self.execute_sql(&crate::db::page_query_sql(
            &crate::config::connection::DatabaseKind::Sqlite,
            &req,
        ))
        .await
        .and_then(|sets| sets.into_iter().next().context(tr("SQLite 未返回分页结果")))
    }
    async fn count_rows(&self, table: &str, where_clause: Option<&str>) -> Result<u64> {
        let sql = crate::db::count_query_sql(
            &crate::config::connection::DatabaseKind::Sqlite,
            table,
            where_clause,
        );
        let result = self.execute_sql(&sql).await?;
        match result
            .first()
            .and_then(|set| set.rows.first())
            .and_then(|row| row.first())
        {
            Some(DbValue::Int(count)) => Ok((*count).max(0) as u64),
            Some(DbValue::Float(count)) => Ok((*count).max(0.0) as u64),
            value => anyhow::bail!("unexpected COUNT(*) result: {value:?}"),
        }
    }
    async fn cancel_running_query(&self) -> Result<()> {
        self.worker.interrupt();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::SqliteDriver;
    use crate::db::{
        DatabaseDriver, PageQueryRequest,
        value::DbValue,
        writing::{Write, Written, decision},
    };

    #[tokio::test]
    async fn test_should_refuse_a_result_that_does_not_fit() -> anyhow::Result<()> {
        let driver = SqliteDriver::open(":memory:")?;
        let rows = |count: usize| {
            format!(
                "WITH RECURSIVE n(v) AS (SELECT 1 UNION ALL SELECT v + 1 FROM n WHERE v < \
                 {count}) SELECT v FROM n"
            )
        };
        let limit = crate::db::MAX_RESULT_ROWS;
        assert_eq!(driver.execute_sql(&rows(limit)).await?[0].rows.len(), limit);
        let Err(error) = driver.execute_sql(&rows(limit + 1)).await else {
            anyhow::bail!("the result was not refused");
        };
        assert!(error.downcast_ref::<crate::db::ResultTooLarge>().is_some());
        assert_eq!(driver.execute_sql("SELECT 1").await?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn test_should_not_write_in_a_read_only_query() -> anyhow::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("shop.sqlite").display().to_string();
        let copy = folder.path().join("copy.sqlite");
        for driver in [SqliteDriver::open(":memory:")?, SqliteDriver::open(&path)?] {
            let make = "CREATE TABLE t(id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1), (2), (3)";
            driver.execute_sql(make).await?;
            let into = format!("VACUUM INTO '{}'", copy.display());
            for sql in [
                "INSERT INTO t VALUES (100)",
                "INSERT INTO t VALUES (100) RETURNING id",
                "WITH x AS (SELECT 100 AS n) INSERT INTO t SELECT n FROM x",
                "SELECT 1; INSERT INTO t VALUES (100)",
                "DROP TABLE t",
                "CREATE TEMP TABLE u(id INTEGER)",
                "PRAGMA user_version = 5",
                &into,
            ] {
                let result = driver.read_only_query(sql, 10).await;
                assert!(result.is_err(), "{sql}: {result:?}");
            }
            assert!(!copy.exists());
            let (rows, more) = driver
                .read_only_query("SELECT id FROM t ORDER BY id", 2)
                .await?;
            assert_eq!(rows.rows.len(), 2);
            assert!(more);
            let plan = "EXPLAIN QUERY PLAN SELECT * FROM t WHERE id = 1";
            assert_eq!(driver.read_only_query(plan, 9).await?.0.rows.len(), 1);
            // The connection can still write for the user.
            driver.execute_sql("INSERT INTO t VALUES (4)").await?;
        }
        Ok(())
    }

    /// Runs a statement and answers yes or no about its rows, or does not answer.
    async fn write(
        driver: &SqliteDriver,
        sql: &str,
        keep: Option<bool>,
    ) -> anyhow::Result<(Written, Option<u64>)> {
        let (decided, judge) = decision();
        let write = Write {
            sql: sql.to_owned(),
            transaction: true,
        };
        let answer = async {
            let affected = judge.affected.await.ok();
            if let Some(keep) = keep {
                let _ = judge.keep.send(keep);
            }
            affected
        };
        let (written, affected) = tokio::join!(driver.write_statement(write, decided), answer);
        Ok((written?, affected))
    }

    #[tokio::test]
    async fn test_should_only_keep_a_write_after_a_yes() -> anyhow::Result<()> {
        let driver = SqliteDriver::open(":memory:")?;
        let make = "CREATE TABLE t(id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1), (2), (3)";
        driver.execute_sql(make).await?;
        let count = async || {
            let sets = driver.execute_sql("SELECT count(*) FROM t").await?;
            anyhow::Ok(sets[0].rows[0][0].display())
        };
        for keep in [Some(false), None] {
            let (written, affected) = write(&driver, "DELETE FROM t WHERE id > 1", keep).await?;
            assert!(matches!(written, Written::RolledBack { complete: true }));
            assert_eq!(affected, Some(2));
            assert_eq!(count().await?, "3");
        }
        for sql in [
            "INSERT INTO t VALUES (7), (1)",
            "DELETE FROM t; DELETE FROM t",
            "",
        ] {
            assert!(write(&driver, sql, Some(true)).await.is_err(), "{sql}");
            assert_eq!(count().await?, "3");
        }
        let (written, _) = write(&driver, "DELETE FROM t WHERE id > 1", Some(true)).await?;
        assert!(matches!(written, Written::Committed { affected: 2 }));
        assert_eq!(count().await?, "1");
        // The caller gave up while the driver was busy, so nothing runs, in a transaction or not.
        for transaction in [true, false] {
            let (decided, judge) = decision();
            drop(judge);
            let write = Write {
                sql: "DELETE FROM t".into(),
                transaction,
            };
            assert!(driver.write_statement(write, decided).await.is_err());
            assert_eq!(count().await?, "1");
        }
        // A transaction of the user is neither used nor ended.
        driver
            .execute_sql("BEGIN; INSERT INTO t VALUES (5)")
            .await?;
        assert!(write(&driver, "DELETE FROM t", Some(true)).await.is_err());
        driver.execute_sql("ROLLBACK").await?;
        assert_eq!(count().await?, "1");
        Ok(())
    }

    #[tokio::test]
    async fn test_should_free_the_connection_when_nobody_waits() -> anyhow::Result<()> {
        let driver = SqliteDriver::open(":memory:")?;
        let endless = "WITH RECURSIVE n(v) AS (SELECT 1 UNION ALL SELECT v + 1 FROM n) SELECT v \
                       FROM n WHERE v < 0";
        let limit = std::time::Duration::from_millis(200);
        let query = driver.read_only_query(endless, 1);
        assert!(tokio::time::timeout(limit, query).await.is_err());
        let next = driver.execute_sql("SELECT 1");
        let limit = std::time::Duration::from_secs(5);
        assert_eq!(tokio::time::timeout(limit, next).await??.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn read_only_open_does_not_create_a_file_or_allow_writes() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("只读测试.sqlite");
        let path = file.to_str().unwrap();
        assert!(SqliteDriver::open_with_access(path, true).is_err());
        assert!(!file.exists());
        let writer = SqliteDriver::open(path).unwrap();
        writer
            .execute_sql("CREATE TABLE test(n); INSERT INTO test VALUES (3); BEGIN;")
            .await
            .unwrap();
        assert!(writer.ensure_can_reopen().is_err());
        writer.execute_sql("ROLLBACK;").await.unwrap();
        writer.ensure_can_reopen().unwrap();
        drop(writer);
        let reader = SqliteDriver::open_with_access(path, true).unwrap();
        assert!(reader.execute_sql("DROP TABLE test").await.is_err());
        assert_eq!(
            reader.execute_sql("SELECT n FROM test").await.unwrap()[0].rows[0][0],
            DbValue::Int(3)
        );
    }

    #[tokio::test]
    async fn manual_transaction_keeps_the_session_until_commit_or_rollback() {
        let db = SqliteDriver::open(":memory:").unwrap();
        db.execute_sql("CREATE TABLE test(id INTEGER);BEGIN;INSERT INTO test VALUES(1)")
            .await
            .unwrap();
        assert!(db.editor_transaction().is_open());
        assert!(db.ensure_can_reopen().is_err());
        db.execute_sql("ROLLBACK").await.unwrap();
        assert!(!db.editor_transaction().is_open());
        assert!(
            db.execute_sql("SELECT * FROM test").await.unwrap()[0]
                .rows
                .is_empty()
        );
        db.execute_sql("SAVEPOINT s; INSERT INTO test VALUES(2)")
            .await
            .unwrap();
        assert!(db.editor_transaction().is_open());
        db.execute_sql("RELEASE s").await.unwrap();
        db.ensure_can_reopen().unwrap();
        assert_eq!(
            db.execute_sql("SELECT * FROM test").await.unwrap()[0].rows[0][0],
            DbValue::Int(2)
        );
    }
    #[tokio::test]
    async fn script_failure_includes_statement_number_and_original_error() {
        let db = SqliteDriver::open(":memory:").unwrap();
        let error = db
            .execute_sql(
                "CREATE TABLE t(x); INSERT INTO t VALUES (';'); SELECT * FROM missing; INSERT \
                 INTO t VALUES (42)",
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("第 3 条语句执行失败（共 4 条）"));
        assert!(format!("{error:#}").contains("no such table: missing"));
        assert_eq!(
            db.execute_sql("SELECT * FROM t").await.unwrap()[0]
                .rows
                .len(),
            1
        );
        let single = db.execute_sql("SELECT * FROM missing").await.unwrap_err();
        assert!(single.to_string().contains("no such table: missing"));
    }

    #[tokio::test]
    async fn ddl_does_not_report_previous_writes() {
        let driver = SqliteDriver::open(":memory:").unwrap();
        let results = driver
            .execute_sql(
                "CREATE TABLE orders (id INTEGER PRIMARY KEY);
             INSERT INTO orders VALUES (1), (2);
             CREATE INDEX by_id ON orders(id);
             ALTER TABLE orders ADD COLUMN note TEXT;
             BEGIN; COMMIT;
             UPDATE orders SET note = 'done' WHERE id = 2;
             DROP INDEX by_id;
             DELETE FROM orders WHERE id = 3;",
            )
            .await
            .unwrap();
        assert_eq!(
            results.iter().map(|r| r.affected_rows).collect::<Vec<_>>(),
            [0, 2, 0, 0, 0, 0, 1, 0, 0]
        );
        let count = driver
            .execute_transaction(&[
                "INSERT INTO orders (id) VALUES (3)".into(),
                "CREATE INDEX by_note ON orders(note)".into(),
            ])
            .await
            .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn sqlite_driver_supports_crud_paging_and_atomic_rollback() {
        let state = crate::state::AppState::default();
        let driver = SqliteDriver::open(":memory:")
            .expect("open in-memory database")
            .with_query_logger(state.raw_query_logger("SQLite test"));
        driver
            .execute_sql(
                "CREATE TABLE records (id INTEGER PRIMARY KEY, name TEXT NOT NULL); INSERT INTO \
                 records (name) VALUES ('alpha'), ('beta');",
            )
            .await
            .expect("create and seed records");

        let first_page = driver
            .query_page(PageQueryRequest {
                table: "records".into(),
                schema: None,
                limit: 1,
                offset: 0,
                order_by: vec![("id".into(), false)],
                where_clause: None,
            })
            .await
            .expect("read first page");
        assert_eq!(first_page.rows.len(), 1);
        assert_eq!(first_page.rows[0][1], DbValue::Text("alpha".into()));
        assert_eq!(driver.count_rows("records", None).await.unwrap(), 2);

        let filtered_page = driver
            .query_page(PageQueryRequest {
                table: "records".into(),
                schema: None,
                limit: 10,
                offset: 0,
                order_by: Vec::new(),
                where_clause: Some("name = 'beta'".into()),
            })
            .await
            .expect("read filtered page");
        assert_eq!(filtered_page.rows.len(), 1);
        assert_eq!(filtered_page.rows[0][1], DbValue::Text("beta".into()));
        assert_eq!(
            driver
                .count_rows("records", Some("name = 'beta'"))
                .await
                .unwrap(),
            1
        );

        driver
            .execute_sql(
                "UPDATE records SET name = 'updated' WHERE id = 1; DELETE FROM records WHERE id = \
                 2;",
            )
            .await
            .expect("update and delete records");
        let updated = driver
            .query_page(PageQueryRequest {
                table: "records".into(),
                schema: None,
                limit: 10,
                offset: 0,
                order_by: vec![("id".into(), false)],
                where_clause: None,
            })
            .await
            .expect("read updated records");
        assert_eq!(updated.rows.len(), 1);
        assert_eq!(updated.rows[0][1], DbValue::Text("updated".into()));

        let rollback = driver
            .execute_transaction(&[
                "INSERT INTO records (name) VALUES ('transient')".into(),
                "INSERT INTO missing_table (name) VALUES ('failure')".into(),
            ])
            .await;
        assert!(rollback.is_err());
        assert_eq!(driver.count_rows("records", None).await.unwrap(), 1);
        assert!(state.recent_raw_log(20).iter().any(|entry| {
            entry.sql.contains("WHERE name = 'beta'") && entry.status == "success"
        }));
    }

    #[tokio::test]
    async fn grid_and_import_target_main_even_when_console_has_a_temporary_table()
    -> anyhow::Result<()> {
        use crate::{config::connection::DatabaseKind, import};
        let db = SqliteDriver::open(":memory:")?;
        db.execute_sql(
            "CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT);
           INSERT INTO items VALUES(1,'stored');
           CREATE TEMP TABLE items(id INTEGER PRIMARY KEY, name TEXT, session_only TEXT);
           INSERT INTO items VALUES(1,'temp',NULL),(2,'extra',NULL)",
        )
        .await?;
        let schema = db.describe_table("main", "items").await?;
        assert_eq!(schema.columns.len(), 2);
        assert_eq!(db.count_rows("items", None).await?, 1);
        let page = db
            .query_page(PageQueryRequest {
                table: "items".into(),
                schema: None,
                limit: 10,
                offset: 0,
                order_by: vec![],
                where_clause: None,
            })
            .await?;
        assert_eq!(page.rows[0][1], DbValue::Text("stored".into()));
        let kind = DatabaseKind::Sqlite;
        let columns = vec!["id".into(), "name".into()];
        let update = import::build_update_row_statement(
            &kind,
            "items",
            &columns,
            &page.rows[0],
            &[DbValue::Int(1), DbValue::Text("changed".into())],
            &schema,
        )?;
        let insert = import::build_insert_statements(
            &kind,
            "items",
            &columns,
            &[vec![DbValue::Int(2), DbValue::Text("new".into())]],
            &schema,
            import::ConflictStrategy::Abort,
        )?;
        db.execute_transaction(&[update, insert[0].clone()]).await?;
        let delete =
            import::build_delete_row_statement(&kind, "items", &columns, &page.rows[0], &schema)?;
        let stale = db.execute_transaction(&[delete]).await.unwrap_err();
        assert!(stale.is::<crate::db::StaleRow>());
        let delete = import::build_delete_row_statement(
            &kind,
            "items",
            &columns,
            &[DbValue::Int(1), DbValue::Text("changed".into())],
            &schema,
        )?;
        db.execute_transaction(&[delete]).await?;
        assert_eq!(db.count_rows("items", Some("name='new'")).await?, 1);
        assert_eq!(
            db.execute_sql("SELECT name FROM items ORDER BY id").await?[0]
                .rows
                .as_slice(),
            &[
                vec![DbValue::Text("temp".into())],
                vec![DbValue::Text("extra".into())]
            ]
        );
        Ok(())
    }

    #[tokio::test]
    async fn implicit_parent_keys_and_expression_indexes_do_not_hide_a_table() -> anyhow::Result<()>
    {
        let db = SqliteDriver::open(":memory:")?;
        db.execute_sql(
            "CREATE TABLE parent(a INTEGER,b TEXT,PRIMARY KEY(b,a));
            CREATE TABLE child(c TEXT,d INTEGER, FOREIGN KEY(c,d) REFERENCES parent);
            CREATE INDEX by_lower_name ON child(lower(c),d) WHERE d IS NOT NULL;",
        )
        .await?;
        let schema = db.describe_table("main", "child").await?;
        assert_eq!(schema.foreign_keys.len(), 2);
        assert_eq!(schema.foreign_keys[0].referenced_column, "b");
        assert_eq!(schema.foreign_keys[1].referenced_column, "a");
        assert_eq!(schema.indexes[0].columns, ["表达式 1", "d"]);
        assert!(schema.indexes[0].partial);
        assert!(schema.ddl.contains("lower(c),d"));
        Ok(())
    }

    #[tokio::test]
    async fn sqlite_describes_columns_indexes_foreign_keys_and_full_ddl() {
        let driver = SqliteDriver::open(":memory:").expect("open in-memory database");
        driver
            .execute_sql(
                "CREATE TABLE parents (code TEXT PRIMARY KEY); CREATE TABLE children (id INTEGER \
                 PRIMARY KEY, parent_code TEXT NOT NULL, note TEXT DEFAULT 'default', \
                 generated_value INTEGER GENERATED ALWAYS AS (length(note)) STORED, FOREIGN \
                 KEY(parent_code) REFERENCES parents(code) ON UPDATE CASCADE ON DELETE RESTRICT); \
                 CREATE INDEX idx_children_note ON children(note);",
            )
            .await
            .expect("create schema fixture");

        let schema = driver
            .describe_table("main", "children")
            .await
            .expect("describe schema fixture");

        let id = schema
            .columns
            .iter()
            .find(|column| column.name == "id")
            .expect("id column");
        assert!(id.primary_key);
        assert_eq!(id.data_type, "INTEGER");

        let parent_code = schema
            .columns
            .iter()
            .find(|column| column.name == "parent_code")
            .expect("foreign key column");
        assert!(!parent_code.nullable);

        let note = schema
            .columns
            .iter()
            .find(|column| column.name == "note")
            .expect("defaulted column");
        assert!(note.nullable);
        assert_eq!(note.default_value.as_deref(), Some("'default'"));

        let generated = schema
            .columns
            .iter()
            .find(|column| column.name == "generated_value")
            .expect("generated column");
        assert_eq!(generated.extra, "GENERATED STORED");

        let index = schema
            .indexes
            .iter()
            .find(|index| index.name == "idx_children_note")
            .expect("explicit index");
        assert_eq!(index.columns, ["note"]);
        assert!(!index.unique);

        let foreign_key = schema.foreign_keys.first().expect("foreign key constraint");
        assert_eq!(foreign_key.column, "parent_code");
        assert_eq!(foreign_key.referenced_table, "parents");
        assert_eq!(foreign_key.referenced_column, "code");
        assert_eq!(foreign_key.on_update, "CASCADE");
        assert_eq!(foreign_key.on_delete, "RESTRICT");

        assert!(schema.ddl.contains("CREATE TABLE children"));
        assert!(schema.ddl.contains("FOREIGN KEY(parent_code)"));
        assert!(schema.ddl.contains("CREATE INDEX idx_children_note"));
    }

    #[tokio::test]
    async fn sqlite_materializes_ten_thousand_by_twenty_query_results() {
        let driver = SqliteDriver::open(":memory:").expect("open in-memory database");
        let mut columns = vec!["id INTEGER PRIMARY KEY".to_string()];
        columns.extend((1..20).map(|index| format!("c{index} TEXT NOT NULL")));
        driver
            .execute_sql(&format!("CREATE TABLE grid_data ({})", columns.join(",")))
            .await
            .expect("create benchmark table");

        let mut names = vec!["id".to_string()];
        let mut values = vec!["n".to_string()];
        for index in 1..20 {
            names.push(format!("c{index}"));
            values.push(format!("printf('cell-{index}-%08d', n)"));
        }
        driver
            .execute_sql(&format!(
                "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < \
                 10000) INSERT INTO grid_data ({}) SELECT {} FROM seq",
                names.join(","),
                values.join(",")
            ))
            .await
            .expect("seed benchmark table");

        let result = driver
            .execute_sql("SELECT * FROM grid_data ORDER BY id")
            .await
            .expect("materialize benchmark result")
            .remove(0);
        assert_eq!(result.columns.len(), 20);
        assert_eq!(result.rows.len(), 10_000);
        assert_eq!(result.rows[0][0], DbValue::Int(1));
        assert_eq!(result.rows[9_999][0], DbValue::Int(10_000));
        assert_eq!(
            result.rows[9_999][19],
            DbValue::Text("cell-19-00010000".into())
        );
        // Dropping this result releases the same shared row storage held by a
        // query tab once its last view and selection have been discarded.
        drop(result);
    }

    #[tokio::test]
    async fn sqlite_materializes_one_hundred_thousand_by_fifty_query_results() {
        let driver = SqliteDriver::open(":memory:").expect("open in-memory database");
        let mut columns = vec!["id INTEGER PRIMARY KEY".to_string()];
        columns.extend((1..50).map(|index| format!("c{index} INTEGER NOT NULL")));
        driver
            .execute_sql(&format!("CREATE TABLE grid_data ({})", columns.join(",")))
            .await
            .expect("create benchmark table");

        let mut names = vec!["id".to_string()];
        let mut values = vec!["n".to_string()];
        for index in 1..50 {
            names.push(format!("c{index}"));
            values.push(format!("n + {index}"));
        }
        driver
            .execute_sql(&format!(
                "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < \
                 100000) INSERT INTO grid_data ({}) SELECT {} FROM seq",
                names.join(","),
                values.join(",")
            ))
            .await
            .expect("seed benchmark table");

        let started = std::time::Instant::now();
        let result = driver
            .execute_sql("SELECT * FROM grid_data ORDER BY id")
            .await
            .expect("materialize benchmark result")
            .remove(0);
        let elapsed = started.elapsed();

        assert_eq!(result.columns.len(), 50);
        assert_eq!(result.rows.len(), 100_000);
        assert_eq!(result.rows[0][0], DbValue::Int(1));
        assert_eq!(result.rows[99_999][0], DbValue::Int(100_000));
        assert_eq!(result.rows[99_999][49], DbValue::Int(100_049));
        eprintln!("materialized 100,000 × 50 SQLite result in {elapsed:?}");
        drop(result);
    }

    #[tokio::test]
    async fn running_recursive_query_can_be_interrupted_promptly() {
        let driver =
            std::sync::Arc::new(SqliteDriver::open(":memory:").expect("open in-memory database"));
        let query_driver = driver.clone();
        let query = tokio::spawn(async move {
            query_driver
                .execute_sql(
                    "WITH RECURSIVE counter(value) AS (SELECT 0 UNION ALL SELECT value + 1 FROM \
                     counter WHERE value < 1000000000) SELECT SUM(value) FROM counter",
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let started = std::time::Instant::now();

        driver
            .cancel_running_query()
            .await
            .expect("interrupt active SQLite statement");
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), query)
            .await
            .expect("query stops within one second")
            .expect("query task completes");

        assert!(result.is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }
}
