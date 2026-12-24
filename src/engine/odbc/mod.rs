//! Data sources of the system through ODBC.
mod data;
mod design;
mod dialect;
pub mod driver;

use std::sync::Arc;

use anyhow::{Result, ensure};
use async_trait::async_trait;
use url::Url;

use crate::{
    config::connection::validate_dsn,
    db::DatabaseDriver,
    engine::{
        ConnectContext, DataModel, Engine, EngineInfo, FormKind, Namespace, SqlRules, TableData,
        TableDesign, Transport, UriScheme, odbc::driver::OdbcDriver,
    },
    i18n::tr,
};

static INFO: EngineInfo = EngineInfo {
    name: "ODBC",
    schemes: &[UriScheme::new("odbc")],
    port: None,
    transport: Transport::Dsn,
    model: DataModel::Bridge,
    form: FormKind::Dsn,
    namespace: Namespace::Schema { switchable: true },
    database_label: "DSN",
    keeps_uri_options: false,
    options: &[],
    limits_queries: false,
    negotiates_tls: false,
    transactional_ddl: false,
    editor_transactions: false,
    default_schema: None,
};

pub struct Odbc;

#[async_trait]
impl Engine for Odbc {
    fn info(&self) -> &'static EngineInfo {
        &INFO
    }

    fn rules(&self) -> &'static SqlRules {
        &dialect::RULES
    }

    fn data(&self) -> Option<&'static dyn TableData> {
        Some(&data::Data)
    }

    fn design(&self) -> Option<&'static dyn TableDesign> {
        Some(&design::Design)
    }

    async fn connect(&self, context: ConnectContext<'_>) -> Result<Arc<dyn DatabaseDriver>> {
        let driver = OdbcDriver::connect(context.config, context.password).await?;
        Ok(Arc::new(driver.with_query_logger(context.logger)))
    }

    /// The system configures the network of a data source, so an address can only name it.
    fn uri_options(&self, url: &Url, database: &str, _tunneled: bool) -> Result<Option<String>> {
        ensure!(
            matches!(url.host_str(), None | Some("localhost"))
                && url.port().is_none()
                && url.fragment().is_none()
                && url.query_pairs().all(|(key, _)| key == "schema"),
            tr(
                "ODBC 请使用 odbc://用户名@localhost/数据源名?schema=模式，主机和 TLS 在系统 DSN \
                 中配置"
            )
        );
        validate_dsn(database)?;
        Ok(None)
    }
}
