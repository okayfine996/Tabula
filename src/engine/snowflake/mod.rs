//! Snowflake through its SQL API.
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

use crate::{
    db::DatabaseDriver,
    engine::{
        Accounts, ConnectContext, DataModel, EditorRules, Engine, EngineInfo, Explain, FormKind,
        Maintenance, MetaCommand, Monitor, Namespace, Objects, SqlRules, TableData, TableDesign,
        Transport, UriScheme, snowflake::driver::SnowflakeDriver,
    },
};

static INFO: EngineInfo = EngineInfo {
    name: "Snowflake",
    schemes: &[UriScheme::tls("snowflake").storing(443, 443)],
    port: Some(443),
    transport: Transport::Http,
    model: DataModel::Relational,
    form: FormKind::Snowflake,
    namespace: Namespace::Schema { switchable: false },
    database_label: "选择数据库",
    keeps_uri_options: true,
    options: &[],
    limits_queries: true,
    negotiates_tls: false,
    transactional_ddl: false,
    editor_transactions: false,
    default_schema: None,
};

pub struct Snowflake;

#[async_trait]
impl Engine for Snowflake {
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

    async fn connect(&self, context: ConnectContext<'_>) -> Result<Arc<dyn DatabaseDriver>> {
        let driver = SnowflakeDriver::connect(
            context.config,
            context.password,
            context.ssh_secret,
            context.proxy_password,
            context.forward,
        )
        .await?;
        Ok(Arc::new(driver.with_query_logger(context.logger)))
    }

    fn split_path(&self, path: String) -> (String, Option<String>) {
        match path.split_once('/') {
            Some((database, schema)) => (
                database.to_owned(),
                (!schema.is_empty()).then(|| schema.to_owned()),
            ),
            None => (path, None),
        }
    }
}
