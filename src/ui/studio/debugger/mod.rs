use dbtools::debugger::{self as debug, Command, Event};

use super::*;
mod source;
mod view;

struct Field {
    name: String,
    ty: String,
    value: Entity<InputState>,
    null: bool,
}

#[derive(Default)]
pub(super) struct Debugger {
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
        if !self.args.is_empty() {
            return;
        }
        if let Some(plan) = &self.plan {
            self.args = plan
                .inputs()
                .map(|arg| Field {
                    name: arg.name.clone(),
                    ty: arg.data_type.clone(),
                    value: text_input("输入字面值", "", w, cx),
                    null: false,
                })
                .collect();
        }
    }
    fn reason(&self, cfg: &ConnectionConfig) -> Option<String> {
        if cfg.read_only {
            return Some("只读连接仅可查看源码".into());
        }
        if let Some(c) = self.catalog.as_ref()
            && !c.available
        {
            return Some(c.status.clone());
        }
        self.plan.as_ref().and_then(|p| p.issue.clone())
    }
    fn completed(&mut self) {
        self.control = None;
        self.stop = None;
        self.stopping = false;
        self.waiting = false;
        self.allow_changes = false;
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
            "正在读取 PL/pgSQL 对象",
            move |cancel| async move {
                let list = debug::catalog(&db).await?;
                anyhow::ensure!(!cancel.is_cancelled(), "已取消");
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
                    Some(Err(err)) => s.error = Some(format!("{err:#}")),
                    None if target.is_some() => {
                        s.error = Some("对象已删除或无权访问，请重新选择".into())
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
            "正在读取函数",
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
                s.debug_event(Event::Failed("调试连接已关闭，请核对服务器状态".into()), cx)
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
                d.stop = Some(stop);
            }
            Event::Finished(text) => d.result = Some(text),
            Event::Failed(error) => self.error = Some(error),
            Event::Stopped => self.message = Some("调试已停止，目标事务已回滚".into()),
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
                self.error = Some("每个函数最多可设置 100 个断点".into());
            } else {
                self.debug_send(Command::Breakpoint { line: n, enabled }, cx);
            }
        } else if !d.live() && !d.breaks.remove(&n) {
            if d.breaks.len() >= 100 {
                self.error = Some("每个函数最多可设置 100 个断点".into());
            } else {
                d.breaks.insert(n);
            }
        }
        cx.notify();
    }
}
