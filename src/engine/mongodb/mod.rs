//! MongoDB.
mod commands;
pub mod driver;
mod explain;
mod maintenance;
mod monitor;
mod reading;

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use url::Url;

use crate::{
    db::DatabaseDriver,
    engine::{
        CommandLanguage, ConnectContext, DataModel, EditorRules, Engine, EngineInfo, Explain,
        FormKind, Maintenance, Monitor, Namespace, SqlRules, Transport, UNKNOWN, UriScheme,
        mongodb::driver::MongoDriver,
    },
};

static INFO: EngineInfo = EngineInfo {
    name: "MongoDB",
    schemes: &[
        UriScheme::new("mongodb").storing(27017, 27017),
        UriScheme::tls("mongodb+srv").storing(27017, 27017),
    ],
    port: Some(27017),
    transport: Transport::Tcp,
    model: DataModel::Document,
    form: FormKind::Mongo,
    namespace: Namespace::Database("test"),
    database_label: "test",
    keeps_uri_options: true,
    options: &[],
    limits_queries: false,
    negotiates_tls: false,
    transactional_ddl: false,
    editor_transactions: false,
    default_schema: None,
};

pub struct MongoDb;

static EDITOR: EditorRules = EditorRules {
    language: "json",
    quoted_names: false,
    highlights: &[],
    keywords: &[],
    functions: &[],
    snippets: &[
        (
            "mongosh · 分页与排序",
            "db.getCollection('collection').find({})\n  .sort({ _id: -1 }).skip(0).limit(50);",
        ),
        (
            "mongosh · 匹配与分组",
            "db.collection.aggregate([\n  { $match: {} },\n  { $group: { _id: '$status', n: { \
             $sum: 1 } } },\n  { $sort: { n: -1 } }\n]);",
        ),
        (
            "集合查询 find",
            r#"{"find": "collection", "filter": {}, "limit": 50}"#,
        ),
        (
            "聚合分组 aggregate",
            r#"{"aggregate": "collection", "pipeline": [{"$match": {}}, {"$group": {"_id": "$status", "count": {"$sum": 1}}}], "cursor": {}}"#,
        ),
        ("统计文档 count", r#"{"count": "collection", "query": {}}"#),
    ],
    names: None,
};

#[async_trait]
impl Engine for MongoDb {
    fn info(&self) -> &'static EngineInfo {
        &INFO
    }

    fn rules(&self) -> &'static SqlRules {
        &UNKNOWN
    }

    fn commands(&self) -> Option<&'static dyn CommandLanguage> {
        Some(&commands::Commands)
    }

    fn explain(&self) -> Option<&'static dyn Explain> {
        Some(&explain::Plan)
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
        let driver = MongoDriver::connect(
            context.config,
            context.password,
            context.ssh_secret,
            context.forward,
        )
        .await?;
        Ok(Arc::new(driver.with_query_logger(context.logger)))
    }

    fn implied_ssl_mode(&self, url: &Url, scheme: &UriScheme) -> &'static str {
        let insecure = url.query_pairs().any(|(key, value)| {
            key.eq_ignore_ascii_case("tlsInsecure") && value.eq_ignore_ascii_case("true")
        });
        let tls = scheme.tls
            || url.query_pairs().any(|(key, value)| match key.as_ref() {
                "tls" | "tlsInsecure" => value == "true",
                "tlsCAFile" => true,
                _ => false,
            });
        match (insecure, tls) {
            (true, _) => "no-verify",
            (false, true) => "require",
            (false, false) => "prefer",
        }
    }
}
