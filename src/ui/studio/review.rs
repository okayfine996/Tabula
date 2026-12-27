use dbtools::{
    changes::{Destination, Plan},
    transfer::stream::{Checkpoint, Outcome, Stream},
};

use super::*;
use crate::i18n::{by_locale, count_text, tf, tr};

pub(super) struct Review {
    plan: Arc<Plan>,
    stream: Option<Arc<Stream>>,
    checkpoint: Option<Checkpoint>,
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
            stream: None,
            checkpoint: None,
            confirm: false,
            sql: false,
            finished: false,
        });
    }
    pub(super) fn review_stream(&mut self, stream: Stream) {
        self.review = Some(Review {
            plan: stream.first.clone(),
            stream: Some(Arc::new(stream)),
            checkpoint: None,
            confirm: false,
            sql: false,
            finished: false,
        });
    }
    pub(super) fn can_pause_transfer(&self) -> bool {
        self.review
            .as_ref()
            .is_some_and(|r| r.stream.is_some() && r.finished)
    }

    /// Withdraws the last confirmation, then returns to the settings, one step for each Escape.
    pub(super) fn dismiss_review(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.busy.is_none()
            && let Some(review) = self.review.as_mut().filter(|review| review.confirm)
        {
            review.confirm = false;
            cx.notify();
            return true;
        }
        self.back_from_review(w, cx)
    }

    /// Returns to the settings that made the plan.
    fn back_from_review(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.busy.is_some() || self.review.take().is_none() {
            return false;
        }
        self.message = None;
        self.error = None;
        w.focus(&self.focus, cx);
        cx.notify();
        true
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
        let stream = r.stream.clone();
        let checkpoint = r.checkpoint.take();
        let name = plan.table.name.clone();
        let active = Arc::ptr_eq(&self.active.driver, &plan.target.db.driver);
        let summary = stream.as_ref().map_or_else(
            || plan.summary(),
            |p| {
                tf!(
                    "已分 {} 批写入 {} 行",
                    "Batches written: {} · Rows: {}",
                    p.batches(),
                    count_text(p.rows)
                )
            },
        );
        let target = plan.title();
        let progress = stream
            .as_ref()
            .map(|_| self.watch_transfer(tr("已提交"), cx));
        self.writing = stream.is_none();
        self.run(
            tr("正在提交事务"),
            move |cancel| async move {
                if let (Some(stream), Some(p)) = (stream, progress) {
                    // A later batch can fail after earlier transactions committed.
                    let result = stream.apply(checkpoint, &p, &cancel).await;
                    return Ok((result, p.status().0 > 0));
                }
                plan.apply().await?;
                Ok((Ok(Outcome::Complete), true))
            },
            move |s, (result, wrote_rows), cx| {
                let notice = match result {
                    Ok(Outcome::Paused(state)) => {
                        let message = tf!(
                            "已暂停 · 已提交 {} 行。可在此窗口继续传输。",
                            "Paused · {} rows committed. You can continue the transfer in this \
                             window.",
                            state.committed()
                        );
                        if let Some(review) = s.review.as_mut() {
                            review.finished = false;
                            review.checkpoint = Some(state);
                        }
                        s.message = Some(message.clone());
                        if !wrote_rows {
                            return;
                        }
                        message
                    }
                    Ok(Outcome::Complete) => {
                        let message = tf!(
                            "已写入 {target} · {summary}",
                            "Written to {target} · {summary}"
                        );
                        s.message = Some(message.clone());
                        message
                    }
                    Err(error) => {
                        s.error = Some(error_text(&error));
                        tf!(
                            "传输已停止，请核对 {target}",
                            "The transfer stopped. Check {target}"
                        )
                    }
                };
                let known = s.error.is_none() || wrote_rows;
                if active {
                    s.refresh_destination(&name, notice, known, cx);
                }
                if known && s.page == Page::Transfer {
                    s.transfer.note_created(&name);
                }
            },
            cx,
        )
    }

    fn refresh_destination(
        &mut self,
        name: &str,
        notice: String,
        known: bool,
        cx: &mut Context<Self>,
    ) {
        if known && !self.objects.iter().any(|n| n == name) {
            self.objects.push(name.to_owned());
            self.objects.sort();
        }
        self.dictionary.report = None;
        self.profile.report = None;
        let _ = self.owner.update(cx, |ws, cx| {
            ws.in_session(&self.active.driver, |ws| {
                ws.reload_catalog(false, cx);
                if ws.tab_is_on_session()
                    && ws.grid_query
                    && ws.selected_table.lock().as_deref() == Some(name)
                {
                    ws.grid_total_rows = None;
                    ws.reload_page(cx);
                }
                *ws.notice.lock() = notice;
                cx.notify()
            });
        });
    }

    pub(super) fn review_body(&self, r: &Review, compact: bool, cx: &Context<Self>) -> Div {
        let plan = &r.plan;
        let narrow = self.narrow_pane();
        let blocked = plan.is_empty() || r.finished || self.busy.is_some() || plan.target.read_only;
        // What can go wrong stays in view while the data is written, and after a failure.
        let succeeded = r.finished && self.busy.is_none() && self.error.is_none();
        let title = plan.title();
        let mut content = column().flex_1().overflow_hidden().child(
            toolbar()
                .child(
                    compact_tool("back-plan", I::ArrowLeft, tr("返回设置"), narrow)
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|s, _, w, cx| {
                            s.back_from_review(w, cx);
                        })),
                )
                .child(separator())
                .when(!narrow, |bar| bar.child(caption(tr("目标"))))
                .child(cell(0., title.clone()).font_semibold())
                .when(plan.target.read_only, |b| {
                    b.child(caption(tr("只读目标")).text_color(warning()))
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
        let mut stats = if let Some(stream) = &r.stream {
            section()
                .child(heading(
                    I::ListChecks,
                    tf!(
                        "共 {} 行 · 每批 {} 行 · {} 批",
                        "Rows: {} · {} rows per batch · Batches: {}",
                        count_text(stream.rows),
                        count_text(stream.batch()),
                        stream.batches()
                    ),
                ))
                .child(caption(tf!(
                    "按 {} 升序传输 · 下方仅展示第一批。写入前将重新校验各批内容。",
                    "Transferred in ascending order of {} · only the first batch is shown below. \
                     Each batch is checked again before it is written.",
                    stream.keys()
                )))
                .when(!succeeded, |stats| {
                    stats.child(
                        caption(tr("每批独立提交。暂停、失败或退出时已提交的数据会保留，\
                                    关闭后不保存续传位置。"))
                        .text_color(warning()),
                    )
                })
        } else {
            section().child(heading(I::ListChecks, plan.summary()))
        };
        if plan.create.is_some() {
            stats = stats
                .child(caption(tr("新表包含字段类型、主键和非空约束。默认值、\
                                   自增属性、外键、索引和触发器不会复制。")));
            if !succeeded && !plan.target.db.kind.info().transactional_ddl {
                stats = stats.child(
                    caption(tr(
                        "此数据库会单独提交建表操作。如果传输失败，已创建的空表仍会保留。"
                    ))
                    .text_color(warning()),
                );
            }
        }
        if plan.data.is_some() && plan.updates > 0 {
            stats = stats.child(
                caption(tr("原表脱敏将覆盖现有值，预览不显示原值。用于核对冲突的 \
                            SQL 和本地执行日志可能包含原始值。"))
                .text_color(danger()),
            );
        }
        if plan.deletes > 0 {
            stats = stats.child(
                caption(tf!(
                    "即将从目标表删除 {} 条记录，请先核对差异及外键级联规则。",
                    "{} records will be deleted from the target table. Check the differences and \
                     the foreign key cascade rules first.",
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
                    .child(caption(if r.stream.is_some() {
                        tr("显示首批的前 100 条语句，实际写入时合并为批量插入。")
                    } else {
                        tr("显示前 100 条语句，保存文件可查看全部内容。")
                    }))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_family(mono_font())
                            .text_color(subtext())
                            .child(plan.sql(100).chars().take(65536).collect::<String>()),
                    ),
            ));
        } else if plan.is_empty() {
            // Rows that the rules leave alone are not the same as rows that match.
            let (icon, reason) = if plan.retained > 0 {
                (
                    I::Info,
                    tf!(
                        "有 {} 行不同，但所选同步规则不处理这些行。可返回设置更改规则。",
                        "Rows that differ but are left alone by the selected sync rules: {}. Go \
                         back to the settings to change the rules.",
                        count_text(plan.retained)
                    ),
                )
            } else if plan.unchanged > 0 {
                (I::CircleCheck, tr("源数据和目标表一致。").to_owned())
            } else {
                (I::Info, tr("源表没有可传输的记录。").to_owned())
            };
            content = content.child(blank(icon, tr("没有待执行的变更"), &reason));
        } else {
            let width = if narrow {
                88.
            } else if compact {
                112.
            } else {
                164.
            };
            // Masking does not show what it replaces.
            let compare = plan.data.is_none() && (plan.updates > 0 || plan.deletes > 0);
            let value = || {
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_normal()
                    .overflow_hidden()
            };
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
                        .child(cell(45., tr(change.action)).text_color(tone).font_medium())
                        .child(cell(width, change.key.clone()).font_medium())
                        .when(compare, |row| {
                            row.child(value().text_color(muted()).child(change.before.clone()))
                        })
                        // A deleted row has nothing to write, so what it holds takes the space.
                        .when(!compare || !change.after.is_empty(), |row| {
                            row.child(value().child(change.after.clone()))
                        }),
                );
            }
            content = content
                .child(
                    table_header()
                        .child(cell(45., tr("操作")))
                        .child(cell(
                            width,
                            if narrow {
                                by_locale(tr("主键 / 行"), "Key / row")
                            } else {
                                tr("主键 / 行")
                            },
                        ))
                        .when(compare, |row| row.child(cell(0., tr("目标原值"))))
                        .child(cell(0., tr("写入值"))),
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
                            .child(tf!("确认写入 {title}？", "Write to {title}?")),
                    )
                    .child(div().text_size(px(12.)).child(tr("这会直接修改目标数据库。\
                                                              完成后无法通过表格的撤销功能恢复。\
                                                              "))),
            );
        }
        content.child(
            footer()
                .when(plan.data.is_some() && !r.confirm, |b| {
                    b.child(
                        compact_tool("plan-data", I::Braces, tr("导出 JSON"), narrow).on_click(
                            cx.listener(|s, _, _, cx| {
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
                            }),
                        ),
                    )
                })
                .when(!r.confirm, |b| {
                    b.child(
                        compact_tool(
                            "save-change-sql",
                            I::FileDown,
                            if r.stream.is_some() {
                                tr("保存首批 SQL")
                            } else {
                                tr("保存 SQL")
                            },
                            narrow,
                        )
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
                    |b| {
                        b.child(
                            caption(tr("差异预览最多显示 200 行，长字段仅显示摘要。"))
                                .min_w_0()
                                .truncate(),
                        )
                    },
                )
                .child(div().flex_1())
                .when(r.confirm, |b| {
                    b.child(tool("cancel-write", I::X, tr("取消")).on_click(cx.listener(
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
                                tr("确认写入")
                            } else if r.checkpoint.is_some() {
                                tr("继续传输…")
                            } else if r.stream.is_some() {
                                tr("分批写入…")
                            } else {
                                tr("应用变更…")
                            },
                        )
                        .disabled(blocked)
                        .when(r.confirm, |b| b.danger())
                        .on_click(cx.listener(|s, _, _, cx| s.confirm_plan(cx))),
                    )
                })
                .when(r.finished, |b| {
                    b.child(
                        tool(
                            "close-plan",
                            if self.error.is_some() { I::X } else { I::Check },
                            if self.error.is_some() {
                                tr("关闭")
                            } else {
                                tr("完成")
                            },
                        )
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|s, _, _, cx| s.close(cx))),
                    )
                }),
        )
    }
}
