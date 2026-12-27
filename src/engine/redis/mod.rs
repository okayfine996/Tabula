//! Redis, with Cluster and Sentinel.
mod commands;
pub mod driver;
mod maintenance;
mod monitor;
mod reading;

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use url::Url;

use crate::{
    config::redis::{Mode, Options},
    db::DatabaseDriver,
    engine::{
        CommandLanguage, ConnectContext, DataModel, EditorRules, Engine, EngineInfo, FormKind,
        Maintenance, Monitor, Namespace, SqlRules, Transport, UNKNOWN, UriScheme,
        redis::driver::RedisDriver,
    },
};

static INFO: EngineInfo = EngineInfo {
    name: "Redis",
    schemes: &[
        UriScheme::new("redis").storing(6379, 6379),
        UriScheme::tls("rediss").storing(6379, 6379),
    ],
    port: Some(6379),
    transport: Transport::Tcp,
    model: DataModel::KeyValue,
    form: FormKind::Redis,
    namespace: Namespace::Database("0"),
    database_label: "0",
    keeps_uri_options: false,
    options: &[],
    limits_queries: false,
    negotiates_tls: false,
    transactional_ddl: false,
    editor_transactions: false,
    default_schema: None,
};

pub struct Redis;

/// The highlighter only knows SQL.
static EDITOR: EditorRules = EditorRules {
    language: "sql",
    quoted_names: false,
    highlights: &[],
    keywords: &[],
    functions: &[],
    snippets: &[
        ("扫描键 SCAN", "SCAN 0 MATCH * COUNT 100"),
        ("查看哈希 HGETALL", "HGETALL key"),
        ("查看流范围 XRANGE", "XRANGE stream - + COUNT 50"),
    ],
    names: None,
};

#[async_trait]
impl Engine for Redis {
    fn info(&self) -> &'static EngineInfo {
        &INFO
    }

    fn rules(&self) -> &'static SqlRules {
        &UNKNOWN
    }

    fn commands(&self) -> Option<&'static dyn CommandLanguage> {
        Some(&commands::Commands)
    }

    /// The driver only runs commands from a list. `live_reading_commands_only_read` passes.
    fn read_only(&self) -> bool {
        true
    }

    fn monitor(&self) -> Option<&'static dyn Monitor> {
        Some(&monitor::Server)
    }

    fn maintenance(&self) -> Option<&'static dyn Maintenance> {
        Some(&maintenance::Tasks)
    }

    fn editor(&self) -> &'static EditorRules {
        &EDITOR
    }

    async fn connect(&self, context: ConnectContext<'_>) -> Result<Arc<dyn DatabaseDriver>> {
        let driver = RedisDriver::connect(
            context.config,
            context.password,
            context.ssh_secret,
            context.forward,
        )
        .await?;
        Ok(Arc::new(driver.with_query_logger(context.logger)))
    }

    fn stored_port(&self, scheme: &UriScheme, tls: bool, options: Option<&str>) -> Option<u16> {
        match Options::parse(options).map(|o| o.mode) {
            Ok(Mode::Sentinel { .. }) => Some(26379),
            _ => scheme.port_for(tls),
        }
    }

    fn uri_options(&self, url: &Url, database: &str, tunneled: bool) -> Result<Option<String>> {
        let options = Options::parse(url.query())?;
        options.validate(database, tunneled)?;
        Ok(options.query())
    }

    fn implied_ssl_mode(&self, url: &Url, scheme: &UriScheme) -> &'static str {
        match (scheme.tls, url.fragment()) {
            (true, Some("insecure")) => "no-verify",
            (true, _) => "require",
            (false, _) => "prefer",
        }
    }
}
