//! SQLite files and in-memory databases.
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
use sqlparser::dialect::{Dialect, SQLiteDialect};
use tokio::task::spawn_blocking;

use crate::{
    db::{DatabaseDriver, demo},
    engine::{
        ConnectContext, DataModel, EditorRules, Engine, EngineInfo, Explain, FormKind, Maintenance,
        MetaCommand, Monitor, Namespace, Objects, SqlRules, TableData, TableDesign, Transport,
        UriScheme, WriteRules, sqlite::driver::SqliteDriver,
    },
};

static INFO: EngineInfo = EngineInfo {
    name: "SQLite",
    schemes: &[UriScheme::new("sqlite")],
    port: None,
    transport: Transport::File,
    model: DataModel::Relational,
    form: FormKind::File,
    namespace: Namespace::Fixed("main"),
    database_label: "main",
    keeps_uri_options: false,
    options: &[],
    limits_queries: false,
    negotiates_tls: false,
    transactional_ddl: true,
    editor_transactions: true,
    default_schema: None,
};

pub struct Sqlite;

#[async_trait]
impl Engine for Sqlite {
    fn info(&self) -> &'static EngineInfo {
        &INFO
    }

    fn rules(&self) -> &'static SqlRules {
        &dialect::RULES
    }

    fn parser(&self) -> &'static dyn Dialect {
        &SQLiteDialect {}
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

    fn objects(&self) -> Option<&'static dyn Objects> {
        Some(&objects::Catalog)
    }

    fn read_only(&self) -> bool {
        true
    }

    fn writes(&self) -> Option<&'static WriteRules> {
        Some(&WriteRules {
            alone: &[&["VACUUM"]],
            mixed_tables: false,
        })
    }

    async fn connect(&self, context: ConnectContext<'_>) -> Result<Arc<dyn DatabaseDriver>> {
        let config = context.config;
        let driver = if config.is_demo {
            demo::open().await?
        } else {
            let path = config
                .sqlite_path
                .clone()
                .unwrap_or_else(|| ":memory:".into());
            let read_only = config.read_only;
            spawn_blocking(move || SqliteDriver::open_with_access(&path, read_only)).await??
        };
        Ok(Arc::new(driver.with_query_logger(context.logger)))
    }
}
