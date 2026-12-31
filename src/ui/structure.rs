use gpui_kit::component::tooltip::Tooltip;

use super::*;
use crate::{
    engine::CatalogScope,
    i18n::{by_locale, reads_as_failure, tf, tr},
    studio::dictionary::shown_extra,
};

/// The icon for a declared column type. A column of a view may have none.
pub(super) fn field_icon(ty: &str) -> I {
    const KINDS: [(I, &[&str]); 6] = [
        (I::CalendarDays, &["date", "time", "interval", "year"]),
        (I::Braces, &["json"]),
        (I::SquareCheck, &["bool"]),
        (I::Binary, &["blob", "binary", "bytea"]),
        // The name of this type has "int" in it.
        (I::Type, &["point"]),
        (
            I::Hash,
            &[
                "int", "float", "double", "decimal", "numeric", "number", "real", "serial", "money",
            ],
        ),
    ];
    let ty = ty.to_ascii_lowercase();
    // The values of an enum say nothing about its type.
    let ty = ty.split('\'').next().unwrap_or_default();
    if ty.trim().is_empty() {
        return I::Columns2;
    }
    KINDS
        .into_iter()
        .find(|(_, names)| names.iter().any(|name| ty.contains(name)))
        .map_or(I::Type, |(icon, _)| icon)
}

/// Every cell has a width of its own. A cell that grows with its row takes the width of a long
/// text, which is then cut off without an ellipsis.
fn cell(width: f32) -> Div {
    row()
        .flex_shrink_0()
        .h_full()
        .gap_2()
        .px_3()
        .overflow_hidden()
        .w(px(width))
        .border_r_1()
        .border_color(hairline())
}
fn label(width: f32, value: &str) -> Div {
    let empty = value.is_empty();
    cell(width).child(
        div()
            .truncate()
            // On the dash itself, so that the color of the column does not reach it.
            .when(empty, |r| r.text_color(soft_icon()))
            .child(if empty { "—" } else { value }.to_owned()),
    )
}
fn record(index: usize, chosen: bool) -> Div {
    row()
        .h(rems(2.125))
        .w_full()
        .flex_shrink_0()
        .text_size(px(13.))
        .bg(if chosen {
            selected()
        } else if index.is_multiple_of(2) {
            paper()
        } else {
            stripe()
        })
        .border_b_1()
        .border_color(hairline())
        .when(!chosen, |r| r.hover(|s| s.bg(hover())))
}
fn fields(columns: &[(&str, f32)]) -> Div {
    row()
        .h(px(34.))
        .w_full()
        .flex_shrink_0()
        .bg(panel())
        .text_color(subtext())
        .text_size(px(12.))
        .font_semibold()
        .border_b_1()
        .border_color(line())
        .children(
            columns
                .iter()
                .map(|(text, width)| label(*width, text).border_color(line())),
        )
}

/// The comment of a column, or its extra attributes. Some databases report no comment as "".
fn remark<'a>(comment: Option<&'a str>, extra: &'a str) -> &'a str {
    comment
        .filter(|comment| !comment.is_empty())
        .unwrap_or(extra)
}

/// The narrowest index grid. Below it, the grid scrolls.
const INDEXES_MIN: f32 = 740.;

/// The widths of the name, the type, the uniqueness and the indexed columns. The first and the last
/// share the space beyond the minimum.
fn index_widths(total: f32) -> [f32; 4] {
    let name = 265. + (total - INDEXES_MIN).max(0.) / 2.;
    [name, 130., 103., total - name - 233.]
}

/// The narrowest foreign key grid. Below it, the grid scrolls.
const FOREIGN_KEYS_MIN: f32 = 796.;

/// The widths of the column, the referenced table, the referenced column, the two rules and the
/// name of the key. The name is often the longest text, so it gets half of the space
/// beyond the minimum. The rules never need more than their own width.
fn foreign_key_widths(total: f32) -> [f32; 6] {
    let spare = (total - FOREIGN_KEYS_MIN).max(0.) / 6.;
    let name = 164. + spare * 3.;
    [144. + spare, 132. + spare, 140. + spare, 108., 108., name]
}

impl Workspace {
    fn columns_grid(
        &self,
        schema: &TableSchema,
        width: f32,
        tab: Option<&QueryTab>,
        cx: &Context<Self>,
    ) -> Div {
        let selected_field = tab.and_then(|t| t.presentation.inspected_field.as_deref());
        let total = width.max(861.);
        let remarks = total - 756.;
        let columns = &[
            (tr("字段"), 198.),
            (tr("数据类型"), 167.),
            (tr("约束"), 128.),
            (by_locale(tr("允许空值"), "Nullable"), 93.),
            (tr("默认值"), 170.),
            (tr("备注"), remarks),
        ];
        column()
            .w(px(total))
            .flex_shrink_0()
            .child(fields(columns))
            .children(schema.columns.iter().enumerate().map(|(i, col)| {
                let fk = schema.foreign_keys.iter().any(|fk| fk.column == col.name);
                let name = col.name.clone();
                let ty = col.data_type.clone();
                let constraints = cell(128.)
                    .text_size(px(12.))
                    .font_medium()
                    .when(col.primary_key, |c| {
                        c.child(
                            row()
                                .gap_1()
                                .text_color(warning())
                                .child(glyph(I::KeyRound, 14.))
                                .child(tr("主键")),
                        )
                    })
                    // A key that is also a reference, as in a table that joins two others.
                    .when(fk && col.primary_key, |c| {
                        c.child(glyph(I::Link2, 14.).text_color(info()))
                    })
                    .when(fk && !col.primary_key, |c| {
                        c.child(
                            row()
                                .gap_1()
                                .text_color(info())
                                .child(glyph(I::Link2, 14.))
                                .child(tr("外键")),
                        )
                    })
                    .when(!fk && !col.primary_key, |c| {
                        c.text_color(soft_icon()).child("—")
                    });
                let nullable = col.nullable && !col.primary_key;
                let default = col.default_value.as_deref().unwrap_or("");
                let extra = shown_extra(col);
                let note = remark(col.comment.as_deref(), &extra);
                let chosen = selected_field == Some(col.name.as_str());
                record(i, chosen)
                    .id(format!("inspect-field-{name}"))
                    .test_support()
                    .when_some(tab, |row, tab| {
                        let editor = tab.state.entity_id();
                        let field = name.clone();
                        row.map(pressable)
                            .cursor_pointer()
                            .aria_label(tf!("查看字段 {name}", "Inspect field {name}"))
                            .aria_selected(chosen)
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.inspect_structure_field(editor, Some(&field), w, cx);
                            }))
                    })
                    .child(readable(
                        cell(198.)
                            .child(glyph(field_icon(&col.data_type), 14.).text_color(soft_icon()))
                            .child(div().truncate().font_medium().child(col.name.clone())),
                        ("column-name", col.name.clone()),
                        &col.name,
                        152.,
                    ))
                    .child(readable(
                        label(167., &col.data_type)
                            .text_color(info())
                            .font_family(mono_font()),
                        ("column-type", col.name.clone()),
                        &col.data_type,
                        143.,
                    ))
                    .child(constraints)
                    .child(
                        cell(93.)
                            .text_color(if nullable { good() } else { muted() })
                            .child(glyph(if nullable { I::Check } else { I::Minus }, 14.))
                            .child(if nullable { tr("是") } else { tr("否") }),
                    )
                    .child(readable(
                        label(170., default).font_family(mono_font()),
                        ("column-default", col.name.clone()),
                        default,
                        146.,
                    ))
                    .child(readable(
                        label(remarks, &one_line(note)).text_color(subtext()),
                        ("column-remark", col.name.clone()),
                        note,
                        remarks - 24.,
                    ))
                    .context_menu(move |m, _, _| {
                        let name = name.clone();
                        let ty = ty.clone();
                        m.item(
                            PopupMenuItem::new(tr("复制字段名"))
                                .icon(glyph(I::Copy, 15.))
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(name.clone().into())
                                }),
                        )
                        .item(
                            PopupMenuItem::new(tr("复制数据类型"))
                                .icon(glyph(I::Type, 15.))
                                .on_click(move |_, _, cx| cx.write_to_clipboard(ty.clone().into())),
                        )
                    })
            }))
    }
    fn indexes_grid(&self, schema: &TableSchema, width: f32) -> Div {
        if schema.indexes.is_empty() {
            return blank(
                I::ListOrdered,
                tr("没有独立索引"),
                tr("该对象没有返回可查看的索引。"),
            );
        }
        let total = width.max(INDEXES_MIN);
        let [name, kind, unique, targets] = index_widths(total);
        column()
            .w(px(total))
            .flex_shrink_0()
            .child(fields(&[
                (tr("索引名称"), name),
                (tr("类型"), kind),
                (by_locale(tr("唯一索引"), "Unique"), unique),
                (tr("索引字段"), targets),
            ]))
            .children(schema.indexes.iter().enumerate().map(|(i, idx)| {
                let columns = idx.columns.join(", ");
                record(i, false)
                    .child(readable(
                        cell(name)
                            .child(glyph(I::ListOrdered, 14.).text_color(soft_icon()))
                            .child(div().truncate().font_medium().child(idx.name.clone())),
                        ("index-name", idx.name.clone()),
                        &idx.name,
                        name - 46.,
                    ))
                    .child(label(kind, &idx.index_type).text_color(info()))
                    .child(label(unique, if idx.unique { tr("是") } else { tr("否") }))
                    .child(readable(
                        label(targets, &columns).font_family(mono_font()),
                        ("index-columns", idx.name.clone()),
                        &columns,
                        targets - 24.,
                    ))
            }))
    }
    /// Whether tables of the connected database can refer to each other. An engine that says
    /// nothing about its keys keeps the page for them.
    pub(super) fn has_foreign_keys(&self) -> bool {
        self.session
            .active
            .as_ref()
            .and_then(|a| a.config.kind.engine().design())
            .is_none_or(|design| design.rules().has_keys)
    }
    fn foreign_keys_grid(&self, schema: &TableSchema, width: f32, cx: &mut Context<Self>) -> Div {
        if schema.foreign_keys.is_empty() {
            return blank(
                I::Link2,
                tr("没有外键"),
                tr("该对象没有引用其他表的外键约束。"),
            );
        }
        let db_schema = self
            .session
            .active
            .as_ref()
            .and_then(|a| a.config.schema.as_deref());
        let total = width.max(FOREIGN_KEYS_MIN);
        let [field, table_width, target, on_update, on_delete, name] = foreign_key_widths(total);
        column()
            .w(px(total))
            .flex_shrink_0()
            .child(fields(&[
                (tr("字段"), field),
                (tr("引用表"), table_width),
                (tr("引用字段"), target),
                (tr("更新规则"), on_update),
                (tr("删除规则"), on_delete),
                (tr("外键名称"), name),
            ]))
            .children(schema.foreign_keys.iter().enumerate().map(|(i, fk)| {
                let table = fk.referenced_table.clone();
                let same_schema = fk
                    .referenced_schema
                    .as_deref()
                    .is_none_or(|name| Some(name) == db_schema);
                let display = fk
                    .referenced_schema
                    .as_ref()
                    .map_or_else(|| table.clone(), |ns| format!("{ns}.{table}"));
                // One key has a row for each of its columns.
                let id = format!("{}/{}", fk.name, fk.column);
                let shown = display.clone();
                record(i, false)
                    .child(readable(
                        cell(field)
                            .child(glyph(I::Link2, 14.).text_color(info()))
                            .child(div().truncate().font_medium().child(fk.column.clone())),
                        ("key-column", id.clone()),
                        &fk.column,
                        field - 46.,
                    ))
                    .child(readable(
                        cell(table_width)
                            .when(same_schema, |c| {
                                c.child(
                                    chip(("open-fk", i))
                                        .px_0()
                                        .max_w_full()
                                        .text_color(accent())
                                        .child(div().truncate().child(display.clone()))
                                        .child(glyph(I::ArrowUpRight, 14.))
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.open_structure_tab(&table, false, w, cx)
                                        })),
                                )
                            })
                            .when(!same_schema, |c| c.child(div().truncate().child(display))),
                        ("key-table", id.clone()),
                        &shown,
                        table_width - 46.,
                    ))
                    .child(readable(
                        label(target, &fk.referenced_column),
                        ("key-target", id.clone()),
                        &fk.referenced_column,
                        target - 24.,
                    ))
                    .child(label(on_update, &fk.on_update).text_color(subtext()))
                    .child(label(on_delete, &fk.on_delete).text_color(subtext()))
                    .child(readable(
                        label(name, &fk.name),
                        ("key-name", id),
                        &fk.name,
                        name - 24.,
                    ))
            }))
    }
    fn ddl_definition(
        &mut self,
        schema: &TableSchema,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if schema.ddl.is_empty() {
            return blank(
                I::FileCode,
                tr("没有可用的 DDL"),
                tr("当前数据库未返回定义语句。"),
            );
        }
        let language = self.session.active.as_ref().map_or("sql", |a| {
            crate::sql_highlighting::language_for(&a.config.kind)
        });
        let editor = match &self.structure_ddl_editor {
            Some((ddl, lang, editor)) if ddl == &schema.ddl && lang == language => editor.clone(),
            _ => {
                let editor = cx.new(|cx| {
                    EditorState::new(window, cx)
                        .language(language)
                        .default_value(schema.ddl.clone())
                        .searchable(true)
                });
                self.structure_ddl_editor =
                    Some((schema.ddl.clone(), language.to_owned(), editor.clone()));
                editor
            }
        };
        let sql = schema.ddl.clone();
        column()
            .size_full()
            .child(
                div().flex_1().min_h_0().py_2().px_1().child(
                    Editor::new(&editor)
                        .h(relative(1.))
                        .readonly(true)
                        .bordered(false)
                        .appearance(false)
                        .aria_label(tr("表定义 SQL"))
                        .text_size(px(self.editor_font_size as f32))
                        .line_height(relative(1.6)),
                ),
            )
            .child(
                row()
                    .h(px(40.))
                    .px_3()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(line())
                    .gap_2()
                    .child(glyph(I::LockKeyhole, 13.).text_color(muted()))
                    .child(div().text_xs().text_color(muted()).child(tr("只读定义")))
                    .child(div().flex_1())
                    .child(
                        compact_tool(
                            "ddl-new-query",
                            I::SquareTerminal,
                            tr("在查询中打开"),
                            width < 330.,
                        )
                        .on_click(cx.listener(move |s, _, w, cx| s.open_sql_copy(&sql, w, cx))),
                    ),
            )
    }

    fn comparison(&self, cx: &mut Context<Self>) -> Div {
        let Some(diffs) = self.schema_diffs.lock().clone() else {
            return blank(I::GitCompare, tr("比较表结构"), &self.notice.lock());
        };
        if diffs.is_empty() {
            return blank(I::CircleCheck, tr("表结构一致"), tr("没有检测到差异。"));
        }
        column()
            .p_4()
            .gap_3()
            .child(div().text_xs().text_color(muted()).child(tr(
                "请核对同步 SQL。涉及删除、主键或外键的变更需要手动处理。"
            )))
            .children(diffs.into_iter().enumerate().map(|(i, diff)| {
                let sql = diff.sync_sql;
                let copy = sql.clone();
                let apply = sql.clone();
                column()
                    .bg(stripe())
                    .border_1()
                    .border_color(line())
                    .rounded_md()
                    .p_3()
                    .gap_2()
                    .child(
                        row()
                            .gap_2()
                            .child(glyph(I::GitCompare, 16.).text_color(info()))
                            .child(div().font_semibold().text_sm().child(format!(
                                "{}.{}  →  {}",
                                diff.source_schema, diff.table, diff.target_schema
                            ))),
                    )
                    .children(
                        diff.changes.into_iter().map(|change| {
                            div().text_size(px(13.)).text_color(subtext()).child(change)
                        }),
                    )
                    .when(!sql.is_empty(), |c| {
                        c.child(
                            div()
                                .font_family(mono_font())
                                .text_size(px(13.))
                                .p_3()
                                .bg(paper())
                                .child(sql),
                        )
                        .child(
                            tool_row()
                                .child(tool(("copy-sync", i), I::Copy, tr("复制 SQL")).on_click(
                                    cx.listener(move |_, _, _, cx| {
                                        cx.write_to_clipboard(copy.clone().into())
                                    }),
                                ))
                                .child(
                                    tool(
                                        ("apply-sync", i),
                                        I::SquareTerminal,
                                        tr("在新查询中打开"),
                                    )
                                    .on_click(cx.listener(
                                        move |s, _, w, cx| s.open_sql_copy(&apply, w, cx),
                                    )),
                                ),
                        )
                    })
            }))
    }

    fn structure_toolbar(
        &self,
        table: String,
        schema: Option<&TableSchema>,
        width: f32,
        ix: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let view = self.selected_table_is_view;
        let editable = !view
            && self.session.active.as_ref().is_some_and(|a| {
                !a.config.read_only
                    && a.config
                        .kind
                        .engine()
                        .design()
                        .is_some_and(|design| !design.rules().changes.is_empty())
            });
        let sql = schema.map(|s| s.ddl.clone()).unwrap_or_default();
        let compact = width < 320.;
        let name = SharedString::from(table.clone());
        let design = if compact {
            icon_btn("edit-structure", I::Pencil, tr("设计表")).primary()
        } else {
            action_btn("edit-structure", I::Pencil, tr("设计表"))
        };
        row()
            .h(DOCUMENT_TOOLBAR_HEIGHT)
            .flex_shrink_0()
            .map(|bar| {
                if compact {
                    bar.px_1().gap_0p5()
                } else {
                    bar.px_2().gap_1()
                }
            })
            .overflow_hidden()
            .when(!compact, |bar| {
                bar.child(glyph(object_icon(self.data_model(), view), 17.).text_color(accent()))
            })
            .child(
                div()
                    .id("structure-name")
                    .min_w_0()
                    .when(!compact, |label| label.ml_1())
                    .text_size(if compact { rems(0.8125) } else { rems(0.9375) })
                    .font_semibold()
                    .truncate()
                    .child(name.clone())
                    .tooltip(move |w, cx| Tooltip::new(name.clone()).build(w, cx)),
            )
            .child(
                icon_btn("refresh-structure", I::RefreshCw, tr("刷新结构")).on_click(cx.listener(
                    move |s, _, _, cx| match ix {
                        4 => s.generate_er_diagram(cx),
                        5 => s.compare_table_across_schemas(cx),
                        _ => s.load_structure(cx),
                    },
                )),
            )
            .child(div().flex_1())
            .child(
                compact_tool("data-from-structure", I::Table2, tr("数据"), width <= 480.)
                    .tooltip(tr("打开表数据"))
                    .on_click(cx.listener(move |s, _, w, cx| s.open_sidebar_table(&table, w, cx))),
            )
            .child(
                compact_tool("copy-ddl", I::Copy, tr("复制 DDL"), width <= 515.)
                    .disabled(sql.is_empty())
                    .on_click(cx.listener(move |s, _, _, cx| {
                        cx.write_to_clipboard(sql.clone().into());
                        *s.notice.lock() = tr("已复制定义语句").into();
                        cx.notify();
                    })),
            )
            .when(editable, |r| {
                r.when(!compact, |r| r.child(separator())).child(
                    design
                        .disabled(schema.is_none())
                        .on_click(cx.listener(|s, _, w, cx| s.open_ddl_designer(false, w, cx))),
                )
            })
    }

    pub(super) fn render_structure_dock(
        &mut self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let table = self.selected_table.lock().clone().unwrap_or_default();
        let view = self.selected_table_is_view;
        let schema = self.schema.lock().clone().filter(|s| s.name == table);
        let can_compare = !view
            && self
                .session
                .active
                .as_ref()
                .is_some_and(|a| match a.config.kind.compares() {
                    Some(CatalogScope::Schemas) => self.session.schemas.len() > 1,
                    Some(CatalogScope::Databases) => self.session.databases.len() > 1,
                    None => false,
                });
        let ix = self.structure_tab.min(if can_compare { 5 } else { 4 });
        let bar = self.structure_toolbar(table, schema.as_ref(), width, ix, cx);
        let has_keys = self.has_foreign_keys();
        let tabs = [
            (0_usize, I::Columns3, by_locale(tr("字段"), "Columns")),
            (1, I::ListOrdered, by_locale(tr("索引"), "Indexes")),
            (2, I::Link2, by_locale(tr("外键"), "Foreign keys")),
            (3, I::FileCode, "DDL"),
            (4, I::Network, tr("关系图")),
            (5, I::GitCompare, tr("结构对比")),
        ]
        .into_iter()
        .filter(|(i, ..)| (*i != 2 || has_keys) && (*i != 5 || can_compare))
        .collect::<Vec<_>>();
        let shown = tabs.iter().map(|(i, ..)| *i).collect::<Vec<_>>();
        let strip = tab_strip("structure-tabs")
            .px_3()
            .bg(paper())
            .selected_index(shown.iter().position(|i| *i == ix).unwrap_or(0))
            .on_click(cx.listener(move |s, next: &usize, _, cx| {
                let Some(&i) = shown.get(*next) else {
                    return;
                };
                s.structure_tab = i;
                if i == 4 && s.er_diagram.lock().is_none() {
                    s.generate_er_diagram(cx);
                }
                if i == 5 {
                    s.compare_table_across_schemas(cx);
                }
                cx.notify();
            }))
            .children(tabs.into_iter().map(|(i, icon, text)| {
                let count = schema
                    .as_ref()
                    .filter(|_| width > 610.)
                    .and_then(|s| match i {
                        0 => Some(s.columns.len()),
                        1 => Some(s.indexes.len()),
                        2 => Some(s.foreign_keys.len()),
                        _ => None,
                    });
                Tab::new()
                    .prefix(glyph(icon, 14.))
                    .label(text)
                    .when_some(count, |t, count| {
                        t.suffix(
                            div()
                                .ml_1()
                                .text_xs()
                                .text_color(muted())
                                .child(count.to_string()),
                        )
                    })
            }));
        let mut page = column()
            .size_full()
            .overflow_hidden()
            .bg(paper())
            .child(bar)
            .child(strip.w_full().menu(true));
        let content = if ix == 4 {
            self.relationships(width, cx)
        } else if ix == 5 {
            div()
                .size_full()
                .child(self.comparison(cx).overflow_y_scrollbar())
        } else if let Some(schema) = schema {
            if ix == 3 {
                self.ddl_definition(&schema, width, window, cx)
            } else {
                let grid = match ix {
                    1 => self.indexes_grid(&schema, width),
                    2 => self.foreign_keys_grid(&schema, width, cx),
                    _ => self.columns_grid(
                        &schema,
                        width,
                        self.query_tabs.get(self.active_tab_index),
                        cx,
                    ),
                };
                div().size_full().child(grid.overflow_scrollbar())
            }
        } else {
            let status = self.notice.lock().clone();
            let failed = reads_as_failure(&status);
            if failed {
                let gone = self
                    .query_tabs
                    .get(self.active_tab_index)
                    .and_then(|tab| self.missing_table_note(tab, cx));
                match gone {
                    Some((reason, close)) => {
                        blank(I::TableProperties, tr("无法读取表结构"), &reason).child(close)
                    }
                    None => blank(I::TableProperties, tr("无法读取表结构"), &status),
                }
            } else {
                column()
                    .size_full()
                    .justify_center()
                    .items_center()
                    .p_5()
                    .gap_2()
                    .child(motion::spinner(24., accent()))
                    .child(
                        div()
                            .font_medium()
                            .text_sm()
                            .text_color(ink())
                            .child(tr("正在读取表结构…")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted())
                            .max_w(px(440.))
                            .child(status),
                    )
            }
        };
        page = page.child(column().flex_1().min_h_0().overflow_hidden().child(
            motion::enter_surface(("structure-subtab", ix), content, window, cx),
        ));
        page
    }
}

impl Workspace {
    /// Non-focused splits keep their data visible without exposing the active
    /// pane's editable controls. Clicking inside restores the tab's full session.
    pub(super) fn render_background_object(
        &self,
        tab: &QueryTab,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some((connection, table)) = tab.object() else {
            return div();
        };
        let grid = tab.grid_context.as_ref();
        let connected = self
            .session_for(&connection.connection_id)
            .and_then(|session| session.active.as_ref())
            .is_some_and(|active| connection.matches(&active.config));
        let label = if grid.is_some() {
            table.to_owned()
        } else {
            tf!("{table} · 结构", "{table} · structure")
        };
        let mut page = column().size_full().overflow_hidden().bg(paper()).child(
            row()
                .h(DOCUMENT_TOOLBAR_HEIGHT)
                .px_3()
                .flex_shrink_0()
                .gap_2()
                .border_b_1()
                .border_color(line())
                .child(
                    glyph(
                        grid.as_ref().map_or(I::Columns3, |grid| {
                            object_icon(grid.source.model(), grid.is_view)
                        }),
                        16.,
                    )
                    .text_color(accent()),
                )
                .child(div().flex_1().truncate().font_medium().child(label))
                .child(div().text_xs().text_color(muted()).child(tr("点击聚焦"))),
        );
        if !connected {
            return page.child(blank(
                I::Unplug,
                tr("需要重新连接"),
                tr("点击此面板以选择连接"),
            ));
        }
        if let Some(grid) = grid {
            let session = &grid.session;
            if !session.loaded {
                return page.child(blank(I::RefreshCw, tr("点击加载数据"), ""));
            }
            let mut filters: Vec<String> = session
                .visual_conditions
                .iter()
                .map(|c| c.expr.clone())
                .collect();
            if !session.filter.is_empty() {
                filters.push(session.filter.clone());
            }
            let count = tab.results.lock().first().map_or(0, |r| r.rows.len());
            page = page
                .child(
                    row()
                        .px_3()
                        .h(DOCUMENT_TOOLBAR_HEIGHT)
                        .flex_shrink_0()
                        .border_b_1()
                        .border_color(line())
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(muted())
                                .truncate()
                                .child(if filters.is_empty() {
                                    tr("无筛选条件").into()
                                } else {
                                    filters.join(" AND ")
                                }),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .child(self.render_results(false, tab, width, window, cx)),
                )
                .child(
                    row()
                        .px_3()
                        .h(GRID_FOOTER_HEIGHT)
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(muted())
                        .border_t_1()
                        .border_color(line())
                        .child(tf!(
                            "{}–{} 行",
                            "Rows {}–{}",
                            if count == 0 {
                                0
                            } else {
                                session.page_offset + 1
                            },
                            session.page_offset + count as u64
                        )),
                );
        } else if let Some(schema) = tab.presentation.schema.as_ref().filter(|s| s.name == table) {
            let section = tab
                .structure_context
                .as_ref()
                .map_or(0, |c| c.structure_tab);
            let content = match section {
                1 => self.indexes_grid(schema, width),
                2 => self.foreign_keys_grid(schema, width, cx),
                3 => div()
                    .p_4()
                    .text_sm()
                    .font_family(mono_font())
                    .child(schema.ddl.clone()),
                4 => self.relationships(width, cx),
                _ => self.columns_grid(schema, width, None, cx),
            };
            // The diagram fills its pane and scrolls by itself.
            let content = if section == 4 {
                content.into_any_element()
            } else {
                content.overflow_scrollbar().into_any_element()
            };
            page = page.child(div().flex_1().overflow_hidden().child(content));
        } else {
            page = page.child(blank(I::TableProperties, tr("点击读取表结构"), ""));
        }
        page
    }
}

#[cfg(test)]
mod tests {
    use super::{FOREIGN_KEYS_MIN, I, field_icon, foreign_key_widths, index_widths, remark};

    #[test]
    fn test_should_fill_the_grid_and_leave_room_for_names() {
        for total in [FOREIGN_KEYS_MIN, 1000., 1600.] {
            let keys = foreign_key_widths(total);
            assert!((keys.iter().sum::<f32>() - total).abs() < 0.1, "{total}");
            assert!(keys.iter().all(|width| *width <= keys[5]), "{total}");
            let indexes = index_widths(total);
            assert!((indexes.iter().sum::<f32>() - total).abs() < 0.1, "{total}");
            assert!(indexes[0] >= 265., "{total}");
        }
    }

    #[test]
    fn test_should_show_the_extra_attributes_when_the_comment_is_empty() {
        assert_eq!(remark(None, "auto_increment"), "auto_increment");
        assert_eq!(remark(Some(""), "auto_increment"), "auto_increment");
        assert_eq!(remark(Some("编号"), "auto_increment"), "编号");
    }

    #[test]
    fn test_should_choose_the_icon_from_the_declared_type() {
        for (ty, expected) in [
            ("BIGINT", I::Hash),
            ("bigserial", I::Hash),
            ("NUMBER(10,2)", I::Hash),
            ("money", I::Hash),
            ("interval", I::CalendarDays),
            ("timestamp with time zone", I::CalendarDays),
            ("point", I::Type),
            ("enum('int','date')", I::Type),
            ("varchar(20)", I::Type),
            ("bytea", I::Binary),
            ("jsonb", I::Braces),
            ("tinyint(1)", I::Hash),
            ("", I::Columns2),
        ] {
            assert!(field_icon(ty) == expected, "{ty}");
        }
    }
}
