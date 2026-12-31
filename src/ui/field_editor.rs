//! Form controls for an existing column. Both the row pencil and field
//! selector use the same capability list and validation as the SQL renderer.
use super::{ddl::Suggest, *};
use crate::{
    db::schema::TableColumn,
    i18n::{tf, tr},
    studio::assistant::fill,
};

fn label(action: FieldAction) -> &'static str {
    match action {
        FieldAction::Rename => tr("重命名"),
        FieldAction::Type => tr("更改类型"),
        FieldAction::RequireValue => tr("设为非空"),
        FieldAction::AllowNull => tr("允许空值"),
        FieldAction::SetDefault => tr("设置默认值"),
        FieldAction::DropDefault => tr("移除默认值"),
        FieldAction::Comment => tr("修改注释"),
    }
}
fn hint(action: FieldAction) -> &'static str {
    match action {
        FieldAction::Rename => tr("保留字段内容。依赖此字段的查询可能需要同步更新。"),
        FieldAction::Type => tr("更改类型可能导致转换失败或精度损失，请先确认现有数据。"),
        FieldAction::RequireValue => tr("请先处理已有的 NULL 值，否则数据库可能拒绝变更。"),
        FieldAction::AllowNull => tr("取消非空约束，允许新记录将此字段留空。"),
        FieldAction::SetDefault => tr("仅影响后续写入。文本默认值使用单引号。"),
        FieldAction::DropDefault => tr("后续写入时不再自动使用原有默认值。"),
        FieldAction::Comment => tr("只更改说明文字，不影响数据。留空则清除注释。"),
    }
}

/// What the input shows when a change of a column starts.
fn initial_value(action: FieldAction, column: &TableColumn) -> &str {
    match action {
        FieldAction::Rename => &column.name,
        FieldAction::Type => &column.data_type,
        FieldAction::Comment => column.comment.as_deref().unwrap_or_default(),
        FieldAction::RequireValue
        | FieldAction::AllowNull
        | FieldAction::SetDefault
        | FieldAction::DropDefault => "",
    }
}

/// Whether the form holds a change of the column that has not been staged.
fn differs(action: FieldAction, column: &TableColumn, value: &str) -> bool {
    match action {
        FieldAction::RequireValue | FieldAction::AllowNull | FieldAction::DropDefault => true,
        FieldAction::Rename
        | FieldAction::Type
        | FieldAction::Comment
        | FieldAction::SetDefault => value.trim() != initial_value(action, column).trim(),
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

    /// Fields without a comment that can still be changed in this draft.
    fn uncommented_fields(&self, kind: &DatabaseKind, schema: &TableSchema) -> Vec<String> {
        schema
            .columns
            .iter()
            .filter(|c| {
                c.comment.as_deref().is_none_or(str::is_empty)
                    && self.can_edit_field(kind, c)
                    && FieldAction::choices(kind, c).contains(&FieldAction::Comment)
            })
            .map(|c| c.name.clone())
            .collect()
    }

    pub(super) fn suggest_comments_button(
        &self,
        kind: &DatabaseKind,
        schema: Option<&TableSchema>,
        cx: &Context<Self>,
    ) -> Option<Button> {
        let count = self.uncommented_fields(kind, schema?).len();
        let service = self
            .settings_snapshot
            .ai
            .default_profile()
            .map(|profile| format!("{} · {}", profile.name, profile.host()))
            .unwrap_or_default();
        let (label, waiting) = match self.ddl_form.suggest {
            Suggest::Idle => (tr("用 AI 补充注释…").to_owned(), false),
            Suggest::Confirm => (
                tf!(
                    "发送 {count} 个字段的结构到 {service}",
                    "Send the structure of {count} columns to {service}"
                ),
                false,
            ),
            Suggest::Waiting { .. } => (tr("停止等待").to_owned(), true),
        };
        (count > 0 || waiting).then(|| {
            Button::new("suggest-comments")
                .xsmall()
                .ghost()
                .icon(glyph(
                    if waiting { I::CircleStop } else { I::Sparkles },
                    13.,
                ))
                .label(label)
                .tooltip(tr(
                    "只发送表名、字段名、类型和键，不发送数据。结果会先加入草稿"
                ))
                .on_click(cx.listener(|s, _, w, cx| s.suggest_comments(w, cx)))
        })
    }

    fn suggest_comments(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match self.ddl_form.suggest {
            Suggest::Idle => {
                if self.settings_snapshot.ai.profiles().is_empty() {
                    self.ai_preferences(ai_settings::Section::Providers, w, cx);
                    return;
                }
                self.ddl_form.suggest = Suggest::Confirm;
                cx.notify();
                return;
            }
            Suggest::Waiting { .. } => {
                self.ddl_form.suggest = Suggest::Idle;
                *self.notice.lock() = tr("已停止等待回复").into();
                cx.notify();
                return;
            }
            Suggest::Confirm => (),
        }
        let table = self.fields.ddl_table.read(cx).value();
        let schema = self
            .schema
            .lock()
            .clone()
            .filter(|s| s.name == table.as_str());
        let profile = self.settings_snapshot.ai.default_profile().cloned();
        let (Some(active), Some(schema), Some(profile)) = (&self.session.active, schema, profile)
        else {
            return;
        };
        let kind = active.config.kind.clone();
        let columns = self.uncommented_fields(&kind, &schema);
        let token = tokio_util::sync::CancellationToken::new();
        self.ddl_form.suggest = Suggest::Waiting {
            _cancel: token.clone().drop_guard(),
        };
        *self.notice.lock() = tr("正在等待模型回复…").into();
        cx.notify();
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let request = (kind.clone(), schema.clone(), token.clone());
            let result = runtime
                .run(async move {
                    let (kind, schema, token) = request;
                    fill::comments(&kind, &schema, &columns, &profile, &token).await
                })
                .await
                .and_then(|r| r);
            let _ = this.update(cx, |s, cx| {
                // Closing or reopening the designer drops the guard, which cancels the token.
                if token.is_cancelled() {
                    return;
                }
                let staged = result.map(|list| {
                    list.iter()
                        .filter(|(name, text)| {
                            s.ddl_draft
                                .stage_change(&kind, &schema, name, FieldAction::Comment, text)
                                .is_ok()
                        })
                        .count()
                });
                s.ddl_form.suggest = Suggest::Idle;
                *s.notice.lock() = match staged {
                    Ok(count) => tf!(
                        "已暂存 {count} 条注释，请核对后执行",
                        "{count} comments staged. Check them before you run"
                    ),
                    Err(error) => tf!(
                        "补充注释失败 · {error}",
                        "Could not add comments · {error}",
                        error = error_text(&error)
                    ),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Whether the column form holds something that is not in the draft.
    pub(super) fn has_unadded_field(&self, cx: &App) -> bool {
        let value = self.fields.ddl_column.read(cx).value();
        let Some((name, action)) = &self.ddl_field_edit else {
            return !value.trim().is_empty();
        };
        self.schema
            .lock()
            .iter()
            .flat_map(|schema| &schema.columns)
            .any(|column| &column.name == name && differs(*action, column, &value))
    }

    pub(super) fn begin_field_edit(
        &mut self,
        name: &str,
        selected: Option<FieldAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conn) = &self.session.active else {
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
        let value = initial_value(action, &col).to_owned();
        self.ddl_field_edit = Some((name.to_owned(), action));
        let field = &self.fields.ddl_column;
        field.update(cx, |field, cx| {
            field.set_value(value, window, cx);
            field.select_all(window, cx);
        });
        if matches!(
            action,
            FieldAction::Rename
                | FieldAction::Type
                | FieldAction::SetDefault
                | FieldAction::Comment
        ) {
            window.focus(field.read(cx).presentation().focus_handle(), cx);
        } else if let Some(focus) = &self.workspace_focus {
            window.focus(focus, cx);
        }
        *self.notice.lock() = tf!(
            "正在修改字段 {name} · 尚未写入数据库",
            "Modifying column {name} · not written to the database yet"
        );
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
                        option_item(&owner, field.clone(), move |s, w, cx| {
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
                        option_item(&owner, label(change), move |s, w, cx| {
                            s.begin_field_edit(&name, Some(change), w, cx)
                        })
                        .checked(change == action),
                    );
                }
                menu
            });
        let input_title = match action {
            FieldAction::Type => Some(tr("目标数据类型")),
            FieldAction::Rename => Some(tr("新字段名")),
            FieldAction::SetDefault => Some(tr("新默认值")),
            FieldAction::Comment => Some(tr("新注释")),
            FieldAction::RequireValue | FieldAction::AllowNull | FieldAction::DropDefault => None,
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
                            .child(field_label(tr("已有字段")))
                            .child(fields),
                    )
                    .child(
                        column()
                            .gap_1()
                            .w(px(137.))
                            .child(field_label(tr("操作")))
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
                        icon_btn("cancel-field-edit", I::X, tr("返回新增字段"))
                            .size(px(31.))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.reset_field_editor(w, cx);
                                *s.notice.lock() = tr("已返回新增字段").into();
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

#[cfg(test)]
mod tests {
    use super::{FieldAction, TableColumn, differs};

    #[test]
    fn test_should_only_count_a_changed_field_form_as_unadded() {
        let column = TableColumn {
            name: "name".into(),
            data_type: "TEXT".into(),
            nullable: true,
            default_value: None,
            primary_key: false,
            extra: String::new(),
            comment: None,
        };
        assert!(!differs(FieldAction::Rename, &column, "name"));
        assert!(differs(FieldAction::Rename, &column, "title"));
        assert!(!differs(FieldAction::Type, &column, " TEXT "));
        assert!(!differs(FieldAction::SetDefault, &column, ""));
        assert!(differs(FieldAction::RequireValue, &column, ""));
    }
}
