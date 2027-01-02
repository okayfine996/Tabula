use std::{collections::BTreeMap, ops::Range};

use super::*;
use crate::{
    db::{sql_splitter::statement_range, sql_tools::refactor::Query},
    i18n::{tf, tr},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Expand,
    Qualify,
    Rename,
    ExtractCte,
}

struct Prepared {
    query: Query,
    expanded: Result<String, String>,
    qualified: Result<String, String>,
    original: String,
    range: Range<usize>,
    alias_indices: Vec<usize>,
    renamed: Option<(usize, String, Result<String, String>)>,
}

pub(super) struct Refactor {
    editor: Option<Entity<EditorState>>,
    field: Entity<InputState>,
    ready: Option<Prepared>,
    mode: Mode,
    alias: usize,
    original: bool,
}
impl Refactor {
    pub(super) fn new(
        editor: Option<Entity<EditorState>>,
        w: &mut Window,
        cx: &mut Context<Studio>,
    ) -> Self {
        Self {
            editor,
            field: text_input(tr("输入新别名，不需要引号"), "", w, cx),
            ready: None,
            mode: Mode::Expand,
            alias: 0,
            original: false,
        }
    }
    fn output(&mut self, cx: &App) -> Result<String, String> {
        let prepared = self.ready.as_mut().ok_or(tr("暂无可重构的 SQL"))?;
        match self.mode {
            Mode::Expand => return prepared.expanded.clone(),
            Mode::Qualify => return prepared.qualified.clone(),
            Mode::ExtractCte => {
                let name = self.field.read(cx).value().to_string();
                if name.trim().is_empty() {
                    return Err(tr("请输入 CTE 名称").into());
                }
                return prepared
                    .query
                    .extract_to_cte(&name)
                    .map_err(|e| error_text(&e));
            }
            Mode::Rename => {}
        }
        let name = self.field.read(cx).value().to_string();
        if name.trim().is_empty() {
            return Err(tr("请输入新别名").into());
        }
        let index = *prepared
            .alias_indices
            .get(self.alias)
            .ok_or(tr("没有可修改的表别名"))?;
        if let Some((i, old, result)) = &prepared.renamed
            && *i == index
            && *old == name
        {
            return result.clone();
        }
        let result = prepared
            .query
            .rename(index, &name)
            .map_err(|e| error_text(&e));
        prepared.renamed = Some((index, name, result.clone()));
        result
    }
}

impl Studio {
    pub(super) fn init_refactor(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.refactor.ready = None;
        self.refactor.original = false;
        self.refactor
            .field
            .update(cx, |input, cx| input.set_value("", w, cx));
        let Some(editor) = &self.refactor.editor else {
            return;
        };
        let editor = editor.read(cx);
        let original = editor.value().to_string();
        if original.trim().is_empty() {
            return;
        }
        let selection = editor.selected_range();
        let cursor = editor.cursor();
        let db = self.source();
        let connected = self.scope.connected;
        self.run(
            tr("正在读取查询和字段"),
            move |cancel| async move {
                use anyhow::Context as _;
                let range = if selection.is_empty() {
                    statement_range(&original, cursor, Some(&db.kind))
                        .context(tr("请将光标放在一条 SELECT 语句上"))?
                } else {
                    selection
                };
                let sql = original.get(range.clone()).context(tr("选区已变化"))?;
                let query = Query::analyze(sql.into(), &db.kind)?;
                let alias_indices = query
                    .tables
                    .iter()
                    .enumerate()
                    .filter_map(|(i, t)| t.alias.is_some().then_some(i))
                    .collect::<Vec<_>>();
                let alias = alias_indices
                    .iter()
                    .position(|&i| query.tables[i].at(cursor.saturating_sub(range.start)))
                    .unwrap_or_default();
                let (expanded, qualified) = async {
                    let mut schemas = BTreeMap::new();
                    if connected && query.tables.len() <= 64 {
                        for (index, table) in query.tables.iter().enumerate() {
                            dbtools::check_cancel(&cancel)?;
                            if let Ok(name) = table.source(&db.kind, &db.namespace)
                                && let Ok(schema) = db.schema(&name).await
                            {
                                schemas.insert(index, schema);
                            }
                        }
                    }
                    let expanded = query.expand(&schemas).map_err(|e| error_text(&e));
                    let qualified = query.qualify_columns(&schemas).map_err(|e| error_text(&e));
                    Ok::<_, anyhow::Error>((expanded, qualified))
                }
                .await?;
                dbtools::check_cancel(&cancel)?;
                Ok((
                    Prepared {
                        query,
                        expanded,
                        qualified,
                        alias_indices,
                        original,
                        range,
                        renamed: None,
                    },
                    alias,
                ))
            },
            |s, (prepared, alias), _| {
                s.refactor.alias = alias;
                s.refactor.mode = if !s.scope.connected && prepared.alias_indices.is_empty() {
                    Mode::ExtractCte
                } else if s.scope.connected
                    && (prepared.expanded.is_ok() || prepared.alias_indices.is_empty())
                {
                    Mode::Expand
                } else {
                    Mode::Rename
                };
                s.refactor.ready = Some(prepared);
            },
            cx,
        );
    }

    fn replace_sql(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Ok(mut text) = self.refactor.output(cx) else {
            return;
        };
        let (Some(editor), Some(p)) = (&self.refactor.editor, &self.refactor.ready) else {
            return;
        };
        if editor.read(cx).value().as_str() != p.original {
            self.error = Some(tr("查询内容已变化，请重新读取语句").into());
            cx.notify();
            return;
        }
        let length = text.len();
        text.insert_str(0, &p.original[..p.range.start]);
        text.push_str(&p.original[p.range.end..]);
        let start = p.range.start;
        let editor = editor.clone();
        let original = p.original.clone();
        self.handoff(cx, move |ws, w, cx| {
            anyhow::ensure!(
                ws.input.as_ref() == Some(&editor) && editor.read(cx).value().as_str() == original,
                tr("活动查询已变化，请重新打开 SQL 重构")
            );
            ws.select_tab(ws.active_tab_index, w, cx);
            editor.update(cx, |state, cx| {
                state.replace_all(text, w, cx);
                state.set_selected_range(start..start + length, cx);
                w.focus(&state.presentation().focus_handle().clone(), cx);
            });
            ws.draft_changed(editor.entity_id(), cx);
            *ws.notice.lock() = tr("已替换选中语句，可撤销").into();
            Ok(())
        });
        cx.notify();
    }

    pub(super) fn refactor_body(
        &mut self,
        compact: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut root = column().flex_1().min_h_0().overflow_hidden();
        let output = self.refactor.output(cx);
        let Some(p) = self.refactor.ready.as_ref() else {
            root = root.child(blank(
                I::Braces,
                tr("重构当前查询"),
                tr("将光标放在 SELECT 语句上，或选中完整查询。可展开 * 和重命名表别名。"),
            ));
            return root.child(
                footer()
                    .child(footer_note(tr("重构只修改编辑器文本")))
                    .when(self.scope.connected && self.active.config.is_demo, |r| {
                        r.child(
                            tool("refactor-sample", I::FileCode, tr("打开示例查询"))
                                .disabled(self.busy.is_some())
                                .on_click(cx.listener(|s, _, w, cx| {
                                    s.to_editor(
                                        "SELECT o.*, c.name\nFROM orders AS o\nJOIN customers AS \
                                         c ON c.id = o.customer_id\nORDER BY o.id DESC;"
                                            .into(),
                                        false,
                                        w,
                                        cx,
                                    )
                                })),
                        )
                    })
                    .child(
                        tool("refactor-close", I::ArrowLeft, tr("返回编辑器"))
                            .disabled(self.busy.is_some())
                            .on_click(cx.listener(|s, _, _, cx| s.close(cx))),
                    ),
            );
        };
        let mut bar = wrapping_toolbar();
        for (i, (mode, label)) in [
            (Mode::Expand, tr("展开 *")),
            (Mode::Qualify, tr("限定字段")),
            (Mode::Rename, tr("重命名别名")),
            (Mode::ExtractCte, tr("提取 CTE")),
        ]
        .into_iter()
        .enumerate()
        {
            if !self.scope.connected && matches!(mode, Mode::Expand | Mode::Qualify) {
                continue;
            }
            bar = bar.child(
                choice_chip(("refactor-mode", i), self.refactor.mode == mode)
                    .child(label)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.refactor.original = false;
                        s.refactor.mode = mode;
                        cx.notify();
                    })),
            );
        }
        let before = self.refactor.original;
        bar = bar.child(div().flex_1()).child(
            switch("check-original", tr("查看原文"), before).on_click(cx.listener(
                |s, _, _, cx| {
                    s.refactor.original = !s.refactor.original;
                    cx.notify()
                },
            )),
        );
        root = root.child(bar);
        let q = &p.query;
        if self.refactor.mode == Mode::Rename && !p.alias_indices.is_empty() {
            let choices = p
                .alias_indices
                .iter()
                .map(|&i| {
                    let t = &q.tables[i];
                    format!("{} · {}", t.symbol(), t.name)
                })
                .collect::<Vec<_>>();
            let alias = self.refactor.alias;
            let table = &q.tables[p.alias_indices[alias]];
            // In a narrow pane the counts go below, so that the name has room to be typed.
            let (bar, name_width) = if self.narrow_pane() {
                (wrapping_toolbar(), 150.)
            } else {
                (toolbar(), 0.)
            };
            root = root.child(
                bar.child(choice(
                    "refactor-alias",
                    if compact { 168. } else { 240. },
                    choices[alias].clone(),
                    choices,
                    cx,
                    |s, i, _, cx| {
                        s.refactor.alias = i;
                        s.refactor.original = false;
                        cx.notify();
                    },
                ))
                .child(glyph(I::ArrowRight, 15.).text_color(muted()))
                .child(
                    div()
                        .min_w(px(name_width))
                        .flex_1()
                        .child(text_field(&self.refactor.field).aria_label(tr("新表别名"))),
                )
                .child(caption(tf!(
                    "1 处声明 · {} 处引用",
                    "1 declaration · {} references",
                    table.references.len()
                ))),
            );
        } else if self.refactor.mode == Mode::ExtractCte {
            root = root.child(
                toolbar()
                    .child(caption(tr("CTE 名称")))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(text_field(&self.refactor.field).aria_label(tr("CTE 名称"))),
                    )
                    .child(caption(tr("将当前查询封装为 WITH 子句"))),
            );
        } else if self.refactor.mode == Mode::Qualify {
            root = root.child(table_header().child(cell(
                0.,
                tf!(
                    "{} 张表 · 自动跳过多表重名字段",
                    "Tables: {} · columns that exist in several tables are skipped",
                    q.tables.len()
                ),
            )));
        } else if self.refactor.mode == Mode::Expand {
            root = root.child(table_header().child(cell(
                0.,
                tf!(
                    "{} 张表 · {} 处通配符 · 保留函数和表达式",
                    "Tables: {} · wildcards: {} · functions and expressions are kept",
                    q.tables.len(),
                    q.wildcard_count()
                ),
            )));
        }
        if let Err(message) = &output {
            root = root.child(
                div()
                    .px_4()
                    .py_2()
                    .text_color(warning())
                    .child(message.clone()),
            );
        }
        let code = if before {
            q.sql.clone()
        } else {
            output.clone().unwrap_or_else(|_| q.sql.clone())
        };
        let enabled = output.is_ok() && !before;
        let preview = self.sql_preview(&code, w, cx);
        root.child(preview).child(
            footer()
                .child(footer_note(if before {
                    tr("正在查看原文")
                } else {
                    tr("只修改编辑器文本，不执行查询")
                }))
                .child(
                    tool("refactor-copy", I::FileCode, tr("在新查询中打开"))
                        .disabled(!enabled)
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.to_editor(code.clone(), false, w, cx);
                        })),
                )
                .child(
                    action_btn("refactor-apply", I::Check, tr("替换原语句"))
                        .disabled(!enabled)
                        .on_click(cx.listener(|s, _, w, cx| s.replace_sql(w, cx))),
                ),
        )
    }
}
