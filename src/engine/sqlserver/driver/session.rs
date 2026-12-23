//! Sessions of one SQL Server connection.
//!
//! The editor keeps its own session, because temporary tables, `SET` options and transactions
//! live there. The object browser and the data grid use another one.
use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use parking_lot::Mutex;
use tiberius::{BatchItem, Client, Config, error::Error as TdsError};
use tokio::{net::TcpStream, sync::MutexGuard};
use tokio_util::{
    compat::{Compat, TokioAsyncWriteCompatExt},
    sync::CancellationToken,
};

use super::{KIND, values};
use crate::{
    db::{
        Column, QueryResultSet, Transaction, quote_identifier, sql_splitter, ssh_tunnel::SshTunnel,
        value::DbValue,
    },
    i18n::{tf, tr},
    state::RawQueryLogger,
};

type TdsClient = Client<Compat<TcpStream>>;

/// Options that indexed views, computed columns and `yyyy-mm-dd` literals depend on. The server
/// and the login's language can have other defaults.
const SESSION_OPTIONS: &str = "SET ANSI_NULLS, ANSI_PADDING, ANSI_WARNINGS, ARITHABORT, \
                               CONCAT_NULL_YIELDS_NULL, QUOTED_IDENTIFIER ON; SET \
                               NUMERIC_ROUNDABORT OFF; SET TEXTSIZE 2147483647; SET DATEFORMAT ymd";
/// How long the browser session waits for rows that another transaction has locked.
const LOCK_TIMEOUT_MS: u32 = 10_000;
const LOCK_TIMEOUT_ERROR: u32 = 1222;
/// How long the server may take to acknowledge a cancelled statement.
const CANCEL_GRACE: Duration = Duration::from_secs(5);
const MAX_ROWS: usize = 250_000;
const MAX_CELLS: usize = 8_000_000;
const MAX_MESSAGES: usize = 10_000;
/// Reports of the login, `USE` and `SET LANGUAGE`.
const ROUTINE_MESSAGES: [u32; 3] = [5701, 5702, 5703];

/// An error that the server reported for a statement.
#[derive(Debug, Clone)]
struct ServerError {
    code: u32,
    line: u32,
    procedure: String,
    message: String,
}

impl std::error::Error for ServerError {}

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe())
    }
}

impl ServerError {
    fn describe(&self) -> String {
        let Self {
            code,
            line,
            procedure,
            message,
            ..
        } = self;
        if procedure.is_empty() {
            tf!(
                "{message}（错误 {code}，第 {line} 行）",
                "{message} (error {code}, line {line})"
            )
        } else {
            tf!(
                "{message}（错误 {code}，{procedure} 第 {line} 行）",
                "{message} (error {code}, {procedure}, line {line})"
            )
        }
    }
}

/// Whether the session can no longer be used after `error`.
fn is_fatal(error: &TdsError) -> bool {
    match error {
        TdsError::Server(error) => error.class() >= 20,
        TdsError::Io { .. }
        | TdsError::Protocol(_)
        | TdsError::Encoding(_)
        | TdsError::Conversion(_)
        | TdsError::Utf8
        | TdsError::Utf16
        | TdsError::ParseInt(_)
        | TdsError::Tls(_)
        | TdsError::Routing { .. }
        | TdsError::BulkInput(_) => true,
    }
}

fn explain(error: TdsError) -> anyhow::Error {
    match error {
        TdsError::Server(error) => {
            let error = ServerError {
                code: error.code(),
                line: error.line(),
                procedure: error.procedure().to_owned(),
                message: error.message().trim().to_owned(),
            };
            if error.code == LOCK_TIMEOUT_ERROR {
                return anyhow::Error::new(error)
                    .context(tr("数据被其他事务锁定，请稍后重试或先结束该事务"));
            }
            error.into()
        }
        other => other.into(),
    }
}

pub(super) struct Settings {
    pub(super) tds: Config,
    pub(super) address: (String, u16),
    pub(super) database: String,
    pub(super) init_sql: Option<String>,
    pub(super) read_only: bool,
    pub(super) connect_timeout: Duration,
    pub(super) forward: Option<SocketAddr>,
    pub(super) tunnel: Option<SshTunnel>,
}

impl Settings {
    async fn open(&self, lane: Lane) -> Result<TdsClient> {
        let connecting = async {
            let local = self
                .forward
                .or_else(|| self.tunnel.as_ref().map(SshTunnel::local_addr));
            let tcp = match local {
                Some(address) => TcpStream::connect(address).await,
                None => TcpStream::connect((self.address.0.as_str(), self.address.1)).await,
            }
            .context(tr("SQL Server 连接失败"))?;
            tcp.set_nodelay(true)?;
            Client::connect(self.tds.clone(), tcp.compat_write())
                .await
                .map_err(|error| {
                    let untrusted = !matches!(error, TdsError::Server(_))
                        && error.to_string().contains("invalid peer certificate");
                    let error = explain(error);
                    if untrusted {
                        error
                            .context(tr("SQL Server 证书未通过验证，请指定 CA \
                                         证书，或选择跳过验证的 TLS 模式"))
                    } else {
                        error.context(tr("SQL Server 连接失败"))
                    }
                })
        };
        let mut client = tokio::time::timeout(self.connect_timeout, connecting)
            .await
            .context(tr("SQL Server 连接超时"))??;
        read(&mut client, SESSION_OPTIONS).await?;
        if let Some(sql) = &self.init_sql {
            for statement in sql_splitter::split_sql_with_kind(sql, Some(&KIND)) {
                read(&mut client, &statement)
                    .await
                    .map_err(anyhow::Error::from)
                    .context(tr("初始化 SQL 执行失败"))?;
            }
        }
        if lane == Lane::Browser {
            // The grid writes dates in this format, whatever language the initial SQL chose.
            let sql = format!("SET DATEFORMAT ymd; SET LOCK_TIMEOUT {LOCK_TIMEOUT_MS}");
            read(&mut client, &sql).await?;
        }
        Ok(client)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    Editor,
    Browser,
}

#[derive(Default)]
struct Slot {
    client: Option<TdsClient>,
    /// The database of the session, if this driver changed it.
    database: Option<String>,
    /// A statement was abandoned before its results were read.
    unfinished: bool,
}

/// A session that opens on first use and reopens after the connection broke.
pub(super) struct Session {
    settings: Arc<Settings>,
    lane: Lane,
    slot: tokio::sync::Mutex<Slot>,
    running: Mutex<Option<CancellationToken>>,
    transaction: Mutex<Transaction>,
}

impl Session {
    pub(super) fn new(settings: Arc<Settings>, lane: Lane) -> Self {
        Self {
            settings,
            lane,
            slot: tokio::sync::Mutex::default(),
            running: Mutex::default(),
            transaction: Mutex::default(),
        }
    }

    pub(super) fn transaction(&self) -> Transaction {
        *self.transaction.lock()
    }

    /// Waits for the session and makes sure that it is ready for a statement.
    pub(super) async fn begin(&self, logger: Option<RawQueryLogger>) -> Result<Active<'_>> {
        let slot = self.slot.lock().await;
        let mut active = Active::new(self, slot, logger);
        ensure!(
            !active.recover().await,
            tr("连接已断开，未提交的事务已丢失")
        );
        if active.slot.client.is_none() {
            *active.slot = Slot {
                client: Some(self.settings.open(self.lane).await?),
                ..Slot::default()
            };
        }
        Ok(active)
    }

    /// Runs `sql` only if the session is open and idle.
    pub(super) async fn keep_alive(&self) {
        if let Ok(slot) = self.slot.try_lock()
            && slot.client.is_some()
            && !slot.unfinished
        {
            let mut active = Active::new(self, slot, None);
            if let Err(error) = active.run("SELECT 1").await {
                tracing::debug!(%error, "SQL Server keep-alive failed");
            }
        }
    }

    /// Stops the statement that is running, or one whose caller has gone away.
    pub(super) async fn cancel(&self) {
        if let Some(token) = self.running.lock().as_ref() {
            token.cancel();
        }
        let waiting = async {
            let mut slot = self.slot.lock().await;
            slot.recover(self).await;
        };
        if tokio::time::timeout(CANCEL_GRACE * 2, waiting)
            .await
            .is_err()
        {
            tracing::warn!("SQL Server session is still busy after a cancellation");
        }
    }
}

/// Exclusive use of a session.
pub(super) struct Active<'a> {
    session: &'a Session,
    slot: MutexGuard<'a, Slot>,
    logger: Option<RawQueryLogger>,
    token: CancellationToken,
}

impl Drop for Active<'_> {
    fn drop(&mut self) {
        *self.session.running.lock() = None;
    }
}

impl Slot {
    /// Ends an abandoned statement. The session survives if the server acknowledges in time.
    /// Returns whether a transaction was lost.
    async fn recover(&mut self, session: &Session) -> bool {
        if !self.unfinished {
            return false;
        }
        let ended = match self.client.as_mut() {
            Some(client) => tokio::time::timeout(CANCEL_GRACE, client.cancel())
                .await
                .is_ok_and(|result| result.is_ok()),
            None => false,
        };
        self.unfinished = false;
        if !ended {
            self.client = None;
        }
        self.observe(session)
    }

    /// Records whether the server has an open transaction. Returns whether one was lost.
    fn observe(&self, session: &Session) -> bool {
        let open = self.client.as_ref().is_some_and(TdsClient::in_transaction);
        let state = if open {
            Transaction::Open
        } else {
            Transaction::Idle
        };
        let before = std::mem::replace(&mut *session.transaction.lock(), state);
        before.is_open() && self.client.is_none()
    }
}

impl<'a> Active<'a> {
    fn new(
        session: &'a Session,
        slot: MutexGuard<'a, Slot>,
        logger: Option<RawQueryLogger>,
    ) -> Self {
        let token = CancellationToken::new();
        *session.running.lock() = Some(token.clone());
        Self {
            session,
            slot,
            logger,
            token,
        }
    }

    async fn recover(&mut self) -> bool {
        self.slot.recover(self.session).await
    }

    fn observe(&self) -> bool {
        self.slot.observe(self.session)
    }

    /// Lets cleanup statements run after the user cancelled this operation.
    pub(super) fn uninterrupted(&mut self) {
        self.token = CancellationToken::new();
    }

    /// Drops the connection. The next statement opens a new one.
    pub(super) fn disconnect(&mut self) {
        self.slot.client = None;
        self.observe();
    }

    /// Switches the session to `database`, or to the configured one if it is empty.
    pub(super) async fn use_database(&mut self, database: &str) -> Result<()> {
        let database = if database.is_empty() {
            self.session.settings.database.clone()
        } else {
            database.to_owned()
        };
        let current = self
            .slot
            .database
            .as_ref()
            .unwrap_or(&self.session.settings.database);
        if *current == database {
            return Ok(());
        }
        self.run(&format!("USE {}", quote_identifier(&KIND, &database)))
            .await?;
        self.slot.database = Some(database);
        Ok(())
    }

    /// Runs one batch and returns a result for every result set and row count.
    pub(super) async fn run(&mut self, sql: &str) -> Result<Vec<QueryResultSet>> {
        ensure!(!sql.contains('\0'), tr("SQL 不能包含空字符"));
        let sql = terminated(sql);
        let started = Instant::now();
        let result = self.exchange(&sql).await;
        if let Some(logger) = &self.logger {
            logger.record(
                &sql,
                u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                result.as_ref().map_or(0, |sets| {
                    sets.iter().map(QueryResultSet::reported_rows).sum()
                }),
                result.as_ref().err().map(ToString::to_string),
            );
        }
        result
    }

    async fn exchange(&mut self, sql: &str) -> Result<Vec<QueryResultSet>> {
        ensure!(!self.token.is_cancelled(), tr("查询已取消"));
        let token = self.token.clone();
        self.slot.unfinished = true;
        let client = self
            .slot
            .client
            .as_mut()
            .context(tr("SQL Server 会话已断开"))?;
        let outcome = tokio::select! {
            biased;
            outcome = read(client, sql) => Some(outcome),
            () = token.cancelled() => None,
        };
        let mut lost = false;
        let error = match outcome {
            Some(Ok(sets)) => {
                self.slot.unfinished = false;
                self.observe();
                return Ok(sets);
            }
            None => {
                lost = self.recover().await;
                anyhow!(tr("查询已取消"))
            }
            Some(Err(Failure::Refused(error))) => {
                lost = self.recover().await;
                error
            }
            Some(Err(Failure::Tds(error))) => {
                self.slot.unfinished = false;
                if is_fatal(&error) {
                    self.slot.client = None;
                    explain(error).context(tr("与 SQL Server 的连接已断开，下次操作会重新连接"))
                } else {
                    explain(error)
                }
            }
        };
        lost |= self.observe();
        Err(if lost {
            error.context(tr("连接已断开，未提交的事务已丢失"))
        } else {
            error
        })
    }
}

/// `MERGE` is the only statement that must end with a semicolon. Splitting a script removes it.
fn terminated(sql: &str) -> std::borrow::Cow<'_, str> {
    let words = sql_splitter::top_level_words_with_kind(sql, &KIND);
    let program = matches!(words.first().map(String::as_str), Some("CREATE" | "ALTER"));
    if !program && words.iter().any(|word| word == "MERGE") && !sql.trim_end().ends_with(';') {
        // The statement may end in a line comment.
        format!("{sql}\n;").into()
    } else {
        sql.into()
    }
}

enum Failure {
    Tds(TdsError),
    /// The result is too large. The server is still sending it.
    Refused(anyhow::Error),
}

impl From<TdsError> for Failure {
    fn from(error: TdsError) -> Self {
        Self::Tds(error)
    }
}

impl From<Failure> for anyhow::Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Tds(error) => explain(error),
            Failure::Refused(error) => error,
        }
    }
}

type OpenSet = Option<(Vec<Column>, Vec<Vec<DbValue>>)>;

/// Ends the result set that is being read. Returns whether there was one.
fn finish(open: &mut OpenSet, sets: &mut Vec<QueryResultSet>) -> bool {
    let Some((columns, rows)) = open.take() else {
        return false;
    };
    sets.push(QueryResultSet {
        columns,
        rows: Arc::new(rows),
        affected_rows: 0,
    });
    true
}

fn empty(affected_rows: u64) -> QueryResultSet {
    QueryResultSet {
        columns: Vec::new(),
        rows: Arc::default(),
        affected_rows,
    }
}

async fn read(client: &mut TdsClient, sql: &str) -> Result<Vec<QueryResultSet>, Failure> {
    let mut stream = client.batch(sql).await?;
    let mut sets = Vec::new();
    let mut open = None;
    let mut messages = Vec::new();
    // Counts from inside procedures and triggers. Only a call has no count of its own.
    let mut nested = None;
    let mut cells = 0_usize;
    while let Some(item) = stream.next().await? {
        match item {
            BatchItem::Columns(columns) => {
                finish(&mut open, &mut sets);
                let columns = columns
                    .into_iter()
                    .map(|column| Column {
                        name: column.name().to_owned(),
                    })
                    .collect();
                open = Some((columns, Vec::new()));
            }
            BatchItem::Row(row) => {
                if let Some((_, rows)) = &mut open {
                    cells += row.len();
                    if rows.len() >= MAX_ROWS || cells > MAX_CELLS {
                        return Err(Failure::Refused(anyhow!(tr(
                            "结果超过 25 万行或 800 万单元格，请分批查询"
                        ))));
                    }
                    rows.push(row.into_iter().map(values::cell).collect());
                }
            }
            BatchItem::Done {
                rows,
                nested: inner,
            } => {
                if finish(&mut open, &mut sets) {
                    continue;
                }
                match rows {
                    Some(rows) if inner => {
                        nested = Some(nested.unwrap_or(0_u64).saturating_add(rows));
                    }
                    Some(rows) => sets.push(empty(rows)),
                    None => {}
                }
            }
            BatchItem::Message { number, text }
                if !ROUTINE_MESSAGES.contains(&number) && messages.len() < MAX_MESSAGES =>
            {
                messages.push(vec![DbValue::Text(text)]);
            }
            _ => {}
        }
    }
    finish(&mut open, &mut sets);
    if sets.is_empty() && messages.is_empty() {
        sets.push(empty(nested.unwrap_or_default()));
    }
    if !messages.is_empty() {
        sets.push(QueryResultSet {
            columns: vec![Column {
                name: tr("消息").into(),
            }],
            rows: Arc::new(messages),
            affected_rows: 0,
        });
    }
    Ok(sets)
}
