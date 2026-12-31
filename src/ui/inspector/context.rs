//! What the inspector follows. Locking retains one read-only snapshot, never
//! an editor, connection or a callback that can edit the next selection.
use super::*;
use crate::{
    db::{explain::outline::Plan, sql_tools::document::MAX_BYTES},
    i18n::by_locale,
    sql_completion::{Navigation, Target},
    studio::decimal,
};

pub(in crate::ui) struct Locked {
    pub(super) source: String,
    snapshot: Rc<Snapshot>,
}

pub(in crate::ui) enum Snapshot {
    Sql(EntityId, Rc<Navigation>, usize, Option<Target>),
    Field(Rc<TableSchema>, Option<String>),
    Plan(Arc<Plan>, Option<usize>),
    Record(GridPick, u64),
    Cell(GridPick, u64, bool),
    Headings(Vec<String>),
    Pending(bool),
    TooLong,
}

impl Workspace {
    pub(in crate::ui) fn inspect_results(&mut self) {
        if let Some(tab) = self.query_tabs.get_mut(self.active_tab_index) {
            tab.presentation.inspect_sql = false;
        }
    }

    pub(in crate::ui) fn show_sql_outline(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self
            .session
            .active
            .as_ref()
            .is_some_and(|a| a.dialect().is_sql())
        {
            return;
        }
        let Some(tab) = self
            .query_tabs
            .get_mut(self.active_tab_index)
            .filter(|t| t.is_sql())
        else {
            return;
        };
        tab.presentation.inspect_sql = true;
        tab.state.update(cx, |e, cx| e.dismiss_lsp_overlays(cx));
        if !self.is_open(DockPlacement::Right, cx) {
            self.toggle_panel(DockPlacement::Right, w, cx);
        }
        if let Some(panel) = &self.inspector_panel {
            panel.update(cx, |panel, cx| {
                panel.locked = None;
                panel.symbols.reset();
                w.focus(&panel.focus_handle, cx);
                cx.notify();
            });
        }
        cx.notify();
    }

    fn inspection(&self, freeze: bool, cx: &App) -> Option<Snapshot> {
        let tab = self.query_tabs.get(self.active_tab_index)?;
        if let Some(context) = &tab.structure_context {
            if freeze
                && self
                    .session
                    .active
                    .as_ref()
                    .is_some_and(|a| context.source.matches(&a.config))
                && let Some(schema) = self
                    .schema
                    .lock()
                    .as_ref()
                    .filter(|s| s.name == context.table)
            {
                return Some(Snapshot::Field(
                    Rc::new(schema.clone()),
                    tab.presentation.inspected_field.clone(),
                ));
            }
            return None;
        }
        let sql = tab.is_sql()
            && self
                .session
                .active
                .as_ref()
                .is_some_and(|a| a.dialect().is_sql());
        let plan = tab
            .execution_plan
            .lock()
            .as_ref()
            .map(plan::View::inspection);
        if sql
            && (tab.presentation.inspect_sql
                || (self.selected_cell.is_none()
                    && plan.is_none()
                    && (self.show_messages
                        || tab
                            .results
                            .lock()
                            .get(self.selected_result)
                            .is_none_or(|r| r.columns.is_empty()))))
        {
            let editor = tab.state.read(cx);
            if editor.text().len() > MAX_BYTES {
                return Some(Snapshot::TooLong);
            }
            let Some(analysis) = tab
                .presentation
                .analysis
                .as_ref()
                .filter(|a| self.analysis_is_current(a, cx))
            else {
                return (!freeze).then(|| Snapshot::Pending(editor.text().len() == 0));
            };
            let cursor = editor.cursor();
            return Some(Snapshot::Sql(
                tab.state.entity_id(),
                analysis.clone(),
                cursor,
                analysis.target(cursor),
            ));
        }
        if let Some((report, index)) = plan {
            return Some(Snapshot::Plan(report, index));
        }
        if let Some(cell) = &self.selected_cell {
            if self.selected_grid_range.as_ref().is_some_and(|range| {
                range.first == range.last
                    && range.first == cell.row
                    && range.columns.len() > 1
                    && range.columns == *cell.order
            }) {
                return Some(Snapshot::Record(cell.clone(), self.selection_revision));
            }
            return freeze.then(|| {
                Snapshot::Cell(
                    cell.clone(),
                    self.selection_revision,
                    self.cell_uses_default(cell),
                )
            });
        }
        if freeze && !self.show_messages {
            let set = self.results.lock().get(self.selected_result).cloned()?;
            let names = results::for_display(set)
                .columns
                .into_iter()
                .map(|c| c.name)
                .collect::<Vec<_>>();
            if !names.is_empty() {
                return Some(Snapshot::Headings(names));
            }
        }
        None
    }
}

impl CellInspectorDockPanel {
    pub(super) fn context_buttons(&self, cx: &Context<Self>) -> Vec<Button> {
        let locked = self.locked.is_some();
        let mut buttons = Vec::new();
        let sql = self
            .workspace
            .read_with(cx, |s, _| {
                let tab = s.query_tabs.get(s.active_tab_index)?;
                let has_result = !s.show_messages
                    && tab
                        .results
                        .lock()
                        .get(s.selected_result)
                        .is_some_and(|r| !r.columns.is_empty());
                let has_plan = tab.execution_plan.lock().is_some();
                (tab.is_sql()
                    && s.session.active.as_ref()?.dialect().is_sql()
                    && (has_result || has_plan))
                    .then_some((tab.presentation.inspect_sql, has_plan))
            })
            .ok()
            .flatten();
        if let Some((active, has_plan)) = sql
            && !locked
        {
            let owner = self.workspace.clone();
            let title = if active && has_plan {
                tf!("查看执行计划", "Inspect plan")
            } else if active {
                tf!("查看查询结果", "Inspect results")
            } else {
                tf!("查看 SQL 大纲", "Show SQL outline")
            };
            buttons.push(
                switched(icon_btn("inspector-sql", I::ListTree, title), active).on_click(
                    move |_, _, cx| {
                        let _ = owner.update(cx, |s, cx| {
                            if let Some(tab) = s.query_tabs.get_mut(s.active_tab_index) {
                                tab.presentation.inspect_sql = !active;
                            }
                            cx.notify();
                        });
                    },
                ),
            );
        }
        let available = locked
            || self
                .workspace
                .read_with(cx, |s, cx| {
                    let Some(tab) = s.query_tabs.get(s.active_tab_index) else {
                        return false;
                    };
                    if let Some(context) = &tab.structure_context {
                        return s
                            .session
                            .active
                            .as_ref()
                            .is_some_and(|a| context.source.matches(&a.config))
                            && s.schema
                                .lock()
                                .as_ref()
                                .is_some_and(|schema| schema.name == context.table);
                    }
                    match s.inspection(false, cx) {
                        Some(Snapshot::Pending(_) | Snapshot::TooLong) => false,
                        Some(_) => true,
                        None => {
                            s.selected_cell.is_some()
                                || (!s.show_messages
                                    && s.results
                                        .lock()
                                        .get(s.selected_result)
                                        .is_some_and(|r| !r.columns.is_empty()))
                        }
                    }
                })
                .unwrap_or(false);
        let title = if locked {
            tf!("解锁检查器并跟随选择", "Unlock and follow selection")
        } else {
            tf!("锁定检查器", "Lock inspector")
        };
        buttons.push(
            switched(
                icon_btn(
                    "inspector-lock",
                    if locked { I::PinOff } else { I::Pin },
                    title,
                ),
                locked,
            )
            .disabled(!available)
            .on_click(cx.listener(|panel, _, _, cx| {
                if panel.locked.is_none() {
                    panel.locked = panel
                        .workspace
                        .read_with(cx, |s, cx| {
                            let tab = s.query_tabs.get(s.active_tab_index)?;
                            let source = tab.panel.read(cx).document_label().1;
                            Some(Locked {
                                source,
                                snapshot: Rc::new(s.inspection(true, cx)?),
                            })
                        })
                        .ok()
                        .flatten();
                } else {
                    panel.locked = None;
                }
                cx.notify();
            })),
        );
        buttons
    }

    pub(super) fn current_snapshot(&self, cx: &App) -> Option<Rc<Snapshot>> {
        self.locked
            .as_ref()
            .map(|lock| lock.snapshot.clone())
            .or_else(|| {
                self.workspace
                    .read_with(cx, |s, cx| s.inspection(false, cx))
                    .ok()
                    .flatten()
                    .map(Rc::new)
            })
    }

    pub(super) fn snapshot_view(
        &mut self,
        snapshot: &Snapshot,
        w: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let locked = self.locked.is_some();
        let body = match snapshot {
            Snapshot::Sql(editor, nav, cursor, target) => {
                self.sql_view(*editor, nav, *cursor, target.as_ref(), w)
            }
            Snapshot::Plan(plan, index) => plan_view(plan, *index),
            Snapshot::Field(schema, field) => {
                let field = field
                    .as_ref()
                    .and_then(|name| schema.columns.iter().find(|c| c.name == *name));
                let title = field.map_or_else(
                    || schema.name.clone(),
                    |c| format!("{}.{}", schema.name, c.name),
                );
                column()
                    .size_full()
                    .child(heading(I::Pin, title))
                    .child(side_list(schema::definition(schema, field), paper()))
            }
            Snapshot::Headings(names) => {
                let names = Rc::new(names.clone());
                column()
                    .size_full()
                    .child(heading(I::Pin, tr("结果列").into()))
                    .child(
                        uniform_list("pinned-headings", names.len(), move |range, _, _| {
                            range
                                .filter_map(|i| names.get(i))
                                .map(|name| {
                                    div().h_7().px_3().text_sm().truncate().child(name.clone())
                                })
                                .collect::<Vec<_>>()
                        })
                        .size_full(),
                    )
            }
            Snapshot::Record(cell, revision) => self.record_view(cell, *revision, locked, cx),
            Snapshot::Pending(empty) => blank(
                I::ListTree,
                by_locale("SQL 大纲", "SQL outline"),
                if *empty {
                    by_locale(
                        "输入 SQL 后，可在这里定位语句、表和参数。",
                        "Write SQL to navigate statements, tables and parameters.",
                    )
                } else {
                    by_locale("正在更新大纲…", "Updating outline…")
                },
            ),
            Snapshot::TooLong => blank(
                I::ListTree,
                by_locale("SQL 过长", "SQL too long"),
                by_locale(
                    "大纲和本地语法检查支持最多 64 KiB 的 SQL。",
                    "Outline and local checks support up to 64 KiB of SQL.",
                ),
            ),
            Snapshot::Cell(..) => return None,
        };
        Some(
            if matches!(
                snapshot,
                Snapshot::Sql(..) | Snapshot::Pending(_) | Snapshot::TooLong
            ) {
                self.symbol_keys(body, cx)
            } else {
                body
            },
        )
    }

    fn record_view(&self, pick: &GridPick, revision: u64, locked: bool, _: &App) -> Div {
        let row_number = count_text(pick.row.saturating_add(1));
        let title = tf!("第 {row_number} 行", "Row {row_number}");
        let pick = pick.clone();
        let owner = self.workspace.clone();
        let list = uniform_list(
            ("record-fields", revision),
            pick.columns.len(),
            move |range, _, _| {
                range
                    .filter_map(|col| {
                        let name = pick.columns.get(col)?.clone();
                        let value = pick.values.values().get(col)?;
                        let shown = page(value, 0).0.display();
                        let mut cell = pick.clone();
                        cell.col = col;
                        let target = owner.clone();
                        let label = if locked {
                            tf!("复制 {name}", "Copy {name}")
                        } else {
                            tf!("查看字段 {name}", "Inspect {name}")
                        };
                        Some(
                            Button::new(format!("record-field-{name}"))
                                .ghost()
                                .small()
                                .w_full()
                                .h_12()
                                .px_3()
                                .justify_start()
                                .accessibility_label(label.clone())
                                .tooltip(label)
                                .child(
                                    column()
                                        .min_w_0()
                                        .flex_1()
                                        .gap_0p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(muted())
                                                .truncate()
                                                .child(name),
                                        )
                                        .child(
                                            div().truncate().font_family(mono_font()).child(shown),
                                        ),
                                )
                                .on_click(move |_, _, cx| {
                                    if locked {
                                        if let Some(value) = cell.values.values().get(col) {
                                            cx.write_to_clipboard(value.display().into());
                                        }
                                    } else {
                                        let _ = target.update(cx, |s, cx| {
                                            if s.selection_revision == revision
                                                && s.editing_cell.is_none()
                                                && s.selected_cell.is_some()
                                            {
                                                s.pick_cell(&cell, false, cx);
                                            }
                                        });
                                    }
                                }),
                        )
                    })
                    .collect::<Vec<_>>()
            },
        )
        .size_full();
        column()
            .size_full()
            .child(heading(if locked { I::Pin } else { I::Table2 }, title))
            .child(div().min_h_0().flex_1().child(list))
    }
}

pub(super) fn heading(icon: I, title: String) -> Div {
    row()
        .h(DOCUMENT_TOOLBAR_HEIGHT)
        .flex_shrink_0()
        .px_3()
        .gap_2()
        .text_sm()
        .border_b_1()
        .border_color(hairline())
        .child(glyph(icon, 14.).text_color(muted()))
        .child(
            div()
                .id("inspector-context-title")
                .test_support()
                .role(Role::Label)
                .aria_label(title.clone())
                .flex_1()
                .min_w_0()
                .truncate()
                .font_medium()
                .child(title),
        )
}

fn plan_view(report: &Plan, selected: Option<usize>) -> Div {
    let rows = column().p_3().gap_3().text_sm();
    let Some((index, node)) = selected.and_then(|i| report.nodes.get(i).map(|node| (i, node)))
    else {
        let summary = rows
            .child(schema::property(
                tf!("执行节点数", "Plan nodes"),
                count_text(report.nodes.len()),
            ))
            .child(schema::property(
                tf!("扫描节点数", "Scan nodes"),
                count_text(report.scans),
            ))
            .when(report.peak > 0., |body| {
                body.child(schema::property(
                    tf!("最高节点开销", "Highest node cost"),
                    decimal(report.peak),
                ))
            })
            .when(!report.nodes.is_empty(), |body| {
                body.child(div().text_color(muted()).child(tf!(
                    "选择执行计划或流程图中的节点查看详情。",
                    "Select a node in the plan or graph to see its details."
                )))
            });
        return column()
            .size_full()
            .child(heading(I::ListTree, tr("执行计划").into()))
            .child(side_list(summary, paper()));
    };
    let mut rows = rows.child(schema::property(node.operation.label(), node.caption()));
    for (label, metric) in [
        (tf!("估算行数", "Estimated rows"), node.rows),
        (tf!("实际行数", "Actual rows"), node.actual),
        (tf!("开销", "Cost"), node.cost),
        (tf!("耗时（毫秒）", "Duration (ms)"), node.duration),
    ] {
        if let Some(value) = metric {
            rows = rows.child(schema::property(label, decimal(value)));
        }
    }
    if let Some(parent) = node.parent.and_then(|i| report.nodes.get(i)) {
        rows = rows.child(schema::property(
            tf!("父节点", "Parent"),
            parent.title.clone(),
        ));
    }
    let title = tf!("执行节点 #{}", "Plan node #{}", index.saturating_add(1));
    column()
        .size_full()
        .child(heading(I::ListTree, title))
        .child(side_list(rows, paper()))
}
