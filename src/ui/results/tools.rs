//! Commands for a result set. A narrow pane offers the same menus
//! from a single button so the results and messages tabs stay visible.
use super::*;
use crate::export::StreamFormat::{self, Html, Json, Parquet};

/// Each result command uses the same menu in the toolbar and in a compact pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Menu {
    Columns,
    Records,
    Copy,
    Export,
}

impl Menu {
    fn details(self, grid: bool) -> (&'static str, I, &'static str) {
        match self {
            Self::Columns => ("result-columns", I::Columns3Cog, tr("设置可见列和列宽")),
            Self::Records => ("record-tools", I::PanelTopOpen, tr("记录表单、查找与分析")),
            Self::Copy => ("copy-cell", I::Copy, tr("复制选区")),
            Self::Export => (
                "result-export",
                I::Download,
                if grid {
                    tr("导出当前页")
                } else {
                    tr("导出当前结果")
                },
            ),
        }
    }

    fn build(self, menu: PopupMenu, owner: &Entity<Workspace>, w: &Window, cx: &App) -> PopupMenu {
        match self {
            Self::Columns => {
                Workspace::column_menu(menu.max_h(rems(21.).to_pixels(w.rem_size())), owner, cx)
            }
            Self::Records => Workspace::records_menu(menu, owner),
            Self::Copy => Workspace::copy_menu(menu, owner),
            Self::Export => {
                Workspace::export_result_menu(menu.max_h(rems(25.).to_pixels(w.rem_size())), owner)
            }
        }
    }
}

impl Workspace {
    /// Resolve display aliases when the menu opens, after the pane has acquired focus.
    fn column_menu(menu: PopupMenu, owner: &Entity<Self>, cx: &App) -> PopupMenu {
        let state = owner.read(cx);
        let names = state
            .results
            .lock()
            .get(state.selected_result)
            .cloned()
            .map(for_display)
            .map(|result| result.columns)
            .unwrap_or_default();
        let hidden = &state.hidden_columns;
        let customized = !(hidden.is_empty()
            && state.frozen_columns.is_empty()
            && state.column_widths.is_empty());
        let mut menu = menu
            .scrollable(true)
            .item(
                item(owner, tr("显示全部列"), I::Eye, |s, _, cx| {
                    s.hidden_columns.clear();
                    cx.notify();
                })
                .disabled(!names.iter().any(|col| hidden.contains(&col.name))),
            )
            .item(
                item(owner, tr("重置列布局"), I::RotateCcw, |s, _, cx| {
                    s.hidden_columns.clear();
                    s.frozen_columns.clear();
                    s.column_widths.clear();
                    s.grid_horizontal_scroll.set_offset(point(px(0.), px(0.)));
                    cx.notify();
                })
                .disabled(!customized),
            )
            .separator();
        for column in names {
            let name = column.name;
            let visible = !hidden.contains(&name);
            menu = menu.item(
                option_item(owner, name.clone(), move |s, _, cx| {
                    s.toggle_column(&name, cx)
                })
                .checked(visible),
            );
        }
        menu
    }

    pub(super) fn copy_menu(mut menu: PopupMenu, owner: &Entity<Self>) -> PopupMenu {
        menu = menu
            .item(item(owner, tr("复制选中值"), I::Copy, |s, _, cx| {
                s.copy_selection("value", cx)
            }))
            .separator();
        for (label, format, icon) in [
            (tr("复制为 TSV"), "tsv", I::Table2),
            (tr("复制为 CSV"), "csv", I::Sheet),
            (tr("复制为 JSON"), "json", I::Braces),
            (tr("复制为 Markdown"), "markdown", I::FileText),
            (tr("复制为 INSERT"), "sql", I::SquareTerminal),
        ] {
            menu = menu.item(item(owner, label, icon, move |s, _, cx| {
                s.copy_selection(format, cx)
            }));
        }
        menu
    }

    fn export_result_menu(mut menu: PopupMenu, owner: &Entity<Self>) -> PopupMenu {
        menu = menu.scrollable(true).item(item(
            owner,
            tr("Excel 工作簿"),
            I::FileSpreadsheet,
            |s, _, cx| s.export_current("xlsx", cx),
        ));
        for format in StreamFormat::ALL {
            if matches!(format, Json | Parquet | Html) {
                menu = menu.separator();
            }
            let icon = match format {
                Json => I::Braces,
                StreamFormat::Ndjson => I::List,
                StreamFormat::Sql => I::SquareTerminal,
                StreamFormat::Csv | StreamFormat::Tsv | StreamFormat::Dbf => I::Sheet,
                _ => I::FileText,
            };
            menu = menu.item(item(owner, format.label(), icon, move |s, _, cx| {
                s.export_current(format.extension(), cx)
            }));
        }
        menu
    }

    fn records_menu(menu: PopupMenu, owner: &Entity<Self>) -> PopupMenu {
        menu.item(item(
            owner,
            tr("记录表单"),
            I::PanelTopOpen,
            |s, w, cx| {
                s.show_records(false, w, cx);
            },
        ))
        .item(item(
            owner,
            tr("查找与替换"),
            I::Replace,
            |s, w, cx| {
                s.show_records(true, w, cx);
            },
        ))
        .separator()
        .item(item(owner, tr("数据剖析"), I::ScanLine, |s, w, cx| {
            s.show_tool(studio::Page::Profile, None, w, cx);
        }))
        .item(item(
            owner,
            tr("图表分析"),
            I::ChartColumn,
            |s, w, cx| {
                s.show_tool(studio::Page::Charts, None, w, cx);
            },
        ))
    }

    pub(in crate::ui) fn result_tools(
        &self,
        tab: &QueryTab,
        width: f32,
        cx: &Context<Self>,
    ) -> Div {
        let owner = cx.entity();
        let grid = tab.grid_context.is_some();
        let focused = self.input.as_ref() == Some(&tab.state);
        let results = tab.results.lock();
        let result = results.get(tab.selected_result);
        let has_rows = result.is_some_and(|r| !r.rows.is_empty())
            || grid && focused && !self.staged_row_inserts.is_empty();
        let exportable =
            self.session.export_cancel.is_none() && result.is_some_and(|r| !r.columns.is_empty());
        let selection = focused && self.selected_grid_range.is_some();
        let hidden = if focused {
            &self.hidden_columns
        } else {
            &tab.presentation.hidden
        };
        let hidden_count = result.filter(|_| !hidden.is_empty()).map_or(0, |result| {
            for_display(result.clone())
                .columns
                .iter()
                .filter(|col| hidden.contains(&col.name))
                .count()
        });
        let columns = |id: &'static str, icon, label: &'static str| {
            if hidden_count == 0 {
                icon_btn(id, icon, label)
            } else {
                let hint = tf!(
                    "已隐藏 {hidden_count} 列 · 设置可见列和列宽",
                    "Hidden columns: {hidden_count} · set the visible columns and widths"
                );
                icon_btn(id, icon, hint).bg(selected()).text_color(accent())
            }
        };
        let menus = [
            (Menu::Records, has_rows),
            (Menu::Columns, true),
            (Menu::Copy, selection),
            (Menu::Export, exportable),
        ];
        let tools = row().gap_1().flex_shrink_0();
        if width < COMPACT_RESULT_WIDTH {
            let pin = !grid && tab.presentation.pins.is_empty();
            let running = self.session.running_editor == Some(tab.state.entity_id());
            let icon = if grid { I::Columns3Cog } else { I::Ellipsis };
            let more = columns("result-more", icon, tr("更多结果操作"));
            return tools.child(more.dropdown_menu_with_anchor(
                Anchor::TopRight,
                move |menu, w, cx| {
                    let mut menu = menu.when(pin, |menu| {
                        menu.item(
                            item(&owner, tr("固定当前结果"), I::Pin, |s, _, cx| {
                                s.pin_result(cx)
                            })
                            .disabled(running),
                        )
                    });
                    for (command, enabled) in menus {
                        if enabled {
                            let (_, icon, label) = command.details(grid);
                            let owner = owner.clone();
                            menu = menu.submenu_with_icon(
                                Some(glyph(icon, 15.)),
                                label,
                                w,
                                cx,
                                move |menu, w, cx| command.build(menu, &owner, w, cx),
                            );
                        }
                    }
                    menu
                },
            ));
        }
        tools.children(menus.into_iter().map(|(command, enabled)| {
            let (id, icon, label) = command.details(grid);
            let button = match command {
                Menu::Columns => columns(id, icon, label),
                Menu::Export if width > 510. => {
                    tool(id, icon, if grid { label } else { tr("导出") })
                }
                _ => icon_btn(id, icon, label),
            };
            let owner = owner.clone();
            button
                .disabled(!enabled)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, w, cx| {
                    command.build(menu, &owner, w, cx)
                })
        }))
    }
}
