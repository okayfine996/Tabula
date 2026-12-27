use dbtools::debugger::{self as debug, Command, Event};

use super::*;
use crate::i18n::tr;
mod source;
mod view;

struct Field {
    name: String,
    ty: String,
    value: Entity<InputState>,
    null: bool,
}

/// What the expression field is for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Edit {
    Watch,
    Condition(i32),
    Assign { name: String, line: i32 },
}

#[derive(Default)]
pub(super) struct Debugger {
    expression: Option<Entity<InputState>>,
    edit: Option<Edit>,
    conditions: BTreeMap<i32, String>,
    watches: Vec<String>,
    pub(super) target: Option<String>,
    catalog: Option<debug::Catalog>,
    plan: Option<debug::Plan>,
    args: Vec<Field>,
    allow_changes: bool,
    breaks: BTreeSet<i32>,
    view: source::Code,
    stop: Option<debug::Stop>,
    control: Option<debug::Control>,
    waiting: bool,
    stopping: bool,
    confirmation: Option<debug::Invocation>,
    result: Option<String>,
    expanded: Option<usize>,
}

impl Debugger {
    pub(super) fn live(&self) -> bool {
        self.control.is_some()
    }
    fn ready(&self) -> bool {
        self.live() && self.stop.is_some() && !self.waiting && !self.stopping
    }
    fn load(&mut self, plan: Option<debug::Plan>) {
        self.breaks.clear();
        self.conditions.clear();
        self.edit = None;
        self.allow_changes = false;
        self.args.clear();
        self.view = plan
            .as_ref()
            .map(|p| source::Code::new(&p.source))
            .unwrap_or_default();
        self.plan = plan;
        self.result = None;
        self.confirmation = None;
        self.expanded = None;
    }
    fn values(&self, cx: &App) -> Vec<Option<String>> {
        self.args
            .iter()
            .map(|a| (!a.null).then(|| a.value.read(cx).value().to_string()))
            .collect()
    }
    fn build_inputs(&mut self, w: &mut Window, cx: &mut Context<Studio>) {
        if self.expression.is_none() {
            let input = text_input(tr("输入 SQL 表达式"), "", w, cx);
            cx.subscribe_in(&input, w, |s, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    s.debug_apply(cx);
                }
            })
            .detach();
            self.expression = Some(input);
        }
        if !self.args.is_empty() {
            return;
        }
        if let Some(plan) = &self.plan {
            self.args = plan
                .inputs()
                .map(|arg| Field {
                    name: arg.name.clone(),
                    ty: arg.data_type.clone(),
                    value: text_input(tr("输入字面值"), "", w, cx),
                    null: false,
                })
                .collect();
        }
    }
    fn reason(&self, cfg: &ConnectionConfig) -> Option<String> {
        if cfg.read_only {
            return Some(tr("只读连接仅可查看源码").into());
        }
        if let Some(c) = self.catalog.as_ref()
            && !c.available
        {
            return Some(c.status.clone());
        }
        self.plan.as_ref().and_then(|p| p.issue.clone())
    }
    /// Closes the confirmation of a call, or else the expression field.
    fn step_back(&mut self) -> bool {
        self.confirmation.take().is_some() || self.edit.take().is_some()
    }
    fn completed(&mut self) {
        self.control = None;
        self.stop = None;
        self.stopping = false;
        self.waiting = false;
        self.allow_changes = false;
        self.edit = None;
        self.expanded = None;
        if let Some(p) = &self.plan {
            self.view = source::Code::new(&p.source);
        }
    }
}

impl Studio {
    pub(in crate::ui) fn stop_debugger(&self) -> Option<CancellationToken> {
        self.debugger.control.as_ref().map(|c| {
            c.stop();
            c.finished()
        })
    }

    pub(super) fn init_debugger(&mut self, cx: &mut Context<Self>) {
        if self.debugger.live() || self.busy.is_some() {
            return;
        }
        let db = self.source();
        let target = self.debugger.target.take().or_else(|| {
            self.debugger
                .plan
                .as_ref()
                .map(|p| p.routine.signature.clone())
        });
        self.debugger = Debugger::default();
        self.run(
            tr("正在读取函数和过程"),
            move |cancel| async move {
                let list = debug::catalog(&db).await?;
                anyhow::ensure!(!cancel.is_cancelled(), tr("已取消"));
                let selected = match &target {
                    Some(wanted) => list.routines.iter().find(|r| r.signature == *wanted),
                    None => list.routines.first(),
                };
                let plan = if let Some(p) = selected {
                    Some(debug::plan(&db, p.id).await)
                } else {
                    None
                };
                Ok((list, plan, target))
            },
            |s, (list, plan, target), _| {
                s.debugger.catalog = Some(list);
                match plan {
                    Some(Ok(p)) => s.debugger.load(Some(p)),
                    Some(Err(err)) => s.error = Some(error_text(&err)),
                    None if target.is_some() => {
                        s.error = Some(tr("对象已删除或无权访问，请重新选择").into())
                    }
                    None => {}
                }
            },
            cx,
        )
    }

    fn debug_pick(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.debugger.live() || self.busy.is_some() {
            return;
        }
        let Some(r) = self
            .debugger
            .catalog
            .as_ref()
            .and_then(|c| c.routines.get(index))
        else {
            return;
        };
        let id = r.id;
        let db = self.source();
        if self
            .debugger
            .plan
            .as_ref()
            .is_some_and(|p| p.routine.id == id)
        {
            return;
        }
        self.debugger.load(None);
        self.run(
            tr("正在读取函数"),
            move |_| async move { debug::plan(&db, id).await },
            |s, p, _| s.debugger.load(Some(p)),
            cx,
        );
    }

    fn debug_review(&mut self, cx: &mut Context<Self>) {
        let d = &mut self.debugger;
        if self.busy.is_some() || d.live() || d.reason(&self.active.config).is_some() {
            return;
        }
        let Some(plan) = &d.plan else {
            return;
        };
        self.error = None;
        self.message = None;
        d.result = None;
        let values = d.values(cx);
        match plan.check(&values) {
            Ok(()) => {
                d.confirmation = Some(debug::Invocation {
                    plan: plan.clone(),
                    values,
                    allow_changes: d.allow_changes,
                    breakpoints: d.breaks.iter().copied().collect(),
                    conditions: d.conditions.clone(),
                    watches: d.watches.clone(),
                })
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        cx.notify();
    }

    fn debug_run(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some()
            || self.debugger.live()
            || self.debugger.reason(&self.active.config).is_some()
        {
            return;
        }
        let Some(call) = self.debugger.confirmation.take() else {
            return;
        };
        let (control, events, task) = debug::launch(self.source(), call);
        self.debugger.waiting = true;
        self.debugger.control = Some(control);
        self.error = None;
        self.message = None;
        self.runtime.spawn(task);
        cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let finished = !matches!(event, Event::Paused(_));
                if this.update(cx, |s, cx| s.debug_event(event, cx)).is_err() || finished {
                    return;
                }
            }
            let _ = this.update(cx, |s, cx| {
                s.debug_event(
                    Event::Failed(tr("调试连接已关闭，请核对服务器状态").into()),
                    cx,
                )
            });
        })
        .detach();
        cx.notify();
    }

    fn debug_event(&mut self, event: Event, cx: &mut Context<Self>) {
        let d = &mut self.debugger;
        d.waiting = false;
        self.error = None;
        self.message = None;
        if !matches!(event, Event::Paused(_)) {
            d.completed();
        }
        match event {
            Event::Paused(stop) => {
                if d.plan
                    .as_ref()
                    .is_some_and(|p| p.routine.id == stop.function)
                {
                    d.breaks = stop.breakpoints.iter().copied().collect();
                    d.conditions = stop.conditions.clone();
                }
                let same = d.stop.as_ref().is_some_and(|p| p.function == stop.function);
                if !same
                    && d.plan
                        .as_ref()
                        .is_none_or(|p| p.routine.id != stop.function || d.stop.is_some())
                {
                    d.view = source::Code::new(&stop.source);
                }
                if !same || d.stop.as_ref().is_none_or(|p| p.line != stop.line) {
                    d.view.reveal(stop.line);
                    d.expanded = None;
                }
                d.watches = stop.watches.iter().map(|w| w.expression.clone()).collect();
                self.error.clone_from(&stop.note);
                d.stop = Some(stop);
            }
            Event::Finished(text) => d.result = Some(text),
            Event::Failed(error) => self.error = Some(error),
            Event::Stopped => self.message = Some(tr("调试已停止，目标事务已回滚").into()),
        }
        cx.notify();
    }
    fn debug_send(&mut self, cmd: Command, cx: &mut Context<Self>) {
        if self.debugger.ready()
            && let Some(c) = &self.debugger.control
        {
            if c.send(cmd) {
                self.debugger.waiting = true;
                self.error = None;
            }
            cx.notify();
        }
    }
    fn debug_break(&mut self, n: i32, cx: &mut Context<Self>) {
        let d = &mut self.debugger;
        if d.confirmation.is_some() || n < 1 || d.waiting || d.stopping {
            return;
        }
        if let Some(p) = d.stop.as_ref() {
            let enabled = !p.breakpoints.contains(&n);
            if enabled && p.breakpoints.len() >= 100 {
                self.error = Some(tr("每个函数最多可设置 100 个断点").into());
            } else {
                self.debug_send(Command::Breakpoint { line: n, enabled }, cx);
            }
        } else if !d.live() && d.breaks.remove(&n) {
            d.conditions.remove(&n);
            if d.edit == Some(Edit::Condition(n)) {
                d.edit = None;
            }
        } else if !d.live() {
            if d.breaks.len() >= 100 {
                self.error = Some(tr("每个函数最多可设置 100 个断点").into());
            } else {
                d.breaks.insert(n);
            }
        }
        cx.notify();
    }

    fn debug_edit(&mut self, edit: Edit, w: &mut Window, cx: &mut Context<Self>) {
        let d = &mut self.debugger;
        let Some(input) = d.expression.clone() else {
            return;
        };
        let text = match &edit {
            Edit::Watch => String::new(),
            Edit::Condition(line) => d.conditions.get(line).cloned().unwrap_or_default(),
            Edit::Assign { name, line } => d
                .stop
                .iter()
                .flat_map(|stop| &stop.variables)
                .find(|v| v.name == *name && v.line == *line)
                .and_then(|v| v.value.clone())
                .unwrap_or_default(),
        };
        d.edit = Some(edit);
        input.update(cx, |field, cx| {
            field.set_value(text, w, cx);
            field.select_all(w, cx);
        });
        w.focus(input.read(cx).presentation().focus_handle(), cx);
        cx.notify();
    }

    /// Leaves the confirmation of a call or the expression field, and keeps the rest of the setup.
    pub(super) fn dismiss_debug_step(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.debugger.step_back() {
            return false;
        }
        self.error = None;
        w.focus(&self.focus, cx);
        cx.notify();
        true
    }

    fn debug_apply(&mut self, cx: &mut Context<Self>) {
        let d = &mut self.debugger;
        let (Some(edit), Some(input)) = (d.edit.clone(), &d.expression) else {
            return;
        };
        if d.live() && !d.ready() {
            return;
        }
        let raw = input.read(cx).value().to_string();
        let text = raw.trim().to_owned();
        let command = match edit {
            Edit::Assign { name, line } => Command::Assign {
                name,
                line,
                value: raw,
            },
            Edit::Condition(line) if text.is_empty() => Command::Condition {
                line,
                expression: None,
            },
            Edit::Condition(_) | Edit::Watch => {
                if let Err(error) = debug::evaluate::check(&text) {
                    self.error = Some(error.to_string());
                    cx.notify();
                    return;
                }
                match edit {
                    Edit::Condition(line) => Command::Condition {
                        line,
                        expression: Some(text),
                    },
                    _ if d.watches.contains(&text) => {
                        d.edit = None;
                        cx.notify();
                        return;
                    }
                    _ => Command::Watch(text),
                }
            }
        };
        d.edit = None;
        self.debug_command(command, cx);
    }

    /// Sends the command to a paused session, or keeps it for the next one.
    fn debug_command(&mut self, command: Command, cx: &mut Context<Self>) {
        let d = &mut self.debugger;
        if d.live() {
            self.debug_send(command, cx);
            return;
        }
        self.error = None;
        match command {
            Command::Condition { line, expression } => {
                match expression {
                    Some(text) => d.conditions.insert(line, text),
                    None => d.conditions.remove(&line),
                };
            }
            Command::Watch(text) => {
                if let Some(at) = d.watches.iter().position(|w| *w == text) {
                    d.watches.remove(at);
                } else if d.watches.len() >= debug::evaluate::MAX_WATCHES {
                    self.error = Some(tr("监视表达式过多，请先移除一些").into());
                } else {
                    d.watches.push(text);
                }
            }
            Command::StepInto
            | Command::StepOver
            | Command::StepOut
            | Command::Continue
            | Command::Frame(_)
            | Command::Breakpoint { .. }
            | Command::Assign { .. } => (),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{Debugger, Edit};

    #[test]
    fn test_should_leave_only_the_expression_field_and_keep_the_setup() {
        let mut debugger = Debugger {
            edit: Some(Edit::Condition(3)),
            breaks: [3].into(),
            watches: vec!["amount * 2".into()],
            ..Debugger::default()
        };
        assert!(debugger.step_back());
        assert_eq!(debugger.edit, None);
        assert_eq!(debugger.watches, ["amount * 2"]);
        assert!(debugger.breaks.contains(&3));
        assert!(!debugger.step_back(), "nothing is left to close");
    }
}
