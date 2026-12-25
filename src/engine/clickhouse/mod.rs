//! ClickHouse over HTTP.
mod accounts;
mod data;
mod design;
mod dialect;
pub mod driver;
mod editor;
mod explain;
mod maintenance;
mod monitor;
mod objects;

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use sqlparser::dialect::{ClickHouseDialect, Dialect};

use crate::{
    db::DatabaseDriver,
    engine::{
        Accounts, ConnectContext, DataModel, EditorRules, Engine, EngineInfo, Explain, FormKind,
        Maintenance, MetaCommand, Monitor, Namespace, Objects, SqlRules, TableData, TableDesign,
        Transport, UriScheme, clickhouse::driver::ClickHouseDriver,
    },
};

static INFO: EngineInfo = EngineInfo {
    name: "ClickHouse",
    schemes: &[
        UriScheme::new("clickhouse").storing(8123, 8443),
        UriScheme::tls("clickhouses").storing(8123, 8443),
    ],
    port: Some(8123),
    transport: Transport::Http,
    model: DataModel::Analytical,
    form: FormKind::Server,
    namespace: Namespace::Database("default"),
    database_label: "default",
    keeps_uri_options: false,
    options: &[],
    limits_queries: true,
    negotiates_tls: false,
    transactional_ddl: false,
    editor_transactions: false,
    default_schema: None,
};

pub struct ClickHouse;

#[async_trait]
impl Engine for ClickHouse {
    fn info(&self) -> &'static EngineInfo {
        &INFO
    }

    fn rules(&self) -> &'static SqlRules {
        &dialect::RULES
    }

    fn parser(&self) -> &'static dyn Dialect {
        &ClickHouseDialect {}
    }

    fn console(&self, command: MetaCommand<'_>) -> Option<String> {
        dialect::console(command)
    }

    fn data(&self) -> Option<&'static dyn TableData> {
        Some(&data::Data)
    }

    fn design(&self) -> Option<&'static dyn TableDesign> {
        Some(&design::Design)
    }

    fn explain(&self) -> Option<&'static dyn Explain> {
        Some(&explain::Plan)
    }

    fn editor(&self) -> &'static EditorRules {
        &editor::RULES
    }

    fn monitor(&self) -> Option<&'static dyn Monitor> {
        Some(&monitor::Server)
    }

    fn maintenance(&self) -> Option<&'static dyn Maintenance> {
        Some(&maintenance::Tasks)
    }

    fn accounts(&self) -> Option<&'static dyn Accounts> {
        Some(&accounts::Directory)
    }

    fn objects(&self) -> Option<&'static dyn Objects> {
        Some(&objects::Catalog)
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn connect(&self, context: ConnectContext<'_>) -> Result<Arc<dyn DatabaseDriver>> {
        let driver = ClickHouseDriver::connect_with_transport(
            context.config,
            context.password,
            context.ssh_secret,
            context.proxy_password,
            context.forward,
        )
        .await?;
        Ok(Arc::new(driver.with_query_logger(context.logger)))
    }
}
