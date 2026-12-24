//! PL/pgSQL debugging through the `pldbgapi` extension.
use std::time::Duration;

use async_channel::{Receiver, Sender};
use sqlx::{AssertSqlSafe, Column, TypeInfo, ValueRef};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::{
    session::{Debuggee, interact, short},
    *,
};
use crate::i18n::{tf, tr};

struct Proxy {
    db: Source,
    conn: PgConnection,
    extension: String,
    /// Set once the target is attached.
    session: Option<i32>,
    paused: bool,
    evaluator: Option<PgConnection>,
}
struct Target {
    pid: i32,
    slot: i32,
    started: i64,
    conn: PgConnection,
}

async fn prepare(db: &Source, call: &Invocation) -> Result<(Proxy, Target)> {
    session::check(db, call)?;
    let pool = catalog::pool(db)?;
    // Session state belongs only to these sockets. Never recycle either of
    // them into the user's pool, even when the window closes mid-command.
    let (a, b) = tokio::try_join!(pool.acquire(), pool.acquire())?;
    let mut conn = a.detach();
    let mut target = b.detach();
    let (extension, _) = catalog::extension(&mut conn).await?;
    // Dynamic SQL here interpolates only quoted catalog identifiers
    // and fixed debugger method names. All arguments are bound separately.
    // The extension resolves its composite return types (breakpoint, var,
    // frame) by name inside its C functions.
    sqlx::query(AssertSqlSafe(format!(
        "SET search_path = pg_catalog,{extension}"
    )))
    .execute(&mut conn)
    .await?;
    sqlx::query("SET application_name = 'Tabula debugger'")
        .execute(&mut conn)
        .await?;
    sqlx::query("SET application_name = 'Tabula debug target'")
        .execute(&mut target)
        .await?;
    sqlx::query(if call.allow_changes {
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ WRITE"
    } else {
        "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY"
    })
    .execute(&mut target)
    .await?;
    sqlx::query("SET LOCAL statement_timeout = '15min'")
        .execute(&mut target)
        .await?;
    sqlx::query("SET LOCAL lock_timeout = '4s'")
        .execute(&mut target)
        .await?;
    let checked = catalog::load(&mut target, &db.namespace, call.plan.routine.id).await?;
    ensure!(
        checked == call.plan,
        tr("函数或参数已变化，请刷新后再次确认")
    );
    let identity = sqlx::query(
        r#"
        SELECT a.pid, b, (EXTRACT(epoch FROM a.backend_start)*1000000)::bigint
        FROM pg_catalog.pg_stat_get_backend_idset() b, pg_catalog.pg_stat_activity a
        WHERE a.pid=pg_catalog.pg_backend_pid() AND pg_catalog.pg_stat_get_backend_pid(b)=a.pid
    "#,
    )
    .fetch_one(&mut target)
    .await?;
    // A local entry breakpoint is visible only in this new target. Its
    // backend slot is resolved on the same socket. No server-wide breakpoint,
    // arbitrary PID, or parser for user-generated NOTICE strings is needed.
    sqlx::query(AssertSqlSafe(format!(
        "SELECT {extension}.pldbg_oid_debug($1::bigint::oid)"
    )))
    .bind(call.plan.routine.id)
    .execute(&mut target)
    .await
    .context(tr("无法在目标函数设置入口断点"))?;
    Ok((
        Proxy {
            db: db.clone(),
            conn,
            extension,
            session: None,
            paused: false,
            evaluator: None,
        },
        Target {
            pid: identity.try_get(0)?,
            slot: identity.try_get(1)?,
            started: identity.try_get(2)?,
            conn: target,
        },
    ))
}

fn procedure_output(row: &sqlx::postgres::PgRow) -> Result<String> {
    let mut parts = vec![];
    for (i, col) in row.columns().iter().enumerate() {
        let value = if row.try_get_raw(i)?.is_null() {
            "NULL".into()
        } else {
            match col.type_info().name() {
                "INT2" => row.try_get::<i16, _>(i)?.to_string(),
                "INT4" => row.try_get::<i32, _>(i)?.to_string(),
                "INT8" => row.try_get::<i64, _>(i)?.to_string(),
                "BOOL" => row.try_get::<bool, _>(i)?.to_string(),
                "FLOAT4" => row.try_get::<f32, _>(i)?.to_string(),
                "FLOAT8" => row.try_get::<f64, _>(i)?.to_string(),
                "TEXT" | "VARCHAR" | "BPCHAR" | "NAME" => row.try_get::<String, _>(i)?,
                "JSONB" | "JSON" => row.try_get::<serde_json::Value, _>(i)?.to_string(),
                "DATE" => row.try_get::<chrono::NaiveDate, _>(i)?.to_string(),
                other => tf!("[{other} · 未显示]", "[{other} · not shown]"),
            }
        };
        parts.push(format!("{} = {}", col.name(), short(&value)));
    }
    Ok(parts.join("\n"))
}

#[derive(Debug)]
struct RollbackUnconfirmed;
impl std::fmt::Display for RollbackUnconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr("目标事务回滚未获确认，调试连接已关闭"))
    }
}

async fn invoke(mut target: PgConnection, call: &Invocation) -> Result<String> {
    let statement = call.plan.statement();
    let mut query = sqlx::query(AssertSqlSafe(statement));
    for value in &call.values {
        query = query.bind(value.as_deref());
    }
    let result = query.fetch_all(&mut target).await;
    sqlx::query("ROLLBACK")
        .execute(&mut target)
        .await
        .context(RollbackUnconfirmed)?;
    let rows = result.map_err(|e| {
        anyhow::anyhow!(tf!(
            "函数调用失败，已回滚 · {e}",
            "The function call failed and was rolled back · {e}"
        ))
    })?;
    if call.plan.routine.procedure {
        return rows
            .first()
            .map_or_else(|| Ok(tr("过程执行完成").into()), procedure_output);
    }
    let mut text = vec![];
    for row in rows.iter().take(100) {
        text.push(
            row.try_get::<Option<&str>, _>(0)?
                .map_or_else(|| "NULL".into(), short),
        );
    }
    if rows.len() > 100 {
        text.push(tr("… 仅显示前 100 行").into())
    }
    if rows.is_empty() {
        text.push(tr("返回 0 行").into());
    }
    Ok(text.join("\n"))
}

impl Proxy {
    fn id(&self) -> Result<i32> {
        self.session.context(tr("调试目标尚未连接"))
    }

    async fn attach(&mut self, slot: i32, pid: i32) -> Result<()> {
        let until = Instant::now() + Duration::from_secs(5);
        let query = format!(
            "SELECT {}.pldbg_attach_to_port($1) WHERE pg_catalog.pg_stat_get_backend_pid($1) = $2",
            self.extension
        );
        // The server may be parsing the target statement or converting an
        // argument. Retry only the documented not-listening state.
        let mut delay = 5;
        loop {
            sleep(Duration::from_millis(delay)).await;
            match sqlx::query_scalar::<_, i32>(AssertSqlSafe(query.as_str()))
                .bind(slot)
                .bind(pid)
                .fetch_optional(&mut self.conn)
                .await
            {
                Ok(Some(id)) => {
                    self.session = Some(id);
                    return Ok(());
                }
                Ok(None) => anyhow::bail!(tr("调试目标已离开原会话")),
                Err(e)
                    if Instant::now() < until
                        && e.as_database_error().is_some_and(|e| {
                            e.message().contains("not listening for a connection")
                                || e.code().as_deref() == Some("08006")
                        }) =>
                {
                    delay = (delay * 2).min(180);
                }
                Err(e) => return Err(e).context(tr("无法连接目标调试会话")),
            }
        }
    }

    /// Continues the target and waits until it pauses again.
    async fn advance(&mut self, command: Option<Command>) -> Result<()> {
        let id = self.id()?;
        let method = match command {
            None => "pldbg_wait_for_breakpoint",
            Some(Command::StepInto) => "pldbg_step_into",
            Some(Command::StepOver | Command::StepOut) => "pldbg_step_over",
            Some(Command::Continue) => "pldbg_continue",
            _ => anyhow::bail!(tr("未知调试指令")),
        };
        self.paused = false;
        sqlx::query(AssertSqlSafe(format!(
            "SELECT * FROM {}.{method}($1)",
            self.extension
        )))
        .bind(id)
        .fetch_one(&mut self.conn)
        .await?;
        self.paused = true;
        Ok(())
    }

    async fn control(
        &mut self,
        slot: i32,
        pid: i32,
        call: &Invocation,
        input: Receiver<Command>,
        output: &Sender<Event>,
    ) -> Result<()> {
        self.attach(slot, pid).await?;
        self.advance(None).await?;
        interact(self, call, input, output).await
    }

    async fn abort(&mut self, db: &Source, pid: i32, started: i64) -> Result<()> {
        if self.paused
            && let Some(id) = self.session
        {
            let sql = format!("SELECT * FROM {}.pldbg_abort_target($1)", self.extension);
            if let Ok(Ok(true)) = timeout(
                Duration::from_secs(1),
                sqlx::query_scalar::<_, bool>(AssertSqlSafe(sql))
                    .bind(id)
                    .fetch_one(&mut self.conn),
            )
            .await
            {
                return Ok(());
            }
        }
        // During Continue, the proxy is blocked receiving from its peer. Only
        // signal the backend we opened, after checking its start time as well.
        let sent: Option<bool> = sqlx::query_scalar(
            r#"
            SELECT pg_catalog.pg_cancel_backend(pid) FROM pg_catalog.pg_stat_activity
            WHERE pid=$1 AND (EXTRACT(epoch FROM backend_start)*1000000)::bigint=$2
              AND datname=current_database() AND usename=session_user
        "#,
        )
        .bind(pid)
        .bind(started)
        .fetch_optional(catalog::pool(db)?)
        .await?;
        ensure!(sent.unwrap_or(true), tr("目标会话未响应取消请求"));
        Ok(())
    }
}

impl Debuggee for Proxy {
    async fn resume(&mut self, command: Command) -> Result<bool> {
        self.advance(Some(command)).await?;
        Ok(true)
    }

    async fn breakpoint(&mut self, func: i64, line: i32, enabled: bool) -> Result<()> {
        let id = self.id()?;
        let function = if enabled {
            "pldbg_set_breakpoint"
        } else {
            "pldbg_drop_breakpoint"
        };
        let accepted: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT {}.{function}($1,$2::bigint::oid,$3)",
            self.extension
        )))
        .bind(id)
        .bind(func)
        .bind(line)
        .fetch_one(&mut self.conn)
        .await?;
        ensure!(
            accepted,
            tf!(
                "无法修改第 {line} 行的断点",
                "Cannot change the breakpoint at line {line}"
            )
        );
        Ok(())
    }

    async fn select(&mut self, depth: i32) -> Result<()> {
        let id = self.id()?;
        sqlx::query(AssertSqlSafe(format!(
            "SELECT * FROM {}.pldbg_select_frame($1,$2)",
            self.extension
        )))
        .bind(id)
        .bind(depth)
        .fetch_one(&mut self.conn)
        .await?;
        Ok(())
    }

    async fn snapshot(&mut self, selected: i32) -> Result<Option<Stop>> {
        let id = self.id()?;
        let ext = &self.extension;
        let rows = sqlx::query(AssertSqlSafe(format!(
            "SELECT level,targetname,func::bigint,linenumber,left(args,2048) FROM \
             {ext}.pldbg_get_stack($1) ORDER BY level LIMIT 256"
        )))
        .bind(id)
        .fetch_all(&mut self.conn)
        .await?;
        let mut stack = vec![];
        let mut active = None;
        for r in rows {
            let depth = r.try_get(0)?;
            let line = r.try_get(3)?;
            if selected == depth {
                active = Some((r.try_get::<i64, _>(2)?, line));
            }
            stack.push(Frame {
                depth,
                name: r.try_get(1)?,
                line,
                args: r.try_get::<Option<String>, _>(4)?.unwrap_or_default(),
            });
        }
        // pldbg_wait_for_breakpoint can report a one-based offset from
        // the body. The selected stack frame contains the actual source line.
        let (function, line) = active.context(tr("调试目标已退出调用栈"))?;
        let source: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT left({ext}.pldbg_get_source($1,$2::bigint::oid),524289)"
        )))
        .bind(id)
        .bind(function)
        .fetch_one(&mut self.conn)
        .await?;
        ensure!(
            source.len() <= 524288 && source.lines().count() <= 20000,
            tr("当前栈帧源码过大")
        );
        let vars = sqlx::query(AssertSqlSafe(format!(
            "SELECT name,format_type(dtype,NULL),left(value,8193),linenumber,isconst FROM \
             {ext}.pldbg_get_variables($1) LIMIT 1000"
        )))
        .bind(id)
        .fetch_all(&mut self.conn)
        .await?;
        let mut variables = vec![];
        for r in vars {
            variables.push(Variable {
                name: r.try_get(0)?,
                data_type: r.try_get::<Option<String>, _>(1)?.unwrap_or_default(),
                value: r.try_get::<Option<&str>, _>(2)?.map(short),
                line: r.try_get(3)?,
                constant: r.try_get(4)?,
            });
        }
        let breakpoints: Vec<i32> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT linenumber FROM {ext}.pldbg_get_breakpoints($1) WHERE func=$2::bigint::oid \
             AND linenumber>0 ORDER BY 1"
        )))
        .bind(id)
        .bind(function)
        .fetch_all(&mut self.conn)
        .await?;
        Ok(Some(Stop {
            function,
            line,
            stack,
            selected,
            source,
            variables,
            breakpoints,
            conditions: BTreeMap::new(),
            watches: vec![],
            note: None,
        }))
    }

    async fn assign(&mut self, _frame: i32, variable: &Variable, value: &str) -> Result<()> {
        let id = self.id()?;
        let accepted: bool = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT {}.pldbg_deposit_value($1,$2,$3,$4)",
            self.extension
        )))
        .bind(id)
        .bind(&variable.name)
        // Arguments have no line. The extension accepts -1 for any declaration.
        .bind(if variable.line > 0 { variable.line } else { -1 })
        .bind(value)
        .fetch_one(&mut self.conn)
        .await?;
        ensure!(
            accepted,
            tf!(
                "无法将此值赋给变量 {}",
                "Cannot assign this value to variable {}",
                variable.name
            )
        );
        Ok(())
    }

    /// Expressions get a connection of their own. The timer of a statement timeout would
    /// interrupt the extension while it waits for the target.
    async fn evaluate(
        &mut self,
        expression: &str,
        variables: &[Variable],
    ) -> Result<Option<String>> {
        let conn = match &mut self.evaluator {
            Some(conn) => conn,
            empty => {
                let mut conn = catalog::pool(&self.db)?.acquire().await?.detach();
                sqlx::query("SET application_name = 'Tabula debugger'")
                    .execute(&mut conn)
                    .await?;
                empty.insert(conn)
            }
        };
        evaluate::value(conn, &self.db.namespace, expression, variables).await
    }

    fn condition(&self, expression: &str) -> String {
        format!("({expression}\n)::boolean")
    }
}

pub(super) async fn run(
    db: &Source,
    call: Invocation,
    input: Receiver<Command>,
    output: &Sender<Event>,
    cancel: CancellationToken,
) -> Result<Event> {
    let (
        mut proxy,
        Target {
            slot,
            pid,
            started,
            conn,
        },
    ) = tokio::select! {
        biased;
        _=cancel.cancelled()=>return Ok(Event::Stopped),
        ready=timeout(Duration::from_secs(12),prepare(db,&call))=>ready.context(tr("准备调试会话超时"))??,
    };
    let target = invoke(conn, &call);
    tokio::pin!(target);
    let error = tokio::select! {
        biased;
        _=cancel.cancelled()=>None,
        result=&mut target=>return result.map(Event::Finished),
        result=proxy.control(slot,pid,&call,input,output)=>{
            // A normal return closes the internal debugger socket before
            // PostgreSQL sends the result and ROLLBACK to the target client.
            if !proxy.paused && let Ok(done)=timeout(Duration::from_secs(2),&mut target).await{
                return done.map(Event::Finished)
            }
            if cancel.is_cancelled(){None}else{result.err()}
        }
        _=sleep(Duration::from_secs(14*60))=>Some(anyhow::anyhow!(tr("调试已超时，已请求中止"))),
    };
    let abort = timeout(Duration::from_secs(4), proxy.abort(db, pid, started)).await;
    drop(proxy);
    let ended = timeout(Duration::from_secs(4), &mut target).await;
    if let Some(error) = error {
        return Err(error);
    }
    abort.context(tr("中止超时，已断开调试连接，请核对会话状态"))??;
    if let Err(error) = ended.context(tr("已断开调试连接，未收到回滚确认"))?
        && error.is::<RollbackUnconfirmed>()
    {
        return Err(error);
    }
    Ok(Event::Stopped)
}
