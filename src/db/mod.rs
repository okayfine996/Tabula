pub mod clickhouse;
pub mod erd;
pub mod explain;
pub mod mongodb;
pub mod network;
pub mod redis;
pub mod schema;
pub mod schema_diff;
pub mod sql_splitter;
pub mod sqlite;
pub mod sqlserver;
pub mod ssh_tunnel;
pub mod value;

use anyhow::Result;
use async_trait::async_trait;
use schema::TableSchema;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use value::DbValue;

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
#[derive(Debug, Clone)]
pub struct PageQueryRequest {
    pub table: String,
    pub schema: Option<String>,
    pub limit: u32,
    pub offset: u64,
    pub order_by: Vec<(String, bool)>,
    pub where_clause: Option<String>,
}
pub fn page_query_sql(
    kind: &crate::config::connection::DatabaseKind,
    request: &PageQueryRequest,
) -> String {
    let quote = |identifier: &str| match kind {
        crate::config::connection::DatabaseKind::Mysql => {
            format!("`{}`", identifier.replace('`', "``"))
        }
        crate::config::connection::DatabaseKind::SqlServer => {
            format!("[{}]", identifier.replace(']', "]]"))
        }
        _ => format!("\"{}\"", identifier.replace('"', "\"\"")),
    };
    let table = if *kind == crate::config::connection::DatabaseKind::Postgres {
        request
            .schema
            .as_deref()
            .map(|schema| format!("{}.{}", quote(schema), quote(&request.table)))
            .unwrap_or_else(|| quote(&request.table))
    } else if *kind == crate::config::connection::DatabaseKind::SqlServer {
        request
            .table
            .split('.')
            .map(quote)
            .collect::<Vec<_>>()
            .join(".")
    } else {
        quote(&request.table)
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
pub fn count_query_sql(
    kind: &crate::config::connection::DatabaseKind,
    table: &str,
    where_clause: Option<&str>,
) -> String {
    if *kind == crate::config::connection::DatabaseKind::SqlServer {
        let table = table
            .split('.')
            .map(|part| format!("[{}]", part.replace(']', "]]")))
            .collect::<Vec<_>>()
            .join(".");
        let filter = where_clause
            .filter(|clause| !clause.trim().is_empty())
            .map(|clause| format!(" WHERE {clause}"))
            .unwrap_or_default();
        return format!("SELECT COUNT_BIG(*) FROM {table}{filter}");
    }
    let quote = match kind {
        crate::config::connection::DatabaseKind::Mysql => '`',
        _ => '"',
    };
    let escaped = if quote == '`' {
        table.replace('`', "``")
    } else {
        table.replace('"', "\"\"")
    };
    let filter = where_clause
        .filter(|clause| !clause.trim().is_empty())
        .map(|clause| format!(" WHERE {clause}"))
        .unwrap_or_default();
    format!("SELECT COUNT(*) FROM {quote}{escaped}{quote}{filter}")
}

pub(crate) fn ensure_staged_row_was_affected(sql: &str, affected: u64) -> Result<()> {
    let operation = sql
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    if affected == 0 && matches!(operation.as_str(), "UPDATE" | "DELETE") {
        anyhow::bail!(
            "No rows matched the staged update or delete; the row may have changed or been removed"
        );
    }
    Ok(())
}

#[async_trait]
pub trait DatabaseDriver: Send + Sync {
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
    async fn describe_view(&self, _database: &str, _view: &str) -> Result<String> {
        anyhow::bail!("View DDL is not supported by this database driver")
    }
    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>>;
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
