//! The editor keeps transactions, temporary tables, USE and SET LOCAL on one
//! physical session. Object browsing must use the configured namespace just
//! like managed edits and metadata, regardless of what the editor has run.
use futures_util::{TryStreamExt, stream::BoxStream};
use sqlx::{
    AssertSqlSafe, Connection, Executor, MySql, Postgres, SqlSafeStr, SqlStr, Statement, ValueRef,
    database::HasStatementCache, pool::PoolConnection,
};
use tokio::runtime::Handle;

use super::*;
use crate::{
    db::{ResultTooLarge, ensure_result_fits, transaction::changes_visible_tables},
    i18n::{tf, tr},
};

pub(super) enum Target {
    Editor,
    Browser,
}

#[derive(Default)]
pub(super) struct Session {
    connection: Option<(Console, Handle)>,
    pub(super) pending: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        // GPUI can release the last driver on the main thread when a tab
        // closes or a connection changes. SQLx schedules an async close in
        // PoolConnection::drop, which needs the runtime that opened it.
        if let Some((connection, runtime)) = self.connection.take() {
            let _entered = runtime.enter();
            drop(connection);
        }
    }
}

pub(super) enum Console {
    Postgres(PoolConnection<Postgres>, u64),
    Mysql(PoolConnection<MySql>, u64),
}

impl NetworkDriver {
    pub(super) async fn open_console(&self) -> Result<Console> {
        match self {
            Self::Postgres(pool, ..) => {
                let mut conn = pool.acquire().await?;
                conn.close_on_drop();
                let sql = "select pg_backend_pid()";
                let started = std::time::Instant::now();
                let result = sqlx::query_scalar::<_, i32>(sql)
                    .fetch_one(&mut *conn)
                    .await;
                self.log_query(
                    sql,
                    started,
                    u64::from(result.is_ok()),
                    result.as_ref().err().map(ToString::to_string),
                );
                Ok(Console::Postgres(conn, result? as u64))
            }
            Self::Mysql(pool, ..) => {
                let mut conn = pool.acquire().await?;
                conn.close_on_drop();
                let sql = "select connection_id()";
                let started = std::time::Instant::now();
                let result = sqlx::query_scalar::<_, u64>(sql)
                    .fetch_one(&mut *conn)
                    .await;
                self.log_query(
                    sql,
                    started,
                    u64::from(result.is_ok()),
                    result.as_ref().err().map(ToString::to_string),
                );
                Ok(Console::Mysql(conn, result?))
            }
        }
    }

    /// Runs one statement in a read-only transaction. The session ends with it, so nothing that the
    /// statement has set can reach the next one.
    pub(super) async fn read_in_own_session(
        &self,
        sql: &str,
        limit: usize,
    ) -> Result<(QueryResultSet, bool)> {
        let mut console = self.open_console().await?;
        let (active, id) = match (self, &console) {
            (
                Self::Postgres(_, active, _) | Self::Mysql(_, active, _),
                Console::Postgres(_, id) | Console::Mysql(_, id),
            ) => (active, *id),
        };
        active.store(id, Ordering::SeqCst);
        let started = std::time::Instant::now();
        let result = console.read(sql, limit).await;
        if matches!(result, Ok((_, true)))
            && let Err(error) = self.cancel_running_query().await
        {
            tracing::debug!(%error, "cannot stop a query after its first rows");
        }
        active.store(0, Ordering::SeqCst);
        self.log_query(
            sql,
            started,
            result.as_ref().map_or(0, |(set, _)| set.rows.len() as u64),
            result.as_ref().err().map(|error| format!("{error:#}")),
        );
        result
    }

    pub(super) async fn execute_in_session(
        &self,
        sql: &str,
        target: Target,
    ) -> Result<Vec<QueryResultSet>> {
        let (active, context) = match self {
            Self::Postgres(_, active, context) | Self::Mysql(_, active, context) => {
                (active, context)
            }
        };
        let kind = &context.dialect;
        let statements = crate::db::sql_splitter::split_sql_with_kind(sql, Some(kind));
        if statements.is_empty() {
            return Ok(Vec::new());
        }
        let mut guard = match target {
            Target::Editor => context.console.lock().await,
            Target::Browser => context.browser.lock().await,
        };
        let Session {
            connection,
            pending,
        } = &mut *guard;
        let (console, _) = match connection.as_mut() {
            Some(session) => session,
            None => {
                let runtime =
                    Handle::try_current().context(tr("打开 SQL 会话需要 Tokio 运行环境"))?;
                connection.insert((self.open_console().await?, runtime))
            }
        };
        let id = match console {
            Console::Postgres(_, id) | Console::Mysql(_, id) => *id,
        };
        let total = statements.len();
        let mut results = Vec::with_capacity(total);
        for (index, statement) in statements.into_iter().enumerate() {
            let started = std::time::Instant::now();
            active.store(id, Ordering::SeqCst);
            // A select! cancellation drops the query future before the
            // server's response arrives. Drain that response *before*
            // issuing the next command. Never retry a user statement.
            if *pending {
                let ready = console.drain_cancelled().await;
                if let Err(error) = ready {
                    active.store(0, Ordering::SeqCst);
                    return Err(error.context(tr("无法恢复上一次查询的连接")));
                }
            }
            *pending = true;
            if matches!(target, Target::Editor) && changes_visible_tables(&statement) {
                context.own_tables.store(true, Ordering::SeqCst);
            }
            // Stopping a statement can abort the transaction of the user.
            let drain = matches!(target, Target::Editor) && context.transaction.lock().is_open();
            let result = console.execute(&statement, drain).await;
            let too_large = result
                .as_ref()
                .is_err_and(|error| error.downcast_ref::<ResultTooLarge>().is_some());
            if too_large && !drain {
                if let Err(error) = self.cancel_running_query().await {
                    // The next statement reads the rest of this result first.
                    tracing::warn!(%error, "cannot stop a statement with a large result");
                }
            } else {
                *pending = false;
            }
            active.store(0, Ordering::SeqCst);
            if matches!(target, Target::Editor) {
                // SQL tokenization may be expensive for very large scripts.
                // The UI reads the transaction state every frame.
                let mut state = *context.transaction.lock();
                state.observe(kind, &statement, result.is_ok() || too_large);
                *context.transaction.lock() = state;
            }
            self.log_query(
                &statement,
                started,
                result
                    .as_ref()
                    .map_or(0, |r| r.affected_rows.max(r.rows.len() as u64)),
                result.as_ref().err().map(|e| format!("{e:#}")),
            );
            results.push(crate::db::batch_step(result, index, total)?);
        }
        Ok(results)
    }
}

impl Console {
    async fn drain_cancelled(&mut self) -> Result<()> {
        for attempt in 0..2 {
            let ready = match self {
                Self::Postgres(conn, _) => conn.flush().await,
                Self::Mysql(conn, _) => conn.flush().await,
            };
            match ready {
                Ok(()) => break,
                Err(sqlx::Error::Database(_)) if attempt == 0 => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Reads the first rows of one statement. The server parses the text as a single statement
    /// before it runs, so no other one can follow in it.
    async fn read(&mut self, sql: &str, limit: usize) -> Result<(QueryResultSet, bool)> {
        let command = AssertSqlSafe(sql).into_sql_str();
        match self {
            Self::Postgres(conn, _) => {
                let failed = || tr("PostgreSQL 查询失败");
                (&mut **conn).execute("BEGIN READ ONLY").await?;
                let statement = (&mut **conn)
                    .prepare(command.clone())
                    .await
                    .with_context(failed)?;
                let columns = statement.columns().iter().map(named).collect::<Vec<_>>();
                let (rows, more) = first_rows((&mut **conn).fetch(command), limit)
                    .await
                    .with_context(failed)?;
                let values = rows
                    .iter()
                    .map(|row| (0..row.len()).map(|index| pg_value(row, index)).collect())
                    .collect::<Result<Vec<_>>>()?;
                let set = QueryResultSet {
                    columns,
                    rows: Arc::new(values),
                    affected_rows: 0,
                };
                Ok((set, more))
            }
            Self::Mysql(conn, _) => {
                let failed = || tr("MySQL 查询失败");
                for begin in [
                    "SET SESSION TRANSACTION READ ONLY",
                    "START TRANSACTION READ ONLY",
                ] {
                    (&mut **conn).execute(begin).await?;
                }
                let statement = (&mut **conn)
                    .prepare(command.clone())
                    .await
                    .with_context(failed)?;
                let columns = statement.columns().iter().map(named).collect();
                let (rows, more) = first_rows(sqlx::query(command).fetch(&mut **conn), limit)
                    .await
                    .with_context(failed)?;
                Ok((mysql_set(rows, columns), more))
            }
        }
    }

    /// Runs one statement. A result that is too large ends with [`ResultTooLarge`]. With `drain`
    /// the rest of it is read and dropped first, which keeps the session ready for the next
    /// statement. Without it the caller has to stop the statement on the server.
    async fn execute(&mut self, sql: &str, drain: bool) -> Result<QueryResultSet> {
        // This boundary executes complete SQL from the local editor or
        // a dialect-specific generator. Never concatenate a bind value here.
        let command = AssertSqlSafe(sql).into_sql_str();
        let affected_rows = match self {
            Self::Postgres(conn, _) if returns_rows(sql, false) => {
                // The text protocol gives every PostgreSQL type a lossless
                // server representation, including arrays, enums and NUMERIC.
                let rows = collect_rows((&mut **conn).fetch(command.clone()), drain)
                    .await
                    .context(tr("PostgreSQL 查询失败"))?;
                let columns = if let Some(row) = rows.first() {
                    row.columns()
                        .iter()
                        .map(|c| Column {
                            name: c.name().to_owned(),
                        })
                        .collect()
                } else {
                    empty_columns(&mut **conn, command).await
                };
                let values = rows
                    .iter()
                    .map(|row| {
                        (0..row.len())
                            .map(|index| pg_value(row, index))
                            .collect::<Result<Vec<_>>>()
                    })
                    .collect::<Result<Vec<_>>>()?;
                return Ok(QueryResultSet {
                    columns,
                    rows: Arc::new(values),
                    affected_rows: 0,
                });
            }
            Self::Mysql(conn, _) if returns_rows(sql, true) => {
                let rows = collect_rows(sqlx::query(command.clone()).fetch(&mut **conn), drain)
                    .await
                    .context(tr("MySQL 查询失败"))?;
                let fallback = if rows.is_empty() {
                    empty_columns(&mut **conn, command).await
                } else {
                    Vec::new()
                };
                return Ok(mysql_set(rows, fallback));
            }
            Self::Postgres(conn, _) => (&mut **conn)
                .execute(command)
                .await
                .context(tr("PostgreSQL 执行失败"))?
                .rows_affected(),
            // MySQL rejects BEGIN and some administrative commands in
            // prepared statements. The console has no parameters to bind.
            Self::Mysql(conn, _) => (&mut **conn)
                .execute(command)
                .await
                .context(tr("MySQL 执行失败"))?
                .rows_affected(),
        };
        Ok(QueryResultSet {
            columns: Vec::new(),
            rows: Arc::new(Vec::new()),
            affected_rows,
        })
    }
}

fn named(column: &impl SqlxColumn) -> Column {
    Column {
        name: column.name().to_owned(),
    }
}

/// The first rows of a result, and whether it has more.
async fn first_rows<R: Row>(
    mut stream: BoxStream<'_, sqlx::Result<R>>,
    limit: usize,
) -> sqlx::Result<(Vec<R>, bool)> {
    let mut rows = Vec::new();
    while let Some(row) = stream.try_next().await? {
        if rows.len() >= limit {
            return Ok((rows, true));
        }
        rows.push(row);
    }
    Ok((rows, false))
}

/// Collects the rows of a result up to the limit.
async fn collect_rows<R: Row>(
    mut stream: BoxStream<'_, sqlx::Result<R>>,
    drain: bool,
) -> Result<Vec<R>> {
    let mut rows = Vec::new();
    while let Some(row) = stream.try_next().await? {
        if let Err(error) = ensure_result_fits(rows.len(), row.len()) {
            drop(rows);
            while drain && stream.try_next().await?.is_some() {}
            return Err(error.into());
        }
        rows.push(row);
    }
    Ok(rows)
}

/// The columns of a query that returned no rows.
///
/// A connection keeps the statements it prepared, with the columns of that time. The table may have
/// changed since, so the statement is prepared again.
async fn empty_columns<C>(conn: &mut C, command: SqlStr) -> Vec<Column>
where
    C: Connection,
    C::Database: HasStatementCache,
    for<'c> &'c mut C: Executor<'c, Database = C::Database>,
{
    if conn.clear_cached_statements().await.is_err() {
        return Vec::new();
    }
    let Ok(statement) = conn.prepare(command).await else {
        return Vec::new();
    };
    let columns = statement.columns().iter();
    columns
        .map(|column| Column {
            name: column.name().to_owned(),
        })
        .collect()
}

fn pg_value(row: &sqlx::postgres::PgRow, index: usize) -> Result<DbValue> {
    let value = row.try_get_raw(index)?;
    if value.is_null() {
        return Ok(DbValue::Null);
    }
    let kind = row.columns()[index].type_info().name();
    if kind == "BYTEA" {
        return Ok(DbValue::Bytes(row.try_get(index)?));
    }
    let text = value.as_str().map_err(|e| {
        anyhow::anyhow!(tf!(
            "无法读取 PostgreSQL 类型 {kind} · {e}",
            "Cannot read PostgreSQL type {kind} · {e}"
        ))
    })?;
    Ok(match kind {
        "BOOL" => DbValue::Bool(row.try_get(index)?),
        "INT2" | "INT4" | "INT8" => DbValue::Int(text.parse()?),
        "FLOAT4" | "FLOAT8" => DbValue::Float(text.parse()?),
        "JSON" | "JSONB" => DbValue::Json(text.to_owned()),
        "DATE" | "TIME" | "TIMETZ" | "TIMESTAMP" | "TIMESTAMPTZ" => {
            DbValue::DateTime(text.to_owned())
        }
        // Decimal strings intentionally avoid any f64 round-trip.
        _ => DbValue::Text(text.to_owned()),
    })
}
