use dbtools::changes::{Destination, Plan};

use super::*;

pub(super) struct Review {
    plan: Arc<Plan>,
    sql: bool,
    confirm: bool,
    finished: bool,
}

impl Studio {
    pub(super) fn active_destination(&self) -> Destination {
        let c = &self.active.config;
        Destination {
            db: self.source(),
            label: super::transfer::connection_label(c),
            read_only: c.read_only,
        }
    }

    pub(super) fn review_plan(&mut self, plan: Plan) {
        self.review = Some(Review {
            plan: Arc::new(plan),
            confirm: false,
            sql: false,
            finished: false,
        });
    }
    fn confirm_plan(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(r) = &mut self.review else { return };
        if r.finished || r.plan.is_empty() || r.plan.target.read_only {
            return;
        }
        if !r.confirm {
            r.confirm = true;
            cx.notify();
            return;
        }
        r.confirm = false;
        // Every apply consumes the preview, even if the result is uncertain.
        // A network error must never invite an accidental retry of an append.
        r.finished = true;
        let plan = r.plan.clone();
        let name = plan.table.name.clone();
        let active = Arc::ptr_eq(&self.active.driver, &plan.target.db.driver);
        let summary = plan.summary();
        let target = plan.title();
        self.writing = true;
        self.run(
            "正在提交事务",
            move |_| async move { plan.apply().await },
            move |s, _, cx| {
                s.message = Some(format!("已写入 {target} · {summary}"));
                if active {
                    if !s.objects.contains(&name) {
                        s.objects.push(name.clone());
                        s.objects.sort();
                    }
                    s.dictionary.report = None;
                    s.profile.report = None;
                    let _ = s.owner.update(cx, |ws, cx| {
                        if ws
                            .active
                            .as_ref()
                            .is_some_and(|a| Arc::ptr_eq(&a.driver, &s.active.driver))
                        {
                            ws.reload_catalog(false, cx);
                            let refresh = ws.grid_query
                                && ws.selected_table.lock().as_deref() == Some(name.as_str());
                            if refresh {
                                ws.grid_total_rows = None;
                                ws.change_page(0, cx);
                            }
                            *ws.notice.lock() = format!("已写入 {target} · {summary}");
                            cx.notify()
                        }
                    });
                }
                if s.page == Page::Transfer {
                    s.transfer.note_created(&name);
                }
            },
            cx,
        )
    }

    pub(super) fn review_body(&self, r: &Review, compact: bool, cx: &Context<Self>) -> Div {
        let plan = &r.plan;
        let blocked = plan.is_empty() || r.finished || self.busy.is_some() || plan.target.read_only;
        let title = plan.title();
        let mut content = column().flex_1().overflow_hidden().child(
            toolbar()
                .child(
                    tool("back-plan", I::ArrowLeft, "返回设置")
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.review = None;
                            s.message = None;
                            s.error = None;
                            cx.notify();
                        })),
                )
                .child(separator())
                .child(caption("目标"))
                .child(cell(0., title.clone()).font_semibold())
                .when(plan.target.read_only, |b| {
                    b.child(caption("只读目标").text_color(warning()))
                })
                .child(
                    switch("review-sql", "SQL", r.sql).on_click(cx.listener(|s, _, _, cx| {
                        if let Some(r) = &mut s.review {
                            r.sql = !r.sql;
                        }
                        cx.notify()
                    })),
                ),
        );
        let mut stats = section().child(heading(I::ListChecks, plan.summary()));
        if plan.create.is_some() {
            stats = stats.child(caption(
                "新表包含可移植的字段类型、主键和非空约束。默认值、自增属性、外键、\
                 索引和触发器不会复制。",
            ));
            if plan.target.db.kind == DatabaseKind::Mysql {
                stats = stats.child(
                    caption("MySQL 会单独提交建表操作。如果传输失败，已创建的空表仍会保留。")
                        .text_color(warning()),
                );
            }
        }
        if plan.data.is_some() && plan.updates > 0 {
            stats = stats.child(
                caption("原表脱敏将覆盖现有值。用于核对冲突的 SQL 和本地执行日志可能包含原始值。")
                    .text_color(danger()),
            );
        }
        if plan.deletes > 0 {
            stats = stats.child(
                caption(format!(
                    "即将从目标表删除 {} 条记录，请先核对差异及外键级联规则。",
                    plan.deletes
                ))
                .text_color(danger()),
            );
        }
        content = content.child(stats);
        if r.sql {
            content = content.child(scroll_body(
                column()
                    .p_4()
                    .gap_3()
                    .child(caption("显示前 100 条语句，保存文件可查看全部内容。"))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_family(mono_font())
                            .text_color(subtext())
                            .child(plan.sql(100).chars().take(65536).collect::<String>()),
                    ),
            ));
        } else if plan.is_empty() {
            content = content.child(blank(
                I::CircleCheck,
                "没有待执行的变更",
                "源数据和目标表在所选同步范围内一致。",
            ));
        } else {
            let width = if compact { 130. } else { 176. };
            let mut list = column();
            for change in &plan.differences {
                let tone = match change.action {
                    "删除" => danger(),
                    "更新" => info(),
                    _ => accent(),
                };
                list = list.child(
                    table_row()
                        .h_auto()
                        .min_h(px(38.))
                        .py_2()
                        .child(cell(45., change.action).text_color(tone).font_medium())
                        .child(cell(width, change.key.clone()).font_medium())
                        .child(
                            div()
                                .flex_1()
                                .text_color(muted())
                                .child(change.before.clone()),
                        )
                        .child(div().flex_1().child(change.after.clone())),
                );
            }
            content = content
                .child(
                    table_header()
                        .child(cell(45., "操作"))
                        .child(cell(width, "主键 / 行"))
                        .child(cell(0., "目标原值"))
                        .child(cell(0., "写入值")),
                )
                .child(scroll_body(list));
        }
        if r.confirm {
            content = content.child(
                column()
                    .p_4()
                    .gap_1()
                    .bg(faint_danger())
                    .child(
                        div()
                            .font_semibold()
                            .text_color(danger())
                            .child(format!("确认写入 {title}？")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .child("这会直接修改目标数据库。完成后无法通过表格的撤销功能恢复。"),
                    ),
            );
        }
        content.child(
            footer()
                .when(plan.data.is_some() && !r.confirm, |b| {
                    b.child(
                        tool("plan-data", I::FileDown, "导出 JSON").on_click(cx.listener(
                            |s, _, _, cx| {
                                if let Some(data) =
                                    s.review.as_ref().and_then(|r| r.plan.data.as_ref())
                                {
                                    match export::to_json(data) {
                                        Ok(text) => s.save_text("records.json", text, cx),
                                        Err(e) => {
                                            s.error = Some(e.to_string());
                                            cx.notify();
                                        }
                                    }
                                }
                            },
                        )),
                    )
                })
                .when(!r.confirm, |b| {
                    b.child(
                        tool("save-change-sql", I::FileDown, "保存 SQL")
                            .disabled(self.busy.is_some() || plan.is_empty())
                            .on_click(cx.listener(|s, _, _, cx| {
                                if let Some(r) = &s.review {
                                    s.save_text("changes.sql", r.plan.sql(usize::MAX), cx)
                                }
                            })),
                    )
                })
                .when(
                    !r.sql && !r.confirm && plan.statements.len() > plan.differences.len(),
                    |b| b.child(caption("差异预览最多显示 200 行，长字段仅显示摘要。")),
                )
                .child(div().flex_1())
                .when(r.confirm, |b| {
                    b.child(tool("cancel-write", I::X, "取消").on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(r) = &mut s.review {
                                r.confirm = false
                            }
                            cx.notify()
                        },
                    )))
                })
                .when(!r.finished, |b| {
                    b.child(
                        action_btn(
                            "commit-plan",
                            I::DatabaseZap,
                            if r.confirm {
                                "确认写入"
                            } else {
                                "应用变更…"
                            },
                        )
                        .disabled(blocked)
                        .when(r.confirm, |b| b.danger())
                        .on_click(cx.listener(|s, _, _, cx| s.confirm_plan(cx))),
                    )
                })
                .when(r.finished, |b| {
                    b.child(
                        tool("close-plan", I::Check, "完成")
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|s, _, _, cx| s.close(cx))),
                    )
                }),
        )
    }
}
