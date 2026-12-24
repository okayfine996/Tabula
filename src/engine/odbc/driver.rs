//! An ODBC session belongs to one worker for its whole lifetime. This keeps
//! synchronous driver calls, including SQLDisconnect, off the GPUI thread.
//! Only named DSNs are accepted. Driver paths/options belong to the system.
use std::{
    collections::BTreeSet,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use odbc_api::{Connection, ConnectionOptions, Cursor, DataType, ResultSetMetadata};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::{
    config::connection::{ConnectionConfig, DatabaseKind, validate_dsn},
    db::{
        Column, DatabaseDriver, PageQueryRequest, QueryResultSet, ServerInfo,
        schema::{ForeignKeySchema, TableColumn, TableSchema},
        sql_splitter,
        value::DbValue,
    },
    i18n::tr,
    state::RawQueryLogger,
};

mod catalog;
mod rows;
#[cfg(test)]
mod tests;

pub async fn sources() -> Result<Vec<(String, String)>> {
    tokio::task::spawn_blocking(|| {
        let mut sources = odbc_api::environment()?
            .data_sources()?
            .into_iter()
            .filter(|x| validate_dsn(&x.server_name).is_ok())
            .map(|x| (x.server_name, x.driver))
            .collect::<Vec<_>>();
        sources.sort();
        sources.dedup_by(|a, b| a.0 == b.0);
        Ok(sources)
    })
    .await?
}

struct Session {
    conn: Connection<'static>,
    name: String,
    schema: String,
    quote: Option<char>,
    read_only: bool,
}

type Operation = Box<dyn FnOnce(&Session) + Send>;
pub struct OdbcDriver {
    worker: mpsc::Sender<Operation>,
    dialect: DatabaseKind,
    epoch: Arc<AtomicU64>,
    logger: Option<RawQueryLogger>,
}
impl Session {
    fn open(config: ConnectionConfig, secret: Option<Zeroizing<String>>) -> Result<Self> {
        let dsn = config
            .database
            .as_deref()
            .context(tr("请选择 ODBC 数据源"))?;
        validate_dsn(dsn)?;
        ensure!(
            config.kind == DatabaseKind::Odbc && config.ssh_tunnel.is_none(),
            tr("请在系统数据源中配置 ODBC 的网络选项")
        );
        let user = config.username.as_deref().unwrap_or("");
        let pwd = secret.as_deref().map(String::as_str).unwrap_or("");
        ensure!(
            !pwd.contains('\0') && !user.contains('\0'),
            tr("用户名和密码中不能包含空字符")
        );
        let env = odbc_api::environment()?;
        let opts = ConnectionOptions {
            login_timeout_sec: Some(12),
            ..Default::default()
        };
        // SQLConnect takes the DSN, identity and password separately. Do not
        // construct a connection string from profile data or echo the driver
        // message on failure (some drivers include connection attributes).
        let conn = env.connect(dsn, user, pwd, opts).map_err(|_| {
            anyhow::anyhow!(tr("ODBC 连接失败，请检查 \
                                DSN、驱动架构、用户名与凭据。macOS 和 Linux 使用 \
                                unixODBC"))
        })?;
        drop(secret);
        let name = conn
            .database_management_system_name()
            .unwrap_or_else(|_| "ODBC".into());
        let quote = conn
            .identifier_quote_char()
            .ok()
            .flatten()
            .filter(|ch| matches!(ch, '"' | '`' | '['));
        let mut s = Self {
            conn,
            name,
            schema: config.schema.unwrap_or_default(),
            quote,
            read_only: config.read_only,
        };
        if s.schema.is_empty() {
            s.schema = s.default_schema(user);
        }
        Ok(s)
    }

    fn quote(&self, part: &str) -> Result<String> {
        ensure!(
            !part.is_empty() && !part.chars().any(char::is_control),
            tr("对象名称为空或包含控制字符")
        );
        if let Some(start) = self.quote {
            let end = if start == '[' { ']' } else { start };
            Ok(format!(
                "{}{}{}",
                start,
                part.replace(end, &format!("{end}{end}")),
                end
            ))
        } else {
            ensure!(
                part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                tr("此驱动未提供标识符引号，无法安全引用该名称")
            );
            Ok(part.to_owned())
        }
    }
    fn qualified(&self, table: &str) -> Result<String> {
        if self.schema.is_empty() {
            self.quote(table)
        } else {
            Ok(format!(
                "{}.{}",
                self.quote(&self.schema)?,
                self.quote(table)?
            ))
        }
    }
    fn parser(&self) -> DatabaseKind {
        let name = self.name.to_ascii_lowercase();
        if name.contains("postgres") {
            DatabaseKind::Postgres
        } else if name.contains("mariadb") {
            DatabaseKind::MariaDb
        } else if name.contains("mysql") {
            DatabaseKind::Mysql
        } else if name.contains("sql server") {
            DatabaseKind::SqlServer
        } else if name.contains("sqlite") {
            DatabaseKind::Sqlite
        } else {
            DatabaseKind::Odbc
        }
    }
}

struct Guard {
    epoch: Arc<AtomicU64>,
    at: u64,
}
impl Guard {
    fn check(&self) -> Result<()> {
        ensure!(
            self.epoch.load(Ordering::Relaxed) == self.at,
            tr("已停止读取 ODBC 结果")
        );
        Ok(())
    }
}

impl OdbcDriver {
    pub async fn connect(config: &ConnectionConfig, password: Option<&str>) -> Result<Self> {
        let profile = config.clone();
        let password = password.map(|p| Zeroizing::new(p.to_owned()));
        let (worker, receiver) = mpsc::channel::<Operation>();
        let (ready, connected) = oneshot::channel();
        std::thread::Builder::new()
            .name("tabula-odbc".into())
            .spawn(move || {
                let session = match Session::open(profile, password) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                if ready.send(Ok(session.parser())).is_err() {
                    return;
                }
                for action in receiver {
                    action(&session);
                }
            })?;
        let dialect = connected.await.context(tr("ODBC 驱动初始化失败"))??;
        Ok(Self {
            worker,
            dialect,
            epoch: Arc::default(),
            logger: None,
        })
    }
    pub fn with_query_logger(mut self, logger: RawQueryLogger) -> Self {
        self.logger = Some(logger);
        self
    }
    async fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&Session, Guard) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let guard = Guard {
            epoch: self.epoch.clone(),
            at: self.epoch.load(Ordering::Relaxed),
        };
        let (tx, rx) = oneshot::channel();
        self.worker
            .send(Box::new(move |s| {
                if !tx.is_closed() {
                    let _ = tx.send(guard.check().and_then(|_| job(s, guard)));
                }
            }))
            .map_err(|_| anyhow::anyhow!(tr("ODBC 会话已关闭")))?;
        rx.await.context(tr("ODBC 会话已中断，请重新连接"))?
    }
    pub async fn read_for_import(
        &self,
        table: &str,
        cancel: tokio_util::sync::CancellationToken,
    ) -> Result<crate::import::ImportData> {
        let table = table.to_owned();
        self.run(move |s, guard| {
            let sql = format!("SELECT * FROM {}", s.qualified(&table)?);
            let set = s.read(&sql, &guard, Some(&cancel), 0, None)?;
            Ok(crate::import::ImportData {
                columns: set.columns.into_iter().map(|c| c.name).collect(),
                rows: Arc::unwrap_or_clone(set.rows),
            })
        })
        .await
    }
}

#[async_trait]
impl DatabaseDriver for OdbcDriver {
    fn sql_dialect(&self) -> Option<&DatabaseKind> {
        Some(&self.dialect)
    }
    async fn ping(&self) -> Result<ServerInfo> {
        self.run(|s, _| {
            let name = s.conn.database_management_system_name()?;
            Ok(ServerInfo {
                version: format!("{name} · ODBC"),
            })
        })
        .await
    }
    async fn list_databases(&self) -> Result<Vec<String>> {
        Ok(vec![])
    }
    async fn current_schema(&self) -> Result<Option<String>> {
        self.run(|s, _| Ok((!s.schema.is_empty()).then(|| s.schema.clone())))
            .await
    }
    async fn list_schemas(&self) -> Result<Vec<String>> {
        self.run(|s, _| s.schemas()).await
    }
    async fn list_tables(&self, _: &str) -> Result<Vec<String>> {
        self.run(|s, _| s.objects(false)).await
    }
    async fn list_views(&self, _: &str) -> Result<Vec<String>> {
        self.run(|s, _| s.objects(true)).await
    }
    async fn describe_table(&self, _: &str, table: &str) -> Result<TableSchema> {
        let table = table.to_owned();
        self.run(move |s, _| s.describe(&table)).await
    }
    async fn execute_sql(&self, sql: &str) -> Result<Vec<QueryResultSet>> {
        let input = sql.to_owned();
        let logger = self.logger.clone();
        self.run(move |s, guard| {
            let kind = s.parser();
            let batch = sql_splitter::split_sql_with_kind(&input, Some(&kind));
            if s.read_only {
                ensure!(
                    !batch
                        .iter()
                        .any(|q| sql_splitter::is_write_statement_with_kind(q, Some(&kind))),
                    tr("当前 ODBC 连接为只读")
                );
            }
            let mut sets = vec![];
            for (i, q) in batch.iter().enumerate() {
                guard.check()?;
                let start = Instant::now();
                let result = s.read(q, &guard, None, 0, None);
                if let Some(log) = &logger {
                    log.record(
                        q,
                        start.elapsed().as_millis() as u64,
                        result.as_ref().map_or(0, QueryResultSet::reported_rows),
                        result.as_ref().err().map(ToString::to_string),
                    );
                }
                sets.push(crate::db::batch_step(result, i, batch.len())?);
            }
            Ok(sets)
        })
        .await
    }
    async fn execute_transaction(&self, _: &[String]) -> Result<u64> {
        anyhow::bail!(tr("通用 ODBC 连接不支持表格批量写入"))
    }
    fn supports_transactions(&self) -> bool {
        false
    }
    async fn query_page(&self, req: PageQueryRequest) -> Result<QueryResultSet> {
        self.run(move |s, guard| {
            let (sql, skip) = s.page(&req)?;
            s.read(&sql, &guard, None, skip, Some(req.limit as usize))
        })
        .await
    }
    async fn count_rows(&self, table: &str, filter: Option<&str>) -> Result<u64> {
        let name = table.to_owned();
        let filter = filter.map(str::to_owned);
        self.run(move |s, guard| {
            let sql = format!(
                "SELECT COUNT(*) FROM {}{}",
                s.qualified(&name)?,
                s.filter(filter.as_deref())?
            );
            Ok(s.read(&sql, &guard, None, 0, Some(1))?
                .rows
                .first()
                .and_then(|r| r.first())
                .context(tr("无法读取记录数"))?
                .display()
                .trim()
                .parse()?)
        })
        .await
    }
    async fn cancel_running_query(&self) -> Result<()> {
        self.epoch.fetch_add(1, Ordering::Relaxed);
        anyhow::bail!(tr("已请求停止接收 ODBC 结果，驱动可能仍在执行语句"))
    }
}
