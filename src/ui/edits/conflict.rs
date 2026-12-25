//! Compare an old grid snapshot, the staged edit and a newly read server row.
//! Resolving a conflict always produces a new draft, never an immediate write.
use anyhow::{Result, ensure};

use super::*;
use crate::{
    db::{PageQueryRequest, schema::TableColumn},
    i18n::{tf, tr},
};

#[derive(Clone)]
struct Draft {
    row: usize,
    columns: Arc<Vec<String>>,
    original: GridRowSelection,
    edited: Option<Arc<Vec<DbValue>>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Choice {
    Local,
    Server,
}

pub(in crate::ui) struct Conflict {
    draft: Draft,
    server: Option<Arc<Vec<DbValue>>>,
    choices: BTreeMap<usize, Choice>,
    expanded: Option<usize>,
}

impl Draft {
    async fn fetch(
        &self,
        active: &Active,
        schema: &TableSchema,
    ) -> Result<Option<Arc<Vec<DbValue>>>> {
        let cfg = &active.config;
        let predicate =
            import::key_predicate(&cfg.kind, &self.columns, self.original.values(), schema)?;
        let current_schema = active
            .driver
            .describe_table(cfg.catalog_namespace(), &schema.name)
            .await?;
        ensure!(
            same_fields(&schema.columns, &current_schema.columns),
            tr("表结构已改变，无法自动合并。请保留草稿并重新载入表结构")
        );
        let result = active
            .driver
            .query_page(PageQueryRequest {
                table: schema.name.clone(),
                schema: cfg.schema.clone().filter(|s| !s.is_empty()),
                limit: 2,
                offset: 0,
                order_by: vec![],
                where_clause: Some(predicate),
            })
            .await?;
        ensure!(result.rows.len() <= 1, tr("主键匹配了多行，无法自动合并"));
        let Some(row) = result.rows.first() else {
            return Ok(None);
        };
        ensure!(
            result
                .columns
                .iter()
                .map(|c| &c.name)
                .eq(self.columns.iter())
                && row.len() == self.columns.len(),
            tr("结果字段已改变，请重新加载表格")
        );
        ensure!(
            row != self.original.values(),
            tr("未找到可合并的不同值，请核对数据库权限、字段类型和触发器")
        );
        Ok(Some(Arc::new(row.clone())))
    }
}

fn same_fields(a: &[TableColumn], b: &[TableColumn]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.name == y.name
                && x.data_type == y.data_type
                && x.primary_key == y.primary_key
                && x.nullable == y.nullable
                && x.extra == y.extra
        })
}

impl Conflict {
    fn overlap(&self, i: usize) -> bool {
        let original = &self.draft.original.values()[i];
        matches!((&self.draft.edited,&self.server),(Some(edit),Some(live))
           if edit[i]!=*original && live[i]!=*original && live[i]!=edit[i])
    }

    fn changed(&self, i: usize) -> bool {
        let original = &self.draft.original.values()[i];
        self.server.as_ref().is_none_or(|v| v[i] != *original)
            || self
                .draft
                .edited
                .as_ref()
                .is_some_and(|v| v[i] != *original)
    }

    fn pending(&self) -> usize {
        (0..self.draft.columns.len())
            .filter(|i| self.overlap(*i) && !self.choices.contains_key(i))
            .count()
    }

    fn merge(&self) -> Result<Option<Vec<DbValue>>> {
        let server = self
            .server
            .as_ref()
            .context(tr("该记录已被删除或主键已变化"))?;
        let Some(mine) = self.draft.edited.as_ref() else {
            return Ok(None);
        };
        ensure!(self.pending() == 0, tr("请为每个冲突字段选择要保留的值"));
        let mut result = server.as_ref().clone();
        for (i, field) in result.iter_mut().enumerate() {
            if mine[i] != self.draft.original.values()[i]
                && self.choices.get(&i) != Some(&Choice::Server)
            {
                *field = mine[i].clone();
            }
        }
        Ok(Some(result))
    }
}

impl Workspace {
    fn conflicting_draft(&self, index: usize) -> Option<Draft> {
        if let Some((row, edit)) = self.staged_row_edits.iter().nth(index) {
            return Some(Draft {
                row: *row,
                columns: edit.columns.clone(),
                original: edit.original.clone(),
                edited: Some(edit.updated.clone()),
            });
        }
        let (row, (columns, original)) = self
            .staged_row_deletions
            .iter()
            .nth(index.checked_sub(self.staged_row_edits.len())?)?;
        Some(Draft {
            row: *row,
            columns: columns.clone(),
            original: original.clone(),
            edited: None,
        })
    }

    pub(super) fn read_conflict(&mut self, index: usize, cx: &mut Context<Self>) {
        let (Some(active), Some(draft), Some(schema)) = (
            self.session.active.clone(),
            self.conflicting_draft(index),
            self.schema.lock().clone(),
        ) else {
            return;
        };
        let tab = self.query_tabs[self.active_tab_index].state.entity_id();
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let request = draft.clone();
        self.is_importing = true;
        *self.notice.lock() = tf!(
            "已回滚整批修改，正在核对第 {} 行…",
            "The whole batch was rolled back. Checking row {}…",
            draft.row + 1
        );
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move { request.fetch(&active, &schema).await })
                .await
                .and_then(|x| x);
            let _ = this.update(cx, |s, cx| {
                s.is_importing = false;
                if s.grid_sql_preview.is_none()
                    || s.session
                        .active
                        .as_ref()
                        .is_none_or(|a| !Arc::ptr_eq(&a.driver, &driver))
                    || s.query_tabs
                        .get(s.active_tab_index)
                        .is_none_or(|t| t.state.entity_id() != tab)
                    || !s.grid_query
                {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(server) => {
                        *s.notice.lock() = tr("已回滚整批修改，请核对冲突行").into();
                        s.grid_conflict = Some(Conflict {
                            draft,
                            server,
                            choices: BTreeMap::new(),
                            expanded: None,
                        });
                    }
                    Err(e) => {
                        *s.notice.lock() = tf!(
                            "整批已回滚，已保留草稿 · {e}",
                            "The whole batch was rolled back and the draft was kept · {e}",
                            e = error_text(&e)
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn resolve_grid_conflict(&mut self, keep: bool, cx: &mut Context<Self>) {
        if self.is_importing || self.session.is_running || self.grid_is_read_only() {
            return;
        }
        let Some(conflict) = &self.grid_conflict else {
            return;
        };
        let edited = if keep {
            match conflict.merge() {
                Ok(values) => values,
                Err(e) => {
                    *self.notice.lock() = e.to_string();
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        let draft = &conflict.draft;
        let row = draft.row;
        let same = if let Some(local) = &draft.edited {
            self.staged_row_edits.get(&row).is_some_and(|e| {
                e.updated == *local
                    && e.original.values() == draft.original.values()
                    && e.columns == draft.columns
            })
        } else {
            self.staged_row_deletions
                .get(&row)
                .is_some_and(|(c, v)| *c == draft.columns && v.values() == draft.original.values())
        };
        if !same {
            return;
        }
        self.staged_row_edits.remove(&row);
        self.staged_row_deletions.remove(&row);
        if let Some(server) = &conflict.server {
            let mut results = self.results.lock();
            if let Some(local_row) = row.checked_sub(self.page_offset as usize)
                && let Some(result) = results.get_mut(self.selected_result)
                && let Some(data) = Arc::make_mut(&mut result.rows).get_mut(local_row)
            {
                *data = server.as_ref().clone();
            }
            if keep {
                let original = GridRowSelection::Owned(server.clone());
                if let Some(merged) = edited {
                    if merged != **server {
                        self.staged_row_edits.insert(
                            row,
                            StagedRowEdit {
                                original,
                                columns: draft.columns.clone(),
                                updated: Arc::new(merged),
                            },
                        );
                    }
                } else {
                    self.staged_row_deletions
                        .insert(row, (draft.columns.clone(), original));
                }
            }
        }
        // Undo snapshots refer to the old page; restoring them would bring
        // stale originals back. Other staged records remain intact.
        self.query_tabs[self.active_tab_index].edit_history.clear();
        self.clear_cell_selection();
        self.grid_conflict = None;
        self.grid_sql_preview = None;
        if self.has_grid_drafts() {
            self.preview_grid_changes(cx);
        } else {
            self.apply_filter(cx);
        }
        cx.notify();
    }

    pub(in crate::ui) fn grid_conflict_dialog(
        &self,
        conflict: &Conflict,
        h: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let row_number = conflict.draft.row + 1;
        let table = self.selected_table.lock().clone().unwrap_or_default();
        let pending = conflict.pending();
        let deleted = conflict.server.is_none();
        let removing = conflict.draft.edited.is_none();
        let description = if deleted {
            tr("数据库里已找不到原主键。记录可能已删除，或主键已被修改。")
        } else if removing {
            tr("这条记录在你标记删除后被改动。请核对数据库现值，再决定是否保留删除操作。")
        } else if pending > 0 {
            tr("双方修改了同一字段。请选择要保留的值，其余字段会自动合并。")
        } else {
            tr("已合并未冲突的字段。下一步可核对新的 SQL，再决定是否提交。")
        };
        let mut body = column();
        for (i, name) in conflict.draft.columns.iter().enumerate() {
            if !conflict.changed(i) {
                continue;
            }
            let expanded = conflict.expanded == Some(i);
            let overlap = conflict.overlap(i);
            let choice = conflict.choices.get(&i).copied();
            let base = &conflict.draft.original.values()[i];
            let local = conflict.draft.edited.as_ref().map(|v| &v[i]);
            let remote = conflict.server.as_ref().map(|v| &v[i]);
            let preview = |column: Option<&DbValue>, fallback: &str, side: &'static str| {
                let text = match column {
                    Some(v) if expanded => match v {
                        DbValue::Bytes(data) if data.len() > 4096 => format!(
                            "{}… ({} B)",
                            crate::db::value::hex_bytes(&data[..4096]),
                            data.len()
                        ),
                        DbValue::Json(s) | DbValue::Text(s) | DbValue::DateTime(s)
                            if s.len() > 16384 =>
                        {
                            format!("{}… ({} B)", &s[..s.floor_char_boundary(16384)], s.len())
                        }
                        _ => v.display(),
                    },
                    Some(v) => grid_cell_label(v),
                    None => fallback.to_owned(),
                };
                div()
                    .id((side, i))
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .font_family(mono_font())
                    .when(!expanded, |v| v.truncate())
                    .when(expanded, |v| {
                        v.whitespace_normal().max_h(px(110.)).overflow_y_scroll()
                    })
                    .text_color(if matches!(column, None | Some(DbValue::Null)) {
                        muted()
                    } else {
                        ink()
                    })
                    .child(if text.is_empty() {
                        "''".to_string()
                    } else {
                        text
                    })
            };
            let mut item = column()
                .flex_shrink_0()
                .px_3()
                .py_2()
                .gap_1()
                .border_b_1()
                .border_color(hairline())
                .child(
                    row()
                        .gap_3()
                        .child(
                            chip(("conflict-field", i))
                                .px_0()
                                .w(px(123.))
                                .child(
                                    glyph(
                                        if expanded {
                                            I::ChevronDown
                                        } else {
                                            I::ChevronRight
                                        },
                                        13.,
                                    )
                                    .text_color(muted()),
                                )
                                .child(div().flex_1().truncate().child(name.clone()))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if let Some(d) = s.grid_conflict.as_mut() {
                                        d.expanded = (!expanded).then_some(i);
                                        cx.notify()
                                    }
                                })),
                        )
                        .child(preview(Some(base), "", "conf-base"))
                        .child(preview(remote, tr("已不存在"), "conf-remote"))
                        .child(preview(local, tr("准备删除"), "conf-local")),
                );
            if overlap {
                let mut controls = row()
                    .pl(px(135.))
                    .gap_2()
                    .child(dot(if choice.is_some() { good() } else { warning() }))
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted())
                            .child(if choice.is_some() {
                                tr("已选择")
                            } else {
                                tr("需要选择")
                            }),
                    )
                    .child(div().flex_1());
                for (side, id, label) in [
                    (Choice::Server, "server-version", tr("保留数据库现值")),
                    (Choice::Local, "local-version", tr("保留暂存值")),
                ] {
                    controls = controls.child(
                        choice_chip((id, i), choice == Some(side))
                            .h(px(26.))
                            .border_1()
                            .border_color(if choice == Some(side) {
                                accent()
                            } else {
                                line()
                            })
                            .text_size(px(12.))
                            .when(choice == Some(side), |r| r.child(glyph(I::Check, 13.)))
                            .child(label)
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if let Some(d) = s.grid_conflict.as_mut() {
                                    d.choices.insert(i, side);
                                    cx.notify()
                                }
                            })),
                    );
                }
                item = item.child(controls);
            } else if !deleted && !removing {
                let note = if remote == local {
                    tr("双方已一致")
                } else if local == Some(base) {
                    tr("保留数据库现值")
                } else {
                    tr("保留暂存值")
                };
                item = item.child(
                    div()
                        .pl(px(135.))
                        .text_xs()
                        .text_color(accent())
                        .child(note),
                );
            }
            body = body.child(item);
        }
        column()
            .w(px(762.))
            .child(self.modal_header(I::GitCompare, tr("记录已变化"), cx))
            .child(
                column()
                    .p_4()
                    .gap_3()
                    .child(
                        row()
                            .gap_2()
                            .child(glyph(I::Table2, 15.).text_color(accent()))
                            .child(div().font_medium().flex_1().truncate().child(tf!(
                                "{table}  /  第 {row_number} 行",
                                "{table}  /  row {row_number}"
                            )))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(warning())
                                    .child(tr("本批事务已回滚 · 草稿已保留")),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(subtext())
                            .child(description),
                    )
                    .child(
                        column()
                            .rounded_md()
                            .border_1()
                            .border_color(line())
                            .overflow_hidden()
                            .child(
                                row()
                                    .gap_3()
                                    .px_3()
                                    .h(px(32.))
                                    .bg(panel())
                                    .text_color(muted())
                                    .text_xs()
                                    .child(div().w(px(123.)).child(tr("字段")))
                                    .child(div().flex_1().child(tr("原值")))
                                    .child(div().flex_1().child(tr("数据库现值")))
                                    .child(div().flex_1().child(tr("暂存值"))),
                            )
                            .child(
                                div()
                                    .max_h(px((h - 318.).clamp(130., 438.)))
                                    .overflow_y_scrollbar()
                                    .child(body),
                            ),
                    )
                    .child(div().text_xs().text_color(muted()).child(tr(
                        "点击字段名查看详情。处理此行后会重置本页撤销记录，其他草稿不受影响。",
                    )))
                    .child(
                        row()
                            .gap_2()
                            .child(
                                tool("discard-this-draft", I::Undo2, tr("放弃本行修改")).on_click(
                                    cx.listener(|s, _, _, cx| s.resolve_grid_conflict(false, cx)),
                                ),
                            )
                            .child(div().flex_1())
                            .child(
                                Button::new("back-to-staged")
                                    .ghost()
                                    .small()
                                    .label(tr("返回编辑"))
                                    .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                            )
                            .when(!deleted, |r| {
                                r.child(
                                    action_btn(
                                        "resolve-current-draft",
                                        I::FileCode,
                                        if removing {
                                            tr("保留删除并预览")
                                        } else {
                                            tr("合并并预览")
                                        },
                                    )
                                    .disabled(pending != 0)
                                    .on_click(
                                        cx.listener(|s, _, _, cx| {
                                            s.resolve_grid_conflict(true, cx)
                                        }),
                                    ),
                                )
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{Choice, Conflict, DbValue, Draft, GridRowSelection};
    fn row(values: [i64; 4]) -> Arc<Vec<DbValue>> {
        Arc::new(values.into_iter().map(DbValue::Int).collect())
    }
    fn conflict() -> Conflict {
        Conflict {
            draft: Draft {
                row: 5,
                columns: Arc::new(
                    ["id", "a", "b", "c"]
                        .into_iter()
                        .map(String::from)
                        .collect(),
                ),
                original: GridRowSelection::Owned(row([1, 2, 3, 4])),
                edited: Some(row([1, 22, 3, 44])),
            },
            server: Some(row([1, 2, 33, 444])),
            choices: Default::default(),
            expanded: None,
        }
    }
    #[test]
    fn disjoint_edits_merge_and_conflicting_fields_need_explicit_choices() {
        let mut c = conflict();
        assert_eq!(c.pending(), 1);
        assert!(c.merge().is_err());
        c.choices.insert(3, Choice::Server);
        assert_eq!(c.merge().unwrap().unwrap(), *row([1, 22, 33, 444]));
        c.choices.insert(3, Choice::Local);
        assert_eq!(c.merge().unwrap().unwrap(), *row([1, 22, 33, 44]));
        c.choices.clear();
        c.server = Some(row([1, 2, 33, 44]));
        assert_eq!(c.pending(), 0);
        assert_eq!(c.merge().unwrap().unwrap(), *row([1, 22, 33, 44]));
    }
    #[test]
    fn missing_records_and_deletes_are_never_recreated() {
        let mut c = conflict();
        c.draft.edited = None;
        assert_eq!(c.merge().unwrap(), None);
        c.server = None;
        assert!(c.merge().is_err());
        c.draft.edited = Some(row([1, 2, 3, 4]));
        assert!(c.merge().is_err());
    }
}
