use std::mem::take;

use anyhow::bail;
use dbtools::object::{self, Draft, Event, Kind, Object, Operation, Timing};
use gpui_kit::component::tooltip::Tooltip;

use super::*;
use crate::i18n::{tf, tr};

/// The object the page opens on, and what to do with it there.
#[derive(Clone, Debug)]
pub(in crate::ui) struct Target {
    kind: Kind,
    name: String,
    action: Operation,
}
impl Target {
    /// Shows how the object is defined. Without a name, the first of its kind.
    pub fn show(kind: Kind, name: String) -> Self {
        Self {
            kind,
            name,
            action: Operation::Definition,
        }
    }
    pub fn rename(kind: Kind, name: String) -> Self {
        Self {
            action: Operation::Rename,
            ..Self::show(kind, name)
        }
    }
    /// Shows the statement that drops the object. Nothing runs yet.
    pub fn drop(kind: Kind, name: String) -> Self {
        Self {
            action: Operation::Drop,
            ..Self::show(kind, name)
        }
    }
    /// Shows the statement that refreshes a materialized view. Nothing runs yet.
    pub fn refresh(name: String) -> Self {
        Self {
            action: Operation::Refresh,
            ..Self::show(Kind::Materialized, name)
        }
    }
    pub fn create(kind: Kind) -> Self {
        Self {
            action: Operation::Create,
            ..Self::show(kind, String::new())
        }
    }
}

pub(super) struct Objects {
    draft: Draft,
    action: Operation,
    name: Entity<InputState>,
    filter: Entity<InputState>,
    body: Entity<TextareaState>,
    exec_args: Entity<InputState>,
    seq_start: Entity<InputState>,
    seq_increment: Entity<InputState>,
    event_schedule: Entity<InputState>,
    items: Option<Vec<Object>>,
    columns: Vec<String>,
    selected: Option<usize>,
    definition: Option<String>,
    requested: Option<Target>,
    asks_name: bool,
    offset: usize,
}
const PER_PAGE: usize = 80;
impl Objects {
    pub fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        let body = cx.new(|cx| TextareaState::new(w, cx));
        cx.observe(&body, |_, _, cx| cx.notify()).detach();
        let filter = text_input(tr("筛选名称或所属表"), "", w, cx);
        cx.subscribe(&filter, |s, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                s.object.offset = 0;
                cx.notify()
            }
        })
        .detach();
        Self {
            draft: Draft::new(Kind::Table, String::new()),
            action: Operation::Definition,
            name: text_input(tr("对象名称"), "", w, cx),
            filter,
            body,
            exec_args: text_input(tr("参数列表，例如 42, 'active'"), "", w, cx),
            seq_start: text_input(tr("起点"), "1", w, cx),
            seq_increment: text_input(tr("步长"), "1", w, cx),
            event_schedule: text_input(tr("例如 EVERY 1 DAY"), "EVERY 1 DAY", w, cx),
            columns: vec![],
            items: None,
            selected: None,
            definition: None,
            requested: None,
            asks_name: false,
            offset: 0,
        }
    }
    pub fn preselect(&mut self, target: Target) {
        self.draft.kind = target.kind;
        self.requested = Some(target)
    }
    /// Moves to the field for the name once the page that was opened to ask for it is loaded.
    /// Until then the field is not there.
    pub fn focus_requested_name(&mut self, w: &mut Window, cx: &mut App) {
        if take(&mut self.asks_name) {
            self.ask_name(w, cx);
        }
    }
    /// Moves to the field for the name. A rename starts from the current name.
    fn ask_name(&self, w: &mut Window, cx: &mut App) {
        let current = self
            .active()
            .filter(|_| self.action == Operation::Rename)
            .map(|object| object.name.clone())
            .unwrap_or_default();
        self.name.update(cx, |input, cx| {
            input.set_value(current, w, cx);
            input.select_all(w, cx);
        });
        w.focus(self.name.read(cx).presentation().focus_handle(), cx);
    }
    fn active(&self) -> Option<&Object> {
        self.items.as_ref()?.get(self.selected?)
    }
    fn sql(&self, db: &dbtools::Source, cx: &App) -> anyhow::Result<String> {
        let name = self.name.read(cx).value().to_string();
        match self.action {
            Operation::Create => {
                let mut draft = self.draft.clone();
                draft.name = name;
                draft.body = self.body.read(cx).value().to_string();
                draft.seq_start = self.seq_start.read(cx).value().to_string();
                draft.seq_increment = self.seq_increment.read(cx).value().to_string();
                draft.event_schedule = self.event_schedule.read(cx).value().to_string();
                draft.sql(db)
            }
            Operation::Rename => self
                .active()
                .context(tr("请选择对象"))?
                .rename_sql(db, &name),
            Operation::Drop => self.active().context(tr("请选择对象"))?.drop_sql(db),
            Operation::Execute => {
                let args = self.exec_args.read(cx).value().to_string();
                self.active()
                    .context(tr("请选择例程"))?
                    .execute_sql(db, &args)
            }
            Operation::Refresh => self.active().context(tr("请选择物化视图"))?.refresh_sql(db),
            Operation::Enable => self
                .active()
                .context(tr("请选择对象"))?
                .toggle_enabled_sql(db, true),
            Operation::Disable => self
                .active()
                .context(tr("请选择对象"))?
                .toggle_enabled_sql(db, false),
            Operation::Definition if self.items.as_ref().is_some_and(Vec::is_empty) => {
                bail!(tr("暂无此类对象，可点击“新建”创建"))
            }
            Operation::Definition => self.definition.clone().context(tr("请从左侧选择对象")),
        }
    }
}

/// What to know before the statement below it runs. A long text takes a second line.
fn action_banner(icon: I, text: &'static str) -> Div {
    table_header()
        .h_auto()
        .min_h(px(40.))
        .py_2()
        .child(glyph(icon, 15.).flex_shrink_0())
        .child(div().flex_1().min_w_0().child(text))
}

fn icon(kind: Kind) -> I {
    match kind {
        Kind::Table | Kind::Partition => I::Table2,
        Kind::View | Kind::Materialized => I::PanelsTopLeft,
        Kind::Index => I::ListTree,
        Kind::Function | Kind::Procedure | Kind::Aggregate => I::SquareFunction,
        Kind::Trigger | Kind::Rule => I::Zap,
        Kind::Sequence | Kind::EnumType => I::ListOrdered,
        Kind::Event => I::Clock,
        Kind::Composite | Kind::Domain | Kind::ObjectType => I::Braces,
        Kind::Package | Kind::PackageBody => I::Boxes,
        Kind::Synonym => I::Link,
        Kind::Tablespace => I::HardDrive,
        Kind::Extension | Kind::Schema => I::Boxes,
        Kind::Database => I::Database,
    }
}
impl Studio {
    pub(super) fn start_objects(&mut self, cx: &mut Context<Self>) {
        if self.object.items.is_none() {
            self.reload_objects(cx)
        }
    }
    fn reload_objects(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let db = self.source();
        let namespace = db.namespace.clone();
        let o = &mut self.object;
        let kind = o.draft.kind;
        let requested = o.requested.take();
        let action = requested
            .as_ref()
            .map_or(Operation::Definition, |target| target.action);
        let focus = requested
            .map(|target| target.name)
            .or_else(|| o.active().map(|x| x.display()))
            .unwrap_or_else(|| self.table.clone());
        o.selected = None;
        o.items = None;
        o.action = Operation::Definition;
        o.definition = None;
        o.offset = 0;
        self.run(
            tr("读取对象目录"),
            move |cancel| async move {
                let items = object::list(&db, kind).await?;
                dbtools::check_cancel(&cancel)?;
                Ok(items)
            },
            move |s, items, cx| {
                let exact = items.iter().position(|item| item.is_called(&focus));
                let found = exact.or_else(|| items.iter().position(|item| item.name == focus));
                // Two tables can each have an index with this name.
                let same = items.iter().filter(|item| item.name == focus).count();
                if action == Operation::Drop && exact.is_none() && same > 1 {
                    s.object.items = Some(items);
                    s.error = Some(tf!(
                        "有多个对象名为“{focus}”。请从左侧选择要删除的那个。",
                        "Several objects are named “{focus}”. Select the one to drop on the left."
                    ));
                    return;
                }
                let renames = found
                    .and_then(|i| items.get(i))
                    .is_some_and(|item| item.can_rename(s.kind()));
                // Another object must not be changed in place of one that is not there.
                if found.is_none()
                    && matches!(
                        action,
                        Operation::Rename | Operation::Drop | Operation::Refresh
                    )
                {
                    s.object.items = Some(items);
                    s.error = Some(tf!(
                        "这一类对象里没有“{focus}”。它可能已被改名或删除，或属于其他类型。",
                        "“{focus}” is not among the objects of this kind. It may have been \
                         renamed or dropped, or be of another kind."
                    ));
                    return;
                }
                let idx = found
                    .or_else(|| items.iter().position(|item| item.name == namespace))
                    .or_else(|| (!items.is_empty()).then_some(0));
                s.object.items = Some(items);
                if action == Operation::Create {
                    s.object.asks_name = true;
                    s.start_draft(cx);
                    return;
                }
                if let Some(i) = idx {
                    s.object.offset = i / PER_PAGE * PER_PAGE;
                    s.select_object(i, cx);
                    if matches!(action, Operation::Drop | Operation::Refresh) {
                        s.object.action = action;
                    } else if action == Operation::Rename && renames {
                        s.object.action = action;
                        s.object.asks_name = true;
                    }
                }
            },
            cx,
        )
    }
    fn select_object(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(object) = self
            .object
            .items
            .as_ref()
            .and_then(|v| v.get(index))
            .cloned()
        else {
            return;
        };
        self.object.selected = Some(index);
        self.object.action = Operation::Definition;
        self.object.definition = None;
        let source = self.source();
        self.run(
            tr("读取对象定义"),
            move |cancel| async move {
                let sql = object.definition(&source).await?;
                dbtools::check_cancel(&cancel)?;
                Ok(sql)
            },
            |s, sql, _| s.object.definition = Some(sql),
            cx,
        )
    }
    fn object_columns(&mut self, table: String, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.object.draft.table = table.clone();
        self.object.draft.columns.clear();
        self.object.columns.clear();
        if self.object.draft.kind != Kind::Index || table.is_empty() {
            cx.notify();
            return;
        }
        let db = self.source();
        self.run(
            tr("读取表字段"),
            move |_| async move {
                Ok(db
                    .schema(&table)
                    .await?
                    .columns
                    .into_iter()
                    .map(|c| c.name)
                    .collect())
            },
            |s, fields, _| s.object.columns = fields,
            cx,
        )
    }
    fn object_action(&mut self, action: Operation, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.error = None;
        self.message = None;
        self.object.action = action;
        if matches!(action, Operation::Rename | Operation::Create) {
            self.object.body.update(cx, |t, cx| t.set_value("", w, cx));
            self.object.ask_name(w, cx);
        }
        if action == Operation::Execute {
            w.focus(
                self.object.exec_args.read(cx).presentation().focus_handle(),
                cx,
            );
        }
        if action == Operation::Create {
            self.object
                .seq_start
                .update(cx, |t, cx| t.set_value("1", w, cx));
            self.object
                .seq_increment
                .update(cx, |t, cx| t.set_value("1", w, cx));
            self.object
                .event_schedule
                .update(cx, |t, cx| t.set_value("EVERY 1 DAY", w, cx));
            self.start_draft(cx);
        }
        cx.notify()
    }
    fn start_draft(&mut self, cx: &mut Context<Self>) {
        self.object.action = Operation::Create;
        let table = self
            .objects
            .iter()
            .find(|t| **t == self.table && !self.views.contains(*t))
            .or_else(|| self.objects.iter().find(|t| !self.views.contains(*t)))
            .cloned()
            .unwrap_or_default();
        self.object.draft = Draft::new(self.object.draft.kind, table.clone());
        self.object_columns(table, cx)
    }
    fn object_list(&self, compact: bool, cx: &Context<Self>) -> Div {
        let o = &self.object;
        let needle = o.filter.read(cx).value().to_lowercase();
        let items = o.items.as_deref().unwrap_or_default();
        let hits = items
            .iter()
            .enumerate()
            .filter(|(_, obj)| needle.is_empty() || obj.display().to_lowercase().contains(&needle))
            .collect::<Vec<_>>();
        let count = hits.len();
        let offset = o.offset.min(count.saturating_sub(1) / PER_PAGE * PER_PAGE);
        let namespace = self.source().namespace;
        let mut list = column().p_2().gap_1();
        for &(i, obj) in hits.iter().skip(offset).take(PER_PAGE) {
            let current = o.selected == Some(i) && o.action != Operation::Create;
            list = list.child(
                choice_chip(("object-choice", i), current)
                    .gap_2()
                    .w_full()
                    .h(px(32.))
                    .flex_shrink_0()
                    .child(glyph(icon(obj.kind), 15.))
                    .child(div().truncate().flex_1().child(obj.label(&namespace)))
                    .tooltip({
                        let name = SharedString::from(obj.display());
                        move |w, cx| Tooltip::new(name.clone()).build(w, cx)
                    })
                    .on_click(cx.listener(move |s, _, _, cx| s.select_object(i, cx))),
            );
        }
        if count == 0 && self.busy.is_none() {
            list = list.child(
                caption(if needle.is_empty() {
                    tr("暂无此类对象")
                } else {
                    tr("未找到匹配项")
                })
                .p_2(),
            );
        }
        column()
            .w(px(if self.narrow_pane() {
                148.
            } else if compact {
                191.
            } else {
                235.
            }))
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(line())
            .bg(panel())
            .child(
                div().p_2().child(
                    text_field(&o.filter)
                        .aria_label(tr("筛选对象"))
                        .cleanable(true),
                ),
            )
            .child(side_list(list, panel()))
            .child(
                row()
                    // In line with the icons of the list above.
                    .pl_4()
                    .pr_2()
                    .h(px(38.))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(line())
                    .child(caption(tf!("{count} 项", "Items: {count}")))
                    .child(div().flex_1())
                    .when(count > PER_PAGE, |r| {
                        r.child(
                            icon_btn("objs-prev", I::ChevronLeft, tr("上页"))
                                .disabled(offset == 0)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.object.offset = offset.saturating_sub(PER_PAGE);
                                    cx.notify()
                                })),
                        )
                        .child(caption(format!("{}", offset / PER_PAGE + 1)))
                        .child(
                            icon_btn("objs-next", I::ChevronRight, tr("下页"))
                                .disabled(offset + PER_PAGE >= count)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.object.offset = offset + PER_PAGE;
                                    cx.notify()
                                })),
                        )
                    }),
            )
    }
    /// The columns of the new index in their order. A click on one takes it out.
    fn index_columns(&self, cx: &Context<Self>) -> Div {
        let draft = &self.object.draft;
        let free = self
            .object
            .columns
            .iter()
            .filter(|name| !draft.columns.contains(name))
            .cloned()
            .collect::<Vec<_>>();
        let choices = free.clone();
        row()
            .flex_wrap()
            .gap_2()
            .child(caption(tr("索引字段")))
            .children(draft.columns.iter().map(|name| {
                let column = name.clone();
                Button::new(ElementId::Name(format!("index-column-{name}").into()))
                    .outline()
                    .small()
                    .h(px(30.))
                    .max_w(px(180.))
                    .icon(I::X)
                    .label(name.clone())
                    .tooltip(tf!("移除字段“{name}”", "Remove column “{name}”"))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.object.draft.columns.retain(|name| *name != column);
                        cx.notify()
                    }))
            }))
            .child(choice(
                "index-add",
                145.,
                tr("选择字段"),
                free,
                cx,
                move |s, i, _, _| {
                    if let Some(name) = choices.get(i) {
                        s.object.draft.columns.push(name.clone());
                    }
                },
            ))
            .child(
                switch("unique-index", tr("唯一索引"), draft.unique).on_click(cx.listener(
                    |s, _, _, cx| {
                        s.object.draft.unique = !s.object.draft.unique;
                        cx.notify()
                    },
                )),
            )
    }
    fn create_controls(&self, compact: bool, cx: &Context<Self>) -> Div {
        let o = &self.object;
        let draft = &o.draft;
        let mut input = row().gap_2().child(caption(tr("名称"))).child(
            div()
                .flex_1()
                .child(text_field(&o.name).aria_label(tr("新对象名称"))),
        );
        if draft.needs_table() {
            let tables = self
                .objects
                .iter()
                .filter(|t| {
                    matches!(draft.kind, Kind::View | Kind::Materialized)
                        || !self.views.contains(*t)
                })
                .cloned()
                .collect::<Vec<_>>();
            let choices = tables.clone();
            input = input.child(caption(tr("关联表"))).child(choice(
                "draft-table",
                if compact { 152. } else { 200. },
                draft.table.clone(),
                tables,
                cx,
                move |s, i, _, cx| s.object_columns(choices[i].clone(), cx),
            ));
        }
        let mut controls = column()
            .gap_2()
            .p_3()
            .flex_shrink_0()
            .border_b_1()
            .border_color(line())
            .child(input)
            .when(draft.kind == Kind::Table, |c| {
                c.child(caption(tr("先生成一份简单的建表语句，\
                                    再到查询编辑器中补充字段。要逐个设置字段，\
                                    请用侧栏的“新建表”。")))
            });
        if draft.kind == Kind::Trigger {
            let times = Timing::choices(self.kind());
            controls = controls.child(
                row()
                    .gap_2()
                    .child(caption(tr("触发时机")))
                    .child(choice(
                        "trigger-timing",
                        120.,
                        draft.timing.sql(),
                        times.iter().map(|t| t.sql().to_string()).collect(),
                        cx,
                        move |s, i, _, _| s.object.draft.timing = times[i],
                    ))
                    .child(choice(
                        "trigger-event",
                        120.,
                        draft.event.sql(),
                        Event::ALL.iter().map(|e| e.sql().to_string()).collect(),
                        cx,
                        |s, i, _, _| s.object.draft.event = Event::ALL[i],
                    )),
            );
        }
        if draft.kind == Kind::Index {
            controls = controls.child(self.index_columns(cx));
        }
        if draft.kind == Kind::Sequence {
            controls =
                controls.child(
                    row()
                        .gap_2()
                        .child(caption(tr("起点")))
                        .child(
                            div()
                                .w(px(96.))
                                .child(text_field(&o.seq_start).aria_label(tr("序列起点"))),
                        )
                        .child(caption(tr("步长")))
                        .child(
                            div()
                                .w(px(96.))
                                .child(text_field(&o.seq_increment).aria_label(tr("序列步长"))),
                        )
                        .child(switch("seq-cycle", tr("循环"), draft.seq_cycle).on_click(
                            cx.listener(|s, _, _, cx| {
                                s.object.draft.seq_cycle = !s.object.draft.seq_cycle;
                                cx.notify()
                            }),
                        )),
                );
        }
        if draft.kind == Kind::Event {
            controls = controls.child(
                row()
                    .gap_2()
                    .child(caption(tr("调度表达式")))
                    .child(
                        div()
                            .flex_1()
                            .child(text_field(&o.event_schedule).aria_label(tr("事件调度表达式"))),
                    )
                    .child(
                        switch("event-enabled", tr("创建后启用"), draft.event_enabled).on_click(
                            cx.listener(|s, _, _, cx| {
                                s.object.draft.event_enabled = !s.object.draft.event_enabled;
                                cx.notify()
                            }),
                        ),
                    ),
            );
        }
        if let Some(hint) = draft.body_hint(self.kind()) {
            controls = controls.child(caption(hint)).child(prose_area(
                Textarea::new(&o.body).small().h(px(69.)).aria_label(hint),
            ));
        }
        controls
    }

    pub(super) fn object_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let kinds = Kind::available(self.kind());
        let o = &self.object;
        let kind = o.draft.kind;
        let busy = self.busy.is_some();
        let edit = o.action != Operation::Definition;
        let current = o.active();
        let toolbar = toolbar()
            .child(choice(
                "object-kind",
                168.,
                kind.label(),
                kinds.iter().map(|k| k.label().into()).collect(),
                cx,
                move |s, i, w, cx| {
                    s.object.filter.update(cx, |t, cx| t.set_value("", w, cx));
                    s.object.draft.kind = kinds[i];
                    s.object.selected = None;
                    s.reload_objects(cx);
                },
            ))
            .child(
                tool("create-object", I::Plus, tr("新建"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| s.object_action(Operation::Create, w, cx))),
            )
            .child(div().flex_1())
            .when(edit, |bar| {
                bar.child(
                    tool(
                        "cancel-object",
                        I::ArrowLeft,
                        if current.is_some() {
                            tr("返回定义")
                        } else {
                            tr("返回")
                        },
                    )
                    .disabled(busy)
                    .on_click(
                        cx.listener(|s, _, w, cx| s.object_action(Operation::Definition, w, cx)),
                    ),
                )
            })
            .when(!edit && current.is_some_and(|v| v.can_execute()), |bar| {
                bar.child(
                    tool("execute-object", I::Play, tr("运行"))
                        .disabled(busy)
                        .on_click(
                            cx.listener(|s, _, w, cx| s.object_action(Operation::Execute, w, cx)),
                        ),
                )
            })
            .when(
                !edit && current.is_some_and(|v| v.can_refresh(self.kind())),
                |bar| {
                    bar.child(
                        tool("refresh-mview", I::RefreshCw, tr("刷新数据"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.object_action(Operation::Refresh, w, cx)
                            })),
                    )
                },
            )
            .when(
                !edit && current.is_some_and(|v| v.can_toggle_enabled(self.kind())),
                |bar| {
                    let enabled = current.and_then(Object::is_enabled);
                    bar.when(enabled != Some(true), |bar| {
                        bar.child(
                            tool("enable-object", I::Zap, tr("启用"))
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.object_action(Operation::Enable, w, cx)
                                })),
                        )
                    })
                    .when(enabled != Some(false), |bar| {
                        bar.child(
                            tool("disable-object", I::Pause, tr("停用"))
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.object_action(Operation::Disable, w, cx)
                                })),
                        )
                    })
                },
            )
            .when(
                !edit && current.is_some_and(|v| v.can_rename(self.kind())),
                |bar| {
                    bar.child(
                        tool("rename-object", I::Pencil, tr("重命名"))
                            .disabled(busy)
                            .on_click(
                                cx.listener(|s, _, w, cx| {
                                    s.object_action(Operation::Rename, w, cx)
                                }),
                            ),
                    )
                },
            )
            .when(
                !edit
                    && current.is_some_and(|item| {
                        matches!(item.kind, Kind::Function | Kind::Procedure)
                            && match self.kind() {
                                DatabaseKind::Postgres => item.description == "plpgsql",
                                kind => dbtools::debugger::supported(kind),
                            }
                    }),
                |bar| {
                    bar.child(
                        tool("debug-object", I::Bug, tr("调试"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, w, cx| {
                                if let Some(item) = s.object.active() {
                                    s.debugger.target =
                                        Some(if *s.kind() == DatabaseKind::Postgres {
                                            format!("{}({})", item.name, item.arguments)
                                        } else {
                                            item.name.clone()
                                        });
                                    s.change_page(Page::Debugger, w, cx);
                                }
                            })),
                    )
                },
            )
            .when(!edit && current.is_some(), |bar| {
                bar.child(
                    tool("drop-object", I::Trash, by_locale(tr("删除…"), "Drop…"))
                        .disabled(busy)
                        .on_click(
                            cx.listener(|s, _, w, cx| s.object_action(Operation::Drop, w, cx)),
                        ),
                )
            })
            .child(
                icon_btn("object-reload", I::RefreshCw, tr("重新载入"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| s.reload_objects(cx))),
            );
        let mut content = column().flex_1().h_full().overflow_hidden();
        match o.action {
            Operation::Definition => {
                if let Some(item) = current {
                    content = content.child(
                        table_header()
                            .h(px(40.))
                            .child(
                                heading(icon(kind), item.label(&self.source().namespace))
                                    .truncate(),
                            )
                            .child(div().flex_1())
                            .child(caption(item.description.clone()).truncate()),
                    )
                }
            }
            Operation::Create => content = content.child(self.create_controls(compact, cx)),
            Operation::Drop => {
                content = content.child(
                    action_banner(
                        I::TriangleAlert,
                        tr("删除可能影响关联对象。执行前请确认已有可用的备份。"),
                    )
                    .bg(faint_danger())
                    .text_color(danger()),
                )
            }
            Operation::Rename => {
                content = content.child(
                    row().p_3().gap_2().child(caption(tr("新名称"))).child(
                        div()
                            .flex_1()
                            .child(text_field(&o.name).aria_label(tr("新名称"))),
                    ),
                )
            }
            Operation::Execute => {
                content = content.child(
                    row().p_3().gap_2().child(caption(tr("参数"))).child(
                        div()
                            .flex_1()
                            .child(text_field(&o.exec_args).aria_label(tr("例程执行参数"))),
                    ),
                )
            }
            Operation::Refresh => {
                content = content.child(action_banner(
                    I::RefreshCw,
                    tr("将刷新物化视图数据。请确认当前负载允许执行刷新语句。"),
                ))
            }
            Operation::Enable | Operation::Disable => {
                let text = if o.action == Operation::Enable {
                    tr("启用当前对象。执行前请检查 SQL 预览。")
                } else {
                    tr("禁用当前对象。执行后将暂时停止触发或调度。")
                };
                content = content.child(action_banner(
                    if o.action == Operation::Enable {
                        I::Zap
                    } else {
                        I::Pause
                    },
                    text,
                ))
            }
        }
        let sql = self.object.sql(&self.source(), cx);
        let preview = match &sql {
            Ok(sql) => self.sql_preview(sql, w, cx),
            Err(e) => blank(
                icon(kind),
                if busy {
                    tr("正在载入")
                } else {
                    tr("SQL 预览")
                },
                if busy { String::new() } else { e.to_string() }.as_str(),
            ),
        };
        content = content.child(preview);
        column()
            .flex_1()
            .overflow_hidden()
            .child(toolbar)
            .child(
                row()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.object_list(compact, cx))
                    .child(content),
            )
            .child(self.sql_actions(sql.ok(), "object.sql", cx))
    }
}
