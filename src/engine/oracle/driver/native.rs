//! Native Oracle sessions through Oracle's pure-Rust driver.
//!
//! The driver blocks, so each session belongs to one thread for its whole lifetime. The SQL editor
//! and the object browser use separate sessions: a long query does not block the browser, and
//! saving table edits does not commit an open editor transaction.
//!
//! The driver has no call to interrupt a statement. Cancelling opens a second connection and runs
//! `ALTER SYSTEM CANCEL SQL` (Oracle Database SQL Language Reference, 18c and later). If the
//! account may not do that, the session is abandoned: its thread rolls back when the statement
//! returns.
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use oracledb::{Config, Connection, DB_TYPE_NUMBER, DB_TYPE_VARCHAR, ErrorKind, ToDbValue};
use parking_lot::Mutex;
use tempfile::TempDir;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::values;
use crate::{
    db::{
        Column, QueryResultSet, Transaction, batch_step, ensure_staged_row_was_affected,
        quote_identifier,
        sql_splitter::{self, top_level_words},
        value::DbValue,
    },
    i18n::{tf, tr},
    state::RawQueryLogger,
};

const MAX_ROWS: usize = 250_000;
const MAX_CELLS: usize = 8_000_000;
const MAX_OUTPUT_LINES: usize = 10_000;
const CANCEL_GRACE: Duration = Duration::from_secs(5);
const KIND: crate::config::connection::DatabaseKind =
    crate::config::connection::DatabaseKind::Oracle;

/// Text entered in a cell is converted with these formats, whatever the server default is.
const SESSION_FORMATS: &str = "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD HH24:MI:SS' \
                               NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF' \
                               NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM' \
                               NLS_NUMERIC_CHARACTERS = '.,'";

/// Everything needed to open another session with the same identity.
pub(super) struct Settings {
    pub config: Config,
    pub schema: Option<String>,
    pub init_sql: Option<String>,
    pub query_timeout: Option<Duration>,
    pub read_only: bool,
    /// Holds a generated wallet. It must outlive every connection attempt.
    pub wallet: Option<TempDir>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    Editor,
    Browser,
}

type Operation = Box<dyn FnOnce(&Connection) + Send>;

struct Session {
    worker: mpsc::Sender<Operation>,
    id: usize,
    serial: usize,
    instance: usize,
    pending: Arc<AtomicUsize>,
    lost: CancellationToken,
}

/// Counts an operation as pending until its session has finished it.
struct Pending(Arc<AtomicUsize>);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Clone)]
struct Guard {
    lost: CancellationToken,
}

impl Guard {
    fn check(&self) -> Result<()> {
        ensure!(!self.lost.is_cancelled(), tr("Oracle 会话已断开"));
        Ok(())
    }
}

pub(super) struct Native {
    settings: Arc<Settings>,
    editor: tokio::sync::Mutex<Option<Arc<Session>>>,
    browser: tokio::sync::Mutex<Option<Arc<Session>>>,
    transaction: Arc<Mutex<Transaction>>,
}

impl Native {
    pub(super) async fn connect(settings: Settings) -> Result<Self> {
        let native = Self {
            settings: Arc::new(settings),
            editor: tokio::sync::Mutex::default(),
            browser: tokio::sync::Mutex::default(),
            transaction: Arc::default(),
        };
        native.session(Lane::Browser).await?;
        Ok(native)
    }

    pub(super) fn transaction(&self) -> Transaction {
        *self.transaction.lock()
    }

    fn slot(&self, lane: Lane) -> &tokio::sync::Mutex<Option<Arc<Session>>> {
        match lane {
            Lane::Editor => &self.editor,
            Lane::Browser => &self.browser,
        }
    }

    async fn session(&self, lane: Lane) -> Result<Arc<Session>> {
        let mut slot = self.slot(lane).lock().await;
        if let Some(session) = slot.as_ref().filter(|s| !s.lost.is_cancelled()) {
            return Ok(session.clone());
        }
        let session = Arc::new(Session::open(self.settings.clone(), lane).await?);
        *slot = Some(session.clone());
        Ok(session)
    }

    async fn run<T: Send + 'static>(
        &self,
        lane: Lane,
        job: impl FnOnce(&Connection, &Guard) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let session = self.session(lane).await?;
        session.pending.fetch_add(1, Ordering::SeqCst);
        let pending = Pending(session.pending.clone());
        let guard = Guard {
            lost: session.lost.clone(),
        };
        let (sender, receiver) = oneshot::channel();
        let sent = session.worker.send(Box::new(move |connection| {
            let result =
                (!sender.is_closed()).then(|| guard.check().and_then(|()| job(connection, &guard)));
            drop(pending);
            if let Some(result) = result {
                let _ = sender.send(result);
            }
        }));
        let result = if sent.is_err() {
            Err(anyhow!(tr("Oracle 会话已关闭，请重试")))
        } else {
            tokio::select! {
                biased;
                result = receiver => {
                    result.unwrap_or_else(|_| Err(anyhow!(tr("Oracle 会话意外中断，请重试"))))
                }
                () = session.lost.cancelled() => Err(anyhow!(tr("Oracle 会话已断开"))),
            }
        };
        result.map_err(|error| self.close_if_dead(lane, &session, error))
    }

    /// Drops a session that the driver can no longer use, so that the next call opens a new one.
    fn close_if_dead(&self, lane: Lane, session: &Session, error: anyhow::Error) -> anyhow::Error {
        let dead = error.chain().any(|cause| {
            cause
                .downcast_ref::<oracledb::Error>()
                .is_some_and(|error| {
                    matches!(
                        error.kind(),
                        ErrorKind::DeadConnection
                            | ErrorKind::NotConnected
                            | ErrorKind::UnableToRecover
                    )
                })
        });
        if dead {
            session.lost.cancel();
        }
        if session.lost.is_cancelled()
            && lane == Lane::Editor
            && std::mem::take(&mut *self.transaction.lock()).is_open()
        {
            return error.context(tr("连接已断开，未提交的事务已丢失"));
        }
        if dead {
            return error.context(tr("与 Oracle 的连接已断开，下次操作会重新连接"));
        }
        error
    }

    /// Runs one catalog or table query in the browser session.
    pub(super) async fn read(
        &self,
        sql: &str,
        logger: Option<RawQueryLogger>,
    ) -> Result<QueryResultSet> {
        let sql = sql.to_owned();
        self.run(Lane::Browser, move |connection, guard| {
            logged(&sql, logger.as_ref(), || {
                let set = execute(connection, &sql, guard)?;
                // Only statements that change data or hold locks need this.
                if !connection.statement(&sql)?.build()?.is_query() {
                    connection.commit()?;
                }
                Ok(set)
            })
        })
        .await
    }

    /// Runs a script in the editor session.
    pub(super) async fn script(
        &self,
        sql: &str,
        logger: Option<RawQueryLogger>,
    ) -> Result<Vec<QueryResultSet>> {
        let statements = sql_splitter::split_sql_with_kind(sql, Some(&KIND));
        let transaction = self.transaction.clone();
        let read_only = self.settings.read_only;
        self.run(Lane::Editor, move |connection, guard| {
            let mut sets = Vec::with_capacity(statements.len());
            for (index, statement) in statements.iter().enumerate() {
                guard.check()?;
                let result = logged(statement, logger.as_ref(), || {
                    let mut editor = Editor {
                        connection,
                        guard,
                        transaction: &transaction,
                        read_only,
                    };
                    editor.run(statement)
                });
                sets.extend(batch_step(result, index, statements.len())?);
            }
            Ok(sets)
        })
        .await
    }

    /// Applies reviewed statements atomically. DDL is refused because it commits by itself.
    pub(super) async fn apply(
        &self,
        statements: &[String],
        logger: Option<RawQueryLogger>,
    ) -> Result<u64> {
        ensure!(!self.settings.read_only, tr("当前 Oracle 连接为只读"));
        let statements = statements.to_vec();
        self.run(Lane::Browser, move |connection, guard| {
            let result = (|| {
                let mut affected = 0_u64;
                for (index, sql) in statements.iter().enumerate() {
                    guard.check()?;
                    let sql = sql.trim().trim_end_matches(';');
                    let set = logged(sql, logger.as_ref(), || {
                        ensure!(
                            !connection.statement(sql)?.build()?.is_ddl(),
                            tr("Oracle 的结构变更会立即提交，不能放入数据事务")
                        );
                        let set = execute(connection, sql, guard)?;
                        ensure_staged_row_was_affected(sql, set.affected_rows)?;
                        Ok(set)
                    })
                    .with_context(|| format!("IMPORT_ROW_INDEX={index}"))?;
                    affected = affected.saturating_add(set.affected_rows);
                }
                guard.check()?;
                connection.commit().context(tr("提交事务失败"))?;
                Ok(affected)
            })();
            if result.is_err()
                && let Err(error) = connection.rollback()
            {
                tracing::warn!(%error, "Oracle rollback failed");
            }
            result
        })
        .await
    }

    /// Interrupts the statements that are running now.
    pub(super) async fn cancel(&self) -> Result<()> {
        let mut refused = None;
        for slot in [&self.editor, &self.browser] {
            let Some(session) = slot.lock().await.clone() else {
                continue;
            };
            if session.pending.load(Ordering::SeqCst) == 0 {
                continue;
            }
            if let Err(error) = session.interrupt(self.settings.clone()).await? {
                refused = Some(error);
            }
        }
        match refused {
            None => Ok(()),
            Some(error) => Err(error.context(tr("已断开正在执行的 Oracle \
                                                 会话。服务器可能继续执行该语句，\
                                                 结束后会回滚未提交的数据"))),
        }
    }
}

/// A session outside the shared lanes, for work that depends on its own server-side state.
///
/// Values travel as text. Dropping it closes the session and rolls back.
pub(crate) struct Dedicated {
    session: Session,
    settings: Arc<Settings>,
}

impl Native {
    pub(super) fn read_only(&self) -> bool {
        self.settings.read_only
    }

    /// Opens a session that no other feature uses. `timeout` limits each call.
    pub(super) async fn dedicated(&self, timeout: Option<Duration>) -> Result<Dedicated> {
        let session = Session::open(self.settings.clone(), Lane::Browser).await?;
        let dedicated = Dedicated {
            session,
            settings: self.settings.clone(),
        };
        // The connection's query timeout is meant for queries, not for a paused program.
        dedicated
            .run(move |connection| Ok(connection.set_call_timeout(timeout)?))
            .await?;
        Ok(dedicated)
    }
}

impl Dedicated {
    async fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (sender, receiver) = oneshot::channel();
        self.session.pending.fetch_add(1, Ordering::SeqCst);
        let pending = Pending(self.session.pending.clone());
        self.session
            .worker
            .send(Box::new(move |connection| {
                let result = job(connection);
                drop(pending);
                let _ = sender.send(result);
            }))
            .map_err(|_| anyhow!(tr("Oracle 会话已关闭")))?;
        receiver.await.context(tr("Oracle 会话意外中断"))?
    }

    /// Runs one statement. `inputs` are bound first, then `outputs` values are read back.
    pub(crate) async fn call(
        &self,
        sql: &str,
        inputs: Vec<Option<String>>,
        outputs: usize,
    ) -> Result<Vec<Option<String>>> {
        let sql = sql.to_owned();
        self.run(move |connection| {
            let mut binds = Vec::<&dyn ToDbValue>::with_capacity(inputs.len() + outputs);
            binds.extend(inputs.iter().map(|value| value as &dyn ToDbValue));
            binds.extend((0..outputs).map(|_| &DB_TYPE_VARCHAR as &dyn ToDbValue));
            let mut result = connection.execute(&sql, binds.as_slice())?;
            let row = result.out_bind_data();
            (0..outputs)
                .map(|index| Ok(row.get::<Option<String>>(index)?))
                .collect()
        })
        .await
    }

    pub(crate) async fn rollback(&self) -> Result<()> {
        self.run(|connection| Ok(connection.rollback()?)).await
    }

    /// Stops the statement that is running now, if there is one.
    pub(crate) async fn interrupt(&self) -> Result<()> {
        if self.session.pending.load(Ordering::SeqCst) == 0 {
            return Ok(());
        }
        self.session.interrupt(self.settings.clone()).await?
    }
}

impl Session {
    /// Cancels the running statement on the server. The inner error means that it kept running and
    /// the session was given up.
    async fn interrupt(&self, settings: Arc<Settings>) -> Result<Result<()>> {
        let target = format!(
            "ALTER SYSTEM CANCEL SQL '{}, {}, @{}'",
            self.id, self.serial, self.instance
        );
        let result = tokio::task::spawn_blocking(move || -> Result<()> {
            let connection = oracledb::connect(settings.config.clone())?;
            connection.set_call_timeout(Some(CANCEL_GRACE))?;
            connection.execute(&target, &[])?;
            Ok(())
        })
        .await?;
        if result.is_ok() {
            let started = Instant::now();
            while self.pending.load(Ordering::SeqCst) > 0 && started.elapsed() < CANCEL_GRACE {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        if self.pending.load(Ordering::SeqCst) == 0 {
            return Ok(Ok(()));
        }
        self.lost.cancel();
        Ok(Err(result.err().map_or_else(
            || anyhow!(tr("服务器没有及时停止该语句")),
            |error| error.context(tr("无法在服务器上取消语句，账号需要 ALTER SYSTEM 权限")),
        )))
    }

    async fn open(settings: Arc<Settings>, lane: Lane) -> Result<Self> {
        let (worker, operations) = mpsc::channel::<Operation>();
        let (ready, opened) = oneshot::channel();
        let lost = CancellationToken::new();
        let stop = lost.clone();
        std::thread::Builder::new()
            .name("tabula-oracle".into())
            .spawn(move || {
                let connection = match prepare(&settings, lane) {
                    Ok(connection) => connection,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                let identity = (|| {
                    Ok((
                        connection.session_id()?,
                        connection.serial_num()?,
                        connection.instance_id()?,
                    ))
                })();
                if ready.send(identity).is_err() {
                    return;
                }
                for operation in operations {
                    operation(&connection);
                    if stop.is_cancelled() {
                        break;
                    }
                }
                // Closing a session must never commit work the user did not commit.
                if let Err(error) = connection.rollback() {
                    tracing::debug!(%error, "Oracle session closed without a rollback");
                }
            })?;
        let (id, serial, instance) = opened.await.context(tr("Oracle 驱动初始化失败"))??;
        Ok(Self {
            worker,
            id,
            serial,
            instance,
            pending: Arc::default(),
            lost,
        })
    }
}

fn prepare(settings: &Settings, lane: Lane) -> Result<Connection> {
    let connection = oracledb::connect(settings.config.clone()).context(tr("Oracle 连接失败"))?;
    connection.execute(SESSION_FORMATS, &[])?;
    if let Some(schema) = &settings.schema {
        let sql = format!(
            "ALTER SESSION SET CURRENT_SCHEMA = {}",
            quote_identifier(&KIND, schema)
        );
        connection.execute(&sql, &[]).with_context(|| {
            tf!(
                "无法切换到模式「{schema}」",
                "Cannot switch to schema \"{schema}\""
            )
        })?;
    }
    if lane == Lane::Editor {
        connection.execute("BEGIN DBMS_OUTPUT.ENABLE(NULL); END;", &[])?;
    }
    if let Some(sql) = &settings.init_sql {
        for statement in sql_splitter::split_sql_with_kind(sql, Some(&KIND)) {
            connection
                .execute(&statement, &[])
                .context(tr("初始化 SQL 执行失败"))?;
        }
        connection.commit()?;
    }
    connection.set_call_timeout(settings.query_timeout)?;
    Ok(connection)
}

fn logged<T: Reported>(
    sql: &str,
    logger: Option<&RawQueryLogger>,
    run: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let started = Instant::now();
    let result = run();
    if let Some(logger) = logger {
        logger.record(
            sql,
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            result.as_ref().map_or(0, Reported::rows),
            result.as_ref().err().map(ToString::to_string),
        );
    }
    result
}

trait Reported {
    fn rows(&self) -> u64;
}

impl Reported for QueryResultSet {
    fn rows(&self) -> u64 {
        self.reported_rows()
    }
}

impl Reported for Vec<QueryResultSet> {
    fn rows(&self) -> u64 {
        self.iter().map(QueryResultSet::reported_rows).sum()
    }
}

fn empty(affected_rows: u64) -> QueryResultSet {
    QueryResultSet {
        columns: Vec::new(),
        rows: Arc::default(),
        affected_rows,
    }
}

/// Runs one statement and reads its rows. It neither commits nor rolls back.
fn execute(connection: &Connection, sql: &str, guard: &Guard) -> Result<QueryResultSet> {
    ensure!(!sql.contains('\0'), tr("SQL 不能包含空字符"));
    // A cached cursor would keep the old columns after the table changes.
    let mut statement = connection.statement(sql)?.exclude_from_cache().build()?;
    if !statement.is_query() {
        return Ok(empty(statement.execute(&[])?.rows_affected()));
    }
    let mut cursor = statement.query(&[]).map_err(explain_unsupported)?;
    let metadata = cursor.columns().to_vec();
    let columns = metadata
        .iter()
        .map(|column| Column {
            name: column.name().to_owned(),
        })
        .collect::<Vec<_>>();
    let mut rows = Vec::new();
    for row in &mut cursor {
        guard.check()?;
        let mut row = row?;
        ensure!(
            rows.len() < MAX_ROWS && (rows.len() + 1) * columns.len() <= MAX_CELLS,
            tr("结果超过 25 万行或 800 万单元格，请分批查询")
        );
        rows.push(
            metadata
                .iter()
                .enumerate()
                .map(|(index, column)| values::cell(&mut row, index, column))
                .collect::<Result<Vec<_>>>()?,
        );
    }
    Ok(QueryResultSet {
        columns,
        rows: Arc::new(rows),
        affected_rows: 0,
    })
}

/// Marks a query that failed only because the driver cannot read a column type.
#[derive(Debug)]
pub(super) struct UnsupportedColumn(String);

impl std::fmt::Display for UnsupportedColumn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}",
            tf!(
                "驱动不能直接读取 {} 列。XMLTYPE 请使用 XMLSERIALIZE(CONTENT 列名 AS CLOB)",
                "The driver cannot read {} columns directly. For XMLTYPE use XMLSERIALIZE(CONTENT \
                 column AS CLOB)",
                self.0
            )
        )
    }
}

impl std::error::Error for UnsupportedColumn {}

fn explain_unsupported(error: oracledb::Error) -> anyhow::Error {
    match error.kind() {
        ErrorKind::UnsupportedDbType(kind) => {
            UnsupportedColumn(kind.name().trim_start_matches("DB_TYPE_").to_owned()).into()
        }
        _ => error.into(),
    }
}

/// Runs editor statements. Each one commits by itself until `BEGIN` starts a transaction.
struct Editor<'a> {
    connection: &'a Connection,
    guard: &'a Guard,
    transaction: &'a Mutex<Transaction>,
    read_only: bool,
}

impl Editor<'_> {
    fn run(&mut self, sql: &str) -> Result<Vec<QueryResultSet>> {
        let words = top_level_words(sql);
        let words = words.iter().map(String::as_str).collect::<Vec<_>>();
        match words.as_slice() {
            ["BEGIN"] | ["BEGIN" | "START", "TRANSACTION", ..] => {
                self.connection.commit()?;
                if self.read_only {
                    self.connection.execute("SET TRANSACTION READ ONLY", &[])?;
                }
                *self.transaction.lock() = Transaction::Open;
                return Ok(vec![empty(0)]);
            }
            ["COMMIT"] | ["COMMIT", "WORK"] => {
                self.connection.commit()?;
                *self.transaction.lock() = Transaction::Idle;
                return Ok(vec![empty(0)]);
            }
            ["ROLLBACK"] | ["ROLLBACK", "WORK"] => {
                self.connection.rollback()?;
                *self.transaction.lock() = Transaction::Idle;
                return Ok(vec![empty(0)]);
            }
            _ => {}
        }
        if self.read_only {
            return self.read_only(sql, &words);
        }
        // SQL*Plus shorthand for calling a procedure.
        let shorthand = match words.first() {
            Some(&"EXEC" | &"EXECUTE") => sql
                .trim_start()
                .split_once(char::is_whitespace)
                .map(|(_, call)| format!("BEGIN {}; END;", call.trim_end_matches(';'))),
            _ => None,
        };
        let sql = shorthand.as_deref().unwrap_or(sql);
        let statement = self.connection.statement(sql)?.build()?;
        let (query, ddl) = (statement.is_query(), statement.is_ddl());
        let program = statement.is_plsql() || words.first() == Some(&"CALL");
        drop(statement);

        let open = self.transaction.lock().is_open();
        let set = match execute(self.connection, sql, self.guard) {
            Ok(set) => set,
            Err(error) => {
                // A PL/SQL block may have changed rows before a handled error.
                if !open {
                    self.connection.rollback()?;
                }
                return Err(error);
            }
        };
        self.guard.check()?;
        if ddl {
            // Oracle commits before and after every DDL statement.
            *self.transaction.lock() = Transaction::Idle;
            self.compile_errors(sql)?;
        } else if words.first() == Some(&"SET") && words.get(1) == Some(&"TRANSACTION") {
            *self.transaction.lock() = Transaction::Open;
        } else if !open && (!query || words.contains(&"UPDATE") || sql.contains('@')) {
            // SELECT … FOR UPDATE and database links also hold resources.
            self.connection.commit()?;
        }
        let mut sets = vec![set];
        if program {
            sets.extend(self.output()?);
        }
        Ok(sets)
    }

    fn read_only(&self, sql: &str, words: &[&str]) -> Result<Vec<QueryResultSet>> {
        ensure!(
            !sql_splitter::is_write_statement_with_kind(sql, Some(&KIND)),
            tr("当前 Oracle 连接为只读")
        );
        let open = self.transaction.lock().is_open();
        // EXPLAIN PLAN writes to a session-private plan table.
        if !open && words.first() != Some(&"EXPLAIN") {
            self.connection.rollback()?;
            self.connection.execute("SET TRANSACTION READ ONLY", &[])?;
        }
        let result = execute(self.connection, sql, self.guard);
        if !open && words.first() != Some(&"EXPLAIN") {
            self.connection.rollback()?;
        }
        Ok(vec![result?])
    }

    /// Collects what the statement printed with `DBMS_OUTPUT`.
    fn output(&self) -> Result<Option<QueryResultSet>> {
        let mut rows = Vec::new();
        while rows.len() < MAX_OUTPUT_LINES {
            let mut result = self.connection.execute(
                "BEGIN DBMS_OUTPUT.GET_LINE(:1, :2); END;",
                &[&DB_TYPE_VARCHAR, &DB_TYPE_NUMBER],
            )?;
            let line = result.out_bind_data();
            if line.get::<i32>(1)? != 0 {
                break;
            }
            rows.push(vec![DbValue::Text(
                line.get::<Option<String>>(0)?.unwrap_or_default(),
            )]);
        }
        Ok((!rows.is_empty()).then(|| QueryResultSet {
            columns: vec![Column {
                name: "DBMS_OUTPUT".into(),
            }],
            rows: Arc::new(rows),
            affected_rows: 0,
        }))
    }

    /// Oracle stores a program that does not compile and reports success. Turn that into an error.
    fn compile_errors(&self, sql: &str) -> Result<()> {
        let Some(object) = CreatedObject::parse(sql) else {
            return Ok(());
        };
        let rows = self.connection.query(
            "SELECT line, position, text FROM all_errors WHERE owner = NVL(:1, \
             SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA')) AND name = :2 AND type = :3 AND attribute \
             = 'ERROR' ORDER BY sequence FETCH FIRST 20 ROWS ONLY",
            &[&object.owner, &object.name, &object.kind],
        )?;
        let mut messages = Vec::new();
        for row in rows {
            let row = row?;
            messages.push(tf!(
                "第 {} 行第 {} 列：{}",
                "Row {}, column {}: {}",
                row.get::<i64>(0)?,
                row.get::<i64>(1)?,
                row.get::<String>(2)?.trim()
            ));
        }
        if messages.is_empty() {
            return Ok(());
        }
        bail!(tf!(
            "对象已保存，但未通过编译\n{}",
            "The object was saved but did not compile\n{}",
            messages.join("\n")
        ))
    }
}

/// The program object that a `CREATE` statement stored.
#[derive(Debug, PartialEq, Eq)]
struct CreatedObject {
    owner: Option<String>,
    name: String,
    kind: String,
}

impl CreatedObject {
    fn parse(sql: &str) -> Option<Self> {
        const KINDS: &[&str] = &[
            "PACKAGE",
            "PROCEDURE",
            "FUNCTION",
            "TRIGGER",
            "TYPE",
            "VIEW",
        ];
        let words = top_level_words(sql);
        if words.first()? != "CREATE" {
            return None;
        }
        let base = words
            .iter()
            .skip(1)
            .take(6)
            .find(|word| KINDS.contains(&word.as_str()))?;
        // Skip comments and options in front of the object type.
        let mut rest = sql;
        loop {
            let (word, tail) = next_name(rest)?;
            rest = tail;
            if word.eq_ignore_ascii_case(base) {
                break;
            }
        }
        let mut kind = base.clone();
        let (mut name, mut tail) = next_name(rest)?;
        if name == "BODY" && matches!(kind.as_str(), "PACKAGE" | "TYPE") {
            kind.push_str(" BODY");
            (name, tail) = next_name(tail)?;
        }
        if name == "IF" {
            for _ in 0..3 {
                (name, tail) = next_name(tail)?;
            }
        }
        let mut owner = None;
        if let Some(rest) = tail.trim_start().strip_prefix('.') {
            owner = Some(std::mem::take(&mut name));
            (name, _) = next_name(rest)?;
        }
        Some(Self { owner, name, kind })
    }
}

/// Reads an identifier as the catalog stores it, skipping leading space and comments.
fn next_name(sql: &str) -> Option<(String, &str)> {
    let mut rest = sql.trim_start();
    loop {
        if let Some(comment) = rest.strip_prefix("--") {
            rest = comment.split_once('\n')?.1.trim_start();
        } else if let Some(comment) = rest.strip_prefix("/*") {
            rest = comment.split_once("*/")?.1.trim_start();
        } else {
            break;
        }
    }
    if let Some(quoted) = rest.strip_prefix('"') {
        let (name, tail) = quoted.split_once('"')?;
        return Some((name.to_owned(), tail));
    }
    let end = rest
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '#')))
        .unwrap_or(rest.len());
    let (name, tail) = rest.split_at(end);
    (!name.is_empty()).then(|| (name.to_uppercase(), tail))
}

#[cfg(test)]
mod tests {
    use super::CreatedObject;

    #[test]
    fn test_should_find_the_object_a_create_statement_stored() {
        for (sql, owner, name, kind) in [
            (
                "create or replace procedure p(a number) as begin null; end;",
                None,
                "P",
                "PROCEDURE",
            ),
            (
                "CREATE PACKAGE BODY hr.\"Pay\" AS END;",
                Some("HR"),
                "Pay",
                "PACKAGE BODY",
            ),
            (
                "CREATE /* view */ OR REPLACE FORCE VIEW v AS SELECT 1 a FROM dual",
                None,
                "V",
                "VIEW",
            ),
            (
                "CREATE TRIGGER IF NOT EXISTS t1 BEFORE INSERT ON x BEGIN NULL; END;",
                None,
                "T1",
                "TRIGGER",
            ),
        ] {
            assert_eq!(
                CreatedObject::parse(sql),
                Some(CreatedObject {
                    owner: owner.map(Into::into),
                    name: name.into(),
                    kind: kind.into(),
                }),
                "{sql}"
            );
        }
        assert_eq!(CreatedObject::parse("CREATE TABLE t (a DATE)"), None);
        assert_eq!(CreatedObject::parse("ALTER TABLE t ADD (a DATE)"), None);
    }
}
