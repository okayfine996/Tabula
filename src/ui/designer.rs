use super::{ddl::clear_fields, edits::needs_value, *};
use crate::{
    db::sql_splitter::split_sql_with_kind,
    engine::{Conflicts, DesignRules, TableOption},
    i18n::{by_locale, list_separator, tf, tr},
    local_file::write_atomic,
    studio::dictionary::{constraints, key_rules},
};

fn caption(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(12.))
        .font_medium()
        .text_color(subtext())
        .child(text.into())
}

/// What to say next to the button that imports, and whether it is a warning.
fn import_note(
    kind: &DatabaseKind,
    schema: &TableSchema,
    mapping: &[Option<String>],
    rows: usize,
) -> Option<(String, bool)> {
    if rows == 0 {
        return Some((tr("文件中没有数据行").to_owned(), false));
    }
    if mapping.iter().all(Option::is_none) {
        return Some((tr("请至少为一列选择目标字段").to_owned(), false));
    }
    let missing = schema
        .columns
        .iter()
        .filter(|column| {
            !import::is_non_importable_column(kind, column)
                && needs_value(kind, schema, column)
                && !mapping.iter().flatten().any(|name| *name == column.name)
        })
        .map(|column| column.name.as_str())
        .collect::<Vec<_>>();
    (!missing.is_empty()).then(|| {
        let names = missing.join(list_separator());
        (
            tf!(
                "必填字段还没有来源列：{names}",
                "Required columns without a source: {names}"
            ),
            true,
        )
    })
}

/// Adds what the form above it describes to the draft. It stays quieter than the command of the
/// dialog.
fn add_button(id: &'static str, label: &'static str) -> Button {
    Button::new(id)
        .small()
        .h(px(32.))
        .icon(glyph(I::Plus, 14.))
        .label(label)
}

/// Picks what a foreign key does when the referenced row changes.
fn fk_action_menu(
    id: &'static str,
    event: &'static str,
    current: usize,
    set: fn(&mut ddl::DdlDesignerForm, usize),
    cx: &Context<Workspace>,
) -> impl IntoElement {
    let owner = cx.entity();
    let name = ddl::FK_ACTIONS.get(current).copied().unwrap_or_default();
    Button::new(id)
        .small()
        .h(px(32.))
        .label(format!("{event} · {name}"))
        .dropdown_caret(true)
        .dropdown_menu(move |menu, _, _| {
            ddl::FK_ACTIONS
                .iter()
                .enumerate()
                .fold(menu, |menu, (action, name)| {
                    let owner = owner.clone();
                    menu.item(
                        PopupMenuItem::new(*name)
                            .checked(action == current)
                            .on_click(move |_, _, app| {
                                owner.update(app, |s, cx| {
                                    set(&mut s.ddl_form, action);
                                    cx.notify();
                                });
                            }),
                    )
                })
        })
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
                    Ok(()) => tr("已导出错误报告").into(),
                    Err(e) => tf!("导出失败 · {e}", "Export failed · {e}"),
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

    pub(super) fn render_import_preview_dock(
        &self,
        height: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let preview = self.import_preview.as_ref()?;
        let kind = self
            .session
            .active
            .as_ref()
            .map(|a| a.config.kind.clone())?;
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
        let conflicts = kind.engine().data().map(|data| data.rules().conflicts);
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
                    (import::ConflictStrategy::Abort, tr("中止")),
                    (import::ConflictStrategy::Ignore, tr("跳过")),
                    (import::ConflictStrategy::Replace, tr("覆盖")),
                ]
                .into_iter()
                .enumerate()
                .map(|(ix, (strategy, label))| {
                    choice_chip(("import-strategy", ix), current == strategy)
                        .h(px(24.))
                        .rounded(px(4.))
                        .child(label)
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if !s.is_importing && s.import_conflict != strategy {
                                s.import_conflict = strategy;
                                *s.notice.lock() = tf!(
                                    "已选择冲突时{label}，请确认后导入",
                                    "On conflict: {label}. Confirm before importing"
                                );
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
                                .label(mapping.clone().unwrap_or_else(|| tr("跳过").into()))
                                .dropdown_menu(move |mut m, _, _| {
                                    m = m
                                        .max_h(px(300.))
                                        .scrollable(true)
                                        .item(
                                            option_item(&owner, tr("跳过"), move |s, _, cx| {
                                                s.import_mapping(ix, None, cx)
                                            })
                                            .checked(mapping.is_none()),
                                        )
                                        .separator();
                                    for field in fields.iter() {
                                        let name = field.clone();
                                        m = m.item(
                                            option_item(&owner, field.clone(), move |s, _, cx| {
                                                s.import_mapping(ix, Some(name.clone()), cx)
                                            })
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
        let body = column()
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
                    .child(div().text_xs().text_color(muted()).child(tf!(
                        "{row_count} 行 · 已映射 {mapped} / {} 列",
                        "Rows: {row_count} · {mapped} / {} columns mapped",
                        preview.mapping.len()
                    ))),
            )
            .child(
                row().flex_wrap().gap_2().child(options.max_w_full()).child(
                    row()
                        .ml_auto()
                        .flex_shrink_0()
                        .gap_2()
                        .child(caption(if conflicts == Some(Conflicts::Merge) {
                            tr("主键冲突时")
                        } else {
                            tr("冲突时")
                        }))
                        .child(conflict),
                ),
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
                            .child(caption(tr("来源列")).w(px(190.)))
                            .child(caption(tr("目标字段")).w(px(215.)))
                            .child(caption(tf!("第 {} 行", "Row {}", sample + 1)))
                            .child(div().flex_1())
                            .child(
                                icon_btn("previous-sample", I::ChevronLeft, tr("上一条样本"))
                                    .disabled(sample == 0)
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        if let Some(p) = s.import_preview.as_mut() {
                                            p.sample = p.sample.saturating_sub(1);
                                            cx.notify()
                                        }
                                    })),
                            )
                            .child(
                                icon_btn("next-sample", I::ChevronRight, tr("下一条样本"))
                                    .disabled(sample + 1 >= row_count)
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        if let Some(p) = s.import_preview.as_mut() {
                                            p.sample = (p.sample + 1)
                                                .min(p.source_data.rows.len().saturating_sub(1));
                                            cx.notify()
                                        }
                                    })),
                            ),
                    )
                    .child(
                        column()
                            .max_h(px((height - 438.).clamp(112., 330.)))
                            .overflow_y_scrollbar()
                            .children(mappings),
                    ),
            )
            .when(matches!(current, import::ConflictStrategy::Replace), |c| {
                c.child(div().text_xs().text_color(warning()).child(
                    if matches!(conflicts, Some(Conflicts::Verbs { .. })) {
                        tr("REPLACE 会删除冲突行再插入，未映射的字段会重置。请核对映射。")
                    } else {
                        tr("覆盖会更新相同主键的已映射字段，请先核对映射。")
                    },
                ))
            });
        let note = import_note(&kind, &preview.schema, &preview.mapping, row_count);
        let note_color = if note.as_ref().is_some_and(|(_, is_warning)| *is_warning) {
            warning()
        } else {
            muted()
        };
        Some(exchange::with_actions(
            height,
            body,
            row()
                .gap_2()
                .child(self.mapping_menu(cx))
                .when(self.import_error_log.is_some(), |r| {
                    r.child(
                        tool("save-error-log", I::FileDown, tr("导出错误行"))
                            .on_click(cx.listener(|s, _, _, cx| s.save_import_report(cx))),
                    )
                })
                .child(action_note(
                    note.filter(|_| !busy).map(|(text, _)| text),
                    note_color,
                ))
                .child(
                    Button::new("cancel-import")
                        .small()
                        .ghost()
                        .label(tr("取消"))
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                )
                .child(
                    action_btn(
                        "commit-import",
                        I::Upload,
                        if busy {
                            tr("正在导入…")
                        } else {
                            tr("确认导入")
                        },
                    )
                    .disabled(busy || mapped == 0 || row_count == 0)
                    .on_click(cx.listener(|s, _, _, cx| s.commit_import(cx))),
                ),
        ))
    }

    fn add_design_field(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.stage_field(cx) {
            Ok(message) => {
                self.reset_field_editor(w, cx);
                *self.notice.lock() = message;
                self.sync_index_picker();
            }
            Err(error) => {
                let name = self.fields.ddl_column.clone();
                self.reject_design(&error, &[name], w, cx);
            }
        }
        cx.notify();
    }

    /// Shows why something could not be added to the draft, and marks the first empty field that
    /// it needs.
    fn reject_design(
        &mut self,
        error: &anyhow::Error,
        required: &[Entity<InputState>],
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlay_feedback = Some(error.to_string());
        let empty = required
            .iter()
            .find(|field| field.read(cx).value().trim().is_empty());
        self.invalid_field = empty.map(Entity::entity_id);
        if let Some(field) = empty {
            let focus = field.read(cx).focus_handle(cx);
            w.focus(&focus, cx);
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
        let design = self
            .session
            .active
            .as_ref()
            .and_then(|a| a.config.kind.engine().design())
            .map(|design| design.rules());
        let types = design.map_or(&[][..], |rules| rules.types);
        let ty_picker = icon_btn("field-types", I::ChevronDown, tr("常用类型")).dropdown_menu(
            move |mut m, _, _| {
                m = m.max_h(px(260.)).scrollable(true);
                for &ty in types {
                    let field = data_type.clone();
                    m = m.item(item(
                        &owner,
                        ty,
                        structure::field_icon(ty),
                        move |_, w, cx| field.update(cx, |i, cx| i.set_value(ty, w, cx)),
                    ));
                }
                m
            },
        );
        let add = Button::new("add-field")
            .small()
            .h(px(31.))
            .icon(glyph(if editing { I::Check } else { I::Plus }, 14.))
            .label(if editing {
                tr("暂存变更")
            } else {
                by_locale(tr("添加字段"), "Add column")
            })
            .on_click(cx.listener(|s, _, w, cx| s.add_design_field(w, cx)));
        let kind = self
            .session
            .active
            .as_ref()
            .map(|a| a.config.kind.clone())
            .unwrap_or_default();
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
                let facts = if marked {
                    tr("将删除此字段").to_owned()
                } else {
                    let comment = one_line(col.comment.as_deref().unwrap_or_default());
                    [constraints(col), comment]
                        .into_iter()
                        .filter(|text| !text.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ")
                };
                row()
                    .px_3()
                    .h(px(34.))
                    .gap_2()
                    .border_b_1()
                    .border_color(hairline())
                    .flex_shrink_0()
                    .when(selected_field, |r| r.bg(selected()).text_color(accent()))
                    .when(marked, |r| r.bg(faint_danger()).text_color(danger()))
                    .child(readable(
                        div().w(px(158.)).truncate().child(name.clone()),
                        ("design-field-name", name.clone()),
                        &name,
                        158.,
                    ))
                    .child(readable(
                        div()
                            .w(px(155.))
                            .truncate()
                            .text_color(info())
                            .child(col.data_type.clone()),
                        ("design-field-type", name.clone()),
                        &col.data_type,
                        155.,
                    ))
                    .child(readable(
                        div()
                            .truncate()
                            .flex_1()
                            .text_xs()
                            .text_color(muted())
                            .child(facts.clone()),
                        ("design-field-facts", name.clone()),
                        &facts,
                        275.,
                    ))
                    .when(can_edit, |r| {
                        r.child(
                            icon_btn(("edit-field", i), I::Pencil, tr("修改字段"))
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
                                tr("撤销删除")
                            } else if locked {
                                tr("请先移除相关变更或索引草稿")
                            } else {
                                tr("标记删除字段")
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
                        .child(connections::checked_field(
                            by_locale(tr("字段名"), "Column name"),
                            &self.fields.ddl_column,
                            self.field_to_mark(),
                        ))
                        .child(connections::field(tr("数据类型"), &self.fields.ddl_type))
                        .child(ty_picker)
                        .child(connections::field(
                            tr("默认值（可选）"),
                            &self.fields.ddl_default,
                        ))
                        .child(add),
                )
                .child(
                    row()
                        .gap_2()
                        .children(
                            [tr("非空"), tr("主键"), tr("唯一")]
                                .into_iter()
                                .enumerate()
                                .filter(|(i, _)| {
                                    design.is_some_and(|rules| {
                                        rules.has_keys && (new || *i == 0 || rules.adds_keys)
                                    })
                                })
                                .map(|(i, label)| {
                                    let checked = self.ddl_flags[i];
                                    check_chip(("field-flags", i), label, checked).on_click(
                                        cx.listener(move |s, _, _, cx| {
                                            s.ddl_flags[i] = !s.ddl_flags[i];
                                            cx.notify();
                                        }),
                                    )
                                }),
                        )
                        .when(
                            design.is_some_and(|rules| rules.identity.is_some()),
                            |row| {
                                row.child(
                                    check_chip(
                                        "field-auto-inc",
                                        tr("自增"),
                                        self.ddl_form.auto_increment,
                                    )
                                    .on_click(cx.listener(
                                        |s, _, _, cx| {
                                            s.ddl_form.auto_increment = !s.ddl_form.auto_increment;
                                            cx.notify();
                                        },
                                    )),
                                )
                            },
                        )
                        .when(design.is_some_and(DesignRules::comments_columns), |row| {
                            row.child(
                                div()
                                    .flex_1()
                                    .min_w(px(120.))
                                    .child(text_field(&self.ddl_form.col_comment)),
                            )
                        }),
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
                                .child(caption(tr("字段")).w(px(158.)))
                                .child(caption(tr("类型")).w(px(155.)))
                                .child(caption(tr("约束与注释")))
                                .child(div().flex_1())
                                .children(self.suggest_comments_button(&kind, schema.as_ref(), cx)),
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
                                            .child(readable(
                                                div().w(px(158.)).truncate().child(name.to_owned()),
                                                ("added-field-name", name.clone()),
                                                name,
                                                158.,
                                            ))
                                            .child(readable(
                                                div().flex_1().truncate().child(def.to_owned()),
                                                ("added-field-type", name.clone()),
                                                def,
                                                400.,
                                            ))
                                            // The color alone would not tell a new field apart.
                                            .child(caption(tr("新字段")))
                                            .child(
                                                icon_btn(
                                                    ("remove-added", ix),
                                                    I::X,
                                                    tr("移除字段草稿"),
                                                )
                                                .size(px(24.))
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    let name = &s.ddl_draft.columns[ix].0;
                                                    if s.ddl_draft.references_field(name) {
                                                        *s.notice.lock() =
                                                            tr("请先移除使用该字段的索引草稿")
                                                                .into();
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
                                                tf!(
                                                    "重命名 {old_name} → {new_name}",
                                                    "Rename {old_name} → {new_name}"
                                                )
                                            }
                                            DdlColumnChange::Type { name, data_type } => {
                                                tf!(
                                                    "{name} 类型改为 {data_type}",
                                                    "Change type of {name} to {data_type}"
                                                )
                                            }
                                            DdlColumnChange::Nullable { name, nullable } => {
                                                format!(
                                                    "{name} {}",
                                                    if *nullable {
                                                        tr("允许空值")
                                                    } else {
                                                        tr("禁止空值")
                                                    }
                                                )
                                            }
                                            DdlColumnChange::Default { name, value } => tf!(
                                                "{name} 默认值 · {}",
                                                "Default of {name} · {}",
                                                value.as_deref().unwrap_or(tr("移除"))
                                            ),
                                            DdlColumnChange::Comment { name, text } => tf!(
                                                "{name} 注释 · {}",
                                                "Comment of {name} · {}",
                                                if text.is_empty() { tr("清除") } else { text }
                                            ),
                                        };
                                        row()
                                            .h(px(34.))
                                            .flex_shrink_0()
                                            .px_3()
                                            .text_color(info())
                                            .child(readable(
                                                div().flex_1().truncate().child(desc.clone()),
                                                ("field-change", ix.to_string()),
                                                &desc,
                                                620.,
                                            ))
                                            .child(
                                                icon_btn(
                                                    ("remove-change", ix),
                                                    I::X,
                                                    tr("移除变更"),
                                                )
                                                .size(px(24.))
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    if let DdlColumnChange::Rename {
                                                        new_name, ..
                                                    } = &s.ddl_draft.changes[ix]
                                                        && s.ddl_draft.references_field(new_name)
                                                    {
                                                        *s.notice.lock() =
                                                            tr("请先移除使用该字段的索引草稿")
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
                        .child(tr("输入字段名并选择类型，然后点击添加字段")),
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
                let columns = index.columns.join(", ");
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
                    .child(readable(
                        div().w(px(195.)).truncate().child(name.clone()),
                        ("design-index-name", name.clone()),
                        &name,
                        195.,
                    ))
                    .child(readable(
                        div()
                            .truncate()
                            .flex_1()
                            .text_color(muted())
                            .child(columns.clone()),
                        ("design-index-columns", name.clone()),
                        &columns,
                        360.,
                    ))
                    .when(index.unique, |r| r.child(caption(tr("唯一"))))
                    .child(
                        icon_btn(
                            ("drop-index", ix),
                            if marked { I::Undo2 } else { I::Trash },
                            if marked {
                                tr("撤销删除")
                            } else {
                                tr("标记删除索引")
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
            .session
            .active
            .as_ref()
            .and_then(|a| a.config.kind.engine().design())
            .is_some_and(|design| !design.rules().has_keys)
        {
            return column()
                .gap_2()
                .child(
                    div()
                        .p_3()
                        .bg(panel())
                        .rounded_md()
                        .child(tr("请在 SQL 编辑器中定义 ClickHouse 数据跳数索引。")),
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
                    .child(connections::checked_field(
                        tr("索引名"),
                        &self.fields.ddl_index,
                        self.field_to_mark(),
                    ))
                    .child(
                        choice_chip("unique-index", unique)
                            .h(px(32.))
                            .child(glyph(if unique { I::SquareCheck } else { I::Square }, 15.))
                            .child(tr("唯一索引"))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.ddl_index_unique = !s.ddl_index_unique;
                                cx.notify();
                            })),
                    )
                    .child(
                        add_button("add-index", tr("添加索引"))
                            .disabled(!ready)
                            .on_click(cx.listener(|s, _, w, cx| {
                                match s.add_ddl_index(cx) {
                                    Ok(()) => {
                                        s.fields
                                            .ddl_index
                                            .update(cx, |v, cx| v.set_value("", w, cx));
                                        *s.notice.lock() = tr("已添加索引草稿").into();
                                    }
                                    Err(error) => {
                                        let name = s.fields.ddl_index.clone();
                                        s.reject_design(&error, &[name], w, cx);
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
                        row().gap_2().child(caption(tr("索引字段"))).child(
                            div()
                                .text_xs()
                                .text_color(muted())
                                .child(if fields.is_empty() {
                                    tr("请先在字段页添加字段")
                                } else {
                                    tr("按选择顺序创建索引，再次点击可移除")
                                }),
                        ),
                    )
                    .when(!fields.is_empty(), |c| {
                        c.child(div().max_h(px(116.)).overflow_y_scrollbar().child(
                            row().flex_wrap().gap(px(6.)).children(
                                fields.into_iter().enumerate().map(|(ix, name)| {
                                    let pos =
                                        self.ddl_index_columns.iter().position(|n| *n == name);
                                    choice_chip(("index-col", ix), pos.is_some())
                                        .h(px(29.))
                                        .max_w(px(280.))
                                        .border_1()
                                        .border_color(line())
                                        .when_some(pos, |c, i| {
                                            c.border_color(accent()).child(
                                                div().font_semibold().child((i + 1).to_string()),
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
                            let columns = columns.join(", ");
                            row()
                                .h(px(37.))
                                .flex_shrink_0()
                                .gap_2()
                                .px_2()
                                .text_color(accent())
                                .child(glyph(I::Plus, 14.))
                                .child(readable(
                                    div().w(px(195.)).truncate().child(name.clone()),
                                    ("added-index-name", name.clone()),
                                    name,
                                    195.,
                                ))
                                .child(readable(
                                    div().truncate().flex_1().child(columns.clone()),
                                    ("added-index-columns", name.clone()),
                                    &columns,
                                    360.,
                                ))
                                .when(*unique, |r| r.child(tr("唯一")))
                                .child(
                                    icon_btn(("remove-index", ix), I::X, tr("移除索引草稿"))
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.ddl_draft.indexes.remove(ix);
                                            s.overlay_feedback = None;
                                            cx.notify();
                                        })),
                                )
                        },
                    ))
                    .children(existing),
            )
    }

    fn design_foreign_keys(&self, cx: &mut Context<Self>) -> Div {
        let invalid = self.field_to_mark();
        let existing = if self.ddl_new_table {
            Vec::new()
        } else {
            self.schema
                .lock()
                .as_ref()
                .map(|s| s.foreign_keys.clone())
                .unwrap_or_default()
        };
        let mut body = column()
            .gap_3()
            .child(
                row()
                    .gap_2()
                    .child(connections::checked_field(
                        tr("外键名称"),
                        &self.ddl_form.fk_name,
                        invalid,
                    ))
                    .child(connections::checked_field(
                        tr("当前表字段（逗号分隔）"),
                        &self.ddl_form.fk_col,
                        invalid,
                    )),
            )
            .child(
                row()
                    .gap_2()
                    .child(connections::checked_field(
                        tr("引用表"),
                        &self.ddl_form.fk_ref_table,
                        invalid,
                    ))
                    .child(connections::checked_field(
                        tr("目标表字段（逗号分隔）"),
                        &self.ddl_form.fk_ref_col,
                        invalid,
                    )),
            )
            .child(
                row()
                    .gap_2()
                    .child(fk_action_menu(
                        "fk-on-update",
                        "ON UPDATE",
                        self.ddl_form.fk_on_update,
                        |form, action| form.fk_on_update = action,
                        cx,
                    ))
                    .child(fk_action_menu(
                        "fk-on-delete",
                        "ON DELETE",
                        self.ddl_form.fk_on_delete,
                        |form, action| form.fk_on_delete = action,
                        cx,
                    ))
                    .child(div().flex_1())
                    .child(
                        add_button("add-ddl-fk", tr("添加外键")).on_click(cx.listener(
                            |s, _, w, cx| {
                                let form = &s.ddl_form;
                                // In the order in which they are checked.
                                let fields = [
                                    form.fk_name.clone(),
                                    form.fk_ref_table.clone(),
                                    form.fk_col.clone(),
                                    form.fk_ref_col.clone(),
                                ];
                                match s.add_ddl_foreign_key(cx) {
                                    Ok(()) => {
                                        clear_fields(&fields, w, cx);
                                        *s.notice.lock() = tr("已添加外键草稿").into();
                                    }
                                    Err(error) => s.reject_design(&error, &fields, w, cx),
                                }
                                cx.notify();
                            },
                        )),
                    ),
            );
        if !self.ddl_draft.foreign_keys.is_empty() {
            body =
                body.child(
                    column()
                        .gap_1()
                        .children(self.ddl_draft.foreign_keys.iter().enumerate().map(
                            |(ix, fk)| {
                                let described = tf!(
                                    "新增 {} ({}) → {} ({})",
                                    "Add {} ({}) → {} ({})",
                                    fk.name,
                                    fk.columns.join(", "),
                                    fk.referenced_table,
                                    fk.referenced_columns.join(", ")
                                );
                                row()
                                    .px_3()
                                    .h(px(30.))
                                    .gap_2()
                                    .bg(selected())
                                    .rounded_md()
                                    .child(readable(
                                        div()
                                            .flex_1()
                                            .truncate()
                                            .text_color(accent())
                                            .child(described.clone()),
                                        ("added-key", fk.name.clone()),
                                        &described,
                                        440.,
                                    ))
                                    .children(key_rules(&fk.on_update, &fk.on_delete).map(caption))
                                    .child(
                                        icon_btn(("rm-draft-fk", ix), I::X, tr("移除")).on_click(
                                            cx.listener(move |s, _, _, cx| {
                                                if ix < s.ddl_draft.foreign_keys.len() {
                                                    s.ddl_draft.foreign_keys.remove(ix);
                                                    cx.notify();
                                                }
                                            }),
                                        ),
                                    )
                            },
                        )),
                );
        }
        if !existing.is_empty() {
            body = body.child(
                column()
                    .border_1()
                    .border_color(line())
                    .rounded_md()
                    .children(existing.into_iter().enumerate().map(|(ix, fk)| {
                        let drop_name = fk.name.clone();
                        let dropped = self.ddl_draft.drop_foreign_keys.contains(&drop_name);
                        let described = format!(
                            "{} ({}) → {} ({})",
                            fk.name, fk.column, fk.referenced_table, fk.referenced_column
                        );
                        row()
                            .px_3()
                            .h(px(32.))
                            .gap_2()
                            .border_b_1()
                            .border_color(hairline())
                            .child(readable(
                                div()
                                    .flex_1()
                                    .truncate()
                                    .text_color(if dropped { danger() } else { ink() })
                                    .child(described.clone()),
                                ("design-key", format!("{}/{}", fk.name, fk.column)),
                                &described,
                                440.,
                            ))
                            .children(key_rules(&fk.on_update, &fk.on_delete).map(caption))
                            .child(
                                tool(
                                    ("drop-fk", ix),
                                    if dropped { I::Undo2 } else { I::Trash },
                                    if dropped { tr("撤销") } else { tr("删除") },
                                )
                                .on_click(cx.listener(
                                    move |s, _, _, cx| {
                                        if let Some(pos) = s
                                            .ddl_draft
                                            .drop_foreign_keys
                                            .iter()
                                            .position(|n| n == &drop_name)
                                        {
                                            s.ddl_draft.drop_foreign_keys.remove(pos);
                                        } else {
                                            s.ddl_draft.drop_foreign_keys.push(drop_name.clone());
                                        }
                                        cx.notify();
                                    },
                                )),
                            )
                    })),
            );
        }
        body
    }

    fn design_checks(&self, cx: &mut Context<Self>) -> Div {
        let invalid = self.field_to_mark();
        let mut body = column().gap_3().child(
            row()
                .gap_2()
                .items_end()
                .child(row().w(px(210.)).child(connections::checked_field(
                    tr("约束名"),
                    &self.ddl_form.check_name,
                    invalid,
                )))
                .child(connections::checked_field(
                    tr("约束表达式"),
                    &self.ddl_form.check_expr,
                    invalid,
                ))
                .child(
                    add_button("add-ddl-check", tr("添加约束")).on_click(cx.listener(
                        |s, _, w, cx| {
                            let form = &s.ddl_form;
                            let fields = [form.check_name.clone(), form.check_expr.clone()];
                            match s.add_ddl_check(cx) {
                                Ok(()) => {
                                    clear_fields(&fields, w, cx);
                                    *s.notice.lock() = tr("已添加约束草稿").into();
                                }
                                Err(error) => s.reject_design(&error, &fields, w, cx),
                            }
                            cx.notify();
                        },
                    )),
                ),
        );
        if !self.ddl_draft.checks.is_empty() {
            body = body.child(column().gap_1().children(
                self.ddl_draft.checks.iter().enumerate().map(|(ix, check)| {
                    let described = format!("{} · CHECK ({})", check.name, check.expression);
                    row()
                        .px_3()
                        .h(px(30.))
                        .gap_2()
                        .bg(selected())
                        .rounded_md()
                        .child(readable(
                            div()
                                .flex_1()
                                .truncate()
                                .text_color(accent())
                                .child(described.clone()),
                            ("added-check", check.name.clone()),
                            &described,
                            600.,
                        ))
                        .child(icon_btn(("rm-draft-check", ix), I::X, tr("移除")).on_click(
                            cx.listener(move |s, _, _, cx| {
                                if ix < s.ddl_draft.checks.len() {
                                    s.ddl_draft.checks.remove(ix);
                                    cx.notify();
                                }
                            }),
                        ))
                }),
            ));
        } else {
            body = body.child(div().text_xs().text_color(muted()).child(tr(
                "添加 CHECK 约束表达式，例如 amount >= 0 或 status IN ('open', 'closed')。",
            )));
        }
        if !self.ddl_new_table {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(muted())
                    .child(tr("这里不列出表中已有的检查约束。")),
            );
        }
        body
    }

    /// The options that the connected database writes for this table.
    pub(super) fn table_options(&self) -> &'static [TableOption] {
        let design = self
            .session
            .active
            .as_ref()
            .and_then(|a| a.config.kind.engine().design());
        design.map_or(&[], |design| {
            let rules = design.rules();
            if self.ddl_new_table {
                rules.new_table_options
            } else {
                rules.table_options
            }
        })
    }

    fn design_options(&self) -> Div {
        let form = &self.ddl_form;
        let note = self
            .session
            .active
            .as_ref()
            .filter(|_| self.ddl_new_table)
            .and_then(|a| a.config.kind.engine().design())
            .and_then(|design| design.options_note());
        let mut short = Vec::new();
        let mut body = column().gap_3();
        for option in self.table_options() {
            match option {
                TableOption::Comment => {
                    body = body.child(connections::field(tr("表注释"), &form.table_comment));
                }
                TableOption::Engine(_) => {
                    short.push(connections::field(tr("存储引擎"), &form.table_engine));
                }
                TableOption::Charset(_) => {
                    short.push(connections::field(tr("字符集"), &form.table_charset));
                }
                TableOption::Collation(_) => {
                    short.push(connections::field(tr("排序规则"), &form.table_collation));
                }
            }
        }
        body.when(!short.is_empty(), |body| {
            body.child(row().gap_3().children(short))
        })
        .child(
            div()
                .text_xs()
                .text_color(muted())
                .child(note.unwrap_or(if self.ddl_new_table {
                    tr("留空的选项由数据库决定，填写的内容会出现在「SQL 预览」中。")
                } else {
                    tr("留空的选项保持不变，填写的内容会出现在「SQL 预览」中。")
                })),
        )
    }

    /// The tabs with a form that was filled in but not added, which the SQL leaves out.
    fn unadded_sections(&self, cx: &App) -> Vec<&'static str> {
        let form = &self.ddl_form;
        let filled = |input: &Entity<InputState>| !input.read(cx).value().trim().is_empty();
        let foreign_key = [
            &form.fk_name,
            &form.fk_col,
            &form.fk_ref_table,
            &form.fk_ref_col,
        ];
        [
            (self.has_unadded_field(cx), by_locale(tr("字段"), "Columns")),
            (
                filled(&self.fields.ddl_index),
                by_locale(tr("索引"), "Indexes"),
            ),
            (
                foreign_key.into_iter().any(filled),
                by_locale(tr("外键"), "Foreign keys"),
            ),
            (
                filled(&form.check_name) || filled(&form.check_expr),
                by_locale(tr("检查约束"), "Checks"),
            ),
        ]
        .into_iter()
        .filter_map(|(unadded, tab)| unadded.then_some(tab))
        .collect()
    }

    pub(super) fn render_ddl_designer_dock(
        &self,
        height: f32,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        // The header, tab bar, primary action and status stay at the same
        // coordinates while switching between fields, indexes and preview.
        let list_height = ((height - 506.) / 34.).floor().clamp(3., 7.) * 34.;
        let result = self.ddl_preview(cx);
        let preview_error = result.as_ref().err().map(ToString::to_string);
        let missing = preview_error.clone();
        let preview = result.ok();
        let can_apply = preview.is_some();
        let kind = self.session.active.as_ref().map(|a| &a.config.kind);
        let run_note = preview.as_deref().and_then(|sql| {
            if kind.is_some_and(|kind| kind.info().transactional_ddl) {
                Some(tr("本次变更将在同一事务中执行。"))
            } else if split_sql_with_kind(sql, kind).len() > 1 {
                Some(tr("多条语句可能只执行一部分，请先备份并核对顺序。"))
            } else {
                None
            }
        });
        let section = self.ddl_section;
        let unadded = self.unadded_sections(cx);
        let creating = self.ddl_new_table;
        let db = self
            .session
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
                    column().gap_1().child(caption(tr("表名"))).child(
                        Input::new(&self.fields.ddl_table)
                            .readonly(!creating)
                            .aria_label(tr("表名")),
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
        let has_keys = self
            .session
            .active
            .as_ref()
            .and_then(|a| a.config.kind.engine().design())
            .is_some_and(|design| design.rules().has_keys);
        let has_options = !self.table_options().is_empty();
        let design_items = [
            (0usize, I::Columns3, by_locale(tr("字段"), "Columns")),
            (1, I::ListOrdered, by_locale(tr("索引"), "Indexes")),
            (2, I::Link2, by_locale(tr("外键"), "Foreign keys")),
            (3, I::ShieldCheck, by_locale(tr("检查约束"), "Checks")),
            (4, I::SlidersHorizontal, tr("表选项")),
            (5, I::FileCode, tr("SQL 预览")),
        ]
        .into_iter()
        .filter(|(ix, _, _)| (*ix != 2 || has_keys) && (*ix != 4 || has_options))
        .collect::<Vec<_>>();
        let design_map = design_items
            .iter()
            .map(|(ix, _, _)| *ix)
            .collect::<Vec<_>>();
        let design_selected = design_map.iter().position(|&ix| ix == section).unwrap_or(0);
        let tabs = tab_strip("ddl-design-tabs")
            .bg(paper())
            .selected_index(design_selected)
            .on_click(cx.listener(move |s, pos: &usize, _, cx| {
                let Some(&ix) = design_map.get(*pos) else {
                    return;
                };
                if ix == 5 {
                    s.sync_ddl_options(cx);
                }
                s.ddl_section = ix;
                // A message about the last section does not describe this one.
                s.overlay_feedback = None;
                *s.notice.lock() = ddl::draft_hint().into();
                cx.notify();
            }))
            .children(
                design_items
                    .into_iter()
                    .map(|(_, icon, title)| Tab::new().prefix(glyph(icon, 14.)).label(title)),
            );
        let content =
            match section {
                0 => self.design_fields(list_height, cx),
                1 => self.design_indexes(cx),
                2 => self.design_foreign_keys(cx),
                3 => self.design_checks(cx),
                4 => self.design_options(),
                _ => {
                    column()
                        .gap_2()
                        .when_some(self.overlay_feedback.clone(), |c, message| {
                            c.child(div().rounded_md().bg(faint_danger()).p_2().child(
                                failure_text(tf!(
                                    "上次执行未完成 · {message}",
                                    "The last run did not finish · {message}"
                                )),
                            ))
                        })
                        .when(!unadded.is_empty(), |c| {
                            c.child(
                                row()
                                    .gap_2()
                                    .text_color(warning())
                                    .child(glyph(I::TriangleAlert, 15.))
                                    .child(tf!(
                                        "「{}」中填写的内容尚未添加，不包含在 SQL 中。",
                                        "{}: what you entered is not added yet and is not in this \
                                         SQL.",
                                        unadded.join(list_separator())
                                    )),
                            )
                        })
                        .when_some(run_note, |c, note| {
                            c.child(
                                row()
                                    .gap_2()
                                    .text_xs()
                                    .text_color(subtext())
                                    .child(glyph(I::Database, 14.).text_color(accent()))
                                    .child(note),
                            )
                        })
                        .child(div().max_h(px(255.)).overflow_y_scrollbar().child(
                            div().bg(panel()).p_3().text_size(px(13.)).map(|block| {
                                match preview.clone() {
                                    Some(sql) => block.child(SqlText::new(
                                        "design-sql",
                                        self.session.language(),
                                        sql,
                                    )),
                                    None => block.child(preview_error.unwrap_or_else(|| {
                                        tr("请填写表名并至少添加一个字段或变更。").into()
                                    })),
                                }
                            }),
                        ))
                        .when(
                            !self.ddl_draft.drop_columns.is_empty()
                                || !self.ddl_draft.drop_indexes.is_empty()
                                || !self.ddl_draft.drop_foreign_keys.is_empty(),
                            |c| {
                                c.child(
                                    row()
                                        .text_color(danger())
                                        .gap_2()
                                        .child(glyph(I::TriangleAlert, 15.))
                                        .child(tr("包含删除操作，请确认目标和备份。")),
                                )
                            },
                        )
                }
            };
        let footer = row()
            .gap_2()
            .border_t_1()
            .border_color(hairline())
            .pt_3()
            .when_some(preview, |r, sql| {
                r.child(tool("copy-design", I::Copy, tr("复制 SQL")).on_click(
                    cx.listener(move |_, _, _, cx| cx.write_to_clipboard(sql.clone().into())),
                ))
            })
            // The preview page says this in the place of the SQL.
            .child(action_note(missing.filter(|_| section != 5), muted()))
            .child(
                Button::new("cancel-design")
                    .ghost()
                    .small()
                    .label(tr("取消"))
                    .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
            )
            .when(section != 5, |r| {
                r.child(
                    action_btn("preview-design", I::FileCode, tr("查看 SQL"))
                        .disabled(!can_apply)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.sync_ddl_options(cx);
                            s.ddl_section = 5;
                            s.overlay_feedback = None;
                            cx.notify();
                        })),
                )
            })
            .when(section == 5, |r| {
                r.child(
                    action_btn(
                        "apply-design",
                        I::Check,
                        if creating {
                            tr("创建表")
                        } else {
                            tr("应用变更")
                        },
                    )
                    .disabled(!can_apply || self.session.is_running)
                    .on_click(cx.listener(|s, _, _, cx| s.apply_ddl_draft(cx))),
                )
            });
        column()
            .gap_3()
            .child(top.flex_shrink_0())
            .child(tabs.flex_shrink_0())
            .child(
                // The scroll area clips its content, so leave room for the focus rings at its
                // edges.
                div()
                    .mx(px(-FOCUS_RING_ROOM))
                    .h(px(list_height + 141.))
                    .child(
                        div()
                            .size_full()
                            .overflow_y_scrollbar()
                            .child(div().px(px(FOCUS_RING_ROOM)).child(content)),
                    ),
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
        let Some(connection) = self
            .session
            .active
            .as_ref()
            .map(|a| TabSource::new(&a.config))
        else {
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
                self.session.tables_expanded = true;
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
            TableChange::Create => tr("已创建表"),
            TableChange::Alter => tr("已更新表结构"),
            TableChange::Drop => tr("已删除表"),
            TableChange::Truncate => tr("已清空表"),
        };
        *self.notice.lock() = format!("{verb} · {name}");
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{DatabaseKind, TableSchema, import_note};
    use crate::db::schema::TableColumn;

    fn schema() -> TableSchema {
        let column = |name: &str, nullable| TableColumn {
            name: name.into(),
            data_type: "TEXT".into(),
            nullable,
            default_value: None,
            primary_key: false,
            extra: String::new(),
            comment: None,
        };
        TableSchema {
            columns: vec![column("name", false), column("city", true)],
            name: String::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            ddl: String::new(),
        }
    }

    #[test]
    fn test_should_name_required_columns_that_get_no_value() {
        let note = |mapping: &[Option<&str>], rows| {
            let mapping = mapping
                .iter()
                .map(|name| name.map(str::to_owned))
                .collect::<Vec<_>>();
            import_note(&DatabaseKind::Sqlite, &schema(), &mapping, rows)
        };
        let (text, is_warning) = note(&[Some("city")], 3).unwrap();
        assert!(is_warning && text.ends_with("name"), "{text}");
        assert_eq!(note(&[Some("name"), None], 3), None);
        assert!(matches!(note(&[None, None], 3), Some((_, false))));
        assert!(matches!(note(&[Some("name")], 0), Some((_, false))));
    }
}
