use super::{
    Column, DatabaseDriver, PageQueryRequest, QueryResultSet, ServerInfo,
    schema::{ForeignKeySchema, IndexSchema, TableColumn, TableSchema},
    value::DbValue,
};
use crate::state::RawQueryLogger;
use anyhow::{Context, Result};
use async_trait::async_trait;
use rusqlite::{Connection, InterruptHandle, types::Value};
use std::sync::{Arc, Mutex};
pub struct SqliteDriver {
    conn: Arc<Mutex<Connection>>,
    interrupt: InterruptHandle,
    logger: Option<RawQueryLogger>,
}
impl SqliteDriver {
    pub fn open(path: &str) -> Result<Self> {
        let conn = if path == ":memory:" {
            Connection::open_in_memory()?
        } else {
            Connection::open(path)?
        };
        let interrupt = conn.get_interrupt_handle();
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            interrupt,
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
    async fn ping(&self) -> Result<ServerInfo> {
        let started = std::time::Instant::now();
        let conn = self.conn.clone();
        let result = tokio::task::spawn_blocking(move || {
            let c = conn.lock().unwrap();
            c.query_row("select sqlite_version()", [], |r| r.get(0))
        })
        .await?
        .map(|version| ServerInfo { version })
        .map_err(Into::into);
        self.log_query("select sqlite_version()", started, 1, &result);
        result
    }
    async fn list_databases(&self) -> Result<Vec<String>> {
        Ok(vec!["main".into()])
    }
    async fn list_tables(&self, _: &str) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let conn = self.conn.clone();
        let result = tokio::task::spawn_blocking(move || {
            let c = conn.lock().unwrap();
            let mut s = c.prepare(
                "select name from sqlite_master where type='table' and name not like 'sqlite_%' order by name",
            )?;
            Ok::<_, anyhow::Error>(
                s.query_map([], |r| r.get(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            )
        })
        .await?
        .map_err(Into::into);
        self.log_query("select name from sqlite_master where type='table' and name not like 'sqlite_%' order by name", started, result.as_ref().map_or(0, |rows| rows.len() as u64), &result);
        result
    }
    async fn list_views(&self, _: &str) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let conn = self.conn.clone();
        let result = tokio::task::spawn_blocking(move || {
            let c = conn.lock().unwrap();
            let mut statement =
                c.prepare("select name from sqlite_master where type='view' order by name")?;
            Ok::<_, anyhow::Error>(
                statement
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?,
            )
        })
        .await?
        .map_err(Into::into);
        self.log_query(
            "select name from sqlite_master where type='view' order by name",
            started,
            result.as_ref().map_or(0, |rows| rows.len() as u64),
            &result,
        );
        result
    }
    async fn describe_view(&self, _: &str, view: &str) -> Result<String> {
        let started = std::time::Instant::now();
        let conn = self.conn.clone();
        let view = view.to_owned();
        let result = tokio::task::spawn_blocking(move || {
            let c = conn.lock().unwrap();
            c.query_row(
                "select sql from sqlite_master where type='view' and name=?1",
                [view],
                |row| row.get::<_, String>(0),
            )
            .map_err(Into::into)
        })
        .await?;
        self.log_query(
            "select sql from sqlite_master where type='view' and name=?1",
            started,
            u64::from(result.is_ok()),
            &result,
        );
        result
    }
    async fn list_indexes(&self, _: &str) -> Result<Vec<String>> {
        let started = std::time::Instant::now();
        let conn = self.conn.clone();
        let result = tokio::task::spawn_blocking(move || {
            let c = conn.lock().unwrap();
            let mut statement = c.prepare("select name from sqlite_master where type='index' and sql is not null order by name")?;
            Ok::<_, anyhow::Error>(statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
        }).await?;
        self.log_query(
            "select name from sqlite_master where type='index' and sql is not null order by name",
            started,
            result.as_ref().map_or(0, |rows| rows.len() as u64),
            &result,
        );
        result
    }
    async fn describe_table(&self, _: &str, table: &str) -> Result<TableSchema> {
        let conn = self.conn.clone();
        let logger = self.logger.clone();
        let table = table.to_owned();
        tokio::task::spawn_blocking(move || {
            let c = conn.lock().unwrap();
            let safe = table.replace('\'', "\'\'");
            let ddl_sql = "select sql from sqlite_master where name=?1";
            let started = std::time::Instant::now();
            let ddl_result = c.query_row(ddl_sql, [table.as_str()], |r| r.get::<_, String>(0));
            log_sql_result(logger.as_ref(), ddl_sql, started, u64::from(ddl_result.is_ok()), ddl_result.as_ref().err());
            let mut ddl = ddl_result?;

            let columns_sql = format!("pragma table_xinfo('{safe}')");
            let started = std::time::Instant::now();
            let columns_result = (|| -> rusqlite::Result<Vec<TableColumn>> {
                let mut stmt = c.prepare(&columns_sql)?;
                stmt.query_map([], |r| {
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
            log_sql_result(logger.as_ref(), &columns_sql, started, columns_result.as_ref().map_or(0, |rows| rows.len() as u64), columns_result.as_ref().err());
            let columns = columns_result?;

            let mut indexes = Vec::new();
            let indexes_sql = format!("pragma index_list('{safe}')");
            let started = std::time::Instant::now();
            let index_rows_result = (|| -> rusqlite::Result<Vec<(String, bool, String)>> {
                let mut list = c.prepare(&indexes_sql)?;
                list.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)? != 0,
                        r.get::<_, String>(3).unwrap_or_default(),
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })();
            log_sql_result(logger.as_ref(), &indexes_sql, started, index_rows_result.as_ref().map_or(0, |rows| rows.len() as u64), index_rows_result.as_ref().err());
            let index_rows = index_rows_result?;
            for (name, unique, _origin) in index_rows {
                let info_sql = format!("pragma index_info('{}')", name.replace('\'', "\'\'"));
                let started = std::time::Instant::now();
                let info_result = (|| -> rusqlite::Result<Vec<String>> {
                    let mut info = c.prepare(&info_sql)?;
                    info.query_map([], |r| r.get::<_, String>(2))?
                        .collect::<rusqlite::Result<Vec<_>>>()
                })();
                log_sql_result(logger.as_ref(), &info_sql, started, info_result.as_ref().map_or(0, |rows| rows.len() as u64), info_result.as_ref().err());
                let cols = info_result?;
                indexes.push(IndexSchema {
                    name,
                    columns: cols,
                    unique,
                    index_type: "BTREE".into(),
                });
            }
            let foreign_keys_sql = format!("pragma foreign_key_list('{safe}')");
            let started = std::time::Instant::now();
            let foreign_keys_result = (|| -> rusqlite::Result<Vec<ForeignKeySchema>> {
                let mut fk_stmt = c.prepare(&foreign_keys_sql)?;
                fk_stmt.query_map([], |r| {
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
            log_sql_result(logger.as_ref(), &foreign_keys_sql, started, foreign_keys_result.as_ref().map_or(0, |rows| rows.len() as u64), foreign_keys_result.as_ref().err());
            let foreign_keys = foreign_keys_result?;

            let index_ddl_sql = "select sql from sqlite_master where type='index' and tbl_name=?1 and sql is not null order by name";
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
                name: table.into(),
                columns,
                indexes,
                foreign_keys,
                ddl,
            })
        })
        .await?
    }
    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        let conn = self.conn.clone();
        let logger = self.logger.clone();
        let sql = sql.to_owned();
        tokio::task::spawn_blocking(move || {
            let c = conn.lock().unwrap();
            let mut out = Vec::new();
            for statement in super::sql_splitter::split_sql_with_kind(
                &sql,
                Some(&crate::config::connection::DatabaseKind::Sqlite),
            ) {
                let started = std::time::Instant::now();
                let result = (|| -> Result<QueryResultSet> {
                    let mut stmt = c.prepare(&statement)?;
                    let cols = stmt
                        .column_names()
                        .iter()
                        .map(|n| Column {
                            name: n.to_string(),
                        })
                        .collect::<Vec<_>>();
                    let mut rows = Vec::new();
                    let affected = if !cols.is_empty() {
                        let mut q = stmt.query([])?;
                        while let Some(row) = q.next()? {
                            let mut r = Vec::new();
                            for i in 0..cols.len() {
                                r.push(convert(row.get(i)?));
                            }
                            rows.push(r)
                        }
                        0
                    } else {
                        stmt.execute([])? as u64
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
                out.push(result?);
            }
            Ok::<_, anyhow::Error>(out)
        })
        .await?
    }
    async fn execute_transaction(&self, statements: &[String]) -> Result<u64> {
        let conn = self.conn.clone();
        let logger = self.logger.clone();
        let statements = statements.to_vec();
        Ok(tokio::task::spawn_blocking(move || {
            let mut conn = conn.lock().unwrap();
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
                let result = transaction
                    .execute(statement, [])
                    .map_err(anyhow::Error::from)
                    .and_then(|rows| {
                        super::ensure_staged_row_was_affected(statement, rows as u64)?;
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
        .await??)
    }
    async fn query_page(&self, req: PageQueryRequest) -> Result<QueryResultSet> {
        self.execute_sql(&super::page_query_sql(
            &crate::config::connection::DatabaseKind::Sqlite,
            &req,
        ))
        .await
        .map(|mut x| x.remove(0))
    }
    async fn count_rows(&self, table: &str, where_clause: Option<&str>) -> Result<u64> {
        let sql = super::count_query_sql(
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
        self.interrupt.interrupt();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::SqliteDriver;
    use crate::db::{DatabaseDriver, PageQueryRequest, value::DbValue};

    #[tokio::test]
    async fn sqlite_driver_supports_crud_paging_and_atomic_rollback() {
        let state = crate::state::AppState::default();
        let driver = SqliteDriver::open(":memory:")
            .expect("open in-memory database")
            .with_query_logger(state.raw_query_logger("SQLite test"));
        driver
            .execute_sql(
                "CREATE TABLE records (id INTEGER PRIMARY KEY, name TEXT NOT NULL); INSERT INTO records (name) VALUES ('alpha'), ('beta');",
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
            .execute_sql("UPDATE records SET name = 'updated' WHERE id = 1; DELETE FROM records WHERE id = 2;")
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
    async fn sqlite_describes_columns_indexes_foreign_keys_and_full_ddl() {
        let driver = SqliteDriver::open(":memory:").expect("open in-memory database");
        driver
            .execute_sql(
                "CREATE TABLE parents (code TEXT PRIMARY KEY); CREATE TABLE children (id INTEGER PRIMARY KEY, parent_code TEXT NOT NULL, note TEXT DEFAULT 'default', generated_value INTEGER GENERATED ALWAYS AS (length(note)) STORED, FOREIGN KEY(parent_code) REFERENCES parents(code) ON UPDATE CASCADE ON DELETE RESTRICT); CREATE INDEX idx_children_note ON children(note);",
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
                "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < 10000) INSERT INTO grid_data ({}) SELECT {} FROM seq",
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
                "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM seq WHERE n < 100000) INSERT INTO grid_data ({}) SELECT {} FROM seq",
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
                    "WITH RECURSIVE counter(value) AS (SELECT 0 UNION ALL SELECT value + 1 FROM counter WHERE value < 1000000000) SELECT SUM(value) FROM counter",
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
