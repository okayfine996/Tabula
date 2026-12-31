use std::num::NonZeroUsize;

use gpui_kit::component::tooltip::Tooltip;

use super::*;
use crate::i18n::{count_text, reads_as_failure, rows_text, tf, tr};

#[derive(Clone, Copy)]
pub(super) enum DataFileAction {
    Import,
    Create,
    Restore,
}

pub(super) const OPERATORS: [&str; 13] = [
    "=",
    "!=",
    ">",
    "<",
    ">=",
    "<=",
    "LIKE",
    "NOT LIKE",
    "IN",
    "NOT IN",
    "BETWEEN",
    "IS NULL",
    "IS NOT NULL",
];

/// What to write in the value of a condition, by the position of its operator in [`OPERATORS`].
fn condition_hint(operator: usize, incomplete: bool) -> Option<&'static str> {
    match (OPERATORS.get(operator).copied()?, incomplete) {
        ("LIKE" | "NOT LIKE", false) => Some(tr("匹配任意位置")),
        ("IN" | "NOT IN", false) => Some(tr("用逗号分隔多个值")),
        ("BETWEEN", false) => Some(tr("最小值, 最大值")),
        ("BETWEEN", true) => Some(tr("请填写最小值和最大值，用逗号分隔")),
        (_, true) => Some(tr("请填写筛选值")),
        (_, false) => None,
    }
}

const MAX_STATS_CELLS: usize = 50_000;
/// The two selection commands move into the table menu below this width.
const COMPACT_GRID_WIDTH: f32 = 270.;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct SelectionStats {
    pub rows: usize,
    pub cols: usize,
    pub cells: usize,
    pub non_null: usize,
    pub distinct: usize,
    pub numeric_count: usize,
    pub sum: f64,
    pub min: f64,
    pub max: f64,
    pub truncated: bool,
}

impl SelectionStats {
    pub(super) fn from_rows(rows: &[Vec<DbValue>]) -> Option<Self> {
        let row_count = rows.len();
        let col_count = rows.first().map_or(0, Vec::len);
        if row_count == 0 || col_count == 0 {
            return None;
        }
        let mut cells = 0usize;
        let mut non_null = 0usize;
        let mut distinct = BTreeSet::new();
        let mut numeric_count = 0usize;
        let mut sum = 0.0_f64;
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        let mut truncated = false;
        'outer: for row in rows {
            for val in row {
                if cells >= MAX_STATS_CELLS {
                    truncated = true;
                    break 'outer;
                }
                cells += 1;
                if !matches!(val, DbValue::Null) {
                    non_null += 1;
                    distinct.insert(val.display());
                    if let Some(n) = crate::studio::number(val) {
                        numeric_count += 1;
                        sum += n;
                        min = min.min(n);
                        max = max.max(n);
                    }
                }
            }
        }
        Some(Self {
            rows: row_count,
            cols: col_count,
            cells,
            non_null,
            distinct: distinct.len(),
            numeric_count,
            sum,
            min,
            max,
            truncated,
        })
    }

    pub(super) fn avg(&self) -> Option<f64> {
        NonZeroUsize::new(self.numeric_count).map(|count| self.sum / count.get() as f64)
    }

    pub(super) fn format_summary(&self) -> String {
        let mut parts = vec![tf!("已选 {}×{}", "{}×{} selected", self.rows, self.cols)];
        // The sum and the average come first: a narrow window cuts the end off.
        if let Some(avg) = self.avg() {
            parts.push(tf!("和 {}", "Sum {}", crate::studio::decimal(self.sum)));
            parts.push(tf!("均值 {}", "Average {}", crate::studio::decimal(avg)));
            parts.push(tf!("最小 {}", "Min {}", crate::studio::decimal(self.min)));
            parts.push(tf!("最大 {}", "Max {}", crate::studio::decimal(self.max)));
        }
        parts.push(tf!("非空 {}", "Non-null {}", self.non_null));
        parts.push(tf!("去重 {}", "Distinct {}", self.distinct));
        if self.truncated {
            parts.push(tf!(
                "仅统计前 {} 格",
                "Only the first {} cells counted",
                count_text(MAX_STATS_CELLS)
            ));
        }
        parts.join(" · ")
    }
}

impl Workspace {
    pub(super) fn pick_data_file(&self, action: DataFileAction, cx: &mut Context<Self>) {
        if self.editor_transaction().is_open() {
            self.warn_about_transaction(cx);
            return;
        }
        let Some(active) = self.session.active.as_ref() else {
            return;
        };
        let config = active.config.clone();
        let table = self.selected_table.lock().clone();
        let prompt = match action {
            DataFileAction::Import => tr("导入到当前表"),
            DataFileAction::Create => tr("从文件推断表结构"),
            DataFileAction::Restore => tr("选择 SQL 文件"),
        };
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(prompt.into()),
        });
        cx.spawn(async move |this, cx| {
            let chosen = picker.await;
            let _ = this.update(cx, |s, cx| {
                let path = match chosen {
                    Ok(Ok(Some(paths))) => paths.into_iter().next(),
                    Ok(Err(e)) => {
                        *s.notice.lock() = tf!("无法打开文件 · {e}", "Cannot open the file · {e}");
                        cx.notify();
                        None
                    }
                    _ => None,
                };
                let Some(path) = path else {
                    return;
                };
                if !s.session.active.as_ref().is_some_and(|a| {
                    a.config.id == config.id
                        && a.config.schema == config.schema
                        && a.config.database == config.database
                        && !a.config.read_only
                }) || (matches!(action, DataFileAction::Import)
                    && (table != *s.selected_table.lock() || !s.is_grid_tab()))
                {
                    *s.notice.lock() = tr("目标已改变或处于只读状态，请重新选择").into();
                    cx.notify();
                    return;
                }
                match action {
                    DataFileAction::Import => s.load_import_preview(path, cx),
                    DataFileAction::Create => s.create_import_table(path, cx),
                    DataFileAction::Restore => s.restore_sql_file(path, cx),
                }
            });
        })
        .detach();
    }

    pub(super) fn grid_locked(&self) -> bool {
        self.session.is_running
            || self.is_importing
            || self.session.export_cancel.is_some()
            || self.editing_cell.is_some()
            || self.has_grid_drafts()
    }

    pub(super) fn database_file_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let owner = cx.entity();
        let ready = !self.grid_locked();
        let writable = ready
            && !self.editor_transaction().is_open()
            && self
                .session
                .active
                .as_ref()
                .is_some_and(|a| !a.config.read_only);
        let create = writable
            && self
                .session
                .active
                .as_ref()
                .is_some_and(|a| a.driver.supports_transactions());
        icon_btn(
            "database-files",
            I::Ellipsis,
            tr("从文件创建表、备份与恢复"),
        )
        .dropdown_menu(move |m, _, _| {
            let m = m.min_w(px(206.)).max_h(px(350.)).scrollable(true).item(
                item(
                    &owner,
                    tr("从文件创建表…"),
                    I::FileUp,
                    |s, _, cx| s.pick_data_file(DataFileAction::Create, cx),
                )
                .disabled(!create),
            );
            Self::backup_commands(m, &owner, ready, writable)
        })
    }

    fn backup_commands(
        mut menu: PopupMenu,
        owner: &Entity<Self>,
        ready: bool,
        writable: bool,
    ) -> PopupMenu {
        menu = menu.separator().label(tr("数据库备份"));
        for (name, mode) in [
            (tr("结构和数据…"), export::SqlDumpMode::StructureAndData),
            (tr("仅结构…"), export::SqlDumpMode::StructureOnly),
            (tr("仅数据…"), export::SqlDumpMode::DataOnly),
        ] {
            menu = menu.item(
                item(owner, name, I::DatabaseBackup, move |s, _, cx| {
                    s.sql_dump_mode = mode;
                    s.export_database_dump(cx);
                })
                .disabled(!ready),
            );
        }
        menu.separator().item(
            item(
                owner,
                tr("运行 SQL 文件…"),
                I::FilePlay,
                |s, _, cx| s.pick_data_file(DataFileAction::Restore, cx),
            )
            .disabled(!writable),
        )
    }

    /// Whether the bar of the grid has room for the import command.
    fn import_in_bar(&self, width: f32) -> bool {
        width > 765. && !self.grid_is_read_only()
    }

    fn grid_menu(
        &self,
        width: f32,
        can_edit_row: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let owner = cx.entity();
        let ready = !self.grid_locked();
        let read_only = self.grid_is_read_only();
        let writable = ready && !read_only;
        let row_actions = width < COMPACT_GRID_WIDTH && !read_only;
        let import_in_bar = self.import_in_bar(width);
        let relational = self
            .session
            .active
            .as_ref()
            .is_some_and(|a| a.config.kind.is_sql());
        let can_write_db = relational
            && ready
            && !self.editor_transaction().is_open()
            && self
                .session
                .active
                .as_ref()
                .is_some_and(|a| !a.config.read_only);
        let create = can_write_db
            && self
                .session
                .active
                .as_ref()
                .is_some_and(|a| a.driver.supports_transactions());
        let table = self.selected_table.lock().clone().unwrap_or_default();
        let view = self.selected_table_is_view;
        let hint = if row_actions {
            tr("行操作与表管理")
        } else {
            tr("整表导出、备份与管理")
        };
        icon_btn("grid-more", I::Ellipsis, hint).dropdown_menu_with_anchor(
            Anchor::TopRight,
            move |mut m, w, cx| {
                if row_actions {
                    m = m
                        .item(
                            item(&owner, tr("复制为新行"), I::CopyPlus, |s, w, cx| {
                                s.duplicate_grid_row(w, cx)
                            })
                            .disabled(!can_edit_row),
                        )
                        .item(
                            item(&owner, tr("标记删除行"), I::Trash, |s, _, cx| {
                                s.stage_grid_row_delete(cx)
                            })
                            .disabled(!can_edit_row),
                        )
                        .separator();
                }
                if !relational
                    && let Some(kind) = owner
                        .read(cx)
                        .session
                        .active
                        .as_ref()
                        .map(|a| a.config.kind.clone())
                {
                    return Self::nosql_menu(m.min_w(px(200.)), &owner, &kind, &table, view, cx);
                }
                m = tall_menu(m, 125., w)
                    .min_w(px(200.))
                    .when(!import_in_bar, |m| {
                        m.item(
                            item(
                                &owner,
                                tr("从文件导入数据…"),
                                I::FileUp,
                                |s, _, cx| s.pick_data_file(DataFileAction::Import, cx),
                            )
                            .disabled(!writable),
                        )
                    })
                    .item(
                        item(
                            &owner,
                            tr("从文件创建表…"),
                            I::Table2,
                            |s, _, cx| s.pick_data_file(DataFileAction::Create, cx),
                        )
                        .disabled(!create),
                    )
                    .separator()
                    .submenu_with_icon(
                        Some(glyph(I::Download, 15.)),
                        if view {
                            tr("导出视图数据")
                        } else {
                            tr("导出整表")
                        },
                        w,
                        cx,
                        {
                            let owner = owner.clone();
                            let table = table.clone();
                            move |menu, _, cx| Self::table_export_options(&owner, &table, menu, cx)
                        },
                    );
                if relational {
                    m = Self::backup_commands(m, &owner, ready, can_write_db);
                }
                if writable && !view {
                    m = m
                        .separator()
                        .item(
                            item(&owner, tr("清空表…"), I::Eraser, |s, _, cx| {
                                s.execute_table_action(false, cx)
                            })
                            .danger(),
                        )
                        .item(
                            item(&owner, tr("删除表…"), I::Trash, |s, _, cx| {
                                s.execute_table_action(true, cx)
                            })
                            .danger(),
                        );
                }
                m
            },
        )
    }

    fn grid_actions(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let read_only = self.grid_is_read_only();
        let busy =
            self.session.is_running || self.is_importing || self.session.export_cancel.is_some();
        let locked = self.grid_locked();
        let editing = self.editing_cell.is_some();
        let editable = self.grid_query && !read_only && !busy && !editing;
        let can_edit_row = editable && self.selected_cell.is_some();
        let compact = width < COMPACT_GRID_WIDTH;
        let table = self.selected_table.lock().clone().unwrap_or_default();
        let view = self.selected_table_is_view;
        let structure = if width > 560. {
            tool("show-structure", I::TableProperties, tr("结构"))
        } else {
            icon_btn("show-structure", I::TableProperties, tr("查看结构"))
        };
        let insert = if width > 600. {
            tool("insert-row", I::Plus, tr("新增行"))
        } else {
            icon_btn("insert-row", I::Plus, tr("新增行"))
        };
        let files = self.grid_menu(width, can_edit_row, cx);
        row()
            .h(DOCUMENT_TOOLBAR_HEIGHT)
            .flex_shrink_0()
            .map(|r| {
                if compact {
                    r.px_1().gap_0p5()
                } else {
                    r.px_2().gap_1()
                }
            })
            .border_b_1()
            .border_color(hairline())
            .overflow_hidden()
            .child(
                icon_btn("refresh-table", I::RefreshCw, tr("重新加载当前页"))
                    .loading(self.session.is_running)
                    .disabled(locked)
                    .on_click(cx.listener(|s, _, _, cx| s.apply_filter(cx))),
            )
            .child(structure.disabled(locked).on_click(
                cx.listener(move |s, _, w, cx| s.open_structure_tab(&table, view, w, cx)),
            ))
            .when(!compact, |r| r.child(separator()))
            .when(read_only, |r| {
                let label = if view {
                    tr("只读视图")
                } else {
                    tr("只读")
                };
                r.child(
                    row()
                        .id("grid-read-only")
                        .gap_1()
                        .text_color(muted())
                        .text_xs()
                        .child(glyph(I::LockKeyhole, 14.))
                        .when(!compact, |r| r.child(label))
                        .tooltip(move |w, cx| Tooltip::new(label).build(w, cx)),
                )
            })
            .when(!read_only, |r| {
                r.child(
                    insert
                        .disabled(!editable)
                        .on_click(cx.listener(|s, _, w, cx| s.add_grid_row(w, cx))),
                )
            })
            .when(!read_only && !compact, |r| {
                r.child(
                    icon_btn("duplicate-row", I::CopyPlus, tr("复制为新行"))
                        .disabled(!can_edit_row)
                        .on_click(cx.listener(|s, _, w, cx| s.duplicate_grid_row(w, cx))),
                )
                .child(
                    icon_btn("delete-row", I::Trash, tr("标记删除行"))
                        .disabled(!can_edit_row)
                        .on_click(cx.listener(|s, _, _, cx| s.stage_grid_row_delete(cx))),
                )
            })
            .child(div().flex_1())
            .when(self.import_in_bar(width), |r| {
                r.child(
                    tool("import-file", I::Upload, tr("导入"))
                        .disabled(locked)
                        .on_click(
                            cx.listener(|s, _, _, cx| s.pick_data_file(DataFileAction::Import, cx)),
                        ),
                )
                .child(separator())
            })
            .child(self.result_tools(&self.query_tabs[self.active_tab_index], width, cx))
            .child(files)
    }

    pub(super) fn grid_kind(&self) -> DatabaseKind {
        self.session
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or_default()
    }

    fn filter_bar(
        &self,
        language: &'static str,
        sql: bool,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let stacked = width < 380.;
        let locked = self.grid_locked();
        let input = text_field(&self.fields.filter)
            .disabled(locked)
            .aria_label(tf!("{language} 条件", "{language} filter"))
            .prefix(
                div()
                    .font_family(mono_font())
                    .text_size(rems(0.75))
                    .text_color(muted())
                    .child(language),
            );
        let apply = if width < 224. {
            icon_btn("run-filter", I::Funnel, tr("筛选"))
        } else {
            Button::new("run-filter")
                .small()
                .h(rems(1.875))
                .text_size(rems(0.8125))
                .icon(glyph(I::Funnel, 14.))
                .label(tr("筛选"))
        };
        let actions = row()
            .flex_shrink_0()
            .gap_1()
            .when(self.has_grid_filters(cx), |r| {
                r.child(
                    icon_btn("clear-grid-filter", I::X, tr("清空全部筛选条件"))
                        .disabled(locked)
                        .on_click(cx.listener(|s, _, w, cx| s.clear_grid_filters(w, cx))),
                )
            })
            .child(apply.disabled(locked).on_click(cx.listener(|s, _, _, cx| {
                s.page_offset = 0;
                s.apply_filter(cx);
            })))
            .when(sql, |r| {
                let button = compact_tool(
                    "toggle-filter",
                    I::ListFilter,
                    tr("条件筛选"),
                    width <= 555.,
                );
                r.child(
                    switched(button, self.grid_conditions_open)
                        .on_click(cx.listener(|s, _, w, cx| s.toggle_conditions(w, cx))),
                )
            })
            .when(sql && self.offers_ai(), |r| {
                r.child(
                    icon_btn("filter-with-ai", I::Sparkles, tr("用 AI 编写条件"))
                        .disabled(locked)
                        .on_click(cx.listener(|s, _, w, cx| s.filter_with_ai(w, cx))),
                )
            })
            .when(stacked, |r| r.child(div().flex_1()))
            .child(self.saved_filter_menu(cx));
        if stacked {
            column().gap_1().child(input).child(actions)
        } else {
            row()
                .gap_2()
                .child(div().min_w_0().flex_1().child(input))
                .child(actions)
        }
    }

    fn condition_fields(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let stacked = width < 440.;
        let locked = self.grid_locked();
        let fields = self
            .results
            .lock()
            .get(self.selected_result)
            .map(|result| {
                result
                    .columns
                    .iter()
                    .map(|c| c.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let field = self
            .condition_column
            .as_ref()
            .filter(|n| fields.contains(n))
            .or(fields.first())
            .cloned()
            .unwrap_or_else(|| tr("选择字段").into());
        let owner = cx.entity();
        let op_owner = owner.clone();
        let op = self.condition_operator % OPERATORS.len();
        let picker_width = (width - 20.).max(0.) * 0.5;
        let field_picker = Button::new("filter-column")
            .small()
            .max_w(px(if stacked {
                picker_width
            } else {
                (width * 0.27).clamp(106., 230.)
            }))
            .tooltip(field.clone())
            .disabled(locked)
            .label(field.clone())
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for name in &fields {
                    let name = name.clone();
                    let checked = name == field;
                    menu = menu.item(
                        option_item(&owner, name.clone(), move |s, _, cx| {
                            s.condition_column = Some(name.clone());
                            cx.notify();
                        })
                        .checked(checked),
                    );
                }
                menu
            });
        let op_picker = Button::new("filter-operator")
            .small()
            .label(OPERATORS[op])
            .tooltip(OPERATORS[op])
            .disabled(locked)
            .when(stacked, |b| b.max_w(px(picker_width)))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for (ix, name) in OPERATORS.into_iter().enumerate() {
                    menu = menu.item(
                        option_item(&op_owner, name, move |s, _, cx| {
                            s.condition_operator = ix;
                            s.condition_incomplete = false;
                            cx.notify();
                        })
                        .checked(op == ix),
                    );
                }
                menu
            });
        let pickers = row()
            .gap_1()
            .flex_shrink_0()
            .child(field_picker)
            .child(op_picker);
        let incomplete = self.condition_incomplete;
        let hint = condition_hint(op, incomplete).map(|text| {
            div()
                .flex_shrink_0()
                .text_size(rems(0.75))
                .text_color(if incomplete { danger() } else { muted() })
                .child(text)
        });
        let add = compact_tool("add-condition", I::Plus, tr("添加条件"), width < 295.)
            .disabled(locked)
            .on_click(cx.listener(|s, _, w, cx| s.add_visual_condition(w, cx)));
        let mut value = row().gap_1().when(!stacked, |r| r.flex_1());
        let mut below = hint;
        if op < 11 {
            let field = text_field(&self.fields.condition_value)
                .disabled(locked)
                .aria_label(if op == 10 {
                    tr("最小值, 最大值")
                } else {
                    tr("比较值")
                })
                .map(|field| rejected(field, incomplete))
                .when(width > 690., |field| {
                    field.when_some(below.take(), |field, hint| field.suffix(hint))
                });
            value = value.child(div().flex_1().min_w_0().child(field));
        }
        let controls = if stacked {
            column().gap_1()
        } else {
            row().gap_2()
        };
        column()
            .pt_1()
            .gap_1()
            .child(controls.child(pickers).child(value.child(add)))
            .children(below)
    }

    fn grid_filters(&self, width: f32, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let kind = self.grid_kind();
        let language = kind.row_filter()?;
        let sql = kind.is_sql();
        let mut body = column()
            .flex_shrink_0()
            .px_2()
            .py_1()
            .border_b_1()
            .border_color(line())
            .child(self.filter_bar(language, sql, width, cx));
        if sql {
            let tab_id = self.query_tabs[self.active_tab_index].state.entity_id();
            body = body.child(motion::reveal(
                ("grid-conditions", tab_id),
                self.grid_conditions_open,
                self.condition_fields(width, cx),
                window,
                cx,
            ));
        }
        if !self.visual_conditions.is_empty() {
            body = body.child(row().pt_2().gap_1().flex_wrap().children(
                self.visual_conditions.iter().enumerate().map(|(i, cond)| {
                    row()
                        .gap_1()
                        .when(i > 0, |r| {
                            r.child(
                                chip(("toggle-connector", i))
                                    .h(px(22.))
                                    .px_1()
                                    .border_1()
                                    .border_color(line())
                                    .text_size(px(11.))
                                    .text_color(if cond.or_connector {
                                        warning()
                                    } else {
                                        muted()
                                    })
                                    .child(if cond.or_connector { "OR" } else { "AND" })
                                    .tooltip(|window, cx| {
                                        Tooltip::new(tr("点击切换 AND / OR")).build(window, cx)
                                    })
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        if s.grid_locked() {
                                            return;
                                        }
                                        if let Some(c) = s.visual_conditions.get_mut(i) {
                                            c.or_connector = !c.or_connector;
                                            s.page_offset = 0;
                                            s.apply_filter(cx);
                                        }
                                    })),
                            )
                        })
                        .child(
                            chip(("remove-condition", i))
                                .bg(selected())
                                .text_color(accent())
                                .text_size(px(12.))
                                .h(px(24.))
                                .child(
                                    div()
                                        .max_w(px((width - 95.).max(80.)))
                                        .truncate()
                                        .child(cond.expr.clone()),
                                )
                                .child(glyph(I::X, 13.))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    if s.grid_locked() || i >= s.visual_conditions.len() {
                                        return;
                                    }
                                    s.visual_conditions.remove(i);
                                    s.page_offset = 0;
                                    s.apply_filter(cx);
                                })),
                        )
                }),
            ));
        }
        Some(body)
    }

    fn selected_range_summary(&self) -> Option<String> {
        self.selected_grid_range
            .as_ref()
            .filter(|range| {
                let rows = range.last.saturating_sub(range.first).saturating_add(1);
                rows.saturating_mul(range.columns.len()) > 1
            })
            .and_then(|_| self.selected_rows_for_copy())
            .and_then(|(_, rows)| SelectionStats::from_rows(&rows))
            .map(|stats| stats.format_summary())
    }

    /// Keep a single filtered record readable without a redundant range and total.
    fn grid_page_summary(&self, count: u64) -> String {
        if count == 0 {
            return rows_text(0);
        }
        if count == 1
            && self.page_offset == 0
            && !self.grid_has_more
            && self.grid_total_rows.is_none_or(|n| n == 1)
        {
            return tf!("1 行", "1 row");
        }
        let start = count_text(self.page_offset.saturating_add(1));
        let end = count_text(self.page_offset.saturating_add(count));
        match self.grid_total_rows.map(count_text) {
            Some(n) if self.estimated_count => tf!(
                "{start}–{end} / 约 {n} 行",
                "{start}–{end} / about {n} rows"
            ),
            Some(n) => tf!("{start}–{end} / {n} 行", "{start}–{end} / {n} rows"),
            None if !self.grid_has_more => tf!("{start}–{end} 行", "Rows {start}–{end}"),
            _ => tf!(
                "{start}–{end} 行 · 还有更多",
                "Rows {start}–{end} · more available"
            ),
        }
    }

    fn grid_footer(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let owner = cx.entity();
        let size = self.page_size;
        let estimated = self.estimated_count;
        let locked = self.grid_locked() || !self.grid_query;
        let count = self
            .results
            .lock()
            .get(self.selected_result)
            .map_or(0, |r| r.rows.len()) as u64;
        let selection = (width > 540.)
            .then(|| self.selected_range_summary())
            .flatten();
        let total = self.grid_page_summary(count);
        let compact = width <= 420.;
        let page = (self.page_offset / (size.max(1) as u64))
            .saturating_add(1)
            .to_string();
        let per_page = tf!("每页 {} 行", "{} rows per page", count_text(size));
        let summary = total.clone();
        let pager = Button::new("page-size")
            .ghost()
            .small()
            .map(|button| {
                if compact {
                    let info = format!("{summary} · {per_page}");
                    button
                        .label(page.clone())
                        .px_1()
                        .max_w(rems(3.25))
                        .accessibility_label(info.clone())
                        .tooltip(info)
                } else {
                    button.label(per_page.clone())
                }
            })
            .dropdown_caret(true)
            .disabled(locked)
            .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut m, _, _| {
                if compact {
                    m = m.label(summary.clone()).label(per_page.clone());
                }
                for n in [50, 100, 200, 500, 1000] {
                    m = m.item(
                        option_item(&owner, rows_text(n), move |s, _, cx| {
                            if !s.grid_locked() {
                                s.page_size = n;
                                s.page_offset = 0;
                                s.apply_filter(cx);
                            }
                        })
                        .checked(n == size),
                    );
                }
                m.separator().item(
                    option_item(&owner, tr("精确统计总数"), |s, _, cx| {
                        if !s.grid_locked() {
                            s.estimated_count = !s.estimated_count;
                            s.apply_filter(cx);
                        }
                    })
                    .checked(!estimated),
                )
            });
        let (size_menu, page_button) = if compact {
            (None, pager.into_any_element())
        } else {
            let current = div()
                .min_w(rems(1.5))
                .text_center()
                .text_color(ink())
                .font_medium()
                .child(page);
            (Some(pager), current.into_any_element())
        };
        row()
            .flex_shrink_0()
            .map(|r| {
                if width < COMPACT_GRID_WIDTH {
                    r.px_1().gap_0p5()
                } else {
                    r.px_2().gap_1()
                }
            })
            .h(GRID_FOOTER_HEIGHT)
            .border_t_1()
            .border_color(line())
            .text_size(px(12.))
            .text_color(muted())
            .when(width >= COMPACT_GRID_WIDTH, |r| {
                r.child(
                    div()
                        .id("grid-range")
                        .truncate()
                        .when(width > 540., |total| total.flex_shrink_0())
                        .child(total.clone())
                        .tooltip(move |w, cx| Tooltip::new(total.clone()).build(w, cx)),
                )
            })
            .child(
                icon_btn("toggle-form-view", I::PanelTopOpen, tr("表单视图"))
                    .size(px(24.))
                    .disabled(count == 0 && self.staged_row_inserts.is_empty())
                    .on_click(cx.listener(|s, _, w, cx| s.show_records(false, w, cx))),
            )
            .when_some(selection.as_ref(), |r, summary| {
                let summary = SharedString::from(summary.clone());
                r.child(separator()).child(
                    div()
                        .id("selection-stats")
                        .text_color(accent())
                        .truncate()
                        .child(summary.clone())
                        .tooltip(move |window, cx| Tooltip::new(summary.clone()).build(window, cx)),
                )
            })
            .when(
                selection.is_none()
                    && count > 0
                    && width > 760.
                    && !self.grid_is_read_only()
                    && !self.has_grid_drafts()
                    && self.editing_cell.is_none(),
                |r| {
                    r.child(separator())
                        .child(tr("双击编辑 · 拖动或 Shift 连选"))
                },
            )
            .child(div().flex_1())
            .when_some(size_menu, |r, menu| r.child(menu).child(separator()))
            .child(
                icon_btn("first-page", I::ChevronsLeft, tr("第一页"))
                    .disabled(locked || self.page_offset == 0)
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.page_offset = 0;
                        s.apply_filter(cx);
                    })),
            )
            .child(
                icon_btn("prev-page", I::ChevronLeft, tr("上一页"))
                    .disabled(locked || self.page_offset == 0)
                    .on_click(cx.listener(|s, _, _, cx| s.change_page(false, cx))),
            )
            .child(page_button)
            .child(
                icon_btn("next-page", I::ChevronRight, tr("下一页"))
                    .disabled(locked || !self.grid_has_more)
                    .on_click(cx.listener(|s, _, _, cx| s.change_page(true, cx))),
            )
    }

    fn draft_bar(&self, width: f32, cx: &mut Context<Self>) -> Div {
        let compact = width < 520.;
        let editing = self.editing_cell.is_some();
        let history = &self.query_tabs[self.active_tab_index].edit_history;
        let changed = self.staged_row_edits.len()
            + self.staged_row_inserts.len()
            + self.staged_row_deletions.len();
        let stacked = width < 360.;
        let bar = |icon, color, text: String, actions: Div| {
            let hint = row()
                .gap_1()
                .when(!stacked, |r| r.flex_1())
                .text_color(color)
                .child(glyph(icon, 15.))
                .child(
                    div()
                        .id("draft-summary")
                        .flex_1()
                        .truncate()
                        .child(text.clone())
                        .tooltip(move |w, cx| Tooltip::new(text.clone()).build(w, cx)),
                );
            let layout = if stacked {
                column().gap_1().px_2().py_1()
            } else {
                row().gap_1().px_3().h(rems(2.75))
            };
            layout
                .flex_shrink_0()
                .bg(selected())
                .text_color(accent())
                .text_size(rems(0.8125))
                .child(hint)
                .child(actions)
        };
        let actions = row()
            .gap_1()
            .flex_shrink_0()
            .when(stacked, |r| r.justify_end());
        if editing {
            let hint = self.edit_hint();
            let (icon, color) = match hint.alert() {
                Some(color) => (I::CircleAlert, color),
                None => (I::Pencil, accent()),
            };
            bar(
                icon,
                color,
                hint.text(),
                actions
                    .child(
                        compact_tool("restore-cell", I::RotateCcw, tr("还原"), compact).on_click(
                            cx.listener(|s, _, w, cx| s.restore_grid_cell_original(w, cx)),
                        ),
                    )
                    .child(
                        compact_tool("cancel-edit", I::X, tr("取消"), stacked).on_click(
                            cx.listener(|s, _, w, cx| {
                                s.cancel_grid_cell_edit(cx);
                                s.focus_grid(w, cx);
                            }),
                        ),
                    )
                    .child(
                        action_btn("stage-cell", I::Check, tr("暂存")).on_click(cx.listener(
                            |s, _, w, cx| {
                                s.stage_grid_cell_edit(cx);
                                s.focus_grid(w, cx);
                            },
                        )),
                    ),
            )
        } else if changed == 0 {
            bar(
                I::CircleCheck,
                accent(),
                tr("没有待提交的修改").into(),
                actions
                    .when(history.can_undo(), |r| {
                        r.child(
                            compact_tool("undo-grid", I::Undo2, tr("撤销"), stacked).on_click(
                                cx.listener(|s, _, w, cx| s.step_grid_history(false, w, cx)),
                            ),
                        )
                    })
                    .when(history.can_redo(), |r| {
                        r.child(
                            compact_tool("redo-grid", I::Redo2, tr("重做"), stacked).on_click(
                                cx.listener(|s, _, w, cx| s.step_grid_history(true, w, cx)),
                            ),
                        )
                    })
                    .child(
                        icon_btn("forget-grid-history", I::X, tr("清空本页修改历史")).on_click(
                            cx.listener(|s, _, _, cx| {
                                s.query_tabs[s.active_tab_index].edit_history.clear();
                                cx.notify();
                            }),
                        ),
                    ),
            )
        } else {
            let text = if compact {
                tf!("{changed} 行", "Rows: {changed}")
            } else {
                tf!("已暂存 {changed} 行修改", "Changed rows staged: {changed}")
            };
            let preview = if width < COMPACT_GRID_WIDTH {
                icon_btn("preview-grid", I::FileCode, tr("预览并提交")).primary()
            } else {
                action_btn("preview-grid", I::FileCode, tr("预览并提交"))
            };
            bar(
                I::CircleDot,
                accent(),
                text,
                actions
                    .child(
                        icon_btn("undo-grid", I::Undo2, tr("撤销最近的修改"))
                            .disabled(!history.can_undo())
                            .on_click(cx.listener(|s, _, w, cx| s.step_grid_history(false, w, cx))),
                    )
                    .child(
                        icon_btn("redo-grid", I::Redo2, tr("重做修改"))
                            .disabled(!history.can_redo())
                            .on_click(cx.listener(|s, _, w, cx| s.step_grid_history(true, w, cx))),
                    )
                    .child(
                        compact_tool("discard-grid", I::Trash, tr("放弃修改"), compact)
                            .on_click(cx.listener(|s, _, _, cx| s.clear_grid_changes(cx))),
                    )
                    .child(
                        preview.on_click(cx.listener(|s, _, w, cx| s.review_grid_changes(w, cx))),
                    ),
            )
        }
    }

    pub(super) fn grid_preview_dialog(
        &self,
        sql: edits::preview::GridPreview,
        h: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let active = self
            .session
            .active
            .as_ref()
            .map_or("", |a| a.config.name.as_str());
        let table = self.selected_table.lock().clone().unwrap_or_default();
        let (added, updated, deleted) = (
            self.staged_row_inserts.len(),
            self.staged_row_edits.len(),
            self.staged_row_deletions.len(),
        );
        let counts = [
            (added, tf!("新增 {added}", "Inserted {added}")),
            (updated, tf!("更新 {updated}", "Updated {updated}")),
            (deleted, tf!("删除 {deleted}", "Deleted {deleted}")),
        ];
        let counts = counts
            .into_iter()
            .filter(|(count, _)| *count > 0)
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
            .join(" · ");
        let copy = sql.clone();
        let save = sql.clone();
        column()
            .w(px(680.))
            .child(self.modal_header(I::FileCode, tr("确认数据修改"), cx))
            .child(
                column()
                    .p_5()
                    .gap_3()
                    .child(
                        row()
                            .gap_3()
                            .text_sm()
                            .child(
                                div()
                                    .truncate()
                                    .font_medium()
                                    .child(format!("{active} / {table}")),
                            )
                            .child(div().flex_shrink_0().text_color(subtext()).child(counts))
                            .child(div().flex_1())
                            .child(sql.change_button(cx)),
                    )
                    .child(sql.body(h, self.session.language(), cx))
                    .child(
                        div()
                            .text_color(if reads_as_failure(&self.notice.lock()) {
                                danger()
                            } else {
                                subtext()
                            })
                            .text_xs()
                            .max_h(px(60.))
                            .overflow_y_scrollbar()
                            .child(self.notice.lock().clone()),
                    ),
            )
            .child(
                row()
                    .px_5()
                    .pb_4()
                    .gap_2()
                    .child(
                        tool("copy-grid-sql", I::Copy, tr("复制 SQL"))
                            .on_click(cx.listener(move |_, _, _, cx| copy.copy(cx))),
                    )
                    .child(
                        tool("save-grid-sql", I::Download, tr("另存 SQL")).on_click(
                            cx.listener(move |s, _, _, cx| save.save(cx, s.runtime.clone())),
                        ),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("cancel-grid-preview")
                            .ghost()
                            .label(tr("返回编辑"))
                            .disabled(self.is_importing)
                            .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                    )
                    .child(
                        action_btn("commit-grid", I::Check, tr("提交事务"))
                            .disabled(self.is_importing)
                            .on_click(cx.listener(|s, _, _, cx| s.commit_grid_changes(cx))),
                    ),
            )
    }

    pub(super) fn render_data_grid_dock(
        &self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_tab = &self.query_tabs[self.active_tab_index];
        let tab_id = active_tab.state.entity_id();
        let show_draft_bar = self.editing_cell.is_some()
            || self.has_grid_drafts()
            || active_tab.edit_history.can_redo();
        column()
            .size_full()
            .bg(paper())
            .overflow_hidden()
            .child(self.grid_actions(width, cx))
            .children(self.grid_filters(width, window, cx))
            .children(self.query_tabs[self.active_tab_index].ai.panel.clone())
            .child(
                div().flex_1().min_h_0().overflow_hidden().child(
                    if active_tab
                        .grid_context
                        .as_ref()
                        .is_some_and(|g| g.session.awaiting_refresh)
                    {
                        column()
                            .size_full()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .child(div().text_sm().text_color(muted()).child(tf!(
                                "表格视图已恢复。核对筛选条件后再加载数据。",
                                "Table view restored. Review the filters before loading data."
                            )))
                            .child(
                                action_btn(
                                    "load-restored-grid",
                                    I::RefreshCw,
                                    tf!("加载数据", "Load data"),
                                )
                                .disabled(self.session.is_running)
                                .on_click(cx.listener(|s, _, _, cx| s.apply_filter(cx))),
                            )
                    } else {
                        self.render_results(false, active_tab, width, window, cx)
                    },
                ),
            )
            .when(show_draft_bar, |c| {
                c.child(motion::enter_surface(
                    ("grid-draft-bar", tab_id),
                    self.draft_bar(width, cx),
                    window,
                    cx,
                ))
            })
            .child(self.grid_footer(width, cx))
    }
    pub(super) fn selected_rows_for_copy(&self) -> Option<(Vec<String>, Vec<Vec<DbValue>>)> {
        let range = self.selected_grid_range.as_ref()?;
        let results = self.results.lock();
        let result = results.get(self.selected_result)?;
        let offset = if self.grid_query {
            self.page_offset as usize
        } else {
            0
        };
        let columns = range
            .columns
            .iter()
            .map(|&i| result.columns.get(i).map(|c| c.name.clone()))
            .collect::<Option<Vec<_>>>()?;
        if columns.is_empty() {
            return None;
        }
        let rows = (range.first..=range.last)
            .filter_map(|index| {
                if self.grid_query && self.staged_row_deletions.contains_key(&index) {
                    return None;
                }
                let local = index.checked_sub(offset)?;
                let row = if self.grid_query && local >= result.rows.len() {
                    self.staged_row_inserts
                        .get(local - result.rows.len())?
                        .values
                        .as_ref()
                } else if self.grid_query
                    && let Some(edit) = self.staged_row_edits.get(&index)
                {
                    edit.updated.as_ref()
                } else {
                    result.rows.get(local)?
                };
                range
                    .columns
                    .iter()
                    .map(|&i| row.get(i).cloned())
                    .collect::<Option<Vec<_>>>()
            })
            .collect::<Vec<_>>();
        (!rows.is_empty()).then_some((columns, rows))
    }

    fn saved_filter_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let owner = cx.entity();
        let conn_id = self
            .session
            .active
            .as_ref()
            .map(|a| a.config.id.clone())
            .unwrap_or_default();
        let table = self.selected_table.lock().clone().unwrap_or_default();
        let locked = self.grid_locked() || !self.grid_query;
        icon_btn("saved-filters", I::Bookmark, tr("表配置"))
            .disabled(locked)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
                let (connection, name) = (conn_id.clone(), table.clone());
                menu = menu.item(item(
                    &owner,
                    tr("保存当前视图为表配置"),
                    I::BookmarkPlus,
                    move |s, _, cx| s.save_table_profile(connection.clone(), name.clone(), cx),
                ));
                let saved = table_query::load_saved_filters()
                    .presets
                    .into_iter()
                    .filter(|p| p.connection_id == conn_id && p.table == table)
                    .collect::<Vec<_>>();
                if saved.is_empty() {
                    return menu;
                }
                menu = menu.separator();
                for preset in &saved {
                    let apply = preset.clone();
                    menu = menu.item(item(
                        &owner,
                        preset.name.clone(),
                        I::Funnel,
                        move |s, w, cx| s.load_table_profile(&apply, w, cx),
                    ));
                }
                let owner = owner.clone();
                menu.separator().submenu_with_icon(
                    Some(glyph(I::Trash, 15.)),
                    tr("删除表配置"),
                    window,
                    cx,
                    move |menu, _, _| {
                        saved.iter().fold(menu, |menu, preset| {
                            let gone = preset.clone();
                            menu.item(
                                item(&owner, preset.name.clone(), I::Trash, move |s, _, cx| {
                                    s.delete_table_profile(&gone, cx)
                                })
                                .danger(),
                            )
                        })
                    },
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::SelectionStats;
    use crate::db::value::DbValue;

    #[test]
    fn test_should_compute_selection_summary_for_mixed_values() {
        let rows = vec![
            vec![DbValue::Int(10), DbValue::Null],
            vec![DbValue::Float(20.5), DbValue::Text("10".into())],
            vec![DbValue::Text("hello".into()), DbValue::Int(5)],
        ];
        let stats = SelectionStats::from_rows(&rows);
        assert!(stats.is_some());
        let stats = stats.unwrap_or(SelectionStats {
            rows: 0,
            cols: 0,
            cells: 0,
            non_null: 0,
            distinct: 0,
            numeric_count: 0,
            sum: 0.0,
            min: 0.0,
            max: 0.0,
            truncated: false,
        });
        assert_eq!(stats.rows, 3);
        assert_eq!(stats.cols, 2);
        assert_eq!(stats.cells, 6);
        assert_eq!(stats.non_null, 5);
        assert_eq!(stats.distinct, 4); // "10", "20.5", "hello", "5"
        assert_eq!(stats.numeric_count, 4);
        assert!((stats.sum - 45.5).abs() < 1e-9);
        assert!((stats.min - 5.0).abs() < 1e-9);
        assert!((stats.max - 20.5).abs() < 1e-9);
        let text = stats.format_summary();
        assert!(text.contains("已选 3×2"));
        assert!(text.contains("和 45.5"));
    }
}
