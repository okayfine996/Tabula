//! Inspect the definition already loaded for the active structure tab.
use super::*;
use crate::{db::schema::TableColumn, i18n::schema_counts, studio::dictionary::shown_extra};

impl Workspace {
    pub(in crate::ui) fn inspect_structure_field(
        &mut self,
        editor: EntityId,
        field: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.query_tabs.get_mut(self.active_tab_index) else {
            return;
        };
        if tab.state.entity_id() != editor || tab.structure_context.is_none() {
            return;
        }
        tab.presentation.inspected_field = field.map(str::to_owned);
        if !self.is_open(DockPlacement::Right, cx) {
            self.toggle_panel(DockPlacement::Right, w, cx);
        }
        cx.notify();
    }
}

impl CellInspectorDockPanel {
    pub(super) fn structure_view(&self, cx: &App) -> Option<Div> {
        self.workspace
            .read_with(cx, |s, _| {
                let tab = s.query_tabs.get(s.active_tab_index)?;
                let context = tab.structure_context.as_ref()?;
                if !s
                    .session
                    .active
                    .as_ref()
                    .is_some_and(|a| context.source.matches(&a.config))
                    || s.selected_table.lock().as_deref() != Some(context.table.as_str())
                {
                    return Some(blank(I::Unplug, tr("需要重新连接"), ""));
                }
                let snapshot = s.schema.lock();
                let Some(schema) = snapshot
                    .as_ref()
                    .filter(|table| table.name == context.table)
                else {
                    return Some(blank(I::Columns3, &context.table, tr("暂无表结构")));
                };
                let field = tab
                    .presentation
                    .inspected_field
                    .as_ref()
                    .and_then(|name| schema.columns.iter().find(|col| col.name == *name));
                let editor = tab.state.entity_id();
                let owner = self.workspace.clone();
                let title = field.map_or(&schema.name, |col| &col.name);
                let heading = row()
                    .flex_shrink_0()
                    .px_2()
                    .gap_1()
                    .h(DOCUMENT_TOOLBAR_HEIGHT)
                    .border_b_1()
                    .border_color(hairline())
                    .when(field.is_none(), |r| {
                        r.child(
                            glyph(object_icon(s.data_model(), context.is_view), 15.)
                                .text_color(accent()),
                        )
                    })
                    .when_some(field, |r, col| {
                        let name = col.name.clone();
                        r.child(
                            icon_btn("inspector-table", I::ArrowLeft, tr("返回表概览")).on_click(
                                move |_, w, cx| {
                                    let _ = owner.update(cx, |s, cx| {
                                        s.inspect_structure_field(editor, None, w, cx)
                                    });
                                },
                            ),
                        )
                        .child(glyph(structure::field_icon(&col.data_type), 15.).text_color(info()))
                        .child(readable(
                            div().flex_1().truncate().font_medium().child(name.clone()),
                            ("inspector-field", name.clone()),
                            &name,
                            135.,
                        ))
                        .child(
                            icon_btn("copy-field", I::Copy, tr("复制字段名")).on_click(
                                move |_, _, cx| cx.write_to_clipboard(name.clone().into()),
                            ),
                        )
                    })
                    .when(field.is_none(), |r| {
                        r.child(readable(
                            div().flex_1().truncate().font_medium().child(title.clone()),
                            ("inspector-table-title", title.clone()),
                            title,
                            190.,
                        ))
                    });
                let details = definition(schema, field).when(field.is_none(), |d| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(muted())
                            .child(tr("选择字段查看定义")),
                    )
                });
                Some(
                    column()
                        .size_full()
                        .text_sm()
                        .child(heading)
                        .child(side_list(details, paper())),
                )
            })
            .ok()
            .flatten()
    }
}

pub(super) fn property(label: impl Into<SharedString>, value: impl Into<SharedString>) -> Div {
    column()
        .gap_0p5()
        .flex_shrink_0()
        .child(div().text_xs().text_color(muted()).child(label.into()))
        .child(div().text_sm().child(value.into()))
}

pub(super) fn definition(schema: &TableSchema, field: Option<&TableColumn>) -> Div {
    let mut details = column().w_full().p_3().gap_3().flex_shrink_0();
    if let Some(col) = field {
        let extra = shown_extra(col);
        details = details
            .child(property(tr("数据类型"), col.data_type.clone()))
            .child(property(
                tr("允许空值"),
                if col.nullable && !col.primary_key {
                    tr("是")
                } else {
                    tr("否")
                },
            ))
            .when_some(col.default_value.as_deref(), |d, value| {
                d.child(property(
                    tr("默认值"),
                    if value.is_empty() { "''" } else { value }.to_owned(),
                ))
            })
            .when(!extra.is_empty(), |d| {
                d.child(property(tr("额外属性"), extra))
            })
            .when_some(col.comment.as_ref().filter(|v| !v.is_empty()), |d, text| {
                d.child(property(tr("备注"), text.clone()))
            });
    } else {
        let counts = schema_counts(
            schema.columns.len(),
            schema.indexes.len(),
            schema.foreign_keys.len(),
        );
        details = details.child(div().text_color(subtext()).child(counts));
    }
    if field.is_none_or(|col| col.primary_key) {
        let primary = schema
            .columns
            .iter()
            .filter(|col| col.primary_key)
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>();
        if !primary.is_empty() {
            details = details.child(property(tr("主键"), primary.join(", ")));
        }
    }
    for fk in &schema.foreign_keys {
        if field.is_some_and(|col| col.name != fk.column) {
            continue;
        }
        let target = fk.referenced_schema.as_ref().map_or_else(
            || fk.referenced_table.clone(),
            |ns| format!("{ns}.{}", fk.referenced_table),
        );
        details = details.child(property(
            tr("外键"),
            format!("{} → {target}.{}", fk.column, fk.referenced_column),
        ));
    }
    for index in &schema.indexes {
        if field.is_some_and(|col| !index.columns.contains(&col.name)) {
            continue;
        }
        let kind = if index.unique {
            tr("唯一索引")
        } else {
            tr("索引")
        };
        details = details.child(property(
            format!("{kind} · {}", index.name),
            index.columns.join(", "),
        ));
    }
    details
}
