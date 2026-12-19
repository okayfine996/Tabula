//! Form controls for an existing column. Both the row pencil and field
//! selector use the same capability list and validation as the SQL renderer.
use super::*;
use crate::db::schema::TableColumn;

fn label(action: FieldAction) -> &'static str {
    match action {
        FieldAction::Rename => "重命名",
        FieldAction::Type => "更改类型",
        FieldAction::RequireValue => "设为非空",
        FieldAction::AllowNull => "允许空值",
        FieldAction::SetDefault => "设置默认值",
        FieldAction::DropDefault => "移除默认值",
    }
}
fn hint(action: FieldAction) -> &'static str {
    match action {
        FieldAction::Rename => "保留字段内容。依赖此字段的查询可能需要同步更新。",
        FieldAction::Type => "更改类型可能导致转换失败或精度损失，请先确认现有数据。",
        FieldAction::RequireValue => "请先处理已有的 NULL 值，否则数据库可能拒绝变更。",
        FieldAction::AllowNull => "取消非空约束，允许新记录将此字段留空。",
        FieldAction::SetDefault => "仅影响后续写入。文本默认值使用单引号。",
        FieldAction::DropDefault => "后续写入时不再自动使用原有默认值。",
    }
}

impl Workspace {
    pub(super) fn can_edit_field(&self, kind: &DatabaseKind, col: &TableColumn) -> bool {
        !self.ddl_draft.drop_columns.contains(&col.name)
            && !self
                .ddl_draft
                .changes
                .iter()
                .any(|change| change.original_name() == col.name)
            && !FieldAction::choices(kind, col).is_empty()
    }

    pub(super) fn begin_field_edit(
        &mut self,
        name: &str,
        selected: Option<FieldAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = &self.active else {
            return;
        };
        let Some(col) = self
            .schema
            .lock()
            .as_ref()
            .and_then(|s| s.columns.iter().find(|c| c.name == name))
            .cloned()
        else {
            return;
        };
        if !self.can_edit_field(&conn.config.kind, &col) {
            return;
        }
        let choices = FieldAction::choices(&conn.config.kind, &col);
        let Some(action) = selected
            .filter(|a| choices.contains(a))
            .or_else(|| choices.first().copied())
        else {
            return;
        };
        let value = match action {
            FieldAction::Rename => col.name.clone(),
            FieldAction::Type => col.data_type.clone(),
            _ => String::new(),
        };
        self.ddl_field_edit = Some((name.to_owned(), action));
        let field = &self.fields.ddl_column;
        field.update(cx, |field, cx| {
            field.set_value(value, window, cx);
            field.select_all(window, cx);
        });
        if matches!(
            action,
            FieldAction::Rename | FieldAction::Type | FieldAction::SetDefault
        ) {
            window.focus(field.read(cx).presentation().focus_handle(), cx);
        } else if let Some(focus) = &self.workspace_focus {
            window.focus(focus, cx);
        }
        *self.notice.lock() = format!("正在修改字段 {name} · 尚未写入数据库");
        cx.notify();
    }

    pub(super) fn reset_field_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.ddl_flags = [false; 3];
        self.ddl_field_edit = None;
        for input in [&self.fields.ddl_column, &self.fields.ddl_default] {
            input.update(cx, |i, cx| i.set_value("", w, cx));
        }
        let input = &self.fields.ddl_column;
        w.focus(input.read(cx).presentation().focus_handle(), cx);
        cx.notify();
    }

    pub(super) fn change_field_form(
        &self,
        kind: &DatabaseKind,
        schema: &TableSchema,
        source: &str,
        action: FieldAction,
        stage: Button,
        cx: &Context<Self>,
    ) -> Div {
        let owner = cx.entity();
        let names = schema
            .columns
            .iter()
            .filter(|c| self.can_edit_field(kind, c))
            .map(|c| c.name.clone())
            .collect::<Vec<_>>();
        let current = source.to_string();
        let fields = Button::new("existing-field")
            .small()
            .h(px(32.))
            .max_w(px(183.))
            .dropdown_caret(true)
            .label(current.clone())
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.max_h(px(300.)).scrollable(true);
                for field in &names {
                    let name = field.clone();
                    menu = menu.item(
                        item(&owner, field.clone(), I::Columns2, move |s, w, cx| {
                            s.begin_field_edit(&name, None, w, cx)
                        })
                        .checked(field == &current),
                    );
                }
                menu
            });
        let owner = cx.entity();
        let existing = schema.columns.iter().find(|c| c.name == source);
        let actions = existing
            .map(|c| FieldAction::choices(kind, c))
            .unwrap_or_default();
        let source = source.to_string();
        let one_action = actions.len() <= 1;
        let operation = Button::new("change-field-action")
            .small()
            .h(px(32.))
            .dropdown_caret(true)
            .label(label(action))
            .dropdown_menu(move |mut menu, _, _| {
                for change in actions.iter().copied() {
                    let name = source.clone();
                    menu = menu.item(
                        item(&owner, label(change), I::Pencil, move |s, w, cx| {
                            s.begin_field_edit(&name, Some(change), w, cx)
                        })
                        .checked(change == action),
                    );
                }
                menu
            });
        let input_title = match action {
            FieldAction::Type => Some("目标数据类型"),
            FieldAction::Rename => Some("新字段名"),
            FieldAction::SetDefault => Some("新默认值"),
            _ => None,
        };
        column()
            .gap_2()
            .child(
                row()
                    .gap_2()
                    .items_end()
                    .child(
                        column()
                            .gap_1()
                            .w(px(183.))
                            .child(field_label("已有字段"))
                            .child(fields),
                    )
                    .child(
                        column()
                            .gap_1()
                            .w(px(137.))
                            .child(field_label("操作"))
                            .child(if one_action {
                                row()
                                    .h(px(32.))
                                    .px_2()
                                    .gap_2()
                                    .rounded_md()
                                    .bg(panel())
                                    .text_color(subtext())
                                    .child(glyph(I::Pencil, 14.))
                                    .child(label(action))
                                    .into_any_element()
                            } else {
                                operation.into_any_element()
                            }),
                    )
                    .when_some(input_title, |r, title| {
                        r.child(connections::field(title, &self.fields.ddl_column))
                    })
                    .when(input_title.is_none(), |r| r.child(div().flex_1()))
                    .child(stage)
                    .child(
                        icon_btn("cancel-field-edit", I::X, "返回新增字段")
                            .size(px(31.))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.reset_field_editor(w, cx);
                                *s.notice.lock() = "已返回新增字段".into();
                            })),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .h(px(28.))
                    .text_xs()
                    .text_color(muted())
                    .child(glyph(I::Info, 14.))
                    .child(hint(action)),
            )
    }
}
fn field_label(title: &'static str) -> Div {
    div()
        .text_size(px(12.))
        .font_medium()
        .text_color(subtext())
        .child(title)
}
