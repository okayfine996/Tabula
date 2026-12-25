//! PostgreSQL.
mod accounts;
mod data;
mod design;
mod dialect;
mod editor;
mod explain;
mod maintenance;
mod monitor;
mod objects;

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use sqlparser::dialect::{Dialect, PostgreSqlDialect};

use crate::{
    db::DatabaseDriver,
    engine::{
        Accounts, ConnectContext, ConnectionOption, DataModel, EditorRules, Engine, EngineInfo,
        Explain, FormKind, Maintenance, MetaCommand, Monitor, Namespace, Objects, SqlRules,
        TableData, TableDesign, Transport, UriScheme, network::NetworkDriver,
    },
};

static INFO: EngineInfo = EngineInfo {
    name: "PostgreSQL",
    schemes: &[UriScheme::new("postgres"), UriScheme::new("postgresql")],
    port: Some(5432),
    transport: Transport::Tcp,
    model: DataModel::Relational,
    form: FormKind::Server,
    namespace: Namespace::Schema { switchable: true },
    database_label: "postgres",
    keeps_uri_options: false,
    options: &[ConnectionOption::Charset, ConnectionOption::InitSql],
    limits_queries: false,
    negotiates_tls: true,
    transactional_ddl: true,
    editor_transactions: true,
    default_schema: Some("public"),
};

pub struct Postgres;

#[async_trait]
impl Engine for Postgres {
    fn info(&self) -> &'static EngineInfo {
        &INFO
    }

    fn rules(&self) -> &'static SqlRules {
        &dialect::RULES
    }

    fn parser(&self) -> &'static dyn Dialect {
        &PostgreSqlDialect {}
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
        connect_network(context).await
    }
}

/// PostgreSQL and MySQL share one driver.
pub(super) async fn connect_network(
    context: ConnectContext<'_>,
) -> Result<Arc<dyn DatabaseDriver>> {
    let driver = NetworkDriver::connect_with_transport(
        context.config,
        context.password,
        context.ssh_secret,
        context.forward,
    )
    .await?;
    Ok(Arc::new(driver.with_query_logger(context.logger)))
}
