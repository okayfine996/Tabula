//! Map source data, validate it and commit a transactional import.
use super::*;
use crate::{
    i18n::{tf, tr},
    state::QueryOutcome,
};

impl Workspace {
    pub(super) fn load_import_preview(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        self.start_file_import(path, false, cx);
    }

    pub(super) fn map_import(
        &mut self,
        path: std::path::PathBuf,
        source: Option<(Arc<import::ImportData>, import::FileSettings)>,
        options: import::FileOptions,
        cx: &mut Context<Self>,
    ) {
        let (Some(active), Some(table)) = (
            self.session.active.clone(),
            self.selected_table.lock().clone(),
        ) else {
            *self.notice.lock() = tr("导入前请先选择目标表").into();
            return;
        };
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            return;
        }
        let kind = active.config.kind.clone();
        let database = active.config.catalog_namespace().to_owned();
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let profile = self.file_dialog.as_ref().and_then(|d| d.mapping_for(&path));
        let path_for_preview = path.clone();
        let table_for_query = table.clone();
        let origin = active.clone();
        self.is_importing = true;
        self.import_error_log = None;
        *notice.lock() = tf!("正在读取 {}…", "Reading {}…", path.display());
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let (data, detected) = match source {
                        Some(file) => file,
                        None => {
                            let (data, settings) = tokio::task::spawn_blocking(move || {
                                import::load_file(&path, options)
                            })
                            .await??;
                            (Arc::new(data), settings)
                        }
                    };
                    let schema = driver.describe_table(&database, &table_for_query).await?;
                    let mapping = match profile {
                        Some(profile) => profile.checked_mapping(&data.columns, &kind, &schema)?,
                        None => import::default_mapping(&kind, &data.columns, &schema),
                    };
                    Ok::<_, anyhow::Error>((schema, data, mapping, detected))
                })
                .await;
            let _ = this.update(cx, |state, cx| {
                state.is_importing = false;
                match result {
                    Ok(Ok((schema, source_data, mapping, detected))) => {
                        if !state
                            .session
                            .active
                            .as_ref()
                            .is_some_and(|a| Arc::ptr_eq(&a.driver, &origin.driver))
                            || !state.is_grid_tab()
                            || state.selected_table.lock().as_deref() != Some(table.as_str())
                        {
                            *state.notice.lock() = tr("目标表已切换，导入已取消").into();
                            cx.notify();
                            return;
                        }
                        state.session.completion_provider.cache_schema(&schema);
                        let rows = source_data.rows.len();
                        state.import_conflict = import::ConflictStrategy::Abort;
                        state.file_dialog = None;
                        state.import_preview = Some(ImportPreview {
                            file: detected,
                            sample: 0,
                            path: path_for_preview,
                            table,
                            schema,
                            source_data,
                            mapping,
                        });
                        *state.notice.lock() = tf!(
                            "已读取 {rows} 行，请核对字段映射。",
                            "Rows read: {rows}. Check the column mapping."
                        );
                    }
                    Ok(Err(error)) | Err(error) => {
                        *state.notice.lock() = tf!(
                            "导入预览失败 · {error}",
                            "Could not preview the import · {error}",
                            error = error_text(&error)
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn commit_import(&mut self, cx: &mut Context<Self>) {
        if self.editor_transaction().is_open() {
            self.warn_about_transaction(cx);
            return;
        }
        let Some(preview) = self.import_preview.clone() else {
            *self.notice.lock() = tr("请先选择要导入的数据文件").into();
            return;
        };
        let Some(active) = self.session.active.clone() else {
            *self.notice.lock() = tr("导入前请先连接数据库").into();
            return;
        };
        if active.config.read_only {
            *self.notice.lock() = tr("只读连接无法导入数据").into();
            return;
        }
        if !active.driver.supports_transactions() {
            *self.notice.lock() = tr("当前连接不支持事务导入，已禁用批量写入").into();
            return;
        }
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            return;
        }
        if !self.is_grid_tab()
            || self.has_grid_drafts()
            || self.selected_table.lock().as_deref() != Some(preview.table.as_str())
        {
            *self.notice.lock() = tr("请先确认当前表与暂存的修改").into();
            cx.notify();
            return;
        }
        let action = if preview.file.format == import::Format::Odbc {
            "IMPORT ODBC"
        } else {
            "IMPORT FILE"
        };
        let strategy = self.import_conflict;
        let kind = active.config.kind.clone();
        let schema = preview.schema.clone();
        let table = preview.table.clone();
        let source_data = preview.source_data.clone();
        let source_data_for_log = source_data.clone();
        let mapping = preview.mapping.clone();
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let connection_name = active.config.name.clone();
        let history_database = history_database_name(&active.config);
        let history = self.state.clone();
        let started = std::time::Instant::now();
        self.is_importing = true;
        self.import_error_log = None;
        *notice.lock() = tf!(
            "正在导入 {} 行到 {}…",
            "Importing {} rows into {}…",
            source_data.rows.len(),
            table
        );
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    driver
                        .ensure_atomic_import_target(&table)
                        .await
                        .context("IMPORT_PREFLIGHT_FAILED")?;
                    let data = import::apply_mapping(&source_data, &mapping)
                        .context("IMPORT_VALIDATION_FAILED")?;
                    let statements = import::build_insert_statements(
                        &kind,
                        &table,
                        &data.columns,
                        &data.rows,
                        &schema,
                        strategy,
                    )
                    .context("IMPORT_VALIDATION_FAILED")?;
                    driver.execute_transaction(&statements).await
                })
                .await;
            let elapsed = started.elapsed().as_millis() as u64;
            match result {
                Ok(Ok(affected)) => {
                    let _ = history
                        .record_query(
                            &runtime,
                            &connection_name,
                            &history_database,
                            action,
                            elapsed,
                            QueryOutcome::Success(affected),
                        )
                        .await;
                    let outcome = tf!(
                        "已导入 {affected} 行到 {}",
                        "Imported into {} · Rows: {affected}",
                        preview.table
                    );
                    let _ = this.update(cx, |state, cx| {
                        state.is_importing = false;
                        state.import_preview = None;
                        state.refresh_after(outcome, cx);
                    });
                }
                Ok(Err(error)) | Err(error) => {
                    let error_detail = error_text(&error);
                    let rollback_failed = error.chain().any(|cause| {
                        cause
                            .to_string()
                            .contains("transaction rollback also failed")
                    });
                    let commit_uncertain = error
                        .chain()
                        .any(|cause| cause.to_string().contains("transaction commit failed"));
                    let preflight_failed = error.chain().any(|cause| {
                        let message = cause.to_string();
                        message.contains("IMPORT_PREFLIGHT_FAILED")
                            || message.contains("IMPORT_VALIDATION_FAILED")
                    });
                    let row_index =
                        import::error_row_index(&error_detail, source_data_for_log.rows.len());
                    let error_detail = import::import_error_detail(&error_detail, row_index);
                    let _ = history
                        .record_query(
                            &runtime,
                            &connection_name,
                            &history_database,
                            action,
                            elapsed,
                            QueryOutcome::Failed,
                        )
                        .await;
                    let error_log =
                        import::error_log_csv(&source_data_for_log, &error_detail, row_index).ok();
                    *notice.lock() = if preflight_failed {
                        tf!(
                            "导入未开始 · {error_detail}",
                            "Import not started · {error_detail}"
                        )
                    } else if rollback_failed || commit_uncertain {
                        tf!(
                            "导入失败，无法确认事务状态 · {error_detail}",
                            "Import failed and the transaction state is unknown · {error_detail}"
                        )
                    } else {
                        tf!(
                            "导入失败 · {error_detail}",
                            "Import failed · {error_detail}"
                        )
                    };
                    let _ = this.update(cx, |state, cx| {
                        state.is_importing = false;
                        if let Some(index) = row_index
                            && let Some(preview) = state.import_preview.as_mut()
                        {
                            preview.sample = index;
                        }
                        state.import_error_log = error_log;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }
}

impl Workspace {
    fn reload_import_file(
        &mut self,
        create: bool,
        path: std::path::PathBuf,
        options: import::FileOptions,
        cx: &mut Context<Self>,
    ) {
        if self.is_importing || self.session.is_running {
            return;
        }
        if create {
            if self
                .import_proposal
                .as_ref()
                .is_some_and(|p| p.path == path)
            {
                self.reload_import_table(path, options, cx)
            }
        } else if self.import_preview.as_ref().is_some_and(|p| p.path == path) {
            self.map_import(path, None, options, cx)
        }
    }

    pub(super) fn import_controls(
        &self,
        file: &std::path::Path,
        settings: &import::FileSettings,
        create: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        use import::{Format::*, TextEncoding};
        let mut bar = row().flex_wrap().gap_2();
        let o = &settings.options;
        let format = settings.format;
        let busy = self.is_importing || self.session.is_running;
        let control =
            |id: &'static str, title: String, items: Vec<(String, bool, import::FileOptions)>| {
                let owner = cx.entity();
                let path = file.to_owned();
                Button::new(id)
                    .small()
                    .label(title)
                    .max_w(px(174.))
                    .disabled(busy)
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut m, _, _| {
                        m = m.max_h(px(310.)).scrollable(true);
                        for (name, checked, next) in &items {
                            let path = path.clone();
                            let next = next.clone();
                            m = m.item(
                                option_item(&owner, name.clone(), move |s, _, cx| {
                                    s.reload_import_file(create, path.clone(), next.clone(), cx)
                                })
                                .checked(*checked),
                            );
                        }
                        m
                    })
            };
        if format != Odbc {
            let path = file.to_owned();
            let config = settings.clone();
            bar = bar.child(
                tool("file-options", I::SlidersHorizontal, tr("文件选项"))
                    .disabled(busy)
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.configure_import(path.clone(), create, config.clone(), cx)
                    })),
            );
        }
        if matches!(format, Workbook | Html | Access) {
            let choices = settings
                .sheets
                .iter()
                .map(|name| {
                    let mut next = o.clone();
                    next.sheet = Some(name.clone());
                    next.skip = 0;
                    (name.clone(), next.sheet == o.sheet, next)
                })
                .collect();
            let sheet = o.sheet.as_deref().unwrap_or(if format == Access {
                tr("数据表")
            } else {
                tr("工作表")
            });
            let short = if sheet.chars().count() > 11 {
                format!("{}…", sheet.chars().take(10).collect::<String>())
            } else {
                sheet.into()
            };
            bar = bar
                .child(glyph(I::FileSpreadsheet, 16.).text_color(muted()))
                .child(control("file-sheet", short, choices))
        }
        if matches!(format, Delimited | Json | JsonLines | Xml | Dbf | Html) {
            let choices = TextEncoding::ALL
                .iter()
                .copied()
                .filter(|enc| {
                    format != Dbf || !matches!(enc, TextEncoding::Utf16Le | TextEncoding::Utf16Be)
                })
                .map(|enc| {
                    let mut next = o.clone();
                    next.encoding = Some(enc);
                    (enc.label().into(), o.encoding == Some(enc), next)
                })
                .collect();
            bar = bar.child(control(
                "file-encoding",
                o.encoding
                    .map_or(tr("自动编码"), TextEncoding::label)
                    .into(),
                choices,
            ));
        }
        if format == Delimited && o.fixed_widths.is_none() {
            let choices = import::DELIMITERS
                .iter()
                .map(|(byte, name)| {
                    let mut next = o.clone();
                    next.delimiter = Some(*byte);
                    (tr(name).to_owned(), next.delimiter == o.delimiter, next)
                })
                .collect();
            let title = import::DELIMITERS
                .iter()
                .find(|(d, _)| Some(*d) == o.delimiter)
                .map_or(tr("分隔符"), |(_, s)| tr(s));
            bar = bar.child(control("file-delimiter", title.into(), choices));
        }
        if let Some(widths) = &o.fixed_widths {
            bar = bar.child(
                div()
                    .max_w(px(116.))
                    .truncate()
                    .text_xs()
                    .text_color(muted())
                    .child(tf!("定宽 · {widths}", "Fixed width · {widths}")),
            );
        }
        if matches!(format, Workbook | Delimited | Html) {
            let mut items = Vec::new();
            let mut toggle = o.clone();
            toggle.no_header = !o.no_header;
            items.push((tr("首行用作列名").into(), !o.no_header, toggle));
            if matches!(format, Delimited | Html) {
                let mut toggle = o.clone();
                toggle.empty_null = !o.empty_null;
                items.push((tr("空字段作为 NULL").into(), o.empty_null, toggle))
            }
            for i in 0..=10 {
                let mut next = o.clone();
                next.skip = i;
                items.push((
                    if i == 0 {
                        tr("从文件开头读取").into()
                    } else {
                        tf!("跳过前 {i} 行", "Skip first {i} rows")
                    },
                    o.skip == i,
                    next,
                ));
            }
            let title = tf!(
                "{} 起 · {}{}",
                "From {} · {}{}",
                o.skip + 1,
                if o.no_header {
                    tr("无表头")
                } else {
                    tr("有表头")
                },
                if o.empty_null { " · NULL" } else { "" }
            );
            bar = bar.child(control("file-rows", title, items))
        }
        if format == Odbc {
            return bar.child(
                div()
                    .text_xs()
                    .text_color(muted())
                    .child(tr("使用已读取的 ODBC 数据")),
            );
        }
        if format == Parquet {
            bar = bar.child(
                div()
                    .text_xs()
                    .text_color(muted())
                    .child(tr("Parquet · 嵌套字段按 JSON 读取")),
            )
        }
        bar
    }

    pub(super) fn mapping_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let owner = cx.entity();
        tool("file-automatic", I::Columns2, tr("自动映射"))
            .disabled(self.is_importing)
            .dropdown_menu(move |mut m, _, _| {
                for (index, label) in [
                    tr("按相同列名"),
                    tr("匹配列名时忽略大小写"),
                    tr("按字段顺序"),
                    tr("清空所有映射"),
                ]
                .into_iter()
                .enumerate()
                {
                    m = m.item(item(&owner, label, I::Columns2, move |s, _, cx| {
                        let Some(p) = s.import_preview.as_mut() else {
                            return;
                        };
                        let Some(active) = s.session.active.as_ref() else {
                            return;
                        };
                        if s.is_importing {
                            return;
                        }
                        let writable = p
                            .schema
                            .columns
                            .iter()
                            .filter(|c| !import::is_non_importable_column(&active.config.kind, c))
                            .map(|c| &c.name)
                            .collect::<Vec<_>>();
                        let mut used = std::collections::HashSet::new();
                        p.mapping = p
                            .source_data
                            .columns
                            .iter()
                            .enumerate()
                            .map(|(i, name)| {
                                let dest = match index {
                                    0 => writable.iter().copied().find(|&c| c == name),
                                    1 => {
                                        let key = name.to_lowercase();
                                        let mut matches = writable
                                            .iter()
                                            .copied()
                                            .filter(|c| c.to_lowercase() == key);
                                        let first = matches.next();
                                        if matches.next().is_some() {
                                            None
                                        } else {
                                            first
                                        }
                                    }
                                    2 => writable.get(i).copied(),
                                    _ => None,
                                }?;
                                used.insert(dest).then(|| dest.clone())
                            })
                            .collect();
                        *s.notice.lock() = tf!(
                            "{label} · 确认导入前请核对样本。",
                            "{label} · check the sample before you import."
                        );
                        cx.notify()
                    }));
                }
                m
            })
    }
}
