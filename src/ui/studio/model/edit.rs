use super::*;
use crate::i18n::tr;

impl Studio {
    fn change_column(&mut self, cx: &mut Context<Self>) {
        let m = &self.model;
        let (i, col) = (m.current, m.editing);
        let mut field = model::column(
            m.column_name.read(cx).value().trim().to_owned(),
            m.column_type.read(cx).value().trim().to_owned(),
            m.primary,
            m.nullable,
        );
        let default_raw = m.column_default.read(cx).value().trim().to_owned();
        let comment_raw = m.column_comment.read(cx).value().trim().to_owned();
        field.default_value = (!default_raw.is_empty()).then_some(default_raw);
        field.comment = (!comment_raw.is_empty()).then_some(comment_raw);
        if let Some(prev) = col.and_then(|j| m.doc.entities.get(i)?.table.columns.get(j)) {
            field.extra = prev.extra.clone();
        }
        if self.revise(|d| d.field(i, col, field).map(|_| ()), cx) {
            self.model.select(i)
        }
    }
    fn change_entity(&mut self, cx: &mut Context<Self>) {
        let m = &self.model;
        let i = m.current;
        let name = m.table_name.read(cx).value().trim().to_owned();
        let note = m.note.read(cx).value().trim().to_owned();
        if self.revise(
            |d| {
                d.rename(i, name)?;
                d.entities[i].note = note;
                Ok(())
            },
            cx,
        ) {
            self.model.select(i)
        }
    }
    pub(super) fn model_fields(&self, compact: bool, cx: &Context<Self>) -> Div {
        let m = &self.model;
        let i = m.current;
        let top = toolbar()
            .child(self.model_table_choice(if compact { 123. } else { 174. }, cx))
            .child(
                compact_tool("add-entity", I::Plus, tr("新表"), self.half_width())
                    .on_click(cx.listener(|s, _, _, cx| s.create_entity(cx))),
            )
            .child(separator())
            .child(input(&m.table_name, tr("表名"), 0.))
            .child(
                compact_tool("apply-name", I::Check, tr("应用表名"), self.half_width())
                    .disabled(m.doc.entities.is_empty())
                    .on_click(cx.listener(|s, _, _, cx| s.change_entity(cx))),
            )
            .child(
                icon_btn(
                    "delete-entity",
                    I::Trash,
                    tr("从模型移除实体及相关外键，可撤销"),
                )
                .disabled(m.doc.entities.is_empty())
                .on_click(cx.listener(move |s, _, _, cx| {
                    if s.revise(|d| d.remove_table(i), cx) {
                        s.model.select(i)
                    }
                })),
            );
        let out = column().flex_1().min_h_0().child(top);
        let Some(entity) = m.doc.entities.get(i) else {
            return out.child(blank(
                I::Table2,
                tr("模型暂无实体"),
                tr("点击新表，添加表和字段。"),
            ));
        };
        // In a narrow pane the type goes below the name, so that both are readable.
        let narrow = self.narrow_pane();
        let mut lines = column().child(
            table_header()
                .child(cell(34., tr("键")))
                .child(cell(0., by_locale(tr("字段名"), "Column name")))
                .when(!narrow, |header| {
                    header
                        .child(cell(0., tr("数据类型")))
                        .child(cell(70., tr("可空")))
                })
                .child(cell(125., tr("操作"))),
        );
        for (j, c) in entity.table.columns.iter().enumerate() {
            let key = if c.primary_key {
                "PK"
            } else if entity.table.foreign_keys.iter().any(|f| f.column == c.name) {
                "FK"
            } else {
                ""
            };
            let mut actions = row().w(px(125.)).gap_1();
            for (up, icon) in [(true, I::ArrowUp), (false, I::ArrowDown)] {
                actions = actions.child(
                    icon_btn(
                        (if up { "col-up" } else { "col-down" }, j),
                        icon,
                        if up { tr("上移") } else { tr("下移") },
                    )
                    .disabled(if up {
                        j == 0
                    } else {
                        j + 1 == entity.table.columns.len()
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.revise(
                            |d| {
                                let fields = &mut d.entities[i].table.columns;
                                fields.swap(j, if up { j - 1 } else { j + 1 });
                                Ok(())
                            },
                            cx,
                        ) {
                            s.model.select(i)
                        }
                    })),
                )
            }
            actions = actions
                .child(
                    icon_btn(
                        ("edit-model-field", j),
                        I::Pencil,
                        by_locale(tr("编辑字段"), "Edit column"),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.model.editing = Some(j);
                        s.model.pending_reset = true;
                        cx.notify()
                    })),
                )
                .child(
                    icon_btn(
                        ("remove-model-field", j),
                        I::Trash,
                        tr("移除字段及依赖此字段的索引和外键，可撤销"),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if s.revise(|d| d.remove_field(i, j), cx) {
                            s.model.select(i)
                        }
                    })),
                );
            let nullable = c.nullable && !c.primary_key;
            let line = table_row()
                .when(m.editing == Some(j), |r| r.bg(selected()))
                .child(cell(34., key).text_color(accent()).text_xs());
            let line = if narrow {
                let details = if nullable {
                    format!("{} · {}", c.data_type, tr("可空"))
                } else {
                    c.data_type.clone()
                };
                line.h(STACKED_ROW).child(stacked(c.name.clone(), details))
            } else {
                line.child(cell(0., c.name.clone()).font_medium())
                    .child(cell(0., c.data_type.clone()).text_color(subtext()))
                    .child(cell(70., if nullable { tr("是") } else { tr("否") }))
            };
            lines = lines.child(line.child(actions));
        }
        let edit = section()
            .border_t_1()
            .border_color(line())
            .flex_shrink_0()
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .when(!self.half_width(), |r| {
                        r.child(caption(if m.editing.is_some() {
                            tr("修改字段")
                        } else {
                            tr("新增字段")
                        }))
                    })
                    .child(input(&m.column_name, tr("字段名称"), 0.).min_w(px(120.)))
                    .child(input(
                        &m.column_type,
                        tr("字段类型"),
                        if compact { 104. } else { 150. },
                    ))
                    .child(choice(
                        "model-type",
                        78.,
                        tr("类型"),
                        TYPES.iter().map(|s| s.to_string()).collect(),
                        cx,
                        |s, i, w, cx| {
                            s.model
                                .column_type
                                .update(cx, |t, cx| t.set_value(TYPES[i], w, cx))
                        },
                    ))
                    .child(
                        switch("model-pk", tr("主键"), m.primary).on_click(cx.listener(
                            |s, _, _, cx| {
                                s.model.primary = !s.model.primary;
                                if s.model.primary {
                                    s.model.nullable = false
                                };
                                cx.notify()
                            },
                        )),
                    )
                    .child(
                        switch("model-null", tr("可空"), m.nullable).on_click(cx.listener(
                            |s, _, _, cx| {
                                if !s.model.primary {
                                    s.model.nullable = !s.model.nullable;
                                    cx.notify()
                                }
                            },
                        )),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .child(input(&m.column_default, tr("默认值（可留空）"), 0.))
                    .child(input(&m.column_comment, tr("列注释（可留空）"), 0.)),
            )
            .child(
                row()
                    .gap_2()
                    .child(caption(tr("修改仅作用于本地模型")).truncate())
                    .child(div().flex_1())
                    .when(m.editing.is_some(), |r| {
                        r.child(tool("cancel-field", I::X, tr("取消")).on_click(cx.listener(
                            move |s, _, _, cx| {
                                s.model.select(i);
                                cx.notify()
                            },
                        )))
                    })
                    .child(
                        action_btn(
                            "apply-field",
                            I::Check,
                            if m.editing.is_some() {
                                tr("应用修改")
                            } else {
                                by_locale(tr("添加字段"), "Add column")
                            },
                        )
                        .disabled(m.column_name.read(cx).value().trim().is_empty())
                        .on_click(cx.listener(|s, _, _, cx| s.change_column(cx))),
                    ),
            );
        out.child(scroll_body(lines)).child(edit)
    }
    pub(super) fn model_links(&self, compact: bool, cx: &Context<Self>) -> Div {
        let m = &self.model;
        let i = m.current;
        let out = column().flex_1().min_h_0().child(
            toolbar()
                .child(caption(tr("当前表")))
                .child(self.model_table_choice(172., cx))
                .child(div().flex_1())
                .child(
                    tool(
                        "model-edit-fields",
                        I::Pencil,
                        by_locale(tr("编辑字段"), "Edit columns"),
                    )
                    .on_click(cx.listener(|s, _, _, cx| s.model_stage(Stage::Fields, cx))),
                ),
        );
        let Some(e) = m.doc.entities.get(i) else {
            return out.child(blank(
                I::Link,
                tr("请先新建表"),
                tr("选择字段页，添加实体和主键。"),
            ));
        };
        let fields = e
            .table
            .columns
            .iter()
            .map(|c| c.name.clone())
            .collect::<Vec<_>>();
        let tables = m.doc.table_names();
        let other = m
            .doc
            .entities
            .get(m.other)
            .map(|e| {
                e.table
                    .columns
                    .iter()
                    .map(|c| c.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let width = if compact { 118. } else { 158. };
        let current = |values: &[String], index| {
            values
                .get(index)
                .cloned()
                .unwrap_or_else(|| tr("选择字段").into())
        };
        let mut body = column().child(
            section()
                .child(heading(I::Link2, tr("外键关系")))
                .child(caption(tr(
                    "依次选择本表字段、引用表、目标键与父记录删除规则"
                )))
                .child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(choice(
                            "model-source-col",
                            width,
                            current(&fields, m.link_col),
                            fields.clone(),
                            cx,
                            |s, i, _, _| s.model.link_col = i,
                        ))
                        .child(glyph(I::ArrowRight, 14.))
                        .child(choice(
                            "model-target-table",
                            width,
                            current(&tables, m.other),
                            tables,
                            cx,
                            |s, i, _, _| {
                                s.model.other = i;
                                s.model.foreign = 0
                            },
                        ))
                        .child(choice(
                            "model-target-col",
                            width,
                            current(&other, m.foreign),
                            other.clone(),
                            cx,
                            |s, i, _, _| s.model.foreign = i,
                        ))
                        .child(choice(
                            "model-on-delete",
                            132.,
                            ACTIONS[m.on_delete],
                            ACTIONS.iter().map(|t| t.to_string()).collect(),
                            cx,
                            |s, i, _, _| s.model.on_delete = i,
                        ))
                        .child(div().flex_1())
                        .child(
                            action_btn("model-add-fk", I::Plus, tr("关联"))
                                .disabled(fields.is_empty() || other.is_empty())
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    let m = &s.model;
                                    let args =
                                        (m.link_col, m.other, m.foreign, ACTIONS[m.on_delete]);
                                    s.revise(
                                        |doc| doc.relate(i, args.0, args.1, args.2, args.3),
                                        cx,
                                    );
                                })),
                        ),
                ),
        );
        for (j, f) in e.table.foreign_keys.iter().enumerate() {
            let name = f.name.clone();
            body = body.child(
                table_row()
                    .child(cell(0., f.column.clone()))
                    .child(glyph(I::ArrowRight, 14.).text_color(accent()))
                    .child(cell(
                        0.,
                        format!("{}.{}", f.referenced_table, f.referenced_column),
                    ))
                    .child(cell(120., f.on_delete.clone()).text_color(muted()))
                    .child(
                        icon_btn(("remove-link", j), I::Trash, tr("移除该外键")).on_click(
                            cx.listener(move |s, _, _, cx| {
                                s.revise(
                                    |doc| {
                                        doc.entities[i]
                                            .table
                                            .foreign_keys
                                            .retain(|f| f.name != name);
                                        Ok(())
                                    },
                                    cx,
                                );
                            }),
                        ),
                    ),
            );
        }
        // The box of the first column lines up with the heading above it.
        let mut keys = row().flex_wrap().gap_1().ml_neg_2();
        for (j, name) in fields.iter().enumerate() {
            let order = m.index_fields.iter().position(|&n| n == j);
            let label = if let Some(n) = order {
                format!("{} · {name}", n + 1)
            } else {
                name.to_owned()
            };
            keys = keys.child(
                switch(("model-index-col", j), label, order.is_some()).on_click(cx.listener(
                    move |s, _, _, cx| {
                        if s.model.index_fields.contains(&j) {
                            s.model.index_fields.retain(|&n| n != j)
                        } else {
                            s.model.index_fields.push(j)
                        }
                        cx.notify()
                    },
                )),
            )
        }
        body =
            body.child(
                section()
                    .child(heading(I::Columns3, by_locale(tr("索引"), "Indexes")))
                    .child(keys)
                    .child(
                        row()
                            .gap_2()
                            .child(input(&m.index, tr("索引名称"), 0.))
                            .child(switch("model-unique", tr("唯一"), m.unique).on_click(
                                cx.listener(|s, _, _, cx| {
                                    s.model.unique = !s.model.unique;
                                    cx.notify()
                                }),
                            ))
                            .child(
                                action_btn("model-add-index", I::Plus, tr("添加索引"))
                                    .disabled(m.index_fields.is_empty())
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        let cols = s
                                            .model
                                            .index_fields
                                            .iter()
                                            .filter_map(|&i| fields.get(i).cloned())
                                            .collect();
                                        let name = s.model.index.read(cx).value().trim().to_owned();
                                        let unique = s.model.unique;
                                        if s.revise(|d| d.add_index(i, cols, name, unique), cx) {
                                            s.model.select(i)
                                        }
                                    })),
                            ),
                    ),
            );
        for (j, ix) in e.table.indexes.iter().enumerate() {
            body = body.child(
                table_row()
                    .child(cell(0., ix.name.clone()))
                    .child(cell(0., ix.columns.join(", ")))
                    .child(caption(if ix.unique {
                        tr("唯一")
                    } else {
                        tr("普通")
                    }))
                    .child(
                        icon_btn(("remove-model-index", j), I::Trash, tr("移除索引")).on_click(
                            cx.listener(move |s, _, _, cx| {
                                s.revise(
                                    |d| {
                                        d.entities[i].table.indexes.remove(j);
                                        Ok(())
                                    },
                                    cx,
                                );
                            }),
                        ),
                    ),
            );
        }
        out.child(scroll_body(body))
    }
    pub(super) fn model_settings(&self, _compact: bool, cx: &Context<Self>) -> Div {
        let m = &self.model;
        let i = m.current;
        let mut body = column().child(
            section()
                .child(heading(I::Network, tr("本地模型")))
                .child(
                    row()
                        .gap_2()
                        .child(input(&m.title, tr("模型名称"), 0.))
                        .child(caption(tr("转换类型")))
                        .child(choice(
                            "convert-model",
                            146.,
                            m.doc.engine.info().name,
                            engine_list().iter().map(|k| k.info().name.into()).collect(),
                            cx,
                            |s, i, _, cx| {
                                let kind = engine_list()[i].clone();
                                if s.model.doc.engine != kind && s.revise(|d| d.convert(kind), cx) {
                                    s.model.pending_reset = true
                                }
                            },
                        )),
                )
                .child(caption(tr(
                    "更改名称后点击保存，会在当前连接下新建本地副本。",
                ))),
        );
        if let Some(e) = m.doc.entities.get(i) {
            let swatches = [
                "#0D9488", "#2563EB", "#D97706", "#DC2626", "#7C3AED", "#475569",
            ];
            let mut color_row = row().gap_2().child(caption(tr("卡片颜色")));
            for hex in swatches {
                let selected_swatch = e.color.as_deref() == Some(hex);
                let fill_color = crate::ui::style::parse_hex_color(hex).unwrap_or_else(accent);
                let hex_owned = hex.to_owned();
                color_row = color_row.child(
                    div()
                        .id(SharedString::from(format!("entity-color-{hex}")))
                        .map(pressable)
                        .aria_label(hex)
                        .size(px(18.))
                        .rounded_full()
                        .bg(fill_color)
                        .cursor_pointer()
                        .when(selected_swatch, |d| d.border_2().border_color(ink()))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            let val = hex_owned.clone();
                            s.revise(
                                |d| {
                                    d.entities[i].color = Some(val);
                                    Ok(())
                                },
                                cx,
                            );
                        })),
                );
            }
            color_row = color_row.child(
                choice_chip("entity-color-clear", e.color.is_none())
                    .child(tr("默认"))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.revise(
                            |d| {
                                d.entities[i].color = None;
                                Ok(())
                            },
                            cx,
                        );
                    })),
            );
            body = body.child(
                section()
                    .child(heading(I::Boxes, tr("实体分类与备注")))
                    .child(
                        row()
                            .gap_2()
                            .child(self.model_table_choice(145., cx))
                            .child(choice(
                                "model-role",
                                by_locale(108., 146.),
                                e.role.label(),
                                names(&Role::ALL, Role::label),
                                cx,
                                move |s, j, _, cx| {
                                    s.revise(
                                        |d| {
                                            d.entities[i].role = Role::ALL[j];
                                            Ok(())
                                        },
                                        cx,
                                    );
                                },
                            ))
                            .child(input(&m.note, tr("实体说明"), 0.))
                            .child(tool("save-model-note", I::Check, tr("应用")).on_click(
                                cx.listener(move |s, _, _, cx| {
                                    let note = s.model.note.read(cx).value().trim().to_owned();
                                    s.revise(
                                        |d| {
                                            d.entities[i].note = note;
                                            Ok(())
                                        },
                                        cx,
                                    );
                                }),
                            )),
                    )
                    .child(color_row),
            );
        }
        body = body.child(
            section()
                .child(heading(I::TableProperties, tr("批量命名")))
                .child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(choice(
                            "model-naming",
                            165.,
                            m.naming.label(),
                            names(&Naming::ALL, Naming::label),
                            cx,
                            |s, i, _, _| s.model.naming = Naming::ALL[i],
                        ))
                        .child(input(&m.prefix, tr("表名前缀"), 0.).min_w(px(180.)))
                        .child(
                            tool("apply-names", I::Check, tr("应用到全部表和字段")).on_click(
                                cx.listener(|s, _, _, cx| {
                                    let prefix = s.model.prefix.read(cx).value().trim().to_owned();
                                    let naming = s.model.naming;
                                    if s.revise(|d| d.normalize(naming, &prefix), cx) {
                                        s.model.select(s.model.current)
                                    }
                                }),
                            ),
                        ),
                ),
        );
        body = body.child(self.model_bulk_fields(cx));
        body = body.child(
            section()
                .child(heading(I::BookOpen, tr("术语表")))
                .child(caption(tr("逻辑视图会显示业务名称，物理列名保持原样。")))
                .child(
                    row()
                        .gap_2()
                        .child(input(&m.term, tr("物理名称"), 0.))
                        .child(glyph(I::ArrowRight, 15.))
                        .child(input(&m.meaning, tr("逻辑名称"), 0.))
                        .child(tool("add-model-term", I::Plus, tr("保存术语")).on_click(
                            cx.listener(|s, _, w, cx| {
                                let k = s.model.term.read(cx).value().trim().to_owned();
                                let v = s.model.meaning.read(cx).value().trim().to_owned();
                                if s.revise(
                                    |d| {
                                        anyhow::ensure!(
                                            !k.is_empty() && !v.is_empty(),
                                            tr("请填写物理名称和逻辑名称")
                                        );
                                        d.glossary.insert(k, v);
                                        Ok(())
                                    },
                                    cx,
                                ) {
                                    s.model.term.update(cx, |f, cx| f.set_value("", w, cx));
                                    s.model.meaning.update(cx, |f, cx| f.set_value("", w, cx));
                                }
                            }),
                        )),
                ),
        );
        for (j, (k, v)) in m.doc.glossary.iter().enumerate() {
            let key = k.clone();
            body = body.child(
                table_row()
                    .child(cell(0., k.clone()))
                    .child(cell(0., v.clone()))
                    .child(
                        icon_btn(("remove-term", j), I::Trash, tr("删除术语")).on_click(
                            cx.listener(move |s, _, _, cx| {
                                s.revise(
                                    |d| {
                                        d.glossary.remove(&key);
                                        Ok(())
                                    },
                                    cx,
                                );
                            }),
                        ),
                    ),
            );
        }
        scroll_body(body)
    }
}
