//! Oracle, natively, through ORDS or through ODBC.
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

use crate::{
    config::connection::ConnectionConfig,
    db::DatabaseDriver,
    engine::{
        Accounts, ConnectContext, ConnectionOption, DataModel, EditorRules, Engine, EngineInfo,
        Explain, FormKind, Maintenance, MetaCommand, Monitor, Namespace, Objects, ServerBackup,
        SqlRules, TableData, TableDesign, Transport, UriScheme,
        oracle::driver::{OracleDriver, uses_ords},
    },
};

static INFO: EngineInfo = EngineInfo {
    name: "Oracle",
    schemes: &[
        UriScheme::new("oracle").storing(1521, 1521),
        UriScheme::tls("oracles").storing(443, 443),
    ],
    port: Some(1521),
    transport: Transport::Tcp,
    model: DataModel::Relational,
    form: FormKind::Oracle,
    namespace: Namespace::Schema { switchable: false },
    database_label: "ORCL",
    keeps_uri_options: true,
    options: &[ConnectionOption::InitSql],
    limits_queries: true,
    negotiates_tls: false,
    transactional_ddl: false,
    editor_transactions: true,
    default_schema: None,
};

pub struct Oracle;

#[async_trait]
impl Engine for Oracle {
    fn info(&self) -> &'static EngineInfo {
        &INFO
    }

    fn rules(&self) -> &'static SqlRules {
        &dialect::RULES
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
        let driver = OracleDriver::connect(
            context.config,
            context.password,
            context.ssh_secret,
            context.proxy_password,
            context.forward,
        )
        .await?;
        Ok(Arc::new(driver.with_query_logger(context.logger)))
    }

    fn uses_http(&self, config: &ConnectionConfig) -> bool {
        uses_ords(config)
    }
}
