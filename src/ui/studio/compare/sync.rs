use diff::sync::Plan;

use super::*;
use crate::i18n::{tf, tr};
const PAGE: usize = 50;
impl Studio {
    fn apply_structure(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.compare.plan.clone() else {
            return;
        };
        if self.busy.is_some()
            || self.compare.stage != Stage::Preview
            || plan.destination.read_only
            || !self.compare.confirmed
            || self.compare.selected.is_empty()
        {
            return;
        }
        if !self.transfer.target.as_ref().is_some_and(|t| {
            !t.read_only
                && t.db.namespace == plan.destination.db.namespace
                && Arc::ptr_eq(&t.db.driver, &plan.destination.db.driver)
        }) {
            self.compare.reset();
            self.error = Some(tr("同步目标已经切换，请重新比较").into());
            cx.notify();
            return;
        }
        let active = Arc::ptr_eq(&plan.destination.db.driver, &self.active.driver);
        let picked = self.compare.selected.clone();
        let count = picked.len();
        self.writing = true;
        self.compare.confirmed = false;
        self.run(
            tr("正在复核目标并同步结构"),
            move |_| async move { Ok(plan.apply(&picked).await) },
            move |s, result, cx| {
                s.compare.reset();
                match result {
                    Ok(tables) => {
                        for name in &tables {
                            s.transfer.note_created(name);
                        }
                        if active {
                            s.objects.extend(tables.iter().cloned());
                            s.objects.sort();
                            s.objects.dedup();
                            if let Some(name) = tables.first() {
                                s.data_changed(name, cx);
                            }
                        }
                        s.message = Some(tf!(
                            "已同步并复核 {count} 项变更 · 涉及 {} 张表",
                            "Synced and rechecked · changes: {count} · tables: {}",
                            tables.len()
                        ));
                    }
                    Err(err) => {
                        s.error = Some(error_text(&err));
                        if active {
                            let _ = s.owner.update(cx, |ws, cx| ws.reload_catalog(false, cx));
                        }
                    }
                }
            },
            cx,
        );
    }
    pub(super) fn synchronization(
        &mut self,
        plan: Arc<Plan>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let preview = self.compare.stage == Stage::Preview;
        let back = if preview {
            Stage::Select
        } else {
            Stage::Report
        };
        let busy = self.busy.is_some();
        let count = self.compare.selected.len();
        let total = plan.steps.len();
        let dest = &plan.destination;
        let head = toolbar()
            .child(
                tool(
                    "structure-back",
                    I::ArrowLeft,
                    if preview {
                        tr("调整选择")
                    } else {
                        tr("差异报告")
                    },
                )
                .disabled(busy)
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.compare.stage = back;
                    s.compare.confirmed = false;
                    s.error = None;
                    s.message = None;
                    cx.notify();
                })),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(line()))
            .child(cell(0., tf!("目标 · {}", "Target · {}", dest.label)).font_medium())
            .child(caption(tf!(
                "已选 {count} / {total} 项",
                "{count} / {total} selected"
            )));
        let root = column().flex_1().min_h_0().overflow_hidden().child(head);
        if preview {
            let Ok(sql) = plan.script(&self.compare.selected) else {
                return root.child(blank(
                    I::TableColumnsSplit,
                    tr("请调整选择"),
                    tr("要创建的索引依赖其他变更。"),
                ));
            };
            let parts = !dest.db.kind.info().transactional_ddl;
            let note = if dest.read_only {
                tr("目标为只读连接，可导出以下 SQL。")
            } else if parts {
                tr("此数据库会逐条提交。若中途失败，已完成的变更将保留。")
            } else {
                tr("提交前将重新核对目标表的结构，以下语句在同一事务中执行。")
            };
            let editor = self.sql_preview(&sql, w, cx);
            return root
                .child(
                    div()
                        .px_4()
                        .py_2()
                        .border_b_1()
                        .border_color(line())
                        .text_color(if parts || dest.read_only {
                            warning()
                        } else {
                            subtext()
                        })
                        .child(note),
                )
                .child(editor)
                .child(
                    footer()
                        .when(!dest.read_only, |f| {
                            f.child(
                                switch(
                                    "structure-confirmed",
                                    tr("我已核对目标和语句"),
                                    self.compare.confirmed,
                                )
                                .on_click(cx.listener(
                                    |s, _, _, cx| {
                                        if s.busy.is_none() {
                                            s.compare.confirmed = !s.compare.confirmed;
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            tool("save-structure", I::FileDown, tr("保存 SQL"))
                                .disabled(busy)
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.save_text("selected-structure.sql", sql.clone(), cx)
                                })),
                        )
                        .child(
                            action_btn(
                                "apply-structure",
                                I::Check,
                                tf!("同步 {count} 项", "Sync ({count})"),
                            )
                            .disabled(dest.read_only || busy || !self.compare.confirmed)
                            .on_click(cx.listener(|s, _, _, cx| s.apply_structure(cx))),
                        ),
                );
        }
        let pages = total.div_ceil(PAGE).max(1);
        let page = self.compare.page.min(pages - 1);
        let mut entries = column();
        for (i, step) in plan.steps.iter().enumerate().skip(page * PAGE).take(PAGE) {
            let picked = self.compare.selected.contains(&i);
            entries = entries.child(
                row()
                    .id(("structure-pick", i))
                    .map(pressable)
                    .w_full()
                    .flex_shrink_0()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .cursor_pointer()
                    .border_b_1()
                    .border_color(hairline())
                    .when(picked, |r| r.bg(selected()))
                    .hover(move |r| r.bg(if picked { selected() } else { hover() }))
                    .child(
                        glyph(if picked { I::SquareCheck } else { I::Square }, 16.)
                            .text_color(if picked { accent() } else { muted() }),
                    )
                    .child(
                        column()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(div().font_medium().truncate().child(step.title()))
                            .child(
                                caption(step.sql.replace('\n', " "))
                                    .font_family(mono_font())
                                    .truncate(),
                            ),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(plan) = &s.compare.plan {
                            plan.toggle(&mut s.compare.selected, i);
                            cx.notify();
                        }
                    })),
            );
        }
        root.child(
            table_header()
                .child(
                    leading_switch("structure-all", tr("全选"), count == total).on_click(
                        cx.listener(move |s, _, _, cx| {
                            s.compare.selected = if count < total {
                                (0..total).collect()
                            } else {
                                BTreeSet::new()
                            };
                            cx.notify();
                        }),
                    ),
                )
                .child(cell(0., tr("勾选索引时会自动选中所需的表和字段。")))
                .when(pages > 1, |r| {
                    r.child(
                        icon_btn("structure-prev", I::ChevronLeft, tr("上一页"))
                            .disabled(page == 0)
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.compare.page = page.saturating_sub(1);
                                cx.notify()
                            })),
                    )
                    .child(caption(format!("{} / {pages}", page + 1)))
                    .child(
                        icon_btn("structure-next", I::ChevronRight, tr("下一页"))
                            .disabled(page + 1 >= pages)
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.compare.page = page + 1;
                                cx.notify()
                            })),
                    )
                }),
        )
        .child(scroll_body(entries))
        .child(
            div()
                .px_4()
                .py_2()
                .border_t_1()
                .border_color(line())
                .child(caption(tr("新表只保留字段、主键与非空约束。\
                                   已有表只增加可空字段和普通索引。\
                                   类型可能转换，请核对 SQL。"))),
        )
        .child(
            footer()
                .child(footer_note(tr("保留目标现有数据和对象")))
                .child(
                    action_btn("preview-structure", I::FileCode, tr("预览所选 SQL"))
                        .disabled(count == 0)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.compare.stage = Stage::Preview;
                            s.compare.confirmed = false;
                            cx.notify();
                        })),
                ),
        )
    }
}
