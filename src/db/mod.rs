pub mod console;
pub mod ddl;
pub mod demo;
pub mod erd;
pub mod explain;
pub(crate) mod http_tunnel;
pub(crate) mod proxy;
pub mod reading;
pub mod schema;
pub mod schema_diff;
pub mod sql_splitter;
pub mod sql_tools;
pub mod ssh_tunnel;
pub mod transaction;
pub mod value;
pub mod writing;
use std::{error::Error, fmt, future::Future, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use async_trait::async_trait;
use schema::TableSchema;
use serde::{Deserialize, Serialize};
pub use transaction::Transaction;
use value::DbValue;
use writing::{Decision, Write, Written};

use crate::{
    config::connection::DatabaseKind,
    engine::TableName,
    i18n::{tf, tr},
};

/// How long to wait for a server to end a statement that ran too long.
const CANCEL_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub version: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryResultSet {
    pub columns: Vec<Column>,
    pub rows: Arc<Vec<Vec<DbValue>>>,
    pub affected_rows: u64,
}
impl QueryResultSet {
    /// Some drivers also count returned records as affected rows.
    pub fn reported_rows(&self) -> u64 {
        if self.columns.is_empty() {
            self.affected_rows
        } else {
            self.rows.len() as u64
        }
    }
}

/// The most rows that one result keeps in memory.
pub(crate) const MAX_RESULT_ROWS: usize = 250_000;
/// The most values that one result keeps in memory.
pub(crate) const MAX_RESULT_CELLS: usize = 8_000_000;

/// The result does not fit in the memory set aside for one.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ResultTooLarge;

impl fmt::Display for ResultTooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(tr("结果超过 25 万行或 800 万单元格，请分批查询"))
    }
}

impl Error for ResultTooLarge {}

/// Checks that a result with `rows` rows can take one more.
pub(crate) fn ensure_result_fits(rows: usize, columns: usize) -> Result<(), ResultTooLarge> {
    let cells = rows.saturating_add(1).saturating_mul(columns);
    if rows < MAX_RESULT_ROWS && cells <= MAX_RESULT_CELLS {
        Ok(())
    } else {
        Err(ResultTooLarge)
    }
}

/// Which statement of a script failed. It is part of the error, so that the statement can be found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FailedStatement {
    /// Counted from 0.
    pub index: usize,
    pub total: usize,
}

impl fmt::Display for FailedStatement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { index, total } = self;
        let failed = tf!(
            "第 {} 条语句执行失败（共 {total} 条）",
            "Statement {} of {total} failed",
            index + 1
        );
        if *index == 0 {
            f.write_str(&failed)
        } else {
            f.write_str(&tf!(
                "先前的语句可能已生效。{failed}",
                "Earlier statements may have taken effect. {failed}"
            ))
        }
    }
}

impl Error for FailedStatement {}

pub(crate) fn batch_step<T>(result: Result<T>, index: usize, total: usize) -> Result<T> {
    if total > 1 {
        result.map_err(|error| error.context(FailedStatement { index, total }))
    } else {
        result
    }
}

#[derive(Debug, Clone)]
pub struct PageQueryRequest {
    pub table: String,
    pub schema: Option<String>,
    pub limit: u32,
    pub offset: u64,
    pub order_by: Vec<(String, bool)>,
    pub where_clause: Option<String>,
}
/// Quote one identifier. Column and index names may contain literal dots.
pub(crate) fn quote_identifier(kind: &DatabaseKind, name: &str) -> String {
    kind.rules().quote(name)
}

/// Quote text as a plain string literal that the engine reads back unchanged.
pub(crate) fn string_literal(kind: &DatabaseKind, value: &str) -> String {
    kind.rules().string(value)
}

/// The name under which the catalog of `kind` lists `table`.
pub(crate) fn listed_name(kind: &DatabaseKind, table: &str) -> String {
    kind.rules().listed_name(table)
}

/// The name that a table listed as `table` in `from` gets in `to`. A schema is part of the name
/// only between engines that list it. Others would keep it as literal text.
pub(crate) fn carried_name(from: &DatabaseKind, to: &DatabaseKind, table: &str) -> String {
    let with_schema =
        |kind: &DatabaseKind| matches!(kind.rules().text.table_name, TableName::WithSchema(_));
    match (with_schema(from), with_schema(to)) {
        (true, false) => table
            .split_once('.')
            .map_or(table, |(_, name)| name)
            .to_owned(),
        // The dot of a bare name is part of the name.
        (false, true) if table.contains('.') => match to.rules().text.table_name {
            TableName::WithSchema(schema) => format!("{schema}.{table}"),
            TableName::Bare | TableName::Within(_) => table.to_owned(),
        },
        _ => listed_name(to, table),
    }
}

/// The explorer lists permanent objects. In a SQLite session a temporary table
/// can hide a permanent table with the same name in an unqualified statement.
pub(crate) fn table_identifier(kind: &DatabaseKind, table: &str) -> String {
    kind.rules().table(table)
}

pub fn page_query_sql(kind: &DatabaseKind, request: &PageQueryRequest) -> String {
    kind.rules().page(request)
}
pub fn count_query_sql(kind: &DatabaseKind, table: &str, where_clause: Option<&str>) -> String {
    kind.rules().count(table, where_clause)
}

#[derive(Debug)]
pub(crate) struct StaleRow;
impl std::fmt::Display for StaleRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr("没有匹配的行，记录可能已被修改或删除，请刷新后确认"))
    }
}
impl std::error::Error for StaleRow {}

pub(crate) fn ensure_staged_row_was_affected(sql: &str, affected: u64) -> Result<()> {
    let operation = sql
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    // The grid emits one UPDATE/DELETE per selected record. Reject unexpected
    // row counts while the transaction is still open. Bulk SQL in the editor
    // and import conflict policies (INSERT / MERGE) use separate semantics.
    if matches!(operation.as_str(), "UPDATE" | "DELETE") {
        match affected {
            1 => {}
            0 => return Err(StaleRow.into()),
            _ => anyhow::bail!(tf!(
                "单行修改匹配了 {affected} 行，已中止提交，请检查主键和表结构",
                "A change to one row matched {affected} rows, so the commit was aborted. Check \
                 the primary key and the table structure"
            )),
        }
    }
    Ok(())
}

/// Names of things that are not tables, such as keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entries {
    pub names: Vec<String>,
    /// How many there are in the database, whatever their name.
    pub total: u64,
    /// Every name was looked at.
    pub is_whole: bool,
    /// How many names are not text, so that they are not listed.
    pub unreadable: u64,
}

/// What the answer to a reading command leaves out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rest {
    Nothing,
    /// There are more rows.
    Rows,
    /// The search ended early, so nobody knows whether there are more.
    Unknown,
}

/// What a driver tells about something with a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Facts {
    /// It is a table, which [`DatabaseDriver::describe_table`] describes.
    Table,
    Missing,
    /// What it is, without any value.
    Text(String),
}

#[async_trait]
pub trait DatabaseDriver: Send + Sync {
    /// A bridge may report a known SQL dialect even when the profile uses a generic driver.
    fn sql_dialect(&self) -> Option<&DatabaseKind> {
        None
    }
    /// A cloned handle retains the authenticated connection and its tunnel.
    /// Typed operations avoid a round trip through display-only grid values.
    fn postgres_pool(&self) -> Option<&sqlx::PgPool> {
        None
    }
    /// Native MySQL protocol only. Account changes use dedicated sessions.
    fn mysql_pool(&self) -> Option<&sqlx::MySqlPool> {
        None
    }
    fn mongo_database(&self) -> Option<::mongodb::Database> {
        None
    }
    fn redis(&self) -> Option<&crate::engine::redis::driver::RedisDriver> {
        None
    }
    fn oracle(&self) -> Option<&crate::engine::oracle::driver::OracleDriver> {
        None
    }
    fn editor_transaction(&self) -> Transaction {
        Transaction::Idle
    }
    /// Whether the editor can see other tables than [`Self::list_tables`], such as temporary ones.
    fn editor_has_own_tables(&self) -> bool {
        false
    }
    /// Guard against losing work on disconnect, reconnect or catalog changes.
    fn ensure_can_reopen(&self) -> Result<()> {
        anyhow::ensure!(
            !self.editor_transaction().is_open(),
            tr("请先提交或回滚当前 SQL 事务")
        );
        Ok(())
    }
    async fn snapshot_sqlite(
        &self,
        _destination: std::path::PathBuf,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<u64> {
        anyhow::bail!(tr("当前驱动不支持 SQLite 文件快照"))
    }
    async fn ping(&self) -> Result<ServerInfo>;
    async fn list_databases(&self) -> Result<Vec<String>>;
    async fn list_schemas(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn current_schema(&self) -> Result<Option<String>> {
        Ok(None)
    }
    async fn list_tables(&self, database: &str) -> Result<Vec<String>>;
    async fn list_views(&self, _database: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    /// Views that keep their rows. They are apart from the other views because dumps,
    /// comparisons and copies cannot treat them alike.
    async fn list_materialized_views(&self, _database: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn list_indexes(&self, _database: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn list_functions(&self, _database: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn describe_table(&self, database: &str, table: &str) -> Result<TableSchema>;
    /// Some constraints must be applied after all objects and data exist.
    async fn describe_for_dump(
        &self,
        namespace: &str,
        table: &str,
        _include_data: bool,
    ) -> Result<(TableSchema, Vec<String>)> {
        Ok((self.describe_table(namespace, table).await?, Vec::new()))
    }
    async fn describe_view(&self, _database: &str, _view: &str) -> Result<String> {
        anyhow::bail!("View DDL is not supported by this database driver")
    }
    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>>;
    /// Finds names by a part of them. `None` means that the lists of tables and views are complete
    /// and need no search on the server.
    async fn find_entries(&self, _filter: &str) -> Result<Option<Entries>> {
        Ok(None)
    }
    /// Describes a collection or a key for the agent.
    async fn describe_entry(&self, _database: &str, _name: &str) -> Result<Facts> {
        Ok(Facts::Table)
    }
    /// Runs one statement that the server itself keeps from writing, and returns its first rows
    /// and whether there are more. Looking at the words of a statement is not enough, because a
    /// function in a query can write.
    ///
    /// An engine offers this only after a test against a real server, and says so in
    /// [`Engine::read_only`](crate::engine::Engine::read_only).
    async fn read_only_query(&self, _sql: &str, _limit: usize) -> Result<(QueryResultSet, bool)> {
        anyhow::bail!(tr("该数据库没有经过验证的只读会话"))
    }
    /// The same as [`DatabaseDriver::read_only_query`] for an engine that can also give up a
    /// search.
    async fn read_for_agent(&self, query: &str, limit: usize) -> Result<(QueryResultSet, Rest)> {
        let (set, more) = self.read_only_query(query, limit).await?;
        Ok((set, if more { Rest::Rows } else { Rest::Nothing }))
    }
    /// Runs one statement that writes, in a session of its own, and never twice. The caller
    /// decides whether to keep the change when it knows how many rows were affected.
    ///
    /// An engine offers this only after a test against a real server, and says so in
    /// [`Engine::writes`](crate::engine::Engine::writes).
    async fn write_statement(&self, _write: Write, _decision: Decision) -> Result<Written> {
        anyhow::bail!(tr("尚未验证这种数据库的写入"))
    }
    /// Run SQL generated by the object browser in its configured database,
    /// independent of any temporary objects the user created in the editor.
    async fn execute_object_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        self.execute_sql(sql).await
    }
    async fn explain_query(
        &self,
        kind: &crate::config::connection::DatabaseKind,
        sql: &str,
        analyze: bool,
    ) -> Result<Vec<QueryResultSet>> {
        let explain = explain::explain_sql(kind, sql, analyze)?;
        self.execute_sql(&explain).await
    }
    async fn execute_transaction(&self, statements: &[String]) -> Result<u64>;
    async fn ensure_atomic_import_target(&self, _table: &str) -> Result<()> {
        Ok(())
    }
    fn supports_transactions(&self) -> bool {
        true
    }
    async fn query_page(&self, req: PageQueryRequest) -> Result<QueryResultSet>;
    async fn count_rows(&self, table: &str, where_clause: Option<&str>) -> Result<u64>;
    async fn estimate_rows(&self, _table: &str) -> Result<Option<u64>> {
        Ok(None)
    }
    async fn cancel_running_query(&self) -> Result<()>;
}

/// Pings the server at an interval so that idle connections and tunnels are not closed. Ends when
/// the driver is dropped.
pub(crate) fn keep_alive(driver: &Arc<dyn DatabaseDriver>, every: Duration) {
    let driver = Arc::downgrade(driver);
    // Detached on purpose: the weak reference bounds its lifetime.
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            let Some(driver) = driver.upgrade() else {
                return;
            };
            if let Err(error) = driver.ping().await {
                tracing::debug!(%error, "keep-alive ping failed");
            }
        }
    });
}

/// Keeps local HTTP tunnel and outbound proxy forwarders alive for the exact
/// lifetime of the wrapped database driver, and applies the query timeout.
pub(crate) struct DriverWithTransport {
    inner: Arc<dyn DatabaseDriver>,
    query_timeout: Option<Duration>,
    _http_tunnel: Option<http_tunnel::HttpTunnel>,
    _proxy: Option<proxy::ProxyForwarder>,
}

impl DriverWithTransport {
    /// Wrap `inner` so the supplied forwarders remain bound until the driver drops.
    pub(crate) fn new(
        inner: Arc<dyn DatabaseDriver>,
        http_tunnel: Option<http_tunnel::HttpTunnel>,
        proxy: Option<proxy::ProxyForwarder>,
    ) -> Self {
        Self {
            inner,
            query_timeout: None,
            _http_tunnel: http_tunnel,
            _proxy: proxy,
        }
    }

    /// Cancel statements from the editor and the data grid after `limit`.
    pub(crate) fn with_query_timeout(mut self, limit: Option<Duration>) -> Self {
        self.query_timeout = limit;
        self
    }

    async fn limited<T>(&self, work: impl Future<Output = Result<T>> + Send) -> Result<T> {
        let Some(limit) = self.query_timeout else {
            return work.await;
        };
        tokio::pin!(work);
        if let Ok(done) = tokio::time::timeout(limit, &mut work).await {
            return done;
        }
        let cancelled = self.inner.cancel_running_query().await;
        // Read the reply so that the connection is ready for the next statement.
        let ended = tokio::time::timeout(CANCEL_WAIT, &mut work).await;
        if let Ok(Ok(done)) = ended {
            return Ok(done);
        }
        let seconds = limit.as_secs();
        cancelled.with_context(|| {
            tf!(
                "查询超过 {seconds} 秒，且无法取消",
                "The query ran longer than {seconds} seconds and cannot be canceled"
            )
        })?;
        anyhow::ensure!(
            ended.is_ok(),
            tf!(
                "查询超过 {seconds} 秒，服务器尚未响应取消请求",
                "The query ran longer than {seconds} seconds and the server has not responded to \
                 the cancel request"
            )
        );
        anyhow::bail!(tf!(
            "查询超过 {seconds} 秒，已取消",
            "The query ran longer than {seconds} seconds and was canceled"
        ))
    }
}

#[async_trait]
impl DatabaseDriver for DriverWithTransport {
    fn sql_dialect(&self) -> Option<&DatabaseKind> {
        self.inner.sql_dialect()
    }
    fn postgres_pool(&self) -> Option<&sqlx::PgPool> {
        self.inner.postgres_pool()
    }
    fn mysql_pool(&self) -> Option<&sqlx::MySqlPool> {
        self.inner.mysql_pool()
    }
    fn mongo_database(&self) -> Option<::mongodb::Database> {
        self.inner.mongo_database()
    }
    fn redis(&self) -> Option<&crate::engine::redis::driver::RedisDriver> {
        self.inner.redis()
    }
    fn oracle(&self) -> Option<&crate::engine::oracle::driver::OracleDriver> {
        self.inner.oracle()
    }
    fn editor_transaction(&self) -> Transaction {
        self.inner.editor_transaction()
    }
    fn editor_has_own_tables(&self) -> bool {
        self.inner.editor_has_own_tables()
    }
    fn ensure_can_reopen(&self) -> Result<()> {
        self.inner.ensure_can_reopen()
    }
    async fn snapshot_sqlite(
        &self,
        destination: std::path::PathBuf,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<u64> {
        self.inner.snapshot_sqlite(destination, cancel).await
    }
    async fn ping(&self) -> Result<ServerInfo> {
        self.inner.ping().await
    }
    async fn list_databases(&self) -> Result<Vec<String>> {
        self.inner.list_databases().await
    }
    async fn list_schemas(&self) -> Result<Vec<String>> {
        self.inner.list_schemas().await
    }
    async fn current_schema(&self) -> Result<Option<String>> {
        self.inner.current_schema().await
    }
    async fn list_tables(&self, database: &str) -> Result<Vec<String>> {
        self.inner.list_tables(database).await
    }
    async fn list_views(&self, database: &str) -> Result<Vec<String>> {
        self.inner.list_views(database).await
    }
    async fn list_materialized_views(&self, database: &str) -> Result<Vec<String>> {
        self.inner.list_materialized_views(database).await
    }
    async fn list_indexes(&self, database: &str) -> Result<Vec<String>> {
        self.inner.list_indexes(database).await
    }
    async fn list_functions(&self, database: &str) -> Result<Vec<String>> {
        self.inner.list_functions(database).await
    }
    async fn describe_table(&self, database: &str, table: &str) -> Result<TableSchema> {
        self.inner.describe_table(database, table).await
    }
    async fn describe_for_dump(
        &self,
        namespace: &str,
        table: &str,
        include_data: bool,
    ) -> Result<(TableSchema, Vec<String>)> {
        self.inner
            .describe_for_dump(namespace, table, include_data)
            .await
    }
    async fn describe_view(&self, database: &str, view: &str) -> Result<String> {
        self.inner.describe_view(database, view).await
    }
    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        self.limited(self.inner.execute_sql(sql)).await
    }
    async fn find_entries(&self, filter: &str) -> Result<Option<Entries>> {
        self.limited(self.inner.find_entries(filter)).await
    }
    async fn describe_entry(&self, database: &str, name: &str) -> Result<Facts> {
        self.limited(self.inner.describe_entry(database, name))
            .await
    }
    async fn read_only_query(&self, sql: &str, limit: usize) -> Result<(QueryResultSet, bool)> {
        self.limited(self.inner.read_only_query(sql, limit)).await
    }
    async fn read_for_agent(&self, query: &str, limit: usize) -> Result<(QueryResultSet, Rest)> {
        self.limited(self.inner.read_for_agent(query, limit)).await
    }
    /// The caller limits the time, because it includes the decision of the user.
    async fn write_statement(&self, write: Write, decision: Decision) -> Result<Written> {
        self.inner.write_statement(write, decision).await
    }
    async fn execute_object_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        self.inner.execute_object_sql(sql).await
    }
    async fn explain_query(
        &self,
        kind: &DatabaseKind,
        sql: &str,
        analyze: bool,
    ) -> Result<Vec<QueryResultSet>> {
        self.inner.explain_query(kind, sql, analyze).await
    }
    async fn execute_transaction(&self, statements: &[String]) -> Result<u64> {
        self.inner.execute_transaction(statements).await
    }
    async fn ensure_atomic_import_target(&self, table: &str) -> Result<()> {
        self.inner.ensure_atomic_import_target(table).await
    }
    fn supports_transactions(&self) -> bool {
        self.inner.supports_transactions()
    }
    async fn query_page(&self, req: PageQueryRequest) -> Result<QueryResultSet> {
        self.limited(self.inner.query_page(req)).await
    }
    async fn count_rows(&self, table: &str, where_clause: Option<&str>) -> Result<u64> {
        self.limited(self.inner.count_rows(table, where_clause))
            .await
    }
    async fn estimate_rows(&self, table: &str) -> Result<Option<u64>> {
        self.inner.estimate_rows(table).await
    }
    async fn cancel_running_query(&self) -> Result<()> {
        self.inner.cancel_running_query().await
    }
}
