//! The part of a debugging session that does not depend on the engine.
use async_channel::{Receiver, Sender};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::{
    error_text::error_text,
    i18n::{tf, tr},
};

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
        let result = match call.plan.language {
            Language::PlPgSql => postgres::run(&db, call, input, &output, cancel).await,
            Language::PlSql => plsql::run(&db, call, input, &output, cancel).await,
        };
        let event = match result {
            Ok(e) => e,
            Err(e) => Event::Failed(error_text(&e)),
        };
        let _ = output.send(event).await;
    })
}

/// A target that stops between statements and can be inspected there.
///
/// A method that resumes the target returns false when the target has ended.
pub(super) trait Debuggee: Send {
    /// Describes the current stop as seen from the selected frame. `None` when the target ended.
    fn snapshot(&mut self, selected: i32) -> impl Future<Output = Result<Option<Stop>>> + Send;
    fn resume(&mut self, command: Command) -> impl Future<Output = Result<bool>> + Send;
    fn select(&mut self, frame: i32) -> impl Future<Output = Result<()>> + Send;
    fn breakpoint(
        &mut self,
        function: i64,
        line: i32,
        enabled: bool,
    ) -> impl Future<Output = Result<()>> + Send;
    fn assign(
        &mut self,
        frame: i32,
        variable: &Variable,
        value: &str,
    ) -> impl Future<Output = Result<()>> + Send;
    fn evaluate(
        &mut self,
        expression: &str,
        variables: &[Variable],
    ) -> impl Future<Output = Result<Option<String>>> + Send;
    /// The expression that is `true` when `expression` holds.
    fn condition(&self, expression: &str) -> String;
}

/// Checks what the user entered, before anything runs.
pub(super) fn check(db: &Source, call: &Invocation) -> Result<()> {
    ensure!(
        !db.driver.editor_transaction().is_open(),
        tr("请先处理当前 SQL 事务")
    );
    call.plan.check(&call.values)?;
    let lines = call.plan.source.lines().count();
    ensure!(
        call.breakpoints.len() <= 100
            && call
                .breakpoints
                .iter()
                .all(|&n| n > 0 && (n as usize) <= lines),
        tr("断点超出源码范围或多于 100 个")
    );
    ensure!(
        call.watches.len() <= evaluate::MAX_WATCHES,
        tr("监视表达式过多")
    );
    call.watches
        .iter()
        .chain(call.conditions.values())
        .try_for_each(|text| evaluate::check(text))?;
    Ok(())
}

pub(super) fn short(text: &str) -> String {
    if text.chars().nth(8192).is_some() {
        format!("{}…", text.chars().take(8192).collect::<String>())
    } else {
        text.into()
    }
}

/// Whether to pause here. A condition that cannot be evaluated pauses and says why.
async fn should_pause(target: &mut impl Debuggee, condition: &str, stop: &mut Stop) -> bool {
    let test = target.condition(condition);
    match target.evaluate(&test, &stop.variables).await {
        Ok(value) => value.as_deref() == Some("true"),
        Err(error) => {
            stop.note = Some(tf!(
                "断点条件无法计算 · {error}",
                "The breakpoint condition cannot be evaluated · {error}",
                error = error_text(&error)
            ));
            true
        }
    }
}

/// Handles a paused target until it ends or the window closes.
pub(super) async fn interact(
    target: &mut impl Debuggee,
    call: &Invocation,
    input: Receiver<Command>,
    output: &Sender<Event>,
) -> Result<()> {
    for line in &call.breakpoints {
        target.breakpoint(call.plan.routine.id, *line, true).await?;
    }
    let mut selected = 0;
    let mut step_out: Option<(usize, usize)> = None;
    let mut watches = call.watches.clone();
    let mut conditions = BTreeMap::from([(call.plan.routine.id, call.conditions.clone())]);
    let mut continuing = false;
    let mut note = None;
    loop {
        let Some(mut stop) = target.snapshot(selected).await? else {
            return Ok(());
        };
        stop.note = note.take();
        stop.conditions = conditions.get(&stop.function).cloned().unwrap_or_default();
        if std::mem::take(&mut continuing)
            && stop.breakpoints.contains(&stop.line)
            && let Some(condition) = stop.conditions.get(&stop.line).cloned()
            && !should_pause(target, &condition, &mut stop).await
        {
            continuing = true;
            if !target.resume(Command::Continue).await? {
                return Ok(());
            }
            continue;
        }
        let func = stop.function;
        let lines = stop.source.lines().count();
        let current_depth = stop.stack.len();
        let stop_line = stop.line;
        let depth = stop.stack.iter().map(|f| f.depth).collect::<Vec<_>>();
        let existing = stop.breakpoints.clone();
        if let Some((target_depth, remaining)) = step_out {
            if current_depth > target_depth && remaining > 0 && !existing.contains(&stop_line) {
                step_out = Some((target_depth, remaining - 1));
                if !target.resume(Command::StepOver).await? {
                    return Ok(());
                }
                continue;
            }
            step_out = None;
        }
        for expression in &watches {
            let value = target.evaluate(expression, &stop.variables).await;
            stop.watches.push(Watch {
                expression: expression.clone(),
                value: value.map_err(|error| error_text(&error)),
            });
        }
        let variables = stop.variables.clone();
        output
            .send(Event::Paused(stop))
            .await
            .map_err(|_| anyhow::anyhow!(tr("调试窗口已关闭")))?;
        match input.recv().await? {
            Command::Frame(frame) => {
                ensure!(depth.contains(&frame), tr("栈帧不存在"));
                target.select(frame).await?;
                selected = frame;
            }
            Command::Breakpoint { line, enabled } => {
                ensure!(
                    line > 0 && (line as usize) <= lines && (!enabled || existing.len() < 100),
                    tr("断点超出源码范围或多于 100 个")
                );
                if enabled != existing.contains(&line) {
                    // Engines differ in which lines they accept.
                    if let Err(error) = target.breakpoint(func, line, enabled).await {
                        note = Some(error_text(&error));
                    }
                }
                if !enabled && let Some(list) = conditions.get_mut(&func) {
                    list.remove(&line);
                }
            }
            Command::Condition { line, expression } => {
                let list = conditions.entry(func).or_default();
                match expression {
                    None => {
                        list.remove(&line);
                    }
                    Some(text) => match evaluate::check(&text) {
                        Err(error) => note = Some(error.to_string()),
                        Ok(()) if !existing.contains(&line) => {
                            note =
                                Some(tf!("第 {line} 行没有断点", "Line {line} has no breakpoint"));
                        }
                        Ok(()) => {
                            list.insert(line, text);
                        }
                    },
                }
            }
            Command::Watch(text) => {
                if let Some(at) = watches.iter().position(|w| *w == text) {
                    watches.remove(at);
                } else if let Err(error) = evaluate::check(&text) {
                    note = Some(error.to_string());
                } else if watches.len() >= evaluate::MAX_WATCHES {
                    note = Some(tr("监视表达式过多，请先移除一些").into());
                } else {
                    watches.push(text);
                }
            }
            Command::Assign { name, line, value } => {
                let variable = variables
                    .iter()
                    .rev()
                    .find(|v| v.name == name && v.line == line);
                note = match variable {
                    None => Some(tf!("找不到变量 {name}", "Variable {name} was not found")),
                    Some(v) if v.constant => Some(tf!(
                        "{name} 是常量，不能修改",
                        "{name} is a constant and cannot be changed"
                    )),
                    Some(_) if value.len() > 8192 || value.contains('\0') => {
                        Some(tr("变量值过长或含有无效字符").into())
                    }
                    Some(variable) => target
                        .assign(selected, variable, &value)
                        .await
                        .err()
                        .map(|error| error_text(&error)),
                };
            }
            Command::StepOut => {
                if selected != 0 {
                    target.select(0).await?;
                    selected = 0;
                }
                step_out = Some((current_depth.saturating_sub(1), 500));
                if !target.resume(Command::StepOver).await? {
                    return Ok(());
                }
            }
            cmd => {
                if selected != 0 {
                    target.select(0).await?;
                    selected = 0;
                }
                step_out = None;
                continuing = cmd == Command::Continue;
                if !target.resume(cmd).await? {
                    return Ok(());
                }
            }
        }
    }
}
