use std::time::Duration;

use async_channel::{Receiver, Sender};
use sqlx::{AssertSqlSafe, Column, TypeInfo, ValueRef};
use tokio::time::{Instant, sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::*;

pub struct Control {
    commands: Sender<Command>,
    cancel: CancellationToken,
    finished: CancellationToken,
}
impl Control {
    pub fn send(&self, command: Command) -> bool {
        self.commands.try_send(command).is_ok()
    }
    pub fn finished(&self) -> CancellationToken {
        self.finished.clone()
    }
    pub fn stop(&self) {
        self.cancel.cancel()
    }
}
impl Drop for Control {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn launch(
    db: Source,
    call: Invocation,
) -> (
    Control,
    Receiver<Event>,
    impl Future<Output = ()> + Send + 'static,
) {
    let (commands, input) = async_channel::bounded(1);
    let (output, events) = async_channel::unbounded();
    let cancel = CancellationToken::new();
    let finished = CancellationToken::new();
    let control = Control {
        finished: finished.clone(),
        commands,
        cancel: cancel.clone(),
    };
    (control, events, async move {
        let _guard = finished.drop_guard();
        let result = run(&db, call, input, &output, cancel).await;
        let event = match result {
            Ok(e) => e,
            Err(e) => Event::Failed(format!("{e:#}")),
        };
        let _ = output.send(event).await;
    })
}

struct Proxy {
    conn: PgConnection,
    extension: String,
    session: Option<i32>,
    paused: bool,
}
struct Target {
    pid: i32,
    slot: i32,
    started: i64,
    conn: PgConnection,
}

async fn prepare(db: &Source, call: &Invocation) -> Result<(Proxy, Target)> {
    ensure!(
        !db.driver.editor_transaction().is_open(),
        "请先处理当前 SQL 事务"
    );
    call.plan.check(&call.values)?;
    let lines = call.plan.source.lines().count();
    ensure!(
        call.breakpoints.len() <= 100
            && call
                .breakpoints
                .iter()
                .all(|&n| n > 0 && (n as usize) <= lines),
        "断点超出源码范围或多于 100 个"
    );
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
    ensure!(checked == call.plan, "函数或参数已变化，请刷新后再次确认");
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
    .context("无法在目标函数设置入口断点")?;
    Ok((
        Proxy {
            conn,
            extension,
            session: None,
            paused: false,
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
                other => format!("[{other} · 未显示]"),
            }
        };
        parts.push(format!("{} = {}", col.name(), short(&value)));
    }
    Ok(parts.join("\n"))
}

fn short(text: &str) -> String {
    if text.chars().nth(8192).is_some() {
        format!("{}…", text.chars().take(8192).collect::<String>())
    } else {
        text.into()
    }
}

#[derive(Debug)]
struct RollbackUnconfirmed;
impl std::fmt::Display for RollbackUnconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("目标事务回滚未获确认，调试连接已关闭")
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
    let rows = result.map_err(|e| anyhow::anyhow!("函数调用失败，已回滚 · {e}"))?;
    if call.plan.routine.procedure {
        return rows
            .first()
            .map_or_else(|| Ok("过程执行完成".into()), procedure_output);
    }
    let mut text = vec![];
    for row in rows.iter().take(100) {
        text.push(
            row.try_get::<Option<&str>, _>(0)?
                .map_or_else(|| "NULL".into(), short),
        );
    }
    if rows.len() > 100 {
        text.push("… 仅显示前 100 行".into())
    }
    if rows.is_empty() {
        text.push("返回 0 行".into());
    }
    Ok(text.join("\n"))
}

impl Proxy {
    async fn attach(&mut self, slot: i32, pid: i32) -> Result<i32> {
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
                    return Ok(id);
                }
                Ok(None) => anyhow::bail!("调试目标已离开原会话"),
                Err(e)
                    if Instant::now() < until
                        && e.as_database_error().is_some_and(|e| {
                            e.message().contains("not listening for a connection")
                                || e.code().as_deref() == Some("08006")
                        }) =>
                {
                    delay = (delay * 2).min(180);
                }
                Err(e) => return Err(e).context("无法连接目标调试会话"),
            }
        }
    }

    async fn breakpoint(&mut self, id: i32, func: i64, line: i32, enabled: bool) -> Result<()> {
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
        ensure!(accepted, "无法修改第 {line} 行的断点");
        Ok(())
    }

    async fn resume(&mut self, id: i32, command: Option<Command>) -> Result<()> {
        let method = match command {
            None => "pldbg_wait_for_breakpoint",
            Some(Command::StepInto) => "pldbg_step_into",
            Some(Command::StepOver) => "pldbg_step_over",
            Some(Command::Continue) => "pldbg_continue",
            _ => anyhow::bail!("未知调试指令"),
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

    async fn select_frame(&mut self, id: i32, depth: i32) -> Result<()> {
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

    async fn snapshot(&mut self, id: i32, selected: i32) -> Result<Stop> {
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
        let (function, line) = active.context("调试目标已退出调用栈")?;
        let source: String = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT left({ext}.pldbg_get_source($1,$2::bigint::oid),524289)"
        )))
        .bind(id)
        .bind(function)
        .fetch_one(&mut self.conn)
        .await?;
        ensure!(
            source.len() <= 524288 && source.lines().count() <= 20000,
            "当前栈帧源码过大"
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
        Ok(Stop {
            function,
            line,
            stack,
            selected,
            source,
            variables,
            breakpoints,
        })
    }

    async fn interact(
        &mut self,
        slot: i32,
        pid: i32,
        call: &Invocation,
        input: Receiver<Command>,
        output: &Sender<Event>,
    ) -> Result<()> {
        let id = self.attach(slot, pid).await?;
        self.resume(id, None).await?;
        for line in &call.breakpoints {
            self.breakpoint(id, call.plan.routine.id, *line, true)
                .await?;
        }
        let mut selected = 0;
        loop {
            let stop = self.snapshot(id, selected).await?;
            let func = stop.function;
            let lines = stop.source.lines().count();
            let depth = stop.stack.iter().map(|f| f.depth).collect::<Vec<_>>();
            let existing = stop.breakpoints.clone();
            output
                .send(Event::Paused(stop))
                .await
                .map_err(|_| anyhow::anyhow!("调试窗口已关闭"))?;
            match input.recv().await? {
                Command::Frame(frame) => {
                    ensure!(depth.contains(&frame), "栈帧不存在");
                    self.select_frame(id, frame).await?;
                    selected = frame;
                }
                Command::Breakpoint { line, enabled } => {
                    ensure!(
                        line > 0 && (line as usize) <= lines && (!enabled || existing.len() < 100),
                        "断点超出源码范围或多于 100 个"
                    );
                    if enabled != existing.contains(&line) {
                        self.breakpoint(id, func, line, enabled).await?;
                    }
                }
                cmd => {
                    if selected != 0 {
                        self.select_frame(id, 0).await?;
                        selected = 0;
                    }
                    self.resume(id, Some(cmd)).await?;
                }
            }
        }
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
        ensure!(sent.unwrap_or(true), "目标会话未响应取消请求");
        Ok(())
    }
}

async fn run(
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
        ready=timeout(Duration::from_secs(12),prepare(db,&call))=>ready.context("准备调试会话超时")??,
    };
    let target = invoke(conn, &call);
    tokio::pin!(target);
    let error = tokio::select! {
        biased;
        _=cancel.cancelled()=>None,
        result=&mut target=>return result.map(Event::Finished),
        result=proxy.interact(slot,pid,&call,input,output)=>{
            // A normal return closes the internal debugger socket before
            // PostgreSQL sends the result and ROLLBACK to the target client.
            if !proxy.paused && let Ok(done)=timeout(Duration::from_secs(2),&mut target).await{
                return done.map(Event::Finished)
            }
            if cancel.is_cancelled(){None}else{result.err()}
        }
        _=sleep(Duration::from_secs(14*60))=>Some(anyhow::anyhow!("调试已超时，已请求中止")),
    };
    let abort = timeout(Duration::from_secs(4), proxy.abort(db, pid, started)).await;
    drop(proxy);
    let ended = timeout(Duration::from_secs(4), &mut target).await;
    if let Some(error) = error {
        return Err(error);
    }
    abort.context("中止超时，已断开调试连接，请核对会话状态")??;
    if let Err(error) = ended.context("已断开调试连接，未收到回滚确认")?
        && error.is::<RollbackUnconfirmed>()
    {
        return Err(error);
    }
    Ok(Event::Stopped)
}
