use std::path::{Path, PathBuf};

use super::*;
use crate::i18n::{count_text, tf, tr};

fn suggested_filename(label: &str, extension: &str) -> String {
    let stem = label
        .chars()
        .take(65)
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect::<String>();
    let stem = stem.trim_matches([' ', '.']);
    format!(
        "{}.{}",
        if stem.is_empty() { "tabula" } else { stem },
        extension
    )
}

impl Workspace {
    fn choose_destination(
        &self,
        filename: String,
        cx: &mut Context<Self>,
        launch: impl FnOnce(&mut Workspace, PathBuf, &mut Context<Workspace>) + 'static,
    ) {
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            cx.notify();
            return;
        }
        let source = self
            .session
            .active
            .as_ref()
            .map(|active| active.driver.clone());
        let selection = self.input.as_ref().map(|i| i.entity_id());
        let index = self.selected_result;
        let prompt = cx.prompt_for_new_path(
            self.last_export
                .as_deref()
                .and_then(Path::parent)
                .unwrap_or(Path::new(".")),
            Some(&filename),
        );
        cx.spawn(async move |this, cx| {
            let result = prompt.await;
            let _ = this.update(cx, |s, cx| {
                let path = match result {
                    Ok(Ok(Some(path))) => path,
                    Ok(Ok(None)) => return,
                    _ => {
                        *s.notice.lock() = tr("无法打开保存窗口").into();
                        cx.notify();
                        return;
                    }
                };
                if source.is_some_and(|driver| !s.session.uses(&driver))
                    || s.input.as_ref().map(|i| i.entity_id()) != selection
                    || s.selected_result != index
                {
                    *s.notice.lock() = tr("数据来源已改变，请重新导出").into();
                    cx.notify();
                    return;
                }
                launch(s, path, cx);
            });
        })
        .detach();
    }

    pub(super) fn export_current(&mut self, format: &'static str, cx: &mut Context<Self>) {
        if let Ok(selected) = export::StreamFormat::parse(format)
            && self.configure_export(None, selected, cx)
        {
            return;
        }
        self.export_result_with(format, None, cx);
    }

    pub(super) fn export_result_with(
        &self,
        format: &'static str,
        options: Option<export::CsvOptions>,
        cx: &mut Context<Self>,
    ) {
        if !self
            .results
            .lock()
            .get(self.selected_result)
            .is_some_and(|r| !r.columns.is_empty())
        {
            *self.notice.lock() = tr("请先运行查询或打开表格").into();
            cx.notify();
            return;
        }
        let label = if self.grid_query {
            self.selected_table.lock().clone().unwrap_or_default()
        } else {
            "query-result".into()
        };
        self.choose_destination(
            suggested_filename(&label, format),
            cx,
            move |s, path, cx| s.write_current(format, path, options, cx),
        );
    }
    pub(super) fn export_named_table(
        &mut self,
        table: String,
        format: export::StreamFormat,
        cx: &mut Context<Self>,
    ) {
        if !self.configure_export(Some(table.clone()), format, cx) {
            self.export_table_with(table, format, None, cx);
        }
    }

    pub(super) fn export_table_with(
        &self,
        table: String,
        format: export::StreamFormat,
        options: Option<export::CsvOptions>,
        cx: &mut Context<Self>,
    ) {
        let extension = format.extension();
        self.choose_destination(
            suggested_filename(&table, extension),
            cx,
            move |s, path, cx| s.write_named_table(table, format, path, options, cx),
        );
    }
    pub(super) fn table_export_options(
        owner: &Entity<Workspace>,
        table: &str,
        mut menu: PopupMenu,
        cx: &App,
    ) -> PopupMenu {
        let s = owner.read(cx);
        let ready = !s.grid_locked();
        let relational = s
            .session
            .active
            .as_ref()
            .is_some_and(|a| a.config.kind.is_sql());
        let name = table.to_owned();
        menu = menu.max_h(px(398.)).scrollable(true).item(
            item(
                owner,
                tr("Excel 工作簿"),
                I::FileSpreadsheet,
                move |s, _, cx| {
                    let name = name.clone();
                    s.choose_destination(
                        suggested_filename(&name, "xlsx"),
                        cx,
                        move |s, path, cx| s.write_table_xlsx(name, path, cx),
                    )
                },
            )
            .disabled(!ready),
        );
        for format in export::StreamFormat::ALL {
            let table = table.to_owned();
            if matches!(
                format,
                export::StreamFormat::Json
                    | export::StreamFormat::Parquet
                    | export::StreamFormat::Html
            ) {
                menu = menu.separator()
            }
            menu = menu.item(
                item(owner, format.label(), I::FileDown, move |s, _, cx| {
                    s.export_named_table(table.clone(), format, cx)
                })
                .disabled(!ready || (!relational && format == export::StreamFormat::Sql)),
            );
        }
        menu
    }
    pub(super) fn export_database_dump(&self, cx: &mut Context<Self>) {
        let Some(active) = &self.session.active else {
            return;
        };
        let label = format!(
            "{}-{}",
            active.config.name,
            chrono::Local::now().format("%Y%m%d")
        );
        self.choose_destination(suggested_filename(&label, "sql"), cx, |s, path, cx| {
            s.write_database_dump(path, cx)
        });
    }
}

pub(super) struct ProposedTable {
    pub(super) file: import::FileSettings,
    pub(super) path: PathBuf,
    pub(super) data: Arc<import::ImportData>,
    pub(super) initial_name: Option<String>,
    pub(super) schema: import::InferredTable,
}

impl Workspace {
    /// Infer in a worker. Neither choosing the file nor previewing its schema writes to the server.
    pub(super) fn create_import_table(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.start_file_import(path, true, cx);
    }
    pub(super) fn reload_import_table(
        &mut self,
        path: PathBuf,
        options: import::FileOptions,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = &self.session.active else {
            return;
        };
        if active.config.read_only || !active.driver.supports_transactions() || self.grid_locked() {
            *self.notice.lock() = tr("请先连接支持事务的可写数据库，并完成当前操作").into();
            cx.notify();
            return;
        }
        let kind = active.config.kind.clone();
        let runtime = self.runtime.clone();
        let source = path.clone();
        let origin = active.driver.clone();
        let first = self.import_proposal.is_none();
        let mut name = path
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .chars()
            .map(|ch| {
                if ch.is_alphanumeric() || ch == '_' {
                    ch
                } else {
                    '_'
                }
            })
            .collect::<String>();
        if name.is_empty() || name.starts_with(|c: char| c.is_ascii_digit()) {
            name.insert_str(0, "import_");
        }
        self.is_importing = true;
        *self.notice.lock() = tr("正在读取文件并推断字段类型…").into();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run_blocking(move || {
                    let (data, file) = import::load_file(&source, options)?;
                    let data = Arc::new(data);
                    let schema = import::infer_table(&kind, &data)?;
                    Ok(ProposedTable {
                        file,
                        path,
                        data,
                        initial_name: first.then_some(name),
                        schema,
                    })
                })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.is_importing = false;
                if !s
                    .session
                    .active
                    .as_ref()
                    .is_some_and(|a| Arc::ptr_eq(&a.driver, &origin))
                {
                    *s.notice.lock() = tr("连接已切换，导入已取消").into();
                    cx.notify();
                    return;
                }
                match result {
                    Ok(proposal) => {
                        s.file_dialog = None;
                        s.import_proposal = Some(proposal);
                        *s.notice.lock() =
                            tr("字段类型根据前 100 行推断。创建空表后，可核对映射再导入数据。")
                                .into();
                    }
                    Err(e) => {
                        *s.notice.lock() = tf!(
                            "无法解析文件 · {e}",
                            "Cannot parse the file · {e}",
                            e = error_text(&e)
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn proposal_dialog(
        &self,
        proposal: &ProposedTable,
        height: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let name = &self.fields.ddl_table;
        let target = name.read(cx).value().trim().to_owned();
        let ddl = proposal.schema.sql(&target);
        let existing = self.session.objects.lock().contains(&target);
        let busy = self.is_importing || self.session.is_running;
        let note = if target.is_empty() {
            Some(tr("请输入表名").to_owned())
        } else if existing {
            Some(tr("同名对象已存在，请更换表名。").to_owned())
        } else {
            None
        };
        let input = proposal
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let stats = tf!(
            "{} 行 · {} 列",
            "Rows: {} · Columns: {}",
            count_text(proposal.data.rows.len()),
            proposal.data.columns.len()
        );
        let options = self.import_controls(&proposal.path, &proposal.file, true, cx);
        let body = column()
            .gap_3()
            .child(
                row()
                    .gap_2()
                    .child(
                        glyph(
                            if proposal.file.format == import::Format::Odbc {
                                I::Plug
                            } else {
                                I::FileText
                            },
                            16.,
                        )
                        .text_color(accent()),
                    )
                    .child(div().truncate().flex_1().font_medium().child(input))
                    .child(div().text_sm().text_color(muted()).child(stats)),
            )
            .child(
                row()
                    .gap_3()
                    .child(div().text_sm().child(tr("新表名称")))
                    .child(div().flex_1().child(rejected(
                        Input::new(name).aria_label(tr("新表名称")).disabled(busy),
                        existing,
                    ))),
            )
            .child(options)
            .child(div().text_sm().font_medium().child(tr("建表 SQL")))
            .child(
                div()
                    .max_h(px((height - 446.).clamp(100., 260.)))
                    .overflow_y_scrollbar()
                    .child(
                        div()
                            .p_3()
                            .bg(panel())
                            .text_size(px(13.))
                            .child(SqlText::new(
                                "proposal-sql",
                                self.session.language(),
                                ddl.clone(),
                            )),
                    ),
            );
        exchange::with_actions(
            height,
            body,
            row()
                .gap_2()
                .child(tool("copy-proposal", I::Copy, tr("复制 SQL")).on_click({
                    let ddl = ddl.clone();
                    move |_, _, cx| cx.write_to_clipboard(ddl.clone().into())
                }))
                .child(action_note(note, if existing { danger() } else { muted() }))
                .child(
                    Button::new("cancel-create-import")
                        .ghost()
                        .small()
                        .label(tr("取消"))
                        .disabled(busy)
                        .on_click(cx.listener(|s, _, w, cx| s.dismiss_overlay(w, cx))),
                )
                .child(
                    action_btn("confirm-create-import", I::Table2, tr("创建表并核对映射"))
                        .disabled(busy || existing || target.is_empty())
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.run_query(
                                cx,
                                ddl.clone(),
                                QueryIntent::Table {
                                    name: target.clone(),
                                    change: TableChange::Create,
                                },
                                false,
                            );
                        })),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::suggested_filename;
    #[test]
    fn suggested_names_do_not_create_paths() {
        assert_eq!(suggested_filename("..", "csv"), "tabula.csv");
        assert_eq!(suggested_filename("客户/地址", "json"), "客户_地址.json");
        assert!(!suggested_filename("sales\\2026:12", "xlsx").contains(['\\', ':']));
    }
}
