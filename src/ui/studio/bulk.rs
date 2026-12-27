use dbtools::{
    bulk::{Batch, MAX_TABLES, Options},
    transfer::Method,
};

use super::*;
use crate::i18n::{count_text, list_separator, rows_text, tf, tr};

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Tables,
    Changes(usize),
    Sql,
}

pub(super) struct Bulk {
    rules: Options,
    prefix: Entity<InputState>,
    suffix: Entity<InputState>,
    selecting: bool,
    batch: Option<Arc<Batch>>,
    view: View,
    confirmed: bool,
    finished: bool,
}
impl Bulk {
    pub(super) fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            rules: Options::default(),
            prefix: text_input(tr("可选前缀"), "copy_", w, cx),
            suffix: text_input(tr("可选后缀"), "", w, cx),
            selecting: false,
            batch: None,
            view: View::Tables,
            confirmed: false,
            finished: false,
        }
    }
    pub(super) fn options(&self, cx: &App) -> Options {
        let mut options = self.rules.clone();
        options.prefix = self.prefix.read(cx).value().trim().into();
        options.suffix = self.suffix.read(cx).value().trim().into();
        options
    }
}

impl Studio {
    fn bulk_tables(&self) -> Vec<String> {
        self.objects
            .iter()
            .filter(|name| !self.views.contains(*name))
            .cloned()
            .collect()
    }
    pub(super) fn init_bulk(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.bulk.selecting = false;
        self.bulk.batch = None;
        self.bulk.confirmed = false;
        self.bulk.rules.delete = false;
        let names = self.bulk_tables();
        if self.bulk.rules.tables.is_empty() {
            self.bulk.rules.tables = names.into_iter().take(MAX_TABLES).collect();
        } else {
            self.bulk.rules.tables.retain(|t| names.contains(t));
        }
        self.init_transfer(w, cx);
    }
    fn choose_bulk(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let names = self.bulk_tables();
        self.picker.clear_filter(w, cx);
        self.picker
            .set(names, self.bulk.rules.tables.clone(), MAX_TABLES);
        self.bulk.selecting = true;
        self.error = None;
        self.message = None;
        cx.notify()
    }
    fn preview_bulk(&mut self, cx: &mut Context<Self>) {
        let Some(dest) = self.transfer.target.clone() else {
            return;
        };
        let rules = self.bulk.options(cx);
        let source = self.source();
        self.run(
            tr("正在比较所选表"),
            move |cancel| async move { rules.prepare(&source, dest, &cancel).await },
            |s, plan, _| {
                s.bulk.batch = Some(Arc::new(plan));
                s.bulk.view = View::Tables;
                s.bulk.confirmed = false;
                s.bulk.finished = false;
            },
            cx,
        )
    }
    fn commit_bulk(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = self.bulk.batch.clone() else {
            return;
        };
        if self.busy.is_some() || self.bulk.finished || batch.destination.read_only || batch.empty()
        {
            return;
        }
        if !self.bulk.confirmed {
            self.bulk.confirmed = true;
            cx.notify();
            return;
        }
        self.bulk.confirmed = false;
        self.bulk.finished = true;
        let active = Arc::ptr_eq(&batch.destination.db.driver, &self.active.driver);
        let tables = batch
            .plans
            .iter()
            .filter(|p| !p.is_empty())
            .map(|p| p.table.name.clone())
            .collect::<Vec<_>>();
        let summary = batch.summary();
        self.writing = true;
        self.run(
            tr("正在写入目标库"),
            move |_| async move { batch.apply().await },
            move |s, _, cx| {
                s.message = Some(tf!("已完成 · {summary}", "Completed · {summary}"));
                for name in &tables {
                    s.transfer.note_created(name);
                }
                if active {
                    s.objects.extend(tables.iter().cloned());
                    s.objects.sort();
                    s.objects.dedup();
                    let selected = s
                        .owner
                        .upgrade()
                        .and_then(|ws| ws.read(cx).selected_table.lock().clone())
                        .filter(|n| tables.contains(n));
                    if let Some(n) = selected.as_ref().or(tables.first()) {
                        s.data_changed(n, cx);
                    }
                }
            },
            cx,
        );
    }
    fn bulk_rules(&self, compact: bool, cx: &Context<Self>) -> Div {
        let options = &self.bulk.rules;
        let mut bar = wrapping_toolbar();
        for (i, (method, name)) in [
            (Method::Create, tr("新建表")),
            (Method::Append, tr("追加数据")),
            (Method::Sync, tr("比较与同步")),
        ]
        .into_iter()
        .enumerate()
        {
            bar = bar.child(
                choice_chip(("bulk-method", i), options.method == method)
                    .child(name)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.busy.is_some() {
                            return;
                        }
                        s.bulk.rules.method = method;
                        s.bulk.rules.schema_only = false;
                        s.bulk.rules.delete = false;
                        s.bulk.rules.create_missing = false;
                        s.bulk.rules.insert = true;
                        s.bulk.rules.update = true;
                        s.error = None;
                        s.message = None;
                        cx.notify()
                    })),
            );
        }
        let limits = [1000, 10000, 50000, 100000];
        bar = bar.child(div().flex_1()).child(
            row()
                .gap_2()
                .flex_shrink_0()
                .child(caption(tr("每表上限")))
                .child(choice(
                    "bulk-limit",
                    128.,
                    rows_text(options.limit),
                    limits.iter().map(rows_text).collect(),
                    cx,
                    move |s, i, _, _| s.bulk.rules.limit = limits[i],
                )),
        );
        let count = options.tables.len();
        let title = options
            .tables
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join(list_separator());
        let title = if count > 5 {
            tf!("{title} 等", "{title} and more")
        } else {
            title
        };
        let tables = section()
            .child(
                row()
                    .gap_2()
                    .child(heading(
                        I::Table2,
                        tf!("源表 · {count} 张", "Source tables · {count}"),
                    ))
                    .child(cell(0., title).text_color(muted()))
                    .child(
                        tool("select-bulk", I::ListChecks, tr("选择表"))
                            .on_click(cx.listener(|s, _, w, cx| s.choose_bulk(w, cx))),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .child(caption(tr("目标表名")))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(text_field(&self.bulk.prefix).aria_label(tr("目标表前缀"))),
                    )
                    .child(caption(tr("+  原表名  +")))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(text_field(&self.bulk.suffix).aria_label(tr("目标表后缀"))),
                    ),
            );
        let mut rules = section().child(heading(I::GitMerge, tr("传输规则")));
        let mut flags = row().flex_wrap().gap_2().ml_neg_2();
        let mut items = Vec::new();
        match options.method {
            Method::Create => items.push((0, tr("仅复制结构"), options.schema_only)),
            Method::Sync => items.extend([
                (2, tr("新增缺失行"), options.insert),
                (3, tr("更新差异行"), options.update),
                (4, tr("删除目标独有行"), options.delete),
                (5, tr("新建缺少的表"), options.create_missing),
            ]),
            Method::Append => (),
        }
        if options.method == Method::Create {
            items.push((1, tr("复制所选表之间的外键"), options.foreign_keys))
        }
        for (id, label, on) in items {
            flags = flags.child(
                if id == 4 {
                    danger_switch(("bulk-rule", id as usize), label, on)
                } else {
                    switch(("bulk-rule", id as usize), label, on)
                }
                .on_click(cx.listener(move |s, _, _, cx| {
                    if s.busy.is_some() {
                        return;
                    }
                    let rules = &mut s.bulk.rules;
                    match id {
                        0 => rules.schema_only = !on,
                        1 => rules.foreign_keys = !on,
                        2 => {
                            rules.insert = !on;
                            if on {
                                rules.create_missing = false;
                            }
                        }
                        3 => rules.update = !on,
                        4 => rules.delete = !on,
                        _ => {
                            rules.create_missing = !on;
                            if !on {
                                rules.insert = true;
                            }
                        }
                    }
                    cx.notify()
                })),
            )
        }
        if options.method != Method::Append {
            rules = rules.child(flags);
        }
        if options.create_missing && options.method == Method::Sync {
            rules = rules.child(
                row().child(
                    leading_switch(
                        "bulk-missing-links",
                        tr("新表复制所选外键"),
                        options.foreign_keys,
                    )
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.bulk.rules.foreign_keys = !s.bulk.rules.foreign_keys;
                        cx.notify()
                    })),
                ),
            );
        }
        rules = rules.child(caption(match options.method {
            Method::Create => tr("保留主键和非空约束，不同数据库之间会转换字段类型。默认值、\
                                  自增属性、索引和触发器需单独迁移。"),
            Method::Append => tr("按字段名匹配并追加到已有表。任一表写入冲突将回滚整批数据。"),
            Method::Sync => tr("按目标表主键比较同名字段。先写入父表，删除时先处理子表。\
                                未映射的目标字段保留原值。"),
        }));
        let ready = count > 0 && self.transfer.target.is_some() && self.busy.is_none();
        column()
            .flex_1()
            .overflow_hidden()
            .child(bar)
            .child(scroll_body(
                column()
                    .child(self.endpoint_controls(compact, cx))
                    .child(tables)
                    .child(rules),
            ))
            .child(
                footer()
                    .child(footer_note(tr("预览不会修改目标库")))
                    .child(
                        tool("schedule-bulk", I::Clock, tr("加入批处理"))
                            .disabled(!ready || self.bulk.rules.delete)
                            .on_click(cx.listener(|s, _, w, cx| {
                                let Some(target) = &s.transfer.config else {
                                    return;
                                };
                                let options = s.bulk.options(cx);
                                let target = match dbtools::jobs::Binding::try_from(target) {
                                    Ok(binding) => binding,
                                    Err(error) => {
                                        s.error = Some(error.to_string());
                                        cx.notify();
                                        return;
                                    }
                                };
                                s.add_job_action(
                                    dbtools::jobs::Action::Transfer { target, options },
                                    w,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        action_btn("preview-bulk", I::ListChecks, tr("比较并预览"))
                            .disabled(!ready)
                            .on_click(cx.listener(|s, _, _, cx| s.preview_bulk(cx))),
                    ),
            )
    }
    pub(super) fn bulk_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.bulk.selecting {
            return column()
                .flex_1()
                .overflow_hidden()
                .child(self.table_picker(cx))
                .child(
                    footer()
                        .child(footer_note(tr("只选择需要传输的表")))
                        .child(
                            tool("cancel-bulk-tables", I::X, tr("取消")).on_click(cx.listener(
                                |s, _, _, cx| {
                                    s.bulk.selecting = false;
                                    cx.notify()
                                },
                            )),
                        )
                        .child(
                            action_btn("use-bulk-tables", I::Check, tr("使用所选表"))
                                .disabled(self.picker.empty())
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.bulk.rules.tables = s.picker.selection();
                                    s.bulk.selecting = false;
                                    cx.notify()
                                })),
                        ),
                );
        }
        let Some(batch) = self.bulk.batch.clone() else {
            return self.bulk_rules(compact, cx);
        };
        self.bulk_review(batch, compact, w, cx)
    }
}

impl Studio {
    fn bulk_review(
        &mut self,
        batch: Arc<Batch>,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let page = self.bulk.view;
        // Half a window has no room for every count. The summary above the table keeps the
        // rows that do not change.
        let brief = self.half_width();
        let count_width = if brief { 56. } else { 64. };
        let counts = batch.counts();
        let sum = batch.summary();
        let confirming = self.bulk.confirmed;
        let busy = self.busy.is_some();
        // What can go wrong stays in view while the data is written, and after a failure.
        let succeeded = self.bulk.finished && !busy && self.error.is_none();
        let locked = batch.empty() || busy || batch.destination.read_only || self.bulk.finished;
        let mut heading_row = toolbar()
            .child(
                tool(
                    "bulk-back",
                    I::ArrowLeft,
                    if matches!(page, View::Tables) {
                        tr("返回设置")
                    } else {
                        tr("全部表")
                    },
                )
                .disabled(busy)
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.bulk.confirmed = false;
                    if page == View::Tables {
                        s.bulk.batch = None;
                        s.message = None;
                        s.error = None
                    } else {
                        s.bulk.view = View::Tables
                    }
                    cx.notify()
                })),
            )
            .child(separator())
            .child(caption(tr("目标")))
            .child(cell(0., batch.destination.label.clone()).font_semibold());
        if batch.destination.read_only {
            heading_row = heading_row.child(caption(tr("只读")).text_color(warning()));
        }
        let header = heading_row.when(!batch.empty(), |heading| {
            heading.child(
                switch("bulk-sql", "SQL", page == View::Sql).on_click(cx.listener(
                    move |s, _, _, cx| {
                        s.bulk.confirmed = false;
                        s.bulk.view = if page == View::Sql {
                            View::Tables
                        } else {
                            View::Sql
                        };
                        cx.notify()
                    },
                )),
            )
        });
        let mut body = column().flex_1().overflow_hidden().child(header);
        let commits_tables =
            !batch.destination.db.kind.info().transactional_ddl && counts.creates > 0;
        match page {
            View::Sql => {
                let code = batch.sql(120);
                body = body
                    .child(
                        section()
                            .child(heading(I::SquareTerminal, tr("执行顺序")))
                            .child(caption(tr(
                                "显示前 120 条语句，长内容已截断。保存 SQL 可查看全部语句。"
                            ))),
                    )
                    .child(self.sql_preview(&code.chars().take(65536).collect::<String>(), w, cx))
            }
            View::Tables => {
                let mut notes = Vec::new();
                if counts.links > 0 {
                    notes.push(tf!("新表外键 {}", "New foreign keys: {}", counts.links));
                }
                if !batch.warnings.is_empty() {
                    notes.push(tf!("{} 条提示", "Notices: {}", batch.warnings.len()));
                }
                let mut summary = section().child(heading(I::ListChecks, sum.clone()));
                if !notes.is_empty() {
                    summary = summary.child(caption(notes.join(" · ")));
                }
                if commits_tables && !succeeded {
                    summary = summary.child(
                        caption(tr(
                            "此数据库会单独提交建表操作。若数据写入失败，新建的空表会保留。"
                        ))
                        .text_color(warning()),
                    )
                }
                let mut list = column();
                if !batch.warnings.is_empty() {
                    let mut warning_list = section();
                    for text in batch.warnings.iter().take(200) {
                        warning_list =
                            warning_list.child(caption(text.clone()).text_color(warning()));
                    }
                    list = list.child(warning_list)
                }
                for (i, plan) in batch.plans.iter().enumerate() {
                    let count = |n: usize| {
                        cell(count_width, count_text(n)).text_color(if n > 0 {
                            ink()
                        } else {
                            muted()
                        })
                    };
                    list =
                        list.child(
                            table_row()
                                .id(("bulk-table", i))
                                .map(pressable)
                                .cursor_pointer()
                                .hover(|r| r.bg(hover()))
                                .child(cell(34., (i + 1).to_string()).text_color(muted()))
                                .child(cell(0., plan.table.name.clone()).font_medium())
                                .child(
                                    cell(
                                        count_width,
                                        if plan.create.is_some() {
                                            tr("新建")
                                        } else if plan.is_empty() {
                                            tr("跳过")
                                        } else {
                                            tr("写入")
                                        },
                                    )
                                    .text_color(if plan.is_empty() { muted() } else { accent() }),
                                )
                                .child(count(plan.inserts))
                                .child(count(plan.updates))
                                .child(
                                    count(plan.deletes)
                                        .when(plan.deletes > 0, |c| c.text_color(danger())),
                                )
                                .when(!brief, |r| {
                                    r.child(count(plan.unchanged)).child(count(plan.retained))
                                })
                                .child(glyph(I::ChevronRight, 14.).text_color(muted()))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.bulk.view = View::Changes(i);
                                    s.bulk.confirmed = false;
                                    cx.notify()
                                })),
                        );
                }
                let mut head = table_header()
                    .child(cell(34., "#"))
                    .child(cell(0., tr("目标表")));
                let labels = [
                    tr("操作"),
                    tr("新增"),
                    tr("更新"),
                    tr("删除"),
                    tr("相同"),
                    tr("保留"),
                ];
                for label in labels.into_iter().take(if brief { 4 } else { 6 }) {
                    head = head.child(cell(count_width, label))
                }
                body = body
                    .child(summary)
                    .child(head.child(div().w(px(14.))))
                    .child(scroll_body(list));
            }
            View::Changes(index) => {
                let plan = &batch.plans[index];
                let width = if compact { 110. } else { 164. };
                // New rows have no earlier value to show.
                let compare = plan.updates > 0 || plan.deletes > 0;
                let value = || {
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal()
                        .overflow_hidden()
                };
                let mut list = column();
                if let Some(sql) = plan.create.as_ref() {
                    list = list.child(
                        section().child(
                            div()
                                .font_family(mono_font())
                                .text_size(px(12.))
                                .child(sql.clone()),
                        ),
                    );
                }
                if !plan.differences.is_empty() {
                    list = list.child(
                        table_header()
                            .child(cell(60., tr("操作")))
                            .child(cell(width, tr("主键 / 行")))
                            .when(compare, |r| r.child(cell(0., tr("原值"))))
                            .child(cell(0., tr("写入值"))),
                    );
                    for item in &plan.differences {
                        list = list.child(
                            table_row()
                                .h_auto()
                                .min_h(px(36.))
                                .py_2()
                                .child(cell(60., tr(item.action)).text_color(
                                    if item.action == "删除" {
                                        danger()
                                    } else {
                                        accent()
                                    },
                                ))
                                .child(cell(width, item.key.clone()))
                                .when(compare, |r| {
                                    r.child(value().text_color(muted()).child(item.before.clone()))
                                })
                                .child(value().child(item.after.clone())),
                        );
                    }
                } else if plan.create.is_none() {
                    list = list.child(section().child(caption(tr("所选范围内没有变更。"))));
                }
                body = body
                    .child(
                        section()
                            .child(heading(I::Table2, plan.table.name.clone()))
                            .child(caption(plan.summary())),
                    )
                    .child(scroll_body(list));
            }
        }
        if confirming {
            body = body.child(
                column()
                    .p_4()
                    .gap_1()
                    .bg(faint_danger())
                    .child(div().font_semibold().text_color(danger()).child(tf!(
                        "确认写入 {}？",
                        "Write to {}?",
                        batch.destination.label
                    )))
                    .child(caption(sum))
                    .when(commits_tables, |b| {
                        b.child(caption(tr("建表语句无法随数据事务一起回滚。")))
                    }),
            )
        }
        let mut foot = footer();
        if confirming {
            foot =
                foot.child(div().flex_1())
                    .child(tool("bulk-cancel", I::X, tr("取消")).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.bulk.confirmed = false;
                            cx.notify()
                        },
                    )));
        } else {
            let note = if self.bulk.finished {
                tr("请重新比较以获取最新状态")
            } else if batch.empty() {
                tr("没有待执行的变更")
            } else {
                match page {
                    View::Tables => tr("点击表名查看差异"),
                    View::Changes(_) => tr("每表最多展示 200 条差异"),
                    View::Sql => tr("以目标库的 SQL 方言生成"),
                }
            };
            foot = foot
                .child(
                    tool("save-bulk", I::FileDown, tr("保存 SQL"))
                        .disabled(busy || batch.empty())
                        .on_click(cx.listener({
                            let batch = batch.clone();
                            move |s, _, _, cx| {
                                s.save_text("transfer.sql", batch.sql(usize::MAX), cx)
                            }
                        })),
                )
                .child(footer_note(note));
        }
        if self.bulk.finished && !busy {
            let (icon, label) = if succeeded {
                (I::Check, tr("完成"))
            } else {
                (I::X, tr("关闭"))
            };
            return body.child(foot.child(
                tool("bulk-close", icon, label).on_click(cx.listener(|s, _, _, cx| s.close(cx))),
            ));
        }
        body.child(
            foot.child(
                action_btn(
                    "bulk-execute",
                    I::DatabaseZap,
                    if confirming {
                        tr("确认写入全部")
                    } else {
                        tr("应用全部变更…")
                    },
                )
                .disabled(locked)
                .when(confirming, |button| button.danger())
                .on_click(cx.listener(|s, _, _, cx| s.commit_bulk(cx))),
            ),
        )
    }
}
