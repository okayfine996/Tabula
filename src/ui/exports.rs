//! Export results and tables, back up a database and restore a SQL file.
use super::*;
use crate::i18n::{tf, tr};

impl Workspace {
    fn begin_export(&mut self) -> Option<tokio_util::sync::CancellationToken> {
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            return None;
        }
        let token = tokio_util::sync::CancellationToken::new();
        self.session.export_progress = Arc::new(AtomicU64::new(0));
        self.session.export_cancel = Some(token.clone());
        Some(token)
    }

    /// Ends an export on the connection that it reads from, which may be parked by now.
    fn finish_export(&mut self, progress: &Arc<AtomicU64>) {
        if let Some(session) = self
            .open_sessions_mut()
            .find(|session| Arc::ptr_eq(&session.export_progress, progress))
        {
            session.export_cancel = None;
        }
    }

    fn watch_export_progress(&self, cx: &mut Context<Self>, label: String) {
        let progress = self.session.export_progress.clone();
        let notice = self.notice.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(200))
                    .await;
                let keep_watching = this
                    .update(cx, |state, cx| {
                        let Some(cancel) = state
                            .open_sessions()
                            .find(|session| Arc::ptr_eq(&session.export_progress, &progress))
                            .and_then(|session| session.export_cancel.as_ref())
                        else {
                            return false;
                        };
                        if cancel.is_cancelled() {
                            *notice.lock() = tr("正在取消导出…").to_string();
                        } else {
                            *notice.lock() = label.clone();
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep_watching {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn write_current(
        &mut self,
        format: &'static str,
        destination: std::path::PathBuf,
        options: Option<export::CsvOptions>,
        cx: &mut Context<Self>,
    ) {
        let results = self.results.lock();
        let Some(result) = results
            .get(self.selected_result.min(results.len().saturating_sub(1)))
            .cloned()
        else {
            *self.notice.lock() = tr("尚无可导出的结果").into();
            return;
        };
        drop(results);
        let notice = self.notice.clone();
        let kind = self
            .session
            .active
            .as_ref()
            .map(|active| active.config.kind.clone())
            .unwrap_or_default();
        let sql_table = if self.grid_query {
            self.selected_table.lock().clone()
        } else {
            None
        }
        .unwrap_or_else(|| "exported_data".into());
        if format == "sql" && !kind.is_sql() {
            *self.notice.lock() = tr("MongoDB 和 Redis 暂不支持导出为 SQL INSERT").into();
            cx.notify();
            return;
        }
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        let progress = self.session.export_progress.clone();
        let exported = progress.clone();
        self.watch_export_progress(
            cx,
            tf!(
                "正在导出查询结果 · {format}",
                "Exporting query result · {format}"
            ),
        );
        let runtime = self.runtime.clone();
        cx.spawn(async move |this, cx| {
            let saved = runtime
                .run(async move {
                    let cancel_for_write = cancel.clone();
                    let progress_for_write = progress.clone();
                    tokio::task::spawn_blocking(move || {
                        if format == "xlsx" {
                            let mut workbook = export::ExcelStream::create("Results", destination)?;
                            workbook.write_page_cancellable(
                                &result,
                                Some(&cancel_for_write),
                                Some(&progress_for_write),
                            )?;
                            if cancel_for_write.is_cancelled() {
                                anyhow::bail!("Export cancelled");
                            }
                            return workbook.finish();
                        }
                        let stream_format = export::StreamFormat::parse(format)?;
                        let mut stream = export::ExportStream::with_options(
                            stream_format,
                            kind,
                            &sql_table,
                            destination,
                            options,
                        )?;
                        stream.write_page_cancellable(
                            &result,
                            Some(&cancel_for_write),
                            Some(&progress_for_write),
                        )?;
                        if cancel_for_write.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        stream.finish()
                    })
                    .await?
                })
                .await;
            let completed = saved.as_ref().ok().and_then(|r| r.as_ref().ok()).cloned();
            match saved {
                Ok(Ok(path)) => {
                    *notice.lock() = tf!(
                        "已导出 · {}",
                        "Exported · {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                }
                Ok(Err(_)) | Err(_) if was_cancelled.is_cancelled() => {
                    *notice.lock() = tr("已取消导出查询结果").into()
                }
                Ok(Err(error)) => {
                    *notice.lock() = tf!("导出失败 · {error}", "Export failed · {error}")
                }
                Err(error) => *notice.lock() = tf!("导出失败 · {error}", "Export failed · {error}"),
            };
            let _ = this.update(cx, |state, cx| {
                if completed.is_some() {
                    state.last_export = completed;
                }
                state.finish_export(&exported);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn write_named_table(
        &mut self,
        table: String,
        format: export::StreamFormat,
        destination: std::path::PathBuf,
        options: Option<export::CsvOptions>,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.session.active.clone() else {
            return;
        };
        if matches!(format, export::StreamFormat::Sql) && !active.config.kind.is_sql() {
            *self.notice.lock() = tr("MongoDB 和 Redis 暂不支持导出为 SQL INSERT").into();
            return;
        }
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        *self.notice.lock() = tf!("正在导出 {table}…", "Exporting {table}…");
        self.watch_export_progress(cx, tf!("正在导出 {table}", "Exporting {table}"));
        let notice = self.notice.clone();
        let runtime = self.runtime.clone();
        let progress = self.session.export_progress.clone();
        let exported = progress.clone();
        let database = active.config.catalog_namespace().to_owned();
        let kind = active.config.kind.clone();
        let query_schema = (kind.spans_schemas() && !database.is_empty()).then(|| database.clone());
        let driver = active.driver.clone();
        let dump_mode = export::SqlDumpMode::DataOnly;
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let schema = driver.describe_table(&database, &table).await?;
                    if matches!(format, export::StreamFormat::Sql) {
                        let progress = progress.clone();
                        let mut stream = export::SqlDumpStream::create(
                            kind.clone(),
                            &table,
                            dump_mode,
                            query_schema.as_deref(),
                            matches!(
                                dump_mode,
                                export::SqlDumpMode::StructureOnly
                                    | export::SqlDumpMode::StructureAndData
                            )
                            .then_some(&schema),
                            destination,
                        )?;
                        let identity_insert =
                            !matches!(dump_mode, export::SqlDumpMode::StructureOnly)
                                && export::needs_identity_insert(&kind, &schema);
                        if identity_insert {
                            stream.set_identity_insert(&table, &schema, true)?;
                        }
                        if !matches!(dump_mode, export::SqlDumpMode::StructureOnly) {
                            let page_size = 1000_u32;
                            let mut offset = 0_u64;
                            loop {
                                if cancel.is_cancelled() {
                                    anyhow::bail!("Export cancelled");
                                }
                                let page = export::query_page_cancellable(
                                    driver.as_ref(),
                                    crate::db::PageQueryRequest {
                                        table: table.clone(),
                                        schema: query_schema.clone(),
                                        limit: page_size,
                                        offset,
                                        order_by: export::table_export_order(&schema),
                                        where_clause: None,
                                    },
                                    &cancel,
                                )
                                .await?;
                                let rows = page.rows.len();
                                stream.write_page_with_schema_cancellable(
                                    &page,
                                    &schema,
                                    Some(&cancel),
                                )?;
                                progress
                                    .store(offset.saturating_add(rows as u64), Ordering::Relaxed);
                                if rows < page_size as usize {
                                    break;
                                }
                                offset = offset.saturating_add(rows as u64);
                            }
                        }
                        if identity_insert {
                            stream.set_identity_insert(&table, &schema, false)?;
                        }
                        if cancel.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        return stream.finish();
                    }
                    let mut stream = export::ExportStream::with_options(
                        format,
                        kind.clone(),
                        &table,
                        destination,
                        options,
                    )?;
                    let progress = progress.clone();
                    let page_size = 1000_u32;
                    let mut offset = 0_u64;
                    loop {
                        if cancel.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        let page = export::query_page_cancellable(
                            driver.as_ref(),
                            crate::db::PageQueryRequest {
                                table: table.clone(),
                                schema: query_schema.clone(),
                                limit: page_size,
                                offset,
                                order_by: export::table_export_order(&schema),
                                where_clause: None,
                            },
                            &cancel,
                        )
                        .await?;
                        let rows = page.rows.len();
                        stream.write_page_cancellable(&page, Some(&cancel), None)?;
                        progress.store(offset.saturating_add(rows as u64), Ordering::Relaxed);
                        if rows < page_size as usize {
                            break;
                        }
                        offset = offset.saturating_add(rows as u64);
                    }
                    if cancel.is_cancelled() {
                        anyhow::bail!("Export cancelled");
                    }
                    stream.finish()
                })
                .await;
            let completed = result.as_ref().ok().and_then(|r| r.as_ref().ok()).cloned();
            match result {
                Ok(Ok(path)) => {
                    *notice.lock() = tf!(
                        "已导出 · {}",
                        "Exported · {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                }
                Ok(Err(error)) | Err(error) => {
                    *notice.lock() = if was_cancelled.is_cancelled() {
                        export_cancelled_notice(tr("导出表"), &error)
                    } else {
                        tf!(
                            "导出表失败 · {error}",
                            "Could not export the table · {error}"
                        )
                    }
                }
            }
            let _ = this.update(cx, |state, cx| {
                if completed.is_some() {
                    state.last_export = completed;
                }
                state.finish_export(&exported);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn write_table_xlsx(
        &mut self,
        table: String,
        destination: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.session.active.clone() else {
            return;
        };
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        let driver = active.driver.clone();
        let database = active.config.catalog_namespace().to_owned();
        let query_schema =
            (active.config.kind.spans_schemas() && !database.is_empty()).then(|| database.clone());
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        *notice.lock() = tf!("正在导出 {table} 到 Excel…", "Exporting {table} to Excel…");
        self.watch_export_progress(
            cx,
            tf!("正在导出 {table} 到 Excel", "Exporting {table} to Excel"),
        );
        let progress = self.session.export_progress.clone();
        let exported = progress.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    let schema = driver.describe_table(&database, &table).await?;
                    let mut workbook = export::ExcelStream::create(&table, destination)?;
                    let progress = progress.clone();
                    let mut offset = 0_u64;
                    let page_size = 1000_u32;
                    loop {
                        if cancel.is_cancelled() {
                            anyhow::bail!("Export cancelled");
                        }
                        let page = export::query_page_cancellable(
                            driver.as_ref(),
                            crate::db::PageQueryRequest {
                                table: table.clone(),
                                schema: query_schema.clone(),
                                limit: page_size,
                                offset,
                                order_by: export::table_export_order(&schema),
                                where_clause: None,
                            },
                            &cancel,
                        )
                        .await?;
                        let rows = page.rows.len();
                        workbook.write_page_cancellable(&page, Some(&cancel), None)?;
                        progress.store(offset.saturating_add(rows as u64), Ordering::Relaxed);
                        if rows < page_size as usize {
                            break;
                        }
                        offset = offset.saturating_add(rows as u64);
                    }
                    if cancel.is_cancelled() {
                        anyhow::bail!("Export cancelled");
                    }
                    workbook.finish()
                })
                .await;
            let completed = result.as_ref().ok().and_then(|r| r.as_ref().ok()).cloned();
            match result {
                Ok(Ok(path)) => {
                    *notice.lock() = tf!(
                        "已导出 · {}",
                        "Exported · {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                }
                Ok(Err(error)) | Err(error) => {
                    *notice.lock() = if was_cancelled.is_cancelled() {
                        export_cancelled_notice(tr("导出 Excel"), &error)
                    } else {
                        tf!(
                            "导出 Excel 失败 · {error}",
                            "Could not export to Excel · {error}",
                            error = error_text(&error)
                        )
                    }
                }
            }
            let _ = this.update(cx, |state, cx| {
                if completed.is_some() {
                    state.last_export = completed;
                }
                state.finish_export(&exported);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn restore_sql_file(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        if self.editor_transaction().is_open() {
            self.warn_about_transaction(cx);
            return;
        }
        let Some(active) = self.session.active.clone() else {
            *self.notice.lock() = tr("执行脚本前请先连接数据库").into();
            return;
        };
        if active.config.read_only {
            *self.notice.lock() = tr("只读连接无法恢复 SQL 文件").into();
            return;
        }
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            return;
        }
        if active.config.safe_mode {
            let runtime = self.runtime.clone();
            let kind = active.config.kind.clone();
            let path_to_scan = path.clone();
            let notice = self.notice.clone();
            self.is_importing = true;
            *notice.lock() = tf!(
                "正在检查高风险语句 · {}",
                "Checking for risky statements · {}",
                path.display()
            );
            cx.spawn(async move |this, cx| {
                let result = runtime
                    .run_blocking(move || {
                        crate::restore::file_contains_unsafe_statement(&path_to_scan, &kind)
                    })
                    .await;
                let _ = this.update(cx, |state, cx| {
                    state.is_importing = false;
                    match result {
                        Ok(true) => {
                            state.danger_pending = true;
                            state.pending_restore_path = Some(path.clone());
                            state.pending_sql = None;
                            *notice.lock() = tf!(
                                "文件包含高风险语句，请核对后再恢复 · {}",
                                "The file has risky statements. Check them before you restore · {}",
                                path.display()
                            );
                        }
                        Ok(false) => state.start_restore_sql_file(path, false, cx),
                        Err(error) => {
                            *notice.lock() = tf!(
                                "检查 SQL 文件失败 · {error}",
                                "Could not check the SQL file · {error}",
                                error = error_text(&error)
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }
        self.start_restore_sql_file(path, true, cx);
    }

    pub(super) fn start_restore_sql_file(
        &mut self,
        path: std::path::PathBuf,
        allow_unsafe: bool,
        cx: &mut Context<Self>,
    ) {
        if self.editor_transaction().is_open() {
            self.warn_about_transaction(cx);
            return;
        }
        let Some(active) = self.session.active.clone() else {
            *self.notice.lock() = tr("执行脚本前请先连接数据库").into();
            return;
        };
        if active.config.read_only {
            *self.notice.lock() = tr("只读连接无法恢复 SQL 文件").into();
            return;
        }
        if self.session.is_running || self.is_importing || self.session.export_cancel.is_some() {
            *self.notice.lock() = tr("请等待当前操作完成").into();
            return;
        }
        let driver = active.driver.clone();
        let kind = active.config.kind.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let (progress_sender, mut progress_receiver) = tokio::sync::watch::channel(0_u64);
        let cancel = tokio_util::sync::CancellationToken::new();
        self.restore_cancel = Some(cancel.clone());
        let task = runtime.spawn(crate::restore::restore_sql_file(
            path.clone(),
            driver,
            kind,
            progress_sender,
            cancel,
            allow_unsafe,
        ));
        self.danger_pending = false;
        self.pending_restore_path = None;
        self.pending_sql = None;
        self.is_importing = true;
        let filename = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        *notice.lock() = tf!(
            "正在执行 {filename} · 0 条语句",
            "Running {filename} · 0 statements"
        );
        cx.notify();
        cx.spawn(async move |this, cx| {
            tokio::pin!(task);
            let result = loop {
                tokio::select! {
                    result = &mut task => break result,
                    _ = cx.background_executor().timer(std::time::Duration::from_millis(150)) => {
                        let count = *progress_receiver.borrow_and_update();
                        if this.update(cx, |state, cx| {
                            if !state.restore_cancel.as_ref().is_some_and(|token| token.is_cancelled()) {
                                *notice.lock() = tf!("正在执行 {filename} · {count} 条语句", "Running {filename} · Statements: {count}");
                            }
                            cx.notify();
                        }).is_err() {
                            return;
                        }
                    }
                }
            };
            let final_count = *progress_receiver.borrow();
            let status = match result {
                Ok(Ok(count)) => tf!("已执行 {count} 条 SQL 语句 · {filename}", "Ran {count} SQL statements · {filename}"),
                Ok(Err(error)) => tf!("执行中止，已完成 {final_count} 条语句 · {error}", "Stopped after {final_count} statements · {error}", error = error_text(&error)),
                Err(error) => tf!("SQL 文件执行失败 · {error}", "Could not run the SQL file · {error}"),
            };
            let _ = this.update(cx, |state, cx| {
                state.is_importing = false;
                state.restore_cancel = None;
                // A script may have executed only partially. Reload metadata
                // even when a later statement failed or the user cancelled.
                if final_count > 0 {
                    state.invalidate_object_cache(true);
                    state.reload_catalog(false, cx);
                    if state.is_grid_tab() {
                        state.apply_filter(cx);
                    } else if state.query_tabs
                        .get(state.active_tab_index)
                        .is_some_and(|t| t.structure_context.is_some())
                    {
                        state.load_structure(cx);
                    }
                }
                *notice.lock() = status;
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn write_database_dump(
        &mut self,
        destination: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.session.active.clone() else {
            *self.notice.lock() = tr("导出前请先连接数据库").into();
            return;
        };
        if !active.config.kind.is_sql() {
            *self.notice.lock() = tr("MongoDB 和 Redis 暂不支持 SQL 备份").into();
            return;
        }
        let Some(cancel) = self.begin_export() else {
            return;
        };
        let was_cancelled = cancel.clone();
        let kind = active.config.kind.clone();
        let database = active.config.catalog_namespace().to_owned();
        let driver = active.driver.clone();
        let runtime = self.runtime.clone();
        let notice = self.notice.clone();
        let mode = self.sql_dump_mode;
        *notice.lock() = tr("正在导出数据库备份…").into();
        self.watch_export_progress(cx, tr("正在导出数据库备份").into());
        let progress = self.session.export_progress.clone();
        let exported = progress.clone();
        cx.spawn(async move |this, cx| {
            let result = runtime
                .run(async move {
                    export::dump_database_sql(
                        driver.as_ref(),
                        kind,
                        &database,
                        mode,
                        destination,
                        cancel,
                        progress,
                    )
                    .await
                })
                .await;
            let completed = result
                .as_ref()
                .ok()
                .and_then(|r| r.as_ref().ok())
                .map(|(path, _, _)| path.clone());
            match result {
                Ok(Ok((path, tables, rows))) => {
                    *notice.lock() = tf!(
                        "已导出 {tables} 个对象、{rows} 行 · {}",
                        "Exported · Objects: {tables} · Rows: {rows} · {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    );
                }
                Ok(Err(error)) | Err(error) => {
                    *notice.lock() = if was_cancelled.is_cancelled() {
                        export_cancelled_notice(tr("数据库导出"), &error)
                    } else {
                        tf!(
                            "导出 SQL 备份失败 · {error}",
                            "Could not export the SQL backup · {error}",
                            error = error_text(&error)
                        )
                    }
                }
            }
            let _ = this.update(cx, |state, cx| {
                if completed.is_some() {
                    state.last_export = completed;
                }
                state.finish_export(&exported);
                cx.notify();
            });
        })
        .detach();
    }
}
