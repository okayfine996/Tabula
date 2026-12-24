//! Microsoft SQL Server through TDS, with SQL logins.
//!
//! Scripts from the editor run as real batches in a session of their own, so temporary tables,
//! `SET` options and transactions persist between runs. Everything else uses a second session.
mod catalog;
pub(crate) use catalog::TYPE_SQL;
mod session;
#[cfg(test)]
mod tests;
mod values;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use secrecy::SecretString;
use session::{Active, Lane, Session, Settings};
use tiberius::{AuthMethod, Config, EncryptionLevel};

use crate::{
    config::connection::{ConnectionConfig, DatabaseKind},
    db::{
        DatabaseDriver, PageQueryRequest, QueryResultSet, ServerInfo, Transaction, batch_step,
        count_query_sql, ensure_staged_row_was_affected, explain, page_query_sql, quote_identifier,
        schema::TableSchema, sql_splitter, ssh_tunnel::SshTunnel, string_literal, value::DbValue,
    },
    i18n::tr,
    state::RawQueryLogger,
};

const KIND: DatabaseKind = DatabaseKind::SqlServer;
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A connection to one SQL Server database.
pub struct SqlServerDriver {
    settings: Arc<Settings>,
    editor: Session,
    browser: Session,
    logger: Option<RawQueryLogger>,
}

impl std::fmt::Debug for SqlServerDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlServerDriver")
            .field("database", &self.settings.database)
            .finish_non_exhaustive()
    }
}

fn tds_config(config: &ConnectionConfig, password: Option<&str>, database: &str) -> Result<Config> {
    ensure!(
        config.ssl_cert.is_some() == config.ssl_key.is_some(),
        tr("SQL Server 双向 TLS 需要同时指定客户端证书和私钥")
    );
    let mut tds = Config::new();
    tds.host(
        config
            .host
            .as_deref()
            .context(tr("请填写 SQL Server 主机名"))?,
    );
    tds.port(config.port.unwrap_or(1433));
    tds.database(database);
    tds.application_name("Tabula");
    tds.authentication(AuthMethod::sql_server(
        config
            .username
            .as_deref()
            .context(tr("请填写 SQL Server 用户名"))?,
        password.unwrap_or_default(),
    ));
    let mode = config.ssl_mode.to_ascii_lowercase();
    match mode.as_str() {
        "disable" | "disabled" => {
            ensure!(
                config.ssl_cert.is_none(),
                tr("SQL Server 客户端证书需要启用 TLS")
            );
            tds.encryption(EncryptionLevel::NotSupported);
        }
        "no-verify" | "insecure" => tds.trust_cert(),
        // This mode also accepts a server without TLS, so a failed check would protect nothing.
        "prefer" | "preferred" | "allow" => {
            tds.encryption(EncryptionLevel::On);
            if config.ssl_ca.is_none() {
                tds.trust_cert();
            }
        }
        // The remaining modes require TLS and verify the certificate and the host name.
        _ => {}
    }
    if let Some(ca) = &config.ssl_ca
        && !matches!(mode.as_str(), "no-verify" | "insecure")
    {
        tds.trust_cert_ca(ca);
    }
    if let (Some(cert), Some(key)) = (&config.ssl_cert, &config.ssl_key) {
        tds.client_identity(cert, key);
    }
    Ok(tds)
}

fn literal(value: &str) -> String {
    string_literal(&KIND, value)
}

fn quote(name: &str) -> String {
    quote_identifier(&KIND, name)
}

/// The catalog lists tables as `schema.table`.
fn split_name(name: &str) -> (&str, &str) {
    name.split_once('.').unwrap_or(("dbo", name))
}

fn text(row: &[DbValue], index: usize) -> String {
    optional(row, index).unwrap_or_default()
}

fn optional(row: &[DbValue], index: usize) -> Option<String> {
    row.get(index)
        .filter(|value| !matches!(value, DbValue::Null))
        .map(DbValue::display)
}

fn flag(row: &[DbValue], index: usize) -> bool {
    matches!(row.get(index), Some(DbValue::Bool(true)))
}

fn affected(sets: &[QueryResultSet]) -> u64 {
    sets.iter()
        .filter(|set| set.columns.is_empty())
        .fold(0, |total, set| total.saturating_add(set.affected_rows))
}

impl SqlServerDriver {
    /// Connects with a SQL login.
    ///
    /// # Errors
    /// Returns an error if the options are invalid or if the tunnel, TLS or login fails.
    pub async fn connect(
        config: &ConnectionConfig,
        password: Option<&str>,
        ssh_secret: Option<&SecretString>,
        forward: Option<SocketAddr>,
    ) -> Result<Self> {
        let database = config
            .database
            .clone()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| "master".into());
        let tds = tds_config(config, password, &database)?;
        let host = config
            .host
            .clone()
            .context(tr("请填写 SQL Server 主机名"))?;
        let port = config.port.unwrap_or(1433);
        let connect_timeout = config
            .connect_timeout_secs
            .map_or(DEFAULT_CONNECT_TIMEOUT, |seconds| {
                Duration::from_secs(seconds.into())
            });
        let tunnel = match &config.ssh_tunnel {
            Some(ssh) => Some(
                tokio::time::timeout(
                    connect_timeout,
                    SshTunnel::open(ssh, ssh_secret, &host, port),
                )
                .await
                .context(tr("SSH 隧道连接超时"))??,
            ),
            None => None,
        };
        let settings = Arc::new(Settings {
            tds,
            address: (host, port),
            database,
            init_sql: config.init_sql.clone().filter(|sql| !sql.trim().is_empty()),
            read_only: config.read_only,
            connect_timeout,
            forward,
            tunnel,
        });
        let driver = Self {
            editor: Session::new(settings.clone(), Lane::Editor),
            browser: Session::new(settings.clone(), Lane::Browser),
            settings,
            logger: None,
        };
        driver.browser.begin(None).await?;
        Ok(driver)
    }

    /// Records every statement in the query log.
    #[must_use]
    pub fn with_query_logger(mut self, logger: RawQueryLogger) -> Self {
        self.logger = Some(logger);
        self
    }

    /// Runs one query in `database`, or in the configured one if it is empty.
    async fn rows(&self, database: &str, sql: &str) -> Result<QueryResultSet> {
        let mut session = self.browser.begin(self.logger.clone()).await?;
        session.use_database(database).await?;
        session
            .run(sql)
            .await?
            .into_iter()
            .find(|set| !set.columns.is_empty())
            .context(tr("SQL Server 查询没有返回结果"))
    }

    async fn names(&self, database: &str, sql: &str) -> Result<Vec<String>> {
        let set = self.rows(database, sql).await?;
        Ok(set.rows.iter().map(|row| text(row, 0)).collect())
    }

    async fn script(&self, session: &mut Active<'_>, sql: &str) -> Result<Vec<QueryResultSet>> {
        let statements = sql_splitter::split_sql_with_kind(sql, Some(&KIND));
        let mut results = Vec::with_capacity(statements.len());
        for (index, statement) in statements.iter().enumerate() {
            let result = if self.settings.read_only
                && sql_splitter::is_write_statement_with_kind(statement, Some(&KIND))
            {
                Err(anyhow::anyhow!(tr("当前 SQL Server 连接为只读")))
            } else {
                session.run(statement).await
            };
            results.extend(batch_step(result, index, statements.len())?);
        }
        Ok(results)
    }

    /// Shows a plan. The server requires that each `SET` is a batch of its own.
    async fn plan(&self, sql: &str, option: &str) -> Result<Vec<QueryResultSet>> {
        let mut session = self.editor.begin(self.logger.clone()).await?;
        session.run(&format!("SET {option} ON")).await?;
        let result = session.run(sql).await;
        // Without this, later statements would return plans instead of running.
        session.uninterrupted();
        if let Err(error) = session.run(&format!("SET {option} OFF")).await {
            session.disconnect();
            return Err(error.context(tr("无法关闭执行计划模式，已断开 SQL Server 编辑器会话")));
        }
        result
    }
}

async fn apply(session: &mut Active<'_>, statements: &[String]) -> Result<u64> {
    let mut total = 0_u64;
    for (index, sql) in statements.iter().enumerate() {
        let rows = async {
            let rows = affected(&session.run(sql).await?);
            ensure_staged_row_was_affected(sql, rows)?;
            anyhow::Ok(rows)
        }
        .await
        .with_context(|| format!("IMPORT_ROW_INDEX={index}"))?;
        total = total.saturating_add(rows);
    }
    Ok(total)
}

#[async_trait]
impl DatabaseDriver for SqlServerDriver {
    async fn ping(&self) -> Result<ServerInfo> {
        let set = self.rows("", "SELECT @@VERSION").await?;
        self.editor.keep_alive().await;
        Ok(ServerInfo {
            version: set.rows.first().map(|row| text(row, 0)).unwrap_or_default(),
        })
    }

    async fn list_databases(&self) -> Result<Vec<String>> {
        self.names(
            "",
            "SELECT name FROM sys.databases WHERE state = 0 AND HAS_DBACCESS(name) = 1 ORDER BY \
             name",
        )
        .await
    }

    async fn list_schemas(&self) -> Result<Vec<String>> {
        // Leave out the schemas of the fixed database roles.
        self.names(
            "",
            "SELECT name FROM sys.schemas WHERE schema_id < 16384 ORDER BY name",
        )
        .await
    }

    async fn current_schema(&self) -> Result<Option<String>> {
        let set = self.rows("", "SELECT SCHEMA_NAME()").await?;
        Ok(set.rows.first().and_then(|row| optional(row, 0)))
    }

    async fn list_tables(&self, database: &str) -> Result<Vec<String>> {
        self.names(
            database,
            "SELECT s.name + N'.' + t.name FROM sys.tables t JOIN sys.schemas s ON s.schema_id = \
             t.schema_id WHERE t.is_ms_shipped = 0 ORDER BY s.name, t.name",
        )
        .await
    }

    async fn list_views(&self, database: &str) -> Result<Vec<String>> {
        self.names(
            database,
            "SELECT s.name + N'.' + v.name FROM sys.views v JOIN sys.schemas s ON s.schema_id = \
             v.schema_id WHERE v.is_ms_shipped = 0 ORDER BY s.name, v.name",
        )
        .await
    }

    async fn list_indexes(&self, database: &str) -> Result<Vec<String>> {
        self.names(
            database,
            "SELECT s.name + N'.' + t.name + N'.' + i.name FROM sys.indexes i JOIN sys.tables t \
             ON t.object_id = i.object_id JOIN sys.schemas s ON s.schema_id = t.schema_id WHERE \
             i.name IS NOT NULL AND t.is_ms_shipped = 0 ORDER BY s.name, t.name, i.name",
        )
        .await
    }

    async fn list_functions(&self, database: &str) -> Result<Vec<String>> {
        self.names(
            database,
            "SELECT s.name + N'.' + o.name FROM sys.objects o JOIN sys.schemas s ON s.schema_id = \
             o.schema_id WHERE o.type IN ('FN', 'IF', 'TF', 'FS', 'FT') AND o.is_ms_shipped = 0 \
             ORDER BY s.name, o.name",
        )
        .await
    }

    async fn describe_view(&self, database: &str, view: &str) -> Result<String> {
        let (schema, name) = split_name(view);
        let set = self
            .rows(
                database,
                &format!(
                    "SELECT m.definition FROM sys.sql_modules m JOIN sys.views v ON v.object_id = \
                     m.object_id WHERE SCHEMA_NAME(v.schema_id) = {} AND v.name = {}",
                    literal(schema),
                    literal(name)
                ),
            )
            .await?;
        set.rows
            .first()
            .and_then(|row| optional(row, 0))
            .context(tr("无法读取视图定义，它可能已加密，或当前账号无权查看"))
    }

    async fn describe_table(&self, database: &str, table: &str) -> Result<TableSchema> {
        Ok(self.table(database, table).await?.schema())
    }

    async fn describe_for_dump(
        &self,
        namespace: &str,
        table: &str,
        _include_data: bool,
    ) -> Result<(TableSchema, Vec<String>)> {
        Ok(self.table(namespace, table).await?.for_dump())
    }

    fn editor_transaction(&self) -> Transaction {
        self.editor.transaction()
    }

    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        let mut session = self.editor.begin(self.logger.clone()).await?;
        self.script(&mut session, sql).await
    }

    async fn execute_object_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        let mut session = self.browser.begin(self.logger.clone()).await?;
        session.use_database("").await?;
        self.script(&mut session, sql).await
    }

    async fn explain_query(
        &self,
        kind: &DatabaseKind,
        sql: &str,
        analyze: bool,
    ) -> Result<Vec<QueryResultSet>> {
        // Checks that this is one statement that is safe to run in this mode.
        explain::explain_sql(kind, sql, analyze)?;
        let statements = sql_splitter::split_sql_with_kind(sql, Some(&KIND));
        let statement = statements.first().context(tr("请输入 SQL 语句"))?;
        let option = if analyze {
            "STATISTICS XML"
        } else {
            "SHOWPLAN_XML"
        };
        self.plan(statement, option).await
    }

    async fn execute_transaction(&self, statements: &[String]) -> Result<u64> {
        ensure!(!self.settings.read_only, tr("当前 SQL Server 连接为只读"));
        let mut session = self.browser.begin(self.logger.clone()).await?;
        session.use_database("").await?;
        session.run("BEGIN TRANSACTION").await?;
        let error = match apply(&mut session, statements).await {
            Ok(rows) => {
                session
                    .run("COMMIT TRANSACTION")
                    .await
                    .context(tr("提交事务失败，请刷新后确认数据"))?;
                return Ok(rows);
            }
            Err(error) => error,
        };
        session.uninterrupted();
        if let Err(rollback) = session.run("IF @@TRANCOUNT > 0 ROLLBACK TRANSACTION").await {
            tracing::warn!(error = %rollback, "SQL Server rollback failed");
        }
        // A rollback does not undo options such as IDENTITY_INSERT.
        session.disconnect();
        Err(error)
    }

    async fn query_page(&self, request: PageQueryRequest) -> Result<QueryResultSet> {
        self.rows("", &page_query_sql(&KIND, &request)).await
    }

    async fn count_rows(&self, table: &str, where_clause: Option<&str>) -> Result<u64> {
        let set = self
            .rows("", &count_query_sql(&KIND, table, where_clause))
            .await?;
        first_count(&set).context(tr("无法读取 SQL Server 行数"))
    }

    async fn estimate_rows(&self, table: &str) -> Result<Option<u64>> {
        let (schema, name) = split_name(table);
        let set = self
            .rows(
                "",
                &format!(
                    "SELECT SUM(p.rows) FROM sys.partitions p JOIN sys.tables t ON t.object_id = \
                     p.object_id WHERE p.index_id IN (0, 1) AND SCHEMA_NAME(t.schema_id) = {} AND \
                     t.name = {}",
                    literal(schema),
                    literal(name)
                ),
            )
            .await?;
        Ok(first_count(&set))
    }

    async fn cancel_running_query(&self) -> Result<()> {
        tokio::join!(self.editor.cancel(), self.browser.cancel());
        Ok(())
    }
}

fn first_count(set: &QueryResultSet) -> Option<u64> {
    match set.rows.first()?.first()? {
        DbValue::Int(count) => u64::try_from(*count).ok(),
        _ => None,
    }
}
