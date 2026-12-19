use super::*;
use crate::local_file::write_atomic;

fn caption(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .font_medium()
        .text_color(subtext())
        .child(text.into())
}

impl Workspace {
    fn save_import_report(&self, cx: &mut Context<Self>) {
        let Some(bytes) = self.import_error_log.clone() else {
            return;
        };
        let receiver = cx.prompt_for_new_path(std::path::Path::new("."), Some("import-errors.csv"));
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = receiver.await else {
                return;
            };
            let saved = runtime
                .run_blocking(move || write_atomic(&path, &bytes))
                .await;
            let _ = this.update(cx, |s, cx| {
                *s.notice.lock() = match saved {
                    Ok(()) => "已导出错误报告".into(),
                    Err(e) => format!("导出失败 · {e}"),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn import_mapping(&mut self, index: usize, field: Option<String>, cx: &mut Context<Self>) {
        let Some(preview) = self.import_preview.as_mut() else {
            return;
        };
        if index >= preview.mapping.len() || self.is_importing {
            return;
        }
        if let Some(field) = &field {
            for target in &mut preview.mapping {
                if target.as_ref() == Some(field) {
                    *target = None;
                }
            }
        }
        preview.mapping[index] = field;
        cx.notify();
    }

    pub(super) fn render_import_preview_dock(&self, cx: &mut Context<Self>) -> Option<Div> {
        let preview = self.import_preview.as_ref()?;
        let kind = self.active.as_ref().map(|a| a.config.kind.clone())?;
        let fields = Rc::new(
            preview
                .schema
                .columns
                .iter()
                .filter(|c| !import::is_non_importable_column(&kind, c))
                .map(|c| c.name.clone())
                .collect::<Vec<_>>(),
        );
        let current = self.import_conflict;
        let busy = self.is_importing;
        let conflict = row()
            .gap(px(2.))
            .p(px(2.))
            .rounded(px(7.))
            .border_1()
            .border_color(line())
            .when(busy, |r| r.opacity(0.55))
            .children(
                [
                    (import::ConflictStrategy::Abort, "中止"),
                    (import::ConflictStrategy::Ignore, "跳过"),
                    (import::ConflictStrategy::Replace, "覆盖"),
                ]
                .into_iter()
                .enumerate()
                .map(|(ix, (strategy, label))| {
                    chip(("import-strategy", ix))
                        .h(px(24.))
                        .rounded(px(4.))
                        .when(current == strategy, |b| {
                            b.bg(selected()).text_color(accent())
                        })
                        .child(label)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if !s.is_importing && s.import_conflict != strategy {
                                s.import_conflict = strategy;
                                *s.notice.lock() = format!("已选择冲突时{label}，请确认后导入");
                                cx.notify();
                            }
                        }))
                }),
            );
        let options = self.import_controls(&preview.path, &preview.file, false, cx);
        let sample = preview.sample;
        let mapped = preview.mapping.iter().flatten().count();
        let row_count = preview.source_data.rows.len();
        let mappings = preview
            .source_data
            .columns
            .iter()
            .enumerate()
            .map(|(ix, name)| {
                let owner = cx.entity();
                let fields = fields.clone();
                let mapping = preview.mapping.get(ix).and_then(Clone::clone);
                let source_sample = preview
                    .source_data
                    .rows
                    .get(sample)
                    .and_then(|r| r.get(ix))
                    .map(grid_cell_label)
                    .unwrap_or_default();
                row()
                    .h(px(39.))
                    .gap_2()
                    .flex_shrink_0()
                    .px_3()
                    .border_b_1()
                    .border_color(hairline())
                    .child(div().w(px(168.)).truncate().child(name.clone()))
                    .child(glyph(I::ArrowRight, 14.).text_color(soft_icon()))
                    .child(
                        div().w(px(215.)).child(
                            Button::new(("map", ix))
                                .small()
                                .max_w(px(207.))
                                .dropdown_caret(true)
                                .disabled(busy)
                                .label(mapping.clone().unwrap_or_else(|| "跳过".into()))
                                .dropdown_menu(move |mut m, _, _| {
                                    m = m
                                        .max_h(px(300.))
                                        .scrollable(true)
                                        .item(
                                            item(&owner, "跳过", I::Minus, move |s, _, cx| {
                                                s.import_mapping(ix, None, cx)
                                            })
                                            .checked(mapping.is_none()),
                                        )
                                        .separator();
                                    for field in fields.iter() {
                                        let name = field.clone();
                                        m = m.item(
                                            item(
                                                &owner,
                                                field.clone(),
                                                I::Columns2,
                                                move |s, _, cx| {
                                                    s.import_mapping(ix, Some(name.clone()), cx)
                                                },
                                            )
                                            .checked(mapping.as_ref() == Some(field)),
                                        );
                                    }
                                    m
                                }),
                        ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_color(muted())
                            .child(source_sample),
                    )
            });
        let input = preview
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        Some(
            column()
                .gap_3()
                .child(
                    row()
                        .gap_2()
                        .child(
                            glyph(
                                if preview.file.format == import::Format::Odbc {
                                    I::Plug
                                } else {
                                    I::FileText
                                },
                                16.,
                            )
                            .text_color(muted()),
                        )
                        .child(div().max_w(px(245.)).truncate().font_medium().child(input))
                        .child(glyph(I::ArrowRight, 15.).text_color(soft_icon()))
                        .child(glyph(I::Table2, 16.).text_color(accent()))
                        .child(
                            div()
                                .truncate()
                                .flex_1()
                                .font_medium()
                                .child(preview.table.clone()),
                        )
                        .child(div().text_xs().text_color(muted()).child(format!(
                            "{row_count} 行 · 已映射 {mapped} / {} 列",
                            preview.mapping.len()
                        ))),
                )
                .child(
                    row()
                        .gap_2()
                        .child(options)
                        .child(div().flex_1())
                        .child(caption(if kind == DatabaseKind::SqlServer {
                            "主键冲突时"
                        } else {
                            "冲突时"
                        }))
                        .child(conflict),
                )
                .child(
                    column()
                        .rounded_md()
                        .border_1()
                        .border_color(line())
                        .overflow_hidden()
                        .child(
                            row()
                                .h(px(32.))
                                .px_3()
                                .gap_2()
                                .bg(panel())
                                .child(caption("来源列").w(px(190.)))
                                .child(caption("目标字段").w(px(215.)))
                                .child(caption(format!("第 {} 行", sample + 1)))
                                .child(div().flex_1())
                                .child(
                                    icon_btn("previous-sample", I::ChevronLeft, "上一条样本")
                                        .disabled(sample == 0)
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            if let Some(p) = s.import_preview.as_mut() {
                                                p.sample = p.sample.saturating_sub(1);
                                                cx.notify()
                                            }
                                        })),
                                )
                                .child(
                                    icon_btn("next-sample", I::ChevronRight, "下一条样本")
                                        .disabled(sample + 1 >= row_count)
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            if let Some(p) = s.import_preview.as_mut() {
                                                p.sample = (p.sample + 1).min(
                                                    p.source_data.rows.len().saturating_sub(1),
                                                );
                                                cx.notify()
                                            }
                                        })),
                                ),
                        )
                        .child(
                            column()
                                .max_h(px(269.))
                                .overflow_y_scrollbar()
                                .children(mappings),
                        ),
                )
                .when(matches!(current, import::ConflictStrategy::Replace), |c| {
                    c.child(div().text_xs().text_color(warning()).child(
                        if kind == DatabaseKind::Mysql {
                            "REPLACE 会删除冲突行再插入，未映射的字段会重置。请核对映射。"
                        } else {
                            "覆盖会更新相同主键的已映射字段，请先核对映射。"
                        },
                    ))
                })
                .child(
                    row()
                        .gap_2()
                        .child(self.mapping_menu(cx))
                        .when(self.import_error_log.is_some(), |r| {
                            r.child(
                                tool("save-error-log", I::FileDown, "导出错误行")
                                    .on_click(cx.listener(|s, _, _, cx| s.save_import_report(cx))),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            Button::new("cancel-import")
                                .small()
                                .ghost()
                                .label("取消")
                                .disabled(busy)
                                .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                        )
                        .child(
                            action_btn(
                                "commit-import",
                                I::Upload,
                                if busy {
                                    "正在导入…"
                                } else {
                                    "确认导入"
                                },
                            )
                            .disabled(busy || mapped == 0 || row_count == 0)
                            .on_click(cx.listener(|s, _, _, cx| s.commit_import(cx))),
                        ),
                ),
        )
    }

    fn add_design_field(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.stage_field(cx) {
            Ok(message) => {
                self.reset_field_editor(w, cx);
                *self.notice.lock() = message;
                self.sync_index_picker();
            }
            Err(error) => {
                *self.notice.lock() = error.to_string();
            }
        }
        cx.notify();
    }

    fn sync_index_picker(&mut self) {
        self.overlay_feedback = None;
        let guard = self.schema.lock();
        let names = self.ddl_draft.field_names(if self.ddl_new_table {
            None
        } else {
            guard.as_ref()
        });
        self.ddl_index_columns.retain(|n| names.contains(n));
    }

    fn design_fields(&self, list_height: f32, cx: &mut Context<Self>) -> Div {
        let owner = cx.entity();
        let data_type = self.fields.ddl_type.clone();
        let new = self.ddl_new_table;
        let editing = self.ddl_field_edit.is_some();
        let types: &'static [&'static str] = match self.active.as_ref().map(|a| &a.config.kind) {
            Some(DatabaseKind::Mysql) => &[
                "INT",
                "BIGINT",
                "TEXT",
                "VARCHAR(255)",
                "DATE",
                "DATETIME",
                "TIMESTAMP",
                "DECIMAL(10,2)",
                "BOOLEAN",
                "JSON",
                "BLOB",
            ],
            Some(DatabaseKind::Postgres) => &[
                "INTEGER",
                "BIGINT",
                "TEXT",
                "VARCHAR(255)",
                "DATE",
                "TIMESTAMP",
                "TIMESTAMPTZ",
                "NUMERIC(10,2)",
                "BOOLEAN",
                "JSONB",
                "UUID",
                "BYTEA",
            ],
            Some(DatabaseKind::SqlServer) => &[
                "INT",
                "BIGINT",
                "NVARCHAR(255)",
                "NVARCHAR(MAX)",
                "DATE",
                "DATETIME2",
                "DECIMAL(10,2)",
                "BIT",
                "UNIQUEIDENTIFIER",
                "VARBINARY(MAX)",
            ],
            Some(DatabaseKind::Clickhouse) => &[
                "Int32",
                "UInt64",
                "Float64",
                "String",
                "Date",
                "DateTime",
                "Decimal(10,2)",
                "Bool",
                "UUID",
            ],
            _ => &[
                "INTEGER",
                "TEXT",
                "REAL",
                "BLOB",
                "NUMERIC",
                "DATE",
                "DATETIME",
                "DECIMAL(10,2)",
                "BOOLEAN",
            ],
        };
        let ty_picker = icon_btn("field-types", I::ChevronDown, "常用类型").dropdown_menu(
            move |mut m, _, _| {
                m = m.max_h(px(260.)).scrollable(true);
                for &ty in types {
                    let field = data_type.clone();
                    m = m.item(item(&owner, ty, I::Type, move |_, w, cx| {
                        field.update(cx, |i, cx| i.set_value(ty, w, cx))
                    }));
                }
                m
            },
        );
        let add = Button::new("add-field")
            .small()
            .h(px(31.))
            .icon(glyph(if editing { I::Check } else { I::Plus }, 14.))
            .label(if editing {
                "暂存变更"
            } else {
                "添加字段"
            })
            .on_click(cx.listener(|s, _, w, cx| s.add_design_field(w, cx)));
        let kind = self
            .active
            .as_ref()
            .map(|a| a.config.kind.clone())
            .unwrap_or(DatabaseKind::Sqlite);
        let schema = if new {
            None
        } else {
            self.schema.lock().clone()
        };
        let existing = schema
            .iter()
            .flat_map(|s| s.columns.iter())
            .enumerate()
            .map(|(i, col)| {
                let name = col.name.clone();
                let marked = self.ddl_draft.drop_columns.contains(&name);
                let selected_field = self
                    .ddl_field_edit
                    .as_ref()
                    .is_some_and(|(source, _)| source == &name);
                let can_edit = self.can_edit_field(&kind, col);
                let changed = self
                    .ddl_draft
                    .changes
                    .iter()
                    .any(|c| c.original_name() == name);
                let locked = changed || selected_field || self.ddl_draft.references_field(&name);
                let edit_name = name.clone();
                let flags = [
                    col.primary_key.then_some("主键"),
                    (!col.nullable).then_some("非空"),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
                row()
                    .px_3()
                    .h(px(34.))
                    .gap_2()
                    .border_b_1()
                    .border_color(hairline())
                    .flex_shrink_0()
                    .when(selected_field, |r| r.bg(selected()).text_color(accent()))
                    .when(marked, |r| r.bg(faint_danger()).text_color(danger()))
                    .child(div().w(px(158.)).truncate().child(name.clone()))
                    .child(
                        div()
                            .w(px(155.))
                            .truncate()
                            .text_color(info())
                            .child(col.data_type.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .flex_1()
                            .text_xs()
                            .text_color(muted())
                            .child(if marked {
                                "将删除此字段".into()
                            } else {
                                flags
                            }),
                    )
                    .when(can_edit, |r| {
                        r.child(
                            icon_btn(("edit-field", i), I::Pencil, "修改字段")
                                .size(px(24.))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.begin_field_edit(&edit_name, None, w, cx);
                                })),
                        )
                    })
                    .child(
                        icon_btn(
                            ("drop-field", i),
                            if marked { I::Undo2 } else { I::Trash },
                            if marked {
                                "撤销删除"
                            } else if locked {
                                "请先移除相关变更或索引草稿"
                            } else {
                                "标记删除字段"
                            },
                        )
                        .size(px(24.))
                        .disabled(locked)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            toggle_item(&mut s.ddl_draft.drop_columns, &name);
                            s.sync_index_picker();
                            cx.notify();
                        })),
                    )
            });
        let editor = if let (Some((source, action)), Some(schema)) =
            (&self.ddl_field_edit, schema.as_ref())
        {
            self.change_field_form(&kind, schema, source, *action, add, cx)
        } else {
            column()
                .gap_2()
                .child(
                    row()
                        .items_end()
                        .gap_2()
                        .child(connections::field("字段名", &self.fields.ddl_column))
                        .child(connections::field("数据类型", &self.fields.ddl_type))
                        .child(ty_picker)
                        .child(connections::field(
                            "默认值（可选）",
                            &self.fields.ddl_default,
                        ))
                        .child(add),
                )
                .child(
                    row()
                        .gap_2()
                        .children(
                            ["非空", "主键", "唯一"]
                                .into_iter()
                                .enumerate()
                                .filter(|(i, _)| {
                                    kind != DatabaseKind::Clickhouse
                                        && (new || *i == 0 || kind != DatabaseKind::Sqlite)
                                })
                                .map(|(i, label)| {
                                    let checked = self.ddl_flags[i];
                                    chip(("field-flags", i))
                                        .when(checked, |b| b.text_color(accent()).bg(selected()))
                                        .child(glyph(
                                            if checked { I::SquareCheck } else { I::Square },
                                            14.,
                                        ))
                                        .child(label)
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.ddl_flags[i] = !s.ddl_flags[i];
                                            cx.notify();
                                        }))
                                }),
                        )
                        .child(div().flex_1())
                        .child(
                            div()
                                .text_xs()
                                .text_color(muted())
                                .child("文本默认值使用单引号"),
                        ),
                )
        };
        let has_fields = !new || !self.ddl_draft.columns.is_empty();
        column()
            .gap_3()
            .child(editor)
            .when(has_fields, |c| {
                c.child(
                    column()
                        .border_1()
                        .border_color(line())
                        .rounded_md()
                        .overflow_hidden()
                        .child(
                            row()
                                .h(px(30.))
                                .flex_shrink_0()
                                .px_3()
                                .bg(panel())
                                .gap_2()
                                .child(caption("字段").w(px(158.)))
                                .child(caption("类型").w(px(155.)))
                                .child(caption("约束与变更")),
                        )
                        .child(
                            column()
                                .max_h(px(list_height))
                                .overflow_y_scrollbar()
                                .children(self.ddl_draft.columns.iter().enumerate().map(
                                    |(ix, (name, def))| {
                                        row()
                                            .h(px(34.))
                                            .flex_shrink_0()
                                            .gap_2()
                                            .px_3()
                                            .text_color(accent())
                                            .border_b_1()
                                            .border_color(hairline())
                                            .child(
                                                div().w(px(158.)).truncate().child(name.to_owned()),
                                            )
                                            .child(div().flex_1().truncate().child(def.to_owned()))
                                            .child(
                                                icon_btn(
                                                    ("remove-added", ix),
                                                    I::X,
                                                    "移除字段草稿",
                                                )
                                                .size(px(24.))
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    let name = &s.ddl_draft.columns[ix].0;
                                                    if s.ddl_draft.references_field(name) {
                                                        *s.notice.lock() =
                                                            "请先移除使用该字段的索引草稿".into();
                                                    } else {
                                                        s.ddl_draft.columns.remove(ix);
                                                        s.sync_index_picker();
                                                    }
                                                    cx.notify();
                                                })),
                                            )
                                    },
                                ))
                                .children(self.ddl_draft.changes.iter().enumerate().map(
                                    |(ix, change)| {
                                        let desc = match change {
                                            DdlColumnChange::Rename { old_name, new_name } => {
                                                format!("重命名 {old_name} → {new_name}")
                                            }
                                            DdlColumnChange::Type { name, data_type } => {
                                                format!("{name} 类型改为 {data_type}")
                                            }
                                            DdlColumnChange::Nullable { name, nullable } => {
                                                format!(
                                                    "{name} {}",
                                                    if *nullable {
                                                        "允许空值"
                                                    } else {
                                                        "禁止空值"
                                                    }
                                                )
                                            }
                                            DdlColumnChange::Default { name, value } => format!(
                                                "{name} 默认值 · {}",
                                                value.as_deref().unwrap_or("移除")
                                            ),
                                        };
                                        row()
                                            .h(px(34.))
                                            .flex_shrink_0()
                                            .px_3()
                                            .text_color(info())
                                            .child(div().flex_1().truncate().child(desc))
                                            .child(
                                                icon_btn(("remove-change", ix), I::X, "移除变更")
                                                    .size(px(24.))
                                                    .on_click(cx.listener(move |s, _, _, cx| {
                                                        if let DdlColumnChange::Rename {
                                                            new_name,
                                                            ..
                                                        } = &s.ddl_draft.changes[ix]
                                                            && s.ddl_draft
                                                                .references_field(new_name)
                                                        {
                                                            *s.notice.lock() =
                                                                "请先移除使用该字段的索引草稿"
                                                                    .into();
                                                        } else {
                                                            s.ddl_draft.changes.remove(ix);
                                                            s.sync_index_picker();
                                                        }
                                                        cx.notify();
                                                    })),
                                            )
                                    },
                                ))
                                .children(existing),
                        ),
                )
            })
            .when(!has_fields, |c| {
                c.child(
                    row()
                        .h(px(58.))
                        .justify_center()
                        .bg(panel())
                        .rounded_md()
                        .gap_2()
                        .text_size(px(13.))
                        .text_color(muted())
                        .child(glyph(I::Columns3, 15.))
                        .child("输入字段名并选择类型，然后点击添加字段"),
                )
            })
    }
    fn design_indexes(&self, cx: &mut Context<Self>) -> Div {
        let current = if self.ddl_new_table {
            None
        } else {
            self.schema.lock().clone()
        };
        let existing = current
            .iter()
            .flat_map(|s| s.indexes.iter())
            .enumerate()
            .map(|(ix, index)| {
                let name = index.name.clone();
                let marked = self.ddl_draft.drop_indexes.contains(&name);
                row()
                    .h(px(37.))
                    .flex_shrink_0()
                    .gap_2()
                    .border_b_1()
                    .border_color(hairline())
                    .px_2()
                    .when(marked, |r| r.bg(faint_danger()).text_color(danger()))
                    .child(glyph(I::ListOrdered, 14.).text_color(muted()))
                    .child(div().w(px(195.)).truncate().child(index.name.clone()))
                    .child(
                        div()
                            .truncate()
                            .flex_1()
                            .text_color(muted())
                            .child(index.columns.join(", ")),
                    )
                    .when(index.unique, |r| r.child(caption("唯一")))
                    .child(
                        icon_btn(
                            ("drop-index", ix),
                            if marked { I::Undo2 } else { I::Trash },
                            if marked {
                                "撤销删除"
                            } else {
                                "标记删除索引"
                            },
                        )
                        .disabled(
                            index.name.starts_with("sqlite_autoindex_") || index.name == "PRIMARY",
                        )
                        .on_click(cx.listener(move |s, _, _, cx| {
                            toggle_item(&mut s.ddl_draft.drop_indexes, &name);
                            s.overlay_feedback = None;
                            cx.notify();
                        })),
                    )
            });
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.config.kind == DatabaseKind::Clickhouse)
        {
            return column()
                .gap_2()
                .child(
                    div()
                        .p_3()
                        .bg(panel())
                        .rounded_md()
                        .child("请在 SQL 编辑器中定义 ClickHouse 数据跳数索引。"),
                )
                .children(existing);
        }
        let fields = self.ddl_draft.field_names(current.as_ref());
        let unique = self.ddl_index_unique;
        let ready = !self.ddl_index_columns.is_empty();
        column()
            .gap_3()
            .child(
                row()
                    .gap_3()
                    .items_end()
                    .child(connections::field("索引名", &self.fields.ddl_index))
                    .child(
                        chip("unique-index")
                            .h(px(32.))
                            .when(unique, |c| c.bg(selected()).text_color(accent()))
                            .child(glyph(if unique { I::SquareCheck } else { I::Square }, 15.))
                            .child("唯一索引")
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.ddl_index_unique = !s.ddl_index_unique;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("add-index")
                            .small()
                            .h(px(32.))
                            .disabled(!ready)
                            .icon(glyph(I::Plus, 14.))
                            .label("添加索引")
                            .on_click(cx.listener(|s, _, w, cx| {
                                match s.add_ddl_index(cx) {
                                    Ok(()) => {
                                        s.fields
                                            .ddl_index
                                            .update(cx, |v, cx| v.set_value("", w, cx));
                                        *s.notice.lock() = "已添加索引草稿".into();
                                    }
                                    Err(error) => {
                                        *s.notice.lock() = error.to_string();
                                    }
                                }
                                cx.notify();
                            })),
                    ),
            )
            .child(
                column()
                    .gap_2()
                    .child(
                        row().gap_2().child(caption("索引字段")).child(
                            div()
                                .text_xs()
                                .text_color(muted())
                                .child(if fields.is_empty() {
                                    "请先在字段页添加字段"
                                } else {
                                    "按选择顺序创建索引，再次点击可移除"
                                }),
                        ),
                    )
                    .when(!fields.is_empty(), |c| {
                        c.child(div().max_h(px(116.)).overflow_y_scrollbar().child(
                            row().flex_wrap().gap(px(6.)).children(
                                fields.into_iter().enumerate().map(|(ix, name)| {
                                    let pos =
                                        self.ddl_index_columns.iter().position(|n| *n == name);
                                    chip(("index-col", ix))
                                        .h(px(29.))
                                        .max_w(px(280.))
                                        .border_1()
                                        .border_color(line())
                                        .when_some(pos, |c, i| {
                                            c.bg(selected())
                                                .border_color(accent())
                                                .text_color(accent())
                                                .child(
                                                    div()
                                                        .font_semibold()
                                                        .child((i + 1).to_string()),
                                                )
                                        })
                                        .when(pos.is_none(), |c| {
                                            c.child(glyph(I::Plus, 13.).text_color(muted()))
                                        })
                                        .child(div().truncate().child(name.clone()))
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            toggle_item(&mut s.ddl_index_columns, &name);
                                            cx.notify();
                                        }))
                                }),
                            ),
                        ))
                    }),
            )
            .child(
                column()
                    .max_h(px(222.))
                    .overflow_y_scrollbar()
                    .children(self.ddl_draft.indexes.iter().enumerate().map(
                        |(ix, (name, columns, unique))| {
                            row()
                                .h(px(37.))
                                .flex_shrink_0()
                                .gap_2()
                                .px_2()
                                .text_color(accent())
                                .child(glyph(I::Plus, 14.))
                                .child(div().w(px(195.)).truncate().child(name.clone()))
                                .child(div().truncate().flex_1().child(columns.join(", ")))
                                .when(*unique, |r| r.child("唯一"))
                                .child(
                                    icon_btn(("remove-index", ix), I::X, "移除索引草稿").on_click(
                                        cx.listener(move |s, _, _, cx| {
                                            s.ddl_draft.indexes.remove(ix);
                                            s.overlay_feedback = None;
                                            cx.notify();
                                        }),
                                    ),
                                )
                        },
                    ))
                    .children(existing),
            )
    }

    pub(super) fn render_ddl_designer_dock(&self, height: f32, cx: &mut Context<Self>) -> Div {
        // The header, tab bar, primary action and status stay at the same
        // coordinates while switching between fields, indexes and preview.
        let list_height = ((height - 506.) / 34.).floor().clamp(3., 7.) * 34.;
        let result = self.ddl_preview(cx);
        let preview_error = result.as_ref().err().map(ToString::to_string);
        let preview = result.ok();
        let can_apply = preview.is_some();
        let section = self.ddl_section;
        let creating = self.ddl_new_table;
        let db = self
            .active
            .as_ref()
            .map(|a| {
                format!(
                    "{}  /  {}",
                    a.config.name,
                    a.config
                        .schema
                        .as_deref()
                        .unwrap_or_else(|| database_name(&a.config))
                )
            })
            .unwrap_or_default();
        let top = row()
            .gap_3()
            .items_end()
            .child(
                div().w(px(307.)).child(
                    column().gap_1().child(caption("表名")).child(
                        Input::new(&self.fields.ddl_table)
                            .readonly(!creating)
                            .h(px(32.))
                            .aria_label("表名"),
                    ),
                ),
            )
            .child(
                row()
                    .h(px(32.))
                    .gap_2()
                    .flex_1()
                    .justify_end()
                    .text_color(muted())
                    .text_size(px(12.))
                    .child(glyph(I::Database, 15.))
                    .child(div().truncate().child(db)),
            );
        let tabs = row()
            .h(px(36.))
            .border_b_1()
            .border_color(line())
            .gap_2()
            .children(
                [
                    (I::Columns3, "字段"),
                    (I::ListOrdered, "索引"),
                    (I::FileCode, "SQL 预览"),
                ]
                .into_iter()
                .enumerate()
                .map(|(ix, (icon, title))| {
                    results::result_switch(("design", ix), section == ix, icon, title).on_click(
                        cx.listener(move |s, _, _, cx| {
                            s.ddl_section = ix;
                            cx.notify();
                        }),
                    )
                }),
            );
        let content = match section {
            0 => self.design_fields(list_height, cx),
            1 => self.design_indexes(cx),
            _ => column()
                .gap_2()
                .when_some(self.overlay_feedback.clone(), |c, message| {
                    c.child(
                        div()
                            .rounded_md()
                            .bg(faint_danger())
                            .p_2()
                            .text_color(danger())
                            .child(format!("上次执行未完成 · {message}")),
                    )
                })
                .child(
                    row()
                        .gap_2()
                        .text_xs()
                        .text_color(subtext())
                        .child(glyph(I::Database, 14.).text_color(accent()))
                        .child(
                            if self.active.as_ref().is_some_and(|a| {
                                matches!(
                                    a.config.kind,
                                    DatabaseKind::Sqlite | DatabaseKind::Postgres
                                )
                            }) {
                                "本次变更将在同一事务中执行。"
                            } else {
                                "多条语句可能只执行一部分，请先备份并核对顺序。"
                            },
                        ),
                )
                .child(
                    div().max_h(px(255.)).overflow_scrollbar().child(
                        div()
                            .bg(panel())
                            .p_3()
                            .text_size(px(13.))
                            .font_family(mono_font())
                            .child(preview.clone().unwrap_or_else(|| {
                                preview_error.unwrap_or_else(|| {
                                    "请填写表名并至少添加一个字段或变更。".into()
                                })
                            })),
                    ),
                )
                .when(
                    !self.ddl_draft.drop_columns.is_empty()
                        || !self.ddl_draft.drop_indexes.is_empty(),
                    |c| {
                        c.child(
                            row()
                                .text_color(danger())
                                .gap_2()
                                .child(glyph(I::TriangleAlert, 15.))
                                .child("包含删除操作，请确认目标和备份。"),
                        )
                    },
                ),
        };
        let footer = row()
            .gap_2()
            .border_t_1()
            .border_color(hairline())
            .pt_3()
            .when_some(preview, |r, sql| {
                r.child(tool("copy-design", I::Copy, "复制 SQL").on_click(
                    cx.listener(move |_, _, _, cx| cx.write_to_clipboard(sql.clone().into())),
                ))
            })
            .child(div().flex_1())
            .child(
                Button::new("cancel-design")
                    .ghost()
                    .small()
                    .label("取消")
                    .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
            )
            .when(section != 2, |r| {
                r.child(
                    action_btn("preview-design", I::FileCode, "查看 SQL")
                        .disabled(!can_apply)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.ddl_section = 2;
                            cx.notify();
                        })),
                )
            })
            .when(section == 2, |r| {
                r.child(
                    action_btn(
                        "apply-design",
                        I::Check,
                        if creating {
                            "创建表"
                        } else {
                            "应用变更"
                        },
                    )
                    .disabled(!can_apply || self.is_running)
                    .on_click(cx.listener(|s, _, _, cx| s.apply_ddl_draft(cx))),
                )
            });
        column()
            .gap_3()
            .child(top.flex_shrink_0())
            .child(tabs.flex_shrink_0())
            .child(
                div()
                    .h(px(list_height + 141.))
                    .overflow_y_scrollbar()
                    .child(content),
            )
            .child(footer.flex_shrink_0())
    }
}

fn toggle_item(items: &mut Vec<String>, name: &str) {
    if let Some(pos) = items.iter().position(|item| item == name) {
        items.remove(pos);
    } else {
        items.push(name.to_owned());
    }
}

impl Workspace {
    /// Apply navigation and refreshes only after the database accepts the command.
    pub(super) fn finish_table_change(
        &mut self,
        name: String,
        change: TableChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = self.active.as_ref().map(|a| TabSource::new(&a.config)) else {
            return;
        };
        let target = Some((&connection, name.as_str()));
        let selected = self
            .query_tabs
            .get(self.active_tab_index)
            .and_then(QueryTab::object)
            == target;
        match change {
            TableChange::Create => {
                self.tables_expanded = true;
                self.open_sidebar_table(&name, window, cx);
                if let Some(proposal) = self.import_proposal.take()
                    && self.selected_table.lock().as_deref() == Some(name.as_str())
                {
                    self.map_import(
                        proposal.path,
                        Some((proposal.data, proposal.file)),
                        Default::default(),
                        cx,
                    );
                }
            }
            TableChange::Drop => {
                for i in (0..self.query_tabs.len()).rev() {
                    if self.query_tabs[i].object() == target {
                        self.close_query_tab(i, window, cx);
                    }
                }
                if self.selected_table.lock().as_deref() == Some(name.as_str()) {
                    *self.selected_table.lock() = None;
                }
            }
            TableChange::Alter | TableChange::Truncate if selected => {
                if self.query_tabs[self.active_tab_index]
                    .grid_context
                    .is_some()
                {
                    self.page_offset = 0;
                    self.apply_filter(cx);
                } else {
                    self.load_structure(cx);
                    if self.structure_tab == 4 {
                        self.generate_er_diagram(cx);
                    }
                }
            }
            _ => {}
        }
        if change == TableChange::Drop && !selected && self.grid_query {
            self.load_structure(cx);
        }
        let verb = match change {
            TableChange::Create => "已创建表",
            TableChange::Alter => "已更新表结构",
            TableChange::Drop => "已删除表",
            TableChange::Truncate => "已清空表",
        };
        *self.notice.lock() = format!("{verb} · {name}");
        cx.notify();
    }
}
