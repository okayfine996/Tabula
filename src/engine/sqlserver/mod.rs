//! Microsoft SQL Server.
mod accounts;
mod backup;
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
use sqlparser::dialect::{Dialect, MsSqlDialect};

use crate::{
    db::DatabaseDriver,
    engine::{
        Accounts, ConnectContext, ConnectionOption, DataModel, EditorRules, Engine, EngineInfo,
        Explain, FormKind, Maintenance, MetaCommand, Monitor, Namespace, Objects, ServerBackup,
        SqlRules, TableData, TableDesign, Transport, UriScheme, sqlserver::driver::SqlServerDriver,
    },
};

static INFO: EngineInfo = EngineInfo {
    name: "SQL Server",
    schemes: &[
        UriScheme::new("sqlserver").storing(1433, 1433),
        UriScheme::new("mssql").storing(1433, 1433),
    ],
    port: Some(1433),
    transport: Transport::Tcp,
    model: DataModel::Relational,
    form: FormKind::Server,
    namespace: Namespace::Database("master"),
    database_label: "master",
    keeps_uri_options: false,
    options: &[ConnectionOption::InitSql],
    limits_queries: false,
    negotiates_tls: false,
    transactional_ddl: true,
    editor_transactions: false,
    default_schema: None,
};

pub struct SqlServer;

#[async_trait]
impl Engine for SqlServer {
    fn info(&self) -> &'static EngineInfo {
        &INFO
    }

    fn rules(&self) -> &'static SqlRules {
        &dialect::RULES
    }

    fn parser(&self) -> &'static dyn Dialect {
        &MsSqlDialect {}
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

    fn server_backup(&self) -> Option<&'static dyn ServerBackup> {
        Some(&backup::Backup)
    }

    async fn connect(&self, context: ConnectContext<'_>) -> Result<Arc<dyn DatabaseDriver>> {
        let driver = SqlServerDriver::connect(
            context.config,
            context.password,
            context.ssh_secret,
            context.forward,
        )
        .await?;
        Ok(Arc::new(driver.with_query_logger(context.logger)))
    }
}
