//! Local documents share the profile's storage key and dialect. This handle
//! never enters a workspace session and cannot open a network or file connection.
use anyhow::{Result, bail};
use async_trait::async_trait;

use super::*;
use crate::db::{PageQueryRequest, ServerInfo, schema::TableSchema};

pub(super) fn local(config: ConnectionConfig) -> Active {
    Active {
        config,
        driver: Arc::new(Offline),
    }
}

#[derive(Debug)]
struct Offline;

#[async_trait]
impl DatabaseDriver for Offline {
    fn supports_transactions(&self) -> bool {
        false
    }
    fn ensure_can_reopen(&self) -> Result<()> {
        bail!(tr("请先连接数据库"))
    }
    async fn ping(&self) -> Result<ServerInfo> {
        bail!(tr("请先连接数据库"))
    }
    async fn list_databases(&self) -> Result<Vec<String>> {
        bail!(tr("请先连接数据库"))
    }
    async fn list_tables(&self, _: &str) -> Result<Vec<String>> {
        bail!(tr("请先连接数据库"))
    }
    async fn describe_table(&self, _: &str, _: &str) -> Result<TableSchema> {
        bail!(tr("请先连接数据库"))
    }
    async fn execute_sql(&self, _: &str) -> Result<Vec<QueryResultSet>> {
        bail!(tr("请先连接数据库"))
    }
    async fn execute_transaction(&self, _: &[String]) -> Result<u64> {
        bail!(tr("请先连接数据库"))
    }
    async fn query_page(&self, _: PageQueryRequest) -> Result<QueryResultSet> {
        bail!(tr("请先连接数据库"))
    }
    async fn count_rows(&self, _: &str, _: Option<&str>) -> Result<u64> {
        bail!(tr("请先连接数据库"))
    }
    async fn cancel_running_query(&self) -> Result<()> {
        bail!(tr("请先连接数据库"))
    }
}
