pub mod clickhouse;
pub mod ddl;
pub mod demo;
pub mod erd;
pub mod explain;
pub mod mongodb;
pub mod network;
pub mod odbc;
pub mod redis;
pub mod schema;
pub mod schema_diff;
pub mod sql_splitter;
pub mod sql_tools;
pub mod sqlite;
pub mod sqlserver;
pub mod ssh_tunnel;
pub mod transaction;
pub mod value;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use schema::TableSchema;
use serde::{Deserialize, Serialize};
pub use transaction::Transaction;
use value::DbValue;

use crate::config::connection::DatabaseKind;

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

fn batch_step(
    result: Result<QueryResultSet>,
    index: usize,
    total: usize,
) -> Result<QueryResultSet> {
    if total > 1 {
        result.map_err(|error| {
            error.context(format!(
                "第 {} 条语句执行失败（共 {total} 条），先前的语句可能已生效",
                index + 1
            ))
        })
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
    match kind {
        DatabaseKind::Mysql => format!("`{}`", name.replace('`', "``")),
        DatabaseKind::SqlServer => format!("[{}]", name.replace(']', "]]")),
        _ => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

/// The explorer lists permanent objects. In a SQLite session a temporary table
/// can hide a permanent table with the same name in an unqualified statement.
pub(crate) fn table_identifier(kind: &DatabaseKind, table: &str) -> String {
    match kind {
        DatabaseKind::Sqlite => format!("main.{}", quote_identifier(kind, table)),
        DatabaseKind::SqlServer => table
            .split('.')
            .map(|part| quote_identifier(kind, part))
            .collect::<Vec<_>>()
            .join("."),
        _ => quote_identifier(kind, table),
    }
}

pub fn page_query_sql(kind: &DatabaseKind, request: &PageQueryRequest) -> String {
    let quote = |name: &str| quote_identifier(kind, name);
    let table = if *kind == DatabaseKind::Postgres
        && let Some(schema) = request.schema.as_deref()
    {
        format!("{}.{}", quote(schema), quote(&request.table))
    } else {
        table_identifier(kind, &request.table)
    };
    let filter = request
        .where_clause
        .as_ref()
        .map(|clause| format!(" WHERE {clause}"))
        .unwrap_or_default();
    let order = if request.order_by.is_empty() {
        String::new()
    } else {
        format!(
            " ORDER BY {}",
            request
                .order_by
                .iter()
                .map(|(column, descending)| format!(
                    "{} {}",
                    quote(column),
                    if *descending { "DESC" } else { "ASC" }
                ))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    if *kind == crate::config::connection::DatabaseKind::SqlServer {
        let order = if order.is_empty() {
            " ORDER BY (SELECT NULL)".to_string()
        } else {
            order
        };
        return format!(
            "SELECT * FROM {table}{filter}{order} OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
            request.offset, request.limit
        );
    }
    format!(
        "SELECT * FROM {}{filter}{order} LIMIT {} OFFSET {}",
        table, request.limit, request.offset
    )
}
pub fn count_query_sql(kind: &DatabaseKind, table: &str, where_clause: Option<&str>) -> String {
    let table = table_identifier(kind, table);
    let count = if *kind == DatabaseKind::SqlServer {
        "COUNT_BIG"
    } else {
        "COUNT"
    };
    let filter = where_clause
        .filter(|c| !c.trim().is_empty())
        .map(|c| format!(" WHERE {c}"))
        .unwrap_or_default();
    format!("SELECT {count}(*) FROM {table}{filter}")
}

#[derive(Debug)]
pub(crate) struct StaleRow;
impl std::fmt::Display for StaleRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("没有匹配的行，记录可能已被修改或删除，请刷新后确认")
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
            _ => anyhow::bail!("单行修改匹配了 {affected} 行，已中止提交，请检查主键和表结构"),
        }
    }
    Ok(())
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
    fn mongo_database(&self) -> Option<::mongodb::Database> {
        None
    }
    fn redis(&self) -> Option<&redis::RedisDriver> {
        None
    }
    fn editor_transaction(&self) -> Transaction {
        Transaction::Idle
    }
    /// Guard against losing work on disconnect, reconnect or catalog changes.
    fn ensure_can_reopen(&self) -> Result<()> {
        anyhow::ensure!(
            !self.editor_transaction().is_open(),
            "请先提交或回滚当前 SQL 事务"
        );
        Ok(())
    }
    async fn snapshot_sqlite(
        &self,
        _destination: std::path::PathBuf,
        _cancel: tokio_util::sync::CancellationToken,
    ) -> Result<u64> {
        anyhow::bail!("当前驱动不支持 SQLite 文件快照")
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
