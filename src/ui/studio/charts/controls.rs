//! Filter previews are local to the visible page. Only an explicit save
//! updates the default filters used by future sessions and scheduled exports.
use anyhow::{Result, ensure};
use dbtools::charts::{
    board::Page as DashboardPage,
    filter::{Filter, MAX_FILTERS, Operator},
    scene::short,
    slicer::Slicer,
};

use super::*;
use crate::i18n::{tf, tr};

#[derive(Default)]
pub(super) struct Controls {
    pub(super) preview: Option<DashboardPage>,
    editor: Option<Editor>,
    pub(super) note: Option<note::Editor>,
}

struct Editor {
    index: Option<usize>,
    fields: Vec<String>,
    field: String,
    op: Operator,
    value: Entity<InputState>,
    end: Entity<InputState>,
}

impl Editor {
    fn new(
        page: &DashboardPage,
        index: Option<usize>,
        w: &mut Window,
        cx: &mut Context<Studio>,
    ) -> Self {
        let fields = page.fields();
        let filter = index.and_then(|i| page.filters.get(i));
        let field = filter
            .map(|f| f.field.clone())
            .or_else(|| {
                fields
                    .iter()
                    .find(|name| !page.filters.iter().any(|f| f.field == **name))
                    .cloned()
            })
            .or_else(|| fields.first().cloned())
            .unwrap_or_default();
        let value = text_input(tr("筛选值"), filter.map_or("", |f| &f.value), w, cx);
        let end = text_input(tr("结束值"), filter.map_or("", |f| &f.end), w, cx);
        for input in [&value, &end] {
            cx.subscribe(input, |s, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) && s.page == Page::Dashboard {
                    s.submit_filter(cx);
                }
            })
            .detach();
        }
        Self {
            fields,
            index,
            field,
            op: filter.map(|f| f.operator).unwrap_or_default(),
            value,
            end,
        }
    }

    fn rule(&self, cx: &App) -> Result<Filter> {
        let arity = self.op.arity();
        let rule = Filter {
            field: self.field.clone(),
            operator: self.op,
            value: if arity > 0 {
                self.value.read(cx).value().to_string()
            } else {
                String::new()
            },
            end: if arity > 1 {
                self.end.read(cx).value().to_string()
            } else {
                String::new()
            },
        };
        rule.validate()?;
        Ok(rule)
    }

    fn draft(&self, page: &DashboardPage, cx: &App) -> Result<Vec<Filter>> {
        let mut next = page.filters.clone();
        let rule = self.rule(cx)?;
        if let Some(index) = self.index {
            *next.get_mut(index).context(tr("筛选条件已移除"))? = rule;
        } else {
            ensure!(
                next.len() < MAX_FILTERS,
                tf!(
                    "每页最多保留 {MAX_FILTERS} 个条件",
                    "At most {MAX_FILTERS} filters per page"
                )
            );
            next.push(rule);
        }
        ensure!(
            next.iter()
                .enumerate()
                .all(|(i, rule)| !next.iter().take(i).any(|other| other == rule)),
            tr("筛选条件重复")
        );
        Ok(next)
    }

    fn body(&self, page: &DashboardPage, compact: bool, s: &Studio, cx: &Context<Studio>) -> Div {
        let busy = s.busy.is_some();
        let narrow = s.narrow_pane();
        let field = short(&self.field, if compact { 11 } else { 19 });
        let focus = page.matches_field(&self.field);
        let hint = match self.op {
            Operator::DateRange => tr("YYYY-MM-DD，含首尾两天"),
            Operator::NumberRange => tr("包含上下限"),
            Operator::OneOf => tr("逗号分隔多个值"),
            Operator::RecentDays => tr("含今天，按本机日期计算"),
            Operator::Contains => tr("忽略大小写"),
            _ => tr("多个条件同时满足"),
        };
        let rule = row()
            .gap_2()
            .child(choice(
                "board-field",
                if compact { 108. } else { 162. },
                field,
                self.fields.clone(),
                cx,
                |s, i, _, _| {
                    if let Some(editor) = &mut s.charts.controls.editor
                        && let Some(name) = editor.fields.get(i)
                    {
                        editor.field = name.clone();
                    }
                },
            ))
            .child(choice(
                "board-operator",
                if narrow {
                    142.
                } else if compact {
                    by_locale(100., 134.)
                } else {
                    by_locale(117., 134.)
                },
                self.op.label(),
                Operator::ALL.iter().map(|op| op.label().into()).collect(),
                cx,
                |s, i, _, _| {
                    if let Some(editor) = &mut s.charts.controls.editor
                        && let Some(&op) = Operator::ALL.get(i)
                    {
                        editor.op = op;
                    }
                },
            ));
        let value = row()
            .gap_2()
            .when(self.op.arity() > 0, |r| {
                r.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(text_field(&self.value).aria_label(tr("看板筛选值"))),
                )
            })
            .when(self.op.arity() > 1, |r| {
                r.child(caption(tr("至"))).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(text_field(&self.end).aria_label(tr("看板筛选结束值"))),
                )
            })
            .when(self.op.arity() == 0, |r| r.child(div().flex_1()))
            .child(
                action_btn(
                    "apply-board-filter",
                    I::Check,
                    if self.index.is_some() {
                        tr("更新")
                    } else {
                        tr("应用")
                    },
                )
                .disabled(busy)
                .on_click(cx.listener(|s, _, _, cx| s.submit_filter(cx))),
            );
        let close = icon_btn("close-board-filter", I::X, tr("取消编辑"))
            .disabled(busy)
            .on_click(cx.listener(|s, _, _, cx| {
                s.charts.controls.editor = None;
                s.error = None;
                cx.notify();
            }));
        // Beside a query the value takes a line of its own.
        let form = if narrow {
            column()
                .gap_2()
                .child(rule.child(div().flex_1()).child(close))
                .child(value)
        } else {
            rule.child(value.flex_1().min_w_0()).child(close)
        };
        let scope = if narrow {
            tf!(
                "关联 {focus} 幅表图 · {hint}",
                "Linked charts: {focus} · {hint}"
            )
        } else {
            tf!(
                "关联 {focus} 幅表图 · 在各图采样范围内筛选 · {hint}",
                "Linked charts: {focus} · filters within the sampled range of each chart · {hint}"
            )
        };
        column()
            .px_4()
            .py_2()
            .gap_1()
            .border_b_1()
            .border_color(line())
            .flex_shrink_0()
            .child(form)
            .child(caption(scope).truncate())
    }
}

impl Charts {
    pub(super) fn current_page(&self) -> Option<&DashboardPage> {
        self.controls
            .preview
            .as_ref()
            .or_else(|| self.board.as_ref()?.data.pages.get(self.page))
    }

    pub(super) fn editing_controls(&self) -> bool {
        self.controls.editor.is_some() || self.controls.note.is_some()
    }
}

impl Studio {
    pub(super) fn edit_filter(
        &mut self,
        index: Option<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let Some(page) = self.charts.current_page() else {
            return;
        };
        if index.is_none() && page.filters.len() >= MAX_FILTERS {
            self.error = Some(tf!(
                "每页最多保留 {MAX_FILTERS} 个筛选条件，请先编辑或移除现有条件",
                "At most {MAX_FILTERS} filters per page. Edit or remove one first"
            ));
        } else {
            self.charts.controls.editor = Some(Editor::new(page, index, w, cx));
            self.charts.deleting = None;
            self.message = None;
            self.error = None;
        }
        cx.notify();
    }

    fn submit_filter(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let charts = &self.charts;
        let (Some(editor), Some(page)) = (&charts.controls.editor, charts.current_page()) else {
            return;
        };
        match editor.draft(page, cx) {
            Ok(filters) => self.preview_filters(filters, cx),
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    fn remove_filter(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(page) = self.charts.current_page() else {
            return;
        };
        let mut filters = page.filters.clone();
        if index < filters.len() {
            filters.remove(index);
            self.preview_filters(filters, cx);
        }
    }

    pub(super) fn preview_filters(&mut self, filters: Vec<Filter>, cx: &mut Context<Self>) {
        if let Some(page) = self.charts.current_page() {
            self.preview_controls(filters, page.slicers.clone(), cx);
        }
    }

    pub(super) fn preview_controls(
        &mut self,
        filters: Vec<Filter>,
        slicers: Vec<Slicer>,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let Some(page) = self.charts.current_page().cloned() else {
            return;
        };
        let db = self.source();
        let objects = self.objects.clone();
        self.run(
            tr("更新筛选结果"),
            move |cancel| async move {
                let (updated, _) = page
                    .configured(filters, slicers, &db, &objects, &cancel)
                    .await?;
                Ok(updated)
            },
            |s, page, _| {
                s.charts.controls.preview = Some(page);
                s.charts.controls.editor = None;
                s.charts.deleting = None;
            },
            cx,
        );
    }

    fn store_filters(&mut self, cx: &mut Context<Self>) {
        let c = &self.charts;
        let (Some(mut board), Some(page)) = (c.board.clone(), c.controls.preview.clone()) else {
            return;
        };
        let Some(slot) = board.data.pages.get_mut(c.page) else {
            return;
        };
        *slot = page;
        self.save_board(board, c.page, cx);
    }

    /// Uses this page's filters on the other pages too, and saves the board.
    fn share_filters(&mut self, cx: &mut Context<Self>) {
        let c = &self.charts;
        let (Some(mut board), Some(page)) = (c.board.clone(), c.current_page().cloned()) else {
            return;
        };
        let index = c.page;
        let Some(slot) = board.data.pages.get_mut(index) else {
            return;
        };
        *slot = page;
        let (config, db) = (self.active.config.clone(), self.source());
        let objects = self.objects.clone();
        self.run(
            tr("应用到全部页面"),
            move |cancel| async move {
                let changed = board
                    .data
                    .share_filters(index, &db, &objects, &cancel)
                    .await?;
                let board =
                    tokio::task::spawn_blocking(move || board::library(&config)?.save(board))
                        .await??;
                Ok((changed, board))
            },
            |s, (changed, board), _| {
                s.charts.board = Some(board);
                s.charts.controls = Controls::default();
                s.message = Some(tf!(
                    "已保存，另有 {changed} 个页面使用了这些条件",
                    "Saved. Other pages that now use these filters: {changed}"
                ));
            },
            cx,
        );
    }

    pub(super) fn filter_controls(
        &self,
        page: &DashboardPage,
        compact: bool,
        cx: &Context<Self>,
    ) -> Div {
        let c = &self.charts;
        let busy = self.busy.is_some();
        let temporary = c.controls.preview.is_some();
        // Beside a query the filters need the room of the labels.
        let narrow = self.narrow_pane();
        let mut controls = column().flex_shrink_0();
        if !page.filters.is_empty() || temporary {
            let chips = row()
                .id("dashboard-filters")
                .flex_1()
                .min_w_0()
                .gap_1()
                .overflow_x_scroll()
                .when(page.filters.is_empty(), |r| {
                    r.child(caption(tr("看板预览")))
                })
                .children(page.filters.iter().enumerate().map(|(i, filter)| {
                    let title = filter.summary();
                    row()
                        .flex_shrink_0()
                        .rounded(px(6.))
                        .bg(selected())
                        .child(
                            tool(
                                ("filter-edit", i),
                                I::ListFilter,
                                short(&title, if compact { 20 } else { 32 }),
                            )
                            .text_color(accent())
                            .tooltip(title)
                            .disabled(busy)
                            .on_click(
                                cx.listener(move |s, _, w, cx| s.edit_filter(Some(i), w, cx)),
                            ),
                        )
                        .child(
                            icon_btn(("filter-remove", i), I::X, tr("移除此条件"))
                                .disabled(busy)
                                .on_click(cx.listener(move |s, _, _, cx| s.remove_filter(i, cx))),
                        )
                }));
            controls = controls.child(
                toolbar()
                    .h(px(42.))
                    .child(caption(if temporary {
                        tr("本次")
                    } else {
                        tr("默认")
                    }))
                    .child(chips)
                    .when(page.filters.len() > 1, |r| {
                        r.child(
                            icon_btn("clear-board-filters", I::Eraser, tr("清空本页所有筛选条件"))
                                .disabled(busy)
                                .on_click(
                                    cx.listener(|s, _, _, cx| s.preview_filters(Vec::new(), cx)),
                                ),
                        )
                    })
                    .when(
                        !page.filters.is_empty()
                            && !c.presenting
                            && c.board.as_ref().is_some_and(|b| b.data.pages.len() > 1),
                        |r| {
                            r.child(
                                compact_tool(
                                    "share-board-filters",
                                    I::Layers,
                                    tr("应用到全部页面"),
                                    narrow,
                                )
                                .tooltip(tr("把这些条件保存到所有含有相同字段的页面"))
                                .disabled(busy || c.editing_controls())
                                .on_click(cx.listener(|s, _, _, cx| s.share_filters(cx))),
                            )
                        },
                    )
                    .when(temporary, |r| {
                        r.child(
                            compact_tool("revert-board-filters", I::Undo2, tr("还原"), narrow)
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.charts.controls = Controls::default();
                                    s.message = None;
                                    s.error = None;
                                    cx.notify();
                                })),
                        )
                        .when(!c.presenting, |r| {
                            r.child(
                                compact_tool(
                                    "store-board-filters",
                                    I::Save,
                                    tr("设为默认"),
                                    narrow,
                                )
                                .tooltip(tr("保存本页说明、条件、切片选择和汇总到本机，\
                                             定时导出也会使用这些条件"))
                                .disabled(busy || c.editing_controls())
                                .on_click(cx.listener(|s, _, _, cx| s.store_filters(cx))),
                            )
                        })
                    }),
            );
        }
        if let Some(editor) = &c.controls.editor {
            controls = controls.child(editor.body(page, compact, self, cx));
        }
        controls
    }
}
