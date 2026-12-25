mod sync;
use dbtools::{
    compare::{self as diff, Report},
    dictionary::Dictionary,
};

use super::{transfer::connection_label, *};
use crate::i18n::{by_locale, tf, tr};

#[derive(Default)]
pub(super) struct Compare {
    pub all: bool,
    allow_alter: bool,
    allow_drop: bool,
    snapshot: Option<Arc<Dictionary>>,
    pub report: Option<Report>,
    show_sql: bool,
    plan: Option<Arc<diff::sync::Plan>>,
    stage: Stage,
    selected: BTreeSet<usize>,
    page: usize,
    confirmed: bool,
}
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Stage {
    #[default]
    Report,
    Select,
    Preview,
}
impl Compare {
    pub(super) fn reset(&mut self) {
        self.report = None;
        self.plan = None;
        self.selected.clear();
        self.stage = Stage::Report;
        self.page = 0;
        self.show_sql = false;
        self.confirmed = false;
    }
    pub fn source_label(&self, c: &ConnectionConfig) -> String {
        self.snapshot
            .as_ref()
            .map(|d| tf!("快照 · {}", "Snapshot · {}", d.label))
            .unwrap_or_else(|| connection_label(c))
    }
}
impl Studio {
    fn choose_snapshot(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let pick = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr("选择数据字典 JSON").into()),
        });
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let loaded = async {
                let Some(path) = pick.await??.and_then(|paths| paths.into_iter().next()) else {
                    return Ok(None);
                };
                let dict = runtime.run_blocking(move || diff::read(&path)).await?;
                Ok::<_, anyhow::Error>(Some(dict))
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                if s.page != Page::Compare || s.busy.is_some() {
                    return;
                }
                match loaded {
                    Ok(Some(dict)) => {
                        s.compare.all = true;
                        s.compare.snapshot = Some(Arc::new(dict));
                        s.compare.reset();
                        s.error = None;
                        s.message = None;
                    }
                    Err(e) => {
                        s.error = Some(tf!(
                            "读取字典失败 · {e}",
                            "Could not read the dictionary · {e}",
                            e = error_text(&e)
                        ))
                    }
                    Ok(None) => {}
                }
                cx.notify()
            });
        })
        .detach();
    }

    fn compare_structure(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.transfer.target.clone() else {
            return;
        };
        let snapshot = self.compare.snapshot.clone();
        let source = self.source();
        let label = self.compare.source_label(&self.active.config);
        let from = self.transfer.from.clone();
        let to = self.transfer.existing.clone();
        let view = self.views.contains(&from);
        let all = self.compare.all;
        let allow_alter = self.compare.allow_alter;
        let allow_drop = self.compare.allow_drop;
        self.compare.reset();
        self.run(
            tr("正在比较对象"),
            move |cancel| async move {
                let external = snapshot.is_some();
                let left = if let Some(s) = snapshot {
                    s
                } else if all {
                    Arc::new(diff::live(&source, label, &cancel).await?)
                } else {
                    Arc::new(
                        Dictionary::load(
                            &source,
                            label,
                            vec![from.clone()],
                            if view {
                                BTreeSet::from([from.clone()])
                            } else {
                                BTreeSet::new()
                            },
                            &cancel,
                        )
                        .await?,
                    )
                };
                let right = if all {
                    diff::live(&target.db, target.label.clone(), &cancel).await?
                } else {
                    Dictionary::load(
                        &target.db,
                        target.label.clone(),
                        vec![to.clone()],
                        BTreeSet::new(),
                        &cancel,
                    )
                    .await?
                };
                let pair = (!all).then_some((from.as_str(), to.as_str()));
                let report = diff::compare(&target.db, &left, &right, external, pair, &cancel)?;
                let plan = diff::sync::Plan::build_with_options(
                    target,
                    &left,
                    &right,
                    pair,
                    allow_alter,
                    allow_drop,
                    &cancel,
                )?;
                Ok((report, Arc::new(plan)))
            },
            |s, (report, plan), _| {
                s.compare.report = Some(report);
                s.compare.plan = Some(plan);
            },
            cx,
        )
    }

    pub(super) fn compare_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.compare.stage != Stage::Report
            && let Some(plan) = self.compare.plan.clone()
        {
            return self.synchronization(plan, w, cx);
        }
        let d = &self.compare;
        let external = d.snapshot.is_some();
        let ready = self.transfer.target.is_some()
            && (d.all || !self.transfer.existing.is_empty() && !self.transfer.from.is_empty())
            && self.busy.is_none();
        let top = wrapping_toolbar()
            .child(
                leading_switch("compare-all", tr("全部对象"), d.all).on_click(cx.listener(
                    |s, _, _, cx| {
                        if s.busy.is_none() && s.compare.snapshot.is_none() {
                            s.compare.all = !s.compare.all;
                            s.compare.reset();
                            cx.notify()
                        }
                    },
                )),
            )
            .child(
                switch("compare-alter", tr("含改列"), d.allow_alter).on_click(cx.listener(
                    |s, _, _, cx| {
                        if s.busy.is_none() {
                            s.compare.allow_alter = !s.compare.allow_alter;
                            s.compare.reset();
                            cx.notify()
                        }
                    },
                )),
            )
            .child(
                switch("compare-drop", tr("含删列"), d.allow_drop).on_click(cx.listener(
                    |s, _, _, cx| {
                        if s.busy.is_none() {
                            s.compare.allow_drop = !s.compare.allow_drop;
                            s.compare.reset();
                            cx.notify()
                        }
                    },
                )),
            )
            .child(div().flex_1())
            .child(
                compact_tool("choose-snapshot", I::FileUp, tr("打开 JSON 快照"), compact)
                    .disabled(self.busy.is_some())
                    .on_click(cx.listener(|s, _, _, cx| s.choose_snapshot(cx))),
            )
            .when(external, |r| {
                r.child(
                    compact_tool("clear-snapshot", I::X, tr("移除快照"), compact)
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.compare.snapshot = None;
                            s.compare.reset();
                            cx.notify()
                        })),
                )
            })
            .child(
                action_btn("run-comparison", I::TableColumnsSplit, tr("比较结构"))
                    .disabled(!ready)
                    .on_click(cx.listener(|s, _, _, cx| s.compare_structure(cx))),
            );
        let root = column()
            .flex_1()
            .overflow_hidden()
            .child(top)
            .child(self.endpoint_controls(compact, cx));
        let Some(report) = &d.report else {
            return root
                .child(blank(
                    I::TableColumnsSplit,
                    tr("核对结构差异"),
                    tr("比较两张表、两个连接，或将本地字典快照与目标库比较。"),
                ))
                .child(footer().child(footer_note(tr(
                    "比较只读。可选择要新增的表、字段和索引，审核 SQL 后再同步。"
                ))));
        };
        let any_sql = report.deltas.iter().any(|d| !d.sql.is_empty());
        let mut list = column();
        for warning_text in &report.warnings {
            list = list.child(
                div()
                    .px_4()
                    .py_2()
                    .text_color(warning())
                    .child(warning_text.clone()),
            );
        }
        if report.deltas.is_empty() && report.warnings.is_empty() {
            list = list.child(section().child(heading(I::Check, tr("未发现结构差异"))));
        }
        for delta in &report.deltas {
            if d.show_sql && delta.sql.is_empty() {
                continue;
            }
            let mut block = section().child(heading(I::Table2, delta.name.clone()));
            if d.show_sql {
                block = block.child(
                    div()
                        .font_family(mono_font())
                        .text_size(px(12.))
                        .child(delta.sql.clone()),
                );
            } else {
                for note in &delta.notes {
                    block = block.child(div().text_color(subtext()).child(note.clone()));
                }
            }
            list = list.child(block)
        }
        root.child(
            table_header()
                .child(cell(
                    0.,
                    tf!(
                        "差异对象 {} · 一致 {} · 跳过 {}",
                        "Different: {} · matching: {} · skipped: {}",
                        report.deltas.len(),
                        report.equal,
                        report.warnings.len()
                    ),
                ))
                .when(any_sql, |b| {
                    b.child(
                        switch("diff-sql", tr("预览 SQL"), d.show_sql).on_click(cx.listener(
                            |s, _, _, cx| {
                                s.compare.show_sql = !s.compare.show_sql;
                                cx.notify()
                            },
                        )),
                    )
                }),
        )
        .child(scroll_body(list))
        .child(
            footer()
                .child(footer_note(if report.deltas.is_empty() {
                    ""
                } else if !any_sql {
                    tr("没有可自动生成的 SQL，请按报告处理")
                } else if compact {
                    // The English commands of a comparison with changes leave no room for the note.
                    by_locale(tr("请核对生成的 SQL"), "")
                } else {
                    tr("完整迁移 SQL 请按报告复核")
                }))
                .child(
                    tool("save-delta", I::FileDown, tr("差异报告")).on_click(cx.listener(
                        |s, _, _, cx| {
                            if let Some(r) = &s.compare.report {
                                s.save_text("structure.txt", r.text(), cx)
                            }
                        },
                    )),
                )
                .child(
                    tool("save-migration", I::FileCode, tr("迁移 SQL"))
                        .disabled(!any_sql)
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(r) = &s.compare.report {
                                s.save_text("migration.sql", r.script(), cx)
                            }
                        })),
                )
                .when(
                    any_sql
                        && self
                            .transfer
                            .target
                            .as_ref()
                            .is_some_and(|t| Arc::ptr_eq(&t.db.driver, &self.active.driver)),
                    |b| {
                        b.child(
                            tool("edit-migration", I::SquareTerminal, tr("打开 SQL")).on_click(
                                cx.listener(|s, _, w, cx| {
                                    if let Some(r) = &s.compare.report {
                                        s.to_editor(r.script(), false, w, cx)
                                    }
                                }),
                            ),
                        )
                    },
                )
                .when_some(
                    d.plan.as_ref().filter(|p| !p.steps.is_empty()),
                    |b, plan| {
                        b.child(
                            action_btn(
                                "select-delta",
                                I::ListChecks,
                                tf!(
                                    "选择同步项 · {}",
                                    "Select items to sync · {}",
                                    plan.steps.len()
                                ),
                            )
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.compare.stage = Stage::Select;
                                s.compare.confirmed = false;
                                cx.notify()
                            })),
                        )
                    },
                ),
        )
    }
}
