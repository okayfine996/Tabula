use super::*;
use crate::{
    i18n::{count_text, rows_text, tf, tr},
    studio::builder::{Aggregate, Comparison, Condition, Field, JoinKind, Query},
};

pub(super) struct Builder {
    pub query: Option<Query>,
    filters: Vec<Entity<InputState>>,
    as_view: bool,
    name: Entity<InputState>,
    showing_sql: bool,
}

impl Builder {
    pub fn new(w: &mut Window, cx: &mut Context<Studio>) -> Self {
        Self {
            query: None,
            filters: Vec::new(),
            as_view: false,
            name: text_input(tr("视图名称"), "", w, cx),
            showing_sql: false,
        }
    }
    fn sql(&self, kind: &DatabaseKind, namespace: &str, cx: &App) -> anyhow::Result<String> {
        let mut model = self
            .query
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!(tr("请选择数据表")))?
            .clone();
        for (condition, input) in model.conditions.iter_mut().zip(&self.filters) {
            condition.value = input.read(cx).value().to_string();
        }
        let name = self.name.read(cx).value().to_string();
        model.sql(kind, namespace, self.as_view.then_some(name.as_str()))
    }
}

fn toggle(field: Field, q: &mut Query) {
    if let Some(i) = q.fields.iter().position(|f| *f == field) {
        q.fields.remove(i);
    } else {
        q.fields.push(field);
    }
    q.order.clear();
}
impl Studio {
    pub(super) fn load_builder(&mut self, table: String, join: bool, cx: &mut Context<Self>) {
        if table.is_empty() {
            return;
        }
        let driver = self.active.driver.clone();
        let ns = self.ns().to_string();
        self.run(
            tr("正在读取字段"),
            move |_| async move { driver.describe_table(&ns, &table).await },
            move |s, schema, cx| {
                if schema.columns.is_empty() {
                    s.error = Some(tr("没有可用的字段").into());
                    return;
                }
                if join && let Some(q) = &mut s.builder.query {
                    if let Err(e) = q.attach(schema) {
                        s.error = Some(e.to_string());
                    }
                } else {
                    s.table = schema.name.clone();
                    s.builder.query = Some(Query::new(schema));
                    s.builder.filters.clear();
                    s.builder.showing_sql = false;
                }
                cx.notify();
            },
            cx,
        );
    }
    fn change_builder(&mut self, change: impl FnOnce(&mut Query), cx: &mut Context<Self>) {
        if let Some(q) = &mut self.builder.query {
            change(q);
        }
        cx.notify();
    }
    fn source_fields(&self, q: &Query, compact: bool, cx: &Context<Self>) -> Div {
        let mut all = column();
        for (source, table) in q.tables.iter().enumerate() {
            let cols = table.columns.len();
            let selected_count = q.fields.iter().filter(|f| f.source == source).count();
            let mut head = row()
                .gap_2()
                .child(heading(I::Table2, table.name.clone()))
                .when(q.tables.len() > 1, |r| {
                    r.child(caption(format!("t{}", source + 1)))
                })
                .child(div().flex_1())
                .child(caption(format!("{selected_count} / {cols}")))
                .child(
                    chip(("field-all", source))
                        .child(if selected_count == cols {
                            tr("清空")
                        } else {
                            tr("全选")
                        })
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.change_builder(
                                |q| {
                                    q.fields.retain(|f| f.source != source);
                                    if selected_count != cols {
                                        q.fields.extend(
                                            (0..cols).map(|column| Field { source, column }),
                                        );
                                    }
                                    q.order.clear();
                                },
                                cx,
                            )
                        })),
                );
            let mut part = section();
            if source == 0 {
                let tables = self.objects.clone();
                let mut actions = row().gap_2().child(choice(
                    "base",
                    if compact { 206. } else { 224. },
                    table.name.clone(),
                    tables.clone(),
                    cx,
                    move |s, i, _, cx| {
                        if let Some(name) = tables.get(i) {
                            s.load_builder(name.clone(), false, cx);
                        }
                    },
                ));
                let tables = self.objects.clone();
                actions = actions.child(choice(
                    "join",
                    137.,
                    tr("＋ 关联表"),
                    tables.clone(),
                    cx,
                    move |s, i, _, cx| {
                        if let Some(name) = tables.get(i) {
                            s.load_builder(name.clone(), true, cx);
                        }
                    },
                ));
                part = part.child(actions);
            } else {
                let index = source - 1;
                let join = &q.joins[index];
                let left = q
                    .available()
                    .into_iter()
                    .filter(|f| f.source < source)
                    .collect::<Vec<_>>();
                let labels = left.iter().map(|f| q.label(*f)).collect();
                let right = table.columns.iter().map(|c| c.name.clone()).collect();
                let width = match (self.half_width(), compact) {
                    (true, _) => 170.,
                    (_, true) => 119.,
                    _ => 141.,
                };
                let join_kind = join.kind;
                let mut join_row = row().gap_1().child(choice(
                    ("kind", source),
                    104.,
                    join_kind.label(),
                    JoinKind::ALL.iter().map(|k| k.label().into()).collect(),
                    cx,
                    move |s, i, _, cx| {
                        s.change_builder(|q| q.joins[index].kind = JoinKind::ALL[i], cx)
                    },
                ));
                if join_kind != JoinKind::Cross {
                    join_row = join_row
                        .child(choice(
                            ("join-left", source),
                            width,
                            q.label(join.left),
                            labels,
                            cx,
                            move |s, i, _, cx| {
                                s.change_builder(|q| q.joins[index].left = left[i], cx)
                            },
                        ))
                        .child("=")
                        .child(choice(
                            ("join-right", source),
                            width,
                            table.columns[join.right].name.clone(),
                            right,
                            cx,
                            move |s, i, _, cx| s.change_builder(|q| q.joins[index].right = i, cx),
                        ));
                }
                part = part.child(join_row);
                if source == q.joins.len() {
                    head = head.child(
                        icon_btn(("remove-join", source), I::X, tr("移除关联")).on_click(
                            cx.listener(|s, _, _, cx| {
                                let Some(q) = &mut s.builder.query else {
                                    return;
                                };
                                let n = q.tables.len() - 1;
                                let retained = q
                                    .conditions
                                    .iter()
                                    .zip(&s.builder.filters)
                                    .filter(|(c, _)| c.field.source < n)
                                    .map(|(_, input)| input.clone())
                                    .collect();
                                s.builder.filters = retained;
                                q.remove_last_join();
                                cx.notify();
                            }),
                        ),
                    );
                }
            }
            let fields = row()
                .flex_wrap()
                .gap_1()
                .children(table.columns.iter().enumerate().map(|(column, col)| {
                    let field = Field { source, column };
                    switch(
                        (SharedString::from(format!("field-{source}")), column),
                        col.name.clone(),
                        q.fields.contains(&field),
                    )
                    .on_click(
                        cx.listener(move |s, _, _, cx| s.change_builder(|q| toggle(field, q), cx)),
                    )
                }));
            all = all.child(part.child(head).child(fields));
        }
        all
    }

    fn query_filters(&self, q: &Query, compact: bool, cx: &Context<Self>) -> Div {
        let mut body = section().child(
            row()
                .gap_2()
                .child(heading(I::ListFilter, tr("筛选条件")))
                .child(div().flex_1())
                .when(q.conditions.len() > 1, |r| {
                    r.child(
                        chip("and-or")
                            .child(if q.any {
                                tr("满足任一项")
                            } else {
                                tr("满足所有项")
                            })
                            .on_click(
                                cx.listener(|s, _, _, cx| s.change_builder(|q| q.any = !q.any, cx)),
                            ),
                    )
                })
                .child(
                    tool("add-filter", I::Plus, tr("添加条件")).on_click(cx.listener(
                        |s, _, w, cx| {
                            if let Some(q) = &mut s.builder.query {
                                q.conditions.push(Condition {
                                    field: Field {
                                        source: 0,
                                        column: 0,
                                    },
                                    op: Comparison::Eq,
                                    value: String::new(),
                                    numeric: false,
                                });
                                s.builder.filters.push(text_input(tr("条件值"), "", w, cx));
                                cx.notify();
                            }
                        },
                    )),
                ),
        );
        for (index, cond) in q.conditions.iter().enumerate() {
            let fields = q.available();
            let names = fields.iter().map(|f| q.label(*f)).collect();
            let ops = Comparison::ALL
                .iter()
                .map(|op| op.label().to_owned())
                .collect();
            let input = &self.builder.filters[index];
            body = body.child(
                row()
                    .gap_1()
                    .child(choice(
                        ("where-field", index),
                        match (self.half_width(), compact) {
                            (true, _) => 170.,
                            (_, true) => 106.,
                            _ => 128.,
                        },
                        q.label(cond.field),
                        names,
                        cx,
                        move |s, i, _, cx| {
                            s.change_builder(|q| q.conditions[index].field = fields[i], cx)
                        },
                    ))
                    .child(choice(
                        ("op", index),
                        108.,
                        cond.op.label(),
                        ops,
                        cx,
                        move |s, i, _, cx| {
                            s.change_builder(|q| q.conditions[index].op = Comparison::ALL[i], cx)
                        },
                    ))
                    .child(div().flex_1().min_w_0().when(cond.op.needs_value(), |r| {
                        r.child(text_field(input).aria_label(tr("筛选条件值")))
                    }))
                    .when(
                        cond.op.needs_value()
                            && !matches!(cond.op, Comparison::Contains | Comparison::Starts),
                        |r| {
                            r.child(
                                switched(
                                    icon_btn(
                                        ("value-type", index),
                                        if cond.numeric { I::Hash } else { I::Type },
                                        tr("切换数字或文本"),
                                    ),
                                    cond.numeric,
                                )
                                .on_click(cx.listener(
                                    move |s, _, _, cx| {
                                        s.change_builder(
                                            |q| {
                                                q.conditions[index].numeric =
                                                    !q.conditions[index].numeric
                                            },
                                            cx,
                                        )
                                    },
                                )),
                            )
                        },
                    )
                    .child(
                        icon_btn(("rm-filter", index), I::X, tr("移除条件")).on_click(cx.listener(
                            move |s, _, _, cx| {
                                s.change_builder(
                                    |q| {
                                        q.conditions.remove(index);
                                    },
                                    cx,
                                );
                                s.builder.filters.remove(index);
                            },
                        )),
                    ),
            );
        }
        body
    }
    fn query_metrics(&self, q: &Query, cx: &Context<Self>) -> Div {
        let mut body = section().child(
            row()
                .gap_2()
                .child(heading(I::Sigma, tr("分组汇总")))
                .child(div().flex_1())
                .child(
                    tool("add-metric", I::Plus, tr("添加汇总")).on_click(cx.listener(
                        |s, _, _, cx| {
                            s.change_builder(
                                |q| {
                                    q.metrics.push((
                                        Aggregate::Count,
                                        Field {
                                            source: 0,
                                            column: 0,
                                        },
                                    ));
                                    q.order.clear();
                                },
                                cx,
                            )
                        },
                    )),
                ),
        );
        if !q.metrics.is_empty() {
            body = body.child(caption(tr("按上方勾选的字段分组。清空勾选可统计整表。")));
        }
        for (index, &(op, f)) in q.metrics.iter().enumerate() {
            let fields = q.available();
            let names = fields.iter().map(|f| q.label(*f)).collect();
            body = body.child(
                row()
                    .gap_2()
                    .child(choice(
                        ("aggregate", index),
                        132.,
                        op.label(),
                        Aggregate::ALL
                            .iter()
                            .map(|a| a.label().to_owned())
                            .collect(),
                        cx,
                        move |s, i, _, cx| {
                            s.change_builder(|q| q.metrics[index].0 = Aggregate::ALL[i], cx)
                        },
                    ))
                    .when(op != Aggregate::Count, |r| {
                        r.child(choice(
                            ("metric-col", index),
                            165.,
                            q.label(f),
                            names,
                            cx,
                            move |s, i, _, cx| {
                                s.change_builder(|q| q.metrics[index].1 = fields[i], cx)
                            },
                        ))
                    })
                    .child(div().flex_1())
                    .child(
                        icon_btn(("rm-metric", index), I::X, tr("删除汇总")).on_click(cx.listener(
                            move |s, _, _, cx| {
                                s.change_builder(
                                    |q| {
                                        q.metrics.remove(index);
                                        q.order.clear();
                                    },
                                    cx,
                                )
                            },
                        )),
                    ),
            );
        }
        body
    }
    fn query_order(&self, q: &Query, cx: &Context<Self>) -> Div {
        let names = q.projection_names().unwrap_or_default();
        let mut body = section().child(
            row()
                .gap_2()
                .child(heading(I::ArrowUpDown, tr("排序与限制")))
                .child(div().flex_1())
                .child(switch("distinct", tr("去重"), q.distinct).on_click(
                    cx.listener(|s, _, _, cx| s.change_builder(|q| q.distinct = !q.distinct, cx)),
                ))
                .child(
                    tool("add-order", I::Plus, tr("排序"))
                        .disabled(q.order.len() >= names.len())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.change_builder(
                                |q| {
                                    if let Some(i) = (0..q.fields.len() + q.metrics.len())
                                        .find(|i| !q.order.iter().any(|(j, _)| j == i))
                                    {
                                        q.order.push((i, false))
                                    }
                                },
                                cx,
                            )
                        })),
                ),
        );
        for (index, &(i, desc)) in q.order.iter().enumerate() {
            body = body.child(
                row()
                    .gap_2()
                    .child(choice(
                        ("order-field", index),
                        161.,
                        names[i].clone(),
                        names.clone(),
                        cx,
                        move |s, i, _, cx| {
                            s.change_builder(
                                |q| {
                                    if let Some(position) =
                                        q.order.iter().position(|(j, _)| *j == i)
                                    {
                                        q.order.swap(position, index);
                                    } else {
                                        q.order[index].0 = i;
                                    }
                                },
                                cx,
                            )
                        },
                    ))
                    .child(
                        chip(("direction", index))
                            .child(glyph(if desc { I::ArrowDown } else { I::ArrowUp }, 14.))
                            .child(if desc { tr("降序") } else { tr("升序") })
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.change_builder(|q| q.order[index].1 = !desc, cx)
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        icon_btn(("rm-order", index), I::X, tr("移除排序")).on_click(cx.listener(
                            move |s, _, _, cx| {
                                s.change_builder(
                                    |q| {
                                        q.order.remove(index);
                                    },
                                    cx,
                                )
                            },
                        )),
                    ),
            );
        }
        let limits = [
            Some(10),
            Some(50),
            Some(100),
            Some(500),
            Some(1000),
            Some(10000),
            None,
        ];
        let offsets = [None, Some(10), Some(50), Some(100), Some(500), Some(1000)];
        let label = |limit: Option<u32>| limit.map_or_else(|| tr("不限制").into(), rows_text);
        let off_label = |offset: Option<u32>| {
            offset.map_or_else(
                || tr("0（无偏移）").into(),
                |n| tf!("跳过 {} 行", "Skip {} rows", count_text(n)),
            )
        };
        body.child(
            row()
                .gap_3()
                .child(caption(tr("返回行数")))
                .child(choice(
                    "limit",
                    130.,
                    label(q.limit),
                    limits.into_iter().map(label).collect(),
                    cx,
                    move |s, i, _, cx| s.change_builder(|q| q.limit = limits[i], cx),
                ))
                .child(caption(tr("偏移量")))
                .child(choice(
                    "offset",
                    140.,
                    off_label(q.offset),
                    offsets.into_iter().map(off_label).collect(),
                    cx,
                    move |s, i, _, cx| s.change_builder(|q| q.offset = offsets[i], cx),
                )),
        )
    }

    fn import_from_editor(&mut self, cx: &mut Context<Self>) {
        let sql = self
            .owner
            .update(cx, |ws, cx| {
                ws.input
                    .as_ref()
                    .map(|input| input.read(cx).value().to_string())
            })
            .ok()
            .flatten()
            .unwrap_or_default();
        if sql.trim().is_empty() {
            self.error = Some(tr("当前编辑器为空，无法导入 SQL").into());
            cx.notify();
            return;
        }
        let driver = self.active.driver.clone();
        let ns = self.ns().to_string();
        let kind = self.kind().clone();
        let tables = self.objects.clone();
        self.run(
            tr("正在从 SQL 导入查询"),
            move |cancel| async move {
                let mut schemas = Vec::new();
                for name in tables.into_iter().take(64) {
                    dbtools::check_cancel(&cancel)?;
                    if sql
                        .to_ascii_lowercase()
                        .contains(&name.to_ascii_lowercase())
                        && let Ok(schema) = driver.describe_table(&ns, &name).await
                    {
                        schemas.push(schema);
                    }
                }
                Query::from_sql(&sql, &kind, &schemas)
            },
            |s, query, cx| {
                s.table = query.tables[0].name.clone();
                s.builder.filters.clear();
                s.builder.query = Some(query);
                s.builder.showing_sql = false;
                cx.notify();
            },
            cx,
        );
    }

    pub(super) fn builder_body(&self, compact: bool, cx: &Context<Self>) -> Div {
        let builder = &self.builder;
        let Some(q) = &builder.query else {
            if self.busy.is_some() {
                return blank(I::Loader, tr("正在读取字段"), "");
            }
            let tables = self.objects.clone();
            return blank(
                I::Table2,
                tr("选择数据表"),
                tr("关联字段、设置筛选条件并生成 SQL"),
            )
            .child(
                row()
                    .gap_2()
                    .child(choice(
                        "base",
                        213.,
                        tr("选择表或视图"),
                        tables.clone(),
                        cx,
                        move |s, i, _, cx| s.load_builder(tables[i].clone(), false, cx),
                    ))
                    .child(
                        tool("import-builder-sql", I::FileCode, tr("从当前 SQL 导入"))
                            .on_click(cx.listener(|s, _, _, cx| s.import_from_editor(cx))),
                    ),
            );
        };
        let sql = builder.sql(self.kind(), self.ns(), cx);
        let disabled = sql.is_err() || self.busy.is_some();
        let view = builder.as_view;
        let statement = sql.as_ref().cloned().unwrap_or_default();
        let send = statement.clone();
        let run = statement.clone();
        let body = column()
            .child(self.source_fields(q, compact, cx))
            .child(self.query_filters(q, compact, cx))
            .child(self.query_metrics(q, cx))
            .child(self.query_order(q, cx));
        let full = builder.showing_sql;
        // Beside a query there is no room for two columns, so the SQL goes below the form.
        let stacked = self.half_width();
        let preview = column()
            .min_w_0()
            .bg(panel())
            .border_color(line())
            .map(|p| {
                if stacked && !full {
                    p.w_full().h(relative(0.4)).flex_shrink_0().border_t_1()
                } else {
                    p.flex_1().h_full().border_l_1()
                }
            })
            .child(
                row()
                    .flex_shrink_0()
                    .h(px(44.))
                    .px_4()
                    .gap_2()
                    .child(heading(I::SquareTerminal, tr("SQL 预览")))
                    .child(div().flex_1())
                    .child(
                        icon_btn("copy-built", I::Copy, tr("复制 SQL"))
                            .disabled(disabled)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(statement.clone().into())
                            })),
                    ),
            )
            .child(scroll_body(
                column().px_4().pb_4().gap_1().child(match sql {
                    Ok(text) => div()
                        .text_color(ink())
                        .text_size(px(13.))
                        .line_height(relative(1.55))
                        .child(SqlText::new(
                            "built-sql",
                            crate::sql_highlighting::language_for(self.kind()),
                            text,
                        )),
                    Err(e) => div().text_color(warning()).child(e.to_string()),
                }),
            ));
        column()
            .flex_1()
            .overflow_hidden()
            .child(
                row()
                    .gap_2()
                    .h(px(46.))
                    .px_4()
                    .border_b_1()
                    .border_color(line())
                    .flex_shrink_0()
                    .child(
                        leading_switch("make-view", tr("创建视图"), view).on_click(cx.listener(
                            |s, _, _, cx| {
                                s.builder.as_view = !s.builder.as_view;
                                if s.builder.as_view
                                    && let Some(q) = &mut s.builder.query
                                {
                                    q.limit = None;
                                }
                                cx.notify();
                            },
                        )),
                    )
                    .when(view, |r| {
                        r.child(
                            div()
                                .w(px(194.))
                                .child(text_field(&builder.name).aria_label(tr("视图名称"))),
                        )
                    })
                    .child(div().flex_1())
                    .child(caption(tf!(
                        "{} 张表 · {} 个输出字段",
                        "Tables: {} · Output columns: {}",
                        q.tables.len(),
                        q.fields.len() + q.metrics.len()
                    )))
                    .child(
                        icon_btn(
                            "expand-sql",
                            if full { I::Minimize2 } else { I::Maximize2 },
                            tr("切换完整预览"),
                        )
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.builder.showing_sql = !s.builder.showing_sql;
                            cx.notify()
                        })),
                    ),
            )
            .child(
                if stacked { column() } else { row() }
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .when(!full, |r| {
                        let form = column().child(scroll_body(body));
                        r.child(if stacked {
                            form.w_full().flex_1().min_h_0()
                        } else {
                            form.w(px(if compact { 410. } else { 485. }))
                                .h_full()
                                .flex_shrink_0()
                        })
                    })
                    .child(preview),
            )
            .child(
                footer()
                    .child(footer_note(if view {
                        tr("先在编辑器核对视图定义，再执行。")
                    } else {
                        tr("执行后保留生成的 SQL。")
                    }))
                    .child(
                        // A view is only created from the editor, so that is its main action.
                        if view { action_btn } else { tool }(
                            "send-sql",
                            I::SquareTerminal,
                            tr("打开到编辑器"),
                        )
                        .disabled(disabled)
                        .on_click(
                            cx.listener(move |s, _, w, cx| s.to_editor(send.clone(), false, w, cx)),
                        ),
                    )
                    .when(!view, |r| {
                        r.child(
                            action_btn("run-built", I::Play, tr("运行查询"))
                                .disabled(disabled)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.to_editor(run.clone(), true, w, cx)
                                })),
                        )
                    }),
            )
    }
}
